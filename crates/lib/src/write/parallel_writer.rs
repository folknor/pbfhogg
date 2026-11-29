//! Parallel writer backend: `pwrite`-based output across a pool of
//! writer threads.
//!
//! Motivation: the single-threaded `FileOutputSink` and `uring_writer`
//! backends cap at ~1.5 GB/s on NVMe, far below the ~5 GB/s sequential
//! peak. At planet scale with ~95-120 GB of output bytes this is the
//! wall floor. Splitting the actual disk writes across N threads (each
//! `pwrite`ing at its assigned offset on a shared file descriptor)
//! should scale closer to NVMe peak.
//!
//! ## Design
//!
//! - One **writer-thread** runs the shared ordered-delivery loop
//!   (`pipeline::deliver_in_order`) to hand items on in global-seq
//!   order, computes each item's final byte offset by accumulating
//!   lengths, and dispatches a `WriteOp` to write a buffer, write a
//!   vectored group, or copy a range.
//! - A **pool** of `POOL_SIZE` worker threads pops `WriteOp`s from
//!   their per-worker bounded channel and runs `pwrite` / kernel-space
//!   `copy_file_range` at the pre-computed offset. Writes complete in
//!   any order; file contents are correct because offsets were
//!   assigned in seq order on the writer thread.
//! - On channel close, writer thread closes pool channels, joins pool
//!   workers, `sync_all`s, returns. It does **not** truncate: workers
//!   `pwrite` at absolute offsets and the kernel extends EOF to the
//!   highest offset written, so there is no over-allocated tail to cut
//!   back. This bullet used to say "truncates to logical size", which
//!   contradicted `parallel_writer_thread`'s own doc and the premise of
//!   `decisions/0014-output-backends-stay-separate.md`, whose argument
//!   turns on this backend sharing none of the accumulate / align /
//!   `set_len` shape the other backends are assumed to duplicate.
//!
//! ## Status: live, and the default backend
//!
//! This is not scaffolding. `PbfWriter::to_path_parallel` is integrated
//! and this backend is the **default** for `apply-changes` and for
//! `add-locations-to-ways` pass 2. The module doc carried "Status:
//! scaffold (2026-04-21) ... integration lands in a follow-up commit"
//! long after that follow-up commit landed, and the module-wide
//! `#![allow(dead_code)]` that the scaffold needed outlived it too -
//! suppressing genuine dead-code detection across a backend on the hot
//! path. Both are gone; anything here that is truly unused must now say
//! so at its own definition, with a reason.

use crate::threads::{Handle, Scope};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

use crate::error::{Error, Result};
use crate::tunables::{PARALLEL_WRITEBACK_RANGE_BYTES, PER_WORKER_CAPACITY, POOL_SIZE};
#[cfg(test)]
use crate::write::pipeline::PipelineItem;
use crate::write::pipeline::{Inbox, OutputSink, SeqTotal, deliver_in_order};
use crate::write::pool_failure::FirstFailure;

/// One unit of work dispatched from the writer-thread to the pool.
/// Carries the pre-computed output offset; workers do not compute or
/// coordinate offsets among themselves.
enum WriteOp {
    /// Plain `pwrite` at `offset`.
    Write { offset: u64, bytes: Vec<u8> },
    /// `pwritev` a group of buffers starting at `offset`.
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    WriteGroup { offset: u64, chunks: Vec<Vec<u8>> },
    /// Kernel-space `copy_file_range` from `(in_file, src_offset)` to
    /// `(out_fd, out_offset)` for `len` bytes.
    ///
    /// Holds the input as an owned handle rather than a `RawFd` so the
    /// descriptor cannot be closed - or recycled onto an unrelated file - by
    /// the producer while this op sits in a pool worker's queue, and with
    /// its path, so a failed read or splice names the file.
    CopyRange {
        out_offset: u64,
        in_file: crate::read::input::InputFile,
        src_offset: u64,
        len: u64,
    },
}

impl WriteOp {
    fn end(&self) -> u64 {
        match self {
            Self::Write { offset, bytes } => offset + bytes.len() as u64,
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            Self::WriteGroup { offset, chunks } => {
                offset + chunks.iter().map(|chunk| chunk.len() as u64).sum::<u64>()
            }
            Self::CopyRange {
                out_offset, len, ..
            } => out_offset + len,
        }
    }
}

