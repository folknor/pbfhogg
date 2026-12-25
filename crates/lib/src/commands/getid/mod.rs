//! Extract or remove elements by ID. Equivalent to `osmium getid` / `osmium removeid`.

use std::path::Path;

use crate::idset::IdSet;

use super::output_header::{Declared, OutputFacts, Ways};
use super::prepared::{Admission, Prepared, Slot, may_lose_tag_index, write_ordered};
use super::relation_closure::{EdgeStore, RelationRefs};
use super::{
    HeaderOverrides, ensure_node_capacity_local, ensure_relation_capacity_local,
    ensure_way_capacity_local, flush_local, require_indexdata, writer_from_header,
};
use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::error::Error;
use crate::file_reader::FileReader;
use crate::file_writer::FileWriter;
use crate::owned::{dense_node_metadata, element_metadata};
use crate::read::block::{BlockBuffer, Selection, SelectionBlock, SelectionRefs};
use crate::read::frame::{Frames, RawBlobFrame};
use crate::read::frame_pool::{Routed, walk_ordered};
use crate::read::input::{InputFile, InputSource, PinnedInput};
use crate::read::project_ids::{KindTally, RelationSpans, WaySpan, WaySpans};
use crate::scan::classify::{KindExtents, ScheduledBlob};
use crate::write::WriteOptions;
use crate::writer::PbfWriter;
use crate::{Element, ElementKind, ElementReader, MemberId};

use super::Result;

// ---------------------------------------------------------------------------
// ID parsing
// ---------------------------------------------------------------------------

/// Parsed element IDs grouped by type.
/// Uses `IdSet` for O(1) membership testing at all scales.
pub struct ElementIds {
    pub node_ids: IdSet,
    pub way_ids: IdSet,
    pub relation_ids: IdSet,
}

impl ElementIds {
    /// An empty set.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            node_ids: IdSet::new(),
            way_ids: IdSet::new(),
            relation_ids: IdSet::new(),
        }
    }

    /// True when no ID of any type is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.node_ids.has_any() && !self.way_ids.has_any() && !self.relation_ids.has_any()
    }

    fn insert(&mut self, kind: ElementKind, id: i64) {
        match kind {
            ElementKind::Node => self.node_ids.insert(id),
            ElementKind::Way => self.way_ids.insert(id),
            ElementKind::Relation => self.relation_ids.insert(id),
        }
    }

    /// The set of one kind.
    pub(super) fn of(&self, kind: ElementKind) -> &IdSet {
        match kind {
            ElementKind::Node => &self.node_ids,
            ElementKind::Way => &self.way_ids,
            ElementKind::Relation => &self.relation_ids,
        }
    }
}

/// What one `process_block` call emitted.
///
/// `process_block` runs on decode-worker threads, so it cannot write
/// into a shared `ElementIds`; it hands back a small owned list instead
/// and the sequential consumer merges. The list stays empty unless the
/// caller asked for found-ID reporting, so the parallel path pays
/// nothing when `--verbose-ids` is off.
#[derive(Default)]
struct BlockOutcome {
    nodes: u64,
    ways: u64,
    relations: u64,
    /// Requested IDs that were actually written. Empty unless the caller
    /// set `GetidOptions::report_found`.
    found: Vec<(ElementKind, i64)>,
}

/// A typed element reference accepted by `getid`, `getparents` and
/// `inspect --show`.
///
/// The parser accepts both the compact form (`n123`) and the named form
/// (`node/123`). It keeps signed IDs intact: a negative ID is an ID like any
/// other, and every `i64` is accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ElementRef {
    /// The referenced OSM element kind.
    pub kind: ElementKind,
    /// The signed OSM element ID.
    pub id: i64,
}

impl std::str::FromStr for ElementRef {
    type Err = crate::Error;

    fn from_str(spec: &str) -> std::result::Result<Self, Self::Err> {
        let (kind, id_str) = if let Some(id) = spec.strip_prefix("node/") {
            (ElementKind::Node, id)
        } else if let Some(id) = spec.strip_prefix("way/") {
            (ElementKind::Way, id)
        } else if let Some(id) = spec.strip_prefix("relation/") {
            (ElementKind::Relation, id)
        } else if let Some(id) = spec.strip_prefix('n') {
            (ElementKind::Node, id)
        } else if let Some(id) = spec.strip_prefix('w') {
            (ElementKind::Way, id)
        } else if let Some(id) = spec.strip_prefix('r') {
            (ElementKind::Relation, id)
        } else {
            return Err(Error::invalid_argument(format!(
                "invalid element spec '{spec}': expected n<id>, w<id>, r<id>, \
                 node/<id>, way/<id>, or relation/<id>"
            )));
        };

        let id = id_str.parse().map_err(|_| {
            Error::invalid_argument(format!(
                "invalid ID in '{spec}': '{id_str}' is not an integer"
            ))
        })?;
        Ok(Self { kind, id })
    }
}

/// Parse an ID spec like "n123", "w456", "r-789".
///
/// Any `i64` is accepted, negative ones and both extremes included: getid
/// and getparents select by the exact signed ID. osmium refuses a negative
/// text ID (and `LLONG_MIN`/`LLONG_MAX` as illegal) while matching every
/// other ID by its absolute value; pbfhogg is exact instead.
// The messages show the bad input value, which is more helpful for CLI users
// than the underlying ParseIntError.
fn parse_id_spec(spec: &str, default_type: Option<ElementKind>) -> Result<(ElementKind, i64)> {
    // The optional default is deliberate: unlike osmium's implicit node
    // default, pbfhogg requires an explicit --default-type for bare numbers.
    if spec.len() < 2 {
        if let Some(default) = default_type {
            let id: i64 = spec.parse().map_err(|_| {
                Error::invalid_argument(format!("invalid ID spec: {spec:?} (bad number)"))
            })?;
            return Ok((default, id));
        }
        return Err(Error::invalid_argument(format!(
            "invalid ID spec: {spec:?} (expected n/w/r prefix + number)"
        )));
    }
    let prefix = spec.as_bytes()[0];
    if matches!(prefix, b'n' | b'w' | b'r') {
        let element_ref: ElementRef = spec
            .parse()
            .map_err(|error: Error| error.context(format!("invalid ID spec: {spec:?}")))?;
        return Ok((element_ref.kind, element_ref.id));
    }
    if let Some(default) = default_type {
        let id: i64 = spec.parse().map_err(|_| {
            Error::invalid_argument(format!("invalid ID spec: {spec:?} (bad number)"))
        })?;
        return Ok((default, id));
    }
    Err(Error::invalid_argument(format!(
        "invalid ID spec: {spec:?} (expected prefix 'n', 'w', or 'r')"
    )))
}

/// Parse ID specs from command-line arguments.
// Retain this public wrapper for library compatibility.
pub fn parse_ids(specs: &[String]) -> Result<ElementIds> {
    parse_ids_with_default_type(specs, None)
}

/// Parse ID specs from command-line arguments with optional default element type for bare IDs.
pub fn parse_ids_with_default_type(
    specs: &[String],
    default_type: Option<ElementKind>,
) -> Result<ElementIds> {
    let mut set = ElementIds::empty();
    for spec in specs {
        let (kind, id) = parse_id_spec(spec, default_type)?;
        set.insert(kind, id);
    }
    Ok(set)
}

/// Parse ID specs from a file, one per line. See
/// [`parse_ids_from_file_with_default_type`] for the line rules.
// Retain this public wrapper for library compatibility.
pub fn parse_ids_from_file(path: &Path) -> Result<ElementIds> {
    parse_ids_from_file_with_default_type(path, None)
}

/// Parse ID specs from file with optional default element type for bare IDs.
///
/// Each line is read the way osmium's `read_id_file` (`id_file.cpp`, shared
/// by `getid` and `removeid`) reads it: spaces - only spaces - are stripped
/// from both ends, then everything from the first space or `#` onward is
/// dropped, and an empty remainder is skipped. So `n123 # note` and
/// `n123 anything` both mean `n123`, and a tab is part of the token, which
/// makes `\tn123` an error in both tools.
///
/// This is deliberately not the `--expressions` reader's rule: osmium cuts
/// expressions at `#` alone and strips nothing at line level (see
/// `tag_expr::read_expressions_file`), because a space is meaningful inside
/// an expression and never inside an id.
///
/// One deliberate difference: a single trailing `\r` is removed first, so a
/// CRLF file reads like an LF one. osmium keeps it, which rejects `n123\r`
/// and `n123#c\r` as illegal ids while accepting `n123 #c\r` (the space cut
/// removes the `\r`); a line ending should not decide that.
pub fn parse_ids_from_file_with_default_type(
    path: &Path,
    default_type: Option<ElementKind>,
) -> Result<ElementIds> {
    let contents = crate::read::input::read_to_string(path)?;
    let specs: Vec<String> = contents
        .split('\n')
        .filter_map(id_file_token)
        .map(ToString::to_string)
        .collect();
    // A bad id in a file is malformed input content, not a bad request: the
    // spec parser's `InvalidArgument` is reclassified here, kept as the cause.
    parse_ids_with_default_type(&specs, default_type).map_err(|error| {
        Error::invalid_data_with(format!("invalid id file {}", path.display()), error)
    })
}

/// The id token on one raw line of an id file, or `None` to skip the line.
/// See [`parse_ids_from_file_with_default_type`] for the rules.
fn id_file_token(raw: &str) -> Option<&str> {
    let line = raw.strip_suffix('\r').unwrap_or(raw).trim_matches(' ');
    let token = match line.find([' ', '#']) {
        Some(pos) => &line[..pos],
        None => line,
    };
    (!token.is_empty()).then_some(token)
}

/// Collect all element IDs from a PBF file.
///
/// Reads every node, way, and relation in the file and adds its ID to the
/// returned `ElementIds`. No member or reference IDs are collected - only
/// top-level element IDs (matching osmium's `--id-osm-file` behavior).
///
/// The header walk feeds every data blob to workers that project its IDs
/// and enforce its kind claim. The consumer merges results into local sets.
/// The full walk's framing verdict takes precedence, including a late
/// partial index.
///
/// The input is opened once, and that one description serves the whole
/// read, so a path reads one file without a pin. A caller that pins it
/// anyway (the CLI pins every input before reading any) passes the pin.
///
/// `_direct_io` is accepted and not yet read: the schedule walk this reads
/// through has no O_DIRECT route. The parameter is kept on purpose, as
/// plumbing for the planned redesign of how `--direct-io` reaches each
/// read; do not remove it as dead.
pub fn parse_ids_from_pbf<'a>(
    input: impl Into<InputSource<'a>>,
    _direct_io: bool,
    host: &crate::host::Host,
) -> Result<ElementIds> {
    let host = &host.enter()?;
    let mut set = ElementIds::empty();

    struct IdBatch {
        node_ids: Vec<i64>,
        way_ids: Vec<i64>,
        relation_ids: Vec<i64>,
    }

    // Every element's ID, read through the shared ID projection on the
    // scoped block validator. The three sets are independent unions, so
    // the order between kinds does not matter.
    let mut all_kinds = crate::element_kind::ElementKindSet::default();
    for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
        all_kinds.add(kind);
    }
    crate::scan::classify::stream_project_phase_unordered(
        input.into(),
        crate::scan::classify::StreamFilter::ALL,
        crate::read::project_ids::IdScratch::default,
        |buffer, scratch| {
            scratch.lend(|scratch| {
                let (crate::read::project_ids::KindIds { .. }, accepted) = buffer
                    .project_ids_and_refs(|_, _| {
                        crate::read::project_ids::KindIds::new(all_kinds, &mut *scratch)
                    })?;
                let mut batch = IdBatch {
                    node_ids: Vec::new(),
                    way_ids: Vec::new(),
                    relation_ids: Vec::new(),
                };
                scratch.each(&accepted, |kind, id| {
                    match kind {
                        ElementKind::Node => batch.node_ids.push(id),
                        ElementKind::Way => batch.way_ids.push(id),
                        ElementKind::Relation => batch.relation_ids.push(id),
                    }
                    Ok(())
                })?;
                Ok(batch)
            })
        },
        |batch| {
            insert_all(&mut set.node_ids, batch.node_ids);
            insert_all(&mut set.way_ids, batch.way_ids);
            insert_all(&mut set.relation_ids, batch.relation_ids);
        },
        host,
    )?;

    Ok(set)
}

/// Insert every ID of `ids` into `set`, whatever its sign.
fn insert_all(set: &mut IdSet, ids: impl IntoIterator<Item = i64>) {
    for id in ids {
        set.insert(id);
    }
}

/// Merge two `ElementIds`s together (union).
pub fn merge_id_sets(a: &mut ElementIds, b: &ElementIds) {
    a.node_ids.merge_from(&b.node_ids);
    a.way_ids.merge_from(&b.way_ids);
    a.relation_ids.merge_from(&b.relation_ids);
}

// ---------------------------------------------------------------------------
// Stats
// ---------------------------------------------------------------------------

/// The reference-following mode of [`getid`], as osmium's `getid -r`: the
/// requested objects plus everything they reference. The members of
/// requested relations, recursively through relations in relations
/// (cycle-safe), then the nodes of every way requested or pulled in. With
/// the setting that means something only there.
pub struct AddReferenced {
    /// Strip tags from every added object, of any kind, that was not itself
    /// requested. A requested object keeps its tags even where something
    /// else requested also references it.
    pub remove_tags: bool,
}

/// Options for getid.
pub struct GetidOptions {
    /// `Some` runs the mode that adds referenced objects ([`AddReferenced`]).
    /// `None` emits exact ID matches only; that mode has no setting of its
    /// own, so there is nothing to refuse.
    pub add_referenced: Option<AddReferenced>,
    /// Collect the requested IDs that were actually written, into
    /// [`GetidStats::found`].
    ///
    /// This is what `--verbose-ids` reports on. It is gathered on the
    /// write path, where each emitted element is already in hand;
    /// the alternative - decoding the finished output a second time -
    /// roughly doubled the command's runtime for a diagnostic.
    pub report_found: bool,
}

