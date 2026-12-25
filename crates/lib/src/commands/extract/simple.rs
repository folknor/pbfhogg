//! Simple extraction strategy: one phase per kind for sorted inputs (fused to
//! one decode per blob where the ID ranges allow), classify-then-write
//! fallback for unsorted.

use crate::ElementKind;
use crate::commands::clean::CleanAttrs;
use crate::read::columnar::DenseNodeColumns;
use crate::read::input::PinnedInput;
use crate::write::{OutputBackend, WriteOptions};
use crate::writer::PbfWriter;

use super::super::Result;
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{flush_local, writer_from_header};
use crate::idset::IdSet;

use super::common::{
    BboxInt, BlobDesc, ExtractPass2IdSets, KindExtents, Passthrough,
    build_blob_schedule_with_passthrough, dense_only_payload, extract_block_pass2, pread_execute,
    pread_write_pass_with_schedule, relation_has_matched_member, spatial_blob_filter,
    visit_node_coordinates, warn_passthrough_demotions,
};
use super::fused::Planned;
use super::{ExtractStats, Region};

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_simple(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    region: &Region,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    frame_limits: Option<super::node_frames::Limits>,
    host: &crate::host::Entered<'_>,
) -> Result<ExtractStats> {
    // Check if input is sorted - if so, classify + write in a single file pass.
    // We need a quick header check without keeping the reader open. Use BlobReader
    // to read just the first blob (header).
    let is_sorted = crate::BlobReader::open_in(input, write.direct_reads, host)?
        .leading_header()?
        .to_headerblock()?
        .is_sorted();

    if is_sorted {
        return extract_simple_single_pass(
            input,
            output,
            region,
            set_bounds,
            clean,
            write,
            overrides,
            frame_limits,
            host,
        );
    }

    extract_simple_two_pass(
        input, output, region, set_bounds, clean, write, overrides, host,
    )
}