/// Writer-thread entry point. Opens the output file, writes the header
/// synchronously at offset 0, spawns `POOL_SIZE` workers, then loops
/// reading pipeline items in seq order and dispatching per-worker work.
///
/// We intentionally do not call `file.set_len(...)` anywhere on the
/// success path: workers `pwrite` at absolute offsets and the kernel
/// extends EOF to cover the highest offset written. On any worker or
/// dispatch error the first failure propagates to the caller - we never
/// claim success with an under-written file, so no truncation is required.
///
/// # Failure and thread lifetime
///
/// The pool runs inside `crate::threads::scope`, and every worker is joined
/// explicitly before this returns, whatever went wrong - so no pool thread
/// outlives the call and nothing is still writing to `path` once the caller
/// sees the result. This used to return on the first panicked join, which
/// detached the rest of the pool: those workers kept draining their queues
/// into the output after `apply-changes` had already reported failure, and
/// a caller that deleted or reused the path raced them.
///
/// The first failure wins and is what surfaces: a worker's I/O error, a
/// worker or dispatcher panic (with its payload message), an upstream
/// error, or a stream gap. It is recorded in a shared
/// [`FirstFailure`](crate::write::pool_failure::FirstFailure), which also
/// stops the rest of the pool: workers discard the ops still queued to them
/// instead of writing them, and the dispatcher stops dispatching. See that
/// module for the record-before-disconnect ordering that keeps a consequence
/// ("worker channel closed") from outranking its cause.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn parallel_writer_thread(
    rx: Inbox,
    path: PathBuf,
    framed_header: Vec<u8>,
    init_tx: SyncSender<Result<()>>,
    expected: &SeqTotal,
    finish: super::Finish,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    // A failure is not logged here: it is the thread's return value, which the
    // writer's `flush` (or the failed send that noticed the thread was gone)
    // hands to the caller, so the operator sees it exactly once.
    parallel_writer_thread_inner(rx, path, framed_header, init_tx, expected, finish, cancel)
}

#[allow(clippy::needless_pass_by_value)]
fn parallel_writer_thread_inner(
    rx: Inbox,
    path: PathBuf,
    framed_header: Vec<u8>,
    init_tx: SyncSender<Result<()>>,
    expected: &SeqTotal,
    finish: super::Finish,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    let file = match super::create_backend_file(&path) {
        Ok(f) => f,
        Err(e) => {
            // The same typed error goes to the constructor waiting on init
            // and out as the thread's result.
            let error = Error::from(e).context(format!("create {}", path.display()));
            init_tx.send(Err(error.clone())).ok();
            return Err(error);
        }
    };

    // Write the header at offset 0. Everything after grows from
    // `framed_header.len()`.
    // A handoff like any chunk, though this thread writes it itself.
    let metrics = &cancel.metrics().writer;
    if let Err(e) = metrics.time_handoff(|| file.write_all_at(&framed_header, 0)) {
        let error = Error::from(e).context("header write");
        init_tx.send(Err(error.clone())).ok();
        return Err(error);
    }
    metrics.record_accepted(framed_header.len() as u64);

    // `run_pool` signals init once every pool worker is born, so a refused
    // worker spawn fails the constructor instead of a later write.
    let failure = FirstFailure::new();
    let header_len = framed_header.len() as u64;
    let progress = (cfg!(all(target_os = "linux", target_pointer_width = "64"))
        && finish == super::Finish::Deferred)
        .then(|| std::array::from_fn(|_| AtomicU64::new(header_len)));
    crate::threads::scope(cancel, |s| {
        run_pool(
            s,
            &rx,
            &file,
            &failure,
            header_len,
            expected,
            init_tx,
            cancel,
            progress.as_ref(),
        );
    });

    // Every pool thread has been joined; the record is final.
    if let Some(e) = failure.take() {
        return Err(e.into());
    }

    if finish == super::Finish::Durable {
        // A path-constructor writer's own durability.
        metrics.sync_recorded(&file)?;
    }

    Ok(())
}

