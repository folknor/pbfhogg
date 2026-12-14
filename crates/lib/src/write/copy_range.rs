//! The crate's range copies: the one `copy_file_range` loop
//! ([`copy_range`]) and the one positioned-read loop ([`read_range`]) that
//! every passthrough write goes through.
//!
//! Lets the merge/passthrough write path hand raw blob bytes from an input fd
//! straight into the output fd without a userspace round-trip. On filesystems
//! with reflink support (btrfs, xfs), `copy_file_range` can be a metadata-only
//! operation.
//!
//! Every backend that splices uses these two loops, and only the io_uring
//! writer reads ranges any other way (its ring's asynchronous reads, which
//! keep this module's chunking and hand short reads back to it):
//!
//! - the buffered sink calls [`copy_range`] with [`CopyOut::Cursor`] (the
//!   output fd's position, which the copy advances);
//! - the `pwrite` pool calls it with [`CopyOut::At`] (an explicit offset; the
//!   fd's position is never touched, so concurrent workers cannot race on
//!   it);
//! - the io_uring writer reads a range asynchronously on its own ring (see
//!   "Range reads" in `crate::write::uring_writer`), in the chunks
//!   [`read_range`] would use, and falls back to [`read_range`] itself to
//!   finish a read that came back short, and for every range where its ring
//!   cannot read (a kernel without `IORING_OP_READ`, a direct input whose
//!   alignment exceeds its buffers').
//!
//! When the kernel refuses the copy itself for this pair of files (see
//! [`kernel_copy_refused`] for the errno set and why it is safe), the range
//! falls back to [`read_range`] with a bounce buffer that writes the output
//! the same way the kernel copy would have (`write_all` at the cursor, or
//! `write_all_at` the explicit offset). That fallback is a performance cliff
//! at planet scale, so every range routed to it is counted
//! (`writer_copy_range_fallback_ranges` / `_bytes`), the first refusing errno
//! is kept, and the CLI turns them into one note per run
//! (`report_writer_degradations`).
//!
//! The module compiles in every build, and every backend that can splice
//! does so in every build: splicing used to need the `linux-direct-io`
//! feature, a leftover from when `libc` was optional, though it has nothing
//! to do with `O_DIRECT`. The one platform split is inside [`copy_range`]:
//! Linux asks the kernel first; elsewhere there is no `copy_file_range` to
//! ask, so the range goes straight to the userspace copy. That is the
//! platform's copy, not a refusal, so it is not counted or noted - but it is
//! only taken when [`bounce_safe`] holds, and otherwise refused, since there
//! is no kernel to have checked the pair first. Off Linux is not built or
//! tested by any sweep here.
//!
//! A direct input (an [`InputFile`] opened `O_DIRECT`, which pass 2 of
//! `sort` and `cat --dedupe` opens under `--direct-io`) is never handed to
//! `copy_file_range`: the kernel would splice it through `O_DIRECT` reads
//! at the frames' unaligned offsets, which the filesystem refuses. Both
//! loops read it instead through [`read_aligned_in`] into a
//! [`DirectScratch`] the caller keeps, one chunk at a time, each chunk
//! ending `IO_BUF_BYTES` past the aligned offset it starts at, so the
//! chunks of one range do not overlap and only the range's edges read
//! padding. A chunk is read whole before any of it goes to the sink, and
//! drained through as many reservations as the sink hands out: the sink's
//! boundaries are the output's and never decide where an input read
//! starts. [`copy_range`] takes a direct input straight to the userspace
//! copy, under the same [`bounce_safe`] guard the kernel's refusal path
//! takes, and does not count it as a fallback: the copy is the transport
//! the caller asked for, not a refusal. A failed chunk read is located at
//! the chunk's first byte, which is a byte of the requested range (not
//! necessarily a frame start, never alignment padding).
//!
//! The shared rules, owned here so no second loop can drift from them:
//!
//! - **`EINTR` is retried, immediately, everywhere** ([`retry_eintr`]): a
//!   signal that interrupted a call moved nothing, so the same call is made
//!   again. No backoff. There is no cancellation check on the retry: library
//!   cancellation is a token checked between calls, not a signal, and the CLI
//!   blocks its signals in every thread, so nothing it does produces `EINTR`.
//! - **A short read or copy is progress, not an error.** Each loop advances
//!   by what the call returned; only zero bytes is end of file, which inside
//!   an indexed range means the input is shorter than its index says.
//! - **Cancellation is checked before every call**: a coalesced passthrough
//!   run can span the whole input (sort of an already-sorted planet is one
//!   range), so this is where a cancelled run stops splicing. A copy that
//!   reads ahead also checks it before each advice batch and again before
//!   the call after one. On a direct input it is checked before each chunk
//!   read and each reservation; the
//!   short-transfer and `EINTR` retries inside one chunk's aligned read
//!   ([`read_aligned_in`]) are not interrupted, so a cancelled direct copy
//!   stops within one chunk.
//! - **Lengths convert with [`len_to_usize`]**, saturating. The kernel and
//!   every sink cap the per-call size anyway, so a saturated request is only
//!   ever a smaller first call. The kernel copy asks for the whole remaining
//!   range every call (the kernel caps it at about 2 GiB), except where it
//!   reads ahead ([`CopyAhead`], two different regular files): then it asks
//!   for one bounded chunk per call, so the copy's progress paces its advice
//!   and the token is checked between chunks.
//!
//! `clippy.toml` bans the raw byte-moving libc calls (`copy_file_range`,
//! `pread`, `pwrite`, `read`, `write` and their kin) everywhere in the
//! library; the one `copy_file_range` below is the only exemption. That
//! enforces who makes the syscalls, not that no other byte loop can be
//! written: std's `FileExt::read_at` stays allowed, because the read path
//! uses it legitimately. A new passthrough copy belongs here.
//!
//! Errors name what they can: a failed `copy_file_range` names the input and
//! the byte range (the syscall does not say which end failed; the writer adds
//! the output's name outside it), a zero-byte copy inside the range and a
//! failed or short-ended read are located in the input at the offset where
//! they stopped, and a failed fallback write is left to the writer, which
//! names the output.

use std::fs::File;
use std::io::{self, Write as _};
use std::os::unix::fs::FileExt as _;
use std::os::unix::io::{AsRawFd as _, RawFd};

use crate::error::{Error, Location, Result};
#[cfg(feature = "linux-direct-io")]
use crate::read::direct_positional::{AlignedScratch, read_aligned_in};
use crate::read::input::InputFile;

/// The aligned scratch a direct input's range reads go through (see the
/// module docs), kept by whoever runs the reads: the io_uring writer thread
/// across its copies, one per copy for the buffered and `pwrite` sinks,
/// whose pool threads copy concurrently. Remade when an input's alignment
/// differs from the one it was made for. Its allocation is one chunk's
/// aligned span, at most `IO_BUF_BYTES` plus one alignment block, far under
/// the read buffers' retention line, so it needs no release.
#[derive(Default)]
pub(crate) struct DirectScratch {
    #[cfg(feature = "linux-direct-io")]
    scratch: Option<AlignedScratch>,
}

#[cfg(feature = "linux-direct-io")]
impl DirectScratch {
    fn for_align(&mut self, align: usize) -> &mut AlignedScratch {
        // Take and reinsert rather than return a borrow from one match arm
        // and insert through the same place in another: stable rustc rejects
        // that shape (E0505) even though nightly's borrow checker accepts it.
        let current = match self.scratch.take() {
            Some(s) if s.align() == align => s,
            _ => AlignedScratch::new(align),
        };
        self.scratch.insert(current)
    }
}

/// Where [`copy_range`] writes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CopyOut<'a> {
    /// At the file's position, which the copy advances. The caller must own
    /// that position for the whole copy: a buffered writer is flushed first
    /// (`FileWriter::flush_and_file`), and nothing else writes through the
    /// descriptor meanwhile.
    Cursor(&'a File),
    /// At this explicit offset. The file's position is never read or moved,
    /// so concurrent copies into one file at disjoint offsets are safe.
    At(&'a File, u64),
}

impl CopyOut<'_> {
    fn file(&self) -> &File {
        match self {
            CopyOut::Cursor(file) | CopyOut::At(file, _) => file,
        }
    }

    fn offset(&self) -> Option<u64> {
        match self {
            CopyOut::Cursor(_) => None,
            CopyOut::At(_, offset) => Some(*offset),
        }
    }
}

