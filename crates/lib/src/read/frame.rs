//! The one blob-frame decoder.
//!
//! Every PBF read path starts at the same envelope:
//! `[4-byte BE header_len][BlobHeader protobuf][Blob protobuf]`. [`Frames`]
//! is the one state machine that walks it, generic over where the bytes come
//! from. `BlobReader` (streaming or by position, and its header walks),
//! `HeaderWalker` (`pread` at an offset), the raw-frame walks that pass
//! frames through undecoded ([`Frames::next_raw`]) and the input-front probes
//! all hold a `Frames` over their own source and nothing else of the frame
//! format: the length prefix, the EOF policy, both size guards, the header
//! parse (which owns the declared-datasize guards: present, positive, under
//! the cap), the leading-header rule, the truncation errors and the provenance stamped on every failure live here
//! once.
//!
//! The frame format used to be decoded in three places with three copies of
//! that policy, and the copies disagreed about everything a user sees: where
//! an error was located, whether it named the blob, how a truncation was
//! worded. The disagreements were pinned rather than fixed until the decoders
//! became one; `crates/lib/src/read/frame_conformance_tests.rs` now holds every source to
//! one expectation per case.
//!
//! # Sources
//!
//! A source is any [`FrameSource`]: every `Read` is one, and
//! `HeaderWalker`'s `PreadSource` is the other. Skipping a payload unread
//! needs [`FrameSkip`], whose implementations keep the I/O shape each caller
//! was measured with: `BufReader::seek_relative` plus one sentinel byte for
//! a seekable stream (a plain `Seek::seek` discards the buffer, see
//! `reference/performance/read-pipeline.md` "`seek_raw` BufReader-discard fix"),
//! `FileReader::skip` for the command readers and the public seekable reader
//! (the same for buffered input,
//! a discarding read for O_DIRECT, and in the positional mode an extent
//! check against the size captured on entering it), and an extent check
//! against the size captured at open for the pread walker. A
//! `Frames<FileReader>` appends a header and a payload through separate
//! functions (`FileReader::append_header`, `FileReader::append_payload`),
//! so the positional mode can clip the one to the captured size and read
//! the other at its declared length.
//!
//! # EOF policy
//!
//! A frame boundary with 0-3 bytes remaining is clean EOF: a partial length
//! prefix cannot start a frame, and per
//! `reference/truncation-handling.md` in the repository a clean cut at a frame boundary is tolerated. Anything past the prefix is
//! a committed read: truncation there is a hard error, not EOF.
//!
//! A walk held to the size its input had when it was opened
//! ([`Frames::end_at`]) applies the same rules at that size, and refuses a
//! source that ends before it.
//!
//! # Provenance
//!
//! Every error out of a frame is located at the frame: the input's path (when
//! the source was opened from one), the frame's 0-based ordinal (while the
//! walk counts from the stream start) and the frame's start offset (when the
//! source has a position). The same (ordinal, frame start) pair is what
//! callers stamp on failures of the work they do with a frame afterwards, so
//! a frame-level error and a decode error on the same blob name the same
//! place. The precise extent a truncation broke is in the message.
//! Cancellation is not a fault of the input and stays unlocated.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use super::blob_wire::{BlobBody, BodySkip};
use super::stream_ahead::StreamAhead;
use crate::blob::{
    BlobKind, BlobReaderSource, BlobSite, ByteOffset, MAX_BLOB_HEADER_SIZE, WireBlobHeader,
    warn_unrecognised_indexdata,
};
use crate::blob_meta::BlobIndex;
use crate::error::{BlobError, Error, Location, Result, new_blob_error};
use crate::file_reader::FileReader;

/// Where frames come from.
pub(crate) trait FrameSource {
    /// Fill `buf` from the current position, stopping short only where the
    /// input ends. Returns the bytes delivered. Used for the length prefix
    /// alone, so a short count is the clean-EOF signal; every other failure
    /// is an error and is never read as end of input. `PreadSource` relies
    /// on that use: a `fill` marks a frame's start for its density gate.
    fn fill(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;

    /// Append up to `n` bytes to `out`, stopping short only where the input
    /// ends, and return how many were appended. Used for header and payload
    /// bytes, whose shortfall is a truncation.
    fn append(&mut self, n: usize, out: &mut Vec<u8>) -> std::io::Result<usize>;
}

impl<R: Read> FrameSource for R {
    fn fill(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            match self.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(filled)
    }

    /// A bounded `read_to_end` into the caller's buffer, reserved to `n`
    /// first: a caller that sized `out` exactly gets no reallocation. Whether
    /// the spare capacity is zero-filled is the reader's: one that implements
    /// only `read` gets std's default `read_buf`, which zero-fills and keeps
    /// reads at 8 KiB-and-doubling sizes. `Take` reports a short input as a
    /// short count.
    ///
    /// `FileReader` is such a reader, and `Read::read_buf` is unstable, so it
    /// cannot opt out here. A `Frames` built over a `FileReader` by
    /// [`Frames::over_file`] or [`Frames::of_file_input`] uses
    /// `FileReader::append_payload` instead, which does not zero-fill `out`
    /// first; this fallback remains for every other reader, including a
    /// `FileReader` handed to the public `BlobReader::new`, where it is
    /// slower but equally correct.
    fn append(&mut self, n: usize, out: &mut Vec<u8>) -> std::io::Result<usize> {
        out.reserve(n);
        self.by_ref().take(n as u64).read_to_end(out)
    }
}

/// A source that can hand a payload out as shared bytes it already owns,
/// instead of appending a copy ([`Frames::next_leased`]).
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) trait LeaseSource: FrameSource {
    /// Up to `n` bytes from the current position as one `Bytes`, stopping
    /// short only where the input ends, as [`FrameSource::append`] does.
    /// The second value is the capacity of the entire backing allocation.
    fn lease(&mut self, n: usize) -> std::io::Result<(bytes::Bytes, usize)>;
}

/// A source that can pass over a payload without delivering it.
pub(crate) trait FrameSkip: FrameSource {
    /// Move `n` bytes forward. `Ok(false)` when the input ends first.
    fn skip_bytes(&mut self, n: u64) -> std::io::Result<bool>;
}

/// Seek `n - 1` bytes relative (which keeps a `BufReader`'s buffer when the
/// target lies inside it), then read the last byte, because a seek past the
/// end succeeds and only the read can tell. A zero-byte skip reads nothing.
impl<R: BlobReaderSource> FrameSkip for R {
    fn skip_bytes(&mut self, n: u64) -> std::io::Result<bool> {
        if n == 0 {
            return Ok(true);
        }
        let back = i64::try_from(n - 1)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "skip too long"))?;
        self.skip_relative(back)?;
        let mut sentinel = [0u8; 1];
        Ok(self.fill(&mut sentinel)? == 1)
    }
}

/// `FileReader::skip`: the seek-and-sentinel above for buffered input,
/// for O_DIRECT a read of the skipped bytes that discards them, short at
/// the end of the input.
impl FrameSkip for FileReader {
    fn skip_bytes(&mut self, n: u64) -> std::io::Result<bool> {
        match self.skip(n) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// Which optional `BlobHeader` fields a walk keeps. Each consumer sets its
/// own: a sequential element read skips tagdata and way members (and, on
/// hot paths that never ask for a blob index, indexdata), while header
/// walks and raw passthrough keep tagdata and indexdata. The flags decide
/// copy versus skip only; see [`WireBlobHeader::parse`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeaderFields {
    pub(crate) tagdata: bool,
    pub(crate) indexdata: bool,
    pub(crate) waymembers: bool,
}

impl HeaderFields {
    /// Tagdata and indexdata, no way members: header walks and passthrough.
    pub(crate) const INDEXES: HeaderFields = HeaderFields {
        tagdata: true,
        indexdata: true,
        waymembers: false,
    };
}

/// Which frame a header, payload or error belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameId {
    /// Offset of the frame's length prefix; `None` when the source has no
    /// position (a bare `Read`).
    pub(crate) start: Option<u64>,
    /// 0-based ordinal of the frame in its stream; `None` once a seek has
    /// broken the count from the stream start.
    pub(crate) ordinal: Option<u64>,
}

/// An indexdata diagnostic whose delivery is deferred to a read-ahead cursor.
#[derive(Clone, Debug)]
pub(super) struct IndexWarning {
    pub(super) len: usize,
    pub(super) offset: Option<u64>,
}

/// A frame's header, parsed. The payload has not been touched.
pub(crate) struct FrameHeader {
    pub(crate) id: FrameId,
    /// Length of the `BlobHeader` protobuf, i.e. the frame's prefix value.
    pub(crate) header_len: usize,
    /// Declared payload length, bounded by `MAX_BLOB_DATASIZE`.
    pub(crate) data_size: usize,
    pub(crate) header: WireBlobHeader,
}

impl FrameHeader {
    /// Bytes consumed by prefix + header, i.e. the offset of the payload
    /// within the frame.
    pub(crate) fn payload_offset(&self) -> usize {
        4 + self.header_len
    }
}

