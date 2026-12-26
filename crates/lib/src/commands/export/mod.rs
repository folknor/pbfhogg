//! Streaming GeoJSON export.
//!
//! The decode workers format each data block's features into a chunk of
//! complete feature bodies; the ordered consumer on the calling thread
//! writes them in file order. A failed write stops the read, and so does a
//! refused element in [`export`]. `locate_and_export_ways` looks up the nodes
//! of every way it chooses before it reports one.

mod geometry;
pub(crate) mod located;
mod properties;
mod writer;

use std::collections::HashSet;
use std::io::Write;

use crate::geo::Bbox;
use crate::owned::TypeFilter;
use crate::read::input::InputSource;
use crate::read::pipeline::{DecodeTransform, Decoder};
use crate::tag_expr::{TagExpression, tag_matches};
use crate::tunables::{EXPORT_CONSUMER_BATCH_BYTES, EXPORT_WORKER_CHUNK_CAP};
use crate::{Element, ElementKind, ElementReader, PrimitiveBlock};

use geometry::{Ordinate, Positions, is_area_tags, way_shape, write_point, write_way};
use properties::{
    EscapedStrings, MetaClaims, SeenKeys, Stop, emits_tag, reserve, write_properties,
};
use writer::FeatureWriter;

/// How the features are put together into a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportFormat {
    /// One feature on each line, and nothing around them. Without features the
    /// output is empty.
    ///
    /// There is no record separator (the byte 0x1E) before a feature, which
    /// RFC 8142 asks for in a GeoJSON text sequence.
    #[default]
    NewlineDelimited,
    /// One GeoJSON `FeatureCollection` that holds all features, on one line.
    FeatureCollection,
}

/// Which kinds of element [`export`] takes. Relations have no features.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportKinds {
    /// Nodes and ways.
    #[default]
    NodesAndWays,
    /// Nodes only.
    Nodes,
    /// Ways only.
    Ways,
}

impl ExportKinds {
    fn nodes(self) -> bool {
        matches!(self, Self::NodesAndWays | Self::Nodes)
    }

    fn ways(self) -> bool {
        matches!(self, Self::NodesAndWays | Self::Ways)
    }

    fn admits(self, kind: ElementKind) -> bool {
        match kind {
            ElementKind::Node => self.nodes(),
            ElementKind::Way => self.ways(),
            ElementKind::Relation => false,
        }
    }
}

/// Options of [`export`].
#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// How the features are put together.
    pub format: ExportFormat,
    /// Which kinds of element to export. If ways are among them, the input must
    /// declare that its ways have locations, whatever the other options leave of
    /// the ways.
    pub kinds: ExportKinds,
    /// Export only elements with a tag that one of these matches, whether that tag
    /// is written or not. An expression limited to some kinds of element matches none of
    /// the others. An
    /// empty list, which is the default, chooses all.
    pub expressions: Vec<TagExpression>,
    /// The keys of the tags to write as [properties](crate::geojson#properties).
    /// `None`, the default, is every key. An element without a tag to write [is
    /// left out](crate::geojson#which-elements-become-features), so an empty set
    /// leaves out every element.
    pub properties: Option<HashSet<String>>,
    /// Export only nodes in this box and ways with a node in it, edges included.
    /// Edges and locations are compared after rounding to 10^-7 degree. Ways are
    /// not cut. A way that only passes through the box, or surrounds it, is not
    /// exported.
    pub bbox: Option<Bbox>,
    /// Write the [metadata](crate::geojson#properties) of the elements too, as far
    /// as they have it.
    pub metadata: bool,
    /// Decode every blob of elements, instead of trusting its indexdata about
    /// which kind it holds.
    ///
    /// Blobs that by their indexdata hold only relations, or a kind that
    /// [`kinds`](Self::kinds) leaves out, are skipped otherwise. If that is
    /// wrong, their features are missing without an error. Input with indexdata on
    /// only some of its blobs is refused all the same.
    pub distrust_blob_indexes: bool,
}

/// What the formatter reads of a request, borrowed from the options of either
/// operation.
#[derive(Clone, Copy)]
pub(in crate::commands) struct Request<'a> {
    format: ExportFormat,
    kinds: ExportKinds,
    expressions: &'a [TagExpression],
    properties: Option<&'a HashSet<String>>,
    bbox: Option<&'a Bbox>,
    metadata: bool,
}

impl ExportOptions {
    fn request(&self) -> Request<'_> {
        Request {
            format: self.format,
            kinds: self.kinds,
            expressions: &self.expressions,
            properties: self.properties.as_ref(),
            bbox: self.bbox.as_ref(),
            metadata: self.metadata,
        }
    }
}

/// What [`export`] wrote, and what it left out.
///
/// The numbers do not add up to those of the input. Of the kinds asked for,
/// elements without a tag to write are counted first. Of the others, only those are
/// counted that [`expressions`](ExportOptions::expressions) and
/// [`bbox`](ExportOptions::bbox) choose.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportStats {
    /// Nodes exported.
    pub nodes_written: u64,
    /// Ways exported.
    pub ways_written: u64,
    /// Nodes left out because they have no tag to write as a property, in the box or
    /// not.
    pub nodes_without_tag_properties: u64,
    /// Ways left out because they have no tag to write as a property, in the box or
    /// not.
    pub ways_without_tag_properties: u64,
    /// Nodes that were chosen, but have a location that is not on the globe.
    pub nodes_with_invalid_geometry: u64,
    /// Ways that were chosen, but have [no valid
    /// geometry](crate::geojson#geometry).
    pub ways_with_invalid_geometry: u64,
}

