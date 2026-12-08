//! Read-ahead for a buffered stream that rejects nothing: one optional thread
//! asking the kernel for the bytes ahead of the walk.
//!
//! The kernel reads ahead of a sequential reader by a bounded window, so one
//! thread reading front to back keeps only a few requests in flight. On the
//! bench host it got about half of what the drive delivers
//! (`reference/performance/read-pipeline.md`). The thread here keeps up to `STREAM_AHEAD_BYTES` advised (`WILLNEED`) past the end of
//! the walk's completed prefix, by byte range: it parses nothing, reads
//! nothing itself, and the walk's reads, errors and order are those of the
//! stream without it.
//!
//! Advice cannot be taken back, so only a caller that will read nearly
//! everything it reaches may start this: the operation grants it, never the
//! reader (`FileReader` also serves header probes and walks that pass
//! payloads over). Those are the pipelined read whose selection can reject
//! nothing (`super::pipeline`), the frame pool (`super::frame_pool`) and the
//! walks run under `Frames::with_read_ahead`. The grant covers the bytes of
//! the payloads such a walk still passes over unread, frames of unknown type:
//! advice by byte range can read them from the device and leave them cached,
//! a cost accepted because no real file carries enough of them to matter.
//!
//! The file's size is looked at once, at the start, and only to bound where
//! advice is issued. It never ends the stream or fails it: a file that grows
//! is read to its new end without advice for the growth, and one that shrinks
//! ends where the stream finds it.
//!
//! A reader that evicts what it has read (`host::PageCachePolicy::Evict`) may
//! pass a batch while it is being advised, which can bring a little of it back
//! into the page cache. Each eviction covers the whole consumed prefix, so the
//! next frame's drops it again. The last frame has no next one, and a read
//! that ends early leaves what was advised past it cached.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::frontier::Frontier;
use crate::fadvise::{WillNeedExtent, will_need_extent};
use crate::tunables::{
    STREAM_AHEAD_BATCH_BYTES, STREAM_AHEAD_BYTES, STREAM_AHEAD_REFILL_BYTES,
    STREAM_AHEAD_START_BYTES,
};

/// The read-ahead of one walk: its file, what of it may be advised and how
/// far the walk has come.
pub(crate) struct StreamAhead {
    file: Arc<File>,
    /// From where the walk stood to the file's end then.
    rest: WillNeedExtent,
    /// The end of the walk's completed prefix.
    frontier: Frontier,
    stop: AtomicBool,
}

impl std::fmt::Debug for StreamAhead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StreamAhead")
    }
}

/// Stops the adviser when dropped, on return and on unwind alike: before the
/// scope it runs in joins it.
pub(crate) struct Adviser<'a>(&'a StreamAhead);

impl Drop for Adviser<'_> {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
        self.0.frontier.wake();
    }
}

impl StreamAhead {
    /// Read-ahead for a walk of `file` standing at `pos`. `None` when it is
    /// not a regular file, when no more of it is left than the adviser would
    /// keep advised, which is not worth a thread, or when no advice can be
    /// issued (off Linux).
    pub(crate) fn of(file: Arc<File>, pos: u64) -> Option<Self> {
        let metadata = file.metadata().ok()?; // ok-deliberate: no size, no advice
        if !metadata.is_file() {
            return None;
        }
        let rest = WillNeedExtent::within(metadata.len(), pos, u64::MAX)?;
        (rest.len() > STREAM_AHEAD_BYTES).then(|| Self {
            file,
            rest,
            frontier: Frontier::new(pos),
            stop: AtomicBool::new(false),
        })
    }

    /// Read-ahead for a range read of `len` bytes of `file` from `pos`, that
    /// advises nothing past the range: the io_uring writer's reads of a long
    /// passthrough range, whose admission reports progress through
    /// [`Self::advance`] (the writer grants it, running the whole range). `None`
    /// as [`Self::of`], and for a range no longer than one copy chunk
    /// (`COPY_AHEAD_CHUNK_BYTES`), which the writer advises inline at less
    /// cost than a thread.
    #[cfg_attr(not(feature = "linux-io-uring"), allow(dead_code))]
    pub(crate) fn over(file: Arc<File>, pos: u64, len: u64) -> Option<Self> {
        let metadata = file.metadata().ok()?; // ok-deliberate: no size, no advice
        if !metadata.is_file() || len <= crate::tunables::COPY_AHEAD_CHUNK_BYTES {
            return None;
        }
        let rest = WillNeedExtent::within(metadata.len(), pos, len)?;
        Some(Self {
            file,
            rest,
            frontier: Frontier::new(pos),
            stop: AtomicBool::new(false),
        })
    }

    /// The walk completed a frame ending at `pos`.
    pub(crate) fn advance(&self, pos: u64) {
        self.frontier.advance(pos);
    }