/// Spawn the pool inside `s`, signal init, run the dispatcher on this
/// thread, then close the pool channels and join every worker. Every
/// failure - spawn, dispatch, dispatcher panic, worker error or panic - lands
/// in `failure`; nothing returns early past the join loop.
///
/// Init success is sent only once every worker is born: the constructor's
/// "the writer started" then means the pool exists. A refused spawn goes to
/// the constructor as its error instead (and is the thread's result too); no
/// item can have been sent yet, so the born workers just see their queues
/// close and are joined.
///
/// On bygg, scanning for room in peer queues shortened warm Germany daily
/// apply dispatch by 69 to 121 ms. Summed time inside worker writes grew,
/// and the warm wall delta changed sign as final flush varied.
/// Keep round-robin until a workload shows sustained skew that
/// affects the critical path. See reference/performance/write-pipeline.md.
#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn run_pool<'w, 'scope, 'env>(
    s: &'w Scope<'w, 'scope, 'env>,
    rx: &Inbox,
    file: &'scope File,
    failure: &'scope FirstFailure,
    header_len: u64,
    expected: &SeqTotal,
    init_tx: SyncSender<Result<()>>,
    cancel: &'scope crate::host::Recorder,
    progress: Option<&'scope [AtomicU64; POOL_SIZE]>,
) {
    let mut worker_txs: Vec<SyncSender<WriteOp>> = Vec::with_capacity(POOL_SIZE);
    let mut worker_handles: Vec<Handle<'w, 'scope, 'env, ()>> = Vec::with_capacity(POOL_SIZE);
    for index in 0..POOL_SIZE {
        let (wtx, wrx) = sync_channel::<WriteOp>(PER_WORKER_CAPACITY);
        let completed = progress.map(|ends| &ends[index]);
        match s.spawn(move || pool_worker(index, wrx, file, failure, cancel, completed)) {
            Ok(handle) => {
                worker_txs.push(wtx);
                worker_handles.push(handle);
            }
            Err(e) => {
                let error =
                    Error::from(e).context(format!("spawn parallel writer pool worker {index}"));
                init_tx.send(Err(error.clone())).ok();
                failure.record(error);
                break;
            }
        }
    }

    let (writeback_tx, writeback_handle) = if progress.is_some() && !failure.stopped() {
        // One pending range and one syscall in progress. A busy helper must
        // never hold up the output dispatcher.
        let (tx, rx) = sync_channel(1);
        match s.spawn(move || writeback_worker(rx, file, failure, cancel)) {
            Ok(handle) => (Some(tx), Some(handle)),
            Err(e) => {
                let error = Error::from(e).context("spawn parallel writer writeback helper");
                init_tx.send(Err(error.clone())).ok();
                failure.record(error);
                (None, None)
            }
        }
    } else {
        (None, None)
    };

    if !failure.stopped() {
        init_tx.send(Ok(())).ok();
        // A dispatcher panic is caught so its payload is recorded (and the
        // workers stopped) before the join loop, instead of unwinding past
        // it: `scope` would still join the workers, but only after they had
        // drained their queues into the file, and a worker failure recorded
        // earlier would be lost to the re-raised dispatcher panic.
        let dispatched = std::panic::catch_unwind(AssertUnwindSafe(|| {
            deliver_in_order(
                rx,
                &mut PoolDispatch {
                    worker_txs: &worker_txs,
                    failure,
                    offset: header_len,
                    next_worker: 0,
                    writeback: progress.zip(writeback_tx).map(|(ends, tx)| RangeWriteback {
                        tx,
                        ends,
                        metrics: &cancel.metrics().writer,
                        next_probe: PARALLEL_WRITEBACK_RANGE_BYTES,
                        submitted: 0,
                    }),
                },
                expected,
                &cancel.metrics().writer,
            )
        }));
        match dispatched {
            Ok(Ok(())) => {}
            Ok(Err(e)) => failure.record(e),
            Err(payload) => failure.record_panic("parallel writer dispatcher", payload),
        }
    } else {
        drop(writeback_tx);
    }

    // Close pool channels to signal end of input, then join EVERY worker.
    // No early return: a worker left unjoined would still be writing to the
    // output after the caller had been handed the result.
    drop(worker_txs);
    for (index, handle) in worker_handles.into_iter().enumerate() {
        #[cfg(pbfhogg_test_hooks)]
        cancel.faults().before_pool_join(index);
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = index;
        // `pool_worker` catches its own panics, so this is a backstop for a
        // panic outside that catch (in the payload's own destructor, say).
        if let Err(payload) = handle.join() {
            failure.record_panic("parallel writer pool worker", payload);
        }
    }
    if let Some(handle) = writeback_handle
        && let Err(payload) = handle.join()
    {
        failure.record_panic("parallel writer writeback", payload);
    }
}

