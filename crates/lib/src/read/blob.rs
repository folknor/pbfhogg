//! Read and decode blobs

use super::blob_wire::BodySkip;
use super::block::{HeaderBlock, PrimitiveBlock};
use super::file_reader::FileReader;
use super::frame::{FrameHeader, FrameId, FrameSkip, Frames, HeaderFields};
use crate::error::{Error, Location, Result};
use bytes::Bytes;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

// Decompression infrastructure (pool, zlib helper, decompress_blob_*) lives
// in the sibling `decompress` module. Re-exported here so existing paths like
// `crate::blob::DecompressPool` keep resolving.
use super::decompress::decompress_parsed_blob_into;
#[cfg(feature = "commands")]
pub(crate) use super::decompress::{BlobDecodeKey, raw_blob_payload};
pub(crate) use super::decompress::{
    DecompressPool, decompress_blob, decompress_blob_raw, decompress_blob_raw_into,
    decompress_wire_blob_into, pool_get, pool_wrap, release_decode_outlier,
};

// Blob-level wire-format parsers live in the sibling `blob_wire` module.
// Re-exported at pub(crate) so existing paths like `crate::blob::WireBlob`
// keep resolving.
pub(crate) use super::blob_wire::{
    BlobKind, BlobSite, WireBlob, WireBlobHeader, warn_unrecognised_indexdata,
};
pub use super::blob_wire::{MAX_BLOB_DATASIZE, MAX_BLOB_HEADER_SIZE, MAX_BLOB_MESSAGE_SIZE};

/// The content type of a blob.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BlobType<'a> {
    /// Blob contains a [`HeaderBlock`].
    OsmHeader,
    /// Blob contains a [`PrimitiveBlock`].
    OsmData,
    /// An unknown blob type with the given string identifier.
    /// Parsers should ignore unknown blobs they do not expect.
    Unknown(&'a str),
}

impl<'a> BlobType<'a> {
    #[inline]
    pub const fn as_str(&self) -> &'a str {
        match self {
            Self::OsmHeader => "OSMHeader",
            Self::OsmData => "OSMData",
            Self::Unknown(x) => x,
        }
    }
}

/// The decoded content of a blob (analogous to [`BlobType`]).
///
/// Does not implement `Clone` because `OsmData` contains a `PrimitiveBlock`, which is
/// intentionally not `Clone` (see `PrimitiveBlock` docs for rationale).
#[derive(Debug)]
#[non_exhaustive]
pub enum BlobDecode<'a> {
    /// Blob contains a [`HeaderBlock`].
    OsmHeader(Box<HeaderBlock>),
    /// Blob contains a [`PrimitiveBlock`].
    OsmData(PrimitiveBlock),
    /// An unknown blob type with the given string identifier.
    /// Parsers should ignore unknown blobs they do not expect.
    Unknown(&'a str),
}

/// The offset of a blob in bytes from stream start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ByteOffset(pub u64);

/// A blob.
///
/// A PBF file consists of a sequence of blobs. This type supports decoding the content of a blob
/// to different types of blocks that are usually more interesting to the user.
#[derive(Clone, Debug)]
pub struct Blob {
    header: WireBlobHeader,
    blob: WireBlob,
    offset: Option<ByteOffset>,
    /// 0-based index of this blob in the stream it was read from, when the
    /// reader could count (sequential from the stream start). Provenance for
    /// workers that decode the blob away from its reader.
    blob_index: Option<u64>,
    /// Bytes the whole frame occupied in its stream: length prefix,
    /// `BlobHeader` and body. 0 for a blob not read from a frame.
    frame_len: usize,
}

impl Blob {
    fn new(header: WireBlobHeader, blob: WireBlob, offset: Option<ByteOffset>) -> Blob {
        Blob {
            header,
            blob,
            offset,
            blob_index: None,
            frame_len: 0,
        }
    }

    fn with_blob_index(mut self, blob_index: Option<u64>) -> Blob {
        self.blob_index = blob_index;
        self
    }

    fn with_frame_len(mut self, frame_len: usize) -> Blob {
        self.frame_len = frame_len;
        self
    }

    /// Bytes the blob's frame occupied in its stream (length prefix,
    /// `BlobHeader` and body), for reports that size frames.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn frame_len(&self) -> usize {
        self.frame_len
    }

    /// Length of the body (the `Blob` message) in bytes.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn body_len(&self) -> usize {
        self.header.datasize.len()
    }

    /// Attach this blob's true provenance - its index and byte offset, as
    /// far as the reader knew them - to an error raised while decoding it.
    /// `source` names the input the blob came from; when given, it must be
    /// the file whose byte offsets [`Blob::offset`] counts, or the location
    /// pairs a true offset with the wrong file. Applied only when the error
    /// has no location yet.
    ///
    /// [`Blob::decode`] does not stamp its own errors: a blob decoded away
    /// from its reader does not know which input it belongs to, so the caller
    /// that does applies this on the error path.
    #[cold]
    pub fn locate_error(&self, source: Option<&Arc<Path>>, err: Error) -> Error {
        err.locate(Location::new(source, self.blob_index, self.offset))
    }

    /// Decodes the Blob and tries to obtain the inner content (usually a [`HeaderBlock`] or a
    /// [`PrimitiveBlock`]). This operation might involve an expensive decompression step.
    pub fn decode(&self) -> Result<BlobDecode<'_>> {
        match self.get_type() {
            BlobType::OsmHeader => {
                let block = Box::new(self.to_headerblock()?);
                Ok(BlobDecode::OsmHeader(block))
            }
            BlobType::OsmData => {
                let block = self.to_primitiveblock()?;
                Ok(BlobDecode::OsmData(block))
            }
            BlobType::Unknown(x) => Ok(BlobDecode::Unknown(x)),
        }
    }

    /// Returns the type of a blob without decoding its content.
    // wontfix(name-no-get-prefix): inherited from osmpbf public API
    #[inline]
    pub fn get_type(&self) -> BlobType<'_> {
        match &self.header.blob_type {
            BlobKind::OsmHeader => BlobType::OsmHeader,
            BlobKind::OsmData => BlobType::OsmData,
            BlobKind::Unknown(s) => BlobType::Unknown(s),
        }
    }

    /// Returns the byte offset of the blob from the start of its source stream.
    /// This might be [`None`] if the source stream does not implement [`Seek`].
    #[inline]
    pub fn offset(&self) -> Option<ByteOffset> {
        self.offset
    }

    /// The blob's 0-based index in its stream, when the reader could count;
    /// the ordinal [`Blob::locate_error`] stamps.
    #[inline]
    pub(crate) fn blob_index(&self) -> Option<u64> {
        self.blob_index
    }

    /// Raw way-member bitmap from BlobHeader field 5 (`pbfhogg.WayMembers-v1`).
    /// The version byte and encoded way count are validated and stripped.
    /// Returns `None` when absent, parsing was disabled, or the payload is malformed.
    pub fn way_members(&self) -> Option<&[u8]> {
        let (_, bitmap) = self.way_members_parts()?;
        Some(bitmap)
    }

    /// Encoded field-5 way count for cross-checking against decoded ways.
    /// Returns `None` under the same conditions as [`Self::way_members`].
    pub fn way_member_count(&self) -> Option<u32> {
        self.way_members_parts().map(|(count, _)| count)
    }

    fn way_members_parts(&self) -> Option<(u32, &[u8])> {
        // The lossy accessors answer "no usable bitmap" for a malformed
        // payload; `way_members_checked` tells the two apart.
        self.way_members_checked().ok().flatten() // ok-deliberate: malformed is no bitmap here
    }

    /// The field-5 payload as (encoded way count, bitmap), `Ok(None)` when
    /// the blob carries none (or field-5 parsing was off), and `Err` when it
    /// carries one that is malformed: a version other than 1, a count varint
    /// that is unterminated or does not fit a `u32`, or a bitmap whose length
    /// is not `ceil(count / 8)`.
    pub(crate) fn way_members_checked(&self) -> Result<Option<(u32, &[u8])>> {
        let Some(data) = self.header.waymembers.as_deref() else {
            return Ok(None);
        };
        let malformed = |why: &str| {
            Err(Error::invalid_data(format!(
                "malformed pbfhogg.WayMembers-v1 payload in BlobHeader field 5: {why}"
            )))
        };
        match data.first() {
            Some(1) => {}
            Some(v) => return malformed(&format!("version {v}, not 1")),
            None => return malformed("empty"),
        }
        // A u32 varint is at most five bytes, and its fifth carries only the
        // top four bits: anything more is a count that does not fit.
        let mut value = 0u64;
        let mut end = None;
        for (i, byte) in data[1..].iter().copied().take(5).enumerate() {
            value |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                end = Some(i + 2);
                break;
            }
        }
        let Some(end) = end else {
            return malformed("unterminated way count");
        };
        let Ok(count) = u32::try_from(value) else {
            return malformed("way count does not fit 32 bits");
        };
        let bitmap = &data[end..];
        if usize::try_from(u64::from(count).div_ceil(8)) != Ok(bitmap.len()) {
            return malformed(&format!(
                "{} bitmap byte(s) for {count} way(s)",
                bitmap.len()
            ));
        }
        Ok(Some((count, bitmap)))
    }

    /// Tries to decode the blob to a [`HeaderBlock`]. This operation might involve an expensive
    /// decompression step.
    pub fn to_headerblock(&self) -> Result<HeaderBlock> {
        decode_headerblock(&self.blob, None).map(HeaderBlock::new)
    }

    /// Tries to decode the blob to a [`PrimitiveBlock`]. This operation might involve an expensive
    /// decompression step.
    pub fn to_primitiveblock(&self) -> Result<PrimitiveBlock> {
        // Decompress straight into an owned Vec and parse it in place with
        // `from_vec`. The prior `decompress_blob(...).and_then(new)` route
        // decompressed into one buffer and then `PrimitiveBlock::new` copied the
        // whole thing again via `to_vec()`; going through `decompress_into` pays
        // a single decompress and no second whole-buffer copy. Raw/Zlib/Zstd
        // boundary semantics are identical (`decompress_wire_blob_into` keeps
        // the same `> MAX_BLOB_MESSAGE_SIZE` Raw check as `decompress_blob`).
        let mut buf = Vec::new();
        self.decompress_into(&mut buf)?;
        PrimitiveBlock::from_vec(buf)
    }

    /// [`to_primitiveblock`](Self::to_primitiveblock) with `projection`
    /// called on each way as block construction validates it, through
    /// [`PrimitiveBlock::from_vec_projecting`]: one walk of the block's ways
    /// serves both validation and the projection. The projection comes back
    /// only with an accepted block; see
    /// [`WayProjection`](crate::block::WayProjection) for its provisional
    /// contract.
    pub fn to_primitiveblock_projecting<P: crate::block::WayProjection>(
        &self,
        projection: P,
    ) -> Result<(P, PrimitiveBlock)> {
        let mut buf = Vec::new();
        self.decompress_into(&mut buf)?;
        PrimitiveBlock::from_vec_projecting(buf, projection)
    }

    /// Decompress into a caller-owned buffer, avoiding the Bytes→Vec copy.
    ///
    /// The buffer is cleared and refilled. Callers typically pass ownership
    /// to `ParseScratch::block(std::mem::take(&mut buf), ..)`
    /// which leaves `buf` empty - the next call will re-allocate. This trades
    /// per-blob allocation (~220 KB) for eliminating the 1.5 MB Bytes→Vec copy
    /// that the old `decompress_pooled()` + `new_with_scratch()` path incurred.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn decompress_into(&self, buf: &mut Vec<u8>) -> Result<()> {
        decompress_wire_blob_into(&self.blob, buf)
    }

    /// Borrow the uncompressed payload after the same size checks as a
    /// decode into owned storage. The bytes live in this blob's read buffer.
    /// Extended inspect can finish its projection within that lifetime.
    /// See the uncompressed inspect results in `reference/performance/read-pipeline.md`.
    pub(super) fn checked_raw_payload(&self) -> Result<Option<&[u8]>> {
        let Some(super::blob_wire::BlobData::Raw(bytes)) = &self.blob.data else {
            return Ok(None);
        };
        super::decompress::check_raw_payload_limit(bytes.len())?;
        super::blob_wire::check_raw_size(self.blob.raw_size, bytes.len())?;
        Ok(Some(bytes))
    }

    /// Returns the blob-level index from the header's `indexdata` field, if present.
    ///
    /// PBFs written by pbfhogg embed indexdata automatically. Third-party PBFs
    /// (Geofabrik, osmium) typically do not - this returns `None` for those.
    pub(crate) fn index(&self) -> Option<crate::blob_meta::BlobIndex> {
        self.header.index()
    }

    /// Total bytes retained by this blob's payload allocation.
    ///
    /// The payload is only the selected compression field, but that `Bytes`
    /// slice shares the single parent
    /// buffer holding the entire Blob message body (`BlobReader::next` fills a
    /// `datasize`-byte `Vec` and every `BlobData` variant is a zero-copy slice
    /// into it). Slicing never shrinks that buffer, so the whole
    /// `datasize`-byte allocation stays resident as long as any slice lives -
    /// even a one-byte data field beside a large unknown field pins the full
    /// body. Byte-budget accounting must charge this, not the field length,
    /// or pathological blobs accumulate file-sized memory under the cap.
    pub(crate) fn retained_len(&self) -> u64 {
        // datasize is the Blob message size = the parent buffer length that the
        // payload slices keep alive; positive by construction.
        u64::from(self.header.datasize.get())
    }

    /// Upper bound on the payload length of a successful decode. An absent
    /// raw_size is legal on compressed blobs. A lying raw_size cannot put a
    /// larger block in the read-ahead queue: the codec checks it before the
    /// block is built. Inflation itself always obeys the PBF size limit.
    pub(super) fn decoded_len_bound(&self) -> u64 {
        use super::blob_wire::BlobData;

        match &self.blob.data {
            Some(BlobData::Raw(bytes)) => bytes.len() as u64,
            Some(BlobData::Zlib(_) | BlobData::Zstd(_)) => {
                self.blob.raw_size.map_or(MAX_BLOB_MESSAGE_SIZE, |len| {
                    u64::from(len.max(0).cast_unsigned()).min(MAX_BLOB_MESSAGE_SIZE)
                })
            }
            None => 0,
        }
    }

    /// Decompress and construct PrimitiveBlock with inline string table entries,
    /// parsed through the worker's reusable scratch (held to the retention
    /// rule), so a decode task allocates no per-blob `Vec<(u32, u32)>`.
    pub(crate) fn to_primitiveblock_inline_with_scratch(
        &self,
        pool: &Arc<DecompressPool>,
        parse: &mut super::parse_scratch::ParseScratch,
    ) -> Result<PrimitiveBlock> {
        let buf = self.decompress_pooled(pool)?;
        parse.block(buf, Some(pool), None)
    }

    /// Decompress into a buffer from `pool`, which the caller hands back
    /// (through `pool_wrap`) when done with it.
    ///
    /// Measured: every pipelined block decode decompresses here, and nothing
    /// below it carries a measure point, so without this one a `--hotpath`
    /// profile folds decompression into `run_pipeline`. The span covers the
    /// pool checkout and size checks as well as the codec.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn decompress_pooled(&self, pool: &Arc<DecompressPool>) -> Result<Vec<u8>> {
        let mut buf = pool_get(Some(pool), self.blob.estimated_capacity());
        decompress_parsed_blob_into(&self.blob, &mut buf)?;
        Ok(buf)
    }
}

