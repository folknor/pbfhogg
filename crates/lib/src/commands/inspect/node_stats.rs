//! Measure the node coordinates of a PBF: how many nodes there are, the range
//! of their coordinates, and how small frame of reference packing makes them.

use std::io::Write;

use crate::error::Result;
use crate::read::dense_coords::{decimicro, dense_raw_coords, representable};
use crate::read::input::InputSource;
use crate::read::probe::require_indexdata;
use crate::read::project_ids::Span;
use crate::read::wire::WireInfo;
use crate::scan::classify::{self, KindClaims, StreamFilter};

/// The lowest and the highest of some coordinates, in units of 10^-7 degrees.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoordinateRange {
    /// The lowest.
    pub min: i32,
    /// The highest.
    pub max: i32,
}

impl CoordinateRange {
    /// The range of both.
    fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

/// What [`measure_node_coordinates`] found about the latitudes, or about the
/// longitudes.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisStats {
    /// The lowest and the highest value. `None` if there are no nodes.
    pub range: Option<CoordinateRange>,
    /// How many blocks need how many bits for a value: `bit_widths[9]` is the
    /// number of blocks that need 9.
    ///
    /// A block stores its lowest value once, and for each of its values the
    /// distance from that. The width is what the greatest of these distances
    /// needs. It is 0 for a block in which all values are the same, and at most
    /// 32.
    pub bit_widths: [u64; 33],
    /// How many bytes all blocks take when packed like that: 4 for the lowest
    /// value, and the distances one after another at the width of the block,
    /// rounded up to a whole byte. What a format needs besides, such as the width
    /// of each block, is not counted.
    pub packed_bytes: u64,
}

impl AxisStats {
    /// How many values a block has. The last one of a blob can have fewer.
    pub const BLOCK_LEN: usize = 128;

    const EMPTY: Self = Self {
        range: None,
        bit_widths: [0; 33],
        packed_bytes: 0,
    };

    /// How many blocks there are. It is the same for latitudes and longitudes.
    #[must_use]
    pub fn blocks(&self) -> u64 {
        self.bit_widths.iter().sum()
    }

    /// Add one block, `values`, at most [`BLOCK_LEN`](Self::BLOCK_LEN) of them.
    fn add_block(&mut self, values: &[i32]) {
        let Some((&first, rest)) = values.split_first() else {
            return;
        };
        let range = rest.iter().fold(
            CoordinateRange {
                min: first,
                max: first,
            },
            |range, &v| CoordinateRange {
                min: range.min.min(v),
                max: range.max.max(v),
            },
        );
        self.widen(range);
        // The distance between two i32s always fits a u32.
        let bits = u32::BITS - range.max.abs_diff(range.min).leading_zeros();
        self.bit_widths[bits as usize] += 1;
        // At most 128 values, so the length always fits a u64.
        self.packed_bytes += (values.len() as u64 * u64::from(bits)).div_ceil(8) + 4;
    }

    fn widen(&mut self, range: CoordinateRange) {
        self.range = Some(self.range.map_or(range, |own| own.union(range)));
    }

    fn merge(&mut self, other: &Self) {
        if let Some(range) = other.range {
            self.widen(range);
        }
        for (dst, src) in self.bit_widths.iter_mut().zip(other.bit_widths) {
            *dst += src;
        }
        self.packed_bytes += other.packed_bytes;
    }

    /// The mean width of a block, each counting the same whatever its length.
    /// Only for a file with nodes.
    fn mean_bits(&self) -> f64 {
        let bits: u64 = (0..).zip(self.bit_widths).map(|(bits, n)| bits * n).sum();
        bits as f64 / self.blocks() as f64
    }
}

/// What [`measure_node_coordinates`] found.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeCoordinateStats {
    /// How many nodes there are.
    pub nodes: u64,
    /// Their latitudes.
    pub latitude: AxisStats,
    /// Their longitudes.
    pub longitude: AxisStats,
}

/// The rows of the command line's histogram: the lowest and highest bit width
/// of each.
const ROWS: [(usize, usize); 6] = [(0, 8), (9, 16), (17, 20), (21, 24), (25, 28), (29, 32)];

