//! Unified file reader that selects between buffered and O_DIRECT I/O.
//!
//! [`FileReader`] wraps either a standard `BufReader<File>` or (when the
//! `linux-direct-io` feature is enabled) a copying stream over
//! `read::direct_extents`, which bypasses the kernel page cache and reads
//! ahead in whole extents once it is past its first transfer. All read-path
//! code uses `FileReader` as the concrete reader type. A header-first frame
//! walk can put it in the positional mode
//! (`FileReader::into_positional`, `read::positional_source`), where the
//! same file is read by exact `pread` and a skipped payload is not read.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::read::input::InputSource;
use crate::read::positional_source::Acquisition;

#[cfg(feature = "linux-direct-io")]
use super::direct_extents::DirectExtents;

/// A file reader that selects between buffered and O_DIRECT I/O at runtime.
pub struct FileReader(Inner);

enum Inner {
    /// Standard buffered reader (256 KB buffer). The file is shared so that
    /// read-ahead can advise on the same open file (`read::stream_ahead`).
    Buffered(BufReader<Arc<File>>, Seeks),
    /// O_DIRECT copying stream with read-ahead (Linux only).
    #[cfg(feature = "linux-direct-io")]
    Direct(Box<DirectStream>),
    /// A regular file read by position, buffered or `O_DIRECT`, for a frame
    /// walk that must not fetch the payloads it rejects
    /// ([`FileReader::into_positional`], `read::positional_source`).
    Positional(Box<super::positional_source::PositionalSource>),
}

/// Whether a buffered reader skips by seeking, decided once at open: only a
/// regular file whose descriptor answers a position query does. A pipe, a
/// FIFO, a device (even a seekable one), or a regular file opened
/// non-seekable (a FUSE handle, which the kernel answers with `ESPIPE`)
/// does not, and [`FileReader::skip`] reads through what it passes instead.
/// The tests reach the FIFO case; the non-seekable regular file needs FUSE
/// and is not covered.
#[derive(Clone, Copy)]
struct Seeks(bool);

impl Seeks {
    fn of(file: &File) -> Self {
        use std::io::Seek as _;
        // `Seek for &File` queries the descriptor without moving it.
        let mut handle = file;
        Self(file.metadata().is_ok_and(|m| m.is_file()) && handle.stream_position().is_ok())
    }
}

#[cfg(feature = "linux-direct-io")]
struct DirectStream {
    extents: DirectExtents,
    permit: Option<crate::host::Permit>,
    _ticket: Option<crate::host::Ticket>,
}

#[cfg(feature = "linux-direct-io")]
impl Drop for DirectStream {
    fn drop(&mut self) {
        if let Some(permit) = &self.permit {
            self.extents.record_into(permit);
        }
    }
}

/// Name the file an open failed on, keeping the original error (and so its
/// [`io::ErrorKind`] and OS error) as the cause, so callers matching on
/// `NotFound` still match.
///
/// A bare `No such file or directory (os error 2)` is what a user saw for
/// a mistyped input path: true, and useless on a command with several
/// inputs. The path is known here and nowhere below here. The same text as
/// [`crate::read::input::open`], which the buffered open goes through.
#[cfg(feature = "linux-direct-io")]
fn open_error(path: &Path, err: impl Into<Error>) -> Error {
    err.into()
        .context(format!("failed to open {}", path.display()))
}

/// The refusal of an `O_DIRECT` read in a build without `linux-direct-io`,
/// shared by every read path that can be asked for one.
#[cfg(not(feature = "linux-direct-io"))]
pub(crate) fn direct_reads_unsupported() -> Error {
    Error::invalid_argument(
        "O_DIRECT reads need the linux-direct-io feature, which this build \
         was compiled without",
    )
}

impl FileReader {
    /// Advise away a consumed prefix using the currently owned file.
    /// Returns whether an advisory syscall was issued; O_DIRECT has no cache.
    /// The fd is borrowed only for this call, never cached by the caller.
    /// This is the library's one eviction of an input, through
    /// `fadvise::evict_input`: the advice counts into `invocation`'s
    /// `fadvise_input_evictions` (and a failure into its `fadvise_failures`),
    /// and none is issued under a sealed invocation.
    ///
    /// `run` is where the run of frames read whole that ends at `offset`
    /// began. A stream drops its whole consumed prefix; the positional mode
    /// drops that run alone, so the next walk of the same file can find the
    /// headers of the frames it passed over, and a read that keeps every
    /// frame still drops everything behind it.
    #[cfg(target_os = "linux")]
    pub(crate) fn evict_consumed_prefix(
        &self,
        run: u64,
        offset: u64,
        invocation: &crate::host::Invocation,
    ) -> bool {
        match &self.0 {
            // An empty prefix is not advised: length zero would mean the
            // whole file.
            Inner::Buffered(reader, _) => {
                offset != 0 && crate::fadvise::evict_input(reader.get_ref(), 0, offset, invocation)
            }
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(_) => false,
            Inner::Positional(p) => {
                p.is_buffered()
                    && offset > run
                    && crate::fadvise::evict_input(p.file(), run, offset - run, invocation)
            }
        }
    }

