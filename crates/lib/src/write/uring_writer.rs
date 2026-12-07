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
//!
//! `CopyRange` items are read asynchronously on the same ring: see "Range
//! reads" below.

use super::IO_BUF_BYTES;

use std::collections::VecDeque;

use crate::error::{Error, Result};
use crate::read::input::InputFile;
use crate::tunables::NUM_BUFS;
use crate::write::pipeline::{Inbox, InitTx, OutputSink, SeqTotal, deliver_in_order};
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

use super::metrics::WriterMetrics;
use crate::direct_io::{alloc_aligned_zeroed, round_up};

/// Registered file descriptor index for the output file.
const OUT_FD_IDX: u32 = 0;

/// The read-ahead lead of the ring's range reads of a buffered input: the
/// buffered writer's, since one thread admits one range at a time.
const RANGE_READ_AHEAD: super::copy_range::CopyAhead =
    super::copy_range::CopyAhead::lead(crate::tunables::COPY_AHEAD_BYTES);
/// Set in the user_data of a range read; clear in a write's, whose upper
/// bits hold a length of at most `IO_BUF_BYTES << 16`.
const UD_READ: u64 = 1 << 63;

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
///
/// Where `buf_size` is a power of two (always, outside the pool's own unit
/// tests) the block is aligned to `buf_size` itself, so every buffer is
/// aligned to any direct I/O alignment up to `IO_BUF_BYTES`, the ceiling
/// `crate::direct_io` accepts for any file. That lets a buffer serve as the
/// aligned staging of a direct input's range read, whose alignment is not
/// known when the pool is allocated (`base_align`).
struct AlignedBufferPool {
    base: NonNull<u8>,
    layout: Layout,
    count: u16,
    buf_size: usize,
    /// The direct I/O alignment `crate::direct_io` discovered for the output
    /// file: a power of two dividing `buf_size`. Every `WriteFixed` address,
    /// offset and length is a multiple of it.
    align: usize,
    /// The alignment every buffer's start has: the block's alignment, a
    /// power of two dividing `buf_size`, at least `align`.
    base_align: usize,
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
        let base_align = if buf_size.is_power_of_two() {
            buf_size
        } else {
            align
        };
        let (base, layout) = alloc_aligned_zeroed(total, base_align)?;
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
            base_align,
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
    /// Index of the buffer currently being reserved into (`None` = need to
    /// acquire).
    current_buf: Option<u16>,
    /// Bytes reserved in the current buffer: copied already, or the target
    /// of a range read still in flight.
    current_len: usize,
    /// The output slab each unsubmitted output buffer is, by slot: its file
    /// offset, fixed when the buffer was opened, and its range reads still
    /// to land. `None` for a free slot, a staging slot or a submitted one.
    slabs: Vec<Option<Slab>>,
    /// File offset the next opened slab takes (advances by whole buffers;
    /// only the last slab is partial).
    next_offset: u64,
    /// Output bytes reserved so far, header included: the stream position
    /// of the next reservation. Equals `logical_size` once every range read
    /// has landed.
    reserved: u64,
    /// Bytes accepted into registered buffers, excluding alignment padding.
    /// Credited only once bytes are in their buffer (`credit`): on copy, on a
    /// range read's completion, or after a staged read's scatter, never at
    /// reservation. Completion errors still abort before `flush_final` can
    /// truncate.
    logical_size: u64,
    /// The range reads in flight, by request index (`reads.len()` is
    /// `URING_RANGE_READS`), and the free request indices.
    reads: Vec<Option<RangeRead>>,
    free_reads: Vec<usize>,
    /// Requests in `reads` that the kernel owns: counted at push, as the
    /// write slots are, and retired by their one terminal CQE.
    live_reads: usize,
    /// Pool slots currently lent to direct range reads as staging.
    staging: u16,
    /// Bytes the live range reads target (aligned spans for staged reads).
    read_bytes_in_flight: u64,
    /// The range read failure at the smallest stream position seen so far.
    /// Once set, no slab is submitted and every entry point reports it, after
    /// the reads already in flight have settled (`raise_read_failure`).
    read_failure: Option<(u64, Error)>,
    /// The stream is being abandoned (an error is propagating or teardown
    /// runs): no slab is submitted and no read resubmitted.
    halted: bool,
    /// A settlement gave up with range reads still live; see
    /// `settle_reads`.
    unsettled: bool,
    /// Teardown: completions only retire their requests (no repair, no
    /// scatter), since a range read's input or destination may be gone.
    tearing_down: bool,
    /// The ring runs `Read`; without it every range is read synchronously.
    async_reads: bool,
    /// Aligned scratch for the synchronous range reads (a direct input whose
    /// alignment exceeds the pool's, and repairs of short reads).
    scratch: super::copy_range::DirectScratch,
    /// Completions taken off the CQ before any is handled, reused.
    cqes: Vec<(u64, i32)>,
    /// The slots the kernel owns through a write, one bit per buffer index:
    /// set when the slot's `WriteFixed` SQE is pushed (published in the SQ, whether or not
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
            let (buf_idx, at, chunk) = self.reserve(data.len() - offset)?;