impl ExportStats {
    /// All features written.
    #[must_use]
    pub fn features_written(&self) -> u64 {
        self.nodes_written + self.ways_written
    }

    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        writeln!(
            w,
            "Exported {} features ({} nodes, {} ways); skipped {} untagged nodes, {} untagged ways, {} invalid nodes, and {} invalid ways",
            self.features_written(),
            self.nodes_written,
            self.ways_written,
            self.nodes_without_tag_properties,
            self.ways_without_tag_properties,
            self.nodes_with_invalid_geometry,
            self.ways_with_invalid_geometry
        )
    }

    fn add(&mut self, other: &Self) {
        self.nodes_written += other.nodes_written;
        self.ways_written += other.ways_written;
        self.nodes_without_tag_properties += other.nodes_without_tag_properties;
        self.ways_without_tag_properties += other.ways_without_tag_properties;
        self.nodes_with_invalid_geometry += other.nodes_with_invalid_geometry;
        self.ways_with_invalid_geometry += other.ways_with_invalid_geometry;
    }
}

// Every call site passes node_kind() or way_kind(), each exactly one kind.
// With that invariant, the implication tests below mean that the expression
// admits that kind; this is not a test for overlapping multi-kind filters.
// Export's filter is optional: no expressions means accept, whereas the PBF
// and OSC tags-filter predicates return false for an empty list. Clone the
// borrowed tag iterator per applicable expression rather than collecting tags.
// Parsing and individual tag semantics are shared through tag_expr.
fn matches_expressions<'a, T>(expressions: &[TagExpression], tags: &T, kind: &TypeFilter) -> bool
where
    T: Iterator<Item = (&'a str, &'a str)> + Clone,
{
    expressions.is_empty()
        || expressions.iter().any(|expression| {
            let admitted = (!kind.nodes || expression.type_filter.nodes)
                && (!kind.ways || expression.type_filter.ways)
                && (!kind.relations || expression.type_filter.relations);
            admitted
                && (*tags)
                    .clone()
                    .any(|(key, value)| tag_matches(&expression.matcher, key, value))
        })
}

fn node_kind() -> TypeFilter {
    TypeFilter {
        nodes: true,
        ways: false,
        relations: false,
    }
}

fn way_kind() -> TypeFilter {
    TypeFilter {
        nodes: false,
        ways: true,
        relations: false,
    }
}

/// One block's formatted features.
#[derive(Default)]
struct Chunk {
    /// Every complete feature body, back to back, without separators.
    bytes: Vec<u8>,
    /// Byte end of each feature body in `bytes`.
    ends: Vec<usize>,
    stats: ExportStats,
    /// The refusal that ended the block, after its complete features: it is
    /// returned once they are written, as the serial walk wrote them before
    /// reaching the refused element. Carried in the result, not as the
    /// read's own error, so the engine does not relocate it at the blob.
    error: Option<crate::Error>,
}

impl Chunk {
    fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
        self.stats = ExportStats::default();
    }
}

/// What a decode worker hands the ordered consumer for one data block.
enum Formatted {
    Chunk(Chunk),
    /// Its text would pass [`EXPORT_WORKER_CHUNK_CAP`]: the consumer formats
    /// it again and writes it a batch at a time, reusing escaped strings and
    /// the locations that were looked up. The worker's feature bytes and
    /// counts are discarded.
    Oversize(PrimitiveBlock, EscapedStrings, Option<Resolved>),
}

/// The locations looked up for the ways of one block that [`choose_way`]
/// chooses, in their order.
#[derive(Default)]
struct Resolved {
    /// Latitude and longitude of every reference, way after way.
    nodes: Vec<(i32, i32)>,
    /// Where each way's locations end in `nodes`.
    ends: Vec<usize>,
}

/// Hands each chosen way of a block its own part of a [`Resolved`], whatever
/// becomes of the way: one that the box leaves out, or whose geometry ends
/// early, takes no more and no less.
struct ResolvedWays<'r> {
    nodes: &'r [(i32, i32)],
    ends: std::slice::Iter<'r, usize>,
    /// Where the next way's locations start.
    start: usize,
}

impl<'r> ResolvedWays<'r> {
    fn new(resolved: &'r Resolved) -> Self {
        Self {
            nodes: &resolved.nodes,
            ends: resolved.ends.iter(),
            start: 0,
        }
    }

    fn next_way(&mut self) -> crate::Result<&'r [(i32, i32)]> {
        self.ends
            .next()
            .and_then(|&end| self.nodes.get(std::mem::replace(&mut self.start, end)..end))
            .ok_or_else(|| crate::Error::internal("export formats a way it did not locate"))
    }

    /// Every way was formatted.
    fn finish(&self) -> crate::Result<()> {
        if self.ends.len() == 0 {
            return Ok(());
        }
        Err(crate::Error::internal(
            "export located a way it does not format",
        ))
    }
}

/// What the tags of a way decide about it. The box and the geometry, which
/// need its locations, come after.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WayChoice {
    /// No tag to write.
    NoProperty,
    /// No tag that the expressions match.
    Unmatched,
    Chosen,
}

/// The one judgement of a way by its tags: `locate_and_export_ways` asks for
/// the nodes of the ways it chooses and no others.
fn choose_way(way: &crate::Way<'_>, opts: &Request<'_>) -> WayChoice {
    let tags = way.tags();
    if !tags.clone().any(|(key, _)| emits_tag(key, opts)) {
        WayChoice::NoProperty
    } else if matches_expressions(opts.expressions, &tags, &way_kind()) {
        WayChoice::Chosen
    } else {
        WayChoice::Unmatched
    }
}