impl NodeCoordinateStats {
    /// The command line's report.
    #[doc(hidden)]
    pub fn write_report<W: Write>(&self, out: &mut W) -> std::io::Result<()> {
        const GIB: f64 = 1_073_741_824.0;

        writeln!(out, "Node count: {}", self.nodes)?;
        let (Some(lat), Some(lon)) = (self.latitude.range, self.longitude.range) else {
            // No nodes: no range, and nothing to take a mean or a ratio of.
            return Ok(());
        };
        writeln!(out)?;
        writeln!(out, "Coordinate ranges (e7):")?;
        writeln!(out, "  lat: {} .. {}", lat.min, lat.max)?;
        writeln!(out, "  lon: {} .. {}", lon.min, lon.max)?;
        writeln!(out)?;

        writeln!(
            out,
            "FOR block bit-width distribution (block size = {}):",
            AxisStats::BLOCK_LEN
        )?;
        writeln!(out)?;
        write_histogram(out, "lat", &self.latitude)?;
        writeln!(out)?;
        write_histogram(out, "lon", &self.longitude)?;
        writeln!(out)?;

        writeln!(out, "Mean bit-width per block:")?;
        writeln!(out, "  lat: {:.2} bits", self.latitude.mean_bits())?;
        writeln!(out, "  lon: {:.2} bits", self.longitude.mean_bits())?;
        writeln!(out)?;

        // Both axes have the same blocks.
        let blocks = self.latitude.blocks();
        let per_block = |axis: &AxisStats| axis.packed_bytes as f64 / blocks as f64;
        let packed = (self.latitude.packed_bytes + self.longitude.packed_bytes) as f64;
        let unpacked = self.nodes as f64 * 8.0;

        writeln!(
            out,
            "Estimated FOR coordinate bytes (packed offsets + 4-byte base per block and axis):"
        )?;
        writeln!(
            out,
            "  {:.2} GiB ({blocks} blocks x ({:.1} + {:.1}) bytes/block)",
            packed / GIB,
            per_block(&self.latitude),
            per_block(&self.longitude),
        )?;
        writeln!(
            out,
            "  vs {:.2} GiB uncompressed ({} nodes x 8 bytes)",
            unpacked / GIB,
            self.nodes,
        )?;
        writeln!(out, "  ratio: {:.1}%", packed / unpacked * 100.0)
    }
}

fn write_histogram(out: &mut impl Write, label: &str, stats: &AxisStats) -> std::io::Result<()> {
    writeln!(out, "  {label}:")?;
    let blocks = stats.blocks() as f64;
    for (lo, hi) in ROWS {
        let count: u64 = stats.bit_widths[lo..=hi].iter().sum();
        let pct = count as f64 / blocks * 100.0;
        writeln!(
            out,
            "    {lo:>2}-{hi:<2} bits: {count:>10} blocks ({pct:>5.1}%)"
        )?;
    }
    Ok(())
}

/// Per-worker state of [`measure_node_coordinates`], held across the blobs a
/// worker reads and merged into the answer at the end.
///
/// `lat_block` and `lon_block` are the blocks being filled.
/// [`WorkerAccum::end_blob`] closes them after every blob, so a block never
/// holds two blobs' values. They used to carry across whichever blobs the
/// scheduler handed one worker, which made the histogram, the block count
/// and the size estimate depend on scheduling and `-j`: two 64-node blobs
/// at different latitudes formed one wide block on one worker and two
/// zero-width ones on two. Forming blocks in file order instead would
/// need every coordinate shipped to one ordered stage, or per-blob offsets
/// from node counts that input without indexdata does not have.
struct WorkerAccum {
    stats: NodeCoordinateStats,
    lat_block: Vec<i32>,
    lon_block: Vec<i32>,
}

impl WorkerAccum {
    fn new() -> Self {
        Self {
            stats: NodeCoordinateStats {
                nodes: 0,
                latitude: AxisStats::EMPTY,
                longitude: AxisStats::EMPTY,
            },
            lat_block: Vec::with_capacity(AxisStats::BLOCK_LEN),
            lon_block: Vec::with_capacity(AxisStats::BLOCK_LEN),
        }
    }

