//! Speculative node frames for dependency extracts.

use std::sync::Mutex;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::block_builder::BlockBuilder;
use crate::commands::clean::CleanAttrs;
use crate::read::block::{ClassificationBlock, SelectionBlock};
use crate::read::columnar::DenseNodeColumns;
use crate::read::input::InputFile;
use crate::scan::classify::{ScheduledBlob, parallel_project_phase};
use crate::tunables::{
    DEFAULT_ELEMENT_CAP, EXTRACT_NODE_FRAME_BYTES, EXTRACT_NODE_FRAME_HITS,
    EXTRACT_NODE_FRAME_RESERVATION, EXTRACT_NODE_FRAME_SCAN_QUANTUM, EXTRACT_NODE_FRAME_WORK,
};
use crate::write::compression::Compression;
use crate::write::metrics::WriterMetrics;
use crate::{Element, ElementKind, Result};

use super::Region;
use super::common::{
    BboxInt, BlobDesc, Extent, KindExtents, add_dense_node, add_plain_node, widen,
};
use super::membership::{admits, regions_of};
use crate::scan::classify::Observing;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) hits: usize,
    pub(super) work: usize,
    pub(super) bytes: usize,
}

impl Limits {
    pub(super) const DEFAULT: Self = Self {
        hits: EXTRACT_NODE_FRAME_HITS,
        work: EXTRACT_NODE_FRAME_WORK,
        bytes: EXTRACT_NODE_FRAME_BYTES,
    };
}

pub(super) struct Options<'a> {
    pub(super) limits: Limits,
    pub(super) clean: &'a CleanAttrs,
    pub(super) compression: Compression,
}

pub(super) struct NodeFrame {
    pub(super) extent: (i64, i64),
    pub(super) nodes: u64,
    pub(super) bytes: Vec<u8>,
}

pub(super) type RetainedFrames = FxHashMap<u64, NodeFrame>;

/// One frame of a region's output and the elements it adds to the region's
/// count.
pub(super) struct RegionFrame {
    pub(super) region: usize,
    pub(super) elements: u64,
    pub(super) bytes: Vec<u8>,
}

pub(super) struct MultiFrameLocal {
    masks: FxHashMap<i64, u64>,
    builders: Vec<BlockBuilder>,
    counts: Vec<usize>,
}

impl MultiFrameLocal {
    pub(super) fn new(regions: usize) -> Self {
        Self {
            masks: FxHashMap::default(),
            builders: (0..regions).map(|_| BlockBuilder::new()).collect(),
            counts: vec![0; regions],
        }
    }
}

pub(super) struct Budget {
    work: usize,
    bytes: usize,
}

impl Budget {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            work: limits.work,
            bytes: limits.bytes,
        }
    }

    pub(super) fn reserve(&mut self, work: usize, bytes: usize) -> bool {
        if self.work < work || self.bytes < bytes {
            return false;
        }
        self.work -= work;
        self.bytes -= bytes;
        true
    }

    pub(super) fn finish(&mut self, reserved: usize, retained: usize) {
        // A frame stays charged while the worker sends it, while it is
        // queued, and after the consumer receives it. Work is cumulative.
        self.bytes += reserved - retained;
    }
}

/// Prepare the entire blob's spatial output with one selective walk. The
/// caller admits at most 64 regions and later checks isolation and completion.
pub(super) fn speculate_multi(
    block: &SelectionBlock,
    hits: &[Vec<i64>],
    admit: Option<&[u64]>,
    options: &Options<'_>,
    budget: &Mutex<Budget>,
    local: &mut MultiFrameLocal,
    metrics: &WriterMetrics,
) -> Option<Vec<RegionFrame>> {
    let hit_limit = options.limits.hits.min(DEFAULT_ELEMENT_CAP.get());
    let mut active = 0u64;
    let mut work = block
        .payload()
        .len()
        .div_ceil(EXTRACT_NODE_FRAME_SCAN_QUANTUM);
    for (region, ids) in hits.iter().enumerate() {
        if !ids.is_empty() && admits(admit, region) {
            if ids.len() > hit_limit {
                return None;
            }
            active |= 1u64 << region;
            work += ids.len();
        }
    }
    if active == 0 {
        return None;
    }
    let reserved = active.count_ones() as usize * EXTRACT_NODE_FRAME_RESERVATION;
    let lock = || {
        budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if !lock().reserve(work, reserved) {
        return None;
    }

    let active = std::slice::from_ref(&active);
    let frames = frame_multi_nodes(block, hits, active, options, local, metrics);
    // Like the single-region attempt, an error belongs to the ordinary
    // write pass. A failed builder must not poison the next attempt.
    for i in regions_of(active) {
        let builder = &mut local.builders[i];
        if frames.is_err() {
            *builder = BlockBuilder::new();
        } else if !builder.is_empty() {
            builder.abandon_block();
        }
    }
    let frames = frames.ok().flatten();
    let retained = frames.iter().flatten().map(|f| f.bytes.capacity()).sum();
    lock().finish(reserved, retained);
    frames
}

fn frame_multi_nodes(
    block: &SelectionBlock,
    hits: &[Vec<i64>],
    active: &[u64],
    options: &Options<'_>,
    local: &mut MultiFrameLocal,
    metrics: &WriterMetrics,
) -> Result<Option<Vec<RegionFrame>>> {
    let MultiFrameLocal {
        masks,
        builders,
        counts,
    } = local;
    masks.clear();
    counts.fill(0);
    for i in regions_of(active) {
        for &id in &hits[i] {
            *masks.entry(id).or_default() |= 1u64 << i;
        }
    }
    let mut fits = true;
    block.visit_retained(
        |kind, id| kind == ElementKind::Node && masks.contains_key(&id),
        |element| {
            if !fits {
                return Ok(());
            }
            let id = match &element {
                Element::DenseNode(node) => node.id(),
                Element::Node(node) => node.id(),
                _ => return Err(crate::Error::internal("extract: expected a selected node")),
            };
            for i in regions_of(&[masks[&id]]) {
                let builder = &mut builders[i];
                // A selected ID can have another version outside this region.
                // Leave those extra occurrences to the ordinary write pass.
                if counts[i] == hits[i].len() || !builder.can_add_node() {
                    fits = false;
                    break;
                }
                match &element {
                    Element::DenseNode(node) => add_dense_node(builder, node, options.clean)?,
                    Element::Node(node) => add_plain_node(builder, node, options.clean)?,
                    _ => return Err(crate::Error::internal("extract: expected a selected node")),
                }
                counts[i] += 1;
                if builder.content_len() > EXTRACT_NODE_FRAME_RESERVATION {
                    fits = false;
                    break;
                }
            }
            Ok(())
        },
    )?;
    if !fits {
        return Ok(None);
    }
    let mut framed = Vec::new();
    for i in regions_of(active) {
        let Some(bytes) = frame_builder(&mut builders[i], &options.compression, metrics)? else {
            return Ok(None);
        };
        framed.push(RegionFrame {
            region: i,
            elements: counts[i] as u64,
            bytes,
        });
    }
    Ok(Some(framed))
}

/// What a retained frame of an unindexed blob replaces, and so which such
/// blobs may have one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameScope {
    /// The blob's node-phase output only (simple extract writes each kind
    /// in its own phase): any blob holding nodes qualifies.
    NodePhase,
    /// The blob's whole write slot (complete-ways and smart write every
    /// kind of a blob from one read): only a blob holding nodes alone.
    WholeSlot,
}