/// A blob header.
///
/// Just contains information about the size and type of the following [`Blob`].
#[derive(Clone, Debug)]
pub struct BlobHeader {
    header: WireBlobHeader,
}

impl BlobHeader {
    fn new(header: WireBlobHeader) -> Self {
        BlobHeader { header }
    }

    /// Returns the type of the following blob.
    #[inline]
    pub fn blob_type(&self) -> BlobType<'_> {
        match &self.header.blob_type {
            BlobKind::OsmHeader => BlobType::OsmHeader,
            BlobKind::OsmData => BlobType::OsmData,
            BlobKind::Unknown(s) => BlobType::Unknown(s),
        }
    }

    /// Returns the size of the following blob in bytes.
    // wontfix(name-no-get-prefix): inherited from osmpbf public API
    /// Always positive and below the 32 MiB declared-size cap: a header
    /// whose datasize is absent, zero, negative or over the cap is refused.
    #[inline]
    #[allow(clippy::cast_possible_wrap, reason = "the size is below 32 MiB")]
    pub fn get_blob_size(&self) -> i32 {
        self.header.datasize.get() as i32
    }
}

/// Underlying source for [`BlobReader`] that supports seeking.
///
/// Provides a fast path for relative skips that preserves any internal buffer
/// (e.g. `BufReader`'s read-ahead). The default `skip_relative` falls through to
/// `Seek::seek(SeekFrom::Current(_))`, which is correct but discards any buffer
/// on `BufReader` - the cause of the ~10× header-walk read amplification this
/// trait exists to eliminate. Override for buffered readers to keep the buffer
/// when the target lies within the buffered window.
///
/// Implemented for `BufReader<R: Read + Seek>` (uses `BufReader::seek_relative`),
/// `File` (default), and `Cursor<T: AsRef<[u8]>>` (default - seeks on `Cursor`
/// are pure cursor-position bumps, no fd cost). Library users who pass a
/// different reader type to [`BlobReader::new_seekable`] can opt in by writing
/// `impl BlobReaderSource for MyReader {}` - the default impl is correct but
/// pays the `Seek::seek` discard cost on every header walk.
pub trait BlobReaderSource: Read + Seek {
    /// Skip relative to the current position. Default impl falls through to
    /// `Seek::seek(SeekFrom::Current(offset))`. Override for buffered sources
    /// to avoid discarding the buffer when the target is in-range.
    fn skip_relative(&mut self, offset: i64) -> std::io::Result<()> {
        self.seek(SeekFrom::Current(offset)).map(|_| ())
    }
}

impl<R: Read + Seek> BlobReaderSource for BufReader<R> {
    fn skip_relative(&mut self, offset: i64) -> std::io::Result<()> {
        // Preserves the BufReader's internal buffer when the target lies inside
        // the buffered window; falls back to discard+lseek otherwise. With a
        // buffer of a few hundred KB, this collapses ~10× file-size
        // amplification on header-walk paths to roughly the file size.
        BufReader::seek_relative(self, offset)
    }
}

impl BlobReaderSource for File {}
impl<T: AsRef<[u8]>> BlobReaderSource for Cursor<T> {}

/// A reader for PBF files that allows iterating over [`Blob`]s.
// wontfix(type-generic-bounds): bounds on struct match osmpbf API and document intent
#[derive(Clone, Debug)]
pub struct BlobReader<R: Read + Send> {
    /// The frame walk: the source, its position and blob ordinal, the input
    /// path, diagnostics, cancellation, which header fields are kept, and
    /// whether a failure has ended iteration. Every error the framing layer
    /// raises is located there, at the frame, with the path when this reader
    /// was opened from one (`BlobReader::new` takes an arbitrary `Read` and
    /// has none, and leaves it `None` rather than guessing). The ordinal is
    /// `None` after a seek away from the stream start: a stale index is a
    /// precise-looking attribution pointing at the wrong blob, which is worse
    /// than none. By default indexdata is kept, so standalone readers expose
    /// `Blob::index()`, and tagdata and way members are skipped.
    frames: Frames<R>,
    /// How this source passes over a payload it does not deliver, where it
    /// has a way of its own (a seekable source's seek, a file reader's skip);
    /// `None` for a source that can only be read, which is drained.
    body_skip: Option<BodySkip<R>>,
    /// Borrowed-reader callback for fadvise(DONTNEED) after each blob read. When set,
    /// the reader evicts page cache pages behind the read head, preventing
    /// sequential reads from accumulating the entire file in the page cache.
    /// Only set for buffered FileReader - O_DIRECT has no pages to evict - and
    /// only when the caller opted in (`evict_page_cache(true)` or a host with
    /// `PageCachePolicy::Evict`).
    #[cfg(target_os = "linux")]
    evict_prefix: Option<EvictPrefix<R>>,
    /// The end of the last frame passed over unread: where the run of frames
    /// read whole began, which is what the positional mode evicts
    /// (`FileReader::evict_consumed_prefix`).
    #[cfg(target_os = "linux")]
    read_run: u64,
    /// Count of `posix_fadvise(DONTNEED)` calls this reader has issued.
    ///
    /// Exists so a test can tell "never evicted anything" apart from "evicted,
    /// then had eviction switched off" - a distinction the `evict_prefix` field
    /// alone cannot express, because a reader that already advised the header
    /// blob away looks identical to one that never advised at all once eviction
    /// is disabled. One increment inside a branch that is already making a
    /// syscall.
    #[cfg(target_os = "linux")]
    evict_calls: u64,
    /// What iteration does with a frame of unknown type
    /// ([`Self::set_unknown_frames`]).
    unknown: UnknownFrames,
    /// Puts this reader's file in the positional mode
    /// (`read::positional_source`), and what a positional walk needs from
    /// it. Set only by the file constructors; the generic `Read`
    /// constructors leave it unset and keep the stream.
    file_ops: Option<FileOps<R>>,
}

/// What a reader does with a frame of unknown type (neither `OSMHeader` nor
/// `OSMData`), decided by its header after the leading one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnknownFrames {
    /// Read it and yield it as a blob of unknown type: the public
    /// `BlobReader` iterator, whose caller decides.
    Yield,
    /// Pass it over by its framing and declared extent, its body never
    /// delivered or parsed: every reader that wants only OSM data.
    Pass,
    /// Refuse it at its header, its body never demanded: a read whose answer
    /// must be a function of element content (`digest`).
    Refuse,
}

/// `FileReader::evict_consumed_prefix`: the start of the current run of frames
/// read whole, then the read head.
#[cfg(target_os = "linux")]
type EvictPrefix<R> = fn(&R, u64, u64, &crate::host::Invocation) -> bool;

/// What a file reader does that a generic reader cannot: enter the positional
/// mode, hand its helpers a seed and pass over a rejected payload by its
/// extent alone.
pub(crate) struct FileOps<R: Read + Send> {
    enter: fn(BlobReader<R>) -> BlobReader<R>,
    seed: fn(&R) -> Option<super::positional::Seed>,
    /// `None` when the reader is not in the mode.
    skip_extent: fn(&mut Frames<R>) -> Option<Result<()>>,
}

impl<R: Read + Send> Clone for FileOps<R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R: Read + Send> Copy for FileOps<R> {}

impl<R: Read + Send> std::fmt::Debug for FileOps<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FileOps")
    }
}

impl<R: Read + Send> BlobReader<R> {
    /// Attach per-run diagnostics to this reader.
    #[must_use]
    pub fn diagnostics(mut self, diagnostics: crate::host::Diagnostics) -> Self {
        self.frames.set_diagnostics(diagnostics);
        self
    }

    /// Run this reader under `invocation`. It stops at the next frame once
    /// the token is tripped: iteration then yields one
    /// `ErrorKind::Cancelled` (unlocated: the run was stopped, nothing in the
    /// input is at fault) and ends. Page-cache advice during the walk and the
    /// pipelined engines' counters and decompression pools count into that
    /// invocation.
    ///
    /// Bind it before the first read. A reader built by a tokenless file
    /// constructor has already advised readahead at open under the fresh
    /// token it observes until rebound, so a failed advice at open stays
    /// counted there. A direct file reader also records its read-ahead totals
    /// into the invocation that opened it. [`BlobReader::open_with`] binds
    /// the invocation from the open.
    #[must_use]
    pub fn invocation(mut self, invocation: crate::host::Invocation) -> Self {
        self.frames.set_cancel(invocation);
        self
    }

    /// The token this reader observes, for engines that run its blobs on
    /// other threads and check it at their own consumer.
    pub(crate) fn cancel_token(&self) -> &crate::host::Invocation {
        self.frames.cancel_token()
    }

    /// The field retention every reader starts with: indexdata kept, tagdata
    /// and way members skipped.
    const DEFAULT_FIELDS: HeaderFields = HeaderFields {
        tagdata: false,
        indexdata: true,
        waymembers: false,
    };

    /// A reader over `frames`, with eviction off.
    fn with_frames(frames: Frames<R>) -> Self {
        BlobReader {
            frames,
            body_skip: None,
            #[cfg(target_os = "linux")]
            evict_prefix: None,
            #[cfg(target_os = "linux")]
            read_run: 0,
            #[cfg(target_os = "linux")]
            evict_calls: 0,
            unknown: UnknownFrames::Yield,
            file_ops: None,
        }
    }

    /// This reader with its file in the positional mode, when it was opened
    /// from a regular file whose reported size the reads agree with and
    /// stands healthy between frames (`BlobReader::<FileReader>::positional`).
    /// Unchanged otherwise.
    #[must_use]
    pub(crate) fn into_positional(self) -> Self {
        match self.file_ops {
            Some(ops) => (ops.enter)(self),
            None => self,
        }
    }

    /// What speculative helpers need for this reader's walk
    /// (`read::positional::speculate`), when it is in the positional mode.
    pub(crate) fn speculation_seed(&self) -> Option<super::positional::Seed> {
        self.file_ops.and_then(|ops| (ops.seed)(&self.frames.src))
    }

    /// `Frames::stream_ahead` for this reader's walk.
    pub(crate) fn stream_ahead(&self) -> Option<super::stream_ahead::StreamAhead> {
        self.frames.stream_ahead()
    }

    /// Tell `ahead`, started for this walk, of every frame it passes.
    #[must_use]
    pub(crate) fn reading_ahead(mut self, ahead: Arc<super::stream_ahead::StreamAhead>) -> Self {
        self.frames.report_to(Some(ahead));
        self
    }

