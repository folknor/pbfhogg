//! The positional filtered read: stage 1 of the pipelined reader for a
//! filtered read of a regular file, which reads the bodies of the frames the
//! filter keeps and issues no dedicated read for the payloads it rejects.
//!
//! The stream (`pipeline::feed_raw`) decides each frame from its header too,
//! but a buffered stream that seeks over a body refills its buffer at the
//! far side, and kernel readahead follows it: on a planet file where a
//! relation filter rejects nearly every byte, the stream still read 87 % of
//! the file (`reference/performance/read-pipeline.md`, "Positional filtered
//! read"). Here nothing streams.
//!
//! # Shape
//!
//! The read starts **serially** on this stage's own thread: it walks one
//! frame, reads its body if kept, and releases it, in turn. Its threads
//! are all optional (`threads::Scope::spawn_optional`): at the first frame
//! boundary after the pipeline's decode pool is built, so none takes a
//! thread the pipeline's required startup needs, it starts one body reader
//! and discovery and hands the walk over whole, probe window included
//! (`PreadSource::swap_transport`); then the further body readers and the
//! warmers. A refused first reader or discovery leaves the read serial to
//! its end, a refused further reader or warmer is one fewer: never a
//! failure, since the stream it replaces needed no thread beyond this
//! stage's, so a filtered read runs wherever the stream ran. Serial and
//! threaded run the same frame decision, body read and release; only who
//! runs them differs.
//!
//! - **Discovery** (one thread) is the walk: the reader's own `Frames`,
//!   detached from its stream and attached to a probe-only `PreadSource` on
//!   the reader's own open file, so every framing rule (the leading header,
//!   truncation and its wording, ordinals and offsets, cancellation, field
//!   retention) is the one walk's. It decides each frame: a data frame the
//!   filter rejects is passed over by its declared extent alone; every other
//!   frame's body is handed to a body reader. The partial-index guard is
//!   detached from it (`Frames::detach_partial_index`) and indexdata
//!   warnings are deferred, so each frame's observation and warning travel
//!   with it in order.
//! - **Body readers** (`POSITIONAL_BODY_READERS` threads) read each kept
//!   body at its declared length, one read per frame, and parse its `Blob`
//!   envelope, returning the read outcome and the envelope outcome apart
//!   through the frame's own one-shot channel.
//! - **Release** (this stage's own thread) takes the frames in file order
//!   and completes each as the stream does: the payload's read (or, for a
//!   rejected frame, its extent), then the partial-index observation, then
//!   page-cache eviction, then the envelope, then the blob into the raw
//!   channel with the stream's numbering. So the first error follows the
//!   serial walk's logical precedence under the same logical reads, though
//!   discovery runs ahead: an earlier frame's body failure precedes a later
//!   frame's refusal, and within one frame a failed read precedes the
//!   guard. (The operating system can fail differently for different read
//!   ranges; the reads here are exact, the stream's are buffered, so an
//!   input fault can surface as a different I/O error.)
//! - **Warmers** (`POSITIONAL_SPECULATORS` threads, optional) cache headers
//!   for discovery. The walk is a dependency chain - each header gives the
//!   next frame's offset - so on a cold file it runs at one device latency
//!   per frame. A warmer claims a window ahead of the walk, finds a frame
//!   start in it by its header's bytes and walks a throwaway chain from
//!   there. On buffered input its probes leave the header pages in the page
//!   cache. On `O_DIRECT` input, which bypasses that cache, its reads stay
//!   `O_DIRECT` and its probes are kept in the read's own bounded probe
//!   cache, keyed by exact offset and length, which discovery consults
//!   before reading a range itself. Nothing a warmer decides is trusted: a
//!   false start costs only its bounded reads, and discovery parses and
//!   decides every header from bytes of the same open file, a warmer's
//!   earlier read of the range standing in for its own (so an I/O error
//!   that would have hit only discovery's read can go unseen, as under any
//!   read-ahead). They start when
//!   the read moves to its threaded shape, which waits for the pipeline's
//!   decode pool to be built, so they never take a thread the required
//!   startup needs.
//!
//! # What is read
//!
//! A data frame the filter rejects gets no dedicated payload read and no
//! envelope check, so a malformed or unreadable payload there is not
//! reported; its framing and declared extent still are. Its bytes can still
//! be touched incidentally: by the constructor's first buffered read, by a
//! 4 KiB header probe that spans small payloads, by `O_DIRECT` alignment and
//! by the warmers' bounded searches (`pipeline_positional_seed_search_bytes`).
//! Frames of unknown type are read (and, unless the reader skips them,
//! parsed), as on the stream.
//!
//! The bytes must not change during the read. The input's size is captured
//! when the read starts and every extent is checked against it; at the end
//! of the input walk a file found shorter, or reads that returned bytes past
//! the captured size, are refused, but a rewrite in place is not detected
//! (`reference/truncation-handling.md`, Stance).

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use bytes::Bytes;

use super::blob::{Blob, BlobKind, RawFrame, WireBlobHeader};
use super::frame::{
    Detached, FrameCompletion, FrameHeader, FrameId, Frames, HeaderFields, IndexWarning,
    PartialIndexGuard,
};
use super::header_walker::{Positional, PreadSource};
use super::pipeline::{UnindexedFilterNote, should_skip_blob};
use crate::ByteOffset;
use crate::blob_meta::BlobFilter;
use crate::error::{Error, Location, Result};
use crate::tunables::{
    POSITIONAL_BODY_BYTES, POSITIONAL_BODY_FRAMES, POSITIONAL_BODY_READERS,
    POSITIONAL_RELEASE_DEPTH, POSITIONAL_SEED_CHUNK_BYTES, POSITIONAL_SEED_SEARCH_BYTES,
    POSITIONAL_SPECULATORS, POSITIONAL_WINDOW_BYTES,
};

type RawItem = (usize, Result<Blob>);

/// A file reader handed over to the positional read
/// (`BlobReader::into_positional`).
pub(crate) struct PositionalInput {
    /// The reader's walk, between frames, detached from its stream.
    pub(crate) frames: Frames<Detached>,
    /// The reader's own open file.
    pub(crate) file: Arc<File>,
    /// The input's size when it was handed over.
    pub(crate) file_size: u64,
    /// The `O_DIRECT` alignment, `None` for a buffered reader.
    pub(crate) direct_align: Option<usize>,
    /// Whether the reader evicts the page cache behind its read head.
    pub(crate) evict: bool,
    /// Whether the reader skips frames of unknown type unparsed.
    pub(crate) skip_unknown: bool,
}

// ---------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------

/// What every thread of one positional read shares.
struct Shared {
    /// Set when the read ends for any reason; every wait below wakes on it.
    stop: AtomicBool,
    /// Where discovery's next frame starts: warmers claim windows ahead of
    /// it and abandon what it has passed.
    frontier: AtomicU64,
    budget: Budget,
    windows: Windows,
    /// On `O_DIRECT` input, the warmers' probes for the header walk.
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    probes: ProbeCache,
}