    fn close_block(&mut self) {
        self.stats.latitude.add_block(&self.lat_block);
        self.stats.longitude.add_block(&self.lon_block);
        self.lat_block.clear();
        self.lon_block.clear();
    }

    /// Close the current blob's partial block.
    fn end_blob(&mut self) {
        if !self.lat_block.is_empty() {
            self.close_block();
        }
    }

    /// Fold one node's coordinates in, in decimicrodegrees.
    #[inline]
    fn record(&mut self, lat_e7: i32, lon_e7: i32) {
        self.stats.nodes += 1;
        self.lat_block.push(lat_e7);
        self.lon_block.push(lon_e7);
        if self.lat_block.len() == AxisStats::BLOCK_LEN {
            self.close_block();
        }
    }

    fn merge(&mut self, other: &Self) {
        self.stats.nodes += other.stats.nodes;
        self.stats.latitude.merge(&other.stats.latitude);
        self.stats.longitude.merge(&other.stats.longitude);
    }
}

/// One worker's state: its accumulator and the scratch [`NodeCoords`]
/// records each blob into.
struct WorkerState {
    accum: WorkerAccum,
    coords: CoordScratch,
}

/// The node coordinates of a block, read through the block validator
/// (`BlockBuffer::project`) instead of a built block: a dense group's
/// validated `lat` and `lon` arrays are kept as positions and decoded once
/// the blob is accepted, where the element walk stepped `id`, `lat`, `lon`
/// and `keys_vals` per node; a plain node's raw coordinates, already parsed by
/// the validator, are copied.
///
/// Validation is block construction's own call, so a blob is refused here
/// whenever building its block would refuse it, with the same error,
/// and a contradicted kind claim after it. What a hook records is
/// provisional (a later group, the string table or the claim may still
/// refuse the blob), so nothing is judged or reaches the accumulator before
/// [`CoordScratch::each`] runs on the accepted bytes.
///
/// Order is the element walk's: groups in order, and within a group its
/// dense nodes before its plain ones, although the validator hands the plain
/// ones over first; a group's plain coordinates wait in `group_plain` until
/// the group ends. The blocks are of consecutive values, so
/// the order is part of the answer.
struct NodeCoords<'s> {
    scratch: &'s mut CoordScratch,
}

impl<'s> NodeCoords<'s> {
    /// The projection under a block's scalar fields, recording into
    /// `scratch`, which it clears.
    fn new(fields: &crate::read::wire::BlockFields, scratch: &'s mut CoordScratch) -> Self {
        scratch.runs.clear();
        scratch.plain.clear();
        scratch.group_plain.clear();
        scratch.granularity = i64::from(fields.granularity);
        scratch.lat_offset = fields.lat_offset;
        scratch.lon_offset = fields.lon_offset;
        NodeCoords { scratch }
    }
}

/// One stretch of a blob's node coordinates, in element order.
enum CoordRun {
    /// A dense group's validated `lat` and `lon` arrays.
    Dense { lat: Span, lon: Span },
    /// The next `count` entries of [`CoordScratch::plain`].
    Plain { count: usize },
}

/// A worker's scratch for [`NodeCoords`], reused across blobs: the current
/// blob's runs, its plain nodes' raw coordinates, the current group's, and the
/// block's scalar fields that scale them all.
#[derive(Default)]
struct CoordScratch {
    runs: Vec<CoordRun>,
    plain: Vec<(i64, i64)>,
    group_plain: Vec<(i64, i64)>,
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

impl crate::read::block::GroupProjection for NodeCoords<'_> {
    fn group_begin(&mut self) {
        self.scratch.group_plain.clear();
    }

    fn node(&mut self, node: &crate::read::wire::WireNode<'_>, _info: Option<&WireInfo>) {
        self.scratch.group_plain.push((node.lat, node.lon));
    }

    fn dense(
        &mut self,
        dense: &crate::read::wire::WireDenseNodes<'_>,
        _ids: usize,
        _info: Option<&crate::read::wire::WireDenseInfo<'_>>,
    ) {
        self.scratch.runs.push(CoordRun::Dense {
            lat: Span::of(dense.lat_data),
            lon: Span::of(dense.lon_data),
        });
    }