    /// Whether this reads through the page cache (not `O_DIRECT`).
    pub(crate) fn is_buffered(&self) -> bool {
        match &self.0 {
            Inner::Buffered(..) => true,
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(_) => false,
            Inner::Positional(p) => p.is_buffered(),
        }
    }

    /// Hold back a direct stream's read-ahead threads, or let them go
    /// (`DirectExtents::hold_read_ahead`). Nothing for any other reader.
    pub(crate) fn hold_read_ahead(&mut self, held: bool) {
        match &mut self.0 {
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => r.extents.hold_read_ahead(held),
            Inner::Buffered(..) | Inner::Positional(_) => {
                let _ = held;
            }
        }
    }

    /// Whether this reader is in the positional mode
    /// ([`Self::into_positional`]).
    pub(crate) fn is_positional(&self) -> bool {
        matches!(self.0, Inner::Positional(_))
    }

    /// This reader in the positional mode, reading on from `pos` (where the
    /// frame walk over it stands, between frames): a regular file whose
    /// reported size covers `pos` and whose reads end at that size. What the
    /// stream buffered is dropped and its open file kept, so the same file is
    /// read whatever the path names by now; a buffered file is advised
    /// `POSIX_FADV_RANDOM`, since the mode's reads are exact and readahead
    /// would pull in the payloads it passes over, and its header reads are
    /// probes ([`Acquisition::PROBES_RANDOM`]). The reader back, untouched, when a
    /// check fails or cannot be made (a pipe or a device stays a stream,
    /// which reads the same frames and raises any error the file has).
    /// `path` is what the mode's size refusals name.
    #[allow(
        clippy::result_large_err,
        reason = "the refusal hands the reader back whole; taken once per walk"
    )]
    pub(crate) fn into_positional(
        self,
        pos: u64,
        path: Option<std::sync::Arc<Path>>,
        invocation: &crate::host::Invocation,
    ) -> std::result::Result<Self, Self> {
        if self.is_positional() {
            return Ok(self);
        }
        let Ok(metadata) = self.metadata() else {
            return Err(self);
        };
        let size = metadata.len();
        if !metadata.is_file() || pos > size || self.holds_bytes_at(size) != Some(false) {
            return Err(self);
        }
        let Ok(call) = invocation.call() else {
            return Err(self);
        };
        Ok(self.enter_positional(size, pos, path, &call, Acquisition::PROBES_RANDOM))
    }

    /// Open `source` for the public seekable reader: a regular file, read
    /// through a pin ([`PinnedInput`](crate::read::input::PinnedInput); a
    /// path is pinned here, a pinned source opened from its pin), advised
    /// `POSIX_FADV_SEQUENTIAL`, in the positional mode from its first byte
    /// with [`Acquisition::WINDOWS_SEQUENTIAL`], its reads counted into
    /// `call`'s invocation. The pin classifies the path without becoming a
    /// reader of it, so a FIFO is refused without connecting to its writer.
    ///
    /// # Errors
    /// The pin's: the path cannot be opened or `stat`ed, or is not a regular
    /// file ([`ErrorKind::InvalidArgument`](crate::ErrorKind::InvalidArgument)),
    /// or the file opened is not the one pinned
    /// ([`ErrorKind::InputReplaced`](crate::ErrorKind::InputReplaced)). Then
    /// the read that checks where the file ends failed (the I/O error), or
    /// the file's reads run past the size it reports (an invalid argument).
    pub(crate) fn seekable(source: InputSource<'_>, call: &crate::host::Recorder) -> Result<Self> {
        use std::os::unix::fs::FileExt as _;
        let invocation = call.handle();
        let path = source.path();
        let pin = match source {
            InputSource::Path(path) => crate::read::input::PinnedInput::pin_in(path, invocation)?,
            InputSource::Pinned(pin) => pin.clone(),
        };
        let file = pin.open()?;
        let size = file
            .metadata()
            .map_err(|e| Error::from(e).context(format!("failed to stat {}", path.display())))?
            .len();
        crate::fadvise::advise(&file, 0, 0, crate::fadvise::Hint::Sequential, invocation);
        let mut byte = [0_u8; 1];
        let past_size = loop {
            match file.read_at(&mut byte, size) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                other => {
                    break other.map_err(|e| {
                        Error::from(e).context(format!("failed to read {}", path.display()))
                    })? > 0;
                }
            }
        };
        if past_size {
            return Err(Error::invalid_argument(format!(
                "{} reads past the size it reports ({size} bytes), so it cannot be \
                 read by position; read it as a stream with BlobReader::new_seekable",
                path.display()
            )));
        }
        Ok(Self::positional_over(
            Arc::new(file),
            None,
            size,
            0,
            Some(Arc::from(path)),
            call,
            Acquisition::WINDOWS_SEQUENTIAL,
        ))
    }

    /// The positional mode over this reader's file, of `size` bytes, from
    /// `pos`, acquired as `acquisition` says. The checks are the caller's.
    fn enter_positional(
        self,
        size: u64,
        pos: u64,
        path: Option<std::sync::Arc<Path>>,
        call: &crate::host::Recorder,
        acquisition: Acquisition,
    ) -> Self {
        let (file, align) = self.into_shared();
        Self::positional_over(file, align, size, pos, path, call, acquisition)
    }

    /// A reader in the positional mode over `file` (`O_DIRECT` when `align`
    /// is given), as [`Self::enter_positional`] describes.
    fn positional_over(
        file: Arc<File>,
        align: Option<usize>,
        size: u64,
        pos: u64,
        path: Option<std::sync::Arc<Path>>,
        call: &crate::host::Recorder,
        acquisition: Acquisition,
    ) -> Self {
        let invocation: &crate::host::Invocation = call;
        #[cfg(target_os = "linux")]
        if align.is_none() && acquisition.random_advice {
            crate::fadvise::advise(&file, 0, 0, crate::fadvise::Hint::Random, invocation);
        }
        #[cfg(feature = "linux-direct-io")]
        let direct = align.map(|align| {
            super::direct_positional::DirectPositional::shared(
                std::sync::Arc::clone(&file),
                align,
                call,
            )
        });
        #[cfg(not(feature = "linux-direct-io"))]
        let _ = align;
        Self(Inner::Positional(Box::new(
            super::positional_source::PositionalSource::new(
                file,
                #[cfg(feature = "linux-direct-io")]
                direct,
                size,
                pos,
                path,
                call.permit(),
                acquisition.windows,
            ),
        )))
    }

    /// The positional source, when this reader is in the mode.
    pub(crate) fn positional_source(
        &mut self,
    ) -> Option<&mut super::positional_source::PositionalSource> {
        match &mut self.0 {
            Inner::Positional(p) => Some(p),
            _ => None,
        }
    }

    /// The positional source's position, when this reader is in the mode.
    pub(crate) fn positional_position(&self) -> Option<u64> {
        match &self.0 {
            Inner::Positional(p) => Some(p.position()),
            _ => None,
        }
    }

    /// Tell the positional source a frame of `len` bytes completed
    /// (`PositionalSource::frame_done`); nothing for a stream. The
    /// `Frames<FileReader>` completion hook.
    pub(crate) fn frame_done(&mut self, len: u64, header: bool) {
        if let Inner::Positional(p) = &mut self.0 {
            p.frame_done(len, header);
        }
    }

    /// What speculative helpers for this reader's walk need
    /// (`read::positional::speculate`), when it is in the positional mode.
    pub(crate) fn speculation_seed(&self) -> Option<super::positional::Seed> {
        match &self.0 {
            Inner::Positional(p) => Some(p.seed()),
            _ => None,
        }
    }

    /// Whether the file holds bytes at offset `size`: one logical byte read
    /// by position (aligned under `O_DIRECT`), which leaves the stream where
    /// it is. `Some(false)` at the end of the file, `None` when the read
    /// fails, which says nothing either way.
    pub(crate) fn holds_bytes_at(&self, size: u64) -> Option<bool> {
        use std::os::unix::fs::FileExt as _;
        let mut byte = [0_u8; 1];
        let read = match &self.0 {
            Inner::Buffered(r, _) => loop {
                match r.get_ref().read_at(&mut byte, size) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    other => break other,
                }
            },
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => {
                let file = r.extents.file();
                let mut scratch = super::direct_positional::AlignedScratch::new(r.extents.align());
                match super::direct_positional::read_aligned(
                    &mut byte,
                    size,
                    &mut scratch,
                    |dst, at| file.read_at(dst, at),
                ) {
                    Ok(()) => Ok(1),
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                    Err(e) => Err(e),
                }
            }
            Inner::Positional(p) => return p.holds_bytes_at(size),
        };
        read.ok().map(|n| n > 0) // ok-deliberate: no evidence either way
    }

    /// This reader's open file, shared, for a reader that goes on by
    /// position from where this stream's walk stands (the positional
    /// pipelined read): no new descriptor, so the same file whatever the
    /// path names by now. With the `O_DIRECT` alignment its reads must keep,
    /// `None` for a buffered reader. What the stream buffered is dropped,
    /// and a direct stream's read-ahead is joined as it drops.
    pub(crate) fn into_shared(self) -> (std::sync::Arc<File>, Option<usize>) {
        match self.0 {
            Inner::Buffered(r, _) => (r.into_inner(), None),
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => (r.extents.shared_file(), Some(r.extents.align())),
            Inner::Positional(p) => (std::sync::Arc::clone(p.file()), p.direct_align()),
        }
    }

    /// The open file of a buffered stream, for read-ahead on it
    /// (`read::stream_ahead`). `None` for any other reader.
    pub(crate) fn buffered_stream_file(&self) -> Option<Arc<File>> {
        match &self.0 {
            Inner::Buffered(r, _) => Some(Arc::clone(r.get_ref())),
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(_) => None,
            Inner::Positional(_) => None,
        }
    }

    /// A buffered reader of `capacity` bytes over an already opened file,
    /// with no advice.
    #[cfg(test)]
    pub(crate) fn over_buffered(capacity: usize, file: File) -> Self {
        let seeks = Seeks::of(&file);
        Self(Inner::Buffered(
            BufReader::with_capacity(capacity, Arc::new(file)),
            seeks,
        ))
    }

    /// Open a file for buffered reading (256 KB `BufReader`) under
    /// `invocation`.
    ///
    /// On Linux, advises the kernel for sequential readahead via
    /// `posix_fadvise(POSIX_FADV_SEQUENTIAL)`, as osmium does, in every
    /// build: the hint is not tied to the `O_DIRECT` or `io_uring` features.
    /// A failed advice counts into `invocation`'s `fadvise_failures`: pass
    /// the invocation the reader built over this one will run under
    /// ([`BlobReader::invocation`](crate::BlobReader::invocation)), or the
    /// count lands where nobody reads it. The reader holds no token itself.
    ///
    /// # Errors
    /// The open failure, or [`ErrorKind::Sealed`](crate::ErrorKind::Sealed)
    /// under a sealed invocation.
    pub fn buffered_in(path: &Path, invocation: &crate::host::Invocation) -> Result<Self> {
        let _call = invocation.call()?;
        Self::buffered_from(InputSource::Path(path), invocation)
    }

    fn buffered_from(
        source: InputSource<'_>,
        invocation: &crate::host::Invocation,
    ) -> Result<Self> {
        let f = source.open()?;
        crate::fadvise::advise(&f, 0, 0, crate::fadvise::Hint::Sequential, invocation);
        let seeks = Seeks::of(&f);
        Ok(Self(Inner::Buffered(
            BufReader::with_capacity(crate::write::IO_BUF_BYTES, Arc::new(f)),
            seeks,
        )))
    }

    /// Open a file for O_DIRECT reading with buffers aligned to the file's
    /// direct I/O alignment. Past its first transfer the reader reads ahead
    /// on two threads of its own, in whole extents, joined when it drops.
    #[cfg(feature = "linux-direct-io")]
    pub fn direct(path: &Path) -> Result<Self> {
        Self::direct_from(InputSource::Path(path), None)
    }

    #[cfg(feature = "linux-direct-io")]
    fn direct_from(
        source: InputSource<'_>,
        invocation: Option<&crate::host::Recorder>,
    ) -> Result<Self> {
        let extents = open_direct_with(source, invocation, DirectExtents::stream)?;
        Ok(Self(Inner::Direct(Box::new(DirectStream {
            extents,
            permit: invocation.map(crate::host::Recorder::permit),
            _ticket: invocation.map(|recorder| recorder.ticket(crate::host::Kind::Session)),
        }))))
    }

    /// Open `source` under `invocation` as a leasing `O_DIRECT` frame source
    /// (`read::direct_extents`), with the open, pinning, accounting and
    /// errors of [`Self::open_in`]'s direct branch.
    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn open_direct_extents(
        source: InputSource<'_>,
        invocation: &crate::host::Invocation,
    ) -> Result<crate::read::direct_extents::DirectExtents> {
        let call = invocation.call()?;
        open_direct_with(
            source,
            Some(&call),
            crate::read::direct_extents::DirectExtents::from_opened,
        )
    }

    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn open_direct_extents_in_pool(
        source: InputSource<'_>,
        invocation: &crate::host::Invocation,
        pool: std::sync::Arc<crate::read::direct_extents::ExtentPool>,
    ) -> Result<crate::read::direct_extents::DirectExtents> {
        let call = invocation.call()?;
        open_direct_with(source, Some(&call), |file, align, path| {
            crate::read::direct_extents::DirectExtents::with_pool(file, align, path, pool)
        })
    }
}