// Unsorted fallback: classify every kind, then one write pass in file order.
//
// The sorted route writes kind by kind, so on a file whose blobs are not in
// kind order it would reorder the output; this route classifies in kind
// order and writes in the input's order. The classify phases run in kind
// order over one header walk's schedules: matching a way needs
// `bbox_node_ids` complete, and matching a relation needs `matched_way_ids`
// complete, which the phase order supplies whatever order the blobs are
// stored in. A single file-order sweep only supplies it on a sorted file;
// under one, a way whose blob came before its bbox nodes' blob never
// matched and was silently absent from the output.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn extract_simple_two_pass(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    region: &Region,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<ExtractStats> {
    let WriteOptions {
        compression,
        backend,
        direct_reads: direct_io,
        ..
    } = *write;
    host.invocation.marker("SIMPLE_UNSORTED_PASS1_START");
    let mut stats = ExtractStats {
        nodes_in_bbox: 0,
        nodes_from_ways: 0,
        nodes_from_relations: 0,
        ways_written: 0,
        ways_from_relations: 0,
        relations_written: 0,
        strategy: "simple",
    };

    let mut bbox_node_ids = IdSet::new();
    let mut matched_way_ids = IdSet::new();
    let mut matched_relation_ids = IdSet::new();

    let bbox_int = BboxInt::from_bbox(region.bbox());
    let exact_bbox = BboxInt::inside_bbox(region.bbox());
    let spatial_filter = spatial_blob_filter(&bbox_int);

    let full_schedule = build_blob_schedule_with_passthrough(input, None, host)?;
    // The walk refuses a partially indexed file, so one blob without
    // indexdata means none has any.
    let unindexed = full_schedule.iter().any(|d| d.index.is_none());
    // An indexed blob is classified only in its claimed kind's phase, where
    // the projection checks that claim against the payload; a node blob is
    // skipped on its indexdata bbox without a decode
    // (reference/indexdata-trust.md). Every admitted indexed blob still
    // reaches its own phase, so the claim is checked before the write pass
    // relies on it. An unindexed file's node classify decodes every blob and
    // observes each one's extent of every kind it holds (and gives its empty
    // dense messages the write pass's checks, since the write below may skip
    // the blob); the way and relation classify read only the blobs holding
    // their kind.
    let admitted = |d: &BlobDesc, kind: ElementKind| match (d.kind, d.index) {
        (None, _) => true,
        (Some(claimed), Some(idx)) => claimed == kind && spatial_filter.wants_index(&idx),
        (Some(claimed), None) => claimed == kind,
    };
    let mut observing =
        unindexed.then(|| crate::scan::classify::Observing::new(full_schedule.clone()));
    let classify_input = crate::read::input::InputFile::open(input)?;

    // Each phase skips a block holding none of its kind by the exact kind
    // set block validation recorded, after `classify` has checked the
    // block's kind claim. The coarse block type label names a group by its
    // first field, so an empty dense message in front of ways labels a way
    // block as nodes and a ways-first group can carry relations, and a
    // phase skipping on the label lost those matches.
    host.invocation
        .marker("SIMPLE_UNSORTED_NODE_CLASSIFY_START");
    // On an unindexed file this schedule is every blob in file order, the
    // entries `observing` was made of, so a position is an entry's.
    let node_descs: Vec<&BlobDesc> = full_schedule
        .iter()
        .filter(|d| admitted(d, ElementKind::Node))
        .collect();
    crate::scan::classify::parallel_project_phase(
        &classify_input,
        &scheduled(&node_descs)?,
        None,
        DenseNodeColumns::new,
        |_, buffer, columns| {
            let buffer = buffer.for_selection()?;
            let (block, later) = if unindexed {
                let (block, later) = buffer.classify_observing()?;
                (block, Some(later))
            } else {
                (buffer.classify()?, None)
            };
            let mut matching = Vec::new();
            let mut nodes = None;
            if block.has_kind(ElementKind::Node) {
                visit_node_coordinates(&block, columns, |id, lat, lon| {
                    crate::scan::classify::widen(&mut nodes, id);
                    if region.contains_decimicro(&exact_bbox, lat, lon) {
                        matching.push(id);
                    }
                })?;
            }
            Ok((matching, later.map(|later| later.with_nodes(nodes))))
        },
        |position, (ids, seen): (Vec<i64>, Option<KindExtents>)| {
            for id in ids {
                bbox_node_ids.insert(id);
            }
            if let (Some(observing), Some(seen)) = (observing.as_mut(), seen) {
                observing.install(position, seen);
            }
        },
        host,
    )?;
    let observed = observing
        .map(crate::scan::classify::Observing::finish)
        .transpose()?;
    let schedule_of = |kind: ElementKind| match &observed {
        Some(observed) => scheduled(&observed.holding(kind, false).iter().collect::<Vec<_>>()),
        None => scheduled(
            &full_schedule
                .iter()
                .filter(|d| admitted(d, kind))
                .collect::<Vec<_>>(),
        ),
    };
    host.invocation.marker("SIMPLE_UNSORTED_NODE_CLASSIFY_END");

    host.invocation.marker("SIMPLE_UNSORTED_WAY_CLASSIFY_START");
    {
        let nodes = &bbox_node_ids;
        crate::scan::classify::parallel_project_phase(
            &classify_input,
            &schedule_of(ElementKind::Way)?,
            None,
            || (),
            |_, buffer, ()| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut matching = Vec::new();
                if block.has_kind(ElementKind::Way) {
                    for way in block.ways() {
                        if way.refs().any(|id| nodes.get(id)) {
                            matching.push(way.id());
                        }
                    }
                }
                Ok(matching)
            },
            |_, ids: Vec<i64>| {
                for id in ids {
                    matched_way_ids.insert(id);
                }
            },
            host,
        )?;
    }
    host.invocation.marker("SIMPLE_UNSORTED_WAY_CLASSIFY_END");

    host.invocation
        .marker("SIMPLE_UNSORTED_RELATION_CLASSIFY_START");
    {
        let (nodes, ways) = (&bbox_node_ids, &matched_way_ids);
        crate::scan::classify::parallel_project_phase(
            &classify_input,
            &schedule_of(ElementKind::Relation)?,
            None,
            || (),
            |_, buffer, ()| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut matching = Vec::new();
                if block.has_kind(ElementKind::Relation) {
                    for relation in block.relations() {
                        if relation_has_matched_member(relation.members(), nodes, ways) {
                            matching.push(relation.id());
                        }
                    }
                }
                Ok(matching)
            },
            |_, ids: Vec<i64>| {
                for id in ids {
                    matched_relation_ids.insert(id);
                }
            },
            host,
        )?;
    }
    host.invocation
        .marker("SIMPLE_UNSORTED_RELATION_CLASSIFY_END");
    drop(classify_input);
    host.invocation.marker("SIMPLE_UNSORTED_PASS1_END");

    host.invocation.marker("SIMPLE_UNSORTED_PASS2_START");
    let outside_way_node_ids = IdSet::new();

    let mut header_reader = crate::blob::BlobReader::open_in(input, direct_io, host)?;
    let header_blob = header_reader.leading_header()?;
    let source = header_reader.source().cloned();
    let header = header_blob
        .to_headerblock()
        .map_err(|e| header_blob.locate_error(source.as_ref(), e))?;
    drop(header_reader);
    let coords = crate::owned::WayCoords::of_input(&header);
    let bbox = region.bbox();
    let mut writer = writer_from_header(
        output,
        compression,
        &header,
        &super::output_facts(set_bounds, bbox, coords),
        overrides,
        backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    let ids = ExtractPass2IdSets {
        bbox_node_ids: &bbox_node_ids,
        outside_way_node_ids: &outside_way_node_ids,
        matched_way_ids: &matched_way_ids,
        matched_relation_ids: &matched_relation_ids,
    };

    // Two skips need no decode:
    // - a node blob whose indexdata bbox misses the region, the same test
    //   pass 1 skipped it on, so nothing in it was selected (and, as on the
    //   sorted route, a duplicate ID's occurrence there is not written);
    // - an indexed blob whose claimed kind has an empty selection set. Pass
    //   1 decoded every admitted indexed blob in its claimed kind's phase
    //   and refused a foreign kind there, so the claim is already checked.
    //   Node output reads only `bbox_node_ids` here, since
    //   `outside_way_node_ids` is empty on this route.
    // An unindexed blob is written, in its file-order place, when one of its
    // observed kind extents may hold a member of that kind's final selection
    // (membership, not the blob's own matches, so an occurrence another
    // occurrence selected is written). A blob written for none would select
    // nothing and be checked only as its node classify already checked it,
    // empty dense messages included.
    let empty_for = |kind: ElementKind| match kind {
        ElementKind::Node => bbox_node_ids.is_empty(),
        ElementKind::Way => matched_way_ids.is_empty(),
        ElementKind::Relation => matched_relation_ids.is_empty(),
    };
    let selection_of = |kind: ElementKind| match kind {
        ElementKind::Node => &bbox_node_ids,
        ElementKind::Way => &matched_way_ids,
        ElementKind::Relation => &matched_relation_ids,
    };
    let write_schedule: Vec<BlobDesc> = match &observed {
        Some(observed) => observed
            .iter()
            .filter(|(_, seen)| {
                [ElementKind::Node, ElementKind::Way, ElementKind::Relation]
                    .into_iter()
                    .any(|kind| {
                        seen.of(kind)
                            .is_some_and(|(lo, hi)| selection_of(kind).any_in_numeric_range(lo, hi))
                    })
            })
            .map(|(d, _)| *d)
            .collect(),
        None => full_schedule
            .iter()
            .filter(|d| {
                d.kind
                    .is_some_and(|kind| admitted(d, kind) && !empty_for(kind))
            })
            .copied()
            .collect(),
    };
    pread_write_pass_with_schedule(
        input,
        &write_schedule,
        None,
        &mut writer,
        &mut stats,
        |block, bb, output_blocks| {
            extract_block_pass2(block, &ids, clean, coords, None, bb, output_blocks)
        },
        host,
    )?;
    host.invocation.marker("SIMPLE_UNSORTED_PASS2_END");
    Ok(stats)
}

