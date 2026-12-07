//! The positional mode of [`FileReader`](crate::file_reader::FileReader): a
//! regular file read by position, for a frame walk that decides frames from
//! their headers and must not fetch the payloads it rejects.
//!
//! A buffered stream that seeks over a payload still reads it: the one-byte
//! sentinel after the seek refills the 256 KiB buffer at the far side, and
//! `POSIX_FADV_SEQUENTIAL` readahead follows. On a planet file that is most
//! of the file for a selection that keeps a few percent of it
//! (`reference/performance/read-pipeline.md`, "Positional filtered read").
//! Here nothing streams:
//!
//! - a length prefix and a `BlobHeader` come from a [`HEADER_PROBE_SIZE`]
//!   probe read by exact `pread` at the walk's position, clipped to the size
//!   captured when the mode was entered, kept across skips (a later header
//!   inside it costs no syscall); a source built with windows
//!   ([`Acquisition::windows`]) reads a [`HEADER_WINDOW_SIZE`] window instead
//!   while its recent frames are dense;
//! - a payload skip is the check of the payload's declared extent against
//!   that size: no read;
//! - a kept payload is read by exact `pread` at its declared length, whether
//!   or not the extent runs past the captured size, so an I/O error in the
//!   bytes that exist comes before the truncation, as on the stream.
//!
//! The frame walk (`read::frame::Frames`) says which of the three it is
//! asking for: the prefix through `FrameSource::fill`, the header and the
//! payload through the two appends a `Frames<FileReader>` carries. Every
//! framing rule, error and location stays the walk's.
//!
//! # What is read
//!
//! A rejected payload is skipped by its extent, without a payload read of
//! its own, and gets no envelope check, so a malformed or unreadable payload
//! there is not reported; its framing and declared extent still are. Its
//! bytes can still be touched incidentally: by a probe or window that spans
//! it, by kernel readahead on a source that keeps the open's advice, by
//! `O_DIRECT` alignment, and by the page or folio granularity of the
//! kernel's reads. A probe or window that fails is retried for exactly the
//! bytes the walk needs, so such incidental reads never fail a walk.
//!
//! # Windows
//!
//! The walk is a dependency chain: frame N+1's offset comes from frame N's
//! header, so on a cold file of small frames each probe is one device
//! latency with nothing else in flight. The pipeline's and the commands' walks
//! probe ([`Acquisition::PROBES_RANDOM`]); whether their speculative helpers
//! (`read::positional`) run does not change that. Only the public seekable
//! reader asks for windows ([`Acquisition::WINDOWS_SEQUENTIAL`]): while
//! the mean of the last [`HEADER_WINDOW_SAMPLE_FRAMES`] completed frames is
//! below [`HEADER_WINDOW_DENSE_FRAME_BYTES`], and after
//! [`HEADER_WINDOW_STREAK`] dense refills in a row, a refill reads one
//! [`HEADER_WINDOW_SIZE`] window covering many frames. The frame walk reports
//! each completed frame's extent ([`PositionalSource::frame_done`]), kept or
//! skipped, so density is measured on the frames themselves; the OSMHeader
//! does not count. A reposition forgets the samples.
//!
//! # The size
//!
//! The input's bytes must not change during the read
//! (`reference/truncation-handling.md`, Stance). The size is captured when
//! the mode is entered and every extent is checked against it. Two mutation
//! cases are refused at the input's path: a read that returns bytes past the
//! captured size (the file grew), and a file found shorter than the captured
//! size when the walk reaches its clean end (the file shrank). A rewrite in
//! place is not detected.

use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use crate::error::{Error, Location};
use crate::tunables::HEADER_PROBE_SIZE;
#[cfg(doc)]
use crate::tunables::{
    HEADER_WINDOW_DENSE_FRAME_BYTES, HEADER_WINDOW_SAMPLE_FRAMES, HEADER_WINDOW_SIZE,
    HEADER_WINDOW_STREAK,
};

use super::header_density::HeaderDensity;
use crate::tunables::{HEADER_WINDOW_LEAD_BYTES, SEEKABLE_RANDOM_AFTER_SKIPS};

use super::header_walker::Positional as _;

/// How a walk entering the positional mode acquires its bytes
/// (`FileReader::into_positional`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Acquisition {
    /// Advise a buffered file `POSIX_FADV_RANDOM` on entry, so kernel
    /// readahead does not pull in the payloads the walk passes over. Without
    /// it the open's own advice stands: a reader that reads most of what it
    /// reaches keeps the kernel's readahead over its runs of kept frames.
    pub(crate) random_advice: bool,
    /// Read header windows over dense frames (see the module doc). Ignored
    /// on `O_DIRECT`.
    pub(crate) windows: bool,
}