/// How far a range read or copy of a buffered input reads ahead of itself:
/// the lead, in bytes past the demand. The sink that runs the range chooses
/// it, since only the executor knows how many ranges it runs at once; the
/// loops here never default it. A zero lead cannot be built.
///
/// Every reader of a buffered input range is driven by the same adviser
/// ([`ReadAhead`]), which advises `WILLNEED` in batches of
/// [`COPY_AHEAD_CHUNK_BYTES`](crate::tunables::COPY_AHEAD_CHUNK_BYTES) up to
/// the lead past the demand, clipped to the range, so the device queue stays
/// full ahead of demand reads the kernel would otherwise serve at its default
/// readahead depth:
///
/// - the kernel copy asks for one chunk per `copy_file_range` call and
///   advises up to the end of that chunk plus the lead before each call;
/// - the userspace copy after a kernel refusal continues the kernel copy's
///   advice, and [`read_range`] over any buffered input (the io_uring
///   writer's synchronous reads too) refills it whenever it has fallen a
///   chunk behind, on the `WILLNEED` call grid;
/// - the io_uring writer advises the same way as it admits its asynchronous
///   reads, after its first read of the range is submitted.
///
/// The kernel copy takes advice only between two different regular files on
/// one device, over spans the kernel's offsets express, on a filesystem
/// known to copy through the page cache (ext4, xfs, btrfs, tmpfs: a
/// heuristic for ordinary buffered mounts, which a DAX mount defeats), and
/// not where both starts sit on the destination's block size on a filesystem
/// that clones (xfs, btrfs), since a clone reads nothing. Anything else keeps
/// one request for the whole remaining range per call and no advice: a
/// same-file copy does not reach here from `PbfWriter::write_raw_copy`,
/// which refuses one, but the kernel checks one for overlap only within one
/// call, so chunking would narrow even that; the kernel refuses
/// an unrepresentable span whole before moving a byte, and on a stacked,
/// remote or unknown filesystem may copy without reading here at all.
/// Direct inputs take no advice anywhere.
///
/// Advice is speculation, bounded by one chunk plus the lead past the bytes
/// read. Up to that much goes out before the first kernel call, so where the
/// kernel then refuses the copy (`EXDEV`, `ENOSYS`, a seccomp `EPERM`), it
/// was advised for the userspace copy that reads the same bytes next, which
/// may fail or be cancelled first, and finds them resident only if they still
/// are. Advice is best effort: the frontier moves by the bytes submitted, and
/// a failed call is counted (`fadvise_failures`), never handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopyAhead(std::num::NonZeroU64);

impl CopyAhead {
    /// A lead of `bytes`, which must not be zero (checked at compile time
    /// where it is a constant).
    pub(crate) const fn lead(bytes: u64) -> Self {
        match std::num::NonZeroU64::new(bytes) {
            Some(lead) => Self(lead),
            None => panic!("a read-ahead lead of zero"),
        }
    }
}

/// The chunk and lead of an advised range: the chunk tunable and the sink's
/// lead in production, small values in tests, which cannot build ranges of
/// many megabytes per case.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ahead {
    chunk: u64,
    lead: u64,
}

impl Ahead {
    /// The sink's lead with the tuned chunk.
    pub(crate) const fn of(ahead: CopyAhead) -> Self {
        Self {
            chunk: crate::tunables::COPY_AHEAD_CHUNK_BYTES,
            lead: ahead.0.get(),
        }
    }
}

/// A raw `ssize_t` syscall return as a result: the count, or the thread's
/// `errno`. Read `errno` nowhere else - it must be taken before any other
/// call can overwrite it.
#[cfg(target_os = "linux")]
#[inline(always)]
fn syscall_result(ret: isize) -> io::Result<usize> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret.cast_unsigned())
    }
}

/// Run one syscall attempt until it is not interrupted. The shared `EINTR`
/// rule: retry at once, nothing else. Every other outcome, including a short
/// count, goes back to the caller.
#[inline(always)]
fn retry_eintr(mut call: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
    loop {
        match call() {
            Err(err) if err.raw_os_error() == Some(libc::EINTR) => {}
            other => return other,
        }
    }
}

/// A byte count as a per-call length, saturating where `usize` is narrower.
/// Every caller clamps the result against its own per-call cap (the kernel's
/// for `copy_file_range`, a sink's for a read).
#[inline(always)]
fn len_to_usize(len: u64) -> usize {
    usize::try_from(len).unwrap_or(usize::MAX)
}

/// Whether the kernel refused a `copy_file_range` of `len` bytes from
/// `in_fd` at `src_offset` to `out_fd` (at `out_offset`, or at its file
/// position when `None`) in a way the userspace fallback may take over.
///
/// Called only on the cold error path, and only before any byte of the range
/// has moved: the kernel reports an error only when a call copied nothing,
/// so the offsets are exact at that point, but an errno after progress means
/// the kernel just accepted this very pair of files, and the run fails
/// rather than guess why (the conservative policy coreutils' `copy.c` also
/// takes). That is a failure policy, not a proof that finishing in userspace
/// would be impossible.
///
/// The errnos where the kernel is saying "not here" rather than "wrong":
///
/// - `EXDEV`: the two files are on filesystems the kernel will not copy
///   between.
/// - `ENOSYS`: no `copy_file_range` in this kernel (before 4.5).
/// - `EOPNOTSUPP` (`ENOTSUP` is the same value on Linux): the filesystem,
///   typically FUSE or NFS, does not implement it.
/// - `EPERM`: container seccomp profiles deny the syscall this way. A real
///   permission problem (an immutable output) is not masked: the fallback's
///   own write fails with it.
/// - `EINVAL`: the kernel also uses it for "not a regular file" (an output
///   that is `/dev/null` or a FIFO, which `PbfWriter::to_path` accepts),
///   where the fallback is correct. Its other meanings are argument bugs, and
///   none can reach the fallback: flags are always 0, the two range checks
///   below refuse offsets the syscall cannot represent, and the same-file
///   check refuses the overlapping-ranges case.
///
/// The guards apply to every errno in the set, not just `EINVAL`: a kernel
/// that answers `ENOSYS` or a seccomp `EPERM` checked nothing about the
/// arguments. They are [`bounce_safe`]'s; each refuses the fallback (the
/// caller reports the original error).
///
/// `EBADF`, `EFBIG`, `EOVERFLOW`, `EIO` and everything else stay hard errors.
#[cfg(target_os = "linux")]
#[cold]
fn kernel_copy_refused(
    err: &io::Error,
    in_fd: RawFd,
    out_fd: RawFd,
    src_offset: u64,
    out_offset: Option<u64>,
    len: u64,
) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EXDEV | libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM | libc::EINVAL)
    ) && bounce_safe(in_fd, out_fd, src_offset, out_offset, len)
}

/// Whether the userspace copy may move `len` bytes from `in_fd` at
/// `src_offset` to `out_fd` (at `out_offset`, or at its file position when
/// `None`). Each guard fails closed when it cannot tell:
///
/// - the range must end at or below `i64::MAX` on both sides that carry an
///   explicit offset (computed with `checked_add`);
/// - the two fds must be different files (`fstat` `st_dev`/`st_ino`): a
///   forward chunked copy within one file corrupts overlapping ranges;
/// - `out_fd` must not be `O_APPEND`, where `pwrite` ignores its offset on
///   Linux. No writer here opens one, and a caller that flips the flag on a
///   descriptor it handed over mid-copy is outside what any check can see.
///
/// Stricter than the kernel, which accepts disjoint ranges of one file; the
/// fallback has no such check of its own, so it takes none of them.
fn bounce_safe(
    in_fd: RawFd,
    out_fd: RawFd,
    src_offset: u64,
    out_offset: Option<u64>,
    len: u64,
) -> bool {
    let representable = |start: u64| {
        start
            .checked_add(len)
            .is_some_and(|end| end <= i64::MAX.cast_unsigned())
    };
    if !representable(src_offset) || out_offset.is_some_and(|out| !representable(out)) {
        return false;
    }
    let (Some(input), Some(output)) = (file_id(in_fd), file_id(out_fd)) else {
        return false;
    };
    if input == output {
        return false;
    }
    // Safety: F_GETFL takes no argument and only reads the fd's flags.
    let flags = unsafe { libc::fcntl(out_fd, libc::F_GETFL) };
    flags >= 0 && flags & libc::O_APPEND == 0
}

/// The device and inode of an open file, as `fstat` reports them for the
/// descriptor: what `PbfWriter::write_raw_copy` compares to refuse a copy
/// whose input is its output. A match proves one file; a mismatch does not
/// prove two, since a filesystem can show one file under two identities
/// (overlayfs views of one backing file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    /// `fstat` of `file`'s descriptor.
    pub(crate) fn of(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = file.metadata()?;
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
}

/// `(st_dev, st_ino)` of an open fd, or `None` if `fstat` fails.
fn file_id(fd: RawFd) -> Option<(libc::dev_t, libc::ino_t)> {
    fstat(fd).map(|stat| (stat.st_dev, stat.st_ino))
}

/// `fstat` of an open fd, or `None` if it fails.
fn fstat(fd: RawFd) -> Option<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // Safety: `stat` is a valid out pointer for one `struct stat`.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // Safety: `fstat` returned 0, so it initialised `stat`.
    Some(unsafe { stat.assume_init() })
}

/// Count one range routed to the userspace fallback and the `len` bytes it
/// was asked to copy (counted at entry: a fallback that then fails partway
/// has still been routed this many), and keep the first refusing errno for
/// the run's note. Cold: the kernel path never gets here.
#[cfg(target_os = "linux")]
#[cold]
fn record_fallback(len: u64, err: &io::Error, invocation: &crate::host::Recorder) {
    use std::sync::atomic::Ordering::Relaxed;
    let metrics = &invocation.metrics().writer;
    metrics.copy_range_fallback_ranges.fetch_add(1, Relaxed);
    metrics.copy_range_fallback_bytes.fetch_add(len, Relaxed);
    if let Some(errno) = err.raw_os_error() {
        // First refusal wins; a later one (another worker, another output)
        // may have a different errno, which the note does not claim to cover.
        // `Err` is "an earlier refusal is already kept", which is the rule.
        metrics
            .copy_range_fallback_errno
            .compare_exchange(0, errno, Relaxed, Relaxed)
            .ok();
    }
}