/// Sorted simple extract: one header-only schedule walk, then one phase per
/// kind (nodes, ways, relations), each kind's ID set frozen before the next
/// kind reads it.
///
/// A kind whose blobs all carry indexdata ID ranges runs fused
/// (`fused::fused_pass`): each blob is read, decompressed and decoded once,
/// selected and framed on its worker, blobs whose ranges overlap (a history
/// file's versions straddling a blob cut) read together as one component.
/// On a file without indexdata the node kind classifies every blob,
/// observing each one's ID extent of every kind (`simple_nodes_observed`),
/// and the way and relation kinds are planned by those extents instead.
/// A kind the planner refuses (an overlap that skips a blob, too long a run)
/// runs a classify pool that fills the kind's ID set, then a write pool that
/// rereads and writes by it.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn extract_simple_single_pass(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    region: &Region,
    set_bounds: bool,
    clean: &CleanAttrs,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    frame_limits: Option<super::node_frames::Limits>,
    host: &crate::host::Entered<'_>,
) -> Result<ExtractStats> {
    let WriteOptions {
        compression,
        backend,
        direct_reads: direct_io,
        ..
    } = *write;
    host.invocation.marker("EXTRACT_SCAN_START");
    let mut stats = ExtractStats {
        nodes_in_bbox: 0,
        nodes_from_ways: 0,
        nodes_from_relations: 0,
        ways_written: 0,
        ways_from_relations: 0,
        relations_written: 0,
        strategy: "simple",
    };

    let bbox_int = BboxInt::from_bbox(region.bbox());
    let spatial_filter = spatial_blob_filter(&bbox_int);

    // Build schedule once, partition by element type.
    // Tag node blobs for raw passthrough if bbox region + no clean.
    let exact_bbox = BboxInt::inside_bbox(region.bbox());
    let passthrough_bbox = if matches!(region, Region::Bbox(_)) && !clean.any() {
        let inside = &exact_bbox;
        Some(crate::BlobBbox::new(
            inside.min_lat,
            inside.max_lat,
            inside.min_lon,
            inside.max_lon,
        ))
    } else {
        None
    };
    let full_schedule =
        build_blob_schedule_with_passthrough(input, passthrough_bbox.as_ref(), host)?;
    // The walk refuses a partially indexed file, so one blob without
    // indexdata means none has any. No blob's kind is then known before it
    // is decoded: the node phase decodes every blob and observes the kinds
    // each holds and their ID extents, and the way and relation phases read
    // and plan by what it saw (`simple_nodes_observed`). Simple extract
    // accepts unindexed input without `--force`, so this is an ordinary run.
    let unindexed = full_schedule.iter().any(|d| d.index.is_none());
    // An indexed file's schedules split on the indexdata kind, and node
    // blobs are dropped on the indexdata bbox, both claims never decoded to
    // check: a blob whose bbox understates its nodes is skipped unread.
    // Deliberate: claims are believed, not verified
    // (reference/indexdata-trust.md); `check --index` is the verifier.
    let node_schedule: Vec<&BlobDesc> = full_schedule
        .iter()
        .filter(|d| {
            d.kind == Some(crate::ElementKind::Node)
                && match (&spatial_filter.node_bbox, &d.bbox) {
                    // Skip node blobs outside the extract region.
                    (Some(filter_bbox), Some(bb)) => filter_bbox.intersects(bb),
                    // No bbox in indexdata, or no spatial filter: include.
                    _ => true,
                }
        })
        .collect();

    // Open writer.
    let mut header_reader = crate::blob::BlobReader::open_in(input, direct_io, host)?;
    let header_blob = header_reader.leading_header()?;
    let header = header_blob.to_headerblock()?;
    drop(header_reader);
    let coords = crate::owned::WayCoords::of_input(&header);
    let bbox = region.bbox();
    let mut writer = writer_from_header(
        output,
        compression,
        &header,
        &super::output_facts(set_bounds, bbox, coords),
        overrides,
        backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    let mut bbox_node_ids = IdSet::new();
    let mut matched_way_ids = IdSet::new();

    // Each kind runs fused (one decode per blob, selecting and framing on
    // the worker) when its schedule's ID ranges plan every ID's occurrences
    // into one component task; otherwise classify, then write (see `fused`).
    let planned_nodes: Vec<Planned<'_>> = node_schedule.iter().map(|d| (*d, None)).collect();
    let observed = if unindexed {
        Some(simple_nodes_observed(
            input,
            full_schedule.clone(),
            region,
            &exact_bbox,
            clean,
            frame_limits,
            &mut writer,
            &mut stats,
            &mut bbox_node_ids,
            host,
        )?)
    } else if let Some(components) = super::fused::fusable(&planned_nodes) {
        host.invocation.marker("SIMPLE_NODE_FUSED_START");
        super::fused::fused_pass(
            input,
            &node_schedule,
            &components,
            &super::fused::Select::Nodes {
                region,
                exact: &exact_bbox,
            },
            clean,
            &mut writer,
            &mut stats,
            &mut bbox_node_ids,
            host,
        )?;
        host.invocation.marker("SIMPLE_NODE_FUSED_END");
        None
    } else {
        simple_nodes_two_phase(
            input,
            &node_schedule,
            region,
            &exact_bbox,
            clean,
            &mut writer,
            &mut stats,
            &mut bbox_node_ids,
            host,
        )?;
        None
    };

    // --- Phase 2: ways ---
    let way_schedule = kind_schedule(&full_schedule, observed.as_ref(), ElementKind::Way);
    if let Some(components) = super::fused::fusable(&way_schedule) {
        host.invocation.marker("SIMPLE_WAY_FUSED_START");
        super::fused::fused_pass(
            input,
            &descs(&way_schedule),
            &components,
            &super::fused::Select::Ways {
                nodes: &bbox_node_ids,
                coords,
            },
            clean,
            &mut writer,
            &mut stats,
            &mut matched_way_ids,
            host,
        )?;
        host.invocation.marker("SIMPLE_WAY_FUSED_END");
    } else {
        simple_ways_two_phase(
            input,
            &way_schedule,
            &bbox_node_ids,
            clean,
            coords,
            &mut writer,
            &mut stats,
            &mut matched_way_ids,
            host,
        )?;
    }

    // --- Phase 3: relations ---
    let relation_schedule = kind_schedule(&full_schedule, observed.as_ref(), ElementKind::Relation);
    if let Some(components) = super::fused::fusable(&relation_schedule) {
        host.invocation.marker("SIMPLE_REL_FUSED_START");
        let mut unused = IdSet::new();
        super::fused::fused_pass(
            input,
            &descs(&relation_schedule),
            &components,
            &super::fused::Select::Relations {
                nodes: &bbox_node_ids,
                ways: &matched_way_ids,
            },
            clean,
            &mut writer,
            &mut stats,
            &mut unused,
            host,
        )?;
        host.invocation.marker("SIMPLE_REL_FUSED_END");
    } else {
        simple_relations_two_phase(
            input,
            &relation_schedule,
            &bbox_node_ids,
            &matched_way_ids,
            clean,
            &mut writer,
            &mut stats,
            host,
        )?;
    }

    writer.flush()?;
    host.invocation.marker("EXTRACT_SCAN_END");
    Ok(stats)
}

/// An unindexed file's blobs, each with what its node classify observed.
type Observed = crate::scan::classify::ObservedFile<BlobDesc, KindExtents>;

/// The node kind of an unindexed file: the classify decodes every blob,
/// selecting nodes, observing each blob's extent of every kind (with the
/// write pass's checks on empty dense messages, `classify_observing`), and,
/// with `limits`, encoding the node output of blobs whose node extent no
/// other blob's meets (`node_frames`). The write then reads only the blobs
/// whose observed node extent may hold a selected node and that it could not
/// keep. The observed file schedules and plans the way and relation kinds.
#[allow(clippy::too_many_arguments)]
fn simple_nodes_observed(
    input: &PinnedInput,
    schedule: Vec<BlobDesc>,
    region: &Region,
    exact_bbox: &BboxInt,
    clean: &CleanAttrs,
    limits: Option<super::node_frames::Limits>,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &mut ExtractStats,
    bbox_node_ids: &mut IdSet,
    host: &crate::host::Entered<'_>,
) -> Result<Observed> {
    host.invocation.marker("SIMPLE_NODE_CLASSIFY_START");
    let mut observing = crate::scan::classify::Observing::new(schedule);
    let entries = observing.entries().to_vec();
    let retained = {
        let refs: Vec<&BlobDesc> = entries.iter().collect();
        let classify_schedule = scheduled(&refs)?;
        let classify_input = crate::read::input::InputFile::open(input)?;
        let positions: Vec<usize> = (0..entries.len()).collect();
        super::node_frames::classify_nodes(
            &classify_input,
            &classify_schedule,
            &entries,
            &positions,
            region,
            exact_bbox,
            limits.map(|limits| super::node_frames::Options {
                limits,
                clean,
                compression: writer.compression(),
            }),
            super::node_frames::FrameScope::NodePhase,
            bbox_node_ids,
            Some(&mut observing),
            host,
        )?
    };
    let observed = observing.finish()?;
    host.invocation.marker("SIMPLE_NODE_CLASSIFY_END");
    host.invocation.marker("SIMPLE_NODE_WRITE_START");
    // A blob whose observed node extent holds no selected node writes nothing
    // in this phase (a retained frame's blob holds one, so it stays): the
    // write walk over it would select nothing and check only what the
    // observing classify already checked.
    let node_descs: Vec<BlobDesc> = observed
        .iter()
        .filter(|(_, seen)| {
            seen.nodes
                .is_some_and(|(lo, hi)| bbox_node_ids.any_in_numeric_range(lo, hi))
        })
        .map(|(d, _)| BlobDesc {
            passthrough: Passthrough::No,
            ..*d
        })
        .collect();
    let ids = ExtractPass2IdSets {
        bbox_node_ids: &*bbox_node_ids,
        outside_way_node_ids: &IdSet::new(),
        matched_way_ids: &IdSet::new(),
        matched_relation_ids: &IdSet::new(),
    };
    pread_execute(
        input,
        &node_descs,
        retained,
        writer,
        stats,
        |block, bb, output| {
            let s = extract_block_pass2(
                block,
                &ids,
                clean,
                crate::owned::WayCoords::Drop,
                Some(crate::ElementKind::Node),
                bb,
                output,
            )?;
            flush_local(bb, output)?;
            Ok(s)
        },
        host,
    )?;
    host.invocation.marker("SIMPLE_NODE_WRITE_END");
    Ok(observed)
}

/// One later kind's schedule on the sorted route: the blobs indexdata
/// claims for `kind`, or, with `observed` (an unindexed file), the blobs the
/// node phase saw holding `kind`, each with its observed extent of it.
fn kind_schedule<'a>(
    full: &'a [BlobDesc],
    observed: Option<&'a Observed>,
    kind: ElementKind,
) -> Vec<Planned<'a>> {
    match observed {
        Some(observed) => observed
            .iter()
            .filter_map(|(d, seen)| seen.of(kind).map(|extent| (d, Some(extent))))
            .collect(),
        None => full
            .iter()
            .filter(|d| d.kind == Some(kind))
            .map(|d| (d, None))
            .collect(),
    }
}

