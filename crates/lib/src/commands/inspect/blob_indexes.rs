//! Summarize what the blobs of a PBF claim about themselves, without decoding
//! them: [`summarize_blob_indexes`] and the types of its answer.

use super::summary::{BlobOrder, BlobRunKind};
use super::types::{ClaimedIds, OrderBuilder};
use crate::blob::{BlobKind, decode_blob_to_headerblock};
use crate::blob_meta::BlobIndex;
use crate::error::Result;
use crate::read::header_walker::HeaderWalker;
use crate::read::input::{InputSource, PinnedInput};
use crate::{ElementKind, HeaderBlock};

/// Options of [`summarize_blob_indexes`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SummarizeBlobIndexesOptions {
    /// Give the claims of each blob, in [`BlobIndexSummary::blob_list`]. The list
    /// takes memory for every blob with data.
    pub list_blobs: bool,
    /// Reads no element data, and the headers of the blobs are read buffered.
    #[doc(hidden)]
    pub direct_reads: bool,
}

/// The IDs that blobs claim to hold, for one kind of element.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimedIdRange {
    /// The lowest ID that a blob claims, as a number.
    pub min: i64,
    /// The highest ID that a blob claims, as a number.
    pub max: i64,
    /// Whether each ID is a higher number than the one before it, as far as the
    /// claims decide that. A blob claims a range and a count, and not in what order
    /// its IDs are. So `None`, not known, is the usual answer for a good file.
    ///
    /// `Some(false)` if by the claims an ID is repeated or not higher than one
    /// before it. `Some(true)` only if no blob claims more than one element. Blobs
    /// that claim none do not matter, and claims that contradict themselves, such as
    /// one element with two IDs, decide nothing.
    pub strictly_ascending: Option<bool>,
}

/// The blobs that claim to hold one kind of element, added up.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobIndexTotals {
    /// How many blobs claim this kind.
    pub blobs: u64,
    /// How many bytes of the file they take, each with its header and the length
    /// before it.
    pub frame_bytes: u64,
    /// How many elements they claim to hold.
    pub elements_claimed: u64,
    /// The IDs they claim. `None` if they claim no elements.
    pub ids_claimed: Option<ClaimedIdRange>,
}

/// What one blob claims.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobIndexEntry {
    /// The place of the blob in the file. The header is number 0.
    pub number: u64,
    /// The kind of element it claims to hold.
    pub kind_claimed: ElementKind,
    /// How many of them it claims to hold.
    pub elements_claimed: u64,
    /// The lowest ID it claims, as a number.
    pub min_id_claimed: i64,
    /// The highest ID it claims, as a number.
    pub max_id_claimed: i64,
    /// How many bytes of the file it takes, with its header and the length
    /// before it.
    pub frame_bytes: u64,
    /// How many of these are the body: the data, usually compressed, and a few
    /// bytes that say how.
    pub body_bytes: u64,
}

/// What [`summarize_blob_indexes`] found: what the blobs of a file claim to hold.
/// Whether they do is not looked at.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct BlobIndexSummary {
    /// The size of the file in bytes.
    pub file_size: u64,
    /// The header of the file.
    pub header: HeaderBlock,
    /// The blobs that claim nodes.
    pub nodes: BlobIndexTotals,
    /// The blobs that claim ways.
    pub ways: BlobIndexTotals,
    /// The blobs that claim relations.
    pub relations: BlobIndexTotals,
    /// How the blobs follow each other by the kinds they claim. A blob claims
    /// one kind, so none is [`Mixed`](BlobRunKind::Mixed), and a blob that claims to hold
    /// no elements still counts as its kind.
    pub order_claimed: BlobOrder,
    /// The claims of every blob with data, in the order of the file. `None`
    /// unless [`list_blobs`](SummarizeBlobIndexesOptions::list_blobs) is on.
    pub blob_list: Option<Vec<BlobIndexEntry>>,
}

impl BlobIndexSummary {
    /// How many blobs with data there are. The header does not count, nor do blobs
    /// of a type that pbfhogg does not know. This is counted, not claimed.
    #[must_use]
    pub fn blobs(&self) -> u64 {
        self.nodes.blobs + self.ways.blobs + self.relations.blobs
    }

