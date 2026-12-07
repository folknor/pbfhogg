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
//!   inside it costs no syscall);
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
//! A rejected payload gets no read and no envelope check, so a malformed or
//! unreadable payload there is not reported; its framing and declared extent
//! still are. Its bytes can still be touched incidentally: by a probe that
//! spans a small payload, by `O_DIRECT` alignment, and by the page or folio
//! granularity of the kernel's reads.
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

use super::header_walker::Positional as _;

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
}

impl PositionalSource {
    /// `file`, of `size` bytes, read from `pos`, its reads counted into
    /// `permit`'s invocation.
    pub(crate) fn new(
        file: Arc<File>,
        #[cfg(feature = "linux-direct-io")] direct: Option<
            super::direct_positional::DirectPositional,
        >,
        size: u64,
        pos: u64,
        path: Option<Arc<Path>>,
        permit: crate::host::Permit,
    ) -> Self {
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
    /// exact read of up to [`HEADER_PROBE_SIZE`]. The bytes past the `need`
    /// the caller wants may belong to a payload the walk never reads, and a
    /// failure there must not become an error a walk reading only what it
    /// needs would not see, so a failed probe is retried for exactly `need`.
    /// An I/O error cannot say which bytes caused it, so the narrower read
    /// is authoritative: a transient error in the needed bytes that the
    /// retry does not meet goes unreported, as under any read-ahead.
    fn refill(&mut self, need: usize) -> io::Result<()> {
        let remaining = usize::try_from(self.remaining()).unwrap_or(usize::MAX);
        let mut size = remaining.min(HEADER_PROBE_SIZE);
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
        Ok(())
    }

    /// The bytes at the position for a length prefix (`FrameSource::fill`):
    /// up to `buf.len()`, short only at the end of the input. A tail the
    /// captured size calls too short for a prefix is read, so the end is
    /// observed as a stream observes it; there the growth and shrink
    /// refusals are decided.
    pub(crate) fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ended {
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
        self.pos += n;
        self.completed();
        Ok(())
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
}
