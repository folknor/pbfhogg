//! The decoding scan behind [`summarize`](super::summary::summarize), and the
//! command line's own ways in: the report and the value of a key, which answer
//! from the claims of the blobs where these suffice, and the header alone.

use std::path::Path;

use super::blob_indexes::{BlobIndexSummary, SummarizeBlobIndexesOptions, walk_claims};
use super::keys::InspectGetKey;
use super::report::{BlockDetail, InspectReport};
use super::summary::{BlobOrder, BlobRunKind, BlobSummary, BlobTotals, SummarizeOptions};
use super::types::{Collect, OrderBuilder, ScanState};
use crate::HeaderBlock;
use crate::error::Result;
use crate::read::input::InputSource;

/// The name a report gives the input at `path`.
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

// ---------------------------------------------------------------------------
// The command line's report and keys
// ---------------------------------------------------------------------------

/// What the command line's `inspect` was asked for.
#[doc(hidden)]
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default)]
pub struct InspectRequest {
    /// Describe the blobs, these of them.
    pub blocks: Option<BlockDetail>,
    /// The range of the IDs.
    pub id_ranges: bool,
    /// The locations that ways carry. Decodes.
    pub way_locations: bool,
    /// ID ranges, metadata and the box around the nodes. Decodes.
    pub extended: bool,
    /// Decode, whatever the blobs claim.
    pub distrust_blob_indexes: bool,
    /// Decode with `O_DIRECT`. The walk over the claims is buffered.
    pub direct_reads: bool,
}

impl InspectRequest {
    /// Whether only a decode answers this.
    fn decodes(&self) -> bool {
        self.way_locations || self.extended || self.distrust_blob_indexes
    }

    /// What a report needs of a decode.
    fn summarize_options(&self) -> SummarizeOptions {
        SummarizeOptions {
            list_blobs: self.blocks.is_some(),
            ids: self.id_ranges || self.extended,
            metadata: self.extended,
            node_bounds: self.extended,
            way_locations: self.way_locations,
            direct_reads: self.direct_reads,
        }
    }
}

/// What answers the command line: the claims, or a decode.
enum Source {
    Claims(Box<BlobIndexSummary>),
    Decoded(Box<Scan>),
}

/// Answer from the claims, or decode under `collect` if `decodes` says that only
/// that will do, or if a data blob claims nothing readable.
///
/// Where the claims may do, the walk and the decode it may fall back to are two
/// open file descriptions (the walk's `FADV_RANDOM` must not reach
/// the decode's sequential or direct reads), both derived from one pin, so a file
/// renamed over the input between them cannot be reported partly from each file.
/// Whether the fallback runs is only learned from the walk, so the pin is taken
/// before it, and the input must be a regular file. Otherwise the decode is the
/// one read, through one open of `input` as given, and takes no pin of its own.
fn read_source(
    input: InputSource<'_>,
    decodes: bool,
    collect: Collect,
    list_blobs: bool,
    direct_reads: bool,
    host: &crate::host::Entered<'_>,
) -> Result<Source> {
    if decodes {
        let scan = decode_scan(input, collect, list_blobs, direct_reads, host)?;
        return Ok(Source::Decoded(Box::new(scan)));
    }
    let pin = input.pin(host)?;
    let options = SummarizeBlobIndexesOptions { list_blobs };
    match walk_claims(&pin, &options, host)? {
        Some(claims) => Ok(Source::Claims(Box::new(claims))),
        None => {
            let scan = decode_scan((&pin).into(), collect, list_blobs, direct_reads, host)?;
            Ok(Source::Decoded(Box::new(scan)))
        }
    }
}

/// The command line's report of `input`: from the claims of the blobs if they all
/// have some and nothing asked for needs a decode, else from a decode.
#[doc(hidden)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn inspect_report<'a>(
    input: impl Into<InputSource<'a>>,
    request: &InspectRequest,
    host: &crate::host::Host,
) -> Result<InspectReport> {
    let host = &host.enter()?;
    let input = input.into();
    let file_name = file_name_of(input.path());
    let options = request.summarize_options();
    host.invocation.decided(|| {
        let source = read_source(
            input,
            request.decodes(),
            options.collect(),
            options.list_blobs,
            options.direct_reads,
            host,
        )?;
        Ok(match source {
            Source::Claims(claims) => InspectReport::from_claims(file_name, *request, claims),
            Source::Decoded(scan) => {
                InspectReport::from_summary(file_name, *request, options.finish(*scan))
            }
        })
    })
}