    /// Keep this reader on the stream even for a filtered read: a test's
    /// way to drive the stream route over a file reader, the only reader
    /// that can carry the command inputs' partial-index refusal.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn streaming(mut self) -> Self {
        self.file_ops = None;
        self
    }

    /// Creates a new `BlobReader`.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let f = std::fs::File::open("tests/test.osm.pbf")?;
    /// let buf_reader = std::io::BufReader::new(f);
    ///
    /// let reader = BlobReader::new(buf_reader);
    ///
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn new(reader: R) -> BlobReader<R> {
        // No position and no path exist for a bare `Read`: absent, not
        // guessed. The blob count still starts at 0.
        Self::with_frames(Frames::new(reader, None, Self::DEFAULT_FIELDS))
    }

    /// Creates a `BlobReader` over `reader` whose errors name `path` and
    /// carry byte offsets in it, for a caller that wants its own I/O shape
    /// (buffer size, wrapper) but the provenance of [`BlobReader::from_path`].
    ///
    /// The caller asserts that `reader` delivers the bytes of the file at
    /// `path` starting at its first byte, so positions counted from 0 are
    /// byte offsets in that file; and, if the reader can seek, that its seek
    /// targets and reported positions use the same coordinates. Nothing
    /// checks either claim: a reader positioned elsewhere makes every
    /// reported location wrong. Construction issues no I/O.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let path = "tests/test.osm.pbf";
    /// let buf_reader = std::io::BufReader::new(std::fs::File::open(path)?);
    /// let mut reader = BlobReader::new_named(buf_reader, path);
    /// let first_blob = reader.next().unwrap()?;
    ///
    /// assert_eq!(first_blob.offset(), Some(ByteOffset(0)));
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn new_named<P: AsRef<Path>>(reader: R, path: P) -> BlobReader<R> {
        let mut frames = Frames::new(reader, Some(0), Self::DEFAULT_FIELDS);
        frames.set_path(Some(Arc::from(path.as_ref())));
        Self::with_frames(frames)
    }

    /// The path this reader was opened from, when it was opened from one.
    /// Workers that decode this reader's blobs capture it once and stamp
    /// their errors with [`Blob::locate_error`].
    pub(crate) fn source(&self) -> Option<&Arc<Path>> {
        self.frames.path()
    }

    /// The first blob, which must be the OsmHeader. An empty input, or one
    /// that opens with anything else, is the one missing-header error naming
    /// this reader's input; a data blob is never silently consumed in the
    /// header's place.
    ///
    /// Call it before iterating, for a pass that reads the whole input
    /// itself and must refuse a header-less file rather than read it as
    /// empty. The blob comes back undecoded: decode it to validate its
    /// content.
    ///
    /// # Errors
    ///
    /// The missing-header error, or the framing error reading the first
    /// blob.
    pub fn leading_header(&mut self) -> Result<Blob> {
        let _call = self.frames.cancel_token().call()?;
        // The frame's type is judged from its header, before its body is
        // requested: a file that opens with anything else is header-less,
        // whatever that body holds or however much of it is there. The walk
        // is poisoned then, since it stands at a payload nobody will read.
        match self.next_header() {
            Some(Ok(header)) if matches!(header.header.blob_type, BlobKind::OsmHeader) => self
                .read_frame(header)
                .and_then(|frame| frame.into_blob(self.frames.path()))
                .inspect_err(|_| {
                    self.frames.poison();
                }),
            Some(Ok(_)) => {
                self.frames.poison();
                Err(crate::error::new_missing_header_in(self.source()))
            }
            None => Err(crate::error::new_missing_header_in(self.source())),
            Some(Err(e)) => Err(e),
        }
    }

    /// [`UnknownFrames::Pass`], as a builder.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn skipping_unknown_frames(mut self) -> Self {
        self.unknown = UnknownFrames::Pass;
        self
    }

    /// What iteration does with a frame of unknown type after the leading
    /// header ([`UnknownFrames`]). A passed or refused frame's body is never
    /// delivered or parsed, so one that is not a `Blob` message cannot fail
    /// the walk; a passed one still counts in framing, ordinals and offsets.
    /// Every reader that wants only OSM data passes them
    /// ([`ElementReader`](crate::ElementReader) does by default); plain
    /// iteration of a `BlobReader` yields them.
    pub(crate) fn set_unknown_frames(&mut self, policy: UnknownFrames) {
        self.unknown = policy;
    }

    /// What iteration does with a frame of unknown type.
    pub(crate) fn unknown_frames(&self) -> UnknownFrames {
        self.unknown
    }

    /// Enable or disable tagdata parsing (BlobHeader field 4).
    ///
    /// When enabled, `WireBlobHeader::parse` allocates tagdata per blob.
    /// Only needed for tag-filtered reads and merge/sort passthrough.
    pub(crate) fn set_parse_tagdata(&mut self, enable: bool) {
        self.frames.fields.tagdata = enable;
    }

    /// Enable or disable indexdata parsing (BlobHeader field 2).
    ///
    /// When enabled (default), `WireBlobHeader::parse` copies the 42-byte
    /// indexdata per blob. Disable on hot paths that never call `Blob::index()`
    /// to skip the per-blob copy. This decides retention for the caller
    /// only: a reader armed against a partially indexed input
    /// (`Frames::refuse_partial_index`, every command input) still parses
    /// and deserializes each data frame's indexdata for the guard, then
    /// drops it. That is fixed per-frame work, a stack copy and a scalar
    /// check with no allocation, element walk or I/O. By source estimate,
    /// not measurement, it is milliseconds on planet's 51k frames and tens
    /// of milliseconds on a europe walk of about 522k; no planet benchmark
    /// resolves it, and the harness's `decode-*` scenarios cannot see it at
    /// all, since they open through the unarmed public constructors.
    pub(crate) fn set_parse_indexdata(&mut self, enable: bool) {
        self.frames.fields.indexdata = enable;
    }

    /// Exempt a command-input reader from the refusal of a partially
    /// indexed file ([`Self::open_in`]). Only for `inspect`'s descriptions
    /// and `cat`; the call site says which.
    #[must_use]
    pub(crate) fn accepting_partial_index(mut self) -> Self {
        self.frames.accept_partial_index();
        self
    }

    /// Enable or disable way-member bitmap parsing (BlobHeader field 5).
    /// Disabled by default to avoid allocating metadata unused by normal reads.
    pub fn set_parse_waymembers(&mut self, enable: bool) {
        self.frames.fields.waymembers = enable;
    }
}

impl BlobReader<FileReader> {
    /// The metadata of the file this reader opened (an `fstat` of its own
    /// descriptor, never a stat of the path).
    pub(crate) fn file_metadata(&self) -> std::io::Result<std::fs::Metadata> {
        self.frames.src.metadata()
    }

    /// The fault plan of the token this reader observes.
    #[cfg(pbfhogg_test_hooks)]
    pub(crate) fn faults(&self) -> &crate::test_hooks::FaultPlan {
        self.frames.cancel_token().faults()
    }

    /// Hold back a direct stream's read-ahead threads, or let them go
    /// (`FileReader::hold_read_ahead`).
    pub(crate) fn hold_read_ahead(&mut self, held: bool) {
        self.frames.src.hold_read_ahead(held);
    }

    /// Enable or disable page-cache eviction behind the read head.
    ///
    /// When enabled, a buffered reader advises `POSIX_FADV_DONTNEED` over the
    /// consumed prefix after every blob (a selective pipelined read of a
    /// regular file, only over the runs of blobs it read whole), which keeps a sequential pass over a
    /// 90 GB planet file from pulling the whole file into the page cache and
    /// displacing everything else there. It is a *global* effect: the page
    /// cache is shared, so a second pass over the same file - a two-pass
    /// command, a test suite, an `osmium` running alongside - then reads cold.
    /// That is why the default is to keep: the file constructors leave the page
    /// cache alone, and eviction is something the caller opts into for one-pass
    /// reads of files larger than RAM.
    ///
    /// Passing `true` enables eviction, `false` disables it again. Enabling has
    /// no effect on an O_DIRECT reader, which has no cached pages to drop, and
    /// the whole method is a no-op off Linux.
    ///
    /// ```
    /// # fn foo() -> pbfhogg::Result<()> {
    /// // A one-pass read of a file larger than RAM.
    /// let reader = pbfhogg::BlobReader::from_path("tests/test.osm.pbf")?
    ///     .evict_page_cache(true);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    ///
    /// Note that this is a *builder*, so it can only govern reads that have not
    /// happened yet. `BlobReader` reads nothing at construction, so on this type
    /// that covers the whole file - but `ElementReader` decodes the header blob
    /// eagerly, which is why it also carries
    /// [`ElementReader::from_path_with_eviction`](crate::ElementReader::from_path_with_eviction).
    #[must_use]
    pub fn evict_page_cache(mut self, enabled: bool) -> Self {
        #[cfg(target_os = "linux")]
        {
            // A callback preserves the generic Read API without caching an fd
            // or imposing a file-specific trait bound on every BlobReader.
            self.evict_prefix = if enabled && self.frames.src.is_buffered() {
                Some(FileReader::evict_consumed_prefix)
            } else {
                None
            };
        }
        #[cfg(not(target_os = "linux"))]
        let _ = enabled;
        self
    }

    /// How many `posix_fadvise(DONTNEED)` calls this reader has issued so far.
    ///
    /// Crate-internal: lets a test tell what the kernel was actually asked to
    /// drop, which the armed-or-not state of the reader cannot show.
    #[cfg(target_os = "linux")]
    #[allow(
        dead_code,
        reason = "read only from the blob.rs and reader.rs eviction tests"
    )]
    pub(crate) fn evict_call_count(&self) -> u64 {
        self.evict_calls
    }

    /// Tries to open the file at the given path and constructs a `BlobReader` from this.
    /// If there are no errors, each blob will have a valid ([`Some`]) offset.
    ///
    /// # Errors
    /// The open failure (the `io::Error` of `std::fs::File::open`, with the
    /// path as context).
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let reader = BlobReader::from_path("tests/test.osm.pbf")?;
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        // One fresh token for the open and the reader, so a failed readahead
        // advice at open counts into the invocation the reader reports.
        let invocation = crate::host::Invocation::new();
        let reader = FileReader::buffered_in(path.as_ref(), &invocation)?;
        Ok(Self::from_reader(reader, path.as_ref()).invocation(invocation))
    }

    /// Open a file for reading with O_DIRECT (bypasses page cache).
    ///
    /// Requires the `linux-direct-io` feature. Returns an error if the
    /// filesystem does not support O_DIRECT (e.g. tmpfs).
    #[cfg(feature = "linux-direct-io")]
    pub fn from_path_direct<P: AsRef<Path>>(path: P) -> Result<Self> {
        // O_DIRECT: no pages to evict, and `evict_page_cache` keeps it so.
        Self::open(path, true)
    }

    /// Open a file under `host`: buffered or O_DIRECT per `direct`, with the
    /// host's diagnostics, page-cache policy and invocation, bound from the
    /// open on. Like the other public constructors it reads any file,
    /// partially indexed or not.
    pub fn open_with<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        direct: bool,
        host: &crate::host::Host,
    ) -> Result<Self> {
        let host = &host.enter()?;
        let source = source.into();
        Ok(Self::from_reader(
            FileReader::open_in(source, direct, &host.invocation)?,
            source.path(),
        )
        .diagnostics(host.diagnostics.clone())
        .invocation(host.invocation.clone())
        .evict_page_cache(host.page_cache == crate::host::PageCachePolicy::Evict))
    }

    /// Open a file for a command run under `host` ([`Self::open_with`]). As a
    /// command input it refuses a partially indexed file
    /// (`Frames::refuse_partial_index`) unless the command opts out with
    /// [`Self::accepting_partial_index`]; the public constructors do not, so
    /// pbfhogg as a library reads any file.
    pub(crate) fn open_in<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        direct: bool,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let mut reader = Self::open_with(source, direct, host)?;
        reader.frames.refuse_partial_index();
        Ok(reader)
    }

    /// Open a file, selecting buffered or O_DIRECT based on the `direct` flag.
    /// The page cache is left alone; see [`BlobReader::evict_page_cache`].
    pub fn open<P: AsRef<Path>>(path: P, direct: bool) -> Result<Self> {
        // As `from_path`: the open and the reader share one fresh token.
        let invocation = crate::host::Invocation::new();
        let reader = FileReader::open_in(path.as_ref(), direct, &invocation)?;
        Ok(Self::from_reader(reader, path.as_ref()).invocation(invocation))
    }

    /// A reader over `reader`, opened from `path`.
    fn from_reader(reader: FileReader, path: &Path) -> Self {
        let mut frames = Frames::over_file(reader, Some(0), Self::DEFAULT_FIELDS);
        frames.set_path(Some(Arc::from(path)));
        let mut reader = Self::with_frames(frames);
        // A path can also open a pipe or a device: the file reader's skip
        // reads through what it passes there, decided once at open.
        reader.body_skip = Some(<FileReader as FrameSkip>::skip_bytes);
        reader.file_ops = Some(Self::FILE_OPS);
        reader
    }

    /// What a file reader does in the positional mode. Whichever way the
    /// reader enters the mode carries these, so a rejected payload is always
    /// passed by its extent there, never drained through the probe source.
    const FILE_OPS: FileOps<FileReader> = FileOps {
        enter: Self::positional,
        seed: FileReader::speculation_seed,
        skip_extent: |frames| frames.src.is_positional().then(|| frames.skip_payload()),
    };
}

/// What one [`BlobReader::step`] did with a frame.
#[allow(
    clippy::large_enum_variant,
    reason = "moved once per frame; a box would allocate for every blob"
)]
pub(crate) enum Step {
    /// The frame's blob.
    Blob(Blob),
    /// A data frame the caller declined by its header, its payload fully
    /// accounted for.
    Rejected,
    /// A frame of unknown type the reader skips
    /// ([`UnknownFrames::Pass`]), passed by its extent.
    Opaque,
}

/// One frame read in full - length prefix, `BlobHeader` and body bytes - with
/// the body's `Blob` envelope not yet parsed. [`RawFrame::into_blob`]
/// parses the envelope.
///
/// Parsing the envelope is the product of this reader, not part of framing:
/// raw passthrough and header walks never parse it, so a payload that is not
/// a `Blob` message is refused here and surfaces at decode on those paths.
pub(crate) struct RawFrame {
    header: WireBlobHeader,
    body: Bytes,
    id: FrameId,
    /// Prefix + `BlobHeader` + body bytes.
    frame_len: usize,
}

impl RawFrame {
    /// Parse the body's `Blob` envelope. `source` names the input the frame
    /// came from, as for [`Blob::locate_error`]; a failure is located at the
    /// frame, like every other failure of a blob.
    pub(crate) fn into_blob(self, source: Option<&Arc<Path>>) -> Result<Blob> {
        let offset = self.id.start.map(ByteOffset);
        match WireBlob::parse(&self.body) {
            Ok(blob) => Ok(Blob::new(self.header, blob, offset)
                .with_blob_index(self.id.ordinal)
                .with_frame_len(self.frame_len)),
            Err(e) => Err(e.locate(Location::new(source, self.id.ordinal, offset))),
        }
    }
}

impl<R: Read + Send> BlobReader<R> {
    /// The next frame's header, its payload pending. After any failure
    /// iteration ends: this returns `None` until a seek resumes it.
    fn next_header(&mut self) -> Option<Result<FrameHeader>> {
        if self.frames.failed() {
            return None;
        }
        self.frames.next_header().transpose()
    }

    fn read_frame(&mut self, header: FrameHeader) -> Result<RawFrame> {
        // Empty: the append reserves the declared payload and fills it with no
        // reallocation (for a reader opened from a file, with no zero fill of
        // it first: `Frames::over_file`), or moves in a body a helper read.
        // One fresh allocation per blob, so under a glibc mmap threshold
        // below the frame size every frame is mapped and unmapped: at
        // planet a 1 MiB threshold cost getid's second pass about 4 %
        // (reference/performance/memory.md, "glibc's sliding mmap threshold across
        // commands"). Recycling frames would have to follow the frame's last
        // `Bytes` slice, which a raw payload carries past decompression.
        // Extended inspect with direct I/O on Germany (bygg) spent 17 ms
        // making these allocations, when one synchronous 256 KiB direct
        // read at a time took 1.37 s; reads now come from read-ahead. See
        // reference/performance/read-pipeline.md.
        let frame_len = header.payload_offset() + header.data_size;
        let mut blob_data = Vec::new();
        self.frames.read_payload(&mut blob_data)?;

        // Evict page cache pages behind the read head. After the blob data is
        // copied into owned buffers (blob_data Vec above), the kernel's cached
        // pages for the consumed byte range are never accessed again. Advising
        // DONTNEED prevents sequential reads from accumulating the entire file
        // in the page cache - critical for 30+ GB PBFs on memory-constrained
        // hosts. Off unless the caller opts in with
        // `BlobReader::evict_page_cache(true)` or a host with
        // `PageCachePolicy::Evict`.
        //
        // The advised range is the whole consumed prefix `0..offset`, re-issued
        // per blob, where `prev_offset..offset` would express the same intent
        // over a bounded range. That looks like an easy win and was measured:
        // advising only the delta since the last advice once a byte
        // watermark had accumulated (unrounded blob offsets, a tail flush at
        // clean EOF) came out inside +/-3 % and slightly slower on every
        // planet-8k mode at 1.45 M blobs, where the per-blob calls are most
        // numerous, and was reverted (2026-07,
        // `reference/performance/read-pipeline.md`, "Env-gated read-path
        // batch"). The kernel side is cheap per already-evicted page. A
        // page-aligned variant was not built; it is not expected to differ,
        // and changing which pages get dropped changes the cache state every
        // later benchmark on the host observes, so it wants a new reason
        // before another planet A/B.
        self.frame_passed();

        Ok(RawFrame {
            header: header.header,
            body: Bytes::from(blob_data),
            id: header.id,
            frame_len,
        })
    }