/// The pool's byte path for [`deliver_in_order`]: assign each operation the
/// next output offset and round-robin it to a worker as a `WriteOp`.
///
/// The handoff here is the dispatch: flattening and the round-robin send,
/// which blocks on that one worker's full queue. The pool's own execution
/// time is `writer_pool_write_ns`. Queued to a worker is "handed to the
/// backend", the same boundary as the buffered backend's `BufWriter` copy and
/// io_uring's registered-buffer copy, neither of which is on disk yet either;
/// see `writer_bytes_written`.
///
/// Keep round-robin dispatch. On indexed Germany daily apply with staged
/// writeback, scanning for a worker with room shortened handoff across
/// eight warm pairs. Pool write time and writer input wait grew in every
/// pair, and the output drain swung wall time in both directions.
/// See `reference/performance/write-pipeline.md` for the measurements.
///
/// Any error the loop returns is recorded by the caller; when it is a
/// consequence of a pool failure (a closed worker channel, a stop) the cause
/// is already recorded and outranks it.
struct PoolDispatch<'a> {
    worker_txs: &'a [SyncSender<WriteOp>],
    failure: &'a FirstFailure,
    /// Output offset of the next operation; starts after the header.
    offset: u64,
    next_worker: usize,
    writeback: Option<RangeWriteback<'a>>,
}

/// Request writeback for a completed, contiguous part of a staged file.
/// The progress of the slowest worker bounds this prefix, since each
/// worker drains its own increasing offsets in order. Round-robin can
/// leave a different worker behind at each checkpoint.
struct RangeWriteback<'a> {
    tx: SyncSender<u64>,
    ends: &'a [AtomicU64],
    metrics: &'a super::metrics::WriterMetrics,
    next_probe: u64,
    submitted: u64,
}