    /// Start the adviser in `scope`. It looks at `shutdown` (the operation is
    /// ending, though the walk may still be in a read or a send) before each
    /// batch and starts none once it sees it set; nothing wakes a waiting
    /// adviser for it, which issues nothing. `None` when the thread is
    /// refused, which leaves the stream as it is without one. Drop the
    /// returned guard before the scope ends.
    pub(crate) fn start<'w, 'scope, 'env, 'a>(
        &'a self,
        scope: &'w crate::threads::Scope<'w, 'scope, 'env>,
        shutdown: &'a AtomicBool,
        invocation: &'a crate::host::Recorder,
    ) -> Option<Adviser<'a>>
    where
        'a: 'scope,
    {
        scope
            .spawn_optional(move || self.run(shutdown, invocation))
            .is_ok()
            .then(|| Adviser(self))
    }

    /// Emit the invocation's read-ahead totals, once the adviser is joined:
    /// for a walk outside the pipelined read, which emits them with its own.
    pub(crate) fn emit(invocation: &crate::host::Recorder) {
        let metrics = invocation.metrics();
        invocation.counter(
            "pipeline_stream_ahead_bytes",
            metrics.pipeline.stream_ahead_bytes.load(Relaxed),
        );
        metrics.fadvise.emit_willneed(invocation);
    }

    /// Keep the advised range ahead of the walk until the file's end or a
    /// stop. It is topped up each time the walk has come
    /// `STREAM_AHEAD_REFILL_BYTES` further, so the walk wakes this thread once
    /// per refill and not at every frame.
    fn run(&self, shutdown: &AtomicBool, invocation: &crate::host::Recorder) {
        let advised = &invocation.metrics().pipeline.stream_ahead_bytes;
        let stopped = || self.stop.load(Relaxed) || shutdown.load(Relaxed);
        let start = self.frontier.load();
        let mut next = start;
        // loop-ends: the file's end, or a stop, which ends the wait too
        while !stopped() {
            let done = self.frontier.load();
            let target = done.saturating_add(lead(done.saturating_sub(start)));
            // In batches, so a stop waits for one at most, each from where
            // the walk stands by then if it overtook the advice: what it has
            // read needs none.
            // loop-ends: the target, or a stop
            while !stopped() {
                next = next.max(self.frontier.load());
                if next >= target {
                    break;
                }
                let len = STREAM_AHEAD_BATCH_BYTES.min(target - next);
                let Some(extent) = self.rest.part(next, len) else {
                    return;
                };
                let issued = will_need_extent(&self.file, extent, invocation);
                if issued == 0 {
                    return;
                }
                next += issued;
                advised.fetch_add(issued, Relaxed);
                #[cfg(pbfhogg_test_hooks)]
                invocation.faults().on_stream_ahead_batch();
            }
            // Everything that may be advised is: nothing left to wait for.
            if self.rest.part(next, 1).is_none() {
                return;
            }
            let refill_at = done.saturating_add(STREAM_AHEAD_REFILL_BYTES);
            self.frontier.wait_past(refill_at - 1, stopped);
        }
    }
}

/// How far past a walk that has read `read` bytes the advice runs: as far as
/// the walk has come, within the two bounds, so that a read which ends early
/// leaves little behind that nobody reads.
pub(crate) fn lead(read: u64) -> u64 {
    read.clamp(STREAM_AHEAD_START_BYTES, STREAM_AHEAD_BYTES)
}