/// The descriptors of a planned schedule, in order.
fn descs<'a>(schedule: &[Planned<'a>]) -> Vec<&'a BlobDesc> {
    schedule.iter().map(|(d, _)| *d).collect()
}

/// The descriptors of a planned schedule a write pass reads once the kind's
/// selection `set` is final: every entry of an indexed file, and of an
/// unindexed one the entries whose observed extent may hold a member of the
/// set (a write over any other would select nothing and check only what the
/// observing node classify already checked).
fn write_descs(schedule: &[Planned<'_>], set: &IdSet) -> Vec<BlobDesc> {
    schedule
        .iter()
        .filter(|(_, observed)| observed.is_none_or(|(lo, hi)| set.any_in_numeric_range(lo, hi)))
        .map(|(d, _)| BlobDesc {
            passthrough: Passthrough::No,
            ..**d
        })
        .collect()
}

/// The node kind's classify-then-write form, for a node schedule
/// [`fused::fusable`](super::fused::fusable) does not admit.
#[allow(clippy::too_many_arguments)]
fn simple_nodes_two_phase(
    input: &PinnedInput,
    node_schedule: &[&BlobDesc],
    region: &Region,
    exact_bbox: &BboxInt,
    clean: &CleanAttrs,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &mut ExtractStats,
    bbox_node_ids: &mut IdSet,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let matched_way_ids = &IdSet::new();
    let empty_relation_ids = IdSet::new();
    let outside_way_node_ids = IdSet::new();
    // Workers pread, decompress and project node coordinates, then send
    // matching IDs to the consumer.
    // Consumer merges into bbox_node_ids. No shared mutable state in workers.
    host.invocation.marker("SIMPLE_NODE_CLASSIFY_START");
    let mut verified_nodes: Vec<Option<u64>> = vec![None; node_schedule.len()];
    {
        let classify_schedule = scheduled(node_schedule)?;
        let classify_input = crate::read::input::InputFile::open(input)?;
        let region_ref = region;
        let exact_bbox_ref = exact_bbox;
        let node_schedule_ref = node_schedule;
        // Per blob: the matching node ids, plus - for a passthrough candidate
        // - the observed node count if the blob verified (see `Passthrough`).
        // Positions index `node_schedule`, which `verified_nodes` follows.
        crate::scan::classify::parallel_project_phase(
            &classify_input,
            &classify_schedule,
            None,
            DenseNodeColumns::new,
            |position, buffer, columns| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut matching = Vec::new();
                let mut scanned = 0;
                visit_node_coordinates(&block, columns, |id, lat, lon| {
                    scanned += 1;
                    if region_ref.contains_decimicro(exact_bbox_ref, lat, lon) {
                        matching.push(id);
                    }
                })?;
                let verified = if node_schedule_ref[position].passthrough == Passthrough::Candidate
                    && matching.len() == scanned
                    && dense_only_payload(buffer.payload())?
                {
                    // Raw output publishes the entire source block. Run
                    // the full raw-copy checks on every field it carries.
                    buffer.validate_passthrough()?;
                    Some(scanned as u64)
                } else {
                    None
                };
                Ok((matching, verified))
            },
            |position, (matching_ids, verified): (Vec<i64>, Option<u64>)| {
                for id in matching_ids {
                    bbox_node_ids.insert(id);
                }
                verified_nodes[position] = verified;
            },
            host,
        )?;
    }
    host.invocation.marker("SIMPLE_NODE_CLASSIFY_END");
    // bbox_node_ids frozen. Write matching nodes via pread-from-workers.
    host.invocation.marker("SIMPLE_NODE_WRITE_START");
    let node_descs = settle_passthrough_candidates(node_schedule, &verified_nodes, host);
    {
        let ids = ExtractPass2IdSets {
            bbox_node_ids: &*bbox_node_ids,
            outside_way_node_ids: &outside_way_node_ids,
            matched_way_ids,
            matched_relation_ids: &empty_relation_ids,
        };
        pread_execute(
            input,
            &node_descs,
            None,
            writer,
            stats,
            |block, bb, output| {
                let s = extract_block_pass2(
                    block,
                    &ids,
                    clean,
                    crate::owned::WayCoords::Drop,
                    Some(crate::ElementKind::Node),
                    bb,
                    output,
                )?;
                flush_local(bb, output)?;
                Ok(s)
            },
            host,
        )?;
    }

    host.invocation.marker("SIMPLE_NODE_WRITE_END");
    Ok(())
}