/// A header returned and its payload not yet consumed.
#[derive(Clone, Copy, Debug)]
struct Pending {
    id: FrameId,
    data_size: usize,
    /// Whether the frame is an OSMHeader.
    header: bool,
    /// For a data frame on a walk that refuses a partially indexed input,
    /// whether its header carried readable indexdata; `None` otherwise. Fed
    /// to the guard once the frame is complete.
    readable_index: Option<bool>,
}

/// The partially-indexed rule, owned by the frame walk: what the first data
/// blob said about indexdata, and where the first data blob without it sits.
/// `L` is that location. Fed every data blob in file order; a file is
/// partial once it has shown both kinds, and the refusal names the first
/// unindexed data blob, whether it came before or after the first indexed
/// one.
#[derive(Clone, Debug)]
pub(crate) struct PartialIndexGuard<L> {
    /// Whether the first data blob carried readable indexdata; `None` until
    /// the walk has seen one.
    first_indexed: Option<bool>,
    /// Where the first data blob without readable indexdata sits; `None`
    /// until one has been seen.
    first_unindexed: Option<L>,
}

impl<L> Default for PartialIndexGuard<L> {
    fn default() -> Self {
        Self {
            first_indexed: None,
            first_unindexed: None,
        }
    }
}

impl PartialIndexGuard<FrameId> {
    /// Commit one completed frame's observation (`completion`), the step
    /// every frame walk takes once the frame's payload is accounted for: a
    /// frame whose payload read failed or was truncated never reaches it,
    /// and an envelope error is judged after it. The refusal is located by
    /// `locate` at the first unindexed data blob, which may be an earlier
    /// frame. A frame that is not a data blob observes nothing.
    pub(crate) fn commit(
        &mut self,
        completion: FrameCompletion,
        locate: impl FnOnce(FrameId) -> Location,
    ) -> Result<()> {
        match completion.readable_index {
            Some(readable) => match self.observe(readable, completion.id) {
                Some(first_unindexed) => Err(partial_index_error().locate(locate(first_unindexed))),
                None => Ok(()),
            },
            None => Ok(()),
        }
    }
}

impl<L: Copy> PartialIndexGuard<L> {
    /// Record one data blob, `indexed` when it carries readable indexdata.
    /// Returns the location of the first unindexed data blob once the file
    /// has shown both kinds.
    pub(crate) fn observe(&mut self, indexed: bool, at: L) -> Option<L> {
        if !indexed && self.first_unindexed.is_none() {
            self.first_unindexed = Some(at);
        }
        match self.first_indexed {
            None => {
                self.first_indexed = Some(indexed);
                None
            }
            Some(first) if first != indexed => self.first_unindexed,
            Some(_) => None,
        }
    }
}

/// A frame whose payload has been accounted for (read, skipped, or for a
/// positional walk extent-checked with its read still to come), as the
/// partial-index guard needs it: the frame and, for a data frame on a walk
/// that judges the mixture, whether its header carried readable indexdata.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameCompletion {
    pub(crate) id: FrameId,
    pub(crate) readable_index: Option<bool>,
}

/// The refusal [`PartialIndexGuard`] raises, unlocated: the caller locates
/// it at the blob the guard returned. Typed `MissingIndexdata` with
/// `partial`, so a front end can point at the remedy (`pbfhogg cat`
/// indexes every blob).
pub(crate) fn partial_index_error() -> Error {
    crate::error::new_partial_indexdata(
        "the file is partially indexed: some data blobs have readable indexdata and \
         others do not, and this is the first data blob without it",
    )
}

/// The frame state machine over a source `S`. See the module doc.
///
/// Protocol: [`Self::next_header`], then at most one of
/// [`Self::read_payload`] or [`Self::skip_payload`] before the next header.
/// Dropping the walk with a payload pending is fine (a probe that stops at a
/// header); asking for another header first is a bug and an error. Any
/// located failure ends the walk: every later call is an error until
/// a successful [`Self::seek`], because a source that
/// failed partway through a frame would otherwise have the rest of that frame
/// read as the next one.
#[derive(Clone, Debug)]
pub(crate) struct Frames<S> {
    pub(crate) src: S,
    /// How header bytes are appended from `src`: the source's
    /// [`FrameSource::append`], or `FileReader::append_header` chosen by the
    /// `FileReader` constructors (a trait impl cannot pick it: the blanket
    /// impl over `Read` already covers `FileReader`).
    append: AppendFn<S>,
    /// How payload bytes are appended: the same as `append` for every source
    /// but a `FileReader`, whose positional mode reads a payload at its
    /// declared length where it clips a header to the captured size
    /// (`FileReader::append_payload`).
    append_payload: AppendFn<S>,
    /// The open file of a buffered stream, for read-ahead on it. `None` for
    /// every source but a `FileReader` ([`Frames::over_file`]).
    stream_file: StreamFileFn<S>,
    /// Told the extent of every completed frame and whether it was the
    /// OSMHeader: `FileReader::frame_done` for a `FileReader` (its positional
    /// source sizes its header reads by frame density), nothing for any
    /// other source.
    frame_done: FrameDoneFn<S>,
    /// The read-ahead running for this walk, told of every frame it passes
    /// ([`Self::report_to`]).
    ahead: Option<Arc<StreamAhead>>,
    /// The source's position: a frame boundary between frames, the payload
    /// start while one is pending. `None` when the source has no position or
    /// a failure left it unknown.
    pos: Option<u64>,
    /// Where the input ends for this walk ([`Self::end_at`]); `None` for
    /// wherever the source does.
    end: Option<u64>,
    /// Where the stream starts: the construction position, fixed across
    /// seeks. An OSMHeader is leading only here.
    stream_start: u64,
    /// The ordinal of the next frame; `None` once the count is unknowable.
    next_ordinal: Option<u64>,
    path: Option<Arc<Path>>,
    diagnostics: crate::host::Diagnostics,
    defer_index_warnings: bool,
    index_warning: Option<IndexWarning>,
    cancel: crate::host::Invocation,
    /// The current frame's `BlobHeader` bytes, reused across frames.
    header_buf: Vec<u8>,
    pub(crate) fields: HeaderFields,
    pending: Option<Pending>,
    failed: bool,
    /// Present when this walk refuses a partially indexed input. Armed by
    /// default on a command input ([`Self::of_input`], and
    /// `BlobReader::open_in`); see [`Self::accept_partial_index`].
    partial_index: Option<PartialIndexGuard<FrameId>>,
}

/// The append a [`Frames`] reads header and payload bytes with.
type AppendFn<S> = fn(&mut S, usize, &mut Vec<u8>) -> std::io::Result<usize>;

/// The file behind a buffered stream, shared.
type StreamFileFn<S> = fn(&S) -> Option<Arc<std::fs::File>>;

/// [`Frames::stream_file`] of a source that has none.
fn no_stream_file<S>(_: &S) -> Option<Arc<std::fs::File>> {
    None
}

/// The completion hook ([`Frames::frame_done`]): a frame's length and
/// whether it was the OSMHeader.
type FrameDoneFn<S> = fn(&mut S, u64, bool);

/// [`Frames::frame_done`] of a source that wants no word of frames.
fn no_frame_done<S>(_: &mut S, _: u64, _: bool) {}

impl<S: FrameSource> Frames<S> {
    /// A walk over `src`, whose position is `start` (`None` for a source
    /// with none). The ordinal counts from 0 when the walk starts at the
    /// beginning of the input or has no position to say otherwise, and is
    /// unknown for a walk that starts mid-input.
    pub(crate) fn new(src: S, start: Option<u64>, fields: HeaderFields) -> Self {
        let append = <S as FrameSource>::append;
        Self::with_append(src, start, fields, append, append)
    }

    fn with_append(
        src: S,
        start: Option<u64>,
        fields: HeaderFields,
        append: AppendFn<S>,
        append_payload: AppendFn<S>,
    ) -> Self {
        Frames {
            src,
            append,
            append_payload,
            stream_file: no_stream_file,
            frame_done: no_frame_done,
            ahead: None,
            pos: start,
            end: None,
            stream_start: start.unwrap_or(0),
            next_ordinal: matches!(start, None | Some(0)).then_some(0),
            path: None,
            diagnostics: crate::host::Diagnostics::discard(),
            defer_index_warnings: false,
            index_warning: None,
            cancel: crate::host::Invocation::new(),
            header_buf: Vec::new(),
            fields,
            pending: None,
            failed: false,
            partial_index: None,
        }
    }

    /// A walk over a command input from its first byte, with the run's
    /// diagnostics and cancellation, its errors naming `path`. It refuses a
    /// partially indexed input ([`Self::refuse_partial_index`]); a command
    /// exempt from that policy opts out with [`Self::accept_partial_index`].
    pub(crate) fn of_input(src: S, path: &Path, host: &crate::host::Entered<'_>) -> Self {
        Self::new(src, Some(0), HeaderFields::INDEXES).command_input(path, host)
    }
}

