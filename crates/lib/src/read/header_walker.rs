//! Pread-only blob header walker.
//!
//! Walks a PBF file's blob headers by `pread`, skipping data bytes without
//! needing them: a probe of the length prefix and header per blob
//! (`PreadSource`). The file is opened with `posix_fadvise(RANDOM)` so the
//! kernel does not speculatively prefetch the blob bodies that the header
//! walk skips over; header helpers on threads of their own read the
//! headers ahead of the walk (`HeaderWalker::with_header_helpers_when`). A
//! walk honouring `--direct-io` opens it `O_DIRECT` instead
//! (`HeaderWalker::open_direct`), reads aligned spans that bypass the page
//! cache, has no helpers, and on files of small frames reads a window of
//! several frames per read.
//!
//! # When to use
//!
//! - Command paths that walk headers to build a per-blob plan and then
//!   selectively read a subset of blob bodies (e.g. `getid` include mode,
//!   the `scan::classify` schedule builders).
//! - Callers that want to pread each blob's body on a worker thread via
//!   the shared `Arc<File>` rather than a single-threaded sequential
//!   reader.
//!
//! A buffered walk does not warm the bodies it passes over. A caller that
//! walks and then reads most bodies itself either advises its own reads or
//! is granted read-ahead (`HeaderWalker::reading_bodies_ahead`, today only
//! `sort` and `cat --dedupe` pass 1).
//!
//! # When not to use
//!
//! - Sequential streaming reads that need every blob's body in order.
//!   The `BlobReader` + buffered `FileReader` path is the right choice
//!   there; its 256 KB buffer and `fadvise(SEQUENTIAL)` let the kernel
//!   keep a pipeline of blob bodies in flight.

use std::path::Path;
use std::sync::Arc;

use crate::blob::BlobKind;
use crate::blob_meta::BlobIndex;
use crate::error::Result;
use crate::frame::Frames;
use crate::tunables::{
    HEADER_PROBE_SIZE, HEADER_WALK_PREFETCH_BYTES, HEADER_WINDOW_DENSE_FRAME_BYTES,
    HEADER_WINDOW_SAMPLE_FRAMES, HEADER_WINDOW_SIZE, HEADER_WINDOW_STREAK,
};

/// Per-blob metadata produced by [`HeaderWalker::next_header`].
pub(crate) struct BlobHeaderMeta {
    pub blob_type: BlobKind,
    /// Byte offset of the blob frame in the file (start of the 4-byte
    /// length prefix). Callers that want to `pread` the full frame for
    /// raw passthrough use `(frame_start, frame_size)`.
    pub frame_start: u64,
    /// 0-based index of this blob in the file. The walker owns provenance:
    /// work items built from this meta carry `(blob_index, frame_start)` so
    /// a worker that decodes the blob away from the walker can locate its
    /// errors truthfully.
    pub blob_index: u64,
    /// Byte offset in the file where the blob's Blob protobuf starts
    /// (i.e. the data payload after the 4-byte length prefix + header).
    pub data_offset: u64,
    /// Length of the blob's data payload in bytes.
    pub data_size: usize,
    /// Parsed indexdata, if the blob carried any.
    pub index: Option<BlobIndex>,
    /// Raw tagdata bytes from the BlobHeader, if present. Callers that
    /// need per-blob tag-index filtering (e.g. `tags-filter`'s two-pass
    /// schedule scans) deserialise these into a `TagIndex` on demand.
    pub tagdata: Option<Box<[u8]>>,
    /// Total frame size: 4 + header_len + data_size.
    pub frame_size: usize,
}

/// How a walk reads its file by position: exactly `buf.len()` bytes at
/// `offset`, `UnexpectedEof` when the file ends first. A plain [`File`]
/// (buffered, through the page cache) or, with `linux-direct-io`, a
/// [`DirectPositional`] (`O_DIRECT`, aligned reads that bypass it).
///
/// [`File`]: std::fs::File
/// [`DirectPositional`]: crate::read::direct_positional::DirectPositional
pub(crate) trait Positional {
    /// Whether a walk over this transport reads [`HEADER_WINDOW_SIZE`]
    /// windows on dense frames ([`PreadSource`]). Only a transport whose
    /// walks have no other way to resolve more than one header per device
    /// latency: the buffered one's walks run beside header helpers
    /// ([`HeaderWalker::with_header_helpers_when`]), which read ahead without
    /// reading the payloads between headers.
    const WINDOWS: bool;

    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()>;

    /// Read into `buf` at `offset` only what can be delivered without
    /// waiting on the device. Evidence about residency, never about the
    /// file: a miss says nothing about EOF or errors, which the exact read
    /// that follows decides. Asked only by a walk granted read-ahead
    /// ([`HeaderWalker::reading_bodies_ahead`]); a transport that cannot tell
    /// says so.
    fn read_cached(&self, _buf: &mut [u8], _offset: u64) -> Cached {
        Cached::Unsupported
    }

    /// Advise that `len` (nonzero) bytes at `offset` will be read soon.
    /// Optional: whatever it does, the exact reads that follow decide every
    /// byte, EOF and error. Returns the bytes advised, a prefix from
    /// `offset` (0 when no advice was issued), as `fadvise::will_need`.
    fn will_need(&self, _offset: u64, _len: u64, _invocation: &crate::host::Invocation) -> u64 {
        0
    }

    /// Read up to `buf.len()` bytes at `offset`, stopping short only where
    /// the file ends, and return how many: what a probing walk asks at a
    /// tail the captured size calls too short for a frame, so the end is
    /// observed by reading, as a stream observes it.
    fn read_upto(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        // Exact reads, longest first: a tail is at most a length prefix.
        for len in (1..=buf.len()).rev() {
            match self.pread_exact(&mut buf[..len], offset) {
                Ok(()) => return Ok(len),
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
                Err(e) => return Err(e),
            }
        }
        Ok(0)
    }

    /// Read exactly `len` bytes at `offset` into `buf` and return them, in
    /// the transport's own way: a buffered source preads into the plain
    /// buffer; a direct one reads through `buf`'s aligned scratch and lends
    /// the bytes from there, with no copy out.
    fn read_into<'b>(
        &self,
        buf: &'b mut crate::read::read_buf::ReadBuf,
        offset: u64,
        len: usize,
    ) -> std::io::Result<&'b [u8]> {
        buf.read_exact_at(self, offset, len)
    }
}

/// A transport whose reads go through the page cache, which can tell
/// residency and take advice: the only kind a walk may be granted read-ahead
/// on ([`HeaderWalker::reading_bodies_ahead`]). An `O_DIRECT` transport is not
/// one: under the grant it would answer every cache-only read `Unsupported`,
/// and its walk would never read a window again.
pub(crate) trait PageCached: Positional {}

impl PageCached for std::fs::File {}

/// What [`Positional::read_cached`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cached {
    /// The first `n` (at least one) bytes were delivered.
    Hit(usize),
    /// Nothing could be delivered without waiting: not resident, in flight,
    /// contended, or a zero count (which inside the extent is not EOF).
    Miss,
    /// The transport cannot tell: no residency evidence will ever come.
    Unsupported,
}

impl Positional for std::fs::File {
    /// Header helpers read ahead of a buffered walk instead: a window reads
    /// the payloads between the headers it resolves. A walk granted
    /// read-ahead reads them ([`HeaderWalker::reading_bodies_ahead`]).
    const WINDOWS: bool = false;

    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt as _;
        self.read_exact_at(buf, offset)
    }

    /// `preadv2(RWF_NOWAIT)`: a buffered read that returns `EAGAIN` rather
    /// than wait for the device.
    #[cfg(target_os = "linux")]
    fn read_cached(&self, buf: &mut [u8], offset: u64) -> Cached {
        use std::os::unix::io::AsRawFd as _;
        let Ok(offset) = libc::off_t::try_from(offset) else {
            return Cached::Miss;
        };
        let iov = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        // The crate's one `preadv2`.
        #[allow(clippy::disallowed_methods)]
        // Safety: the iovec covers `buf`, which the borrow keeps alive and
        // exclusive for the call, as the borrow of `self` keeps the
        // descriptor open.
        let n = unsafe {
            libc::preadv2(
                self.as_raw_fd(),
                &raw const iov,
                1,
                offset,
                libc::RWF_NOWAIT,
            )
        };
        match usize::try_from(n) {
            Ok(0) => Cached::Miss,
            Ok(n) => Cached::Hit(n.min(buf.len())),
            Err(_) => match std::io::Error::last_os_error().raw_os_error() {
                // No RWF_NOWAIT for buffered reads on this kernel or
                // filesystem, or no preadv2 at all.
                Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL) => Cached::Unsupported,
                _ => Cached::Miss,
            },
        }
    }

    fn will_need(&self, offset: u64, len: u64, invocation: &crate::host::Invocation) -> u64 {
        crate::fadvise::will_need(self, offset, len, invocation)
    }

    fn read_upto(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        use std::os::unix::fs::FileExt as _;
        let mut got = 0;
        while got < buf.len() {
            match self.read_at(&mut buf[got..], offset + got as u64) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(got)
    }
}

#[cfg(feature = "linux-direct-io")]
impl Positional for crate::read::direct_positional::DirectPositional {
    /// An `O_DIRECT` walk has no helpers, and every read waits on the device
    /// (none comes from the page cache), so windows are its one way past one
    /// header per latency on dense frames.
    const WINDOWS: bool = true;

    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        self.read_exact_at(buf, offset)
    }

    /// Payload reads go through the caller's own aligned scratch and are
    /// lent from it, not copied out of this source's probe scratch.
    fn read_into<'b>(
        &self,
        buf: &'b mut crate::read::read_buf::ReadBuf,
        offset: u64,
        len: usize,
    ) -> std::io::Result<&'b [u8]> {
        buf.read_direct_at(self.file(), self.align(), offset, len)
    }
}