/// What [`inspect_get`] found.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectValue {
    /// The value as the command line prints it. `None` if the file has none.
    pub text: Option<String>,
    /// Whether it came from the walk over the headers of the blobs, which decodes no
    /// data blob.
    pub from_blob_indexes: bool,
}

/// The value of one key. Collects only what the key needs, unless the request asks for
/// the extended scan, whose refusals then hold for every key.
#[doc(hidden)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn inspect_get<'a>(
    input: impl Into<InputSource<'a>>,
    key: InspectGetKey,
    request: &InspectRequest,
    host: &crate::host::Host,
) -> Result<InspectValue> {
    let host = &host.enter()?;
    let input = input.into();
    let file_name = file_name_of(input.path());
    let collect = if request.extended {
        request.summarize_options().collect()
    } else {
        key.collect()
    };
    host.invocation.decided(|| {
        let source = read_source(
            input,
            request.decodes() || key.needs_decode(),
            collect,
            false,
            request.direct_reads,
            host,
        )?;
        Ok(match source {
            Source::Claims(claims) => InspectValue {
                text: key.of_claims(&file_name, &claims),
                from_blob_indexes: true,
            },
            Source::Decoded(scan) => InspectValue {
                text: key.of_scan(&file_name, &scan),
                from_blob_indexes: false,
            },
        })
    })
}

/// The file's header block and its size, from one open: what `inspect --get`
/// answers a header or file key from without scanning.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct InspectHeader {
    /// The input's `HeaderBlock`.
    pub header: HeaderBlock,
    /// The size of the file the header was read from (`st_size` of the
    /// reader's own descriptor).
    pub file_size: u64,
}

/// Read `input`'s header block and its size through one open, under
/// `host`'s diagnostics, cancellation and page-cache policy.
///
/// The size is taken from the descriptor the header was read through, not
/// by a second resolution of the path, so it describes the file the header
/// came from; the route takes no pin and reads a FIFO (whose size is 0). A
/// caller's pin is used as it is. A zero-byte or header-less file is the
/// missing-header error, decided before the size is read.
#[doc(hidden)]
pub fn inspect_header<'a>(
    input: impl Into<InputSource<'a>>,
    direct_reads: bool,
    host: &crate::host::Host,
) -> Result<InspectHeader> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation.decided(|| {
        let reader = crate::ElementReader::open_in(input, direct_reads, host)?;
        let file_size = size_of(&reader, input.path())?;
        Ok(InspectHeader {
            header: reader.header().clone(),
            file_size,
        })
    })
}

/// The size of the file `reader` opened, not of whatever the path names by now: a
/// stat of the path is a second resolution of it.
fn size_of(
    reader: &crate::ElementReader<crate::file_reader::FileReader>,
    path: &Path,
) -> Result<u64> {
    Ok(reader
        .file_metadata()
        .map_err(|e| crate::Error::from(e).context(format!("failed to stat {}", path.display())))?
        .len())
}

// ---------------------------------------------------------------------------
// Full decode scan: parallel per-blob summaries, folded in file order
// ---------------------------------------------------------------------------

/// The blobs added up by the sort of their elements.
#[derive(Default)]
pub(super) struct TotalsBySort {
    pub(super) nodes: BlobTotals,
    pub(super) ways: BlobTotals,
    pub(super) relations: BlobTotals,
    pub(super) mixed: BlobTotals,
    pub(super) empty: BlobTotals,
}

impl TotalsBySort {
    fn of(&mut self, sort: Option<BlobRunKind>) -> &mut BlobTotals {
        match sort {
            Some(BlobRunKind::Nodes) => &mut self.nodes,
            Some(BlobRunKind::Ways) => &mut self.ways,
            Some(BlobRunKind::Relations) => &mut self.relations,
            Some(BlobRunKind::Mixed) => &mut self.mixed,
            None => &mut self.empty,
        }
    }
}

/// What a decode of a whole file found. Its `state` holds only what the plan of
/// the scan asked for: see [`Collect`].
pub(super) struct Scan {
    pub(super) file_size: u64,
    pub(super) header: HeaderBlock,
    pub(super) blobs: u64,
    pub(super) indexed_blobs: u64,
    pub(super) totals: TotalsBySort,
    pub(super) order: BlobOrder,
    pub(super) blob_list: Option<Vec<BlobSummary>>,
    pub(super) state: ScanState,
}

