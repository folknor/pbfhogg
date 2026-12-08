//! Multi-extract for the dependency strategies (complete-ways and smart):
//! one run over the input for all N regions, sorted or not, each region's
//! output equal to the single-region extract of that region. The write pass
//! is shared with unsorted simple multi-extract (`multi.rs`), which hands it
//! empty completion sets and a per-blob node admission.
//!
//! The single-region engines (complete.rs, smart.rs) hold one `IdSet` per
//! selection; here each selection is a shared [`Membership`] holding, per
//! ID, the mask of regions it belongs to. N per-region `IdSet`s (osmium's
//! shape) are not used: they lost on memory when measured
//! (reference/performance/multi-extract.md, "Shared region membership").
//!
//! The masks, each per region equal to the single-region set:
//!
//! 1. Node classify: `spatial`, the regions a node lies in.
//! 2. Way classify, per way record: the record's mask is the OR of its
//!    refs' spatial masks. It is ORed into `matched_way` by way ID, and the
//!    record's refs get that same record mask (less the regions each ref is
//!    already spatial in) in `way_nodes`. The write pass emits every record
//!    of a way ID in each region its `matched_way` mask names, so a sweep of
//!    the way blobs that may hold a repeated ID (`select_repeat_risky`; none
//!    on canonically sorted input without repeats) then gives the refs of every record
//!    the way's whole `matched_way` mask, less spatial, as the single-region
//!    pass does: the refs of a version that matched nowhere are selected
//!    wherever another version matched.
//! 3. Relation classify, per record: the direct mask from its node members'
//!    spatial and way members' matched-way masks; every record, matched or
//!    not, contributes its child-to-parent edges. Under smart, a record with
//!    a direct mask completes its members ([`completion_members`], judged
//!    on that record's own first `type` tag): a member way gets
//!    `direct & !matched_way[way]` in `extra_way`, a member node gets the
//!    direct mask in `relation_nodes`.
//! 4. Parent closure: relation masks seeded with the union of the direct
//!    masks by ID, propagated from child to parent on any bit gain, so a
//!    parent already in region A still gains region B. Parent-added bits
//!    never complete anything, and inclusion never travels down.
//! 5. Smart only: one sweep of the way blobs whose observed ID extent may
//!    hold an extra way puts the refs of every occurrence of a way with a
//!    nonzero `extra_way` mask into `relation_nodes` with that mask.
//! 6. One write pass over the blobs whose span may hold an element some
//!    region needs (`common::WriteSpan`: observed extents for way and
//!    relation blobs, claimed node ranges, every unindexed blob). Plans of
//!    at most 64 regions can use frames encoded in classification for
//!    isolated node blobs whose extents cannot hold completion IDs, and for
//!    way blobs whose selection no later phase changes (`way_frames`). A node goes to
//!    `spatial | way_nodes | relation_nodes`, a way to
//!    `matched_way | extra_way`, a relation to its closed mask. Each mask
//!    holds only what an earlier one does not (the single-region sets are
//!    kept disjoint the same way), and the region's stats count by that
//!    precedence: spatial nodes in `nodes_in_bbox`, way-completion nodes in
//!    `nodes_from_ways`, the rest in `nodes_from_relations`; matched ways in
//!    `ways_written`, extra-only ways in `ways_from_relations`.
//!
//! Membership installs may arrive in any order and overlap: `BatchBuilder`
//! sorts and ORs a blob's pushes, `install` merges by page, `freeze`
//! re-encodes, so a mask built from way or relation order keyed by node or
//! way ID is the same whatever order the blobs finish in.
//!
//! Non-indexed (`--force`) input: node classify decodes every blob and
//! observes the kinds each holds and their ID extents; the way and relation
//! classify read only the blobs holding their kind, and the write pass reads
//! a blob once, for every region, only where one of its observed extents may
//! hold a member of some region's sets, as the single-region engines do.

use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::read::block::{BlockBuffer, SelectionBlock};
use crate::read::columnar::DenseNodeColumns;
use crate::writer::{Compression, PbfWriter};
use crate::{Element, ElementKind};

use super::super::{
    HeaderOverrides, Result, clean_metadata, clean_partial_metadata, ensure_node_capacity_local,
    ensure_relation_capacity_local, flush_local,
};
use crate::read::input::PinnedInput;
use crate::scan::classify::ScheduledBlob;

use super::common::{
    BboxInt, BlobDesc, Extent, MatchableMember, MayHold, Passthrough, Placed, WayOrder, WriteSlot,
    WriteSpan, any_may_hold, matchable_members, repeat_risky, route_observed, select_by_extent,
    select_repeat_risky, spatial_blob_filter, widen,
};
use super::membership::{
    BatchBuilder, Membership, PageBatch, admits, full_mask, mask_words, regions_of, restrict,
};
use super::multi::{
    RegionFraming, node_blob_regions, open_region_writers, probe_header, union_bbox,
};
use super::node_frames::{self, RegionFrame};
use super::polygon::RegionClassifier;
use super::smart::{CompletionMember, completion_members, push_parent_edges};
use super::way_frames::{WayFrameLocal, WayFraming, WayMatcher, WayMatches, add_way};
use super::{ExtractStats, ExtractStrategy, Region};

use crate::owned::{dense_node_metadata, element_metadata};

/// Whether `region`'s bit is set in `mask`.
#[inline]
fn has(mask: &[u64], region: usize) -> bool {
    (mask[region / 64] >> (region % 64)) & 1 == 1
}

/// `out = a & !b`, word by word; returns whether any bit is left.
#[inline]
pub(super) fn and_not(a: &[u64], b: &[u64], out: &mut [u64]) -> bool {
    let mut any = 0;
    for ((o, &x), &y) in out.iter_mut().zip(a).zip(b) {
        *o = x & !y;
        any |= *o;
    }
    any != 0
}

fn empty_stats(strategy: &'static str) -> ExtractStats {
    ExtractStats {
        nodes_in_bbox: 0,
        nodes_from_ways: 0,
        nodes_from_relations: 0,
        ways_written: 0,
        ways_from_relations: 0,
        relations_written: 0,
        strategy,
    }
}

/// One blob's output, encoded by the phase that classified it: the nodes inside
/// the regions, or the matched ways.
pub(super) struct RetainedBlob {
    kind: ElementKind,
    extent: (i64, i64),
    frames: Vec<RegionFrame>,
}