/// Header probes the warmers read on `O_DIRECT` input, which bypasses the
/// page cache, kept for the header walk: what the page cache does for the
/// walk on buffered input. Keyed by the exact request, offset and length,
/// so a hit is the bytes the walk's own read of that range would return
/// from the same open file. Bounded by `POSITIONAL_PROBE_CACHE_BYTES`; the
/// walk's every request moves a cutoff below which nothing is kept or
/// accepted, so entries it passed over (a warmer's false chain, a probe
/// it read inside an earlier window) are dropped.
#[derive(Default)]
struct ProbeCache {
    entries: Mutex<ProbeEntries>,
}

#[derive(Default)]
struct ProbeEntries {
    cutoff: u64,
    held: u64,
    map: std::collections::BTreeMap<u64, Box<[u8]>>,
}

#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
impl ProbeCache {
    /// Keep `bytes`, read at `offset`, unless the walk is past it, it is
    /// held already or the cache is full.
    fn deposit(&self, offset: u64, bytes: &[u8]) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let len = bytes.len() as u64;
        if offset < entries.cutoff
            || entries.held.saturating_add(len) > crate::tunables::POSITIONAL_PROBE_CACHE_BYTES
            || entries.map.contains_key(&offset)
        {
            return;
        }
        entries.held += len;
        entries.map.insert(offset, bytes.into());
    }

    /// The walk asks for `buf.len()` bytes at `offset`: fill `buf` from a
    /// warmer's read of exactly that range if one is held, and drop every
    /// entry below `offset` either way.
    fn take(&self, buf: &mut [u8], offset: u64) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entries = &mut *entries;
        if offset > entries.cutoff {
            entries.cutoff = offset;
            let kept = entries.map.split_off(&offset);
            let passed = std::mem::replace(&mut entries.map, kept);
            let freed: u64 = passed.values().map(|bytes| bytes.len() as u64).sum();
            entries.held = entries.held.saturating_sub(freed);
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

/// A warmer's transport on `O_DIRECT` input: every successful exact read is
/// deposited for the walk. Those are its probes and the header
/// continuations past them, each under the 64 KiB a header length may
/// declare; the seed search's chunks go through `read_upto` and are not
/// kept. A continuation is most of a planet frame's header, so keeping only
/// probe-sized reads left the walk reading about 30,000 of them itself.
#[cfg(feature = "linux-direct-io")]
struct Recording<'a> {
    inner: crate::read::direct_positional::DirectPositional,
    probes: &'a ProbeCache,
}

#[cfg(feature = "linux-direct-io")]
impl super::header_walker::Positional for Recording<'_> {
    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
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

/// The header walk's transport on `O_DIRECT` input once warmers run: an
/// exact read is served from a warmer's read of the same range when one is
/// held, else read from the device. Only `pread_exact` consults the cache:
/// the tail read (`read_upto`), which observes the end of the file and
/// bytes past its captured size, always reads the device.
#[cfg(feature = "linux-direct-io")]
struct Consulting<'a> {
    inner: crate::read::direct_positional::DirectPositional,
    probes: &'a ProbeCache,
    metrics: &'a crate::counters::InvocationMetrics,
}

#[cfg(feature = "linux-direct-io")]
impl super::header_walker::Positional for Consulting<'_> {
    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        if self.probes.take(buf, offset) {
            self.metrics
                .pipeline
                .positional_probe_cache_hits
                .fetch_add(1, Relaxed);
            return Ok(());
        }
        let began = std::time::Instant::now();
        let read = self.inner.pread_exact(buf, offset);
        let waited = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let pipeline = &self.metrics.pipeline;
        pipeline.positional_probe_cache_misses.fetch_add(1, Relaxed);
        pipeline
            .positional_probe_miss_wait_ns
            .fetch_add(waited, Relaxed);
        read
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

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// End the read: every waiter wakes and gives up.
    fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.budget.wake();
        self.windows.wake();
    }
}

/// Ends the read when the release thread leaves the scope body, on return
/// and on unwind alike, before the scope joins: stops and wakes every
/// waiter, and drops the release receiver so discovery blocked sending to
/// it wakes too.
struct StopOnExit<'a, 'r> {
    shared: &'a Shared,
    rx: Option<Receiver<Release<'r>>>,
}

impl Drop for StopOnExit<'_, '_> {
    fn drop(&mut self) {
        self.shared.stop();
        drop(self.rx.take());
    }
}

/// Bounds the kept bodies in flight between discovery and the raw channel,
/// by count and bytes. One frame is always admitted, whatever its size.
struct Budget {
    held: Mutex<(usize, u64)>,
    freed: Condvar,
    /// The read's own invocation, whose fault plan observes budget waits.
    #[cfg(pbfhogg_test_hooks)]
    invocation: crate::host::Invocation,
}

/// One kept body's share of the [`Budget`], returned when it drops: after
/// its blob has gone into the raw channel, or with it on any other exit.
struct Permit<'a> {
    budget: &'a Budget,
    bytes: u64,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

impl Budget {
    fn new(invocation: &crate::host::Invocation) -> Self {
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
        Self {
            held: Mutex::new((0, 0)),
            freed: Condvar::new(),
            #[cfg(pbfhogg_test_hooks)]
            invocation: invocation.clone(),
        }
    }

    /// Admit a body of `bytes`; `None` when the read stopped first.
    fn acquire<'a>(&'a self, bytes: u64, stop: &AtomicBool) -> Option<Permit<'a>> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        // loop-ends: a released permit or a stop notifies `freed`
        loop {
            if stop.load(Relaxed) {
                return None;
            }
            let (frames, total) = *held;
            if frames == 0
                || (frames < POSITIONAL_BODY_FRAMES && total + bytes <= POSITIONAL_BODY_BYTES)
            {
                *held = (frames + 1, total + bytes);
                return Some(Permit {
                    budget: self,
                    bytes,
                });
            }
            #[cfg(pbfhogg_test_hooks)]
            self.invocation.faults().on_positional_budget_wait();
            held = self
                .freed
                .wait(held)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn release(&self, bytes: u64) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.0 = held.0.saturating_sub(1);
        held.1 = held.1.saturating_sub(bytes);
        drop(held);
        self.freed.notify_all();
    }

    fn wake(&self) {
        // Taken so a waiter between its stop check and its wait sees it.
        drop(self.held.lock().unwrap_or_else(PoisonError::into_inner));
        self.freed.notify_all();
    }
}

/// The warmers' windows: a monotonic claim cursor, so a window once claimed
/// is never claimed again, at most `POSITIONAL_SPECULATORS` windows ahead of
/// the frontier.
struct Windows {
    next: Mutex<u64>,
    moved: Condvar,
    end: u64,
    /// The frontier at which discovery next wakes waiting warmers.
    notify_at: AtomicU64,
    /// The read's own invocation, whose fault plan observes claim waits.
    #[cfg(pbfhogg_test_hooks)]
    invocation: crate::host::Invocation,
}

impl Windows {
    fn new(start: u64, end: u64, invocation: &crate::host::Invocation) -> Self {
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
        // The window the walk starts in is the walk's own. Unwarmed, on
        // direct input, it costs the walk at most two device reads per
        // frame in it, a few hundred on planet: not worth a warmer.
        let first = start.saturating_add(POSITIONAL_WINDOW_BYTES);
        Self {
            next: Mutex::new(first),
            moved: Condvar::new(),
            end,
            notify_at: AtomicU64::new(first),
            #[cfg(pbfhogg_test_hooks)]
            invocation: invocation.clone(),
        }
    }

