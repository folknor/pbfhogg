//! Export of ways with the locations of their nodes looked up in the same file.
//!
//! It is no `add-locations-to-ways` with another writer, which would fail over much
//! that an export does not write: it asks for the locations of the ways that their
//! tags choose and no others, reads the ways themselves as [`export`]
//! does, and never builds anything of a PBF. All it asks of the rest is that it can
//! be decoded, and that the indexdata it goes by is right.
//!
//! [`export`]: super::export

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use crate::commands::input_front::{InputFront, require_sorted};
use crate::commands::way_locations::store::{NodeStore, read_node_store};
use crate::commands::way_locations::{
    SparseNodes, StoreChoice, StoreRequest, WayRefs, choose_store,
    enforce_missing_locations_policy, page_cache_budget_bytes,
};
use crate::element_kind::ElementKindSet;
use crate::geo::Bbox;
use crate::read::input::{InputSource, PinnedInput};
use crate::read::parse_scratch::ParseScratch;
use crate::read::pipeline::{DataBlob, DecodeTransform, Decoder};
use crate::scan::classify::{
    KindSchedules, build_classify_schedules_split_with_claims, parallel_scan_blobs_raw,
};
use crate::scratch::RunScratch;
use crate::tag_expr::TagExpression;
use crate::{ElementKind, ElementReader, Error, PrimitiveBlock, Result};

use super::{
    EXPORT_WORKER_CHUNK_CAP, ExportFormat, ExportKinds, ExportStats, FeatureConsumer, Formatted,
    Request, Resolved, WayChoice, choose_way, format_for_worker,
};

/// Options of [`locate_and_export_ways`].
#[derive(Clone, Debug, Default)]
pub struct LocateAndExportWaysOptions {
    /// How the features are put together.
    pub format: ExportFormat,
    /// Export only ways with a tag that one of these matches, whether that tag
    /// is written or not. An expression limited to other kinds of element matches no way. An
    /// empty list, which is the default, chooses all.
    pub expressions: Vec<TagExpression>,
    /// The keys of the tags to write as [properties](crate::geojson#properties).
    /// `None`, the default, is every key. A way without a tag to write [is left
    /// out](crate::geojson#which-elements-become-features), so an empty set leaves
    /// out every way.
    pub properties: Option<HashSet<String>>,
    /// Export only ways with a node in this box, edges included. The edges are
    /// rounded to 10^-7 degree before that, and the locations cut. Ways are not
    /// cut. A way that only passes through the box, or surrounds it, is not
    /// exported.
    pub bbox: Option<Bbox>,
    /// Write the [metadata](crate::geojson#properties) of the ways too, as far as
    /// they have it.
    pub metadata: bool,
    /// Write the location (0, 0) for each node that the input does not have,
    /// instead of failing.
    ///
    /// Nothing in the output tells such a location from a real one at that place,
    /// in the Gulf of Guinea. It counts like any other for the box and the shape of
    /// the way. The result has
    /// [their number](LocateAndExportWaysStats::missing_locations).
    pub ignore_missing_nodes: bool,
}

impl LocateAndExportWaysOptions {
    fn request(&self) -> Request<'_> {
        Request {
            format: self.format,
            kinds: ExportKinds::Ways,
            expressions: &self.expressions,
            properties: self.properties.as_ref(),
            bbox: self.bbox.as_ref(),
            metadata: self.metadata,
        }
    }
}

/// What [`locate_and_export_ways`] wrote, and what it left out.
///
/// The numbers of ways do not add up to those of the input. Ways without a tag to
/// write are counted first. Of the others, only those are counted that
/// [`expressions`](LocateAndExportWaysOptions::expressions) and
/// [`bbox`](LocateAndExportWaysOptions::bbox) choose.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocateAndExportWaysStats {
    /// Ways exported.
    pub ways_written: u64,
    /// Ways left out because they have no tag to write as a property, in the box or
    /// not.
    pub ways_without_tag_properties: u64,
    /// Ways that were chosen, but have [no valid
    /// geometry](crate::geojson#geometry).
    pub ways_with_invalid_geometry: u64,
    /// References of ways to nodes that the input does not have. A node counts
    /// each time a way refers to it. Ways that their tags do not choose do not
    /// count, but those that the box or their geometry leaves out do. Only with
    /// [`ignore_missing_nodes`](LocateAndExportWaysOptions::ignore_missing_nodes)
    /// can this be other than 0.
    pub missing_locations: u64,
}