    /// One frame: its blob, or what was passed over. `skip_data` can decline
    /// an OSMData frame by its header; `scratch` drains a declined payload a
    /// source can only read. Every frame returns, skipped ones included, so a
    /// caller with a stop flag of its own sees it between them.
    pub(crate) fn step(
        &mut self,
        mut skip_data: impl FnMut(&WireBlobHeader) -> bool,
        scratch: &mut [u8],
    ) -> Option<Result<Step>> {
        let header = match self.next_header()? {
            Ok(header) => header,
            Err(err) => return Some(Err(err)),
        };
        if matches!(header.header.blob_type, BlobKind::OsmData) && skip_data(&header.header) {
            let skipped = self.validate_skipped_frame(header.id, scratch);
            return Some(skipped.map(|()| Step::Rejected));
        }
        if let BlobKind::Unknown(name) = &header.header.blob_type {
            match self.unknown {
                UnknownFrames::Yield => {}
                UnknownFrames::Pass => return Some(self.pass_opaque().map(|()| Step::Opaque)),
                UnknownFrames::Refuse => {
                    let refusal = Error::invalid_data(format!(
                        "blob of unknown type {name:?}; this read refuses it"
                    ));
                    return Some(Err(self.frames.refuse_pending(refusal)));
                }
            }
        }
        let frame = match self.read_frame(header) {
            Ok(frame) => frame,
            Err(err) => return Some(Err(err)),
        };
        Some(self.parse_frame(frame).map(Step::Blob))
    }

    /// Pass over the pending payload of a frame of unknown type. It owes its
    /// framing and declared extent only, on every transport alike: its body
    /// is never delivered or parsed, so one that is not a `Blob` message
    /// cannot fail the walk. In the positional mode no read is issued for it
    /// (a header probe or an aligned direct read can still touch its bytes);
    /// a stream passes it by its source's skip (a seek on a seekable file, a
    /// read and discard on an O_DIRECT stream or a descriptor that cannot
    /// seek), and otherwise drains it, never allocating for it.
    fn pass_opaque(&mut self) -> Result<()> {
        if let Some(skipped) = self.skip_extent() {
            return skipped;
        }
        self.frames.pass_payload(self.body_skip)?;
        self.frame_passed();
        Ok(())
    }

    fn validate_skipped_frame(&mut self, id: FrameId, scratch: &mut [u8]) -> Result<()> {
        // In the positional mode a rejected payload owes its declared extent
        // only: it is passed over unread, its envelope never checked
        // (`read::positional_source`).
        if let Some(skipped) = self.skip_extent() {
            return skipped;
        }
        let envelope = self.frames.validate_payload(self.body_skip, scratch)?;
        self.frame_passed();
        envelope.map_err(|err| {
            let err = err.locate(self.frames.location(id));
            self.frames.poison();
            err
        })?;
        Ok(())
    }

    /// Pass over the pending payload by its declared extent, when this reader
    /// is in the positional mode; `None` otherwise, with nothing done.
    fn skip_extent(&mut self) -> Option<Result<()>> {
        let skipped = (self.file_ops?.skip_extent)(&mut self.frames)?;
        self.frame_unread();
        Some(skipped)
    }

    /// A frame was passed over with its payload unread: the next run of
    /// frames read whole starts after it.
    fn frame_unread(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(pos) = self.frames.position() {
            self.read_run = pos;
        }
    }

    /// A frame's payload was consumed, whatever its type and whether or not
    /// its envelope parses: evict behind it (see [`Self::read_frame`]), a
    /// no-op unless that is on. The frame walk has told its read-ahead by now.
    fn frame_passed(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(evict) = self.evict_prefix
            && let Some(offset) = self.frames.position()
            && evict(
                &self.frames.src,
                self.read_run,
                offset,
                self.frames.cancel_token(),
            )
        {
            self.evict_calls += 1;
        }
    }
}

impl BlobReader<FileReader> {
    /// This reader with its file in the positional mode
    /// (`FileReader::into_positional`), for a header-first walk that skips
    /// most payloads: a skipped payload is then not read at all. A reader
    /// that does not qualify (not a regular file, not between frames) is
    /// returned unchanged and keeps the stream.
    #[must_use]
    pub(crate) fn positional(self) -> Self {
        let BlobReader {
            frames,
            body_skip,
            #[cfg(target_os = "linux")]
            evict_prefix,
            #[cfg(target_os = "linux")]
            read_run,
            #[cfg(target_os = "linux")]
            evict_calls,
            unknown,
            file_ops,
        } = self;
        let frames = frames.into_positional().unwrap_or_else(|frames| frames);
        // In the mode, the file reader's operations, so the extent skip
        // holds whichever constructor built this reader.
        let file_ops = if frames.src.is_positional() {
            Some(Self::FILE_OPS)
        } else {
            file_ops
        };
        BlobReader {
            frames,
            body_skip,
            #[cfg(target_os = "linux")]
            evict_prefix,
            #[cfg(target_os = "linux")]
            read_run,
            #[cfg(target_os = "linux")]
            evict_calls,
            unknown,
            file_ops,
        }
    }

    /// The next frame's header, its payload left pending: exactly one of
    /// [`Self::read_frame_payload`] or [`Self::skip_frame_payload`] must
    /// follow before the next header. For a walk that selects bodies by
    /// header without parsing any envelope (the one-shard block-pair merge's
    /// stream). `Ok(None)` at clean EOF.
    pub(crate) fn next_frame_header(&mut self) -> Result<Option<crate::frame::FrameHeader>> {
        self.frames.next_header()
    }

    /// Append the pending payload (the raw `Blob` envelope bytes) to `out`,
    /// then evict behind the read head as [`Self::read_frame`] does.
    pub(crate) fn read_frame_payload(&mut self, out: &mut Vec<u8>) -> Result<()> {
        self.frames.read_payload(out)?;
        self.frame_passed();
        Ok(())
    }

    /// Pass over the pending payload without delivering it, by the file
    /// reader's skip (`FileReader::skip`): the extent check in the
    /// positional mode, else a seek or a read and discard.
    pub(crate) fn skip_frame_payload(&mut self) -> Result<()> {
        self.frames.skip_payload()?;
        self.frame_unread();
        Ok(())
    }

    /// Read the pending payload of `header` (just returned by
    /// [`Self::next_frame_header`]) and parse it into a located [`Blob`],
    /// as the iterator delivers it: offset, ordinal, frame length and the
    /// eviction behind the read head included. A malformed envelope ends
    /// the walk.
    pub(crate) fn read_frame_blob(&mut self, header: crate::frame::FrameHeader) -> Result<Blob> {
        let frame = self.read_frame(header)?;
        self.parse_frame(frame)
    }
}

impl<R: Read + Send> Iterator for BlobReader<R> {
    type Item = Result<Blob>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.frames.failed() {
            return None;
        }
        let _call = match self.frames.cancel_token().call() {
            Ok(call) => call,
            Err(sealed) => {
                // Refused once the invocation sealed: said once, then the
                // walk ends.
                self.frames.poison();
                return Some(Err(sealed));
            }
        };
        self.next_blob()
    }
}

impl<R: Read + Send> BlobReader<R> {
    /// One frame ([`Self::step`], no data frame declined) without
    /// publishing its header warning: the caller places the warning at this
    /// frame, a skipped frame of unknown type included.
    pub(super) fn step_deferred_warning(
        &mut self,
    ) -> (Option<Result<Step>>, Option<super::frame::IndexWarning>) {
        self.frames.defer_index_warnings();
        let step = self.step(|_| false, &mut []);
        (step, self.frames.take_index_warning())
    }

    /// [`Iterator::next`] without an admission of its own, for the library's
    /// walks that already run under one (a command's call, a pipeline
    /// thread's permit). A background walk must not hold a call across a
    /// read that can block on the caller's stream.
    pub(crate) fn next_blob(&mut self) -> Option<Result<Blob>> {
        loop {
            match self.step(|_| false, &mut [])? {
                Ok(Step::Blob(blob)) => return Some(Ok(blob)),
                Ok(Step::Rejected | Step::Opaque) => {}
                Err(e) => return Some(Err(e)),
            }
        }
    }

    fn parse_frame(&mut self, frame: RawFrame) -> Result<Blob> {
        frame
            .into_blob(self.frames.path())
            .inspect_err(|_| self.frames.poison())
    }
}

impl<R: BlobReaderSource + Send> BlobReader<R> {
    /// Creates a new `BlobReader` from the given reader that is seekable and will be initialized
    /// with a valid offset. The construction position is the PBF stream start:
    /// an OSMHeader there is leading even at a nonzero absolute offset. Later
    /// seeks do not redefine that start. Reported byte offsets remain absolute.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let f = std::fs::File::open("tests/test.osm.pbf")?;
    /// let buf_reader = std::io::BufReader::new(f);
    ///
    /// let mut reader = BlobReader::new_seekable(buf_reader)?;
    /// let first_blob = reader.next().unwrap()?;
    ///
    /// assert_eq!(first_blob.offset(), Some(ByteOffset(0)));
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn new_seekable(mut reader: R) -> Result<BlobReader<R>> {
        let pos = reader.stream_position()?;
        // `new_seekable` is generic over any seekable reader; the path (if
        // any) is the caller's, not something this can recover. Only a
        // stream handed over at its start can be counted from blob 0;
        // mid-stream the index is unknowable, not zero.
        let mut blob_reader =
            Self::with_frames(Frames::new(reader, Some(pos), Self::DEFAULT_FIELDS));
        blob_reader.body_skip = Some(<R as FrameSkip>::skip_bytes);
        Ok(blob_reader)
    }

    /// Read and return the [`Blob`] at the given offset. If successful, the cursor of the stream is
    /// positioned at the start of the next [`Blob`].
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let f = std::io::BufReader::new(std::fs::File::open("tests/test.osm.pbf")?);
    /// let mut reader = BlobReader::new_seekable(f)?;
    /// let first_blob = reader.next().unwrap()?;
    /// let second_blob = reader.next().unwrap()?;
    ///
    /// let offset = first_blob.offset().unwrap();
    /// let first_blob_again = reader.blob_from_offset(offset)?;
    /// assert_eq!(first_blob.offset(), first_blob_again.offset());
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn blob_from_offset(&mut self, pos: ByteOffset) -> Result<Blob> {
        let _call = self.frames.cancel_token().call()?;
        // The successful seek clears any earlier failure, so a valid frame
        // at `pos` is read rather than reported as no blob there.
        self.seek(pos)?;
        let at = self.frames.location(self.frames.next_id());
        self.next().unwrap_or_else(|| {
            Err(Error::io_kind(
                ::std::io::ErrorKind::UnexpectedEof,
                "no blob at this stream position",
            )
            .locate(at))
        })
    }

    /// Seek to an offset in bytes from the start of the stream.
    ///
    /// A successful seek clears the sticky error state set by a previous
    /// failing `next()` or `next_header_skip_blob()`, so a caller that
    /// recovers from a parse error by seeking to a valid frame can resume
    /// iteration. A failed seek clears nothing. Every repositioning method
    /// ([`Self::seek_raw`], [`Self::blob_from_offset`]) shares this rule.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let f = std::io::BufReader::new(std::fs::File::open("tests/test.osm.pbf")?);
    /// let mut reader = BlobReader::new_seekable(f)?;
    /// let first_blob = reader.next().unwrap()?;
    /// let second_blob = reader.next().unwrap()?;
    ///
    /// reader.seek(first_blob.offset().unwrap())?;
    ///
    /// let first_blob_again = reader.next().unwrap()?;
    /// assert_eq!(first_blob.offset(), first_blob_again.offset());
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn seek(&mut self, pos: ByteOffset) -> Result<()> {
        // The blob count is only meaningful while iteration runs
        // sequentially from the stream start. A rewind to 0 restarts it; any
        // other target invalidates it - a stale index stamped onto a later
        // error would name the wrong blob, which is worse than naming none. A
        // reader built at a nonzero position (an embedded PBF) never knows
        // its absolute blob index, and offset 0 there is outside its stream,
        // so no seek restores the count. A failed seek is located in this
        // reader's file (when it knows it) at the target, and leaves a reader
        // that reads on from wherever the source was left as a positionless
        // one (no offsets, no blob index, no leading header): it is not
        // resynchronised to a frame boundary.
        self.frames.seek(SeekFrom::Start(pos.0)).map(|_| ())
    }

    /// Seek to an offset in bytes. (See `std::io::Seek`)
    ///
    /// Note: this calls `Seek::seek` directly, which on `BufReader` discards
    /// the internal buffer regardless of the target. The header walk
    /// ([`Self::next_header_skip_blob`]) skips payloads through
    /// [`BlobReaderSource::skip_relative`] instead, which preserves the
    /// buffer when the target lies inside it.
    ///
    /// A successful seek clears the sticky error state set by a previous
    /// failing `next()`, as [`Self::seek`] does, so callers that recover
    /// from a parse error by seeking past the bad blob can resume iteration.
    pub fn seek_raw(&mut self, pos: SeekFrom) -> Result<u64> {
        self.frames.seek(pos)
    }

    /// Read and return next [`BlobHeader`] but skip the following [`Blob`]. This allows really fast
    /// iteration of the PBF structure if only the byte offset and [`BlobType`] are important.
    /// On success, returns the [`BlobHeader`] and the byte offset of the header which can also be
    /// used as an offset for reading the entire [`Blob`] (including header).
    ///
    /// The payload is skipped through [`BlobReaderSource::skip_relative`]
    /// (which keeps a `BufReader`'s buffer when the target lies inside it)
    /// plus one sentinel byte, since a seek past the end succeeds and only a
    /// read can tell that the payload is not all there.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn next_header_skip_blob(&mut self) -> Option<Result<(BlobHeader, Option<ByteOffset>)>> {
        header_skipping_payload(self)
    }
}

