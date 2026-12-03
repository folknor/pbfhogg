//! Speculation for a frame walk in `FileReader`'s positional mode
//! (`read::positional_source`): helper threads that read ahead of the walk
//! so its exact reads find their bytes ready, without ever deciding,
//! reporting or completing anything the walk would not.
//!
//! The walk is a dependency chain - each header gives the next frame's
//! offset - so on a cold file it runs at one device latency per frame, and a
//! kept body read by the walk itself is one more. The helpers:
//!
//! - **Discovery** (one thread) walks the true header chain from the end of
//!   the walk's completed prefix, ahead of it, never more than
//!   the warmers' horizon past it (restarting there if the walk
//!   overtakes it). Its probes warm the header pages on buffered input and
//!   are kept in the probe cache on `O_DIRECT` input. For each data frame
//!   the caller's predicate authorizes, it prefetches the body: `WILLNEED`
//!   over the body's exact extent on buffered input, at most
//!   `POSITIONAL_ADVICE_BYTES` of them past the walk; on `O_DIRECT` input a
//!   job for a body reader.
//! - **Body readers** (`O_DIRECT` input only, `POSITIONAL_BODY_READERS`
//!   threads) read authorized bodies into the body cache, at most
//!   `POSITIONAL_BODY_FRAMES` and `POSITIONAL_BODY_BYTES` ahead, with at most
//!   `POSITIONAL_BODY_READ_BYTES` of payload being read at once (one body is
//!   always read, whatever its size).
//! - **Warmers** (`POSITIONAL_SPECULATORS` threads) claim windows ahead of
//!   discovery, find a frame start in each by its header's bytes and walk a
//!   throwaway chain from there. A window is sized from the frames discovery
//!   has walked, so a warmer takes about as long on any file. On buffered
//!   input their probes leave the header pages in the page cache, on
//!   `O_DIRECT` input they go to the probe cache; discovery's probes and the
//!   walk's find them there.
//!
//! Every helper is optional: a refused spawn ends the spawning, so it leaves
//! the helpers already started (none, if it was discovery), and a walk with
//! none reads the same bytes, only later. Nothing a helper reads is trusted
//! or published. The walk parses and decides every header from bytes of the
//! same open file; a helper's read of a range stands in only for the walk's
//! own read of exactly that range, and a failed helper read is dropped and
//! the walk reads the range itself, so an I/O fault that a helper's read
//! met and the walk's would not have (or the reverse) can change which read
//! fails, as under any read-ahead. The predicate authorizes reads only: it
//! may keep fewer bodies than the caller will read, never more, and a body
//! the walk then passes over cost a prefetch and nothing else.
//!
//! # What is read
//!
//! Discovery advises or reads only the exact extents of authorized bodies,
//! never a span it has not classified. Its probes and the warmers' seed
//! searches can touch rejected payloads incidentally (a 4 KiB probe spanning
//! a small payload, a bounded search, the page or folio granularity of the
//! kernel's reads, `O_DIRECT` alignment): the same touches as the walk's own.

use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
// The frontier's notification pairs a store with a load on two variables,
// so both sides use SeqCst (a waiter must not miss an advance).
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::blob::WireBlobHeader;
use super::frame::{Frames, HeaderFields};
use super::header_walker::{Positional, PreadSource};
use crate::tunables::{
    POSITIONAL_ADVICE_BYTES, POSITIONAL_ADVICE_FRAMES, POSITIONAL_BODY_BYTES,
    POSITIONAL_BODY_FRAMES, POSITIONAL_BODY_READ_BYTES, POSITIONAL_BODY_READERS,
    POSITIONAL_SEED_CHUNK_BYTES, POSITIONAL_SEED_SEARCH_BYTES, POSITIONAL_SEED_SEARCH_SHARE,
    POSITIONAL_SPECULATORS, POSITIONAL_WINDOW_BYTES, POSITIONAL_WINDOW_FRAMES,
    POSITIONAL_WINDOW_MIN_BYTES, POSITIONAL_WINDOW_SAMPLE_FRAMES,
};

// ---------------------------------------------------------------------------
// What the walk and its helpers share
// ---------------------------------------------------------------------------

/// What a walk in the positional mode hands its helpers
/// (`FileReader::speculation_seed`): the open file, its captured size, the
/// end of the walk's completed prefix, and the caches the walk consults on
/// `O_DIRECT` input.
pub(crate) struct Seed {
    pub(crate) file: Arc<File>,
    pub(crate) size: u64,
    pub(crate) frontier: Arc<Frontier>,
    pub(crate) direct_align: Option<usize>,
    pub(crate) caches: Arc<Caches>,
}

/// The end of the walk's completed prefix, which discovery waits on when it
/// is as far ahead as it may run. The walk advances it after every frame;
/// it notifies only while discovery waits, so an advance costs the walk an
/// atomic store and an atomic load otherwise.
pub(crate) struct Frontier {
    pos: AtomicU64,
    waiting: AtomicBool,
    lock: Mutex<FrontierWait>,
    moved: Condvar,
    /// Notified when a waiter parks, for a test to observe.
    #[cfg(test)]
    observer: Condvar,
}

/// What the frontier's lock guards: nothing but, in tests, who waits.
#[derive(Default)]
struct FrontierWait {
    #[cfg(test)]
    parked: crate::test_support::Parked,
}

impl Frontier {
    pub(crate) fn new(pos: u64) -> Self {
        Self {
            pos: AtomicU64::new(pos),
            waiting: AtomicBool::new(false),
            lock: Mutex::new(FrontierWait::default()),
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
        self.pos.store(pos, std::sync::atomic::Ordering::SeqCst);
        if self.waiting.load(std::sync::atomic::Ordering::SeqCst) {
            drop(self.lock.lock().unwrap_or_else(PoisonError::into_inner));
            self.moved.notify_all();
        }
    }

    /// Wait until the frontier is past `from` or `stopped` holds (the
    /// helpers' stop, which wakes this through [`Self::wake`]).
    fn wait_past(&self, from: u64, stopped: impl Fn() -> bool) {
        let mut guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.waiting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // loop-ends: the walk advancing past `from`, or a stop, notifies
        while self.pos.load(std::sync::atomic::Ordering::SeqCst) <= from && !stopped() {
            #[cfg(test)]
            guard.parked.enter(&self.observer);
            guard = self
                .moved
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            guard.parked.leave();
        }
        self.waiting
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    fn wake(&self) {
        drop(self.lock.lock().unwrap_or_else(PoisonError::into_inner));
        self.moved.notify_all();
    }
}

/// The bytes helpers read for the walk on `O_DIRECT` input, which bypasses
/// the page cache: what the page cache does for the walk on buffered input.
#[derive(Default)]
pub(crate) struct Caches {
    /// Set when the helpers stop: every wait on a cache wakes and gives up.
    stopped: AtomicBool,
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    pub(crate) probes: ProbeCache,
    pub(crate) bodies: BodyCache,
}

impl Caches {
    fn stop(&self) {
        self.stopped.store(true, Relaxed);
        self.bodies.wake();
    }
}

/// Header probes discovery and the warmers read on `O_DIRECT` input, kept
/// for the walk. Keyed by the exact request, offset and length, so a hit is
/// the bytes the walk's own read of that range would return from the same
/// open file. Bounded by `POSITIONAL_PROBE_CACHE_BYTES`; the walk's every
/// request moves a cutoff below which nothing is kept or accepted, so entries
/// it passed over (a warmer's false chain, a probe it read inside an earlier
/// probe) are dropped.
#[derive(Default)]
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) struct ProbeCache {
    entries: Mutex<ProbeEntries>,
}

#[derive(Default)]
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
struct ProbeEntries {
    cutoff: u64,
    held: u64,
    map: std::collections::BTreeMap<u64, Box<[u8]>>,
}

#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
impl ProbeCache {
    /// Keep `bytes`, read at `offset`, unless the walk is past it, it is
    /// held already or the cache is full.
    pub(crate) fn deposit(&self, offset: u64, bytes: &[u8]) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let len = bytes.len() as u64;
        if offset < entries.cutoff
            || entries.held.saturating_add(len) > crate::tunables::POSITIONAL_PROBE_CACHE_BYTES
            || entries.map.len() >= crate::tunables::POSITIONAL_PROBE_CACHE_ENTRIES
            || entries.map.contains_key(&offset)
        {
            return;
        }
        entries.held += len;
        entries.map.insert(offset, bytes.into());
    }

    /// A helper asks for `buf.len()` bytes at `offset`: fill `buf` from a
    /// read of exactly that range if one is held, leaving it for the walk.
    pub(crate) fn peek(&self, buf: &mut [u8], offset: u64) -> bool {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.map.get(&offset) {
            Some(bytes) if bytes.len() == buf.len() => {
                buf.copy_from_slice(bytes);
                true
            }
            _ => false,
        }
    }

    /// The walk asks for `buf.len()` bytes at `offset`: fill `buf` from a
    /// helper's read of exactly that range if one is held, and drop every
    /// entry below `offset` either way.
    pub(crate) fn take(&self, buf: &mut [u8], offset: u64) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entries = &mut *entries;
        if offset > entries.cutoff {
            entries.cutoff = offset;
            // Popped one at a time, which costs only what was passed.
            while let Some(first) = entries.map.first_entry() {
                if *first.key() >= offset {
                    break;
                }
                let passed = first.remove();
                entries.held = entries.held.saturating_sub(passed.len() as u64);
            }
        }
        match entries.map.get(&offset) {
            Some(bytes) if bytes.len() == buf.len() => {
                buf.copy_from_slice(bytes);
            }
            _ => return false,
        }
        if let Some(bytes) = entries.map.remove(&offset) {
            entries.held = entries.held.saturating_sub(bytes.len() as u64);
        }
        true
    }
}

/// Bodies read ahead of the walk on `O_DIRECT` input, each keyed by its
/// payload's start, and the body readers' queue: discovery reserves a body
/// (`Queued`), a reader claims it (`Reading`) and fills it (`Ready`), the walk
/// takes it, takes it over (a `Queued` one: the walk reads it itself), or
/// passes it. Every transition is under the one lock, so a body the walk took
/// over or passed is never read for it, and the cache is the whole queue,
/// bounded by `POSITIONAL_BODY_FRAMES` and `POSITIONAL_BODY_BYTES`. A body the
/// walk passes while it is being read stays charged until its read returns
/// (and is then dropped), so the byte bound covers every body the cache or a
/// reader has for it; a reader's aligned scratch and alignment padding are
/// not in it.
#[derive(Default)]
pub(crate) struct BodyCache {
    state: Mutex<BodyMap>,
    /// Room freed, or a body read: for discovery and the walk.
    changed: Condvar,
    /// A body to read, or none coming: for the body readers alone, so the
    /// walk passing a frame does not wake every idle one.
    work: Condvar,
    /// Notified when a reservation parks, for a test to observe.
    #[cfg(test)]
    observer: Condvar,
}