impl RangeWriteback<'_> {
    fn ready(&self, dispatched: u64) -> bool {
        dispatched >= self.next_probe
            && self.ends.iter().all(|end| {
                end.load(Ordering::Acquire) >= self.submitted + PARALLEL_WRITEBACK_RANGE_BYTES
            })
    }

    /// Return false once the helper is gone. A full queue leaves this
    /// range ready for another dispatch checkpoint.
    fn advance(&mut self, dispatched: u64) -> bool {
        if dispatched < self.next_probe {
            return true;
        }
        let ready = self.ready(dispatched);
        self.next_probe =
            (dispatched / PARALLEL_WRITEBACK_RANGE_BYTES + 1) * PARALLEL_WRITEBACK_RANGE_BYTES;
        if !ready {
            return true;
        }
        match self.tx.try_send(self.submitted) {
            Ok(()) => {
                self.submitted += PARALLEL_WRITEBACK_RANGE_BYTES;
                true
            }
            Err(TrySendError::Full(_)) => {
                self.metrics
                    .writeback_queue_full
                    .fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

fn writeback_worker(
    rx: Receiver<u64>,
    file: &File,
    failure: &FirstFailure,
    cancel: &crate::host::Recorder,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let metrics = &cancel.metrics().writer;
        while let Ok(start) = rx.recv() {
            if failure.stopped() || cancel.is_cancelled() {
                break;
            }
            let started = crate::counters::Stopwatch::start();
            let result = start_range_writeback(file, start);
            started.record_ns(&metrics.writeback_submit_ns);
            metrics
                .writeback_submit_calls
                .fetch_add(1, Ordering::Relaxed);
            match result {
                Ok(()) => {
                    metrics
                        .writeback_submit_bytes
                        .fetch_add(PARALLEL_WRITEBACK_RANGE_BYTES, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM)
                    ) =>
                {
                    break;
                }
                Err(e) => {
                    failure.record(Error::from(e).context("start staged output writeback"));
                    break;
                }
            }
        }
    }));
    if let Err(payload) = result {
        failure.record_panic("parallel writer writeback", payload);
    }
    drop(rx);
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn start_range_writeback(file: &File, start: u64) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let start = i64::try_from(start).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    #[allow(clippy::cast_possible_wrap)]
    let len = PARALLEL_WRITEBACK_RANGE_BYTES as i64;
    // SAFETY: the borrowed file keeps its fd live. The range is in the
    // completed prefix, with a positive fixed length. WRITE starts data
    // writeback without requesting a wait or a metadata sync.
    if unsafe { libc::sync_file_range(file.as_raw_fd(), start, len, libc::SYNC_FILE_RANGE_WRITE) }
        == 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn start_range_writeback(_file: &File, _start: u64) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl PoolDispatch<'_> {
    /// Send `op` to the next worker, then advance round-robin and the output
    /// offset by `len`.
    ///
    /// A closed channel means that worker exited, which it only does after
    /// recording its failure (or on a stop, which also implies a recorded
    /// failure). The error returned here is the consequence; the caller
    /// records it and the cause, already recorded, outranks it.
    ///
    /// Deliberately does NOT reroute a dead worker's `op` to a healthy
    /// worker: each `op` carries the absolute file offset it must pwrite
    /// to, and earlier `op`s routed to the now-dead worker cover the
    /// offsets immediately before this one. Rerouting would leave a hole
    /// in the file at those earlier offsets. Surfacing the worker's
    /// captured error is the correct response.
    fn send(&mut self, op: WriteOp, len: u64) -> Result<()> {
        if self.worker_txs[self.next_worker].send(op).is_err() {
            return Err(Error::internal("parallel writer worker channel closed"));
        }
        self.next_worker = (self.next_worker + 1) % self.worker_txs.len();
        self.offset += len;
        Ok(())
    }
}

impl OutputSink for PoolDispatch<'_> {
    const BACKEND: &'static str = "parallel writer";

    fn write_owned(&mut self, bytes: Vec<u8>) -> Result<()> {
        let len = bytes.len() as u64;
        let offset = self.offset;
        self.send(WriteOp::Write { offset, bytes }, len)
    }

    // Keep FileExt's scalar path on other targets, including 32-bit Linux
    // where off_t can be too narrow for large PBF output offsets.
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    fn write_chunks(
        &mut self,
        chunks: Vec<Vec<u8>>,
        metrics: &super::metrics::WriterMetrics,
    ) -> Result<()> {
        if chunks.len() < 2 {
            return super::pipeline::accept_chunks(self, chunks, metrics);
        }
        let len = chunks.iter().map(|chunk| chunk.len() as u64).sum();
        let offset = self.offset;
        self.send(WriteOp::WriteGroup { offset, chunks }, len)?;
        metrics.record_accepted(len);
        Ok(())
    }

    fn copy_range(
        &mut self,
        in_file: crate::read::input::InputFile,
        src_offset: u64,
        len: u64,
    ) -> Result<()> {
        let out_offset = self.offset;
        self.send(
            WriteOp::CopyRange {
                out_offset,
                in_file,
                src_offset,
                len,
            },
            len,
        )
    }

    /// Stop dispatching once the pool has failed: one Acquire load per
    /// received item, before the next receive. A worker failure is otherwise
    /// only seen when the next send to that worker fails, up to a full
    /// round-robin pass later. Not checked before the first receive, where it
    /// would be vacuous: `run_pool` enters the loop only on a pool that has
    /// not stopped, and no worker can fail before it has been sent an op.
    fn after_drain(&mut self) -> Result<()> {
        if self.failure.stopped() {
            return Err(Error::internal(
                "parallel writer stopped after a pool failure",
            ));
        }
        if let Some(writeback) = &mut self.writeback
            && !writeback.advance(self.offset)
        {
            self.writeback = None;
        }
        Ok(())
    }
}

