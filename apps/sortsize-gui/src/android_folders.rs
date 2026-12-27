//! Read several folders at a time and store their contents from one thread.
//!
//! An Android provider prepares a whole folder before answering, and most of a
//! scan is spent waiting for it. Several requests at once shorten that wait.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Mutex, PoisonError, mpsc};

/// What a reader found. A folder ends once, after all of its batches.
pub(crate) enum Found<T, B, E> {
    Batch(T, B),
    End(T, Result<(), E>),
}

enum Message<T, B, E> {
    Found(Found<T, B, E>),
    Panicked(Box<dyn std::any::Any + Send>),
}

/// Read every folder given by `next`, at most `readers` at a time.
///
/// `next` and `store` run on the calling thread. `next` is asked again after
/// each stored result, since a batch may reveal new folders; `None` means that
/// no folder is waiting now. `read` hands over its batches and stops when told
/// `false`. The first error of `next` or `store` ends the work, once the
/// requests already sent have returned.
pub(crate) fn read_folders<T, B, E, F>(
    readers: usize,
    mut next: impl FnMut() -> Result<Option<T>, F>,
    read: impl Fn(&T, &mut dyn FnMut(B) -> bool) -> Result<(), E> + Sync,
    mut store: impl FnMut(Found<T, B, E>) -> Result<(), F>,
) -> Result<(), F>
where
    T: Clone + Send,
    B: Send,
    E: Send,
{
    let readers = readers.max(1);
    let (folders, waiting) = mpsc::channel::<T>();
    let waiting = Mutex::new(waiting);
    std::thread::scope(|scope| {
        // Owned here: returning drops both ends, which releases every reader
        // before the scope waits for them.
        let folders = folders;
        let (results, found) = mpsc::sync_channel(readers * 2);
        for _ in 0..readers {
            let results = results.clone();
            let (waiting, read) = (&waiting, &read);
            scope.spawn(move || {
                loop {
                    let folder = waiting
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .recv();
                    let Ok(folder) = folder else { return };
                    let ended = catch_unwind(AssertUnwindSafe(|| {
                        read(&folder, &mut |batch| {
                            results
                                .send(Message::Found(Found::Batch(folder.clone(), batch)))
                                .is_ok()
                        })
                    }));
                    let message = match ended {
                        Ok(result) => Message::Found(Found::End(folder, result)),
                        Err(panic) => Message::Panicked(panic),
                    };
                    if results.send(message).is_err() {
                        return;
                    }
                }
            });
        }
        drop(results);
        let mut reading = 0;
        loop {
            while reading < readers {
                let Some(folder) = next()? else { break };
                if folders.send(folder).is_err() {
                    break;
                }
                reading += 1;
            }
            if reading == 0 {
                return Ok(());
            }
            match found.recv() {
                Ok(Message::Found(found)) => {
                    reading -= usize::from(matches!(found, Found::End(..)));
                    store(found)?;
                }
                Ok(Message::Panicked(panic)) => resume_unwind(panic),
                Err(_) => unreachable!("a reader answers for each folder it takes"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::{Barrier, atomic::AtomicBool};

    /// Folder `n` holds the folders `3n+1..=3n+3` below 400, in two batches.
    fn children(folder: usize) -> [Vec<usize>; 2] {
        let below = |list: &[usize]| list.iter().copied().filter(|&n| n < 400).collect();
        [
            below(&[3 * folder + 1]),
            below(&[3 * folder + 2, 3 * folder + 3]),
        ]
    }

    #[test]
    fn every_folder_is_read_once_within_the_limit() {
        for readers in [1, 4] {
            let queue = RefCell::new(VecDeque::from([0]));
            let (active, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let (mut seen, mut ended) = (BTreeSet::from([0]), BTreeSet::new());
            read_folders::<_, _, (), ()>(
                readers,
                || Ok(queue.borrow_mut().pop_front()),
                |&folder, send| {
                    most.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
                    for batch in children(folder) {
                        assert!(send(batch));
                    }
                    active.fetch_sub(1, SeqCst);
                    Ok(())
                },
                |found| {
                    match found {
                        Found::Batch(folder, batch) => {
                            assert!(!ended.contains(&folder), "a batch came after the end");
                            for child in batch {
                                assert!(seen.insert(child));
                                queue.borrow_mut().push_back(child);
                            }
                        }
                        Found::End(folder, result) => {
                            assert_eq!(result, Ok(()));
                            assert!(ended.insert(folder));
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(seen, (0..400).collect());
            assert_eq!(ended, seen);
            assert!(most.load(SeqCst) <= readers);
        }
    }

    #[test]
    fn four_folders_are_requested_together() {
        // Each request waits for the three others: one at a time would hang.
        let together = Barrier::new(4);
        let mut folders = 0..4;
        let mut ended = 0;
        read_folders::<_, (), (), ()>(
            4,
            || Ok(folders.next()),
            |_, _| {
                together.wait();
                Ok(())
            },
            |_| {
                ended += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(ended, 4);
    }

    #[test]
    fn an_unreadable_folder_is_reported_and_the_others_continue() {
        let mut folders = 0..20;
        let mut failed = Vec::new();
        read_folders::<_, (), _, ()>(
            4,
            || Ok(folders.next()),
            |&folder, _| if folder == 7 { Err("denied") } else { Ok(()) },
            |found| {
                if let Found::End(folder, Err(error)) = found {
                    failed.push((folder, error));
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(failed, [(7, "denied")]);
    }

    #[test]
    fn an_error_stops_readers_blocked_on_a_full_queue() {
        let stopped = AtomicBool::new(false);
        let mut folders = 0..;
        let result = read_folders::<_, _, (), _>(
            4,
            || Ok(folders.next()),
            |&folder: &i32, send| {
                // Endless folder: only the refusal of a batch ends it.
                while send(folder) {}
                stopped.store(true, SeqCst);
                Ok(())
            },
            |_| Err("disk full"),
        );
        assert_eq!(result, Err("disk full"));
        assert!(stopped.load(SeqCst));
    }

    #[test]
    fn a_panicking_reader_does_not_hang_the_scan() {
        let mut folders = 0..20;
        let caught = catch_unwind(AssertUnwindSafe(|| {
            read_folders::<_, (), (), ()>(
                4,
                || Ok(folders.next()),
                |&folder, _| {
                    assert_ne!(folder, 5, "expected by this test");
                    Ok(())
                },
                |_| Ok(()),
            )
        }));
        assert!(caught.is_err());
    }
}