#[derive(Default)]
struct BodyMap {
    /// The end of the walk's completed prefix: nothing ending at or below it
    /// is kept or accepted.
    cutoff: u64,
    /// By payload start, entries changed only through this type's methods,
    /// which keep the two sums below. The walk is in here at every frame, so
    /// nothing it does scans the map.
    map: std::collections::BTreeMap<u64, Body>,
    /// The bytes of every entry, whatever its state: a body still being read
    /// for a frame the walk passed included, until its claim settles.
    held: u64,
    /// The bytes of the entries being read.
    reading: u64,
    /// No entry below this start is queued: bodies are reserved and claimed
    /// in file order.
    queued_from: u64,
    /// Waiters on `changed` and on `work`: a notification nobody waits for
    /// still costs a system call.
    waiters: usize,
    idle_readers: usize,
    /// Discovery will reserve nothing more: idle readers end.
    done: bool,
    /// Reservations parked on a full cache.
    #[cfg(test)]
    parked: crate::test_support::Parked,
    /// Walk takes parked on a body being read.
    #[cfg(test)]
    taking: crate::test_support::Parked,
    /// Body readers parked with nothing to read.
    #[cfg(test)]
    idle: crate::test_support::Parked,
}

enum Body {
    /// Authorized, its read not yet started.
    Queued(usize),
    /// Being read. `passed`: the walk went past it meanwhile, so its bytes
    /// are dropped when the read returns.
    Reading {
        len: usize,
        passed: bool,
    },
    Ready(Vec<u8>),
}

impl Body {
    fn len(&self) -> usize {
        match self {
            Body::Queued(len) | Body::Reading { len, .. } => *len,
            Body::Ready(bytes) => bytes.len(),
        }
    }
}

impl BodyMap {
    /// Queue the body of `len` bytes at `start`.
    fn queue(&mut self, start: u64, len: usize) {
        self.held += len as u64;
        self.map.insert(start, Body::Queued(len));
    }

    /// The queued body at `start` is being read now.
    fn begin(&mut self, start: u64, len: usize) {
        self.reading += len as u64;
        self.queued_from = start + 1;
        self.map.insert(start, Body::Reading { len, passed: false });
    }

    /// The body at `start`, being read, is ready: `bytes`.
    fn ready(&mut self, start: u64, bytes: Vec<u8>) {
        self.reading = self.reading.saturating_sub(bytes.len() as u64);
        self.map.insert(start, Body::Ready(bytes));
    }

    fn remove(&mut self, start: u64) -> Option<Body> {
        let body = self.map.remove(&start)?;
        let len = body.len() as u64;
        self.held = self.held.saturating_sub(len);
        if matches!(body, Body::Reading { .. }) {
            self.reading = self.reading.saturating_sub(len);
        }
        Some(body)
    }

    /// The bytes the cache holds.
    #[cfg(test)]
    fn held(&self) -> u64 {
        self.held
    }

    /// The first queued body in file order, its start and length.
    fn first_queued(&self) -> Option<(u64, usize)> {
        self.map
            .range(self.queued_from..)
            .find_map(|(&start, body)| match body {
                Body::Queued(len) => Some((start, *len)),
                Body::Reading { .. } | Body::Ready(_) => None,
            })
    }

    /// Whether a read of `len` bytes fits beside those in flight: one always
    /// does when none is.
    fn may_read(&self, len: usize) -> bool {
        self.reading == 0 || self.reading + len as u64 <= POSITIONAL_BODY_READ_BYTES
    }

    /// Whether a reader is parked and has something to do: the first queued
    /// body fits (a removed one may have held it back), or none is queued and
    /// none is coming.
    fn reader_wanted(&self) -> bool {
        self.idle_readers > 0
            && match self.first_queued() {
                Some((_, len)) => self.may_read(len),
                None => self.done,
            }
    }

    /// Advance the cutoff to `end` and retire what it passes: a queued or
    /// ready body is dropped; one being read is marked passed.
    fn retire(&mut self, end: u64) {
        if end <= self.cutoff {
            return;
        }
        self.cutoff = end;
        // Bodies do not overlap, so the first one past `end` is the last
        // looked at; one still being read stays, and is stepped over.
        let mut from = 0;
        while let Some((&start, body)) = self.map.range_mut(from..).next() {
            if start + body.len() as u64 > end {
                break;
            }
            if let Body::Reading { passed, .. } = body {
                *passed = true;
                from = start + 1;
            } else {
                self.remove(start);
            }
        }
    }
}

impl BodyCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, BodyMap> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        drop(self.lock());
        self.changed.notify_all();
        self.work.notify_all();
    }

    /// Bodies changed under `state`: wake whoever waits for that, and a
    /// reader if there is work for one.
    fn publish(&self, state: std::sync::MutexGuard<'_, BodyMap>) {
        let waiters = state.waiters > 0;
        let reader = state.reader_wanted();
        drop(state);
        if waiters {
            self.changed.notify_all();
        }
        if reader {
            self.work.notify_one();
        }
    }

    /// Wait for a change to the bodies.
    fn wait_changed<'a>(
        &'a self,
        mut state: std::sync::MutexGuard<'a, BodyMap>,
    ) -> std::sync::MutexGuard<'a, BodyMap> {
        state.waiters += 1;
        state = self
            .changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner);
        state.waiters -= 1;
        state
    }

    /// Reserve room for the body of `len` bytes at `start` and queue it,
    /// waiting while the cache is full; `false` when the helpers stopped or
    /// the walk is past it.
    fn reserve(&self, start: u64, len: usize, caches: &Caches) -> bool {
        let mut state = self.lock();
        // loop-ends: the walk taking, taking over or passing a body, a read
        // returning, or a stop notifies
        loop {
            if caches.stopped.load(Relaxed) || start + len as u64 <= state.cutoff {
                return false;
            }
            // One discovery walks one forward header chain. It reserves a
            // body only after passing its frame, and restarts only when the
            // walk has overtaken it, from the walk's completed prefix: every
            // body it reserved before ends at or below that point (it may
            // not be retired yet, the frontier advancing first), and the
            // next payload starts strictly after it. So an offset already
            // held has no meaning, and a claim names its entry by offset:
            // a second one is refused in release rather than replacing the
            // first.
            assert!(
                !state.map.contains_key(&start),
                "body cache: offset {start} reserved twice"
            );
            let fits = state.map.is_empty()
                || (state.map.len() < POSITIONAL_BODY_FRAMES
                    && state.held + len as u64 <= POSITIONAL_BODY_BYTES);
            if fits {
                state.queue(start, len);
                let wake = state.reader_wanted();
                drop(state);
                if wake {
                    self.work.notify_one();
                }
                return true;
            }
            #[cfg(test)]
            state.parked.enter(&self.observer);
            state = self.wait_changed(state);
            #[cfg(test)]
            state.parked.leave();
        }
    }

    /// Discovery reserves nothing more.
    fn finish(&self) {
        self.lock().done = true;
        self.work.notify_all();
    }

    /// A body reader's next body: the first queued one, now `Reading` and
    /// owned by the returned claim; waits for one; `None` once discovery is
    /// done and none is queued, or the helpers stopped.
    fn next_job(&self, caches: &Caches) -> Option<Claim<'_>> {
        let mut state = self.lock();
        // loop-ends: a reservation, a read returning, discovery finishing, or
        // a stop notifies `work`
        loop {
            if caches.stopped.load(Relaxed) {
                return None;
            }
            if let Some((start, len)) = state.first_queued() {
                // In file order: one that does not fit yet holds the later
                // ones, and a read returning wakes a reader for it.
                if state.may_read(len) {
                    state.begin(start, len);
                    // The next one may fit as well: hand on the wake, one
                    // reader at a time.
                    if state.reader_wanted() {
                        self.work.notify_one();
                    }
                    return Some(Claim {
                        bodies: self,
                        start,
                        len,
                        settled: false,
                    });
                }
            } else if state.done {
                // Pass the end on to any reader still asleep.
                self.work.notify_one();
                return None;
            }
            #[cfg(test)]
            state.idle.enter(&self.observer);
            state.idle_readers += 1;
            state = self
                .work
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            state.idle_readers -= 1;
            #[cfg(test)]
            state.idle.leave();
        }
    }

    /// Settle the `Reading` body at `start`: read (`Some`) or failed
    /// (`None`). A failure is dropped, and the walk reads the body itself; a
    /// body the walk passed meanwhile is dropped too. Only a `Reading` entry
    /// is touched, so settling one twice, or settling where no read is in
    /// flight, changes nothing.
    fn settle(&self, start: u64, read: Option<Vec<u8>>) {
        let mut state = self.lock();
        let Some(&Body::Reading { len, passed }) = state.map.get(&start) else {
            return;
        };
        match read {
            Some(bytes) if !passed && bytes.len() == len => state.ready(start, bytes),
            _ => {
                state.remove(start);
            }
        }
        self.publish(state);
    }

    /// The walk completed a frame ending at `end`: retire what it passed.
    pub(crate) fn retire(&self, end: u64) {
        let mut state = self.lock();
        if end <= state.cutoff {
            return;
        }
        state.retire(end);
        self.publish(state);
    }

    /// The walk reads the whole body of `len` bytes at `start`: the body
    /// read for it, moved out, waiting for one being read; otherwise the
    /// walk reads it itself, and the outcome says why (a queued one is taken
    /// over: no reader reads it). Also the time spent waiting on a body in
    /// flight, whatever the outcome.
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    pub(crate) fn take_whole(&self, start: u64, len: usize, caches: &Caches) -> (Taken, u64) {
        let mut state = self.lock();
        let mut waited: Option<crate::counters::Stopwatch> = None;
        // loop-ends: a body reader completing, or a stop, notifies
        let taken = loop {
            match state.map.get(&start) {
                Some(body) if body.len() != len => break Taken::Absent,
                Some(Body::Reading { .. }) if !caches.stopped.load(Relaxed) => {
                    waited.get_or_insert_with(crate::counters::Stopwatch::start);
                    #[cfg(test)]
                    state.taking.enter(&self.observer);
                    state = self.wait_changed(state);
                    #[cfg(test)]
                    state.taking.leave();
                }
                // The helpers are stopping with this read in flight: it stays
                // held until its claim settles, marked passed below.
                Some(Body::Reading { .. }) => break Taken::Stopped,
                Some(_) => match state.remove(start) {
                    Some(Body::Ready(bytes)) => break Taken::Body(bytes),
                    Some(_) => break Taken::Unclaimed,
                    None => break Taken::Absent,
                },
                // Gone while the walk waited: the read failed.
                None if waited.is_some() => break Taken::Failed,
                None => break Taken::Absent,
            }
        };
        state.retire(start + len as u64);
        self.publish(state);
        (taken, waited.map_or(0, |w| w.elapsed_ns()))
    }
}