    /// The next window `[start, end)` for a warmer, waiting while every
    /// window in reach is claimed; `None` once the file or the read is done.
    fn claim(&self, shared: &Shared) -> Option<(u64, u64)> {
        let lookahead = POSITIONAL_WINDOW_BYTES.saturating_mul(POSITIONAL_SPECULATORS as u64);
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        // loop-ends: discovery crossing a window or a stop notifies `moved`
        loop {
            if shared.stopped() || *next >= self.end {
                return None;
            }
            let frontier = shared.frontier.load(Relaxed);
            // Windows the walk has entered are its own now.
            while *next < self.end && next.saturating_add(POSITIONAL_WINDOW_BYTES) <= frontier {
                *next = next.saturating_add(POSITIONAL_WINDOW_BYTES);
            }
            if *next >= self.end {
                return None;
            }
            if *next < frontier.saturating_add(lookahead) {
                let start = *next;
                *next = start.saturating_add(POSITIONAL_WINDOW_BYTES);
                return Some((start, (*next).min(self.end)));
            }
            #[cfg(pbfhogg_test_hooks)]
            self.invocation.faults().on_positional_claim_wait();
            next = self
                .moved
                .wait(next)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Discovery moved to `frontier`: wake the warmers when it crossed into
    /// another window.
    fn advanced(&self, frontier: u64) {
        if frontier >= self.notify_at.load(Relaxed) {
            self.notify_at
                .store(frontier.saturating_add(POSITIONAL_WINDOW_BYTES), Relaxed);
            self.wake();
        }
    }

    fn wake(&self) {
        drop(self.next.lock().unwrap_or_else(PoisonError::into_inner));
        self.moved.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Items between the threads
// ---------------------------------------------------------------------------

/// A kept body's read, as its reader returns it.
#[allow(
    clippy::large_enum_variant,
    reason = "one per kept frame, sent once and moved once into the raw channel's item"
)]
enum BodyOutcome {
    /// The read failed: the payload's error (a short read is the walk's
    /// payload truncation), unlocated.
    Read(Error),
    /// The body was read and its envelope parsed (or the frame is opaque and
    /// the bytes were dropped unparsed: `None`). The envelope outcome is
    /// judged after the partial-index observation.
    Done(Option<Result<Blob>>),
}

/// A body read for a reader thread. Its result goes back through `tx`; a
/// job dropped unread (a stopped read, or the last reader gone) drops `tx`,
/// which release sees as the reader side having closed.
struct Job {
    header: WireBlobHeader,
    id: FrameId,
    payload_start: u64,
    data_size: usize,
    frame_len: usize,
    parse: bool,
    tx: SyncSender<BodyOutcome>,
}

/// The body readers' job queue. The readers own its receive side: when the
/// last of them exits, for any reason, the receiver goes and with it every
/// queued job, so release never waits on a job no reader will take.
struct JobQueue {
    rx: Mutex<Option<Receiver<Job>>>,
    live: AtomicUsize,
}

/// One reader's membership of the [`JobQueue`]. Made before the reader is
/// spawned and moved into it, so a refused spawn drops it too.
struct Member<'a>(&'a JobQueue);

impl<'a> Member<'a> {
    fn join(queue: &'a JobQueue) -> Self {
        queue.live.fetch_add(1, Relaxed);
        Self(queue)
    }
}

impl Drop for Member<'_> {
    fn drop(&mut self) {
        if self.0.live.fetch_sub(1, Relaxed) == 1 {
            drop(
                self.0
                    .rx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
            );
        }
    }
}

/// One frame decided by discovery, in file order.
enum Release<'a> {
    /// Passed over by its extent: a data frame the filter rejected.
    Skipped {
        completion: FrameCompletion,
        indexed: Option<bool>,
        warning: Option<IndexWarning>,
        frame_end: u64,
    },
    /// Its body is being read.
    Kept {
        completion: FrameCompletion,
        indexed: Option<bool>,
        warning: Option<IndexWarning>,
        outcome: Receiver<BodyOutcome>,
        permit: Permit<'a>,
        frame_end: u64,
        /// The walk's refusal of this frame's declared extent: reported if
        /// the body read itself does not fail first. The walk ends here.
        overrun: Option<Error>,
    },
    /// The walk ended in an error at this point (located already).
    Failed {
        warning: Option<IndexWarning>,
        err: Error,
    },
    /// The walk reached a clean end of the input.
    End {
        warning: Option<IndexWarning>,
        read_past_size: bool,
    },
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