impl LocateAndExportWaysStats {
    /// The command line's summary: that of `export`, after a line about missing
    /// locations if there are any.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl Write) -> std::io::Result<()> {
        if self.missing_locations > 0 {
            writeln!(
                w,
                "{} missing locations taken as (0, 0)",
                self.missing_locations
            )?;
        }
        ExportStats {
            ways_written: self.ways_written,
            ways_without_tag_properties: self.ways_without_tag_properties,
            ways_with_invalid_geometry: self.ways_with_invalid_geometry,
            ..ExportStats::default()
        }
        .write_summary(w)
    }
}

/// Export ways as GeoJSON, with the locations of their nodes, which are looked up
/// in the same file.
///
/// Locations that the ways carry already are not used. Where they are right,
/// [`export`](crate::geojson::export) does without the lookup. **Do not use this on a
/// file that has lost nodes of its ways,** as one with locations on its ways often
/// has. It fails for want of the nodes, or with
/// [`ignore_missing_nodes`](LocateAndExportWaysOptions::ignore_missing_nodes)
/// replaces good locations by (0, 0).
///
/// Which ways become features, and how, is told
/// [in the module](crate::geojson#which-elements-become-features). Nodes are not
/// exported: call [`export`](crate::geojson::export) for these.
///
/// # Input
///
/// The input must have indexdata, and a header that says that it is sorted.
/// Whether it is, is not checked. The features come in the order of the ways, and
/// their locations are right in any order. What the indexdata of a blob claims about the
/// kind of its elements is checked, and for nodes their number and the range of their IDs
/// too. The rest is not.
///
/// It must be a regular file. It is read more than once, and pinned for the run:
/// see [`InputSource::pin`]. That does not help against changes to the file
/// itself, which must not happen during the run.
///
/// In a file with history, every version of a way is treated as a way of its own.
/// All get the same location for a node: if a node of a way has several versions,
/// deleted ones included, their locations must be the same, or the call fails. So a
/// way can have a location from another time. To export the map of one point in time,
/// first cut the file to it, with `pbfhogg::subset::snapshot_at`.
///
/// Coordinates are cut to 7 decimals, also before they are compared with each other
/// or with the box. [`export`](crate::geojson::export) rounds them.
///
/// # Output
///
/// Nothing is written before the header, all nodes and the size of the table below
/// have been accepted. Unless
/// [`ignore_missing_nodes`](LocateAndExportWaysOptions::ignore_missing_nodes) is on,
/// no feature with a missing node is ever written, however the call ends. That the
/// call fails for one shows only when all ways have been looked at, so other features
/// can have been written by then.
///
/// # Memory and temporary files
///
/// The locations of the nodes are kept in a table, as with
/// `LocationIndex::Sparse` of `pbfhogg::transform`: a temporary file in
/// `scratch`, mapped into memory, of 8 bytes for each different node of the ways that
/// [`expressions`](LocateAndExportWaysOptions::expressions) and
/// [`properties`](LocateAndExportWaysOptions::properties) choose, whether the input
/// has it or not (and no file if there is none), or a
/// table in memory of all nodes, if the
/// [`Host`](crate::host::Host) knows of enough memory. The IDs of the nodes are
/// held in memory with the first. The box does not make the table smaller, as it
/// needs the locations.
///
/// If the host knows of more than 3 GiB of available memory, the table may take only
/// a part of what goes beyond, or the call fails before it is made. The nodes have
/// been counted by then, in a pass over all ways that no limit protects. Their
/// IDs usually take less memory than the table, but can take far more if they are
/// scattered widely. Only the memory for negative IDs is counted with the table. If the
/// host knows of 3 GiB
/// or less, or of no figure, nothing is judged: the call then runs whatever the size
/// of the table, and can be very slow if that is more than the memory holds. So with
/// a little more than 3 GiB a table can be refused that is tried with a little less.
///
/// The call removes `scratch` and all that is in it when it ends, or reports in the
/// diagnostics that it could not. So a file that `output` writes to, or stages, must
/// not be in there.
///
/// # Errors
///
/// Besides the [errors both operations share](crate::geojson#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`MissingNodeLocations`](crate::ErrorKind::MissingNodeLocations): a way that
///   the expressions and properties choose has a node that the input does not have,
///   whether the box leaves the way out or not, and
///   [`ignore_missing_nodes`](LocateAndExportWaysOptions::ignore_missing_nodes) is
///   off.
/// - [`Unsorted`](crate::ErrorKind::Unsorted): the header does not say that the
///   input is sorted.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): not all blobs of the
///   input have indexdata.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a blob was seen not
///   to be what its indexdata claims. `pbfhogg::transform::reindex` helps.
/// - [`SparseExportOverBudget`](crate::ErrorKind::SparseExportOverBudget): the table
///   of locations was judged too large for the memory.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument), besides for a wrong
///   box: the input is not a regular file.
/// - [`InvalidData`](crate::ErrorKind::InvalidData), besides for a PBF that cannot
///   be decoded: a node of such a way is in the input more than once, at different
///   locations, or its location is not on the globe. This is so with
///   `ignore_missing_nodes` too.
/// - [`InputReplaced`](crate::ErrorKind::InputReplaced): the input was replaced by
///   another file during the run, and the first could not be reached again.
///
/// Ways that are not chosen by their tags, and the nodes that only these have, are
/// decoded, but nothing more is asked of them. So the call can fail for one of them
/// only if what the indexdata says of its blob is wrong (see Input) or the PBF cannot
/// be decoded, which includes a location that does not fit
/// 32-bit integers of 10^-7 degrees, and a way that carries some locations, but not one
/// for each of its nodes. `pbfhogg::transform::add_locations_to_ways` replaces such
/// locations.
///
/// # Example
///
/// Write the ways with a `highway` tag to a file, which appears only if the export
/// succeeds. [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::geojson::{LocateAndExportWaysOptions, locate_and_export_ways};
/// use pbfhogg::scratch::RunScratch;
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let output = Output::new(Path::new("highways.ndjson"), Overwrite::Refuse, &host.diagnostics)?
///     .bind(&host.invocation)?;
/// let mut text = output.writer()?;
/// let stats = locate_and_export_ways(
///     Path::new("denmark.osm.pbf"),
///     &mut text,
///     RunScratch::create(Path::new("."), host)?,
///     &LocateAndExportWaysOptions {
///         expressions: vec!["highway".parse()?],
///         ..LocateAndExportWaysOptions::default()
///     },
///     host,
/// )?;
/// text.finish()?;
/// output.publish()?;
/// println!("{} ways", stats.ways_written);
/// # Ok(())
/// # }
/// ```
pub fn locate_and_export_ways<'a>(
    input: impl Into<InputSource<'a>>,
    output: &mut impl Write,
    scratch: RunScratch,
    options: &LocateAndExportWaysOptions,
    host: &crate::host::Host,
) -> Result<LocateAndExportWaysStats> {
    locate_capped(
        input.into(),
        output,
        scratch,
        options,
        host,
        EXPORT_WORKER_CHUNK_CAP,
    )
}