/// How [`BodyCache::take_whole`] served the walk's body.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) enum Taken {
    /// A body reader's read, moved in.
    Body(Vec<u8>),
    /// None held for it (never authorized, never reserved, or of another
    /// length): the walk reads it.
    Absent,
    /// Queued and not yet claimed: taken over, the walk reads it.
    Unclaimed,
    /// Its read failed while the walk waited: the walk reads it.
    Failed,
    /// The helpers stopped with its read in flight: the walk reads it.
    Stopped,
}

#[cfg(test)]
impl Taken {
    fn body(self) -> Option<Vec<u8>> {
        match self {
            Taken::Body(bytes) => Some(bytes),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Starting and stopping the helpers
// ---------------------------------------------------------------------------

/// What every helper of one walk shares.
struct Shared<'a> {
    seed: Seed,
    /// Set when the helpers stop; every wait below wakes on it.
    stop: AtomicBool,
    /// Where discovery's next frame starts: warmers claim windows ahead of
    /// it and abandon what it has passed.
    discovery: AtomicU64,
    windows: Windows,
    invocation: &'a crate::host::Recorder,
}

impl Shared<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.seed.caches.stop();
        self.seed.frontier.wake();
        self.windows.wake();
    }
}

/// Stops a walk's helpers when dropped, on return and on unwind alike:
/// before the scope they run in joins them.
pub(crate) struct Helpers<'a> {
    shared: Arc<Shared<'a>>,
}

impl Drop for Helpers<'_> {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

/// How discovery prefetches the bodies the caller authorizes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Prefetch {
    /// Not at all: header speculation only.
    Headers,
    /// `WILLNEED` over each body's exact extent (buffered input).
    Advise,
    /// Reserve it in the body cache for the body readers (`O_DIRECT`).
    Read,
}

/// Discovery's end, when discovery never started.
fn shared_finish(helpers: &Helpers<'_>) {
    helpers.shared.seed.caches.bodies.finish();
}

/// Tells the body readers discovery reserves nothing more, and warmers still
/// waiting for a frame size that none is coming, on every way it ends,
/// unwinding included.
struct FinishOnExit<'a, 'b>(&'a Shared<'b>);

impl Drop for FinishOnExit<'_, '_> {
    fn drop(&mut self) {
        self.0.seed.caches.bodies.finish();
        self.0.windows.finish();
    }
}

/// Run `body` with helpers for the walk `seed` came from (none when `seed`
/// is `None`: a reader that did not enter the positional mode), stopped and
/// joined when `body` returns or unwinds. For a serial walk that owns no
/// scope of its own. `warmers` caps the cache warmers.
pub(crate) fn with_speculation<T, A>(
    seed: Option<Seed>,
    authorize: Option<&A>,
    warmers: usize,
    invocation: &crate::host::Recorder,
    body: impl FnOnce() -> T,
) -> T
where
    A: Fn(&WireBlobHeader) -> bool + Sync,
{
    let Some(seed) = seed else {
        return body();
    };
    crate::threads::scope(invocation, |scope| {
        let helpers = speculate_with(scope, seed, authorize, warmers, invocation);
        let result = body();
        drop(helpers);
        result
    })
}

/// Start the helpers of the walk `seed` came from, in `scope`, every one
/// optional. `authorize` says which data frames' bodies discovery may
/// prefetch; `None` prefetches none (headers only). The returned guard stops
/// them; drop it before the scope ends.
pub(crate) fn speculate<'w, 'scope, 'env, 'a, A>(
    scope: &'w crate::threads::Scope<'w, 'scope, 'env>,
    seed: Seed,
    authorize: Option<&'a A>,
    invocation: &'a crate::host::Recorder,
) -> Helpers<'a>
where
    'a: 'scope,
    A: Fn(&WireBlobHeader) -> bool + Sync,
{
    speculate_with(scope, seed, authorize, POSITIONAL_SPECULATORS, invocation)
}

/// [`speculate`] with at most `max_warmers` cache warmers.
pub(crate) fn speculate_with<'w, 'scope, 'env, 'a, A>(
    scope: &'w crate::threads::Scope<'w, 'scope, 'env>,
    seed: Seed,
    authorize: Option<&'a A>,
    max_warmers: usize,
    invocation: &'a crate::host::Recorder,
) -> Helpers<'a>
where
    'a: 'scope,
    A: Fn(&WireBlobHeader) -> bool + Sync,
{
    let start = seed.frontier.load();
    let size = seed.size;
    let direct = seed.direct_align.is_some();
    let shared = Arc::new(Shared {
        seed,
        stop: AtomicBool::new(false),
        discovery: AtomicU64::new(start),
        windows: Windows::new(start, size, invocation),
        invocation,
    });
    let helpers = Helpers {
        shared: Arc::clone(&shared),
    };
    // On O_DIRECT input one body reader starts first, so discovery knows
    // whether anyone will read the bodies it would reserve: with none it
    // walks headers only. The others start after discovery, alternating with
    // the warmers, so a host that refuses threads partway keeps some of each.
    // They take their work from the body cache.
    let spawn_reader = || {
        let shared = Arc::clone(&shared);
        scope.spawn_optional(move || body_reader(&shared)).is_ok()
    };
    let reads_bodies = direct && authorize.is_some() && spawn_reader();
    let mode = match (authorize, direct) {
        (None, _) => Prefetch::Headers,
        (Some(_), false) => Prefetch::Advise,
        (Some(_), true) if reads_bodies => Prefetch::Read,
        (Some(_), true) => Prefetch::Headers,
    };
    {
        let shared = Arc::clone(&shared);
        if scope
            .spawn_optional(move || discover(&shared, authorize, mode))
            .is_err()
        {
            // No discovery, so nothing will be reserved: the readers end.
            shared_finish(&helpers);
            return helpers;
        }
    }
    // At most one warmer per smallest window past the one the walk starts in
    // (the windows are sized later), and at most `max_warmers`, so a short
    // input does not spawn the whole set.
    let windows = size
        .saturating_sub(start.saturating_add(POSITIONAL_WINDOW_MIN_BYTES))
        .div_ceil(POSITIONAL_WINDOW_MIN_BYTES);
    let warmers = usize::try_from(windows).map_or(max_warmers, |windows| windows.min(max_warmers));
    let readers = if reads_bodies {
        POSITIONAL_BODY_READERS - 1
    } else {
        0
    };
    // Alternately, until one is refused.
    for i in 0..warmers.max(readers) {
        let warmer = i >= warmers || {
            let shared = Arc::clone(&shared);
            scope.spawn_optional(move || warm_windows(&shared)).is_ok()
        };
        if !warmer || (i < readers && !spawn_reader()) {
            break;
        }
    }
    helpers
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Discovery: walk the true chain ahead of the walk, prefetching authorized
/// bodies, until the input ends, a header fails (the walk will meet it
/// itself) or the helpers stop.
fn discover<A>(shared: &Shared<'_>, authorize: Option<&A>, mode: Prefetch)
where
    A: Fn(&WireBlobHeader) -> bool + Sync,
{
    let _finish = FinishOnExit(shared);
    let authorize = authorize.filter(|_| mode != Prefetch::Headers);
    #[cfg(feature = "linux-direct-io")]
    if let Some(align) = shared.seed.direct_align {
        // This thread's own transport, depositing its probes for the walk.
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "discovery's own transport, made and used on its thread only"
        )]
        let transport = Arc::new(Recording {
            inner: crate::read::direct_positional::DirectPositional::shared(
                Arc::clone(&shared.seed.file),
                align,
                shared.invocation,
            ),
            probes: &shared.seed.caches.probes,
        });
        return discover_over(shared, &transport, authorize, mode);
    }
    discover_over(shared, &shared.seed.file, authorize, mode);
}

fn discover_over<P, A>(
    shared: &Shared<'_>,
    transport: &Arc<P>,
    authorize: Option<&A>,
    mode: Prefetch,
) where
    P: Positional,
    A: Fn(&WireBlobHeader) -> bool + Sync,
{
    let fields = HeaderFields {
        tagdata: authorize.is_some(),
        indexdata: authorize.is_some(),
        waymembers: false,
    };
    let frontier = &shared.seed.frontier;
    let mut advised = Advised::default();
    let mut frames = FrameMean::default();
    // loop-ends: each pass walks from the walk's frontier until the walk
    // overtakes it (a restart), or the input ends, a header fails or a stop
    'restart: loop {
        let start = frontier.load();
        let source = PreadSource::probing_from(
            Arc::clone(transport),
            shared.seed.size,
            start,
            crate::host::Invocation::new(),
        );
        let mut walk = Frames::new(source, Some(start), fields);
        // loop-ends: each pass takes one header step; as above
        loop {
            if shared.stopped() {
                return;
            }
            let Some(pos) = walk.position() else { return };
            let done = frontier.load();
            if pos < done {
                // The walk overtook discovery: go on from where it stands.
                continue 'restart;
            }
            shared.discovery.store(pos, Relaxed);
            let horizon = shared.windows.advanced(pos, done, None);
            if pos >= done.saturating_add(horizon) {
                frontier.wait_past(done, || shared.stopped());
                continue;
            }
            let header = match walk.next_header() {
                Ok(Some(header)) => header,
                Ok(None) | Err(_) => return,
            };
            #[cfg(pbfhogg_test_hooks)]
            shared.invocation.faults().on_positional_discovery_step();
            let payload_start = pos + header.payload_offset() as u64;
            let len = header.data_size;
            let data = matches!(header.header.blob_type, super::blob::BlobKind::OsmData);
            let wanted = data && authorize.is_some_and(|authorize| authorize(&header.header));
            if walk.skip_payload().is_err() {
                return;
            }
            // Before any wait for room to prefetch the body, so a full budget
            // does not delay the warmers.
            if data && let Some(mean) = frames.add(payload_start + len as u64 - pos) {
                shared.windows.advanced(pos, done, Some(mean));
                #[cfg(pbfhogg_test_hooks)]
                shared.invocation.faults().on_positional_sized();
            }
            if !wanted {
                continue;
            }
            let end = payload_start + len as u64;
            match mode {
                Prefetch::Headers => {}
                Prefetch::Read => {
                    // O_DIRECT: a body reader reads it into the body cache,
                    // which bounds what is held and queued.
                    if !shared
                        .seed
                        .caches
                        .bodies
                        .reserve(payload_start, len, &shared.seed.caches)
                        && shared.stopped()
                    {
                        return;
                    }
                }
                Prefetch::Advise => {
                    if !advised.advise(shared, payload_start, end) {
                        return;
                    }
                }
            }
        }
    }
}