/// The decode-worker side of export: passes over a data blob whose
/// indexdata claims a kind export does not emit under `--type` (relations
/// always), by its header (`DecodeTransform::wants`), unless the claims are
/// distrusted, and formats every other data block.
///
/// The skip is the transform's, not a `BlobFilter`'s: a filter makes the
/// read note an unindexed input, and export proceeds without indexdata
/// silently. Expression and tag-key pruning are not made at all, though the
/// expressions and tagdata would allow them: the summary counts untagged
/// elements of every selected kind before any expression is applied, and a
/// blob skipped on its key set would drop them from it.
struct ExportBlocks<'o> {
    request: Request<'o>,
    /// Skip nothing on a claim.
    distrust: bool,
    cap: usize,
}

impl DecodeTransform for ExportBlocks<'_> {
    type Out = Formatted;
    const PARSE_INDEXDATA: bool = true;

    fn selects(&self) -> bool {
        !self.distrust
    }

    /// An unindexed blob is kept: its elements are selected after decoding.
    fn wants(&self, header: &crate::blob::WireBlobHeader) -> bool {
        header
            .index()
            .is_none_or(|index| self.request.kinds.admits(index.kind))
    }

    fn apply(
        &self,
        _blob: crate::read::pipeline::DataBlob<'_>,
        decode: Decoder<'_>,
    ) -> Option<crate::Result<Formatted>> {
        Some(
            decode
                .block()
                .map(|block| format_for_worker(block, &self.request, None, self.cap)),
        )
    }
}

/// `resolved` holds the locations looked up for the ways of `block`, or
/// `None` where the ways carry their own.
fn format_for_worker(
    block: PrimitiveBlock,
    opts: &Request<'_>,
    resolved: Option<Resolved>,
    cap: usize,
) -> Formatted {
    let mut chunk = Chunk::default();
    let mut positions = Positions::default();
    let mut escaped = EscapedStrings::default();
    match format_block(
        &block,
        opts,
        resolved.as_ref(),
        &mut positions,
        &mut escaped,
        &mut chunk,
        cap,
        &mut |_| true,
    ) {
        Ok(()) => Formatted::Chunk(chunk),
        Err(Overflow) => Formatted::Oversize(block, escaped, resolved),
    }
}

/// The formatting buffer's cap was reached.
struct Overflow;

/// Formats every element of `block` into `chunk`, appending only while the
/// chunk stays within `cap`. After each complete feature, `drained` may
/// write the chunk's complete features and clear it; it returns `false` to
/// stop the block. A refusal truncates the chunk to its complete features
/// and is recorded in `chunk.error`.
#[allow(clippy::too_many_arguments)]
fn format_block(
    block: &PrimitiveBlock,
    opts: &Request<'_>,
    resolved: Option<&Resolved>,
    positions: &mut Positions,
    escaped: &mut EscapedStrings,
    chunk: &mut Chunk,
    cap: usize,
    drained: &mut dyn FnMut(&mut Chunk) -> bool,
) -> Result<(), Overflow> {
    let mut seen = SeenKeys::default();
    let mut resolved = resolved.map(ResolvedWays::new);
    let mut untagged = 0;
    let format = |element| {
        let start = chunk.bytes.len();
        let mut feature = Feature {
            opts,
            resolved: resolved.as_mut(),
            positions: &mut *positions,
            seen: &mut seen,
            escaped: &mut *escaped,
            chunk: &mut *chunk,
            cap,
        };
        match feature.element(&element) {
            Ok(false) => Ok(()),
            Ok(true) => {
                chunk.ends.push(chunk.bytes.len());
                if drained(chunk) {
                    Ok(())
                } else {
                    Err(Halt::Done)
                }
            }
            Err(Stop::Overflow) => Err(Halt::Overflow),
            Err(Stop::Refused(error)) => {
                chunk.bytes.truncate(start);
                chunk.error = Some(error);
                Err(Halt::Done)
            }
        }
    };
    // Untagged nodes, most of them, are counted and never built.
    let wants_nodes = opts.kinds.nodes();
    let keep = |row: crate::read::dense::NodeRow| {
        untagged += u64::from(wants_nodes && !row.tagged);
        Ok(wants_nodes && row.tagged)
    };
    let halted = block.visit_elements(opts.metadata, keep, format);
    chunk.stats.nodes_without_tag_properties += untagged;
    match halted {
        Ok(()) => {
            if let Some(Err(error)) = resolved.map(|resolved| resolved.finish()) {
                chunk.error = Some(error);
            }
            Ok(())
        }
        Err(Halt::Done) => Ok(()),
        Err(Halt::Overflow) => Err(Overflow),
    }
}

/// Why a block's elements stopped early.
enum Halt {
    /// The caller stopped it, or a refusal is recorded in the chunk.
    Done,
    Overflow,
}

/// A node's position, as its accessors report it.
#[derive(Clone, Copy)]
struct Point {
    lon: Ordinate,
    lat: Ordinate,
}

/// One element's formatting, over the block's shared state.
struct Feature<'f, 'a, 'r> {
    opts: &'f Request<'f>,
    /// The looked-up locations, or `None` where the ways carry their own.
    resolved: Option<&'f mut ResolvedWays<'r>>,
    positions: &'f mut Positions,
    seen: &'f mut SeenKeys<'a>,
    escaped: &'f mut EscapedStrings,
    chunk: &'f mut Chunk,
    cap: usize,
}