impl Acquisition {
    /// Probes, readahead advised off: the walks of the pipeline and the
    /// commands.
    pub(crate) const PROBES_RANDOM: Self = Self {
        random_advice: true,
        windows: false,
    };

    /// Windows over dense frames, sequential advice from the open, switched
    /// to `RANDOM` over long runs of skipped sparse frames
    /// (`PositionalSource::set_random`): the
    /// public seekable reader, which serves plain iteration as well as
    /// header walks.
    pub(crate) const WINDOWS_SEQUENTIAL: Self = Self {
        random_advice: false,
        windows: true,
    };
}

/// A regular file read by position (see the module doc).
pub(crate) struct PositionalSource {
    file: Arc<File>,
    /// The `O_DIRECT` transport, owned by this reader; `None` for a buffered
    /// file read through the page cache.
    #[cfg(feature = "linux-direct-io")]
    direct: Option<super::direct_positional::DirectPositional>,
    /// The input's size when the mode was entered.
    size: u64,
    /// The walk's position.
    pos: u64,
    /// The current probe: `window_len` bytes of the file read at
    /// `window_at`.
    window: Vec<u8>,
    window_at: u64,
    window_len: usize,
    /// The input's path, which the size refusals name.
    path: Option<Arc<Path>>,
    /// The end of the last frame whose payload was accounted for (read or
    /// passed over): where the walk's completed prefix ends, which bounds
    /// its speculative helpers (`read::positional`).
    frontier: Arc<super::frontier::Frontier>,
    /// What the helpers read for this walk on `O_DIRECT` input, consulted
    /// before each exact read there.
    caches: Arc<super::positional::Caches>,
    /// The invocation this walk's reads count into.
    permit: crate::host::Permit,
    /// The clean end was reached and checked: every later fill is empty.
    ended: bool,
    /// The window decision, when dense frames read windows
    /// ([`Acquisition::windows`], on a buffered file); `None` for a walk
    /// that only probes.
    density: Option<HeaderDensity>,
    /// The advice the walk last asked for, `POSIX_FADV_RANDOM` when set
    /// ([`Self::set_random`]): the requested state, attempted once per
    /// change. A refused advice is counted, not retried, so the kernel's
    /// advice can differ from it.
    random: bool,
    /// Payloads passed over sparse frames in a row.
    sparse_skips: u32,
}

impl PositionalSource {
    /// `file`, of `size` bytes, read from `pos`, its reads counted into
    /// `permit`'s invocation; windows over dense frames when `windows` and
    /// the file is buffered.
    pub(crate) fn new(
        file: Arc<File>,
        #[cfg(feature = "linux-direct-io")] direct: Option<
            super::direct_positional::DirectPositional,
        >,
        size: u64,
        pos: u64,
        path: Option<Arc<Path>>,
        permit: crate::host::Permit,
        windows: bool,
    ) -> Self {
        #[cfg(feature = "linux-direct-io")]
        let windows = windows && direct.is_none();
        Self {
            file,
            #[cfg(feature = "linux-direct-io")]
            direct,
            size,
            pos,
            window: Vec::new(),
            window_at: 0,
            window_len: 0,
            path,
            frontier: Arc::new(super::frontier::Frontier::new(pos)),
            caches: Arc::default(),
            permit,
            ended: false,
            density: windows.then(HeaderDensity::default),
            random: false,
            sparse_skips: 0,
        }
    }

    /// The walk's position: where the next read starts. Known whatever
    /// state the frame walk over this source is in.
    pub(crate) fn position(&self) -> u64 {
        self.pos
    }

    /// The input's size captured when the mode was entered.
    pub(crate) fn captured_size(&self) -> u64 {
        self.size
    }

    /// Move the walk to `pos`, which the caller validated. The clean-end
    /// latch is dropped, so an end there is observed again; a target past
    /// the captured size is allowed and reads as the end (see
    /// [`Self::fill`]). The probe or window is kept: it holds bytes of the
    /// file read inside the captured size, served at whatever position they
    /// cover, so a seek back into it reads nothing again (a file changed in
    /// place meanwhile is outside the contract, and its end is observed by
    /// `fill`, not by the window). The density samples describe the region
    /// the walk was in, so a move forgets them; a seek to where the walk
    /// stands keeps them.
    pub(crate) fn reposition(&mut self, pos: u64) {
        let moved = pos != self.pos;
        self.pos = pos;
        self.ended = false;
        if moved && let Some(density) = &mut self.density {
            density.reset();
        }
        if moved {
            self.sparse_skips = 0;
            self.set_random(false);
        }
    }