/// Collect the region's IDs and retain frames for isolated node blobs.
/// Eligibility for final reuse also depends on completion IDs, which are
/// collected after this phase.
///
/// With `observing` (an unindexed file, whose entries are `schedule`'s, one
/// per position), the phase decodes every blob and records each blob's
/// extent of every kind, whatever speculation does with it or whether
/// speculation runs at all, so the later kinds are scheduled and planned by
/// what it saw; its classify also gives every dense message holding no ID
/// the write pass's checks. What an unindexed blob's retained frame stands
/// for is `scope`'s.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn classify_nodes<E: Copy>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    write_schedule: &[BlobDesc],
    positions: &[usize],
    region: &Region,
    bbox: &BboxInt,
    options: Option<Options<'_>>,
    scope: FrameScope,
    selected: &mut crate::idset::IdSet,
    mut observing: Option<&mut Observing<E, KindExtents>>,
    host: &crate::host::Entered<'_>,
) -> Result<Option<RetainedFrames>> {
    let observes = observing.is_some();
    if observing
        .as_ref()
        .is_some_and(|o| o.entries().len() != schedule.len())
    {
        return Err(crate::Error::internal(
            "extract: the observed entries do not match the classify schedule",
        ));
    }
    let mut extents = Vec::new();
    if options.is_some() {
        if schedule.len() != positions.len() {
            return Err(crate::Error::internal(
                "extract: node positions do not match the classify schedule",
            ));
        }
        extents = write_schedule
            .iter()
            .map(|d| {
                d.index
                    .filter(|i| i.kind == ElementKind::Node)
                    .map(|i| (i.min_id, i.max_id))
            })
            .collect();
    }
    let budget = options.as_ref().map(|o| Mutex::new(Budget::new(o.limits)));
    let mut frames = RetainedFrames::default();
    let mut observed = 0;
    let metrics = &host.invocation.metrics().writer;
    parallel_project_phase(
        input,
        schedule,
        None,
        || (DenseNodeColumns::new(), None),
        |seq, buffer, (columns, builder)| {
            let buffer = buffer.for_selection()?;
            let (block, later) = if observes {
                let (block, later) = buffer.classify_observing()?;
                (block, Some(later))
            } else {
                (buffer.classify()?, None)
            };
            let Some((options, budget)) = options.as_ref().zip(budget.as_ref()) else {
                if let Some(later) = later {
                    let (hits, extent) = node_hits::<true>(&block, columns, region, bbox)?;
                    return Ok((hits, Some(later.with_nodes(extent)), None));
                }
                let (hits, _) = node_hits::<false>(&block, columns, region, bbox)?;
                return Ok((hits, None, None));
            };
            let (hits, extent) = node_hits::<true>(&block, columns, region, bbox)?;
            let seen = Some(later.unwrap_or_default().with_nodes(extent));
            let frame = extent.and_then(|(lo, hi)| {
                let eligible = match write_schedule[positions[seq]].index {
                    // Indexed scheduling still uses the claimed range.
                    // A local hit must select this write slot.
                    Some(claim) => lo >= claim.min_id && hi <= claim.max_id,
                    None => match scope {
                        // A frame for the node phase alone leaves the
                        // blob's other kinds to their own phases.
                        FrameScope::NodePhase => true,
                        // A retained frame replaces the whole write slot.
                        // Mixed blobs still contribute their observed node
                        // extents.
                        FrameScope::WholeSlot => {
                            !block.has_kind(ElementKind::Way)
                                && !block.has_kind(ElementKind::Relation)
                        }
                    },
                };
                if !eligible {
                    return None;
                }
                speculate(&buffer, &hits, (lo, hi), options, budget, builder, metrics)
            });
            Ok((hits, seen, frame))
        },
        |seq, (hits, seen, frame): (Vec<i64>, Option<KindExtents>, Option<NodeFrame>)| {
            for id in hits {
                selected.insert(id);
            }
            if let (Some(observing), Some(seen)) = (observing.as_deref_mut(), seen) {
                observing.install(seq, seen);
            }
            if options.is_some() {
                let pos = positions[seq];
                let extent = seen.and_then(|seen| seen.nodes);
                extents[pos] = extent;
                observed += usize::from(extent.is_some());
                if let Some(frame) = frame {
                    frames.insert(write_schedule[pos].frame_offset, frame);
                }
            }
        },
        host,
    )?;
    Ok(options.map(|_| {
        host.invocation
            .counter("extract_node_blobs_observed", observed);
        host.invocation
            .counter("extract_node_frames_encoded", frames.len());
        retain_isolated(&extents, write_schedule, &mut frames);
        host.invocation
            .counter("extract_node_frames_admitted", frames.len());
        frames
    }))
}

