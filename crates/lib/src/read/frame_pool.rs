//! Parallel per-frame work over one sequential frame walk.
//!
//! [`map_frames_ordered`] keeps the input a single front-to-back
//! [`Frames`] walk on the calling thread - so it reads a stream (a FIFO,
//! `/dev/stdin`) as well as a file, with the walk's own framing, header
//! position and partial-index handling - and hands each frame it admits to
//! a worker pool for the expensive part (decompression and a payload scan).
//! The caller folds the workers' results on the calling thread in frame
//! order, so a report or an output built from them is the one a sequential
//! loop would build.
//!
//! On bygg, the fold took 1.4 ms on buffered Germany index integrity and
//! 30 to 41 ms on raw cat, under 2% of wall in each case, so a separate fold
//! or reader thread solely to overlap the fold has little work to hide. Having
//! the caller read one frame more while it waits for the ordered head had no
//! repeatable warm gain over 3% on Germany against c9deb348, and cold wall
//! stayed within 0.4%. That is not the kernel read-ahead described below.
//! See reference/performance/read-pipeline.md.
//!
//! It runs on [`run_ordered_streams_reading_ahead`] with terminal-only tasks: the walk
//! is the source, so a failure to read frame `k` surfaces only after every
//! earlier frame's result has been folded, and a worker's failure at frame
//! `k` outranks any later read failure or worker failure - the order a
//! sequential loop reports them in. The source issues up to a window of
//! frames ahead of the fold, so on a stream a failure at one frame can wait
//! for the stream's writer to deliver the next frames (or close the stream)
//! before it is reported; cancellation is observed between frames and at
//! the pool's checkpoints, never inside a blocking read.
//!
//! The walk reads every payload it reaches, so a buffered regular file is
//! read ahead of it (`super::stream_ahead`) once the workers have started.
//! [`walk_ordered`] is the walk whose frames may need no worker.
//!
//! Memory: at most `workers + FRAME_POOL_WINDOW_SLACK` raw frames are
//! issued and not yet folded, and each worker holds its own scratch (one
//! decompressed block, for the callers here).

use std::convert::Infallible;
use std::sync::Arc;

use crate::error::{Location, Result};
use crate::ordered_pool::{
    Emitter, StreamConfig, StreamConsumer, run_ordered_streams_reading_ahead,
};
use crate::read::frame::{FrameId, FrameSource, Frames, RawBlobFrame};
use crate::read::stream_ahead::StreamAhead;
use crate::tunables::{
    DECODE_WORKERS_FALLBACK, DECODE_WORKERS_MIN, DECODE_WORKERS_RESERVED, FRAME_POOL_WINDOW_SLACK,
};

/// What [`walk_ordered`] does with a frame it keeps.
pub(crate) enum Routed<E, P> {
    /// Needs no work: its result.
    Ready(E),
    /// Goes to a worker.
    Work(P),
}

/// [`map_walk_ordered`] for a walk most of whose frames may need no worker.
/// `route` says what to do with each frame as it is read; `None` skips it.
///
/// Results that are ready are folded on the calling thread, with read-ahead,
/// up to the first frame that needs work, so a walk without one starts no
/// worker. The read-ahead's thread is gone before the workers start, and the
/// pool starts another once they have. From there every result, ready or not,
/// takes its turn through the pool.
#[allow(clippy::too_many_arguments)]
pub(crate) fn walk_ordered<S, F, P, L, E>(
    frames: &mut Frames<S>,
    mut next: impl FnMut(&mut Frames<S>) -> Result<Option<F>>,
    id: impl Fn(&F) -> FrameId,
    host: &crate::host::Entered<'_>,
    mut route: impl FnMut(F) -> Option<Routed<E, P>>,
    local: impl Fn() -> L + Sync,
    work: impl Fn(&mut L, P) -> Result<E> + Sync,
    mut fold: impl FnMut(E) -> Result<()>,
) -> Result<()>
where
    P: Send,
    E: Send,
{
    let first = frames.with_read_ahead(host, |frames| -> Result<_> {
        while let Some(frame) = next(frames)? {
            let at = id(&frame);
            match route(frame) {
                None => {}
                Some(Routed::Ready(ready)) => fold(ready)?,
                Some(work) => return Ok(Some((work, frames.location(at)))),
            }
        }
        Ok(None)
    })?;
    if first.is_none() {
        return Ok(());
    }
    run_pool(
        frames,
        first,
        next,
        id,
        host,
        route,
        local,
        |local, routed| match routed {
            Routed::Ready(ready) => Ok(ready),
            Routed::Work(payload) => work(local, payload),
        },
        fold,
    )
}