            // Copy chunk into its reservation.
            // Safety: buf_idx is a slab this writer opened and has not
            // submitted; `at + chunk <= buf_size` (`reserve`), and no range
            // read targets these bytes (reservations are disjoint).
            let t_pack = crate::counters::Stopwatch::start();
            unsafe {
                let dst = self.pool.buf_ptr(buf_idx).add(at);
                std::ptr::copy_nonoverlapping(data.as_ptr().add(offset), dst, chunk);
            }
            t_pack.record_ns(&self.metrics().uring_pack_ns);
            self.credit(chunk);
            offset += chunk;
            self.seal_if_full()?;
        }
        Ok(())
    }

    /// Open a slab: a free buffer with the next file offset.
    fn open_slab(&mut self) -> Result<u16> {
        let idx = self.acquire_buffer()?;
        let slot = self
            .slabs
            .get_mut(usize::from(idx))
            .ok_or_else(|| Error::internal("io_uring slab index outside the pool"))?;
        if slot.is_some() {
            return Err(Error::internal("io_uring opened a slab twice"));
        }
        *slot = Some(Slab {
            offset: self.next_offset,
            pending: 0,
        });
        self.next_offset += self.pool.buf_size as u64;
        Ok(idx)
    }

    /// Reserve up to `want` (nonzero) output bytes in the current slab,
    /// opening one if needed: its slot, the offset in it, and the length
    /// reserved (at least one byte). Credits nothing.
    fn reserve(&mut self, want: usize) -> Result<(u16, usize, usize)> {
        let idx = match self.current_buf {
            Some(idx) => idx,
            None => {
                let idx = self.open_slab()?;
                self.current_buf = Some(idx);
                self.current_len = 0;
                idx
            }
        };
        let at = self.current_len;
        let len = (self.pool.buf_size - at).min(want);
        if len == 0 {
            return Err(Error::internal("io_uring reserved in a full slab"));
        }
        self.current_len += len;
        self.reserved += len as u64;
        Ok((idx, at, len))
    }

    /// Account for payload bytes now initialized in their reservation.
    #[allow(clippy::cast_possible_truncation)] // bytes as u64: usize fits u64
    fn credit(&mut self, bytes: usize) {
        self.logical_size += bytes as u64;
    }

    /// Retire the current slab once its reservations reach the buffer's
    /// end: submit it now if nothing is still to land in it, else leave it
    /// sealed for the last range read's completion to submit.
    fn seal_if_full(&mut self) -> Result<()> {
        if self.current_len < self.pool.buf_size {
            return Ok(());
        }
        let Some(idx) = self.current_buf.take() else {
            return Ok(());
        };
        self.current_len = 0;
        if self.slab_pending(idx)? == 0 {
            self.submit_slab(idx, self.pool.buf_size)?;
        }
        Ok(())
    }

    /// Range reads still to land in slab `idx`.
    fn slab_pending(&self, idx: u16) -> Result<u32> {
        self.slabs
            .get(usize::from(idx))
            .and_then(|s| s.as_ref())
            .map(|s| s.pending)
            .ok_or_else(|| Error::internal("io_uring slab is not open"))
    }

    /// One range read into slab `idx` landed (`bytes` of it initialized):
    /// credit it and, when it was the last one into a sealed slab, submit
    /// the slab.
    fn landed(&mut self, idx: u16, bytes: usize) -> Result<()> {
        let slab = self
            .slabs
            .get_mut(usize::from(idx))
            .and_then(|s| s.as_mut())
            .ok_or_else(|| Error::internal("io_uring range read landed in a closed slab"))?;
        slab.pending = slab
            .pending
            .checked_sub(1)
            .ok_or_else(|| Error::internal("io_uring slab had no read pending"))?;
        let done = slab.pending == 0;
        self.credit(bytes);
        if done && self.current_buf != Some(idx) {
            self.submit_slab(idx, self.pool.buf_size)?;
        }
        Ok(())
    }

    /// Submit the current, partial slab: the end of the stream, after every
    /// range read has landed.
    fn submit_current(&mut self) -> Result<()> {
        let buf_idx = match self.current_buf.take() {
            Some(idx) => idx,
            None => return Ok(()),
        };
        let len = self.current_len;
        self.current_len = 0;
        if self.slab_pending(buf_idx)? != 0 {
            return Err(Error::internal(
                "io_uring final slab submitted with a range read pending",
            ));
        }
        self.submit_slab(buf_idx, len)
    }

    /// Submit slab `idx` with `len` bytes at the offset it was opened
    /// with, unless the stream is being abandoned (a halted stream's
    /// slabs are never written).
    fn submit_slab(&mut self, idx: u16, len: usize) -> Result<()> {
        if self.halted || self.poisoned || self.read_failure.is_some() {
            return Ok(());
        }
        let slab = self
            .slabs
            .get_mut(usize::from(idx))
            .and_then(Option::take)
            .ok_or_else(|| Error::internal("io_uring submitted a slab that is not open"))?;
        self.submit_buffer(idx, len, slab.offset)
    }

    /// Submit a registered buffer as a `WriteFixed` SQE at file offset
    /// `offset`.
    ///
    /// Handles O_DIRECT alignment padding. Pushing the SQE is the ownership
    /// transfer: the slot becomes outstanding there, before the fallible
    /// submit, so a submit error leaves a request the drain still waits
    /// for. Slabs may submit out of order (a slab waits for its range reads,
    /// a later one may not), which is safe because each carries the offset
    /// fixed when it was opened. Releases the buffer immediately if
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
    fn submit_buffer(&mut self, buf_idx: u16, data_len: usize, offset: u64) -> Result<()> {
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
            .offset(offset)
            .build()
            // Pack buf_idx (low 16 bits) and expected length (upper 48 bits) into user_data
            // so reap_cqes can detect short writes.
            .user_data((aligned_len as u64) << 16 | buf_idx as u64);

        // Safety: the SQE references a registered buffer (buf_idx) and a
        // registered fd (OUT_FD_IDX). The buffer will not be touched until the
        // CQE is reaped (enforced by the free-list protocol).
        self.push_sqe(&sqe)?;
        self.outstanding |= 1 << buf_idx;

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
            // Every buffer is held: wait until a request completes. A held
            // buffer is a write in flight, a staging slot or a sealed slab
            // waiting on a range read, or the current slab. Every sealed
            // slab's pending read is published, except during one staged
            // read's admission, which holds its staging slot and its first,
            // sealed slab while it opens the second. So with no request live
            // at most three buffers are held, never the whole pool.
            if self.outstanding == 0 && self.live_reads == 0 {
                return Err(Error::internal("no free buffers and nothing in-flight"));
            }
            self.reap_cqes(true)?;
            if let Some(e) = self.take_read_failure() {
                return Err(e);
            }
        }
    }

    /// Push a single SQE to the submission queue. The ring is built with
    /// `2 * NUM_BUFS` entries, each slot has at most one write outstanding
    /// and at most `URING_RANGE_READS` (under `NUM_BUFS`) reads are live, so
    /// a full SQ is a broken invariant, not a condition to wait out (the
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
    ///
    /// Range read completions are handled here too (`read_completed`); a
    /// failed range read is recorded in `read_failure`, not returned, since
    /// which failure the stream reports depends on reads still in flight.
    ///
    /// Without `wait`, SQEs still queued (an interrupted or partial submit
    /// leaves them there, and this ring has no SQPOLL) are submitted first,
    /// so the idle poll cannot strand a read that would never complete.
    /// Once any error is seen the stream is halted before the rest of the
    /// batch is handled: no completion after it submits a slab or
    /// resubmits a read.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // ud as u16, result as u32: io_uring CQE fields
    fn reap_cqes(&mut self, wait: bool) -> Result<()> {
        let mut first: Option<Error> = None;
        if wait && (self.outstanding != 0 || self.live_reads != 0) && !self.poisoned {
            let t_wait = crate::counters::Stopwatch::start();
            if let Err(e) = self.enter(1) {
                first = Some(e.context("io_uring submit_and_wait failed"));
            }
            let elapsed = t_wait.elapsed_ns();
            let metrics = self.metrics();
            metrics.uring_submit_and_wait_calls.fetch_add(1, Relaxed);
            metrics.uring_submit_and_wait_ns.fetch_add(elapsed, Relaxed);
        } else if !wait
            && !self.poisoned
            && !self.tearing_down
            && !self.ring.submission().is_empty()
            && let Err(e) = self.enter(0)
        {
            first = Some(e.context("io_uring submit failed"));
        }
        let count = self.pool.count;
        // Taken off the CQ first: handling a read completion can submit a
        // slab, which needs the ring.
        let mut cqes = std::mem::take(&mut self.cqes);
        cqes.clear();
        {
            let mut completion = self.ring.completion();
            completion.sync();
            cqes.extend((&mut completion).map(|cqe| (cqe.user_data(), cqe.result())));
        }
        for &(ud, result) in &cqes {
            if first.is_some() {
                self.halted = true;
            }
            if ud & UD_READ != 0 {
                let was_poisoned = self.poisoned;
                if let Err(e) = self.read_completed(ud & !UD_READ, result) {
                    // A completion that poisons the ledger outranks earlier
                    // errors in the batch, as below.
                    if self.poisoned && !was_poisoned {
                        first = Some(e);
                    } else {
                        first.get_or_insert(e);
                    }
                }
                continue;
            }
            let buf_idx = ud_buf_idx(ud);
            let expected_len = ud_expected_len(ud);

            if buf_idx >= count || self.outstanding & (1 << buf_idx) == 0 {
                // A completion this writer cannot attribute to a live
                // request: the outstanding set stops being a proof. Reported
                // ahead of any write failure in the batch, since it is the
                // reason no later wait can settle anything.
                if !self.poisoned {
                    first = Some(Error::internal(format!(
                        "io_uring completion for buffer {buf_idx}, which was not outstanding"
                    )));
                }
                self.poisoned = true;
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
        self.cqes = cqes;
        if first.is_some() {
            self.halted = true;
        }
        first.map_or(Ok(()), Err)
    }

    /// The writer counters of this ring's invocation.
    fn metrics(&self) -> &WriterMetrics {
        &self.invocation.metrics().writer
    }

    /// Drain all in-flight SQEs.
    fn drain(&mut self) -> Result<()> {
        while self.outstanding != 0 || self.live_reads != 0 {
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
    ///
    /// Range reads are retired the same way, their completions only
    /// releasing what they held: nothing is repaired, scattered or
    /// submitted on the way out.
    fn drain_best_effort(&mut self) {
        self.halted = true;
        self.tearing_down = true;
        let mut rounds = 0_u32;
        while (self.outstanding != 0 || self.live_reads != 0)
            && !self.poisoned
            && rounds < u32::from(NUM_BUFS) * 4
        {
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
        let ring_err = self.settle_reads()?;
        if let Some(e) = self.take_read_failure() {
            return Err(e);
        }
        if let Some(e) = ring_err {
            return Err(e);
        }
        if self.logical_size != self.reserved {
            return Err(Error::internal(format!(
                "io_uring output credited {} of {} reserved bytes after every range read landed",
                self.logical_size, self.reserved
            )));
        }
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
/// proof that nothing can read it. A range read still in flight writes into
/// a pool buffer (a slab, or a staging slot for a direct input), which would
/// corrupt whatever the allocator reissued there, so it blocks the proof
/// exactly as a write does.
///
/// The proof is all three of: the drain retired every outstanding slot and
/// every live range read, no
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
        let quiet = self.outstanding == 0 && self.live_reads == 0 && !self.poisoned;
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
// Range reads
// ---------------------------------------------------------------------------
//
// A `CopyRange` is split into reads of at most `IO_BUF_BYTES` that run
// asynchronously on the writer's own ring, up to `URING_RANGE_READS` at once,
// so a run of short ranges keeps several reads in flight where a synchronous
// read on this thread held one. (Cold `--direct-io --io-uring` Germany daily
// apply-changes, bygg 2026-11-30: 3.16 GB of ranges averaging about 430 KB
// read at about 0.9 GB/s one at a time, 3.47 s of a 4.38 s wall; see
// `reference/performance/apply-changes.md`.)
//
// Each read reserves its output bytes in order, in the slab being filled,
// before it is published, and the writer moves on: later items reserve and
// copy behind it while it is in flight. A slab is written only once its
// reservations reach its end and every read into it has landed; slabs carry
// the file offset they were opened with, so one that completes ahead of an
// earlier slab can be written first. Mid-stream writes stay whole buffers:
// an earlier design (linked `ReadFixed` -> `WriteFixed` chains, removed in
// `fa8251d4`) wrote each range padded to the alignment and left zero-filled
// gaps inside the file that `set_len` could not remove. `logical_size` is
// credited only when bytes land, never at reservation (bz #12).
//
// A buffered input is read straight into the reservation. A direct input
// cannot be read into an arbitrary buffer position: it is read in the aligned
// chunks `copy_range::read_range` uses into a pool slot lent as staging, at
// most `URING_RANGE_STAGING_SLOTS` at once, and copied into its reservation
// (one slab or two) on completion. Staging comes from the registered pool so
// that teardown's proof covers every buffer a read can write. An input whose
// alignment exceeds the pool's buffer alignment is read synchronously
// through `read_range` (the `ReadSink` below).
//
// Every resource a read needs - request entry, staging slot, every
// destination - is taken before its SQE is published, so a writer that waits
// always holds a published request that can release what it waits for.
//
// A read that delivered its whole payload lands. A short one (zero included:
// the input ended) is redone synchronously through `read_range` over its
// reservation, which keeps that function's short-read, EOF-location and
// aligned-replay rules exactly. `EINTR` or `EAGAIN` is resubmitted up to
// `URING_RANGE_READ_RESUBMITS` times, then redone the same way. Any other
// error fails the read, located at its payload's first byte. A failed read is
// held, not returned: the stream reports the failure at the smallest stream
// position once every read in flight has settled, ahead of any error from a
// later item (every admitted read precedes every item not yet handed off).
// From the first failure no slab is written.

/// An output slab not yet submitted: the file offset it was opened with and
/// the range reads still to land in it.
struct Slab {
    offset: u64,
    pending: u32,
}

/// One output interval a range read fills: slot, offset in it, length.
#[derive(Clone, Copy)]
struct Dest {
    slot: u16,
    at: usize,
    len: usize,
}

/// Where a range read's bytes go.
enum ReadTarget {
    /// A buffered input: read straight into its one reservation.
    Slab(Dest),
    /// A direct input: an aligned read of `span` bytes at `aligned` into
    /// pool slot `staging`, whose bytes `lead..lead + len` are then copied
    /// to `dests` (the second only when the payload crosses a slab's end).
    Staged {
        staging: u16,
        aligned: u64,
        lead: usize,
        span: usize,
        dests: [Option<Dest>; 2],
    },
}

impl ReadTarget {
    /// The destinations, in output order.
    fn dests(&self) -> impl Iterator<Item = Dest> + '_ {
        let (first, second) = match self {
            Self::Slab(d) => (Some(*d), None),
            Self::Staged { dests, .. } => (dests[0], dests[1]),
        };
        first.into_iter().chain(second)
    }

    /// Bytes the kernel writes for it.
    fn read_len(&self) -> usize {
        match self {
            Self::Slab(d) => d.len,
            Self::Staged { span, .. } => *span,
        }
    }
}

/// A range read the ring owns (or is about to).
struct RangeRead {
    /// Held open until the read completes.
    input: InputFile,
    /// Output stream position of the payload's first byte: orders failures.
    pos: u64,
    /// Input offset and length of the payload.
    src: u64,
    len: usize,
    resubmits: u8,
    target: ReadTarget,
}

/// The reservations of one range read, filled synchronously by
/// `copy_range::read_range` when an asynchronous read came back short.
struct Repair {
    regions: Vec<(*mut u8, usize)>,
    next: usize,
    used: usize,
}

impl Repair {
    /// Pass over the first `n` bytes, already delivered.
    fn skip(&mut self, mut n: usize) -> Result<()> {
        while n > 0 {
            let len = self
                .regions
                .get(self.next)
                .map(|r| r.1)
                .ok_or_else(|| Error::internal("range read delivered past its reservations"))?;
            let step = (len - self.used).min(n);
            self.used += step;
            n -= step;
            if self.used == len {
                self.next += 1;
                self.used = 0;
            }
        }
        Ok(())
    }
}

impl super::copy_range::ReadSink for Repair {
    fn space(&mut self, want: usize) -> Result<&mut [u8]> {
        let &(ptr, len) = self
            .regions
            .get(self.next)
            .ok_or_else(|| Error::internal("range read repair ran past its reservations"))?;
        let n = (len - self.used).min(want);
        // Safety: each region is one reservation of this read in a pool
        // buffer that no request is writing (the read it belonged to has
        // completed) and no write is reading (its slab waits for this read).
        // The pool is allocated zeroed and never freed while the writer
        // runs, so the bytes are initialised and live.
        Ok(unsafe { std::slice::from_raw_parts_mut(ptr.add(self.used), n) })
    }

    fn filled(&mut self, n: usize) -> Result<()> {
        let len = self.regions.get(self.next).map_or(0, |r| r.1);
        if n > len - self.used {
            return Err(Error::internal(
                "range read repair filled past a reservation",
            ));
        }
        self.used += n;
        if self.used == len {
            self.next += 1;
            self.used = 0;
        }
        Ok(())
    }
}

impl UringState {
    /// Queue `len` bytes of `input` at `offset` as the next output: reserve
    /// them and publish their reads, waiting only for a free request,
    /// staging slot or buffer. The reads land later (see "Range reads").
    fn queue_range(
        &mut self,
        input: &InputFile,
        offset: u64,
        len: u64,
        cancel: &crate::host::Recorder,
    ) -> Result<()> {
        if let Some(e) = self.take_read_failure() {
            return Err(e);
        }
        let end = offset.checked_add(len).ok_or_else(|| {
            super::copy_range::read_error(
                io::Error::new(io::ErrorKind::InvalidInput, "copy range overflows"),
                input,
                offset,
            )
        })?;
        let align = input.direct_align();
        // A buffered input is read ahead of the ring's demand, as every
        // buffered range read is (`copy_range::CopyAhead`); this writer runs
        // one range's admission at a time on one thread, so it takes the full
        // lead. A direct input takes none (`for_reads` refuses it).
        let mut state = super::copy_range::ReadAhead::for_reads(
            input,
            offset,
            len,
            super::copy_range::Ahead::of(RANGE_READ_AHEAD),
        );
        let mut advise = |part| {
            crate::fadvise::will_need_extent(input.file(), part, cancel.handle());
        };
        if !self.async_reads || align.is_some_and(|a| a > self.pool.base_align) {
            let mut scratch = std::mem::take(&mut self.scratch);
            let advising = state.map(|state| super::copy_range::Advising {
                state,
                advise: &mut advise,
            });
            let result = super::copy_range::read_range(
                input,
                offset,
                len,
                cancel,
                self,
                &mut scratch,
                advising,
            );
            self.scratch = scratch;
            return result;
        }
        // A long range is advised from a thread of its own, paced by the
        // admitted position (`read::stream_ahead::StreamAhead::over`): the
        // advice calls of a long range take seconds (planet sort: about 7 s
        // of 63 s), which on this thread would stall the ring they feed. A
        // refused thread leaves the range advised inline instead.
        if state.is_some()
            && let Some(ahead) = crate::read::stream_ahead::StreamAhead::over(
                std::sync::Arc::clone(input.file()),
                offset,
                len,
            )
        {
            let shutdown = std::sync::atomic::AtomicBool::new(false);
            let advised = crate::threads::scope(cancel.handle(), |scope| {
                let _adviser = ahead.start(scope, &shutdown, cancel)?;
                // The guard stops the adviser when admission returns, on an
                // error too, before the scope joins it.
                Some(self.admit(input, offset, end, None, cancel, &mut |queued| {
                    ahead.advance(queued);
                    Ok(())
                }))
            });
            if let Some(result) = advised {
                return result;
            }
        }
        // A short range (at most one chunk) advises inline: at most one
        // chunk of advice, the whole range, after its first read.
        self.admit(
            input,
            offset,
            end,
            align,
            cancel,
            &mut |queued| match &mut state {
                Some(state) if queued < end => state.refill(queued, end, cancel, &mut advise),
                _ => Ok(()),
            },
        )
    }

    /// The admission loop of [`Self::queue_range`]: reserve and publish the
    /// reads of `offset..end`, telling `progress` where each buffered read
    /// ends, then submit.
    fn admit(
        &mut self,
        input: &InputFile,
        mut offset: u64,
        end: u64,
        align: Option<usize>,
        cancel: &crate::host::Recorder,
        progress: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let buf_size = self.pool.buf_size as u64;
        while offset < end {
            cancel.check()?;
            offset = match align {
                None => {
                    let want = (end - offset).min(buf_size);
                    let queued = offset + self.queue_buffered(input, offset, want)? as u64;
                    progress(queued)?;
                    queued
                }
                Some(a) => {
                    // As `copy_range::read_range` chunks a direct input: each
                    // chunk ends `IO_BUF_BYTES` past the aligned offset it
                    // starts at, so its aligned span fits one staging slot.
                    let aligned = offset & !(a as u64 - 1);
                    let chunk_end = aligned.saturating_add(buf_size).min(end);
                    self.queue_staged(input, a, offset, chunk_end)?;
                    chunk_end
                }
            };
            if let Some(e) = self.take_read_failure() {
                return Err(e);
            }
        }
        self.enter(0)
            .map_err(|e| e.context("io_uring range read submit failed"))
    }

    /// Reserve and publish one buffered read of up to `want` bytes (at most
    /// the current slab's rest); the bytes queued.
    #[allow(clippy::cast_possible_truncation)] // want <= IO_BUF_BYTES
    fn queue_buffered(&mut self, input: &InputFile, src: u64, want: u64) -> Result<usize> {
        let req = self.acquire_request()?;
        let pos = self.reserved;
        let (slot, at, len) = self.reserve(want as usize)?;
        self.add_pending(slot)?;
        self.publish(
            req,
            RangeRead {
                input: input.clone(),
                pos,
                src,
                len,
                resubmits: 0,
                target: ReadTarget::Slab(Dest { slot, at, len }),
            },
        )?;
        self.seal_if_full()?;
        Ok(len)
    }

    /// Reserve and publish one aligned read of `offset..chunk_end` from a
    /// direct input of alignment `align` (at most the pool's) into staging.
    #[allow(clippy::cast_possible_truncation)] // chunk lengths <= IO_BUF_BYTES
    fn queue_staged(
        &mut self,
        input: &InputFile,
        align: usize,
        offset: u64,
        chunk_end: u64,
    ) -> Result<()> {
        let len = (chunk_end - offset) as usize;
        let aligned = offset & !(align as u64 - 1);
        let lead = (offset - aligned) as usize;
        let span = round_up(lead + len, align);
        if span > self.pool.buf_size || len == 0 {
            return Err(Error::internal(
                "io_uring direct range chunk does not fit one staging buffer",
            ));
        }
        let req = self.acquire_request()?;
        let staging = self.acquire_staging()?;
        let pos = self.reserved;
        let (slot, at, first) = self.reserve(len)?;
        self.add_pending(slot)?;
        let mut dests = [
            Some(Dest {
                slot,
                at,
                len: first,
            }),
            None,
        ];
        if first < len {
            self.seal_if_full()?;
            let (slot, at, second) = self.reserve(len - first)?;
            if first + second != len {
                return Err(Error::internal(
                    "io_uring direct range chunk spans more than two slabs",
                ));
            }
            self.add_pending(slot)?;
            dests[1] = Some(Dest {
                slot,
                at,
                len: second,
            });
        }
        self.publish(
            req,
            RangeRead {
                input: input.clone(),
                pos,
                src: offset,
                len,
                resubmits: 0,
                target: ReadTarget::Staged {
                    staging,
                    aligned,
                    lead,
                    span,
                    dests,
                },
            },
        )?;
        self.seal_if_full()
    }

    /// One more range read to land in open slab `slot`.
    fn add_pending(&mut self, slot: u16) -> Result<()> {
        let slab = self
            .slabs
            .get_mut(usize::from(slot))
            .and_then(|s| s.as_mut())
            .ok_or_else(|| Error::internal("io_uring range read reserved in a closed slab"))?;
        slab.pending += 1;
        Ok(())
    }

    /// A free request index, waiting for a live read to retire if none is.
    fn acquire_request(&mut self) -> Result<usize> {
        loop {
            if let Some(idx) = self.free_reads.pop() {
                return Ok(idx);
            }
            self.wait_for_read()?;
        }
    }

    /// A pool slot lent as staging, at most `URING_RANGE_STAGING_SLOTS` at
    /// once: past that, wait for a staged read to retire.
    fn acquire_staging(&mut self) -> Result<u16> {
        while self.staging >= crate::tunables::URING_RANGE_STAGING_SLOTS {
            self.wait_for_read()?;
        }
        let idx = self.acquire_buffer()?;
        self.staging += 1;
        Ok(idx)
    }

    /// Return a staging slot to the pool.
    fn release_staging(&mut self, idx: u16) {
        self.staging = self.staging.saturating_sub(1);
        self.pool.release(idx);
    }

    /// Wait for at least one completion while a range read is live, timed as
    /// admission waiting; a read failure it reveals is returned.
    fn wait_for_read(&mut self) -> Result<()> {
        if self.live_reads == 0 {
            return Err(Error::internal(
                "io_uring range reads exhausted with none in flight",
            ));
        }
        let t_wait = crate::counters::Stopwatch::start();
        let reaped = self.reap_cqes(true);
        t_wait.record_ns(&self.metrics().uring_range_admit_wait_ns);
        reaped?;
        match self.take_read_failure() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// The SQE for request `idx`.
    #[allow(clippy::cast_possible_truncation)] // read lengths <= IO_BUF_BYTES
    fn read_sqe(&self, idx: usize, read: &RangeRead) -> io_uring::squeue::Entry {
        let fd = io_uring::types::Fd(read.input.file().as_raw_fd());
        let (ptr, len, at) = match &read.target {
            // Bounds: `reserve` keeps `at + len <= buf_size`.
            ReadTarget::Slab(d) => (
                self.pool.buf_ptr(d.slot).wrapping_add(d.at),
                d.len,
                read.src,
            ),
            ReadTarget::Staged {
                staging,
                aligned,
                span,
                ..
            } => (self.pool.buf_ptr(*staging), *span, *aligned),
        };
        opcode::Read::new(fd, ptr, len as u32)
            .offset(at)
            .build()
            .user_data(UD_READ | idx as u64)
    }

    /// Hand request `idx` to the ring: record it, push its SQE (submitted by
    /// the next enter) and count it live from the push, as a write is.
    fn publish(&mut self, idx: usize, read: RangeRead) -> Result<()> {
        let sqe = self.read_sqe(idx, &read);
        let bytes = read.target.read_len() as u64;
        let slot = self
            .reads
            .get_mut(idx)
            .ok_or_else(|| Error::internal("io_uring range read index outside its table"))?;
        if slot.is_some() {
            return Err(Error::internal("io_uring range read index already live"));
        }
        *slot = Some(read);
        // Safety: the read's buffer is a pool buffer (the slab reservation or
        // the staging slot), which outlives every live request (see `Drop`),
        // and nothing else writes or submits those bytes until the read
        // retires; its input file is held open by the recorded request.
        unsafe { self.ring.submission().push(&sqe) }
            .map_err(|_| Error::internal("io_uring SQ full with every read and write counted"))?;
        self.live_reads += 1;
        self.read_bytes_in_flight += bytes;
        let metrics = self.metrics();
        metrics.uring_range_reads.fetch_add(1, Relaxed);
        crate::counters::record_max(
            &metrics.uring_range_read_bytes_high_water,
            self.read_bytes_in_flight,
        );
        Ok(())
    }

    /// The terminal CQE of range read `idx` with `result`.
    #[allow(clippy::cast_possible_truncation)] // idx < URING_RANGE_READS
    fn read_completed(&mut self, idx: u64, result: i32) -> Result<()> {
        let read = usize::try_from(idx)
            .ok()
            .and_then(|i| self.reads.get_mut(i))
            .and_then(Option::take);
        let Some(read) = read else {
            self.poisoned = true;
            return Err(Error::internal(format!(
                "io_uring completion for range read {idx}, which was not live"
            )));
        };
        self.live_reads -= 1;
        self.read_bytes_in_flight -= read.target.read_len() as u64;
        self.free_reads.push(idx as usize);
        if self.tearing_down {
            if let ReadTarget::Staged { staging, .. } = read.target {
                self.release_staging(staging);
            }
            return Ok(());
        }
        // A read behind a failure already held cannot change what the
        // stream reports; it only gives back what it holds.
        if self
            .read_failure
            .as_ref()
            .is_some_and(|(pos, _)| read.pos > *pos)
        {
            if let ReadTarget::Staged { staging, .. } = read.target {
                self.release_staging(staging);
            }
            return Ok(());
        }
        let delivered = usize::try_from(result).ok();
        let covered = match &read.target {
            ReadTarget::Slab(d) => delivered == Some(d.len),
            ReadTarget::Staged { lead, .. } => delivered.is_some_and(|n| n >= lead + read.len),
        };
        if covered {
            return self.land(&read);
        }
        let errno = -result;
        let transient = result < 0 && (errno == libc::EINTR || errno == libc::EAGAIN);
        if transient && !self.halted && read.resubmits < crate::tunables::URING_RANGE_READ_RESUBMITS
        {
            let read = RangeRead {
                resubmits: read.resubmits + 1,
                ..read
            };
            let idx = self
                .free_reads
                .pop()
                .ok_or_else(|| Error::internal("io_uring range read index vanished"))?;
            self.publish(idx, read)?;
            return self
                .enter(0)
                .map_err(|e| e.context("io_uring range read resubmit failed"));
        }
        if (result < 0 && !transient) || result == 0 {
            if let ReadTarget::Staged { staging, .. } = read.target {
                self.release_staging(staging);
            }
            // Zero is end of file at the read's first byte, reported with
            // the message `copy_range::read_range` gives that input kind.
            let io_err = match (result, &read.target) {
                (0, ReadTarget::Slab(_)) => io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "input ended inside the requested copy range",
                ),
                (0, ReadTarget::Staged { .. }) => io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "direct read ended short of the requested bytes",
                ),
                _ => io::Error::from_raw_os_error(errno),
            };
            let err = super::copy_range::read_error(io_err, &read.input, read.src);
            self.record_read_failure(read.pos, err);
            return Ok(());
        }
        // A buffered read resumes at its first missing byte, as
        // `read_range`'s loop would have; a staged one (or one interrupted
        // past its resubmits, which delivered nothing) is read again whole,
        // as `read_range` reads one aligned chunk, so its failures are
        // located at the chunk's first byte as before.
        let delivered = match (&read.target, delivered) {
            (ReadTarget::Slab(_), Some(n)) => n,
            _ => 0,
        };
        self.repair(&read, delivered)
    }

    /// Copy a staged read's payload into its reservations (a buffered read
    /// is already there) and credit them.
    fn land(&mut self, read: &RangeRead) -> Result<()> {
        if let ReadTarget::Staged { staging, lead, .. } = read.target {
            let mut from = lead;
            for d in read.target.dests() {
                // Safety: the staging slot holds the completed read, at
                // least `lead + read.len` bytes (checked by the caller); the
                // destination is this read's reservation, written by no one
                // else, inside its slab (`reserve`). Distinct slots, so the
                // ranges cannot overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.pool.buf_ptr(staging).add(from),
                        self.pool.buf_ptr(d.slot).add(d.at),
                        d.len,
                    );
                }
                from += d.len;
            }
            self.release_staging(staging);
        }
        read.target
            .dests()
            .try_for_each(|d| self.landed(d.slot, d.len))
    }

    /// Finish a read that came back short (or interrupted past its
    /// resubmits) synchronously over its reservations from payload byte
    /// `delivered` on, with `read_range`'s rules. A read failure is held like
    /// an asynchronous one; an error landing the bytes (a slab write's
    /// submit) is returned.
    fn repair(&mut self, read: &RangeRead, delivered: usize) -> Result<()> {
        if let ReadTarget::Staged { staging, .. } = read.target {
            self.release_staging(staging);
        }
        self.metrics()
            .uring_range_read_repairs
            .fetch_add(1, Relaxed);
        let mut sink = Repair {
            regions: read
                .target
                .dests()
                .map(|d| (self.pool.buf_ptr(d.slot).wrapping_add(d.at), d.len))
                .collect(),
            next: 0,
            used: 0,
        };
        sink.skip(delivered)?;
        let read_result = super::copy_range::read_range(
            &read.input,
            read.src + delivered as u64,
            (read.len - delivered) as u64,
            &self.invocation,
            &mut sink,
            &mut self.scratch,
            // Demand only: its bytes were asked for when the read was queued.
            None,
        );
        match read_result {
            Ok(()) => read
                .target
                .dests()
                .try_for_each(|d| self.landed(d.slot, d.len)),
            Err(e) => {
                self.record_read_failure(read.pos, e);
                Ok(())
            }
        }
    }

    /// Hold `err` if it is the earliest range read failure in the stream.
    fn record_read_failure(&mut self, pos: u64, err: Error) {
        if self
            .read_failure
            .as_ref()
            .is_none_or(|(held, _)| pos < *held)
        {
            self.read_failure = Some((pos, err));
        }
    }

    /// Retire every live range read, so the held read failure (if any) is
    /// the earliest in the stream. Attributable errors on the way (a failed
    /// write's CQE) do not stop it; it gives up only when the ring itself
    /// fails repeatedly or its accounting is lost. The outcome: `Ok(None)`
    /// when every read retired and nothing else failed, `Ok(Some(e))` when
    /// every read retired but another completion or enter failed with `e`,
    /// and `Err(e)` when reads are still live, so no ordered answer exists
    /// and the ring failure `e` is what the stream reports.
    ///
    /// The first failure is kept for the settled case. The unsettled case
    /// reports the last one instead: the failure that kept recurring until
    /// the cap (a failing enter), not an earlier attributable write error.
    /// Once settlement has failed it is final (`unsettled`): a later call
    /// returns at once, so no second pass can let a later read's failure
    /// stand in for the earlier one this pass could not resolve.
    fn settle_reads(&mut self) -> Result<Option<Error>> {
        if self.unsettled {
            return Err(Error::internal(
                "io_uring range reads were already left unresolved",
            ));
        }
        let mut first: Option<Error> = None;
        let mut last: Option<Error> = None;
        let mut failed_rounds = 0_u32;
        while self.live_reads != 0 && !self.poisoned && failed_rounds < u32::from(NUM_BUFS) * 4 {
            if let Err(e) = self.reap_cqes(true) {
                failed_rounds += 1;
                if first.is_none() {
                    first = Some(e);
                } else {
                    last = Some(e);
                }
            }
        }
        if self.live_reads == 0 {
            return Ok(first);
        }
        self.unsettled = true;
        Err(last.or(first).unwrap_or_else(|| {
            Error::internal("io_uring range reads left unresolved; completion accounting lost")
        }))
    }

    /// The range read failure the stream reports, if one is held: halts the
    /// stream, lets every read in flight settle (an earlier one may still
    /// fail) and takes the earliest. If the reads cannot settle, the ring
    /// failure that stopped them is reported instead.
    fn take_read_failure(&mut self) -> Option<Error> {
        self.read_failure.as_ref()?;
        self.halted = true;
        if let Err(ring) = self.settle_reads() {
            self.read_failure = None;
            return Some(ring);
        }
        self.read_failure.take().map(|(_, e)| e)
    }
}

/// The synchronous range read, for a direct input whose alignment exceeds
/// the pool's buffer alignment: `read_range` reads straight into the
/// current slab (a buffered input) or through its aligned scratch into it.
/// `space` hands out the current slab's free tail without reserving it, and
/// `filled` reserves and credits exactly what was read, so the slab never
/// holds a reservation no read fills.
impl super::copy_range::ReadSink for UringState {
    fn space(&mut self, want: usize) -> Result<&mut [u8]> {
        let buf_idx = match self.current_buf {
            Some(idx) => idx,
            None => {
                let idx = self.open_slab()?;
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
        // Safety: `buf_idx` is an open slab, not submitted (`current_buf` is
        // taken when it is sealed). The slice covers `current_len..current_len
        // + len` of that one buffer, inside its allocation since `len <=
        // buf_size - current_len`, past every reservation, so no range read
        // in flight targets it. The pool is allocated zeroed, so the bytes
        // are initialised. The borrow of `self` ends before `filled` can
        // submit the buffer.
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
        if self.current_buf.is_none() || n > free || n == 0 {
            return Err(Error::internal(
                "io_uring CopyRange read reported more than its buffer space",
            ));
        }
        self.reserve(n)?;
        self.credit(n);
        self.seal_if_full()
    }
}

// ---------------------------------------------------------------------------
// Writer thread entry point
// ---------------------------------------------------------------------------

/// io_uring writer thread: receives framed blobs via channel and writes them
/// to disk using io_uring `WriteFixed` with registered aligned buffers.
///
/// Opens the output file with `O_DIRECT`, creates an io_uring instance,
/// registers the fd and buffer pool, writes the header, and then reports on
/// `init_tx` that the output takes range copies, with its identity. A
/// failure before that returns without sending, and the constructor
/// recovers it by joining this thread.
#[allow(clippy::needless_pass_by_value)] // Thread entry point - owned values required for move closure.
pub(crate) fn uring_writer_thread(
    rx: Inbox,
    path: PathBuf,
    framed_header: Vec<u8>,
    init_tx: InitTx,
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
/// Otherwise whether the ring runs `Read` (Linux 5.6+, the release that
/// added the probe), which asynchronous range reads need; without it they
/// are read synchronously.
fn require_write_fixed(ring: &IoUring) -> Result<bool> {
    let mut probe = io_uring::Probe::new();
    match ring.submitter().register_probe(&mut probe) {
        Ok(()) if probe.is_supported(opcode::WriteFixed::CODE) => {
            Ok(probe.is_supported(opcode::Read::CODE))
        }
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
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(false),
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
    init_tx: &InitTx,
    expected: &SeqTotal,
    finish: super::Finish,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    let (mut state, file) = open_ring(path, cancel)?;
    // The output's identity, from the descriptor the ring writes, for
    // `write_raw_copy`'s same-file refusal. A failure returns without
    // signalling, as the steps below do.
    let output = super::copy_range::FileId::of(&file)
        .map_err(|e| Error::from(e).context(format!("stat {}", path.display())))?;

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
        .send(Ok(super::pipeline::RangeCopies::Supported(output)))
        .map_err(|_| Error::internal("constructor dropped before init completed"))?;

    // Step 8: The shared ordered-delivery loop, into the ring's buffers. It
    // proves the stream complete before returning `Ok`; finalizing a short
    // stream here would pad and `set_len` it into a well-formed-looking file.
    deliver_in_order(
        rx,
        &mut UringSink {
            state: &mut state,
            cancel,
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
    let async_reads = require_write_fixed(&ring)?;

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
        slabs: (0..NUM_BUFS).map(|_| None).collect(),
        next_offset: 0,
        reserved: 0,
        logical_size: 0,
        reads: (0..crate::tunables::URING_RANGE_READS)
            .map(|_| None)
            .collect(),
        free_reads: (0..crate::tunables::URING_RANGE_READS).rev().collect(),
        live_reads: 0,
        staging: 0,
        read_bytes_in_flight: 0,
        read_failure: None,
        halted: false,
        unsettled: false,
        tearing_down: false,
        async_reads,
        scratch: super::copy_range::DirectScratch::default(),
        cqes: Vec::with_capacity(usize::from(NUM_BUFS) * 2),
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
        self.raise_read_failure()?;
        self.state.write(&bytes)
    }

    /// Gather the envelope and body straight into the registered slabs:
    /// `write` fills one slab at a time, carries the partial slab into the
    /// next item, submits only full slabs mid-stream and releases a slot only
    /// on its write's completion, so the segments drop here, once copied.
    fn write_segments(&mut self, segments: super::pipeline::RawSegments) -> Result<()> {
        self.fault_point();
        self.raise_read_failure()?;
        segments
            .bytes
            .iter()
            .try_for_each(|bytes| self.state.write(bytes))
    }

    /// Reserve the range and publish its reads (see "Range reads"); the
    /// bytes land later, and the handoff is complete once every read is
    /// published. `writer_uring_range_read_ns` times this admission: the
    /// reservations, publishing, and any wait for a free request, staging
    /// slot or buffer. Each read holds the input open until it completes.
    fn copy_range(
        &mut self,
        in_file: crate::read::input::InputFile,
        offset: u64,
        len: u64,
    ) -> Result<()> {
        self.fault_point();
        let t_range = crate::counters::Stopwatch::start();
        let result = self.state.queue_range(&in_file, offset, len, self.cancel);
        t_range.record_ns(&self.state.metrics().uring_range_read_ns);
        result
    }

    /// Opportunistically reap CQEs without blocking to recycle buffers and
    /// land range reads. Steady-state backend maintenance, deliberately
    /// outside the handoff timer (see `writer_handoff_ns`).
    fn after_drain(&mut self) -> Result<()> {
        self.state.reap_cqes(false)?;
        self.raise_read_failure()
    }

    /// While range reads are in flight, their completions submit slabs, so
    /// the loop wakes to reap them rather than sleeping on an empty inbox.
    fn idle_poll(&self) -> Option<std::time::Duration> {
        (self.state.live_reads != 0).then_some(crate::tunables::URING_IDLE_POLL)
    }

    /// An earlier range read's failure outranks `err` (every admitted read
    /// precedes the item that failed); otherwise `err`, once the reads in
    /// flight have settled.
    /// If the reads cannot settle, the ring failure that stopped them is
    /// reported, since no ordered answer exists.
    fn settle(&mut self, err: Error) -> Error {
        self.state.halted = true;
        if self.state.unsettled {
            // `err` is already the unresolved settlement's report.
            return err;
        }
        match self.state.settle_reads() {
            Err(ring) => ring,
            Ok(_) => self
                .state
                .read_failure
                .take()
                .map_or(err, |(_, read_err)| read_err),
        }
    }
}

impl UringSink<'_> {
    /// Report a held range read failure, after the reads in flight settle.
    fn raise_read_failure(&mut self) -> Result<()> {
        self.state.take_read_failure().map_or(Ok(()), Err)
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

    /// A patterned input file of `len` bytes in `dir`, opened buffered and,
    /// where the build and the scratch filesystem allow it, `O_DIRECT`.
    fn range_inputs(dir: &std::path::Path, len: usize) -> (Vec<u8>, Vec<InputFile>) {
        let path = dir.join("range-input.bin");
        let bytes: Vec<u8> = (0..len)
            .map(|i| u8::try_from(i % 241 + 3).expect("pattern fits u8"))
            .collect();
        std::fs::write(&path, &bytes).unwrap();
        let buffered = InputFile::buffered_for_tests(
            std::sync::Arc::new(File::open(&path).unwrap()),
            std::sync::Arc::from(path.as_path()),
        );
        #[cfg(not(feature = "linux-direct-io"))]
        let inputs = vec![buffered];
        #[cfg(feature = "linux-direct-io")]
        let inputs = {
            let mut inputs = vec![buffered];
            if crate::test_support::direct_reads_supported(dir, "the direct-input arm") {
                inputs.push(InputFile::direct_for_tests(&path).unwrap());
            }
            inputs
        };
        (bytes, inputs)
    }

    /// Run `items` (in order, after a `header`) through the io_uring writer
    /// into `path`; `None` after announcing a skip on a platform refusal.
    fn run_items(
        path: &std::path::Path,
        header: &[u8],
        items: Vec<Result<super::super::pipeline::OutputChunk>>,
    ) -> Option<Result<()>> {
        let invocation = crate::host::Invocation::new();
        let call = invocation.call().expect("fresh invocation");
        let (tx, rx) = std::sync::mpsc::sync_channel(items.len() + 1);
        let total = items.len();
        for (seq, data) in items.into_iter().enumerate() {
            tx.send(super::super::pipeline::PipelineItem { seq, data })
                .unwrap();
        }
        drop(tx);
        let expected = SeqTotal::new();
        expected.announce(total);
        let (init_tx, _init_rx) = std::sync::mpsc::sync_channel(1);
        let result = uring_init_and_run(
            &Inbox::detached(rx),
            path,
            header,
            &init_tx,
            &expected,
            super::super::Finish::Deferred,
            &call,
        );
        if let Err(e) = &result
            && crate::test_support::refused(
                crate::test_support::Backend::IoUring,
                e,
                &["io-uring", "direct-io"],
            )
        {
            crate::test_support::skip(format!("io_uring output: {e}"));
            return None;
        }
        // The witness that the cell ran the backend, and that a kernel
        // with `IORING_OP_READ` took the asynchronous range path.
        let writer = &call.metrics().writer;
        assert_eq!(
            writer.uring_registered_buffers.load(Relaxed),
            u64::from(NUM_BUFS)
        );
        if writer.uring_range_reads.load(Relaxed) == 0 {
            crate::test_support::skip("io_uring range reads: kernel has no IORING_OP_READ");
        }
        Some(result)
    }

    /// Range reads land at their reserved positions among owned items that
    /// are copied while the reads are in flight: short ranges, ranges that
    /// cross slab ends, a run of tiny ranges (more than the read table and
    /// the staging cap hold at once) and one range longer than the whole
    /// pool, from a buffered and a direct input.
    #[test]
    fn range_reads_land_in_order_among_owned_items() {
        use super::super::pipeline::OutputChunk;
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring range reads",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let dir = crate::path_guard::tests::scratch();
        let len = usize::from(NUM_BUFS) * IO_BUF_BYTES + 3 * IO_BUF_BYTES + 12_345;
        let (bytes, inputs) = range_inputs(dir.path(), len);
        for input in inputs {
            let mut items = Vec::new();
            let mut expected = b"header".to_vec();
            let range = |items: &mut Vec<_>, expected: &mut Vec<u8>, at: usize, n: usize| {
                items.push(Ok(OutputChunk::CopyRange {
                    in_file: input.clone(),
                    offset: at as u64,
                    len: n as u64,
                }));
                expected.extend_from_slice(&bytes[at..at + n]);
            };
            let owned = |items: &mut Vec<_>, expected: &mut Vec<u8>, b: Vec<u8>| {
                expected.extend_from_slice(&b);
                items.push(Ok(OutputChunk::Raw(b)));
            };
            owned(&mut items, &mut expected, vec![1; 1_000]);
            range(&mut items, &mut expected, 7, 5_000);
            owned(&mut items, &mut expected, vec![2; 3]);
            range(&mut items, &mut expected, 300_001, 2 * IO_BUF_BYTES + 777);
            for k in 0..80 {
                range(&mut items, &mut expected, k * 1_009 + 1, 333 + k);
                owned(&mut items, &mut expected, vec![9; k % 3 + 1]);
            }
            range(
                &mut items,
                &mut expected,
                IO_BUF_BYTES - 5,
                IO_BUF_BYTES + 10,
            );
            range(&mut items, &mut expected, 0, len);
            owned(&mut items, &mut expected, vec![4; 17]);
            let path = dir.path().join("range-output.bin");
            let Some(result) = run_items(&path, b"header", items) else {
                return;
            };
            result.unwrap();
            let got = std::fs::read(&path).unwrap();
            assert_eq!(
                got.len(),
                expected.len(),
                "direct={:?}",
                input.direct_align()
            );
            assert!(got == expected, "direct={:?}", input.direct_align());
        }
    }

    /// A range past the input's end fails located in the input, and that
    /// failure outranks an error from a later item that reaches the writer
    /// while the read is in flight.
    #[test]
    fn an_earlier_range_failure_outranks_a_later_item_error() {
        use super::super::pipeline::OutputChunk;
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring range failure precedence",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let dir = crate::path_guard::tests::scratch();
        let len = 3 * IO_BUF_BYTES + 99;
        let (_, inputs) = range_inputs(dir.path(), len);
        for input in inputs {
            let items = vec![
                Ok(OutputChunk::Raw(vec![1; 10])),
                Ok(OutputChunk::CopyRange {
                    in_file: input.clone(),
                    offset: (len - 50) as u64,
                    len: 4_096,
                }),
                Ok(OutputChunk::Raw(vec![2; 10])),
                Err(Error::internal("a later item failed")),
            ];
            let path = dir.path().join("range-failure.bin");
            let Some(result) = run_items(&path, b"h", items) else {
                return;
            };
            let report = result.expect_err("the range runs past the input").report();
            // The message `copy_range::read_range` gives each kind of input.
            let eof = if input.direct_align().is_some() {
                "direct read ended short of the requested bytes"
            } else {
                "input ended inside the requested copy range"
            };
            assert!(
                report.contains(eof) && !report.contains("a later item failed"),
                "direct={:?}: {report}",
                input.direct_align()
            );
            assert!(
                report.contains("range-input.bin"),
                "direct={:?}: {report}",
                input.direct_align()
            );
        }
    }

    /// A range read pushed but never entered (every enter fails) stays live
    /// through the capped teardown drain, so teardown keeps the pool, the
    /// read's slab or staging buffer included, rather than free memory the
    /// kernel may still write.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn teardown_keeps_the_pool_while_a_range_read_is_outstanding() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "io_uring retained pool after a range read",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let dir = crate::path_guard::tests::scratch();
        let (_, inputs) = range_inputs(dir.path(), 2 * IO_BUF_BYTES);
        for input in inputs {
            let invocation = crate::host::Invocation::new();
            let call = invocation.call().expect("fresh invocation");
            let Some((mut state, _file)) = hooked_ring(dir.path(), &call) else {
                return;
            };
            if !state.async_reads {
                return;
            }
            let budget = 1 + u64::from(NUM_BUFS) * 4;
            call.faults().uring_enter_failures.store(budget, Relaxed);
            let failed = state
                .queue_range(&input, 5, 1_000, &call)
                .expect_err("injected submit failure");
            assert!(
                failed.report().contains("injected io_uring_enter failure"),
                "{}",
                failed.report()
            );
            assert_eq!(state.live_reads, 1, "direct={:?}", input.direct_align());
            // As in the write cell: nothing was entered, so unpin now.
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