/// The walker's byte source: `pread` at the walk's position on the shared
/// file, bounded by the size captured at open.
///
/// When the walk reaches a position outside its current read, a refill reads
/// at that position ([`Self::refill`]): a [`HEADER_PROBE_SIZE`] probe
/// covering the length prefix and (in the common case) the whole header, or,
/// on a transport that reads windows ([`Positional::WINDOWS`]) over dense
/// frames, a [`HEADER_WINDOW_SIZE`] window covering many frames. A window
/// persists across payload skips: a frame whose prefix and header lie inside
/// it costs no syscall.
///
/// Why windows, and why only there: the walk is a dependency chain - frame
/// N+1's offset comes from frame N's header - so no number of in-flight exact
/// probes could overlap it, and on a cold cache each probe is one device
/// latency with nothing else in flight. A buffered walk resolves more than
/// one header per latency through its header helpers
/// ([`HeaderWalker::with_header_helpers_when`]), which leave the payloads
/// between headers unread; its windows, and the `WILLNEED` advice that once
/// deepened them, read those payloads too, and measured slower beside the
/// helpers (`reference/performance/read-pipeline.md`, "Header windows off
/// beside the helpers"). An `O_DIRECT` walk has no helpers and keeps them,
/// under two gates:
///
/// - Density: only while the mean of the last [`HEADER_WINDOW_SAMPLE_FRAMES`]
///   completed frames is below [`HEADER_WINDOW_DENSE_FRAME_BYTES`]. On sparse
///   files (the planet dump) a window holds about one header. The first
///   completed frame (the OSMHeader) does not count, and until one data
///   frame has completed the walk probes.
/// - A streak: only after [`HEADER_WINDOW_STREAK`] dense refills in a
///   row does a refill read a window rather than a probe.
///
/// A buffered walk granted read-ahead ([`HeaderWalker::reading_bodies_ahead`],
/// for an operation that reads most of the bodies the walk passes over later)
/// reads windows too, as every buffered walk did before its helpers, under a
/// residency gate and with prefetch:
///
/// - Residency: a dense refill first tries a cache-only read
///   ([`Positional::read_cached`]); a hit is the window, at no I/O. Only
///   after [`HEADER_WINDOW_STREAK`] dense refills in a row have missed does
///   an exact refill read a window rather than a probe. Without this a walk
///   over headers an earlier walk left cached, bodies not, read the bodies:
///   europe `check --refs` measured 0.27 s and no disk read for its schedule
///   walk with probes, 19.8 s and 15.9 GB with density-gated windows alone
///   (`reference/performance/read-pipeline.md`). A transport that cannot tell
///   residency then reads no windows.
/// - Prefetch: a window is still one synchronous read, so windows alone walk
///   a cold file at queue depth one. A window read at or past the end of the
///   last prefetch episode opens the next: `WILLNEED` over the
///   [`HEADER_WALK_PREFETCH_BYTES`] after the window, clipped to the captured
///   extent, issued before the window's own read. Renewal needs fresh
///   evidence: when the walk crosses the end of an episode the streak
///   restarts, so misses on pages the walk's own advice put in flight never
///   open the next episode, and a region whose headers are cached ends the
///   prefetch within one episode. The exact reads decide every byte, EOF and
///   error as before.
///
/// A header past the window or probe costs one more `pread` for exactly its
/// remainder. A payload is never read on purpose: skipping it is a check of
/// its extent against the captured size.
///
/// The frame size is measured here, from positions: `fill` is only ever
/// asked for a length prefix (`FrameSource::fill`), so it marks a frame's
/// start, and the payload skip that follows marks its end.
///
/// The extent is captured at open, and bytes already read into the window are
/// retained: a file that shrank after open fails the next `pread` inside the
/// captured extent (`UnexpectedEof`, an error) rather than reading as a
/// shorter file, but headers a window already holds are served from it, and
/// there may be no next `pread` at all: a skip across a final payload cut
/// after open reaches the captured end, which is the clean tail. A file
/// changed in place during the walk is outside the truncation contract
/// (`reference/truncation-handling.md`, Stance). Only
/// a captured remainder of 0-3 bytes at a frame boundary is the clean tail,
/// and it is recognised without reading it, window or not.
///
/// The extent policy lives here for every transport `P`: a transport only
/// reads exactly the bytes it is asked for, so the direct one's aligned
/// padding can neither widen the probe past the captured size nor turn a
/// shrunk file into a clean end.
pub(crate) struct PreadSource<P = std::fs::File> {
    file: Arc<P>,
    pos: u64,
    file_size: u64,
    /// The current frame's probe: `window_len` bytes of the file read at
    /// `window_at`.
    window: Vec<u8>,
    window_at: u64,
    window_len: usize,
    /// Where the frame being walked started (set by the prefix `fill`).
    frame_start: u64,
    /// Completed frames so far, the OSMHeader included.
    frames_done: u64,
    /// Sizes of the last [`HEADER_WINDOW_SAMPLE_FRAMES`] completed data
    /// frames, a ring indexed by the data-frame count.
    recent: [u64; HEADER_WINDOW_SAMPLE_FRAMES],
    /// Consecutive dense refills; under read-ahead, consecutive dense
    /// refills whose cache-only read missed.
    dense_streak: u32,
    /// The grant of read-ahead ([`HeaderWalker::reading_bodies_ahead`]): the
    /// invocation advice failures and wait time count into. `None` for every
    /// walk not granted it.
    read_ahead: Option<crate::host::Invocation>,
    /// Under read-ahead, whether the transport can tell residency; once it
    /// says it cannot, no window is ever read.
    residency_known: bool,
    /// End of the last prefetch episode: advice was attempted (issued or
    /// not, honoured or not) for bytes up to here. Zero before the first.
    advised_to: u64,
    /// Whether the walk is inside an episode it has not yet crossed the end
    /// of.
    in_episode: bool,
    stats: WindowStats,
    /// Whether dense frames read windows: the transport's
    /// [`Positional::WINDOWS`], and never on a helper's walk (`probing_from`),
    /// whose promise is that the payloads it passes over are not fetched.
    windows: bool,
    /// Read a tail the captured size calls too short for a length prefix,
    /// rather than recognise it as the clean end without reading it: a
    /// helper's walk (`probing_from`) observes the end as a stream would.
    observed_tail: bool,
    /// A probing walk's tail read returned bytes past the captured size:
    /// the size understates the file. Observed, never erased. The probing
    /// walks are speculative and report nothing, so only the tests read it;
    /// the walk they read ahead for refuses such a file itself
    /// (`read::positional_source`).
    #[cfg_attr(not(test), allow(dead_code))]
    read_past_size: bool,
    /// Told of every completed frame, whatever its type, while helpers read
    /// ahead of this walk ([`HeaderWalker::with_header_helpers`]).
    frontier: Option<Arc<super::frontier::Frontier>>,
}

/// What a walk's refills did, emitted as counters when the walk ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowStats {
    /// Dense refills of a walk granted read-ahead served by a cache-only read.
    pub(crate) cached_hits: u64,
    /// Dense refills of such a walk whose cache-only read could not deliver.
    pub(crate) cached_misses: u64,
    /// Cache-only reads the transport refused (at most one per walk).
    pub(crate) cached_unsupported: u64,
    /// Windows read, and the bytes they asked for.
    pub(crate) windows: u64,
    pub(crate) window_bytes: u64,
    /// Prefetch episodes opened, and the bytes their `WILLNEED` calls asked
    /// for (requested, not read: the kernel may ignore advice).
    pub(crate) prefetch_episodes: u64,
    pub(crate) prefetch_bytes: u64,
}

impl<P: Positional> PreadSource<P> {
    fn new(file: Arc<P>, file_size: u64) -> Self {
        Self::at(file, file_size, 0, P::WINDOWS, false)
    }

    /// A source positioned at `pos` for a helper's walk, moved onto it
    /// mid-file (`Frames::detach` and `Frames::attach`): it only ever probes
    /// (see `windows`) and reads its tail (see `observed_tail`).
    pub(crate) fn probing_from(file: Arc<P>, file_size: u64, pos: u64) -> Self {
        Self::at(file, file_size, pos, false, true)
    }
}

impl<P> PreadSource<P> {
    fn at(file: Arc<P>, file_size: u64, pos: u64, windows: bool, observed_tail: bool) -> Self {
        Self {
            file,
            pos,
            file_size,
            window: Vec::new(),
            window_at: 0,
            window_len: 0,
            frame_start: 0,
            frames_done: 0,
            recent: [0; HEADER_WINDOW_SAMPLE_FRAMES],
            dense_streak: 0,
            read_ahead: None,
            residency_known: true,
            advised_to: 0,
            in_episode: false,
            stats: WindowStats::default(),
            windows,
            observed_tail,
            read_past_size: false,
            frontier: None,
        }
    }

    /// Whether a tail read found bytes past the captured size.
    #[cfg(test)]
    pub(crate) fn read_past_size(&self) -> bool {
        self.read_past_size
    }

    /// Record a completed frame ending at the current position.
    fn complete_frame(&mut self) {
        if self.windows && self.frames_done > 0 {
            // A data frame: frames after the first, on a walk whose window
            // policy reads the ring. The slot is below the ring length, a
            // usize.
            #[allow(clippy::cast_possible_truncation)]
            let slot = ((self.frames_done - 1) % HEADER_WINDOW_SAMPLE_FRAMES as u64) as usize;
            self.recent[slot] = self.pos.saturating_sub(self.frame_start);
        }
        self.frames_done += 1;
        if let Some(frontier) = &self.frontier {
            frontier.advance(self.pos);
        }
    }

    /// Whether recent frames are dense, on a source that reads windows:
    /// false before any data frame has completed.
    fn dense(&self) -> bool {
        if !self.windows {
            return false;
        }
        let samples = self
            .frames_done
            .saturating_sub(1)
            .min(HEADER_WINDOW_SAMPLE_FRAMES as u64);
        if samples == 0 {
            return false;
        }
        #[allow(clippy::cast_possible_truncation)]
        let total: u64 = self.recent[..samples as usize].iter().sum();
        total / samples < HEADER_WINDOW_DENSE_FRAME_BYTES
    }

    /// The bytes left in the captured extent from the current position.
    fn remaining(&self) -> u64 {
        self.file_size.saturating_sub(self.pos)
    }

    /// The window bytes from the current position on, if it lies inside the
    /// window.
    fn windowed(&self) -> &[u8] {
        match self.pos.checked_sub(self.window_at) {
            Some(skip) if skip < self.window_len as u64 => {
                // skip < window_len, a usize.
                #[allow(clippy::cast_possible_truncation)]
                let skip = skip as usize;
                &self.window[skip..self.window_len]
            }
            _ => &[],
        }
    }
}

impl<P: Positional> PreadSource<P> {
    /// Refill at the walk's position, which lies inside the captured extent:
    /// one exact read, the [`HEADER_WINDOW_SIZE`] window once
    /// [`HEADER_WINDOW_STREAK`] dense refills in a row have come (see
    /// [`Self::dense`]), else the probe. Under read-ahead a dense refill first
    /// tries a cache-only read, whose hit (any positive count) is the window,
    /// and only misses count toward the streak.
    /// `need` is how many bytes the caller still wants from the position (a
    /// retry reads exactly those).
    fn refill(&mut self, need: usize) -> std::io::Result<()> {
        let remaining = usize::try_from(self.remaining()).unwrap_or(usize::MAX);
        let mut size = remaining.min(HEADER_PROBE_SIZE);
        if self.read_ahead.is_some() {
            if self.in_episode && self.pos >= self.advised_to {
                // Past the episode: only misses in unadvised bytes count now.
                self.in_episode = false;
                self.dense_streak = 0;
            }
            if !self.dense() {
                self.dense_streak = 0;
            } else if self.residency_known {
                self.window.resize(size, 0);
                match self.file.read_cached(&mut self.window, self.pos) {
                    Cached::Hit(n) => {
                        self.stats.cached_hits += 1;
                        self.dense_streak = 0;
                        self.window_at = self.pos;
                        self.window_len = n;
                        return Ok(());
                    }
                    Cached::Miss => {
                        self.stats.cached_misses += 1;
                        self.dense_streak = self.dense_streak.saturating_add(1);
                    }
                    Cached::Unsupported => {
                        self.stats.cached_unsupported += 1;
                        self.residency_known = false;
                        self.dense_streak = 0;
                    }
                }
                if self.residency_known && self.dense_streak >= HEADER_WINDOW_STREAK {
                    size = remaining.min(HEADER_WINDOW_SIZE);
                    self.stats.windows += 1;
                    self.stats.window_bytes += size as u64;
                    if !self.in_episode {
                        // Advised before the window's own read, so the device
                        // works on the episode while the walk waits on it.
                        self.open_episode(self.pos + size as u64);
                    }
                }
            }
        } else if self.dense() {
            self.dense_streak = self.dense_streak.saturating_add(1);
            if self.dense_streak >= HEADER_WINDOW_STREAK {
                size = remaining.min(HEADER_WINDOW_SIZE);
                self.stats.windows += 1;
                self.stats.window_bytes += size as u64;
            }
        } else {
            self.dense_streak = 0;
        }
        self.window.resize(size, 0);
        if let Err(err) = self.file.pread_exact(&mut self.window, self.pos) {
            // A probe or window is an optimisation: the bytes past the length
            // prefix may belong to a payload this walk never needs, and a
            // failure there must not become an error a walk reading only the
            // prefix and header would not see (a rejected payload owes no
            // readability, `reference/truncation-handling.md`). So a failed
            // read is retried for exactly the prefix bytes still wanted, and
            // the header is then read exactly by `append`. A read that was
            // already exact reports its own error, and so does a short read:
            // the read lay inside the captured extent, so the file shrank
            // after open, which must fail the walk however few bytes it
            // needs.
            let prefix = need.min(remaining);
            if size <= prefix || err.kind() == std::io::ErrorKind::UnexpectedEof {
                return Err(err);
            }
            size = prefix;
            self.window.truncate(size);
            self.file.pread_exact(&mut self.window, self.pos)?;
        }
        self.window_at = self.pos;
        self.window_len = size;
        Ok(())
    }

    /// Advise `WILLNEED` over the episode from `start` (the end of the
    /// window being read), clipped to the captured extent: only under
    /// read-ahead.
    fn open_episode(&mut self, start: u64) {
        let Some(invocation) = &self.read_ahead else {
            return;
        };
        let end = start
            .saturating_add(HEADER_WALK_PREFETCH_BYTES)
            .min(self.file_size);
        if end <= start {
            return;
        }
        // A transport (or platform) that gives no advice advises 0 bytes: no
        // episode, so the walk's window policy stays exactly what it was.
        let issued = self.file.will_need(start, end - start, invocation);
        if issued > 0 {
            self.in_episode = true;
            self.advised_to = start + issued;
            self.stats.prefetch_episodes += 1;
            self.stats.prefetch_bytes += issued;
        }
    }
}