impl<'a> Feature<'_, 'a, '_> {
    /// Selects and formats one element, counting it. `Ok(true)` when a feature
    /// body was appended.
    fn element(&mut self, element: &Element<'a>) -> Result<bool, Stop> {
        let opts = self.opts;
        match element {
            Element::Node(node) if opts.kinds.nodes() => {
                let point = || Point {
                    lon: Ordinate {
                        nano: node.nano_lon_exact(),
                        deg: node.lon(),
                    },
                    lat: Ordinate {
                        nano: node.nano_lat_exact(),
                        deg: node.lat(),
                    },
                };
                self.node(node.id(), node.tags(), point, || {
                    Some(MetaClaims::from_info(&node.info()))
                })
            }
            Element::DenseNode(node) if opts.kinds.nodes() => {
                let point = || Point {
                    lon: Ordinate {
                        nano: node.nano_lon_exact(),
                        deg: node.lon(),
                    },
                    lat: Ordinate {
                        nano: node.nano_lat_exact(),
                        deg: node.lat(),
                    },
                };
                self.node(node.id(), node.tags(), point, || {
                    node.info().map(crate::DenseNodeInfo::claims)
                })
            }
            Element::Way(way) if opts.kinds.ways() => self.way(way),
            _ => Ok(false),
        }
    }

    /// A tagged node selected by `--bbox` and the expressions becomes a
    /// Point; an untagged one, or one outside the geographic domain, is
    /// counted. `point` is computed only for a tagged node that a selection
    /// needs it for, and `meta` is read only under `--metadata`.
    fn node<T>(
        &mut self,
        id: i64,
        tags: T,
        point: impl FnOnce() -> Point,
        meta: impl FnOnce() -> Option<MetaClaims<'a>>,
    ) -> Result<bool, Stop>
    where
        T: Iterator<Item = (&'a str, &'a str)> + Clone,
    {
        let opts = self.opts;
        if !tags.clone().any(|(key, _)| emits_tag(key, opts)) {
            self.chunk.stats.nodes_without_tag_properties += 1;
            return Ok(false);
        }
        let selected = || matches_expressions(opts.expressions, &tags, &node_kind());
        let point = if let Some(bbox) = opts.bbox {
            let point = point();
            if !bbox.contains(point.lat.deg, point.lon.deg) || !selected() {
                return Ok(false);
            }
            point
        } else if selected() {
            point()
        } else {
            return Ok(false);
        };
        if !self.positions.fill_point(point.lon, point.lat) {
            self.chunk.stats.nodes_with_invalid_geometry += 1;
            return Ok(false);
        }
        let meta = if opts.metadata { meta() } else { None };
        let out = &mut self.chunk.bytes;
        begin_feature(out, self.positions, self.cap)?;
        write_point(out, self.positions);
        end_feature(
            out,
            self.seen,
            self.escaped,
            id,
            "node",
            tags,
            meta.as_ref(),
            opts,
            self.cap,
        )?;
        self.chunk.stats.nodes_written += 1;
        Ok(true)
    }

    /// A tagged way selected by the expressions and `--bbox` becomes a
    /// LineString or Polygon; an untagged one, or one with invalid
    /// geometry, is counted.
    fn way(&mut self, way: &crate::Way<'a>) -> Result<bool, Stop> {
        let opts = self.opts;
        match choose_way(way, opts) {
            WayChoice::NoProperty => {
                self.chunk.stats.ways_without_tag_properties += 1;
                return Ok(false);
            }
            WayChoice::Unmatched => return Ok(false),
            WayChoice::Chosen => {}
        }
        let tags = way.tags();
        let scan = if let Some(resolved) = &mut self.resolved {
            let locations = resolved.next_way()?.iter().copied();
            let locations = locations.map(crate::WayNodeLocation::from_decimicro);
            self.positions
                .fill_way(locations.zip(way.refs()), opts.bbox)
        } else {
            // Block validation guarantees that a way with locations has one
            // per ref.
            self.positions
                .fill_way(way.node_locations().zip(way.refs()), opts.bbox)
        };
        if !scan.hits_bbox {
            return Ok(false);
        }
        let shape = if scan.valid {
            way_shape(
                self.positions,
                scan.closed_refs && is_area_tags(tags.clone()),
            )
        } else {
            None
        };
        let Some(shape) = shape else {
            self.chunk.stats.ways_with_invalid_geometry += 1;
            return Ok(false);
        };
        let meta = opts.metadata.then(|| MetaClaims::from_info(&way.info()));
        let out = &mut self.chunk.bytes;
        begin_feature(out, self.positions, self.cap)?;
        write_way(out, self.positions, shape);
        end_feature(
            out,
            self.seen,
            self.escaped,
            way.id(),
            "way",
            tags,
            meta.as_ref(),
            opts,
            self.cap,
        )?;
        self.chunk.stats.ways_written += 1;
        Ok(true)
    }
}

/// Starts a feature body whose geometry is `positions`, once the chunk has
/// room for that geometry.
fn begin_feature(out: &mut Vec<u8>, positions: &Positions, cap: usize) -> Result<(), Stop> {
    reserve(out, positions.bound(), cap)?;
    out.extend_from_slice(b"{\"type\":\"Feature\",\"geometry\":");
    Ok(())
}

/// Ends a feature body with its properties.
#[allow(clippy::too_many_arguments)]
fn end_feature<'a, T>(
    out: &mut Vec<u8>,
    seen: &mut SeenKeys<'a>,
    escaped: &mut EscapedStrings,
    id: i64,
    object_type: &str,
    tags: T,
    meta: Option<&MetaClaims<'a>>,
    opts: &Request<'_>,
    cap: usize,
) -> Result<(), Stop>
where
    T: Iterator<Item = (&'a str, &'a str)>,
{
    out.extend_from_slice(b",\"properties\":");
    write_properties(out, seen, escaped, id, object_type, tags, meta, opts, cap)?;
    out.push(b'}');
    Ok(())
}

