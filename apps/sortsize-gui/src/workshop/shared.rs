//! Locks shared by the UI thread, helper threads and the two workshop workers.
//!
//! A worker panic is contained (`service::contain_worker_panic`), so the UI
//! must never inherit it as a poisoned lock: `Shared::lock` always recovers
//! the guard. A mutation made outside the two workers (a UI request, a
//! consumed page, a helper's result) wakes them, which lets an idle worker
//! block instead of polling every 2 ms.
use std::{
    cell::Cell,
    convert::Infallible,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError},
    time::Duration,
};

thread_local! {
    static LANE_WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as one of the two lane workers. Their own
/// mutations do not wake each other: an unconditional per-turn update would
/// otherwise turn two idle workers into a ping-pong loop.
pub(crate) fn enter_lane_worker() {
    LANE_WORKER.with(|worker| worker.set(true));
}

/// Change counter shared by every lock of one service.
#[derive(Default)]
pub(crate) struct Wake {
    changes: Mutex<u64>,
    changed: Condvar,
}
impl Wake {
    /// Read before checking for work; a later change makes the wait return.
    pub(crate) fn changes(&self) -> u64 {
        *self.changes.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn signal(&self) {
        let mut changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        *changes = changes.wrapping_add(1);
        drop(changes);
        self.changed.notify_all();
    }
    /// Blocks until a change after `seen` or `timeout`, whichever comes first.
    pub(crate) fn wait_for_change(&self, seen: u64, timeout: Duration) {
        let changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self
            .changed
            .wait_timeout_while(changes, timeout, |changes| *changes == seen)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Returned by [`Shared::try_lock`] while another thread holds the lock.
#[derive(Debug)]
pub(crate) struct Busy;

pub(crate) struct Shared<T> {
    value: Mutex<T>,
    wake: Arc<Wake>,
}
impl<T> Shared<T> {
    pub(crate) fn new(value: T, wake: &Arc<Wake>) -> Self {
        Self {
            value: Mutex::new(value),
            wake: Arc::clone(wake),
        }
    }
    /// Never fails: the `Result` keeps the `lock().unwrap()` call sites of
    /// the former `Mutex` unchanged.
    pub(crate) fn lock(&self) -> Result<SharedGuard<'_, T>, Infallible> {
        let guard = self.value.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(self.guard(guard))
    }
    pub(crate) fn try_lock(&self) -> Result<SharedGuard<'_, T>, Busy> {
        match self.value.try_lock() {
            Ok(guard) => Ok(self.guard(guard)),
            Err(TryLockError::Poisoned(poisoned)) => Ok(self.guard(poisoned.into_inner())),
            Err(TryLockError::WouldBlock) => Err(Busy),
        }
    }
    pub(crate) fn wake(&self) -> &Arc<Wake> {
        &self.wake
    }
    fn guard<'a>(&'a self, guard: MutexGuard<'a, T>) -> SharedGuard<'a, T> {
        SharedGuard {
            guard: ManuallyDrop::new(guard),
            wake: &self.wake,
            mutated: false,
        }
    }
}
impl<T> Shared<T> {
    /// A lock with its own wake counter, for tests and standalone owners.
    pub(crate) fn detached(value: T) -> Self {
        Self::new(value, &Arc::default())
    }
}
impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self::detached(T::default())
    }
}

pub(crate) struct SharedGuard<'a, T> {
    guard: ManuallyDrop<MutexGuard<'a, T>>,
    wake: &'a Wake,
    mutated: bool,
}
impl<T> Deref for SharedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}
impl<T> DerefMut for SharedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.mutated = true;
        &mut self.guard
    }
}
impl<T> Drop for SharedGuard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: the guard is dropped exactly once, here, and never used after.
        unsafe { ManuallyDrop::drop(&mut self.guard) };
        // Signal after unlocking so a woken worker does not block on the lock.
        if self.mutated && !LANE_WORKER.with(Cell::get) {
            self.wake.signal();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn poisoned_lock_is_recovered_for_every_later_user() {
        crate::test_gate::hold();
        let shared = Arc::new(Shared::<u32>::default());
        let worker = Arc::clone(&shared);
        let _ = std::thread::spawn(move || {
            let mut value = worker.lock().unwrap();
            *value = 7;
            panic!("worker failed while holding the lock");
        })
        .join();
        assert_eq!(*shared.lock().unwrap(), 7);
        assert!(shared.try_lock().is_ok());
    }

    #[test]
    fn external_mutation_wakes_a_waiting_worker_and_reads_do_not() {
        crate::test_gate::hold();
        let shared = Arc::new(Shared::<u32>::default());
        let seen = shared.wake().changes();
        let _ = *shared.lock().unwrap();
        assert_eq!(shared.wake().changes(), seen, "a read is not a change");
        let ui = Arc::clone(&shared);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            *ui.lock().unwrap() += 1;
        });
        let started = Instant::now();
        shared.wake().wait_for_change(seen, Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5));
        writer.join().unwrap();
    }

    #[test]
    fn worker_mutations_do_not_wake_the_other_worker() {
        crate::test_gate::hold();
        let shared = Arc::new(Shared::<u32>::default());
        let seen = shared.wake().changes();
        let worker = Arc::clone(&shared);
        std::thread::spawn(move || {
            enter_lane_worker();
            *worker.lock().unwrap() += 1;
        })
        .join()
        .unwrap();
        assert_eq!(shared.wake().changes(), seen);
    }
}