/// The way kind's classify-then-write form.
#[allow(clippy::too_many_arguments)]
fn simple_ways_two_phase(
    input: &PinnedInput,
    way_schedule: &[Planned<'_>],
    bbox_node_ids: &IdSet,
    clean: &CleanAttrs,
    coords: crate::owned::WayCoords,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &mut ExtractStats,
    matched_way_ids: &mut IdSet,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let empty_relation_ids = IdSet::new();
    let outside_way_node_ids = IdSet::new();
    host.invocation.marker("SIMPLE_WAY_CLASSIFY_START");
    {
        let classify_schedule = scheduled(&descs(way_schedule))?;
        let classify_input = crate::read::input::InputFile::open(input)?;
        let bbox_ids_ref = bbox_node_ids;
        crate::scan::classify::parallel_project_phase(
            &classify_input,
            &classify_schedule,
            None,
            || (),
            |_, buffer, _| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut matching = Vec::new();
                for way in block.ways() {
                    if way.refs().any(|id| bbox_ids_ref.get(id)) {
                        matching.push(way.id());
                    }
                }
                Ok(matching)
            },
            |_position, matching_ids: Vec<i64>| {
                for id in matching_ids {
                    matched_way_ids.insert(id);
                }
            },
            host,
        )?;
    }
    host.invocation.marker("SIMPLE_WAY_CLASSIFY_END");
    // matched_way_ids frozen. Write matching ways via pread-from-workers.
    //
    // `bbox_node_ids` stays live, unread, through this write: its last reader
    // is the relation classify below. Moving that classify ahead of this
    // write (it needs only the two finished sets) and dropping the node set
    // here was built and measured at planet (bygg, Europe-sized box, against
    // 0973c352): peak anon 2.60 GB against 2.57 GB, no change. The freed
    // chunks stay in the allocator's arenas and the write's worker-side
    // buffers do not land in them, so the drop moves no peak; do not redo it
    // without a change to how the set's chunks are allocated.
    host.invocation.marker("SIMPLE_WAY_WRITE_START");
    let way_descs = write_descs(way_schedule, matched_way_ids);
    {
        let ids = ExtractPass2IdSets {
            bbox_node_ids,
            outside_way_node_ids: &outside_way_node_ids,
            matched_way_ids: &*matched_way_ids,
            matched_relation_ids: &empty_relation_ids,
        };
        pread_execute(
            input,
            &way_descs,
            None,
            writer,
            stats,
            |block, bb, output| {
                let s = extract_block_pass2(
                    block,
                    &ids,
                    clean,
                    coords,
                    Some(crate::ElementKind::Way),
                    bb,
                    output,
                )?;
                flush_local(bb, output)?;
                Ok(s)
            },
            host,
        )?;
    }

    host.invocation.marker("SIMPLE_WAY_WRITE_END");
    Ok(())
}