/// The next frame's header with its payload passed over by the source's own
/// skip (`FrameSkip`): the step of every public header walk.
fn header_skipping_payload<R: Read + Send + FrameSkip>(
    reader: &mut BlobReader<R>,
) -> Option<Result<(BlobHeader, Option<ByteOffset>)>> {
    let frames = &mut reader.frames;
    if frames.failed() {
        return None;
    }
    let _call = match frames.cancel_token().call() {
        Ok(call) => call,
        Err(sealed) => {
            frames.poison();
            return Some(Err(sealed));
        }
    };
    let header = match frames.next_header() {
        Ok(Some(header)) => header,
        Ok(None) => return None,
        Err(err) => return Some(Err(err)),
    };
    if let Err(err) = frames.skip_payload() {
        return Some(Err(err));
    }
    Some(Ok((
        BlobHeader::new(header.header),
        header.id.start.map(ByteOffset),
    )))
}

impl BlobReader<FileReader> {
    /// Open the regular file at `path` for seeking and header walks:
    /// [`SeekableBlobReader::open`], under the name the seekable reader has
    /// always had. It returns a [`SeekableBlobReader`], not a `BlobReader`.
    ///
    /// # Errors
    /// As [`SeekableBlobReader::open`].
    pub fn seekable_from_path<P: AsRef<Path>>(path: P) -> Result<SeekableBlobReader> {
        SeekableBlobReader::open(path)
    }
}

/// A [`BlobReader`] over a regular file, read by position, that can seek:
/// iteration, header walks ([`Self::next_header_skip_blob`]) and seeks
/// ([`Self::seek`], [`Self::seek_raw`], [`Self::blob_from_offset`]) in any
/// mix. Opened by [`BlobReader::seekable_from_path`], [`Self::open`] or
/// [`Self::open_with`] (a host, and a path or a `PinnedInput`); a pipe or a
/// socket is read with [`BlobReader::new`] instead.
///
/// How it reads. The file is read by `pread` at the walk's position, with
/// the kernel's sequential readahead advised at open and switched off only
/// during a long run of skipped payloads of large frames:
///
/// - a frame read whole (iteration, [`Self::blob_from_offset`]) reads its
///   payload at its declared length, so a whole-file iteration reads like a
///   stream;
/// - a header walk passes each payload by its extent, without a payload read
///   of its own, and reads the next header from a probe, or on a file of
///   small frames from a window covering many frames, advising the kernel
///   to read ahead of it. Over a sustained run of such frames the windows
///   read nearly every skipped payload byte, and kernel readahead can fetch
///   them elsewhere; a failure in bytes the walk does not need never fails
///   it.
///
/// The file's size is captured at open. A header walk checks each skipped
/// payload's extent against it, and a payload that runs past it is the
/// frame's truncation. A kept payload is read at its declared length: a
/// short read is its truncation, and a read that returns bytes past the
/// captured size is refused (the file grew). At the clean end the file is
/// checked for a shrink and refused if it is shorter. Where the walk stands
/// at the captured end, its read there observes growth; a position past
/// the captured end is the end, after the shrink check, with nothing read
/// there. A rewrite in place is not detected. See
/// `reference/truncation-handling.md`.
///
/// The reader trusts the size the file reports. The open reads one byte at
/// that size, which refuses a file whose reads run past it (procfs-like
/// files), but nothing proves the bytes before it are readable: a file that
/// reports more than it can deliver passes a header walk whose skipped
/// payloads lie in the missing part. For such a file, or to consume and
/// check every skipped byte, read with [`BlobReader::new`].
///
/// The reader is `Send` and `Sync` in every build.
///
/// The page cache is left as the reads leave it: this reader never evicts.
///
/// # Example
/// ```
/// use pbfhogg::*;
///
/// # fn foo() -> Result<()> {
/// let mut reader = BlobReader::seekable_from_path("tests/test.osm.pbf")?;
/// let first_blob = reader.next().unwrap()?;
/// assert_eq!(first_blob.offset(), Some(ByteOffset(0)));
///
/// // Walk the rest by header alone, then go back to the first data blob.
/// let mut data = None;
/// while let Some(next) = reader.next_header_skip_blob() {
///     let (_header, offset) = next?;
///     data = data.or(offset);
/// }
/// if let Some(offset) = data {
///     let blob = reader.blob_from_offset(offset)?;
///     assert_eq!(blob.offset(), Some(offset));
/// }
/// # Ok(())
/// # }
/// # foo().unwrap();
/// ```
pub struct SeekableBlobReader {
    inner: BlobReader<FileReader>,
    /// The census ticket of this reader, issued to the caller: its source
    /// holds a permit on the invocation for its whole life, and a seal while
    /// it lives reports one outstanding session rather than a permit nobody
    /// owns. Declared after `inner`, so it is dropped after the source.
    _session: crate::host::Ticket,
}

// SAFETY: `Sync` means `&SeekableBlobReader` may be used from several
// threads at once. What blocks the compiler from proving it is in parts of
// `FileReader` this reader never holds: its one construction (`opened`)
// builds a buffered `PositionalSource`, never the direct stream (whose
// read-ahead keeps `mpsc` receivers) nor a `DirectPositional` (whose scratch
// sits in a `RefCell`), and no method replaces the source. And no
// shared-reference path reaches interior mutability: the `&self` surface is
// `position` (copies the source's `u64` cursor) and `Debug` (borrows the
// path, an `Arc<Path>`); neither hands out a reference into the source,
// and every other method takes `&mut self` or `self`. The obligations on
// any change: keep the source buffered, and add no `&self` method or trait
// impl that uses unsynchronized interior mutability or exposes a reference
// that would. `Send` stays derived by the compiler. A concrete buffered
// source type would let the compiler prove `Sync` and retire this.
unsafe impl Sync for SeekableBlobReader {}

/// The path, never the reader's descriptor.
impl std::fmt::Debug for SeekableBlobReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeekableBlobReader")
            .field("path", &self.inner.frames.path())
            .finish_non_exhaustive()
    }
}

impl SeekableBlobReader {
    /// Open the regular file at `path`. The reader starts at offset 0 under a
    /// fresh invocation of its own, which its reads count into.
    ///
    /// The path is pinned first ([`PinnedInput`](crate::read::input::PinnedInput)),
    /// which classifies it without reading it, so a FIFO is refused without
    /// connecting to a writer waiting on it, and the file read is the one
    /// pinned. Where `/proc/self/fd` cannot reopen the pin, the path is
    /// opened again and checked against the pin; a file put in its place
    /// meanwhile is refused as `InputReplaced`, after its open (a FIFO
    /// swapped in then is connected to before it is refused).
    ///
    /// # Errors
    /// The path cannot be opened or `stat`ed (the I/O error, naming it); the
    /// file is not a regular file or its reads run past the size it reports
    /// ([`ErrorKind::InvalidArgument`](crate::ErrorKind::InvalidArgument));
    /// the file was replaced between the pin and its open
    /// ([`ErrorKind::InputReplaced`](crate::ErrorKind::InputReplaced)); or the
    /// one-byte read at the reported size failed (the I/O error).
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::open_in(
            crate::read::input::InputSource::Path(path.as_ref()),
            &crate::host::Invocation::new(),
        )
    }

    /// [`Self::open`] under `invocation`, bound to the source and the walk.
    pub(crate) fn open_in(
        source: crate::read::input::InputSource<'_>,
        invocation: &crate::host::Invocation,
    ) -> Result<Self> {
        let call = invocation.call()?;
        Self::opened(source, &call, None)
    }

    /// The one construction: the source, its reads counted into `call`'s
    /// invocation, and the reader's census ticket, both under that one
    /// admitted call, so a seal never sees the source's permit without the
    /// ticket that says who holds it.
    fn opened(
        source: crate::read::input::InputSource<'_>,
        call: &crate::host::Recorder,
        diagnostics: Option<crate::host::Diagnostics>,
    ) -> Result<Self> {
        let reader = FileReader::seekable(source, call)?;
        let mut inner =
            BlobReader::from_reader(reader, source.path()).invocation(call.handle().clone());
        if let Some(diagnostics) = diagnostics {
            inner = inner.diagnostics(diagnostics);
        }
        Ok(Self {
            inner,
            _session: call.ticket(crate::host::Kind::Session),
        })
    }

    /// [`Self::open`] of `source` under `host`: a path (pinned here) or a
    /// [`PinnedInput`](crate::read::input::PinnedInput) the caller holds
    /// (opened from its pin, so the reader reads the file pinned); the
    /// host's diagnostics, and its invocation, which the reads count into
    /// and whose cancellation stops the reader at the next frame (one
    /// `ErrorKind::Cancelled`, then the end). The host's page-cache policy
    /// does not apply: this reader never evicts.
    ///
    /// # Errors
    /// As [`Self::open`], or the host's invocation is sealed.
    pub fn open_with<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        host: &crate::host::Host,
    ) -> Result<Self> {
        // The entered host's invocation is the admitted call itself.
        let host = &host.enter()?;
        Self::opened(
            source.into(),
            &host.invocation,
            Some(host.diagnostics.clone()),
        )
    }

    /// Attach per-run diagnostics to this reader.
    #[must_use]
    pub fn diagnostics(mut self, diagnostics: crate::host::Diagnostics) -> Self {
        self.inner.frames.set_diagnostics(diagnostics);
        self
    }

    /// Enable or disable way-member bitmap parsing (BlobHeader field 5), as
    /// [`BlobReader::set_parse_waymembers`].
    pub fn set_parse_waymembers(&mut self, enable: bool) {
        self.inner.set_parse_waymembers(enable);
    }

    /// The first blob, which must be the OsmHeader, as
    /// [`BlobReader::leading_header`].
    ///
    /// # Errors
    /// As [`BlobReader::leading_header`].
    pub fn leading_header(&mut self) -> Result<Blob> {
        self.inner.leading_header()
    }

    /// Read and return the next [`BlobHeader`], passing its payload by its
    /// extent: no payload read of its own. Returns the header and the byte
    /// offset of its frame, which [`Self::blob_from_offset`] reads whole.
    /// The extent is checked against the size captured at open: a declared
    /// payload that crosses it is reported here as truncated. Whether the
    /// skipped bytes are readable is not checked (see the type's doc).
    pub fn next_header_skip_blob(&mut self) -> Option<Result<(BlobHeader, Option<ByteOffset>)>> {
        header_skipping_payload(&mut self.inner)
    }

    /// The reader's position in bytes: where the next read starts, a frame
    /// boundary after each frame returned. Known in every state, after a
    /// failure too. It moves nothing, unlike a seek to `Current(0)`.
    #[must_use]
    pub fn position(&self) -> ByteOffset {
        #[expect(
            clippy::expect_used,
            reason = "SeekableBlobReader always owns a positional FileReader: its one \
                      construction builds it so and nothing hands the reader out"
        )]
        let at = self
            .inner
            .frames
            .source_position()
            .expect("the seekable reader's source is positional");
        ByteOffset(at)
    }

    /// Seek to an offset in bytes from the start of the file, as
    /// [`Self::seek_raw`] with `SeekFrom::Start`.
    ///
    /// # Errors
    /// As [`Self::seek_raw`].
    pub fn seek(&mut self, pos: ByteOffset) -> Result<()> {
        self.seek_raw(SeekFrom::Start(pos.0)).map(|_| ())
    }

    /// Seek to an offset in bytes: `Start` from the start of the file, `End`
    /// from the size captured at open, `Current` from [`Self::position`].
    /// Returns the new position.
    ///
    /// Every successful seek, one to the current position included, starts
    /// the walk afresh there: it clears the error a failed read left, drops
    /// a frame whose header was read and payload not, forgets a clean end it
    /// had reached, and restarts the blob count only at offset 0. So a seek
    /// to the captured end reads there again, which refuses a file that
    /// grew or shrank since; a target past the captured size is allowed and
    /// reads as the end after the shrink check, with nothing read there.
    /// Bytes the reader already holds (its last header window) are kept and
    /// served again where a seek lands inside them, so a seek does not
    /// promise a fresh read of the file. A seek does not resynchronise to a
    /// frame: after a failure inside a frame, `Current(0)` clears the error
    /// and leaves the reader where that frame failed. To ask where the
    /// reader stands, use [`Self::position`]: a seek that moves forgets
    /// what the reader learnt about frame sizes and starts on small reads
    /// again.
    ///
    /// # Errors
    /// A target below 0 or above `i64::MAX`, which changes nothing: not the
    /// position, the error state nor the pending frame.
    pub fn seek_raw(&mut self, pos: SeekFrom) -> Result<u64> {
        self.inner.frames.seek_positional(pos)
    }

    /// Read and return the [`Blob`] whose frame starts at `pos`. If
    /// successful, the reader stands at the start of the next frame.
    ///
    /// # Errors
    /// The seek's ([`Self::seek_raw`]), the frame's, or
    /// `UnexpectedEof` when no frame starts at `pos`.
    pub fn blob_from_offset(&mut self, pos: ByteOffset) -> Result<Blob> {
        // One admission for the seek and the read: a seal between two would
        // let an admitted call move the cursor and then be refused. A
        // refused call ends the walk, as the walk methods' refusal does.
        let _call = match self.inner.frames.cancel_token().call() {
            Ok(call) => call,
            Err(sealed) => {
                self.inner.frames.poison();
                return Err(sealed);
            }
        };
        self.seek(pos)?;
        let at = self.inner.frames.location(self.inner.frames.next_id());
        self.inner.next_blob().unwrap_or_else(|| {
            Err(Error::io_kind(
                ::std::io::ErrorKind::UnexpectedEof,
                "no blob at this stream position",
            )
            .locate(at))
        })
    }
}