/// Open `source` with `O_DIRECT` and build a reader over it with `build`.
/// A platform refusal already names the path inside its source, so it stays
/// the outermost text, and a replaced pinned input is its own refusal; any
/// other failure gets the context.
#[cfg(feature = "linux-direct-io")]
fn open_direct_with<T>(
    source: InputSource<'_>,
    invocation: Option<&crate::host::Recorder>,
    build: impl FnOnce(std::fs::File, usize, &Path) -> Result<T>,
) -> Result<T> {
    let path = source.path();
    source
        .open_direct(invocation)
        .and_then(|(file, align)| build(file, align, path))
        .map_err(|e| {
            if matches!(
                e.kind(),
                crate::ErrorKind::PlatformUnsupported { .. } | crate::ErrorKind::InputReplaced
            ) {
                e
            } else {
                open_error(path, e)
            }
        })
}

impl FileReader {
    /// Open an input under `invocation`, selecting buffered or O_DIRECT based
    /// on the `direct` flag. A path (`&Path`, `&PathBuf`) is opened as
    /// given; a [`PinnedInput`](crate::read::input::PinnedInput) is opened as
    /// the file it pinned. A buffered open's failed readahead advice counts
    /// into `invocation` (see [`FileReader::buffered_in`]). A direct reader
    /// records its extent totals on drop and keeps the invocation open until
    /// then.
    ///
    /// Returns an error if `direct` is true but the `linux-direct-io` feature
    /// is not enabled.
    pub fn open_in<'a>(
        source: impl Into<InputSource<'a>>,
        direct: bool,
        invocation: &crate::host::Invocation,
    ) -> Result<Self> {
        let _call = invocation.call()?;
        let source = source.into();
        if direct {
            #[cfg(feature = "linux-direct-io")]
            {
                return Self::direct_from(source, Some(&_call));
            }
            #[cfg(not(feature = "linux-direct-io"))]
            {
                return Err(direct_reads_unsupported());
            }
        }
        Self::buffered_from(source, invocation)
    }
}

