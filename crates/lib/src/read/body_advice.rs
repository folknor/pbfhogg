//! Read-ahead for the bodies a streamed pass will read: one optional thread
//! asking the kernel for each selected body before a worker reads it.
//!
//! A streamed pass (`scan::classify`'s streamed engines) reads the bodies its
//! walk publishes, by position, through the walker's description, which is
//! opened `FADV_RANDOM`: the kernel reads nothing ahead of those reads, and
//! the workers wait one device latency per body. The completed-schedule pools
//! advise `WILLNEED` over the schedule ahead of their workers; this is the
//! same for a schedule that is still being walked.
//!
//! The walk offers each body it selects as it publishes it
//! ([`BodyAdvice::offer`]); the pool starts the adviser once its own threads
//! exist ([`BodyAdvice::start`]); a worker brackets its read of a body with
//! [`BodyAdvice::reading`]. Advice is charged to the body it covers: the
//! lengths of the bodies advised and not yet read stay within
//! `WILLNEED_WINDOW_BYTES`, and a body's charge returns when its read ends,
//! in whatever order the reads end. A body whose read has started is not
//! advised, and one whose read starts while it is being advised gets no more
//! calls; the check comes before each call, so one call can still begin
//! after the read has started, the run was cancelled or the pool began to
//! end. Only the bodies the pass selects are advised, never the bytes between
//! them, so a pass that reads a subset of the file advises that subset. A
//! body is offered when selected, before its batch is sent, so a framing
//! refusal later in the walk can leave a few advised bodies unread.
//!
//! Nothing waits on advice. An offer the adviser cannot take now (its lock
//! held, or `BODY_ADVICE_BODIES` bodies already tracked) is dropped and that
//! body is read on demand; with no adviser (refused, not yet started, or its
//! pool ended) no offer is taken and no read touches the advice's lock. The
//! adviser gives no verdict and issues nothing once the pool has ended; a
//! cancelled run ends its pool, whose end wakes and stops the adviser. Advice
//! is a hint: like every `WILLNEED`, it changes how fast the pass runs, never
//! what it reads or produces. Calls are split at `WILLNEED_CALL_BYTES`
//! boundaries; how much each reads ahead is the kernel's.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::fadvise::{WillNeedExtent, will_need_extent};
use crate::tunables::{BODY_ADVICE_BODIES, WILLNEED_CALL_BYTES, WILLNEED_WINDOW_BYTES};

/// Where one offered body stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Offered, not advised, not being read.
    Offered,
    /// Advised (or being advised) and its read not started: its bytes are
    /// charged.
    Charged,
    /// Its read has started; `charged` says whether its bytes were.
    Reading { charged: bool },
}

#[derive(Clone, Copy, Debug)]
struct Body {
    len: u64,
    stage: Stage,
}

/// The bodies offered and not yet read, under one lock: a body's stage and
/// its charge change together, so a read that settles cannot miss the charge
/// the adviser is placing, nor the adviser a read that has started.
#[derive(Default)]
struct Bodies {
    /// Taking offers: from the adviser's start until the pool ends.
    open: bool,
    /// Offered bodies by offset, in the order the walk published them.
    queue: VecDeque<u64>,
    by_offset: HashMap<u64, Body>,
    /// Lengths of the bodies charged and not yet settled.
    charged: u64,
}

/// The body read-ahead of one streamed pass over `file`.
pub(crate) struct BodyAdvice {
    file: Arc<File>,
    /// The size the walk checked every published body's extent against.
    size: u64,
    bodies: Mutex<Bodies>,
    /// `Bodies::open`, readable without the lock: set once the adviser has
    /// started, cleared when the pool ends. While it is clear no offer and
    /// no read takes the lock.
    accepting: AtomicBool,
    /// The adviser's thread, installed by [`Self::start`] from the spawn
    /// before any offer is taken, so every wake and the end find it.
    thread: OnceLock<std::thread::Thread>,
    /// Claimed by the first [`Self::start`]: the advice is one-shot.
    started: AtomicBool,
    stop: AtomicBool,
    /// This pass's tallies, folded into the invocation's
    /// [`BodyAdviceMetrics`] by [`Self::finish`].
    offers_dropped: AtomicU64,
    bodies_advised: AtomicU64,
    bytes_advised: AtomicU64,
    late: AtomicU64,
    unread_at_end: AtomicU64,
    #[cfg(test)]
    wakes: AtomicU64,
}