/// The symbolic name of an errno [`kernel_copy_refused`] accepts, for the
/// run's note; `None` for anything else.
pub(crate) fn refusal_name(errno: i32) -> Option<&'static str> {
    Some(match errno {
        libc::EXDEV => "EXDEV",
        libc::ENOSYS => "ENOSYS",
        libc::EOPNOTSUPP => "EOPNOTSUPP",
        libc::EPERM => "EPERM",
        libc::EINVAL => "EINVAL",
        _ => return None,
    })
}

/// A failed `copy_file_range` of `start..end` from `input`.
#[cold]
fn copy_error(err: io::Error, input: &InputFile, start: u64, end: u64) -> Error {
    Error::from(err).context(format!(
        "failed to copy bytes {start}..{end} of {}",
        input.path().display()
    ))
}

/// Copy `len` bytes from `input` at `offset` to `out` using
/// `copy_file_range(2)`, falling back to userspace where the kernel refuses
/// (see the module docs).
///
/// Uses an explicit input offset (does not change the input's file
/// position), safe when the input is also read through a `BufReader` or a
/// direct `FileReader`. The output is written as [`CopyOut`] says. A cancelled
/// run stops between kernel calls with `ErrorKind::Cancelled`.
///
/// Off Linux there is no kernel copy: the range is copied in userspace when
/// [`bounce_safe`] holds and refused otherwise (see the module docs).
///
/// `ahead` is the sink's read-ahead policy for a kernel copy ([`CopyAhead`]);
/// the userspace copies take none.
#[cfg(target_os = "linux")]
pub(crate) fn copy_range(
    input: &InputFile,
    out: CopyOut<'_>,
    offset: u64,
    len: u64,
    ahead: CopyAhead,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    let in_fd = input.file().as_raw_fd();
    let out_fd = out.file().as_raw_fd();
    // A direct input goes to the userspace copy without asking the kernel,
    // under the guard the kernel's refusal path takes (see the module docs).
    #[cfg(feature = "linux-direct-io")]
    if input.direct_align().is_some() {
        if !bounce_safe(in_fd, out_fd, offset, out.offset(), len) {
            return Err(unsafe_pair(input, offset, len));
        }
        return copy_range_fallback(input, out, offset, len, cancel, None);
    }
    let ahead = Some(Ahead::of(ahead));
    copy_range_with(
        input,
        out,
        offset,
        len,
        ahead,
        cancel,
        |part| {
            crate::fadvise::will_need_extent(input.file(), part, cancel.handle());
        },
        |off_in, off_out, chunk| {
            let off_out = off_out.map_or(std::ptr::null_mut(), std::ptr::from_mut);
            // The crate's one `copy_file_range`: std has no wrapper for it.
            #[allow(clippy::disallowed_methods)]
            // Safety: both fds are open for the borrow of `input` and `out`.
            // `off_in` is explicit, so the input's position never moves;
            // `off_out` is explicit for `CopyOut::At` (the output's position
            // never moves either) and NULL for `CopyOut::Cursor` (the kernel
            // writes at, and advances, the output's position).
            let ret = unsafe { libc::copy_file_range(in_fd, off_in, out_fd, off_out, chunk, 0) };
            syscall_result(ret)
        },
    )
}

/// [`copy_range`] off Linux: the userspace copy, when it is safe.
#[cfg(not(target_os = "linux"))]
pub(crate) fn copy_range(
    input: &InputFile,
    out: CopyOut<'_>,
    offset: u64,
    len: u64,
    _ahead: CopyAhead,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    let in_fd = input.file().as_raw_fd();
    let out_fd = out.file().as_raw_fd();
    if !bounce_safe(in_fd, out_fd, offset, out.offset(), len) {
        return Err(unsafe_pair(input, offset, len));
    }
    // There is no advice off Linux.
    copy_range_fallback(input, out, offset, len, cancel, None)
}

/// The refusal of a userspace copy [`bounce_safe`] could not clear.
#[cfg(any(not(target_os = "linux"), feature = "linux-direct-io"))]
#[cold]
fn unsafe_pair(input: &InputFile, offset: u64, len: u64) -> Error {
    copy_error(
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot establish that a userspace range copy is safe for this pair of files",
        ),
        input,
        offset,
        offset.saturating_add(len),
    )
}

/// The [`copy_range`] loop over one `copy_file_range` attempt,
/// `cfr(off_in, off_out, len)` (`off_out` is `None` for a cursor copy).
/// Production passes the syscall; tests pass a fake that scripts the
/// kernel's answers. `ahead` is the sink's read-ahead ([`CopyAhead`]), or
/// `None` in the tests of the unadvised loop; it takes effect only between
/// two different regular files over representable spans. `advise` issues one
/// batch of `WILLNEED` advice, as the kernel call is passed: production
/// passes `fadvise::will_need_extent`, tests a recorder that can cancel.
/// Advice time accumulates in the invocation's metrics and is published once
/// at the end of the run (`read::emit_read_counters`), never per copy: the
/// pool's workers copy concurrently.
#[cfg(target_os = "linux")]
#[allow(clippy::cast_possible_wrap, clippy::too_many_arguments)]
#[inline(always)]
fn copy_range_with(
    input: &InputFile,
    out: CopyOut<'_>,
    mut offset: u64,
    mut len: u64,
    ahead: Option<Ahead>,
    cancel: &crate::host::Recorder,
    mut advise: impl FnMut(crate::fadvise::WillNeedExtent),
    mut cfr: impl FnMut(&mut i64, Option<&mut i64>, usize) -> io::Result<usize>,
) -> Result<()> {
    let mut advice = ahead.and_then(|ahead| ReadAhead::for_copy(input, out, offset, len, ahead));
    let (start, end) = (offset, offset.saturating_add(len));
    let mut out_at = out.offset();
    while len > 0 {
        cancel.check()?;
        let ask = match &mut advice {
            Some(advice) => {
                let ask = len.min(advice.ahead.chunk);
                // Cancellation during the advice returns before the copy call.
                advice.advise_through(offset.saturating_add(ask), end, cancel, &mut advise)?;
                ask
            }
            None => len,
        };
        let mut off_in = offset as i64;
        let mut off_out = out_at.map(|at| at as i64);
        let chunk = len_to_usize(ask);
        let n = match retry_eintr(|| cfr(&mut off_in, off_out.as_mut(), chunk)) {
            Ok(n) => n,
            Err(err) => {
                // Decide on the original syscall error, before any
                // conversion, and only while nothing of the range has moved
                // (so `out` still names where the range starts).
                if offset == start
                    && kernel_copy_refused(
                        &err,
                        input.file().as_raw_fd(),
                        out.file().as_raw_fd(),
                        offset,
                        out_at,
                        len,
                    )
                {
                    record_fallback(len, &err, cancel);
                    // The userspace copy reads the same bytes through the
                    // page cache: it continues the kernel copy's advice, or
                    // starts its own where that copy could take none.
                    let state = advice.or_else(|| {
                        ahead.and_then(|ahead| ReadAhead::for_reads(input, offset, len, ahead))
                    });
                    let advising = state.map(|state| Advising {
                        state,
                        advise: &mut advise,
                    });
                    return copy_range_fallback(input, out, offset, len, cancel, advising);
                }
                return Err(copy_error(err, input, start, end));
            }
        };
        if n == 0 {
            // Zero bytes inside the range is the input ending early - the
            // one kernel answer that does say which end failed - so it is
            // located in the input at the first byte not copied, as
            // `read_range` locates a zero-byte read. Other syscall errors
            // stay unlocated: they do not establish which file failed.
            return Err(copy_error(
                io::Error::new(io::ErrorKind::UnexpectedEof, "copy_file_range returned 0"),
                input,
                start,
                end,
            )
            .locate(Location::at_offset(input.path(), offset)));
        }
        let n = n as u64;
        offset += n;
        len -= n;
        if let Some(at) = &mut out_at {
            *at += n;
        }
    }
    Ok(())
}

/// The advice state of one range of a buffered input (see [`CopyAhead`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadAhead {
    ahead: Ahead,
    /// The range's bytes advice can be issued over, checked once.
    extent: crate::fadvise::WillNeedExtent,
    /// Where advice ends: nothing at or past it is advised. Set to the end
    /// of the range once the extent runs out, which stops the advice.
    advised_to: u64,
}

/// Whether `len` bytes from `from` lie within what the kernel's `loff_t`
/// offsets express.
fn representable(from: u64, len: u64) -> bool {
    from.checked_add(len)
        .is_some_and(|end| end <= i64::MAX.cast_unsigned())
}

impl ReadAhead {
    /// Advice for reading `len` bytes of `input` from `start` through the
    /// page cache, or `None` where none applies: a direct input, a source
    /// that is not a regular file or cannot be stat-ed, a span the kernel's
    /// offsets cannot express, or nothing of the range to advise (it lies
    /// past the file's end).
    pub(crate) fn for_reads(input: &InputFile, start: u64, len: u64, ahead: Ahead) -> Option<Self> {
        Self::reading(input, start, len, ahead).map(|(advice, _)| advice)
    }

    /// [`Self::for_reads`], with the source's `fstat`.
    fn reading(
        input: &InputFile,
        start: u64,
        len: u64,
        ahead: Ahead,
    ) -> Option<(Self, libc::stat)> {
        #[cfg(feature = "linux-direct-io")]
        if input.direct_align().is_some() {
            return None;
        }
        let src = fstat(input.file().as_raw_fd()).filter(is_regular)?;
        if ahead.chunk == 0 || !representable(start, len) {
            return None;
        }
        let size = u64::try_from(src.st_size).ok()?;
        let extent = crate::fadvise::WillNeedExtent::within(size, start, len)?;
        let advice = Self {
            ahead,
            extent,
            advised_to: start,
        };
        Some((advice, src))
    }