impl<P: Positional> crate::frame::FrameSource for PreadSource<P> {
    fn fill(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // A frame boundary: `fill` is only asked for a length prefix.
        self.frame_start = self.pos;
        if self.remaining() < buf.len() as u64 {
            if self.observed_tail {
                // A probing walk reads the tail, as a stream would: an error
                // there is the walk's, and bytes past the captured size are
                // recorded rather than taken as a frame.
                let remaining = usize::try_from(self.remaining()).unwrap_or(usize::MAX);
                let got = self.file.read_upto(buf, self.pos)?;
                if got > remaining {
                    self.read_past_size = true;
                }
                let tail = got.min(remaining);
                self.pos += tail as u64;
                return Ok(tail);
            }
            // The clean tail (or the end): not read, as the walk always did,
            // whether or not a window holds it.
            return Ok(0);
        }
        let mut filled = 0;
        while filled < buf.len() {
            if self.windowed().is_empty() {
                // The remaining extent covers the whole request, so a prefix
                // the old window ended inside is completed here, never cut
                // short.
                self.refill(buf.len() - filled)?;
            }
            let have = self.windowed();
            let n = have.len().min(buf.len() - filled);
            buf[filled..filled + n].copy_from_slice(&have[..n]);
            self.pos += n as u64;
            filled += n;
        }
        Ok(filled)
    }

    fn append(&mut self, n: usize, out: &mut Vec<u8>) -> std::io::Result<usize> {
        let take = usize::try_from(self.remaining())
            .unwrap_or(usize::MAX)
            .min(n);
        out.reserve(take);
        let have = self.windowed();
        let from_window = have.len().min(take);
        out.extend_from_slice(&have[..from_window]);
        self.pos += from_window as u64;
        let rest = take - from_window;
        if rest > 0 {
            // The part past the probe window, in one pread.
            let start = out.len();
            out.resize(start + rest, 0);
            if let Err(e) = self.file.pread_exact(&mut out[start..], self.pos) {
                out.truncate(start);
                return Err(e);
            }
            self.pos += rest as u64;
        }
        Ok(take)
    }
}

impl<P: Positional> crate::frame::FrameSkip for PreadSource<P> {
    fn skip_bytes(&mut self, n: u64) -> std::io::Result<bool> {
        // The window is kept: the next prefix may lie inside it.
        if n > self.remaining() {
            return Ok(false);
        }
        self.pos += n;
        self.complete_frame();
        Ok(true)
    }
}

/// The one unindexed-input note, `reader.filter_without_indexdata`, once per
/// invocation: what a schedule walk and a pipelined read both report when a
/// blob without indexdata defeats their selection. Each caller counts it
/// under its own counter.
pub(crate) fn emit_unindexed_filter_note(
    diagnostics: &crate::host::Diagnostics,
    invocation: &crate::host::Recorder,
) {
    crate::host::diag_once!(
        diagnostics,
        invocation,
        Note,
        "reader.filter_without_indexdata",
        "Input contains blobs without indexdata; blob type, spatial and ID-range filters cannot skip those blobs"
    );
}

/// Report, once per invocation, that a blob without indexdata defeats the
/// kind, spatial and ID-range filters, and count the report under `call`:
/// what [`HeaderWalker::observe_filter_index`] reports, for a pass that
/// meets such a filter after its walker is gone (tags-filter's phases cut
/// from the catalog its streamed pass 1 kept).
pub(crate) fn note_filter_without_indexdata(
    diagnostics: &crate::host::Diagnostics,
    call: &crate::host::Call,
) {
    emit_unindexed_filter_note(diagnostics, call);
    call.counter("schedule_filter_without_indexdata", 1);
}

/// Walks blob headers via `pread`. Call [`Self::next_header`] repeatedly
/// until it returns `None`. Use [`Self::pread_data`] to fetch a blob's
/// data payload on demand.
///
/// `P` is how the file is read ([`Positional`]): buffered by default
/// ([`Self::open`]), or `O_DIRECT` ([`Self::open_direct`]). Only a buffered
/// walker hands its file to other threads ([`Self::input`],
/// [`Self::shared_file`]): the pools that take it pread unaligned ranges,
/// which an `O_DIRECT` descriptor refuses, so a direct walker offering its
/// descriptor is a compile error rather than a run-time `EINVAL`.
pub(crate) struct HeaderWalker<P = std::fs::File> {
    /// The frame walk over the file. It owns the frame policy and locates
    /// every error it raises at the frame, naming this walker's file: a byte
    /// offset on a multi-input command does not say which input it indexes,
    /// and this walker is the preflight that most multi-input commands fail
    /// in first. A tripped cancellation token ends the walk with
    /// `ErrorKind::Cancelled`, unlocated.
    frames: Frames<PreadSource<P>>,
    diagnostics: crate::host::Diagnostics,
    reported_unindexed_filter: bool,
    file: Arc<P>,
    /// The file this walker was opened from.
    path: Arc<Path>,
    file_size: u64,
}

impl HeaderWalker {
    /// Open `source` buffered (a new open file description of it, so the
    /// advice below stays this walker's) and hint `posix_fadvise(RANDOM)` to
    /// the kernel.
    /// Errors if the file cannot be opened or metadata read.
    ///
    /// Buffered probes and payload reads go through the page cache, so the
    /// headers a walk read stay cached for a later walk of the same file
    /// (a warm walk is far cheaper than a cold one; reference/performance/read-pipeline.md
    /// records the swing). A caller honouring `--direct-io` opens the walk
    /// with [`Self::open_direct`] instead, giving that residency up.
    pub(crate) fn open<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let source = source.into();
        let path = source.path();
        // RANDOM (`InputSource::open_random_access` says why, and which
        // pools that take this description over read under it).
        let file = source.open_random_access(&host.invocation)?;
        let file_size = stat_size(&file, path)?;
        Ok(Self::over(Arc::new(file), file_size, path, host))
    }

    /// The walker's file handle and path, for the pools that pread the blobs
    /// this walk scheduled and locate their failures in this input.
    pub(crate) fn input(&self) -> crate::read::input::InputFile {
        crate::read::input::InputFile::from_parts(Arc::clone(&self.file), Arc::clone(&self.path))
    }

    /// Shared `Arc<File>` for worker threads to `pread` data bodies.
    /// Used when the walker is handed off as a plan producer and the
    /// actual body reads happen on worker threads (e.g. altw sparse's
    /// passthrough pool). Single-threaded callers ignore this.
    pub(crate) fn shared_file(&self) -> &Arc<std::fs::File> {
        &self.file
    }

    /// The seed of header helpers for this walk, its frontier attached where
    /// the walk stands: for a walk driven across the calls of a pull source,
    /// which no closure can span. The operation starts the helpers itself
    /// (`positional::speculate`) in a scope of its own on the walking thread,
    /// once the threads it requires exist, and drops their guard when it
    /// stops walking, before that scope ends. `None` when the walk already has
    /// a helper session.
    pub(crate) fn header_helper_seed(&mut self) -> Option<super::positional::Seed> {
        if self.frames.src.frontier.is_some() {
            return None;
        }
        let frontier = Arc::new(super::frontier::Frontier::new(self.frames.src.pos));
        self.frames.src.frontier = Some(Arc::clone(&frontier));
        Some(super::positional::Seed {
            file: Arc::clone(&self.file),
            size: self.file_size,
            frontier,
            direct_align: None,
            caches: Arc::default(),
        })
    }

    /// [`Self::with_header_helpers_when`] with the helpers admitted at once:
    /// for an operation that starts no thread it requires beside this walk,
    /// so a helper cannot take the place of one.
    pub(crate) fn with_header_helpers<T>(
        &mut self,
        invocation: &crate::host::Recorder,
        walk: impl FnOnce(&mut HelpedWalk<'_>) -> T,
    ) -> T {
        self.with_header_helpers_when(invocation, &Admission::opened(), walk)
    }

    /// Run `walk`, the rest of this walk or a part of it, with helpers that
    /// seek headers ahead of it (`read::positional`), started on this thread
    /// the first time the walk finds `admission` open (at the start, or after
    /// a frame it completes), and stopped and joined before this returns or
    /// unwinds. The walk never waits for the admission: until it opens, the
    /// walk reads as it would with no helpers. An operation opens it once the
    /// threads it requires exist, since a helper could otherwise take the
    /// place of one.
    ///
    /// The helpers prefetch no body whole, though their probes and their
    /// searches for a frame start can read inside one. Every helper is
    /// optional, and the walk's own reads are the same probes with or
    /// without them: with none (refused, or not yet admitted) a cold walk of
    /// dense frames waits one device latency per frame. A call inside
    /// another (the walk already has a session) starts none and leaves the
    /// outer session as it is.
    pub(crate) fn with_header_helpers_when<T>(
        &mut self,
        invocation: &crate::host::Recorder,
        admission: &Admission,
        walk: impl FnOnce(&mut HelpedWalk<'_>) -> T,
    ) -> T {
        if self.frames.src.frontier.is_some() {
            return walk(&mut HelpedWalk {
                walker: self,
                pending: None,
                helpers: None,
                owns_session: false,
                #[cfg(pbfhogg_test_hooks)]
                invocation,
                #[cfg(pbfhogg_test_hooks)]
                frames_walked: 0,
            });
        }
        // Attached before the walk moves, so the frontier is always the end
        // of the frame the walk last completed; detached by `HelpedWalk`'s
        // drop, unwinding included.
        self.frames.src.frontier = Some(Arc::new(super::frontier::Frontier::new(
            self.frames.src.pos,
        )));
        crate::threads::scope(invocation, |scope| {
            let start = |seed| {
                let no_bodies: Option<&fn(&crate::blob::WireBlobHeader) -> bool> = None;
                super::positional::speculate(scope, seed, no_bodies, invocation)
            };
            let mut helped = HelpedWalk {
                walker: self,
                pending: Some((admission, &start)),
                helpers: None,
                owns_session: true,
                #[cfg(pbfhogg_test_hooks)]
                invocation,
                #[cfg(pbfhogg_test_hooks)]
                frames_walked: 0,
            };
            helped.admit();
            walk(&mut helped)
        })
    }
}

/// Opened once an operation's required threads exist, admitting the header
/// helpers of a walk run under
/// [`HeaderWalker::with_header_helpers_when`]. Opening is final.
#[derive(Default)]
pub(crate) struct Admission(std::sync::atomic::AtomicBool);

impl Admission {
    /// One already open.
    pub(crate) fn opened() -> Self {
        Self(std::sync::atomic::AtomicBool::new(true))
    }

    /// Open it, for the run `invocation` records (hook builds ring its plan,
    /// for a test holding a walk until the admission opens).
    pub(crate) fn open(&self, invocation: &crate::host::Recorder) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
        #[cfg(pbfhogg_test_hooks)]
        invocation.faults().on_helper_admission_open();
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
    }

    fn is_open(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// How a walk with a helper session starts its helpers: the admission it
/// waits for, and the start in the session's scope.
type PendingHelpers<'a> = (
    &'a Admission,
    &'a dyn Fn(super::positional::Seed) -> super::positional::Helpers<'a>,
);

/// A walker inside a helper session ([`HeaderWalker::with_header_helpers_when`]).
/// It is the walker, with a [`Self::next_header`] that starts the helpers
/// once their admission is open; dropping it stops them.
pub(crate) struct HelpedWalk<'a> {
    walker: &'a mut HeaderWalker,
    /// `None` once the helpers are started, or in a call inside another.
    pending: Option<PendingHelpers<'a>>,
    helpers: Option<super::positional::Helpers<'a>>,
    /// Whether this session attached the walker's frontier, and so detaches it.
    owns_session: bool,
    #[cfg(pbfhogg_test_hooks)]
    invocation: &'a crate::host::Recorder,
    #[cfg(pbfhogg_test_hooks)]
    frames_walked: u64,
}

impl HelpedWalk<'_> {
    /// [`HeaderWalker::next_header`], then the helpers' start if their
    /// admission has opened. Checked only while they are pending, and only
    /// after a frame: not at the end, a refusal or a cancellation, where the
    /// walk stops.
    pub(crate) fn next_header(&mut self) -> Result<Option<BlobHeaderMeta>> {
        let header = self.walker.next_header();
        if matches!(header, Ok(Some(_))) {
            #[cfg(pbfhogg_test_hooks)]
            self.hold_for_admission();
            self.admit();
        }
        header
    }

    /// Test hook: with frames still to walk, wait (bounded) at the armed
    /// frame for a pending admission to open, so a test can see the helpers
    /// start whatever the scheduling.
    #[cfg(pbfhogg_test_hooks)]
    fn hold_for_admission(&mut self) {
        self.frames_walked += 1;
        let Some((admission, _)) = self.pending else {
            return;
        };
        let faults = self.invocation.faults();
        if faults
            .helper_walk_hold_at_frame
            .load(std::sync::atomic::Ordering::SeqCst)
            == self.frames_walked
        {
            assert!(
                faults.wait_for(|| admission.is_open()),
                "the helpers' admission never opened"
            );
        }
    }

    fn admit(&mut self) {
        let Some((admission, start)) = self.pending else {
            return;
        };
        if !admission.is_open() {
            return;
        }
        self.pending = None;
        let Some(frontier) = self.walker.frames.src.frontier.clone() else {
            return;
        };
        // From the end of the frame the walk last completed: the helpers'
        // discovery starts there.
        self.helpers = Some(start(super::positional::Seed {
            file: Arc::clone(&self.walker.file),
            size: self.walker.file_size,
            frontier,
            direct_align: None,
            caches: Arc::default(),
        }));
    }
}