/// Stage 1 of `run_pipeline` for a positional input: send the kept blobs of
/// `input` in file order into `raw_tx`, numbered as the stream numbers them,
/// and the first error as the last item. `pool_ready` is set once the
/// pipeline's decode pool is built; the optional warmers wait for it.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn feed(
    input: PositionalInput,
    filter: &BlobFilter,
    raw_tx: &SyncSender<RawItem>,
    diagnostics: &crate::host::Diagnostics,
    invocation: &crate::host::Recorder,
    pipeline_stop: &AtomicBool,
    pool_ready: &AtomicBool,
) {
    let PositionalInput {
        mut frames,
        file,
        file_size,
        direct_align,
        evict,
        skip_unknown,
    } = input;
    let path = frames.path().cloned();
    let cancel = frames.cancel_token().clone();
    let guard = frames.detach_partial_index();
    frames.defer_index_warnings();
    let start = frames.position().unwrap_or(0);
    if direct_align.is_none() {
        // No kernel readahead on this description: the walk's probes and the
        // body reads are exact, and readahead would pull in the payloads the
        // walk passes over. Measured cost: on an unindexed file under a kind
        // filter nothing is passed over, every body is read, and planet runs
        // about 7 % slower than the stream it replaced (28.0 s against
        // 26.2 s on bygg, reference/performance/read-pipeline.md); left as is
        // pending the maintainer's decision.
        #[cfg(target_os = "linux")]
        crate::fadvise::advise(&file, 0, 0, crate::fadvise::Hint::Random, &cancel);
    }
    let shared = Shared {
        stop: AtomicBool::new(false),
        frontier: AtomicU64::new(start),
        budget: Budget::new(&cancel),
        windows: Windows::new(start, file_size, &cancel),
        probes: ProbeCache::default(),
    };
    let ctx = Ctx {
        file: &file,
        file_size,
        direct_align,
        path: path.as_ref(),
        invocation,
        shared: &shared,
    };
    let ctx = &ctx;
    let (job_tx, job_rx) = channel::<Job>();
    let queue = JobQueue {
        rx: Mutex::new(Some(job_rx)),
        live: AtomicUsize::new(0),
    };
    let queue = &queue;
    let ends = Ends {
        evict,
        cancel: &cancel,
        raw_tx,
        diagnostics,
        pipeline_stop,
    };
    let ends = &ends;
    crate::threads::scope(&cancel, |scope| {
        let (release_tx, release_rx) = sync_channel::<Release<'_>>(POSITIONAL_RELEASE_DEPTH);
        // First, so the read is ended on every way out of this body.
        let exit = StopOnExit {
            shared: &shared,
            rx: Some(release_rx),
        };
        let mut releaser = Releaser::new(ctx, guard, ends, filter);
        // The walk's handoff to discovery. The one sender lives in this
        // body, so it drops before the scope joins: a discovery thread still
        // waiting for the walk (this body returned or unwound) wakes and
        // returns, dropping the job sender, which wakes the reader.
        let (handoff_tx, handoff_rx) = sync_channel::<Handoff>(1);
        let mut senders = Some((job_tx, release_tx, handoff_rx));
        // The threads, every one optional: the read starts serially on this
        // thread and moves to the threaded shape (one body reader and
        // discovery) once the pipeline's decode pool is built, so none of
        // them takes a thread the pipeline's required startup needs. A
        // refused one leaves the read serial; nothing is refused.
        let mut promote = || -> bool {
            let Some((job_tx, release_tx, handoff_rx)) = senders.take() else {
                return false;
            };
            let member = Member::join(queue);
            if scope
                .spawn_optional(move || body_reader(ctx, member))
                .is_err()
            {
                return false;
            }
            // Owns both senders: when the walk ends, release sees the end of
            // the frames and the readers the end of the jobs. A refused spawn
            // drops them with it, so the reader above sees the jobs end.
            let discovery = move || {
                let (job_tx, release_tx) = (job_tx, release_tx);
                let Ok((src, frames)) = handoff_rx.recv() else {
                    return;
                };
                discover(ctx, src, frames, filter, skip_unknown, &job_tx, &release_tx);
                #[cfg(pbfhogg_test_hooks)]
                ctx.invocation.faults().on_positional_discovery_exit();
            };
            scope.spawn_optional(discovery).is_ok()
        };
        let promoted = serial(
            ctx,
            frames,
            filter,
            skip_unknown,
            &mut releaser,
            &Promotion {
                pool_ready,
                handoff: &handoff_tx,
            },
            &mut promote,
        );
        if !promoted {
            drop(exit);
            return;
        }
        // Threaded: the further body readers, then (input past one window)
        // the warmers. A refused one is one fewer.
        for _ in 1..POSITIONAL_BODY_READERS {
            let member = Member::join(queue);
            if scope
                .spawn_optional(move || body_reader(ctx, member))
                .is_err()
            {
                break;
            }
        }
        // At most one warmer per window past the one the read started in,
        // and at most `POSITIONAL_SPECULATORS`, so a short input does not
        // spawn the whole set. Counted from the read's start, so walk
        // progress can still leave a warmer nothing to claim.
        let windows = file_size
            .saturating_sub(start.saturating_add(POSITIONAL_WINDOW_BYTES))
            .div_ceil(POSITIONAL_WINDOW_BYTES);
        let warmers = usize::try_from(windows).map_or(POSITIONAL_SPECULATORS, |windows| {
            windows.min(POSITIONAL_SPECULATORS)
        });
        for _ in 0..warmers {
            if scope.spawn_optional(move || warm_windows(ctx)).is_err() {
                break;
            }
        }
        if let Some(rx) = exit.rx.as_ref() {
            releaser.drain(rx);
        }
        drop(exit);
    });
}

/// The walk as it crosses to discovery: its source parked off any
/// transport (`PreadSource::swap_transport`), and its state.
type Handoff = (PreadSource<()>, Frames<Detached>);

/// When and where the serial read moves to the threaded shape.
struct Promotion<'a> {
    /// Set once the pipeline's decode pool is built.
    pool_ready: &'a AtomicBool,
    /// Discovery's wait for the walk.
    handoff: &'a SyncSender<Handoff>,
}

/// Run the read serially on this thread, the walk, the kept bodies' reads
/// and release in turn, until it ends (`false`) or moves to the threaded
/// shape (`true`): between frames, once the decode pool is built, `promote`
/// starts a body reader and discovery, and the walk goes to discovery;
/// a refused one leaves the read serial for good.
fn serial(
    ctx: &Ctx<'_>,
    frames: Frames<Detached>,
    filter: &BlobFilter,
    skip_unknown: bool,
    releaser: &mut Releaser<'_, '_>,
    promotion: &Promotion<'_>,
    promote: &mut dyn FnMut() -> bool,
) -> bool {
    let Some(pos) = frames.position() else {
        return false;
    };
    #[cfg(feature = "linux-direct-io")]
    if let Some(align) = ctx.direct_align {
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "the serial walk's own source, made and used on this thread only; a \
                      promotion moves the walk to discovery without it"
        )]
        let direct = Arc::new(crate::read::direct_positional::DirectPositional::shared(
            Arc::clone(ctx.file),
            align,
            ctx.invocation,
        ));
        let source =
            PreadSource::probing_from(direct, ctx.file_size, pos, frames.cancel_token().clone());
        return serial_walk(
            ctx,
            frames.attach(source),
            filter,
            skip_unknown,
            releaser,
            promotion,
            promote,
        );
    }
    let source = PreadSource::probing_from(
        Arc::clone(ctx.file),
        ctx.file_size,
        pos,
        frames.cancel_token().clone(),
    );
    serial_walk(
        ctx,
        frames.attach(source),
        filter,
        skip_unknown,
        releaser,
        promotion,
        promote,
    )
}

fn serial_walk<P: Positional>(
    ctx: &Ctx<'_>,
    mut frames: Frames<PreadSource<P>>,
    filter: &BlobFilter,
    skip_unknown: bool,
    releaser: &mut Releaser<'_, '_>,
    promotion: &Promotion<'_>,
    promote: &mut dyn FnMut() -> bool,
) -> bool {
    let pipeline_stop = releaser.ends.pipeline_stop;
    let mut read = BodyRead::new(ctx);
    let mut serial_only = false;
    #[cfg(pbfhogg_test_hooks)]
    let promote_at = ctx
        .invocation
        .faults()
        .positional_promote_at
        .load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(pbfhogg_test_hooks)]
    let mut frame = 0_usize;
    // loop-ends: each pass completes one frame; the walk's end, an error, a
    // stop, a closed raw channel or the move to the threaded shape ends it
    loop {
        // Under the hooks a test fixes the frame boundary the move happens
        // at (waiting there for the decode pool); otherwise it is the first
        // boundary after the pool is built, the start of the walk included.
        #[cfg(pbfhogg_test_hooks)]
        let ready = {
            let at = frame == promote_at;
            frame += 1;
            if at {
                ctx.invocation.faults().on_positional_promote(|| {
                    promotion.pool_ready.load(Relaxed) || pipeline_stop.load(Relaxed)
                });
            }
            at && promotion.pool_ready.load(Relaxed)
        };
        #[cfg(not(pbfhogg_test_hooks))]
        let ready = promotion.pool_ready.load(Relaxed);
        // After the hook's wait, which a failed decode pool also ends: no
        // probe and no body read once the pipeline is stopping.
        if ctx.shared.stopped() || pipeline_stop.load(Relaxed) {
            return false;
        }
        if !serial_only && ready {
            if !promote() {
                serial_only = true;
            } else {
                let Some(pos) = frames.position() else {
                    return false;
                };
                // Before the walk moves: warmers claim against it.
                ctx.shared.frontier.store(pos, Relaxed);
                let Ok((src, parked)) = frames.detach() else {
                    releaser.internal("the positional walk could not move between frames");
                    return false;
                };
                let (_, src) = src.swap_transport(Arc::new(()));
                if promotion.handoff.send((src, parked)).is_err() {
                    // Discovery is gone without its walk: it can only have
                    // unwound, which the scope re-raises.
                    if !ctx.shared.stopped() {
                        releaser
                            .internal("the positional header walk ended before taking the walk");
                    }
                    return false;
                }
                return true;
            }
        }
        let mut inline = |job: Job| {
            run_job(ctx, &mut read, job);
            true
        };
        let Some((item, last)) = next_item(ctx, &mut frames, filter, skip_unknown, &mut inline)
        else {
            return false;
        };
        if !releaser.step(item) || last {
            return false;
        }
    }
}