impl Frames<FileReader> {
    /// [`Frames::new`] over a `FileReader`, appending through
    /// `FileReader::append_header` and `FileReader::append_payload`, so a
    /// payload avoids std's zero-filling default (`FrameSource::append`). Every
    /// `Frames<FileReader>` the crate builds goes through this or
    /// [`Self::of_file_input`].
    pub(crate) fn over_file(src: FileReader, start: Option<u64>, fields: HeaderFields) -> Self {
        let mut frames = Self::with_append(
            src,
            start,
            fields,
            FileReader::append_header,
            FileReader::append_payload,
        );
        frames.stream_file = FileReader::buffered_stream_file;
        frames.frame_done = FileReader::frame_done;
        frames
    }

    /// This walk with its reader in the positional mode
    /// (`FileReader::into_positional`), when it stands healthy between
    /// frames at a known position and the reader qualifies: from here on a
    /// skipped payload is not read. The walk back otherwise. Either way it
    /// stops reporting to any read-ahead it had ([`Self::report_to`]).
    #[allow(
        clippy::result_large_err,
        reason = "the refusal hands the walk back whole; taken once per walk"
    )]
    pub(crate) fn into_positional(self) -> std::result::Result<Self, Self> {
        if self.src.is_positional() {
            return Ok(self);
        }
        // Detachable means between frames, unfailed, at a known position.
        let (src, parked) = self.detach()?;
        let Some(pos) = parked.position() else {
            return Err(parked.attach_file(src));
        };
        let path = parked.path.clone();
        let cancel = parked.cancel.clone();
        match src.into_positional(pos, path, &cancel) {
            Ok(src) => Ok(parked.attach_file(src)),
            Err(src) => Err(parked.attach_file(src)),
        }
    }

    /// [`Frames::of_input`] over a `FileReader`, as [`Self::over_file`].
    pub(crate) fn of_file_input(
        src: FileReader,
        path: &Path,
        host: &crate::host::Entered<'_>,
    ) -> Self {
        Self::over_file(src, Some(0), HeaderFields::INDEXES).command_input(path, host)
    }
}

/// The source of a walk taken off its own ([`Frames::detach`]) and not yet
/// given a new one ([`Frames::attach`]). It is not a [`FrameSource`], so a
/// detached walk cannot be read at all.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Detached;

/// The append a detached walk carries; unreachable, since no read method
/// exists on a walk whose source is not a [`FrameSource`].
fn detached_append(_: &mut Detached, _: usize, _: &mut Vec<u8>) -> std::io::Result<usize> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl<S> Frames<S> {
    /// Whether this walk stands between frames, unfailed, at a known
    /// position: the state [`Self::detach`] moves.
    pub(crate) fn detachable(&self) -> bool {
        !self.failed && self.pending.is_none() && self.pos.is_some()
    }

    /// Take this walk off its source, between frames: the source, and the
    /// walk's state (position, stream start, ordinal, path, diagnostics,
    /// cancellation, field retention, warning deferral and the partial-index
    /// guard with what it has seen) parked on [`Detached`] until
    /// [`Frames::attach`] gives it a new source. The walk back, unchanged,
    /// when it is not [`Self::detachable`].
    #[allow(
        clippy::result_large_err,
        reason = "the refusal hands the walk back whole; taken once per read"
    )]
    pub(crate) fn detach(self) -> std::result::Result<(S, Frames<Detached>), Self> {
        if !self.detachable() {
            return Err(self);
        }
        let Frames {
            src,
            append: _,
            append_payload: _,
            stream_file: _,
            frame_done: _,
            // Granted for the walk over this source, so it ends with it.
            ahead: _,
            pos,
            end,
            stream_start,
            next_ordinal,
            path,
            diagnostics,
            defer_index_warnings,
            index_warning,
            cancel,
            header_buf: _,
            fields,
            pending: _,
            failed: _,
            partial_index,
        } = self;
        let state = Frames {
            src: Detached,
            append: detached_append,
            append_payload: detached_append,
            stream_file: no_stream_file,
            frame_done: no_frame_done,
            ahead: None,
            pos,
            end,
            stream_start,
            next_ordinal,
            path,
            diagnostics,
            defer_index_warnings,
            index_warning,
            cancel,
            header_buf: Vec::new(),
            fields,
            pending: None,
            failed: false,
            partial_index,
        };
        Ok((src, state))
    }
}

impl Frames<Detached> {
    /// Give a detached walk the `FileReader` `src`, which must stand at the
    /// walk's position, with its own header and payload appends
    /// ([`Frames::over_file`]): the walk goes on exactly where it stood.
    pub(crate) fn attach_file(self, src: FileReader) -> Frames<FileReader> {
        let Frames {
            src: Detached,
            append: _,
            append_payload: _,
            stream_file: _,
            frame_done: _,
            ahead: _,
            pos,
            end,
            stream_start,
            next_ordinal,
            path,
            diagnostics,
            defer_index_warnings,
            index_warning,
            cancel,
            header_buf,
            fields,
            pending,
            failed,
            partial_index,
        } = self;
        Frames {
            src,
            append: FileReader::append_header,
            append_payload: FileReader::append_payload,
            stream_file: FileReader::buffered_stream_file,
            frame_done: FileReader::frame_done,
            ahead: None,
            pos,
            end,
            stream_start,
            next_ordinal,
            path,
            diagnostics,
            defer_index_warnings,
            index_warning,
            cancel,
            header_buf,
            fields,
            pending,
            failed,
            partial_index,
        }
    }
}

impl<S> Frames<S> {
    /// Make this walk a command input's: `path`, the run's diagnostics and
    /// cancellation, and the refusal of a partially indexed input.
    fn command_input(mut self, path: &Path, host: &crate::host::Entered<'_>) -> Self {
        self.path = Some(Arc::from(path));
        self.diagnostics = host.diagnostics.clone();
        self.cancel = host.invocation.clone();
        self.refuse_partial_index();
        self
    }

    /// Refuse a partially indexed input: data blobs with readable indexdata
    /// on some and not others, in either order. Once a completed data frame
    /// shows the mixture, the walk ends with the typed missing-indexdata
    /// error (`partial`), located at the first data blob without readable
    /// indexdata. A wholly indexed and a wholly unindexed input both pass;
    /// whether a wholly unindexed one is acceptable stays the caller's
    /// first-blob gate. Indexdata that is present but unreadable counts as
    /// absent, as it does for every consumer.
    ///
    /// This is the project's policy for command inputs (ruled 2026-10-26):
    /// a command fails loudly on such a file and the front end points at
    /// `pbfhogg cat`, which indexes every blob, rather than each path
    /// arguing whether it could cope with the missing indexdata. `check
    /// --ids`, `--refs` and `--locations` keep the guard armed and report
    /// its error as a stopped check (`check::CheckOutcome::stop_on_finding`),
    /// a negative answer rather than a refusal. It is
    /// judged here, in the one frame walk every reader shares, so a command
    /// cannot accept the file on one path and refuse it on another. The
    /// observation needs the indexdata parsed, so an armed walk parses it
    /// even where the caller asked not to keep it, and then drops it.
    pub(crate) fn refuse_partial_index(&mut self) {
        self.partial_index = Some(PartialIndexGuard::default());
    }

    /// Exempt this walk from [`Self::refuse_partial_index`]. Only for a
    /// command whose job is the file as it is: `cat` (the remedy), `check
    /// --index` (which reports the mixture as a violation) and `inspect`'s
    /// descriptions. The call site says which.
    pub(crate) fn accept_partial_index(&mut self) {
        self.partial_index = None;
    }

    pub(crate) fn set_path(&mut self, path: Option<Arc<Path>>) {
        self.path = path;
    }

    pub(crate) fn path(&self) -> Option<&Arc<Path>> {
        self.path.as_ref()
    }

    pub(crate) fn set_diagnostics(&mut self, diagnostics: crate::host::Diagnostics) {
        self.diagnostics = diagnostics;
    }

    pub(super) fn defer_index_warnings(&mut self) {
        self.defer_index_warnings = true;
    }

    pub(super) fn take_index_warning(&mut self) -> Option<IndexWarning> {
        self.index_warning.take()
    }

    #[cold]
    fn report_index_warning(&mut self, len: usize, offset: Option<u64>) {
        if self.defer_index_warnings {
            self.index_warning
                .get_or_insert(IndexWarning { len, offset });
        } else {
            warn_unrecognised_indexdata(
                &self.diagnostics,
                &self.cancel,
                len,
                BlobSite {
                    source: self.path.as_deref(),
                    offset,
                },
            );
        }
    }

    pub(crate) fn set_cancel(&mut self, cancel: crate::host::Invocation) {
        self.cancel = cancel;
    }

    pub(crate) fn cancel_token(&self) -> &crate::host::Invocation {
        &self.cancel
    }

    /// The source's current position, when known.
    pub(crate) fn position(&self) -> Option<u64> {
        self.pos
    }

    /// Hold this walk to an input of `end` bytes, the size it had when it was
    /// opened: what lies past that is not part of the input, so a frame that
    /// crosses it is truncated, and a source that ends before it is refused.
    /// For a walk that knows its position.
    pub(crate) fn end_at(&mut self, end: u64) {
        self.end = Some(end);
    }