    fn group_end(&mut self, _kinds: crate::element_kind::ElementKindSet) {
        let count = self.scratch.group_plain.len();
        if count > 0 {
            let CoordScratch {
                plain, group_plain, ..
            } = &mut *self.scratch;
            plain.append(group_plain);
            self.scratch.runs.push(CoordRun::Plain { count });
        }
    }
}

/// The lowest and highest raw value of one axis in a blob, for
/// [`representable`]. Empty while `min > max`, which no recorded value leaves so.
struct RawSpan {
    min: i64,
    max: i64,
}

impl RawSpan {
    const EMPTY: Self = Self {
        min: i64::MAX,
        max: i64::MIN,
    };

    #[inline]
    fn widen(&mut self, raw: i64) {
        self.min = self.min.min(raw);
        self.max = self.max.max(raw);
    }

    /// An axis without values is not judged: its offset alone says nothing.
    fn check(&self, offset: i64, granularity: i64) -> Result<()> {
        if self.min > self.max {
            return Ok(());
        }
        representable(offset, granularity, self.min, self.max)
    }
}

impl CoordScratch {
    /// Hand every recorded node's coordinates, in decimicrodegrees, to `f` in
    /// element-walk order, the dense runs decoded from `bytes`, the accepted
    /// blob they point into.
    ///
    /// Refuses the blob if one of them does not fit, as the element accessors
    /// refuse it. That is known at the end only, so what `f` was given counts
    /// for nothing if this fails. All groups of a block have its scalar fields,
    /// so one pair of extremes for each axis judges dense and plain nodes alike.
    fn each(&self, bytes: &[u8], mut f: impl FnMut(i32, i32)) -> Result<()> {
        let (gran, lat_offset, lon_offset) = (self.granularity, self.lat_offset, self.lon_offset);
        let (mut lats, mut lons) = (RawSpan::EMPTY, RawSpan::EMPTY);
        let mut node = |(lat, lon): (i64, i64)| {
            lats.widen(lat);
            lons.widen(lon);
            f(
                decimicro(lat_offset, gran, lat),
                decimicro(lon_offset, gran, lon),
            );
        };
        let mut plain = self.plain.iter();
        for run in &self.runs {
            match *run {
                CoordRun::Dense { lat, lon } => {
                    dense_raw_coords(lat.in_blob(bytes)?, lon.in_blob(bytes)?).for_each(&mut node);
                }
                CoordRun::Plain { count } => {
                    plain.by_ref().take(count).copied().for_each(&mut node);
                }
            }
        }
        lats.check(lat_offset, gran)?;
        lons.check(lon_offset, gran)
    }
}

/// Options of [`measure_node_coordinates`].
#[derive(Clone, Copy, Debug)]
pub struct MeasureNodeCoordinatesOptions {
    /// How many threads decode and measure. `Auto` derives it from
    /// [`Host::resources`](crate::host::Host::resources). The statistics do not
    /// depend on it.
    pub parallelism: crate::host::Parallelism,
    /// Decode every blob, instead of trusting what its indexdata says it
    /// holds.
    ///
    /// By default only blobs are read that by their indexdata hold nodes. Where
    /// that is wrong, nodes can be missing from the result without an error. This
    /// option costs the time that skipping saves. Input without indexdata
    /// then needs no [`allow_unindexed`](Self::allow_unindexed).
    pub distrust_blob_indexes: bool,
    /// Accept input without indexdata, at the cost of decoding the blobs of ways
    /// and relations too. Input with indexdata on only some of its blobs is
    /// refused all the same.
    pub allow_unindexed: bool,
    /// Reads no element data: only the probe for indexdata is direct.
    #[doc(hidden)]
    pub direct_reads: bool,
}

impl Default for MeasureNodeCoordinatesOptions {
    fn default() -> Self {
        Self {
            parallelism: crate::host::Parallelism::Auto,
            distrust_blob_indexes: false,
            allow_unindexed: false,
            direct_reads: false,
        }
    }
}