impl Iterator for SeekableBlobReader {
    type Item = Result<Blob>;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

// ---------------------------------------------------------------------------
// Public decode helpers
// ---------------------------------------------------------------------------

/// Decode raw Blob protobuf bytes into a [`PrimitiveBlock`].
pub(crate) fn decode_blob_to_primitiveblock(blob_bytes: &[u8]) -> Result<crate::PrimitiveBlock> {
    // Decompress straight from the borrowed envelope into an owned Vec and
    // parse in place via `from_vec`: no copy of the compressed bytes into a
    // `Bytes`, and no second whole-buffer `to_vec()` as `PrimitiveBlock::new`
    // pays. `decompress_blob_raw_into` keeps the same `> MAX_BLOB_MESSAGE_SIZE` Raw
    // boundary as `decompress_blob`, so decode semantics are unchanged.
    let mut buf = Vec::new();
    decompress_blob_raw_into(blob_bytes, &mut buf)?;
    crate::PrimitiveBlock::from_vec(buf)
}

/// Decode raw Blob protobuf bytes into a [`HeaderBlock`].
///
/// This variant accepts `&[u8]` for convenience but must copy the bytes
/// internally. If you already have a `Vec<u8>` or `Bytes`, prefer
/// [`decode_blob_to_headerblock_from_bytes`] to avoid the copy.
pub(crate) fn decode_blob_to_headerblock(blob_bytes: &[u8]) -> Result<crate::HeaderBlock> {
    decode_blob_to_headerblock_from_bytes(&Bytes::copy_from_slice(blob_bytes))
}

/// Zero-copy variant of [`decode_blob_to_headerblock`].
///
/// Accepts a `Bytes` value directly, avoiding the copy that the `&[u8]`
/// variant must perform. Use `Bytes::from(vec)` to wrap a `Vec<u8>` in
/// O(1).
pub(crate) fn decode_blob_to_headerblock_from_bytes(
    blob_bytes: &Bytes,
) -> Result<crate::HeaderBlock> {
    let blob = WireBlob::parse(blob_bytes)?;
    let raw = decompress_blob(&blob, None)?;
    crate::HeaderBlock::parse_from_bytes(&raw)
}

/// Admit decompressed `HeaderBlock` bytes that a caller forwards rather
/// than decodes: parse them only for the refusals parsing applies (an
/// unsupported required feature among them), and discard the result.
pub(crate) fn admit_header_bytes(raw: &[u8]) -> Result<()> {
    super::block::WireHeaderBlock::parse(raw).map(drop)
}

/// Decompress and parse a blob's data as a HeaderBlock.
///
/// Used for the OsmHeader blob path where the decompressed bytes need to be
/// parsed as a HeaderBlock message.
pub(crate) fn decode_headerblock(
    blob: &WireBlob,
    pool: Option<&Arc<DecompressPool>>,
) -> Result<super::block::WireHeaderBlock> {
    let raw = decompress_blob(blob, pool)?;
    super::block::WireHeaderBlock::parse(&raw)
}

// Tests use `unwrap()` throughout because panicking is the correct failure mode
// for unit tests -- it immediately fails the test with a clear backtrace pointing
// to the exact call site. Propagating Results via `-> Result<()>` in tests would
// lose the backtrace and produce less actionable error messages. The crate-wide
// `unwrap_used = "deny"` lint is designed for production code where panics are
// unacceptable; test code is exempt via this module-level allow.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use crate::error::{BlobError, ErrorKind};
    use crate::read::blob_wire::BlobData;

    /// Cut inside the final payload of a generated multi-blob file.
    fn pbf_truncated_inside_the_last_payload()
    -> (pbfhogg_test_scratch::TestScratch, std::path::PathBuf) {
        let dir = crate::path_guard::tests::scratch();
        let intact = dir.child("intact.osm.pbf");
        let cut = crate::test_support::multi_blob_pbf(&intact);
        let full = std::fs::read(&intact).unwrap();
        let path = dir.child("shape4.osm.pbf");
        std::fs::write(&path, &full[..cut]).unwrap();
        (dir, path)
    }

    /// All three shape-4 mechanisms must refuse the same file.
    ///
    /// "EOF inside the Blob payload" is the shape whose detection depends on
    /// the source: `BlobReader::next` counts the bytes its bounded read
    /// delivered against the declared `datasize`; `next_header_skip_blob`
    /// seeks past the payload and reads one sentinel byte; `HeaderWalker`
    /// compares the payload extent against the file size captured at `open`.
    /// The frame walk reports all three the same way (the conformance table
    /// pins that); this test is a second guard on a real file, failing if any
    /// mechanism ever stops hard-erroring - the silent-truncation failure the
    /// whole shape catalogue exists to prevent. The intact file is walked by
    /// all three arms first, so a blanket "everything errors" regression
    /// cannot make this pass.
    #[test]
    fn all_three_shape_four_detectors_reject_the_same_file() {
        let (dir, truncated) = pbf_truncated_inside_the_last_payload();
        let intact_path = dir.child("intact.osm.pbf");
        let intact = intact_path.as_path();

        // Arm 1: full-payload read, counting bytes delivered.
        let read_arm = |path: &std::path::Path| -> Result<usize> {
            let mut count = 0;
            for blob in BlobReader::from_path(path)? {
                blob?;
                count += 1;
            }
            Ok(count)
        };
        // Arm 2: header walk that seeks past each payload and probes for EOF.
        let skip_arm = |path: &std::path::Path| -> Result<usize> {
            let file = std::fs::File::open(path).unwrap();
            let mut reader = BlobReader::new_seekable(std::io::BufReader::new(file))?;
            let mut count = 0;
            while let Some(item) = reader.next_header_skip_blob() {
                item?;
                count += 1;
            }
            Ok(count)
        };
        // Arm 3: pread walk that checks each payload extent against file size.
        let walk_arm = |path: &std::path::Path| -> Result<usize> {
            let mut walker = super::super::header_walker::HeaderWalker::open(
                path,
                &crate::host::Host::for_tests().entered(),
            )?;
            let mut count = 0;
            while walker.next_header()?.is_some() {
                count += 1;
            }
            Ok(count)
        };

        let intact_counts = [
            read_arm(intact).expect("read arm on the intact file"),
            skip_arm(intact).expect("skip arm on the intact file"),
            walk_arm(intact).expect("walk arm on the intact file"),
        ];
        assert!(
            intact_counts[0] > 1 && intact_counts.iter().all(|c| *c == intact_counts[0]),
            "the three arms must see the same intact file: {intact_counts:?}"
        );

        for (name, result) in [
            ("read", read_arm(&truncated)),
            ("skip", skip_arm(&truncated)),
            ("walk", walk_arm(&truncated)),
        ] {
            crate::test_support::assert_err_kind!(
                result,
                crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof,
                "the {name} arm must hard-error on a payload-truncated file - shape 4 has \
                 drifted apart"
            );
        }
    }

    /// Public file readers leave the page cache alone unless the caller asks,
    /// and asking does not change what the reader delivers.
    ///
    /// The assertion is on the fadvise call count the reader actually issued,
    /// not on the element count alone, which would pass just as well against
    /// a builder that did nothing at all.
    #[cfg(target_os = "linux")]
    #[test]
    fn public_readers_keep_the_page_cache_unless_asked() {
        fn element_count(reader: &mut BlobReader<FileReader>) -> usize {
            reader
                .map(|blob| match blob.unwrap().decode().unwrap() {
                    BlobDecode::OsmData(block) => block.elements().count(),
                    _ => 0,
                })
                .sum()
        }
        let dir = crate::path_guard::tests::scratch();
        let fixture = dir.child("input.osm.pbf");
        crate::test_support::multi_blob_pbf(&fixture);
        let path = fixture.as_path();

        let mut kept = BlobReader::from_path(path).unwrap();
        let kept_elements = element_count(&mut kept);
        assert_eq!(
            kept.evict_call_count(),
            0,
            "a public reader must not evict by default"
        );

        let mut evicted = BlobReader::from_path(path).unwrap().evict_page_cache(true);
        let evicted_elements = element_count(&mut evicted);
        assert!(
            evicted.evict_call_count() > 0,
            "evict_page_cache(true) must evict behind the read head"
        );

        assert_eq!(
            kept_elements, evicted_elements,
            "eviction must not change what is delivered"
        );
        assert!(kept_elements > 0, "the fixture must contain elements");
    }