pub(super) fn dense_extent(columns: &DenseNodeColumns) -> Extent {
    columns.ids.split_first().map(|(&first, rest)| {
        rest.iter()
            .fold((first, first), |(lo, hi), &id| (lo.min(id), hi.max(id)))
    })
}

fn node_hits<const OBSERVE: bool>(
    block: &ClassificationBlock<'_>,
    columns: &mut DenseNodeColumns,
    region: &Region,
    bbox: &BboxInt,
) -> Result<(Vec<i64>, Extent)> {
    let mut hits = Vec::new();
    let mut extent = None;
    block.decode_dense_columns(columns)?;
    if matches!(region, Region::Bbox(_)) {
        columns.collect_matching_ids_bbox(
            bbox.min_lat,
            bbox.max_lat,
            bbox.min_lon,
            bbox.max_lon,
            &mut hits,
        );
    } else {
        for i in 0..columns.len() {
            if region.contains_decimicro(bbox, columns.lats[i], columns.lons[i]) {
                hits.push(columns.ids[i]);
            }
        }
    }
    if OBSERVE {
        // Reduce the decoded ID column with no element or metadata walk.
        extent = dense_extent(columns);
    }
    // The columns exclude plain Node messages.
    for located in block.plain_locations() {
        let (id, lat, lon) = located?;
        if OBSERVE {
            widen(&mut extent, id);
        }
        if region.contains_decimicro(bbox, lat, lon) {
            hits.push(id);
        }
    }
    Ok((hits, extent))
}