    /// A frame of `len` bytes (prefix, header and payload) completed, read
    /// or passed over; `header` when it was the OSMHeader, which is no
    /// evidence of the data frames' density. Told by the frame walk, which
    /// knows each frame's extent.
    pub(crate) fn frame_done(&mut self, len: u64, header: bool) {
        if let Some(density) = &mut self.density
            && !header
        {
            density.sample(len);
        }
    }

    /// What this walk's speculative helpers need (`read::positional`): the
    /// file, its captured size, the walk's completed prefix and the caches
    /// it consults.
    pub(crate) fn seed(&self) -> super::positional::Seed {
        super::positional::Seed {
            file: Arc::clone(&self.file),
            size: self.size,
            frontier: Arc::clone(&self.frontier),
            direct_align: self.direct_align(),
            caches: Arc::clone(&self.caches),
        }
    }

    /// The open file.
    pub(crate) fn file(&self) -> &Arc<File> {
        &self.file
    }

    /// Whether this reads through the page cache.
    pub(crate) fn is_buffered(&self) -> bool {
        #[cfg(feature = "linux-direct-io")]
        {
            self.direct.is_none()
        }
        #[cfg(not(feature = "linux-direct-io"))]
        {
            true
        }
    }

    /// The `O_DIRECT` alignment, `None` for a buffered file.
    pub(crate) fn direct_align(&self) -> Option<usize> {
        #[cfg(feature = "linux-direct-io")]
        {
            self.direct
                .as_ref()
                .map(super::direct_positional::DirectPositional::align)
        }
        #[cfg(not(feature = "linux-direct-io"))]
        {
            None
        }
    }

    /// An exact header read: on `O_DIRECT` input served from a helper's
    /// read of exactly this range when one is held.
    fn pread_exact(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        #[cfg(feature = "linux-direct-io")]
        if let Some(direct) = &self.direct {
            let pipeline = &self.permit.metrics().pipeline;
            if self.caches.probes.take(buf, offset) {
                pipeline.positional_probe_cache_hits.fetch_add(1, Relaxed);
                return Ok(());
            }
            let began = std::time::Instant::now();
            let read = direct.read_exact_at(buf, offset);
            pipeline.positional_probe_cache_misses.fetch_add(1, Relaxed);
            pipeline
                .positional_probe_miss_wait_ns
                .fetch_add(elapsed_ns(began), Relaxed);
            return read;
        }
        self.file.pread_exact(buf, offset)
    }

    /// A header probe of `buf.len()` bytes at the position, of which the
    /// walk needs `exact` (the fault plan sees both, and can fail it).
    fn probe(&self, buf: &mut [u8], exact: usize) -> io::Result<()> {
        #[cfg(pbfhogg_test_hooks)]
        if let Some(e) = self
            .permit
            .faults()
            .on_positional_probe(self.pos, buf.len(), exact)
        {
            return Err(e);
        }
        let _ = exact;
        self.pread_exact(buf, self.pos)
    }

    /// The walk's own exact read of `n` payload bytes at `offset`, appended
    /// to `out`, which a failure leaves as it was.
    fn pread_body(&self, n: usize, offset: u64, out: &mut Vec<u8>) -> io::Result<()> {
        #[cfg(pbfhogg_test_hooks)]
        if let Some(e) = self.permit.faults().on_positional_body_read() {
            return Err(e);
        }
        #[cfg(feature = "linux-direct-io")]
        if let Some(direct) = &self.direct {
            let began = std::time::Instant::now();
            let read = direct.append_exact_at(n, offset, out);
            self.permit
                .metrics()
                .pipeline
                .positional_direct_body_wait_ns
                .fetch_add(elapsed_ns(began), Relaxed);
            return read;
        }
        append_exact_at(&self.file, n, offset, out)
    }

    fn read_upto(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        #[cfg(feature = "linux-direct-io")]
        if let Some(direct) = &self.direct {
            return direct.read_upto(buf, offset);
        }
        self.file.read_upto(buf, offset)
    }

    /// Whether the file holds bytes at `offset`, read past every cutoff of
    /// this mode: `None` when the read fails.
    pub(crate) fn holds_bytes_at(&self, offset: u64) -> Option<bool> {
        let mut byte = [0_u8; 1];
        self.read_upto(&mut byte, offset).ok().map(|n| n > 0) // ok-deliberate: no evidence either way
    }

    fn remaining(&self) -> u64 {
        self.size.saturating_sub(self.pos)
    }

    /// The probe's bytes from the position on, if the position lies inside
    /// it.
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

