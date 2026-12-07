//! How far a frame walk has come, for the one thread that runs ahead of it.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, PoisonError};

/// The end of a walk's completed prefix, which the one thread running ahead
/// of the walk (`read::positional`'s discovery, or a stream's adviser,
/// `read::stream_ahead`) waits on when it is as far ahead as it may run. The
/// walk advances it after every frame; it notifies only an advance past what
/// the waiter waits for, so any other costs the walk an atomic store and an
/// atomic load.
pub(crate) struct Frontier {
    // A notification pairs a store with a load on these two, in either
    // order, so both sides use SeqCst: a waiter must not miss an advance.
    pos: AtomicU64,
    /// What the waiter waits for the walk to pass; `u64::MAX` when none does.
    wanted: AtomicU64,
    lock: Mutex<Waiting>,
    moved: Condvar,
    /// Notified when a waiter parks, for a test to observe.
    #[cfg(test)]
    observer: Condvar,
}

/// What a waiter on the frontier is doing ([`Frontier::wait_past_observed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitEvent {
    /// About to block.
    Blocking,
    /// The wait ended: the walk passed what it waited for.
    Passed,
    /// The wait ended on the stop.
    Stopped,
}

/// What the lock guards: nothing but, in tests, who waits.
#[derive(Default)]
struct Waiting {
    #[cfg(test)]
    parked: crate::test_support::Parked,
}

impl Frontier {
    pub(crate) fn new(pos: u64) -> Self {
        Self {
            pos: AtomicU64::new(pos),
            wanted: AtomicU64::new(u64::MAX),
            lock: Mutex::new(Waiting::default()),
            moved: Condvar::new(),
            #[cfg(test)]
            observer: Condvar::new(),
        }
    }

    pub(crate) fn load(&self) -> u64 {
        self.pos.load(Relaxed)
    }

    /// The walk completed a frame ending at `pos`.
    pub(crate) fn advance(&self, pos: u64) {
        self.pos.store(pos, SeqCst);
        if pos > self.wanted.load(SeqCst) {
            self.wake();
        }
    }

    /// Wait until the frontier is past `from` or `stopped` holds (a stop
    /// wakes this through [`Self::wake`]). One thread waits at a time: a
    /// second would replace what the first waits for, and panics instead.
    pub(crate) fn wait_past(&self, from: u64, stopped: impl Fn() -> bool) {
        self.wait_past_observed(from, stopped, |_| {});
    }

    /// [`Self::wait_past`], telling `observe` each time the waiter is about
    /// to block (under the lock, so before any advance can wake it) and how
    /// the wait ended, as the loop decided it: for a test's fault plan.
    pub(crate) fn wait_past_observed(
        &self,
        from: u64,
        stopped: impl Fn() -> bool,
        observe: impl Fn(WaitEvent),
    ) {
        let mut guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            self.wanted.load(SeqCst) == u64::MAX,
            "a second thread waits on a walk's frontier"
        );
        self.wanted.store(from, SeqCst);
        // loop-ends: the walk advancing past `from`, or a stop, notifies
        let ended = loop {
            if self.pos.load(SeqCst) > from {
                break WaitEvent::Passed;
            }
            if stopped() {
                break WaitEvent::Stopped;
            }
            observe(WaitEvent::Blocking);
            #[cfg(test)]
            guard.parked.enter(&self.observer);
            guard = self
                .moved
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            guard.parked.leave();
        };
        self.wanted.store(u64::MAX, SeqCst);
        drop(guard);
        observe(ended);
    }

    /// Have the waiter look at its stop again.
    pub(crate) fn wake(&self) {
        drop(self.lock.lock().unwrap_or_else(PoisonError::into_inner));
        self.moved.notify_all();
    }

    /// Wait until a thread is parked in [`Self::wait_past`].
    #[cfg(test)]
    pub(crate) fn observe_parked(&self) {
        drop(crate::test_support::wait_parked(
            &self.lock,
            &self.observer,
            |s| &s.parked,
            1,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::Frontier;
    use crate::test_support::with_parked_thread;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    /// A waiter wakes when the walk advances past where it waited, not for an
    /// advance short of it, and wakes on the stop alone, to give up.
    #[test]
    fn the_frontier_wakes_its_waiter_on_an_advance_past_it_and_on_the_stop() {
        let frontier = Frontier::new(100);
        let stopped = AtomicBool::new(false);
        let ((), ()) = with_parked_thread(
            "a frontier waiter did not wake on an advance past it",
            || frontier.wait_past(200, || stopped.load(SeqCst)),
            || {
                stopped.store(true, SeqCst);
                frontier.wake();
            },
            || {
                frontier.observe_parked();
                // Short of it: still waiting.
                frontier.advance(200);
                frontier.observe_parked();
                frontier.advance(201);
            },
        );
        assert_eq!(frontier.load(), 201);
        let ((), ()) = with_parked_thread(
            "a frontier waiter did not wake on the stop",
            || frontier.wait_past(500, || stopped.load(SeqCst)),
            || {
                stopped.store(true, SeqCst);
                frontier.wake();
            },
            || {
                frontier.observe_parked();
                stopped.store(true, SeqCst);
                frontier.wake();
            },
        );
        assert_eq!(frontier.load(), 201, "the stop moved nothing");
    }
}
