use super::*;
use sortsize_core::view_filter::ViewFilter;
use std::sync::RwLock;

type Tree = Arc<RwLock<DirectTree>>;
type Outcome = std::result::Result<Option<Tree>, String>;

struct Job {
    result: Receiver<(Outcome, filters::Request)>,
    cancel: CancellationToken,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub(super) struct Worker {
    pub(super) view: Option<Tree>,
    pub(super) applied: Option<filters::Request>,
    pending: Option<filters::Request>,
    job: Option<Job>,
}

impl Worker {
    /// No filter request is waiting or being computed.
    pub(super) fn idle(&self) -> bool {
        self.job.is_none() && self.pending.is_none()
    }
}

impl DirectActive {
    pub(super) fn browsing_tree(&self) -> Tree {
        self.filter
            .view
            .as_ref()
            .unwrap_or_else(|| self.scan.tree())
            .clone()
    }

    pub(super) fn update_filter(&mut self, lane: &Shared<Lane>) {
        let incoming = {
            let mut lane = lane.lock().unwrap();
            if lane.source_epoch != self.source_epoch {
                return;
            }
            lane.filter_request.take().filter(|r| {
                r.source == self.source_epoch
                    && r.inventory == self.context.inventory
                    && r.generation == self.context.generation
            })
        };
        if let Some(request) = incoming {
            if let Some(job) = &self.filter.job {
                job.cancel.cancel();
            }
            self.filter.pending = Some(request);
        }
        if let Some(job) = &self.filter.job {
            let (outcome, applied) = match job.result.try_recv() {
                Ok((result, request)) => (result, Some(request)),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => (
                    Err(tr!("Inventory filter worker stopped.").to_owned()),
                    None,
                ),
            };
            self.filter.job = None;
            if self.filter.pending.is_none() {
                self.apply_filtered_view(lane, outcome, applied);
            }
        }
        let Some(request) = self.filter.pending.take() else {
            return;
        };
        if request.patterns.iter().all(String::is_empty) && !request.hide_empty {
            self.apply_filtered_view(lane, Ok(None), None);
            return;
        }
        let source = self.scan.tree().clone();
        let scratch = self.scan.scratch();
        let cancel = CancellationToken::default();
        let stop = cancel.clone();
        let (send, result) = sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("bunny-inventory-filter".into())
            .spawn(move || {
                let _scratch = scratch;
                let outcome = (|| {
                    let Some(rules) = ViewFilter::compile(
                        request.patterns.each_ref().map(String::as_str),
                        request.syntax,
                        request.hide_empty,
                    )?
                    else {
                        return Ok(None);
                    };
                    let source = source.read().map_err(|e| e.to_string())?;
                    let view = source
                        .filtered_view(&rules, &stop)
                        .map_err(|e| e.to_string())?;
                    Ok(Some(Arc::new(RwLock::new(view))))
                })();
                let _ = send.send((outcome, request));
            });
        match spawned {
            Ok(_) => self.filter.job = Some(Job { result, cancel }),
            Err(error) => self.apply_filtered_view(lane, Err(error.to_string()), None),
        };
    }

    fn apply_filtered_view(
        &mut self,
        lane: &Shared<Lane>,
        outcome: Outcome,
        applied: Option<filters::Request>,
    ) {
        {
            let l = lane.lock().unwrap();
            if self.source_epoch != l.source_epoch || l.filter_request.is_some() {
                return;
            }
        }
        let (state, error) = match outcome {
            Ok(view) => {
                let active = view.is_some();
                self.filter.view = view;
                self.filter.applied = applied;
                self.parent = EntryId(0);
                self.expanded = BTreeMap::from([(EntryId(0), None)]);
                self.tree_level = None;
                self.branch_queries.clear();
                self.branch_cursor = None;
                self.detail_query = None;
                self.after = None;
                self.native_previous.clear();
                self.observation_pending = false;
                self.observation_published = false;
                self.force = true;
                (if active { 2 } else { 0 }, String::new())
            }
            Err(error) => (3, error),
        };
        let mut l = lane.lock().unwrap();
        if self.source_epoch != l.source_epoch || l.filter_request.is_some() {
            return;
        }
        if state != 3 {
            l.desired_folder = None;
            l.top_scope = None;
        }
        l.filter_feedback = Some((self.source_epoch, filters::Feedback { state, error }));
        drop(l);
        notify(lane);
    }
}