    /// How many elements all blobs together claim to hold.
    #[must_use]
    pub fn elements_claimed(&self) -> u64 {
        // The walk refuses claims whose sum does not fit.
        self.nodes.elements_claimed + self.ways.elements_claimed + self.relations.elements_claimed
    }
}

/// Add up what the blobs of a PBF claim in their indexdata: how many elements of
/// each kind, and which IDs.
///
/// This decodes the header of the file and passes over the data in the blobs, so it
/// is much faster than [`summarize`](crate::inspect::summarize), which has to
/// decode everything. In return the numbers are only as good as the file.
/// Nothing compares them with the elements.
/// [`check_blob_indexes`](crate::inspect::check_blob_indexes) does that.
///
/// The result is `None` if there is a blob with data that has no indexdata, or
/// none that pbfhogg can read: what the others claim does not add up to the file.
/// The first such blob ends the search. So `None` tells neither whether others
/// have indexdata, nor whether the rest of the file is sound. A file without any
/// data has no such blob, and its summary has no blobs and no elements.
///
/// # Input
///
/// The input must be a regular file, in any order. The input is pinned for the
/// run: see [`InputSource::pin`](crate::read::input::InputSource::pin). Pin it
/// yourself if you go on to read it another way, as in the example.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not
///   a regular file.
/// - [`InvalidData`](crate::ErrorKind::InvalidData), besides malformed input:
///   the numbers of elements that the blobs claim add up to more than fits into a
///   `u64`. That counts only at the end of the file: where a later blob has no
///   indexdata the result is `None` all the same, and where the file is broken
///   further on, that is the error.
///
/// No blob is decoded but the header, so damage inside one is not noticed.
///
/// # Example
///
/// Get the number of ways, from the claims if every blob has them, and by decoding
/// if not. [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{summarize, summarize_blob_indexes};
/// use pbfhogg::read::input::PinnedInput;
///
/// # fn example(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// // Both calls read this file, or fail if another has taken its place.
/// let input = PinnedInput::pin(Path::new("denmark.osm.pbf"), host)?;
/// match summarize_blob_indexes(&input, &Default::default(), host)? {
///     Some(claims) => println!("{} ways, by the indexdata", claims.ways.elements_claimed),
///     None => {
///         let summary = summarize(&input, &Default::default(), host)?;
///         println!("{} ways", summary.ways);
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn summarize_blob_indexes<'a>(
    input: impl Into<InputSource<'a>>,
    options: &SummarizeBlobIndexesOptions,
    host: &crate::host::Host,
) -> Result<Option<BlobIndexSummary>> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation
        .decided(|| walk_claims(&input.pin(host)?, options, host))
}

/// The claims added up so far.
struct Accum {
    /// Every element claimed, of all kinds. Checked before any other sum, so that
    /// each of them fits too.
    elements: u64,
    nodes: (BlobIndexTotals, ClaimedIds),
    ways: (BlobIndexTotals, ClaimedIds),
    relations: (BlobIndexTotals, ClaimedIds),
    order: OrderBuilder,
    blob_list: Option<Vec<BlobIndexEntry>>,
}

impl Accum {
    fn new(list_blobs: bool) -> Self {
        let kind = || (BlobIndexTotals::default(), ClaimedIds::new());
        Self {
            elements: 0,
            nodes: kind(),
            ways: kind(),
            relations: kind(),
            order: OrderBuilder::default(),
            blob_list: list_blobs.then(Vec::new),
        }
    }

    /// Add one blob, unless the count it claims makes the sum of all overflow.
    fn add(&mut self, number: u64, index: &BlobIndex, frame: u64, body: u64) -> Result<()> {
        self.elements = self.elements.checked_add(index.count).ok_or_else(|| {
            crate::Error::invalid_data(
                "the element counts that the blobs claim in their indexdata add up to more \
                 than 64 bits hold, so at least one of them is false",
            )
        })?;
        let (totals, ids) = match index.kind {
            ElementKind::Node => &mut self.nodes,
            ElementKind::Way => &mut self.ways,
            ElementKind::Relation => &mut self.relations,
        };
        totals.blobs += 1;
        totals.frame_bytes += frame;
        totals.elements_claimed += index.count;
        ids.add_blob(index.min_id, index.max_id, index.count);
        self.order.observe(BlobRunKind::from(index.kind), number);
        if let Some(list) = &mut self.blob_list {
            list.push(BlobIndexEntry {
                number,
                kind_claimed: index.kind,
                elements_claimed: index.count,
                min_id_claimed: index.min_id,
                max_id_claimed: index.max_id,
                frame_bytes: frame,
                body_bytes: body,
            });
        }
        Ok(())
    }
}