impl RetainedBlob {
    /// A node blob's per-region output, `extent` its observed node extent.
    pub(super) fn nodes(extent: (i64, i64), frames: Vec<RegionFrame>) -> Self {
        Self {
            kind: ElementKind::Node,
            extent,
            frames,
        }
    }
}

/// Retained output by the start of the blob's frame.
pub(super) type RetainedBlobs = rustc_hash::FxHashMap<u64, RetainedBlob>;

/// Run complete-ways or smart for every region in one run over the input,
/// sorted or not. `strategy` must be `CompleteWays` or `Smart`.
///
/// Every output is written through a buffered sync writer whatever the
/// configured backend, as the simple single pass writes; the pool workers
/// compress and frame each region's blocks (`RegionFraming`). No node blob
/// is copied raw.
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn try_extract_multi_dependent(
    input: &PinnedInput,
    regions: &[Region],
    outputs: &crate::output::BoundOutputSet,
    strategy: ExtractStrategy,
    set_bounds: bool,
    clean: &crate::cat::CleanAttrs,
    compression: Compression,
    direct_io: bool,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<Vec<ExtractStats>> {
    let (smart, name) = match strategy {
        ExtractStrategy::CompleteWays => (false, "complete_ways"),
        ExtractStrategy::Smart => (true, "smart"),
        ExtractStrategy::Simple => {
            return Err(crate::error::Error::internal(
                "multi-extract: the dependency engine was handed the simple strategy",
            ));
        }
    };
    // Nothing below reads the header's sort flag: every phase installs into
    // order-independent memberships and the write pass runs in file order,
    // the single-region engines' write order on sorted and unsorted input.
    let header = probe_header(input, direct_io, host)?;

    let n = regions.len();
    host.invocation.marker("MULTI_DEP_EXTRACT_START");
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "extract.multi.single_pass",
        "[multi-extract] single-pass: {n} regions, {name} strategy"
    );

    let bbox_ints: Vec<BboxInt> = regions
        .iter()
        .map(|region| BboxInt::from_bbox(region.bbox()))
        .collect();
    // Point membership runs against the exact boxes; `bbox_ints` are the
    // conservative ones, for blob selection only.
    let inside_bbox_ints: Vec<BboxInt> = regions
        .iter()
        .map(|region| BboxInt::inside_bbox(region.bbox()))
        .collect();
    let spatial_filter = spatial_blob_filter(&union_bbox(&bbox_ints));

    // --- Schedules, from one header-only walk ---
    host.invocation.marker("MULTI_DEP_SCHEDULE_SCAN_START");
    let mut walker = crate::read::header_walker::HeaderWalker::open(input, host)?;
    let _ = walker
        .next_header()?
        .ok_or_else(|| crate::error::new_missing_header(input.path()))?;
    let mut node_schedule: Vec<ScheduledBlob> = Vec::new();
    // Each node-schedule position's region admission
    // (`multi::node_blob_regions`), pushed beside it: the classify pool
    // takes a bare schedule and hands back the position.
    let mut node_admit: Vec<Option<Box<[u64]>>> = Vec::new();
    // Each classify position's write slot, for extent admission.
    let mut node_positions = Vec::new();
    // Way blobs are never skipped by the spatial filter, so this one
    // schedule serves the way classify and smart's extra-way sweep.
    let mut way_schedule: Vec<ScheduledBlob> = Vec::new();
    let mut relation_schedule: Vec<ScheduledBlob> = Vec::new();
    // Every OsmData blob, unfiltered, for the write pass: the schedule the
    // single-region engines' write pass runs over, so its decode validation
    // is theirs (no kind-claim refusal there).
    let mut write_schedule: Vec<BlobDesc> = Vec::new();
    // Where each write entry's span comes from (`WriteSlot`): the write
    // pass reads only blobs whose span may hold an element some region
    // needs.
    let mut write_slots: Vec<WriteSlot> = Vec::new();
    // Every blob without indexdata, for node classify to observe.
    let mut unindexed: Vec<Placed> = Vec::new();
    walker.with_header_helpers(&host.invocation, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
                continue;
            }
            walker.observe_filter_index(meta.index.as_ref());
            let idx = meta.index.as_ref();
            let entry = ScheduledBlob::from_meta(&meta, crate::scan::classify::KindClaims::Refuse)?;
            let before = (way_schedule.len(), relation_schedule.len());
            write_schedule.push(BlobDesc {
                frame_offset: meta.frame_start,
                frame_size: meta.frame_size,
                offset: meta.data_offset,
                size: meta.data_size,
                kind: idx.map(|i| i.kind),
                bbox: idx.and_then(|i| i.bbox),
                index: idx.copied(),
                passthrough: Passthrough::No,
            });
            // Kind and bbox are indexdata claims, believed without a decode
            // (reference/indexdata-trust.md), as in the single-region engines.
            if let Some(idx) = idx {
                if spatial_filter.wants_index(idx) {
                    match idx.kind {
                        ElementKind::Node => {
                            // Classified only for the regions it is read for, as
                            // in each single extract; one between regions is
                            // skipped.
                            let admit = node_blob_regions(&bbox_ints, Some(idx));
                            if !admit
                                .as_deref()
                                .is_some_and(|mask| mask.iter().all(|&word| word == 0))
                            {
                                node_schedule.push(entry);
                                node_admit.push(admit);
                                node_positions.push(write_schedule.len() - 1);
                            }
                        }
                        ElementKind::Way => way_schedule.push(entry),
                        ElementKind::Relation => relation_schedule.push(entry),
                    }
                }
                write_slots.push(WriteSlot::of(
                    idx,
                    (before.0, way_schedule.len()),
                    (before.1, relation_schedule.len()),
                )?);
            } else {
                // A blob without indexdata (the --force path): node classify
                // observes the kinds it holds and their extents, and routes
                // it to only those kinds' phases.
                node_schedule.push(entry);
                node_admit.push(None);
                node_positions.push(write_schedule.len() - 1);
                unindexed.push(Placed {
                    blob: entry,
                    write: write_schedule.len() - 1,
                });
                write_slots.push(WriteSlot::Unobserved);
            }
        }
        Ok(())
    })?;
    host.invocation.marker("MULTI_DEP_SCHEDULE_SCAN_END");
    // The header walk refuses a partially indexed file, so a file with one
    // unindexed blob has no indexed one, and its node schedule is exactly
    // the observed entries, position for position.
    let mut observing = if unindexed.is_empty() {
        None
    } else if unindexed.len() == node_schedule.len() {
        Some(crate::scan::classify::Observing::new(unindexed))
    } else {
        return Err(crate::error::Error::internal(
            "multi-extract: a file with blobs without indexdata scheduled indexed node blobs",
        ));
    };
    let observes = observing.is_some();
    let shared_file = walker.input();
    drop(walker);

    let mw = mask_words(n);
    let all_regions = full_mask(n);

    // --- Node classify: spatial ---
    host.invocation.marker("MULTI_DEP_NODE_CLASSIFY_START");
    let mut spatial = Membership::new(n);
    let classifier = RegionClassifier::new(regions, &inside_bbox_ints, host);
    let all_bbox = regions
        .iter()
        .all(|region| matches!(region, Region::Bbox(_)));
    // Speculation holds a blob's active regions in one word. Wider plans
    // stay on the write pass until a fan-out measurement prices larger
    // per-ID masks and per-worker builders. Region kind and indexdata do
    // not gate it: eligibility is decided per slot below.
    let frame_options = (n <= u64::BITS as usize).then_some(node_frames::Options {
        limits: node_frames::Limits::DEFAULT,
        clean,
        compression,
    });
    let frame_budget = frame_options
        .as_ref()
        .map(|options| std::sync::Mutex::new(node_frames::Budget::new(options.limits)));
    let mut retained = RetainedBlobs::default();
    let mut node_extents: Vec<Extent> = if frame_options.is_some() {
        write_schedule
            .iter()
            .map(|d| {
                d.index
                    .filter(|i| i.kind == ElementKind::Node)
                    .map(|i| (i.min_id, i.max_id))
            })
            .collect()
    } else {
        Vec::new()
    };
    let bboxes: Vec<_> = inside_bbox_ints
        .iter()
        .map(|b| (b.min_lat, b.max_lat, b.min_lon, b.max_lon))
        .collect();
    let node_admit = &node_admit;
    crate::scan::classify::parallel_project_phase(
        &shared_file,
        &node_schedule,
        None,
        || {
            (
                DenseNodeColumns::new(),
                vec![Vec::<i64>::new(); n],
                BatchBuilder::new(n),
                frame_options
                    .as_ref()
                    .map(|_| node_frames::MultiFrameLocal::new(n)),
            )
        },
        |position, buffer, (columns, scratch, builder, frames)| {
            let buffer = buffer.for_selection()?;
            let (block, later) = if observes {
                let (block, later) = buffer.classify_observing()?;
                (block, Some(later))
            } else {
                (buffer.classify()?, None)
            };
            let admit = node_admit[position].as_deref();
            block.decode_dense_columns(columns)?;
            // The node extent, wherever frames or the observation need it:
            // every record counted, deleted ones included.
            let tally = frames.is_some() || observes;
            let mut extent = if tally {
                node_frames::dense_extent(columns)
            } else {
                None
            };
            for v in scratch.iter_mut() {
                v.clear();
            }
            // Per-region occurrence hits: the same pairs the batch installs,
            // and the selection a speculative frame is built from.
            if all_bbox {
                classifier.collect_bbox_columns(columns, &bboxes, scratch);
            } else {
                for i in 0..columns.len() {
                    classifier.visit(columns.lats[i], columns.lons[i], admit, |region| {
                        scratch[region].push(columns.ids[i]);
                    });
                }
            }
            // Dense columns deliberately exclude plain Node messages.
            for located in block.plain_locations() {
                let (id, lat, lon) = located?;
                if tally {
                    widen(&mut extent, id);
                }
                classifier.visit(lat, lon, admit, |region| scratch[region].push(id));
            }
            // The bbox column kernels take no admission mask.
            for (region, ids) in scratch.iter().enumerate() {
                if !admits(admit, region) {
                    continue;
                }
                for &id in ids {
                    builder.push(id, region);
                }
            }
            let retained = extent.and_then(|(lo, hi)| {
                let eligible = match write_schedule[node_positions[position]].index {
                    // Indexed scheduling still uses the claimed range, so
                    // a local hit must select this write slot.
                    Some(claim) => lo >= claim.min_id && hi <= claim.max_id,
                    // A retained frame replaces the whole write slot. Mixed
                    // blobs still contribute their observed node extents.
                    None => {
                        !block.has_kind(ElementKind::Way) && !block.has_kind(ElementKind::Relation)
                    }
                };
                if !eligible {
                    return None;
                }
                node_frames::speculate_multi(
                    &buffer,
                    scratch,
                    admit,
                    frame_options.as_ref()?,
                    frame_budget.as_ref()?,
                    frames.as_mut()?,
                    &host.invocation.metrics().writer,
                )
                .map(|frames| RetainedBlob {
                    kind: ElementKind::Node,
                    extent: (lo, hi),
                    frames,
                })
            });
            let seen = later.map(|later| later.with_nodes(extent));
            Ok((builder.finish(), extent, retained, seen))
        },
        |seq, (batch, extent, frames, seen)| {
            spatial.install(batch);
            if let (Some(observing), Some(seen)) = (observing.as_mut(), seen) {
                observing.install(seq, seen);
            }
            if frame_options.is_some() {
                // Every classified blob's observed extent, eligible or not,
                // vetoes overlapping frames: a mixed blob can hold another
                // version of a framed ID.
                let pos = node_positions[seq];
                node_extents[pos] = extent;
                if let Some(frames) = frames {
                    retained.insert(write_schedule[pos].frame_offset, frames);
                }
            }
        },
        host,
    )?;
    drop(classifier);
    spatial.freeze();
    // Per way-schedule position: the blob holds ways and nothing else, so a
    // way frame may stand for its whole write slot. An indexed way blob's
    // enforced claim says the same; an observed one says it of its own.
    let mut ways_only = Vec::new();
    if let Some(observing) = observing {
        let routes = route_observed(&observing.finish()?, &mut write_slots)?;
        way_schedule = routes.ways;
        ways_only = routes.ways_only;
        relation_schedule = routes.relations;
    }
    // Observed extents, one per way and relation classify-schedule position.
    let mut way_extents: Vec<Extent> = vec![None; way_schedule.len()];
    // Each way blob's ID order, for the repeat sweep.
    let mut way_orders: Vec<WayOrder> = vec![WayOrder::default(); way_schedule.len()];
    let mut relation_extents: Vec<Extent> = vec![None; relation_schedule.len()];
    host.invocation.marker("MULTI_DEP_NODE_CLASSIFY_END");

    // --- Way classify: matched_way by ID, way_nodes per record ---
    //
    // A way blob's output is encoded in the same task, for a plan the node
    // frames serve too, for a blob known to hold nothing but ways: an indexed
    // one by its enforced claim, one without indexdata by what node classify
    // observed of it. A mixed blob can hold elements whose selection is not
    // known yet, so it is written from a read.
    host.invocation.marker("MULTI_DEP_WAY_CLASSIFY_START");
    let coords = crate::owned::WayCoords::of_input(&header);
    let region_framing = RegionFraming::new(outputs, compression, host);
    let way_framing = frame_options.as_ref().map(|_| WayFraming {
        framing: &region_framing,
        admission: crate::commands::prepared::Admission::new(
            crate::tunables::EXTRACT_WAY_FRAME_BYTES,
        ),
        coords,
        clean,
    });
    let mut way_frames: rustc_hash::FxHashMap<usize, Vec<RegionFrame>> =
        rustc_hash::FxHashMap::default();
    let mut matched_way = Membership::new(n);
    let mut way_nodes = Membership::new(n);
    {
        let way_framing = way_framing.as_ref();
        let way_schedule = &way_schedule;
        let ways_only = &ways_only;
        let spatial = &spatial;
        let all_regions = &all_regions;
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            way_schedule,
            None,
            || {
                (
                    WayMatcher::new(n, spatial, all_regions),
                    way_framing.map(|_| WayFrameLocal::new(n)),
                )
            },
            |position, buffer, (matcher, frames)| {
                let block = buffer.for_selection()?;
                let framing = way_framing.zip(frames.as_mut()).filter(|_| {
                    way_schedule[position].claim() == Some(ElementKind::Way)
                        || ways_only.get(position).copied().unwrap_or(false)
                });
                match framing {
                    Some((framing, local)) => framing.classify_block(&block, matcher, local),
                    None => Ok((matcher.classify_block(&block)?, None)),
                }
            },
            |seq, (matches, frames): (WayMatches, Option<Vec<RegionFrame>>)| {
                if let Some(frames) = frames {
                    way_frames.insert(seq, frames);
                }
                matched_way.install(matches.ways);
                way_nodes.install(matches.nodes);
                if let Some(slot) = way_extents.get_mut(seq) {
                    *slot = matches.extent;
                }
                if let Some(slot) = way_orders.get_mut(seq) {
                    *slot = matches.order;
                }
            },
            host,
        )?;
    }
    matched_way.freeze();
    if !way_frames.is_empty() {
        // Another record of a way may have matched where this one did not, and
        // the write pass writes every record of a matched way.
        let risky = repeat_risky(&way_orders, &way_extents);
        way_frames.retain(|&at, _| !risky[at]);
    }
    host.invocation.marker("MULTI_DEP_WAY_CLASSIFY_END");

    // --- Way repeats: the refs of every record of a matched way ID ---
    host.invocation.marker("MULTI_DEP_WAY_REPEAT_START");
    {
        let repeats =
            select_repeat_risky(&way_schedule, &way_extents, &way_orders, &[&matched_way])?;
        host.invocation
            .counter("extract_way_repeat_blobs", repeats.len());
        let spatial = &spatial;
        let matched_way = &matched_way;
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            &repeats,
            None,
            || {
                (
                    BatchBuilder::new(n),
                    vec![0u64; mw],
                    vec![0u64; mw],
                    vec![0u64; mw],
                )
            },
            |_, buffer, (nodes, way_mask, ref_mask, add)| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                for w in block.ways() {
                    if !matched_way.mask_into(w.id(), way_mask) {
                        continue;
                    }
                    for r in w.refs() {
                        spatial.mask_into(r, ref_mask);
                        if and_not(way_mask, ref_mask, add) {
                            nodes.push_mask(r, add);
                        }
                    }
                }
                Ok(nodes.finish())
            },
            |_seq, batch: PageBatch| way_nodes.install(batch),
            host,
        )?;
    }
    way_nodes.freeze();
    host.invocation.marker("MULTI_DEP_WAY_REPEAT_END");

    // --- Relation classify: direct masks, edges, smart extras ---
    //
    // Per-blob send: a worker-held accumulation of relation-driven members,
    // dispersed over the ID space, grows with the worker count (the
    // single-region phase's measured reason for the same shape).
    host.invocation.marker("MULTI_DEP_RELATION_CLASSIFY_START");
    let mut relations = RelationMasks::new(mw);
    let mut parent_edges: Vec<(i64, i64)> = Vec::new();
    let mut extra_way = Membership::new(n);
    let mut relation_nodes = Membership::new(n);
    {
        let spatial = &spatial;
        let matched_way = &matched_way;
        let way_nodes = &way_nodes;
        let all_regions = &all_regions;
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            &relation_schedule,
            None,
            || {
                (
                    BatchBuilder::new(n),
                    BatchBuilder::new(n),
                    vec![0u64; mw],
                    vec![0u64; mw],
                    vec![0u64; mw],
                )
            },
            |_, buffer, (extra_ways, extra_nodes, direct, member_mask, add)| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut ids: Vec<i64> = Vec::new();
                let mut masks: Vec<u64> = Vec::new();
                let mut edges: Vec<(i64, i64)> = Vec::new();
                // Every occurrence: the parent closure can include a
                // relation no record matched directly.
                let mut extent: Extent = None;
                for r in block.relations() {
                    widen(&mut extent, r.id());
                    push_parent_edges(&r, &mut edges);
                    direct.fill(0);
                    for member in matchable_members(r.members()) {
                        let hit = match member {
                            MatchableMember::Node(id) => spatial.or_into(id, direct),
                            MatchableMember::Way(id) => matched_way.or_into(id, direct),
                        };
                        if hit && direct.as_slice() == all_regions.as_slice() {
                            break;
                        }
                    }
                    if direct.iter().all(|&word| word == 0) {
                        continue;
                    }
                    ids.push(r.id());
                    masks.extend_from_slice(direct);
                    if !smart {
                        continue;
                    }
                    for member in completion_members(&r)? {
                        match member {
                            CompletionMember::Way(id) => {
                                // The extra-way exclusion, per region: a way
                                // matched in a region is written there as
                                // matched.
                                matched_way.mask_into(id, member_mask);
                                if and_not(direct, member_mask, add) {
                                    extra_ways.push_mask(id, add);
                                }
                            }
                            CompletionMember::Node(id) => {
                                spatial.mask_into(id, member_mask);
                                way_nodes.or_into(id, member_mask);
                                if and_not(direct, member_mask, add) {
                                    extra_nodes.push_mask(id, add);
                                }
                            }
                        }
                    }
                }
                Ok((
                    ids,
                    masks,
                    edges,
                    extra_ways.finish(),
                    extra_nodes.finish(),
                    extent,
                ))
            },
            |seq, (ids, masks, edges, ways, nodes, extent): RelationBlob| {
                for (id, mask) in ids.iter().zip(masks.chunks_exact(mw)) {
                    relations.or_direct(*id, mask);
                }
                parent_edges.extend(edges);
                extra_way.install(ways);
                relation_nodes.install(nodes);
                if let Some(slot) = relation_extents.get_mut(seq) {
                    *slot = extent;
                }
            },
            host,
        )?;
    }
    extra_way.freeze();
    host.invocation.marker("MULTI_DEP_RELATION_CLASSIFY_END");

    host.invocation.marker("MULTI_DEP_RELATION_PARENTS_START");
    let relation_members = relations.close_over_parents(parent_edges, n, host);
    host.invocation.marker("MULTI_DEP_RELATION_PARENTS_END");

    // --- Smart: the nodes of extra ways, from every occurrence ---
    if smart {
        host.invocation.marker("MULTI_DEP_EXTRA_WAY_SWEEP_START");
        // Only the way blobs whose observed extent may hold an extra way.
        let sweep = select_by_extent(&way_schedule, &way_extents, &[&extra_way])?;
        host.invocation
            .counter("multi_extract_extra_way_blobs", sweep.len());
        let spatial = &spatial;
        let way_nodes = &way_nodes;
        let extra_way = &extra_way;
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            &sweep,
            None,
            || {
                (
                    BatchBuilder::new(n),
                    vec![0u64; mw],
                    vec![0u64; mw],
                    vec![0u64; mw],
                )
            },
            |_, buffer, (nodes, way_mask, ref_mask, add)| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                for w in block.ways() {
                    if !extra_way.mask_into(w.id(), way_mask) {
                        continue;
                    }
                    for r in w.refs() {
                        spatial.mask_into(r, ref_mask);
                        way_nodes.or_into(r, ref_mask);
                        if and_not(way_mask, ref_mask, add) {
                            nodes.push_mask(r, add);
                        }
                    }
                }
                Ok(nodes.finish())
            },
            |_seq, batch: PageBatch| relation_nodes.install(batch),
            host,
        )?;
        host.invocation.marker("MULTI_DEP_EXTRA_WAY_SWEEP_END");
    }
    relation_nodes.freeze();
    drop(shared_file);

    if frame_options.is_some() {
        host.invocation
            .counter("multi_extract_node_frames_encoded_blobs", retained.len());
        node_frames::retain_isolated(&node_extents, &write_schedule, &mut retained);
        // The completion test is the union over every destination. A single
        // possible completion keeps the whole blob on the write pass.
        //
        // Isolation here tests other node blobs' observed extents where a
        // single extract tests their claims, so this may keep a frame whose
        // blob a destination's single rereads. The outcome is the same: a
        // frame exists only for a blob each destination's single classify
        // decoded (local spatial hit inside its bbox admission), so a
        // damaged body fails both runs there, and the frame holds the
        // occurrences that single's write would select.
        retained.retain(|_, f| {
            let (lo, hi) = f.extent;
            !way_nodes.may_hold(lo, hi) && !relation_nodes.may_hold(lo, hi)
        });
    }
    drop(node_extents);
    // A way blob some region's relations may add a way to is written from a
    // read: a way goes to its place among the matched ones.
    for (at, frames) in way_frames {
        if let Some(extent) = way_extents[at]
            && !any_may_hold(&[&extra_way], Some(extent))
        {
            retained.insert(
                way_schedule[at].frame_start(),
                RetainedBlob {
                    kind: ElementKind::Way,
                    extent,
                    frames,
                },
            );
        }
    }

    // --- Write pass ---
    host.invocation.marker("MULTI_DEP_WRITE_START");
    let (mut writers, framing) = open_region_writers(
        &header,
        regions,
        outputs,
        set_bounds,
        coords,
        compression,
        overrides,
        host,
    )?;
    let sets = WriteSets {
        spatial: &spatial,
        way_nodes: &way_nodes,
        relation_nodes: &relation_nodes,
        matched_way: &matched_way,
        extra_way: &extra_way,
        relations: &relation_members,
        mw,
        clean,
        coords,
        strategy: name,
    };
    let mut stats: Vec<ExtractStats> = (0..n).map(|_| empty_stats(name)).collect();
    let write_spans = write_slots
        .iter()
        .map(|slot| slot.span(&way_extents, &relation_extents))
        .collect::<Result<Vec<_>>>()?;
    let way_sets: [&dyn MayHold; 2] = [&matched_way, &extra_way];
    let (write_schedule, slot_admit) = cut_write_schedule(
        &write_schedule,
        &write_spans,
        [&spatial, &way_nodes, &relation_nodes],
        &way_sets,
        &relation_members,
        mw,
    )?;
    write_pass(
        input,
        &write_schedule,
        Some(&slot_admit),
        &sets,
        &framing,
        &mut writers,
        &mut stats,
        retained,
        host,
    )?;
    for (writer, output) in writers.iter_mut().zip(outputs.iter()) {
        let display_path = output.destination();
        writer
            .flush()
            .map_err(|e| e.context(format!("failed to flush {}", display_path.display())))?;
    }
    host.invocation.marker("MULTI_DEP_WRITE_END");

    host.invocation.counter("multi_extract_region_count", n);
    host.invocation
        .counter("multi_extract_node_blobs", node_schedule.len());
    host.invocation
        .counter("multi_extract_way_blobs", way_schedule.len());
    host.invocation
        .counter("multi_extract_relation_blobs", relation_schedule.len());
    host.invocation
        .counter("multi_extract_write_blobs", write_schedule.len());
    let sum = |field: fn(&ExtractStats) -> u64| stats.iter().map(field).sum::<u64>();
    host.invocation
        .counter("multi_extract_nodes_written", sum(|s| s.nodes_in_bbox));
    host.invocation
        .counter("multi_extract_nodes_from_ways", sum(|s| s.nodes_from_ways));
    host.invocation.counter(
        "multi_extract_nodes_from_relations",
        sum(|s| s.nodes_from_relations),
    );
    host.invocation
        .counter("multi_extract_ways_written", sum(|s| s.ways_written));
    host.invocation.counter(
        "multi_extract_ways_from_relations",
        sum(|s| s.ways_from_relations),
    );
    host.invocation.counter(
        "multi_extract_relations_written",
        sum(|s| s.relations_written),
    );
    host.invocation.marker("MULTI_DEP_EXTRACT_END");
    Ok(stats)
}