/// Decode every data blob of `input` and collect what `collect` says.
pub(super) fn decode_scan(
    input: InputSource<'_>,
    collect: Collect,
    list_blobs: bool,
    direct_reads: bool,
    host: &crate::host::Entered<'_>,
) -> Result<Scan> {
    // One open, one sequential read (a FIFO works). A description: exempt
    // from the partial-index refusal (it counts the indexed blobs instead);
    // like every element reader it passes frames of unknown type by their
    // extent, unparsed. The leading header is required, judged by frame
    // type before any body is parsed; a later header is refused by the
    // frame walk.
    let blobs =
        crate::blob::BlobReader::open_in(input, direct_reads, host)?.accepting_partial_index();
    let reader = crate::ElementReader::with_blobs(blobs, host)?;
    let file_size = size_of(&reader, input.path())?;
    let header = reader.header().clone();

    let mut blobs = 0;
    let mut indexed_blobs = 0;
    let mut totals = TotalsBySort::default();
    let mut order = OrderBuilder::default();
    let mut blob_list = list_blobs.then(Vec::new);
    let mut state = ScanState::new();

    // Every data blob is decoded and summarized on the decode workers; the
    // summaries are folded here in file order, which is all the order-bound
    // parts of the answer (ID order, the runs of blobs, the list) need.
    reader.for_each_fused_blob(SummarizeBlob { collect }, |scanned: ScannedBlob| {
        let ScannedBlob {
            state: part,
            summary,
        } = scanned;
        blobs += 1;
        indexed_blobs += u64::from(summary.indexed);
        state.append(part);

        let sort = BlobRunKind::of(summary.kinds);
        let totals = totals.of(sort);
        totals.blobs += 1;
        totals.frame_bytes += summary.frame_bytes;
        totals.elements += summary.elements;
        // A blob without elements says nothing about their order.
        if let Some(kind) = sort {
            order.observe(kind, summary.number);
        }
        if let Some(list) = &mut blob_list {
            list.push(summary);
        }
        Ok(())
    })?;

    Ok(Scan {
        file_size,
        header,
        blobs,
        indexed_blobs,
        totals,
        order: order.finish(),
        blob_list,
        state,
    })
}

/// One data blob, scanned on its own on a decode worker: what the ordered
/// fold in [`decode_scan`] needs from it.
struct ScannedBlob {
    /// The blob's own scan state, appended in order.
    state: ScanState,
    summary: BlobSummary,
}

/// The decode-worker side of the full-decode scan: summarizes each data
/// blob, skips every other blob.
struct SummarizeBlob {
    collect: Collect,
}

impl crate::read::pipeline::DecodeTransform for SummarizeBlob {
    type Out = ScannedBlob;
    const PARSE_INDEXDATA: bool = true;

    fn apply(
        &self,
        blob: crate::read::pipeline::DataBlob<'_>,
        decode: crate::read::pipeline::Decoder<'_>,
    ) -> Option<Result<ScannedBlob>> {
        let indexed = blob.index().is_some();
        let Some(number) = blob.blob_index() else {
            return Some(Err(crate::Error::internal(
                "a blob of a file read from its start has no number",
            )));
        };
        // The block is validated as construction validates it and scanned
        // in the same pass, without building it (see `project`).
        Some(super::project::scan_blob(decode, self.collect).map(
            |(state, kinds, elements, raw_size)| ScannedBlob {
                state,
                summary: BlobSummary {
                    number,
                    kinds,
                    elements,
                    frame_bytes: blob.frame_len() as u64,
                    body_bytes: blob.body_len() as u64,
                    raw_bytes: raw_size as u64,
                    indexed,
                },
            },
        ))
    }
}

/// Feed every element of `block` through `state`; returns the kinds the block
/// holds and the element count. The element walk the projection scan replaced,
/// kept as the oracle its tests compare against. Like the scan it refuses a
/// timestamp that does not fit before a coordinate.
#[cfg(test)]
pub(super) fn scan_block(
    block: &crate::block::PrimitiveBlock,
    collect: Collect,
    state: &mut ScanState,
) -> Result<(crate::ElementKindSet, u64)> {
    use super::types::{UserNames, bounds_of, census_element};
    use crate::ElementKindSet;

    let mut kinds = ElementKindSet::default();
    let mut elements = 0;
    let mut in_order = super::types::KindOrder::new();
    for element in block.elements() {
        elements += 1;
        kinds.add(element.kind());
        let mut one = ElementKindSet::default();
        one.add(element.kind());
        in_order.group(one);
        state.process_element(&element, collect);
    }
    if collect.ids {
        state.kind_order.append(&in_order);
    }
    if collect.check_timestamps {
        let users = UserNames::of(block);
        for element in block.elements() {
            census_element(&mut state.census, &element, &users)?;
        }
    }
    if collect.bounds {
        for element in block.elements() {
            state.widen_bounds(bounds_of(&element)?);
        }
    }
    Ok((kinds, elements))
}