/// The advice discovery issued on buffered input over bodies the walk has
/// not passed, by end of the advised prefix and its length: an issued-advice
/// budget, counting the bytes passed to advice calls (`fadvise::will_need`),
/// whether or not a call succeeded.
#[derive(Default)]
struct Advised {
    ahead: std::collections::VecDeque<(u64, u64)>,
    bytes: u64,
}

impl Advised {
    /// Forget what the walk has passed.
    fn reap(&mut self, done: u64) {
        while self.ahead.front().is_some_and(|&(end, _)| end <= done) {
            if let Some((_, len)) = self.ahead.pop_front() {
                self.bytes = self.bytes.checked_sub(len).unwrap_or_else(|| {
                    panic!(
                        "advice budget underflow: {len} bytes reaped from {}",
                        self.bytes
                    )
                });
            }
        }
    }

    /// Advise `WILLNEED` over the body `[start, end)`, the kernel then
    /// reading it into the page cache, once the bytes advice can be issued
    /// for and an entry fit the advice bounds (one body always fits an empty
    /// queue): waits for the walk meanwhile, and drops the body unadvised if
    /// the walk passes it first. A body no advice can be issued for (off
    /// Linux, past the file's end) is passed at once and charges nothing; a
    /// body crossing the end is admitted and charged for its issuable prefix
    /// only. `false` when the helpers stopped.
    fn advise(&mut self, shared: &Shared<'_>, start: u64, end: u64) -> bool {
        let frontier = &shared.seed.frontier;
        // Checked once: the budget waits on, and the advice is issued over,
        // exactly this extent.
        let Some(extent) =
            crate::fadvise::WillNeedExtent::of(&shared.seed.file, start, end - start)
        else {
            return !shared.stopped();
        };
        let len = extent.len();
        let end = start + len;
        // loop-ends: the walk advancing, or a stop, ends each wait
        loop {
            let done = frontier.load();
            self.reap(done);
            if shared.stopped() {
                return false;
            }
            if end <= done {
                return true;
            }
            let fits = self.ahead.is_empty()
                || (self.ahead.len() < POSITIONAL_ADVICE_FRAMES
                    && self.bytes + len <= POSITIONAL_ADVICE_BYTES);
            if fits {
                break;
            }
            frontier.wait_past(done, || shared.stopped());
        }
        let issued = crate::fadvise::will_need_extent(&shared.seed.file, extent, shared.invocation);
        if issued > 0 {
            self.ahead.push_back((start + issued, issued));
            self.bytes += issued;
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Body readers (O_DIRECT)
// ---------------------------------------------------------------------------

fn body_reader(shared: &Shared<'_>) {
    #[cfg(feature = "linux-direct-io")]
    let Some(align) = shared.seed.direct_align else {
        return;
    };
    #[cfg(feature = "linux-direct-io")]
    let mut scratch = crate::read::direct_positional::AlignedScratch::new(align);
    let bodies = &shared.seed.caches.bodies;
    // loop-ends: each pass reads one body; discovery finishing with nothing
    // queued, or a stop, ends it
    while let Some(claim) = bodies.next_job(&shared.seed.caches) {
        #[cfg_attr(not(feature = "linux-direct-io"), allow(unused_mut))]
        let mut body = Vec::with_capacity(claim.len);
        #[cfg(feature = "linux-direct-io")]
        let read = {
            use std::os::unix::fs::FileExt as _;
            let file = &*shared.seed.file;
            let began = std::time::Instant::now();
            let read = crate::read::direct_positional::read_aligned_in(
                claim.len,
                claim.start,
                &mut scratch,
                |dst, at| file.read_at(dst, at),
            )
            .map(|bytes| body.extend_from_slice(bytes));
            shared
                .invocation
                .metrics()
                .pipeline
                .positional_direct_body_wait_ns
                .fetch_add(
                    u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX),
                    Relaxed,
                );
            // A large body must not pin its aligned span here.
            scratch.release_outlier(shared.invocation);
            read
        };
        #[cfg(not(feature = "linux-direct-io"))]
        let read: std::io::Result<()> = Err(std::io::ErrorKind::Unsupported.into());
        claim.complete(read.ok().map(|()| body)); // ok-deliberate: a failed prefetch is the walk's to read
    }
}

/// A body reader's claim on one `Reading` body ([`BodyCache::next_job`]):
/// settled by [`Self::complete`], or failed when dropped unsettled,
/// unwinding included (the walk then reads the body itself), so the walk
/// never waits on a read nobody will finish. Settling touches only a
/// `Reading` entry, so the drop after an interrupted completion cannot
/// discard a body that completion already made ready.
struct Claim<'a> {
    bodies: &'a BodyCache,
    start: u64,
    len: usize,
    settled: bool,
}

impl Claim<'_> {
    /// The read's result: the body's bytes, or `None` when it failed.
    fn complete(mut self, read: Option<Vec<u8>>) {
        self.bodies.settle(self.start, read);
        self.settled = true;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.bodies.settle(self.start, None);
        }
    }
}

// ---------------------------------------------------------------------------
// Warmers
// ---------------------------------------------------------------------------

/// A running mean of the data frames discovery walks, in bytes: the plain
/// mean of the first `POSITIONAL_WINDOW_SAMPLE_FRAMES`, then each later frame
/// weighted one part in as many.
#[derive(Default)]
struct FrameMean {
    frames: u64,
    /// The sum of the sample while it fills, the mean afterwards.
    bytes: u64,
}

impl FrameMean {
    /// Add a frame; the mean, once the sample is full.
    fn add(&mut self, frame: u64) -> Option<u64> {
        const SAMPLE: u64 = POSITIONAL_WINDOW_SAMPLE_FRAMES;
        if self.frames < SAMPLE {
            self.frames += 1;
            self.bytes += frame;
            if self.frames < SAMPLE {
                return None;
            }
            self.bytes /= SAMPLE;
        } else {
            self.bytes = self.bytes - self.bytes / SAMPLE + frame / SAMPLE;
        }
        Some(self.bytes)
    }
}

/// The warmers' windows: a monotonic claim cursor, so a window once claimed
/// is never claimed again, at most `POSITIONAL_SPECULATORS` windows ahead of
/// discovery. Each window is sized when claimed, from the frames discovery
/// has walked ([`WindowState::width`]).
struct Windows {
    /// Where the walk started.
    start: u64,
    end: u64,
    state: Mutex<WindowState>,
    moved: Condvar,
    /// The walk's own invocation, whose fault plan observes claim waits.
    #[cfg(pbfhogg_test_hooks)]
    invocation: crate::host::Invocation,
}

/// Everything a claim's eligibility depends on but the walk's own frontier,
/// under the claims' lock, which discovery takes once or twice a frame.
struct WindowState {
    /// The next window's start; the walk's start until the first claim moves
    /// it past the window discovery walks itself.
    next: u64,
    /// The mean data frame discovery has walked, in bytes; 0 until sampled.
    frame_bytes: u64,
    /// Where discovery stands.
    frontier: u64,
    /// The widest window there has been: what the horizon is counted in, so
    /// it does not fall behind windows claimed before the frames shrank.
    widest: u64,
    /// Claims parked on `moved`.
    parked: usize,
    /// Discovery ended: no window is claimed after it.
    done: bool,
}

impl WindowState {
    /// The size of a window claimed now, `None` until discovery has sampled
    /// the frame size.
    fn width(&self) -> Option<u64> {
        (self.frame_bytes > 0).then(|| {
            self.frame_bytes
                .saturating_mul(POSITIONAL_WINDOW_FRAMES)
                .clamp(POSITIONAL_WINDOW_MIN_BYTES, POSITIONAL_WINDOW_BYTES)
        })
    }

    /// How far past the walk's completed prefix a frame or a window may
    /// start: the warmers' reach past discovery and the window discovery
    /// stands in, at the widest width so far, and at the largest until the
    /// size is known.
    fn horizon(&self) -> u64 {
        let width = if self.frame_bytes > 0 {
            self.widest
        } else {
            POSITIONAL_WINDOW_BYTES
        };
        width.saturating_mul(POSITIONAL_SPECULATORS as u64 + 1)
    }

    /// Move the cursor past what is discovery's own: the window the walk
    /// starts in, and the windows discovery has passed, at `width`.
    fn skip_passed(&mut self, start: u64, width: u64) {
        if self.next == start {
            self.next = start.saturating_add(width);
        }
        let passed = self.frontier.saturating_sub(self.next) / width;
        self.next = self.next.saturating_add(passed * width);
    }

    /// Whether the next window may be claimed, at `width`: in reach of
    /// discovery, and within the horizon from the walk's completed prefix,
    /// which ends at `walk`.
    fn in_reach(&self, width: u64, walk: u64) -> bool {
        let lookahead = width.saturating_mul(POSITIONAL_SPECULATORS as u64);
        self.next < self.frontier.saturating_add(lookahead)
            && self.next < walk.saturating_add(self.horizon())
    }
}