/// [`locate_and_export_ways`] with the worker's chunk cap as a parameter, so a
/// test can send every block down the consumer's path.
fn locate_capped(
    input: InputSource<'_>,
    output: &mut impl Write,
    scratch: RunScratch,
    options: &LocateAndExportWaysOptions,
    host: &crate::host::Host,
    cap: usize,
) -> Result<LocateAndExportWaysStats> {
    let host = &host.enter()?;
    host.invocation.check()?;
    let request = options.request();
    if let Some(bbox) = request.bbox {
        bbox.validate()?;
    }
    // One pin for every pass, as `altw::add_locations_to_ways_to` explains.
    let input = &input.pin(host)?;
    let nodes = choose_nodes(input, &request, host)?;
    let store = &read_nodes(input, nodes, &scratch, host)?;

    let reader = ElementReader::open_in(input, false, host)?;
    let locations_on_ways = reader.header().has_locations_on_ways();
    host.invocation.check()?;
    // Nothing is written before the input has been accepted this far.
    let mut consumer = FeatureConsumer::new(output, request)?;
    let ways = LocatedWays {
        request,
        store,
        source: Arc::from(input.path()),
        ignore_missing_nodes: options.ignore_missing_nodes,
        cap,
    };
    let mut missing_locations = 0;
    let mut refusal: Option<Error> = None;
    // A blob of another kind than ways is passed over on its claim. Those of
    // nodes and relations have been held to theirs by now, so no way is missed.
    reader
        .refusing_kind_claims()
        .for_each_fused_blob(ways, |located| {
            missing_locations += located.missing;
            // Whether a node is missing shows only once every way has been
            // looked at. What the caller's writer has got by then cannot be
            // taken back, so no block from the first with one on reaches it. A
            // way that cannot be written ends the output too, but the nodes come
            // first: the lookups go on, for a node that fails them and the full
            // number of missing ones.
            let withheld = missing_locations > 0 && !options.ignore_missing_nodes;
            if withheld || refusal.is_some() {
                return Ok(());
            }
            let formatted = located
                .formatted
                .ok_or_else(|| Error::internal("a block was withheld without a missing node"))?;
            refusal = consumer.consume(formatted)?;
            Ok(())
        })?;
    host.invocation
        .counter("export_missing_locations", missing_locations);
    enforce_missing_locations_policy(
        missing_locations,
        options.ignore_missing_nodes,
        locations_on_ways,
    )?;
    if let Some(error) = refusal {
        return Err(error);
    }
    let exported = consumer.finish(host)?;
    drop(scratch);
    Ok(LocateAndExportWaysStats {
        ways_written: exported.ways_written,
        ways_without_tag_properties: exported.ways_without_tag_properties,
        ways_with_invalid_geometry: exported.ways_with_invalid_geometry,
        missing_locations,
    })
}