/// The regions that may take records from one write slot, `None` for every
/// region. The slot is read once whatever it names; the mask only bars the
/// other regions from its records.
type SlotAdmit = Option<Box<[u64]>>;

/// The write schedule entries (frame order kept) a region's single extract
/// reads, each with the regions whose single extract reads it (`None` for
/// every region): what `common::select_write_schedule` keeps for one region, per
/// region. An indexed node blob is read for the regions holding a selected
/// node ID in its claimed range, by an exact range query, and only those
/// regions take any occurrence from it, of whatever kind (the write pass
/// applies the mask to every decoded element), so a range that understates,
/// or a blob whose body is not the kind it claims, reaches a region only as
/// that region's single extract would read it. Way and relation extents are
/// observed over every occurrence, so a region selecting an occurrence there
/// has its own reason to read the blob and the union test suffices. A blob
/// without indexdata is read, for every region, when any of the extents node
/// classify observed of its kinds may hold a member of that kind's sets.
fn cut_write_schedule(
    schedule: &[BlobDesc],
    spans: &[WriteSpan],
    nodes: [&Membership; 3],
    ways: &[&dyn MayHold],
    relations: &Membership,
    mw: usize,
) -> Result<(Vec<BlobDesc>, Vec<SlotAdmit>)> {
    if spans.len() != schedule.len() {
        return Err(crate::error::Error::internal(
            "extract: write spans do not match the write schedule entry for entry",
        ));
    }
    let mut kept = Vec::new();
    let mut admit = Vec::new();
    for (d, span) in schedule.iter().zip(spans) {
        let slot = match *span {
            WriteSpan::Nodes(None) => continue,
            WriteSpan::Nodes(Some((lo, hi))) => {
                let mut mask = vec![0u64; mw];
                let mut any = false;
                for set in nodes {
                    any |= set.or_regions_in(lo, hi, &mut mask);
                }
                if !any {
                    continue;
                }
                Some(mask.into_boxed_slice())
            }
            WriteSpan::Ways(e) if !any_may_hold(ways, e) => continue,
            WriteSpan::Relations(e) if !any_may_hold(&[relations], e) => continue,
            // A node-only region mask would be applied to the blob's ways
            // and relations too, so an observed blob is read for every
            // region when any of its kinds may hold a member of any region's
            // sets, and the write pass's per-ID masks decide.
            WriteSpan::Observed(seen) => {
                let [spatial, way_nodes, relation_nodes] = nodes;
                let node_sets: [&dyn MayHold; 3] = [spatial, way_nodes, relation_nodes];
                if !WriteSpan::observed_may_hold(&seen, &node_sets, ways, &[relations]) {
                    continue;
                }
                None
            }
            WriteSpan::Ways(_) | WriteSpan::Relations(_) => None,
        };
        kept.push(*d);
        admit.push(slot);
    }
    Ok((kept, admit))
}