impl Windows {
    fn new(start: u64, end: u64, invocation: &crate::host::Recorder) -> Self {
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
        Self {
            start,
            end,
            state: Mutex::new(WindowState {
                next: start,
                frame_bytes: 0,
                frontier: start,
                widest: 0,
                parked: 0,
                done: false,
            }),
            moved: Condvar::new(),
            #[cfg(pbfhogg_test_hooks)]
            invocation: invocation.handle().clone(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WindowState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Discovery ended: waiting warmers give up.
    fn finish(&self) {
        self.lock().done = true;
        self.moved.notify_all();
    }

    /// The next window `[start, end)` for a warmer, waiting until discovery
    /// has sampled the frame size and while every window in reach is claimed;
    /// `None` once the file or the helpers are done.
    fn claim(&self, shared: &Shared<'_>) -> Option<(u64, u64)> {
        let mut state = self.lock();
        // loop-ends: the frame size arriving, a window coming in reach,
        // discovery ending, or a stop notifies `moved`
        loop {
            if shared.stopped() || state.done || state.next >= self.end {
                // Pass the end on to any claim still parked.
                self.moved.notify_one();
                return None;
            }
            if let Some(width) = state.width() {
                state.skip_passed(self.start, width);
                if state.next >= self.end {
                    // Pass the end on to any claim still parked.
                    self.moved.notify_one();
                    return None;
                }
                let walk = shared.seed.frontier.load();
                if state.in_reach(width, walk) {
                    let start = state.next;
                    state.next = start.saturating_add(width);
                    let claimed = (start, state.next.min(self.end));
                    // The next one may be in reach too: hand on the wake, one
                    // claim at a time.
                    let wake =
                        state.parked > 0 && (state.next >= self.end || state.in_reach(width, walk));
                    drop(state);
                    if wake {
                        self.moved.notify_one();
                    }
                    return Some(claimed);
                }
            }
            #[cfg(pbfhogg_test_hooks)]
            self.invocation.faults().on_positional_claim_wait();
            state.parked += 1;
            state = self
                .moved
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            state.parked -= 1;
        }
    }

    /// Discovery stands at `frontier`, the walk's completed prefix ends at
    /// `walk` and, when `mean` is given, the mean data frame is that many
    /// bytes: wake the parked claims if the next window is in reach now.
    /// Discovery says so at every frame, so it relays the walk's progress to
    /// a claim the horizon holds; while it waits for room itself, that wake
    /// comes when it goes on. Returns how far past `walk` it may run.
    fn advanced(&self, frontier: u64, walk: u64, mean: Option<u64>) -> u64 {
        let mut state = self.lock();
        state.frontier = frontier;
        if let Some(mean) = mean {
            state.frame_bytes = mean.max(1);
        }
        let mut wake = false;
        if let Some(width) = state.width() {
            state.widest = state.widest.max(width);
            state.skip_passed(self.start, width);
            wake = state.parked > 0 && (state.next >= self.end || state.in_reach(width, walk));
        }
        let horizon = state.horizon();
        drop(state);
        if wake {
            // One: a claim that succeeds wakes the next.
            self.moved.notify_one();
        }
        horizon
    }

    fn wake(&self) {
        drop(self.lock());
        self.moved.notify_all();
    }
}

/// A helper's transport on `O_DIRECT` input: every successful exact read is
/// deposited for the walk. Those are probes and the header continuations
/// past them, each under the 64 KiB a header length may declare; the seed
/// search's chunks go through `read_upto` and are not kept. A continuation
/// is most of a planet frame's header, so keeping only probe-sized reads
/// left the walk reading about 30,000 of them itself.
#[cfg(feature = "linux-direct-io")]
struct Recording<'a> {
    inner: crate::read::direct_positional::DirectPositional,
    probes: &'a ProbeCache,
}

#[cfg(feature = "linux-direct-io")]
impl Positional for Recording<'_> {
    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        // What another helper read: discovery walks the headers the warmers
        // fetched, as it does through the page cache on buffered input.
        if self.probes.peek(buf, offset) {
            return Ok(());
        }
        self.inner.pread_exact(buf, offset)?;
        self.probes.deposit(offset, buf);
        Ok(())
    }

    fn read_cached(&self, buf: &mut [u8], offset: u64) -> super::header_walker::Cached {
        self.inner.read_cached(buf, offset)
    }

    fn read_upto(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        self.inner.read_upto(buf, offset)
    }

    fn will_need(&self, offset: u64, len: u64, invocation: &crate::host::Invocation) -> u64 {
        self.inner.will_need(offset, len, invocation)
    }

    fn read_into<'b>(
        &self,
        buf: &'b mut crate::read::read_buf::ReadBuf,
        offset: u64,
        len: usize,
    ) -> std::io::Result<&'b [u8]> {
        self.inner.read_into(buf, offset, len)
    }
}

/// The bytes a data frame's `BlobHeader` starts with: field 1 (`type`),
/// length 7, `OSMData`. Every writer puts the type first; a header that
/// does not is only never warmed.
const DATA_HEADER_START: &[u8] = b"\x0a\x07OSMData";

/// The bytes of a length prefix followed by [`DATA_HEADER_START`].
const SEED_LEN: usize = 4 + DATA_HEADER_START.len();

/// A warmer: on buffered input its probes warm the page cache discovery
/// reads through; on `O_DIRECT` input, which bypasses it, they are kept in
/// the probe cache.
fn warm_windows(shared: &Shared<'_>) {
    #[cfg(feature = "linux-direct-io")]
    if let Some(align) = shared.seed.direct_align {
        // This thread's own transport: `DirectPositional` stays on the
        // thread that made it.
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "a warmer's own transport, made and used on its thread only"
        )]
        let transport = Arc::new(Recording {
            inner: crate::read::direct_positional::DirectPositional::shared(
                Arc::clone(&shared.seed.file),
                align,
                shared.invocation,
            ),
            probes: &shared.seed.caches.probes,
        });
        return warm_windows_over(shared, &transport);
    }
    warm_windows_over(shared, &shared.seed.file);
}

fn warm_windows_over<P: Positional>(shared: &Shared<'_>, transport: &Arc<P>) {
    let mut chunk = vec![0_u8; POSITIONAL_SEED_CHUNK_BYTES];
    let counted = &shared
        .invocation
        .metrics()
        .pipeline
        .positional_seed_search_bytes;
    let give_up = |at: u64| shared.stopped() || shared.discovery.load(Relaxed) >= at;
    while let Some((start, end)) = shared.windows.claim(shared) {
        let window = SeedWindow {
            start,
            end,
            search: seed_search(end - start),
            file_size: shared.seed.size,
        };
        if let Some(seed) = seed(&**transport, window, &mut chunk, counted, give_up) {
            warm(shared, transport, seed, end);
        }
    }
}

/// How far into a window of `width` bytes a warmer searches for a frame
/// start.
fn seed_search(width: u64) -> u64 {
    POSITIONAL_SEED_SEARCH_BYTES
        .min((width / POSITIONAL_SEED_SEARCH_SHARE).max(POSITIONAL_SEED_CHUNK_BYTES as u64))
}

/// The window [`seed`] searches, `[start, end)`, in a file of `file_size`
/// bytes.
#[derive(Clone, Copy)]
struct SeedWindow {
    start: u64,
    end: u64,
    /// How far into the window to search.
    search: u64,
    file_size: u64,
}

/// A plausible frame start in the first `window.search` bytes of
/// the window: a 4-byte length prefix whose value a header could have,
/// followed by [`DATA_HEADER_START`]. Candidates start below that limit;
/// the reads, `chunk`'s length at a time and counted into `counted`, stop at
/// the limit plus one candidate's bytes, and at the file. `give_up(at)`,
/// asked before each read at `at`, ends the search (a stop, or discovery
/// having reached `at`).
fn seed<P: Positional + ?Sized>(
    file: &P,
    window: SeedWindow,
    chunk: &mut [u8],
    counted: &AtomicU64,
    give_up: impl Fn(u64) -> bool,
) -> Option<u64> {
    let SeedWindow {
        start,
        end,
        search,
        file_size,
    } = window;
    let limit = start.saturating_add(search).min(end);
    let read_end = limit.saturating_add(SEED_LEN as u64).min(file_size);
    let mut at = start;
    // loop-ends: each pass reads one chunk forward, bounded by `read_end`
    while at < limit {
        if give_up(at) {
            return None;
        }
        let want = usize::try_from(read_end.saturating_sub(at))
            .unwrap_or(usize::MAX)
            .min(chunk.len());
        if want < SEED_LEN {
            return None;
        }
        // Up to `want`, short only where the file ends (on `O_DIRECT`
        // input, aligned reads through the warmer's own scratch).
        let Ok(got) = file.read_upto(&mut chunk[..want], at) else {
            return None;
        };
        counted.fetch_add(got as u64, Relaxed);
        let buf = &chunk[..got];
        if let Some(found) = find_seed(buf) {
            let candidate = at + found as u64;
            return (candidate < limit).then_some(candidate);
        }
        if got < want {
            return None;
        }
        // Step back so a candidate split across two reads is found in the
        // next.
        at += (got - SEED_LEN + 1) as u64;
    }
    None
}

/// The offset in `buf` of the first plausible frame start (see [`seed`]).
fn find_seed(buf: &[u8]) -> Option<usize> {
    if buf.len() < SEED_LEN {
        return None;
    }
    (0..=buf.len() - SEED_LEN).find(|&i| {
        buf[i + 4..i + SEED_LEN] == *DATA_HEADER_START && {
            let len = u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
            len > 0 && u64::from(len) < crate::blob::MAX_BLOB_HEADER_SIZE
        }
    })
}

