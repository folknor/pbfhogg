//! `cat --reindex`: rewrite every data blob's indexdata and tagdata from its
//! payload, losslessly.
//!
//! The repair for a file whose blob indexdata is false. Plain `cat` passes an
//! indexed blob through with its claim, and `--clean` re-encodes every block,
//! normalising what it decodes and stripping an attribute, so neither repairs
//! a false claim without changing anything else. This does: each OSMData
//! blob's compressed payload is copied byte for byte, and its `BlobHeader`
//! keeps every field (the `WayMembers-v1` payload in field 5 and unknown
//! fields included) except `indexdata` (field 2) and `tagdata` (field 4),
//! every occurrence of which is removed and replaced by one scanned from the
//! payload. The OSMHeader's `HeaderBlock` is carried through unchanged (its
//! frame is written afresh by the output writer, under the run's
//! compression), and every other blob is copied as it is.
//!
//! A block no single index can describe (no elements, a group carrying more
//! than one element field, or kinds mixed across groups) is refused: giving
//! it no indexdata would leave a partially indexed file, which most commands
//! refuse, and re-encoding it, as plain `cat` does, is not lossless.

use crate::blob::{BlobKind, decompress_blob_raw, decompress_blob_raw_into};
use crate::error::{Error, Result};
use crate::file_reader::FileReader;
use crate::read::frame::{Frames, RawBlobFrame};
use crate::read::input::InputSource;
use crate::read::wire_schema::BlobHeaderField;
use crate::write::OutputBackend;
use crate::write::metrics::WriterMetrics;
use crate::writer::Compression;

/// Options of [`reindex`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ReindexOptions {
    /// Compression of the blob that holds the header, which is the only one
    /// encoded. The others keep the compression they have.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Read the input with `O_DIRECT`. Needs the `linux-direct-io` feature.
    /// This covers every read.
    pub direct_reads: bool,
}

/// What [`reindex`] changed. A blob can count as changed in both ways. That
/// something changed does not mean that it was wrong: it can have been missing.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReindexStats {
    /// Blobs of elements written, all with new indexdata.
    pub blobs_written: u64,
    /// Those of them whose indexdata was missing or unreadable, or said
    /// something else. An older version of it that says the same does not
    /// count.
    pub indexdata_changed: u64,
    /// Those of them whose stored list of tag keys changed: it was added,
    /// replaced, or removed because the new one does not fit. One that was
    /// there more than once counts too.
    // Compared as serialized. The encoding is canonical, so equal bytes are
    // equal sets.
    pub tag_keys_changed: u64,
}

impl ReindexStats {
    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        writeln!(
            w,
            "Reindexed {} blobs; indexdata changed in {}, tagdata changed in {}",
            self.blobs_written, self.indexdata_changed, self.tag_keys_changed
        )
    }
}

/// Write a PBF anew with indexdata and lists of tag keys that are right.
///
/// pbfhogg stores both with the blobs it writes, and most operations trust them.
/// Use this for a file where they are wrong, or may be. A file that merely has
/// none is served by [`concatenate`](crate::transform::concatenate) as well,
/// which is faster if some blobs have indexdata, and takes blobs that this
/// refuses.
///
/// Every blob of elements is decompressed and searched for its kinds, IDs,
/// locations and tag keys. Not everything in it is checked. Nothing else
/// changes:
///
/// - The elements are not encoded anew. Their data is copied as it is,
///   compression included, and what else is stored beside it is kept.
/// - The header says what it said, about the program that wrote the file too.
///   Only the blob around it is new.
/// - Blobs that hold something other than a header or elements are copied.
///
/// # Input
///
/// The input can be in any order, and the output keeps it. It is read once, from
/// front to back, so it can be a pipe. It is read ahead of what has been
/// written; after an error, the run can wait for a pipe's writer to write
/// again or to close it.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::transform#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`NotIndexable`](crate::ErrorKind::NotIndexable): a blob is one that
///   [indexdata cannot describe](crate::transform#indexdata).
///   [`concatenate`](crate::transform::concatenate) encodes such a blob anew,
///   or leaves it out if it is empty, provided that it has no indexdata, and
///   that no way in it would lose what the header declares.
///   [`sort`](crate::transform::sort) with `distrust_blob_indexes` does so in
///   any case, and puts the file in order.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): this build lacks
///   the feature that the output backend needs.
/// - [`BlobTooLarge`](crate::ErrorKind::BlobTooLarge): what is stored beside a
///   blob leaves no room for the indexdata, even without a list of tag keys.
///
/// # Example
///
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::transform::{ReindexOptions, reindex};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = reindex(
///     Path::new("suspect.osm.pbf"),
///     Output::new(Path::new("sound.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &ReindexOptions::default(),
///     host,
/// )?;
/// println!("{} blobs have new indexdata", stats.indexdata_changed);
/// # Ok(())
/// # }
/// ```
pub fn reindex<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    options: &ReindexOptions,
    host: &crate::host::Host,
) -> Result<ReindexStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let stats = reindex_to(input.into(), &output, options, host)?;
    output.publish_with(stats)
}

