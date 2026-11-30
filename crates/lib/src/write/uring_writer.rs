//! io_uring writer thread with registered buffers for pipelined PBF output.
//!
//! Runs the shared ordered-delivery loop
//! (`super::pipeline::deliver_in_order`) into an io_uring sink instead of
//! the buffered one. Uses
//! `O_DIRECT` + `WriteFixed` with pre-registered
//! aligned buffers for maximum throughput when the pipeline is I/O-bound
//! (e.g. `Compression::None` on erofs).
//!
//! Data is accumulated into 256 KB registered buffers (same strategy as
//! `super::direct_writer::DirectWriter`, which only `linux-direct-io`
//! builds). When a buffer fills, a `WriteFixed`
//! SQE is submitted. CQEs are reaped to recycle buffer indices via a free-list.

use super::IO_BUF_BYTES;

use std::collections::VecDeque;

use crate::error::{Error, Result};
use crate::tunables::NUM_BUFS;
use crate::write::pipeline::{Inbox, OutputSink, SeqTotal, deliver_in_order};
use io_uring::IoUring;
use io_uring::opcode;
use io_uring::types::Fixed;
use std::alloc::{self, Layout};
use std::fs::File;
use std::io;
use std::mem::ManuallyDrop;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::SyncSender;

use super::metrics::WriterMetrics;
use crate::direct_io::{alloc_aligned_zeroed, round_up};

/// Registered file descriptor index for the output file.
const OUT_FD_IDX: u32 = 0;

/// Extract the buffer index from user_data (bits 0-15). The whole field is
/// decoded, so an index outside the pool is seen as one rather than aliasing
/// a valid slot; `reap_cqes` checks it against the outstanding set.
const fn ud_buf_idx(ud: u64) -> u16 {
    (ud & 0xFFFF) as u16
}

/// Extract the expected length from user_data (bits 16+).
#[allow(clippy::cast_possible_truncation)] // upper 48 bits, max 256KB << 16 fits u32
const fn ud_expected_len(ud: u64) -> u32 {
    (ud >> 16) as u32
}

// `NUM_BUFS` (in `crate::tunables`) is asserted there to fit the `u64`
// outstanding-slot mask of `UringState`; widening the pool means widening it.

// ---------------------------------------------------------------------------
// AlignedBufferPool - contiguous aligned allocation with free-list
// ---------------------------------------------------------------------------

/// A pool of aligned buffers for io_uring registered I/O.
///
/// Allocates a single contiguous block of `count × buf_size` bytes, aligned
/// to the output file's direct I/O alignment. `buf_size` is a multiple of
/// that alignment, so every buffer starts aligned too. Each buffer is
/// addressed by index (0..count). A free-list tracks which indices are
/// available for use.
struct AlignedBufferPool {
    base: NonNull<u8>,
    layout: Layout,
    count: u16,
    buf_size: usize,
    /// The direct I/O alignment `crate::direct_io` discovered for the output
    /// file: a power of two dividing `buf_size`. Every `WriteFixed` address,
    /// offset and length is a multiple of it.
    align: usize,
    free: VecDeque<u16>,
}

// Safety: AlignedBufferPool is a plain owned byte array with no shared references.
// It is only accessed by the owning writer thread.
unsafe impl Send for AlignedBufferPool {}

impl AlignedBufferPool {
    /// Allocate `count` buffers of `buf_size` bytes each, aligned to `align`
    /// (a power of two dividing `buf_size`).
    fn new(count: u16, buf_size: usize, align: usize) -> Result<Self> {
        if !align.is_power_of_two() || !buf_size.is_multiple_of(align) {
            return Err(Error::internal(
                "io_uring buffer size is not a multiple of the direct I/O alignment",
            ));
        }
        let total = buf_size * count as usize;
        let (base, layout) = alloc_aligned_zeroed(total, align)?;
        let mut free = VecDeque::with_capacity(count as usize);
        for i in 0..count {
            free.push_back(i);
        }
        Ok(Self {
            base,
            layout,
            count,
            buf_size,
            align,
            free,
        })
    }

    /// Pointer to the start of buffer at `index`. Indices come from the
    /// free list (`0..count`) and the completions' user data, which carry the
    /// index of a submitted buffer back; one outside the pool would make the
    /// offset below point past the allocation, so it panics instead.
    fn buf_ptr(&self, index: u16) -> *mut u8 {
        assert!(
            index < self.count,
            "io_uring buffer index {index} outside the pool of {}",
            self.count
        );
        // Safety: index < count, so offset is within the allocation.
        unsafe { self.base.as_ptr().add(index as usize * self.buf_size) }
    }

    /// Build the iovec array for `register_buffers`.
    fn iovecs(&self) -> Vec<libc::iovec> {
        (0..self.count)
            .map(|i| libc::iovec {
                iov_base: self.buf_ptr(i).cast::<libc::c_void>(),
                iov_len: self.buf_size,
            })
            .collect()
    }

    /// Acquire a free buffer index. Returns `None` if all buffers are in-flight.
    fn acquire(&mut self) -> Option<u16> {
        self.free.pop_front()
    }

    /// Return a buffer index to the free-list.
    fn release(&mut self, index: u16) {
        self.free.push_back(index);
    }
}

impl Drop for AlignedBufferPool {
    fn drop(&mut self) {
        // Safety: base was allocated with this layout in `new`.
        unsafe { alloc::dealloc(self.base.as_ptr(), self.layout) };
    }
}

// ---------------------------------------------------------------------------
// UringState - io_uring ring + buffered accumulation
// ---------------------------------------------------------------------------

