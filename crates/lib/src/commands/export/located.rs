//! Export with way locations resolved by the sparse join
//! (`commands::way_locations`), and the ordered GeoJSON sink for the checked,
//! uncompressed way blocks it hands over.

use std::collections::HashSet;
use std::io::Write;

use crate::block_builder::OwnedBlock;
use crate::commands::input_front::{InputFront, require_sorted};
use crate::commands::way_locations::{
    JoinOptions, SparseNodes, StoreChoice, StoreLimit, StoreRequest, Target, WaySink, choose_store,
    page_cache_budget_bytes, run_join, write_indexed,
};
use crate::geo::Bbox;
use crate::idset::IdSet;
use crate::read::input::{InputSource, PinnedInput};
use crate::scratch::RunScratch;
use crate::tag_expr::TagExpression;
use crate::{ElementKind, Error, PrimitiveBlock, Result};

use super::{
    EXPORT_WORKER_CHUNK_CAP, EscapedStrings, ExportFormat, ExportKinds, ExportStats,
    FeatureConsumer, Formatted, Request, format_for_worker,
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
    /// each time a way refers to it, and those of ways that are not exported
    /// count too. Only with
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
                "{} missing locations filled with (0, 0)",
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
/// kind of its elements, their number and the range of their IDs is checked, the rest is not.
///
/// It must be a regular file. It is read more than once, and pinned for the run:
/// see [`InputSource::pin`]. That does not help against changes to the file
/// itself, which must not happen during the run.
///
/// In a file with history, every version of a way is treated as a way of its own.
/// All get the same location for a node: if a node of a way has several versions,
/// deleted ones included, their locations must be the same, or the call fails. So a
/// way can have a location from another time.
///
/// Coordinates are cut to 7 decimals, also before they are compared with each other
/// or with the box. [`export`](crate::geojson::export) rounds them.
///
/// # Output
///
/// Nothing is written before the header, the indexdata of the first blob and the
/// size of the table below have been accepted. Unless
/// [`ignore_missing_nodes`](LocateAndExportWaysOptions::ignore_missing_nodes) is on,
/// no feature with a missing node is ever written, however the call ends. That the
/// call fails for one shows only when all ways have been looked at, so other features
/// can have been written by then.
///
/// # Memory and temporary files
///
/// The locations of the nodes are kept in a table, as with
/// `LocationIndex::Sparse` of `pbfhogg::transform`: a temporary file in
/// `scratch`, mapped into memory, of 8 bytes for each different node that ways refer
/// to, whether the input has it or not (and of 8 bytes if there is none), or a
/// table in memory of all nodes, if the
/// [`Host`](crate::host::Host) knows of enough memory. The IDs that ways refer to are
/// held in memory with the first.
///
/// If the host knows of more than 3 GiB of available memory, the table may take only
/// a part of what goes beyond, or the call fails before it is made. This is judged
/// first by an estimate that counts every node in the indexdata, so a file with mostly
/// nodes that are in no way can be refused without need. If the host knows of 3 GiB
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
/// - [`MissingNodeLocations`](crate::ErrorKind::MissingNodeLocations): a way has a
///   node that the input does not have, and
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
///   be decoded: a node of a way is in the input more than once, at different
///   locations, or its location is not on the globe. This is so with
///   `ignore_missing_nodes` too.
/// - [`BlobTooLarge`](crate::ErrorKind::BlobTooLarge): something does not fit a
///   blob of a PBF.
/// - [`InputReplaced`](crate::ErrorKind::InputReplaced): the input was replaced by
///   another file during the run, and the first could not be reached again.
///
/// Many of these can come from elements that are not exported. The operation finds
/// the locations as one would that writes a PBF with them, and refuses what cannot be
/// written to such a file: a way that is not chosen but misses a node, a node with a tag
/// whose user name cannot be read, a header that is too large.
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
    let host = &host.enter()?;
    host.invocation.check()?;
    let request = options.request();
    if let Some(bbox) = request.bbox {
        bbox.validate()?;
    }
    // One pin for every pass, as `altw::add_locations_to_ways_to` explains.
    let input = &input.into().pin(host)?;
    let join = JoinOptions {
        keep_untagged_nodes: false,
        inject_prepass: false,
        ignore_missing_nodes: options.ignore_missing_nodes,
        direct_reads: false,
    };
    let (nodes, shared) = choose_nodes(input, &join, host)?;
    // Nothing is written before the input has been accepted this far.
    host.invocation.check()?;
    let mut sink = LocatedExport {
        consumer: FeatureConsumer::new(output, request)?,
        ignore_missing_nodes: options.ignore_missing_nodes,
        refusal: None,
    };
    let joined = run_join(
        input,
        &join,
        shared.as_ref(),
        |sets| {
            write_indexed(
                input,
                Target::Export(&mut sink),
                nodes,
                sets,
                &join,
                host,
                &scratch,
            )
        },
        host,
    )?;
    let exported = sink.finish(host)?;
    drop(scratch);
    Ok(LocateAndExportWaysStats {
        ways_written: exported.ways_written,
        ways_without_tag_properties: exported.ways_without_tag_properties,
        ways_with_invalid_geometry: exported.ways_with_invalid_geometry,
        missing_locations: joined.missing_locations,
    })
}