    /// Probe at the position, which lies inside the captured extent: one
    /// exact read of up to [`HEADER_PROBE_SIZE`], or of up to
    /// [`HEADER_WINDOW_SIZE`] on a source with windows once
    /// [`HEADER_WINDOW_STREAK`] dense refills in a row have come (see
    /// [`HeaderDensity::dense`]); a sparse refill ends the streak. The bytes
    /// past the `need` the caller wants may belong to a payload the walk
    /// never reads, and a failure there must not become an error a walk
    /// reading only what it needs would not see, so a failed probe is
    /// retried for exactly `need`. An I/O error cannot say which bytes
    /// caused it, so the narrower read is authoritative: a transient error in
    /// the needed bytes that the retry does not meet goes unreported, as
    /// under any read-ahead.
    ///
    /// A window that read whole advises `WILLNEED` over the
    /// [`HEADER_WINDOW_LEAD_BYTES`] after it, clipped to the captured size:
    /// a sustained dense walk reads nearly every byte, and the advice put the
    /// cold dense walk back at the old stream's speed where windows alone
    /// did not (`reference/performance/read-pipeline.md`, "The public
    /// seekable reader"). The advice can reach into a large payload that
    /// follows the dense region, and a seek does not withdraw it; it reads
    /// nothing the walk reports and a failed one is only counted.
    fn refill(&mut self, need: usize) -> io::Result<()> {
        let remaining = usize::try_from(self.remaining()).unwrap_or(usize::MAX);
        let (mut size, is_window) = match &mut self.density {
            Some(density) => density.next_read(remaining),
            None => (remaining.min(HEADER_PROBE_SIZE), false),
        };
        if is_window {
            // Dense frames, read nearly whole: sequential readahead again,
            // before this window's read.
            self.sparse_skips = 0;
            self.set_random(false);
        }
        self.window.resize(size, 0);
        let window = std::mem::take(&mut self.window);
        let mut window = window;
        let exact = need.min(remaining);
        if let Err(err) = self.probe(&mut window, exact) {
            // An exact read reports its own error. A short probe is retried
            // like any other failure: a shrink it may show is refused at the
            // walk's clean end (`check_shrink`), at the input, if no exact
            // read meets it first.
            if size <= exact {
                self.window = window;
                self.window_len = 0;
                return Err(err);
            }
            size = exact;
            window.truncate(size);
            if let Err(err) = self.probe(&mut window, exact) {
                self.window = window;
                self.window_len = 0;
                return Err(err);
            }
        }
        self.window = window;
        self.window_at = self.pos;
        self.window_len = size;
        if is_window && size > exact {
            let after = self.pos + size as u64;
            let lead = self
                .size
                .saturating_sub(after)
                .min(HEADER_WINDOW_LEAD_BYTES);
            if lead > 0 {
                crate::fadvise::will_need(&self.file, after, lead, self.permit.handle());
            }
        }
        Ok(())
    }