    /// Advice for a kernel copy of `len` bytes of `input` from `start` to
    /// `out`, or `None` where the copy keeps the whole-range request (see
    /// [`CopyAhead`]): [`Self::for_reads`] refuses it; the destination is not
    /// a regular file (`/dev/null`, a FIFO), sits on another device (which
    /// the kernel refuses to the userspace copy, whose reads are advised on
    /// their own) or is the source itself; either end cannot be stat-ed; the
    /// destination span is unrepresentable; the filesystem is not known to
    /// copy through the page cache; or both starts sit on the block size of
    /// a filesystem that clones.
    #[cfg(target_os = "linux")]
    fn for_copy(
        input: &InputFile,
        out: CopyOut<'_>,
        start: u64,
        len: u64,
        ahead: Ahead,
    ) -> Option<Self> {
        let (advice, src) = Self::reading(input, start, len, ahead)?;
        let dst = fstat(out.file().as_raw_fd()).filter(is_regular)?;
        if src.st_dev != dst.st_dev || src.st_ino == dst.st_ino {
            return None;
        }
        let dst_start = match out {
            CopyOut::At(_, at) => at,
            // The cursor the kernel writes at; the caller owns it for the
            // copy (see `CopyOut::Cursor`).
            CopyOut::Cursor(mut file) => {
                use std::io::Seek as _;
                file.stream_position().ok()?
            }
        };
        if !representable(dst_start, len) {
            return None;
        }
        match copy_route(out.file().as_raw_fd())? {
            CopyRoute::Splices => Some(advice),
            CopyRoute::MayClone { block } => {
                let aligned = |at: u64| at.is_multiple_of(block);
                (!(aligned(start) && aligned(dst_start))).then_some(advice)
            }
        }
    }

    /// Advise up to `copied_to` (the end of the chunk about to be copied)
    /// plus the lead, clipped to `end`: the kernel copy's exact target before
    /// each call. The token is checked before each batch and once after.
    fn advise_through(
        &mut self,
        copied_to: u64,
        end: u64,
        cancel: &crate::host::Recorder,
        advise: &mut dyn FnMut(crate::fadvise::WillNeedExtent),
    ) -> Result<()> {
        let want = copied_to.saturating_add(self.ahead.lead).min(end);
        self.advise_to(want, end, cancel, advise)?;
        // Advice can take a while; a token tripped during it stops the copy
        // before its next call.
        cancel.check()
    }

    /// Keep advice up to the lead past `pos` (the next byte a reader will
    /// ask for), clipped to `end`, for readers that move by less than a
    /// chunk at a time: on the first call it advises the whole first window;
    /// after that it refills only once the frontier has fallen a chunk behind
    /// its target (or the demand has caught up with it), ending each refill
    /// on the `WILLNEED` call grid so consecutive refills split no call, and
    /// advises the range's tail whole once the target reaches the end. The
    /// frontier never advises bytes the reader has already passed.
    pub(crate) fn refill(
        &mut self,
        pos: u64,
        end: u64,
        cancel: &crate::host::Recorder,
        advise: &mut dyn FnMut(crate::fadvise::WillNeedExtent),
    ) -> Result<()> {
        // Bytes the reader has passed are not worth advising: a reader whose
        // reservations outrun the lead moves the frontier up to it.
        if self.advised_to < pos {
            self.advised_to = pos.min(end);
        }
        let target = pos.saturating_add(self.ahead.lead).min(end);
        if target <= self.advised_to {
            return Ok(());
        }
        let covered = self.advised_to > pos;
        if covered && target < end && target - self.advised_to < self.ahead.chunk {
            return Ok(());
        }
        let grid = crate::tunables::WILLNEED_CALL_BYTES;
        let to = if target == end {
            end
        } else {
            let on_grid = target - target % grid;
            if on_grid > self.advised_to {
                on_grid
            } else {
                target
            }
        };
        self.advise_to(to, end, cancel, advise)
    }

    /// Advise from the frontier to `want` in batches of one chunk, the token
    /// checked before each. A batch the extent no longer covers (the file
    /// was shorter than the range when checked) ends the advice for good;
    /// the read itself finds the short input.
    fn advise_to(
        &mut self,
        want: u64,
        end: u64,
        cancel: &crate::host::Recorder,
        advise: &mut dyn FnMut(crate::fadvise::WillNeedExtent),
    ) -> Result<()> {
        // loop-ends: `advised_to` grows by each nonempty batch, or the loop
        // breaks; it is bounded by `want`.
        while self.advised_to < want {
            cancel.check()?;
            let batch = (want - self.advised_to).min(self.ahead.chunk);
            let Some(part) = self.extent.part(self.advised_to, batch) else {
                self.advised_to = end;
                break;
            };
            // One batch: many `WILLNEED` calls (`fadvise::will_need_extent`
            // splits it), with the token checked only between batches.
            advise(part);
            // Submitted, whatever the calls returned: advice is a hint.
            self.advised_to += part.len();
        }
        Ok(())
    }
}

/// A buffered range's advice and the call that issues it, as [`read_range`]
/// takes them.
pub(crate) struct Advising<'a> {
    pub(crate) state: ReadAhead,
    pub(crate) advise: &'a mut dyn FnMut(crate::fadvise::WillNeedExtent),
}

/// Whether an `fstat` result is a regular file.
fn is_regular(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFREG
}

/// How a filesystem's own `copy_file_range` treats a copy within it.
#[cfg(target_os = "linux")]
enum CopyRoute {
    /// Splices through the page cache: advice serves it.
    Splices,
    /// May clone ranges whose starts sit on `block` on both sides, reading
    /// nothing, and splices otherwise.
    MayClone { block: u64 },
}

/// The copy route of the filesystem holding `fd`, by its type: only the
/// local filesystems known to copy through the page cache, the rest (remote,
/// stacked, unknown, or a failed `fstatfs`) `None`. A heuristic for ordinary
/// buffered mounts: a DAX mount of ext4 or xfs bypasses the page cache.
#[cfg(target_os = "linux")]
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::unnecessary_cast
)]
fn copy_route(fd: RawFd) -> Option<CopyRoute> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // Safety: `stat` is a valid out pointer for one `struct statfs`.
    if unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // Safety: `fstatfs` returned 0, so it initialised `stat`.
    let stat = unsafe { stat.assume_init() };
    // `f_type` and the magics differ in signedness between C libraries.
    let kind = stat.f_type as u64;
    // `f_bsize` is signed on glibc and unsigned on musl.
    #[allow(clippy::useless_conversion)]
    let block = u64::try_from(stat.f_bsize).ok().filter(|&b| b > 0);
    if kind == libc::EXT4_SUPER_MAGIC as u64 || kind == libc::TMPFS_MAGIC as u64 {
        Some(CopyRoute::Splices)
    } else if kind == libc::XFS_SUPER_MAGIC as u64 || kind == libc::BTRFS_SUPER_MAGIC as u64 {
        Some(CopyRoute::MayClone { block: block? })
    } else {
        None
    }
}

/// Where [`read_range`] puts the bytes it reads.
///
/// The division of checks: [`read_range`] enforces the reservation protocol
/// (it refuses an empty or oversized reservation before reading, and only
/// ever reports a fill no larger than the reservation it just got); an
/// implementation that hands out memory it does not own as a slice (the
/// io_uring writer's registered buffers) still bounds-checks `filled`
/// against its own capacity, so a protocol slip cannot corrupt state that
/// later feeds pointer arithmetic.
pub(crate) trait ReadSink {
    /// Writable space for the next read: between 1 and `want` bytes
    /// (`want` is never zero).
    fn space(&mut self, want: usize) -> Result<&mut [u8]>;
    /// The first `n` bytes of the space last returned now hold input bytes.
    fn filled(&mut self, n: usize) -> Result<()>;
}

/// Read `len` bytes of `input` at `offset` into `sink`, one positioned read
/// per reservation.
///
/// A short read is progress; a read of zero bytes inside the range is the
/// input ending early, located in the input at that offset. The sink decides
/// what happens to the bytes and when (the io_uring writer submits only full
/// buffers; nothing here flushes a partial one).
///
/// A direct input is read in aligned chunks through `scratch` (see the
/// module docs); a buffered one never touches it. A buffered read with
/// `advice` refills it before each reservation ([`ReadAhead::refill`]); a
/// direct one takes none.
pub(crate) fn read_range(
    input: &InputFile,
    mut offset: u64,
    mut len: u64,
    cancel: &crate::host::Recorder,
    sink: &mut impl ReadSink,
    scratch: &mut DirectScratch,
    mut advice: Option<Advising<'_>>,
) -> Result<()> {
    #[cfg(feature = "linux-direct-io")]
    if let Some(align) = input.direct_align() {
        return read_range_direct(input, align, offset, len, cancel, sink, scratch);
    }
    let _ = scratch;
    let file = input.file();
    let end = offset.saturating_add(len);
    while len > 0 {
        cancel.check()?;
        if let Some(Advising { state, advise }) = &mut advice {
            state.refill(offset, end, cancel, *advise)?;
        }
        let want = len_to_usize(len);
        let dst = sink.space(want)?;
        if dst.is_empty() || dst.len() > want {
            return Err(Error::internal(
                "range read sink reserved an empty or oversized buffer",
            ));
        }
        // std's `read_at` is one `pread`; the retry is the shared rule.
        let n = retry_eintr(|| file.read_at(dst, offset))
            .map_err(|err| read_error(err, input, offset))?;
        if n == 0 {
            return Err(read_error(
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "input ended inside the requested copy range",
                ),
                input,
                offset,
            ));
        }
        sink.filled(n)?;
        offset += n as u64;
        len -= n as u64;
    }
    Ok(())
}

