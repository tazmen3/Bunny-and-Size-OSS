//! One native reader per window. A replacement waits for the previous read
//! to return, even when its page or its enabled columns have already changed.
use sortsize_core::{
    inventory_contract::EntryKey,
    live_properties::{LiveProperties, LivePropertyRequest},
};
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, channel},
    },
};

pub(super) const FIRST_COLUMN: usize = 21;
pub(super) const MAX_ROWS: usize = 64;
pub(super) const MAX_PATH_BYTES: usize = 256 * 1024;

pub(super) fn visible_rows(offset: f32, viewport: f32, height: f32, total: usize) -> Range<usize> {
    if viewport <= 0. || height <= 0. {
        return 0..0;
    }
    let offset = offset.max(0.);
    let first = ((offset / height).floor() as usize).min(total);
    let end = (((offset + viewport) / height).ceil() as usize)
        .min(first.saturating_add(MAX_ROWS))
        .min(total);
    first..end
}

pub(super) fn columns(mut shown: impl FnMut(usize) -> bool) -> LivePropertyRequest {
    LivePropertyRequest {
        permissions: shown(FIRST_COLUMN),
        version: shown(FIRST_COLUMN + 1),
        author: shown(FIRST_COLUMN + 2),
        last_saved: shown(FIRST_COLUMN + 3),
        description: shown(FIRST_COLUMN + 4),
        ntfs_external: shown(FIRST_COLUMN + 5),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Demand {
    pub epoch: u64,
    pub token: i32,
    pub rows: Range<usize>,
    pub fields: LivePropertyRequest,
}

pub(super) struct Reading {
    pub index: usize,
    pub key: EntryKey,
    pub properties: LiveProperties,
}

struct Running {
    cancel: Arc<AtomicBool>,
    results: Receiver<Reading>,
}

#[derive(Default)]
pub(super) struct Worker {
    pub demand: Option<Demand>,
    running: Option<Running>,
    submitted: bool,
}

impl Worker {
    pub fn interrupt(&self) {
        if let Some(task) = &self.running {
            task.cancel.store(true, Ordering::Release);
        }
    }

    pub fn select(&mut self, next: Option<Demand>) {
        if self.demand != next {
            self.interrupt();
            self.demand = next;
            self.submitted = false;
        }
    }

    pub fn needs_work(&self) -> bool {
        self.demand.is_some() && self.running.is_none() && !self.submitted
    }

    pub fn start(
        &mut self,
        rows: Vec<(usize, EntryKey, std::path::PathBuf)>,
        read: impl Fn(&std::path::Path, &AtomicBool) -> LiveProperties + Send + 'static,
    ) {
        debug_assert!(self.needs_work() && rows.len() <= MAX_ROWS);
        self.submitted = true;
        if rows.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (send, results) = channel();
        let thread = std::thread::Builder::new()
            .name("bunny-live-properties".into())
            .spawn(move || {
                for (index, key, path) in rows {
                    if flag.load(Ordering::Acquire) {
                        break;
                    }
                    let properties = read(&path, &flag);
                    if flag.load(Ordering::Acquire)
                        || send
                            .send(Reading {
                                index,
                                key,
                                properties,
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            });
        if thread.is_ok() {
            self.running = Some(Running { cancel, results });
        }
    }

    pub fn drain(&mut self, mut publish: impl FnMut(Reading)) {
        let Some(task) = &self.running else { return };
        loop {
            match task.results.try_recv() {
                Ok(row) if !task.cancel.load(Ordering::Acquire) => publish(row),
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.running = None;
                    break;
                }
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.interrupt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sortsize_core::inventory_contract::{EntryId, GenerationId, InventoryId};
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    fn key(n: u64) -> EntryKey {
        EntryKey {
            inventory: InventoryId(7),
            generation: GenerationId(11),
            entry: EntryId(n),
        }
    }

    #[test]
    fn each_switch_requests_only_its_property_and_viewport_is_bounded() {
        crate::test_gate::hold();
        assert_eq!(columns(|_| false), LivePropertyRequest::default());
        for selected in 21..=26 {
            let r = columns(|i| i == selected);
            let enabled = [
                r.permissions,
                r.version,
                r.author,
                r.last_saved,
                r.description,
                r.ntfs_external,
            ];
            assert_eq!(enabled, std::array::from_fn(|i| i == selected - 21));
        }
        assert_eq!(visible_rows(51., 70., 34., 200), 1..4);
        assert_eq!(visible_rows(0., 0., 34., 200), 0..0);
        assert_eq!(visible_rows(340., 400., 34., 12), 10..12);
        assert_eq!(visible_rows(0., 100_000., 1., 2000), 0..MAX_ROWS);
    }

    #[test]
    fn replacement_disable_and_navigation_discard_blocked_and_queued_results() {
        crate::test_gate::hold();
        let demand = Demand {
            epoch: 5,
            token: 23,
            rows: 0..3,
            fields: columns(|_| true),
        };
        for next in [
            None,
            Some(Demand {
                token: 24,
                ..demand.clone()
            }),
            Some(Demand {
                epoch: 6,
                ..demand.clone()
            }),
            Some(Demand {
                rows: 10..13,
                ..demand.clone()
            }),
            Some(Demand {
                fields: columns(|i| i == 22),
                ..demand.clone()
            }),
        ] {
            let mut worker = Worker::default();
            worker.select(Some(demand.clone()));
            let (started, wait) = channel();
            let (release, gate) = channel();
            let (observed, calls) = channel();
            let paths = ["queued", "blocked", "unexpected"]
                .into_iter()
                .enumerate()
                .map(|(i, name)| (i, key(i as u64), PathBuf::from(name)))
                .collect();
            worker.start(paths, move |path, cancelled| {
                if path == std::path::Path::new("blocked") {
                    started.send(()).unwrap();
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                observed
                    .send((path.to_owned(), cancelled.load(Ordering::Acquire)))
                    .unwrap();
                LiveProperties::default()
            });
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            worker.select(next.clone());
            assert!(
                !worker.needs_work(),
                "the replacement cannot overlap the old native read"
            );
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while worker.running.is_some() {
                worker.drain(|_| panic!("revoked result reached the page"));
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert_eq!(
                calls.try_iter().collect::<Vec<_>>(),
                [
                    (PathBuf::from("queued"), false),
                    (PathBuf::from("blocked"), true)
                ]
            );
            assert_eq!(worker.needs_work(), next.is_some());
            if let Some(next) = next {
                let i = next.rows.start;
                worker.start(vec![(i, key(55), "current".into())], |_, _| {
                    LiveProperties::default()
                });
                let mut published = Vec::new();
                while worker.running.is_some() {
                    worker.drain(|row| published.push((row.index, row.key)));
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                assert_eq!(published, vec![(i, key(55))]);
                assert!(
                    !worker.needs_work(),
                    "idle polling never repeats a completed read"
                );
            }
        }
    }
}