/// Statistics from a getid/removeid operation.
pub struct GetidStats {
    pub nodes_written: u64,
    pub ways_written: u64,
    pub relations_written: u64,
    /// Elements in blobs that were copied through raw, as *claimed* by their
    /// `BlobHeader.indexdata`.
    ///
    /// Kept apart from the `*_written` counters on purpose. Those are counted
    /// from elements this command actually decoded; a raw-passthrough blob is
    /// never decoded, so the only number available for it is the one the file
    /// claims about itself - and nothing verifies that claim (`check --index`
    /// exists to). Folding it in produced one "Wrote N elements" line mixing
    /// observation with hearsay, and a lying indexdata moved N with no way for
    /// the reader to tell. Reporting them separately keeps the headline true.
    pub passthrough_claimed: u64,
    /// The requested IDs that were written, when
    /// [`GetidOptions::report_found`] was set. `None` otherwise -
    /// distinguishing "not asked for" from "asked for, found nothing".
    pub found: Option<ElementIds>,
}

impl GetidStats {
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let total = self.nodes_written + self.ways_written + self.relations_written;
        writeln!(
            w,
            "Wrote {total} elements: {} nodes, {} ways, {} relations",
            self.nodes_written, self.ways_written, self.relations_written,
        )?;
        if self.passthrough_claimed > 0 {
            writeln!(
                w,
                "Plus {} elements in raw-passthrough blobs, per their indexdata \
                 (unverified)",
                self.passthrough_claimed,
            )?;
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Extract elements matching the given IDs.
///
/// With `opts.add_referenced` set, the objects the requested ones reference
/// are also included ([`AddReferenced`]). Otherwise, only exact ID matches
/// are output.
///
/// Every route opens the input more than once, so the input must be a
/// regular file (`InvalidArgument` otherwise) and is
/// pinned for the run once the options are accepted (see [`PinnedInput`]
/// and [`InputSource::pin`]); a caller may pin it first and pass the pin.
/// Where a later open cannot reach the pinned file, an input replaced
/// mid-run fails with `InputReplaced`.
pub fn getid<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    ids: &ElementIds,
    opts: &GetidOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<GetidStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = getid_to(input, &output, ids, opts, write, overrides, host)?;
    output.publish()?;
    Ok(result)
}

/// [`getid`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn getid_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetidOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetidStats> {
    // Every route opens the input more than once, each open its own open
    // file description (the indexdata probe and the include scan's reader;
    // `add_referenced`'s one schedule walk, whose
    // descriptor serves every reference phase, and pass 2's reader), and each is
    // derived from this one pin, so a file renamed over the input mid-run
    // cannot be read partly from each: where `/proc/self/fd` reopens the pin
    // every open reaches the pinned file, otherwise on Unix a replaced input
    // fails the run (`PinnedInput` says what it does off Unix). Taken before
    // any other open of the input; a caller's pin is used as it is.
    let pin = input.into().pin(host)?;
    let input = &pin;
    // Every element is still matched against the requested IDs on a forced
    // run; what is lost is the blob skipping. On indexed input every path
    // skips on kind and ID range; `add_referenced`'s first relation read
    // alone reads every relation blob. On a forced unindexed run the include
    // scan reads every blob, and `add_referenced`'s first read does, while
    // its later reads skip by the extents that read observed.
    // `--add-referenced` with no way or relation requested pulls nothing in
    // (only ways and relations reference anything), so it is plain include
    // and runs on the include scan.
    let add_referenced = opts
        .add_referenced
        .as_ref()
        .filter(|_| ids.way_ids.has_any() || ids.relation_ids.has_any());
    let reason = if add_referenced.is_some() {
        "input PBF has no blob-level indexdata. Without it, the first reference pass \
         decompresses every blob before the later passes can skip blobs by element \
         type or ID range."
    } else {
        "input PBF has no blob-level indexdata. Without it, blobs cannot be skipped by \
         element type or ID range, so blobs holding none of the requested IDs are \
         decompressed too."
    };
    let has_indexdata = require_indexdata(input, write.direct_reads, write.force, reason, host)?;

    // A partially indexed file (indexdata on some data blobs and not others,
    // in either order) is refused on every path: the include and removal
    // scans, `--add-referenced`'s two passes and `-I`'s walk each read
    // through a command-input walk, which refuses it once both kinds of
    // blob have been seen (`Frames::refuse_partial_index`). An unindexed
    // first data blob is refused by the probe above before that, unless
    // `--force`. reference/indexdata-trust.md, "Missing and partial
    // indexdata".
    let result = if let Some(add) = add_referenced {
        getid_with_refs(
            input,
            output,
            ids,
            add,
            opts.report_found,
            write,
            overrides,
            host,
        )?
    } else {
        let selection = IdSelection {
            ids,
            pulled: None,
            include_matches: true,
            strip_tags: false,
            report_found: opts.report_found,
        };
        scan_by_id(
            input,
            output,
            selection,
            has_indexdata,
            write,
            overrides,
            host,
        )?
    };
    host.invocation
        .counter("getid_nodes_written", result.nodes_written);
    host.invocation
        .counter("getid_ways_written", result.ways_written);
    host.invocation
        .counter("getid_relations_written", result.relations_written);
    Ok(result)
}

/// Remove elements matching the given IDs (output everything else).
///
/// Requires blob-level indexdata so the invert-mode raw-passthrough fast
/// path at `remove_by_id` can skip re-encoding non-matching blobs. On a
/// non-indexed PBF the fast path is unreachable and every blob would
/// decode-and-re-encode silently; `--force` overrides.
///
/// The input is opened twice (the indexdata probe, then the walk), so it
/// is pinned as in [`getid`], with the same refusals.
pub fn removeid<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    ids: &ElementIds,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<GetidStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = removeid_to(input, &output, ids, write, overrides, host)?;
    output.publish()?;
    Ok(result)
}

/// [`removeid`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn removeid_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetidStats> {
    // The probe and the scan each open the input; see `getid_to`.
    let pin = input.into().pin(host)?;
    let input = &pin;
    let indexed = require_indexdata(
        input,
        write.direct_reads,
        write.force,
        "input PBF has no blob-level indexdata. Without indexdata, the \
         invert-mode raw-passthrough fast path is unreachable and every \
         blob is decompressed and re-encoded (significantly slower).",
        host,
    )?;
    let selection = IdSelection {
        ids,
        pulled: None,
        include_matches: false,
        strip_tags: false,
        report_found: false,
    };
    if indexed {
        remove_by_id(input, output, &selection, write, overrides, host)
    } else {
        // Nothing can be copied whole, so every blob is decoded.
        scan_by_id(input, output, selection, false, write, overrides, host)
    }
}

/// What a removal did with one data blob.
enum Removed {
    /// Its claim holds no requested ID: the frame, whole and never decoded,
    /// and the elements it claims.
    Copied { frame: Vec<u8>, claimed: u64 },
    /// Decoded, and what is left of it framed.
    Rewritten {
        frames: Vec<crate::writer::EncodedFrame>,
        outcome: BlockOutcome,
    },
}

/// What a worker reuses between the blocks it decodes.
#[derive(Default)]
struct BlockScratch {
    parse: crate::read::parse_scratch::ParseScratch,
    builder: Option<BlockBuilder>,
}

/// What a removal does with each data blob.
struct Removal<'a> {
    selection: &'a IdSelection<'a>,
    /// No way ID is requested, so every way blob is copied whole.
    ways_copied: bool,
    coords: crate::owned::WayCoords,
    declared: Declared,
    limits: crate::commands::split::Limits,
    metrics: &'a crate::write::metrics::WriterMetrics,
}

impl Removal<'_> {
    /// A data blob whose claim rules out every requested ID is copied whole;
    /// any other is decoded.
    fn route(&self, frame: RawBlobFrame) -> Option<Routed<Removed, RawBlobFrame>> {
        if !matches!(frame.blob_type, crate::blob::BlobKind::OsmData) {
            return None;
        }
        Some(match frame.index {
            Some(index) if !claims_a_queried_id(self.selection.ids, &index) => {
                Routed::Ready(Removed::Copied {
                    frame: frame.frame_bytes,
                    claimed: index.count,
                })
            }
            _ => Routed::Work(frame),
        })
    }

    /// Decode one data blob and frame what is left of it. Errors are
    /// unlocated; the caller places them at the frame.
    fn rewrite(&self, scratch: &mut BlockScratch, frame: &RawBlobFrame) -> Result<Removed> {
        let mut payload = Vec::new();
        crate::blob::decompress_blob_raw_into(frame.blob_bytes(), &mut payload)?;
        // The blob was routed on its claimed kind; a block holding another
        // kind is a lying claim, refused before anything is written for it.
        // An unindexed blob claims nothing.
        let block =
            scratch
                .parse
                .selection(payload, None, frame.index.as_ref().map(|index| index.kind))?;
        let mut blocks = Vec::new();
        let outcome = process_selection(
            &block,
            &mut scratch.builder,
            &mut blocks,
            self.selection,
            self.coords,
            |_| (),
        )?;
        // Only an unindexed blob can be a way blob decoded under a header
        // that declared the copied way enrichments (with them, no way ID is
        // removed, so an indexed way blob never matches). The walk refuses a
        // partially indexed file at that blob's frame, before this decode, so
        // this is a backstop for the declaration: it must hold whatever the
        // indexing policy becomes. A header for rewritten ways declares only
        // the coordinates every rewritten way keeps, so it needs none.
        if self.ways_copied
            && frame.index.is_none()
            && self.declared.way_enrichment()
            && blocks
                .iter()
                .any(|block| block.index.kind == ElementKind::Way)
        {
            return Err(self.declared.broken_by_unindexed_way_blob("re-encoding it"));
        }
        crate::commands::split::fit_blocks(&mut blocks, &self.limits)?;
        let frames = crate::commands::split::frame_fitted(blocks, &self.limits, self.metrics)?;
        Ok(Removed::Rewritten { frames, outcome })
    }
}

/// A removal's counts, folded in frame order.
struct RemovalTally {
    stats: GetidStats,
    blobs_copied: u64,
    osmdata_blobs: u64,
}

impl RemovalTally {
    fn fold(&mut self, done: Removed, writer: &mut PbfWriter<FileWriter>) -> Result<()> {
        self.osmdata_blobs += 1;
        match done {
            Removed::Copied { frame, claimed } => {
                // The count is what the file says about itself, not something
                // this command observed, so it stays apart from `*_written`.
                // Saturating: a lying count must not panic or wrap.
                let total = self.stats.passthrough_claimed.saturating_add(claimed);
                self.stats.passthrough_claimed = total;
                self.blobs_copied += 1;
                writer.write_raw_owned(frame)
            }
            Removed::Rewritten { frames, outcome } => {
                self.stats.nodes_written += outcome.nodes;
                self.stats.ways_written += outcome.ways;
                self.stats.relations_written += outcome.relations;
                frames
                    .into_iter()
                    .try_for_each(|frame| writer.write_encoded_frame(frame))
            }
        }
    }
}

/// Removal from indexed input: one walk over the whole file that copies each
/// blob whose claimed range holds no requested ID, and decodes the rest. The
/// blobs before the first to decode are copied on this thread; from there the
/// frame pool decodes, and passes the others through in order.
///
/// The input is read through the page cache even when the run asked for
/// direct reads.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn remove_by_id(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    selection: &IdSelection<'_>,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetidStats> {
    use crate::blob::{BlobKind, decode_blob_to_headerblock};

    // Every way blob is copied whole when no way ID is requested (an
    // unindexed blob behind an indexed first blob makes the file partially
    // indexed, which the walk refuses). The output is a subset of the input
    // with nothing changed, so the copied declarations still hold. Otherwise
    // way blobs are rewritten, and the rewritten ways keep their inline
    // coordinates exactly when the input declares them, so they agree with
    // the copied ones.
    let ids = selection.ids;
    let ways_copied = !ids.way_ids.has_any();

    let mut frames = Frames::of_file_input(
        FileReader::open_in(input, false, &host.invocation)?,
        input.path(),
        host,
    );
    // The output is never a removal from part of the input, or from more of it
    // than there was.
    let metadata = frames.src.metadata().map_err(|e| {
        Error::from(e).context(format!("failed to size {}", input.path().display()))
    })?;
    frames.end_at(metadata.len());
    host.invocation.marker("GETID_SCAN_START");

    let header = match frames.next_raw()? {
        Some(frame) if matches!(frame.blob_type, BlobKind::OsmHeader) => {
            decode_blob_to_headerblock(frame.blob_bytes())
                .map_err(|e| frames.locate(frame.id, e))?
        }
        _ => return Err(crate::error::new_missing_header(input.path())),
    };
    let coords = crate::owned::WayCoords::of_input(&header);
    let facts = OutputFacts::carry(if ways_copied {
        Ways::BlobsCopied
    } else {
        coords.rewritten()
    });
    let built = super::output_header::build_one(&header, &facts, overrides, host)?;
    let declared: Declared = built.declared;
    let mut writer = super::writer_from_header_bytes(
        output,
        write.compression,
        &built.bytes,
        write.backend,
        host,
    )?;

    let removal = Removal {
        selection,
        ways_copied,
        coords,
        declared,
        limits: crate::commands::split::Limits::new(write.compression),
        metrics: &host.invocation.metrics().writer,
    };

    let mut tally = RemovalTally {
        stats: GetidStats {
            nodes_written: 0,
            passthrough_claimed: 0,
            ways_written: 0,
            relations_written: 0,
            found: None,
        },
        blobs_copied: 0,
        osmdata_blobs: 0,
    };
    let walked = walk_ordered(
        &mut frames,
        Frames::next_raw,
        |frame| frame.id,
        host,
        |frame| removal.route(frame),
        BlockScratch::default,
        |scratch, frame| removal.rewrite(scratch, &frame),
        |done| tally.fold(done, &mut writer),
    );
    super::cat::finish_passthrough(writer, walked)?;

    host.invocation
        .counter("walk_actual_osmdata_blobs", tally.osmdata_blobs);
    if tally.blobs_copied > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "getid.invert.passthrough",
            "{} blobs passed through raw",
            tally.blobs_copied
        );
    }
    host.invocation.marker("GETID_SCAN_END");
    Ok(tally.stats)
}