/// The nodes to store: those of the chosen ways, or all of them if these fit in
/// memory. There is no other way to look locations up to turn to, so the input
/// must be sorted and indexed, and a store too large for the page cache is refused
/// before it is created.
fn choose_nodes(
    input: &PinnedInput,
    request: &Request<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<SparseNodes> {
    let mut front = InputFront::open(input, false, host)?;
    // The header's answer comes first, so an unsorted input is refused as
    // that before its first data blob is read.
    require_sorted(
        front.is_sorted()?,
        input.path(),
        "input PBF",
        "Resolving way locations during export needs sorted indexed input.",
    )?;
    let indexed = front.require_indexdata(
        false,
        "resolving way locations during export requires blob-level indexdata",
        host,
    )?;
    let history = front.header()?.has_historical_information();
    drop(front);
    let store = StoreRequest {
        indexed,
        inject_prepass: false,
        budget: page_cache_budget_bytes(host.resources.memory_available()),
        counts: None,
        limited: true,
    };
    match choose_store(input, &store, &ChosenWayRefs(request), host)? {
        StoreChoice::Ready(nodes, _) => Ok(nodes),
        StoreChoice::OverBudget(over) => Err(crate::error::new_sparse_export_over_budget(
            over.store_bytes,
            over.extra_anon_bytes,
            over.budget_bytes,
            history,
        )
        .locate(crate::error::Location::in_file(input.path()))),
    }
}

/// Pass 0 of the export: the nodes of the ways that their tags choose. The box
/// cannot help to choose here, as it needs the locations.
struct ChosenWayRefs<'r>(&'r Request<'r>);

impl WayRefs for ChosenWayRefs<'_> {
    type Scratch = ParseScratch;

    fn collect(
        &self,
        block: &[u8],
        scratch: &mut ParseScratch,
        ids: &mut Vec<i64>,
    ) -> Result<ElementKindSet> {
        let block = scratch.block(block.to_vec(), None, None)?;
        for way in block.elements_skip_metadata().filter_map(as_way) {
            if choose_way(&way, self.0) == WayChoice::Chosen {
                ids.extend(way.refs());
            }
        }
        Ok(block.element_kinds())
    }
}