    /// Whether a frame part ending at `end` runs past the input's end.
    fn past_end(&self, end: Option<u64>) -> bool {
        matches!((end, self.end), (Some(end), Some(limit)) if end > limit)
    }

    /// Read-ahead for this walk, when it is a buffered stream over a regular
    /// file with enough left to read. Only for a caller that will read
    /// whatever it reaches (`read::stream_ahead`).
    pub(crate) fn stream_ahead(&self) -> Option<StreamAhead> {
        StreamAhead::of((self.stream_file)(&self.src)?, self.pos?)
    }

    /// Tell `ahead` of every frame this walk passes from here on, until a seek
    /// or a change of source. Its thread is stopped by its own guard.
    pub(crate) fn report_to(&mut self, ahead: Option<Arc<StreamAhead>>) {
        self.ahead = ahead;
    }

    /// Run `walk` over these frames, on this thread, with read-ahead where
    /// the source allows it. `walk` must read whatever it reaches. The
    /// read-ahead has ended, its thread joined, when this returns, so start
    /// every thread the operation cannot do without before or after it.
    pub(crate) fn with_read_ahead<T>(
        &mut self,
        host: &crate::host::Entered<'_>,
        walk: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let Some(ahead) = self.stream_ahead() else {
            return walk(self);
        };
        let ahead = &Arc::new(ahead);
        // Nothing but the guard stops this one.
        let shutdown = &std::sync::atomic::AtomicBool::new(false);
        let walked = crate::threads::scope(&host.invocation, |scope| {
            let adviser = ahead.start(scope, shutdown, &host.invocation);
            if adviser.is_some() {
                self.report_to(Some(Arc::clone(ahead)));
            }
            let walked = walk(self);
            // Stopped before the scope joins it.
            drop(adviser);
            walked
        });
        self.report_to(None);
        StreamAhead::emit(&host.invocation);
        walked
    }

    /// The identity the next frame will have: the current position and
    /// ordinal. Meaningful between frames.
    pub(crate) fn next_id(&self) -> FrameId {
        FrameId {
            start: self.pos,
            ordinal: self.next_ordinal,
        }
    }

    /// Whether a failure has ended the walk.
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    /// End the walk after a failure the caller found in a frame this walk
    /// delivered (a `Blob` envelope that does not parse, say).
    pub(crate) fn poison(&mut self) {
        self.failed = true;
        self.pending = None;
        self.pos = None;
    }

    /// The source was moved to `pos` (`None`: a move that failed, leaving the
    /// position unknown). Any pending payload is forgotten. A successful move
    /// to the start of an input that begins at 0 restarts the ordinal count;
    /// any other target loses it, because a stale count stamped on a later
    /// error would name the wrong frame. A failed move loses both the
    /// position and the count: the walk goes on as a positionless one, which
    /// names no offset and no blob and never takes an OSMHeader as leading.
    /// A failure is not cleared here: [`Self::seek`] and
    /// `Frames::seek_positional` clear it on success,
    /// and a failed move keeps whatever failure the walk already carried.
    pub(crate) fn reposition(&mut self, pos: Option<u64>) {
        self.pending = None;
        self.ahead = None;
        // A refusing walk stays refusing, but what it saw before the move is
        // forgotten: a rewind restarts the traversal, and after any other
        // move the guard judges only the frames it walks from there.
        if let Some(guard) = self.partial_index.as_mut() {
            *guard = PartialIndexGuard::default();
        }
        self.pos = pos;
        self.next_ordinal = pos.and_then(|pos| (pos == 0 && self.stream_start == 0).then_some(0));
    }

    /// The location of frame `id` in this walk's input.
    #[cold]
    pub(crate) fn location(&self, id: FrameId) -> Location {
        Location::new(self.path.as_ref(), id.ordinal, id.start.map(ByteOffset))
    }

    /// Locate a failure of the work done with frame `id` after it was read
    /// (its decode, say) at that frame. A cancellation stays unlocated and a
    /// location already attached is kept.
    #[cold]
    pub(crate) fn locate(&self, id: FrameId, err: Error) -> Error {
        err.locate_blob(self.location(id))
    }

    /// Locate `err` at frame `id` and end the walk.
    #[cold]
    fn fail(&mut self, id: FrameId, err: Error) -> Error {
        let err = err.locate(self.location(id));
        self.poison();
        err
    }

    /// Refuse the pending frame by its header, its payload never demanded:
    /// `err` located at the frame, and the walk ends there.
    pub(crate) fn refuse_pending(&mut self, err: Error) -> Error {
        match self.take_pending() {
            Ok(pending) => self.fail(pending.id, err),
            Err(misuse) => misuse,
        }
    }

    /// The pending frame, or the error for asking without one (which, as a
    /// misuse of the walk, ends it like any other failure).
    fn take_pending(&mut self) -> Result<Pending> {
        if self.failed {
            return Err(used_after_failure());
        }
        match self.pending.take() {
            Some(pending) => Ok(pending),
            None => {
                self.poison();
                Err(Error::internal(
                    "frame payload requested with no frame header read",
                ))
            }
        }
    }

    /// The pending payload was consumed in full: the walk is at the next
    /// frame boundary.
    ///
    /// A refusing walk then judges the completed frame: it is observed only
    /// once whole, so a frame whose payload is truncated is the truncation
    /// error, and a probe that drops the walk at a header observes nothing.
    fn finish(&mut self, pending: Pending) -> Result<FrameCompletion> {
        self.pos = self
            .pos
            .map(|payload_start| payload_start + pending.data_size as u64);
        self.next_ordinal = self.next_ordinal.map(|n| n + 1);
        if let (Some(start), Some(end)) = (pending.id.start, self.pos) {
            (self.frame_done)(&mut self.src, end - start, pending.header);
        }
        // Told before the caller evicts what it has read. A payload skipped
        // counts as passed too: only a walk that reads nearly everything it
        // reaches has read-ahead, and what it skips (frames of unknown type)
        // is behind the frontier like what it read.
        if let (Some(ahead), Some(pos)) = (&self.ahead, self.pos) {
            ahead.advance(pos);
        }
        let completion = FrameCompletion {
            id: pending.id,
            readable_index: pending.readable_index,
        };
        if let Some(mut guard) = self.partial_index.take() {
            // Located at the first unindexed data blob, which may be an
            // earlier frame than this one, and then the walk ends.
            let judged = guard.commit(completion, |id| self.location(id));
            self.partial_index = Some(guard);
            if let Err(err) = judged {
                self.poison();
                return Err(err);
            }
        }
        Ok(completion)
    }
}

impl<S: FrameSource> Frames<S> {
    /// Read the next frame's length prefix and `BlobHeader`, leaving the
    /// source at the payload. `Ok(None)` at clean EOF.
    ///
    /// A tripped cancellation token ends the walk with `Cancelled`,
    /// unlocated; it is checked here only, before a frame is started, so a
    /// frame whose header was read is always finished.
    pub(crate) fn next_header(&mut self) -> Result<Option<FrameHeader>> {
        if self.failed {
            return Err(used_after_failure());
        }
        if self.pending.is_some() {
            self.poison();
            return Err(Error::internal(
                "next frame requested before the last frame's payload was read or skipped",
            ));
        }
        if let Err(e) = self.cancel.check() {
            self.poison();
            return Err(e);
        }
        let id = FrameId {
            start: self.pos,
            ordinal: self.next_ordinal,
        };
        match self.read_header(id) {
            Ok(header) => Ok(header),
            Err(e) => Err(self.fail(id, e)),
        }
    }

    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    fn read_header(&mut self, id: FrameId) -> Result<Option<FrameHeader>> {
        let mut prefix = [0u8; 4];
        // A bounded walk reads no more than the input has left, and all of it:
        // a source that has less has lost its end.
        let left = self
            .end
            .zip(id.start)
            .map(|(end, at)| end.saturating_sub(at));
        let want = left.map_or(prefix.len(), |left| {
            usize::try_from(left).map_or(prefix.len(), |left| left.min(prefix.len()))
        });
        let got = self.src.fill(&mut prefix[..want])?;
        if left.is_some() && got < want {
            return Err(Error::io_kind(
                std::io::ErrorKind::UnexpectedEof,
                "the input ends before the size it had when it was opened",
            ));
        }
        if got < prefix.len() {
            // Clean EOF. A 1-3 byte tail was consumed: keep the position
            // with the source, so a stream that delivers more later is not
            // read as starting at this boundary.
            self.pos = id.start.map(|s| s + got as u64);
            return Ok(None);
        }
        let header_len = check_header_len(u32::from_be_bytes(prefix))?;

        self.header_buf.clear();
        let header_start = id.start.map(|s| s + 4);
        let payload_start = header_start.map(|s| s + header_len as u64);
        if self.past_end(payload_start) {
            return Err(truncated(TruncatedPart::Header, header_len, header_start));
        }
        let got = match (self.append)(&mut self.src, header_len, &mut self.header_buf) {
            Ok(got) => got,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(e.into()),
        };
        if got < header_len {
            return Err(truncated(TruncatedPart::Header, header_len, header_start));
        }

        let refusing = self.partial_index.is_some();
        let mut header = WireBlobHeader::parse(
            &self.header_buf,
            self.fields.tagdata,
            self.fields.indexdata || refusing,
            self.fields.waymembers,
        )?;
        // The parse refused an absent, non-positive or oversized datasize.
        let data_size = header.datasize.len();
        if self.past_end(payload_start.map(|s| s + data_size as u64)) {
            return Err(truncated(TruncatedPart::Payload, data_size, payload_start));
        }
        // The partial-index observation: readable means a claim a consumer
        // could act on (an unknown version or kind, an inverted range, a count
        // that no blob can hold or a repeated field read as absent), not
        // merely a present field.
        let readable_index =
            (refusing && matches!(header.blob_type, BlobKind::OsmData)).then(|| {
                header
                    .indexdata
                    .as_ref()
                    .and_then(|data| BlobIndex::deserialize(data))
                    .is_some()
            });
        if refusing && !self.fields.indexdata {
            // Parsed for the guard only: the caller sees what it asked for,
            // and no warning about a field it did not ask to read.
            header.indexdata = None;
            header.indexdata_present = false;
            header.unrecognised_indexdata_len = None;
        }
        if let Some(len) = header.unrecognised_indexdata_len {
            self.report_index_warning(len, id.start);
        }
        // A positioned walk knows its stream start; one without a position
        // knows only whether this is the first frame it counted.
        let at_start = match id.start {
            Some(start) => start == self.stream_start,
            None => id.ordinal == Some(0),
        };
        check_header_position(&header.blob_type, at_start)?;

        self.pos = payload_start;
        self.pending = Some(Pending {
            id,
            data_size,
            header: matches!(header.blob_type, BlobKind::OsmHeader),
            readable_index,
        });
        Ok(Some(FrameHeader {
            id,
            header_len,
            data_size,
            header,
        }))
    }