impl FileReader {
    /// The metadata of the file this reader opened (an `fstat` of its own
    /// descriptor), so a size read here describes the bytes this reader
    /// serves, whatever the input's path names by now.
    pub(crate) fn metadata(&self) -> io::Result<std::fs::Metadata> {
        match &self.0 {
            Inner::Buffered(r, _) => r.get_ref().metadata(),
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => r.extents.file().metadata(),
            Inner::Positional(p) => p.file().metadata(),
        }
    }

    /// Skip `n` bytes without materializing data into a destination buffer.
    ///
    /// For a `BufReader` that does not skip by seeking (a pipe, a FIFO, a
    /// device, a non-seekable regular file), the bytes are read through its
    /// buffer and discarded, and a short read is `UnexpectedEof`. For one
    /// that does, it skips `n-1` bytes via `seek_relative` (advances
    /// within internal buffer when possible, otherwise seeks the underlying
    /// fd) and then reads exactly one byte to validate the file actually
    /// contains `n` bytes from the current position. Without the post-skip
    /// read, `BufReader::seek_relative` can succeed past EOF on file-backed
    /// readers - the truncation would only surface at the next caller's
    /// read, leaving callers like `has_indexdata` that don't immediately
    /// read again with a silent shape-4 truncation hole. Per
    /// `reference/truncation-handling.md`,
    /// a payload that doesn't deliver the declared `data_size` must
    /// hard-error here, not be deferred.
    ///
    /// For O_DIRECT: the skipped bytes are read and discarded (the
    /// read-ahead reads them anyway), and a short delivery is
    /// `UnexpectedEof`, as for a stream's bounded read.
    ///
    /// In the positional mode nothing is read: the skip is the check of the
    /// extent against the size captured on entering the mode,
    /// `UnexpectedEof` when it runs past it.
    ///
    /// Forward only, and it must stay so: [`Self::append_payload`] reads past a
    /// drained `BufReader` straight from the `File`, which leaves the
    /// consumed buffer behind the real position, so a backward
    /// `seek_relative` would land in stale bytes.
    pub(crate) fn skip(&mut self, n: u64) -> io::Result<()> {
        if n == 0 {
            return Ok(());
        }
        match &mut self.0 {
            Inner::Buffered(r, Seeks(true)) => {
                #[allow(clippy::cast_possible_wrap)]
                let signed = (n - 1) as i64;
                r.seek_relative(signed)?;
                let mut sentinel = [0u8; 1];
                r.read_exact(&mut sentinel)
            }
            // A descriptor that cannot seek reads through what it passes, in
            // the reader's own buffer, copying nothing out of it.
            Inner::Buffered(r, Seeks(false)) => {
                let mut left = n;
                // loop-ends: each pass consumes buffered bytes or ends at EOF or an error
                while left > 0 {
                    let available = match r.fill_buf() {
                        Ok(available) => available.len(),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    };
                    if available == 0 {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                    }
                    let take = usize::try_from(left).map_or(available, |left| left.min(available));
                    r.consume(take);
                    left -= take as u64;
                }
                Ok(())
            }
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => r.extents.skip(n),
            // No read: the extent check against the captured size.
            Inner::Positional(p) => p.skip(n),
        }
    }
}