    /// The bytes at the position for a length prefix (`FrameSource::fill`):
    /// up to `buf.len()`, short only at the end of the input. A tail the
    /// captured size calls too short for a prefix is read, so the end is
    /// observed as a stream observes it; there the growth and shrink
    /// refusals are decided. A position past the captured size (where a
    /// seek put the walk) reads as the end after the shrink check, with no
    /// read there: what lies past the size the mode captured is not part of
    /// the input.
    pub(crate) fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ended {
            return Ok(0);
        }
        if self.pos > self.size {
            self.ended = true;
            self.check_shrink()?;
            return Ok(0);
        }
        let remaining = self.remaining();
        if remaining < buf.len() as u64 {
            // remaining < buf.len(), a usize.
            #[allow(clippy::cast_possible_truncation)]
            let remaining = remaining as usize;
            let got = self.read_upto(buf, self.pos)?;
            if got > remaining {
                return Err(self.read_past_size());
            }
            if got < buf.len() {
                self.ended = true;
                self.check_shrink()?;
            }
            self.pos += got as u64;
            return Ok(got);
        }
        let mut filled = 0;
        while filled < buf.len() {
            if self.windowed().is_empty() {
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

    /// Append up to `n` header bytes to `out`, clipped to the captured
    /// extent: a shortfall is the walk's header truncation.
    pub(crate) fn append_header(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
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
            self.read_exact_into(rest, out)?;
        }
        Ok(take)
    }

    /// Append the `n` bytes of a kept payload to `out`, read at their
    /// declared length whatever the captured size says: an I/O error in the
    /// bytes that exist is that error, a short read is `UnexpectedEof` (the
    /// walk's payload truncation), and bytes returned past the captured size
    /// are the growth refusal.
    pub(crate) fn append_payload(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
        self.sparse_skips = 0;
        self.set_random(false);
        let start = out.len();
        // On O_DIRECT input a body a helper read whole for this frame is
        // moved in (into an empty `out`, the blob read's own buffer) rather
        // than read again; its bytes are those of the same open file. A
        // payload the probe already holds whole is served from the probe
        // first, never waiting on a helper's read of bytes in hand; the
        // frame's completion below retires whatever a helper holds for it.
        let probed = self.windowed().len() >= n;
        #[cfg(feature = "linux-direct-io")]
        let (cached, cause, waited_ns) = if self.direct.is_some() && !probed {
            match self.caches.bodies.take_whole(self.pos, n, &self.caches) {
                (super::positional::Taken::Body(body), waited) => (Some(body), None, waited),
                (cause, waited) => (None, Some(cause), waited),
            }
        } else {
            (None, None, 0)
        };
        #[cfg(not(feature = "linux-direct-io"))]
        let (cached, waited_ns): (Option<Vec<u8>>, u64) = (None, 0);
        let from_helper = cached.is_some();
        if let Some(body) = cached {
            if out.is_empty() {
                *out = body;
            } else {
                out.extend_from_slice(&body);
            }
        } else {
            out.reserve(n);
            let have = self.windowed();
            let from_window = have.len().min(n);
            out.extend_from_slice(&have[..from_window]);
            let rest = n - from_window;
            if rest > 0 {
                let at = self.pos + from_window as u64;
                if let Err(e) = self.pread_body(rest, at, out) {
                    out.truncate(start);
                    return Err(e);
                }
            }
        }
        self.pos += n as u64;
        let pipeline = &self.permit.metrics().pipeline;
        pipeline.positional_body_reads.fetch_add(1, Relaxed);
        pipeline.positional_body_bytes.fetch_add(n as u64, Relaxed);
        if waited_ns > 0 {
            pipeline.positional_body_helper_waits.fetch_add(1, Relaxed);
            pipeline
                .positional_body_helper_wait_ns
                .fetch_add(waited_ns, Relaxed);
        }
        let source = if from_helper {
            &pipeline.positional_body_from_helper
        } else if probed {
            &pipeline.positional_body_from_probe
        } else {
            &pipeline.positional_body_walk_reads
        };
        source.fetch_add(1, Relaxed);
        #[cfg(feature = "linux-direct-io")]
        if let Some(cause) = cause {
            use super::positional::Taken;
            let counter = match cause {
                Taken::Absent | Taken::Body(_) => &pipeline.positional_body_absent,
                Taken::Unclaimed => &pipeline.positional_body_taken_over,
                Taken::Failed => &pipeline.positional_body_failed,
                Taken::Stopped => &pipeline.positional_body_stopped,
            };
            counter.fetch_add(1, Relaxed);
        }
        if self.pos > self.size {
            return Err(self.read_past_size());
        }
        self.completed();
        Ok(n)
    }

    /// A frame ends at the position: advance the walk's completed prefix,
    /// which bounds the helpers, and retire the bodies held for frames it
    /// passed.
    fn completed(&self) {
        self.frontier.advance(self.pos);
        if !self.is_buffered() {
            self.caches.bodies.retire(self.pos);
        }
    }

    /// Read exactly `n` header bytes at the position onto the end of `out`,
    /// advancing past them; on failure `out` is left as it was.
    fn read_exact_into(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let start = out.len();
        out.resize(start + n, 0);
        if let Err(e) = self.pread_exact(&mut out[start..], self.pos) {
            out.truncate(start);
            return Err(e);
        }
        self.pos += n as u64;
        Ok(())
    }

    /// Pass over `n` payload bytes: the check of their extent against the
    /// captured size, `UnexpectedEof` when it runs past it.
    pub(crate) fn skip(&mut self, n: u64) -> io::Result<()> {
        if n > self.remaining() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if self
            .density
            .as_ref()
            .is_some_and(HeaderDensity::settled_sparse)
        {
            self.sparse_skips = self.sparse_skips.saturating_add(1);
            if self.sparse_skips >= SEEKABLE_RANDOM_AFTER_SKIPS {
                self.set_random(true);
            }
        } else {
            self.sparse_skips = 0;
        }
        self.pos += n;
        self.completed();
        Ok(())
    }

    /// On a walk that reads windows (the public seekable reader), set the
    /// open file description's advice: `POSIX_FADV_RANDOM` once
    /// [`SEEKABLE_RANDOM_AFTER_SKIPS`] payloads in a row were passed over
    /// sparse frames (the walk is passing large payloads it will not read,
    /// and readahead past each probe would fetch them), and
    /// `POSIX_FADV_SEQUENTIAL` again at the first payload it reads (before
    /// its read), at a window (dense frames, read nearly whole; before the
    /// window's read), and at a seek that moves. A walk that keeps a frame
    /// more often than every `SEEKABLE_RANDOM_AFTER_SKIPS` frames stays
    /// sequential throughout.
    /// The description is this reader's own, so no other reader's readahead
    /// changes; the page cache keeps what readahead already fetched. Only a
    /// change is advised, so a walk that stays in one regime advises once.
    fn set_random(&mut self, on: bool) {
        if self.random == on || self.density.is_none() {
            return;
        }
        self.random = on;
        let hint = if on {
            crate::fadvise::Hint::Random
        } else {
            crate::fadvise::Hint::Sequential
        };
        crate::fadvise::advise(&self.file, 0, 0, hint, self.permit.handle());
    }

    /// The refusal of a read that returned bytes past the captured size,
    /// located at the input, carried through `io::Error`.
    #[cold]
    fn read_past_size(&self) -> io::Error {
        let err = Error::io_kind(
            io::ErrorKind::InvalidData,
            format!(
                "the input's reads returned bytes past its reported size of {} bytes",
                self.size
            ),
        )
        .locate(Location::new(self.path.as_ref(), None, None));
        carried(err)
    }

    /// At the clean end: refuse a file found shorter than the captured size.
    /// An `fstat` that fails says nothing about the size.
    fn check_shrink(&self) -> io::Result<()> {
        let Ok(metadata) = self.file.metadata() else {
            return Ok(()); // ok-deliberate: no evidence of a shrink
        };
        let now = metadata.len();
        if now >= self.size {
            return Ok(());
        }
        let err = Error::io_kind(
            io::ErrorKind::UnexpectedEof,
            format!(
                "the input shrank from {} to {now} bytes during the read",
                self.size
            ),
        )
        .locate(Location::new(self.path.as_ref(), None, None));
        Err(carried(err))
    }
}

/// Append exactly the `n` bytes of `file` at `offset` to `out`, read into its
/// spare capacity. A failure leaves `out` as it was.
fn append_exact_at(file: &File, n: usize, offset: u64, out: &mut Vec<u8>) -> io::Result<()> {
    out.reserve(n);
    read_exact_uninit(file, &mut out.spare_capacity_mut()[..n], offset)?;
    // Safety: the read initialised the `n` bytes past the length, which the
    // reservation made part of the capacity.
    unsafe { out.set_len(out.len() + n) };
    Ok(())
}

/// Fill `dst` with the bytes of `file` at `offset`: `FileExt::read_exact_at`
/// takes initialised bytes only, so it would have every payload written
/// twice. `UnexpectedEof` when the file ends first. `Ok` means every byte of
/// `dst` is initialised.
fn read_exact_uninit(
    file: &File,
    mut dst: &mut [MaybeUninit<u8>],
    mut offset: u64,
) -> io::Result<()> {
    // `off_t` can be 32 bits where `pread64` exists: std's own choice.
    #[cfg(not(any(
        all(target_os = "linux", not(target_env = "musl")),
        target_os = "android",
        target_os = "hurd"
    )))]
    use libc::{off_t, pread};
    #[cfg(any(
        all(target_os = "linux", not(target_env = "musl")),
        target_os = "android",
        target_os = "hurd"
    ))]
    use libc::{off64_t as off_t, pread64 as pread};
    use std::os::unix::io::AsRawFd as _;
    // loop-ends: each pass fills bytes, fails, or was interrupted by a signal
    while !dst.is_empty() {
        let at =
            off_t::try_from(offset).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // The crate's one `pread` call.
        #[allow(clippy::disallowed_methods)]
        // Safety: the pointer and length are those of `dst`, borrowed
        // exclusively for the call, as the borrow of `file` keeps the
        // descriptor open.
        let got = unsafe { pread(file.as_raw_fd(), dst.as_mut_ptr().cast(), dst.len(), at) };
        match usize::try_from(got) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(got) => {
                // The caller trusts this count for which bytes are initialised.
                assert!(
                    got <= dst.len(),
                    "pread returned more than it was asked for"
                );
                dst = &mut std::mem::take(&mut dst)[got..];
                offset += got as u64;
            }
            Err(_) => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "linux-direct-io")]