    /// Append the pending payload to `out`.
    pub(crate) fn read_payload(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let pending = self.take_pending()?;
        let got = (self.append_payload)(&mut self.src, pending.data_size, out);
        self.complete_payload(pending, got)
    }

    /// The pending frame's `BlobHeader` bytes, as read: valid between
    /// [`Self::next_header`] and the next header. For a caller that writes
    /// the frame out verbatim (typed `cat`).
    pub(crate) fn header_bytes(&self) -> &[u8] {
        &self.header_buf
    }

    /// Judge a payload read that delivered `got` bytes of the pending
    /// frame's declared size: a shortfall is the payload truncation, any
    /// other failure is located at the frame, and a whole payload finishes
    /// the frame. Shared by every payload read so they refuse alike.
    fn complete_payload(&mut self, pending: Pending, got: std::io::Result<usize>) -> Result<()> {
        let got = match got {
            Ok(got) => got,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(self.fail(pending.id, e.into())),
        };
        if got < pending.data_size {
            let err = truncated(TruncatedPart::Payload, pending.data_size, self.pos);
            return Err(self.fail(pending.id, err));
        }
        self.finish(pending).map(|_| ())
    }

    /// [`Self::complete_payload`] for a pass over the payload that reports
    /// only whether the input held all of it.
    fn complete_skip(&mut self, pending: Pending, passed: std::io::Result<bool>) -> Result<()> {
        let size = pending.data_size;
        self.complete_payload(pending, passed.map(|whole| if whole { size } else { 0 }))
    }

    fn append_envelope(&self, header: &FrameHeader, bytes: &mut Vec<u8>) {
        // The length was parsed from a u32 prefix and checked against the
        // header size limit before the buffer was filled.
        #[allow(clippy::cast_possible_truncation)]
        let prefix = (header.header_len as u32).to_be_bytes();
        bytes.extend_from_slice(&prefix);
        bytes.extend_from_slice(&self.header_buf);
    }

    /// The next frame whole, as raw bytes for passthrough or selective
    /// decode: the prefix, the exact header bytes and the payload in one
    /// buffer sized to the frame.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn next_raw(&mut self) -> Result<Option<RawBlobFrame>> {
        let Some(header) = self.next_header()? else {
            return Ok(None);
        };
        let blob_offset = header.payload_offset();
        // In Germany direct index integrity on bygg, this allocation and
        // the prefix/header copies took about 17 ms out of 1.67 s.
        // The direct reads and copies out of aligned scratch dominate the
        // walk. See reference/performance/read-pipeline.md. A direct walk
        // that needs only payload and claims leases them instead
        // (`Self::next_leased`).
        let mut frame_bytes = Vec::with_capacity(blob_offset + header.data_size);
        self.append_envelope(&header, &mut frame_bytes);
        self.read_payload(&mut frame_bytes)?;
        let WireBlobHeader {
            blob_type,
            indexdata,
            indexdata_present,
            tagdata,
            tagdata_present,
            ..
        } = header.header;
        Ok(Some(RawBlobFrame {
            frame_bytes,
            blob_type,
            blob_offset,
            indexdata: IndexField::of(indexdata.as_ref().map(|d| &d[..]), indexdata_present),
            tagdata,
            tagdata_present,
            id: header.id,
        }))
    }
}

impl<S: LeaseSource> Frames<S> {
    /// The next frame with its payload as a lease from the source
    /// ([`LeaseSource::lease`]) instead of a copy: the walk of
    /// [`Self::next_raw`], with the same header, truncation, location and
    /// partial-index judgements, delivering [`LeasedFrame`].
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    pub(crate) fn next_leased(&mut self) -> Result<Option<LeasedFrame>> {
        self.read_leased(false)
    }

    /// [`Self::next_leased`] with the prefix and the `BlobHeader`, for a frame
    /// that is copied whole or under a header rebuilt from its own.
    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn next_leased_with_envelope(&mut self) -> Result<Option<LeasedFrame>> {
        self.read_leased(true)
    }

    fn read_leased(&mut self, keep_envelope: bool) -> Result<Option<LeasedFrame>> {
        let Some(header) = self.next_header()? else {
            return Ok(None);
        };
        let pending = self.take_pending()?;
        let mut body = bytes::Bytes::new();
        let mut backing_capacity = 0;
        let got = self.src.lease(pending.data_size).map(|(lease, capacity)| {
            backing_capacity = capacity;
            let len = lease.len();
            body = lease;
            len
        });
        self.complete_payload(pending, got)?;
        let envelope = if keep_envelope {
            let mut bytes = Vec::with_capacity(header.payload_offset());
            self.append_envelope(&header, &mut bytes);
            backing_capacity += bytes.capacity();
            bytes.into()
        } else {
            bytes::Bytes::new()
        };
        Ok(Some(LeasedFrame::new(
            header.header,
            header.id,
            body,
            envelope,
            backing_capacity,
        )))
    }
}

impl<S: Read> Frames<S> {
    /// Validate a skipped body's envelope without retaining the body. A
    /// physical short read takes precedence over the partial-index guard,
    /// which in turn takes precedence over any envelope error.
    pub(crate) fn validate_payload(
        &mut self,
        skip: Option<BodySkip<S>>,
        scratch: &mut [u8],
    ) -> Result<Result<()>> {
        let pending = self.take_pending()?;
        let body = BlobBody::new(&mut self.src, pending.data_size, skip, scratch);
        let envelope = match body.validate() {
            Ok(envelope) => envelope,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                let err = truncated(TruncatedPart::Payload, pending.data_size, self.pos);
                return Err(self.fail(pending.id, err));
            }
            Err(e) => return Err(self.fail(pending.id, e.into())),
        };
        self.finish(pending)?;
        Ok(envelope)
    }

    /// Pass over the pending payload without delivering it or looking
    /// inside it: by `skip` where the source has one (a seek, or a read and
    /// discard on a source that cannot seek), else by a bounded copy into a
    /// sink, for a source that can only be read. This code allocates nothing
    /// for the payload either way, and a payload the input ends inside is the
    /// truncation error located at this frame.
    pub(crate) fn pass_payload(&mut self, skip: Option<BodySkip<S>>) -> Result<()> {
        let pending = self.take_pending()?;
        let n = pending.data_size as u64;
        let passed = match skip {
            Some(skip) => skip(&mut self.src, n),
            None => std::io::copy(&mut (&mut self.src).take(n), &mut std::io::sink())
                .map(|copied| copied == n),
        };
        self.complete_skip(pending, passed)
    }
}

impl<S: FrameSkip> Frames<S> {
    /// Pass over the pending payload without delivering it: by the source's
    /// skip, which on a positional source is the check of the payload's
    /// declared extent against the input's size, and on a stream a seek or a
    /// read and discard.
    pub(crate) fn skip_payload(&mut self) -> Result<()> {
        let pending = self.take_pending()?;
        let passed = self.src.skip_bytes(pending.data_size as u64);
        self.complete_skip(pending, passed)
    }
}