crate::counters::counter_set! {
    /// What the streamed passes' body advisers did, totalled over the
    /// invocation (`read::body_advice`).
    pub(crate) struct BodyAdviceMetrics {
        /// Bodies a call was issued for.
        pub(crate) bodies => "body_advice_bodies",
        /// Bytes submitted to advice calls.
        bytes => "body_advice_bytes",
        /// Bodies whose read had started, or ended, before their turn.
        late => "body_advice_late",
        /// Offers not taken: before an adviser started, after its pool
        /// ended, under contention, past `BODY_ADVICE_BODIES`, already
        /// tracked, or empty or longer than the whole budget.
        offers_dropped => "body_advice_offers_dropped",
        /// Bodies offered and still tracked, not being read, when a pool
        /// ended: offered work its pass never read.
        pub(crate) unread_at_end => "body_advice_unread_at_end",
    }
    extra {
        /// Serializes folding a pass in with emitting the totals, so two
        /// passes ending together cannot publish an older total after a
        /// newer one.
        emit_order: std::sync::Mutex<()> = std::sync::Mutex::new(()),
    }
}

impl std::fmt::Debug for BodyAdvice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BodyAdvice")
    }
}

/// Ends the pass's advice when dropped, on return and on unwind alike:
/// closes the offers, forgets every body and stops the adviser, before the
/// scope it runs in joins it. The guard of a second start does nothing.
pub(crate) struct Advising<'a>(Option<&'a BodyAdvice>);

impl Drop for Advising<'_> {
    fn drop(&mut self) {
        if let Some(advice) = self.0 {
            advice.close();
        }
    }
}

/// A worker's read of one body: started when made, settled when dropped,
/// failed or not. Armed only for a body the advice tracks; any other read
/// touches nothing when it ends.
#[must_use = "the read settles when this drops"]
pub(crate) struct Reading<'a> {
    advice: &'a BodyAdvice,
    offset: u64,
    tracked: bool,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        if !self.tracked {
            return;
        }
        let returned =
            self.advice
                .with_bodies(|bodies| match bodies.by_offset.remove(&self.offset) {
                    Some(Body {
                        len,
                        stage: Stage::Reading { charged: true },
                    }) => {
                        bodies.charged = bodies.charged.saturating_sub(len);
                        true
                    }
                    _ => false,
                });
        if returned {
            self.advice.wake();
        }
    }
}

impl BodyAdvice {
    /// Advice for the bodies of `file`, which held `size` bytes when the walk
    /// opened it. `None` where no advice can be issued (off Linux, an empty
    /// file).
    pub(crate) fn of(file: Arc<File>, size: u64) -> Option<Self> {
        WillNeedExtent::within(size, 0, 1)?;
        Some(Self {
            file,
            size,
            bodies: Mutex::new(Bodies::default()),
            accepting: AtomicBool::new(false),
            thread: OnceLock::new(),
            started: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            offers_dropped: AtomicU64::new(0),
            bodies_advised: AtomicU64::new(0),
            bytes_advised: AtomicU64::new(0),
            late: AtomicU64::new(0),
            unread_at_end: AtomicU64::new(0),
            #[cfg(test)]
            wakes: AtomicU64::new(0),
        })
    }