/// [`read_range`] over a direct input of alignment `align`: whole aligned
/// chunks, each drained into the sink's reservations (see the module docs).
#[cfg(feature = "linux-direct-io")]
fn read_range_direct(
    input: &InputFile,
    align: usize,
    mut offset: u64,
    len: u64,
    cancel: &crate::host::Recorder,
    sink: &mut impl ReadSink,
    scratch: &mut DirectScratch,
) -> Result<()> {
    let overflow = |offset| {
        read_error(
            io::Error::new(io::ErrorKind::InvalidInput, "direct copy range overflows"),
            input,
            offset,
        )
    };
    let end = offset.checked_add(len).ok_or_else(|| overflow(offset))?;
    let align64 = u64::try_from(align).map_err(|_| overflow(offset))?;
    let chunk64 = u64::try_from(crate::write::IO_BUF_BYTES).map_err(|_| overflow(offset))?;
    let scratch = scratch.for_align(align);
    let file = input.file();
    while offset < end {
        cancel.check()?;
        // `align` is a power of two (`AlignedScratch::new` refuses anything
        // else), so the mask rounds down to the aligned offset the chunk's
        // read starts at.
        let aligned = offset & !(align64 - 1);
        let chunk_end = aligned.checked_add(chunk64).map_or(end, |b| b.min(end));
        if chunk_end <= offset {
            return Err(Error::internal(
                "direct copy chunk ends before it starts (alignment above the I/O buffer)",
            ));
        }
        // At most one I/O buffer, so it fits a usize.
        let chunk_len = usize::try_from(chunk_end - offset).map_err(|_| overflow(offset))?;
        let bytes = read_aligned_in(chunk_len, offset, scratch, |dst, at| file.read_at(dst, at))
            .map_err(|err| read_error(err, input, offset))?;
        let mut done = 0;
        while done < bytes.len() {
            cancel.check()?;
            let want = bytes.len() - done;
            let dst = sink.space(want)?;
            if dst.is_empty() || dst.len() > want {
                return Err(Error::internal(
                    "range read sink reserved an empty or oversized buffer",
                ));
            }
            let n = dst.len();
            dst.copy_from_slice(&bytes[done..done + n]);
            sink.filled(n)?;
            done += n;
        }
        offset = chunk_end;
    }
    Ok(())
}

/// The userspace fallback's sink: a bounce buffer written to the output the
/// way the kernel copy would have.
struct Bounce<'a> {
    buf: Vec<u8>,
    out: CopyOut<'a>,
}

impl ReadSink for Bounce<'_> {
    fn space(&mut self, want: usize) -> Result<&mut [u8]> {
        let n = self.buf.len().min(want);
        Ok(&mut self.buf[..n])
    }

    fn filled(&mut self, n: usize) -> Result<()> {
        let bytes = self.buf.get(..n).ok_or_else(|| {
            Error::internal("range read filled more than the bounce buffer holds")
        })?;
        // Both retry `Interrupted` themselves, which is the shared rule.
        match &mut self.out {
            CopyOut::Cursor(file) => file.write_all(bytes)?,
            CopyOut::At(file, at) => {
                file.write_all_at(bytes, *at)?;
                *at += n as u64;
            }
        }
        Ok(())
    }
}

/// Userspace fallback when the kernel refuses the copy: [`read_range`] into
/// a bounce buffer that writes `out` at its cursor or its explicit offset,
/// as the kernel copy would have. An `At` fallback is as safe under
/// concurrent pool workers as the kernel copy it replaces. `advice` reads a
/// buffered input ahead (see [`CopyAhead`]).
fn copy_range_fallback(
    input: &InputFile,
    out: CopyOut<'_>,
    offset: u64,
    len: u64,
    cancel: &crate::host::Recorder,
    advice: Option<Advising<'_>>,
) -> Result<()> {
    let mut sink = Bounce {
        buf: vec![0u8; crate::write::IO_BUF_BYTES],
        out,
    };
    read_range(
        input,
        offset,
        len,
        cancel,
        &mut sink,
        &mut DirectScratch::default(),
        advice,
    )
}