    /// Each skipped frame of unknown type is a step of its own, passed by
    /// its extent on the stream as in the positional mode, so a caller can
    /// stop between them.
    #[test]
    fn every_skipped_unknown_frame_is_one_step() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.child("unknown.osm.pbf");
        // Type `Extra` (field 1), a body of 100 bytes (field 3), the body.
        let mut frame = vec![0, 0, 0, 9, 0x0a, 5];
        frame.extend_from_slice(b"Extra");
        frame.extend_from_slice(&[0x18, 100]);
        frame.resize(frame.len() + 100, 0);
        std::fs::write(path.as_path(), frame.repeat(3)).unwrap();
        for positional in [false, true] {
            let mut reader = BlobReader::from_path(path.as_path())
                .unwrap()
                .skipping_unknown_frames();
            if positional {
                reader = reader.positional();
            }
            assert_eq!(reader.frames.src.is_positional(), positional);
            for _ in 0..3 {
                let step = reader.step(|_| false, &mut []);
                assert!(matches!(step, Some(Ok(Step::Opaque))));
            }
            assert!(reader.step(|_| false, &mut []).is_none());
        }
    }

    /// A positional walk asks to evict from the end of the last frame it
    /// passed over, so the headers of the frames it passed over stay out of
    /// every range and a run of kept frames is covered whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_positional_walk_evicts_each_run_of_frames_it_read() {
        let dir = crate::path_guard::tests::scratch();
        let fixture = dir.child("input.osm.pbf");
        crate::test_support::multi_blob_pbf(&fixture);
        let mut reader = BlobReader::from_path(fixture.as_path())
            .unwrap()
            .evict_page_cache(true)
            .positional();
        assert!(reader.frames.src.is_positional());
        let (mut run, mut frames, mut evictions) = (0, 0, 0);
        while reader.next_frame_header().unwrap().is_some() {
            if frames == 1 {
                reader.skip_frame_payload().unwrap();
                run = reader.frames.position().unwrap();
            } else {
                reader.read_frame_payload(&mut Vec::new()).unwrap();
                evictions += 1;
            }
            assert_eq!(reader.read_run, run, "frame {frames}");
            assert_eq!(reader.evict_call_count(), evictions, "frame {frames}");
            frames += 1;
        }
        assert!(
            frames >= 3,
            "the fixture must hold a frame after the skipped one"
        );
    }

    /// Hand-encode `[4-byte BE header_len][BlobHeader]` for an `OSMData` blob
    /// declaring the given datasize, with no Blob payload following. Lets a
    /// test drive `BlobReader` with a hostile declared datasize.
    fn frame_with_datasize(datasize: u64) -> Vec<u8> {
        let mut header = Vec::new();
        // Field 1 (type): tag 0x0A, len 7, "OSMData".
        header.push(0x0A);
        header.push(7);
        header.extend_from_slice(b"OSMData");
        // Field 3 (datasize): tag 0x18, LEB128 varint.
        header.push(0x18);
        let mut v = datasize;
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            header.push(byte);
            if v == 0 {
                break;
            }
        }
        let mut frame = Vec::new();
        frame.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(&header);
        frame
    }

    /// A file that opens with a data frame is header-less, judged from the
    /// frame's header: its payload is never requested (the source fails any
    /// read past the header, and here there is no payload at all), and the
    /// walk stays stopped after the refusal.
    #[test]
    fn a_leading_data_frame_is_refused_without_requesting_its_payload() {
        /// Serves `bytes`, then fails any read asking for more.
        struct NoPayload(Cursor<Vec<u8>>);
        impl Read for NoPayload {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(buf)?;
                if n == 0 && !buf.is_empty() {
                    return Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
                }
                Ok(n)
            }
        }
        let mut reader = BlobReader::new(NoPayload(Cursor::new(frame_with_datasize(64))));
        let err = reader.leading_header().unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::MissingHeader), "{err:?}");
        assert!(reader.next().is_none());
    }

    #[test]
    fn overflowing_datasize_is_refused_before_reading_the_payload() {
        let frame = frame_with_datasize((1_u64 << 32) + 100);
        let mut reader = BlobReader::new(Cursor::new(frame.clone()));
        let err = reader.next().unwrap().unwrap_err();
        assert!(
            err.to_string()
                .contains("BlobHeader.datasize exceeds int32")
        );
        assert!(reader.next().is_none());

        let mut reader = BlobReader::new_seekable(Cursor::new(frame)).unwrap();
        let err = reader.next_header_skip_blob().unwrap().unwrap_err();
        assert!(
            err.to_string()
                .contains("BlobHeader.datasize exceeds int32")
        );
        assert!(reader.next_header_skip_blob().is_none());
    }

    /// A BlobHeader declaring `datasize == MAX_BLOB_DATASIZE` is rejected with
    /// the typed `DataSizeTooBig` error *before* `next` reaches the
    /// `Vec::with_capacity(datasize)` payload allocation. Without the guard the
    /// reader would attempt a 32 MiB pre-decompression allocation driven purely
    /// by the declared size and only then hit the (absent) payload as a
    /// truncation Io error. The frame carries no payload, so the fact that the
    /// surfaced error is `DataSizeTooBig` and not `Io(UnexpectedEof)` proves the
    /// cap fires ahead of the allocation. Iteration then stops (sticky error).
    #[test]
    fn datasize_over_cap_rejected_before_payload_alloc() {
        let frame = frame_with_datasize(MAX_BLOB_DATASIZE);
        let mut reader = BlobReader::new(Cursor::new(frame));
        let err = reader.next().unwrap().unwrap_err();
        match err.kind() {
            ErrorKind::Blob(BlobError::DataSizeTooBig { size }) => {
                assert_eq!(*size, MAX_BLOB_DATASIZE);
            }
            other => panic!("expected DataSizeTooBig, got {other:?}"),
        }
        assert!(reader.next().is_none(), "iteration stops after error");
    }

    /// The `next_header_skip_blob` funnel (the header-walk spine, distinct from
    /// `next`) enforces the same cap: `datasize == MAX_BLOB_DATASIZE` is rejected
    /// with `DataSizeTooBig` before the payload skip is attempted.
    #[test]
    fn next_header_skip_blob_rejects_over_cap_datasize() {
        let frame = frame_with_datasize(MAX_BLOB_DATASIZE);
        let mut reader = BlobReader::new(Cursor::new(frame));
        let err = reader.next_header_skip_blob().unwrap().unwrap_err();
        match err.kind() {
            ErrorKind::Blob(BlobError::DataSizeTooBig { size }) => {
                assert_eq!(*size, MAX_BLOB_DATASIZE);
            }
            other => panic!("expected DataSizeTooBig, got {other:?}"),
        }
        assert!(
            reader.next_header_skip_blob().is_none(),
            "iteration stops after error"
        );
    }

    /// The largest legal declared datasize (`MAX_BLOB_DATASIZE - 1`) passes the
    /// cap guard; the read then fails downstream because this fixture carries no
    /// payload. Driven through `next_header_skip_blob` so the sentinel-byte skip
    /// surfaces the truncation without a 32 MiB payload allocation. The surfaced
    /// error being `Io(UnexpectedEof)` and *not* `DataSizeTooBig` is the proof
    /// that one-below-cap is admitted by the guard, pinning the `>=` boundary
    /// through `BlobReader` as `blob_wire`'s `datasize_at_or_over_cap_is_rejected`
    /// pins it through the frame walk directly.
    #[test]
    fn datasize_just_below_cap_passes_guard_then_truncates() {
        let frame = frame_with_datasize(MAX_BLOB_DATASIZE - 1);
        let mut reader = BlobReader::new(Cursor::new(frame));
        let err = reader.next_header_skip_blob().unwrap().unwrap_err();
        match err.kind() {
            ErrorKind::Io(e) if e.kind() == ::std::io::ErrorKind::UnexpectedEof => {}
            ErrorKind::Blob(BlobError::DataSizeTooBig { size }) => {
                panic!("one-below-cap datasize {size} was wrongly rejected by the guard");
            }
            other => panic!("expected Io(UnexpectedEof) truncation, got {other:?}"),
        }
    }

    /// A header blob followed by one data blob, in memory.
    fn one_block_pbf() -> Vec<u8> {
        use crate::block_builder::{BlockBuilder, HeaderBuilder};
        use crate::writer::{Compression, PbfWriter};

        let mut buf: Vec<u8> = Vec::new();
        let mut writer = PbfWriter::new(&mut buf, Compression::None);
        writer
            .write_header(&HeaderBuilder::new().build().expect("build header"))
            .expect("write header");
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 0, 0, std::iter::empty::<(&str, &str)>(), None);
        writer
            .write_primitive_block(bb.take().expect("take").expect("block"))
            .expect("write block");
        writer.flush().expect("flush");
        drop(writer);
        buf
    }

    /// The second frame's start in [`one_block_pbf`] output.
    fn second_frame_start(pbf: &[u8]) -> u64 {
        let mut reader = BlobReader::new_seekable(Cursor::new(pbf)).unwrap();
        reader.next().unwrap().unwrap();
        reader.next().unwrap().unwrap().offset().unwrap().0
    }

    /// Reads succeed until `fail_at`, then fail with a non-EOF error; seeks
    /// always fail. Drives the I/O-error branches no in-memory cursor can.
    struct Failing {
        data: Vec<u8>,
        pos: usize,
        fail_at: usize,
    }

    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.fail_at {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
            let end = self.fail_at.min(self.data.len()).min(self.pos + buf.len());
            let n = end - self.pos;
            buf[..n].copy_from_slice(&self.data[self.pos..end]);
            self.pos = end;
            Ok(n)
        }
    }

    impl Seek for Failing {
        fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
            Err(std::io::Error::from_raw_os_error(libc::ESPIPE))
        }
        fn stream_position(&mut self) -> std::io::Result<u64> {
            Ok(self.pos as u64)
        }
    }

    impl BlobReaderSource for Failing {}

    /// An I/O error inside the 4-byte length prefix - on its first byte or
    /// on the rest - is located at the frame start, like every other
    /// framing error, not stripped of its offset.
    #[test]
    fn a_length_prefix_read_failure_is_located_at_the_frame_start() {
        let pbf = one_block_pbf();
        let frame = second_frame_start(&pbf);
        for fail_at in [frame, frame + 2] {
            let failing = Failing {
                data: pbf.clone(),
                pos: 0,
                fail_at: usize::try_from(fail_at).unwrap(),
            };
            let mut reader = BlobReader::new_seekable(failing).unwrap();
            reader.next().unwrap().unwrap();
            let err = reader.next().unwrap().unwrap_err();
            assert!(
                matches!(err.kind(), crate::error::ErrorKind::Io(e) if e.raw_os_error() == Some(libc::EIO)),
                "fail_at {fail_at}: {err}"
            );
            assert_eq!(
                err.byte_offset(),
                Some(ByteOffset(frame)),
                "fail_at {fail_at}"
            );
            assert_eq!(err.blob_index(), Some(1), "fail_at {fail_at}");
        }
    }

    /// A reader built with `BlobReader::new` knows no position, so its
    /// truncation errors name no byte - neither in the text nor in the
    /// location - rather than counting from an invented 0. The blob index
    /// is still known and still reported.
    #[test]
    fn a_reader_with_no_position_names_no_offset_when_truncated() {
        let pbf = one_block_pbf();
        let frame = usize::try_from(second_frame_start(&pbf)).unwrap();
        let header_len = u32::from_be_bytes(pbf[frame..frame + 4].try_into().unwrap()) as usize;
        let header_cut = &pbf[..frame + 4 + header_len / 2];
        let payload_cut = &pbf[..frame + 4 + header_len + 1];

        let shape3 = {
            let mut reader = BlobReader::new(Cursor::new(header_cut));
            reader.next().unwrap().unwrap();
            reader.next().unwrap().unwrap_err()
        };
        let shape4_read = {
            let mut reader = BlobReader::new(Cursor::new(payload_cut));
            reader.next().unwrap().unwrap();
            reader.next().unwrap().unwrap_err()
        };
        let shape4_skip = {
            let mut reader = BlobReader::new(Cursor::new(payload_cut));
            reader.next_header_skip_blob().unwrap().unwrap();
            reader.next_header_skip_blob().unwrap().unwrap_err()
        };
        for (name, err) in [
            ("shape 3", shape3),
            ("shape 4 read", shape4_read),
            ("shape 4 skip", shape4_skip),
        ] {
            let text = err.to_string();
            assert!(text.contains("truncated"), "{name}: {text}");
            assert!(
                !text.contains("offset") && !text.contains("at byte"),
                "{name}: an unknown position must not be named: {text}"
            );
            assert_eq!(err.byte_offset(), None, "{name}");
            assert_eq!(err.blob_index(), Some(1), "{name}");
        }

        // The same cut through a positioned reader is located at the frame
        // and names the declared payload extent.
        let mut reader = BlobReader::new_seekable(Cursor::new(payload_cut)).unwrap();
        reader.next().unwrap().unwrap();
        let err = reader.next().unwrap().unwrap_err();
        let payload_start = frame + 4 + header_len;
        assert_eq!(err.byte_offset(), Some(ByteOffset(frame as u64)));
        assert!(
            err.to_string()
                .contains(&format!("at bytes [{payload_start}, ")),
            "{err}"
        );
    }

    /// `new_named` gives a caller-built reader the provenance of
    /// `from_path`: the file and the frame's byte offset, counted from 0.
    #[test]
    fn a_named_reader_locates_its_errors_in_the_named_file() {
        let pbf = one_block_pbf();
        let frame = usize::try_from(second_frame_start(&pbf)).unwrap();
        let cut = &pbf[..pbf.len() - 1];
        let path = std::path::Path::new("named.osm.pbf");
        let mut reader = BlobReader::new_named(Cursor::new(cut), path);
        assert_eq!(
            reader.next().unwrap().unwrap().offset(),
            Some(ByteOffset(0))
        );
        let err = reader.next().unwrap().unwrap_err();
        assert_eq!(err.source_path(), Some(path));
        assert_eq!(err.blob_index(), Some(1));
        assert_eq!(err.byte_offset(), Some(ByteOffset(frame as u64)));
        assert!(frame < cut.len(), "the cut lands in the second frame");
    }

    /// A failed absolute seek reports its target even on a reader with no
    /// path, and asking for a blob where the stream holds none names the
    /// requested position.
    #[test]
    fn seek_failures_and_missing_blobs_keep_their_offset() {
        let mut reader = BlobReader::new_seekable(Failing {
            data: Vec::new(),
            pos: 0,
            fail_at: 0,
        })
        .unwrap();
        let err = reader.seek(ByteOffset(7)).unwrap_err();
        assert_eq!(err.byte_offset(), Some(ByteOffset(7)));
        assert_eq!(err.source_path(), None);

        let pbf = one_block_pbf();
        let end = pbf.len() as u64;
        let mut reader = BlobReader::new_seekable(Cursor::new(pbf)).unwrap();
        let err = reader.blob_from_offset(ByteOffset(end)).unwrap_err();
        assert!(err.to_string().contains("no blob"), "{err}");
        assert_eq!(err.byte_offset(), Some(ByteOffset(end)));

        // After a failed read, a valid frame at an explicit offset is still
        // read, not reported as missing at that offset.
        let pbf = one_block_pbf();
        let mut reader = BlobReader::new_seekable(Cursor::new(&pbf[..pbf.len() - 1])).unwrap();
        reader.next().unwrap().unwrap();
        crate::test_support::assert_err_kind!(
            reader.next().unwrap(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof
        );
        let header = reader.blob_from_offset(ByteOffset(0)).unwrap();
        assert_eq!(header.get_type(), BlobType::OsmHeader);
    }

    /// After a failed seek the reader's position is unknown, so it reads on
    /// as a positionless one: it names no offset and no blob, and cannot
    /// certify that a header it meets leads the stream. The stream here is
    /// still at 0 underneath, which the reader has no way to know.
    #[test]
    fn a_failed_seek_leaves_a_reader_that_claims_no_position() {
        let pbf = one_block_pbf();
        let fail_at = pbf.len() + 1;
        let mut reader = BlobReader::new_seekable(Failing {
            data: pbf,
            pos: 0,
            fail_at,
        })
        .unwrap();
        crate::test_support::assert_err_kind!(
            reader.seek(ByteOffset(0)),
            crate::ErrorKind::Io(e) if e.raw_os_error() == Some(libc::ESPIPE)
        );
        let err = reader.next().unwrap().unwrap_err();
        assert!(err.to_string().contains("a second OSMHeader blob"), "{err}");
        assert_eq!(err.byte_offset(), None);
        assert_eq!(err.blob_index(), None);
    }

    #[test]
    fn test_get_type() {
        let pairs: &[(BlobKind, BlobType<'_>)] = &[
            (BlobKind::Unknown(String::new()), BlobType::Unknown("")),
            (
                BlobKind::Unknown("abc".to_string()),
                BlobType::Unknown("abc"),
            ),
            (BlobKind::OsmHeader, BlobType::OsmHeader),
            (BlobKind::OsmData, BlobType::OsmData),
        ];

        for (kind, expected_type) in pairs {
            let ff_header = WireBlobHeader {
                blob_type: kind.clone(),
                datasize: crate::read::blob_wire::DataSize::for_tests(1),
                indexdata: None,
                indexdata_present: false,
                unrecognised_indexdata_len: None,
                tagdata: None,
                tagdata_present: false,
                waymembers: None,
            };
            let ff_blob = WireBlob {
                data: None,
                raw_size: None,
            };

            let blob = Blob::new(ff_header, ff_blob, None);
            assert_eq!(blob.get_type(), *expected_type);
        }
    }

    #[test]
    fn retained_len_charges_full_body_not_just_compression_field() {
        // The selected compression field is one byte, but the declared datasize
        // (the parent body allocation those Bytes slices keep alive) is large.
        // Budget accounting must charge the full body: otherwise a one-byte data
        // field beside a large unknown field is wildly under-charged and
        // file-sized memory can accumulate under the in-flight cap.
        let header = WireBlobHeader {
            blob_type: BlobKind::OsmData,
            datasize: crate::read::blob_wire::DataSize::for_tests(1_000_000),
            indexdata: None,
            indexdata_present: false,
            unrecognised_indexdata_len: None,
            tagdata: None,
            tagdata_present: false,
            waymembers: None,
        };
        let wire = WireBlob {
            data: Some(BlobData::Raw(Bytes::from_static(&[0u8]))),
            raw_size: None,
        };
        let blob = Blob::new(header, wire, None);
        assert_eq!(blob.retained_len(), 1_000_000);
    }

    fn blob_with_waymembers(waymembers: Option<Vec<u8>>) -> Blob {
        let header = WireBlobHeader {
            blob_type: BlobKind::OsmData,
            datasize: crate::read::blob_wire::DataSize::for_tests(1),
            indexdata: None,
            indexdata_present: false,
            unrecognised_indexdata_len: None,
            tagdata: None,
            tagdata_present: false,
            waymembers: waymembers.map(Vec::into_boxed_slice),
        };
        let blob = WireBlob {
            data: None,
            raw_size: None,
        };
        Blob::new(header, blob, None)
    }

    #[test]
    fn way_members_strips_preamble_and_reports_count() {
        // version 1, count 9, ceil(9/8) = 2 bitmap bytes.
        let blob = blob_with_waymembers(Some(vec![0x01, 9, 0xA5, 0x01]));
        assert_eq!(blob.way_members(), Some([0xA5u8, 0x01].as_slice()));
        assert_eq!(blob.way_member_count(), Some(9));
    }

    #[test]
    fn way_members_handles_multibyte_count() {
        // count 200 -> varint [0xC8, 0x01]; ceil(200/8) = 25 bitmap bytes.
        let mut payload = vec![0u8; 3 + 25];
        payload[0] = 0x01;
        payload[1] = 0xC8;
        payload[2] = 0x01;
        let blob = blob_with_waymembers(Some(payload));
        assert_eq!(blob.way_member_count(), Some(200));
        assert_eq!(blob.way_members().map(<[u8]>::len), Some(25));
    }

    #[test]
    fn way_members_rejects_malformed() {
        // Absent field.
        assert_eq!(blob_with_waymembers(None).way_members(), None);
        assert_eq!(blob_with_waymembers(None).way_member_count(), None);
        // Wrong version byte.
        assert_eq!(
            blob_with_waymembers(Some(vec![0x02, 1, 0x00])).way_members(),
            None
        );
        // Bitmap shorter than ceil(count/8): count 9 needs 2 bytes, 1 supplied.
        assert_eq!(
            blob_with_waymembers(Some(vec![0x01, 9, 0x00])).way_members(),
            None
        );
        // Bitmap longer than ceil(count/8): count 1 needs 1 byte, 2 supplied.
        assert_eq!(
            blob_with_waymembers(Some(vec![0x01, 1, 0x00, 0x00])).way_members(),
            None
        );
        // Truncated count varint (continuation bit set with no following byte).
        assert_eq!(
            blob_with_waymembers(Some(vec![0x01, 0x80])).way_members(),
            None
        );
        // A count of 2^32 + 1, whose fifth varint byte carries bits past 32:
        // a parser that drops them reads 1 and accepts the one-byte bitmap.
        let overflow = blob_with_waymembers(Some(vec![0x01, 0x81, 0x80, 0x80, 0x80, 0x10, 0x01]));
        assert_eq!(overflow.way_members(), None);
        crate::test_support::assert_err_kind!(
            overflow.way_members_checked(),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("does not fit 32 bits")
        );
        // The checked parser tells absent from malformed.
        assert!(matches!(
            blob_with_waymembers(None).way_members_checked(),
            Ok(None)
        ));
        crate::test_support::assert_err_kind!(
            blob_with_waymembers(Some(vec![0x02, 1, 0x00])).way_members_checked(),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("version 2, not 1")
        );
        assert!(matches!(
            blob_with_waymembers(Some(vec![0x01, 9, 0xFF, 0x01])).way_members_checked(),
            Ok(Some((9, [0xFF, 0x01])))
        ));
    }

    /// D8 count-gap fixture: a hand-built blob whose field-5 preamble declares
    /// a `way_count` differing from the blob's actual decoded Way count *within
    /// one bitmap byte* (encoded 7, actual 8; `ceil(7/8) == ceil(8/8) == 1`).
    /// The producer always keeps encoded == actual, so this class of gap can
    /// only be built by hand. It is invisible through `way_members().len()`
    /// alone (both round to a 1-byte bitmap); only `way_member_count()` exposes
    /// it, which is why that accessor is on the public surface - the enriched
    /// -file consumer compares the encoded count against the blob's real Way
    /// count and hard-errors on a mismatch.
    #[test]
    fn way_member_count_exposes_within_byte_gap_vs_decoded_ways() {
        use crate::block_builder::{BlockBuilder, HeaderBuilder};
        use crate::writer::{Compression, PbfWriter};

        let mut bb = BlockBuilder::new();
        for id in 1_i64..=8 {
            bb.add_way(
                id,
                std::iter::empty::<(&str, &str)>(),
                &[id * 10, id * 10 + 1],
                None,
            );
        }
        let mut owned = bb.take_owned().expect("encode").expect("nonempty block");

        // Preamble: version 1, way_count 7 (one short of the 8 real ways), one
        // bitmap byte. ceil(7/8) == ceil(8/8) == 1, so the gap stays within the
        // single bitmap byte and cannot be seen from the bitmap length.
        let field5 = [0x01_u8, 7, 0x00];

        let header = HeaderBuilder::new().sorted().build().expect("build header");
        let mut buf: Vec<u8> = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut buf, Compression::default());
            writer.write_header(&header).expect("write header");
            owned.tagdata = None;
            owned.way_members = Some(field5.to_vec());
            writer
                .write_primitive_block_owned(owned)
                .expect("write block");
            writer.flush().expect("flush");
        }

        let mut reader = BlobReader::new(Cursor::new(buf));
        reader.set_parse_waymembers(true);
        reader.next().expect("header blob").expect("read header");
        let data = reader.next().expect("data blob").expect("read data");

        assert_eq!(data.way_member_count(), Some(7), "encoded count preserved");
        assert_eq!(
            data.way_members().map(<[u8]>::len),
            Some(1),
            "the gap is invisible through the bitmap length",
        );
        let actual_ways = match data.decode().expect("decode") {
            BlobDecode::OsmData(block) => block
                .elements()
                .filter(|e| matches!(e, crate::Element::Way(_)))
                .count(),
            other => panic!("expected OsmData, got {other:?}"),
        };
        assert_eq!(actual_ways, 8, "blob really carries 8 ways");
        assert_ne!(
            u32::try_from(actual_ways).expect("fits"),
            data.way_member_count().expect("count"),
            "the encoded-vs-actual count gap is detectable via way_member_count()",
        );
    }

    /// A file of a header and `frames` small node frames, each well under the
    /// window threshold, and every frame's offset (its own walk, by the
    /// stream).
    fn small_frames(path: &Path, frames: i64) -> Vec<u64> {
        use crate::block_builder::{BlockBuilder, HeaderBuilder};
        use crate::writer::{Compression, PbfWriter};
        let file = std::fs::File::create(path).expect("create");
        let mut writer = PbfWriter::new(file, Compression::default());
        let header = HeaderBuilder::new().build().expect("build header");
        writer.write_header(&header).expect("write header");
        let mut bb = BlockBuilder::new();
        for id in 0..frames {
            bb.add_node(id + 1, 550_000_000, 120_000_000, [("k", "v")], None);
            let block = bb.take().expect("take").expect("block");
            writer.write_primitive_block(block).expect("write block");
        }
        writer.flush().expect("flush");
        drop(writer);
        let stream = BufReader::new(std::fs::File::open(path).expect("open"));
        let mut reader = BlobReader::new_seekable(stream).expect("stream");
        let mut offsets = Vec::new();
        while let Some(next) = reader.next_header_skip_blob() {
            offsets.push(next.expect("frame").1.expect("offset").0);
        }
        offsets
    }

    /// Through the public open and the frame walk's completion hook, a
    /// header walk of small frames reaches windows: no window before the
    /// streak of dense refills after the first data frame, then windows. The
    /// OSMHeader is no sample, so the refill after it alone probes. Each
    /// kept or skipped frame counts the same: iteration reaches windows too.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn small_frames_reach_windows_through_the_frame_walk() {
        use crate::tunables::{HEADER_PROBE_SIZE, HEADER_WINDOW_STREAK};
        use std::sync::atomic::Ordering::Relaxed;
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("small.osm.pbf");
        // Enough frames that refills continue past the streak: each window
        // after it covers many of them, so the walk must reach one before
        // its first window can hold the rest of the file.
        let offsets = small_frames(&path, 400);
        let size = std::fs::metadata(&path).expect("size").len();
        for skip in [true, false] {
            let invocation = crate::host::Invocation::new();
            let faults = invocation.faults();
            faults.record_positional_probes.store(true, Relaxed);
            let mut reader = SeekableBlobReader::open_in(
                crate::read::input::InputSource::Path(&path),
                &invocation,
            )
            .expect("open");
            let walked: Vec<u64> = if skip {
                std::iter::from_fn(|| reader.next_header_skip_blob())
                    .map(|next| next.expect("frame").1.expect("offset").0)
                    .collect()
            } else {
                reader
                    .by_ref()
                    .map(|blob| blob.expect("frame").offset().expect("offset").0)
                    .collect()
            };
            assert_eq!(walked, offsets, "skip {skip}");
            let probes = faults.positional_probes.lock().expect("probes").clone();
            let first_window = probes
                .iter()
                .position(|&(_, len)| len > HEADER_PROBE_SIZE)
                .unwrap_or_else(|| panic!("skip {skip}: no window in {probes:?}"));
            // The header's refill and the first data frame's probe, then the
            // streak's probes; the streak's last refill is the window.
            assert!(
                first_window >= HEADER_WINDOW_STREAK as usize,
                "skip {skip}: a window before the streak: {probes:?}"
            );
            assert!(
                probes[..first_window]
                    .iter()
                    .all(|&(_, len)| len <= HEADER_PROBE_SIZE),
                "skip {skip}: {probes:?}"
            );
            let (at, len) = probes[first_window];
            assert_eq!(
                len,
                usize::try_from(size - at)
                    .expect("len")
                    .min(crate::tunables::HEADER_WINDOW_SIZE)
            );
        }
    }

    /// A window that fails, over bytes the walk skips, is retried for
    /// exactly what the walk needs, and the walk completes: a fault in
    /// skipped payload bytes never fails it.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_failed_window_is_retried_exactly_and_the_walk_completes() {
        use crate::tunables::HEADER_PROBE_SIZE;
        use std::sync::atomic::Ordering::Relaxed;
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("small.osm.pbf");
        let offsets = small_frames(&path, 400);
        for short in [false, true] {
            let invocation = crate::host::Invocation::new();
            let faults = invocation.faults();
            faults.record_positional_probes.store(true, Relaxed);
            faults
                .positional_wide_probes_to_fail
                .store(u64::MAX, Relaxed);
            faults
                .positional_wide_probe_fails_short
                .store(short, Relaxed);
            let mut reader = SeekableBlobReader::open_in(
                crate::read::input::InputSource::Path(&path),
                &invocation,
            )
            .expect("open");
            let walked: Vec<_> = std::iter::from_fn(|| reader.next_header_skip_blob())
                .map(|next| next.expect("frame").1.expect("offset").0)
                .collect();
            assert_eq!(walked, offsets, "short {short}");
            let failed = faults
                .positional_wide_probes_failed
                .lock()
                .expect("failed")
                .clone();
            let windows = faults
                .positional_probes
                .lock()
                .expect("probes")
                .iter()
                .filter(|&&(_, len)| len > HEADER_PROBE_SIZE)
                .count();
            assert!(windows > 0, "short {short}: the walk asked for windows");
            assert!(!failed.is_empty(), "short {short}: windows failed");
            assert_eq!(
                *faults.positional_probe_retries.lock().expect("retries"),
                failed,
                "short {short}: each retry reads exactly the needed bytes where it failed"
            );
        }
    }

    /// A FIFO renamed over the input after it was pinned is never read from:
    /// a second reader opened from the same pin reads the pinned file through
    /// `/proc/self/fd`, and where the pin reopens the path (no procfs, forced
    /// here) the FIFO is refused as a replaced input.
    #[cfg(all(pbfhogg_test_hooks, target_os = "linux"))]
    #[test]
    fn a_fifo_swapped_over_a_pinned_input_is_not_read() {
        use crate::read::input::{InputSource, PinnedInput};
        for force_path in [false, true] {
            let dir = pbfhogg_test_scratch::scratch();
            let path = dir.path().join("in.osm.pbf");
            let offsets = small_frames(&path, 3);
            let fifo = dir.path().join("fifo");
            let c_fifo =
                std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).expect("fifo path");
            // SAFETY: a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo");

            let invocation = crate::host::Invocation::new();
            let faults = invocation.faults();
            faults
                .force_pin_path_reopen
                .store(force_path, std::sync::atomic::Ordering::Relaxed);
            let pin = PinnedInput::pin_in(&path, &invocation).expect("pin");
            if !force_path && !pin.reopens_through_procfs() {
                crate::test_support::skip("procfs cannot reopen the pinned file here.");
                continue;
            }
            // The FIFO is renamed over the input once the first open has
            // returned its verified descriptor.
            faults.arm_input_replacement(&path, &fifo, 1);
            let source = InputSource::Pinned(&pin);
            let first = SeekableBlobReader::open_in(source, &invocation).expect("first open");
            let replaced = faults.input_replacement().expect("armed");
            assert_eq!(replaced.verified, 1, "force_path {force_path}");
            let kind = std::fs::symlink_metadata(&path).expect("stat").file_type();
            assert!(
                std::os::unix::fs::FileTypeExt::is_fifo(&kind),
                "the path names the FIFO now"
            );
            drop(first);

            let second = SeekableBlobReader::open_in(source, &invocation);
            if force_path {
                let err = second.expect_err("the FIFO is refused");
                assert!(
                    matches!(err.kind(), ErrorKind::InputReplaced),
                    "a replaced input: {err}"
                );
            } else {
                let mut reader = second.expect("the pinned file is opened");
                let walked: Vec<u64> = std::iter::from_fn(|| reader.next_header_skip_blob())
                    .map(|next| next.expect("frame").1.expect("offset").0)
                    .collect();
                assert_eq!(walked, offsets, "the pinned file is read");
            }
        }
    }

    /// While a reader opened under a host lives, a seal reports it as one
    /// outstanding session, not a permit nobody owns; once it drops, the
    /// invocation seals.
    #[test]
    fn a_live_seekable_reader_is_an_outstanding_session() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("in.osm.pbf");
        small_frames(&path, 3);
        let host = crate::host::Host::for_tests();
        let mut reader = SeekableBlobReader::open_with(&path, &host).expect("open");
        while reader.next_header_skip_blob().is_some() {}
        match host.invocation.seal() {
            crate::host::SealOutcome::Outstanding(census) => {
                assert_eq!(census.session, 1, "{census:?}");
            }
            other => panic!("a live reader is outstanding: {other:?}"),
        }
        drop(reader);
        assert!(
            matches!(host.invocation.seal(), crate::host::SealOutcome::Sealed(_)),
            "the invocation seals once the reader is gone"
        );

        let invocation = crate::host::Invocation::new();
        let reader =
            SeekableBlobReader::open_in(crate::read::input::InputSource::Path(&path), &invocation)
                .expect("open");
        assert!(matches!(
            invocation.seal(),
            crate::host::SealOutcome::Outstanding(census) if census.session == 1
        ));
        drop(reader);
        assert!(matches!(
            invocation.seal(),
            crate::host::SealOutcome::Sealed(_)
        ));
    }

    /// The reader moves to another thread and is shared by reference, in
    /// every build: each feature sweep compiles this.
    #[test]
    fn the_seekable_reader_is_send_and_sync() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<SeekableBlobReader>();
    }

    /// At the frame layer: a refused seek keeps a header's pending payload,
    /// which the walk then passes as before; an accepted one drops it, and
    /// the walk reads the frame at the target.
    #[test]
    fn a_seek_keeps_or_drops_the_pending_frame_as_it_is_refused_or_taken() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("pending.osm.pbf");
        small_frames(&path, 3);
        let mut reader = SeekableBlobReader::open(&path).expect("open");
        let frames = &mut reader.inner.frames;

        frames.next_header().expect("header").expect("frame");
        let payload = frames.source_position().expect("in the mode");
        let refused = frames.seek_positional(SeekFrom::End(i64::MIN)).unwrap_err();
        assert!(
            matches!(refused.kind(), ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{refused}"
        );
        assert_eq!(frames.source_position(), Some(payload));
        frames
            .skip_payload()
            .expect("the pending payload is still owed");
        let second = frames.source_position().expect("in the mode");

        frames.next_header().expect("header").expect("frame");
        frames.seek_positional(SeekFrom::Start(0)).expect("seek");
        let skipped = frames.skip_payload().unwrap_err();
        assert!(
            matches!(skipped.kind(), ErrorKind::Internal { .. }),
            "no frame is pending after a seek: {skipped}"
        );
        frames
            .seek_positional(SeekFrom::Start(second))
            .expect("seek");
        let header = frames.next_header().expect("header").expect("frame");
        assert_eq!(header.id.start, Some(second));
    }
}

// Every truncation shape and frame guard through every frame decoder
// (`BlobReader` read and skip, the raw-frame helpers, `HeaderWalker`).
#[cfg(test)]
#[path = "frame_conformance_tests.rs"]
mod frame_conformance_tests;