/// The nodes to store for the join. The run `add_locations_to_ways` would make of
/// the input with an explicit sparse index, except that there is no other index to
/// turn to: the input must be sorted and indexed, and a store too large for the
/// page cache is refused before it is created.
fn choose_nodes(
    input: &PinnedInput,
    join: &JoinOptions,
    host: &crate::host::Entered<'_>,
) -> Result<(SparseNodes, Option<IdSet>)> {
    let mut front = InputFront::open(input, join.direct_reads, host)?;
    // The header's answer comes first, so an unsorted input is refused as
    // that before its first data blob is read.
    require_sorted(
        front.is_sorted()?,
        input.path(),
        "input PBF",
        "Resolving way locations during export needs sorted indexed input.",
    )?;
    let budget = if front.indexed()? {
        page_cache_budget_bytes(host.resources.memory_available())
    } else {
        None
    };
    let indexed = front.require_indexdata(
        false,
        "resolving way locations during export requires blob-level indexdata",
        host,
    )?;
    drop(front);
    let request = StoreRequest {
        direct_reads: join.direct_reads,
        indexed,
        inject_prepass: join.inject_prepass,
        budget,
        counts: None,
        limit: StoreLimit::EstimateAndExact,
    };
    match choose_store(input, &request, host)? {
        StoreChoice::Ready(nodes, shared) => Ok((nodes, shared)),
        StoreChoice::OverBudget(over) => Err(crate::error::new_error(
            crate::ErrorKind::SparseExportOverBudget {
                store_bytes: over.store_bytes,
                extra_anon_bytes: over.extra_anon_bytes,
                budget_bytes: over.budget_bytes,
            },
        )),
    }
}

/// What the join's workers hand to the existing ordered consumer. Most
/// input blobs yield one output block, formatted on the worker. A cut
/// may yield several, so format those one at a time on the consumer
/// instead of accumulating several chunks under a single pool credit.
struct LocatedBlock(LocatedBody);

enum LocatedBody {
    One(Result<Formatted>),
    Split(Vec<OwnedBlock>),
}

fn decode(block: OwnedBlock) -> Result<PrimitiveBlock> {
    let decoded = PrimitiveBlock::from_vec(block.bytes)?;
    decoded.refuse_foreign_kind(Some(ElementKind::Way))?;
    Ok(decoded)
}

struct LocatedExport<'a, W> {
    consumer: FeatureConsumer<'a, W>,
    ignore_missing_nodes: bool,
    // If the join would refuse the input, the staged route never reaches
    // export. Keep the first export-side data refusal and continue the
    // join, including counting all missing references.
    refusal: Option<Error>,
}

impl<'a, W: Write> WaySink for &mut LocatedExport<'a, W> {
    type Options = Request<'a>;
    type Batch = LocatedBlock;

    fn options(&self) -> Self::Options {
        self.consumer.opts
    }

    fn prepare(mut blocks: Vec<OwnedBlock>, opts: &Self::Options) -> Self::Batch {
        if blocks.len() == 1
            && let Some(block) = blocks.pop()
        {
            return LocatedBlock(LocatedBody::One(
                decode(block).map(|block| format_for_worker(block, opts, EXPORT_WORKER_CHUNK_CAP)),
            ));
        }
        LocatedBlock(LocatedBody::Split(blocks))
    }