impl FileReader {
    /// The `Frames` append for a frame's `BlobHeader` bytes
    /// (`Frames::over_file`): [`Self::append_payload`] on a stream; in the
    /// positional mode, from the probe and clipped to the captured size.
    pub(crate) fn append_header(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
        match &mut self.0 {
            Inner::Positional(p) => p.append_header(n, out),
            _ => self.append_payload(n, out),
        }
    }

    /// Append up to `n` bytes to `out`, stopping short only where the input
    /// ends; returns how many were appended (not counting what `out` already
    /// held). The `Frames` append for this reader's payloads
    /// (`Frames::over_file`). No transport zero-fills `out` first. In the
    /// positional mode a body a helper read is moved into an empty `out` and
    /// copied into any other.
    ///
    /// The generic route, a bounded `read_to_end` over this `Read`, goes
    /// through std's default `read_buf`, which zero-fills every byte and
    /// keeps reads at 8 KiB-and-doubling sizes. Here the buffered bytes are
    /// copied out of the `BufReader`, a remainder of at least its capacity
    /// is read by a bounded `read_to_end` on the `File` itself (whose native
    /// `read_buf` reads into uninitialised capacity), and a smaller one is
    /// refilled through the buffer. O_DIRECT copies out of the aligned
    /// storage it read into. The positional mode reads exactly at the
    /// declared length (`PositionalSource::append_payload`).
    pub(crate) fn append_payload(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
        match &mut self.0 {
            Inner::Buffered(r, _) => {
                out.reserve(n);
                append_buffered(r, n, out)
            }
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => {
                out.reserve(n);
                crate::read::frame::FrameSource::append(&mut r.extents, n, out)
            }
            // Reserves only for a payload it reads itself: a helper's body
            // replaces an empty `out` whole.
            Inner::Positional(p) => p.append_payload(n, out),
        }
    }
}