/// One relation blob's classify output: directly matched relation IDs,
/// their masks (`mask_words` each, in ID order), the blob's parent edges,
/// smart's extra-way and relation-node pages, and the blob's observed
/// relation extent.
type RelationBlob = (
    Vec<i64>,
    Vec<u64>,
    Vec<(i64, i64)>,
    PageBatch,
    PageBatch,
    Extent,
);

// ---------------------------------------------------------------------------
// Relation masks and the parent closure
// ---------------------------------------------------------------------------

/// Relation masks by ID while relations are classified and closed: mutable,
/// unlike a [`Membership`], because the closure adds bits to relations
/// already present. Holds only relations with a nonzero mask.
struct RelationMasks {
    mw: usize,
    index: rustc_hash::FxHashMap<i64, usize>,
    masks: Vec<u64>,
    /// Relations directly matched in some region (the closure's seeds).
    direct: usize,
}

impl RelationMasks {
    fn new(mw: usize) -> Self {
        Self {
            mw,
            index: rustc_hash::FxHashMap::default(),
            masks: Vec::new(),
            direct: 0,
        }
    }

    /// OR `mask` into `id`'s mask, inserting it when absent. Returns
    /// whether any bit was gained and whether `id` was new.
    fn or(&mut self, id: i64, mask: &[u64]) -> (bool, bool) {
        let mw = self.mw;
        let next = self.index.len();
        let at = *self.index.entry(id).or_insert(next);
        let new = at == next;
        if new {
            self.masks.resize(self.masks.len() + mw, 0);
        }
        let mut gained = false;
        for (slot, &bit) in self.masks[at * mw..(at + 1) * mw].iter_mut().zip(mask) {
            gained |= bit & !*slot != 0;
            *slot |= bit;
        }
        (gained, new)
    }