/// What the threads of one read borrow.
struct Ctx<'a> {
    file: &'a Arc<File>,
    file_size: u64,
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    direct_align: Option<usize>,
    path: Option<&'a Arc<Path>>,
    invocation: &'a crate::host::Recorder,
    shared: &'a Shared,
}

impl Ctx<'_> {
    fn location(&self, id: FrameId) -> Location {
        Location::new(self.path, id.ordinal, id.start.map(ByteOffset))
    }
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Discovery: the walk handed over by the serial start, put back on a
/// transport of this thread's own and run to its end.
fn discover<'a>(
    ctx: &Ctx<'a>,
    src: PreadSource<()>,
    frames: Frames<Detached>,
    filter: &BlobFilter,
    skip_unknown: bool,
    job_tx: &Sender<Job>,
    release_tx: &SyncSender<Release<'a>>,
) {
    #[cfg(feature = "linux-direct-io")]
    if let Some(align) = ctx.direct_align {
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "the walk's own transport, made and used on the discovery thread only"
        )]
        let direct = Arc::new(Consulting {
            inner: crate::read::direct_positional::DirectPositional::shared(
                Arc::clone(ctx.file),
                align,
                ctx.invocation,
            ),
            probes: &ctx.shared.probes,
            metrics: ctx.invocation.metrics(),
        });
        let (_, source) = src.swap_transport(direct);
        return walk_frames(
            ctx,
            frames.attach(source),
            filter,
            skip_unknown,
            job_tx,
            release_tx,
        );
    }
    let (_, source) = src.swap_transport(Arc::clone(ctx.file));
    walk_frames(
        ctx,
        frames.attach(source),
        filter,
        skip_unknown,
        job_tx,
        release_tx,
    );
}

fn walk_frames<'a, P: Positional>(
    ctx: &Ctx<'a>,
    mut frames: Frames<PreadSource<P>>,
    filter: &BlobFilter,
    skip_unknown: bool,
    job_tx: &Sender<Job>,
    release_tx: &SyncSender<Release<'a>>,
) {
    let shared = ctx.shared;
    let mut queued = |job: Job| job_tx.send(job).is_ok();
    // loop-ends: each pass decides one frame; the end of the input, an
    // error, a stop or a closed release channel ends it
    loop {
        if shared.stopped() {
            return;
        }
        let Some((item, last)) = next_item(ctx, &mut frames, filter, skip_unknown, &mut queued)
        else {
            return;
        };
        if release_tx.send(item).is_err() || last {
            return;
        }
        if let Some(pos) = frames.position() {
            shared.frontier.store(pos, Relaxed);
            shared.windows.advanced(pos);
        }
    }
}

/// The walk's next frame decided: its release item and whether the walk
/// ends with it, or `None` when the read stopped meanwhile. A kept body's
/// read goes to `sink` (false: no reader will take it), the body readers'
/// queue or, on the serial start, a read right here.
fn next_item<'a, P: Positional>(
    ctx: &Ctx<'a>,
    frames: &mut Frames<PreadSource<P>>,
    filter: &BlobFilter,
    skip_unknown: bool,
    sink: &mut dyn FnMut(Job) -> bool,
) -> Option<(Release<'a>, bool)> {
    Some(match frames.next_header() {
        Ok(Some(header)) => return decide(ctx, frames, header, filter, skip_unknown, sink),
        Ok(None) => (
            Release::End {
                warning: frames.take_index_warning(),
                read_past_size: frames.src.read_past_size(),
            },
            true,
        ),
        Err(err) => (
            Release::Failed {
                warning: frames.take_index_warning(),
                err,
            },
            true,
        ),
    })
}

/// Decide one frame whose header was just read (see [`next_item`]).
fn decide<'a, P: Positional>(
    ctx: &Ctx<'a>,
    frames: &mut Frames<PreadSource<P>>,
    header: FrameHeader,
    filter: &BlobFilter,
    skip_unknown: bool,
    sink: &mut dyn FnMut(Job) -> bool,
) -> Option<(Release<'a>, bool)> {
    let warning = frames.take_index_warning();
    let FrameHeader {
        id,
        header_len,
        data_size,
        header,
    } = header;
    let payload_start = id.start.unwrap_or(0) + 4 + header_len as u64;
    let frame_end = payload_start + data_size as u64;
    let (keep, parse, indexed) = match header.blob_type {
        BlobKind::OsmData => {
            let index = header.index();
            let indexed = Some(index.is_some());
            (
                !should_skip_blob(filter, &header, index.as_ref()),
                true,
                indexed,
            )
        }
        BlobKind::Unknown(_) => (true, !skip_unknown, None),
        // The walk refuses any OSMHeader after the first frame.
        BlobKind::OsmHeader => (true, true, None),
    };
    // The payload's declared extent, checked as a skip.
    let extent = frames.skip_payload_completed();
    if !keep {
        return Some(match extent {
            Ok(completion) => (
                Release::Skipped {
                    completion,
                    indexed,
                    warning,
                    frame_end,
                },
                false,
            ),
            Err(err) => (Release::Failed { warning, err }, true),
        });
    }
    // A kept body is read at its declared length even when the extent runs
    // past the input, as the stream reads it: a read error inside the bytes
    // that are there comes before the truncation.
    let (completion, overrun) = match extent {
        Ok(completion) => (completion, None),
        Err(err) => (
            FrameCompletion {
                id,
                readable_index: None,
            },
            Some(err),
        ),
    };
    let last = overrun.is_some();
    let permit = ctx
        .shared
        .budget
        .acquire(data_size as u64, &ctx.shared.stop)?;
    let (tx, outcome) = sync_channel(1);
    let job = Job {
        header,
        id,
        payload_start,
        data_size,
        frame_len: 4 + header_len + data_size,
        parse,
        tx,
    };
    if !sink(job) {
        return None;
    }
    Some((
        Release::Kept {
            completion,
            indexed,
            warning,
            outcome,
            permit,
            frame_end,
            overrun,
        },
        last,
    ))
}

// ---------------------------------------------------------------------------
// Body readers
// ---------------------------------------------------------------------------