impl<S: Read + std::io::Seek> Frames<S> {
    /// Seek the source to `pos` and reposition the walk there. A successful
    /// seek resumes a walk an earlier failure ended: the source now stands
    /// at a position the caller chose, so what failed before no longer
    /// governs what is read next. A failure is cleared here and in
    /// [`Frames::seek_positional`], the seek of a walk in `FileReader`'s
    /// positional mode, so every public seek of every reader clears it on
    /// success. (A sealed
    /// invocation is not resurrected: the public iteration methods take
    /// admission before every read, and a sealed one fails again there.)
    /// A failed seek leaves the position unknown, keeps any failure the
    /// walk carried, and is located at the target when the target is
    /// absolute.
    pub(crate) fn seek(&mut self, pos: std::io::SeekFrom) -> Result<u64> {
        match std::io::Seek::seek(&mut self.src, pos) {
            Ok(offset) => {
                self.reposition(Some(offset));
                self.failed = false;
                Ok(offset)
            }
            Err(e) => {
                self.reposition(None);
                let target = match pos {
                    std::io::SeekFrom::Start(offset) => Some(ByteOffset(offset)),
                    std::io::SeekFrom::End(_) | std::io::SeekFrom::Current(_) => None,
                };
                Err(Error::from(e).locate(Location::new(self.path.as_ref(), None, target)))
            }
        }
    }
}

impl Frames<FileReader> {
    /// The walk's position in the positional mode: the source's cursor,
    /// known whatever state the walk is in (after a failure too, where
    /// [`Self::position`] is `None`). `None` outside the mode.
    pub(crate) fn source_position(&self) -> Option<u64> {
        self.src.positional_position()
    }

    /// [`Self::seek`] for a walk in the positional mode, as one validated
    /// transition: `Start` is the target itself, `End` counts from the size
    /// captured when the mode was entered and `Current` from the source's
    /// cursor ([`Self::source_position`]). A target below zero or above
    /// `i64::MAX` is refused and changes nothing, not the failure, the
    /// pending frame nor the position. A valid one moves the source
    /// (`PositionalSource::reposition`: its end latch goes, its window of
    /// file bytes stays, its density samples go if the position changed),
    /// forgets the pending frame, clears the failure and restarts the
    /// ordinal count only at offset 0 of an input that starts there
    /// ([`Self::reposition`]). Every valid seek does that, one to the
    /// current position too: a walk latched at its end observes the end
    /// again. A target past the captured size is allowed, and reads as the
    /// end (`PositionalSource::fill`). With [`Self::seek`] these are the two
    /// places a failure is cleared.
    pub(crate) fn seek_positional(&mut self, pos: std::io::SeekFrom) -> Result<u64> {
        let Some(source) = self.src.positional_source() else {
            return Err(Error::internal(
                "positional seek on a reader outside the mode",
            ));
        };
        let (base, delta) = match pos {
            std::io::SeekFrom::Start(offset) => (offset, 0),
            std::io::SeekFrom::End(delta) => (source.captured_size(), delta),
            std::io::SeekFrom::Current(delta) => (source.position(), delta),
        };
        let target = base
            .checked_add_signed(delta)
            .filter(|&target| i64::try_from(target).is_ok());
        let Some(target) = target else {
            let at = match pos {
                std::io::SeekFrom::Start(offset) => Some(ByteOffset(offset)),
                std::io::SeekFrom::End(_) | std::io::SeekFrom::Current(_) => None,
            };
            return Err(Error::io_kind(
                std::io::ErrorKind::InvalidInput,
                format!("seek target {pos:?} is outside the range a file offset can take"),
            )
            .locate(Location::new(self.path.as_ref(), None, at)));
        };
        source.reposition(target);
        self.reposition(Some(target));
        self.failed = false;
        Ok(target)
    }
}

#[cold]
fn used_after_failure() -> Error {
    Error::internal("frame walk used after a failed frame")
}

/// Which part of a frame a truncation cut.
#[derive(Clone, Copy)]
enum TruncatedPart {
    Header,
    Payload,
}

/// The one truncation error: the frame's declared part of `len` bytes from
/// `start` runs past the end of the input. Worded from what was declared,
/// not from how the shortfall was noticed, so every source says the same
/// thing; the extent is omitted when the source has no position.
#[cold]
fn truncated(part: TruncatedPart, len: usize, start: Option<u64>) -> Error {
    let (what, by) = match part {
        TruncatedPart::Header => ("BlobHeader", "its length prefix"),
        TruncatedPart::Payload => ("Blob", "its BlobHeader"),
    };
    let extent = match start {
        Some(start) => format!(" at bytes [{start}, {})", start + len as u64),
        None => String::new(),
    };
    Error::io_kind(
        std::io::ErrorKind::UnexpectedEof,
        format!(
            "frame truncated: {by} declares a {len}-byte {what}{extent}, past the end of the input"
        ),
    )
}

/// Apply both length-prefix guards and return the validated header length.
///
/// * A zero-length `BlobHeader` consumes 4 bytes and declares nothing: no
///   type, no datasize. Accepting it turns a run of zero bytes into a
///   stream of legal empty frames that every consumer skips as "unknown blob
///   type", so infinite garbage reads as a clean success with empty output.
/// * A length at or above [`MAX_BLOB_HEADER_SIZE`] is beyond the format's cap,
///   and honouring it means allocating up to 4 GiB on the strength of four
///   unvalidated bytes.
#[allow(clippy::cast_possible_truncation)]
fn check_header_len(header_len: u32) -> Result<usize> {
    let len = u64::from(header_len);
    if len == 0 {
        return Err(new_blob_error(BlobError::InvalidHeaderSize));
    }
    if len >= MAX_BLOB_HEADER_SIZE {
        return Err(new_blob_error(BlobError::HeaderTooBig { size: len }));
    }
    Ok(header_len as usize)
}

/// OSMHeader is allowed only at the start of a PBF stream. Ignoring a later
/// header discards its feature requirements and metadata while interpreting
/// its data under the first header. libosmium likewise expects OSMData after
/// the leading OSMHeader (pbf_input_format.hpp). A frame of unknown type is
/// not judged here: each reader passes it over or yields it
/// (`BlobReader::set_skip_unknown`); low-level readers may still read data
/// alone.
/// For a seekable BlobReader, the stream starts at its construction position,
/// which can be nonzero for an embedded PBF; later seeks keep that origin.
fn check_header_position(blob_type: &BlobKind, at_start: bool) -> Result<()> {
    if matches!(blob_type, BlobKind::OsmHeader) && !at_start {
        return Err(crate::error::new_wire_error(
            "a second OSMHeader blob follows the first frame; OSMHeader is allowed only as the first blob",
        ));
    }
    Ok(())
}

/// What a blob header's indexdata field amounts to.
///
/// To a reader all but the last are the same: an index it cannot go by is an
/// index it must not act on. They are apart for `check --index`, whose entire
/// job is to notice that the file claims something it cannot back up, and to
/// say what.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexField {
    /// No field, or an empty one.
    Absent,
    /// Bytes that no record can be read from, or several fields.
    Unreadable,
    /// A record that no blob can be true to, which readers do not take for an
    /// index ([`BlobIndex::deserialize`]).
    Impossible(BlobIndex),
    /// An index.
    Readable(BlobIndex),
}

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
impl IndexField {
    /// The field of a header that was parsed with its indexdata: the carrier,
    /// and whether there was a field at all.
    fn of(carrier: Option<&[u8]>, present: bool) -> Self {
        match carrier.and_then(BlobIndex::parse) {
            Some(index) if index.is_possible() => Self::Readable(index),
            Some(record) => Self::Impossible(record),
            None if present => Self::Unreadable,
            None => Self::Absent,
        }
    }

    /// The index that readers go by.
    pub(crate) fn index(&self) -> Option<BlobIndex> {
        match self {
            Self::Readable(index) => Some(*index),
            _ => None,
        }
    }

    /// What the field claims, whether or not a blob can be true to it.
    pub(crate) fn record(&self) -> Option<BlobIndex> {
        match self {
            Self::Readable(record) | Self::Impossible(record) => Some(*record),
            Self::Absent | Self::Unreadable => None,
        }
    }

    /// Whether the header has a field that is not empty.
    pub(crate) fn is_present(&self) -> bool {
        !matches!(self, Self::Absent)
    }
}

/// A raw blob frame for passthrough or selective decode.
///
/// The Blob protobuf bytes are a suffix of `frame_bytes` starting at
/// `blob_offset`, eliminating a separate allocation per blob.
pub(crate) struct RawBlobFrame {
    /// Complete framed bytes: `[4-byte header_len][BlobHeader][Blob]`.
    pub(crate) frame_bytes: Vec<u8>,
    pub(crate) blob_type: BlobKind,
    /// Byte offset within `frame_bytes` where the Blob protobuf starts.
    pub(crate) blob_offset: usize,
    /// The BlobHeader's indexdata. Readers go by [`Self::index`].
    pub(crate) indexdata: IndexField,
    /// Per-blob tag key data from BlobHeader field 4, if present. Retained
    /// so `check --index` can compare the stored claim with decoded tags.
    pub(crate) tagdata: Option<Box<[u8]>>,
    /// Non-empty tagdata was present, including duplicate unreadable claims.
    pub(crate) tagdata_present: bool,
    /// Which frame this is: its start offset and ordinal. Failures of the
    /// work done with the frame are located through [`Frames::locate`].
    pub(crate) id: FrameId,
}