/// Count the nodes of a PBF, and measure the range of their coordinates and how
/// well these can be packed.
///
/// This helps to design a format or an index that stores coordinates. It takes
/// the latitudes and the longitudes separately, each as a number in units of
/// 10^-7 degrees, cut to that. It divides them into blocks of
/// [`AxisStats::BLOCK_LEN`] in the order of
/// [`PrimitiveBlock::elements`](crate::PrimitiveBlock::elements), and says how many bits the
/// values of each block need as distances from the lowest one. This way of
/// packing is known as frame of reference.
///
/// A block never has values from two blobs. So where the number of nodes in a
/// blob is not a multiple of the length, its last block is shorter, and the same
/// nodes divided into other blobs, or in another order, can give another result.
///
/// # Input
///
/// The input must be a regular file, in any order. The input is pinned for the
/// run: see [`InputSource::pin`](crate::read::input::InputSource::pin).
///
/// Every node counts, also each version in a file with history, and deleted ones.
/// Their coordinates are taken as they are decoded, and need not be a place in
/// the world. Some programs write 214.7483647 for both coordinates of a node whose
/// location they do not know, and a single such node can widen the range and its
/// block.
///
/// Which blobs hold nodes is taken from their indexdata unless
/// [`distrust_blob_indexes`](MeasureNodeCoordinatesOptions::distrust_blob_indexes)
/// is on. Where a blob with nodes says that it holds ways or relations, its
/// nodes are missing from the result without an error.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not
///   a regular file.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the input has no
///   indexdata, and both
///   [`allow_unindexed`](MeasureNodeCoordinatesOptions::allow_unindexed) and
///   [`distrust_blob_indexes`](MeasureNodeCoordinatesOptions::distrust_blob_indexes)
///   are off, or only some of the blobs have it, whatever the options.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a blob that by
///   its indexdata holds nodes holds another kind of element, and
///   [`distrust_blob_indexes`](MeasureNodeCoordinatesOptions::distrust_blob_indexes)
///   is off.
/// - [`WireFormat`](crate::ErrorKind::WireFormat), besides malformed input: a
///   coordinate of a node that was decoded does not fit into an `i32`.
///
/// # Example
///
/// Compare the size of the coordinates with and without packing.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{MeasureNodeCoordinatesOptions, measure_node_coordinates};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = measure_node_coordinates(
///     Path::new("denmark.osm.pbf"),
///     &MeasureNodeCoordinatesOptions::default(),
///     host,
/// )?;
/// let packed = stats.latitude.packed_bytes + stats.longitude.packed_bytes;
/// println!("{} bytes instead of {}", packed, stats.nodes * 8);
/// if let Some(range) = stats.latitude.range {
///     println!("latitudes from {} to {}", range.min, range.max);
/// }
/// # Ok(())
/// # }
/// ```
// Streams the node blobs to a pool of pread workers. Each reads its blobs
// through the `NodeCoords` projection on the block validator rather than built
// blocks, into its own accumulator, and these are merged at the end. A worker's
// state is bounded: the statistics, two block buffers, and one blob's run list
// and plain-node coordinates.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn measure_node_coordinates<'a>(
    input: impl Into<InputSource<'a>>,
    options: &MeasureNodeCoordinatesOptions,
    host: &crate::host::Host,
) -> Result<NodeCoordinateStats> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation
        .decided(|| measure_node_coordinates_inner(input, options, host))
}