/// Run `work` on every frame of `frames` that `admit` keeps, on a pool of
/// workers, and hand each result to `fold` on the calling thread in frame
/// order.
///
/// `admit` runs on the calling thread as each frame is read: `None` skips
/// the frame (it is never worked or folded, though its payload has already
/// been read with it, so this cannot skip reading one; `sort`'s pass 1,
/// which must, runs its own header-first walk), `Some(payload)` issues it.
/// `local` builds each worker's scratch on its own thread. A `work` failure
/// is located at its frame, as `Frames::locate` locates one; a `fold`
/// failure is the caller's own and is returned as it is.
pub(crate) fn map_frames_ordered<S, P, L, E>(
    frames: &mut Frames<S>,
    host: &crate::host::Entered<'_>,
    admit: impl FnMut(RawBlobFrame) -> Option<P>,
    local: impl Fn() -> L + Sync,
    work: impl Fn(&mut L, P) -> Result<E> + Sync,
    fold: impl FnMut(E) -> Result<()>,
) -> Result<()>
where
    S: FrameSource,
    P: Send,
    E: Send,
{
    map_walk_ordered(
        frames,
        Frames::next_raw,
        |frame: &RawBlobFrame| frame.id,
        host,
        admit,
        local,
        work,
        fold,
    )
}

/// [`map_frames_ordered`] over any frame type the walk delivers: `next`
/// reads one frame from `frames` (`Frames::next_raw`, or
/// `Frames::next_leased` for a leasing source) and `id` names it, so every
/// walk shares one pool, one window and one refusal order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn map_walk_ordered<S, F, P, L, E>(
    frames: &mut Frames<S>,
    next: impl FnMut(&mut Frames<S>) -> Result<Option<F>>,
    id: impl Fn(&F) -> FrameId,
    host: &crate::host::Entered<'_>,
    admit: impl FnMut(F) -> Option<P>,
    local: impl Fn() -> L + Sync,
    work: impl Fn(&mut L, P) -> Result<E> + Sync,
    fold: impl FnMut(E) -> Result<()>,
) -> Result<()>
where
    P: Send,
    E: Send,
{
    run_pool(frames, None, next, id, host, admit, local, work, fold)
}

/// The pool behind both walks; `first` is a frame already read, its task 0.
#[allow(clippy::too_many_arguments)]
fn run_pool<S, F, P, L, E>(
    frames: &mut Frames<S>,
    mut first: Option<(P, Location)>,
    mut next: impl FnMut(&mut Frames<S>) -> Result<Option<F>>,
    id: impl Fn(&F) -> FrameId,
    host: &crate::host::Entered<'_>,
    mut admit: impl FnMut(F) -> Option<P>,
    local: impl Fn() -> L + Sync,
    work: impl Fn(&mut L, P) -> Result<E> + Sync,
    fold: impl FnMut(E) -> Result<()>,
) -> Result<()>
where
    P: Send,
    E: Send,
{
    let workers = crate::host::sized_workers(
        &*host.resources,
        DECODE_WORKERS_RESERVED,
        DECODE_WORKERS_MIN,
        DECODE_WORKERS_FALLBACK,
    );
    let config = StreamConfig {
        window: std::num::NonZeroUsize::new(workers.saturating_add(FRAME_POOL_WINDOW_SLACK))
            .unwrap_or(std::num::NonZeroUsize::MIN),
        // Terminal-only tasks: one slot lets a worker deposit its result and
        // take the next frame without waiting for the fold.
        depth: 1,
        start_workers_after_first: false,
        cancel: &host.invocation,
    };
    let ahead = frames.stream_ahead().map(Arc::new);
    frames.report_to(ahead.clone());
    let mut source = || -> Result<Option<(P, Location)>> {
        if first.is_some() {
            return Ok(first.take());
        }
        while let Some(frame) = next(frames)? {
            let location = frames.location(id(&frame));
            if let Some(payload) = admit(frame) {
                return Ok(Some((payload, location)));
            }
        }
        Ok(None)
    };
    let task = |local: &mut L,
                _task: usize,
                (payload, location): (P, Location),
                _emitter: &Emitter<'_, Infallible, E>|
     -> Result<E> { work(local, payload).map_err(|e| e.locate_blob(location)) };
    let result = run_ordered_streams_reading_ahead(
        &mut source,
        ahead.as_deref(),
        workers,
        config,
        |_| local(),
        task,
        &mut Fold(fold),
    );
    frames.report_to(None);
    if ahead.is_some() {
        StreamAhead::emit(&host.invocation);
    }
    result
}

/// The calling thread's side: every task ends in exactly one result and
/// emits no items.
///
/// Creating and dropping the channel for each result cost less than 1%
/// of wall on warm Germany raw cat on bygg.
struct Fold<F>(F);

impl<E, F: FnMut(E) -> Result<()>> StreamConsumer<Infallible, E> for Fold<F> {
    fn item(&mut self, _task: usize, item: Infallible) -> Result<()> {
        match item {}
    }