/// The relation kind's classify-then-write form.
#[allow(clippy::too_many_arguments)]
fn simple_relations_two_phase(
    input: &PinnedInput,
    relation_schedule: &[Planned<'_>],
    bbox_node_ids: &IdSet,
    matched_way_ids: &IdSet,
    clean: &CleanAttrs,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &mut ExtractStats,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let outside_way_node_ids = IdSet::new();
    host.invocation.marker("SIMPLE_REL_CLASSIFY_START");
    let mut matched_relation_ids = IdSet::new();
    {
        let rel_classify_schedule = scheduled(&descs(relation_schedule))?;
        let rel_classify_file = crate::read::input::InputFile::open(input)?;
        crate::scan::classify::parallel_project_accumulate(
            &rel_classify_file,
            &rel_classify_schedule,
            None,
            IdSet::new,
            |buffer, ids| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                for relation in block.relations() {
                    if relation_has_matched_member(
                        relation.members(),
                        bbox_node_ids,
                        matched_way_ids,
                    ) {
                        ids.insert(relation.id());
                    }
                }
                Ok(())
            },
            |worker_ids| {
                matched_relation_ids.merge(worker_ids);
            },
            host,
        )?;
    }
    host.invocation.marker("SIMPLE_REL_CLASSIFY_END");
    host.invocation.marker("SIMPLE_REL_WRITE_START");
    let rel_descs = write_descs(relation_schedule, &matched_relation_ids);
    {
        let ids = ExtractPass2IdSets {
            bbox_node_ids,
            outside_way_node_ids: &outside_way_node_ids,
            matched_way_ids,
            matched_relation_ids: &matched_relation_ids,
        };
        pread_execute(
            input,
            &rel_descs,
            None,
            writer,
            stats,
            |block, bb, output| {
                let s = extract_block_pass2(
                    block,
                    &ids,
                    clean,
                    crate::owned::WayCoords::Drop,
                    Some(crate::ElementKind::Relation),
                    bb,
                    output,
                )?;
                flush_local(bb, output)?;
                Ok(s)
            },
            host,
        )?;
    }

    host.invocation.marker("SIMPLE_REL_WRITE_END");
    Ok(())
}