#[allow(
    clippy::needless_pass_by_value,
    reason = "held for its drop: the last member to go closes the queue"
)]
fn body_reader(ctx: &Ctx<'_>, member: Member<'_>) {
    let queue = member.0;
    let mut read = BodyRead::new(ctx);
    // loop-ends: each pass takes one job; the job channel closing, the
    // queue gone or a stop ends it
    loop {
        let job = {
            let rx = queue.rx.lock().unwrap_or_else(PoisonError::into_inner);
            match rx.as_ref() {
                Some(rx) => rx.recv(),
                None => return,
            }
        };
        let Ok(job) = job else { return };
        if ctx.shared.stopped() {
            // Dropped unread: its sender goes with it.
            return;
        }
        run_job(ctx, &mut read, job);
    }
}

/// Read one kept body and send its outcome to the frame's release.
fn run_job(ctx: &Ctx<'_>, read: &mut BodyRead<'_>, job: Job) {
    #[cfg(pbfhogg_test_hooks)]
    if let Some(e) = ctx.invocation.faults().on_positional_body_read() {
        drop(job.tx.send(BodyOutcome::Read(e.into())));
        return;
    }
    {
        let outcome = match read.read(job.payload_start, job.data_size) {
            Err(err) => BodyOutcome::Read(err),
            Ok(body) => {
                let metrics = &ctx.invocation.metrics().pipeline;
                metrics.positional_body_reads.fetch_add(1, Relaxed);
                metrics
                    .positional_body_bytes
                    .fetch_add(job.data_size as u64, Relaxed);
                if job.parse {
                    BodyOutcome::Done(Some(
                        RawFrame::new(job.header, Bytes::from(body), job.id, job.frame_len)
                            .into_blob(ctx.path),
                    ))
                } else {
                    BodyOutcome::Done(None)
                }
            }
        };
        // Release gone: the read is ending.
        drop(job.tx.send(outcome));
    }
}

/// How a body reader reads: by position on the shared file, through the
/// page cache, or `O_DIRECT` through an aligned scratch of its own.
enum BodyRead<'a> {
    Buffered(&'a File),
    #[cfg(feature = "linux-direct-io")]
    Direct {
        file: &'a File,
        scratch: crate::read::direct_positional::AlignedScratch,
        invocation: &'a crate::host::Recorder,
    },
}

impl<'a> BodyRead<'a> {
    fn new(ctx: &Ctx<'a>) -> Self {
        #[cfg(feature = "linux-direct-io")]
        if let Some(align) = ctx.direct_align {
            return Self::Direct {
                file: ctx.file,
                scratch: crate::read::direct_positional::AlignedScratch::new(align),
                invocation: ctx.invocation,
            };
        }
        Self::Buffered(ctx.file)
    }

    /// The `len` body bytes at `offset`. A short read is the walk's payload
    /// truncation, so a file that ends early words it the same. The direct
    /// read's zero-filled copy out of the scratch was measured as a suspect
    /// for the direct read's gap to the buffered one on planet and cleared:
    /// these reads summed about 0.5 s over all readers of a 1 s read
    /// (`pipeline_positional_direct_body_wait_ns`).
    fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        use std::os::unix::fs::FileExt as _;
        let mut body = vec![0_u8; len];
        let read = match self {
            Self::Buffered(file) => file.read_exact_at(&mut body, offset),
            #[cfg(feature = "linux-direct-io")]
            Self::Direct {
                file,
                scratch,
                invocation,
            } => {
                let began = std::time::Instant::now();
                let read = crate::read::direct_positional::read_aligned(
                    &mut body,
                    offset,
                    scratch,
                    |dst, at| file.read_at(dst, at),
                );
                invocation
                    .metrics()
                    .pipeline
                    .positional_direct_body_wait_ns
                    .fetch_add(
                        u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX),
                        Relaxed,
                    );
                // A large body must not pin its aligned span here, failed
                // or not.
                scratch.release_outlier(invocation);
                read
            }
        };
        match read {
            Ok(()) => Ok(body),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                Err(super::frame::payload_truncated(len, Some(offset)))
            }
            Err(e) => Err(e.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Release
// ---------------------------------------------------------------------------

/// Where release's results and side effects go.
struct Ends<'a> {
    evict: bool,
    cancel: &'a crate::host::Invocation,
    raw_tx: &'a SyncSender<RawItem>,
    diagnostics: &'a crate::host::Diagnostics,
    pipeline_stop: &'a AtomicBool,
}

impl Ends<'_> {
    fn send(&self, ctx: &Ctx<'_>, seq: usize, item: Result<Blob>) -> bool {
        crate::counters::send_recording_wait(
            self.raw_tx,
            (seq, item),
            &ctx.invocation.metrics().pipeline.raw_send_wait_ns,
        )
        .is_ok()
    }

    /// Report a frame's deferred indexdata warning when release reaches it.
    fn publish(&self, ctx: &Ctx<'_>, warning: Option<IndexWarning>) {
        if let Some(warning) = warning {
            crate::blob::warn_unrecognised_indexdata(
                self.diagnostics,
                self.cancel,
                warning.len,
                crate::blob::BlobSite {
                    source: ctx.path.map(|p| &**p),
                    offset: warning.offset,
                },
            );
        }
    }

    /// Evict the consumed prefix, when the reader asked for it.
    fn evict(&self, ctx: &Ctx<'_>, frame_end: u64) {
        #[cfg(target_os = "linux")]
        if self.evict {
            crate::file_reader::FileReader::evict_prefix_of(ctx.file, frame_end, self.cancel);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (ctx, frame_end);
    }
}

/// Release: completes the frames in file order (see the module doc), from
/// the serial start and then, if the read moves, from discovery's channel.
/// One state across both: the partial-index guard, the raw numbering, the
/// unindexed-filter note.
struct Releaser<'c, 'e> {
    ctx: &'c Ctx<'c>,
    guard: Option<PartialIndexGuard<FrameId>>,
    ends: &'e Ends<'e>,
    unindexed: UnindexedFilterNote,
    seq: usize,
    #[cfg(pbfhogg_test_hooks)]
    ordinal: usize,
}

impl<'c, 'e> Releaser<'c, 'e> {
    fn new(
        ctx: &'c Ctx<'c>,
        guard: Option<PartialIndexGuard<FrameId>>,
        ends: &'e Ends<'e>,
        filter: &BlobFilter,
    ) -> Self {
        Self {
            ctx,
            guard,
            ends,
            unindexed: UnindexedFilterNote::new(Some(filter)),
            seq: 0,
            #[cfg(pbfhogg_test_hooks)]
            ordinal: 0,
        }
    }

    /// Report a broken invariant as the read's last item.
    fn internal(&self, what: &'static str) {
        self.ends
            .send(self.ctx, self.seq, Err(Error::internal(what)));
    }

    /// Complete discovery's frames until the walk ends.
    fn drain(&mut self, frames: &Receiver<Release<'_>>) {
        // loop-ends: each pass completes one frame; the walk's end, an error
        // or a closed raw channel ends it
        while let Ok(item) = frames.recv() {
            if !self.step(item) {
                return;
            }
        }
        // The walk's channel closed with no end and no error: only a stop
        // (or a walk that unwound, which the scope re-raises) does that, so
        // anything else is a broken invariant, never a short read reported
        // as complete.
        if !self.ctx.shared.stopped() {
            self.internal("the positional header walk ended without reaching the end of the input");
        }
    }