/// Export nodes and ways as GeoJSON, ways with the locations they carry.
///
/// The header must declare that they carry them (`LocationsOnWays`), which it does
/// not in common downloads. For such a file, set
/// [`kinds`](ExportOptions::kinds) to nodes only, and export the ways with
/// [`locate_and_export_ways`](crate::geojson::locate_and_export_ways).
///
/// Which elements become features, and how, is told
/// [in the module](crate::geojson#which-elements-become-features).
///
/// # Input
///
/// The input needs no indexdata, and its elements can be in any order. It is gone
/// through once, so it can be the path of a pipe. A read of the pipe that is waiting for
/// data is not interrupted: if writing the output fails, or the invocation is
/// cancelled, the call returns only once the pipe has given more or been closed.
///
/// The locations of the ways are taken as they are, and not compared with the
/// nodes. If the file was made with the `ignore_missing_nodes` of
/// `pbfhogg::transform::add_locations_to_ways`, a location (0, 0) that stands for a
/// missing node is exported like any other. A way can lack locations in spite of
/// the header. If it is chosen, it is counted as one without a valid geometry, but
/// with a [`bbox`](ExportOptions::bbox) it is never chosen.
///
/// In a file with history, every version of an element is treated as an element
/// of its own, deleted ones included.
///
/// Coordinates are rounded to 7 decimals.
///
/// # Errors
///
/// Besides the [errors both operations share](crate::geojson#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`MissingFeature`](crate::ErrorKind::MissingFeature): ways are to be
///   exported, and the header does not declare `LocationsOnWays`. Nothing has
///   been written.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): only some of the
///   blobs have indexdata.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded blob
///   holds another kind of element than its indexdata claims, and
///   [`distrust_blob_indexes`](ExportOptions::distrust_blob_indexes) is off.
///
/// # Example
///
/// Write the nodes that are restaurants to a file, which appears only if the export
/// succeeds. Restaurants that are drawn as buildings are ways, and need another export.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::geojson::{ExportKinds, ExportOptions, export};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let output = Output::new(
///     Path::new("restaurants.ndjson"),
///     Overwrite::Refuse,
///     &host.diagnostics,
/// )?
/// .bind(&host.invocation)?;
/// let mut text = output.writer()?;
/// let options = ExportOptions {
///     kinds: ExportKinds::Nodes,
///     expressions: vec!["amenity=restaurant".parse()?],
///     ..ExportOptions::default()
/// };
/// let stats = export(Path::new("denmark.osm.pbf"), &mut text, &options, host)?;
/// text.finish()?;
/// output.publish()?;
/// println!("{} nodes", stats.nodes_written);
/// # Ok(())
/// # }
/// ```
pub fn export<'a>(
    input: impl Into<InputSource<'a>>,
    output: &mut impl Write,
    options: &ExportOptions,
    host: &crate::host::Host,
) -> crate::Result<ExportStats> {
    export_capped(input, output, options, host, EXPORT_WORKER_CHUNK_CAP)
}

/// [`export`] with the worker's chunk cap as a parameter, so a test can
/// send every block down the consumer's path.
fn export_capped<'a, W: Write>(
    input: impl Into<InputSource<'a>>,
    out: W,
    options: &ExportOptions,
    host: &crate::host::Host,
    cap: usize,
) -> crate::Result<ExportStats> {
    let host = &host.enter()?;
    host.invocation.check()?;
    let request = options.request();
    if let Some(bbox) = request.bbox {
        bbox.validate()?;
    }
    let input = input.into();
    let path = input.path();
    let reader = ElementReader::open_in(input, false, host)?;
    if request.kinds.ways() {
        crate::commands::input_front::require_locations_on_ways(
            reader.header(),
            path,
            "cannot export ways",
        )?;
    }

    // A decoded block holding a kind its indexdata does not claim is
    // refused: the blobs `ExportBlocks` skips are skipped on that same
    // claim. A run that skips none has no use for the claims.
    let reader = if options.distrust_blob_indexes {
        reader
    } else {
        reader.refusing_kind_claims()
    };

    let mut consumer = FeatureConsumer::new(out, request)?;
    let blocks = ExportBlocks {
        request,
        distrust: options.distrust_blob_indexes,
        cap,
    };

    // A refusal arrives in file order after any complete features before
    // it. A failed write stops the read and joins its workers.
    reader.for_each_fused_blob(blocks, |formatted| {
        consumer.consume(formatted)?.map_or(Ok(()), Err)
    })?;
    consumer.finish(host)
}

/// Ordered output shared by both operations. Element refusals are returned
/// separately from sink failures, so that `locate_and_export_ways` can finish
/// its lookups before it reports one.
struct FeatureConsumer<'o, W> {
    opts: Request<'o>,
    writer: FeatureWriter<W>,
    stats: ExportStats,
    positions: Positions,
    oversize: u64,
}

impl<'o, W: Write> FeatureConsumer<'o, W> {
    fn new(out: W, opts: Request<'o>) -> crate::Result<Self> {
        Ok(Self {
            opts,
            writer: FeatureWriter::new(out, opts.format)?,
            stats: ExportStats::default(),
            positions: Positions::default(),
            oversize: 0,
        })
    }

    fn consume(&mut self, formatted: Formatted) -> crate::Result<Option<crate::Error>> {
        match formatted {
            Formatted::Chunk(chunk) => self.drain(chunk),
            Formatted::Oversize(block, mut escaped, resolved) => {
                self.oversize += 1;
                self.format_and_write(&block, resolved.as_ref(), &mut escaped)
            }
        }
    }