    fn finish_task(&mut self, _task: usize, end: E) -> Result<()> {
        (self.0)(end)
    }
}

#[cfg(all(test, pbfhogg_test_hooks, target_os = "linux"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Routed, map_frames_ordered, walk_ordered};
    use crate::file_reader::FileReader;
    use crate::host::{Entered, Host};
    use crate::read::frame::Frames;
    use std::os::unix::fs::FileExt as _;
    use std::sync::atomic::Ordering::Relaxed;

    const FRAMES: u64 = 12;

    /// A sparse file of `FRAMES` data frames of 8 MiB, more than a read-ahead
    /// keeps advised. Nothing here parses a payload.
    fn large(dir: &std::path::Path) -> std::path::PathBuf {
        // The header's length, the type (field 1), the body's length (field 3).
        let mut header = vec![0, 0, 0, 14, 0x0a, 7];
        header.extend_from_slice(b"OSMData");
        header.extend_from_slice(&[0x18, 0x80, 0x80, 0x80, 0x04]);
        let frame = header.len() as u64 + (8 << 20);
        let path = dir.join("large.osm.pbf");
        let file = std::fs::File::create(&path).unwrap();
        for at in 0..FRAMES {
            file.write_all_at(&header, at * frame).unwrap();
        }
        file.set_len(FRAMES * frame).unwrap();
        path
    }

    fn open(path: &std::path::Path, host: &Entered<'_>) -> Frames<FileReader> {
        let reader = FileReader::open_in(path, false, &host.invocation).unwrap();
        Frames::of_file_input(reader, path, host)
    }

    /// A refused worker fails the run before any optional thread is tried.
    #[test]
    fn a_refused_worker_starts_no_read_ahead() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = large(dir.path());
        let owner = Host::for_tests();
        let host = &owner.entered();
        let faults = host.invocation.faults();
        faults.scoped_spawn_refuse_at.store(1, Relaxed);
        let result = map_frames_ordered(
            &mut open(&path, host),
            host,
            Some,
            || (),
            |(), _| Ok(()),
            |()| Ok(()),
        );
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("spawn streamed pool worker 1"),
            "{err}"
        );
        assert_eq!(faults.optional_spawns.load(Relaxed), 0);
    }

    /// Both walks read a large buffered file ahead on one optional thread, and
    /// deliver the same frames when it is refused.
    #[test]
    fn a_whole_file_walk_reads_ahead_on_one_optional_thread() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = large(dir.path());
        for refuse_at in [usize::MAX, 0] {
            // The walk is held at its second frame until advice is issued, so
            // that it cannot end, and stop the adviser, before it.
            let hold = |host: &Entered<'_>, ordinal: u64| {
                let faults = host.invocation.faults();
                if refuse_at != 0 && ordinal == 1 {
                    let batches = || faults.stream_ahead_batches.load(Relaxed);
                    assert!(faults.wait_for(|| batches() > 0), "no advice was issued");
                }
            };

            let owner = Host::for_tests();
            let host = &owner.entered();
            let faults = host.invocation.faults();
            faults.optional_spawn_refuse_at.store(refuse_at, Relaxed);
            let mut seen = Vec::new();
            map_frames_ordered(
                &mut open(&path, host),
                host,
                |frame| {
                    let ordinal = frame.id.ordinal.unwrap();
                    hold(host, ordinal);
                    Some(ordinal)
                },
                || (),
                |(), ordinal| Ok(ordinal),
                |ordinal| {
                    seen.push(ordinal);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(seen, (0..FRAMES).collect::<Vec<_>>());
            assert_eq!(faults.optional_spawns.load(Relaxed), 1);

            let owner = Host::for_tests();
            let host = &owner.entered();
            let faults = host.invocation.faults();
            faults.optional_spawn_refuse_at.store(refuse_at, Relaxed);
            let mut seen = Vec::new();
            walk_ordered(
                &mut open(&path, host),
                Frames::next_raw,
                |frame| frame.id,
                host,
                |frame| {
                    let ordinal = frame.id.ordinal.unwrap();
                    hold(host, ordinal);
                    // Ready, work, then both in turn.
                    Some(if ordinal < 2 || ordinal % 2 == 1 {
                        Routed::Ready((ordinal, false))
                    } else {
                        Routed::Work(ordinal)
                    })
                },
                || (),
                |(), ordinal| Ok((ordinal, true)),
                |done| {
                    seen.push(done);
                    Ok(())
                },
            )
            .unwrap();
            let worked = |ordinal| ordinal >= 2 && ordinal % 2 == 0;
            let want: Vec<_> = (0..FRAMES).map(|at| (at, worked(at))).collect();
            assert_eq!(seen, want);
            // One before the workers, one with them.
            assert_eq!(faults.optional_spawns.load(Relaxed), 2);
        }
    }
}