/// The header walk a caller drives frame by frame, with or without a helper
/// session: for a walk generic over its transport, of which only the buffered
/// one can have helpers.
pub(crate) trait WalkHeaders {
    fn next_header(&mut self) -> Result<Option<BlobHeaderMeta>>;
    fn locate_meta(&self, meta: &BlobHeaderMeta, err: crate::error::Error) -> crate::error::Error;
}

impl<P: Positional> WalkHeaders for HeaderWalker<P> {
    fn next_header(&mut self) -> Result<Option<BlobHeaderMeta>> {
        HeaderWalker::next_header(self)
    }

    fn locate_meta(&self, meta: &BlobHeaderMeta, err: crate::error::Error) -> crate::error::Error {
        HeaderWalker::locate_meta(self, meta, err)
    }
}

impl WalkHeaders for HelpedWalk<'_> {
    fn next_header(&mut self) -> Result<Option<BlobHeaderMeta>> {
        HelpedWalk::next_header(self)
    }

    fn locate_meta(&self, meta: &BlobHeaderMeta, err: crate::error::Error) -> crate::error::Error {
        self.walker.locate_meta(meta, err)
    }
}

/// The walker's other methods its callers use, forwarded. A session exposes
/// the walker itself to nothing, so nothing walks past its admission check
/// and nothing opens a second session inside it.
impl HelpedWalk<'_> {
    pub(crate) fn observe_filter_index(&mut self, index: Option<&BlobIndex>) {
        self.walker.observe_filter_index(index);
    }

    pub(crate) fn locate_meta(
        &self,
        meta: &BlobHeaderMeta,
        err: crate::error::Error,
    ) -> crate::error::Error {
        self.walker.locate_meta(meta, err)
    }

    pub(crate) fn pread_data<'b>(
        &self,
        offset: u64,
        size: usize,
        buf: &'b mut crate::read::read_buf::ReadBuf,
    ) -> Result<&'b [u8]> {
        self.walker.pread_data(offset, size, buf)
    }

    pub(crate) fn shared_file(&self) -> &Arc<std::fs::File> {
        self.walker.shared_file()
    }
}

impl Drop for HelpedWalk<'_> {
    /// Stops the helpers before the session's scope joins them, then
    /// detaches the frontier this session attached, so the walker can start
    /// another session later.
    fn drop(&mut self) {
        drop(self.helpers.take());
        if self.owns_session {
            self.walker.frames.src.frontier = None;
        }
    }
}

#[cfg(feature = "linux-direct-io")]
impl HeaderWalker<crate::read::direct_positional::DirectPositional> {
    /// Open `source` with `O_DIRECT`: every header probe and payload read
    /// is an aligned read of the enclosing aligned span
    /// (`direct_positional::read_aligned`), so the walk does not fill the page
    /// cache, nor find in it what an earlier walk read. A probe is one read
    /// of the aligned blocks covering its window, which a buffered probe
    /// could instead find already cached. The usual caveat holds: a
    /// filesystem may serve an `O_DIRECT` read through its cache anyway
    /// (`crate::direct_io`).
    ///
    /// A filesystem that refuses `O_DIRECT`, or an alignment the buffers
    /// cannot keep, is the `direct-io` platform refusal, and a replaced
    /// pinned input its own refusal; any other open failure names the
    /// input, as `FileReader` names it. No advice is given: there is no
    /// readahead to suppress. The walker cannot be moved to another thread
    /// (its reads share one aligned scratch buffer).
    pub(crate) fn open_direct<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let source = source.into();
        let path = source.path();
        let (file, align) = source.open_direct(Some(&host.invocation)).map_err(|e| {
            if matches!(
                e.kind(),
                crate::ErrorKind::PlatformUnsupported { .. } | crate::ErrorKind::InputReplaced
            ) {
                e
            } else {
                e.context(format!("failed to open {}", path.display()))
            }
        })?;
        let file_size = stat_size(&file, path)?;
        #[cfg(test)]
        tests::record_direct_open();
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "shared only between this walker and its own frame source, on the \
                      thread that opened it; the walker generic over Arc<P> keeps one \
                      shape for the buffered walker, whose Arc does cross threads"
        )]
        let file = Arc::new(crate::read::direct_positional::DirectPositional::new(
            file,
            align,
            &host.invocation,
        ));
        Ok(Self::over(file, file_size, path, host))
    }
}

impl<P: PageCached> HeaderWalker<P> {
    /// Grant this walk read-ahead over the bodies it passes over: on dense
    /// frames, windows behind a residency gate, and `WILLNEED` episodes ahead
    /// of them ([`PreadSource`]), advice counted into `invocation`. Only for
    /// an operation that reads most of those bodies itself later and that the
    /// warming measurably serves (`sort` and `cat --dedupe` pass 1, whose pass
    /// 2 copies or decodes them, `reference/performance/read-pipeline.md`,
    /// "Header windows off beside the helpers"). It is speculative: the
    /// operation need not read every byte it warms, and the walk's own exact
    /// reads still decide every byte, EOF and error. Only on a transport
    /// through the page cache ([`PageCached`]).
    #[must_use]
    pub(crate) fn reading_bodies_ahead(mut self, invocation: &crate::host::Recorder) -> Self {
        self.frames.src.windows = true;
        self.frames.src.read_ahead = Some(invocation.handle().clone());
        self
    }
}

/// The size of `file`, captured once: the one extent the walk checks
/// against, whatever the transport.
fn stat_size(file: &std::fs::File, path: &Path) -> Result<u64> {
    Ok(file
        .metadata()
        .map_err(|e| crate::Error::from(e).context(format!("failed to stat {}", path.display())))?
        .len())
}

impl<P: Positional> HeaderWalker<P> {
    /// A walk from the start of `file`, whose size was captured as
    /// `file_size`.
    fn over(file: Arc<P>, file_size: u64, path: &Path, host: &crate::host::Entered<'_>) -> Self {
        let source = PreadSource::new(Arc::clone(&file), file_size);
        Self {
            frames: Frames::of_input(source, path, host),
            diagnostics: host.diagnostics.clone(),
            reported_unindexed_filter: false,
            file,
            path: Arc::from(path),
            file_size,
        }
    }

    /// Exempt this walk from the command-input refusal of a partially
    /// indexed file (`Frames::refuse_partial_index`), which every walk has
    /// by default: without this, [`Self::next_header`] ends the walk with
    /// the typed missing-indexdata error, located at the first data blob
    /// without readable indexdata, once both kinds have been seen. Only for
    /// a walk whose caller judges the file another way, or not at all (`cat`
    /// is the remedy, `inspect` describes); the call site says which.
    #[must_use]
    pub(crate) fn accepting_partial_index(mut self) -> Self {
        self.frames.accept_partial_index();
        self
    }

    /// Skip BlobHeader field 4 instead of copying it into
    /// [`BlobHeaderMeta::tagdata`], which is then always `None`. For a walk
    /// whose consumer never reads tagdata (apply-changes' scanner: a passthrough
    /// copies the whole input frame, header included), so no box is allocated
    /// per blob. Indexdata parsing and the partial-index refusal are unchanged.
    #[must_use]
    pub(crate) fn skipping_tagdata(mut self) -> Self {
        self.frames.fields.tagdata = false;
        self
    }

    /// Report a filtered schedule retaining an unindexed data blob. Call only
    /// where a schedule uses type, spatial or ID-range index pruning, not on
    /// every walk.
    /// Mixed indexed/unindexed files also need this note: later missing indexes
    /// disable pruning even when the first data blob was indexed.
    pub(crate) fn observe_filter_index(&mut self, index: Option<&BlobIndex>) {
        if index.is_some() || self.reported_unindexed_filter {
            return;
        }
        self.reported_unindexed_filter = true;
        // Once per walk, nested under the command that runs the walk, so
        // never refused there; a sealed invocation reports nothing.
        let Ok(call) = self.frames.cancel_token().call() else {
            return;
        };
        note_filter_without_indexdata(&self.diagnostics, &call);
    }

    /// The path this walker was opened from. Workers that decode blobs the
    /// walker scheduled capture this once and locate their errors with it.
    pub(crate) fn path(&self) -> &Arc<Path> {
        &self.path
    }

    /// Attach the provenance this walker handed out in `meta` (the input,
    /// the blob's true index and its frame start) to an error raised while
    /// working on that blob. Applied only when the error has no location yet.
    #[cold]
    pub(crate) fn locate_meta(
        &self,
        meta: &BlobHeaderMeta,
        err: crate::error::Error,
    ) -> crate::error::Error {
        err.locate(crate::error::Location::new(
            Some(&self.path),
            Some(meta.blob_index),
            Some(crate::ByteOffset(meta.frame_start)),
        ))
    }

    /// Total file size captured at `open()` time.
    ///
    /// The walk owns the payload-extent check: [`Self::next_header`] refuses
    /// a frame whose declared payload runs past this size, located at that
    /// frame, so every meta it returns already satisfies
    /// `data_offset + data_size <= file_size`. Callers must not repeat the
    /// check before a pread; a copy can only drift from the walk's.
    pub(crate) fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Read the next blob's header and advance the internal offset past the
    /// data payload without reading it. Returns `None` at EOF.
    ///
    /// Serves the 4-byte length prefix and the blob header from the source's
    /// current window, or refills it with one `pread` (a [`HEADER_PROBE_SIZE`]
    /// probe, or a [`HEADER_WINDOW_SIZE`] window on dense files where the
    /// transport reads windows; see
    /// [`PreadSource`]). A second `pread` is only needed for a header that
    /// extends past the window. The payload is never read for itself, though a
    /// probe or window can cover some of it. The walk
    /// refuses a frame whose declared payload runs past the file, located at
    /// that frame, so a truncated tail blob cannot end the walk silently.
    pub(crate) fn next_header(&mut self) -> Result<Option<BlobHeaderMeta>> {
        let Some(header) = self.frames.next_header()? else {
            self.report_windows();
            return Ok(None);
        };
        // The frame's declared datasize is bounded by `MAX_BLOB_DATASIZE`, so
        // every `pread_data(data_offset, data_size, ..)` a consumer later
        // issues against this meta is bounded too.
        self.frames.skip_payload()?;
        // A walk from offset 0 that has not seeked always knows both.
        let frame_start = header.id.start.unwrap_or(0);
        let blob_index = header.id.ordinal.unwrap_or(0);
        let payload_offset = header.payload_offset();
        let crate::blob::WireBlobHeader {
            blob_type,
            indexdata,
            tagdata,
            ..
        } = header.header;
        let meta = BlobHeaderMeta {
            blob_type,
            frame_start,
            blob_index,
            data_offset: frame_start + payload_offset as u64,
            data_size: header.data_size,
            index: indexdata.and_then(|b| BlobIndex::deserialize(&b)),
            tagdata,
            frame_size: payload_offset + header.data_size,
        };
        Ok(Some(meta))
    }

    /// What this walk's refills did so far.
    pub(crate) fn window_stats(&self) -> WindowStats {
        self.frames.src.stats
    }

    /// Emit the refill counters of a walk that reached its end. Nested under
    /// the command running the walk, so never refused there; a sealed
    /// invocation reports nothing.
    fn report_windows(&self) {
        let Ok(call) = self.frames.cancel_token().call() else {
            return;
        };
        let stats = self.window_stats();
        call.counter("header_walk_cached_hits", stats.cached_hits);
        call.counter("header_walk_cached_misses", stats.cached_misses);
        call.counter("header_walk_cached_unsupported", stats.cached_unsupported);
        call.counter("header_walk_windows", stats.windows);
        call.counter("header_walk_window_bytes", stats.window_bytes);
        call.counter("header_walk_prefetch_episodes", stats.prefetch_episodes);
        call.counter("header_walk_prefetch_bytes", stats.prefetch_bytes);
    }