fn as_way(element: crate::Element<'_>) -> Option<crate::Way<'_>> {
    match element {
        crate::Element::Way(way) => Some(way),
        _ => None,
    }
}

/// Fill the store, and hold every blob that the way pass goes past to the kind it
/// claims: a way in a blob of nodes or relations would be missing from the output
/// without an error. More of the relations is not read, as nothing here depends on
/// it.
fn read_nodes(
    input: &PinnedInput,
    nodes: SparseNodes,
    scratch: &RunScratch,
    host: &crate::host::Entered<'_>,
) -> Result<NodeStore> {
    let (schedules, claims, file) = build_classify_schedules_split_with_claims(input, host)?;
    let KindSchedules::Indexed {
        nodes: node_blobs,
        relations,
        ..
    } = schedules
    else {
        return Err(Error::internal(
            "an unindexed input passed the export's indexdata check",
        ));
    };
    host.invocation.marker("EXPORT_RELATION_KINDS_START");
    parallel_scan_blobs_raw(
        &file,
        &relations,
        None,
        || (),
        |_position, block, (), gate| Ok((gate.admit(crate::scan::kinds::scan_kinds(block)?)?, ())),
        |_position, ()| {},
        host,
    )?;
    host.invocation.marker("EXPORT_RELATION_KINDS_END");
    host.invocation.marker("ALTW_PASS1_START");
    let store = read_node_store(
        &file,
        &node_blobs,
        |position| claims.nodes.get(position),
        nodes,
        scratch,
        host,
    )?;
    host.invocation.marker("ALTW_PASS1_END");
    Ok(store)
}

/// The decode worker's side of the way pass.
struct LocatedWays<'r> {
    request: Request<'r>,
    store: &'r NodeStore,
    source: Arc<Path>,
    ignore_missing_nodes: bool,
    cap: usize,
}

/// What a worker makes of one blob of ways.
struct Located {
    /// References of its chosen ways to nodes that the input does not have.
    missing: u64,
    /// Its features, unless one of them would have a location made up for a missing
    /// node, and that is not allowed.
    formatted: Option<Formatted>,
}

impl DecodeTransform for LocatedWays<'_> {
    type Out = Located;
    const PARSE_INDEXDATA: bool = true;

    fn selects(&self) -> bool {
        true
    }

    fn wants(&self, header: &crate::blob::WireBlobHeader) -> bool {
        header
            .index()
            .is_none_or(|index| index.kind == ElementKind::Way)
    }

    fn apply(&self, _blob: DataBlob<'_>, decode: Decoder<'_>) -> Option<Result<Located>> {
        Some(decode.block().and_then(|block| self.locate(block)))
    }
}