#[allow(clippy::too_many_arguments)]
fn speculate(
    block: &SelectionBlock,
    hits: &[i64],
    extent: (i64, i64),
    options: &Options<'_>,
    budget: &Mutex<Budget>,
    builder: &mut Option<BlockBuilder>,
    metrics: &WriterMetrics,
) -> Option<NodeFrame> {
    let hit_limit = options.limits.hits.min(DEFAULT_ELEMENT_CAP.get());
    if hits.is_empty() || hits.len() > hit_limit {
        return None;
    }
    let work = hits.len()
        + block
            .payload()
            .len()
            .div_ceil(EXTRACT_NODE_FRAME_SCAN_QUANTUM);
    let lock = || {
        budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if !lock().reserve(work, EXTRACT_NODE_FRAME_RESERVATION) {
        return None;
    }

    let bb = builder.get_or_insert_with(|| {
        BlockBuilder::with_element_cap_prealloc(DEFAULT_ELEMENT_CAP, hits.len())
    });
    let framed = frame_nodes(block, hits, hit_limit, options, budget, bb, metrics);
    // A speculative failure may be in a blob or record the ordinary write
    // pass never selects. Only that pass can decide whether to refuse it.
    if framed.is_err() {
        *builder = None;
    } else if !bb.is_empty() {
        bb.abandon_block();
    }
    let frame = framed.ok().flatten().map(|(bytes, nodes)| NodeFrame {
        extent,
        nodes,
        bytes,
    });
    lock().finish(
        EXTRACT_NODE_FRAME_RESERVATION,
        frame.as_ref().map_or(0, |f| f.bytes.capacity()),
    );
    frame
}

fn frame_nodes(
    block: &SelectionBlock,
    hits: &[i64],
    hit_limit: usize,
    options: &Options<'_>,
    budget: &Mutex<Budget>,
    bb: &mut BlockBuilder,
    metrics: &WriterMetrics,
) -> Result<Option<(Vec<u8>, u64)>> {
    let ids: FxHashSet<i64> = hits.iter().copied().collect();
    let mut nodes = 0;
    let mut fits = true;
    block.visit_retained(
        |kind, id| kind == ElementKind::Node && ids.contains(&id),
        |element| {
            if !fits || nodes == hit_limit || !bb.can_add_node() {
                fits = false;
                return Ok(());
            }
            if nodes >= hits.len() {
                // A version outside the region can still share a selected ID.
                let mut budget = budget
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if budget.work == 0 {
                    fits = false;
                    return Ok(());
                }
                budget.work -= 1;
            }
            match element {
                Element::DenseNode(n) => add_dense_node(bb, &n, options.clean)?,
                Element::Node(n) => add_plain_node(bb, &n, options.clean)?,
                _ => return Err(crate::Error::internal("extract: expected a selected node")),
            }
            nodes += 1;
            fits = bb.content_len() <= EXTRACT_NODE_FRAME_RESERVATION;
            Ok(())
        },
    )?;
    if !fits {
        return Ok(None);
    }
    Ok(frame_builder(bb, &options.compression, metrics)?.map(|bytes| (bytes, nodes as u64)))
}

fn frame_builder(
    bb: &mut BlockBuilder,
    compression: &Compression,
    metrics: &WriterMetrics,
) -> Result<Option<Vec<u8>>> {
    let framed = bb.lend_encoded(|block| {
        use crate::read::blob_wire::{MAX_BLOB_HEADER_SIZE, MAX_BLOB_MESSAGE_SIZE};
        // Type, indexdata, datasize and tagdata have one-byte tags and at
        // most ten bytes per value or length varint. Leave oversize tag
        // indexes to the ordinary writer, which reports any it drops.
        let indexdata = block.index.serialize();
        let header = block
            .tagdata
            .map_or(0, <[u8]>::len)
            .saturating_add(indexdata.len() + b"OSMData".len() + 4 * (1 + 10));
        // Bound the full frame before compression and allocation. The
        // reservation is below the body limit, so a frame that fits here
        // never needs the ordinary writer's cuts.
        if block.bytes.len() as u64 > MAX_BLOB_MESSAGE_SIZE
            || header as u64 >= MAX_BLOB_HEADER_SIZE
            || crate::write::worst_case_body_len(block.bytes.len(), compression)
                .saturating_add(header)
                .saturating_add(size_of::<u32>())
                > EXTRACT_NODE_FRAME_RESERVATION
        {
            return Ok(None);
        }
        let bytes = crate::writer::frame_blob_pipelined(
            block.bytes,
            compression,
            Some(indexdata.as_slice()),
            block.tagdata,
            None,
            metrics,
        )?;
        if bytes.capacity() > EXTRACT_NODE_FRAME_RESERVATION {
            return Err(crate::Error::internal(
                "extract: node frame exceeded its reservation",
            ));
        }
        Ok(Some(bytes))
    })?;
    Ok(framed.flatten())
}

/// A sorted sweep detects intersection with any earlier range via the
/// running maximum end, and with any later range via the next start. The
/// input includes claimed ranges for node blobs skipped on spatial bounds.
pub(super) fn retain_isolated<T>(
    extents: &[Extent],
    schedule: &[BlobDesc],
    frames: &mut FxHashMap<u64, T>,
) {
    if frames.is_empty() {
        return;
    }
    let mut spans = extents
        .iter()
        .enumerate()
        .filter_map(|(pos, e)| e.map(|(lo, hi)| (lo, hi, pos)))
        .collect::<Vec<_>>();
    if spans.iter().any(|&(lo, hi, _)| lo > hi) {
        frames.clear();
        return;
    }
    spans.sort_unstable_by_key(|&(lo, _, _)| lo);
    let mut prev_hi = None;
    for (i, &(lo, hi, pos)) in spans.iter().enumerate() {
        if prev_hi.is_some_and(|end| end >= lo)
            || spans.get(i + 1).is_some_and(|&(start, _, _)| start <= hi)
        {
            frames.remove(&schedule[pos].frame_offset);
        }
        prev_hi = Some(prev_hi.map_or(hi, |end: i64| end.max(hi)));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use crate::MemberId;
    use crate::block_builder::{MemberData, Metadata, PartialMetadata};
    use crate::commands::header_overrides::HeaderOverrides;
    use crate::host::{Host, Invocation};
    use crate::output::{Output, OutputSet, Overwrite};
    use crate::read::input::PinnedInput;
    use crate::write::WriteOptions;
    use crate::write::header_builder::HeaderBuilder;
    use crate::writer::PbfWriter;

    use super::super::polygon::{Polygon, PolygonRings};
    use super::super::{ExtractStrategy, extract, extract_admitted, extract_multi, parse_bbox};
    use super::*;

    const OUTSIDE: i32 = 20_000_000;
    const SMALL: &str = "-1,-1,1,1";
    const LARGE: &str = "-5,-5,5,5";

    #[derive(Default)]
    struct Counters(Mutex<[i64; 6]>);

    impl crate::debug::InstrumentSink for Counters {
        fn marker(&self, _: &str) {}

        fn counter(&self, name: &str, value: i64) {
            let slot = match name {
                "extract_node_frames_encoded" => 0,
                "extract_node_frames_admitted" => 1,
                "extract_node_frames_reused" => 2,
                "multi_extract_node_frames_encoded_blobs" => 3,
                "multi_extract_node_frames_reused_blobs" => 4,
                "multi_extract_way_frames_reused_blobs" => 5,
                _ => return,
            };
            self.0.lock().expect("counter lock")[slot] = value;
        }
    }

    fn fixture(
        path: &Path,
        nodes: &[&[(i64, i32)]],
        ways: &[&[i64]],
        members: &[MemberData<'_>],
        indexed: bool,
    ) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(file, Compression::None);
        let header = HeaderBuilder::new().sorted().historical();
        writer
            .write_header(&header.build().expect("header"))
            .expect("write header");
        let mut bb = BlockBuilder::new();
        let mut write_block = |bb: &mut BlockBuilder| {
            let bytes = bb.take().expect("encode block").expect("nonempty block");
            if indexed {
                writer.write_primitive_block(bytes).expect("write block");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write unindexed block");
            }
        };
        for blob in nodes {
            for (i, &(id, lat)) in blob.iter().enumerate() {
                if i % 2 == 0 {
                    bb.add_node(
                        id,
                        lat,
                        0,
                        [("name", "dense")],
                        Some(&Metadata {
                            version: 1,
                            timestamp: 42,
                            changeset: 4,
                            uid: 2,
                            user: "user",
                            visible: true,
                        }),
                    );
                } else {
                    bb.add_node_partial(
                        id,
                        lat,
                        0,
                        [("name", "plain")],
                        Some(&PartialMetadata {
                            version: Some(2),
                            timestamp: Some(42),
                            ..PartialMetadata::default()
                        }),
                    );
                }
            }
            write_block(&mut bb);
        }
        for (i, refs) in ways.iter().enumerate() {
            bb.add_way(10 + i64::try_from(i).expect("way ID"), [], refs, None);
            write_block(&mut bb);
        }
        if !members.is_empty() {
            bb.add_relation(10, [("type", "multipolygon")], members, None);
            write_block(&mut bb);
        }
        writer.flush().expect("flush fixture");
    }

    #[derive(Clone, Copy)]
    enum Route {
        Public,
        NoFrames,
        Limited(Limits),
    }

    fn run_region(
        input: &Path,
        output: &Path,
        region: &Region,
        strategy: ExtractStrategy,
        route: Route,
    ) -> (Vec<u8>, [u64; 6], [i64; 3]) {
        let counters = Arc::new(Counters::default());
        let owner = Host {
            invocation: Invocation::with_sink(Arc::clone(&counters) as _),
            ..Host::for_tests()
        };
        let output_slot =
            Output::new(output, Overwrite::Refuse, &owner.diagnostics).expect("stage output");
        let clean = CleanAttrs {
            uid: true,
            user: true,
            ..CleanAttrs::default()
        };
        let write = WriteOptions {
            force: true,
            ..WriteOptions::default()
        };
        let overrides = HeaderOverrides::default();
        let stats = match route {
            Route::Public => extract(
                input,
                output_slot,
                region,
                strategy,
                true,
                &clean,
                &write,
                &overrides,
                &owner,
            )
            .expect("extract"),
            Route::NoFrames | Route::Limited(_) => {
                let host = owner.entered();
                let pin = PinnedInput::pin(input, &owner).expect("pin fixture");
                let bound = output_slot.bind(&owner.invocation).expect("bind output");
                let limits = match route {
                    Route::Limited(limits) => Some(limits),
                    _ => None,
                };
                let stats = extract_admitted(
                    &pin, &bound, region, strategy, true, &clean, &write, &overrides, limits, &host,
                )
                .expect("extract");
                bound.publish().expect("publish");
                stats
            }
        };
        let counts = [
            stats.nodes_in_bbox,
            stats.nodes_from_ways,
            stats.nodes_from_relations,
            stats.ways_written,
            stats.ways_from_relations,
            stats.relations_written,
        ];
        let [encoded, admitted, reused, ..] = *counters.0.lock().expect("counter lock");
        (
            std::fs::read(output).expect("output bytes"),
            counts,
            [encoded, admitted, reused],
        )
    }

    fn parity(input: &Path, bbox: &str, route: Route, expected: [[i64; 3]; 2]) {
        let region = Region::Bbox(parse_bbox(bbox).expect("bbox"));
        region_parity(input, &region, route, expected);
    }

    fn region_parity(input: &Path, region: &Region, route: Route, expected: [[i64; 3]; 2]) {
        let dir = crate::path_guard::tests::scratch();
        for (i, strategy) in [ExtractStrategy::CompleteWays, ExtractStrategy::Smart]
            .into_iter()
            .enumerate()
        {
            let (baseline, baseline_counts, _) = run_region(
                input,
                &dir.path().join(format!("baseline-{i}.pbf")),
                region,
                strategy,
                Route::NoFrames,
            );
            let (bytes, counts, frames) = run_region(
                input,
                &dir.path().join(format!("candidate-{i}.pbf")),
                region,
                strategy,
                route,
            );
            assert_eq!(frames, expected[i], "{strategy:?}");
            assert_eq!(counts, baseline_counts, "{strategy:?}");
            assert!(bytes == baseline, "{strategy:?} output bytes differ");
        }
    }

    /// Sorted simple extract over `input` (unindexed: its node classify
    /// observes and may keep frames) under `route`, against the same run with
    /// no frames: the same bytes and counts, with `expected` frames encoded,
    /// kept and reused.
    fn simple_parity(input: &Path, route: Route, expected: [i64; 3]) {
        let region = Region::Bbox(parse_bbox(SMALL).expect("bbox"));
        let dir = crate::path_guard::tests::scratch();
        let (baseline, baseline_counts, none) = run_region(
            input,
            &dir.path().join("baseline.pbf"),
            &region,
            ExtractStrategy::Simple,
            Route::NoFrames,
        );
        assert_eq!(none, [0, 0, 0], "no frames without limits");
        let (bytes, counts, frames) = run_region(
            input,
            &dir.path().join("candidate.pbf"),
            &region,
            ExtractStrategy::Simple,
            route,
        );
        assert_eq!(frames, expected);
        assert_eq!(counts, baseline_counts);
        assert!(bytes == baseline, "simple output bytes differ");
    }

    #[test]
    fn unindexed_simple_reuses_isolated_node_frames() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        // The first blob's outside version of node 1 is written with the
        // inside one; both blobs are isolated, so both frames are reused.
        fixture(
            &input,
            &[&[(1, 0), (1, OUTSIDE), (2, OUTSIDE)], &[(3, 0), (4, 0)]],
            &[&[1, 3]],
            &[],
            false,
        );
        simple_parity(&input, Route::Public, [2, 2, 2]);
    }

    #[test]
    fn unindexed_simple_rereads_node_blobs_sharing_an_id() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        // Node 3 lies in the first two blobs: neither frame may stand alone,
        // whatever the second blob selected locally; the third is isolated.
        fixture(
            &input,
            &[&[(1, 0), (3, 0)], &[(3, OUTSIDE), (4, 0)], &[(5, 0)]],
            &[],
            &[],
            false,
        );
        simple_parity(&input, Route::Public, [3, 1, 1]);
    }

    #[test]
    fn unindexed_simple_under_a_closed_budget_rereads_and_still_observes() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input, &[&[(1, 0)], &[(2, 0)]], &[&[1, 2]], &[], false);
        let closed = Limits {
            work: 2,
            ..Limits::DEFAULT
        };
        simple_parity(&input, Route::Limited(closed), [1, 1, 1]);
    }

    #[test]
    fn small_extract_reuses_frames_including_outside_versions_of_local_hits() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(
            &input,
            &[&[(1, 0), (1, OUTSIDE), (2, OUTSIDE)], &[(3, 0), (4, 0)]],
            &[],
            &[],
            true,
        );
        parity(&input, SMALL, Route::Public, [[2, 2, 2]; 2]);
    }

    #[test]
    fn large_extract_exceeds_the_per_blob_hit_limit() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let nodes: Vec<_> = (1..=i64::try_from(EXTRACT_NODE_FRAME_HITS).expect("hit limit") + 1)
            .map(|id| (id, OUTSIDE))
            .collect();
        fixture(&input, &[&nodes], &[], &[], true);
        parity(&input, LARGE, Route::Public, [[0, 0, 0]; 2]);
    }

    #[test]
    fn overlapping_observed_extents_require_rereads_even_without_duplicate_ids() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        // Canonical order places negative IDs by magnitude before positives.
        // The third range encloses the first two in signed numeric order.
        fixture(
            &input,
            &[
                &[(-1, 0), (-2, 0)],
                &[(-3, 0), (-4, 0)],
                &[(-5, 0), (1, 0)],
                &[(5, 0)],
            ],
            &[],
            &[],
            true,
        );
        parity(&input, SMALL, Route::Public, [[4, 1, 1]; 2]);
    }

    #[test]
    fn duplicate_ids_across_blobs_require_rereads_including_spatial_skips() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        for (i, lat) in [0, OUTSIDE].into_iter().enumerate() {
            let input = input.with_extension(format!("{i}.pbf"));
            fixture(
                &input,
                &[&[(1, 0), (3, 0)], &[(3, OUTSIDE), (4, lat)], &[(5, 0)]],
                &[],
                &[],
                true,
            );
            let encoded = if lat == 0 { 3 } else { 2 };
            parity(&input, SMALL, Route::Public, [[encoded, 1, 1]; 2]);
        }
    }

    #[test]
    fn way_and_smart_completion_inside_hit_blobs_require_rereads() {
        let dir = crate::path_guard::tests::scratch();
        for indexed in [true, false] {
            let input = dir.path().join(format!("input-{indexed}.pbf"));
            fixture(
                &input,
                &[
                    &[(1, 0), (2, OUTSIDE)],
                    &[(3, 0), (4, OUTSIDE)],
                    &[(5, 0), (6, OUTSIDE)],
                    &[(7, 0), (8, OUTSIDE)],
                ],
                &[&[3, 4], &[6]],
                &[
                    MemberData {
                        id: MemberId::Way(10),
                        role: "outer",
                    },
                    MemberData {
                        id: MemberId::Node(2),
                        role: "",
                    },
                    MemberData {
                        id: MemberId::Way(11),
                        role: "inner",
                    },
                ],
                indexed,
            );
            parity(&input, SMALL, Route::Public, [[4, 4, 3], [4, 4, 1]]);
        }
    }

    #[test]
    fn shared_work_and_byte_limits_each_force_rereads() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input, &[&[(1, 0)], &[(2, 0)]], &[], &[], true);
        for limit in [
            Limits {
                work: 2,
                ..Limits::DEFAULT
            },
            Limits {
                bytes: EXTRACT_NODE_FRAME_RESERVATION,
                ..Limits::DEFAULT
            },
        ] {
            parity(&input, SMALL, Route::Limited(limit), [[1, 1, 1]; 2]);
        }
    }

    #[test]
    fn unindexed_frames_use_observed_extents_for_spatially_rejected_nodes() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(
            &input,
            &[&[(1, 0), (3, 0)], &[(3, OUTSIDE), (4, OUTSIDE)], &[(5, 0)]],
            &[],
            &[],
            false,
        );
        parity(&input, SMALL, Route::Public, [[2, 1, 1]; 2]);
    }

    #[test]
    fn unindexed_blob_with_nodes_and_a_selected_way_still_decodes() {
        use crate::read::wire_fixtures::{Group, block, dense, way};

        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let mut writer = PbfWriter::new(
            std::fs::File::create(&input).expect("create input"),
            Compression::None,
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        let strings = ["", "name", "mixed"];
        let first = [Group {
            dense: Some(dense(&[(1, 0, 0)], &[])),
            ..Group::default()
        }];
        let mixed = [
            Group {
                dense: Some(dense(&[(2, 0, 0), (3, OUTSIDE.into(), 0)], &[])),
                ..Group::default()
            },
            Group {
                ways: vec![way(10, &[2, 3], (1, 2))],
                ..Group::default()
            },
        ];
        for groups in [first.as_slice(), mixed.as_slice()] {
            writer
                .write_primitive_block_no_indexdata(&block(&strings, groups))
                .expect("write unindexed block");
        }
        writer.flush().expect("flush fixture");
        parity(&input, SMALL, Route::Public, [[1, 1, 1]; 2]);
    }

    fn polygon_square(lon0: f64, lat0: f64, size: f64) -> Region {
        let exterior = vec![
            (lon0, lat0),
            (lon0 + size, lat0),
            (lon0 + size, lat0 + size),
            (lon0, lat0 + size),
            (lon0, lat0),
        ];
        Region::Polygon(
            Polygon::new(&[vec![PolygonRings {
                exterior,
                holes: Vec::new(),
            }]])
            .expect("polygon"),
        )
    }

    #[test]
    fn polygon_frames_keep_boundary_nodes_and_reread_for_way_completion() {
        let dir = crate::path_guard::tests::scratch();
        let region = Region::Polygon(
            Polygon::new(&[vec![PolygonRings {
                exterior: vec![(-1.0, 0.0), (1.0, 0.0), (1.0, 3.0), (-1.0, 0.0)],
                holes: Vec::new(),
            }]])
            .expect("triangle"),
        );
        for indexed in [true, false] {
            let input = dir.path().join(format!("polygon-{indexed}.pbf"));
            // Node 1 is on the bottom edge of the polygon. Its way needs
            // outside node 2, so only the second node blob can be reused.
            // Dense node 3 is inside the bounding box and outside the triangle.
            fixture(
                &input,
                &[&[(1, 0), (2, OUTSIDE)], &[(3, OUTSIDE), (4, 5_000_000)]],
                &[&[1, 2]],
                &[],
                indexed,
            );
            region_parity(&input, &region, Route::Public, [[2, 2, 1]; 2]);
        }
    }

    /// Run a multi-extract with frames, check every output against its
    /// frames-disabled single extract, and return the stats and the counts of
    /// node blobs encoded and reused and of way blobs reused.
    fn multi_parity(
        input: &Path,
        regions: &[Region],
        strategy: ExtractStrategy,
    ) -> (Vec<super::super::ExtractStats>, (i64, i64, i64)) {
        let dir = crate::path_guard::tests::scratch();
        let clean = CleanAttrs {
            uid: true,
            user: true,
            ..CleanAttrs::default()
        };
        let counters = Arc::new(Counters::default());
        let owner = Host {
            invocation: Invocation::with_sink(Arc::clone(&counters) as _),
            ..Host::for_tests()
        };
        let paths: Vec<_> = (0..regions.len())
            .map(|i| dir.path().join(format!("multi-{i}.pbf")))
            .collect();
        let outputs =
            OutputSet::files(&paths, Overwrite::Refuse, &owner.diagnostics).expect("stage outputs");
        let write = WriteOptions {
            force: true,
            ..WriteOptions::default()
        };
        let stats = extract_multi(
            input,
            regions,
            outputs,
            strategy,
            true,
            &clean,
            &write,
            &HeaderOverrides::default(),
            &owner,
        )
        .expect("multi-extract");
        let [.., encoded, reused, ways] = *counters.0.lock().expect("counter lock");
        for (i, (path, region)) in paths.iter().zip(regions).enumerate() {
            let (baseline, _, _) = run_region(
                input,
                &dir.path().join(format!("single-{i}.pbf")),
                region,
                strategy,
                Route::NoFrames,
            );
            assert!(
                std::fs::read(path).expect("multi output") == baseline,
                "{strategy:?} region {i} output bytes differ"
            );
        }
        (stats, (encoded, reused, ways))
    }

    /// A way blob's output is kept unless the selection of one of its ways can
    /// still change: another record of the way ID, in the blob or elsewhere, or
    /// a way that smart adds for a relation.
    #[test]
    fn multi_extract_keeps_way_output_only_where_the_selection_is_final() {
        use crate::MemberId;

        // Indexed and unindexed alike: an unindexed way-only blob is framed
        // by what node classify observed of it, and its frame meets the same
        // repeat and extra-way vetoes.
        let dir = crate::path_guard::tests::scratch();
        for indexed in [true, false] {
            let input = dir.path().join(format!("input-{indexed}.pbf"));
            let mut writer = PbfWriter::new(
                std::fs::File::create(&input).expect("create input"),
                Compression::None,
            );
            let header = HeaderBuilder::new().sorted().historical();
            writer
                .write_header(&header.build().expect("header"))
                .expect("write header");
            let mut write_block = |bb: &mut BlockBuilder| {
                let bytes = bb.take().expect("encode block").expect("nonempty block");
                if indexed {
                    writer.write_primitive_block(bytes).expect("write block");
                } else {
                    writer
                        .write_primitive_block_no_indexdata(bytes)
                        .expect("write unindexed block");
                }
            };
            let mut bb = BlockBuilder::new();
            bb.add_node(1, 0, 0, [], None);
            bb.add_node(2, OUTSIDE, 0, [], None);
            write_block(&mut bb);
            // Node 1 is inside both regions and node 2 only inside the large one.
            for ways in [
                &[(10, 1), (11, 2)][..],
                &[(20, 1), (20, 2)],
                &[(30, 1)],
                &[(30, 2)],
                &[(40, 1), (41, 2)],
            ] {
                for &(id, node) in ways {
                    bb.add_way(id, [("name", "way")], &[node], None);
                }
                write_block(&mut bb);
            }
            let members = [40, 41].map(|id| MemberData {
                id: MemberId::Way(id),
                role: "outer",
            });
            bb.add_relation(50, [("type", "multipolygon")], &members, None);
            write_block(&mut bb);
            drop(write_block);
            writer.flush().expect("flush fixture");

            let regions = [SMALL, LARGE].map(|bbox| Region::Bbox(parse_bbox(bbox).expect("bbox")));
            for (strategy, kept) in [
                (ExtractStrategy::CompleteWays, 2),
                (ExtractStrategy::Smart, 1),
            ] {
                let what = format!("{strategy:?} indexed={indexed}");
                let (stats, (_, _, ways)) = multi_parity(&input, &regions, strategy);
                assert_eq!(ways, kept, "{what}");
                assert_eq!(stats[0].ways_written, 6, "{what}");
                assert_eq!(stats[1].ways_written, 8, "{what}");
            }
        }
    }

    #[test]
    fn multi_extract_reuses_all_destinations_only_without_completion() {
        let dir = crate::path_guard::tests::scratch();
        // Bbox pairs, a polygon beside a bbox, on indexed and unindexed input.
        let bboxes = [SMALL, LARGE].map(|bbox| Region::Bbox(parse_bbox(bbox).expect("bbox")));
        let mixed = [
            polygon_square(-1.0, -1.0, 2.0),
            Region::Bbox(parse_bbox(LARGE).expect("bbox")),
        ];
        for indexed in [true, false] {
            let input = dir.path().join(format!("input-{indexed}.pbf"));
            fixture(
                &input,
                &[
                    &[(1, 0), (2, OUTSIDE)],
                    &[(20_000, OUTSIDE)],
                    &[(30_000, 0)],
                ],
                &[&[1, 20_000]],
                &[],
                indexed,
            );
            for regions in [&bboxes, &mixed] {
                for strategy in [ExtractStrategy::CompleteWays, ExtractStrategy::Smart] {
                    let (stats, frames) = multi_parity(&input, regions, strategy);
                    // The way blob holds ways only, by its claim or by what
                    // node classify observed, so its output is reused either way.
                    assert_eq!(frames, (3, 2, 1), "{strategy:?} indexed={indexed}");
                    assert_eq!(stats[0].nodes_from_ways, 1);
                    assert_eq!(stats[1].nodes_from_ways, 0);
                }
            }
        }
    }

    #[test]
    fn multi_extract_mixed_unindexed_blob_vetoes_frames_for_its_node_versions() {
        use crate::read::wire_fixtures::{Group, block, dense, way};

        // Node 7 has a version inside the first region in a node-only blob
        // and another inside the second region in a blob that also holds a
        // way. The mixed blob is never framed, yet its observed extent must
        // still send the node-only blob back to the write pass, which emits
        // both versions to both regions. Node 5 stays isolated and reused.
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let mut writer = PbfWriter::new(
            std::fs::File::create(&input).expect("create input"),
            Compression::None,
        );
        writer
            .write_header(
                &HeaderBuilder::new()
                    .sorted()
                    .historical()
                    .build()
                    .expect("header"),
            )
            .expect("write header");
        let strings = ["", "name", "mixed"];
        let isolated = [Group {
            dense: Some(dense(&[(5, 0, 0)], &[])),
            ..Group::default()
        }];
        let first = [Group {
            dense: Some(dense(&[(7, 0, 0)], &[])),
            ..Group::default()
        }];
        let mixed = [
            Group {
                dense: Some(dense(&[(7, OUTSIDE.into(), 0)], &[])),
                ..Group::default()
            },
            Group {
                ways: vec![way(10, &[9], (1, 2))],
                ..Group::default()
            },
        ];
        for groups in [isolated.as_slice(), first.as_slice(), mixed.as_slice()] {
            writer
                .write_primitive_block_no_indexdata(&block(&strings, groups))
                .expect("write unindexed block");
        }
        writer.flush().expect("flush fixture");
        let regions =
            [SMALL, "-1,1.5,1,2.5"].map(|bbox| Region::Bbox(parse_bbox(bbox).expect("bbox")));
        for strategy in [ExtractStrategy::CompleteWays, ExtractStrategy::Smart] {
            let (stats, frames) = multi_parity(&input, &regions, strategy);
            assert_eq!(frames, (2, 1, 0), "{strategy:?}");
            assert_eq!(stats[0].nodes_in_bbox, 3, "{strategy:?}");
            assert_eq!(stats[1].nodes_in_bbox, 2, "{strategy:?}");
        }
    }
}