    /// `pread` `size` bytes at `offset` (a payload or a whole frame) into
    /// `buf` and return them. A caller keeping `buf` across blobs applies its
    /// retention limit (`ReadBuf::release_outlier`) once it is done with them.
    pub(crate) fn pread_data<'b>(
        &self,
        offset: u64,
        size: usize,
        buf: &'b mut crate::read::read_buf::ReadBuf,
    ) -> Result<&'b [u8]> {
        Ok(self.file.read_into(buf, offset, size)?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(feature = "linux-direct-io")]
    thread_local! {
        /// `O_DIRECT` walks opened on this thread. Thread-local so tests
        /// running concurrently cannot see each other's opens.
        static DIRECT_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[cfg(feature = "linux-direct-io")]
    pub(super) fn record_direct_open() {
        DIRECT_OPENS.with(|n| n.set(n.get() + 1));
    }

    /// How many `O_DIRECT` walks this thread has opened so far.
    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn direct_opens() -> usize {
        DIRECT_OPENS.with(std::cell::Cell::get)
    }

    /// Walk the whole file, returning the frame count or the first error.
    fn count_frames<P: super::Positional>(
        mut walker: super::HeaderWalker<P>,
    ) -> super::Result<usize> {
        let mut n = 0;
        while walker.next_header()?.is_some() {
            n += 1;
        }
        Ok(n)
    }

    /// An in-memory file that logs every exact positional read as
    /// `(offset, len)` and can be cut short mid-walk. It reads windows, as
    /// the `O_DIRECT` transport does, so the window policy is pinned here
    /// without a filesystem that accepts `O_DIRECT`. For a walk granted
    /// read-ahead it answers cache-only reads from its `resident` ranges
    /// (none: a cold file), or refuses them all when `no_residency`, and logs
    /// its advice.
    #[derive(Default)]
    struct LoggedFile {
        bytes: std::sync::Mutex<Vec<u8>>,
        reads: std::sync::Mutex<Vec<(u64, usize)>>,
        resident: Vec<std::ops::Range<u64>>,
        no_residency: bool,
        /// Every `WILLNEED` asked for, as `(offset, len)`.
        advised: std::sync::Mutex<Vec<(u64, u64)>>,
        /// Whether advised bytes become resident (advice that landed).
        advice_lands: bool,
        /// Bytes whose exact read fails with `EIO`: a read overlapping them
        /// fails whole, as a device error inside the range would.
        failing: Option<std::ops::Range<u64>>,
    }

    impl LoggedFile {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes: std::sync::Mutex::new(bytes),
                ..Self::default()
            }
        }
    }

    /// Stands for a page-cached transport under the grant, with windows of
    /// its own when ungranted.
    impl super::PageCached for LoggedFile {}

    impl super::Positional for LoggedFile {
        const WINDOWS: bool = true;

        #[allow(clippy::unwrap_in_result)]
        fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
            self.reads.lock().expect("reads").push((offset, buf.len()));
            if let Some(failing) = &self.failing
                && offset < failing.end
                && failing.start < offset + buf.len() as u64
            {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
            let bytes = self.bytes.lock().expect("bytes");
            let start = usize::try_from(offset).expect("offset");
            let Some(src) = bytes.get(start..start + buf.len()) else {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            };
            buf.copy_from_slice(src);
            Ok(())
        }

        fn read_cached(&self, buf: &mut [u8], offset: u64) -> super::Cached {
            if self.no_residency {
                return super::Cached::Unsupported;
            }
            let landed: Vec<std::ops::Range<u64>> = if self.advice_lands {
                let advised = self.advised.lock().expect("advised");
                advised.iter().map(|&(at, len)| at..at + len).collect()
            } else {
                Vec::new()
            };
            let Some(range) = self
                .resident
                .iter()
                .chain(landed.iter())
                .find(|r| r.contains(&offset))
                .cloned()
            else {
                return super::Cached::Miss;
            };
            let n = buf
                .len()
                .min(usize::try_from(range.end - offset).expect("range"));
            let bytes = self.bytes.lock().expect("bytes");
            let start = usize::try_from(offset).expect("offset");
            buf[..n].copy_from_slice(&bytes[start..start + n]);
            super::Cached::Hit(n)
        }

        fn will_need(&self, offset: u64, len: u64, _invocation: &crate::host::Invocation) -> u64 {
            self.advised.lock().expect("advised").push((offset, len));
            len
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    /// One raw frame: prefix, a BlobHeader of `kind` declaring `payload`
    /// bytes plus `pad` bytes of an unknown header field, then the payload.
    fn raw_frame(kind: &str, payload: usize, pad: usize) -> Vec<u8> {
        let mut header = vec![0x0A];
        varint(kind.len() as u64, &mut header);
        header.extend_from_slice(kind.as_bytes());
        header.push(0x18);
        varint(payload as u64, &mut header);
        if pad > 0 {
            // Field 15, length-delimited: skipped as unknown.
            header.push(0x7A);
            varint(pad as u64, &mut header);
            header.extend(std::iter::repeat_n(0x55, pad));
        }
        let mut frame = u32::try_from(header.len())
            .expect("len")
            .to_be_bytes()
            .to_vec();
        frame.extend_from_slice(&header);
        frame.extend(std::iter::repeat_n(0xAB, payload));
        frame
    }

    /// The size of a raw data frame carrying `payload` bytes and no pad.
    fn frame_len(payload: usize) -> usize {
        raw_frame("OSMData", payload, 0).len()
    }

    /// A file of an OSMHeader frame then one OSMData frame per `(payload,
    /// pad)`, with the frame starts.
    fn raw_file(frames: &[(usize, usize)]) -> (Vec<u8>, Vec<u64>) {
        let mut bytes = raw_frame("OSMHeader", 16, 0);
        let mut starts = vec![0];
        for &(payload, pad) in frames {
            starts.push(bytes.len() as u64);
            bytes.extend(raw_frame("OSMData", payload, pad));
        }
        (bytes, starts)
    }

    /// A walk with helpers reports where it stood when they started, and the
    /// end of every frame it completes afterwards, those of unknown type
    /// included: discovery waits on this, and would park behind a run of
    /// frames the walk passed unreported.
    #[test]
    fn a_walk_with_header_helpers_reports_every_frame_it_completes() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("seeded.pbf");
        let mut bytes = Vec::new();
        let mut ends = Vec::new();
        for (kind, payload) in [
            ("OSMHeader", 16),
            ("Extra", 300),
            ("OSMData", 5000),
            ("Extra", 1),
            ("OSMData", 40),
        ] {
            bytes.extend(raw_frame(kind, payload, 0));
            ends.push(bytes.len() as u64);
        }
        std::fs::write(&path, &bytes).expect("write");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut walker = super::HeaderWalker::open(&path, &host)
            .expect("open")
            .accepting_partial_index();
        walker.next_header().expect("walk").expect("header frame");
        walker.with_header_helpers(&host.invocation, |walker| {
            let frontier = walker.walker.frames.src.frontier.clone().expect("frontier");
            assert_eq!(frontier.load(), ends[0], "helpers start at the walk");
            for &end in &ends[1..] {
                walker.next_header().expect("walk").expect("frame");
                assert_eq!(frontier.load(), end);
            }
            assert!(walker.next_header().expect("walk").is_none());
        });
    }

    /// Header helpers change when a walk's reads are ready, never its frames:
    /// with all of them, and with discovery or the first warmer refused.
    #[test]
    fn a_walk_with_header_helpers_sees_the_same_frames() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("helped.pbf");
        // Past the smallest warmer window, so warmers start as well.
        let (bytes, starts) = raw_file(&[(100_000, 0); 100]);
        std::fs::write(&path, &bytes).expect("write");
        assert_helped_walk(&path, &starts, None);
        #[cfg(pbfhogg_test_hooks)]
        for refuse_at in [0, 1] {
            assert_helped_walk(&path, &starts, Some(refuse_at));
        }
    }

    /// A session detaches the frontier it attached when it ends, on an unwind
    /// too, so the walker can start another later. A session on a walker
    /// that already reports to a frontier (its seed was taken) starts no
    /// helpers and leaves that frontier attached.
    #[test]
    fn a_session_detaches_its_frontier_and_leaves_one_it_did_not_attach() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("sessions.pbf");
        let (bytes, _) = raw_file(&[(100_000, 0); 20]);
        std::fs::write(&path, &bytes).expect("write");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut walker = super::HeaderWalker::open(&path, &host)
            .expect("open")
            .accepting_partial_index();
        walker.with_header_helpers(&host.invocation, |helped| {
            assert!(helped.walker.frames.src.frontier.is_some(), "no frontier");
            helped.next_header().expect("walk").expect("frame");
        });
        assert!(
            walker.frames.src.frontier.is_none(),
            "the session left its frontier"
        );
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            walker.with_header_helpers(&host.invocation, |helped| {
                helped.next_header().expect("walk").expect("frame");
                panic!("the walk failed");
            });
        }));
        let payload = unwound.expect_err("the walk's panic came back");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("the walk failed")
        );
        assert!(
            walker.frames.src.frontier.is_none(),
            "an unwind left the frontier"
        );
        let seed = walker.header_helper_seed().expect("a seed");
        #[cfg(pbfhogg_test_hooks)]
        let spawned = host
            .invocation
            .faults()
            .optional_spawns
            .load(std::sync::atomic::Ordering::SeqCst);
        walker.with_header_helpers(&host.invocation, |helped| {
            helped.next_header().expect("walk").expect("frame");
        });
        #[cfg(pbfhogg_test_hooks)]
        assert_eq!(
            host.invocation
                .faults()
                .optional_spawns
                .load(std::sync::atomic::Ordering::SeqCst),
            spawned,
            "a session on a seeded walker started helpers"
        );
        let after = walker.frames.src.frontier.as_ref().expect("still attached");
        assert!(
            Arc::ptr_eq(&seed.frontier, after),
            "the session replaced a frontier it did not attach"
        );
    }

    /// A session's helpers start the first time the walk finds their
    /// admission open, from the frame it last completed, and not before; a
    /// walk whose admission never opens starts none. The frames are the same.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn helpers_start_when_their_admission_opens_and_never_without_it() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("admitted.pbf");
        let (bytes, starts) = raw_file(&[(100_000, 0); 100]);
        std::fs::write(&path, &bytes).expect("write");
        for open_after in [None, Some(10)] {
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let faults = host.invocation.faults();
            let admission = super::Admission::default();
            let mut walker = super::HeaderWalker::open(&path, &host)
                .expect("open")
                .accepting_partial_index();
            let seen = walker.with_header_helpers_when(&host.invocation, &admission, |walker| {
                let mut seen = Vec::new();
                // loop-ends: the walk reaching the end of the file; the load
                // only reads a counter
                while let Some(meta) = walker.next_header().expect("walk") {
                    seen.push(meta.frame_start);
                    if open_after.is_none_or(|open| seen.len() <= open) {
                        assert_eq!(
                            faults.optional_spawns.load(SeqCst),
                            0,
                            "a helper before admission"
                        );
                    }
                    if Some(seen.len()) == open_after {
                        admission.open(&host.invocation);
                    }
                }
                seen
            });
            assert_eq!(seen, starts);
            let spawned = faults.optional_spawns.load(SeqCst);
            match open_after {
                None => assert_eq!(spawned, 0, "a helper without admission"),
                Some(_) => assert!(spawned > 0, "no helper after admission"),
            }
        }
    }

    /// Walk `path` with header helpers, the optional spawn `refuse_at`
    /// refused, and compare its frame starts.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn assert_helped_walk(path: &std::path::Path, starts: &[u64], refuse_at: Option<usize>) {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        #[cfg(pbfhogg_test_hooks)]
        if let Some(refuse_at) = refuse_at {
            host.invocation
                .faults()
                .optional_spawn_refuse_at
                .store(refuse_at, std::sync::atomic::Ordering::Relaxed);
        }
        let mut walker = super::HeaderWalker::open(path, &host)
            .expect("open")
            .accepting_partial_index();
        let seen = walker.with_header_helpers(&host.invocation, |walker| {
            // Discovery is the first optional thread: it runs unless refused.
            #[cfg(pbfhogg_test_hooks)]
            if refuse_at != Some(0) {
                let faults = host.invocation.faults();
                let steps = &faults.positional_discovery_steps;
                let stepped = || steps.load(std::sync::atomic::Ordering::Relaxed) > 0;
                assert!(faults.wait_for(stepped), "discovery never read a header");
            }
            let mut seen = Vec::new();
            while let Some(meta) = walker.next_header().expect("walk") {
                seen.push(meta.frame_start);
            }
            seen
        });
        assert_eq!(seen, starts);
    }

    /// Walk a cold `bytes` through the pread source, checking every frame
    /// start against `starts`, and return the exact reads it made.
    fn walk_logged(bytes: Vec<u8>, starts: &[u64]) -> Vec<(u64, usize)> {
        walk_file(LoggedFile::new(bytes), starts).0
    }

    /// [`walk_logged`] over a prepared file, also returning the walk's
    /// refill statistics.
    fn walk_file(file: LoggedFile, starts: &[u64]) -> (Vec<(u64, usize)>, super::WindowStats) {
        let file = Arc::new(file);
        let stats = walk_shared(&file, starts);
        let reads = file.reads.lock().expect("reads").clone();
        (reads, stats)
    }

    /// [`walk_file`] over a file the caller keeps, for its advice log: a
    /// walk granted read-ahead.
    fn walk_shared(file: &Arc<LoggedFile>, starts: &[u64]) -> super::WindowStats {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let size = file.bytes.lock().expect("bytes").len() as u64;
        let mut walker = super::HeaderWalker::over(
            Arc::clone(file),
            size,
            std::path::Path::new("logged.pbf"),
            &host,
        )
        .accepting_partial_index()
        .reading_bodies_ahead(&host.invocation);
        let mut seen = Vec::new();
        while let Some(meta) = walker.next_header().expect("walk") {
            seen.push(meta.frame_start);
        }
        assert_eq!(seen, starts, "the walk's frame starts");
        walker.window_stats()
    }

    use crate::tunables::{
        HEADER_PROBE_SIZE, HEADER_WALK_PREFETCH_BYTES, HEADER_WINDOW_DENSE_FRAME_BYTES,
        HEADER_WINDOW_SAMPLE_FRAMES, HEADER_WINDOW_SIZE, HEADER_WINDOW_STREAK,
    };
    use std::sync::Arc;

    /// The refill index (counting exact reads) of a dense walk's first
    /// window: the OSMHeader's probe, then one probe per dense refill of the
    /// streak but the last.
    const FIRST_WINDOW_READ: usize = HEADER_WINDOW_STREAK as usize;

    /// A cold dense file of `frames` 60 KB frames, enough to span more than
    /// two prefetch episodes.
    fn prefetch_file() -> (Vec<u8>, Vec<u64>) {
        let frames = usize::try_from(3 * HEADER_WALK_PREFETCH_BYTES / 60_000).expect("frames");
        raw_file(&vec![(60_000, 0); frames])
    }

    /// The advice a walk gave, as episodes: maximal runs of contiguous calls.
    fn episodes(advised: &[(u64, u64)]) -> Vec<std::ops::Range<u64>> {
        let mut out: Vec<std::ops::Range<u64>> = Vec::new();
        for &(at, len) in advised {
            match out.last_mut() {
                Some(last) if last.end == at => last.end = at + len,
                _ => out.push(at..at + len),
            }
        }
        out
    }

    /// A cold dense walk granted read-ahead advises ahead of its first
    /// window, one request per episode within the extent (the split into
    /// calls the kernel honours is `fadvise::will_need`'s, tested there),
    /// each byte once, and opens each later episode only from a window past
    /// the previous one's end: with advice that never lands, every episode is
    /// reached cold and renews.
    #[test]
    fn a_cold_dense_walk_prefetches_in_bounded_renewed_episodes() {
        let (bytes, starts) = prefetch_file();
        let size = bytes.len() as u64;
        let file = Arc::new(LoggedFile::new(bytes));
        let stats = walk_shared(&file, &starts);
        let advised = file.advised.lock().expect("advised").clone();
        assert!(
            advised
                .iter()
                .all(|&(at, len)| len > 0 && len <= HEADER_WALK_PREFETCH_BYTES && at + len <= size),
            "{advised:?}"
        );
        let eps = episodes(&advised);
        assert!(eps.len() >= 3, "{eps:?}");
        assert_eq!(eps.len(), advised.len(), "one request per episode");
        assert_eq!(stats.prefetch_episodes, eps.len() as u64);
        assert_eq!(
            stats.prefetch_bytes,
            advised.iter().map(|&(_, len)| len).sum::<u64>()
        );
        // The first starts where the first window ends.
        let first_window = starts[FIRST_WINDOW_READ + 1];
        assert_eq!(eps[0].start, first_window + HEADER_WINDOW_SIZE as u64);
        for pair in eps.windows(2) {
            assert!(
                pair[1].start > pair[0].end,
                "renewed inside its own episode: {eps:?}"
            );
        }
        for ep in &eps[..eps.len() - 1] {
            assert_eq!(ep.end - ep.start, HEADER_WALK_PREFETCH_BYTES, "{eps:?}");
        }
    }

    /// Advice that lands turns the episode's headers into hits, and a tail
    /// whose headers are cached (bodies cold) gives no fresh misses: the
    /// prefetch ends after the one episode the cold prefix opened.
    #[test]
    fn a_cached_header_tail_ends_the_prefetch_within_one_episode() {
        let (bytes, starts) = prefetch_file();
        let mut file = LoggedFile::new(bytes);
        file.advice_lands = true;
        let tail_from = HEADER_WALK_PREFETCH_BYTES;
        file.resident = starts
            .iter()
            .filter(|&&s| s >= tail_from)
            .map(|&s| s..s + 64)
            .collect();
        let file = Arc::new(file);
        let stats = walk_shared(&file, &starts);
        assert_eq!(stats.prefetch_episodes, 1, "{stats:?}");
        assert!(
            stats.prefetch_bytes <= HEADER_WALK_PREFETCH_BYTES,
            "{stats:?}"
        );
    }

    /// Headers an earlier walk left cached, bodies not: under read-ahead
    /// every dense refill is a cache hit and no window reads a body.
    #[test]
    fn cached_headers_over_cold_bodies_read_no_window() {
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        let mut file = LoggedFile::new(bytes);
        file.resident = starts.iter().map(|&s| s..s + 64).collect();
        let (reads, stats) = walk_file(file, &starts);
        assert_eq!(stats.windows, 0, "{stats:?}");
        assert_eq!(stats.cached_misses, 0, "{stats:?}");
        assert!(
            reads.iter().all(|&(_, len)| len <= HEADER_PROBE_SIZE),
            "{reads:?}"
        );
    }

    /// Cached headers with scattered cold ones (every third): the misses
    /// never run to the streak, so no window is read.
    #[test]
    fn scattered_cold_headers_read_no_window() {
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        let mut file = LoggedFile::new(bytes);
        file.resident = starts
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 3 != 0)
            .map(|(_, &s)| s..s + 64)
            .collect();
        let (_, stats) = walk_file(file, &starts);
        assert_eq!(stats.windows, 0, "{stats:?}");
        assert!(stats.cached_misses > 0, "{stats:?}");
    }

    /// Under read-ahead, a transport that cannot tell residency reads no
    /// windows, and is asked once.
    #[test]
    fn unknowable_residency_reads_no_window() {
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        let mut file = LoggedFile::new(bytes);
        file.no_residency = true;
        let (_, stats) = walk_file(file, &starts);
        assert_eq!(stats.windows, 0, "{stats:?}");
        assert_eq!(stats.cached_unsupported, 1, "{stats:?}");
    }

    /// The real buffered transport: a page just written is resident, so a
    /// cache-only read of it delivers (or the platform cannot tell).
    #[test]
    fn a_cache_only_read_of_a_fresh_file_delivers() {
        use super::Positional as _;
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("fresh.bin");
        std::fs::write(&path, [7_u8; 8192]).expect("write");
        let file = std::fs::File::open(&path).expect("open");
        let mut buf = [0_u8; 4096];
        match file.read_cached(&mut buf, 100) {
            super::Cached::Hit(n) => {
                assert!(n > 0 && n <= buf.len());
                assert!(buf[..n].iter().all(|&b| b == 7));
            }
            super::Cached::Unsupported => {}
            super::Cached::Miss => panic!("a page just written read as not resident"),
        }
    }

    /// Without the grant, a windowed transport reads its windows after the
    /// streak with no cache-only read and no advice.
    #[test]
    fn a_walk_without_read_ahead_windows_with_no_advice() {
        let (bytes, _) = raw_file(&[(10_000, 0); 300]);
        let size = bytes.len() as u64;
        let file = Arc::new(LoggedFile::new(bytes));
        let mut walk = source_walk(&file, size, false);
        assert_eq!(walk_skipping(&mut walk).expect("the walk"), 301);
        let stats = walk.src.stats;
        assert!(stats.windows > 0, "{stats:?}");
        assert_eq!(
            (
                stats.cached_hits,
                stats.cached_misses,
                stats.prefetch_episodes
            ),
            (0, 0, 0),
            "{stats:?}"
        );
        assert!(file.advised.lock().expect("advised").is_empty());
    }

    /// [`LoggedFile`] as a transport that reads no windows, as the buffered
    /// one.
    struct Probed(LoggedFile);

    impl super::Positional for Probed {
        const WINDOWS: bool = false;

        fn pread_exact(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
            self.0.pread_exact(buf, offset)
        }
    }

    /// On a transport that reads no windows, a walk of dense frames reads
    /// exactly one probe at each frame start, and nothing else, but for the
    /// first data frame, whose header the OSMHeader's probe already holds.
    #[test]
    fn a_walk_without_windows_probes_each_dense_frame_once() {
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        let size = bytes.len() as u64;
        let file = Arc::new(Probed(LoggedFile::new(bytes)));
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut walker = super::HeaderWalker::over(
            Arc::clone(&file),
            size,
            std::path::Path::new("probed.pbf"),
            &host,
        )
        .accepting_partial_index();
        let mut seen = Vec::new();
        while let Some(meta) = walker.next_header().expect("walk") {
            seen.push(meta.frame_start);
        }
        assert_eq!(seen, starts);
        assert_eq!(walker.window_stats(), super::WindowStats::default());
        let reads = file.0.reads.lock().expect("reads").clone();
        assert!(
            starts[1] + 64 < HEADER_PROBE_SIZE as u64,
            "a small OSMHeader"
        );
        let probes: Vec<_> = starts
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != 1)
            .map(|(_, &s)| (s, HEADER_PROBE_SIZE))
            .collect();
        assert_eq!(reads, probes);
    }

    /// The buffered transport is one that reads no windows: a walk of a
    /// dense file through it reads none.
    #[test]
    fn a_buffered_walk_of_dense_frames_reads_no_window() {
        const { assert!(!<std::fs::File as super::Positional>::WINDOWS) };
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("dense.pbf");
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        std::fs::write(&path, &bytes).expect("write");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut walker = super::HeaderWalker::open(&path, &host)
            .expect("open")
            .accepting_partial_index();
        let mut seen = Vec::new();
        while let Some(meta) = walker.next_header().expect("walk") {
            seen.push(meta.frame_start);
        }
        assert_eq!(seen, starts);
        assert_eq!(walker.window_stats(), super::WindowStats::default());
    }

    /// An `O_DIRECT` walk of dense frames reads windows, where the
    /// filesystem accepts `O_DIRECT`.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_walk_of_dense_frames_reads_windows() {
        let dir = crate::path_guard::tests::scratch();
        if !crate::test_support::direct_reads_supported(dir.path(), "the whole test") {
            return;
        }
        let path = dir.path().join("dense.pbf");
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        std::fs::write(&path, &bytes).expect("write");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut walker = super::HeaderWalker::open_direct(&path, &host)
            .expect("open")
            .accepting_partial_index();
        let mut seen = Vec::new();
        let mut held_window = false;
        while let Some(meta) = walker.next_header().expect("walk") {
            seen.push(meta.frame_start);
            // A window read whole and kept, not only attempted.
            held_window |= walker.frames.src.window_len == HEADER_WINDOW_SIZE;
        }
        assert_eq!(seen, starts);
        assert!(held_window, "no window was read and kept");
    }

    /// A helper's walk never reads a window, even over a transport that
    /// reads them: its promise is that the payloads it passes over are not
    /// fetched.
    #[test]
    fn a_helper_walk_reads_no_window_on_a_windowed_transport() {
        let (bytes, _) = raw_file(&[(10_000, 0); 300]);
        let size = bytes.len() as u64;
        let file = Arc::new(LoggedFile::new(bytes));
        let mut walk = source_walk(&file, size, true);
        assert_eq!(walk_skipping(&mut walk).expect("the helper walk"), 301);
        assert_eq!(walk.src.stats, super::WindowStats::default());
        let reads = file.reads.lock().expect("reads").clone();
        assert!(
            reads.iter().all(|&(_, len)| len <= HEADER_PROBE_SIZE),
            "{reads:?}"
        );
    }

    /// A dense walk on a transport that reads windows reads them once a
    /// data frame has completed and the streak has run, so far fewer reads
    /// than frames.
    #[test]
    fn a_dense_walk_reads_windows_after_its_streak() {
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        let reads = walk_logged(bytes, &starts);
        assert!(
            reads[..FIRST_WINDOW_READ]
                .iter()
                .all(|&(_, len)| len <= HEADER_PROBE_SIZE),
            "{reads:?}"
        );
        assert_eq!(
            reads[FIRST_WINDOW_READ],
            (starts[FIRST_WINDOW_READ + 1], HEADER_WINDOW_SIZE),
            "{reads:?}"
        );
        assert!(reads.len() < 20, "{} reads for 301 frames", reads.len());
    }

    /// Small and large frames alternating read as their mean: no window.
    #[test]
    fn alternating_frame_sizes_keep_the_probe() {
        let frames: Vec<_> = (0..40)
            .map(|i| {
                if i % 2 == 0 {
                    (16 * 1024, 0)
                } else {
                    (2 * 1024 * 1024, 0)
                }
            })
            .collect();
        let (bytes, starts) = raw_file(&frames);
        let reads = walk_logged(bytes, &starts);
        let windows = reads
            .iter()
            .filter(|&&(_, len)| len > HEADER_PROBE_SIZE)
            .count();
        assert_eq!(windows, 0, "{reads:?}");
    }

    /// Large frames then frames just below the threshold: the walk switches
    /// to windows within the sample ring's length and the streak of the
    /// transition.
    #[test]
    fn a_density_change_settles_within_the_sample_ring() {
        let small = usize::try_from(HEADER_WINDOW_DENSE_FRAME_BYTES).expect("threshold") - 1024;
        let mut frames = vec![(2 * 1024 * 1024, 0); 10];
        frames.extend(std::iter::repeat_n((small, 0), 40));
        let (bytes, starts) = raw_file(&frames);
        let reads = walk_logged(bytes, &starts);
        let transition = starts[11];
        assert!(
            reads
                .iter()
                .all(|&(at, len)| at >= transition || len <= HEADER_PROBE_SIZE),
            "a window before the transition: {reads:?}"
        );
        let deadline = starts[11 + HEADER_WINDOW_SAMPLE_FRAMES + FIRST_WINDOW_READ];
        assert!(
            reads
                .iter()
                .any(|&(at, len)| at <= deadline && len > HEADER_PROBE_SIZE),
            "no window within the ring of the transition: {reads:?}"
        );
    }

    /// The frame size the gate sees includes the header: payloads below the
    /// threshold behind headers that carry it above never read windows.
    #[test]
    fn header_bytes_count_toward_frame_density() {
        let (bytes, starts) = raw_file(&[(100 * 1024, 40 * 1024); 30]);
        let reads = walk_logged(bytes, &starts);
        // Probes, plus one exact read of each header's remainder past it.
        assert!(
            reads.iter().all(|&(_, len)| len <= 40 * 1024 + 64),
            "{reads:?}"
        );
    }

    /// A window that ends 1-3 bytes into a length prefix, or inside a
    /// header, is completed by the next read rather than ending the walk.
    /// The walk's first window opens at the data frame after the streak, so
    /// that frame's size places the window's end inside a uniform
    /// run.
    #[test]
    fn a_window_ending_inside_a_frame_does_not_end_the_walk() {
        let uniform = 10_000;
        let f = frame_len(uniform) as u64;
        for k in [1_u64, 2, 3, 6] {
            // Choose the window frame's size so the window's end lies k
            // bytes into a uniform frame.
            let mut opener = uniform;
            while (HEADER_WINDOW_SIZE as u64 - frame_len(opener) as u64) % f != k {
                opener += 1;
            }
            let mut frames = vec![(uniform, 0); FIRST_WINDOW_READ];
            frames.push((opener, 0));
            frames.extend(std::iter::repeat_n((uniform, 0), 200));
            let (bytes, starts) = raw_file(&frames);
            let reads = walk_logged(bytes, &starts);
            assert!(
                reads
                    .iter()
                    .any(|&(at, _)| starts.iter().any(|&s| at == s + k)),
                "k {k}: no read resumed {k} bytes into a frame: {reads:?}"
            );
        }
    }

    /// A clean tail of 0-3 bytes reads as the end inside a window as well.
    #[test]
    fn a_short_tail_inside_a_window_is_the_end() {
        for tail in 0..4 {
            let (mut bytes, starts) = raw_file(&[(10_000, 0); 20]);
            bytes.extend(std::iter::repeat_n(0xAA, tail));
            walk_logged(bytes, &starts);
        }
    }

    /// A file cut short after a window captured later frames: those frames
    /// are served from the window, and the walk still fails at the next
    /// read inside the captured extent rather than ending cleanly.
    #[test]
    fn a_shrink_after_a_window_still_fails_the_walk() {
        let (bytes, starts) = raw_file(&[(10_000, 0); 300]);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let size = bytes.len() as u64;
        let file = Arc::new(LoggedFile::new(bytes));
        let mut walker = super::HeaderWalker::over(
            Arc::clone(&file),
            size,
            std::path::Path::new("cut.pbf"),
            &host,
        )
        .accepting_partial_index();
        // Past the first window's opening frame.
        for _ in 0..=FIRST_WINDOW_READ + 1 {
            walker.next_header().expect("walk").expect("frame");
        }
        assert_eq!(walker.window_stats().windows, 1);
        let cut = 50;
        file.bytes
            .lock()
            .expect("bytes")
            .truncate(usize::try_from(starts[cut]).expect("start"));
        let mut walked = FIRST_WINDOW_READ + 2;
        let err = loop {
            match walker.next_header() {
                Ok(Some(_)) => walked += 1,
                Ok(None) => panic!("a shrunk file ended the walk cleanly"),
                Err(e) => break e,
            }
        };
        assert!(
            walked > cut,
            "the window's frames were not served: {walked}"
        );
        assert!(
            matches!(err.kind(), crate::ErrorKind::Io(io)
                if io.kind() == std::io::ErrorKind::UnexpectedEof),
            "{err:?}"
        );
    }

    /// Open a walk of `path` (`O_DIRECT` when `direct`), then grow the file
    /// by a copy of itself or cut its last ten bytes, then walk it.
    fn walk_after_change(path: &std::path::Path, direct: bool, grow: bool) -> super::Result<usize> {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let intact = std::fs::read(path)?;
        let change = || {
            if grow {
                use std::io::Write as _;
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(path)
                    .expect("open to grow");
                file.write_all(&intact).expect("grow");
            } else {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .expect("open to shrink")
                    .set_len(intact.len() as u64 - 10)
                    .expect("shrink");
            }
        };
        #[cfg(feature = "linux-direct-io")]
        if direct {
            let walker = super::HeaderWalker::open_direct(path, &host)?;
            change();
            return count_frames(walker);
        }
        assert!(!direct, "a direct walk needs linux-direct-io");
        let walker = super::HeaderWalker::open(path, &host)?;
        change();
        count_frames(walker)
    }

    /// The captured extent holds for every transport: bytes appended after
    /// open are not walked, and committed bytes that vanish after open fail
    /// the walk instead of ending it cleanly. The direct leg's witness is
    /// `open_direct`'s return type (a walker over `DirectPositional` or an
    /// error), so it counts no opens.
    #[test]
    fn the_walk_keeps_the_extent_captured_at_open() {
        let dir = crate::path_guard::tests::scratch();
        #[cfg_attr(not(feature = "linux-direct-io"), allow(unused_mut))]
        let mut transports = vec![false];
        #[cfg(feature = "linux-direct-io")]
        if crate::test_support::direct_reads_supported(dir.path(), "the direct transport") {
            transports.push(true);
        }
        let path = dir.path().join("extent.pbf");
        for direct in transports {
            write_index_pattern(&path, &[true, true, true]);
            let frames = walk_all(&path, false).expect("intact walk");
            assert_eq!(
                walk_after_change(&path, direct, true).expect("grown walk"),
                frames,
                "direct {direct}: a file grown after open walked further"
            );
            write_index_pattern(&path, &[true, true, true]);
            let err = walk_after_change(&path, direct, false)
                .expect_err("a file shrunk after open must fail the walk");
            assert!(
                matches!(err.kind(), crate::ErrorKind::Io(io)
                    if io.kind() == std::io::ErrorKind::UnexpectedEof),
                "direct {direct}: {err:?}"
            );
        }
    }

    /// A direct walk sees what a buffered one sees: the same metas and the
    /// same payload bytes, frame for frame, over frames at unaligned offsets
    /// and a file whose end is not block-aligned.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_walk_reads_what_a_buffered_walk_reads() {
        let dir = crate::path_guard::tests::scratch();
        if !crate::test_support::direct_reads_supported(dir.path(), "the whole test") {
            return;
        }
        let path = dir.path().join("walk.pbf");
        write_index_pattern(&path, &[true, false, true, true, false]);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        // The fixture is partially indexed on purpose (metas with and without
        // an index); the walks compared here are the transports, not the
        // command-input policy.
        let mut buffered = super::HeaderWalker::open(&path, &host)
            .expect("buffered")
            .accepting_partial_index();
        let before = direct_opens();
        let mut direct = super::HeaderWalker::open_direct(&path, &host)
            .expect("direct")
            .accepting_partial_index();
        assert_eq!(direct_opens(), before + 1);
        assert_eq!(direct.file_size(), buffered.file_size());
        let (mut a, mut b) = (
            crate::read::read_buf::ReadBuf::default(),
            crate::read::read_buf::ReadBuf::default(),
        );
        let mut frames = 0;
        while let Some(want) = buffered.next_header().expect("buffered walk") {
            let got = direct.next_header().expect("direct walk").expect("a frame");
            assert_eq!(
                (
                    got.blob_type,
                    got.frame_start,
                    got.blob_index,
                    got.data_offset
                ),
                (
                    want.blob_type,
                    want.frame_start,
                    want.blob_index,
                    want.data_offset
                )
            );
            let index = |i: Option<crate::blob_meta::BlobIndex>| {
                i.map(|i| (i.kind, i.min_id, i.max_id, i.count))
            };
            assert_eq!(
                (
                    got.data_size,
                    got.frame_size,
                    index(got.index),
                    &got.tagdata
                ),
                (
                    want.data_size,
                    want.frame_size,
                    index(want.index),
                    &want.tagdata
                )
            );
            let a = buffered
                .pread_data(want.data_offset, want.data_size, &mut a)
                .expect("buffered payload");
            let b = direct
                .pread_data(got.data_offset, got.data_size, &mut b)
                .expect("direct payload");
            assert_eq!(a, b, "payload of frame {frames}");
            frames += 1;
        }
        assert!(direct.next_header().expect("direct end").is_none());
        assert_eq!(frames, 6);
    }
    use crate::block_builder::{BlockBuilder, HeaderBuilder};
    use crate::writer::{Compression, PbfWriter};

    #[test]
    fn filtered_walk_reports_missing_indexes_once_across_walkers() {
        #[derive(Default)]
        struct Sink(std::sync::Mutex<Vec<&'static str>>);
        impl crate::host::DiagnosticSink for Sink {
            fn event(&self, event: &crate::host::Event<'_>) {
                self.0.lock().expect("sink").push(event.key);
            }
        }

        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("filtered.pbf");
        write_fixture(&path, true);
        let sink = std::sync::Arc::new(Sink::default());
        let diagnostics = crate::host::Diagnostics::new({
            let shared: std::sync::Arc<Sink> = std::sync::Arc::clone(&sink);
            shared
        });
        let index = crate::blob_meta::BlobIndex {
            kind: crate::ElementKind::Node,
            min_id: 1,
            max_id: 1,
            count: 1,
            bbox: None,
        };
        let host_owner = crate::host::Host {
            diagnostics,
            ..crate::host::Host::for_tests()
        };
        let host = host_owner.entered();
        let mut first = super::HeaderWalker::open(&path, &host).expect("walker");
        first.observe_filter_index(Some(&index));
        assert!(sink.0.lock().expect("sink").is_empty());
        // A later missing index must report even after an indexed first blob.
        first.observe_filter_index(None);
        first.observe_filter_index(None);
        let mut second = super::HeaderWalker::open(&path, &host).expect("walker");
        second.observe_filter_index(None);
        assert_eq!(
            *sink.0.lock().expect("sink"),
            ["reader.filter_without_indexdata"]
        );
        assert!(first.reported_unindexed_filter);
        assert!(second.reported_unindexed_filter);
    }

    #[test]
    fn open_preserves_not_found_error_kind() {
        let scratch = crate::path_guard::tests::scratch();
        let missing = scratch.path().join("missing.pbf");
        let result = super::HeaderWalker::open(&missing, &crate::host::Host::for_tests().entered());

        match result {
            Ok(_) => panic!("opening a missing file must fail"),
            Err(error) => assert!(matches!(
                error.kind(),
                crate::error::ErrorKind::Io(io_error)
                    if io_error.kind() == std::io::ErrorKind::NotFound
            )),
        }
    }

    fn write_fixture(path: &std::path::Path, with_data: bool) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().build().expect("header"))
            .expect("write header");
        if with_data {
            let mut block = BlockBuilder::new();
            block.add_node(1, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            writer
                .write_primitive_block(block.take().expect("take").expect("block"))
                .expect("write block");
        }
        writer.flush().expect("flush fixture");
    }

    /// A header, then one single-node data blob per entry of `indexed`,
    /// carrying indexdata where the entry is true.
    fn write_index_pattern(path: &std::path::Path, indexed: &[bool]) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().build().expect("header"))
            .expect("write header");
        let mut block = BlockBuilder::new();
        for (id, &with_index) in (1_i64..).zip(indexed) {
            block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            let bytes = block.take().expect("take").expect("block");
            if with_index {
                writer.write_primitive_block(bytes).expect("write block");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write block");
            }
        }
        writer.flush().expect("flush fixture");
    }

    fn walk_all(path: &std::path::Path, refusing: bool) -> super::Result<usize> {
        let mut walker =
            super::HeaderWalker::open(path, &crate::host::Host::for_tests().entered())?;
        if !refusing {
            walker = walker.accepting_partial_index();
        }
        let mut n = 0;
        while walker.next_header()?.is_some() {
            n += 1;
        }
        Ok(n)
    }

    /// A partially indexed file is the typed missing-indexdata error, located
    /// at the first data blob without indexdata, whichever kind comes first.
    /// Uniform files pass, and a walk that opted out never refuses.
    #[test]
    fn a_walk_stops_a_partially_indexed_file_at_its_first_unindexed_blob() {
        let dir = crate::path_guard::tests::scratch();
        // (pattern, blob ordinal of the first unindexed data blob; the header
        // is blob 0).
        for (pattern, first_unindexed) in [
            (&[true, true, false, true][..], 3_u64),
            (&[false, true][..], 1),
            (&[false, false, true][..], 1),
        ] {
            let path = dir.path().join("partial.pbf");
            write_index_pattern(&path, pattern);
            let err = walk_all(&path, true).expect_err("a partial index must be refused");
            assert!(
                matches!(err.kind(), crate::error::ErrorKind::MissingIndexdata { .. }),
                "{pattern:?}: {err:?}"
            );
            assert_eq!(err.blob_index(), Some(first_unindexed), "{pattern:?}");
            assert_eq!(err.source_path(), Some(path.as_path()), "{pattern:?}");
            assert_eq!(
                walk_all(&path, false).expect("an ordinary walk passes"),
                pattern.len() + 1,
                "{pattern:?}"
            );
        }
        // The refusal ends the walk: it does not resume at the next frame.
        let path = dir.path().join("partial-stop.pbf");
        write_index_pattern(&path, &[true, false, true]);
        let mut walker =
            super::HeaderWalker::open(&path, &crate::host::Host::for_tests().entered())
                .expect("walker");
        while let Ok(Some(_)) = walker.next_header() {}
        crate::test_support::assert_err_kind!(
            walker.next_header(),
            crate::ErrorKind::Internal { msg, .. } if msg == "frame walk used after a failed frame",
            "a refused walk resumed",
        );

        for pattern in [&[true, true][..], &[false, false][..], &[][..]] {
            let path = dir.path().join("uniform.pbf");
            write_index_pattern(&path, pattern);
            assert_eq!(
                walk_all(&path, true).expect("a uniform file passes"),
                pattern.len() + 1,
                "{pattern:?}"
            );
        }
    }

    /// The shared EOF policy through the pread source, which recognises the
    /// tolerated tail from the captured file size without reading it.
    ///
    /// `read::frame` owns one policy - a 0-3 byte tail at a frame boundary is
    /// clean EOF, a complete 4-byte prefix is a committed frame - and
    /// `PreadSource::fill` is where the walk decides how short the tail is,
    /// so a unit test over a stream source cannot reach it. Without this
    /// test the walk could drift back to erroring on a tolerated tail, or to
    /// swallowing a committed frame as EOF, with both gates green.
    #[test]
    fn the_walk_tolerates_a_short_tail_but_not_a_complete_prefix() {
        let dir = crate::path_guard::tests::scratch();
        let base = dir.path().join("base.pbf");
        write_fixture(&base, true);
        let good = std::fs::read(&base).expect("read fixture");

        let count_headers = |path: &std::path::Path| -> super::Result<usize> {
            let mut walker =
                super::HeaderWalker::open(path, &crate::host::Host::for_tests().entered())?;
            let mut n = 0;
            while walker.next_header()?.is_some() {
                n += 1;
            }
            Ok(n)
        };

        let baseline = count_headers(&base).expect("the intact fixture walks");
        assert!(baseline >= 2, "fixture must have header + data blobs");

        for tail in 0..4usize {
            let path = dir.path().join(format!("tail{tail}.pbf"));
            let mut bytes = good.clone();
            bytes.extend(std::iter::repeat_n(0xAAu8, tail));
            std::fs::write(&path, &bytes).expect("write tail fixture");
            assert_eq!(
                count_headers(&path).unwrap_or_else(|e| panic!("{tail}-byte tail: {e:?}")),
                baseline,
                "a {tail}-byte tail must read as clean EOF after every real blob"
            );
        }

        // A complete prefix is a committed frame. 0xFFFFFFFF is the
        // unbounded-allocation case `check_header_len` exists for.
        let path = dir.path().join("tail4.pbf");
        let mut bytes = good.clone();
        bytes.extend_from_slice(&[0xFFu8; 4]);
        std::fs::write(&path, &bytes).expect("write committed-frame fixture");
        crate::test_support::assert_err_kind!(
            count_headers(&path),
            crate::ErrorKind::Blob(crate::BlobError::HeaderTooBig { .. }),
            "a complete prefix must not be excused as EOF"
        );
    }

    /// A walk over `file` whose size was captured as `size`: probing (the
    /// speculative helpers') or not.
    fn source_walk<P: super::Positional>(
        file: &std::sync::Arc<P>,
        size: u64,
        probing: bool,
    ) -> crate::read::frame::Frames<super::PreadSource<P>> {
        let file = std::sync::Arc::clone(file);
        let source = if probing {
            super::PreadSource::probing_from(file, size, 0)
        } else {
            super::PreadSource::new(file, size)
        };
        let fields = crate::read::frame::HeaderFields {
            tagdata: false,
            indexdata: false,
            waymembers: false,
        };
        crate::read::frame::Frames::new(source, Some(0), fields)
    }

    /// Walk to the end, header then payload skip: the frame count, or the
    /// first error.
    fn walk_skipping<P: super::Positional>(
        walk: &mut crate::read::frame::Frames<super::PreadSource<P>>,
    ) -> super::Result<usize> {
        let mut n = 0;
        while walk.next_header()?.is_some() {
            walk.skip_payload()?;
            n += 1;
        }
        Ok(n)
    }

    /// A probe is an optimisation: when the 4 KiB probe fails inside a
    /// payload the walk never needs, a probing walk retries with exactly the
    /// prefix bytes it still wants and reads the header exactly, so the
    /// failure is not the walk's. A walk that is not probing retries the
    /// same way.
    #[test]
    fn a_probing_walk_retries_a_failed_probe_with_the_prefix_alone() {
        let (bytes, starts) = raw_file(&[(64 * 1024, 0), (64 * 1024, 0)]);
        let size = bytes.len() as u64;
        // Inside data frame 1's payload, past its header, within the probes
        // taken at frame 0 and at frame 1.
        let payload_1 = starts[1] + (frame_len(64 * 1024) - 64 * 1024) as u64;
        let file = std::sync::Arc::new(LoggedFile {
            failing: Some(payload_1 + 100..payload_1 + 101),
            ..LoggedFile::new(bytes)
        });
        let mut walk = source_walk(&file, size, true);
        assert_eq!(walk_skipping(&mut walk).expect("the probing walk"), 3);
        let reads = file.reads.lock().expect("reads").clone();
        for &start in &starts[..2] {
            assert!(
                reads.contains(&(start, super::HEADER_PROBE_SIZE)),
                "the probe at {start}: {reads:?}"
            );
            assert!(
                reads.contains(&(start, 4)),
                "the prefix retry at {start}: {reads:?}"
            );
        }
        // The frame past the failing bytes probes them no more.
        assert!(!reads.contains(&(starts[2], 4)), "{reads:?}");

        // A walk that may read windows retries the same way: the failing
        // bytes are a payload it passes over, which owes no readability.
        let mut walk = source_walk(&file, size, false);
        assert_eq!(walk_skipping(&mut walk).expect("the windowed walk"), 3);
    }

    /// On dense frames a windowed walk reads windows; a window that
    /// fails on a byte inside a payload it passes over is retried for the
    /// header bytes alone, and the walk completes: a rejected payload owes
    /// no readability, windows or not.
    #[test]
    fn a_failed_window_over_a_passed_payload_is_retried_for_the_header_alone() {
        const PAYLOAD: usize = 8 * 1024;
        let (bytes, starts) = raw_file(&vec![(PAYLOAD, 0); 400]);
        let size = bytes.len() as u64;
        let payload_300 = starts[300] + (frame_len(PAYLOAD) - PAYLOAD) as u64;
        let failing = payload_300 + 10..payload_300 + 11;
        let file = std::sync::Arc::new(LoggedFile {
            failing: Some(failing.clone()),
            ..LoggedFile::new(bytes)
        });
        let mut walk = source_walk(&file, size, false);
        assert_eq!(walk_skipping(&mut walk).expect("the windowed walk"), 401);
        assert!(walk.src.stats.windows > 0, "no window was read");
        let reads = file.reads.lock().expect("reads").clone();
        assert!(
            reads.iter().any(|&(at, len)| {
                len > super::HEADER_PROBE_SIZE
                    && at < failing.end
                    && failing.start < at + len as u64
            }),
            "no window covered the failing byte: {reads:?}"
        );
    }

    /// A probing walk reads a short tail instead of recognising it from the
    /// captured size, through `Positional::read_upto`. The trait's default
    /// (the `O_DIRECT` transport's) backs off from the full prefix through
    /// end-of-file until a read succeeds. A tail inside the captured size is
    /// the clean end; bytes past it are recorded as the size understating
    /// the file; and a failing tail read is the walk's error.
    #[test]
    fn a_probing_walk_reads_its_tail_through_the_default_read_upto() {
        let (frames, _) = raw_file(&[(64, 0)]);
        let end = frames.len() as u64;
        let mut tailed = frames.clone();
        tailed.extend_from_slice(&[0xAA, 0xAA]);

        let file = std::sync::Arc::new(LoggedFile::new(tailed.clone()));
        let mut walk = source_walk(&file, end + 2, true);
        assert_eq!(walk_skipping(&mut walk).expect("a captured tail"), 2);
        assert!(!walk.src.read_past_size());
        let reads = file.reads.lock().expect("reads").clone();
        assert_eq!(reads[reads.len() - 3..], [(end, 4), (end, 3), (end, 2)]);

        let file = std::sync::Arc::new(LoggedFile::new(tailed.clone()));
        let mut walk = source_walk(&file, end, true);
        assert_eq!(walk_skipping(&mut walk).expect("an uncaptured tail"), 2);
        assert!(walk.src.read_past_size());

        let file = std::sync::Arc::new(LoggedFile {
            failing: Some(end..end + 1),
            ..LoggedFile::new(tailed)
        });
        let mut walk = source_walk(&file, end + 2, true);
        crate::test_support::assert_err_kind!(
            walk_skipping(&mut walk),
            crate::ErrorKind::Io(e) if e.raw_os_error() == Some(libc::EIO),
        );
    }
}