    fn format_and_write(
        &mut self,
        block: &PrimitiveBlock,
        resolved: Option<&Resolved>,
        escaped: &mut EscapedStrings,
    ) -> crate::Result<Option<crate::Error>> {
        let mut chunk = Chunk::default();
        let mut failed = None;
        let fits = format_block(
            block,
            &self.opts,
            resolved,
            &mut self.positions,
            escaped,
            &mut chunk,
            usize::MAX,
            &mut |chunk| {
                if chunk.bytes.len() < EXPORT_CONSUMER_BATCH_BYTES {
                    return true;
                }
                match write_chunk(&mut self.writer, chunk) {
                    Ok(()) => {
                        self.stats.add(&chunk.stats);
                        chunk.clear();
                        true
                    }
                    Err(error) => {
                        failed = Some(error);
                        false
                    }
                }
            },
        );
        if let Some(error) = failed {
            return Err(error.into());
        }
        if fits.is_err() {
            return Err(crate::Error::internal(
                "export overflowed a buffer with no cap",
            ));
        }
        self.drain(chunk)
    }

    fn drain(&mut self, chunk: Chunk) -> crate::Result<Option<crate::Error>> {
        write_chunk(&mut self.writer, &chunk)?;
        self.stats.add(&chunk.stats);
        Ok(chunk.error)
    }

    fn finish(self, host: &crate::host::Entered<'_>) -> crate::Result<ExportStats> {
        host.invocation
            .counter("export_oversize_blocks", self.oversize);
        self.writer.finish()?;
        host.invocation.check()?;
        Ok(self.stats)
    }
}