/// [`scan_by_id`]'s transform. With `selects`, for an include scan of indexed
/// input, a data blob whose claim rules out every queried ID is passed over by
/// its header, before anything of it is fetched; every other one is decoded,
/// searched and its output framed on a worker.
struct SelectedIds<'a> {
    selection: IdSelection<'a>,
    selects: bool,
    coords: crate::owned::WayCoords,
    limits: &'a crate::commands::split::Limits,
    metrics: &'a crate::write::metrics::WriterMetrics,
    /// Data blobs passed over.
    skipped: &'a std::sync::atomic::AtomicU64,
}

impl crate::read::pipeline::DecodeTransform for SelectedIds<'_> {
    type Out = (Vec<crate::writer::EncodedFrame>, BlockOutcome);
    const PARSE_INDEXDATA: bool = true;

    fn selects(&self) -> bool {
        self.selects
    }

    fn wants(&self, header: &crate::blob::WireBlobHeader) -> bool {
        header
            .index()
            .is_none_or(|idx| claims_a_queried_id(self.selection.ids, &idx))
    }

    fn passed_over(&self) {
        self.skipped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn apply(
        &self,
        _blob: crate::read::pipeline::DataBlob<'_>,
        decode: crate::read::pipeline::Decoder<'_>,
    ) -> Option<Result<Self::Out>> {
        let selected = decode.buffer(|buffer| {
            let mut bb = None;
            let mut output = Vec::new();
            let outcome =
                process_block(buffer, &mut bb, &mut output, &self.selection, self.coords)?;
            crate::commands::split::fit_blocks(&mut output, self.limits)?;
            Ok((output, outcome))
        });
        // Framed once the blob's buffer is back in the pool.
        Some(selected.and_then(|(output, outcome)| {
            let frames = crate::commands::split::frame_fitted(output, self.limits, self.metrics)?;
            Ok((frames, outcome))
        }))
    }
}

/// The single-pass scan on the pipelined reader: an include query, whatever
/// the input, and a removal from unindexed input. `selects` says whether a
/// blob can be ruled out by its header (an include query on indexed input):
/// those payloads are then never read and helpers read ahead of the walk
/// (`read::positional`), and otherwise the whole file is streamed with
/// read-ahead (`read::stream_ahead`). Frames of unknown type are passed over.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn scan_by_id(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    selection: IdSelection<'_>,
    selects: bool,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetidStats> {
    host.invocation.marker("GETID_SCAN_START");
    let reader = ElementReader::open_in(input, write.direct_reads, host)?.refusing_kind_claims();
    let coords = crate::owned::WayCoords::of_input(reader.header());
    let mut writer = writer_from_header(
        output,
        write.compression,
        reader.header(),
        &OutputFacts::carry(coords.rewritten()),
        overrides,
        write.backend,
        host,
    )?;
    let limits = crate::commands::split::Limits::new(writer.compression());
    let skipped = std::sync::atomic::AtomicU64::new(0);
    let mut stats = GetidStats {
        nodes_written: 0,
        passthrough_claimed: 0,
        ways_written: 0,
        relations_written: 0,
        found: selection.report_found.then(ElementIds::empty),
    };
    let transform = SelectedIds {
        selection,
        selects,
        coords,
        limits: &limits,
        metrics: &host.invocation.metrics().writer,
        skipped: &skipped,
    };
    let mut blobs_read: u64 = 0;
    reader.for_each_fused_blob(transform, |(frames, outcome)| {
        blobs_read += 1;
        for frame in frames {
            writer.write_encoded_frame(frame)?;
        }
        stats.nodes_written += outcome.nodes;
        stats.ways_written += outcome.ways;
        stats.relations_written += outcome.relations;
        if let Some(found) = stats.found.as_mut() {
            for (kind, id) in outcome.found {
                found.insert(kind, id);
            }
        }
        Ok(())
    })?;
    let blobs_skipped = skipped.load(std::sync::atomic::Ordering::Relaxed);
    host.invocation
        .counter("walk_actual_osmdata_blobs", blobs_read + blobs_skipped);
    if blobs_skipped > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "getid.blobs_skipped",
            "{blobs_skipped} blobs skipped by ID range filter"
        );
    }
    writer.flush()?;
    host.invocation.marker("GETID_SCAN_END");
    Ok(stats)
}

/// Whether a blob claiming `idx` can hold one of the queried IDs of its
/// kind, by the claimed range.
fn claims_a_queried_id(ids: &ElementIds, idx: &crate::blob_meta::BlobIndex) -> bool {
    match idx.kind {
        crate::ElementKind::Node => ids.node_ids.any_in_numeric_range(idx.min_id, idx.max_id),
        crate::ElementKind::Way => ids.way_ids.any_in_numeric_range(idx.min_id, idx.max_id),
        crate::ElementKind::Relation => ids
            .relation_ids
            .any_in_numeric_range(idx.min_id, idx.max_id),
    }
}