    fn consume(&mut self, block: LocatedBlock, missing: u64) -> Result<()> {
        // `run_join` refuses the run for a missing location only once it has
        // counted them all. What the caller's writer has got by then cannot be
        // taken back, so no block from the first with one on reaches it.
        let withheld = missing > 0 && !self.ignore_missing_nodes;
        if withheld || self.refusal.is_some() {
            return Ok(());
        }
        match block.0 {
            LocatedBody::One(Ok(formatted)) => self.refusal = self.consumer.consume(formatted)?,
            LocatedBody::One(Err(error)) => self.refusal = Some(error),
            LocatedBody::Split(blocks) => {
                for block in blocks {
                    self.refusal = match decode(block) {
                        Ok(block) => self
                            .consumer
                            .format_and_write(&block, &mut EscapedStrings::default())?,
                        Err(error) => Some(error),
                    };
                    if self.refusal.is_some() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

impl<W: Write> LocatedExport<'_, W> {
    fn finish(self, host: &crate::host::Entered<'_>) -> Result<ExportStats> {
        if let Some(error) = self.refusal {
            return Err(error);
        }
        self.consumer.finish(host)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{LocateAndExportWaysOptions, LocatedBody, LocatedExport, locate_and_export_ways};
    use crate::block_builder::{BlockBuilder, HeaderBuilder, OwnedBlock};
    use crate::commands::export::FeatureConsumer;
    use crate::commands::way_locations::WaySink;
    use crate::commands::way_locations::test_host::sparse_test_host;
    use crate::tunables::AUTO_ANON_HEADROOM_BYTES;
    use crate::writer::{Compression, PbfWriter};
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn located_export_refuses_over_budget_before_allocating_the_store() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        let mut writer = PbfWriter::to_path_sync(&input, Compression::None).unwrap();
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 100, 200, [], None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        builder.add_way(100, [("highway", "residential")], &[1, 2, 3, 4], None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
        drop(writer);

        let options = LocateAndExportWaysOptions {
            format: super::ExportFormat::FeatureCollection,
            ignore_missing_nodes: true,
            ..LocateAndExportWaysOptions::default()
        };
        // A one-byte budget fails the header estimate. A 24-byte budget
        // passes that estimate but fails once missing references are counted.
        for (budget, collects_refs) in [(1, false), (24, true)] {
            let (host, mode) = sparse_test_host(Some(AUTO_ANON_HEADROOM_BYTES + budget));
            let scratch = crate::scratch::RunScratch::create(dir.path(), &host).unwrap();
            let mut output = Vec::new();
            let error = locate_and_export_ways(&input, &mut output, scratch, &options, &host)
                .err()
                .unwrap();
            assert!(
                matches!(
                    error.kind(),
                    crate::ErrorKind::SparseExportOverBudget { budget_bytes, .. }
                        if *budget_bytes == budget
                ),
                "{error}"
            );
            assert_eq!(mode.collected_refs.load(Relaxed), collects_refs);
            assert_eq!(mode.all_nodes.load(Relaxed), -1);
            assert!(output.is_empty(), "nothing is written before the refusal");
        }
    }

    /// The sink withholds a batch of several blocks whole, and every later one,
    /// once it is told of a missing location. The numbers here are made up: that they
    /// arrive with the blob they belong to is for the integration test.
    #[test]
    fn a_missing_location_withholds_a_divided_blob_whole() {
        let located = |id: i64| -> OwnedBlock {
            let mut builder = BlockBuilder::new();
            builder.add_way_with_locations(
                id,
                [("highway", "path")],
                &[1, 2],
                &[(5, 6), (7, 8)],
                None,
            );
            builder.take_owned().unwrap().unwrap()
        };
        for ignore_missing_nodes in [false, true] {
            let options = LocateAndExportWaysOptions::default();
            let mut output = Vec::new();
            let mut sink = LocatedExport {
                consumer: FeatureConsumer::new(&mut output, options.request()).unwrap(),
                ignore_missing_nodes,
                refusal: None,
            };
            let mut sink = &mut sink;
            // The number of missing locations is that of all blobs so far.
            for (ids, missing) in [([10, 11], 0), ([20, 21], 1), ([30, 31], 1)] {
                let blocks = ids.map(located).into();
                let batch = <&mut LocatedExport<'_, &mut Vec<u8>> as WaySink>::prepare(
                    blocks,
                    &options.request(),
                );
                assert!(matches!(batch.0, LocatedBody::Split(_)));
                sink.consume(batch, missing).unwrap();
            }
            let written: Vec<_> = String::from_utf8(output)
                .unwrap()
                .lines()
                .map(|line| {
                    let (_, rest) = line.split_once("\"@id\":").unwrap();
                    rest[..2].parse::<i64>().unwrap()
                })
                .collect();
            let all = [10, 11, 20, 21, 30, 31];
            assert_eq!(written, &all[..if ignore_missing_nodes { 6 } else { 2 }]);
        }
    }
}