/// Writes a chunk's complete features, one at a time.
fn write_chunk<W: Write>(writer: &mut FeatureWriter<W>, chunk: &Chunk) -> std::io::Result<()> {
    let mut start = 0;
    for &end in &chunk.ends {
        writer.write_feature(&chunk.bytes[start..end])?;
        start = end;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::block_builder::{BlockBuilder, Metadata};
    use crate::write::HeaderBuilder;
    use crate::writer::{Compression, PbfWriter};

    const META: Metadata<'static> = Metadata {
        version: 3,
        timestamp: 1_700_000_000,
        changeset: 9,
        uid: 4,
        user: "mapper",
        visible: true,
    };

    /// Node blocks then a way block, with untagged elements, an invalid
    /// node, a long value shared by many elements, a polygon and a line.
    fn write_fixture(path: &Path) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
        let header = HeaderBuilder::new()
            .sorted()
            .optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS)
            .build()
            .expect("header");
        writer.write_header(&header).expect("write header");
        let long = "v\u{1}\"".repeat(2_000);
        let mut bb = BlockBuilder::new();
        for blob in 0..3_i64 {
            for i in 0..50_i64 {
                let id = blob * 100 + i + 1;
                let lat = i32::try_from(id * 1_000).expect("lat");
                match i % 5 {
                    0 => bb.add_node(id, lat, -lat, std::iter::empty(), Some(&META)),
                    1 => bb.add_node(id, 950_000_000, 0, [("name", "pole")], Some(&META)),
                    2 => bb.add_node(id, lat, lat, [("name", long.as_str())], Some(&META)),
                    _ => bb.add_node(
                        id,
                        lat,
                        lat + 7,
                        [("amenity", "bench"), ("name", "x"), ("name", "dup")],
                        Some(&META),
                    ),
                }
            }
            let bytes = bb.take().expect("take").expect("block");
            writer.write_primitive_block(bytes).expect("write block");
        }
        let ring = [(0, 0), (0, 10_000_000), (10_000_000, 0), (0, 0)];
        bb.add_way_with_locations(1, [("building", "yes")], &[1, 2, 3, 1], &ring, Some(&META));
        bb.add_way_with_locations(
            2,
            [("highway", "path")],
            &[1, 2],
            &[(5, 6), (7, 8)],
            Some(&META),
        );
        bb.add_way_with_locations(3, std::iter::empty(), &[1, 2], &[(5, 6), (7, 8)], None);
        let bytes = bb.take().expect("take").expect("block");
        writer.write_primitive_block(bytes).expect("write block");
        writer.flush().expect("flush");
    }

    fn options(format: ExportFormat, metadata: bool) -> ExportOptions {
        ExportOptions {
            format,
            metadata,
            ..ExportOptions::default()
        }
    }

    fn run(input: &Path, opts: &ExportOptions, cap: usize) -> (Vec<u8>, [u64; 6]) {
        let mut out = Vec::new();
        let stats = export_capped(input, &mut out, opts, &crate::host::Host::for_tests(), cap)
            .expect("export");
        let counts = [
            stats.nodes_written,
            stats.ways_written,
            stats.nodes_without_tag_properties,
            stats.ways_without_tag_properties,
            stats.nodes_with_invalid_geometry,
            stats.ways_with_invalid_geometry,
        ];
        (out, counts)
    }

    /// A block handed back to the consumer, at every cap from "every block"
    /// to "none", is written byte for byte as a worker would have written
    /// it, with the same counts.
    #[test]
    fn oversize_blocks_match_worker_chunks() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.osm.pbf");
        write_fixture(&input);
        for format in [
            ExportFormat::NewlineDelimited,
            ExportFormat::FeatureCollection,
        ] {
            for metadata in [false, true] {
                let opts = options(format, metadata);
                let (want, want_counts) = run(&input, &opts, usize::MAX);
                assert_eq!(want_counts, [90, 2, 30, 1, 30, 0]);
                for cap in [0, 1_000, 20_000, 100_000] {
                    let (got, counts) = run(&input, &opts, cap);
                    assert_eq!(counts, want_counts, "cap {cap}");
                    assert!(got == want, "cap {cap}: output differs");
                }
            }
        }
    }

    /// A blob of a kind `--type` leaves out is passed over by its header and
    /// never read: a nodes-only export of a file whose way blob carries a
    /// garbage `Blob` envelope succeeds with the nodes an intact file gives.
    #[test]
    fn an_excluded_kind_is_not_read() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.osm.pbf");
        write_fixture(&input);
        let opts = ExportOptions {
            kinds: ExportKinds::Nodes,
            ..ExportOptions::default()
        };
        let (want, want_counts) = run(&input, &opts, usize::MAX);

        let mut bytes = std::fs::read(&input).expect("read fixture");
        let host = crate::host::Host::for_tests();
        let entered = host.enter().expect("enter");
        let mut walker =
            crate::read::header_walker::HeaderWalker::open(&input, &entered).expect("walker");
        let mut garbled = false;
        while let Some(meta) = walker.next_header().expect("header") {
            if meta
                .index
                .as_ref()
                .is_some_and(|idx| idx.kind == crate::ElementKind::Way)
            {
                let start = usize::try_from(meta.data_offset).expect("offset");
                bytes[start..start + meta.data_size].fill(0);
                garbled = true;
            }
        }
        assert!(garbled, "the fixture has an indexed way blob");
        let garbled_input = dir.path().join("garbled-ways.osm.pbf");
        std::fs::write(&garbled_input, &bytes).expect("write garbled");
        let (got, counts) = run(&garbled_input, &opts, usize::MAX);
        assert_eq!(counts, want_counts);
        assert!(got == want, "output differs");
    }

    /// A block that mixes kinds is formatted in element order, and a consumer
    /// that stops on a way leaves the nodes after it uncounted.
    #[test]
    fn a_mixed_block_keeps_order_counts_and_early_stops() {
        use crate::read::wire_fixtures::{Group, block, deltas, dense, field_bytes, way};

        let mut located = way(20, &[1, 2], (1, 2));
        field_bytes(&mut located, 9, &deltas(&[10, 30]));
        field_bytes(&mut located, 10, &deltas(&[20, 40]));
        let nodes = |id| Group {
            dense: Some(dense(&[(id, 10, 20), (id + 1, 30, 40)], &[1, 2, 0, 0])),
            ..Group::default()
        };
        let ways = Group {
            ways: vec![located],
            ..Group::default()
        };
        let bytes = block(&["", "k", "v"], &[nodes(1), ways, nodes(5)]);
        let block = PrimitiveBlock::from_vec(bytes).expect("decode");

        let run = |kinds, stop_after: usize| {
            let mut opts = options(ExportFormat::NewlineDelimited, false);
            opts.kinds = kinds;
            let mut chunk = Chunk::default();
            let done = format_block(
                &block,
                &opts.request(),
                None,
                &mut Positions::default(),
                &mut EscapedStrings::default(),
                &mut chunk,
                usize::MAX,
                &mut |chunk| chunk.ends.len() < stop_after,
            );
            assert!(done.is_ok());
            let text = String::from_utf8(chunk.bytes).expect("UTF-8");
            let order: Vec<_> = text
                .match_indices("\"@type\":\"")
                .map(|(at, m)| text[at + m.len()..].chars().next())
                .collect();
            (order, chunk.stats.nodes_without_tag_properties)
        };
        let (n, w) = (Some('n'), Some('w'));
        assert_eq!(
            run(ExportKinds::NodesAndWays, usize::MAX),
            (vec![n, w, n], 2)
        );
        assert_eq!(run(ExportKinds::NodesAndWays, 2), (vec![n, w], 1));
        assert_eq!(run(ExportKinds::Ways, usize::MAX), (vec![w], 0));
        assert_eq!(run(ExportKinds::Nodes, usize::MAX), (vec![n, n], 2));
    }

    #[test]
    fn an_element_whose_every_tag_is_dropped_is_untagged() {
        use crate::read::wire_fixtures::{Group, block, dense};

        // Node 1 carries only a reserved name, node 2 only `name`, node 3
        // only `@user`, which is reserved under `--metadata` alone.
        let nodes = Group {
            dense: Some(dense(
                &[(1, 10, 20), (2, 30, 40), (3, 50, 60)],
                &[1, 2, 0, 3, 2, 0, 4, 2, 0],
            )),
            ..Group::default()
        };
        let bytes = block(&["", "@id", "x", "name", "@user"], &[nodes]);
        let block = PrimitiveBlock::from_vec(bytes).expect("decode");

        let run = |metadata, properties: Option<&[&str]>| {
            let mut opts = options(ExportFormat::NewlineDelimited, metadata);
            opts.properties =
                properties.map(|keys| keys.iter().map(|key| (*key).to_owned()).collect());
            let mut chunk = Chunk::default();
            let done = format_block(
                &block,
                &opts.request(),
                None,
                &mut Positions::default(),
                &mut EscapedStrings::default(),
                &mut chunk,
                usize::MAX,
                &mut |_| true,
            );
            assert!(done.is_ok());
            let text = String::from_utf8(chunk.bytes).expect("UTF-8");
            let ids: Vec<_> = text
                .match_indices("\"@id\":")
                .map(|(at, m)| text[at + m.len()..].chars().next())
                .collect();
            (ids, chunk.stats.nodes_without_tag_properties)
        };
        let (two, three) = (Some('2'), Some('3'));
        assert_eq!(run(false, None), (vec![two, three], 1));
        assert_eq!(run(true, None), (vec![two], 2));
        assert_eq!(run(false, Some(&["@user"])), (vec![three], 2));
        assert_eq!(run(true, Some(&["@user"])), (vec![], 3));
    }

    /// A user name that the block does not have is refused under `--metadata`,
    /// naming the element, as a time that cannot be printed is.
    #[test]
    fn an_unknown_user_names_its_element() {
        use crate::read::wire_fixtures::{Group, block, plain_node};

        let nodes = Group {
            nodes: vec![plain_node(7, 1, 1, &[(1, 2)], Some([1, 1, 1, 1, 9]))],
            ..Group::default()
        };
        let block = PrimitiveBlock::from_vec(block(&["", "k", "v"], &[nodes])).expect("decode");
        let opts = options(ExportFormat::NewlineDelimited, true);
        let mut chunk = Chunk::default();
        let done = format_block(
            &block,
            &opts.request(),
            None,
            &mut Positions::default(),
            &mut EscapedStrings::default(),
            &mut chunk,
            usize::MAX,
            &mut |_| true,
        );
        assert!(done.is_ok());
        let error = chunk.error.expect("the user is refused");
        assert!(error.to_string().contains("node 7: user name"), "{error}");
    }

    #[test]
    fn way_bbox_and_reference_closure_preserve_export_selection() {
        let mut builder = BlockBuilder::new();
        let ring = [(0, 0), (0, 10_000_000), (10_000_000, 0), (0, 0)];
        let open = [(0, 10_000_000), (0, 0), (10_000_000, 0), (0, 10_000_000)];
        let invalid_then_hit = [(950_000_000, 0), (0, 0)];
        let invalid_without_hit = [(950_000_000, 0), (10_000_000, 0)];
        for (id, refs, locations) in [
            (1, &[1, 2, 3, 1][..], &ring[..]),
            (2, &[1, 2, 3, 4][..], &open[..]),
            (3, &[1, 2][..], &invalid_then_hit[..]),
            (4, &[1, 2][..], &invalid_without_hit[..]),
        ] {
            builder.add_way_with_locations(id, [("building", "yes")], refs, locations, None);
        }
        let bytes = builder.take().expect("take").expect("block").to_vec();
        let block = PrimitiveBlock::from_vec(bytes).expect("decode");
        let mut opts = options(ExportFormat::NewlineDelimited, false);
        opts.bbox = Some(Bbox::try_new(-0.1, -0.1, 0.1, 0.1).expect("bbox"));
        let mut chunk = Chunk::default();
        assert!(
            format_block(
                &block,
                &opts.request(),
                None,
                &mut Positions::default(),
                &mut EscapedStrings::default(),
                &mut chunk,
                usize::MAX,
                &mut |_| true,
            )
            .is_ok()
        );
        assert!(chunk.error.is_none());
        assert_eq!(chunk.stats.ways_written, 2);
        assert_eq!(chunk.stats.ways_with_invalid_geometry, 1);
        assert_eq!(chunk.ends.len(), 2);
        let polygon = &chunk.bytes[..chunk.ends[0]];
        let line = &chunk.bytes[chunk.ends[0]..chunk.ends[1]];
        assert!(
            std::str::from_utf8(polygon)
                .expect("JSON")
                .contains(r#""type":"Polygon","coordinates":[[[0,0],[1,0],[0,1],[0,0]]]"#)
        );
        assert!(
            std::str::from_utf8(line)
                .expect("JSON")
                .contains(r#""type":"LineString","coordinates":[[1,0],[0,0],[0,1],[1,0]]"#)
        );
    }

    /// A writer that fails once it has accepted `budget` calls.
    struct FailAfter {
        budget: usize,
        out: Vec<u8>,
    }

    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.budget == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            }
            self.budget -= 1;
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A refusal later in a block comes after the block's earlier features:
    /// they are written first, and a write failure on one of them wins.
    #[test]
    fn refusal_follows_the_features_before_it() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("refused.osm.pbf");
        let file = std::fs::File::create(&input).expect("create fixture");
        let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
        writer
            .write_header(&HeaderBuilder::new().build().expect("header"))
            .expect("write header");
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 0, 0, [("name", "good")], Some(&META));
        let overflow = Metadata {
            timestamp: (1_i64 << 61) + 1,
            ..META
        };
        bb.add_node(2, 0, 0, [("name", "bad")], Some(&overflow));
        let bytes = bb.take().expect("take").expect("block");
        writer.write_primitive_block(bytes).expect("write block");
        writer.flush().expect("flush");

        let opts = ExportOptions {
            kinds: ExportKinds::Nodes,
            metadata: true,
            ..ExportOptions::default()
        };
        for cap in [usize::MAX, 0] {
            let mut sink = FailAfter {
                budget: usize::MAX,
                out: Vec::new(),
            };
            let error = export_capped(
                &input,
                &mut sink,
                &opts,
                &crate::host::Host::for_tests(),
                cap,
            )
            .expect_err("refused");
            assert!(error.to_string().contains("node 2"), "{error}");
            let text = String::from_utf8(sink.out).expect("UTF-8");
            assert_eq!(text.lines().count(), 1, "{text}");
            assert!(text.contains("\"good\""), "{text}");

            let mut sink = FailAfter {
                budget: 0,
                out: Vec::new(),
            };
            let error = export_capped(
                &input,
                &mut sink,
                &opts,
                &crate::host::Host::for_tests(),
                cap,
            )
            .expect_err("write failure");
            assert!(
                matches!(error.kind(), crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::BrokenPipe),
                "{error}"
            );
        }
    }
}