/// Manages the io_uring ring and buffered write accumulation.
///
/// Data is written via [`write`](Self::write), which copies bytes into the
/// current registered buffer. When the buffer fills (256 KB), it is submitted
/// as a `WriteFixed` SQE. CQEs are reaped to recycle buffer indices.
struct UringState {
    ring: IoUring,
    /// Freed only by `Drop`, and only once no request can still read it; see
    /// there. Never dropped implicitly.
    pool: ManuallyDrop<AlignedBufferPool>,
    /// Index of the buffer currently being filled (`None` = need to acquire).
    current_buf: Option<u16>,
    /// Bytes filled in the current buffer.
    current_len: usize,
    /// Physical write offset (always advances by multiples of the alignment).
    write_offset: u64,
    /// Bytes accepted into registered buffers, excluding alignment padding.
    /// Updated only by `accept_buffered` after bytes have been copied/read.
    /// Completion errors still abort before `flush_final` can truncate.
    logical_size: u64,
    /// The slots the kernel owns, one bit per buffer index: set when the
    /// slot's `WriteFixed` SQE is pushed (published in the SQ, whether or not
    /// a later `io_uring_enter` succeeds in submitting it), cleared by its
    /// one terminal CQE. Counting at push rather than at a successful submit
    /// is what keeps a request queued by a failed submit inside the drain.
    outstanding: u64,
    /// A completion arrived for a slot that was not outstanding (or outside
    /// the pool). The outstanding set no longer proves which requests are
    /// live, so the pool is never reused or freed after this.
    poisoned: bool,
    /// The invocation whose writer counters the ring's submits, waits and
    /// fsync record into.
    invocation: crate::host::Permit,
}