impl RawBlobFrame {
    /// The blob's index, where it has one that readers go by.
    pub(crate) fn index(&self) -> Option<BlobIndex> {
        self.indexdata.index()
    }

    /// The raw Blob protobuf message bytes (for selective decoding).
    pub(crate) fn blob_bytes(&self) -> &[u8] {
        &self.frame_bytes[self.blob_offset..]
    }

    /// The raw `BlobHeader` protobuf message bytes, sitting between the
    /// 4-byte big-endian length prefix and the Blob payload. Callers that
    /// reframe a passthrough blob use this to preserve every original header
    /// field verbatim rather than reconstructing fields from parsed values.
    pub(crate) fn header_bytes(&self) -> &[u8] {
        &self.frame_bytes[4..self.blob_offset]
    }
}

/// A frame whose Blob payload is shared bytes rather than part of an owned
/// frame buffer: what [`Frames::next_leased`] delivers. It carries the
/// header claims a [`RawBlobFrame`] carries and can retain the original
/// envelope for passthrough.
pub(crate) struct LeasedFrame {
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    pub(crate) envelope: bytes::Bytes,
    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    pub(crate) backing_capacity: usize,
    /// The raw Blob protobuf message bytes.
    pub(crate) body: bytes::Bytes,
    pub(crate) blob_type: BlobKind,
    /// As [`RawBlobFrame::indexdata`].
    pub(crate) indexdata: IndexField,
    /// As [`RawBlobFrame::tagdata`].
    pub(crate) tagdata: Option<Box<[u8]>>,
    /// As [`RawBlobFrame::tagdata_present`].
    pub(crate) tagdata_present: bool,
    pub(crate) id: FrameId,
}

impl LeasedFrame {
    /// As [`RawBlobFrame::index`].
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn index(&self) -> Option<BlobIndex> {
        self.indexdata.index()
    }

    #[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
    fn new(
        header: WireBlobHeader,
        id: FrameId,
        body: bytes::Bytes,
        envelope: bytes::Bytes,
        backing_capacity: usize,
    ) -> Self {
        let WireBlobHeader {
            blob_type,
            indexdata,
            indexdata_present,
            tagdata,
            tagdata_present,
            ..
        } = header;
        Self {
            envelope,
            backing_capacity,
            body,
            blob_type,
            indexdata: IndexField::of(indexdata.as_ref().map(|d| &d[..]), indexdata_present),
            tagdata,
            tagdata_present,
            id,
        }
    }

    /// Byte offset of this frame in its input (a walk from the input's
    /// start always knows it).
    pub(crate) fn file_offset(&self) -> u64 {
        self.id.start.unwrap_or(0)
    }
}