    /// A directly matched record's mask, ORed by ID (several versions of a
    /// relation share their regions).
    fn or_direct(&mut self, id: i64, mask: &[u64]) {
        let (_, new) = self.or(id, mask);
        if new {
            self.direct += 1;
        }
    }

    /// Add every parent of an included relation, recursively, region by
    /// region: osmium's `add_relation_parents` per region, the rule
    /// `smart::add_parent_relations` applies to one region. A parent gains
    /// its child's bits; on any gain it is walked again, so a parent
    /// already included in one region still carries a new region to its
    /// own parents. Self-membership and cycles end because a relation is
    /// only revisited on a gain, and a cycle no seed reaches adds nothing.
    /// Returns the closed masks as a [`Membership`].
    fn close_over_parents(
        mut self,
        mut edges: Vec<(i64, i64)>,
        n: usize,
        host: &crate::host::Entered<'_>,
    ) -> Membership {
        host.invocation
            .counter("extract_relation_parent_edges", edges.len());
        edges.sort_unstable();
        edges.dedup();
        let mw = self.mw;
        let mut work: Vec<i64> = self.index.keys().copied().collect();
        let mut child_mask = vec![0u64; mw];
        let mut added: u64 = 0;
        while let Some(child) = work.pop() {
            let Some(&at) = self.index.get(&child) else {
                continue;
            };
            child_mask.copy_from_slice(&self.masks[at * mw..(at + 1) * mw]);
            let start = edges.partition_point(|&(c, _)| c < child);
            for &(c, parent) in &edges[start..] {
                if c != child {
                    break;
                }
                let (gained, new) = self.or(parent, &child_mask);
                if new {
                    added += 1;
                }
                if gained {
                    work.push(parent);
                }
            }
        }
        host.invocation
            .counter("extract_relations_from_parents", added);
        host.invocation
            .counter("multi_extract_relations_direct", self.direct);

        let mut builder = BatchBuilder::new(n);
        for (&id, &at) in &self.index {
            builder.push_mask(id, &self.masks[at * mw..(at + 1) * mw]);
        }
        drop(self);
        let mut members = Membership::new(n);
        members.install(builder.finish());
        members.freeze();
        members
    }
}