impl UringState {
    /// Append `data` to the output.
    ///
    /// Accumulates into the current registered buffer. When the buffer fills,
    /// submits a `WriteFixed` SQE. Handles any data size by splitting across
    /// multiple buffer fills.
    fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut offset = 0;
        while offset < data.len() {
            // Ensure we have a current buffer.
            if self.current_buf.is_none() {
                let idx = self.acquire_buffer()?;
                self.current_buf = Some(idx);
                self.current_len = 0;
            }
            // Safety: current_buf is Some - we just ensured it above.
            let buf_idx = match self.current_buf {
                Some(idx) => idx,
                None => return Err(Error::internal("no current buffer")),
            };

            let remaining = self.pool.buf_size - self.current_len;
            let chunk = remaining.min(data.len() - offset);

            // Copy chunk into the current registered buffer.
            // Safety: buf_idx is valid (acquired from pool), offset is within
            // the buffer allocation, and the buffer is not in-flight.
            let t_pack = crate::counters::Stopwatch::start();
            unsafe {
                let dst = self.pool.buf_ptr(buf_idx).add(self.current_len);
                std::ptr::copy_nonoverlapping(data.as_ptr().add(offset), dst, chunk);
            }
            t_pack.record_ns(&self.metrics().uring_pack_ns);
            self.accept_buffered(chunk);
            offset += chunk;

            // If buffer is full, submit it.
            if self.current_len == self.pool.buf_size {
                self.submit_current()?;
            }
        }
        Ok(())
    }

    /// Account for initialized payload bytes in the current buffer.
    /// Both framed writes and CopyRange reads use this accounting protocol.
    #[allow(clippy::cast_possible_truncation)] // bytes as u64: usize fits u64
    fn accept_buffered(&mut self, bytes: usize) {
        self.current_len += bytes;
        self.logical_size += bytes as u64;
    }

    /// Submit the current accumulation buffer as a `WriteFixed` SQE.
    fn submit_current(&mut self) -> Result<()> {
        let buf_idx = match self.current_buf.take() {
            Some(idx) => idx,
            None => return Ok(()),
        };
        let len = self.current_len;
        self.current_len = 0;
        self.submit_buffer(buf_idx, len)
    }

    /// Submit a registered buffer as a `WriteFixed` SQE.
    ///
    /// Handles O_DIRECT alignment padding. Pushing the SQE is the ownership
    /// transfer: the slot becomes outstanding and `write_offset` advances
    /// there, before the fallible submit, so a submit error leaves a request
    /// the drain still waits for. Releases the buffer immediately if
    /// `data_len` is zero.
    /// Does **not** update `logical_size`: `accept_buffered` already counted
    /// payload bytes, and alignment padding must never contribute.
    ///
    /// One submit per full 256 KiB buffer is deliberate, not an oversight:
    /// queueing several before one `enter` was proposed and refused
    /// (2026-11-26). A planet `sort --io-uring` cell (bygg, `1cddf081`, 53.1 s)
    /// spent 217 ms in 350,993 submits in total, so removing every one saves
    /// at most 0.4 % of wall, under the noise floor; and the same-disk
    /// pwrite pool is the faster backend at most measured points anyway.
    #[allow(clippy::cast_possible_truncation)] // aligned_len as u32/u64, buf_idx as u64: bounded by IO_BUF_BYTES/NUM_BUFS
    fn submit_buffer(&mut self, buf_idx: u16, data_len: usize) -> Result<()> {
        if data_len == 0 {
            self.pool.release(buf_idx);
            return Ok(());
        }

        // Pad to the file's alignment for O_DIRECT. Zero-fill the padding
        // region (buffer memory may have stale data from a previous use).
        let aligned_len = round_up(data_len, self.pool.align);
        if aligned_len > data_len {
            // Safety: buf_idx is valid and not in-flight, padding is within
            // the buffer allocation (aligned_len <= buf_size).
            unsafe {
                let dst = self.pool.buf_ptr(buf_idx).add(data_len);
                std::ptr::write_bytes(dst, 0, aligned_len - data_len);
            }
        }

        let ptr = self.pool.buf_ptr(buf_idx).cast_const();
        let sqe = opcode::WriteFixed::new(Fixed(OUT_FD_IDX), ptr, aligned_len as u32, buf_idx)
            .offset(self.write_offset)
            .build()
            // Pack buf_idx (low 16 bits) and expected length (upper 48 bits) into user_data
            // so reap_cqes can detect short writes.
            .user_data((aligned_len as u64) << 16 | buf_idx as u64);

        // Safety: the SQE references a registered buffer (buf_idx) and a
        // registered fd (OUT_FD_IDX). The buffer will not be touched until the
        // CQE is reaped (enforced by the free-list protocol).
        self.push_sqe(&sqe)?;
        self.outstanding |= 1 << buf_idx;
        self.write_offset += aligned_len as u64;

        let t_submit = crate::counters::Stopwatch::start();
        self.enter(0)
            .map_err(|e| e.context("io_uring submit failed"))?;
        let metrics = self.metrics();
        metrics.uring_submit_calls.fetch_add(1, Relaxed);
        t_submit.record_ns(&metrics.uring_submit_ns);

        Ok(())
    }

    /// `io_uring_enter`: submit every queued SQE and, for `want > 0`, wait
    /// for that many completions. An interrupted call is not a failure: the
    /// queued entries stay queued and the next enter submits them, so EINTR
    /// returns `Ok` and the caller's loop decides whether to enter again (the
    /// teardown drain counts it as one of its rounds).
    fn enter(&mut self, want: usize) -> Result<()> {
        #[cfg(pbfhogg_test_hooks)]
        if let Some(e) = self.invocation.faults().on_uring_enter() {
            return Err(e);
        }
        let submitter = self.ring.submitter();
        let result = if want == 0 {
            submitter.submit()
        } else {
            submitter.submit_and_wait(want)
        };
        match result {
            Ok(_) => Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Acquire a free buffer, reaping CQEs if necessary.
    fn acquire_buffer(&mut self) -> Result<u16> {
        loop {
            if let Some(idx) = self.pool.acquire() {
                // Refused before its bytes are exposed for filling: the free
                // list and the outstanding set must never share a slot.
                if self.outstanding & (1 << idx) != 0 {
                    self.poisoned = true;
                    return Err(Error::internal(
                        "io_uring free list handed out an outstanding buffer",
                    ));
                }
                return Ok(idx);
            }
            // All buffers outstanding: wait until one completes.
            if self.outstanding == 0 {
                return Err(Error::internal("no free buffers and nothing in-flight"));
            }
            self.reap_cqes(true)?;
        }
    }

    /// Push a single SQE to the submission queue. The ring is built with
    /// `2 * NUM_BUFS` entries and each slot has at most one SQE outstanding,
    /// so a full SQ is a broken invariant, not a condition to wait out (the
    /// crate's `squeue_wait` only makes room on an SQPOLL ring, which this
    /// writer does not build).
    fn push_sqe(&mut self, sqe: &io_uring::squeue::Entry) -> Result<()> {
        // Safety: the SQE references a registered buffer and the registered
        // output fd; the buffer's slot becomes outstanding as soon as this
        // returns, and the pool outlives every outstanding request (see
        // `Drop`).
        unsafe { self.ring.submission().push(sqe) }
            .map_err(|_| Error::internal("io_uring SQ full with one SQE per registered buffer"))
    }

    /// Reap completed CQEs and recycle buffer indices.
    ///
    /// If `wait` is true, enters the ring and blocks until at least one CQE
    /// is available. Visible completions are harvested even when that enter
    /// fails, and the whole visible batch is validated before the first
    /// error (enter, write or protocol) is returned, so a later bad CQE is
    /// never left for a drain that sees nothing outstanding.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // ud as u16, result as u32: io_uring CQE fields
    fn reap_cqes(&mut self, wait: bool) -> Result<()> {
        let mut first: Option<Error> = None;
        if wait && self.outstanding != 0 && !self.poisoned {
            let t_wait = crate::counters::Stopwatch::start();
            if let Err(e) = self.enter(1) {
                first = Some(e.context("io_uring submit_and_wait failed"));
            }
            let elapsed = t_wait.elapsed_ns();
            let metrics = self.metrics();
            metrics.uring_submit_and_wait_calls.fetch_add(1, Relaxed);
            metrics.uring_submit_and_wait_ns.fetch_add(elapsed, Relaxed);
        }
        let count = self.pool.count;
        let mut completion = self.ring.completion();
        completion.sync();
        for cqe in &mut completion {
            let ud = cqe.user_data();
            let buf_idx = ud_buf_idx(ud);
            let expected_len = ud_expected_len(ud);
            let result = cqe.result();

            if buf_idx >= count || self.outstanding & (1 << buf_idx) == 0 {
                // A completion this writer cannot attribute to a live
                // request: the outstanding set stops being a proof.
                self.poisoned = true;
                first.get_or_insert_with(|| {
                    Error::internal(format!(
                        "io_uring completion for buffer {buf_idx}, which was not outstanding"
                    ))
                });
                continue;
            }
            // The one terminal CQE retires the slot, success or failure.
            self.outstanding &= !(1 << buf_idx);
            self.pool.release(buf_idx);

            if result < 0 {
                first.get_or_insert_with(|| io::Error::from_raw_os_error(-result).into());
            } else if result.cast_unsigned() != expected_len {
                first.get_or_insert_with(|| {
                    Error::io_kind(
                        io::ErrorKind::WriteZero,
                        format!(
                            "io_uring short write: expected {expected_len} bytes, got {result}"
                        ),
                    )
                });
            }
        }
        drop(completion);
        first.map_or(Ok(()), Err)
    }

    /// The writer counters of this ring's invocation.
    fn metrics(&self) -> &WriterMetrics {
        &self.invocation.metrics().writer
    }

    /// Drain all in-flight SQEs.
    fn drain(&mut self) -> Result<()> {
        while self.outstanding != 0 {
            if self.poisoned {
                return Err(Error::internal(
                    "io_uring completion accounting lost; cannot drain",
                ));
            }
            self.reap_cqes(true)?;
        }
        // A completion visible with nothing outstanding is unattributable;
        // inspect the CQ once more so it poisons the state rather than
        // surviving finalization.
        self.reap_cqes(false)
    }

    /// Drain in-flight SQEs on the teardown path, ignoring their outcomes.
    ///
    /// [`drain`](Self::drain) stops at the first failing CQE, which is exactly
    /// the case teardown has to survive: the remaining completions are still
    /// pending when the state is dropped. This keeps reaping until the ring is
    /// quiet, or until the round cap.
    ///
    /// This is best-effort cleanup, not a wall-clock shutdown guarantee.
    /// The round cap only limits retries after errors and interruptions (an
    /// EINTR is one round): `submit_and_wait(1)` itself has no deadline, and a
    /// failed enter need not consume a CQE. A poisoned state stops at once,
    /// since no wait can restore the proof of which requests are live. If the
    /// drain stops with requests outstanding, `Drop` keeps their buffers
    /// alive instead of freeing them; a timed return would not have
    /// established quiescence either, so the cap is safe only because of that
    /// ownership fallback.
    fn drain_best_effort(&mut self) {
        let mut rounds = 0_u32;
        while self.outstanding != 0 && !self.poisoned && rounds < u32::from(NUM_BUFS) * 4 {
            rounds += 1;
            if self.reap_cqes(true).is_err() {
                // A failing CQE retires its slot; a failed enter may retire
                // none. Retry either case up to the round cap.
            }
        }
        // Inspect what is visible without entering, so an unattributable
        // completion poisons the state before `Drop` decides on the pool.
        if self.reap_cqes(false).is_err() {
            // Recorded in `poisoned` or `outstanding`; nothing to return.
        }
    }

    /// Flush the current partial buffer, drain all in-flight writes,
    /// truncate to logical size, and (when `finish` is durable) sync to disk.
    /// A deferred finish leaves the sync to the output's owner.
    fn flush_final(&mut self, file: &File, finish: super::Finish) -> Result<()> {
        self.submit_current()?;
        self.drain()?;
        file.set_len(self.logical_size)?;
        if finish == super::Finish::Durable {
            // A path-constructor writer's own durability.
            self.metrics().sync_recorded(file)?;
        }
        Ok(())
    }
}

/// Quiesce the ring before the registered buffers are deallocated.
///
/// Every error path out of `uring_init_and_run` - a failed `write`, an error
/// from the delivery loop, a failed `flush_final` - drops `UringState` with
/// SQEs possibly outstanding. Closing the ring fd is **not** a synchronous
/// barrier: `io_uring_release` hands the context to `io_ring_exit_work` on a
/// workqueue, which cancels requests and only then unpins the registered
/// pages. Userspace returns from `close(2)` long before that finishes. Freeing
/// the pool while a `WriteFixed` is still outstanding would let the allocator
/// reissue memory the kernel then copies into the output file - another
/// allocation's contents written to disk - so the pool is freed only on
/// proof that nothing can read it.
///
/// The proof is all three of: the drain retired every outstanding slot, no
/// completion arrived for a slot that was not outstanding, and
/// `unregister_buffers` succeeded. Then the pool is freed here, before the
/// ring drops. Otherwise the allocation is deliberately leaked (at most
/// `NUM_BUFS * IO_BUF_BYTES`, on a path that needs repeated enter failures or
/// a broken completion protocol) and the ring still drops normally: its
/// registered file holds its own kernel reference, and the kernel's exit work
/// cancels or waits out the requests and unpins the pages on its own
/// schedule. Leaking the ring as well would only add a leaked descriptor and
/// a locked-memory charge that never returns.
///
/// Unregistering explicitly on the quiet path matters on its own: the same
/// deferred exit work is what unpins on close, and until it runs the pages
/// stay charged against the user's locked memory, so writers opened one after
/// another in one process (or by the same user) would refuse at
/// `register_buffers` with ENOMEM under a limit that holds one writer
/// comfortably. Unregistering a quiet ring unpins synchronously.
impl Drop for UringState {
    fn drop(&mut self) {
        self.drain_best_effort();
        let quiet = self.outstanding == 0 && !self.poisoned;
        if quiet && self.ring.submitter().unregister_buffers().is_ok() {
            // Safety: no request references the pool (see above), the
            // registration is gone, and the pool is never touched again.
            unsafe { ManuallyDrop::drop(&mut self.pool) };
            #[cfg(pbfhogg_test_hooks)]
            self.invocation.faults().on_uring_pool_freed();
        } else {
            // Retained: never freed. See above.
            #[cfg(pbfhogg_test_hooks)]
            self.invocation.faults().on_uring_pool_retained();
        }
    }
}

// ---------------------------------------------------------------------------
// CopyRange handling
// ---------------------------------------------------------------------------

/// A `CopyRange` payload is read by `copy_range::read_range` straight into
/// the current registered buffer, and the normal accumulator submits full
/// buffers via `submit_current` (always aligned, always safe).
///
/// The previous design used linked `ReadFixed` → `WriteFixed` SQE chains to
/// keep the data path fully async, but that submitted a `WriteFixed` whose
/// length was `copy_len` rounded up to the alignment on every CopyRange call.
/// When `copy_len` was not a multiple of the alignment, the write padded out
/// to the next aligned boundary on disk while `logical_size` tracked only the real
/// data bytes. The result: mid-stream zero-filled gaps in the output that
/// `set_len(logical_size)` could not remove (the gaps were inside the file,
/// not at the end). Readers saw `OSMHeader` followed by nulls where the next
/// `OSMData` blob header should have been.
///
/// This sink preserves the writer's core invariant: mid-stream `WriteFixed`
/// SQEs are always `IO_BUF_BYTES` (a multiple of the alignment) because
/// `filled` submits only when `current_len == IO_BUF_BYTES`; a partial
/// buffer carries over to the next item, and only the final flush_final SQE
/// is partial, its trailing zero-padding then truncated by `set_len`.
///
/// The read lands directly in the registered buffer at `current_len`, so
/// there is no user-space bounce buffer and no extra copy beyond what the
/// kernel's read path already performs. A short read is progress: a buffered
/// input needs no O_DIRECT alignment on the destination, length or offset,
/// and the alignment the O_DIRECT output needs is kept by submitting full
/// buffers only. A direct input (pass 2 of `sort` / `cat --dedupe` under
/// `--direct-io`) cannot be read into an arbitrary buffer position, so
/// `read_range` reads it in aligned chunks into the sink's own scratch and
/// copies each chunk into these reservations: one memcpy per byte more than
/// the buffered route, and no page-cache fill.
///
/// `read_range` enforces the reservation protocol; `space` and `filled`
/// still bounds-check against the buffer with checked arithmetic, because
/// `current_len` feeds the pointer arithmetic below.
impl super::copy_range::ReadSink for UringState {
    fn space(&mut self, want: usize) -> Result<&mut [u8]> {
        let buf_idx = match self.current_buf {
            Some(idx) => idx,
            None => {
                let idx = self.acquire_buffer()?;
                self.current_buf = Some(idx);
                self.current_len = 0;
                idx
            }
        };
        let free = self
            .pool
            .buf_size
            .checked_sub(self.current_len)
            .ok_or_else(|| Error::internal("io_uring buffer filled past its size"))?;
        let len = free.min(want);
        // Safety: `buf_idx` was acquired from the pool and is not in flight
        // (only submitted buffers are, and `current_buf` is taken on submit).
        // The slice covers `current_len..current_len + len` of that one
        // buffer, inside its allocation since `len <= buf_size - current_len`,
        // and never another buffer an in-flight `WriteFixed` may be reading.
        // The pool is allocated zeroed, so the bytes are initialised. The
        // borrow of `self` ends before `filled` can submit the buffer.
        Ok(unsafe {
            std::slice::from_raw_parts_mut(self.pool.buf_ptr(buf_idx).add(self.current_len), len)
        })
    }

    fn filled(&mut self, n: usize) -> Result<()> {
        let free = self
            .pool
            .buf_size
            .checked_sub(self.current_len)
            .ok_or_else(|| Error::internal("io_uring buffer filled past its size"))?;
        if self.current_buf.is_none() || n > free {
            return Err(Error::internal(
                "io_uring CopyRange read reported more than its buffer space",
            ));
        }
        self.accept_buffered(n);
        if self.current_len == self.pool.buf_size {
            self.submit_current()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Writer thread entry point
// ---------------------------------------------------------------------------

/// io_uring writer thread: receives framed blobs via channel and writes them
/// to disk using io_uring `WriteFixed` with registered aligned buffers.
///
/// Opens the output file with `O_DIRECT`, creates an io_uring instance,
/// registers the fd and buffer pool. Init errors are sent back via `init_tx`
/// so the constructor can propagate them immediately.
#[allow(clippy::needless_pass_by_value)] // Thread entry point - owned values required for move closure.
pub(crate) fn uring_writer_thread(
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
    uring_init_and_run(
        &rx,
        &path,
        &framed_header,
        &init_tx,
        expected,
        finish,
        cancel,
    )
}

/// Refuse, as a typed platform refusal, a ring whose kernel cannot run
/// `WriteFixed` or whose opcode probe fails for a reason other than age.
fn require_write_fixed(ring: &IoUring) -> Result<()> {
    let mut probe = io_uring::Probe::new();
    match ring.submitter().register_probe(&mut probe) {
        Ok(()) if probe.is_supported(opcode::WriteFixed::CODE) => Ok(()),
        Ok(()) => Err(Error::platform_unsupported(
            "io-uring",
            io::Error::new(
                io::ErrorKind::Unsupported,
                "kernel does not support io_uring WriteFixed (requires Linux 5.1+)",
            ),
        )),
        // IORING_REGISTER_PROBE arrived in Linux 5.6, but WriteFixed has
        // existed since io_uring itself (5.1). With the ring already set up,
        // EINVAL here is a 5.1-5.5 kernel that supports WriteFixed and cannot
        // say so; refusing it would reject a working host.
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        Err(e) => Err(Error::platform_unsupported(
            "io-uring",
            setup_step(e, "io_uring opcode probe failed"),
        )),
    }
}

/// The soft `RLIMIT_MEMLOCK`, or `None` where it cannot be read.
fn memlock_soft_limit() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // Safety: limit is a valid writable rlimit for getrlimit.
    (unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) } == 0).then_some(limit.rlim_cur)
}

/// Classify a failed registration of the buffer pool, given the soft
/// `RLIMIT_MEMLOCK` the caller read (`None` where it could not be read).
///
/// ENOMEM covers both the locked-memory allowance and generic kernel resource
/// exhaustion, so the failure is attributed to the limit, and refused as a
/// platform feature, only when the errno is ENOMEM or EPERM and the soft
/// limit is below the pool: such a host cannot run the writer as configured
/// whatever else it is doing. That is an attribution, not a proof (the kernel
/// can exempt or charge less than the pool's bytes). A soft limit at or above
/// the pool does not rule the limit out either (other locked memory of the
/// same user shares it, a second writer among them), but the cause is then
/// unproven and the error stays an ordinary I/O failure, as resource
/// exhaustion is everywhere else.
fn classify_register_failure(e: io::Error, soft_limit: Option<u64>) -> Error {
    let full = u64::from(NUM_BUFS) * IO_BUF_BYTES as u64;
    let limited = soft_limit.is_some_and(|soft| soft < full);
    if limited && matches!(e.raw_os_error(), Some(libc::ENOMEM | libc::EPERM)) {
        Error::platform_unsupported(
            "io-uring",
            io::Error::from(Error::from(e).context(format!(
                "register_buffers failed: RLIMIT_MEMLOCK below the registered pool \
                 (needs {} MiB, try `ulimit -l unlimited`)",
                full / (1024 * 1024)
            ))),
        )
    } else {
        Error::from(e).context("register_buffers failed")
    }
}

/// A setup failure `source` with the failing step named, as the `io::Error`
/// a platform refusal holds. The original error stays the cause inside the
/// carried chain; `report()` prints `step: cause` after the refusal's own
/// text.
fn setup_step(source: io::Error, step: &'static str) -> io::Error {
    io::Error::from(Error::from(source).context(step))
}

/// Initialize the io_uring ring and run the writer loop.
///
/// Separated from `uring_writer_thread` to keep the init error signaling
/// outside the main logic.
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn uring_init_and_run(
    rx: &Inbox,
    path: &std::path::Path,
    framed_header: &[u8],
    init_tx: &SyncSender<Result<()>>,
    expected: &SeqTotal,
    finish: super::Finish,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    let (mut state, file) = open_ring(path, cancel)?;

    // Step 6: Write header, a handoff like any chunk. Before the init
    // signal, as the pwrite backend writes its header before signalling: a
    // header large enough to fill a registered buffer submits here, and a
    // failed submission then fails the constructor rather than a later
    // write. A failure returns without signalling; the constructor sees the
    // channel close and recovers this error by joining the thread, after
    // `state`'s teardown guard has run.
    let metrics = &cancel.metrics().writer;
    metrics.time_handoff(|| state.write(framed_header))?;
    metrics.record_accepted(framed_header.len() as u64);

    // Step 7: Signal successful init.
    init_tx
        .send(Ok(()))
        .map_err(|_| Error::internal("constructor dropped before init completed"))?;

    // Step 8: The shared ordered-delivery loop, into the ring's buffers. It
    // proves the stream complete before returning `Ok`; finalizing a short
    // stream here would pad and `set_len` it into a well-formed-looking file.
    deliver_in_order(
        rx,
        &mut UringSink {
            state: &mut state,
            cancel,
            direct: super::copy_range::DirectScratch::default(),
        },
        expected,
        metrics,
    )?;

    // Step 9: Flush and finalize.
    state.flush_final(&file, finish)?;

    Ok(())
}

/// Steps 1-5: build the ring, open the output, register file and pool, and
/// hand both to a `UringState`.
fn open_ring(path: &std::path::Path, cancel: &crate::host::Recorder) -> Result<(UringState, File)> {
    // Step 1: Declare the buffer pool. It is allocated in step 3, once the
    // output file has reported its direct I/O alignment, but declared here
    // so that locals drop ring first, pool second on an error return before
    // the state is built.
    let pool: AlignedBufferPool;

    // Step 2: Create io_uring ring.
    let mut builder = IoUring::builder();
    builder.setup_clamp();
    // Ring depth: enough headroom so one `WriteFixed` can be in flight per
    // registered buffer without the submission queue stalling, plus slack
    // for bursty submission.
    let ring_depth = u32::from(NUM_BUFS) * 2;
    let ring = builder.build(ring_depth).map_err(|e| {
        // Before Linux 5.12, ring memory can be charged to RLIMIT_MEMLOCK.
        // io_uring_setup also uses ENOMEM for generic kernel resource
        // exhaustion. The later threshold covers registered buffers; ring
        // memory depends on kernel ring parameters. Keep ENOMEM ordinary until
        // a reliable ring-specific threshold is available.
        // Only setup refusal is skippable. Resource exhaustion and runtime
        // submission/completion errors remain ordinary I/O failures.
        let refused = matches!(
            e.raw_os_error(),
            Some(libc::ENOSYS | libc::EPERM | libc::EACCES | libc::EOPNOTSUPP)
        );
        if refused {
            Error::platform_unsupported("io-uring", setup_step(e, "io_uring creation failed"))
        } else {
            Error::from(e).context("io_uring creation failed")
        }
    })?;

    // Step 2b: Probe supported opcodes for clear error messages on old kernels.
    require_write_fixed(&ring)?;

    // Step 3: Open file with O_DIRECT, after the ring refusals above so they
    // precede file creation, then allocate the pool at the alignment the
    // file reported.
    let (file, align) = crate::direct_io::create_for_write(path, Some(cancel))?;

    // Step 4: Register the output fd so `WriteFixed` can reference it by slot.
    ring.submitter()
        .register_files(&[file.as_raw_fd()])
        .map_err(|e| Error::from(e).context("register_files failed"))?;

    // Step 5: Allocate and register the buffer pool (this is where
    // RLIMIT_MEMLOCK bites). The pool is the full `NUM_BUFS` or nothing, on
    // purpose. Its size is not a user choice but one fixed, measured shape:
    // every bench number recorded for an io_uring command is a number for
    // this pool, and a pool that shrank to fit the host's allowance would
    // make those numbers depend silently on the host and on what else the
    // user had pinned, a configuration no bench owns. So a host whose
    // allowance cannot hold the pool is refused (exit 3 where the soft limit
    // is below it), and a second concurrent writer under a tight allowance
    // is refused too rather than leaving headroom for it: the remedy is
    // raising the limit, which `docs/guide/configuration.md` describes.
    pool = AlignedBufferPool::new(NUM_BUFS, IO_BUF_BYTES, align)?;
    let iovecs = pool.iovecs();
    // Safety: iovecs point into the pool allocation, which outlives the
    // ring's use of it: `UringState` frees it only after a drain and a
    // successful unregister. On an early return before the state exists no
    // SQE was ever pushed, so `pool` (declared before `ring`, so dropped
    // after it) frees memory no request can read; a failed registration is
    // rolled back by the kernel.
    unsafe { ring.submitter().register_buffers(&iovecs) }
        .map_err(|e| classify_register_failure(e, memlock_soft_limit()))?;
    cancel
        .metrics()
        .writer
        .uring_registered_buffers
        .fetch_add(u64::from(NUM_BUFS), Relaxed);

    // The state owns ring and pool from here on, before the next fallible
    // step (the init signal), so every later exit goes through its `Drop`.
    let state = UringState {
        ring,
        pool: ManuallyDrop::new(pool),
        current_buf: None,
        current_len: 0,
        write_offset: 0,
        logical_size: 0,
        outstanding: 0,
        poisoned: false,
        invocation: cancel.permit(),
    };
    Ok((state, file))
}

/// The io_uring byte path for [`deliver_in_order`]: copy into the ring's
/// registered buffers (flattening at the backend boundary), and between
/// items reap completions without blocking.
struct UringSink<'a> {
    state: &'a mut UringState,
    cancel: &'a crate::host::Recorder,
    /// The aligned scratch a `CopyRange` from a direct input reads through,
    /// kept across copies on this thread.
    direct: super::copy_range::DirectScratch,
}