// ---------------------------------------------------------------------------
// Two-pass getid with --add-referenced
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn getid_with_refs(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    add: &AddReferenced,
    report_found: bool,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetidStats> {
    getid_with_refs_keeping(
        crate::tunables::GETID_PREPARED_WAY_BYTES,
        input,
        output,
        ids,
        add,
        report_found,
        write,
        overrides,
        host,
    )
}

/// [`getid_with_refs`], keeping at most `prepared_bytes` of encoded ways
/// between the way phase and pass 2.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn getid_with_refs_keeping(
    prepared_bytes: usize,
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    add: &AddReferenced,
    report_found: bool,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetidStats> {
    let mut stats = GetidStats {
        nodes_written: 0,
        passthrough_claimed: 0,
        ways_written: 0,
        relations_written: 0,
        found: report_found.then(ElementIds::empty),
    };

    // Pass 1: follow the references, as osmium's `getid -r` does
    // (`find_referenced_objects`): the members of requested relations,
    // relations in relations closed transitively, then the nodes of every
    // way requested or pulled in. Everything pulled in lands in `pulled`,
    // which pass 2 selects from beside `ids`.
    //
    // One header walk sorts the blobs by kind, keeps each one's claim and
    // serves every phase: the reference phases and pass 2 each read only
    // the blobs whose claimed ID range holds an ID they need, as the include
    // arms do (the claim is believed, reference/indexdata-trust.md). The
    // exception is the first relation read, which needs every relation's
    // relation members and so reads every relation blob, holding each to
    // its exact claim, because the later reads select relation blobs by it.
    // A blob is selected by its own frame's claim, so every frame holding a
    // repeated ID is read. Unindexed input (only on a forced run) is read
    // whole by the first phase only, which observes what each blob holds;
    // the later reads select by those observations. A partially indexed
    // file is refused by the walk as on every
    // getid path (see `getid_to`); a blob whose claim its contents
    // contradict is refused when a phase decodes it. Only a request naming
    // a way or a relation comes here: nodes alone pull nothing in, and that
    // request is plain include.
    host.invocation.marker("GETID_PASS1_START");
    let mut pulled = ElementIds::empty();
    let (schedules, indexes, shared_file) =
        crate::scan::classify::build_classify_schedules_split_with_claims(input, host)?;
    // An indexed file's blobs are planned by kind and claimed range. An
    // unindexed file's are all read by the first phase that runs (the
    // relation read, or the way scan of a request with no relation), which
    // observes each blob's extent of every kind it holds; every later read
    // plans by those observations as an indexed one plans by claims.
    let (mut catalog, mut unindexed) = match schedules {
        crate::scan::classify::KindSchedules::Indexed {
            nodes,
            ways,
            relations,
        } => (
            Some(Catalog::Indexed([
                KindPlan::claimed(nodes, &indexes.nodes),
                KindPlan::claimed(ways, &indexes.ways),
                KindPlan::claimed(relations, &indexes.relations),
            ])),
            Vec::new(),
        ),
        crate::scan::classify::KindSchedules::Unindexed(blobs) => (None, blobs),
    };
    if ids.relation_ids.has_any() {
        host.invocation.marker("GETID_RELATIONS_START");
        match &catalog {
            Some(Catalog::Indexed([_, _, relations])) => {
                close_relations(
                    &shared_file,
                    &relations.schedule,
                    Some(&indexes.relations),
                    None,
                    ids,
                    &mut pulled,
                    host,
                )?;
            }
            Some(Catalog::Observed(_)) => {
                return Err(Error::internal(
                    "getid: the input was observed before its first read",
                ));
            }
            None => {
                let blobs = std::mem::take(&mut unindexed);
                let observed = close_relations(
                    &shared_file,
                    &blobs,
                    None,
                    Some(Observing::new(blobs.clone())),
                    ids,
                    &mut pulled,
                    host,
                )?
                .ok_or_else(|| Error::internal("getid: the relation read observed nothing"))?;
                catalog = Some(Catalog::Observed(observed));
            }
        }
        host.invocation.marker("GETID_RELATIONS_END");
        crate::debug::emit_mallinfo2(&host.invocation, "getid_after_relations");
    }

    // The way phase reads the requested ways and the pulled-in ones
    // alike, so the requested ones join the pulled set: selection and
    // tag stripping test `ids` first, so the overlap changes neither.
    pulled.way_ids.merge_from(&ids.way_ids);
    // The header, from a front read of the pinned input. Pass 2 needs it, and
    // so does a way phase that encodes ways: every blob of an indexed file,
    // and on an unindexed one only a blob holding no other kind, whose
    // selection is not final yet. Read early, a failure is still reported by
    // pass 2, and the way phase then only collects references.
    let read_header =
        || ElementReader::open_in(input, write.direct_reads, host).map(|r| r.header().clone());
    let early_header = pulled.way_ids.has_any().then(read_header);
    let limits = crate::commands::split::Limits::new(write.compression);
    let mut prepared = Prepared::default();
    if pulled.way_ids.has_any() {
        host.invocation.marker("GETID_WAYS_START");
        let preparation = match &early_header {
            Some(Ok(header)) => Some(WayPreparation {
                strip_tags: add.remove_tags,
                report_found,
                coords: crate::owned::WayCoords::of_input(header),
                limits: &limits,
                admission: Admission::new(prepared_bytes),
            }),
            _ => None,
        };
        match &catalog {
            // An unindexed file with no relation requested: this read is the
            // first, of every blob, and observes them.
            None => {
                let blobs = std::mem::take(&mut unindexed);
                host.invocation
                    .counter("getid_way_phase_blobs", blobs.len());
                let (observed, kept) = observing_way_read(
                    &shared_file,
                    Observing::new(blobs),
                    ids,
                    &mut pulled,
                    preparation.as_ref(),
                    host,
                )?;
                prepared = kept;
                catalog = Some(Catalog::Observed(observed));
            }
            Some(catalog) => {
                let selected = catalog.selecting(crate::ElementKind::Way, &pulled.way_ids, None)?;
                host.invocation
                    .counter("getid_way_phase_blobs", selected.len());
                match &preparation {
                    Some(preparation) => {
                        prepared = prepare_ways(
                            &shared_file,
                            &selected,
                            catalog.way_only_frames().as_ref(),
                            ids,
                            &mut pulled,
                            preparation,
                            host,
                        )?;
                    }
                    None => collect_way_nodes(&shared_file, &selected, &mut pulled, host)?,
                }
            }
        }
        host.invocation
            .counter("getid_prepared_way_blobs", prepared.len());
        host.invocation.marker("GETID_WAYS_END");
        crate::debug::emit_mallinfo2(&host.invocation, "getid_after_ways");
    }
    host.invocation.marker("GETID_PASS1_END");
    // Cheap one-time counts; give the pulled-set sizes before pass 2
    // starts so the counters survive a SIGKILL during pass 2. The way and
    // relation counts include requested IDs where the reference walk
    // reached them.
    host.invocation
        .counter("getid_dep_node_ids", pulled.node_ids.len());
    host.invocation
        .counter("getid_dep_way_ids", pulled.way_ids.len());
    host.invocation
        .counter("getid_dep_relation_ids", pulled.relation_ids.len());

    // Pass 2: write the requested and pulled-in elements, in file order,
    // from the blobs whose range holds one of them. A way blob the way
    // phase already encoded is written from memory. An unindexed file's
    // catalog lists each frame once, in file order, so a frame holding
    // several kinds is read once, when any of its kind ranges meets the IDs
    // of that kind.
    host.invocation.marker("GETID_PASS2_START");
    let schedule = match catalog {
        Some(catalog) => catalog.output(ids, &pulled)?,
        // Every request here names a way or a relation, so a phase ran.
        None => {
            return Err(Error::internal(
                "getid: no reference phase observed the unindexed input",
            ));
        }
    };
    host.invocation.counter("getid_pass2_blobs", schedule.len());
    let header = early_header.unwrap_or_else(read_header)?;
    let coords = crate::owned::WayCoords::of_input(&header);
    let mut writer = writer_from_header(
        output,
        write.compression,
        &header,
        &OutputFacts::carry(coords.rewritten()),
        overrides,
        write.backend,
        host,
    )?;

    let selection = IdSelection {
        ids,
        pulled: (!pulled.is_empty()).then_some(&pulled),
        include_matches: true,
        strip_tags: add.remove_tags,
        report_found,
    };
    write_ordered(
        &shared_file,
        &schedule,
        prepared,
        |buffer| {
            let mut bb = None;
            let mut output = Vec::new();
            let outcome = process_block(buffer, &mut bb, &mut output, &selection, coords)?;
            crate::commands::split::fit_blocks(&mut output, &limits)?;
            Ok((output, outcome))
        },
        |slot| {
            let outcome = match slot {
                Slot::Prepared(PreparedWays { frames, outcome }) => {
                    for frame in frames {
                        writer.write_encoded_frame(frame)?;
                    }
                    outcome
                }
                Slot::Read((blocks, outcome)) => {
                    for block in blocks {
                        writer.write_primitive_block_owned(block)?;
                    }
                    outcome
                }
            };
            stats.nodes_written += outcome.nodes;
            stats.ways_written += outcome.ways;
            stats.relations_written += outcome.relations;
            if let Some(found) = stats.found.as_mut() {
                for (kind, id) in outcome.found {
                    found.insert(kind, id);
                }
            }
            Ok(())
        },
        host,
    )?;

    writer.flush()?;
    host.invocation.marker("GETID_PASS2_END");
    Ok(stats)
}

/// Close the requested relations over their members into `pulled`: node
/// and way members of every relation reached, and the reached relations
/// themselves (any not requested), recursively through relations in
/// relations.
///
/// At most two reads of the relation blobs, whatever the nesting depth, as
/// osmium's `find_relations_in_relations` and
/// `find_nodes_and_ways_in_relations`. The first collects the requested
/// relations' members and every relation-to-relation edge of the other
/// relations; the closure is then walked in memory from the requested
/// relations' relation members (an explicit worklist, so a deep chain
/// cannot exhaust the stack, and a relation is expanded once, so a cycle
/// ends). The second runs only when the walk reached a relation that was
/// not requested, and collects those relations' node and way members. A
/// requested relation reached by the walk is not expanded again: the first
/// read already took all its members. The parent test reads only `ids`,
/// which nobody mutates, so which edges are kept does not depend on the
/// order blobs complete in. A reached relation joins `pulled` whether or
/// not the file holds it; pass 2 writes what exists.
///
/// The edge store holds one pair per relation member of a relation, file
/// wide, which is the price of the two-read bound (a fixed-point loop over
/// the relation blobs stores nothing but reads them once per nesting
/// level). It lives in its own anonymous mapping ([`EdgeStore`], which says
/// why), released as soon as the closure is walked. The per-blob edge
/// vectors the workers hand over are still `Vec`s, each bounded by one
/// blob.
///
/// Every member is followed by its exact signed ID, negative ones
/// included; osmium abs-folds a negative member (`positive_ref`), so for
/// a reference to `-N` it adds object `N`.
///
/// With `claims` (an indexed file, one claim per schedule entry), the first
/// read holds every relation blob to its exact claim and the second reads
/// only the blobs whose claimed range holds a reached relation. With
/// `observing` (an unindexed file: every blob, `schedule` its entries), the
/// first read records each blob's extent of every kind it holds, and the
/// second reads only the blobs whose observed relation extent holds a
/// reached relation; the observed file is returned. Both reads use scoped
/// ID/member validation. The shared tags-filter driver uses full
/// validation, so sharing the driver would be maintenance work and would
/// still require a distinct validation policy at each call site.
fn close_relations(
    shared_file: &InputFile,
    schedule: &[ScheduledBlob],
    claims: Option<&[crate::blob_meta::BlobIndex]>,
    mut observing: Option<Observing>,
    ids: &ElementIds,
    pulled: &mut ElementIds,
    host: &crate::host::Entered<'_>,
) -> Result<Option<Observed>> {
    let mut seeds: Vec<i64> = Vec::new();
    let mut edges = EdgeStore::default();
    let mut store_failed: Option<Error> = None;
    collect_relation_members(
        shared_file,
        schedule,
        claims,
        &ids.relation_ids,
        true,
        observing.is_some(),
        |position, refs, seen| {
            insert_all(&mut pulled.node_ids, refs.nodes);
            insert_all(&mut pulled.way_ids, refs.ways);
            seeds.extend(refs.relations);
            if store_failed.is_none()
                && let Err(e) = edges.extend(&refs.edges)
            {
                store_failed = Some(e);
            }
            if let (Some(observing), Some(seen)) = (observing.as_mut(), seen) {
                observing.install(position, seen);
            }
        },
        host,
    )?;
    if let Some(e) = store_failed {
        return Err(e);
    }
    let observed = observing.map(Observing::finish).transpose()?;

    host.invocation.counter("getid_relation_edges", edges.len());
    host.invocation
        .counter("getid_relation_edge_bytes", edges.mapped_bytes());
    let edges = edges.sorted();
    let mut added = false;
    let mut worklist = seeds;
    while let Some(id) = worklist.pop() {
        if ids.relation_ids.get(id) || !pulled.relation_ids.insert_if_new(id) {
            continue;
        }
        added = true;
        worklist.extend(edges.children(id));
    }
    drop(edges);

    // Two relation reads, never a frontier traversal that rereads only the
    // blobs each nesting level reaches: the relation reads take under
    // 0.3 s at planet, a small share of the command, and the edge store
    // already bounds them at two whatever the depth, so a per-level
    // traversal was refused.
    if added {
        let reached = match &observed {
            Some(observed) => observed
                .iter()
                .filter(|(_, seen)| meets(seen.relations, &pulled.relation_ids, None))
                .map(|(entry, _)| *entry)
                .collect(),
            None => in_claimed_range(
                schedule,
                claims.map(claimed_ranges).as_deref(),
                &pulled.relation_ids,
                None,
            )?,
        };
        host.invocation
            .counter("getid_reached_relation_blobs", reached.len());
        collect_relation_members(
            shared_file,
            &reached,
            None,
            &pulled.relation_ids,
            false,
            false,
            |_, refs, _| {
                insert_all(&mut pulled.node_ids, refs.nodes);
                insert_all(&mut pulled.way_ids, refs.ways);
            },
            host,
        )?;
    }
    Ok(observed)
}

/// Collect relation members and closure edges through the scoped validator.
/// With `observe`, each blob's extent of every kind it holds goes to
/// `merge` beside its references (an unindexed file's first full read); the
/// tally reads only IDs the scoped validator already checks.
#[allow(clippy::too_many_arguments)]
fn collect_relation_members(
    shared_file: &InputFile,
    schedule: &[ScheduledBlob],
    claims: Option<&[crate::blob_meta::BlobIndex]>,
    collect: &IdSet,
    seed_edges: bool,
    observe: bool,
    mut merge: impl FnMut(usize, RelationRefs, Option<KindExtents>),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    if let Some(claims) = claims
        && claims.len() != schedule.len()
    {
        return Err(Error::internal(
            "relation phase: claims do not match the schedule entry for entry",
        ));
    }
    crate::scan::classify::parallel_project_phase(
        shared_file,
        schedule,
        None,
        Vec::new,
        |position, buffer, relations| -> Result<(RelationRefs, Option<KindExtents>)> {
            let ((RelationSpans { .. }, tally), accepted) =
                buffer.project_ids_and_refs(|_, _| {
                    (
                        RelationSpans::new(&mut *relations),
                        observe.then(KindTally::default),
                    )
                })?;
            if let Some(claim) = claims.and_then(|c| c.get(position)) {
                let mut walk =
                    crate::blob_meta::ClaimWalk::new(Some(claim), crate::blob_meta::Order::Free);
                for relation in relations.iter() {
                    walk.observe(relation.id)?;
                }
                walk.finish()?;
            }
            let mut refs = RelationRefs::default();
            for relation in relations.iter() {
                let collected = collect.get(relation.id);
                if !collected && !seed_edges {
                    continue;
                }
                for member in relation.members(&accepted)? {
                    match member {
                        MemberId::Node(id) if collected => refs.nodes.push(id),
                        MemberId::Way(id) if collected => refs.ways.push(id),
                        MemberId::Relation(id) if seed_edges => {
                            if collected {
                                refs.relations.push(id);
                            } else {
                                refs.edges.push((relation.id, id));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok((refs, tally.map(|t| t.seen)))
        },
        |position, (refs, seen)| merge(position, refs, seen),
        host,
    )
}

/// The entries of `schedule` whose ID range holds an ID of `set` or of
/// `also`, in schedule order; every entry when `ranges` is `None` (an
/// unindexed file a phase reads before any observation). `ranges` holds one
/// range per entry: an indexed blob's claimed range, or the extent of the
/// kind an earlier phase observed in an unindexed blob. Each entry is
/// tested on its own range, so overlapping ranges and an ID repeated across
/// blobs select every blob that may hold it.
fn in_claimed_range(
    schedule: &[ScheduledBlob],
    ranges: Option<&[(i64, i64)]>,
    set: &IdSet,
    also: Option<&IdSet>,
) -> Result<Vec<ScheduledBlob>> {
    let Some(ranges) = ranges else {
        return Ok(schedule.to_vec());
    };
    if ranges.len() != schedule.len() {
        return Err(Error::internal(
            "getid: blob ranges do not match the schedule entry for entry",
        ));
    }
    Ok(schedule
        .iter()
        .zip(ranges)
        .filter(|&(_, &(lo, hi))| {
            set.any_in_numeric_range(lo, hi) || also.is_some_and(|a| a.any_in_numeric_range(lo, hi))
        })
        .map(|(entry, _)| *entry)
        .collect())
}

/// Each claim's ID range, in order.
fn claimed_ranges(claims: &[crate::blob_meta::BlobIndex]) -> Vec<(i64, i64)> {
    claims.iter().map(|c| (c.min_id, c.max_id)).collect()
}

/// The first full read of an unindexed file, collecting what it observes
/// of each blob.
type Observing = crate::scan::classify::Observing<ScheduledBlob, KindExtents>;

/// An unindexed file's blobs, each bound to what the first read observed.
type Observed = crate::scan::classify::ObservedFile<ScheduledBlob, KindExtents>;

/// One kind's blobs and their ID ranges (claimed or observed), one per
/// entry, for the phases that select blobs by range.
struct KindPlan {
    schedule: Vec<ScheduledBlob>,
    ranges: Vec<(i64, i64)>,
}

impl KindPlan {
    fn claimed(schedule: Vec<ScheduledBlob>, claims: &[crate::blob_meta::BlobIndex]) -> Self {
        Self {
            ranges: claimed_ranges(claims),
            schedule,
        }
    }

    fn selecting(&self, set: &IdSet, also: Option<&IdSet>) -> Result<Vec<ScheduledBlob>> {
        in_claimed_range(&self.schedule, Some(&self.ranges), set, also)
    }
}

/// Whether an observed `extent` may hold an ID of `set` or of `also`.
fn meets(extent: crate::scan::classify::Extent, set: &IdSet, also: Option<&IdSet>) -> bool {
    extent.is_some_and(|(lo, hi)| {
        set.any_in_numeric_range(lo, hi) || also.is_some_and(|a| a.any_in_numeric_range(lo, hi))
    })
}

/// What the reference reads and pass 2 select blobs from: an indexed file's
/// blobs by kind with their claimed ranges, or an unindexed file's every
/// blob, in file order, each beside the kinds and ID extents the first read
/// observed in it (bound once, so no later read pairs them by position).
enum Catalog {
    Indexed([KindPlan; 3]),
    Observed(Observed),
}

impl Catalog {
    /// The frames among `kind`'s selected blobs whose output may be encoded
    /// by the way read: on an unindexed file only those holding no other
    /// kind (another kind's selection is not final there); `None` for every
    /// frame (an indexed file holds one kind per blob).
    fn way_only_frames(&self) -> Option<rustc_hash::FxHashSet<u64>> {
        match self {
            Self::Indexed(_) => None,
            Self::Observed(observed) => Some(
                observed
                    .iter()
                    .filter(|(_, seen)| {
                        seen.ways.is_some() && seen.nodes.is_none() && seen.relations.is_none()
                    })
                    .map(|(entry, _)| entry.frame_start())
                    .collect(),
            ),
        }
    }

    /// The blobs of `kind` whose range may hold an ID of `set` or `also`,
    /// in file order.
    fn selecting(
        &self,
        kind: crate::ElementKind,
        set: &IdSet,
        also: Option<&IdSet>,
    ) -> Result<Vec<ScheduledBlob>> {
        match self {
            Self::Indexed(plans) => plans[usize::from(kind.ordinal())].selecting(set, also),
            Self::Observed(catalog) => Ok(catalog
                .iter()
                .filter(|(_, seen)| meets(seen.of(kind), set, also))
                .map(|(entry, _)| *entry)
                .collect()),
        }
    }

    /// Pass 2's schedule: every blob whose range of a kind may hold a
    /// requested or pulled-in ID of that kind, once, in file order.
    fn output(&self, ids: &ElementIds, pulled: &ElementIds) -> Result<Vec<ScheduledBlob>> {
        const KINDS: [crate::ElementKind; 3] = [
            crate::ElementKind::Node,
            crate::ElementKind::Way,
            crate::ElementKind::Relation,
        ];
        match self {
            Self::Indexed(_) => {
                // One kind per indexed blob, so no blob is in two lists.
                let mut schedule = Vec::new();
                for kind in KINDS {
                    schedule.extend(self.selecting(kind, ids.of(kind), Some(pulled.of(kind)))?);
                }
                schedule.sort_unstable_by_key(ScheduledBlob::frame_start);
                Ok(schedule)
            }
            Self::Observed(catalog) => Ok(catalog
                .iter()
                .filter(|(_, seen)| {
                    KINDS
                        .into_iter()
                        .any(|kind| meets(seen.of(kind), ids.of(kind), Some(pulled.of(kind))))
                })
                .map(|(entry, _)| *entry)
                .collect()),
        }
    }
}

/// Add the node refs of every way in `pulled.way_ids` to `pulled.node_ids`.
///
/// Each blob projects `WaySpans` for those ways. After acceptance, their
/// refs are decoded, sorted and deduplicated into a
/// per-blob vector, which the consumer inserts into the one node set. A
/// per-worker set would hold up to one node-range bitmap per worker on a
/// broad query (`-I` naming every way); the per-blob vector is bounded by
/// one blob's refs and empty for almost every blob of a narrow one.
fn collect_way_nodes(
    shared_file: &InputFile,
    schedule: &[ScheduledBlob],
    pulled: &mut ElementIds,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let ElementIds {
        node_ids, way_ids, ..
    } = pulled;
    let way_ids = &*way_ids;
    crate::scan::classify::parallel_project_phase(
        shared_file,
        schedule,
        None,
        Vec::new,
        |_, buffer, ways| way_refs(buffer, way_ids, ways),
        |_seq, refs| {
            insert_all(node_ids, refs);
        },
        host,
    )
}

/// The way read of a request naming no relation on an unindexed file, its
/// first and only full read: each blob is classified once, its kinds and ID
/// extents observed from that, and then, from the same inflated bytes, a
/// blob holding only ways has its selected ways encoded (with
/// `preparation`, while the admission has room; the way selection is final
/// here), any other its selected ways' references collected. The classify
/// makes the scoped checks the reference projection makes, so the verdict
/// on a blob is the same.
fn observing_way_read(
    shared_file: &InputFile,
    mut observing: Observing,
    ids: &ElementIds,
    pulled: &mut ElementIds,
    preparation: Option<&WayPreparation<'_>>,
    host: &crate::host::Entered<'_>,
) -> Result<(Observed, Prepared<PreparedWays>)> {
    let schedule = observing.entries().to_vec();
    // The nodes grow while the workers read the rest of the set.
    let mut node_ids = std::mem::take(&mut pulled.node_ids);
    let selection = IdSelection {
        ids,
        pulled: Some(pulled),
        include_matches: true,
        strip_tags: preparation.is_some_and(|p| p.strip_tags),
        report_found: preparation.is_some_and(|p| p.report_found),
    };
    let metrics = &host.invocation.metrics().writer;
    let mut prepared = Prepared::default();
    crate::scan::classify::parallel_project_phase(
        shared_file,
        &schedule,
        None,
        || (),
        |_, buffer, ()| {
            let block = buffer.for_selection()?;
            let classified = block.classify()?;
            let seen = classified.observe_kinds();
            let only_ways = classified.element_kinds().single() == Some(ElementKind::Way);
            // Prepared only where pass 2 will read the blob: its way extent
            // may hold a requested or pulled-in way, the test pass 2 applies.
            let selected = meets(seen.ways, &pulled.way_ids, None);
            if let Some(preparation) = preparation
                && only_ways
                && selected
                && preparation.admission.is_open()
            {
                let (refs, output) = prepare_way_blob(block, &selection, preparation, metrics)?;
                return Ok((refs, output, seen));
            }
            let mut refs: Vec<i64> = Vec::new();
            for way in classified.ways() {
                if pulled.way_ids.get(way.id()) {
                    refs.extend(way.refs());
                }
            }
            refs.sort_unstable();
            refs.dedup();
            Ok((refs, None, seen))
        },
        |position, (refs, output, seen)| {
            insert_all(&mut node_ids, refs);
            observing.install(position, seen);
            if let Some(output) = output {
                prepared.insert(schedule[position].frame_start(), output);
            }
        },
        host,
    )?;
    pulled.node_ids = node_ids;
    Ok((observing.finish()?, prepared))
}

/// The distinct node refs of one blob's ways in `way_ids`.
fn way_refs(buffer: BlockBuffer<'_>, way_ids: &IdSet, ways: &mut Vec<WaySpan>) -> Result<Vec<i64>> {
    let (WaySpans { .. }, accepted) =
        buffer.project_ids_and_refs(|_, _| WaySpans::new(Some(way_ids), &mut *ways))?;
    let mut refs: Vec<i64> = Vec::new();
    for way in ways.iter() {
        refs.extend(way.refs(&accepted)?);
    }
    refs.sort_unstable();
    refs.dedup();
    Ok(refs)
}

/// One way blob's share of the output, as pass 2 would write it.
struct PreparedWays {
    frames: Vec<crate::writer::EncodedFrame>,
    outcome: BlockOutcome,
}

/// What [`prepare_ways`] needs to encode ways as pass 2 does.
struct WayPreparation<'a> {
    strip_tags: bool,
    report_found: bool,
    coords: crate::owned::WayCoords,
    limits: &'a crate::commands::split::Limits,
    admission: Admission,
}

/// [`collect_way_nodes`], encoding the selected ways in the same walk. The
/// way selection is final here, so the output of a blob holding only ways
/// is too: every blob of an indexed file, and on an unindexed one the
/// frames in `only` (the rest only give their references, as every blob
/// does once the admission closes).
fn prepare_ways(
    shared_file: &InputFile,
    schedule: &[ScheduledBlob],
    only: Option<&rustc_hash::FxHashSet<u64>>,
    ids: &ElementIds,
    pulled: &mut ElementIds,
    preparation: &WayPreparation<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<Prepared<PreparedWays>> {
    // The nodes grow while the workers read the rest of the set.
    let mut node_ids = std::mem::take(&mut pulled.node_ids);
    let selection = IdSelection {
        ids,
        pulled: Some(pulled),
        include_matches: true,
        strip_tags: preparation.strip_tags,
        report_found: preparation.report_found,
    };
    let metrics = &host.invocation.metrics().writer;
    let mut prepared = Prepared::default();
    crate::scan::classify::parallel_project_phase(
        shared_file,
        schedule,
        None,
        Vec::new,
        |position, buffer, ways| {
            let eligible = only.is_none_or(|only| only.contains(&schedule[position].frame_start()));
            if eligible && preparation.admission.is_open() {
                prepare_way_blob(buffer.for_selection()?, &selection, preparation, metrics)
            } else {
                Ok((way_refs(buffer, &pulled.way_ids, ways)?, None))
            }
        },
        |seq, (refs, output)| {
            insert_all(&mut node_ids, refs);
            if let Some(output) = output {
                prepared.insert(schedule[seq].frame_start(), output);
            }
        },
        host,
    )?;
    pulled.node_ids = node_ids;
    Ok(prepared)
}

/// One way blob's node refs, and its output if that could be encoded and kept.
///
/// Only a failure the reference read would meet is reported. Anything else
/// wrong with a way being written is left for pass 2, which then reads the blob
/// and fails in its turn.
fn prepare_way_blob(
    block: SelectionBlock,
    selection: &IdSelection<'_>,
    preparation: &WayPreparation<'_>,
    metrics: &crate::write::metrics::WriterMetrics,
) -> Result<(Vec<i64>, Option<PreparedWays>)> {
    let mut refs: Vec<i64> = Vec::new();
    let mut blocks = Vec::new();
    let encoded = process_selection(
        &block,
        &mut None,
        &mut blocks,
        selection,
        preparation.coords,
        |way| refs.extend(way.refs()),
    );
    if encoded.is_err() {
        // The same checks as `project_ids_and_refs`, so the same verdict.
        refs.clear();
        for way in block.classify()?.ways() {
            if !matches!(
                selection.select(ElementKind::Way, way.id()),
                Selection::Discard
            ) {
                refs.extend(way.refs());
            }
        }
    }
    // Back to the pool before the output is compressed.
    drop(block);
    refs.sort_unstable();
    refs.dedup();

    let framed = encoded.and_then(|outcome| {
        crate::commands::split::fit_blocks(&mut blocks, preparation.limits)?;
        if blocks.iter().any(may_lose_tag_index) {
            return Ok(None);
        }
        let frames = crate::commands::split::frame_fitted(blocks, preparation.limits, metrics)?;
        Ok(Some(PreparedWays { frames, outcome }))
    });
    let output = framed
        .ok()
        .flatten()
        .filter(|output| preparation.admission.admit(output.retained_bytes()));
    Ok((refs, output))
}

impl PreparedWays {
    fn retained_bytes(&self) -> usize {
        size_of::<(u64, Self)>()
            + self.frames.capacity() * size_of::<crate::writer::EncodedFrame>()
            + self.outcome.found.capacity() * size_of::<(ElementKind, i64)>()
            + self
                .frames
                .iter()
                .map(crate::writer::EncodedFrame::capacity)
                .sum::<usize>()
    }
}

struct IdSelection<'a> {
    ids: &'a ElementIds,
    pulled: Option<&'a ElementIds>,
    include_matches: bool,
    strip_tags: bool,
    report_found: bool,
}

impl IdSelection<'_> {
    fn select(&self, kind: ElementKind, id: i64) -> Selection {
        let requested = self.ids.of(kind).get(id);
        let selected = requested || self.pulled.is_some_and(|p| p.of(kind).get(id));
        if selected == self.include_matches {
            Selection::retain(!self.strip_tags || requested)
        } else {
            Selection::Discard
        }
    }

    fn may_select_nodes(&self) -> bool {
        !self.include_matches
            || self.ids.node_ids.has_any()
            || self.pulled.is_some_and(|p| p.node_ids.has_any())
    }
}

/// An element's kind and ID.
pub(super) fn element_key(element: &Element<'_>) -> (ElementKind, i64) {
    match element {
        Element::DenseNode(dn) => (ElementKind::Node, dn.id()),
        Element::Node(n) => (ElementKind::Node, n.id()),
        Element::Way(w) => (ElementKind::Way, w.id()),
        Element::Relation(r) => (ElementKind::Relation, r.id()),
    }
}

/// Re-encode the selection in source order. The builder is allocated at the
/// first element written, since most blobs of a query have none.
fn process_block(
    buffer: BlockBuffer<'_>,
    bb: &mut Option<BlockBuilder>,
    output: &mut Vec<OwnedBlock>,
    selection: &IdSelection<'_>,
    coords: crate::owned::WayCoords,
) -> Result<BlockOutcome> {
    process_selection(
        &buffer.for_selection()?,
        bb,
        output,
        selection,
        coords,
        |_| (),
    )
}

/// [`process_block`] on a framed block, also handing over each way written.
fn process_selection(
    block: &SelectionBlock,
    bb: &mut Option<BlockBuilder>,
    output: &mut Vec<OwnedBlock>,
    selection: &IdSelection<'_>,
    coords: crate::owned::WayCoords,
    mut on_way: impl FnMut(&crate::Way<'_>),
) -> Result<BlockOutcome> {
    let mut outcome = BlockOutcome::default();
    let mut encoder = SelectedEncoder::new(coords);
    block.visit_matching(
        selection.may_select_nodes(),
        |kind, id| selection.select(kind, id),
        None::<&fn(SelectionRefs<'_>) -> bool>,
        |element, keep_tags| {
            let (kind, id) = element_key(&element);
            if selection.report_found && selection.include_matches && selection.ids.of(kind).get(id)
            {
                outcome.found.push((kind, id));
            }
            if let Element::Way(way) = &element {
                on_way(way);
            }
            encoder.write(
                bb.get_or_insert_with(BlockBuilder::new),
                output,
                &element,
                keep_tags,
            )?;
            match kind {
                ElementKind::Node => outcome.nodes += 1,
                ElementKind::Way => outcome.ways += 1,
                ElementKind::Relation => outcome.relations += 1,
            }
            Ok(())
        },
    )?;
    if let Some(bb) = bb {
        flush_local(bb, output)?;
    }
    Ok(outcome)
}

/// Reusable re-encoding scratch for the ID and parent selectors.
pub(super) struct SelectedEncoder<'a> {
    coords: crate::owned::WayCoords,
    way: crate::owned::WayScratch,
    members: Vec<MemberData<'a>>,
}

impl<'a> SelectedEncoder<'a> {
    pub(super) fn new(coords: crate::owned::WayCoords) -> Self {
        Self {
            coords,
            way: crate::owned::WayScratch::default(),
            members: Vec::new(),
        }
    }

    pub(super) fn write(
        &mut self,
        bb: &mut BlockBuilder,
        output: &mut Vec<OwnedBlock>,
        element: &Element<'a>,
        keep_tags: bool,
    ) -> Result<()> {
        match element {
            Element::DenseNode(dn) => {
                ensure_node_capacity_local(bb, output)?;
                let meta = dense_node_metadata(dn)?;
                bb.add_node_dense(
                    dn.id(),
                    dn.decimicro_lat()?,
                    dn.decimicro_lon()?,
                    keep_tags.then(|| dn.tags()).into_iter().flatten(),
                    meta.as_ref(),
                );
            }
            Element::Node(n) => {
                ensure_node_capacity_local(bb, output)?;
                let meta = element_metadata(ElementKind::Node, n.id(), &n.info())?;
                bb.add_node_partial(
                    n.id(),
                    n.decimicro_lat()?,
                    n.decimicro_lon()?,
                    keep_tags.then(|| n.tags()).into_iter().flatten(),
                    meta.as_ref(),
                );
            }
            Element::Way(w) => {
                ensure_way_capacity_local(bb, output)?;
                self.way.prepare(w, self.coords)?;
                let meta = element_metadata(ElementKind::Way, w.id(), &w.info())?;
                self.way.write(
                    bb,
                    keep_tags.then(|| w.tags()).into_iter().flatten(),
                    meta.as_ref(),
                );
            }
            Element::Relation(r) => {
                ensure_relation_capacity_local(bb, output)?;
                r.members_into(&mut self.members)?;
                let meta = element_metadata(ElementKind::Relation, r.id(), &r.info())?;
                bb.add_relation_partial(
                    r.id(),
                    keep_tags.then(|| r.tags()).into_iter().flatten(),
                    &self.members,
                    meta.as_ref(),
                );
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// Tests use `unwrap()` throughout because panicking is the correct failure mode
// for unit tests -- it immediately fails the test with a clear backtrace pointing
// to the exact call site. Propagating Results via `-> Result<()>` in tests would
// lose the backtrace and produce less actionable error messages. The crate-wide
// `unwrap_used = "deny"` lint is designed for production code where panics are
// unacceptable; test code is exempt via this module-level allow.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemberId;
    use crate::writer::Compression;

    #[test]
    fn parse_node_id() {
        let (prefix, id) = parse_id_spec("n123", None).unwrap();
        assert_eq!(prefix, ElementKind::Node);
        assert_eq!(id, 123);
    }

    #[test]
    fn parse_way_id() {
        let (prefix, id) = parse_id_spec("w456", None).unwrap();
        assert_eq!(prefix, ElementKind::Way);
        assert_eq!(id, 456);
    }

    #[test]
    fn parse_relation_id() {
        let (prefix, id) = parse_id_spec("r789", None).unwrap();
        assert_eq!(prefix, ElementKind::Relation);
        assert_eq!(id, 789);
    }

    #[test]
    fn element_ref_parser_accepts_short_and_named_types() {
        for (spec, kind, id) in [
            ("n123", ElementKind::Node, 123),
            ("node/123", ElementKind::Node, 123),
            ("w456", ElementKind::Way, 456),
            ("way/456", ElementKind::Way, 456),
            ("r789", ElementKind::Relation, 789),
            ("relation/789", ElementKind::Relation, 789),
            ("node/-5", ElementKind::Node, -5),
        ] {
            let element_ref = spec.parse::<ElementRef>().unwrap();
            assert_eq!(element_ref.kind, kind);
            assert_eq!(element_ref.id, id);
        }
    }

    #[test]
    fn parse_large_id() {
        let (prefix, id) = parse_id_spec("n9876543210", None).unwrap();
        assert_eq!(prefix, ElementKind::Node);
        assert_eq!(id, 9_876_543_210);
    }

    #[test]
    fn parse_invalid_prefix() {
        crate::test_support::assert_err_kind!(
            parse_id_spec("x123", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("expected prefix"),
        );
    }

    #[test]
    fn parse_missing_number() {
        crate::test_support::assert_err_kind!(
            parse_id_spec("n", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("prefix + number"),
        );
    }

    #[test]
    fn parse_bad_number() {
        crate::test_support::assert_err_kind!(
            parse_id_spec("nabc", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("is not an integer"),
        );
    }

    #[test]
    fn parse_too_short() {
        crate::test_support::assert_err_kind!(
            parse_id_spec("n", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("prefix + number"),
        );
        crate::test_support::assert_err_kind!(
            parse_id_spec("", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("prefix + number"),
        );
    }

    /// osmium's `read_id_file`: strip spaces, cut at the first space or `#`,
    /// skip empty. The previous reader honoured `#` only at line start, so
    /// `n123 # note` was an error here and `n123` in osmium.
    #[test]
    fn id_file_token_follows_the_osmium_reader() {
        assert_eq!(id_file_token("n123"), Some("n123"));
        assert_eq!(id_file_token("  n123  "), Some("n123"));
        assert_eq!(id_file_token("n123 # note"), Some("n123"));
        assert_eq!(id_file_token("n123#note"), Some("n123"));
        assert_eq!(id_file_token("n123 w456"), Some("n123"));
        assert_eq!(id_file_token("# comment"), None);
        assert_eq!(id_file_token("   # indented comment"), None);
        assert_eq!(id_file_token(""), None);
        assert_eq!(id_file_token("   "), None);
        // CRLF line endings: one trailing CR is a line ending, not id text.
        assert_eq!(id_file_token("n123\r"), Some("n123"));
        assert_eq!(id_file_token("n123#c\r"), Some("n123"));
        assert_eq!(id_file_token("\r"), None);
        // Tabs are not whitespace here, as in osmium: the token keeps them
        // and fails to parse.
        assert_eq!(id_file_token("\tn123"), Some("\tn123"));
        crate::test_support::assert_err_kind!(
            parse_id_spec("\tn123", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("expected prefix"),
        );
        crate::test_support::assert_err_kind!(
            parse_id_spec("n123\t", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("is not an integer"),
        );
    }

    #[test]
    fn id_file_inline_comments_and_crlf() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("ids.txt");
        std::fs::write(
            &path,
            "# header\r\nn1 # first\r\nw10#way\r\n\r\n  r7  extra\r\n",
        )
        .unwrap();
        let ids = parse_ids_from_file(&path).unwrap();
        assert!(ids.node_ids.get(1));
        assert!(ids.way_ids.get(10));
        assert!(ids.relation_ids.get(7));
        assert!(!ids.node_ids.get(7));

        std::fs::write(&path, "n1\n\tn2\n").unwrap();
        crate::test_support::assert_err_kind!(
            parse_ids_from_file(&path),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("invalid id file"),
            "a tab-led id is an illegal id, as in osmium"
        );
    }

    #[test]
    fn parse_ids_mixed() {
        let specs: Vec<String> = vec!["n1", "n2", "w10", "r100"]
            .into_iter()
            .map(ToString::to_string)
            .collect();
        let set = parse_ids(&specs).unwrap();
        assert!(set.node_ids.get(1));
        assert!(set.node_ids.get(2));
        assert!(!set.node_ids.get(3));
        assert!(set.way_ids.get(10));
        assert!(set.relation_ids.get(100));
    }

    #[test]
    fn parse_ids_accept_named_type_forms() {
        let specs: Vec<String> = vec!["node/1", "way/10", "relation/100"]
            .into_iter()
            .map(ToString::to_string)
            .collect();
        let set = parse_ids(&specs).unwrap();
        assert!(set.node_ids.get(1));
        assert!(set.way_ids.get(10));
        assert!(set.relation_ids.get(100));
    }

    #[test]
    fn parse_bare_id_with_default_type_node() {
        let (prefix, id) = parse_id_spec("42", Some(ElementKind::Node)).unwrap();
        assert_eq!(prefix, ElementKind::Node);
        assert_eq!(id, 42);
    }

    #[test]
    fn parse_ids_bare_with_default_type_way() {
        let specs: Vec<String> = vec!["1", "2", "w10", "r100"]
            .into_iter()
            .map(ToString::to_string)
            .collect();
        let set = parse_ids_with_default_type(&specs, Some(ElementKind::Way)).unwrap();
        assert!(!set.node_ids.has_any());
        assert!(set.way_ids.get(1));
        assert!(set.way_ids.get(2));
        assert!(set.way_ids.get(10));
        assert!(set.relation_ids.get(100));
    }

    #[test]
    fn parse_ids_bare_without_default_type_errors() {
        let specs: Vec<String> = vec!["123".to_string()];
        crate::test_support::assert_err_kind!(
            parse_ids_with_default_type(&specs, None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("expected prefix"),
        );
    }

    #[test]
    fn parse_accepts_every_signed_id() {
        assert_eq!(parse_id_spec("n-1", None).unwrap(), (ElementKind::Node, -1));
        assert_eq!(
            parse_id_spec("w-42", None).unwrap(),
            (ElementKind::Way, -42)
        );
        assert_eq!(
            parse_id_spec("relation/-7", None).unwrap(),
            (ElementKind::Relation, -7)
        );
        assert_eq!(
            parse_id_spec("-5", Some(ElementKind::Node)).unwrap(),
            (ElementKind::Node, -5)
        );
        assert_eq!(
            parse_id_spec("n-9223372036854775808", None).unwrap(),
            (ElementKind::Node, i64::MIN)
        );
        assert_eq!(
            parse_id_spec("w9223372036854775807", None).unwrap(),
            (ElementKind::Way, i64::MAX)
        );
        // One past either extreme is still a bad number.
        crate::test_support::assert_err_kind!(
            parse_id_spec("n-9223372036854775809", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("is not an integer"),
        );
        crate::test_support::assert_err_kind!(
            parse_id_spec("-", Some(ElementKind::Node)),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("bad number"),
        );
        // A source holding only negative IDs is not an empty request.
        let ids = parse_ids(&["n-3".to_owned()]).unwrap();
        assert!(!ids.is_empty());
        assert!(ids.node_ids.get(-3) && !ids.node_ids.get(3));
    }

    /// Write one sorted node blob per slice, every blob indexed.
    fn write_node_blobs(path: &Path, blobs: &[&[i64]]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(
                &crate::block_builder::HeaderBuilder::new()
                    .sorted()
                    .build()
                    .unwrap(),
            )
            .unwrap();
        let mut block = BlockBuilder::new();
        for ids in blobs {
            for &id in *ids {
                block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            }
            writer
                .write_primitive_block(block.take().unwrap().unwrap())
                .unwrap();
        }
        writer.flush().unwrap();
    }

    /// The IDs of `path` in file order, unsorted.
    fn ids_in_file_order(path: &Path) -> Vec<i64> {
        let mut found = Vec::new();
        ElementReader::open_in(path, false, &crate::host::Host::for_tests().entered())
            .unwrap()
            .for_each(|element| found.push(element_key(&element).1))
            .unwrap();
        found
    }

    /// The include scan selects negative IDs exactly, through the signed
    /// numeric range prefilter: in a zero-and-negatives blob, a
    /// negative-only blob, a blob straddling zero and a blob holding both
    /// `i64` extremes (one dense run, so the output's delta wraps). A query
    /// inside a negative-only blob's range that names no element of it, and
    /// one outside every range, select nothing; no magnitude twin leaks in.
    #[test]
    fn include_scans_select_negative_ids_exactly() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_node_blobs(
            &input,
            &[
                &[0, -1, -2],
                &[-5, -7, -9],
                &[-11, i64::MIN, 1, 2],
                &[7, i64::MAX],
            ],
        );
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        assert_eq!(
            ids_from_both_scans(&input, &["n-7", "n2", "n-1"], &host),
            vec![-7, -1, 2]
        );
        assert_eq!(
            ids_from_both_scans(&input, &["n-6"], &host),
            Vec::<i64>::new()
        );
        assert_eq!(
            ids_from_both_scans(&input, &["n-100"], &host),
            Vec::<i64>::new()
        );
        assert_eq!(
            ids_from_both_scans(
                &input,
                &["n-9223372036854775808", "n9223372036854775807"],
                &host
            ),
            vec![i64::MIN, i64::MAX]
        );
        // The emitted order is the input's canonical order.
        let query = parse_ids(&[
            "n9223372036854775807".to_owned(),
            "n-9223372036854775808".to_owned(),
            "n-11".to_owned(),
            "n0".to_owned(),
        ])
        .unwrap();
        let output = dir.path().join("ordered.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap()
        .bind(&host.invocation)
        .unwrap();
        scan_by_id(
            &PinnedInput::pin(&input, &host).unwrap(),
            &staged,
            id_selection(&query),
            true,
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            &host,
        )
        .unwrap();
        staged.publish().unwrap();
        assert_eq!(ids_in_file_order(&output), vec![0, -11, i64::MIN, i64::MAX]);
    }

    /// `--add-referenced` follows a closure through negative relations:
    /// `r9 -> r-1 -> r-2 -> r9` (a cycle), where `r-1` and `r-2` are not
    /// requested, so the walk reaches `r-2` only through an edge whose
    /// parent is negative, and `n-4` and `w-3` (with its node `n-6`) are
    /// reachable only through `r-2`; `n4` comes in as `w-3`'s second ref.
    /// The magnitude twins `w3`, `n6` and `r2` are present and must stay
    /// out.
    #[test]
    fn add_referenced_follows_negative_relations_and_refs() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("closure.pbf");
        let file = std::fs::File::create(&input).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(
                &crate::block_builder::HeaderBuilder::new()
                    .sorted()
                    .build()
                    .unwrap(),
            )
            .unwrap();
        let mut block = BlockBuilder::new();
        for id in [-4, -6, 4, 6] {
            block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
        }
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        block.add_way(-3, std::iter::empty::<(&str, &str)>(), &[-6, 4], None);
        block.add_way(3, std::iter::empty::<(&str, &str)>(), &[6], None);
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        let member = |id| MemberData { id, role: "" };
        let empty = std::iter::empty::<(&str, &str)>;
        block.add_relation(-1, empty(), &[member(MemberId::Relation(-2))], None);
        block.add_relation(
            -2,
            empty(),
            &[
                member(MemberId::Node(-4)),
                member(MemberId::Way(-3)),
                member(MemberId::Relation(9)),
            ],
            None,
        );
        block.add_relation(2, empty(), &[member(MemberId::Node(6))], None);
        block.add_relation(9, empty(), &[member(MemberId::Relation(-1))], None);
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();

        let ids = parse_ids(&["r9".to_owned()]).unwrap();
        let output = dir.path().join("output.pbf");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap()
        .bind(&host.invocation)
        .unwrap();
        getid_with_refs(
            &PinnedInput::pin(&input, &host).unwrap(),
            &staged,
            &ids,
            &AddReferenced { remove_tags: false },
            false,
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            &host,
        )
        .unwrap();
        staged.publish().unwrap();
        // Nodes -4, -6, 4 (w-3's second ref), way -3, relations -1, -2, 9.
        assert_eq!(ids_in_file_order(&output), vec![-4, -6, 4, -3, -1, -2, 9]);
    }

    /// Write a node block, then optionally a way block, which can be written
    /// without indexdata to model a partially indexed input.
    fn write_blocks(
        path: &Path,
        node_ids: &[i64],
        way: Option<(i64, &[i64])>,
        index_way_blob: bool,
    ) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(
                &crate::block_builder::HeaderBuilder::new()
                    .sorted()
                    .build()
                    .unwrap(),
            )
            .unwrap();
        let mut block = BlockBuilder::new();
        for &id in node_ids {
            block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
        }
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        if let Some((way_id, refs)) = way {
            block.add_way(way_id, std::iter::empty::<(&str, &str)>(), refs, None);
            let bytes = block.take().unwrap().unwrap();
            if index_way_blob {
                writer.write_primitive_block(bytes).unwrap();
            } else {
                writer.write_primitive_block_no_indexdata(bytes).unwrap();
            }
        }
        writer.flush().unwrap();
    }

    fn read_ids(path: &Path, host: &crate::host::Entered<'_>) -> Vec<i64> {
        let mut found = Vec::new();
        ElementReader::open_in(path, false, host)
            .unwrap()
            .for_each(|element| match element {
                Element::DenseNode(node) => found.push(node.id()),
                Element::Node(node) => found.push(node.id()),
                Element::Way(way) => found.push(way.id()),
                Element::Relation(relation) => found.push(relation.id()),
            })
            .unwrap();
        found.sort_unstable();
        found
    }

    #[test]
    fn with_refs_writes_referenced_elements() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2, 3], Some((10, &[1, 2])), true);
        let ids = parse_ids(&["w10".to_owned()]).unwrap();
        let add = AddReferenced { remove_tags: false };
        let output = dir.path().join("output.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let staged = staged.bind(&host.invocation).unwrap();
        getid_with_refs(
            &PinnedInput::pin(&input, &host).unwrap(),
            &staged,
            &ids,
            &add,
            false,
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            &host,
        )
        .unwrap();
        staged.publish().unwrap();
        assert_eq!(
            read_ids(&output, &crate::host::Host::for_tests().entered()),
            vec![1, 2, 10]
        );
    }

    /// How many way blobs a run kept the output of.
    #[derive(Default)]
    struct Kept(std::sync::atomic::AtomicI64);

    impl crate::debug::InstrumentSink for Kept {
        fn marker(&self, _: &str) {}
        fn counter(&self, name: &str, value: i64) {
            if name == "getid_prepared_way_blobs" {
                self.0.store(value, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Ways kept from the way phase, all or only some of them, give the file
    /// and the counts that reading every way blob again gives. The last way
    /// blob repeats a way of the first.
    #[test]
    fn prepared_ways_write_what_a_second_read_writes() {
        use crate::block_builder::HeaderBuilder;
        use crate::read::wire_fixtures::{Group, block, dense, relation, way};

        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let mut writer = PbfWriter::new(std::fs::File::create(&input).unwrap(), Compression::None);
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        let strings = ["", "k", "v"];
        let mut groups = vec![Group {
            dense: Some(dense(&[(1, 0, 0), (2, 0, 0), (3, 0, 0)], &[])),
            ..Group::default()
        }];
        for ways in [[20, 21], [22, 23], [24, 20]] {
            groups.push(Group {
                ways: ways
                    .iter()
                    .map(|&id| way(id, &[1 + id % 3], (1, 2)))
                    .collect(),
                ..Group::default()
            });
        }
        groups.push(Group {
            relations: vec![relation(40, &[(0, 22, 1)])],
            ..Group::default()
        });
        for group in groups {
            writer
                .write_primitive_block(&block(&strings, &[group]))
                .unwrap();
        }
        writer.flush().unwrap();

        let ids = parse_ids(&["w20".to_owned(), "w24".to_owned(), "r40".to_owned()]).unwrap();
        let run = |budget: usize, remove_tags: bool, compression: Compression| {
            let kept = std::sync::Arc::new(Kept::default());
            let host = crate::host::Host {
                invocation: crate::host::Invocation::with_sink(std::sync::Arc::clone(&kept) as _),
                ..crate::host::Host::for_tests()
            };
            let entered = host.entered();
            let output = dir
                .path()
                .join(format!("{budget}-{remove_tags}-{compression:?}.pbf"));
            let staged = crate::output::Output::new(
                &output,
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap()
            .bind(&entered.invocation)
            .unwrap();
            let stats = getid_with_refs_keeping(
                budget,
                &PinnedInput::pin(&input, &entered).unwrap(),
                &staged,
                &ids,
                &AddReferenced { remove_tags },
                true,
                &WriteOptions {
                    compression,
                    ..WriteOptions::default()
                },
                &HeaderOverrides::default(),
                &entered,
            )
            .unwrap();
            staged.publish().unwrap();
            let found = stats.found.unwrap();
            let written = (
                std::fs::read(output).unwrap(),
                [
                    stats.nodes_written,
                    stats.ways_written,
                    stats.relations_written,
                ],
                [20, 22, 24].map(|id| found.way_ids.get(id)),
            );
            (written, kept.0.load(std::sync::atomic::Ordering::Relaxed))
        };
        for compression in [WriteOptions::default().compression, Compression::None] {
            for remove_tags in [false, true] {
                let (reread, kept) = run(0, remove_tags, compression);
                assert_eq!(kept, 0);
                assert_eq!(reread.1, [3, 4, 1]);
                assert_eq!(reread.2, [true, false, true]);
                let (all, kept) = run(usize::MAX, remove_tags, compression);
                assert_eq!(kept, 3);
                assert!(all == reread);
                // The three blobs give output of about one size, so a doubling
                // budget has room for one or two of them at some step.
                let mut partly = 0;
                for budget in (6..24).map(|bit| 1 << bit) {
                    let (written, kept) = run(budget, remove_tags, compression);
                    assert!(written == reread, "budget {budget}");
                    partly += usize::from(kept == 1 || kept == 2);
                }
                assert!(partly > 0);
            }
        }
    }

    /// A file indexed on its node blob and not on its way blob is refused by
    /// the two walks that run before any output is written:
    /// `--add-referenced`'s pass 1 schedule walk (a way ID requested) and the `-I`
    /// reader, each with the typed partial missing-indexdata error located
    /// at the way blob (ordinal 2: the header is 0, the node blob 1). The
    /// paths that refuse mid-write (the include scan, the invert walker,
    /// pass 2) are pinned by the CLI input-contract table, in both orders:
    /// this crate's test builds assert on a writer dropped unflushed, which
    /// is what an error return mid-write does.
    #[test]
    fn partially_indexed_input_is_refused_before_any_output() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("partial.pbf");
        write_blocks(&input, &[1, 2, 3], Some((10, &[1, 2])), false);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let pin = PinnedInput::pin(&input, &host).unwrap();
        let refused = |label: &str, result: Result<()>| {
            let err = result.expect_err(label);
            assert!(
                matches!(
                    err.kind(),
                    crate::error::ErrorKind::MissingIndexdata { partial: true, .. }
                ),
                "{label}: {err:?}"
            );
            assert_eq!(err.blob_index(), Some(2), "{label}: {err:?}");
        };
        let staged = || {
            crate::output::Output::new(
                dir.path().join("output.pbf"),
                crate::output::Overwrite::Replace,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap()
            .bind(&host.invocation)
            .unwrap()
        };
        let ids = parse_ids(&["w10".to_owned()]).unwrap();
        let add = AddReferenced { remove_tags: false };
        refused(
            "add-referenced pass 1",
            getid_with_refs(
                &pin,
                &staged(),
                &ids,
                &add,
                false,
                &WriteOptions::default(),
                &HeaderOverrides::default(),
                &host,
            )
            .map(drop),
        );
        refused("-I", parse_ids_from_pbf(&input, false, &host).map(drop));
    }

    /// Run the same include query with blobs ruled out by their headers and
    /// with every blob read, assert they emit identical element sets, and
    /// return that common (sorted) ID list.
    fn ids_from_both_scans(
        input: &Path,
        query: &[&str],
        host: &crate::host::Entered<'_>,
    ) -> Vec<i64> {
        let dir = crate::path_guard::tests::scratch();
        let query: Vec<String> = query.iter().map(|s| (*s).to_owned()).collect();
        let query = parse_ids(&query).unwrap();
        let selecting = dir.path().join("selecting.pbf");
        let reading_all = dir.path().join("reading-all.pbf");
        for (output, selects) in [(&selecting, true), (&reading_all, false)] {
            let staged = crate::output::Output::new(
                output,
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap();
            let staged = staged.bind(&host.invocation).unwrap();
            let selection = IdSelection {
                report_found: false,
                ..id_selection(&query)
            };
            scan_by_id(
                &PinnedInput::pin(input, host).unwrap(),
                &staged,
                selection,
                selects,
                &WriteOptions::default(),
                &HeaderOverrides::default(),
                host,
            )
            .unwrap();
            staged.publish().unwrap();
        }
        let ids = read_ids(&selecting, host);
        assert_eq!(ids, read_ids(&reading_all, host));
        ids
    }

    #[test]
    fn include_scans_emit_the_same_elements_whether_or_not_they_select() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2], Some((10, &[1, 2])), true);
        assert_eq!(
            ids_from_both_scans(
                &input,
                &["n1", "w10"],
                &crate::host::Host::for_tests().entered()
            ),
            vec![1, 10]
        );
    }

    #[test]
    fn include_scans_skip_rejected_payloads_before_a_match() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2], Some((10, &[1, 2])), true);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        // Reject the node blob by kind, then by ID range while still asking
        // for nodes. In both cases the following way payload must be read.
        for query in [&["w10"][..], &["n999", "w10"][..]] {
            assert_eq!(ids_from_both_scans(&input, query, &host), vec![10]);
        }
        // Also skip the final payload after reading a matching node blob.
        assert_eq!(ids_from_both_scans(&input, &["n1"], &host), vec![1]);
    }

    #[test]
    fn include_scans_agree_on_empty_query_result() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2], Some((10, &[1, 2])), true);
        assert!(
            ids_from_both_scans(&input, &["n999"], &crate::host::Host::for_tests().entered())
                .is_empty()
        );
    }

    #[test]
    fn include_scans_agree_on_single_data_blob_file() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2], None, true);
        assert_eq!(
            ids_from_both_scans(&input, &["n2"], &crate::host::Host::for_tests().entered()),
            vec![2]
        );
    }

    fn run_block(
        bytes: Vec<u8>,
        selection: &IdSelection<'_>,
        coords: crate::owned::WayCoords,
    ) -> Result<(Vec<Vec<u8>>, BlockOutcome)> {
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let buffer = BlockBuffer::new(bytes, None, &mut strings, &mut groups, None);
        let mut output = Vec::new();
        let outcome = process_block(buffer, &mut None, &mut output, selection, coords)?;
        Ok((output.into_iter().map(|b| b.bytes).collect(), outcome))
    }

    fn id_selection(ids: &ElementIds) -> IdSelection<'_> {
        IdSelection {
            ids,
            pulled: None,
            include_matches: true,
            strip_tags: false,
            report_found: true,
        }
    }

    #[test]
    fn a_block_whose_tag_index_may_not_fit_is_not_prepared() {
        use crate::read::wire_fixtures::{Group, block, way};

        let ids = parse_ids(&["w20".to_owned()]).unwrap();
        let group = Group {
            ways: vec![way(20, &[1], (1, 2))],
            ..Group::default()
        };
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let bytes = block(&["", "k", "v"], &[group]);
        let mut output = Vec::new();
        process_block(
            BlockBuffer::new(bytes, None, &mut strings, &mut groups, None),
            &mut None,
            &mut output,
            &id_selection(&ids),
            crate::owned::WayCoords::Drop,
        )
        .unwrap();
        let mut block = output.pop().unwrap();
        assert!(!may_lose_tag_index(&block));
        block.tagdata = Some(vec![0; 64 * 1024 - 100]);
        assert!(may_lose_tag_index(&block));
    }

    /// Encoding a way blob's output while reading its references neither
    /// refuses nor accepts anything the reference read alone does not, and a
    /// blob whose ways cannot be written is left for pass 2.
    #[test]
    fn preparing_a_way_blob_keeps_the_reference_reads_verdict() {
        use crate::read::wire_fixtures::{mutations, projection_fixtures};

        let ids = parse_ids(&["w20".to_owned()]).unwrap();
        let pulled = parse_ids(&["w20", "w21"].map(str::to_owned)).unwrap();
        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let preparation = WayPreparation {
            strip_tags: false,
            report_found: true,
            coords: crate::owned::WayCoords::Drop,
            limits: &crate::commands::split::Limits::new(Compression::None),
            admission: Admission::new(usize::MAX),
        };
        let selection = IdSelection {
            pulled: Some(&pulled),
            ..id_selection(&ids)
        };
        let (mut kept, mut left) = (0, 0);
        for (what, bytes) in projection_fixtures() {
            let corrupted = mutations(&bytes).into_iter().map(|(_, b)| b);
            for input in std::iter::once(bytes.clone()).chain(corrupted) {
                for claim in [None, Some(ElementKind::Way)] {
                    let (mut strings, mut groups) = (Vec::new(), Vec::new());
                    let references = way_refs(
                        BlockBuffer::new(input.clone(), None, &mut strings, &mut groups, claim),
                        &pulled.way_ids,
                        &mut Vec::new(),
                    );
                    let prepared =
                        BlockBuffer::new(input.clone(), None, &mut strings, &mut groups, claim)
                            .for_selection()
                            .and_then(|block| {
                                prepare_way_blob(
                                    block,
                                    &selection,
                                    &preparation,
                                    &entered.invocation.metrics().writer,
                                )
                            });
                    match (references, prepared) {
                        (Ok(references), Ok((refs, output))) => {
                            assert_eq!(references, refs, "{what}, claim {claim:?}");
                            if output.is_some() {
                                kept += 1;
                            } else {
                                left += 1;
                            }
                        }
                        (Err(expected), Err(got)) => {
                            assert_eq!(expected.to_string(), got.to_string(), "{what}");
                        }
                        (expected, got) => panic!(
                            "{what}, claim {claim:?}: {:?} against {:?}",
                            expected.err(),
                            got.err()
                        ),
                    }
                }
            }
        }
        assert!(kept > 0 && left > 0, "kept {kept}, left {left}");
    }

    #[test]
    fn scoped_getid_matches_the_full_element_walk() {
        use crate::read::wire_fixtures::{mutations, projection_fixtures};

        let queries = [
            &["n1"][..],
            &["n10", "n99", "w20", "r30"],
            &["w21"],
            &["r51"],
            &["n12345"],
        ]
        .map(|query| {
            parse_ids(&query.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>()).unwrap()
        });
        let deps = parse_ids(&["n3", "n9", "n11", "w20", "r31"].map(str::to_owned)).unwrap();
        let coords = crate::owned::WayCoords::Drop;
        for (what, bytes) in projection_fixtures() {
            for input in
                std::iter::once(bytes.clone()).chain(mutations(&bytes).into_iter().map(|(_, b)| b))
            {
                let Ok(block) = crate::PrimitiveBlock::from_vec(input.clone()) else {
                    continue;
                };
                for ids in &queries {
                    for (include_matches, pulled, strip_tags) in [
                        (true, None, false),
                        (false, None, false),
                        (true, Some(&deps), false),
                        (true, Some(&deps), true),
                    ] {
                        let selection = IdSelection {
                            include_matches,
                            pulled,
                            strip_tags,
                            ..id_selection(ids)
                        };
                        let mut bb = BlockBuilder::new();
                        let mut encoder = SelectedEncoder::new(coords);
                        let mut expected = Vec::new();
                        let mut counts = [0; 3];
                        let mut found = Vec::new();
                        let oracle = (|| -> Result<()> {
                            for element in block.elements() {
                                let (kind, id) = element_key(&element);
                                let requested = ids.of(kind).get(id);
                                let dependent = pulled.is_some_and(|deps| deps.of(kind).get(id));
                                if include_matches == (requested || dependent) {
                                    if include_matches && requested {
                                        found.push((kind, id));
                                    }
                                    counts[usize::from(kind.ordinal())] += 1;
                                    encoder.write(
                                        &mut bb,
                                        &mut expected,
                                        &element,
                                        !strip_tags || requested,
                                    )?;
                                }
                            }
                            flush_local(&mut bb, &mut expected)
                        })();
                        match (oracle, run_block(input.clone(), &selection, coords)) {
                            (Ok(()), Ok((output, stats))) => {
                                assert_eq!(
                                    output,
                                    expected.into_iter().map(|b| b.bytes).collect::<Vec<_>>(),
                                    "{what}"
                                );
                                assert_eq!(
                                    [stats.nodes, stats.ways, stats.relations],
                                    counts,
                                    "{what}"
                                );
                                assert_eq!(stats.found, found, "{what}");
                            }
                            (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{what}"),
                            (a, b) => panic!(
                                "{what}: full accepted {}, scoped accepted {}",
                                a.is_ok(),
                                b.is_ok()
                            ),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn getid_checks_retained_output_fields() {
        use crate::owned::WayCoords;
        use crate::read::wire_fixtures::{
            Group, block, dense, field_bytes, plain_node, relation, way,
        };

        let ids = parse_ids(&["n1", "w2", "r3"].map(str::to_owned)).unwrap();
        let selection = id_selection(&ids);
        let node = |record| Group {
            nodes: vec![record],
            ..Group::default()
        };
        let dense_node = |record| Group {
            dense: Some(record),
            ..Group::default()
        };
        let plain_info = |info: &[u8]| {
            let mut record = plain_node(1, 0, 0, &[], None);
            field_bytes(&mut record, 4, info);
            node(record)
        };
        let dense_info = |info: &[u8]| {
            let mut record = dense(&[(1, 0, 0), (2, 0, 0)], &[]);
            field_bytes(&mut record, 5, info);
            dense_node(record)
        };
        let mut locations = way(2, &[1], (1, 2));
        field_bytes(
            &mut locations,
            9,
            &crate::read::wire_fixtures::deltas(&[i64::MAX]),
        );
        field_bytes(&mut locations, 10, &[0]);
        for group in [
            node(plain_node(1, 0, 0, &[(1, 127)], None)),
            node(plain_node(1, i64::MAX, 0, &[], None)),
            plain_info(&[0x08]),
            plain_info(&[0x28, 127]),
            dense_node(dense(&[(1, 0, 0)], &[1, 127, 0])),
            dense_node(dense(&[(1, i64::MAX, 0)], &[])),
            dense_info(&[0x0a, 1, 1]), // version count shorter than the ID column
            dense_info(&[0x2a, 3, 254, 1]), // truncated inner framing
            dense_info(&[0x2a, 3, 254, 1, 0]), // user_sid delta of 127
            Group {
                ways: vec![locations],
                ..Group::default()
            },
            Group {
                relations: vec![relation(3, &[(127, 1, 0)])],
                ..Group::default()
            },
        ] {
            let input = block(&["", "k", "v"], &[group]);
            let full = crate::PrimitiveBlock::from_vec(input.clone())
                .and_then(|block| {
                    let mut encoder = SelectedEncoder::new(WayCoords::Keep);
                    for element in block.elements().filter(|el| {
                        let (kind, id) = element_key(el);
                        ids.of(kind).get(id)
                    }) {
                        encoder.write(&mut BlockBuilder::new(), &mut Vec::new(), &element, true)?;
                    }
                    Ok(())
                })
                .expect_err("full writer must refuse invalid retained data");
            let scoped = run_block(input, &selection, WayCoords::Keep)
                .map(drop)
                .expect_err("scoped writer must refuse invalid retained data");
            assert_eq!(scoped.to_string(), full.to_string());
        }
    }

    #[test]
    fn getid_discards_unread_fields_and_strips_only_dependency_tags() {
        use crate::owned::WayCoords;
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, plain_node, way};

        let input = |stripped_tag, discarded_tag, discarded_info: &[u8]| {
            let mut discarded = way(10, &[1], (1, discarded_tag));
            field_bytes(&mut discarded, 4, discarded_info);
            block(
                &["", "k", "v"],
                &[Group {
                    nodes: vec![plain_node(4, 0, 0, &[(1, discarded_tag)], None)],
                    dense: Some(dense(
                        &[(1, 0, 0), (2, 1, 1), (3, 2, 2)],
                        &[1, 2, 0, 1, stripped_tag, 0, 1, discarded_tag, 0],
                    )),
                    ways: vec![discarded],
                    ..Group::default()
                }],
            )
        };
        let good = input(2, 2, &[]);
        let bad = input(127, 127, &[0x08]);
        let full = crate::PrimitiveBlock::from_vec(bad.clone())
            .expect_err("full validation rejects the fixture's bad tag index");
        assert!(
            matches!(
                full.kind(),
                crate::ErrorKind::StringtableIndexOutOfBounds { index: 127 }
            ),
            "{full}"
        );
        let ids = parse_ids(&["n1".to_owned()]).unwrap();
        let deps = parse_ids(&["n2".to_owned()]).unwrap();
        let selection = IdSelection {
            pulled: Some(&deps),
            strip_tags: true,
            ..id_selection(&ids)
        };
        let (expected, _) = run_block(good, &selection, WayCoords::Drop).unwrap();
        let (blocks, stats) = run_block(bad.clone(), &selection, WayCoords::Drop).unwrap();
        assert_eq!(blocks, expected);
        assert_eq!(stats.nodes, 2);
        assert_eq!(stats.found, [(ElementKind::Node, 1)]);
        let keep_dependency_tags = IdSelection {
            strip_tags: false,
            ..selection
        };
        let scoped = run_block(bad, &keep_dependency_tags, WayCoords::Drop)
            .map(drop)
            .expect_err("retaining dependency tags must reject the bad tag index");
        assert!(
            matches!(
                scoped.kind(),
                crate::ErrorKind::StringtableIndexOutOfBounds { index: 127 }
            ),
            "{scoped}"
        );
    }

    /// Blobs that hold no requested ID are copied byte for byte and in order,
    /// before and after the first blob the removal decodes.
    #[test]
    fn a_removal_copies_untouched_blobs_whole_around_rewritten_ones() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let output = dir.path().join("output.pbf");
        write_node_blobs(&input, &[&[1], &[2, 3], &[4], &[5, 6], &[7], &[8]]);
        let owner = crate::host::Host::for_tests();
        let host = &owner.entered();
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Replace,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap()
        .bind(&host.invocation)
        .unwrap();
        let stats = removeid_to(
            &input,
            &staged,
            &parse_ids(&["n2".to_owned(), "n5".to_owned()]).unwrap(),
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            host,
        )
        .unwrap();
        staged.publish().unwrap();

        assert_eq!(ids_in_file_order(&output), [1, 3, 4, 6, 7, 8]);
        assert_eq!((stats.nodes_written, stats.passthrough_claimed), (2, 4));
        let raw = |path: &Path| {
            let reader = FileReader::open_in(path, false, &host.invocation).unwrap();
            let mut frames = Frames::of_file_input(reader, path, host);
            std::iter::from_fn(|| frames.next_raw().unwrap().map(|frame| frame.frame_bytes))
                .collect::<Vec<_>>()
        };
        let (before, after) = (raw(&input), raw(&output));
        assert_eq!(after.len(), before.len());
        // Frame 0 is the header; 2 and 4 are the rewritten blobs.
        for copied in [1, 3, 5, 6] {
            assert_eq!(after[copied], before[copied], "frame {copied}");
        }
    }

    /// Cuts its input short when the removal's scan has opened it.
    struct CutShort {
        path: std::path::PathBuf,
        len: u64,
    }

    impl crate::debug::InstrumentSink for CutShort {
        fn marker(&self, name: &str) {
            if name == "GETID_SCAN_START" {
                let file = std::fs::OpenOptions::new().write(true).open(&self.path);
                file.unwrap().set_len(self.len).unwrap();
            }
        }

        fn counter(&self, _name: &str, _value: i64) {}
    }

    /// A removal whose input loses its last blob under it, at a frame
    /// boundary, is refused and publishes nothing.
    #[test]
    fn a_removal_refuses_an_input_that_lost_its_end() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let output = dir.path().join("output.pbf");
        write_node_blobs(&input, &[&[1], &[2, 3], &[4]]);
        let owner = crate::host::Host::for_tests();
        let host = &owner.entered();
        let reader = FileReader::open_in(input.as_path(), false, &host.invocation).unwrap();
        let mut frames = Frames::of_file_input(reader, &input, host);
        let starts = std::iter::from_fn(|| frames.next_raw().unwrap().map(|f| f.id.start));
        let sink = CutShort {
            path: input.clone(),
            len: starts.last().unwrap().unwrap(),
        };
        let cutting = crate::host::Host {
            invocation: crate::host::Invocation::with_sink(std::sync::Arc::new(sink)),
            ..crate::host::Host::for_tests()
        };
        let err = removeid(
            &input,
            crate::output::Output::new(
                &output,
                crate::output::Overwrite::Replace,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap(),
            &parse_ids(&["n2".to_owned()]).unwrap(),
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            &cutting,
        )
        .err()
        .unwrap();
        assert!(
            err.to_string().contains("ends before the size it had"),
            "{err}"
        );
        assert!(!output.exists());
    }

    #[test]
    fn getid_invert_does_not_validate_removed_records() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, way};

        let input = |tag, info: &[u8]| {
            let mut removed = way(10, &[1], (1, tag));
            field_bytes(&mut removed, 4, info);
            block(
                &["", "k", "v"],
                &[Group {
                    ways: vec![removed, way(20, &[2], (1, 2))],
                    ..Group::default()
                }],
            )
        };
        let ids = parse_ids(&["w10".to_owned()]).unwrap();
        let selection = IdSelection {
            include_matches: false,
            ..id_selection(&ids)
        };
        let coords = crate::owned::WayCoords::Drop;
        let (good, _) = run_block(input(2, &[]), &selection, coords).unwrap();
        let (bad, outcome) = run_block(input(127, &[0x08]), &selection, coords).unwrap();
        assert_eq!(bad, good);
        assert_eq!(outcome.ways, 1);
        assert!(outcome.found.is_empty());
    }

    #[test]
    fn getid_dependency_scans_leave_stripped_tags_for_the_write_pass() {
        use crate::block_builder::HeaderBuilder;
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, relation, way};

        let dir = crate::path_guard::tests::scratch();
        let ids = parse_ids(&["r40".to_owned()]).unwrap();
        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let run = |name: &str, tag| {
            let mut pulled = relation(30, &[(0, 20, 1)]);
            field_bytes(&mut pulled, 2, &[1]);
            field_bytes(&mut pulled, 3, &[tag]);
            let dense_tags: &[u64] = if tag == 127 { &[1] } else { &[1, 2, 0] };
            let bytes = block(
                &["", "k", "v"],
                &[Group {
                    dense: Some(dense(&[(1, 0, 0)], dense_tags)),
                    ways: vec![way(20, &[1], (1, u64::from(tag)))],
                    relations: vec![pulled, relation(40, &[(0, 30, 2)])],
                    ..Group::default()
                }],
            );
            let input = dir.path().join(format!("{name}.pbf"));
            let mut writer =
                PbfWriter::new(std::fs::File::create(&input).unwrap(), Compression::None);
            writer
                .write_header(&HeaderBuilder::new().build().unwrap())
                .unwrap();
            writer.write_primitive_block_no_indexdata(&bytes).unwrap();
            writer.flush().unwrap();
            let output = dir.path().join(format!("{name}-out.pbf"));
            let staged = crate::output::Output::new(
                &output,
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap()
            .bind(&entered.invocation)
            .unwrap();
            getid_with_refs(
                &PinnedInput::pin(&input, &entered).unwrap(),
                &staged,
                &ids,
                &AddReferenced { remove_tags: true },
                false,
                &WriteOptions::default(),
                &HeaderOverrides::default(),
                &entered,
            )
            .unwrap();
            staged.publish().unwrap();
            assert_eq!(ids_in_file_order(&output), [1, 20, 30, 40]);
            std::fs::read(output).unwrap()
        };
        assert_eq!(run("malformed", 127), run("well-formed", 2));
    }
}