    /// Complete one frame; `false` once the read is over.
    #[allow(clippy::too_many_lines)]
    fn step(&mut self, item: Release<'_>) -> bool {
        let (ctx, ends) = (self.ctx, self.ends);
        let metrics = &ctx.invocation.metrics().pipeline;
        let seq = self.seq;
        #[cfg(pbfhogg_test_hooks)]
        {
            ctx.invocation.faults().on_positional_release(self.ordinal);
            self.ordinal += 1;
        }
        if ends.pipeline_stop.load(Relaxed) {
            return false;
        }
        match item {
            Release::Failed { warning, err } => {
                ends.publish(ctx, warning);
                ends.send(ctx, seq, Err(err));
                false
            }
            Release::End {
                warning,
                read_past_size,
            } => {
                ends.publish(ctx, warning);
                if let Some(err) = walk_end(ctx, read_past_size) {
                    ends.send(ctx, seq, Err(err));
                }
                false
            }
            Release::Skipped {
                completion,
                indexed,
                warning,
                frame_end,
            } => {
                ends.publish(ctx, warning);
                if let Some(guard) = self.guard.as_mut()
                    && let Err(err) = guard.commit(completion, |id| ctx.location(id))
                {
                    ends.send(ctx, seq, Err(err));
                    return false;
                }
                ends.evict(ctx, frame_end);
                metrics.blobs_skipped_by_filter.fetch_add(1, Relaxed);
                self.unindexed
                    .observe(indexed, ends.diagnostics, ctx.invocation);
                true
            }
            Release::Kept {
                completion,
                indexed,
                warning,
                outcome,
                permit,
                frame_end,
                overrun,
            } => {
                ends.publish(ctx, warning);
                // The payload's read first.
                let envelope = match outcome.recv() {
                    Ok(BodyOutcome::Done(envelope)) => envelope,
                    Ok(BodyOutcome::Read(err)) => {
                        ends.send(ctx, seq, Err(err.locate(ctx.location(completion.id))));
                        return false;
                    }
                    Err(_) => {
                        // No reader will answer: the read is ending, or every
                        // reader is gone.
                        if !ctx.shared.stopped() {
                            let err = Error::internal(
                                "the positional read's body readers exited before reading this frame",
                            )
                            .locate(ctx.location(completion.id));
                            ends.send(ctx, seq, Err(err));
                        }
                        return false;
                    }
                };
                if let Some(err) = overrun {
                    // The read at the declared length succeeded past the
                    // captured size: the file grew, it is not truncated.
                    ends.send(ctx, seq, Err(walk_end(ctx, true).unwrap_or(err)));
                    return false;
                }
                // Then the partial-index observation.
                if let Some(guard) = self.guard.as_mut()
                    && let Err(err) = guard.commit(completion, |id| ctx.location(id))
                {
                    ends.send(ctx, seq, Err(err));
                    return false;
                }
                ends.evict(ctx, frame_end);
                // Then the envelope.
                match envelope {
                    None => {}
                    Some(Err(err)) => {
                        ends.send(ctx, seq, Err(err));
                        return false;
                    }
                    Some(Ok(blob)) => {
                        self.unindexed
                            .observe(indexed, ends.diagnostics, ctx.invocation);
                        if !ends.send(ctx, seq, Ok(blob)) {
                            return false;
                        }
                        self.seq += 1;
                    }
                }
                drop(permit);
                true
            }
        }
    }
}

/// The end of the input walk: the refusal of an input found shorter than
/// the size captured at the start, or whose reads returned bytes past it.
fn walk_end(ctx: &Ctx<'_>, read_past_size: bool) -> Option<Error> {
    let at = Location::new(ctx.path, None, None);
    if read_past_size {
        return Some(
            Error::io_kind(
                std::io::ErrorKind::InvalidData,
                format!(
                    "the input's reads returned bytes past its reported size of {} bytes",
                    ctx.file_size
                ),
            )
            .locate(at),
        );
    }
    // An fstat that fails says nothing about the size; the extents were all
    // checked against the size captured at the start.
    let now = ctx.file.metadata().ok()?.len(); // ok-deliberate: no evidence of a shrink
    (now < ctx.file_size).then(|| {
        Error::io_kind(
            std::io::ErrorKind::UnexpectedEof,
            format!(
                "the input shrank from {} to {now} bytes during the read",
                ctx.file_size
            ),
        )
        .locate(at)
    })
}

// ---------------------------------------------------------------------------
// Warmers
// ---------------------------------------------------------------------------

/// The bytes a data frame's `BlobHeader` starts with: field 1 (`type`),
/// length 7, `OSMData`. Every writer puts the type first; a header that
/// does not is only never warmed.
const DATA_HEADER_START: &[u8] = b"\x0a\x07OSMData";

/// The bytes of a length prefix followed by [`DATA_HEADER_START`].
const SEED_LEN: usize = 4 + DATA_HEADER_START.len();

/// A warmer: on buffered input its probes warm the page cache the walk
/// reads through; on `O_DIRECT` input, which bypasses it, they are kept for
/// the walk in the read's probe cache.
fn warm_windows(ctx: &Ctx<'_>) {
    #[cfg(feature = "linux-direct-io")]
    if let Some(align) = ctx.direct_align {
        // This thread's own transport: `DirectPositional` stays on the
        // thread that made it.
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "a warmer's own transport, made and used on its thread only"
        )]
        let transport = Arc::new(Recording {
            inner: crate::read::direct_positional::DirectPositional::shared(
                Arc::clone(ctx.file),
                align,
                ctx.invocation,
            ),
            probes: &ctx.shared.probes,
        });
        return warm_windows_over(ctx, &transport);
    }
    warm_windows_over(ctx, ctx.file);
}

fn warm_windows_over<P: Positional>(ctx: &Ctx<'_>, transport: &Arc<P>) {
    let shared = ctx.shared;
    let mut chunk = vec![0_u8; POSITIONAL_SEED_CHUNK_BYTES];
    let counted = &ctx
        .invocation
        .metrics()
        .pipeline
        .positional_seed_search_bytes;
    let give_up = |at: u64| shared.stopped() || shared.frontier.load(Relaxed) >= at;
    while let Some((start, end)) = shared.windows.claim(shared) {
        let window = SeedWindow {
            start,
            end,
            file_size: ctx.file_size,
        };
        if let Some(seed) = seed(&**transport, window, &mut chunk, counted, give_up) {
            warm(ctx, transport, seed, end);
        }
    }
}

/// The window [`seed`] searches, `[start, end)`, in a file of `file_size`
/// bytes.
#[derive(Clone, Copy)]
struct SeedWindow {
    start: u64,
    end: u64,
    file_size: u64,
}