/// Walk a throwaway chain from `seed` to `end` over `transport`, so the
/// headers it probes are cached (in the page cache, or in the probe cache
/// on `O_DIRECT` input) when discovery reaches them. Every failure only
/// ends the warming.
fn warm<P: Positional>(shared: &Shared<'_>, transport: &Arc<P>, seed: u64, end: u64) {
    let source = PreadSource::probing_from(
        Arc::clone(transport),
        shared.seed.size,
        seed,
        crate::host::Invocation::new(),
    );
    let fields = HeaderFields {
        tagdata: false,
        indexdata: false,
        waymembers: false,
    };
    let mut walk = Frames::new(source, Some(seed), fields);
    let steps = &shared
        .invocation
        .metrics()
        .pipeline
        .positional_speculative_steps;
    // loop-ends: each pass takes one header step; the window's end,
    // discovery overtaking it, a stop or a broken chain ends it
    loop {
        let Some(pos) = walk.position() else { return };
        if pos >= end || shared.stopped() || shared.discovery.load(Relaxed) >= pos {
            return;
        }
        steps.fetch_add(1, Relaxed);
        match walk.next_header() {
            Ok(Some(_)) => {
                if walk.skip_payload().is_err() {
                    return;
                }
                #[cfg(pbfhogg_test_hooks)]
                shared.invocation.faults().on_positional_warm_step();
            }
            Ok(None) | Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find_seed;

    /// The probe cache serves only a request for exactly the range a helper
    /// read, once; a request drops every entry below it and refuses later
    /// deposits there; a deposit past the byte budget is dropped.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_probe_cache_serves_exact_ranges_ahead_of_the_walk_within_its_budget() {
        use super::ProbeCache;
        use crate::tunables::POSITIONAL_PROBE_CACHE_BYTES;
        let cache = ProbeCache::default();
        cache.deposit(100, &[1, 2, 3, 4]);
        cache.deposit(200, &[5, 6]);
        cache.deposit(300, &[7, 8]);
        let mut buf = [0_u8; 3];
        // A shorter request at a held offset is not that range.
        assert!(!cache.take(&mut buf, 100));
        let mut buf = [0_u8; 4];
        assert!(cache.take(&mut buf, 100));
        assert_eq!(buf, [1, 2, 3, 4]);
        assert!(!cache.take(&mut buf, 100), "an entry serves once");
        // A request at 250 drops 200 and refuses a deposit below it.
        let mut two = [0_u8; 2];
        assert!(!cache.take(&mut two, 250));
        cache.deposit(200, &[5, 6]);
        assert!(!cache.take(&mut two, 200));
        assert!(cache.take(&mut two, 300));
        assert_eq!(two, [7, 8]);
        // The budget: a deposit that would pass it is dropped.
        let big = vec![9_u8; usize::try_from(POSITIONAL_PROBE_CACHE_BYTES).unwrap()];
        cache.deposit(1000, &big);
        cache.deposit(2000, &[1]);
        assert_eq!(
            cache.entries.lock().unwrap().held,
            POSITIONAL_PROBE_CACHE_BYTES
        );
        let mut one = [0_u8; 1];
        assert!(!cache.take(&mut one, 2000));
        // That request passed the big entry, which freed its bytes.
        assert_eq!(cache.entries.lock().unwrap().held, 0);
    }

    /// The body cache as the readers' queue: a reader takes the first
    /// queued body; the walk moves a ready one out once; a queued one the
    /// walk takes over is never handed to a reader; a body the walk passes
    /// is retired, one still being read only once its read returns, its
    /// bytes charged until then; discovery finishing ends idle readers.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_body_cache_queues_hands_over_and_retires_bodies() {
        use super::Caches;
        let caches = Caches::default();
        let bodies = &caches.bodies;
        assert!(bodies.reserve(100, 4, &caches));
        assert!(bodies.reserve(200, 2, &caches));
        let claim = bodies.next_job(&caches).unwrap();
        assert_eq!((claim.start, claim.len), (100, 4));
        claim.complete(Some(vec![1, 2, 3, 4]));
        let (taken, waited) = bodies.take_whole(100, 4, &caches);
        assert_eq!(taken.body(), Some(vec![1, 2, 3, 4]));
        assert_eq!(waited, 0, "a ready body is taken without a wait");
        assert!(
            matches!(bodies.take_whole(100, 4, &caches).0, super::Taken::Absent),
            "moved out once"
        );
        // Queued, never claimed: the walk takes it over and no reader gets it.
        assert!(matches!(
            bodies.take_whole(200, 2, &caches).0,
            super::Taken::Unclaimed
        ));
        assert!(bodies.lock().map.is_empty());
        // Passed while being read: charged until the read returns, then
        // dropped, and a later reservation there is refused.
        assert!(bodies.reserve(300, 2, &caches));
        let claim = bodies.next_job(&caches).unwrap();
        assert_eq!(claim.start, 300);
        bodies.retire(400);
        assert_eq!(bodies.lock().held(), 2, "still charged while in flight");
        claim.complete(Some(vec![7, 8]));
        assert_eq!(bodies.lock().held(), 0);
        assert!(bodies.lock().map.is_empty());
        assert!(!bodies.reserve(300, 2, &caches), "the walk is past it");
        // Discovery finished with nothing queued: a reader ends.
        bodies.finish();
        assert!(bodies.next_job(&caches).is_none());
    }

    /// On O_DIRECT input a payload the walk's probe already holds whole is
    /// served from the probe, never waiting on a helper's read of it: with
    /// the frame's body claimed and its read never finishing, the walk still
    /// reads the frame, decodes it, and retires the body, which the late
    /// completion then drops, uncharged.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_probed_payload_does_not_wait_on_a_helper_read() {
        use crate::block_builder::{BlockBuilder, HeaderBuilder};
        use crate::writer::{Compression, PbfWriter};
        let dir = pbfhogg_test_scratch::scratch();
        if !crate::test_support::direct_reads_supported(dir.path(), "probed payload") {
            return;
        }
        let mut bytes = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut bytes, Compression::None);
            writer
                .write_header(&HeaderBuilder::new().build().unwrap())
                .unwrap();
            writer.flush().unwrap();
        }
        let frame = bytes.len();
        {
            let mut block = BlockBuilder::new();
            block.add_node(1, 100, 200, std::iter::empty::<(&str, &str)>(), None);
            let payload = block.take().unwrap().unwrap();
            let mut writer = PbfWriter::new(&mut bytes, Compression::None);
            writer.write_primitive_block(payload).unwrap();
            writer.flush().unwrap();
        }
        let header_len = u32::from_be_bytes(bytes[frame..frame + 4].try_into().unwrap()) as usize;
        let payload_start = frame + 4 + header_len;
        let payload_len = bytes.len() - payload_start;
        assert!(
            bytes.len() < crate::tunables::HEADER_PROBE_SIZE,
            "the whole file fits one probe"
        );
        let path = dir.path().join("probed.osm.pbf");
        std::fs::write(&path, &bytes).unwrap();

        let mut reader = crate::BlobReader::from_path_direct(&path)
            .unwrap()
            .positional();
        let seed = reader.speculation_seed().unwrap();
        let caches = &seed.caches;
        let bodies = &caches.bodies;
        assert!(bodies.reserve(payload_start as u64, payload_len, caches));
        let claim = bodies.next_job(caches).unwrap();
        assert_eq!(claim.start, payload_start as u64);

        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "a walk waited on a helper read of a probed payload",
        );
        let header = reader.next().unwrap().unwrap();
        assert!(matches!(header.get_type(), crate::BlobType::OsmHeader));
        let data = reader.next().unwrap().unwrap();
        assert!(matches!(
            data.decode().unwrap(),
            crate::BlobDecode::OsmData(_)
        ));
        assert!(reader.next().is_none());
        drop(_bound);

        assert_eq!(
            bodies.lock().held(),
            payload_len as u64,
            "charged while in flight"
        );
        claim.complete(Some(vec![0; payload_len]));
        assert_eq!(bodies.lock().held(), 0);
        assert!(bodies.lock().map.is_empty(), "the passed body is dropped");
    }

    /// A body reader that unwinds while the walk waits on its body: the
    /// unwind drops the claim, which fails the body, and the walk wakes to
    /// read it itself (`Failed`), its wait timed, nothing left held.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_reader_unwinding_fails_the_body_the_walk_waits_on() {
        use super::{Caches, Taken};
        use crate::test_support::{wait_parked, with_parked_thread};
        let caches = Caches::default();
        let bodies = &caches.bodies;
        assert!(bodies.reserve(100, 4, &caches));
        let claim = bodies.next_job(&caches).unwrap();
        let ((taken, waited), ()) = with_parked_thread(
            "a walk waiting on a body did not wake when its reader unwound",
            || bodies.take_whole(100, 4, &caches),
            || {
                caches
                    .stopped
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                bodies.wake();
            },
            || {
                drop(wait_parked(
                    &bodies.state,
                    &bodies.observer,
                    |s| &s.taking,
                    1,
                ));
                // The reader's thread unwinds through its claim; the
                // library's scope joins it whole and hands back the panic.
                let invocation = crate::host::Invocation::new();
                let unwound = crate::threads::scope(&invocation, |scope| {
                    scope
                        .spawn(move || {
                            let _claim = claim;
                            std::panic::resume_unwind(Box::new("body reader fault"));
                        })
                        .expect("spawn the body reader")
                        .join()
                });
                let payload = unwound.expect_err("the reader unwound");
                assert_eq!(
                    payload.downcast_ref::<&str>(),
                    Some(&"body reader fault"),
                    "the reader's own unwind"
                );
            },
        );
        assert!(matches!(taken, Taken::Failed), "the walk reads it itself");
        assert!(waited > 0, "the wait on the body in flight is timed");
        assert!(bodies.lock().map.is_empty());
        assert_eq!(bodies.lock().held(), 0);
    }

    /// A body reader's claim settles only its own `Reading` body: dropped
    /// unsettled (an unwinding reader) it fails the body, uncharged, so the
    /// walk reads it itself; a second settlement after a completion leaves
    /// the ready body alone; a read of the wrong length is a failure.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_body_claim_settles_only_its_own_read() {
        use super::Caches;
        let caches = Caches::default();
        let bodies = &caches.bodies;
        assert!(bodies.reserve(100, 4, &caches));
        drop(bodies.next_job(&caches).unwrap());
        assert!(
            bodies.lock().map.is_empty(),
            "a dropped claim fails its body"
        );
        assert_eq!(bodies.lock().held(), 0);
        assert!(matches!(
            bodies.take_whole(100, 4, &caches).0,
            super::Taken::Absent
        ));

        assert!(bodies.reserve(200, 2, &caches));
        bodies.next_job(&caches).unwrap().complete(Some(vec![5, 6]));
        bodies.settle(200, None);
        assert_eq!(
            bodies.take_whole(200, 2, &caches).0.body(),
            Some(vec![5, 6]),
            "a second settlement must not discard a ready body"
        );

        assert!(bodies.reserve(300, 2, &caches));
        bodies.next_job(&caches).unwrap().complete(Some(vec![1]));
        assert!(bodies.lock().map.is_empty(), "a short read is a failure");
        assert_eq!(bodies.lock().held(), 0);
    }

    /// Body reads in flight are bounded by their bytes, in file order: small
    /// bodies are read together, one past the bound waits for a read to
    /// return, and one read is admitted whatever its size.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn body_reads_in_flight_are_bounded_by_bytes() {
        use super::Caches;
        use crate::tunables::POSITIONAL_BODY_READ_BYTES;
        let half = usize::try_from(POSITIONAL_BODY_READ_BYTES / 2).unwrap();
        let caches = Caches::default();
        let bodies = &caches.bodies;
        let mut at = 0;
        let mut reserve = |len: usize| {
            assert!(bodies.reserve(at, len, &caches));
            let start = at;
            at += len as u64;
            start
        };
        // Three halves: the third does not fit beside the first two.
        for _ in 0..3 {
            reserve(half);
        }
        let first = bodies.next_job(&caches).unwrap();
        let second = bodies.next_job(&caches).unwrap();
        let state = bodies.lock();
        assert!(!state.may_read(half), "a third half is over the bound");
        assert!(state.may_read(0), "nothing more to read is always in");
        drop(state);
        // A reader parked on it wakes when a read returns.
        let (third, ()) = crate::test_support::with_parked_thread(
            "a reader did not wake when a read returned",
            || bodies.next_job(&caches),
            || caches.stop(),
            || {
                drop(crate::test_support::wait_parked(
                    &bodies.state,
                    &bodies.observer,
                    |s| &s.idle,
                    1,
                ));
                first.complete(None);
            },
        );
        let third = third.unwrap();
        assert_eq!(third.start, 2 * half as u64);
        second.complete(None);
        third.complete(None);
        // A body larger than the bound is read alone.
        reserve(half * 3);
        let big = bodies.next_job(&caches).unwrap();
        assert_eq!(big.len, half * 3);
        big.complete(None);
    }

    /// A queued body too large for the bytes in flight holds the ones behind
    /// it; the walk taking it over wakes a reader for the next, which fits.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn taking_over_a_blocked_body_wakes_a_reader_for_the_next() {
        use super::{Caches, Taken};
        use crate::test_support::{wait_parked, with_parked_thread};
        use crate::tunables::POSITIONAL_BODY_READ_BYTES;
        let bound = usize::try_from(POSITIONAL_BODY_READ_BYTES).unwrap();
        let caches = Caches::default();
        let bodies = &caches.bodies;
        // One read takes three quarters of the bound; the next body does not
        // fit beside it, the one after would.
        let (a, b, c) = (bound / 4 * 3, bound / 2, bound / 8);
        assert!(bodies.reserve(0, a, &caches));
        let reading = bodies.next_job(&caches).unwrap();
        assert!(bodies.reserve(a as u64, b, &caches));
        assert!(bodies.reserve((a + b) as u64, c, &caches));
        let (claimed, ()) = with_parked_thread(
            "no reader woke for a body the removed one had held back",
            || {
                bodies
                    .next_job(&caches)
                    .map(|claim| (claim.start, claim.len))
            },
            || caches.stop(),
            || {
                drop(wait_parked(&bodies.state, &bodies.observer, |s| &s.idle, 1));
                // The walk takes the blocked body over: it reads it itself.
                assert!(matches!(
                    bodies.take_whole(a as u64, b, &caches).0,
                    Taken::Unclaimed
                ));
            },
        );
        assert_eq!(claimed, Some(((a + b) as u64, c)));
        drop(reading);
    }

    /// A helper's peek at the probe cache serves exactly the range held and
    /// leaves it for the walk.
    #[test]
    fn a_peek_leaves_the_probe_for_the_walk() {
        use super::ProbeCache;
        let cache = ProbeCache::default();
        cache.deposit(100, &[1, 2, 3, 4]);
        let mut short = [0_u8; 3];
        assert!(!cache.peek(&mut short, 100), "not that range");
        let mut buf = [0_u8; 4];
        assert!(cache.peek(&mut buf, 100));
        assert_eq!(buf, [1, 2, 3, 4]);
        let mut walk = [0_u8; 4];
        assert!(cache.take(&mut walk, 100), "the walk still takes it");
        assert!(!cache.peek(&mut buf, 100));
    }

    /// A full body cache parks the next reservation; the walk completing
    /// the frame of a held body (no read of it: a probe served it, or it
    /// was passed over) retires it and wakes the reservation; the helpers'
    /// stop alone wakes one too, to give up. One body is admitted whatever
    /// its size.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_full_body_cache_parks_discovery_until_the_walk_retires_or_stops() {
        use super::Caches;
        use crate::test_support::{wait_parked, with_parked_thread};
        use crate::tunables::{POSITIONAL_BODY_BYTES, POSITIONAL_BODY_FRAMES};
        let huge = usize::try_from(POSITIONAL_BODY_BYTES * 2).unwrap();
        let caches = Caches::default();
        let bodies = &caches.bodies;
        assert!(bodies.reserve(1000, huge, &caches));
        let next = 1000 + huge as u64;
        let (admitted, ()) = with_parked_thread(
            "a reservation past a full body cache did not wake on retirement",
            || bodies.reserve(next, 1, &caches),
            || caches.stop(),
            || {
                drop(wait_parked(
                    &bodies.state,
                    &bodies.observer,
                    |s| &s.parked,
                    1,
                ));
                bodies.retire(next);
            },
        );
        assert!(admitted, "the retirement freed room");
        // Full by count, then stopped.
        let caches = Caches::default();
        let bodies = &caches.bodies;
        for i in 0..POSITIONAL_BODY_FRAMES as u64 {
            assert!(bodies.reserve(i * 10, 1, &caches));
        }
        let (admitted, ()) = with_parked_thread(
            "a reservation past a full body cache did not wake on the stop",
            || bodies.reserve(10_000, 1, &caches),
            || caches.stop(),
            || {
                drop(wait_parked(
                    &bodies.state,
                    &bodies.observer,
                    |s| &s.parked,
                    1,
                ));
                caches.stop();
            },
        );
        assert!(!admitted, "a stopped cache admits nothing");
    }

    /// A discovery waiting for the walk wakes when the walk advances past
    /// where it waited, not for an advance short of it, and wakes on the
    /// helpers' stop alone, to give up.
    #[test]
    fn the_frontier_wakes_its_waiter_on_an_advance_past_it_and_on_the_stop() {
        use super::Frontier;
        use crate::test_support::{wait_parked, with_parked_thread};
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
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
                drop(wait_parked(
                    &frontier.lock,
                    &frontier.observer,
                    |s| &s.parked,
                    1,
                ));
                // Short of it: still waiting.
                frontier.advance(200);
                drop(wait_parked(
                    &frontier.lock,
                    &frontier.observer,
                    |s| &s.parked,
                    1,
                ));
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
                drop(wait_parked(
                    &frontier.lock,
                    &frontier.observer,
                    |s| &s.parked,
                    1,
                ));
                stopped.store(true, SeqCst);
                frontier.wake();
            },
        );
        assert_eq!(frontier.load(), 201, "the stop moved nothing");
    }

    /// Helpers' shared state over a scratch file of `size` bytes, the walk
    /// at `walk`.
    fn test_shared<'a>(
        recorder: &'a crate::host::Recorder,
        dir: &std::path::Path,
        size: u64,
        walk: u64,
    ) -> super::Shared<'a> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64};
        let path = dir.join("shared.bin");
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(size).expect("size");
        super::Shared {
            seed: super::Seed {
                file: Arc::new(file),
                size,
                frontier: Arc::new(super::Frontier::new(walk)),
                direct_align: None,
                caches: Arc::default(),
            },
            stop: AtomicBool::new(false),
            discovery: AtomicU64::new(walk),
            windows: super::Windows::new(walk, size, recorder),
            invocation: recorder,
        }
    }

    /// Advice the kernel can be given for nothing is passed at once and
    /// charges nothing, even with the budget full: a body past the file's
    /// end (and off Linux, every body) never parks discovery. A body crossing
    /// the end is charged for its issuable prefix only, and reaped at that
    /// prefix's end.
    #[test]
    fn advice_budgets_only_what_it_can_issue() {
        use super::Advised;
        use crate::tunables::POSITIONAL_ADVICE_BYTES;
        let size = POSITIONAL_ADVICE_BYTES * 4;
        let dir = pbfhogg_test_scratch::scratch();
        let call = crate::host::Call::detached();
        let shared = test_shared(&call, dir.path(), size, 0);
        let mut advised = Advised::default();
        // Fill the budget (on Linux; off it nothing is ever charged).
        assert!(advised.advise(&shared, 0, POSITIONAL_ADVICE_BYTES * 2));
        // Past the end: no wait, no charge, whatever the budget holds.
        let before = (advised.ahead.len(), advised.bytes);
        assert!(advised.advise(&shared, size, size + 100));
        assert_eq!((advised.ahead.len(), advised.bytes), before);
        if cfg!(not(target_os = "linux")) {
            assert_eq!(before, (0, 0), "no advice is issued off Linux");
            return;
        }
        // Crossing the end: once the walk frees the budget, only the
        // prefix inside the file is charged, reaped at its own end.
        shared.seed.frontier.advance(POSITIONAL_ADVICE_BYTES * 2);
        assert!(advised.advise(&shared, size - 10, size + 90));
        assert_eq!(advised.ahead.back().copied(), Some((size, 10)));
        assert_eq!(advised.bytes, 10);
        advised.reap(size - 1);
        assert_eq!(advised.bytes, 10, "not yet past the prefix end");
        advised.reap(size);
        assert_eq!((advised.ahead.len(), advised.bytes), (0, 0));
    }

    /// Advice is admitted once a body's bytes and an entry fit, one body
    /// always fitting an empty record; past either cap the advice waits for
    /// the walk; a body the walk passes meanwhile is dropped unadvised.
    /// Linux only: elsewhere no advice can be issued, so none is budgeted.
    #[cfg(target_os = "linux")]
    #[test]
    fn advice_waits_on_its_caps_and_drops_what_the_walk_passed() {
        use super::Advised;
        use crate::test_support::{wait_parked, with_parked_thread};
        use crate::tunables::{POSITIONAL_ADVICE_BYTES, POSITIONAL_ADVICE_FRAMES};
        let dir = pbfhogg_test_scratch::scratch();
        let call = crate::host::Call::detached();
        let shared = test_shared(&call, dir.path(), 1 << 40, 0);
        let frontier = &shared.seed.frontier;
        let mut advised = Advised::default();
        // One body past the byte cap is admitted on an empty record.
        let big = POSITIONAL_ADVICE_BYTES * 2;
        assert!(advised.advise(&shared, 0, big));
        assert_eq!(advised.bytes, big);
        // The next waits until the walk passes the first.
        let (admitted, ()) = with_parked_thread(
            "advice past its byte cap did not wake on the walk",
            || advised.advise(&shared, big, big + 10),
            || shared.stop(),
            || {
                drop(wait_parked(
                    &frontier.lock,
                    &frontier.observer,
                    |s| &s.parked,
                    1,
                ));
                frontier.advance(big);
            },
        );
        assert!(admitted);
        assert_eq!((advised.ahead.len(), advised.bytes), (1, 10));
        // A body the walk has already passed is dropped unadvised.
        frontier.advance(big + 100);
        assert!(advised.advise(&shared, big + 20, big + 30));
        assert_eq!((advised.ahead.len(), advised.bytes), (0, 0));
        // The entry cap: tiny bodies up to it, then a wait.
        let base = big + 100;
        for i in 0..POSITIONAL_ADVICE_FRAMES as u64 {
            assert!(advised.advise(&shared, base + i, base + i + 1));
        }
        let last = base + POSITIONAL_ADVICE_FRAMES as u64;
        let (admitted, ()) = with_parked_thread(
            "advice past its entry cap did not wake on the stop",
            || advised.advise(&shared, last, last + 1),
            || shared.stop(),
            || {
                drop(wait_parked(
                    &frontier.lock,
                    &frontier.observer,
                    |s| &s.parked,
                    1,
                ));
                shared.stop();
            },
        );
        assert!(!admitted, "a stop ends the wait without advice");
    }

    /// A warmer claims windows in reach of discovery, but none past the
    /// helpers' horizon from the walk: with discovery far ahead of a walk
    /// that has not moved, the claim waits, and the stop wakes it to give
    /// up.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_warmer_claim_stops_at_the_horizon_from_the_walk() {
        use crate::tunables::{POSITIONAL_SPECULATORS, POSITIONAL_WINDOW_BYTES as W};
        use std::sync::atomic::Ordering::Relaxed;
        let horizon = (POSITIONAL_SPECULATORS as u64 + 1) * W;
        let dir = pbfhogg_test_scratch::scratch();
        let call = crate::host::Call::detached();
        let shared = test_shared(&call, dir.path(), horizon * 4, 0);
        let faults = call.faults();
        // Discovery entered the windows up to the horizon: the window that
        // starts there is in its reach but past the walk's horizon.
        assert_eq!(shared.windows.advanced(horizon, 0, Some(W)), horizon);
        let (claimed, ()) = crate::test_support::with_parked_thread(
            "a claim past the horizon did not wake on the stop",
            || shared.windows.claim(&shared),
            || shared.stop(),
            || {
                assert!(
                    faults.wait_for(|| faults.positional_claim_waits.load(Relaxed) > 0),
                    "the claim never found the horizon reached"
                );
                shared.stop();
            },
        );
        assert_eq!(claimed, None);
    }

    /// A parked claim wakes once its window comes in reach, whatever moved:
    /// the window width growing with discovery standing still, or the walk
    /// advancing past the horizon that held it.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_parked_claim_wakes_when_its_window_comes_in_reach() {
        use crate::tunables::{
            POSITIONAL_SPECULATORS, POSITIONAL_WINDOW_BYTES as W,
            POSITIONAL_WINDOW_MIN_BYTES as MIN,
        };
        use std::sync::atomic::Ordering::Relaxed;
        const SIZE: u64 = 1 << 40;
        let dir = pbfhogg_test_scratch::scratch();
        let wakes = |shared: &super::Shared<'_>,
                     faults: &crate::test_hooks::FaultPlan,
                     move_one: &(dyn Fn() + Sync)| {
            let (claimed, ()) = crate::test_support::with_parked_thread(
                "a claim whose window came in reach did not wake",
                || shared.windows.claim(shared),
                || shared.stop(),
                || {
                    assert!(
                        faults.wait_for(|| faults.positional_claim_waits.load(Relaxed) > 0),
                        "the claim never parked"
                    );
                    // The wait is announced under the claims' lock: taking
                    // it means the claim is parked.
                    drop(shared.windows.lock());
                    move_one();
                },
            );
            claimed
        };

        // The width: small frames, every window in reach claimed.
        let call = crate::host::Call::detached();
        let shared = test_shared(&call, dir.path(), SIZE, 0);
        shared.windows.advanced(0, 0, Some(1));
        for i in 1..POSITIONAL_SPECULATORS as u64 {
            assert_eq!(
                shared.windows.claim(&shared),
                Some((i * MIN, (i + 1) * MIN))
            );
        }
        let next = POSITIONAL_SPECULATORS as u64 * MIN;
        let claimed = wakes(&shared, call.faults(), &|| {
            shared.windows.advanced(0, 0, Some(W));
        });
        assert_eq!(claimed, Some((next, next + W)));

        // The walk: discovery far ahead, the horizon of that width reached.
        for width in [MIN, W] {
            let call = crate::host::Call::detached();
            let shared = test_shared(&call, dir.path(), SIZE, 0);
            let mean = if width == MIN { 1 } else { W };
            let horizon = (POSITIONAL_SPECULATORS as u64 + 1) * width;
            assert_eq!(shared.windows.advanced(horizon, 0, Some(mean)), horizon);
            let claimed = wakes(&shared, call.faults(), &|| {
                shared.seed.frontier.advance(width);
                shared.windows.advanced(horizon, width, None);
            });
            assert_eq!(claimed, Some((horizon, horizon + width)));
        }
    }

    /// A warmer waiting for a frame size gives up when discovery ends before
    /// sampling one, and none claims a window after discovery ended.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn discovery_ending_releases_waiting_warmers_and_ends_claims() {
        use std::sync::atomic::Ordering::Relaxed;
        let dir = pbfhogg_test_scratch::scratch();
        // Waiting for a frame size, then (the size known and every window in
        // reach claimed) for the next window.
        for mean in [None, Some(1)] {
            let call = crate::host::Call::detached();
            let faults = call.faults();
            let shared = test_shared(&call, dir.path(), 1 << 40, 0);
            if mean.is_some() {
                shared.windows.advanced(0, 0, mean);
                for _ in 1..crate::tunables::POSITIONAL_SPECULATORS {
                    assert!(shared.windows.claim(&shared).is_some());
                }
            }
            let (claimed, ()) = crate::test_support::with_parked_thread(
                "a waiting warmer did not wake when discovery ended",
                || shared.windows.claim(&shared),
                || shared.stop(),
                || {
                    assert!(
                        faults.wait_for(|| faults.positional_claim_waits.load(Relaxed) > 0),
                        "the claim never parked"
                    );
                    drop(shared.windows.lock());
                    shared.windows.finish();
                },
            );
            assert_eq!(claimed, None, "mean {mean:?}");
        }
    }

    /// A shrink in the frames does not bring the horizon behind the windows
    /// already claimed: it stays counted in the widest width.
    #[test]
    fn the_horizon_does_not_shrink_with_the_frames() {
        use crate::tunables::POSITIONAL_WINDOW_BYTES as W;
        let dir = pbfhogg_test_scratch::scratch();
        let call = crate::host::Call::detached();
        let shared = test_shared(&call, dir.path(), 1 << 40, 0);
        let wide = shared.windows.advanced(0, 0, Some(W));
        assert_eq!(shared.windows.advanced(0, 0, Some(1)), wide);
    }

    /// The frame mean is the plain mean of the first sample, then follows
    /// later frames by one part in the sample each.
    #[test]
    fn the_frame_mean_samples_then_follows() {
        use super::FrameMean;
        use crate::tunables::POSITIONAL_WINDOW_SAMPLE_FRAMES as SAMPLE;
        let mut mean = FrameMean::default();
        for _ in 1..SAMPLE {
            assert_eq!(mean.add(1600), None);
        }
        assert_eq!(mean.add(1600), Some(1600));
        assert_eq!(mean.add(1600 + 16 * SAMPLE), Some(1616));
    }

    /// A window's seed search: a sixteenth of a small one, never under a
    /// chunk, and the fixed limit on a large one.
    #[test]
    fn the_seed_search_is_a_share_of_the_window() {
        use super::seed_search;
        use crate::tunables::{
            POSITIONAL_SEED_CHUNK_BYTES, POSITIONAL_SEED_SEARCH_BYTES, POSITIONAL_WINDOW_BYTES,
            POSITIONAL_WINDOW_MIN_BYTES,
        };
        assert_eq!(
            seed_search(POSITIONAL_WINDOW_MIN_BYTES),
            POSITIONAL_WINDOW_MIN_BYTES / 16
        );
        assert_eq!(
            seed_search(POSITIONAL_WINDOW_BYTES),
            POSITIONAL_SEED_SEARCH_BYTES
        );
        assert_eq!(seed_search(1), POSITIONAL_SEED_CHUNK_BYTES as u64);
    }

    /// The seed search reads chunk by chunk and steps back so a candidate
    /// whose bytes cross a read's end is found by the next read, the
    /// earliest such candidate included; a candidate may start at most one
    /// byte before the window's end, and none at it; giving up ends the
    /// search before the read it was asked about.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_seed_split_across_two_reads_is_found_and_none_starts_at_the_window_end() {
        use super::{DATA_HEADER_START, SEED_LEN, SeedWindow, seed};
        use crate::tunables::POSITIONAL_SEED_CHUNK_BYTES as CHUNK;
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("seed.bin");
        let chunk = CHUNK as u64;
        // A window ending inside the file, far below the search cap, with
        // more than one candidate's bytes after it.
        let size = 4 * chunk;
        let window = SeedWindow {
            start: 100,
            end: 100 + 3 * chunk,
            search: crate::tunables::POSITIONAL_SEED_SEARCH_BYTES,
            file_size: size,
        };
        let search = |planted: u64, give_up: &dyn Fn(u64) -> bool| {
            #[allow(clippy::cast_possible_truncation)]
            let mut bytes = vec![0xAA_u8; size as usize];
            #[allow(clippy::cast_possible_truncation)]
            let at = planted as usize;
            bytes[at..at + 4].copy_from_slice(&13_u32.to_be_bytes());
            bytes[at + 4..at + SEED_LEN].copy_from_slice(DATA_HEADER_START);
            std::fs::write(&path, &bytes).unwrap();
            let file = std::fs::File::open(&path).unwrap();
            let counted = AtomicU64::new(0);
            let found = seed(&file, window, &mut vec![0; CHUNK], &counted, give_up);
            (found, counted.load(Relaxed))
        };
        let never = |_: u64| false;
        let first_read_end = window.start + chunk;
        // Within the first read.
        let inside = first_read_end - SEED_LEN as u64;
        assert_eq!(search(inside, &never), (Some(inside), chunk));
        // The earliest candidate the first read cannot finish, and one
        // crossing its end further in: each found by the second read.
        for split in [first_read_end - SEED_LEN as u64 + 1, first_read_end - 5] {
            let (found, counted) = search(split, &never);
            assert_eq!(found, Some(split), "candidate at {split}");
            assert!(counted > chunk, "candidate at {split} found in one read");
        }
        // The last start the window allows, and the first it does not.
        assert_eq!(search(window.end - 1, &never).0, Some(window.end - 1));
        assert_eq!(search(window.end, &never).0, None);
        // Giving up at the first read reads nothing; at the second, the
        // split candidate is never found.
        assert_eq!(search(first_read_end - 5, &|_| true), (None, 0));
        let (found, counted) = search(first_read_end - 5, &|at| at > window.start);
        assert_eq!((found, counted), (None, chunk));
    }

    #[test]
    fn a_seed_is_a_plausible_prefix_before_the_data_header_bytes() {
        let mut buf = vec![0xAA_u8; 40];
        buf[10..14].copy_from_slice(&13_u32.to_be_bytes());
        buf[14..23].copy_from_slice(b"\x0a\x07OSMData");
        assert_eq!(find_seed(&buf), Some(10));
        // A prefix no header could have is passed over.
        buf[10..14].copy_from_slice(&0_u32.to_be_bytes());
        assert_eq!(find_seed(&buf), None);
        // Too short to hold one.
        assert_eq!(find_seed(&buf[..12]), None);
    }
}