#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Adviser, StreamAhead, lead};
    use crate::test_support::with_parked_thread;
    use crate::tunables::{
        STREAM_AHEAD_BYTES, STREAM_AHEAD_REFILL_BYTES, STREAM_AHEAD_START_BYTES,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    /// The lead follows how far the walk has come, within its bounds.
    #[test]
    fn the_lead_grows_with_the_walk() {
        assert_eq!(lead(0), STREAM_AHEAD_START_BYTES);
        let between = STREAM_AHEAD_START_BYTES + 1;
        assert_eq!(lead(between), between);
        assert_eq!(lead(1 << 40), STREAM_AHEAD_BYTES);
    }

    /// A sparse file of `size` bytes: advice over it reads no device blocks.
    fn sparse(dir: &std::path::Path, size: u64) -> Arc<std::fs::File> {
        let file = std::fs::File::create(dir.join("sparse.bin")).unwrap();
        file.set_len(size).unwrap();
        Arc::new(file)
    }

    /// A file with no more left than the adviser would keep advised gets no
    /// adviser.
    #[test]
    fn a_short_rest_gets_no_read_ahead() {
        let dir = pbfhogg_test_scratch::scratch();
        let file = sparse(dir.path(), STREAM_AHEAD_BYTES + 10);
        assert!(StreamAhead::of(Arc::clone(&file), 10).is_none());
        assert!(StreamAhead::of(Arc::clone(&file), 9).is_some());
        assert!(StreamAhead::of(file, 1 << 40).is_none());
    }

    /// The adviser advises its first lead and waits for the walk; an advance
    /// short of a refill adds nothing; one past it wakes it, it goes on from
    /// the walk, which overtook it, and the file's end ends it. The total pins
    /// all of it.
    #[test]
    fn the_advice_keeps_its_lead_over_the_walk_and_no_more() {
        let dir = pbfhogg_test_scratch::scratch();
        let ahead = StreamAhead::of(sparse(dir.path(), STREAM_AHEAD_BYTES * 4), 0).unwrap();
        let call = crate::host::Call::detached();
        let advised = || call.metrics().pipeline.stream_ahead_bytes.load(Relaxed);
        let ((), ()) = with_parked_thread(
            "the adviser did not wake on the walk making room",
            || ahead.run(&AtomicBool::new(false), &call),
            || drop(Adviser(&ahead)),
            || {
                ahead.frontier.observe_parked();
                assert_eq!(advised(), STREAM_AHEAD_START_BYTES);
                ahead.advance(STREAM_AHEAD_REFILL_BYTES - 1);
                ahead.frontier.observe_parked();
                assert_eq!(advised(), STREAM_AHEAD_START_BYTES);
                ahead.advance(STREAM_AHEAD_BYTES * 3 + STREAM_AHEAD_REFILL_BYTES);
            },
        );
        assert_eq!(
            advised(),
            STREAM_AHEAD_START_BYTES + STREAM_AHEAD_BYTES - STREAM_AHEAD_REFILL_BYTES,
            "the first lead, then the rest of the file from the walk on"
        );
    }

    /// A range's adviser advises the range and nothing past it, however far
    /// the file goes on, and ends there without waiting for the admission;
    /// a range of one copy chunk or less gets none.
    #[test]
    fn a_range_adviser_stops_at_the_range_end() {
        let dir = pbfhogg_test_scratch::scratch();
        let file = sparse(dir.path(), STREAM_AHEAD_BYTES * 8);
        let chunk = crate::tunables::COPY_AHEAD_CHUNK_BYTES;
        assert!(StreamAhead::over(Arc::clone(&file), 0, chunk).is_none());
        let (start, len) = (4096, STREAM_AHEAD_BYTES * 2);
        let ahead = StreamAhead::over(file, start, len).unwrap();
        let call = crate::host::Call::detached();
        let advised = || call.metrics().pipeline.stream_ahead_bytes.load(Relaxed);
        let ((), ()) = with_parked_thread(
            "the range adviser did not wake on the admission moving",
            || ahead.run(&AtomicBool::new(false), &call),
            || drop(Adviser(&ahead)),
            || {
                ahead.frontier.observe_parked();
                assert_eq!(advised(), STREAM_AHEAD_START_BYTES);
                // One full lead short of the end: the next lead reaches it.
                ahead.advance(start + len - STREAM_AHEAD_BYTES);
            },
        );
        assert_eq!(
            advised(),
            STREAM_AHEAD_START_BYTES + STREAM_AHEAD_BYTES,
            "the first lead, then from the admission to the range's end and no further"
        );
    }

    /// The walk reports every frame it passes, one of unknown type that the
    /// reader skips without returning it included.
    #[test]
    fn a_skipped_unknown_frame_moves_the_frontier() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("unknown.osm.pbf");
        // A frame of type `Extra` with a body of 100 bytes: the header's
        // length, the type (field 1), the body's length (field 3), the body.
        let mut frame = vec![0, 0, 0, 9, 0x0a, 5];
        frame.extend_from_slice(b"Extra");
        frame.extend_from_slice(&[0x18, 100]);
        frame.resize(frame.len() + 100, 0);
        std::fs::write(&path, &frame).unwrap();
        let ahead = StreamAhead::of(sparse(dir.path(), STREAM_AHEAD_BYTES * 2), 0).unwrap();
        let ahead = Arc::new(ahead);
        let mut reader = crate::BlobReader::from_path(&path)
            .unwrap()
            .skipping_unknown_frames()
            .reading_ahead(Arc::clone(&ahead));
        assert!(
            reader.next_blob().is_none(),
            "nothing but the skipped frame"
        );
        assert_eq!(ahead.frontier.load(), frame.len() as u64);
    }

    /// A waiting adviser ends on its guard's drop; one whose operation is
    /// shutting down advises nothing.
    #[test]
    fn the_adviser_ends_on_its_stop_and_on_the_shutdown() {
        let dir = pbfhogg_test_scratch::scratch();
        let ahead = StreamAhead::of(sparse(dir.path(), STREAM_AHEAD_BYTES * 4), 0).unwrap();
        let call = crate::host::Call::detached();
        let advised = || call.metrics().pipeline.stream_ahead_bytes.load(Relaxed);
        ahead.run(&AtomicBool::new(true), &call);
        assert_eq!(advised(), 0);
        let ((), ()) = with_parked_thread(
            "the adviser did not end on its stop",
            || ahead.run(&AtomicBool::new(false), &call),
            || drop(Adviser(&ahead)),
            || {
                ahead.frontier.observe_parked();
                drop(Adviser(&ahead));
            },
        );
        assert_eq!(advised(), STREAM_AHEAD_START_BYTES);
    }
}