/// Body of one pool thread: run [`worker_loop`] with its panics caught.
///
/// The panic is recorded BEFORE `rx` is dropped, so the dispatcher can only
/// see this worker's channel close after the cause is on record - otherwise
/// its "worker channel closed" could be recorded first and mask the panic.
fn pool_worker(
    index: usize,
    rx: Receiver<WriteOp>,
    file: &File,
    failure: &FirstFailure,
    cancel: &crate::host::Recorder,
    completed: Option<&AtomicU64>,
) {
    #[cfg(pbfhogg_test_hooks)]
    let _live = cancel.faults().live_pool_worker();
    let caught = std::panic::catch_unwind(AssertUnwindSafe(|| {
        worker_loop(index, &rx, file, failure, cancel, completed);
    }));
    if let Err(payload) = caught {
        failure.record_panic("parallel writer pool worker", payload);
    }
    drop(rx);
}

/// Pool worker: pop `WriteOp`s until channel closes, executing each
/// against the shared file. On error, record it in `failure` (first
/// failure wins) and exit. Once the pool is stopped, exits without running
/// the op it just popped; the ops still queued are dropped with `rx`.
fn worker_loop(
    index: usize,
    rx: &Receiver<WriteOp>,
    file: &File,
    failure: &FirstFailure,
    cancel: &crate::host::Recorder,
    completed: Option<&AtomicU64>,
) {
    #[cfg(not(pbfhogg_test_hooks))]
    let _ = index;
    while let Ok(op) = rx.recv() {
        // One Acquire load per op - next to the Relaxed RMW on the
        // invocation's writer counters and a multi-hundred-KB pwrite.
        if failure.stopped() {
            return;
        }

        // Test-only: the run's fault plan (`crate::test_hooks`). Simulates
        // an OOM or internal unwrap inside a pool worker, and parks siblings
        // for the join handshake. Release builds compile this out entirely.
        #[cfg(pbfhogg_test_hooks)]
        cancel.faults().on_pool_op(index);

        let end = completed.map(|_| op.end());
        let t = crate::counters::Stopwatch::start();
        let result = match op {
            WriteOp::Write { offset, bytes } => {
                file.write_all_at(&bytes, offset).map_err(Error::from)
            }
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            WriteOp::WriteGroup { offset, chunks } => {
                write_group_at(file, offset, &chunks).map_err(Error::from)
            }
            WriteOp::CopyRange {
                out_offset,
                in_file,
                src_offset,
                len,
            } => {
                // Explicit output offset: the fd's position is never touched,
                // so the pool's concurrent copies and writes cannot race on
                // it, and a refused copy falls back to `pwrite`s at the same
                // offset.
                let r = super::copy_range::copy_range(
                    &in_file,
                    super::copy_range::CopyOut::At(file, out_offset),
                    src_offset,
                    len,
                    cancel,
                );
                // The Arc is held across the splice, so the input cannot be
                // closed out from under the kernel copy.
                drop(in_file);
                r
            }
        };
        t.record_ns(&cancel.metrics().writer.pool_write_ns);
        if let Err(e) = result {
            failure.record(e);
            return;
        }
        if let Some((completed, end)) = completed.zip(end) {
            completed.store(end, Ordering::Release);
        }
    }
}

/// Iovecs handed to one `pwritev`: Linux's `IOV_MAX`. A longer group is
/// finished by the short-write resumption.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
const IOV_BATCH: usize = 1024;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn write_group_at(file: &File, mut offset: u64, chunks: &[Vec<u8>]) -> std::io::Result<()> {
    use std::io;
    use std::os::fd::AsRawFd;

    super::file_writer::write_group_all(chunks, |slices| {
        // Passing fewer iovecs than offered is a short write, which
        // write_group_all already resumes from.
        let count = libc::c_int::try_from(slices.len().min(IOV_BATCH)).unwrap_or(libc::c_int::MAX);
        let offset_error =
            || io::Error::new(io::ErrorKind::InvalidInput, "write offset exceeds off_t");
        #[cfg(not(target_env = "uclibc"))]
        let at = libc::off_t::try_from(offset).map_err(|_| offset_error())?;
        #[cfg(target_env = "uclibc")]
        let at = libc::off64_t::try_from(offset).map_err(|_| offset_error())?;
        // SAFETY: IoSlice has the ABI of iovec on Unix. The file and
        // all count buffers stay live for the call, which only reads them.
        #[expect(
            clippy::disallowed_methods,
            reason = "std has no positional vectored write; this is the one gathered pwritev"
        )]
        let n = unsafe { libc::pwritev(file.as_raw_fd(), slices.as_ptr().cast(), count, at) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = n.unsigned_abs();
        offset += n as u64;
        Ok(n)
    })
}