/// A raw frame's payload and claims, without a copy: the frame buffer
/// becomes the shared bytes and the body is its suffix. Lets a consumer of
/// payload and claims take frames from either walk.
impl From<RawBlobFrame> for LeasedFrame {
    fn from(frame: RawBlobFrame) -> Self {
        Self {
            envelope: bytes::Bytes::new(),
            backing_capacity: frame.frame_bytes.capacity(),
            body: bytes::Bytes::from(frame.frame_bytes).slice(frame.blob_offset..),
            blob_type: frame.blob_type,
            indexdata: frame.indexdata,
            tagdata: frame.tagdata,
            tagdata_present: frame.tagdata_present,
            id: frame.id,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{FrameId, Frames, HeaderFields, check_header_len};
    use crate::error::{BlobError, ErrorKind};

    fn frames(bytes: Vec<u8>) -> Frames<std::io::Cursor<Vec<u8>>> {
        Frames::new(std::io::Cursor::new(bytes), Some(0), HeaderFields::INDEXES)
    }

    #[test]
    fn only_leading_header_frames_are_accepted() {
        use crate::blob::BlobKind;

        super::check_header_position(&BlobKind::OsmHeader, true).unwrap();
        let err = super::check_header_position(&BlobKind::OsmHeader, false).unwrap_err();
        assert!(err.to_string().contains("a second OSMHeader blob"));
        for at_start in [false, true] {
            super::check_header_position(&BlobKind::OsmData, at_start).unwrap();
            super::check_header_position(&BlobKind::Unknown("extension".into()), at_start).unwrap();
        }
    }

    /// The two prefix guards at their exact boundaries. The cap is strict
    /// (`>=`) so the largest accepted prefix is one below it.
    #[test]
    fn header_len_guards_bound_the_prefix() {
        assert!(matches!(
            check_header_len(0).unwrap_err().kind(),
            ErrorKind::Blob(BlobError::InvalidHeaderSize)
        ));
        assert_eq!(check_header_len(1).unwrap(), 1);

        #[allow(clippy::cast_possible_truncation)]
        let cap = crate::blob::MAX_BLOB_HEADER_SIZE as u32;
        assert_eq!(check_header_len(cap - 1).unwrap(), cap as usize - 1);
        match check_header_len(cap).unwrap_err().kind() {
            ErrorKind::Blob(BlobError::HeaderTooBig { size }) => {
                assert_eq!(*size, u64::from(cap));
            }
            other => panic!("expected HeaderTooBig, got {other:?}"),
        }
        // The worst case the guard exists for: four 0xFF bytes ask for a 4 GiB
        // allocation. It must be refused by the size guard, not by the
        // allocator.
        match check_header_len(u32::MAX).unwrap_err().kind() {
            ErrorKind::Blob(BlobError::HeaderTooBig { size }) => {
                assert_eq!(*size, u64::from(u32::MAX));
            }
            other => panic!("expected HeaderTooBig, got {other:?}"),
        }
    }

    /// 0-3 trailing bytes at a frame boundary are clean EOF; a complete
    /// prefix is a committed frame. Every source shares this through
    /// `Frames`; the conformance table runs it through each of them.
    #[test]
    fn a_short_tail_is_clean_eof_and_a_complete_prefix_is_not() {
        for tail in 0..4usize {
            assert!(
                frames(vec![0xFFu8; tail]).next_header().unwrap().is_none(),
                "a {tail}-byte tail must read as clean EOF"
            );
        }
        // A 4-byte input declaring 0xFFFFFFFF is the unbounded-allocation
        // case and must fail rather than be excused as EOF.
        crate::test_support::assert_err_kind!(
            frames(vec![0xFFu8; 4]).next_header(),
            crate::ErrorKind::Blob(crate::BlobError::HeaderTooBig { .. })
        );

        // The tail a stream delivered is consumed, and the position keeps up
        // with it, so a stream that delivers more later is not read as
        // starting back at the boundary.
        let mut walk = frames(vec![0xAA; 2]);
        assert!(walk.next_header().unwrap().is_none());
        assert_eq!(walk.position(), Some(2));
    }

    /// A prefix promising header bytes the input does not have is a
    /// committed read: a hard error located at the frame, never EOF.
    #[test]
    fn truncated_header_bytes_are_an_error_not_eof() {
        // Declares 16 header bytes, supplies 3.
        let mut input = vec![0u8, 0, 0, 16];
        input.extend_from_slice(&[0x0A, 0x07, b'O']);
        let err = frames(input).next_header().err().unwrap();
        assert!(
            matches!(err.kind(), ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
            "{err:?}"
        );
        assert_eq!(err.byte_offset(), Some(crate::ByteOffset(0)));
        assert_eq!(err.blob_index(), Some(0));
        assert!(
            err.to_string()
                .contains("declares a 16-byte BlobHeader at bytes [4, 20)"),
            "{err}"
        );
    }

    /// One `OSMData` frame with a `len`-byte raw payload.
    fn data_frame(len: u8) -> Vec<u8> {
        let header = [0x0A, 7, b'O', b'S', b'M', b'D', b'a', b't', b'a', 0x18, len];
        let mut out = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(&header);
        out.extend(std::iter::repeat_n(0u8, usize::from(len)));
        out
    }

    /// The walk protocol: a header, then its payload, then the next header;
    /// asking out of turn is an error, and a failure ends the walk until it
    /// is repositioned and resumed.
    #[test]
    fn the_walk_enforces_header_then_payload_and_stops_after_a_failure() {
        let mut bytes = data_frame(3);
        bytes.extend_from_slice(&data_frame(5));
        let mut walk = frames(bytes.clone());

        crate::test_support::assert_err_kind!(
            walk.read_payload(&mut Vec::new()),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("no frame header read"),
            "no header yet",
        );
        let mut walk = frames(bytes.clone());
        let first = walk.next_header().unwrap().unwrap();
        assert_eq!(
            first.id,
            FrameId {
                start: Some(0),
                ordinal: Some(0)
            }
        );
        crate::test_support::assert_err_kind!(
            walk.next_header(),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("before the last frame's payload"),
            "payload still pending",
        );
        assert!(walk.failed(), "a misuse ends the walk like any failure");
        crate::test_support::assert_err_kind!(
            walk.skip_payload(),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("after a failed frame"),
        );

        let mut walk = frames(bytes.clone());
        walk.next_header().unwrap().unwrap();
        walk.skip_payload().unwrap();
        let second = walk.next_header().unwrap().unwrap();
        assert_eq!(
            second.id,
            FrameId {
                start: Some(18),
                ordinal: Some(1)
            }
        );
        let mut payload = Vec::new();
        walk.read_payload(&mut payload).unwrap();
        assert_eq!(payload.len(), 5);
        assert!(walk.next_header().unwrap().is_none());

        // A payload cut short fails at its frame and poisons the walk.
        let cut = bytes[..bytes.len() - 1].to_vec();
        let mut walk = frames(cut);
        walk.next_header().unwrap().unwrap();
        walk.read_payload(&mut Vec::new()).unwrap();
        walk.next_header().unwrap().unwrap();
        let err = walk.read_payload(&mut Vec::new()).unwrap_err();
        assert_eq!(err.byte_offset(), Some(crate::ByteOffset(18)));
        assert_eq!(err.blob_index(), Some(1));
        assert!(walk.failed());
        crate::test_support::assert_err_kind!(
            walk.next_header(),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("after a failed frame"),
            "a failed walk stays failed",
        );
        walk.seek(std::io::SeekFrom::Start(0)).unwrap();
        assert!(!walk.failed(), "a successful seek resumes the walk");
        assert_eq!(walk.next_header().unwrap().unwrap().id.ordinal, Some(0));
    }

    /// What a fixture data blob's header carries.
    #[derive(Clone, Copy)]
    enum Index {
        /// Indexdata scanned from the payload.
        Readable,
        /// No indexdata.
        Absent,
        /// Indexdata present on the wire but unreadable (an inverted range).
        Unreadable,
    }

    /// A header, then one single-node data blob per entry.
    fn pbf(blobs: &[Index]) -> Vec<u8> {
        let mut writer =
            crate::writer::PbfWriter::new(Vec::new(), crate::writer::Compression::None);
        writer
            .write_header(&crate::write::HeaderBuilder::new().build().unwrap())
            .unwrap();
        let mut block = crate::block_builder::BlockBuilder::new();
        for (id, index) in (1_i64..).zip(blobs) {
            block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            let bytes = block.take().unwrap().unwrap();
            match index {
                Index::Readable => writer.write_primitive_block(bytes).unwrap(),
                Index::Absent => writer.write_primitive_block_no_indexdata(bytes).unwrap(),
                Index::Unreadable => writer
                    .write_primitive_block_owned(crate::block_builder::OwnedBlock {
                        bytes: bytes.to_vec(),
                        index: crate::blob_meta::BlobIndex {
                            kind: crate::ElementKind::Node,
                            min_id: id + 1,
                            max_id: id,
                            count: 1,
                            bbox: None,
                        },
                        tagdata: None,
                        way_members: None,
                    })
                    .unwrap(),
            }
        }
        writer.into_inner().unwrap()
    }

    /// Walk every frame, reading or skipping each payload; the frames
    /// completed, or the error.
    fn walk_all(walk: &mut Frames<std::io::Cursor<Vec<u8>>>, read: bool) -> crate::Result<usize> {
        let mut n = 0;
        while walk.next_header()?.is_some() {
            if read {
                walk.read_payload(&mut Vec::new())?;
            } else {
                walk.skip_payload()?;
            }
            n += 1;
        }
        Ok(n)
    }

    fn refusing(bytes: Vec<u8>) -> Frames<std::io::Cursor<Vec<u8>>> {
        let mut walk = frames(bytes);
        walk.refuse_partial_index();
        walk
    }

    /// A refusing walk stops a mixture at its first data blob without
    /// readable indexdata, in either order, reading or skipping payloads;
    /// indexdata present but unreadable counts as absent; a uniform file
    /// passes; an accepting walk never refuses.
    #[test]
    fn a_refusing_walk_refuses_a_mixture_at_the_first_unreadable_index() {
        use Index::{Absent as A, Readable as R, Unreadable as U};
        // (pattern, ordinal of the first data blob without readable
        // indexdata; the header is 0).
        for (pattern, first) in [
            (&[R, R, A, R][..], 3_u64),
            (&[A, R][..], 1),
            (&[A, A, R][..], 1),
            (&[R, U][..], 2),
            (&[U, R][..], 1),
        ] {
            for read in [false, true] {
                let err = walk_all(&mut refusing(pbf(pattern)), read)
                    .expect_err("a partially indexed walk ran");
                assert!(
                    matches!(
                        err.kind(),
                        ErrorKind::MissingIndexdata { partial: true, .. }
                    ),
                    "{err:?}"
                );
                assert_eq!(err.blob_index(), Some(first));
                let mut accepting = refusing(pbf(pattern));
                accepting.accept_partial_index();
                assert_eq!(walk_all(&mut accepting, read).unwrap(), pattern.len() + 1);
            }
        }
        for pattern in [&[R, R][..], &[A, A][..], &[U, A][..], &[][..]] {
            assert_eq!(
                walk_all(&mut refusing(pbf(pattern)), false).unwrap(),
                pattern.len() + 1
            );
        }
    }

    /// The frame that shows the mixture is judged only once complete: a
    /// payload cut short there is the truncation error, not the refusal.
    #[test]
    fn a_truncated_detecting_frame_is_the_truncation() {
        let bytes = pbf(&[Index::Readable, Index::Absent]);
        let cut = bytes[..bytes.len() - 1].to_vec();
        let err = walk_all(&mut refusing(cut), true).unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof),
            "{err:?}"
        );
    }

    /// An armed walk parses indexdata to observe it, but a caller that did
    /// not ask to keep it still gets none.
    #[test]
    fn an_armed_walk_keeps_only_the_fields_asked_for() {
        let mut walk = Frames::new(
            std::io::Cursor::new(pbf(&[Index::Readable])),
            Some(0),
            HeaderFields {
                tagdata: false,
                indexdata: false,
                waymembers: false,
            },
        );
        walk.refuse_partial_index();
        walk.next_header().unwrap().unwrap();
        walk.skip_payload().unwrap();
        let data = walk.next_header().unwrap().unwrap();
        assert!(data.header.indexdata.is_none());
        assert!(!data.header.indexdata_present);
    }

    /// A move forgets what the guard saw before it, and the walk stays
    /// refusing: an indexed blob seen before a seek and an unindexed one
    /// after are not judged together, while the same file walked through is
    /// refused.
    #[test]
    fn a_reposition_resets_what_the_guard_saw() {
        let bytes = pbf(&[Index::Readable, Index::Absent, Index::Readable]);
        let mut walk = refusing(bytes.clone());
        for _ in 0..2 {
            walk.next_header().unwrap().unwrap();
            walk.skip_payload().unwrap();
        }
        let second = walk.next_header().unwrap().unwrap().id.start.unwrap();
        walk.seek(std::io::SeekFrom::Start(second)).unwrap();
        walk.next_header().unwrap().unwrap();
        walk.skip_payload().unwrap();
        let err = walk
            .next_header()
            .and_then(|_| walk.skip_payload())
            .unwrap_err();
        assert!(
            matches!(
                err.kind(),
                ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "still refusing after the move: {err:?}"
        );
        crate::test_support::assert_err_kind!(
            walk_all(&mut refusing(bytes), false),
            crate::ErrorKind::MissingIndexdata { partial: true, .. }
        );
    }

    /// A bounded walk reads its input as it was opened: what is appended later
    /// is left out, and a file that lost its end, or grew over a frame it ended
    /// inside, is refused.
    #[test]
    fn a_bounded_walk_ends_where_its_input_did() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("input.osm.pbf");
        let inside_last = crate::test_support::multi_blob_pbf(&path) as u64;
        let bytes = std::fs::read(&path).unwrap();
        let size = bytes.len() as u64;
        let owner = crate::host::Host::for_tests();
        let host = &owner.entered();
        let walk = |size: u64| -> crate::error::Result<Vec<u64>> {
            let reader =
                crate::file_reader::FileReader::open_in(path.as_path(), false, &host.invocation)?;
            let mut frames = Frames::of_file_input(reader, &path, host);
            frames.end_at(size);
            let mut ends = Vec::new();
            while frames.next_raw()?.is_some() {
                ends.push(frames.position().unwrap());
            }
            Ok(ends)
        };
        let refused = |size: u64, why: &str| {
            let err = walk(size).unwrap_err();
            assert!(err.to_string().contains(why), "{err}");
        };
        let lost = "ends before the size it had";

        let ends = walk(size).unwrap();
        assert_eq!(ends.last(), Some(&size));
        let last_frame = usize::try_from(ends[ends.len() - 2]).unwrap();
        refused(inside_last, "frame truncated");

        let grown = [&bytes[..], &bytes[last_frame..]].concat();
        std::fs::write(&path, grown).unwrap();
        assert_eq!(walk(size).unwrap(), ends);
        // It ended in two stray bytes, which have since become a frame.
        assert_eq!(walk(size + 2).unwrap(), ends);

        std::fs::write(&path, &bytes[..last_frame]).unwrap();
        refused(size, lost);
        // Only the stray bytes it ended in are gone.
        std::fs::write(&path, &bytes).unwrap();
        refused(size + 2, lost);
    }
}