/// A failed read of `input` at `offset` during a range copy.
#[cold]
pub(crate) fn read_error(err: io::Error, input: &InputFile, offset: u64) -> Error {
    Error::from(err).locate(Location::at_offset(input.path(), offset))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use std::collections::VecDeque;
    use std::path::Path;
    #[cfg(target_os = "linux")]
    use std::sync::atomic::Ordering::Relaxed;

    // The fake-kernel tests below drive `copy_range_with`, the Linux loop;
    // the read loop, the bounce guards and `retry_eintr` are tested on every
    // platform.

    /// One scripted answer from a fake `copy_file_range`.
    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug)]
    enum Step {
        /// Copy up to this many bytes for real, like the kernel would.
        Copy(usize),
        /// Fail with this errno, copying nothing.
        Errno(i32),
    }

    /// An input of `len` patterned bytes in `dir`.
    fn patterned_input(dir: &Path, len: usize) -> (InputFile, Vec<u8>) {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
        let path = dir.join("in.bin");
        std::fs::write(&path, &bytes).unwrap();
        (InputFile::open(&path).unwrap(), bytes)
    }

    /// Run the production [`copy_range`] loop against `script`, copying
    /// `offset..offset + len` of a fresh input into a fresh output that
    /// already holds `out_at` bytes of 0xAA. `explicit` copies with
    /// [`CopyOut::At`] at `out_at`; otherwise with [`CopyOut::Cursor`] after
    /// seeking there. The fake has the kernel's effect on both offsets.
    #[cfg(target_os = "linux")]
    fn run(
        script: &[Step],
        input_len: usize,
        offset: u64,
        len: u64,
        out_at: u64,
        explicit: bool,
    ) -> (Result<()>, Vec<u8>, Vec<u8>, usize) {
        let invocation = crate::host::Call::detached();
        let (result, written, bytes, asks) = run_in(
            script,
            input_len,
            offset,
            len,
            out_at,
            explicit,
            None,
            &invocation,
        );
        (result, written, bytes, asks.len())
    }

    /// One fake kernel call: the bytes it was asked for, and where the
    /// copy's `WILLNEED` advice on this thread reached when it was made
    /// (the end of the furthest advised range, or 0 for none).
    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug)]
    struct Ask {
        asked: usize,
        advised_to: u64,
    }

    /// [`run`] under `invocation`, whose counters the copy records into,
    /// with read-ahead `ahead`; returns every call the fake saw.
    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn run_in(
        script: &[Step],
        input_len: usize,
        offset: u64,
        len: u64,
        out_at: u64,
        explicit: bool,
        ahead: Option<Ahead>,
        invocation: &crate::host::Recorder,
    ) -> (Result<()>, Vec<u8>, Vec<u8>, Vec<Ask>) {
        use std::io::{Seek as _, SeekFrom};
        let dir = crate::path_guard::tests::scratch();
        let (input, bytes) = patterned_input(dir.path(), input_len);
        let out_path = dir.path().join("out.bin");
        std::fs::write(&out_path, vec![0xAA; usize::try_from(out_at).unwrap()]).unwrap();
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .open(&out_path)
            .unwrap();
        if !explicit {
            out.seek(SeekFrom::Start(out_at)).unwrap();
        }
        let mut script: VecDeque<Step> = script.iter().copied().collect();
        let mut asks = Vec::new();
        let advice_from = crate::fadvise::tests::attempt_count();
        let target = if explicit {
            CopyOut::At(&out, out_at)
        } else {
            CopyOut::Cursor(&out)
        };
        let result = copy_range_with(
            &input,
            target,
            offset,
            len,
            ahead,
            invocation,
            |part| {
                crate::fadvise::will_need_extent(input.file(), part, invocation.handle());
            },
            |off_in, off_out, asked| {
                let advised_to = crate::fadvise::tests::willneed_since(advice_from)
                    .iter()
                    .map(|&(at, len)| at + len)
                    .max()
                    .unwrap_or(0);
                asks.push(Ask { asked, advised_to });
                match script.pop_front().unwrap_or(Step::Copy(usize::MAX)) {
                    Step::Errno(errno) => Err(io::Error::from_raw_os_error(errno)),
                    Step::Copy(cap) => {
                        let mut buf = vec![0u8; asked.min(cap)];
                        let src = u64::try_from(*off_in).unwrap();
                        let n = input.file().read_at(&mut buf, src).unwrap();
                        *off_in += i64::try_from(n).unwrap();
                        match off_out {
                            Some(at) => {
                                let pos = u64::try_from(*at).unwrap();
                                out.write_all_at(&buf[..n], pos).unwrap();
                                *at += i64::try_from(n).unwrap();
                            }
                            // The implicit output position, as the kernel
                            // uses it.
                            None => (&out).write_all(&buf[..n]).unwrap(),
                        }
                        Ok(n)
                    }
                }
            },
        );
        if explicit {
            // Neither the kernel copy nor the pwrite fallback may touch the
            // cursor the pool's other workers share.
            assert_eq!(
                (&out).stream_position().unwrap(),
                0,
                "an explicit-offset copy moved the output cursor"
            );
        }
        drop(out);
        let written = std::fs::read(&out_path).unwrap();
        (result, written, bytes, asks)
    }

    #[cfg(target_os = "linux")]
    fn errno_of(err: &Error) -> Option<i32> {
        match err.kind() {
            ErrorKind::Io(e) => e.raw_os_error(),
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn eintr_is_retried_and_short_copies_advance() {
        let script = [
            Step::Errno(libc::EINTR),
            Step::Copy(1000),
            Step::Errno(libc::EINTR),
            Step::Errno(libc::EINTR),
            Step::Copy(3),
        ];
        for explicit in [false, true] {
            let (result, written, bytes, calls) = run(&script, 10_000, 100, 9_000, 7, explicit);
            result.unwrap();
            assert_eq!(&written[..7], &[0xAA; 7], "explicit {explicit}");
            assert_eq!(&written[7..], &bytes[100..9_100], "explicit {explicit}");
            assert_eq!(
                calls, 6,
                "four copies or retries, then the rest in one call"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn every_refusal_errno_falls_back_on_the_first_call() {
        for explicit in [false, true] {
            for errno in [
                libc::EXDEV,
                libc::ENOSYS,
                libc::EOPNOTSUPP,
                libc::EPERM,
                libc::EINVAL,
            ] {
                let invocation = crate::host::Call::detached();
                let metrics = &invocation.metrics().writer;
                // EINTR first: the decision is on the first answer that is
                // not an interruption. The range is larger than the fallback
                // buffer, and lands after 5 bytes already in the output.
                let len = crate::write::IO_BUF_BYTES * 2 + 17;
                let script = [Step::Errno(libc::EINTR), Step::Errno(errno)];
                let (result, written, bytes, asks) = run_in(
                    &script,
                    len + 50,
                    50,
                    len as u64,
                    5,
                    explicit,
                    None,
                    &invocation,
                );
                let calls = asks.len();
                result.unwrap_or_else(|e| panic!("errno {errno}: {e}"));
                assert_eq!(&written[..5], &[0xAA; 5], "errno {errno}");
                assert_eq!(&written[5..], &bytes[50..], "errno {errno}");
                assert_eq!(calls, 2, "errno {errno}: no kernel call after the fallback");
                assert_eq!(
                    metrics.copy_range_fallback_ranges.load(Relaxed),
                    1,
                    "errno {errno}: the fallback must be counted, once"
                );
                assert_eq!(
                    metrics.copy_range_fallback_errno.load(Relaxed),
                    errno,
                    "errno {errno}: the refusing errno must be kept"
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_refusal_after_progress_is_a_hard_error() {
        for explicit in [false, true] {
            let script = [Step::Copy(10), Step::Errno(libc::EXDEV)];
            let (result, written, _, _) = run(&script, 1_000, 0, 1_000, 0, explicit);
            let err = result.unwrap_err();
            assert_eq!(errno_of(&err), Some(libc::EXDEV), "{err}");
            assert_eq!(written.len(), 10);
        }
    }

    /// A read-ahead small enough for a test file: 1,000-byte calls, advice
    /// 3,000 bytes past the chunk in hand.
    #[cfg(target_os = "linux")]
    const SMALL: Ahead = Ahead {
        chunk: 1_000,
        lead: 3_000,
    };

    /// Under read-ahead a copy between two files asks for one chunk per
    /// call, and before each call its advice covers the chunk and the lead
    /// past it, clipped to the range: cursor and explicit copies alike.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_advised_copy_asks_in_chunks_with_its_advice_ahead() {
        for explicit in [false, true] {
            let invocation = crate::host::Call::detached();
            let advice_from = crate::fadvise::tests::attempt_count();
            let (result, written, bytes, asks) = run_in(
                &[],
                10_000,
                100,
                9_000,
                7,
                explicit,
                Some(SMALL),
                &invocation,
            );
            result.unwrap();
            assert_advised_once(advice_from, 100..9_100);
            assert_eq!(&written[..7], &[0xAA; 7], "explicit {explicit}");
            assert_eq!(&written[7..], &bytes[100..9_100], "explicit {explicit}");
            assert_eq!(asks.len(), 9, "explicit {explicit}: one call per chunk");
            for (k, ask) in asks.iter().enumerate() {
                let from = 100 + 1_000 * k as u64;
                assert_eq!(ask.asked, 1_000, "explicit {explicit}, call {k}");
                assert_eq!(
                    ask.advised_to,
                    (from + 1_000 + 3_000).min(9_100),
                    "explicit {explicit}, call {k}: the chunk and the lead are advised first"
                );
            }
        }
    }

    /// The `WILLNEED` calls this thread made after `from` tile `range` in
    /// order: no gap, no byte advised twice, nothing past it.
    #[cfg(target_os = "linux")]
    fn assert_advised_once(from: usize, range: std::ops::Range<u64>) {
        let spans = crate::fadvise::tests::willneed_since(from);
        let mut at = range.start;
        for &(offset, len) in &spans {
            assert_eq!(offset, at, "a gap or a repeat in {spans:?}");
            at += len;
        }
        assert_eq!(
            at, range.end,
            "the advice ends at the range's end: {spans:?}"
        );
    }

    /// A refusal on the first call under read-ahead falls back as it does
    /// without, counted once, the data exact; what was advised before that
    /// call is exactly one chunk and the lead, and nothing after it.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_advised_copy_refused_at_once_falls_back() {
        for explicit in [false, true] {
            let invocation = crate::host::Call::detached();
            let advice_from = crate::fadvise::tests::attempt_count();
            let (result, written, bytes, asks) = run_in(
                &[Step::Errno(libc::EXDEV)],
                5_000,
                0,
                5_000,
                0,
                explicit,
                Some(SMALL),
                &invocation,
            );
            result.unwrap();
            assert_eq!(written, bytes, "explicit {explicit}");
            assert_eq!(
                asks.len(),
                1,
                "explicit {explicit}: no kernel call after it"
            );
            let frontier = SMALL.chunk + SMALL.lead;
            assert_eq!(asks[0].advised_to, frontier, "explicit {explicit}");
            assert_advised_once(advice_from, 0..frontier);
            let metrics = &invocation.metrics().writer;
            assert_eq!(metrics.copy_range_fallback_ranges.load(Relaxed), 1);
        }
    }

    /// After a refused first call on a range longer than the first advice
    /// window, the userspace copy continues the kernel copy's advice from
    /// where it stopped (never from the range's start again) and keeps it
    /// moving through the range. The lead exceeds the bounce copy's
    /// reservation, so the reader never passes the frontier and the advice
    /// stays contiguous.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_fallback_continues_the_kernel_copys_advice() {
        let ahead = Ahead {
            chunk: 128 * 1024,
            lead: 2 * crate::write::IO_BUF_BYTES as u64,
        };
        let len = 8 * crate::write::IO_BUF_BYTES;
        let frontier = ahead.chunk + ahead.lead;
        let invocation = crate::host::Call::detached();
        let advice_from = crate::fadvise::tests::attempt_count();
        let (result, written, bytes, asks) = run_in(
            &[Step::Errno(libc::EXDEV)],
            len,
            0,
            len as u64,
            0,
            true,
            Some(ahead),
            &invocation,
        );
        result.unwrap();
        assert_eq!(written, bytes);
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].advised_to, frontier, "the kernel copy's frontier");
        let spans = crate::fadvise::tests::willneed_since(advice_from);
        let mut at = 0;
        for &(offset, span) in &spans {
            assert_eq!(offset, at, "a gap or a restart in {spans:?}");
            at += span;
        }
        assert!(
            spans.iter().any(|&(offset, _)| offset == frontier),
            "the fallback's first advice starts at the frontier: {spans:?}"
        );
        assert!(
            at > frontier && at <= len as u64,
            "the fallback moved the advice on: {spans:?}"
        );
    }

    /// A reader of small reservations refills its advice in chunk batches,
    /// not per reservation: the first window whole, then a batch each time
    /// the frontier falls a chunk behind, and the range's tail at the end,
    /// tiling the range once.
    #[test]
    fn a_reader_refills_its_advice_a_chunk_at_a_time() {
        let dir = crate::path_guard::tests::scratch();
        let (input, bytes) = patterned_input(dir.path(), 100_000);
        let ahead = Ahead {
            chunk: 8_000,
            lead: 24_000,
        };
        let invocation = crate::host::Call::detached();
        let mut batches: Vec<(u64, u64)> = Vec::new();
        let mut advise = |part: crate::fadvise::WillNeedExtent| {
            let at = batches.last().map_or(0, |&(at, len)| at + len);
            batches.push((at, part.len()));
        };
        let Some(state) = ReadAhead::for_reads(&input, 0, 100_000, ahead) else {
            // Off Linux there is no advice to drive.
            return;
        };
        let mut sink = Scripted {
            sizes: VecDeque::from(vec![1_000; 100]),
            buf: Vec::new(),
            got: Vec::new(),
        };
        read_range(
            &input,
            0,
            100_000,
            &invocation,
            &mut sink,
            &mut DirectScratch::default(),
            Some(Advising {
                state,
                advise: &mut advise,
            }),
        )
        .unwrap();
        assert_eq!(sink.got, bytes);
        let total: u64 = batches.iter().map(|&(_, len)| len).sum();
        assert_eq!(
            total, 100_000,
            "the advice covers the range once: {batches:?}"
        );
        assert!(
            batches.iter().all(|&(_, len)| len <= ahead.chunk),
            "{batches:?}"
        );
        assert!(
            batches.len() < 20,
            "refilled per chunk, not per reservation: {batches:?}"
        );
    }

    /// The production loop under the tuned read-ahead, between two real
    /// files over more than two chunks: the bytes are exact and the advice
    /// tiles the range once, whichever transport ran. Where the scratch
    /// filesystem or a sandbox refuses the kernel copy, the fallback copies
    /// it, and the kept errno must be one of the refusals.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_tuned_advised_copy_crosses_chunks_in_the_kernel() {
        let chunk = usize::try_from(crate::tunables::COPY_AHEAD_CHUNK_BYTES).unwrap();
        let dir = crate::path_guard::tests::scratch();
        let (input, bytes) = patterned_input(dir.path(), 2 * chunk + 12_345);
        let out_path = dir.path().join("out.bin");
        let out = std::fs::File::create(&out_path).unwrap();
        let invocation = crate::host::Call::detached();
        let advice_from = crate::fadvise::tests::attempt_count();
        let len = (bytes.len() - 77) as u64;
        copy_range(
            &input,
            CopyOut::Cursor(&out),
            77,
            len,
            CopyAhead::lead(crate::tunables::COPY_AHEAD_BYTES),
            &invocation,
        )
        .unwrap();
        drop(out);
        let metrics = &invocation.metrics().writer;
        if metrics.copy_range_fallback_ranges.load(Relaxed) > 0 {
            let errno = metrics.copy_range_fallback_errno.load(Relaxed);
            assert!(refusal_name(errno).is_some(), "errno {errno}");
        }
        assert_eq!(std::fs::read(&out_path).unwrap(), bytes[77..]);
        assert_advised_once(advice_from, 77..77 + len);
    }

    /// A span the kernel's offsets cannot express keeps the whole-range
    /// request, which the kernel refuses before moving a byte, and advises
    /// nothing: on the source side, the explicit destination side and the
    /// cursor side, each case failing exactly one of the checks.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unrepresentable_span_is_asked_whole_and_unadvised() {
        use std::io::{Seek as _, SeekFrom};
        let len = i64::MAX.cast_unsigned();
        for (case, start, out_at, explicit) in [
            ("source", 1, 0, true),
            ("explicit destination", 0, 1, true),
            ("cursor", 0, 1, false),
        ] {
            let dir = crate::path_guard::tests::scratch();
            let (input, _) = patterned_input(dir.path(), 10_000);
            let mut out = std::fs::File::create(dir.path().join("out.bin")).unwrap();
            out.seek(SeekFrom::Start(out_at)).unwrap();
            let target = if explicit {
                CopyOut::At(&out, out_at)
            } else {
                CopyOut::Cursor(&out)
            };
            let (mut advised, mut asked) = (0, Vec::new());
            let err = copy_range_with(
                &input,
                target,
                start,
                len,
                Some(SMALL),
                &crate::host::Call::detached(),
                |_| advised += 1,
                |_, _, n| {
                    asked.push(n);
                    Err(io::Error::from_raw_os_error(libc::EIO))
                },
            )
            .unwrap_err();
            assert_eq!(errno_of(&err), Some(libc::EIO), "{case}: {err}");
            assert_eq!(asked, [len_to_usize(len)], "{case}: one whole request");
            assert_eq!(advised, 0, "{case}: no advice");
        }
    }

    /// The token is checked between advice batches: tripped in the first of
    /// the four initial batches, no further batch is issued and the kernel
    /// is never asked.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_cancellation_during_the_first_advice_batch_stops_the_advice() {
        let (batches, calls, err) = cancel_in_batch(1);
        assert!(matches!(err.kind(), ErrorKind::Cancelled), "{err}");
        assert_eq!(batches.len(), 1);
        assert_eq!(calls, 0);
    }

    /// And once more after the advice: tripped in the last initial batch,
    /// every batch has run to the first call's frontier, and the kernel is
    /// still never asked.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_cancellation_during_the_last_advice_batch_stops_before_the_copy() {
        let (batches, calls, err) = cancel_in_batch(4);
        assert!(matches!(err.kind(), ErrorKind::Cancelled), "{err}");
        assert_eq!(batches.len(), 4);
        assert_eq!(
            batches.iter().sum::<u64>(),
            SMALL.chunk + SMALL.lead,
            "the advice reached the first call's frontier"
        );
        assert_eq!(calls, 0);
    }

    /// Copy 9,000 bytes under [`SMALL`], cancelling inside advice batch
    /// `at` (counted from 1): the batch lengths issued, the kernel calls
    /// made, and the error.
    #[cfg(target_os = "linux")]
    fn cancel_in_batch(at: usize) -> (Vec<u64>, usize, Error) {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = patterned_input(dir.path(), 10_000);
        let out = std::fs::File::create(dir.path().join("out.bin")).unwrap();
        let invocation = crate::host::Call::detached();
        let (mut batches, mut calls) = (Vec::new(), 0);
        let err = copy_range_with(
            &input,
            CopyOut::At(&out, 0),
            0,
            9_000,
            Some(SMALL),
            &invocation,
            |part| {
                batches.push(part.len());
                if batches.len() == at {
                    invocation.handle().cancel();
                }
            },
            |_, _, n| {
                calls += 1;
                Ok(n)
            },
        )
        .unwrap_err();
        (batches, calls, err)
    }

    /// A short call under read-ahead is progress: the next call asks for at
    /// most one chunk from where the copy stopped.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_advised_short_copy_resumes_within_one_chunk() {
        let invocation = crate::host::Call::detached();
        let (result, written, bytes, asks) = run_in(
            &[Step::Copy(300), Step::Errno(libc::EINTR)],
            5_000,
            0,
            2_500,
            0,
            true,
            Some(SMALL),
            &invocation,
        );
        result.unwrap();
        assert_eq!(written, bytes[..2_500]);
        let asked: Vec<usize> = asks.iter().map(|ask| ask.asked).collect();
        assert_eq!(asked, [1_000, 1_000, 1_000, 1_000, 200]);
    }

    /// A refusal on a later chunk comes after progress, so it stays a hard
    /// error: the transport never switches inside a range.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_refusal_after_the_first_chunk_is_a_hard_error() {
        for explicit in [false, true] {
            let invocation = crate::host::Call::detached();
            let (result, written, _, asks) = run_in(
                &[Step::Copy(usize::MAX), Step::Errno(libc::EXDEV)],
                5_000,
                0,
                5_000,
                0,
                explicit,
                Some(SMALL),
                &invocation,
            );
            let err = result.unwrap_err();
            assert_eq!(errno_of(&err), Some(libc::EXDEV), "{err}");
            assert_eq!(written.len(), 1_000, "explicit {explicit}");
            assert_eq!(asks.len(), 2, "explicit {explicit}");
            let metrics = &invocation.metrics().writer;
            assert_eq!(metrics.copy_range_fallback_ranges.load(Relaxed), 0);
        }
    }

    /// A copy whose two descriptors are one file keeps the single
    /// whole-range request and advises nothing, read-ahead or not: chunking
    /// it would narrow the kernel's overlap check to one call.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_same_file_copy_keeps_one_whole_range_request() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = patterned_input(dir.path(), 10_000);
        let same = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("in.bin"))
            .unwrap();
        let (mut advised, mut asked) = (0, Vec::new());
        copy_range_with(
            &input,
            CopyOut::At(&same, 6_000),
            0,
            3_000,
            Some(SMALL),
            &crate::host::Call::detached(),
            |_| advised += 1,
            |off_in, off_out, n| {
                // Moves nothing for real: the request shape is the claim.
                asked.push(n);
                *off_in += i64::try_from(n).unwrap();
                if let Some(at) = off_out {
                    *at += i64::try_from(n).unwrap();
                }
                Ok(n)
            },
        )
        .unwrap();
        assert_eq!(asked, [3_000]);
        assert_eq!(advised, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn other_errnos_are_hard_errors() {
        for errno in [libc::EBADF, libc::EIO, libc::EFBIG, libc::EOVERFLOW] {
            let (result, written, _, _) = run(&[Step::Errno(errno)], 1_000, 0, 1_000, 0, false);
            let err = result.unwrap_err();
            assert_eq!(errno_of(&err), Some(errno), "{err}");
            assert!(written.is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_zero_copy_is_end_of_file() {
        let (result, _, _, _) = run(&[Step::Copy(0)], 1_000, 0, 1_000, 0, true);
        let err = result.unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof),
            "{err}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fallback_past_the_end_of_input_is_end_of_file() {
        // The index claims more bytes than the input has: the fallback reads
        // what there is, then reports the truncation.
        let (result, written, bytes, _) =
            run(&[Step::Errno(libc::EXDEV)], 1_000, 0, 5_000, 0, false);
        let err = result.unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof),
            "{err}"
        );
        assert_eq!(written, bytes);
    }

    /// A sink that reserves a scripted number of bytes per read and records
    /// what it was given.
    struct Scripted {
        sizes: VecDeque<usize>,
        buf: Vec<u8>,
        got: Vec<u8>,
    }

    impl ReadSink for Scripted {
        fn space(&mut self, want: usize) -> Result<&mut [u8]> {
            let n = self.sizes.pop_front().unwrap_or(want);
            self.buf.resize(n, 0);
            Ok(&mut self.buf[..n])
        }
        fn filled(&mut self, n: usize) -> Result<()> {
            self.got.extend_from_slice(&self.buf[..n]);
            Ok(())
        }
    }

    #[test]
    fn read_range_fills_small_reservations_in_order() {
        let dir = crate::path_guard::tests::scratch();
        let (input, bytes) = patterned_input(dir.path(), 1_000);
        let mut sink = Scripted {
            sizes: VecDeque::from([1, 7, 300]),
            buf: Vec::new(),
            got: Vec::new(),
        };
        read_range(
            &input,
            10,
            900,
            &crate::host::Call::detached(),
            &mut sink,
            &mut DirectScratch::default(),
            None,
        )
        .unwrap();
        assert_eq!(sink.got, bytes[10..910]);
    }

    /// The patterned input of [`patterned_input`], opened `O_DIRECT`, or
    /// `None` (announced as a skip) where the scratch filesystem refuses it.
    /// The direct witness is the type, not a counter: only a
    /// `crate::direct_io` open gives an `InputFile` a direct alignment, and
    /// the cells consume this one, so a cell that ran read direct.
    #[cfg(feature = "linux-direct-io")]
    fn direct_patterned_input(dir: &Path, len: usize) -> Option<(InputFile, Vec<u8>)> {
        if !crate::test_support::direct_reads_supported(dir, "the whole test") {
            return None;
        }
        let (_, bytes) = patterned_input(dir, len);
        let input = InputFile::direct_for_tests(&dir.join("in.bin")).unwrap();
        assert!(input.direct_align().is_some());
        Some((input, bytes))
    }

    /// A direct input is read in whole aligned chunks that the sink drains
    /// through reservations of any size: a range from an unaligned offset,
    /// over several chunks, to an unaligned end of file arrives exactly.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_range_reads_across_chunks_into_any_reservations() {
        let dir = crate::path_guard::tests::scratch();
        let len = 3 * crate::write::IO_BUF_BYTES + 1_234;
        let Some((input, bytes)) = direct_patterned_input(dir.path(), len) else {
            return;
        };
        let mut scratch = DirectScratch::default();
        for (offset, sizes) in [
            (777_usize, vec![1, 7, 300, 4_096, 65_536]),
            (0, vec![]),
            (4_096, vec![crate::write::IO_BUF_BYTES - 1]),
        ] {
            let mut sink = Scripted {
                sizes: VecDeque::from(sizes),
                buf: Vec::new(),
                got: Vec::new(),
            };
            read_range(
                &input,
                offset as u64,
                (len - offset) as u64,
                &crate::host::Call::detached(),
                &mut sink,
                &mut scratch,
                None,
            )
            .unwrap();
            assert_eq!(sink.got, bytes[offset..], "offset {offset}");
        }
        // A range past the end fails at the input, located inside the range.
        let mut sink = Scripted {
            sizes: VecDeque::new(),
            buf: Vec::new(),
            got: Vec::new(),
        };
        let err = read_range(
            &input,
            100,
            len as u64,
            &crate::host::Call::detached(),
            &mut sink,
            &mut scratch,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof),
            "{err}"
        );
        let at = err.byte_offset().unwrap().0;
        assert!((100..len as u64).contains(&at), "located at {at}");
    }

    /// A direct range keeps the reservation refusal of the buffered loop.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_range_refuses_an_empty_or_oversized_reservation() {
        let dir = crate::path_guard::tests::scratch();
        let Some((input, _)) = direct_patterned_input(dir.path(), 100) else {
            return;
        };
        for size in [0, 51] {
            let mut sink = Scripted {
                sizes: VecDeque::from([size]),
                buf: Vec::new(),
                got: Vec::new(),
            };
            let err = read_range(
                &input,
                0,
                50,
                &crate::host::Call::detached(),
                &mut sink,
                &mut DirectScratch::default(),
                None,
            )
            .unwrap_err();
            assert!(
                matches!(err.kind(), ErrorKind::Internal { .. }),
                "size {size}: {err}"
            );
            assert!(sink.got.is_empty(), "size {size}: nothing may be passed on");
        }
    }

    /// A direct input is copied in userspace without asking the kernel, and
    /// not counted as a refused copy; the pair guard still refuses a copy
    /// into the input itself.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_input_copies_in_userspace_under_the_guard() {
        use std::sync::atomic::Ordering::Relaxed;
        let dir = crate::path_guard::tests::scratch();
        let len = 2 * crate::write::IO_BUF_BYTES + 99;
        let Some((input, bytes)) = direct_patterned_input(dir.path(), len) else {
            return;
        };
        let out_path = dir.path().join("out.bin");
        let out = std::fs::File::create(&out_path).unwrap();
        let invocation = crate::host::Call::detached();
        copy_range(
            &input,
            CopyOut::At(&out, 5),
            33,
            (len - 33) as u64,
            CopyAhead::lead(crate::tunables::COPY_AHEAD_BYTES),
            &invocation,
        )
        .unwrap();
        let written = std::fs::read(&out_path).unwrap();
        assert_eq!(&written[5..], &bytes[33..]);
        let metrics = &invocation.metrics().writer;
        assert_eq!(metrics.copy_range_fallback_ranges.load(Relaxed), 0);

        let same = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("in.bin"))
            .unwrap();
        let err = copy_range(
            &input,
            CopyOut::At(&same, 0),
            10,
            10,
            CopyAhead::lead(crate::tunables::COPY_AHEAD_BYTES),
            &invocation,
        )
        .unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Io(e) if e.kind() == io::ErrorKind::InvalidInput),
            "{err}"
        );
    }

    #[test]
    fn read_range_refuses_an_empty_or_oversized_reservation() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = patterned_input(dir.path(), 100);
        for size in [0, 51] {
            let mut sink = Scripted {
                sizes: VecDeque::from([size]),
                buf: Vec::new(),
                got: Vec::new(),
            };
            let err = read_range(
                &input,
                0,
                50,
                &crate::host::Call::detached(),
                &mut sink,
                &mut DirectScratch::default(),
                None,
            )
            .unwrap_err();
            assert!(
                matches!(err.kind(), ErrorKind::Internal { .. }),
                "size {size}: {err}"
            );
            assert!(sink.got.is_empty(), "size {size}: nothing may be read");
        }
    }

    #[test]
    fn the_guard_refuses_one_file_unrepresentable_ranges_and_append() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = patterned_input(dir.path(), 64);
        let in_fd = input.file().as_raw_fd();
        let out = std::fs::File::create(dir.path().join("out.bin")).unwrap();
        let out_fd = out.as_raw_fd();

        assert!(bounce_safe(in_fd, out_fd, 0, None, 64));
        assert!(bounce_safe(in_fd, out_fd, 0, Some(8), 64));
        // The same file on both ends.
        let again = std::fs::File::open(input.path()).unwrap();
        assert!(!bounce_safe(in_fd, again.as_raw_fd(), 0, None, 64));
        // Ranges the syscall cannot represent.
        let max = i64::MAX.cast_unsigned();
        assert!(!bounce_safe(in_fd, out_fd, max, None, 1));
        assert!(!bounce_safe(in_fd, out_fd, u64::MAX, None, 1));
        assert!(!bounce_safe(in_fd, out_fd, 0, Some(max), 1));
        assert!(bounce_safe(in_fd, out_fd, max - 1, None, 1));
        // An appending output.
        let appending = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("out.bin"))
            .unwrap();
        assert!(!bounce_safe(in_fd, appending.as_raw_fd(), 0, None, 64));
        // A closed descriptor fails closed.
        assert!(!bounce_safe(in_fd, -1, 0, None, 64));
    }

    /// The kernel refusal is the errno set and the bounce guards together.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_kernel_refusal_needs_both_the_errno_and_the_guards() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = patterned_input(dir.path(), 64);
        let in_fd = input.file().as_raw_fd();
        let out = std::fs::File::create(dir.path().join("out.bin")).unwrap();
        let out_fd = out.as_raw_fd();
        let einval = io::Error::from_raw_os_error(libc::EINVAL);
        let enosys = io::Error::from_raw_os_error(libc::ENOSYS);

        assert!(kernel_copy_refused(&einval, in_fd, out_fd, 0, None, 64));
        assert!(kernel_copy_refused(&enosys, in_fd, out_fd, 0, Some(8), 64));
        // The guards hold whatever the errno.
        let again = std::fs::File::open(input.path()).unwrap();
        assert!(!kernel_copy_refused(
            &enosys,
            in_fd,
            again.as_raw_fd(),
            0,
            None,
            64
        ));
        // Errnos outside the set.
        let ebadf = io::Error::from_raw_os_error(libc::EBADF);
        assert!(!kernel_copy_refused(&ebadf, in_fd, out_fd, 0, None, 64));
    }

    #[test]
    fn retry_eintr_returns_short_counts_and_other_errors() {
        let mut answers = VecDeque::from([
            Err(io::Error::from_raw_os_error(libc::EINTR)),
            Ok(3),
            Err(io::Error::from_raw_os_error(libc::EIO)),
        ]);
        let mut next = || answers.pop_front().unwrap();
        assert_eq!(retry_eintr(&mut next).unwrap(), 3);
        assert_eq!(
            retry_eintr(&mut next).unwrap_err().raw_os_error(),
            Some(libc::EIO)
        );
    }
}