/// The classify pools' schedule for `descs`, in the same order, so a pool
/// position indexes `descs`. Failures are located by file and frame offset
/// (an extract schedule carries no blob ordinal).
fn scheduled(descs: &[&BlobDesc]) -> Result<Vec<crate::scan::classify::ScheduledBlob>> {
    descs
        .iter()
        .map(|d| {
            crate::scan::classify::ScheduledBlob::at_frame(
                d.frame_offset,
                d.offset,
                d.size,
                d.kind,
                crate::scan::classify::KindClaims::Refuse,
            )
        })
        .collect()
}

/// Turn each passthrough candidate into `Verified` (with the node count the
/// classify phase observed) or back into `No`, by node-schedule position.
fn settle_passthrough_candidates(
    node_schedule: &[&BlobDesc],
    verified_nodes: &[Option<u64>],
    host: &crate::host::Entered<'_>,
) -> Vec<BlobDesc> {
    let mut verified_blobs: u64 = 0;
    let mut demoted_blobs: u64 = 0;
    let descs = node_schedule
        .iter()
        .zip(verified_nodes)
        .map(|(d, verified)| {
            let passthrough = match (d.passthrough, *verified) {
                (Passthrough::Candidate, Some(nodes)) => {
                    verified_blobs += 1;
                    Passthrough::Verified { nodes }
                }
                (Passthrough::Candidate, None) => {
                    demoted_blobs += 1;
                    Passthrough::No
                }
                (other, _) => other,
            };
            BlobDesc { passthrough, ..**d }
        })
        .collect();
    warn_passthrough_demotions(verified_blobs, demoted_blobs, host);
    descs
}