    /// The walk selected the body of `len` bytes at `offset`. Never waits:
    /// an offer that cannot be taken now is dropped, as is every offer before
    /// the adviser has started and after the pool has ended.
    pub(crate) fn offer(&self, offset: u64, len: u64) {
        if len == 0 || len > WILLNEED_WINDOW_BYTES || !self.accepting.load(Ordering::Acquire) {
            self.offers_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // `open` again under the lock: an offer that saw `accepting` just
        // before the end must not refill what the end cleared. A failed
        // `try_lock` is contention, or a holder that panicked, whose panic
        // the scope re-raises: either way the offer is dropped.
        let taken = match self.bodies.try_lock() {
            Ok(mut bodies) => {
                // A body already tracked keeps its entry: an overwrite would
                // lose its stage and its charge.
                let room = bodies.open
                    && bodies.queue.len() < BODY_ADVICE_BODIES
                    && bodies.by_offset.len() < BODY_ADVICE_BODIES
                    && !bodies.by_offset.contains_key(&offset);
                if room {
                    bodies.by_offset.insert(
                        offset,
                        Body {
                            len,
                            stage: Stage::Offered,
                        },
                    );
                    bodies.queue.push_back(offset);
                }
                room
            }
            Err(_) => false,
        };
        if taken {
            self.wake();
        } else {
            self.offers_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A worker is about to read the body at `offset`; the read settles when
    /// the returned guard drops. A body the advice does not track is read as
    /// it is, and while the advice takes no offers no read touches its lock.
    pub(crate) fn reading(&self, offset: u64) -> Reading<'_> {
        // A body already being read is left to that read: a second guard is
        // untracked, so its drop cannot settle the first one's entry.
        let found = self.accepting.load(Ordering::Acquire).then(|| {
            self.with_bodies(|bodies| {
                bodies
                    .by_offset
                    .get_mut(&offset)
                    .filter(|body| !matches!(body.stage, Stage::Reading { .. }))
                    .map(|body| {
                        let offered = body.stage == Stage::Offered;
                        body.stage = Stage::Reading {
                            charged: body.stage == Stage::Charged,
                        };
                        offered
                    })
            })
        });
        let found = found.flatten();
        // A body the adviser may be waiting behind (for budget) has left its
        // queue, which can let a later one fit: wake it to look.
        if found == Some(true) {
            self.wake();
        }
        Reading {
            advice: self,
            offset,
            tracked: found.is_some(),
        }
    }

    /// Start the adviser in `scope`, once every thread the pool requires
    /// exists; offers are taken from then on. A refused thread takes none, so
    /// every body is read on demand with no bookkeeping. Drop the returned
    /// guard before the scope ends: it ends the advice whether or not the
    /// thread started. The advice is one-shot: a second start, from a pool
    /// reusing the admission, starts nothing and opens nothing.
    pub(crate) fn start<'w, 'scope, 'env, 'a>(
        &'a self,
        scope: &'w crate::threads::Scope<'w, 'scope, 'env>,
        invocation: &'a crate::host::Recorder,
    ) -> Advising<'a>
    where
        'a: 'scope,
    {
        // The scope joins a started thread. Its handle is installed here,
        // before offers open and before the guard exists, so the end always
        // finds a thread to wake, whether or not the adviser has run yet.
        if self.started.swap(true, Ordering::AcqRel) {
            return Advising(None);
        }
        if let Ok(handle) = scope.spawn_adviser(move || self.run(invocation)) {
            self.thread.get_or_init(|| handle.thread().clone());
            self.with_bodies(|bodies| bodies.open = true);
            self.accepting.store(true, Ordering::Release);
        }
        Advising(Some(self))
    }

    /// Fold this pass's tallies into the invocation's totals and emit them:
    /// once the walk has ended (no offer can come after it) and the pool's
    /// scope has joined the adviser, on every path, refused or failed too.
    pub(crate) fn finish(&self, invocation: &crate::host::Recorder) {
        let metrics = &invocation.metrics().body_advice;
        let _order = metrics
            .emit_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (total, pass) in [
            (&metrics.bodies, &self.bodies_advised),
            (&metrics.bytes, &self.bytes_advised),
            (&metrics.late, &self.late),
            (&metrics.offers_dropped, &self.offers_dropped),
            (&metrics.unread_at_end, &self.unread_at_end),
        ] {
            total.fetch_add(pass.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        }
        metrics.emit_all(invocation);
        invocation.metrics().fadvise.emit_willneed(invocation);
    }

    fn close(&self) {
        self.accepting.store(false, Ordering::Release);
        self.stop.store(true, Ordering::SeqCst);
        self.with_bodies(|bodies| {
            let unread = bodies
                .by_offset
                .values()
                .filter(|body| !matches!(body.stage, Stage::Reading { .. }))
                .count();
            self.unread_at_end
                .fetch_add(u64::try_from(unread).unwrap_or(u64::MAX), Ordering::Relaxed);
            bodies.open = false;
            bodies.queue = VecDeque::new();
            bodies.by_offset = HashMap::new();
            bodies.charged = 0;
        });
        self.wake();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn wake(&self) {
        #[cfg(test)]
        self.wakes.fetch_add(1, Ordering::SeqCst);
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }

    /// `f` over the bodies. A thread that panicked holding them left them
    /// whole (every change is one map or counter update), and the scope
    /// re-raises its panic once it joins, so the lock is taken regardless.
    fn with_bodies<T>(&self, f: impl FnOnce(&mut Bodies) -> T) -> T {
        let mut bodies = self
            .bodies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut bodies)
    }

    /// The next body to advise, charged. Bodies whose read has started or
    /// ended leave the queue unadvised, at most `LATE_PER_LOOK` of them per
    /// look, so no look holds the lock for long.
    fn next_body(&self, late: &mut u64) -> Next {
        self.with_bodies(|bodies| {
            let mut skipped = 0;
            // loop-ends: each pass pops the queue's front or returns
            while let Some(&offset) = bodies.queue.front() {
                if skipped == LATE_PER_LOOK {
                    return Next::Again;
                }
                let body = bodies.by_offset.get(&offset).copied();
                let Some(body) = body.filter(|body| body.stage == Stage::Offered) else {
                    // Its read has started, or ended, before its turn came.
                    bodies.queue.pop_front();
                    *late += 1;
                    skipped += 1;
                    continue;
                };
                if bodies.charged.saturating_add(body.len) > WILLNEED_WINDOW_BYTES {
                    return Next::Wait;
                }
                bodies.queue.pop_front();
                bodies.charged += body.len;
                if let Some(entry) = bodies.by_offset.get_mut(&offset) {
                    entry.stage = Stage::Charged;
                }
                return Next::Body(offset, body.len);
            }
            Next::Wait
        })
    }

    fn still_charged(&self, offset: u64) -> bool {
        self.with_bodies(|bodies| {
            bodies
                .by_offset
                .get(&offset)
                .is_some_and(|body| body.stage == Stage::Charged)
        })
    }

    /// Advise each offered body in turn until the pool ends. Parks when there
    /// is nothing to advise or no budget; an offer, a read starting on an
    /// offered body, a settled charge and the end each wake it.
    fn run(&self, invocation: &crate::host::Recorder) {
        let mut tally = Tally::default();
        // loop-ends: the stop, stored by the guard's drop on every exit of the
        // pool before it wakes this thread, whose handle `start` installed
        while !self.stopped() {
            if !self.advise_next(invocation, &mut tally) {
                #[cfg(pbfhogg_test_hooks)]
                invocation.faults().on_body_advice_park();
                std::thread::park();
            }
        }
        self.bodies_advised
            .fetch_add(tally.bodies, Ordering::Relaxed);
        self.bytes_advised.fetch_add(tally.bytes, Ordering::Relaxed);
        self.late.fetch_add(tally.late, Ordering::Relaxed);
    }

    /// Advise the next body; `false` when there is none to advise now.
    fn advise_next(&self, invocation: &crate::host::Recorder, tally: &mut Tally) -> bool {
        match self.next_body(&mut tally.late) {
            Next::Body(offset, len) => {
                self.advise_body(offset, len, invocation, tally);
                true
            }
            Next::Again => true,
            Next::Wait => false,
        }
    }

    /// Advise one charged body, a `WILLNEED_CALL_BYTES` piece per call, each
    /// only while the body's read has not started, the pool has not ended and
    /// the run is not cancelled.
    fn advise_body(
        &self,
        offset: u64,
        len: u64,
        invocation: &crate::host::Recorder,
        tally: &mut Tally,
    ) {
        let Some(extent) = WillNeedExtent::within(self.size, offset, len) else {
            return;
        };
        let mut at = offset;
        // loop-ends: the body's end, the stop, cancellation or its read
        // starting
        while let Some(piece) = extent.part(at, WILLNEED_CALL_BYTES - at % WILLNEED_CALL_BYTES) {
            // `is_cancelled`, not `check`: the adviser gives no verdict and is
            // no checkpoint of the run, so it only looks at the token.
            if self.stopped() || invocation.is_cancelled() || !self.still_charged(offset) {
                return;
            }
            let issued = will_need_extent(&self.file, piece, invocation);
            if issued == 0 {
                return;
            }
            if at == offset {
                tally.bodies += 1;
            }
            #[cfg(pbfhogg_test_hooks)]
            invocation
                .faults()
                .on_body_advice_call((at == offset).then_some(offset));
            at += issued;
            tally.bytes += issued;
        }
    }
}

/// Stale queue entries one look at the queue drops before letting go of the
/// lock: a bound on a critical section, not a tuning value.
const LATE_PER_LOOK: usize = 64;

/// What one look at the queue found.
enum Next {
    /// Advise this body (offset, length); it is charged.
    Body(u64, u64),
    /// Stale entries dropped; look again.
    Again,
    /// Nothing to advise until an offer or a returned charge.
    Wait,
}

/// What one adviser did, for its counters.
#[derive(Default)]
struct Tally {
    /// Bodies whose first advice call was issued.
    bodies: u64,
    /// Bytes submitted to advice calls.
    bytes: u64,
    /// Bodies whose read had started, or ended, before their turn.
    late: u64,
}

#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{BodyAdvice, Next, Stage, Tally};
    use crate::tunables::{BODY_ADVICE_BODIES, WILLNEED_CALL_BYTES, WILLNEED_WINDOW_BYTES};
    use std::sync::Arc;
    use std::sync::atomic::Ordering::SeqCst;

    const MIB: u64 = 1 << 20;

    /// Advice over a sparse file of `size` bytes (advice over it reads no
    /// device blocks), not yet started: it takes no offers.
    fn unstarted(dir: &std::path::Path, size: u64) -> BodyAdvice {
        let file = std::fs::File::create(dir.join("sparse.bin")).unwrap();
        file.set_len(size).unwrap();
        BodyAdvice::of(Arc::new(file), size).unwrap()
    }

    /// The same, taking offers as if its adviser had started: the test
    /// drives the adviser's steps itself.
    fn advice(dir: &std::path::Path, size: u64) -> BodyAdvice {
        let advice = unstarted(dir, size);
        advice.with_bodies(|bodies| bodies.open = true);
        advice.accepting.store(true, SeqCst);
        advice
    }

    fn stage(advice: &BodyAdvice, offset: u64) -> Option<Stage> {
        advice.with_bodies(|bodies| bodies.by_offset.get(&offset).map(|body| body.stage))
    }

    fn charged(advice: &BodyAdvice) -> u64 {
        advice.with_bodies(|bodies| bodies.charged)
    }

    /// An offered body is advised whole and charged; its read takes it over,
    /// and its charge returns when the read ends, failed or not.
    #[test]
    fn an_offered_body_is_advised_and_its_charge_returns_when_its_read_ends() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let mut tally = Tally::default();
        let len = 3 * WILLNEED_CALL_BYTES + 5;
        advice.offer(MIB + 7, len);
        assert_eq!(stage(&advice, MIB + 7), Some(Stage::Offered));
        assert!(advice.advise_next(&call, &mut tally));
        assert_eq!((tally.bodies, tally.bytes, tally.late), (1, len, 0));
        assert_eq!(stage(&advice, MIB + 7), Some(Stage::Charged));
        assert_eq!(charged(&advice), len);
        let reading = advice.reading(MIB + 7);
        assert_eq!(
            stage(&advice, MIB + 7),
            Some(Stage::Reading { charged: true })
        );
        drop(reading);
        assert_eq!(stage(&advice, MIB + 7), None);
        assert_eq!(charged(&advice), 0);
        assert!(!advice.advise_next(&call, &mut tally), "nothing left");
    }

    /// A body whose read started before the adviser came to it is not
    /// advised, nor charged; one whose read ended first leaves no trace; a
    /// read of a body never offered is not tracked.
    #[test]
    fn a_body_read_before_its_turn_is_not_advised() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let mut tally = Tally::default();
        advice.offer(0, MIB);
        advice.offer(2 * MIB, MIB);
        let reading = advice.reading(0);
        drop(advice.reading(2 * MIB));
        assert!(!advice.reading(4 * MIB).tracked);
        assert!(!advice.advise_next(&call, &mut tally));
        assert_eq!((tally.bodies, tally.bytes, tally.late), (0, 0, 2));
        assert_eq!(charged(&advice), 0);
        assert_eq!(stage(&advice, 0), Some(Stage::Reading { charged: false }));
        drop(reading);
        assert_eq!(stage(&advice, 0), None);
    }