// ---------------------------------------------------------------------------
// Write pass
// ---------------------------------------------------------------------------

/// The final masks the write pass reads, shared across the workers. Simple
/// passes empty `way_nodes`, `relation_nodes` and `extra_way` sets and its
/// direct relation masks as `relations`.
pub(super) struct WriteSets<'a> {
    pub(super) spatial: &'a Membership,
    pub(super) way_nodes: &'a Membership,
    pub(super) relation_nodes: &'a Membership,
    pub(super) matched_way: &'a Membership,
    pub(super) extra_way: &'a Membership,
    pub(super) relations: &'a Membership,
    pub(super) mw: usize,
    pub(super) clean: &'a crate::cat::CleanAttrs,
    pub(super) coords: crate::owned::WayCoords,
    pub(super) strategy: &'static str,
}

/// One write worker's thread-local state.
struct WriteLocal {
    read_buf: crate::read::read_buf::ReadBuf,
    bbs: Vec<BlockBuilder>,
    output: Vec<Vec<OwnedBlock>>,
    pool: std::sync::Arc<crate::blob::DecompressPool>,
    st_scratch: Vec<(u32, u32)>,
    gr_scratch: Vec<(u32, u32)>,
    way: crate::owned::WayScratch,
    /// Three masks: two per-set lookups and their union.
    masks: [Vec<u64>; 3],
}