/// [`FileReader::append_payload`] for a buffered reader. Reading the `File`
/// directly is sound only with the buffer drained, which the loop
/// guarantees; it leaves the consumed buffer behind the file position,
/// harmless because the reader never seeks backward ([`FileReader::skip`]).
fn append_buffered(r: &mut BufReader<Arc<File>>, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
    let mut appended = 0;
    while appended < n {
        let want = n - appended;
        let buffered = r.buffer();
        if !buffered.is_empty() {
            let take = want.min(buffered.len());
            out.extend_from_slice(&buffered[..take]);
            r.consume(take);
            appended += take;
            continue;
        }
        if want >= r.capacity() {
            let got = r.get_mut().take(want as u64).read_to_end(out)?;
            return Ok(appended + got);
        }
        match r.fill_buf() {
            Ok([]) => break,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(appended)
}

/// A `Frames` walk reads only length prefixes through this (the blanket
/// `FrameSource::fill`); in the positional mode that is the probe read.
impl Read for FileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.0 {
            Inner::Buffered(r, _) => r.read(buf),
            #[cfg(feature = "linux-direct-io")]
            Inner::Direct(r) => r.extents.read(buf),
            Inner::Positional(p) => p.fill(buf),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::fadvise::{Hint, tests::hint_attempts};
    use std::io::Read;

    /// A buffered reader over `len` patterned bytes with a 16-byte buffer, so
    /// every append transition is reachable with small sizes.
    fn small_buffered(
        len: usize,
    ) -> (
        super::FileReader,
        Vec<u8>,
        pbfhogg_test_scratch::TestScratch,
    ) {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("in.bin");
        #[allow(clippy::cast_possible_truncation)]
        let bytes: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let reader = super::FileReader::over_buffered(16, file);
        (reader, bytes, dir)
    }

    /// Appends below, at and above the buffer capacity, after a partial
    /// drain, into a non-empty vector, a zero-length append, a skip after a
    /// direct read, and a short count at the end: each lands the right bytes
    /// and leaves the reader at the right position.
    #[test]
    fn append_to_delivers_exact_bytes_across_every_transition() {
        let (mut r, bytes, _dir) = small_buffered(200);
        let mut out = vec![0xAA];
        // 5 bytes: a fill, then a partial drain of the buffer.
        assert_eq!(r.append_payload(5, &mut out).unwrap(), 5);
        // 0 bytes: nothing read, nothing appended.
        assert_eq!(r.append_payload(0, &mut out).unwrap(), 0);
        // 11 left in the buffer, then 40 more past capacity read directly.
        assert_eq!(r.append_payload(51, &mut out).unwrap(), 51);
        // Exactly the capacity, with the buffer empty: the direct read.
        assert_eq!(r.append_payload(16, &mut out).unwrap(), 16);
        // Below the capacity: a refill through the buffer.
        assert_eq!(r.append_payload(15, &mut out).unwrap(), 15);
        assert_eq!(out[0], 0xAA);
        assert_eq!(&out[1..], &bytes[..87]);
        // A forward skip after the direct reads, then the next bytes.
        r.skip(13).unwrap();
        let mut next = Vec::new();
        assert_eq!(r.append_payload(20, &mut next).unwrap(), 20);
        assert_eq!(next, bytes[100..120]);
        // A request past the end is a short count with every byte there.
        let mut tail = Vec::new();
        assert_eq!(r.append_payload(500, &mut tail).unwrap(), 80);
        assert_eq!(tail, bytes[120..]);
        assert_eq!(r.append_payload(4, &mut tail).unwrap(), 0);
    }

    /// The buffered stream's append, which reads without zero fill, agrees
    /// with the generic `Read` route it replaces.
    #[test]
    fn append_to_matches_the_read_route() {
        let (mut a, bytes, _da) = small_buffered(300);
        let (mut b, _, _db) = small_buffered(300);
        for n in [1usize, 15, 16, 17, 64, 3, 100] {
            let mut x = Vec::new();
            let mut y = Vec::new();
            let got_a = a.append_payload(n, &mut x).unwrap();
            let got_b = b.by_ref().take(n as u64).read_to_end(&mut y).unwrap();
            assert_eq!((got_a, &x), (got_b, &y), "append of {n}");
        }
        assert!(!bytes.is_empty());
    }

    /// The positional read's eligibility probe: bytes below the size, none
    /// at or past it, and no evidence (`None`) when the read itself fails,
    /// which keeps the read on the stream. The probe reads by position, so
    /// the stream goes on from where it stood, descriptor offset included.
    #[test]
    fn holds_bytes_at_tells_the_end_of_a_buffered_file_and_leaves_the_stream() {
        use std::io::Seek as _;
        let (mut r, bytes, dir) = small_buffered(100);
        let mut out = Vec::new();
        assert_eq!(r.append_payload(5, &mut out).unwrap(), 5);
        let fd_offset = |r: &super::FileReader| match &r.0 {
            super::Inner::Buffered(b, _) => {
                let mut file: &std::fs::File = b.get_ref();
                file.stream_position().unwrap()
            }
            #[cfg(feature = "linux-direct-io")]
            super::Inner::Direct(_) => unreachable!("a buffered reader"),
            super::Inner::Positional(_) => unreachable!("a stream reader"),
        };
        let before = fd_offset(&r);
        assert_eq!(r.holds_bytes_at(0), Some(true));
        assert_eq!(r.holds_bytes_at(99), Some(true));
        assert_eq!(r.holds_bytes_at(100), Some(false));
        assert_eq!(r.holds_bytes_at(1 << 40), Some(false));
        assert_eq!(fd_offset(&r), before);
        // The rest, across several refills of the 16-byte buffer.
        assert_eq!(r.append_payload(500, &mut out).unwrap(), 95);
        assert_eq!(out, bytes);

        // A descriptor that cannot be read says nothing either way.
        let path = dir.path().join("write-only.bin");
        std::fs::write(&path, b"bytes").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let r = super::FileReader::over_buffered(16, file);
        assert_eq!(r.holds_bytes_at(0), None);
        assert_eq!(r.holds_bytes_at(5), None);
    }

    /// The probe under `O_DIRECT`, at a size no alignment divides: an aligned
    /// read whose short delivery at the end answers `Some(false)`, and the
    /// stream goes on with the bytes it had not yet delivered.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn holds_bytes_at_tells_the_end_of_a_direct_file_and_leaves_the_stream() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("in.bin");
        let len = 3 * 4096 + 777;
        #[allow(clippy::cast_possible_truncation)]
        let bytes: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let invocation = crate::host::Invocation::new();
        let mut r = match super::FileReader::open_in(&path, true, &invocation) {
            Err(err) if matches!(err.kind(), crate::ErrorKind::PlatformUnsupported { .. }) => {
                return;
            }
            result => result.unwrap(),
        };
        let mut out = Vec::new();
        assert_eq!(r.append_payload(1000, &mut out).unwrap(), 1000);
        let size = len as u64;
        assert_eq!(r.holds_bytes_at(0), Some(true));
        assert_eq!(r.holds_bytes_at(size - 1), Some(true));
        assert_eq!(r.holds_bytes_at(size), Some(false));
        assert_eq!(r.holds_bytes_at(size + 4096), Some(false));
        // A failed read, here a range that overflows, is no evidence.
        assert_eq!(r.holds_bytes_at(u64::MAX), None);
        assert_eq!(r.append_payload(len, &mut out).unwrap(), len - 1000);
        assert_eq!(out, bytes);
    }

    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_stream_records_read_ahead_when_dropped_early() {
        use crate::host::{Invocation, SealOutcome};

        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("in.bin");
        let len = 4 * crate::write::IO_BUF_BYTES as u64;
        std::fs::File::create(&path).unwrap().set_len(len).unwrap();
        let invocation = Invocation::new();
        let mut reader = match super::FileReader::open_in(&path, true, &invocation) {
            Err(err) if matches!(err.kind(), crate::ErrorKind::PlatformUnsupported { .. }) => {
                return;
            }
            result => result.unwrap(),
        };

        reader.skip(len / 2).unwrap();
        let SealOutcome::Outstanding(census) = invocation.seal() else {
            panic!("the live stream should keep the invocation open");
        };
        assert_eq!(census.session, 1);
        drop(reader);

        let SealOutcome::Sealed(snapshot) = invocation.seal() else {
            panic!("the dropped stream should let the invocation seal");
        };
        assert!(snapshot.get("direct_extent_bytes_high_water").unwrap_or(0) > 0);
        assert_eq!(snapshot.get("direct_extent_leased_bytes").unwrap_or(0), 0);
    }

    /// The header is read before the threads the operation requires exist, so
    /// one long enough to start a direct stream's read-ahead starts none.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn reading_a_long_header_starts_no_direct_read_ahead() {
        use crate::host::SealOutcome;

        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("in.osm.pbf");
        let program = "x".repeat(4 * crate::write::IO_BUF_BYTES);
        let header = crate::block_builder::HeaderBuilder::new()
            .writing_program(&program)
            .build()
            .unwrap();
        let mut writer = crate::writer::PbfWriter::new(
            std::fs::File::create(&path).unwrap(),
            crate::writer::Compression::None,
        );
        writer.write_header(&header).unwrap();
        writer.flush().unwrap();
        let host = crate::host::Host::for_tests();
        let reader = match crate::ElementReader::open_with(&path, true, &host) {
            Err(err) if crate::test_support::is_direct_io_refusal(&err) => {
                crate::test_support::skip(format!("O_DIRECT not supported: {err}"));
                return;
            }
            result => result.unwrap(),
        };
        drop(reader);
        let SealOutcome::Sealed(snapshot) = host.invocation.seal() else {
            panic!("the dropped reader should let the invocation seal");
        };
        assert_eq!(snapshot.get("direct_extent_bytes_high_water"), Some(0));
    }

    /// Every Linux build hints sequential readahead on a buffered open. The
    /// hint used to compile only with the `O_DIRECT` or `io_uring` feature,
    /// so a default build read without it while every published number was
    /// measured with it; this runs in the no-feature build too.
    #[test]
    fn a_buffered_open_advises_sequential_readahead() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("in.bin");
        std::fs::write(&path, b"bytes").unwrap();
        let before = hint_attempts(Hint::Sequential);
        let _reader =
            super::FileReader::buffered_in(&path, &crate::host::Call::detached()).unwrap();
        assert_eq!(
            hint_attempts(Hint::Sequential),
            before + 1,
            "FileReader::buffered_in must advise POSIX_FADV_SEQUENTIAL exactly once"
        );
    }
}