fn reindex_to(
    source: InputSource<'_>,
    output: &crate::output::BoundOutput,
    options: &ReindexOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ReindexStats> {
    let path = source.path();
    let mut frames = Frames::of_file_input(
        FileReader::open_in(source, options.direct_reads, &host.invocation)?,
        path,
        host,
    );
    // The remedy for a file whose indexdata cannot be believed, a partially
    // indexed one included: every blob is rescanned whatever it carries.
    frames.accept_partial_index();

    let header = frames
        .next_raw()?
        .ok_or_else(|| crate::error::new_missing_header(path))?;
    if !matches!(header.blob_type, BlobKind::OsmHeader) {
        return Err(crate::error::new_missing_header(path));
    }
    let mut header_block = Vec::new();
    decompress_blob_raw_into(header.blob_bytes(), &mut header_block)
        .map_err(|e| frames.locate(header.id, e))?;
    // The header is forwarded, but the indexes are derived from payloads it
    // may declare unreadable: an unsupported required feature is refused.
    crate::read::blob::admit_header_bytes(&header_block)
        .map_err(|e| frames.locate(header.id, e))?;
    let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
        output,
        options.compression,
        &header_block,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    // The walk stays one sequential read on this thread; every later frame
    // is a frame-pool task (a data blob's decompression, scan and reframe on
    // a worker, any other frame passed through as it is), and the frames are
    // written here in input order.
    let mut stats = ReindexStats::default();
    crate::read::frame_pool::map_frames_ordered(
        &mut frames,
        host,
        Some,
        || ReindexScratch {
            payload: Vec::new(),
            header_buf: Vec::new(),
        },
        |scratch: &mut ReindexScratch, mut frame: RawBlobFrame| {
            if !matches!(frame.blob_type, BlobKind::OsmData) {
                return Ok(Reframed {
                    bytes: std::mem::take(&mut frame.frame_bytes),
                    data: None,
                });
            }
            let (bytes, changed) =
                reindex_frame(&frame, scratch, &host.invocation.metrics().writer)?;
            Ok(Reframed {
                bytes,
                data: Some(changed),
            })
        },
        |reframed: Reframed| {
            writer.write_raw_owned(reframed.bytes)?;
            if let Some(changed) = reframed.data {
                stats.blobs_written += 1;
                stats.indexdata_changed += u64::from(changed.indexdata);
                stats.tag_keys_changed += u64::from(changed.tagdata);
            }
            Ok(())
        },
    )?;
    writer.flush()?;
    Ok(stats)
}

/// One frame-pool worker's scratch.
struct ReindexScratch {
    payload: Vec<u8>,
    header_buf: Vec<u8>,
}

/// One frame ready to write: its bytes, and for a data blob what changed.
struct Reframed {
    bytes: Vec<u8>,
    data: Option<Changed>,
}

/// Which of a data blob's two claims the rewrite changed; see
/// [`ReindexStats`] for what each means.
#[derive(Clone, Copy)]
struct Changed {
    indexdata: bool,
    tagdata: bool,
}

/// The reframed bytes of one OSMData frame and what the rewrite changed.
fn reindex_frame(
    frame: &RawBlobFrame,
    scratch: &mut ReindexScratch,
    metrics: &WriterMetrics,
) -> Result<(Vec<u8>, Changed)> {
    let decoded = decompress_blob_raw(frame.blob_bytes(), &mut scratch.payload)?;
    let (index, tags) = crate::blob_meta::scan_block_ids_and_tags(decoded.as_bytes())?;
    let Some(index) = index else {
        return Err(crate::error::new_not_indexable(
            "so it cannot be reindexed without re-encoding it",
        ));
    };
    let tagdata = tags
        .as_ref()
        .and_then(crate::blob_meta::TagIndex::serialize);
    let (out, tagdata_kept) = reframe_preserving(
        frame.header_bytes(),
        frame.blob_bytes(),
        &index.serialize(),
        tagdata.as_deref(),
        &mut scratch.header_buf,
        metrics,
    )?;
    let written_tagdata = tagdata.as_deref().filter(|_| tagdata_kept);
    // `tagdata` is `None` with `tagdata_present` set when the input repeated
    // the field: the rewrite leaves one occurrence or none, a change either
    // way.
    let repeated_tagdata = frame.tagdata_present && frame.tagdata.is_none();
    let changed = Changed {
        indexdata: frame.index() != Some(index),
        tagdata: written_tagdata != frame.tagdata.as_deref() || repeated_tagdata,
    };
    Ok((out, changed))
}

/// The frame `[4-byte length][BlobHeader][Blob]` of a blob whose header
/// `header` keeps every field but `indexdata` and `tagdata`, which become
/// `index` and `tagdata`, over the unchanged `blob` bytes. The way-members
/// field and any field this build does not know survive, so a reindexed
/// blob loses nothing its payload still supports. Over the header-size limit
/// the tag index is dropped first, as the writer drops it; still over, the
/// blob is refused rather than stripped of a preserved field. Returns the
/// frame and whether `tagdata` went into it; one dropped is counted in
/// `metrics`, as the writer counts its own. `header_buf` is scratch.
///
/// The one way that `cat`, `cat --repair`, `cat --reindex` and the merge engine
/// give a blob they copy new indexdata.
pub(crate) fn reframe_preserving(
    header: &[u8],
    blob: &[u8],
    index: &[u8],
    tagdata: Option<&[u8]>,
    header_buf: &mut Vec<u8>,
    metrics: &WriterMetrics,
) -> Result<(Vec<u8>, bool)> {
    reframe_with(header, blob, index, tagdata, None, header_buf, metrics)
}

/// [`reframe_preserving`] over a new `blob`, which replaces the frame's
/// payload: `datasize` (field 3) is replaced by the new body's length as
/// well, every other header field kept. `cat --repair`'s rewritten blobs
/// are framed this way (`commands/cat/repair.rs`).
pub(crate) fn reframe_replacing_body(
    header: &[u8],
    blob: &[u8],
    index: &[u8],
    tagdata: Option<&[u8]>,
    header_buf: &mut Vec<u8>,
    metrics: &WriterMetrics,
) -> Result<(Vec<u8>, bool)> {
    let datasize = i32::try_from(blob.len())
        .map_err(|_| Error::internal("a framed blob body fits the datasize field"))?;
    reframe_with(
        header,
        blob,
        index,
        tagdata,
        Some(datasize),
        header_buf,
        metrics,
    )
}

/// The two reframes: `datasize` is `None` to keep the header's own.
fn reframe_with(
    header: &[u8],
    blob: &[u8],
    index: &[u8],
    tagdata: Option<&[u8]>,
    datasize: Option<i32>,
    header_buf: &mut Vec<u8>,
    metrics: &WriterMetrics,
) -> Result<(Vec<u8>, bool)> {
    let mut rebuilt = rebuild_header(header, index, tagdata, datasize, header_buf)?;
    let tagdata_kept = rebuilt && tagdata.is_some();
    if !rebuilt {
        // A blob without tagdata claims no key set.
        rebuilt = rebuild_header(header, index, None, datasize, header_buf)?;
    }
    if !rebuilt {
        return Err(crate::error::new_blob_too_large(
            crate::OversizePart::Header,
            header_buf.len() as u64,
            crate::blob::MAX_BLOB_HEADER_SIZE,
        ));
    }
    if tagdata.is_some() && !tagdata_kept {
        metrics
            .tagdata_dropped_oversize
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let header_len = u32::try_from(header_buf.len())
        .map_err(|_| Error::internal("a rebuilt BlobHeader fits the size limit"))?;
    let mut out = Vec::with_capacity(4 + header_buf.len() + blob.len());
    out.extend_from_slice(&header_len.to_be_bytes());
    out.extend_from_slice(header_buf);
    out.extend_from_slice(blob);
    Ok((out, tagdata_kept))
}

/// `header` with every `indexdata` and `tagdata` field replaced by `index`
/// and `tagdata`, and with `datasize` replaced too when one is given, into
/// `out`. `false` when the result reaches the header-size limit.
fn rebuild_header(
    header: &[u8],
    index: &[u8],
    tagdata: Option<&[u8]>,
    datasize: Option<i32>,
    out: &mut Vec<u8>,
) -> Result<bool> {
    out.clear();
    let strip: &[BlobHeaderField] = if datasize.is_some() {
        &[
            BlobHeaderField::Indexdata,
            BlobHeaderField::Tagdata,
            BlobHeaderField::Datasize,
        ]
    } else {
        &[BlobHeaderField::Indexdata, BlobHeaderField::Tagdata]
    };
    crate::writer::strip_blob_header_fields(header, strip, out)?;
    if let Some(datasize) = datasize {
        protohoggr::encode_tag(
            out,
            crate::read::wire_schema::blob_header::DATASIZE,
            protohoggr::WIRE_VARINT,
        );
        protohoggr::encode_varint(out, u64::from(datasize.unsigned_abs()));
    }
    protohoggr::encode_bytes_field(out, crate::read::wire_schema::blob_header::INDEXDATA, index);
    if let Some(tagdata) = tagdata {
        protohoggr::encode_bytes_field(
            out,
            crate::read::wire_schema::blob_header::TAGDATA,
            tagdata,
        );
    }
    Ok((out.len() as u64) < crate::blob::MAX_BLOB_HEADER_SIZE)
}