/// A plausible frame start in the first `POSITIONAL_SEED_SEARCH_BYTES` of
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
        file_size,
    } = window;
    let limit = start.saturating_add(POSITIONAL_SEED_SEARCH_BYTES).min(end);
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
/// on `O_DIRECT` input) when the real walk reaches them. Every failure only
/// ends the warming.
fn warm<P: Positional>(ctx: &Ctx<'_>, transport: &Arc<P>, seed: u64, end: u64) {
    let shared = ctx.shared;
    let source = PreadSource::probing_from(
        Arc::clone(transport),
        ctx.file_size,
        seed,
        crate::host::Invocation::new(),
    );
    let fields = HeaderFields {
        tagdata: false,
        indexdata: false,
        waymembers: false,
    };
    let mut walk = Frames::new(source, Some(seed), fields);
    let steps = &ctx
        .invocation
        .metrics()
        .pipeline
        .positional_speculative_steps;
    // loop-ends: each pass takes one header step; the window's end, the
    // walk overtaking it, a stop or a broken chain ends it
    loop {
        let Some(pos) = walk.position() else { return };
        if pos >= end || shared.stopped() || shared.frontier.load(Relaxed) >= pos {
            return;
        }
        steps.fetch_add(1, Relaxed);
        match walk.next_header() {
            Ok(Some(_)) => {
                if walk.skip_payload().is_err() {
                    return;
                }
                #[cfg(pbfhogg_test_hooks)]
                ctx.invocation.faults().on_positional_warm_step();
            }
            Ok(None) | Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find_seed;

    /// The probe cache serves only a request for exactly the range a warmer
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

    /// A budget full by bytes or by count makes the next acquisition wait,
    /// and the read's stop alone wakes it, every permit still held, to give
    /// up; the first frame is admitted whatever its size.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_body_budget_admits_by_count_and_bytes_and_a_stop_wakes_its_waiter() {
        use super::{Budget, Shared, Windows};
        use crate::tunables::{POSITIONAL_BODY_BYTES, POSITIONAL_BODY_FRAMES};
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

        // Fill a fresh budget with `held` (one permit per byte count), then
        // a one-byte acquisition must wait, and the stop alone, every permit
        // still held, must wake it to give up.
        let full = |label: &'static str, held: &[u64]| {
            let invocation = crate::host::Invocation::new();
            let faults = invocation.faults();
            let shared = Shared {
                stop: AtomicBool::new(false),
                frontier: AtomicU64::new(0),
                budget: Budget::new(&invocation),
                windows: Windows::new(0, 0, &invocation),
                probes: super::ProbeCache::default(),
            };
            let permits: Vec<_> = held
                .iter()
                .map(|&bytes| shared.budget.acquire(bytes, &shared.stop).unwrap())
                .collect();
            let (gave_up, ()) = crate::test_support::with_parked_thread(
                label,
                || shared.budget.acquire(1, &shared.stop).is_none(),
                || shared.stop(),
                || {
                    assert!(
                        faults.wait_for(|| faults.positional_budget_waits.load(Relaxed) > 0),
                        "{label}: the waiter never found the budget full"
                    );
                    shared.stop();
                },
            );
            assert!(
                gave_up,
                "{label}: the waiter was admitted past a full budget"
            );
            drop(permits);
            assert_eq!(*shared.budget.held.lock().unwrap(), (0, 0));
        };
        // By bytes: one frame holding every byte.
        full(
            "the byte-full budget's waiter did not wake on the stop",
            &[POSITIONAL_BODY_BYTES],
        );
        // By count: a frame per slot, one byte each.
        full(
            "the count-full budget's waiter did not wake on the stop",
            &[1; POSITIONAL_BODY_FRAMES],
        );
        // The first frame is admitted whatever its size.
        let invocation = crate::host::Invocation::new();
        let budget = Budget::new(&invocation);
        // A regression parks this acquisition with no one to wake it.
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "the first frame was not admitted whatever its size",
        );
        let huge = budget
            .acquire(POSITIONAL_BODY_BYTES * 2, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(*budget.held.lock().unwrap(), (1, POSITIONAL_BODY_BYTES * 2));
        drop(huge);
        assert_eq!(*budget.held.lock().unwrap(), (0, 0));
    }

    /// A warmer claims every window in reach at once, then waits; discovery
    /// moving on wakes it to claim the next window, passing over windows
    /// discovery has entered; the read's stop wakes a waiting claim to give
    /// up.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_warmer_claim_waits_for_discovery_then_claims_the_next_window() {
        use super::{Budget, Shared, Windows};
        use crate::tunables::{POSITIONAL_SPECULATORS, POSITIONAL_WINDOW_BYTES as W};
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

        let s = POSITIONAL_SPECULATORS as u64;
        let fresh = |invocation: &crate::host::Invocation| Shared {
            stop: AtomicBool::new(false),
            frontier: AtomicU64::new(0),
            budget: Budget::new(invocation),
            windows: Windows::new(0, (s + 12) * W, invocation),
            probes: super::ProbeCache::default(),
        };
        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        let shared = fresh(&invocation);
        // The walk owns the first window; the next ones up to
        // `POSITIONAL_SPECULATORS` windows past the frontier are in reach.
        for i in 1..POSITIONAL_SPECULATORS as u64 {
            assert_eq!(shared.windows.claim(&shared), Some((i * W, (i + 1) * W)));
        }
        assert_eq!(faults.positional_claim_waits.load(Relaxed), 0);
        // Park a claim with nothing in reach; when it is seen waiting,
        // discovery moves to `frontier`. The count is taken before the
        // claim starts, since a spurious wake rings it again.
        let park_then_advance = |label: &'static str, frontier: u64| {
            let waits = faults.positional_claim_waits.load(Relaxed);
            let (claimed, ()) = crate::test_support::with_parked_thread(
                label,
                || shared.windows.claim(&shared),
                || shared.stop(),
                || {
                    assert!(
                        faults.wait_for(|| faults.positional_claim_waits.load(Relaxed) > waits),
                        "{label}: the claim never found every window in reach claimed"
                    );
                    shared.frontier.store(frontier, Relaxed);
                    shared.windows.advanced(frontier);
                },
            );
            claimed
        };
        // Discovery at the start of the fourth window brings three more
        // in reach.
        assert_eq!(
            park_then_advance("a claim did not wake when discovery moved on", 3 * W),
            Some((s * W, (s + 1) * W))
        );
        assert_eq!(
            shared.windows.claim(&shared),
            Some(((s + 1) * W, (s + 2) * W))
        );
        assert_eq!(
            shared.windows.claim(&shared),
            Some(((s + 2) * W, (s + 3) * W))
        );
        // Discovery jumping from before the cursor to the start of the
        // window two past it: the two windows it has entered are passed
        // over, and the one it stands at the start of is the next claimed.
        assert_eq!(
            park_then_advance("a claim did not wake when discovery jumped", (s + 5) * W),
            Some(((s + 5) * W, (s + 6) * W))
        );

        // The stop alone wakes a waiting claim, which gives up.
        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        let shared = fresh(&invocation);
        for _ in 1..POSITIONAL_SPECULATORS {
            assert!(shared.windows.claim(&shared).is_some());
        }
        let (claimed, ()) = crate::test_support::with_parked_thread(
            "a waiting claim did not wake on the stop",
            || shared.windows.claim(&shared),
            || shared.stop(),
            || {
                assert!(
                    faults.wait_for(|| faults.positional_claim_waits.load(Relaxed) > 0),
                    "the claim never found every window in reach claimed"
                );
                shared.stop();
            },
        );
        assert_eq!(claimed, None);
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