impl LocatedWays<'_> {
    /// Look up the nodes of all chosen ways of the block before any is formatted,
    /// so that neither the box, nor a way that cannot be written, nor the size of
    /// the text decides what is looked up and counted.
    fn locate(&self, block: PrimitiveBlock) -> Result<Located> {
        let mut resolved = Resolved::default();
        let mut missing = 0;
        for way in block.elements_skip_metadata().filter_map(as_way) {
            if choose_way(&way, &self.request) != WayChoice::Chosen {
                continue;
            }
            for id in way.refs() {
                let location = self.store.locate(id, &self.source)?;
                missing += u64::from(location.is_none());
                resolved.nodes.push(location.unwrap_or((0, 0)));
            }
            resolved.ends.push(resolved.nodes.len());
        }
        let withheld = missing > 0 && !self.ignore_missing_nodes;
        Ok(Located {
            missing,
            formatted: (!withheld)
                .then(|| format_for_worker(block, &self.request, Some(resolved), self.cap)),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        LocateAndExportWaysOptions, LocateAndExportWaysStats, locate_and_export_ways, locate_capped,
    };
    use crate::block_builder::BlockBuilder;
    use crate::commands::way_locations::test_host::sparse_test_host;
    use crate::tunables::AUTO_ANON_HEADROOM_BYTES;
    use crate::write::HeaderBuilder;
    use crate::writer::{Compression, PbfWriter};
    use std::path::Path;
    use std::sync::atomic::Ordering::Relaxed;

    type Way<'a> = (i64, &'a [(&'a str, &'a str)], &'a [i64]);

    /// A blob of `nodes`, each at latitude `10 * id` and longitude `id`, then
    /// one of ways for each of `ways`.
    fn write(path: &Path, nodes: &[i32], ways: &[&[Way<'_>]]) {
        write_under(HeaderBuilder::new().sorted(), path, nodes, ways);
    }

    fn write_under(header: HeaderBuilder<'_>, path: &Path, nodes: &[i32], ways: &[&[Way<'_>]]) {
        let mut writer = PbfWriter::to_path_sync(path, Compression::None).unwrap();
        writer.write_header(&header.build().unwrap()).unwrap();
        let mut builder = BlockBuilder::new();
        for &id in nodes {
            builder.add_node(i64::from(id), 10 * id, id, [], None);
        }
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        for ways in ways {
            for &(id, tags, refs) in *ways {
                builder.add_way(id, tags.iter().copied(), refs, None);
            }
            writer
                .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
                .unwrap();
        }
        writer.flush().unwrap();
    }

    const PATH: &[(&str, &str)] = &[("highway", "path")];
    const AREA: &[(&str, &str)] = &[("building", "yes")];

    /// The table is judged by the nodes that the chosen ways need, and by
    /// nothing before these are counted. Four of them, in the input or not, take
    /// 32 bytes, and the table may take 80 percent of the budget.
    #[test]
    fn only_the_counted_store_is_refused_and_before_it_is_allocated() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        let options = LocateAndExportWaysOptions {
            format: super::ExportFormat::FeatureCollection,
            ignore_missing_nodes: true,
            ..LocateAndExportWaysOptions::default()
        };
        let run = |budget| {
            let (host, mode) = sparse_test_host(Some(AUTO_ANON_HEADROOM_BYTES + budget));
            let scratch = crate::scratch::RunScratch::create(dir.path(), &host).unwrap();
            let mut output = Vec::new();
            let result = locate_and_export_ways(&input, &mut output, scratch, &options, &host);
            assert!(mode.collected_refs.load(Relaxed));
            (result, output, mode.all_nodes.load(Relaxed))
        };

        write(&input, &[1], &[&[(100, PATH, &[1, 2, 3, 4])]]);
        for budget in [1, 24, 39] {
            let (result, output, all_nodes) = run(budget);
            let error = result.err().unwrap();
            assert!(
                matches!(
                    error.kind(),
                    crate::ErrorKind::SparseExportOverBudget { store_bytes: 32, budget_bytes, .. }
                        if *budget_bytes == budget
                ),
                "{error}"
            );
            assert_eq!(all_nodes, -1);
            assert!(output.is_empty(), "nothing is written before the refusal");
        }

        // The error says what the way around the table has to know: which file,
        // and whether it has history.
        for declared in [false, true] {
            let mut header = HeaderBuilder::new().sorted();
            if declared {
                header = header.historical();
            }
            write_under(header, &input, &[1], &[&[(100, PATH, &[1, 2, 3, 4])]]);
            let error = run(1).0.err().unwrap();
            assert_eq!(error.source_path(), Some(input.as_path()));
            assert!(
                matches!(
                    error.kind(),
                    crate::ErrorKind::SparseExportOverBudget { history, .. } if *history == declared
                ),
                "{error}"
            );
        }
        write(&input, &[1], &[&[(100, PATH, &[1, 2, 3, 4])]]);

        // All 20 nodes would take 160 bytes, but the way needs four. The
        // others belong to a way without a tag.
        let nodes: Vec<i32> = (1..=20).collect();
        let others: Vec<i64> = (5..=20).collect();
        write(
            &input,
            &nodes,
            &[&[(100, PATH, &[1, 2, 3, 4]), (101, &[], &others)]],
        );
        let (result, _, all_nodes) = run(40);
        assert_eq!(result.unwrap().ways_written, 1);
        assert_eq!(all_nodes, 0);
    }

    /// Every way gets the locations of its own nodes, whatever became of the ways
    /// before it in the block, and whether the worker or the consumer formats it.
    #[test]
    fn each_way_keeps_its_own_locations() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        write(
            &input,
            &[1, 2, 3, 4, 5, 6, 90, 91],
            &[
                &[
                    (10, PATH, &[]),
                    (11, AREA, &[1, 2, 5, 1]),
                    (12, &[("name", "x")], &[90, 91]),
                    (13, PATH, &[90, 91]),
                    (14, &[], &[90]),
                    (15, PATH, &[3, 4]),
                    (16, PATH, &[90, 6]),
                ],
                &[(20, PATH, &[5, 6]), (21, PATH, &[6, 5])],
            ],
        );
        let options = LocateAndExportWaysOptions {
            expressions: vec!["highway".parse().unwrap(), "building".parse().unwrap()],
            bbox: Some(crate::geo::Bbox::try_new(0.0, 0.0, 8e-7, 8e-6).unwrap()),
            ..LocateAndExportWaysOptions::default()
        };
        // Points on a line have no area, so way 11 is invalid.
        let want = "15 [[0.0000003,0.000003],[0.0000004,0.000004]]\n\
                    16 [[0.000009,0.00009],[0.0000006,0.000006]]\n\
                    20 [[0.0000005,0.000005],[0.0000006,0.000006]]\n\
                    21 [[0.0000006,0.000006],[0.0000005,0.000005]]\n";
        for memory in [Some(8 << 30), None] {
            for cap in [0, 300, usize::MAX] {
                let (host, _) = sparse_test_host(memory);
                let scratch = crate::scratch::RunScratch::create(dir.path(), &host).unwrap();
                let mut output = Vec::new();
                let stats = locate_capped(
                    input.as_path().into(),
                    &mut output,
                    scratch,
                    &options,
                    &host,
                    cap,
                )
                .unwrap();
                assert_eq!(
                    stats,
                    LocateAndExportWaysStats {
                        ways_written: 4,
                        ways_without_tag_properties: 1,
                        ways_with_invalid_geometry: 1,
                        missing_locations: 0,
                    }
                );
                assert_eq!(lines(&output), want, "{memory:?}, {cap}");
            }
        }
    }

    /// The ID and the coordinates of each feature.
    fn lines(output: &[u8]) -> String {
        let between = |line: &str, start: &str, end: &str| {
            let (_, rest) = line.split_once(start).unwrap();
            rest.split_once(end).unwrap().0.to_owned()
        };
        std::str::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| {
                let id = between(line, "\"@id\":", ",");
                format!("{id} {}\n", between(line, "\"coordinates\":", "}"))
            })
            .collect()
    }

    /// A block with a missing node is withheld whole, and every later one, and
    /// what is missing in them is counted all the same: whatever the box and the
    /// size of the text are, and past a way that cannot be written.
    #[test]
    fn a_missing_node_withholds_its_block_and_is_counted_in_full() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        write(
            &input,
            &[1, 2, 90],
            &[
                &[(10, PATH, &[1, 2]), (11, PATH, &[2, 1])],
                &[
                    (20, PATH, &[1, 2]),
                    (21, PATH, &[1, 98, 98]),
                    (22, PATH, &[90, 99]),
                ],
                &[(30, PATH, &[1, 97]), (31, PATH, &[1, 2])],
            ],
        );
        for memory in [Some(8 << 30), None] {
            for cap in [0, usize::MAX] {
                for ignore_missing_nodes in [false, true] {
                    let options = LocateAndExportWaysOptions {
                        bbox: Some(crate::geo::Bbox::try_new(1e-7, 1e-6, 2e-7, 2e-6).unwrap()),
                        ignore_missing_nodes,
                        ..LocateAndExportWaysOptions::default()
                    };
                    let (host, _) = sparse_test_host(memory);
                    let scratch = crate::scratch::RunScratch::create(dir.path(), &host).unwrap();
                    let mut output = Vec::new();
                    let result = locate_capped(
                        input.as_path().into(),
                        &mut output,
                        scratch,
                        &options,
                        &host,
                        cap,
                    );
                    let ids: Vec<_> = lines(&output)
                        .lines()
                        .map(|line| line[..2].parse::<i64>().unwrap())
                        .collect();
                    if ignore_missing_nodes {
                        assert_eq!(result.unwrap().missing_locations, 4);
                        assert_eq!(ids, [10, 11, 20, 21, 30, 31]);
                    } else {
                        assert!(matches!(
                            result.err().unwrap().kind(),
                            crate::ErrorKind::MissingNodeLocations { count: 4, .. }
                        ));
                        assert_eq!(ids, [10, 11]);
                    }
                }
            }
        }
    }

    /// A way that cannot be written comes after the features before it, in its
    /// block or in an earlier one: a writer that fails on one of these is what the
    /// run fails for, and one that takes them has them all when the way fails it.
    #[test]
    fn a_refused_way_follows_the_features_before_it() {
        /// A writer that takes `room` bytes.
        struct Full {
            room: usize,
            taken: Vec<u8>,
        }
        impl std::io::Write for Full {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if self.taken.len() + buf.len() > self.room {
                    return Err(std::io::ErrorKind::StorageFull.into());
                }
                self.taken.write(buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }

        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        let meta = |timestamp| crate::block_builder::Metadata {
            version: 1,
            timestamp,
            changeset: 1,
            uid: 1,
            user: "alice",
            visible: true,
        };
        // Seconds that do not fit 64 bits as milliseconds.
        let refused = meta((1_i64 << 61) + 1);
        let options = LocateAndExportWaysOptions {
            metadata: true,
            ..LocateAndExportWaysOptions::default()
        };
        for same_block in [true, false] {
            let mut writer = PbfWriter::to_path_sync(&input, Compression::None).unwrap();
            writer
                .write_header(&HeaderBuilder::new().sorted().build().unwrap())
                .unwrap();
            let mut builder = BlockBuilder::new();
            for id in [1, 2] {
                builder.add_node(id, 0, 0, [], None);
            }
            let mut end_block = |builder: &mut BlockBuilder| {
                writer
                    .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
                    .unwrap();
            };
            end_block(&mut builder);
            builder.add_way(10, [("highway", "path")], &[1, 2], Some(&meta(5)));
            if !same_block {
                end_block(&mut builder);
            }
            builder.add_way(11, [("highway", "path")], &[1, 2], Some(&refused));
            // Never written, whichever block it is in.
            builder.add_way(12, [("highway", "path")], &[2, 1], Some(&meta(5)));
            end_block(&mut builder);
            writer.flush().unwrap();

            for cap in [0, usize::MAX] {
                let run = |room| {
                    let (host, _) = sparse_test_host(Some(8 << 30));
                    let scratch = crate::scratch::RunScratch::create(dir.path(), &host).unwrap();
                    let mut output = Full {
                        room,
                        taken: Vec::new(),
                    };
                    let error = locate_capped(
                        input.as_path().into(),
                        &mut output,
                        scratch,
                        &options,
                        &host,
                        cap,
                    )
                    .expect_err("way 11 cannot be written");
                    (error, output.taken)
                };
                let what = format!("same block {same_block}, cap {cap}");
                // The flush would fail too, but the refused way ends the run
                // before there is one.
                let (error, text) = run(usize::MAX);
                assert!(error.to_string().contains("way 11"), "{what}: {error}");
                assert_eq!(lines(&text), "10 [[0,0],[0,0]]\n", "{what}");

                for room in [0, text.len() - 1] {
                    let (error, _) = run(room);
                    assert!(
                        matches!(
                            error.kind(),
                            crate::ErrorKind::Io(e)
                                if e.kind() == std::io::ErrorKind::StorageFull
                        ),
                        "{what}, room {room}: {error}"
                    );
                }
                let (error, taken) = run(text.len());
                assert!(error.to_string().contains("way 11"), "{what}: {error}");
                assert_eq!(taken, text, "{what}");
            }
        }
    }
}