fn measure_node_coordinates_inner(
    input: InputSource<'_>,
    options: &MeasureNodeCoordinatesOptions,
    host: &crate::host::Entered<'_>,
) -> Result<NodeCoordinateStats> {
    // Up to two opens, each its own open file description: the probe below,
    // then the schedule walk whose descriptor the classify pool preads. Both
    // are derived from this one pin, so a file renamed over the input between
    // them cannot have its indexdata probed in one file and its nodes read
    // from the other. Taken before either.
    let pin = input.pin(host)?;
    // Indexdata saves decoding the other kinds' blobs. A run that distrusts it
    // decodes them anyway, so it has nothing to ask permission for.
    let (filter, claims) = if options.distrust_blob_indexes {
        (StreamFilter::ALL, KindClaims::Ignored)
    } else {
        require_indexdata(
            &pin,
            options.direct_reads,
            options.allow_unindexed,
            "input PBF has no blob-level indexdata. Without it, way and relation blobs cannot \
             be skipped, so they are decompressed too.",
            host,
        )?;
        (
            StreamFilter::kind(Some(crate::ElementKind::Node)),
            KindClaims::Refuse,
        )
    };

    host.invocation.marker("NODESTATS_START");

    let mut total = WorkerAccum::new();
    let init = || WorkerState {
        accum: WorkerAccum::new(),
        coords: CoordScratch::default(),
    };
    let project = |buffer: crate::read::block::BlockBuffer<'_>,
                   WorkerState { accum, coords }: &mut WorkerState| {
        let (NodeCoords { .. }, accepted) =
            buffer.project(|fields, _| NodeCoords::new(fields, coords))?;
        // A refusal here ends the run, and what was recorded goes with it.
        coords.each(accepted.bytes(), |lat, lon| accum.record(lat, lon))?;
        accum.end_blob();
        Ok(())
    };
    // The workers start before the first node blob is asked for, and the
    // header walk runs with helpers from that demand on. An indexed walk
    // delivers the node-claimed blobs, one without usable claims
    // every blob; either way the full walk's refusal of a later mixed index
    // outranks the workers' errors.
    classify::stream_project_accumulate(
        (&pin).into(),
        filter,
        claims,
        // `None` keeps the classify pool's own host-derived sizing.
        options.parallelism.fixed(),
        init,
        project,
        |WorkerState { accum, .. }| total.merge(&accum),
        host,
    )?
    .work?;

    host.invocation.marker("NODESTATS_END");
    Ok(total.stats)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{CoordScratch, NodeCoords};
    use crate::Element;
    use crate::read::wire_fixtures::{
        Group, block, dense, field_varint, mutations, plain_node, projection_fixtures, zigzag,
    };

    /// The coordinates the element walk yields, in its order, or the refusal
    /// of its accessors.
    fn walked(block: &crate::PrimitiveBlock) -> crate::Result<Vec<(i32, i32)>> {
        block
            .elements_skip_metadata()
            .filter_map(|el| {
                let (lat, lon) = match &el {
                    Element::DenseNode(dn) => (dn.decimicro_lat(), dn.decimicro_lon()),
                    Element::Node(n) => (n.decimicro_lat(), n.decimicro_lon()),
                    _ => return None,
                };
                Some(lat.and_then(|lat| Ok((lat, lon?))))
            })
            .collect()
    }

    /// `bytes`, a block without scalar fields, with these.
    #[allow(
        clippy::cast_sign_loss,
        reason = "protobuf int64 fields carry two's complement"
    )]
    fn scaled(mut bytes: Vec<u8>, granularity: i64, lat: i64, lon: i64) -> Vec<u8> {
        field_varint(&mut bytes, 17, granularity as u64);
        field_varint(&mut bytes, 19, lat as u64);
        field_varint(&mut bytes, 20, lon as u64);
        bytes
    }

    /// Blocks at and beyond the edges of what an `i32` decimicrodegree holds.
    fn representation_fixtures(out: &mut Vec<(&'static str, Vec<u8>)>) {
        let small = block(
            &[""],
            &[
                Group {
                    nodes: vec![plain_node(5, 300, -100, &[], None)],
                    dense: Some(dense(&[(1, 7, -9), (2, -123_456, 654_321)], &[])),
                    ..Group::default()
                },
                Group {
                    dense: Some(dense(&[(3, 0, 1)], &[])),
                    ..Group::default()
                },
            ],
        );
        out.push(("small values, defaults", small.clone()));
        out.push((
            "small values, negative granularity",
            scaled(small.clone(), -7, -123_456_789, 987_654_321),
        ));
        out.push((
            "small values, the offset does not fit",
            scaled(small, 100, 214_748_364_800, 0),
        ));
        out.push((
            "extreme values, granularity 0",
            scaled(mixed_extremes(), 0, 150, -150),
        ));
        // i32::MAX decimicrodegrees is the last value that fits, and up to 99
        // nanodegrees beyond it are cut off.
        let one = |lat: i64, plain: bool| {
            let group = if plain {
                Group {
                    nodes: vec![plain_node(1, lat, 0, &[], None)],
                    ..Group::default()
                }
            } else {
                Group {
                    dense: Some(dense(&[(1, lat, 0)], &[])),
                    ..Group::default()
                }
            };
            block(&[""], &[group])
        };
        let max = i64::from(i32::MAX) * 100;
        let min = i64::from(i32::MIN) * 100;
        out.push((
            "the lowest that fits",
            scaled(one(min - 99, false), 1, 0, 0),
        ));
        out.push((
            "one nanodegree too low",
            scaled(one(min - 100, false), 1, 0, 0),
        ));
        out.push((
            "only a longitude does not fit",
            scaled(one(0, false), 1, 0, min - 100),
        ));
        for plain in [false, true] {
            out.push((
                "the highest that fits",
                scaled(one(max + 99, plain), 1, 0, 0),
            ));
            out.push((
                "one nanodegree too high",
                scaled(one(max + 100, plain), 1, 0, 0),
            ));
            // 100 * raw overflows i64, and the offset brings it back to 100.
            out.push((
                "a cancelling encoding",
                scaled(
                    one(92_233_720_368_547_759, plain),
                    100,
                    -9_223_372_036_854_775_800,
                    0,
                ),
            ));
        }
        // No value, so the offset is nobody's coordinate.
        out.push((
            "an empty dense group, an offset that does not fit",
            scaled(
                block(
                    &[""],
                    &[Group {
                        dense: Some(dense(&[], &[])),
                        ..Group::default()
                    }],
                ),
                100,
                i64::MAX,
                i64::MIN,
            ),
        ));
    }

    /// The shared fixtures, plus blocks whose scalar fields make the scaling
    /// matter: a granularity other than 100 (zero and negative ones too),
    /// offsets on both axes, products that wrap `i64` until the offset brings
    /// them back, and values that fit no `i32` in a dense node, in a plain one
    /// and by one nanodegree.
    fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
        let mut out = projection_fixtures();
        let mixed = block(
            &[""],
            &[
                Group {
                    nodes: vec![
                        plain_node(5, 100, -100, &[], None),
                        plain_node(2, i64::MAX / 3, i64::MIN / 5, &[], None),
                    ],
                    dense: Some(dense(
                        &[(10, 1, -1), (3, i64::MAX, i64::MIN), (-4, -7, 7)],
                        &[],
                    )),
                    ..Group::default()
                },
                Group {
                    dense: Some(dense(&[(11, 123_456_789, -987_654_321)], &[])),
                    ..Group::default()
                },
                Group {
                    nodes: vec![plain_node(1, -3, 3, &[], None)],
                    ..Group::default()
                },
            ],
        );
        out.push((
            "mixed groups, granularity 7, offsets",
            scaled(mixed.clone(), 7, -123_456_789, 987_654_321),
        ));
        out.push((
            "mixed groups, granularity 1000, wrapping offsets",
            scaled(mixed.clone(), 1000, i64::MAX - 5, i64::MIN + 5),
        ));
        out.push(("mixed groups, defaults", mixed));
        representation_fixtures(&mut out);
        // A plain node's zigzag coordinate field written last: the parser
        // keeps the last value, as the accessors do.
        let mut node = plain_node(9, 1, 2, &[], None);
        field_varint(&mut node, 8, zigzag(-77));
        out.push((
            "a plain node with a repeated lat field",
            block(
                &[""],
                &[Group {
                    nodes: vec![node],
                    ..Group::default()
                }],
            ),
        ));
        out
    }

    fn mixed_extremes() -> Vec<u8> {
        block(
            &[""],
            &[Group {
                nodes: vec![plain_node(2, i64::MAX, i64::MIN, &[], None)],
                dense: Some(dense(&[(3, i64::MIN, i64::MAX), (4, 0, 0)], &[])),
                ..Group::default()
            }],
        )
    }

    /// The fixtures cover both answers of the representation check.
    #[test]
    fn coordinates_that_do_not_fit_are_refused() {
        let outcome = |name: &str| -> Vec<bool> {
            let mut scratch = CoordScratch::default();
            let (mut st, mut gr) = (Vec::new(), Vec::new());
            let found: Vec<bool> = fixtures()
                .into_iter()
                .filter(|(what, _)| *what == name)
                .map(|(_, bytes)| {
                    let buffer =
                        crate::read::block::BlockBuffer::new(bytes, None, &mut st, &mut gr, None);
                    let (NodeCoords { .. }, accepted) = buffer
                        .project(|fields, _| NodeCoords::new(fields, &mut scratch))
                        .unwrap();
                    scratch.each(accepted.bytes(), |_, _| {}).is_ok()
                })
                .collect();
            assert!(!found.is_empty(), "no fixture {name}");
            found
        };
        assert_eq!(outcome("small values, defaults"), [true]);
        assert_eq!(outcome("small values, negative granularity"), [true]);
        assert_eq!(outcome("small values, the offset does not fit"), [false]);
        assert_eq!(outcome("mixed groups, defaults"), [false]);
        assert_eq!(outcome("extreme values, granularity 0"), [true]);
        assert_eq!(outcome("the lowest that fits"), [true]);
        assert_eq!(outcome("one nanodegree too low"), [false]);
        assert_eq!(outcome("only a longitude does not fit"), [false]);
        assert_eq!(outcome("the highest that fits"), [true, true]);
        assert_eq!(outcome("one nanodegree too high"), [false, false]);
        assert_eq!(outcome("a cancelling encoding"), [true, true]);
        assert_eq!(
            outcome("an empty dense group, an offset that does not fit"),
            [true]
        );
    }

    /// For every fixture, every truncation and every probed byte value: the
    /// projection refuses exactly what block construction or else the element
    /// walk's checked accessors refuse, with the
    /// same message, and where it accepts it yields the walk's node
    /// coordinates in the walk's order (groups in order, dense nodes before
    /// plain ones within a group). One worker's scratch serves every case,
    /// so nothing recorded for a refused blob leaks into the next.
    #[test]
    fn node_coords_refuse_as_construction_and_match_the_element_walk() {
        let mut scratch = CoordScratch::default();
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        for (what, bytes) in fixtures() {
            assert!(
                crate::PrimitiveBlock::from_vec(bytes.clone()).is_ok(),
                "{what}: fixture must be valid"
            );
            let cases =
                std::iter::once(("as built".to_owned(), bytes.clone())).chain(mutations(&bytes));
            for (how, input) in cases {
                let oracle =
                    crate::PrimitiveBlock::from_vec(input.clone()).and_then(|b| walked(&b));
                let buffer =
                    crate::read::block::BlockBuffer::new(input, None, &mut st, &mut gr, None);
                let projected =
                    match buffer.project(|fields, _| NodeCoords::new(fields, &mut scratch)) {
                        Ok((NodeCoords { .. }, accepted)) => {
                            let mut coords = Vec::new();
                            scratch
                                .each(accepted.bytes(), |lat, lon| coords.push((lat, lon)))
                                .map(|()| coords)
                        }
                        Err(e) => Err(e),
                    };
                match (&oracle, projected) {
                    (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{what}, {how}"),
                    (Ok(walked), Ok(coords)) => assert_eq!(&coords, walked, "{what}, {how}"),
                    (oracle, got) => panic!(
                        "{what}, {how}: the element walk accepted {}, the projection {}",
                        oracle.is_ok(),
                        got.is_ok()
                    ),
                }
            }
        }
    }

    /// A node blob claiming ways is refused after validation with the
    /// block path's error, and its coordinates never reach the caller.
    #[test]
    fn a_contradicted_claim_is_refused_like_construction() {
        let (_, bytes) = fixtures().swap_remove(0);
        let claim = Some(crate::ElementKind::Way);
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let mut scratch = CoordScratch::default();
        let projected =
            crate::read::block::BlockBuffer::new(bytes.clone(), None, &mut st, &mut gr, claim)
                .project(|fields, _| NodeCoords::new(fields, &mut scratch))
                .map(drop)
                .expect_err("a node blob claiming ways");
        let built = crate::read::block::BlockBuffer::new(bytes, None, &mut st, &mut gr, claim)
            .block()
            .map(drop)
            .expect_err("the block path refuses it");
        assert!(projected.kind_contradiction().is_some(), "{projected}");
        assert_eq!(projected.to_string(), built.to_string());
    }
}