/// One write task's output: each region's framed blobs and its stats.
///
/// In the 32-strip Germany complete-ways run on bygg, completed results
/// held at most 23 MB across producers and the consumer. The task gate and
/// result sends never stalled. In the later five-strip run, tail packing
/// on destination queues preserved frame reuse and added 584 ms of
/// output-credit waits to the warm write pass. See
/// reference/performance/extract.md. Sharing only compressed frames has a
/// small budget: identical framing in the fused Denmark run represented
/// about 10 ms of wall at measured concurrency. Reprice reuse when it
/// also avoids reconstruction.
type RegionWrite = (Vec<Vec<Vec<u8>>>, Vec<ExtractStats>);

struct WriteConsumer<'a> {
    interleaved: crate::ordered_pool::Interleaved<'a>,
    schedule: &'a [BlobDesc],
    retained: RetainedBlobs,
    cancel: &'a crate::host::Recorder,
    writers: &'a mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &'a mut [ExtractStats],
}

impl WriteConsumer<'_> {
    fn emit_retained(&mut self, positions: std::ops::Range<usize>) -> Result<()> {
        for position in positions {
            self.cancel.check()?;
            let retained = self
                .retained
                .remove(&self.schedule[position].frame_offset)
                .ok_or_else(|| {
                    crate::Error::internal(
                        "multi-extract: missing retained output for a write position",
                    )
                })?;
            for RegionFrame {
                region,
                elements,
                bytes,
            } in retained.frames
            {
                self.writers[region].write_raw_owned(bytes)?;
                let stats = &mut self.stats[region];
                match retained.kind {
                    ElementKind::Node => stats.nodes_in_bbox += elements,
                    ElementKind::Way => stats.ways_written += elements,
                    ElementKind::Relation => {
                        return Err(crate::Error::internal(
                            "multi-extract: relation output was retained",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl crate::ordered_pool::OrderedConsumer<RegionWrite> for WriteConsumer<'_> {
    fn before_item(&mut self, task: usize) -> Result<()> {
        let positions = self.interleaved.before(task);
        self.emit_retained(positions)
    }

    fn consume(&mut self, _: usize, (frames, counts): RegionWrite) -> Result<()> {
        for (i, (frames, count)) in frames.into_iter().zip(&counts).enumerate() {
            super::common::merge_extract_stats(&mut self.stats[i], count);
            for frame in frames {
                self.writers[i].write_raw_owned(frame)?;
            }
        }
        Ok(())
    }
}

/// In schedule order, interleave retained node and way output with the decoded
/// blobs. Each decoded element is written to every region in its final
/// selection mask. Pool workers frame the rebuilt blocks.
///
/// `node_admit`, when given, holds one entry per schedule position: the
/// regions an occurrence of any kind in that blob may be written to (`None`
/// for every region), so a region never writes an occurrence from a blob
/// its single extract does not read. Simple admits a node blob by bbox
/// (`node_blob_regions`); the dependency strategies by claimed ID range
/// (`cut_write_schedule`). The test runs in the selector, so an occurrence
/// no admitted region takes is not validated either.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn write_pass(
    input: &PinnedInput,
    schedule: &[BlobDesc],
    node_admit: Option<&[Option<Box<[u64]>>]>,
    sets: &WriteSets<'_>,
    framing: &RegionFraming<'_>,
    writers: &mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &mut [ExtractStats],
    retained: RetainedBlobs,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    if schedule.is_empty() && retained.is_empty() {
        return host.invocation.check();
    }
    let n = writers.len();
    let file = input.open()?;
    let file = &file;
    let source: std::sync::Arc<std::path::Path> = std::sync::Arc::from(input.path());
    let source = &source;
    let decode_threads = crate::host::sized_workers(
        &*host.resources,
        crate::tunables::DECODE_WORKERS_RESERVED,
        crate::tunables::DECODE_WORKERS_MIN,
        crate::tunables::DECODE_WORKERS_FALLBACK,
    );
    let way_blobs = retained
        .values()
        .filter(|blob| blob.kind == ElementKind::Way)
        .count();
    let decode_at = crate::ordered_pool::DecodeSchedule::from_items(schedule, |d| {
        !retained.contains_key(&d.frame_offset)
    });
    let mut consumer = WriteConsumer {
        interleaved: crate::ordered_pool::Interleaved::new(&decode_at),
        schedule,
        retained,
        cancel: &host.invocation,
        writers,
        stats,
    };
    let mut workers = vec![(); decode_threads];
    crate::ordered_pool::run_ordered(
        decode_at.decode_count(),
        &mut workers,
        crate::ordered_pool::PoolConfig {
            window: crate::ordered_pool::default_window(decode_threads),
            cancel: &host.invocation,
            waits: crate::ordered_pool::Waits::default(),
        },
        |_| WriteLocal {
            read_buf: crate::read::read_buf::ReadBuf::default(),
            bbs: (0..n).map(|_| BlockBuilder::new()).collect(),
            output: (0..n).map(|_| Vec::new()).collect(),
            pool: crate::blob::DecompressPool::new(&host.invocation),
            st_scratch: Vec::new(),
            gr_scratch: Vec::new(),
            way: crate::owned::WayScratch::default(),
            masks: [
                vec![0u64; sets.mw],
                vec![0u64; sets.mw],
                vec![0u64; sets.mw],
            ],
        },
        |(), local: &mut WriteLocal, task| {
            let position = decode_at.position(task);
            let d = &schedule[position];
            let admit = node_admit.and_then(|admit| admit[position].as_deref());
            let result = (|| -> Result<RegionWrite> {
                let raw = local.read_buf.read_exact_at(file, d.offset, d.size)?;
                let mut buf = crate::blob::pool_get(Some(&local.pool), 0);
                crate::blob::decompress_blob_raw_into(raw, &mut buf)?;
                let block = BlockBuffer::new(
                    buf,
                    Some(&local.pool),
                    &mut local.st_scratch,
                    &mut local.gr_scratch,
                    None,
                )
                .for_selection()?;
                for v in &mut local.output {
                    v.clear();
                }
                let counts = write_block(&block, sets, admit, local)?;
                let mut frames = Vec::with_capacity(n);
                for i in 0..n {
                    flush_local(&mut local.bbs[i], &mut local.output[i])?;
                    frames.push(framing.frame_region(i, local.output[i].drain(..))?);
                }
                Ok((frames, counts))
            })()
            // Cold: only a failure builds the location.
            .map_err(|e| {
                e.locate(crate::error::Location::new(
                    Some(source),
                    None,
                    Some(crate::ByteOffset(d.frame_offset)),
                ))
            });
            // The read buffer follows its retention limit (read/read_buf.rs).
            local.read_buf.release_outlier(&host.invocation);
            result
        },
        &mut consumer,
    )?;
    let positions = consumer.interleaved.rest();
    consumer.emit_retained(positions)?;
    if !consumer.retained.is_empty() {
        return Err(crate::Error::internal(
            "multi-extract: retained output was absent from the write schedule",
        ));
    }
    host.invocation.counter(
        "multi_extract_node_frames_reused_blobs",
        decode_at.passthrough_count() - way_blobs,
    );
    host.invocation
        .counter("multi_extract_way_frames_reused_blobs", way_blobs);
    Ok(())
}

/// Write one decoded block's selected elements to each region's builder,
/// returning each region's counts.
#[allow(clippy::too_many_lines)]
fn write_block(
    block: &SelectionBlock,
    sets: &WriteSets<'_>,
    node_admit: Option<&[u64]>,
    local: &mut WriteLocal,
) -> crate::Result<Vec<ExtractStats>> {
    let n = local.bbs.len();
    let mut counts: Vec<ExtractStats> = (0..n).map(|_| empty_stats(sets.strategy)).collect();
    let mut members_buf: Vec<MemberData<'_>> = Vec::new();
    let WriteLocal {
        bbs,
        output,
        way,
        masks,
        ..
    } = local;
    let masks = std::cell::RefCell::new(masks);
    let clean = sets.clean;

    let count_node = |counts: &mut [ExtractStats], i: usize, spatial: &[u64], from_way: &[u64]| {
        if has(spatial, i) {
            counts[i].nodes_in_bbox += 1;
        } else if has(from_way, i) {
            counts[i].nodes_from_ways += 1;
        } else {
            counts[i].nodes_from_relations += 1;
        }
    };

    let selected = |kind, id| {
        let mut masks = masks.borrow_mut();
        let [first, second, union] = &mut **masks;
        match kind {
            ElementKind::Node => {
                let a = sets.spatial.mask_into(id, first);
                let b = sets.way_nodes.mask_into(id, second);
                let c = sets.relation_nodes.mask_into(id, union);
                for ((u, &s), &w) in union.iter_mut().zip(first.iter()).zip(second.iter()) {
                    *u |= s | w;
                }
                (a || b || c) && restrict(union, node_admit)
            }
            ElementKind::Way => {
                let matched = sets.matched_way.mask_into(id, first);
                let extra = sets.extra_way.mask_into(id, second);
                for ((u, &m), &x) in union.iter_mut().zip(first.iter()).zip(second.iter()) {
                    *u = m | x;
                }
                (matched || extra) && restrict(union, node_admit)
            }
            ElementKind::Relation => {
                sets.relations.mask_into(id, union) && restrict(union, node_admit)
            }
        }
    };
    block.visit_retained(selected, |element| {
        let masks = masks.borrow();
        let [first, second, union] = &**masks;
        match &element {
            Element::DenseNode(dn) => {
                let id = dn.id();
                let (lat, lon) = super::common::dense_coords(dn)?;
                let meta = clean_metadata(dense_node_metadata(dn)?, clean);
                for i in regions_of(union) {
                    ensure_node_capacity_local(&mut bbs[i], &mut output[i])?;
                    bbs[i].add_node_dense(id, lat, lon, dn.tags(), meta.as_ref());
                    count_node(&mut counts, i, first, second);
                }
            }
            Element::Node(nd) => {
                let id = nd.id();
                let (lat, lon) = super::common::plain_coords(nd)?;
                let meta = clean_partial_metadata(
                    element_metadata(ElementKind::Node, id, &nd.info())?,
                    clean,
                );
                for i in regions_of(union) {
                    ensure_node_capacity_local(&mut bbs[i], &mut output[i])?;
                    bbs[i].add_node_partial(id, lat, lon, nd.tags(), meta.as_ref());
                    count_node(&mut counts, i, first, second);
                }
            }
            Element::Way(w) => {
                add_way(w, union, sets.coords, clean, way, bbs, output)?;
                for i in regions_of(union) {
                    if has(first, i) {
                        counts[i].ways_written += 1;
                    } else {
                        counts[i].ways_from_relations += 1;
                    }
                }
            }
            Element::Relation(r) => {
                let id = r.id();
                r.members_into(&mut members_buf)?;
                let meta = clean_partial_metadata(
                    element_metadata(ElementKind::Relation, id, &r.info())?,
                    clean,
                );
                for i in regions_of(union) {
                    ensure_relation_capacity_local(&mut bbs[i], &mut output[i])?;
                    bbs[i].add_relation_partial(id, r.tags(), &members_buf, meta.as_ref());
                    counts[i].relations_written += 1;
                }
            }
        }
        Ok(())
    })?;
    Ok(counts)
}