/// The pool's `Write` path, end to end, in every feature configuration.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunables::WRITE_AHEAD;
    use crate::write::pipeline::OutputChunk;
    use std::io::Read;

    #[test]
    fn writeback_waits_for_the_slowest_workers_complete_range() {
        let span = PARALLEL_WRITEBACK_RANGE_BYTES;
        let ends = [AtomicU64::new(3 * span), AtomicU64::new(span - 1)];
        let metrics = crate::write::metrics::WriterMetrics::new();
        let (tx, rx) = sync_channel(1);
        let mut writeback = RangeWriteback {
            tx,
            ends: &ends,
            metrics: &metrics,
            next_probe: span,
            submitted: 0,
        };
        assert!(!writeback.ready(3 * span));
        ends[1].store(span, Ordering::Release);
        assert!(!writeback.ready(span - 1));
        assert!(writeback.ready(3 * span));
        assert!(writeback.advance(3 * span));
        assert_eq!(rx.try_recv().ok(), Some(0));
        assert!(!writeback.ready(3 * span));
        ends[1].store(3 * span, Ordering::Release);
        assert!(writeback.advance(4 * span));
        assert!(writeback.advance(5 * span));
        assert_eq!(metrics.writeback_queue_full.load(Ordering::Relaxed), 1);
        assert_eq!(rx.try_recv().ok(), Some(span));
        assert!(writeback.advance(6 * span));
        assert_eq!(rx.try_recv().ok(), Some(2 * span));
    }

    /// The pool's ordered-delivery loop over `worker_txs`, as `run_pool` runs
    /// it, with the header taking no space.
    fn dispatch_loop(
        rx: &Inbox,
        worker_txs: &[SyncSender<WriteOp>],
        failure: &FirstFailure,
        expected: &SeqTotal,
    ) -> Result<()> {
        deliver_in_order(
            rx,
            &mut PoolDispatch {
                worker_txs,
                failure,
                offset: 0,
                next_worker: 0,
                writeback: None,
            },
            expected,
            &crate::write::metrics::WriterMetrics::new(),
        )
    }

    #[test]
    fn parallel_writer_basic() -> Result<()> {
        let dir = crate::path_guard::tests::scratch();
        let out = dir.path().join("out.bin");

        let (tx, rx) = sync_channel::<PipelineItem>(WRITE_AHEAD);
        let (init_tx, init_rx) = sync_channel::<Result<()>>(1);
        let header = b"HDR".to_vec();

        let path = out.clone();
        let seq_total = SeqTotal::new();
        let thread_total = seq_total.clone();
        let handle = std::thread::spawn(move || {
            parallel_writer_thread(
                Inbox::detached(rx),
                path,
                header,
                init_tx,
                &thread_total,
                crate::write::Finish::Durable,
                &crate::host::Call::detached(),
            )
        });

        // Wait for init.
        init_rx
            .recv()
            .map_err(|_| Error::internal("init channel closed"))??;

        // Send 16 items in seq order, each with a unique payload.
        for i in 0..16u32 {
            let payload = format!("item-{i:02}").into_bytes();
            tx.send(PipelineItem {
                seq: i as usize,
                data: Ok(OutputChunk::Raw(payload)),
            })
            .map_err(|_| Error::internal("send"))?;
        }
        seq_total.announce(16);
        drop(tx);

        handle
            .join()
            .map_err(|payload| crate::error::panic_error("writer thread", payload))??;

        let mut actual = Vec::new();
        std::fs::File::open(&out)?.read_to_end(&mut actual)?;

        let mut expected: Vec<u8> = b"HDR".to_vec();
        for i in 0..16u32 {
            expected.extend_from_slice(&format!("item-{i:02}").into_bytes());
        }
        assert_eq!(actual, expected);
        Ok(())
    }

    /// Regression: when the pipeline channel closes cleanly but the
    /// reorder buffer still holds items blocked on a missing earlier
    /// seq (an upstream framer panicked / was dropped), `dispatch_loop`
    /// must surface the gap as an error instead of returning `Ok(())`
    /// and producing a silently-truncated file.
    ///
    /// Simulates the failure mode by sending a single item with
    /// `seq=2` (no seq=0 or seq=1) and immediately dropping the
    /// sender. With `seq=2` alone, `pop_ready` cannot advance and
    /// the item sits in `pending` indefinitely; the channel-close
    /// `recv` error then drops us out of the outer loop.
    #[test]
    fn dispatch_loop_surfaces_gap_at_channel_close() {
        let (tx, rx) = sync_channel::<PipelineItem>(4);
        tx.send(PipelineItem {
            seq: 2,
            data: Ok(OutputChunk::Raw(vec![0u8; 8])),
        })
        .expect("send seq=2");
        drop(tx);

        // Empty worker_txs is fine: seq=2 can't pop (gap at 0,1) so
        // nothing is ever sent to a worker.
        let worker_txs: Vec<SyncSender<WriteOp>> = Vec::new();
        let failure = FirstFailure::new();

        let seq_total = SeqTotal::new();
        seq_total.announce(3);
        let result = dispatch_loop(&Inbox::detached(rx), &worker_txs, &failure, &seq_total);
        let err = result.expect_err("gap at channel close must surface as Err");
        let msg = err.to_string();
        assert!(
            msg.contains("reorder buffer"),
            "error should name the reorder-buffer state, got: {msg}",
        );
    }

    /// The tail-gap shape the reorder buffer cannot see.
    ///
    /// `dispatch_loop_surfaces_gap_at_channel_close` covers an INTERIOR gap,
    /// where the surviving items pile up behind the missing seq and
    /// `pending_len` is non-zero. If the FINAL framer dies instead, seq 0
    /// pops cleanly, the buffer drains to empty, and the channel closes with
    /// nothing stranded - so `pending_len` alone reports a short file as a
    /// complete one. Only the announced total catches it.
    #[test]
    fn dispatch_loop_surfaces_a_missing_tail_with_an_empty_reorder_buffer() {
        let (worker_tx, worker_rx) = sync_channel::<WriteOp>(4);
        let (tx, rx) = sync_channel::<PipelineItem>(4);
        tx.send(PipelineItem {
            seq: 0,
            data: Ok(OutputChunk::Raw(vec![0u8; 8])),
        })
        .expect("send seq=0");
        drop(tx);

        let worker_txs = vec![worker_tx];
        let failure = FirstFailure::new();
        let seq_total = SeqTotal::new();
        // Two blobs were dispatched upstream; only seq 0 ever arrived.
        seq_total.announce(2);

        let result = dispatch_loop(&Inbox::detached(rx), &worker_txs, &failure, &seq_total);
        let msg = result
            .expect_err("a missing final seq is a short file, not a success")
            .to_string();
        assert!(
            msg.contains("after 1 of 2"),
            "error must name what arrived vs what was expected, got: {msg}",
        );
        drop(worker_rx);
    }

    /// Passing counterpart: the same one-item stream, correctly announced,
    /// must still succeed. Guards against a regression that fails every run.
    #[test]
    fn dispatch_loop_accepts_a_complete_stream() {
        let (worker_tx, worker_rx) = sync_channel::<WriteOp>(4);
        let (tx, rx) = sync_channel::<PipelineItem>(4);
        tx.send(PipelineItem {
            seq: 0,
            data: Ok(OutputChunk::Raw(vec![0u8; 8])),
        })
        .expect("send seq=0");
        drop(tx);

        let worker_txs = vec![worker_tx];
        let failure = FirstFailure::new();
        let seq_total = SeqTotal::new();
        seq_total.announce(1);

        dispatch_loop(&Inbox::detached(rx), &worker_txs, &failure, &seq_total)
            .expect("a complete one-item stream is not a truncation");
        drop(worker_rx);
    }
}