/// Walk the frame headers and add up the indexdata. `None` at the first data blob
/// without readable indexdata.
///
/// Uses the shared pread-only `HeaderWalker` primitive, buffered, with header
/// helpers reading the chain ahead of it: headers are read by position and
/// blob data payloads are skipped by advancing the file offset, not pulled
/// through a buffered reader. Avoids the `BufReader::seek_relative`
/// amplification that pulled ~40-50% of file size into the page cache on
/// cold-cache planet runs (21 s / 36 GB read before the migration on a
/// half-cached planet).
///
/// Direct reads are deliberately not used: the buffered walker has read-ahead
/// advice off, and helpers that a direct walker does not have.
///
/// Counts whose sum overflows refuse the file only once the walk has seen that
/// every blob has indexdata. Until then the caller may still get `None` and
/// decode, which does not depend on the counts.
pub(super) fn walk_claims(
    input: &PinnedInput,
    options: &SummarizeBlobIndexesOptions,
    host: &crate::host::Entered<'_>,
) -> Result<Option<BlobIndexSummary>> {
    let path = input.path();
    // This describes the file as it is, so it is exempt from the refusal of a
    // partially indexed one.
    let mut walker = HeaderWalker::open(input, host)?.accepting_partial_index();
    let file_size = walker.file_size();
    let mut file_header = None;
    let mut accum = Accum::new(options.list_blobs);
    let mut overflow = None;

    let complete = walker.with_header_helpers(&host.invocation, |walker| -> Result<bool> {
        while let Some(header) = walker.next_header()? {
            // The walker refuses a second OsmHeader but not a missing first
            // one; this scan is the file's only reader, so it refuses that.
            if file_header.is_none() && header.blob_type != BlobKind::OsmHeader {
                return Err(crate::error::new_missing_header(path));
            }
            match header.blob_type {
                BlobKind::OsmHeader => {
                    // Read once, into a buffer that does not outlive the header.
                    let mut data_buf = crate::read::read_buf::ReadBuf::default();
                    let data = walker
                        .pread_data(header.data_offset, header.data_size, &mut data_buf)
                        .map_err(|e| walker.locate_meta(&header, e))?;
                    let block = decode_blob_to_headerblock(data)
                        .map_err(|e| walker.locate_meta(&header, e))?;
                    file_header = Some(block);
                    // Only once the header has decoded, so the note never
                    // precedes a refusal of the file itself.
                    if options.direct_reads {
                        crate::host::diag!(
                            host.diagnostics,
                            Note,
                            "inspect.direct_io_ignored",
                            "direct I/O is not used on the index-only fast path, \
                         which reads blob headers buffered, with read-ahead advice \
                         off and helper threads reading the next headers ahead. \
                         If any blob lacks indexdata this scan falls back to full \
                         decode and uses direct I/O there."
                        );
                    }
                }
                BlobKind::OsmData => {
                    let Some(index) = header.index else {
                        return Ok(false);
                    };
                    if overflow.is_none() {
                        let (frame, body) = (header.frame_size as u64, header.data_size as u64);
                        overflow = accum
                            .add(header.blob_index, &index, frame, body)
                            .map_err(|e| walker.locate_meta(&header, e))
                            .err();
                    }
                }
                BlobKind::Unknown(_) => {
                    // Already skipped by the walker's offset advance.
                }
            }
        }
        Ok(true)
    })?;
    if !complete {
        return Ok(None);
    }
    if let Some(overflow) = overflow {
        return Err(overflow);
    }
    // A zero-byte file (or one too short for a frame) yields no frame.
    let header = file_header.ok_or_else(|| crate::error::new_missing_header(path))?;
    let finish = |(mut totals, ids): (BlobIndexTotals, ClaimedIds)| {
        totals.ids_claimed = ids.finish();
        totals
    };
    Ok(Some(BlobIndexSummary {
        file_size,
        header,
        nodes: finish(accum.nodes),
        ways: finish(accum.ways),
        relations: finish(accum.relations),
        order_claimed: accum.order.finish(),
        blob_list: accum.blob_list,
    }))
}