    /// A body claimed but read before its first call, or claimed in a
    /// cancelled run, issues no call and counts as no advised body.
    #[test]
    fn a_claimed_body_read_or_cancelled_before_its_first_call_is_not_advised() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let mut tally = Tally::default();
        advice.offer(0, MIB);
        let Next::Body(offset, len) = advice.next_body(&mut tally.late) else {
            panic!("the offered body is next");
        };
        let reading = advice.reading(offset);
        advice.advise_body(offset, len, &call, &mut tally);
        assert_eq!((tally.bodies, tally.bytes), (0, 0));
        drop(reading);

        advice.offer(2 * MIB, MIB);
        let Next::Body(offset, len) = advice.next_body(&mut tally.late) else {
            panic!("the offered body is next");
        };
        call.cancel();
        advice.advise_body(offset, len, &call, &mut tally);
        assert_eq!((tally.bodies, tally.bytes), (0, 0));
    }

    /// The bytes charged stay within the budget: the next body waits until
    /// an earlier read ends, whatever the order the reads end in. A body
    /// larger than the whole budget is never taken.
    #[test]
    fn advice_waits_for_reads_to_return_its_budget() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 4 * WILLNEED_WINDOW_BYTES);
        let call = crate::host::Call::detached();
        let mut tally = Tally::default();
        let third = WILLNEED_WINDOW_BYTES / 3;
        for n in 0..4 {
            advice.offer(n * third, third);
        }
        advice.offer(3 * WILLNEED_WINDOW_BYTES, WILLNEED_WINDOW_BYTES + 1);
        assert!(advice.advise_next(&call, &mut tally));
        assert!(advice.advise_next(&call, &mut tally));
        assert!(advice.advise_next(&call, &mut tally));
        assert!(
            !advice.advise_next(&call, &mut tally),
            "the fourth would pass the budget"
        );
        assert_eq!(charged(&advice), 3 * third);
        // The second read ends first: its charge makes room.
        drop(advice.reading(third));
        assert!(advice.advise_next(&call, &mut tally));
        assert_eq!(stage(&advice, 3 * third), Some(Stage::Charged));
        assert!(
            !advice.advise_next(&call, &mut tally),
            "the oversized body was never taken"
        );
        assert_eq!(tally.bodies, 4);
    }

    /// A read starting on the body the adviser waits behind for budget wakes
    /// it, and the body behind that one then fits.
    #[test]
    fn a_read_starting_on_a_budget_blocked_body_wakes_the_adviser() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 4 * WILLNEED_WINDOW_BYTES);
        let call = crate::host::Call::detached();
        let mut tally = Tally::default();
        let big = WILLNEED_WINDOW_BYTES - 16 * MIB;
        advice.offer(0, big);
        advice.offer(WILLNEED_WINDOW_BYTES, 64 * MIB);
        advice.offer(2 * WILLNEED_WINDOW_BYTES, 8 * MIB);
        assert!(advice.advise_next(&call, &mut tally));
        assert!(
            !advice.advise_next(&call, &mut tally),
            "the second body does not fit"
        );
        let wakes = advice.wakes.load(SeqCst);
        let reading = advice.reading(WILLNEED_WINDOW_BYTES);
        assert_eq!(
            advice.wakes.load(SeqCst),
            wakes + 1,
            "the read woke the adviser"
        );
        assert!(advice.advise_next(&call, &mut tally));
        assert_eq!(
            stage(&advice, 2 * WILLNEED_WINDOW_BYTES),
            Some(Stage::Charged)
        );
        drop(reading);
    }

    /// Offers past the bodies it tracks are dropped and read on demand, as
    /// is every offer once the pool has ended, which also forgets the rest.
    #[test]
    fn offers_past_its_bound_or_its_end_are_dropped() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 64 * MIB);
        let bound = u64::try_from(BODY_ADVICE_BODIES).unwrap();
        for n in 0..=bound {
            advice.offer(n * 16, 8);
        }
        assert_eq!(
            advice.with_bodies(|bodies| bodies.by_offset.len()),
            BODY_ADVICE_BODIES
        );
        assert_eq!(advice.offers_dropped.load(SeqCst), 1);
        advice.close();
        assert_eq!(advice.with_bodies(|bodies| bodies.by_offset.len()), 0);
        advice.offer(MIB, 8);
        assert_eq!(stage(&advice, MIB), None);
        assert_eq!(advice.offers_dropped.load(SeqCst), 2);
    }

    /// A body offered again while tracked keeps its entry and charge, and a
    /// second read of a body being read is untracked, so neither loses the
    /// first one's charge.
    #[test]
    fn a_duplicate_offer_or_read_leaves_the_tracked_body_alone() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let mut tally = Tally::default();
        advice.offer(0, MIB);
        assert!(advice.advise_next(&call, &mut tally));
        advice.offer(0, MIB);
        assert_eq!(stage(&advice, 0), Some(Stage::Charged));
        let first = advice.reading(0);
        let second = advice.reading(0);
        assert!(!second.tracked);
        drop(second);
        assert_eq!(stage(&advice, 0), Some(Stage::Reading { charged: true }));
        assert_eq!(charged(&advice), MIB);
        drop(first);
        assert_eq!(charged(&advice), 0);
    }

    /// The advice is one-shot: a second start spawns nothing, and its guard
    /// ends nothing.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_second_start_does_nothing() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = unstarted(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let invocation: &crate::host::Recorder = &call;
        let _bound = bound("the twice-started adviser's scope did not end");
        crate::threads::scope(invocation, |scope| {
            let first = advice.start(scope, invocation);
            let second = advice.start(scope, invocation);
            assert_eq!(invocation.faults().adviser_spawns.load(SeqCst), 1);
            drop(second);
            assert!(
                advice.accepting.load(SeqCst),
                "the second guard ended nothing"
            );
            drop(first);
        });
    }

    /// Before its adviser starts the advice takes no offers and a read
    /// touches nothing; one whose pool has ended advises nothing.
    #[test]
    fn unstarted_or_ended_advice_takes_nothing() {
        let dir = pbfhogg_test_scratch::scratch();
        let unstarted = unstarted(dir.path(), 64 * MIB);
        unstarted.offer(0, MIB);
        assert_eq!(stage(&unstarted, 0), None);
        assert!(!unstarted.reading(0).tracked);

        let other = pbfhogg_test_scratch::scratch();
        let ended = advice(other.path(), 64 * MIB);
        ended.offer(0, MIB);
        ended.close();
        let call = crate::host::Call::detached();
        ended.run(&call);
        assert_eq!(stage(&ended, 0), None);
    }

    /// The test hang bound, armed over a scope a broken end would hang in
    /// its join.
    #[cfg(pbfhogg_test_hooks)]
    fn bound(label: &'static str) -> pbfhogg_test_scratch::HangBound {
        pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            label,
        )
    }

    /// Started in a scope, the adviser advises an offer, and its guard's drop
    /// ends it before the scope joins, at once or after it has parked:
    /// through `start`, as every pool runs it.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_started_adviser_advises_offers_and_ends_with_its_guard() {
        let dir = pbfhogg_test_scratch::scratch();
        let call = crate::host::Call::detached();
        let invocation: &crate::host::Recorder = &call;
        let faults = invocation.faults();

        let advice = unstarted(dir.path(), 64 * MIB);
        {
            let _bound = bound("the adviser did not end at once");
            crate::threads::scope(invocation, |scope| {
                drop(advice.start(scope, invocation));
            });
        }

        let advice = unstarted(dir.path(), 64 * MIB);
        {
            let _bound = bound("the adviser did not end with its guard");
            crate::threads::scope(invocation, |scope| {
                let guard = advice.start(scope, invocation);
                // Once it has parked it holds no lock, so the offer's
                // `try_lock` cannot meet it.
                assert!(
                    faults.wait_for(|| faults.body_advice_parks.load(SeqCst) > 0),
                    "the adviser never parked"
                );
                advice.offer(MIB, MIB);
                assert_eq!(advice.offers_dropped.load(SeqCst), 0, "the offer was taken");
                assert!(
                    faults.wait_for(|| faults.body_advice_calls.load(SeqCst) > 0
                        && stage(&advice, MIB) == Some(Stage::Charged)),
                    "the adviser did not advise the offer"
                );
                drop(guard);
            });
        }
        assert_eq!(stage(&advice, MIB), None, "the end forgot every body");
    }

    /// Advise a body of four calls on a thread held after its first call;
    /// `meanwhile` runs while it is held. Returns the calls issued.
    #[cfg(pbfhogg_test_hooks)]
    fn advise_held(meanwhile: impl FnOnce(&BodyAdvice, u64, &crate::host::Call)) -> u64 {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = advice(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let invocation: &crate::host::Recorder = &call;
        let faults = invocation.faults();
        faults.body_advice_hold_at_call.store(1, SeqCst);
        advice.offer(0, 4 * WILLNEED_CALL_BYTES);
        let mut late = 0;
        let Next::Body(offset, len) = advice.next_body(&mut late) else {
            panic!("the offered body is next");
        };
        let ((), ()) = crate::test_support::with_parked_thread(
            "the held adviser was not released",
            || advice.advise_body(offset, len, invocation, &mut Tally::default()),
            || faults.release_body_advice(),
            || {
                assert!(
                    faults.wait_for(|| faults.body_advice_calls.load(SeqCst) == 1),
                    "the adviser did not issue its first call"
                );
                meanwhile(&advice, offset, &call);
                faults.release_body_advice();
            },
        );
        faults.body_advice_calls.load(SeqCst)
    }

    /// A read that starts while its body is being advised stops the advice
    /// after the call in flight: no later call is issued for it.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_read_starting_during_advice_stops_the_rest_of_its_body() {
        let calls = advise_held(|advice, offset, _| drop(advice.reading(offset)));
        assert_eq!(calls, 1);
    }

    /// Cancellation during a body's advice stops it the same way.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn cancellation_during_advice_stops_the_rest_of_its_body() {
        let calls = advise_held(|_, _, call| {
            call.cancel();
        });
        assert_eq!(calls, 1);
    }

    /// A refused adviser leaves the advice closed: no offer is taken and no
    /// read touches its lock.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_refused_adviser_leaves_every_read_on_demand() {
        let dir = pbfhogg_test_scratch::scratch();
        let advice = unstarted(dir.path(), 64 * MIB);
        let call = crate::host::Call::detached();
        let invocation: &crate::host::Recorder = &call;
        invocation.faults().adviser_spawn_refuse_at.store(0, SeqCst);
        let _bound = bound("the refused adviser's scope did not end");
        crate::threads::scope(invocation, |scope| {
            let _guard = advice.start(scope, invocation);
            advice.offer(0, MIB);
            assert_eq!(stage(&advice, 0), None);
            assert!(!advice.reading(0).tracked);
        });
    }
}