impl UringSink<'_> {
    /// Test-only: the fault plan's `uring_panic_at_dispatch`, counted per
    /// handoff operation (each `Framed` or `Raw` chunk, each piece of a
    /// `RawChunks`, each `CopyRange`). Simulates a mid-stream panic in the
    /// uring writer thread; the writer's join surfaces it as an error.
    /// Release builds compile this out entirely.
    #[cfg_attr(not(pbfhogg_test_hooks), inline(always))]
    fn fault_point(&self) {
        #[cfg(pbfhogg_test_hooks)]
        self.cancel.faults().on_uring_dispatch();
    }
}

impl OutputSink for UringSink<'_> {
    const BACKEND: &'static str = "uring writer";

    fn write_owned(&mut self, bytes: Vec<u8>) -> Result<()> {
        self.fault_point();
        self.state.write(&bytes)
    }

    /// Gather the envelope and body straight into the registered slabs:
    /// `write` fills one slab at a time, carries the partial slab into the
    /// next item, submits only full slabs mid-stream and releases a slot only
    /// on its write's completion, so the segments drop here, once copied.
    fn write_segments(&mut self, segments: super::pipeline::RawSegments) -> Result<()> {
        self.fault_point();
        segments
            .bytes
            .iter()
            .try_for_each(|bytes| self.state.write(bytes))
    }

    fn copy_range(
        &mut self,
        in_file: crate::read::input::InputFile,
        offset: u64,
        len: u64,
    ) -> Result<()> {
        self.fault_point();
        let t_range = crate::counters::Stopwatch::start();
        let result = super::copy_range::read_range(
            &in_file,
            offset,
            len,
            self.cancel,
            self.state,
            &mut self.direct,
        );
        t_range.record_ns(&self.state.metrics().uring_range_read_ns);
        result?;
        // The Arc keeps the input open across the read loop.
        drop(in_file);
        Ok(())
    }

    /// Opportunistically reap CQEs without blocking to recycle buffers.
    /// Steady-state backend maintenance, deliberately outside the handoff
    /// timer (see `writer_handoff_ns`).
    fn after_drain(&mut self) -> Result<()> {
        self.state.reap_cqes(false)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Exercise the byte accumulator directly: compressed entity counts do
    /// not place writes at either the filesystem alignment or pool boundary.
    #[test]
    fn exact_size_padding_and_submission_boundaries() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring boundary writes",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        write_boundaries(Refusals::Skip);
    }

    /// Opt-in instrument: the same writes, run where the host was arranged
    /// to hold the full registered pool (a soft and hard `RLIMIT_MEMLOCK` of
    /// at least `NUM_BUFS * IO_BUF_BYTES`, on a scratch filesystem that
    /// accepts O_DIRECT). The ordinary cell above skips on a refusal, which
    /// on a host with the distribution default memlock hard limit is every
    /// run, so this is the run that proves the full pool registers and its
    /// buffers cycle. Because it is opt-in, a missing precondition is a
    /// failure, never a skip: a pass that ran nothing would be no evidence.
    /// Run it with `brokkr test full_registered_pool_instrument`.
    #[test]
    #[ignore = "opt-in: needs RLIMIT_MEMLOCK raised to the full registered pool; fails without it"]
    fn full_registered_pool_instrument() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring full-pool instrument",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        write_boundaries(Refusals::Fail);
    }

    /// What a boundary run does with a platform refusal.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Refusals {
        /// Skip, as every ordinary platform cell does.
        Skip,
        /// Fail: the opt-in instrument's precondition is unmet.
        Fail,
    }

    impl Refusals {
        /// Handle a setup or writer error at boundary length `len`: return
        /// after announcing a skip when it is a refusal labelled one of
        /// `accepted` and refusals skip; panic otherwise.
        #[track_caller]
        fn skip_or_panic(self, e: &crate::Error, accepted: &[&str], len: usize) {
            if self == Self::Fail {
                panic!(
                    "len={len}: the instrument needs io_uring with RLIMIT_MEMLOCK holding \
                     the full pool and an O_DIRECT scratch, and setup or the writer failed: {}",
                    e.report()
                );
            }
            if crate::test_support::refused(crate::test_support::Backend::IoUring, e, accepted) {
                crate::test_support::skip(format!("io_uring output: {e}"));
                return;
            }
            panic!("len={len}: unexpected io_uring setup or writer error: {e}");
        }
    }

    /// Write each boundary length through `uring_init_and_run` and check
    /// bytes, length, submissions and the registered pool. The lengths
    /// include outputs spanning several whole pools, so the free list is
    /// exhausted and every buffer is reused.
    fn write_boundaries(refusals: Refusals) {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("uring-boundaries.bin");
        let (probe, align) = match crate::direct_io::create_for_write(&path, None) {
            Ok(opened) => opened,
            Err(e) => {
                refusals.skip_or_panic(&e, &["direct-io"], 0);
                return;
            }
        };
        drop(probe);
        let pool = usize::from(NUM_BUFS) * IO_BUF_BYTES;
        let lengths = [
            0,
            1,
            align - 1,
            align,
            align + 1,
            IO_BUF_BYTES - 1,
            IO_BUF_BYTES,
            IO_BUF_BYTES + 1,
            2 * IO_BUF_BYTES - 1,
            2 * IO_BUF_BYTES,
            2 * IO_BUF_BYTES + 1,
            pool - 1,
            pool,
            pool + 1,
            3 * pool + 7,
        ];
        for len in lengths {
            // A nonzero pattern makes stale padding or an interior gap visible.
            let bytes: Vec<u8> = (0..len)
                .map(|i| u8::try_from(i % 251 + 1).expect("pattern fits u8"))
                .collect();
            let invocation = crate::host::Invocation::new();
            let call = invocation.call().expect("fresh invocation");
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            drop(tx);
            let inbox = Inbox::detached(rx);
            let expected = SeqTotal::new();
            expected.announce(0);
            let (init_tx, init_rx) = std::sync::mpsc::sync_channel(1);
            // The initial byte handoff uses the same accumulator as every
            // framed blob; no PBF framing or compression changes its length.
            let result = uring_init_and_run(
                &inbox,
                &path,
                &bytes,
                &init_tx,
                &expected,
                super::super::Finish::Deferred,
                &call,
            );
            if let Err(e) = result {
                refusals.skip_or_panic(&e, &["io-uring", "direct-io"], len);
                return;
            }
            init_rx
                .recv()
                .expect("init announcement")
                .expect("init success");
            assert_eq!(
                call.metrics().writer.uring_submit_calls.load(Relaxed),
                u64::try_from(len.div_ceil(IO_BUF_BYTES)).expect("count fits u64"),
                "len={len}: one submission per full buffer plus final partial"
            );
            // One writer on a fresh invocation, so the counter is its pool:
            // the full one, the witness that the cell ran the backend.
            assert_eq!(
                call.metrics().writer.uring_registered_buffers.load(Relaxed),
                u64::from(NUM_BUFS),
                "len={len}: registered pool"
            );
            assert_eq!(
                std::fs::metadata(&path).expect("output metadata").len(),
                u64::try_from(len).expect("length fits u64"),
                "len={len}: alignment padding must be truncated"
            );
            assert_eq!(
                std::fs::read(&path).expect("read output"),
                bytes,
                "len={len}"
            );
        }
    }

    /// A real ring on scratch for the enter-failure cells, or `None` after
    /// announcing a skip on a platform refusal.
    #[cfg(pbfhogg_test_hooks)]
    fn hooked_ring(
        dir: &std::path::Path,
        call: &crate::host::Recorder,
    ) -> Option<(UringState, File)> {
        match open_ring(&dir.join("uring-enter-fault.bin"), call) {
            Ok(opened) => Some(opened),
            Err(e) => {
                Refusals::Skip.skip_or_panic(&e, &["io-uring", "direct-io"], 0);
                None
            }
        }
    }

    /// A submit that fails after its SQE was pushed leaves that request
    /// queued; the next enter submits it. It must be counted outstanding
    /// from the push, so the drain retires both requests exactly once and
    /// both buffers land at their offsets. Counting only after a successful
    /// submit retired two completions against a count of one.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_failed_submit_keeps_its_queued_write_outstanding() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring failed submit",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let dir = crate::path_guard::tests::scratch();
        let invocation = crate::host::Invocation::new();
        let call = invocation.call().expect("fresh invocation");
        let Some((mut state, file)) = hooked_ring(dir.path(), &call) else {
            return;
        };
        let first = vec![7_u8; IO_BUF_BYTES];
        let second = vec![9_u8; IO_BUF_BYTES];
        state.write(&first).expect("first buffer submits");
        call.faults().uring_enter_failures.store(1, Relaxed);
        let failed = state.write(&second).expect_err("injected submit failure");
        assert!(
            failed.report().contains("injected io_uring_enter failure"),
            "{}",
            failed.report()
        );
        assert_eq!(
            state.outstanding.count_ones(),
            2,
            "the queued write is outstanding before any drain"
        );
        state.drain().expect("drain submits the queued write");
        assert_eq!(state.outstanding, 0);
        file.set_len(state.logical_size).expect("truncate");
        drop(state);
        assert_eq!(call.faults().uring_pools_freed.load(Relaxed), 1);
        assert_eq!(call.faults().uring_pools_retained.load(Relaxed), 0);
        let mut expected = first;
        expected.extend_from_slice(&second);
        assert_eq!(
            std::fs::read(dir.path().join("uring-enter-fault.bin")).expect("read output"),
            expected
        );
    }

    /// A write pushed but never entered (every enter fails) stays
    /// outstanding through the capped teardown drain, so teardown cannot
    /// prove the kernel is done with the pool and must keep it allocated
    /// rather than free memory a request may still read.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn teardown_keeps_the_pool_while_a_write_is_outstanding() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring retained pool",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let dir = crate::path_guard::tests::scratch();
        let invocation = crate::host::Invocation::new();
        let call = invocation.call().expect("fresh invocation");
        let Some((mut state, _file)) = hooked_ring(dir.path(), &call) else {
            return;
        };
        // The write's own submit, then every round of the teardown drain:
        // a budget that reaches zero proves the drain ran to its cap.
        let budget = 1 + u64::from(NUM_BUFS) * 4;
        call.faults().uring_enter_failures.store(budget, Relaxed);
        let failed = state
            .write(&vec![5_u8; IO_BUF_BYTES])
            .expect_err("injected submit failure");
        assert!(
            failed.report().contains("injected io_uring_enter failure"),
            "{}",
            failed.report()
        );
        assert_eq!(state.outstanding.count_ones(), 1);
        // Teardown keeps a retained pool registered, and the kernel's
        // deferred unpin on close can outlast the memlock lease, refusing the
        // next test's registration. Nothing was ever entered (every enter
        // fails before the syscall), so the kernel holds no request and the
        // test can unpin synchronously now; teardown's decision rests on the
        // outstanding slot alone and is unchanged by it.
        state
            .ring
            .submitter()
            .unregister_buffers()
            .expect("unregister an idle ring");
        drop(state);
        assert_eq!(call.faults().uring_enter_failures.load(Relaxed), 0);
        assert_eq!(call.faults().uring_pools_retained.load(Relaxed), 1);
        assert_eq!(call.faults().uring_pools_freed.load(Relaxed), 0);
    }

    /// The registration refusal is attributed to the memlock limit only on
    /// ENOMEM or EPERM under a soft limit below the pool; every other
    /// combination stays an ordinary error, and the OS error survives in
    /// both. The limit is passed in, so no host's own limit is read.
    #[test]
    fn register_failure_classification() {
        let full = u64::from(NUM_BUFS) * IO_BUF_BYTES as u64;
        let cases = [
            (libc::ENOMEM, Some(full - 1), true),
            (libc::EPERM, Some(0), true),
            (libc::ENOMEM, Some(full), false),
            (libc::EPERM, Some(full + 1), false),
            (libc::ENOMEM, None, false),
            (libc::EINVAL, Some(0), false),
            (libc::EFAULT, Some(full - 1), false),
        ];
        for (errno, soft, refused) in cases {
            let e = classify_register_failure(io::Error::from_raw_os_error(errno), soft);
            let platform = matches!(
                e.kind(),
                crate::ErrorKind::PlatformUnsupported { feature, .. } if *feature == "io-uring"
            );
            assert_eq!(platform, refused, "errno {errno}, soft limit {soft:?}: {e}");
            let report = e.report();
            assert!(
                report.contains(&format!("(os error {errno})")),
                "errno {errno}, soft limit {soft:?}: the OS error is kept: {report}"
            );
        }
    }

    #[test]
    fn aligned_buffer_pool_basics() {
        // Above the floor, so the test shows the pool honours the alignment
        // it is handed rather than a fixed page size.
        const ALIGN: usize = crate::direct_io::DIO_ALIGN_FLOOR * 4;
        let mut pool = AlignedBufferPool::new(4, ALIGN * 2, ALIGN).unwrap();
        assert_eq!(pool.buf_ptr(0) as usize % ALIGN, 0);
        assert_eq!(pool.buf_ptr(1) as usize % ALIGN, 0);
        // Buffers are distinct.
        let diff = unsafe { pool.buf_ptr(1).offset_from(pool.buf_ptr(0)) };
        assert_eq!(diff, (ALIGN * 2).cast_signed());
        // Free-list.
        assert_eq!(pool.acquire(), Some(0));
        assert_eq!(pool.acquire(), Some(1));
        assert_eq!(pool.acquire(), Some(2));
        assert_eq!(pool.acquire(), Some(3));
        assert_eq!(pool.acquire(), None);
        pool.release(1);
        assert_eq!(pool.acquire(), Some(1));
    }

    #[test]
    fn pool_refuses_a_buffer_size_off_its_alignment() {
        let floor = crate::direct_io::DIO_ALIGN_FLOOR;
        crate::test_support::assert_err_kind!(
            AlignedBufferPool::new(2, floor * 3, floor * 2),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("not a multiple of the direct I/O alignment"),
        );
        crate::test_support::assert_err_kind!(
            AlignedBufferPool::new(2, floor * 3, floor * 3),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("not a multiple of the direct I/O alignment"),
        );
    }

    #[test]
    fn user_data_encoding() {
        // Write CQE: buf_idx=42, aligned_len=256KB
        let write_ud = (u64::try_from(IO_BUF_BYTES).unwrap() << 16) | 42u64;
        assert_eq!(ud_buf_idx(write_ud), 42);
        assert_eq!(
            ud_expected_len(write_ud),
            u32::try_from(IO_BUF_BYTES).unwrap()
        );

        // Edge case: buf_idx=63 (max with NUM_BUFS=64)
        let max_ud = (4096u64 << 16) | 63u64;
        assert_eq!(ud_buf_idx(max_ud), 63);
        assert_eq!(ud_expected_len(max_ud), 4096);
    }
}