fn elapsed_ns(began: std::time::Instant) -> u64 {
    u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// `err`, already located at the input, carried through the `io::Error` the
/// frame walk's sources return: `Error::from` unwraps it whole, and a
/// location already attached is kept when the walk locates it at a frame.
/// The carrier's kind is never `UnexpectedEof`, which the walk would read as
/// its own truncation.
fn carried(err: Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::tunables::{
        HEADER_WINDOW_DENSE_FRAME_BYTES, HEADER_WINDOW_SAMPLE_FRAMES, HEADER_WINDOW_SIZE,
        HEADER_WINDOW_STREAK,
    };

    /// The bytes asked for land after what the buffer held. A file that ends
    /// inside them, and an offset no read can name, are refused and leave the
    /// buffer as it was.
    #[test]
    fn an_appended_read_is_exact_or_leaves_the_buffer() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("in.bin");
        let bytes: Vec<u8> = (0..=250).cycle().take(100_000).collect();
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();

        let mut out = b"held".to_vec();
        append_exact_at(&file, 90_000, 7, &mut out).unwrap();
        assert_eq!(&out[..4], b"held");
        assert_eq!(&out[4..], &bytes[7..90_007]);

        append_exact_at(&file, 0, 7, &mut out).unwrap();
        assert_eq!(out.len(), 90_004);

        // Ten bytes are there to be read before the end.
        let mut out = b"held".to_vec();
        let short = append_exact_at(&file, 11, 99_990, &mut out).unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(out, b"held");
        let far = append_exact_at(&file, 1, u64::MAX, &mut out).unwrap_err();
        assert_eq!(far.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(out, b"held");
    }

    /// A read at an offset that 32 bits cannot hold, signed or not.
    #[test]
    fn an_appended_read_reaches_past_four_gibibytes() {
        use std::os::unix::fs::FileExt as _;
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("sparse.bin");
        let at = (5 << 30) + 5;
        let file = File::create(&path).unwrap();
        file.write_all_at(b"far", at).unwrap();
        let mut out = Vec::new();
        append_exact_at(&File::open(&path).unwrap(), 3, at, &mut out).unwrap();
        assert_eq!(out, b"far");
    }

    /// A payload the file ends inside leaves the caller's buffer as it was,
    /// the bytes read before the end included.
    #[test]
    fn a_short_payload_leaves_the_buffer_as_it_was() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("in.bin");
        std::fs::write(&path, vec![7_u8; 10_000]).unwrap();
        let call = crate::host::Call::detached();
        let reader = crate::file_reader::FileReader::buffered_in(&path, &call).unwrap();
        let Ok(mut reader) = reader.into_positional(0, None, &crate::host::Invocation::new())
        else {
            panic!("a regular file enters the positional mode");
        };
        let mut out = b"held".to_vec();
        let short = reader.append_payload(10_001, &mut out).unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(out, b"held");
    }

    /// A seekable source over a scratch file of `len` bytes.
    fn seekable_source(
        len: usize,
    ) -> (
        pbfhogg_test_scratch::TestScratch,
        crate::file_reader::FileReader,
    ) {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("in.bin");
        std::fs::write(&path, vec![0_u8; len]).unwrap();
        let call = crate::host::Call::detached();
        let reader = crate::file_reader::FileReader::seekable(
            crate::read::input::InputSource::Path(&path),
            &call,
        )
        .unwrap();
        (dir, reader)
    }

    /// What each of `n` refills at the start of the file reads.
    fn refill_sizes(source: &mut PositionalSource, n: usize) -> Vec<usize> {
        (0..n)
            .map(|_| {
                source.refill(4).unwrap();
                source.window_len
            })
            .collect()
    }

    const FILE: usize = 3 * HEADER_WINDOW_SIZE;
    const DENSE: u64 = HEADER_WINDOW_DENSE_FRAME_BYTES / 2;
    const SPARSE: u64 = HEADER_WINDOW_DENSE_FRAME_BYTES * 8;

    /// Dense frames read a window once the streak is complete; the dense
    /// refills before it probe.
    #[test]
    fn dense_frames_read_windows_after_the_streak() {
        let (_dir, mut reader) = seekable_source(FILE);
        let source = reader.positional_source().unwrap();
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
            source.frame_done(DENSE, false);
        }
        let streak = HEADER_WINDOW_STREAK as usize;
        let mut want = vec![HEADER_PROBE_SIZE; streak - 1];
        want.extend([HEADER_WINDOW_SIZE; 2]);
        assert_eq!(refill_sizes(source, streak + 1), want);
    }

    /// Sparse frames keep the probe however long the walk; the OSMHeader is
    /// no evidence of density, so a walk that has seen only it probes too.
    #[test]
    fn sparse_frames_and_the_header_alone_stay_on_probes() {
        let (_dir, mut reader) = seekable_source(FILE);
        let source = reader.positional_source().unwrap();
        source.frame_done(DENSE, true);
        assert_eq!(refill_sizes(source, 8), vec![HEADER_PROBE_SIZE; 8]);
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
            source.frame_done(SPARSE, false);
        }
        assert_eq!(refill_sizes(source, 8), vec![HEADER_PROBE_SIZE; 8]);
    }

    /// A move forgets the streak: with windows open, a reposition elsewhere
    /// and one dense frame take the whole streak again before the first
    /// window.
    #[test]
    fn a_move_forgets_the_streak() {
        let (_dir, mut reader) = seekable_source(FILE);
        let source = reader.positional_source().unwrap();
        source.frame_done(DENSE, false);
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(refill_sizes(source, streak)[streak - 1], HEADER_WINDOW_SIZE);
        source.reposition(1);
        source.frame_done(DENSE, false);
        let mut want = vec![HEADER_PROBE_SIZE; streak - 1];
        want.extend([HEADER_WINDOW_SIZE; 2]);
        assert_eq!(refill_sizes(source, streak + 1), want);
    }

    /// A move forgets the samples: one frame at twice the threshold after it
    /// is the whole evidence, where with the seven dense frames before it the
    /// mean would open windows.
    #[test]
    fn a_move_forgets_the_samples() {
        let (_dir, mut reader) = seekable_source(FILE);
        let source = reader.positional_source().unwrap();
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES - 1 {
            source.frame_done(DENSE, false);
        }
        source.reposition(1);
        source.frame_done(HEADER_WINDOW_DENSE_FRAME_BYTES * 2, false);
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(
            refill_sizes(source, streak + 1),
            vec![HEADER_PROBE_SIZE; streak + 1]
        );
    }

    /// A seek to where the walk stands keeps the density and the window:
    /// with windows open, the next refill is a window again, and the bytes
    /// the window holds are served without a read.
    #[test]
    fn a_seek_that_does_not_move_keeps_density_and_window() {
        let (_dir, mut reader) = seekable_source(FILE);
        let source = reader.positional_source().unwrap();
        source.frame_done(DENSE, false);
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(refill_sizes(source, streak)[streak - 1], HEADER_WINDOW_SIZE);
        let at = source.position();
        source.reposition(at);
        assert_eq!(source.windowed().len(), HEADER_WINDOW_SIZE);
        assert_eq!(refill_sizes(source, 1), vec![HEADER_WINDOW_SIZE]);
        source.reposition(at + 100);
        assert_eq!(
            source.windowed().len(),
            HEADER_WINDOW_SIZE - 100,
            "a move inside the window serves its bytes"
        );
    }

    /// The advice follows the walk: only a full sparse ring and
    /// `SEEKABLE_RANDOM_AFTER_SKIPS` skips in a row advise `RANDOM`; a
    /// payload read, a window and a moving seek each advise `SEQUENTIAL`
    /// again; dense frames never advise `RANDOM`.
    #[test]
    fn advice_follows_the_walk() {
        use crate::tunables::SEEKABLE_RANDOM_AFTER_SKIPS;
        let (_dir, mut reader) = seekable_source(FILE);
        let source = reader.positional_source().unwrap();
        let sparse_run = |source: &mut PositionalSource| {
            for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
                source.frame_done(SPARSE, false);
            }
            for k in 1..=SEEKABLE_RANDOM_AFTER_SKIPS {
                assert!(!source.random, "random before the run completed");
                source.skip(1).unwrap();
                assert_eq!(source.random, k == SEEKABLE_RANDOM_AFTER_SKIPS);
            }
        };

        sparse_run(source);
        let mut out = Vec::new();
        source.append_payload(1, &mut out).unwrap();
        assert!(!source.random, "a payload read advises sequential");

        sparse_run(source);
        let at = source.position();
        source.reposition(at);
        assert!(source.random, "a seek that does not move keeps the advice");
        source.reposition(at + 1);
        assert!(!source.random, "a moving seek advises sequential");

        sparse_run(source);
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
            source.frame_done(DENSE, false);
        }
        let streak = HEADER_WINDOW_STREAK as usize;
        refill_sizes(source, streak);
        assert!(!source.random, "a window advises sequential");
        for _ in 0..2 * SEEKABLE_RANDOM_AFTER_SKIPS {
            source.skip(1).unwrap();
        }
        assert!(!source.random, "dense frames never advise random");
    }

    /// A walk that entered the mode for helpers never reads windows,
    /// however dense its frames.
    #[test]
    fn a_walk_with_helpers_never_reads_windows() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("in.bin");
        std::fs::write(&path, vec![0_u8; FILE]).unwrap();
        let call = crate::host::Call::detached();
        let reader = crate::file_reader::FileReader::buffered_in(&path, &call).unwrap();
        let Ok(mut reader) = reader.into_positional(0, None, &crate::host::Invocation::new())
        else {
            panic!("a regular file enters the positional mode");
        };
        let source = reader.positional_source().unwrap();
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
            source.frame_done(DENSE, false);
        }
        assert_eq!(refill_sizes(source, 8), vec![HEADER_PROBE_SIZE; 8]);
    }

    /// A window never reaches past the size captured at open.
    #[test]
    fn a_window_stops_at_the_captured_size() {
        let len = HEADER_WINDOW_SIZE / 2;
        let (_dir, mut reader) = seekable_source(len);
        let source = reader.positional_source().unwrap();
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
            source.frame_done(DENSE, false);
        }
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(refill_sizes(source, streak)[streak - 1], len);
    }
}
