//! Multi-extract: one run over a sorted input for every region (simple
//! strategy). A kind whose blobs all carry indexdata ID ranges reads each
//! blob once (`multi_fused.rs`, overlapping blobs read together); a kind the
//! planner refuses classifies, then writes.

use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::read::block::{BlockBuffer, ClassificationBlock, SelectionBlock};
use crate::read::columnar::DenseNodeColumns;
use crate::writer::{Compression, PbfWriter};
use crate::{Element, ElementKind};

use super::super::{
    HeaderOverrides, Result, clean_metadata, clean_partial_metadata, ensure_node_capacity_local,
    ensure_relation_capacity_local, ensure_way_capacity_local, flush_local,
};
use crate::read::input::{InputFile, PinnedInput};
use crate::scan::classify::ScheduledBlob;

use super::common::{
    BboxInt, BlobDesc, KindExtents, MatchableMember, Passthrough, dense_only_payload,
    matchable_members, spatial_blob_filter, visit_node_coordinates, warn_passthrough_demotions,
    widen,
};
use super::membership::{
    BatchBuilder, Membership, PageBatch, admits, full_mask, mask_words, regions_of, restrict,
};
use super::polygon::RegionClassifier;
use super::{ExtractStats, Region};

use crate::owned::{dense_node_metadata, element_metadata};

/// Single-pass multi-extract: one run over the input for all N regions
/// rather than one extract per region, sorted or not. A kind whose blobs all
/// carry ID ranges the planner admits (`fused::components`; on an unindexed
/// file the ranges node classify observed) is read once
/// (`multi_fused::multi_fused_pass`); any other kind is visited twice, a
/// classify pass into the shared membership and a write pass to the N
/// outputs.
///
/// Simple strategy only: complete-ways and smart need dependency passes,
/// which `multi_dep::try_extract_multi_dependent` runs. `clean` is applied
/// to every element written; a raw node blob carries its metadata, so
/// cleaning turns raw passthrough off. The pool workers compress and frame
/// each region's blocks
/// (`RegionFraming`); the consumer copies the frames into N sync-mode
/// PbfWriters (no per-writer thread).
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn try_extract_multi_single_pass(
    input: &PinnedInput,
    regions: &[Region],
    outputs: &crate::output::BoundOutputSet,
    set_bounds: bool,
    clean: &crate::cat::CleanAttrs,
    compression: Compression,
    direct_io: bool,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<Vec<ExtractStats>> {
    let header = probe_header(input, direct_io, host)?;
    // A sorted header takes the kind-by-kind route below: fused where the
    // planner admits, raw copies, each kind written after its classify. On
    // any other header the single extract classifies every kind and then
    // writes in file order, copying nothing raw
    // (`simple::extract_simple_two_pass`), so this run does the same: the
    // three classify phases, then one file-order write through the
    // dependency engine's write pass (`multi_dep::write_pass`) over the
    // union of the single extracts' write schedules.
    let sorted = header.is_sorted();

    let n = regions.len();
    let coords = crate::owned::WayCoords::of_input(&header);
    host.invocation.marker("MULTI_EXTRACT_START");
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "extract.multi.single_pass",
        "[multi-extract] single-pass: {n} regions, simple strategy"
    );

    // Precompute per-region integer bboxes.
    let bbox_ints: Vec<BboxInt> = regions
        .iter()
        .map(|region| BboxInt::from_bbox(region.bbox()))
        .collect();
    let inside_bbox_ints: Vec<BboxInt> = regions
        .iter()
        .map(|region| BboxInt::inside_bbox(region.bbox()))
        .collect();

    // Union bbox for blob-level spatial skip.
    let spatial_filter = spatial_blob_filter(&union_bbox(&bbox_ints));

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

    // One shared membership per kind: each answers which regions hold an ID
    // with one lookup, and stores each member once with its region mask
    // rather than once per region (membership.rs has the representation and
    // its costs; N per-region IdSets were dense over the whole ID history at
    // planet, N bits per ID position). Regions may overlap; a mask records
    // every region an ID belongs to. Workers encode each blob's matches into
    // pages and the consumer only installs or merges them: direct hot-loop
    // set insertion and whole-worker dense accumulation have already lost on
    // time and memory, respectively (reference/performance/multi-extract.md). No
    // up-front refusal bounds memory: header ID ranges cannot predict
    // membership, and an admission budget needs a caller's memory policy, not
    // a machine-RAM guess inside this library.
    let mw = mask_words(n);
    let all_regions = full_mask(n);
    let mut node_members = Membership::new(n);
    let mut way_members = Membership::new(n);
    let mut relation_members = Membership::new(n);
    let mut stats: Vec<ExtractStats> = (0..n)
        .map(|_| ExtractStats {
            nodes_in_bbox: 0,
            nodes_from_ways: 0,
            nodes_from_relations: 0,
            ways_written: 0,
            ways_from_relations: 0,
            relations_written: 0,
            strategy: "simple",
        })
        .collect();

    // Build schedules by element type for parallel classification.
    // Walk via the pread-only HeaderWalker so blob bodies stay out of the
    // page cache during the scan; every phase below then preads only the
    // blobs it needs through the walker's own RANDOM description
    // (`shared_file`), with the classify drivers' sliding WILLNEED.
    //
    // This second open is deliberate too: the probe above is the sole judge
    // of the leading header (it decides the decline contract, honouring
    // direct I/O), and the walk wants its own FADV_RANDOM descriptor. The walk
    // starts at the beginning and consumes the leading frame without
    // re-judging it; the walker would accept a data blob there, so it is
    // not a second missing-header check.
    host.invocation.marker("MULTI_SCHEDULE_SCAN_START");
    let mut walker = crate::read::header_walker::HeaderWalker::open(input, host)?;
    let _ = walker
        .next_header()?
        .ok_or_else(|| crate::error::new_missing_header(input.path()))?;

    // Each node blob with its passthrough state, in one vector, so nothing
    // pairs a schedule with a parallel table by position.
    let mut node_blobs: Vec<NodeBlob> = Vec::new();
    let mut way_blobs: Vec<KindBlob> = Vec::new();
    let mut relation_blobs: Vec<KindBlob> = Vec::new();
    // Unsorted only: every blob some region's single extract may write, in
    // file order, with its node admission (`None`: every region).
    let mut file_order: Vec<(BlobDesc, Option<Box<[u64]>>)> = Vec::new();
    walker.with_header_helpers(&host.invocation, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
                continue;
            }
            walker.observe_filter_index(meta.index.as_ref());
            let entry = ScheduledBlob::from_meta(&meta, crate::scan::classify::KindClaims::Refuse)?;
            let desc = BlobDesc {
                frame_offset: meta.frame_start,
                frame_size: meta.frame_size,
                offset: meta.data_offset,
                size: meta.data_size,
                kind: meta.index.as_ref().map(|i| i.kind),
                bbox: meta.index.as_ref().and_then(|i| i.bbox),
                index: meta.index,
                passthrough: Passthrough::No,
            };
            // Both decisions below are taken on indexdata claims, never decoded
            // to check: a blob claimed as nodes whose bbox misses every region
            // is skipped unread, and each blob joins the one per-kind schedule
            // its kind names, so a mislabelled blob's elements are missed or
            // dropped. Deliberate: claims are believed, not verified
            // (reference/indexdata-trust.md); `check --index` is the verifier.
            if let Some(idx) = meta.index.as_ref() {
                if !spatial_filter.wants_index(idx) {
                    continue;
                }
                match idx.kind {
                    crate::ElementKind::Node => {
                        let admit = node_blob_regions(&bbox_ints, Some(idx));
                        if admit
                            .as_deref()
                            .is_some_and(|mask| mask.iter().all(|&word| word == 0))
                        {
                            // Between regions: only the union box met it.
                            continue;
                        }
                        // Nominated per region on the indexdata bbox claim, as
                        // each single extract nominates; the node pass verifies.
                        // The unsorted single extract copies nothing raw.
                        let candidates = if clean.any() || !sorted {
                            None
                        } else {
                            raw_candidates(&inside_bbox_ints, regions, idx)
                        };
                        if !sorted {
                            file_order.push((desc, admit.clone()));
                        }
                        node_blobs.push(NodeBlob {
                            entry,
                            claim: Some(*idx),
                            admit,
                            candidates,
                            raw: None,
                            seen: None,
                        });
                    }
                    crate::ElementKind::Way => way_blobs.push(KindBlob {
                        entry,
                        claim: Some(*idx),
                        range: None,
                    }),
                    crate::ElementKind::Relation => relation_blobs.push(KindBlob {
                        entry,
                        claim: Some(*idx),
                        range: None,
                    }),
                }
                if !sorted && idx.kind != crate::ElementKind::Node {
                    file_order.push((desc, None));
                }
            } else {
                if !sorted {
                    file_order.push((desc, None));
                }
                // No indexdata: node classify reads every blob and observes
                // the kinds each holds; the way and relation kinds are built
                // from those observations after it (`kind_blobs`).
                node_blobs.push(NodeBlob {
                    entry,
                    claim: None,
                    admit: None,
                    candidates: None,
                    raw: None,
                    seen: None,
                });
            }
        }
        Ok(())
    })?;
    host.invocation.marker("MULTI_SCHEDULE_SCAN_END");
    // The walk refuses a partially indexed file, so one blob without
    // indexdata means none has any. Node classify then decodes every blob
    // and observes the kinds each holds and their ID extents (each
    // `NodeBlob::seen`), and the way and relation kinds are scheduled and
    // planned by what it saw.
    let unindexed = node_blobs.iter().any(|blob| blob.claim.is_none());
    // The classify pools take a bare schedule; derived, in order, so its
    // positions are `node_blobs`' positions by construction.
    let node_schedule: Vec<ScheduledBlob> = node_blobs.iter().map(|blob| blob.entry).collect();
    let mut observing =
        unindexed.then(|| crate::scan::classify::Observing::new(node_schedule.clone()));

    // Per-region partial raw passthrough (decode once, write raw to the
    // regions that contain the blob, rebuild for the rest) is here for
    // output parity, not speed: a single extract copies a blob inside its
    // region raw, keeping a coordinate granularity finer than a
    // decimicrodegree and sub-second timestamps, and each region must equal
    // its single extract. Do not justify it, or anything built on it, by
    // speed. It was once a "high impact at planet scale" item on the
    // multi-extract optimization plan, resting on the heuristic that
    // region-contained blobs would cluster under contiguous-bbox regions.
    //
    // Measured end-to-end on 2026-04-20 via a shadow counter that did
    // the full per-region bbox-containment classification per blob
    // without actually passing anything through raw. Shadow added in
    // the 2026-04-19 landing, reverted then. Planet 5-region
    // `--config --simple` at commit 57b01f9, UUID dad573cb:
    //
    //   0 / 32,835 node blobs would have qualified for partial
    //   passthrough. Zero. All 32,835 blobs (10.4 B elements) landed
    //   in the `none_contained` bucket - no region bbox contains any
    //   whole blob. The existing all-N-contained fast path also fired
    //   0 times.
    //
    // The math is hostile structurally, not a property of this region
    // set: PBF node blobs are ID-sorted, and OSM IDs are chronological
    // rather than geographic, so nodes in a single 8,000-element blob
    // scatter across the planet. Each blob's geographic bbox is
    // ~planet-wide, so it cannot be contained in a sub-planet region
    // under any bbox subdivision. Geography-sorted PBFs (Hilbert
    // curve over lat/lon) would flip this, but they break
    // Sort.Type_then_ID and are not what we ingest.
    //
    // So the raw copy fires on planet-shaped configs for no region, and
    // the nomination costs one bbox test per region per node blob. Don't
    // remove the raw copy on that evidence either: N=1 extracts, nested
    // regions and fully-overlapping regions copy, and parity needs it.
    //
    // Sister pin: crates/lib/src/commands/tags_filter/mod.rs pass-2 worker (same
    // precedent: shadow measurement produced zero, reverted, leave the
    // pin as the block against re-attempting).

    let shared_file = walker.input();
    drop(walker);

    // Phase 1: classify nodes against the region set. Both bbox and polygon
    // regions use coordinate columns, with the same exact point predicates
    // and plain-node coverage. Fused speculation still requires all bboxes.
    let all_bbox = regions
        .iter()
        .all(|region| matches!(region, Region::Bbox(_)));
    let classifier = RegionClassifier::new(regions, &inside_bbox_ints, host);
    // On a sorted unindexed file node classify also encodes each node blob's
    // per-region output (`node_frames::speculate_multi`), kept for the blobs
    // whose observed node extent meets no other node blob's: the node write
    // takes them from memory. Its region masks are one word, so at most 64
    // regions, and it is built on the bbox column kernel's per-region hits.
    let frame_options = (unindexed && sorted && all_bbox && n <= u64::BITS as usize).then_some(
        super::node_frames::Options {
            limits: super::node_frames::Limits::DEFAULT,
            clean,
            compression,
        },
    );
    let frame_budget = frame_options
        .as_ref()
        .map(|options| std::sync::Mutex::new(super::node_frames::Budget::new(options.limits)));
    let mut retained = super::multi_dep::RetainedBlobs::default();
    // A kind the fused planner admits reads each blob once: selection,
    // emission and the exact claim check on the worker, overlapping blobs
    // read together (multi_fused.rs). Any other kind classifies, freezes,
    // then rereads.
    // Unsorted input never fuses: fusing writes each kind as it reads it.
    // An unindexed node blob has no claim, so the node kind never fuses
    // there: node classify is what observes it.
    let node_fused = if sorted {
        fused_blobs(node_blobs.iter().map(|blob| {
            (
                blob.entry,
                blob.claim,
                blob.claim.map(|c| (c.min_id, c.max_id)),
                blob.candidates.as_deref(),
                blob.admit.as_deref(),
            )
        }))
    } else {
        None
    };
    // The regions with a selected node, for the unsorted write schedule.
    let mut node_regions = vec![0u64; mw];
    if let Some(fused) = node_fused {
        host.invocation.marker("MULTI_NODE_FUSED_START");
        let select = super::multi_fused::MultiSelect::Nodes(&classifier);
        super::multi_fused::multi_fused_pass(
            &shared_file,
            &fused,
            &select,
            n,
            clean,
            &framing,
            &mut writers,
            &mut stats,
            |s| &mut s.nodes_in_bbox,
            Some(&mut node_members),
            host,
        )?;
        drop(classifier);
        node_members.freeze();
        host.invocation.marker("MULTI_NODE_FUSED_END");
    } else {
        host.invocation.marker("MULTI_NODE_CLASSIFY_START");
        // Per node-schedule position, the candidate regions that verified
        // and the observed node count. See `RawCopy`.
        let mut verified_nodes: Vec<Option<Verified>> = vec![None; node_schedule.len()];
        if all_bbox {
            let bboxes: Vec<_> = inside_bbox_ints
                .iter()
                .map(|b| (b.min_lat, b.max_lat, b.min_lon, b.max_lon))
                .collect();
            // The one classifier for every node blob, candidate or not, so that
            // verification can never change which nodes are selected.
            // Fills `scratch` with each region's matching node ids, occurrences
            // kept (passthrough verification counts them).
            // Also the block's node extent, every occurrence, for an
            // observing classify.
            let classify_columns =
                |block: &ClassificationBlock<'_>,
                 columns: &mut crate::read::columnar::DenseNodeColumns,
                 scratch: &mut Vec<Vec<i64>>|
                 -> crate::error::Result<crate::scan::classify::Extent> {
                    block.decode_dense_columns(columns)?;
                    for v in scratch.iter_mut() {
                        v.clear();
                    }
                    classifier.collect_bbox_columns(columns, &bboxes, scratch);
                    let mut nodes = super::node_frames::dense_extent(columns);
                    // Dense columns deliberately exclude plain Node messages. Visit
                    // only those messages here; keep dense classification batched.
                    for located in block.plain_locations() {
                        let (id, lat, lon) = located?;
                        widen(&mut nodes, id);
                        classifier.visit(lat, lon, None, |region| scratch[region].push(id));
                    }
                    Ok(nodes)
                };
            let worker_init = || {
                (
                    crate::read::columnar::DenseNodeColumns::new(),
                    vec![Vec::<i64>::new(); n],
                    BatchBuilder::new(n),
                    frame_options
                        .as_ref()
                        .map(|_| super::node_frames::MultiFrameLocal::new(n)),
                )
            };

            // Classify every node blob, including contradicted kind checks.
            // A candidate also needs full validation before a raw copy.
            let node_blobs_ref = &node_blobs;
            crate::scan::classify::parallel_project_phase(
                &shared_file,
                &node_schedule,
                None,
                worker_init,
                |position, buffer, (columns, scratch, builder, frames)| {
                    let buffer = buffer.for_selection()?;
                    let (block, later) = classify_for(&buffer, unindexed)?;
                    let candidates = node_blobs_ref[position].candidates.as_deref();
                    let eligible = candidates.is_some() && dense_only_payload(buffer.payload())?;
                    let nodes = classify_columns(&block, columns, scratch)?;
                    let seen = later.map(|later| later.with_nodes(nodes));
                    let admit = node_blobs_ref[position].admit.as_deref();
                    for (region, ids) in scratch.iter_mut().enumerate() {
                        if !admits(admit, region) {
                            ids.clear();
                        }
                    }
                    // Occurrence counts, not set sizes: a duplicate id counts
                    // every time it is copied.
                    let observed = columns.len();
                    let verified = candidates
                        .filter(|_| eligible)
                        .and_then(|c| verified_regions(c, |r| scratch[r].len(), observed));
                    if verified.is_some() {
                        buffer.validate_passthrough()?;
                    }
                    let hit = hit_regions(!sorted, mw, n, |r| !scratch[r].is_empty());
                    for (region, ids) in scratch.iter().enumerate() {
                        for &id in ids {
                            builder.push(id, region);
                        }
                    }
                    // The frame stands for the blob's node-phase output only,
                    // so a mixed blob qualifies (its other kinds have phases
                    // of their own); isolation is judged after the phase.
                    let kept = seen.and_then(|seen| seen.nodes).and_then(|extent| {
                        super::node_frames::speculate_multi(
                            &buffer,
                            scratch,
                            None,
                            frame_options.as_ref()?,
                            frame_budget.as_ref()?,
                            frames.as_mut()?,
                            &host.invocation.metrics().writer,
                        )
                        .map(|frames| super::multi_dep::RetainedBlob::nodes(extent, frames))
                    });
                    Ok(((builder.finish(), verified, hit, seen), kept))
                },
                |pos, ((batch, verified, hit, seen), kept): (NodeClassified, _)| {
                    node_members.install(batch);
                    verified_nodes[pos] = verified;
                    for (word, h) in node_regions.iter_mut().zip(hit) {
                        *word |= h;
                    }
                    if let (Some(observing), Some(seen)) = (observing.as_mut(), seen) {
                        observing.install(pos, seen);
                    }
                    if let Some(kept) = kept {
                        retained.insert(node_schedule[pos].frame_start(), kept);
                    }
                },
                host,
            )?;
        } else {
            // Polygon regions are never candidates, but a bbox region beside
            // them is, so this form verifies its candidates too.
            let node_blobs_ref = &node_blobs;
            crate::scan::classify::parallel_project_phase(
                &shared_file,
                &node_schedule,
                None,
                || {
                    (
                        BatchBuilder::new(n),
                        vec![0usize; n],
                        DenseNodeColumns::new(),
                    )
                },
                |position, buffer, (builder, hits, columns)| {
                    let buffer = buffer.for_selection()?;
                    let (block, later) = classify_for(&buffer, unindexed)?;
                    let candidates = node_blobs_ref[position].candidates.as_deref();
                    let eligible = candidates.is_some() && dense_only_payload(buffer.payload())?;
                    hits.fill(0);
                    let mut observed = 0usize;
                    let mut nodes = None;
                    let admit = node_blobs_ref[position].admit.as_deref();
                    visit_node_coordinates(&block, columns, |id, lat, lon| {
                        observed += 1;
                        widen(&mut nodes, id);
                        classifier.visit(lat, lon, admit, |region| {
                            builder.push(id, region);
                            hits[region] += 1;
                        });
                    })?;
                    let seen = later.map(|later| later.with_nodes(nodes));
                    let verified = candidates
                        .filter(|_| eligible)
                        .and_then(|c| verified_regions(c, |r| hits[r], observed));
                    if verified.is_some() {
                        buffer.validate_passthrough()?;
                    }
                    let hit = hit_regions(!sorted, mw, n, |r| hits[r] > 0);
                    Ok((builder.finish(), verified, hit, seen))
                },
                |pos, (batch, verified, hit, seen): NodeClassified| {
                    node_members.install(batch);
                    verified_nodes[pos] = verified;
                    for (word, h) in node_regions.iter_mut().zip(hit) {
                        *word |= h;
                    }
                    if let (Some(observing), Some(seen)) = (observing.as_mut(), seen) {
                        observing.install(pos, seen);
                    }
                },
                host,
            )?;
        }
        drop(classifier);
        node_members.freeze();
        host.invocation.marker("MULTI_NODE_CLASSIFY_END");

        // Settle every candidate: its verified regions get the raw frame,
        // counted by what classify observed; every other region it is read
        // for decodes it like any other blob.
        let mut verified_blobs: u64 = 0;
        let mut demoted_blobs: u64 = 0;
        for (info, verified) in node_blobs.iter_mut().zip(verified_nodes) {
            let Some(candidates) = info.candidates.as_deref() else {
                continue;
            };
            let raw_mask = verified.as_ref().map(|(mask, _)| &**mask);
            if raw_mask.is_none_or(|raw| candidates.iter().zip(raw).any(|(c, r)| c & !r != 0)) {
                demoted_blobs += 1;
            }
            if let Some((mask, nodes)) = verified {
                verified_blobs += 1;
                info.raw = Some(RawCopy::new(mask, nodes, info.admit.as_deref(), n));
            }
        }
        warn_passthrough_demotions(verified_blobs, demoted_blobs, host);

        // Each node blob takes what classify observed of it, bound by its
        // frame (the observed file is in `node_blobs`' order).
        if let Some(observing) = observing.take() {
            let observed = observing.finish()?;
            if observed.iter().count() != node_blobs.len() {
                return Err(crate::error::Error::internal(
                    "multi-extract: observations do not cover the node blobs",
                ));
            }
            for (blob, (entry, seen)) in node_blobs.iter_mut().zip(observed.iter()) {
                if blob.entry.frame_start() != entry.frame_start() {
                    return Err(crate::error::Error::internal(
                        "multi-extract: an observation was bound to another blob",
                    ));
                }
                blob.seen = Some(*seen);
            }
        }

        // Phase 1 write: parallel decode with raw passthrough for fully-contained node blobs.
        // Unsorted input writes every kind later, in file order.
        if sorted && unindexed {
            host.invocation.marker("MULTI_NODE_WRITE_START");
            observed_node_write(
                input,
                &node_blobs,
                &node_members,
                std::mem::take(&mut retained),
                clean,
                coords,
                &framing,
                &mut writers,
                &mut stats,
                host,
            )?;
            host.invocation.marker("MULTI_NODE_WRITE_END");
        } else if sorted {
            host.invocation.marker("MULTI_NODE_WRITE_START");
            multi_extract_pread_write_nodes(
                &shared_file,
                &node_blobs,
                n,
                |block, admit, bbs, output, _scratch| {
                    let mut counts = vec![0u64; n];
                    let mask = std::cell::RefCell::new(vec![0; mw]);
                    // An occurrence goes only to the regions its blob is read
                    // for (`node_blob_regions`), as in each single extract.
                    let member = |id: i64, mask: &mut [u64]| {
                        node_members.mask_into(id, mask) && restrict(mask, admit)
                    };
                    block.visit_retained(
                        |kind, id| kind == ElementKind::Node && member(id, &mut mask.borrow_mut()),
                        |element| {
                            let mask = mask.borrow();
                            match &element {
                                Element::DenseNode(dn) => {
                                    let id = dn.id();
                                    let (lat, lon) = super::common::dense_coords(dn)?;
                                    let meta = clean_metadata(dense_node_metadata(dn)?, clean);
                                    for i in regions_of(&mask) {
                                        ensure_node_capacity_local(&mut bbs[i], &mut output[i])?;
                                        bbs[i].add_node_dense(
                                            id,
                                            lat,
                                            lon,
                                            dn.tags(),
                                            meta.as_ref(),
                                        );
                                        counts[i] += 1;
                                    }
                                }
                                Element::Node(nd) => {
                                    let id = nd.id();
                                    let (lat, lon) = super::common::plain_coords(nd)?;
                                    let meta = clean_partial_metadata(
                                        element_metadata(ElementKind::Node, id, &nd.info())?,
                                        clean,
                                    );
                                    for i in regions_of(&mask) {
                                        ensure_node_capacity_local(&mut bbs[i], &mut output[i])?;
                                        bbs[i].add_node_partial(
                                            id,
                                            lat,
                                            lon,
                                            nd.tags(),
                                            meta.as_ref(),
                                        );
                                        counts[i] += 1;
                                    }
                                }
                                _ => {}
                            }
                            Ok(())
                        },
                    )?;
                    Ok(counts)
                },
                &framing,
                &mut writers,
                &mut stats,
                host,
            )?;
            host.invocation.marker("MULTI_NODE_WRITE_END");
        }
    }

    // An unindexed file's way and relation kinds hold the blobs node
    // classify saw holding them, each with its observed extent for the
    // fused planner; an indexed file's, the blobs indexdata claims for them.
    let way_blobs = kind_blobs(way_blobs, &node_blobs, unindexed, ElementKind::Way)?;
    let relation_blobs = kind_blobs(
        relation_blobs,
        &node_blobs,
        unindexed,
        ElementKind::Relation,
    )?;
    let way_schedule: Vec<ScheduledBlob> = way_blobs.iter().map(|blob| blob.entry).collect();
    let relation_schedule: Vec<ScheduledBlob> =
        relation_blobs.iter().map(|blob| blob.entry).collect();

    // Phase 2: Parallel way classification → way membership.
    //
    // Per-worker scratch (the batch builder and the way's mask) persists
    // across blocks so its capacity amortizes across the blobs each worker
    // processes. Pre-instrumentation Japan 5-region bench showed this phase
    // at 892 ms with per-block scratch allocation.
    //
    // A way's mask is the OR of its refs' node masks; the walk stops once
    // every region has matched.
    //
    let way_fused = if sorted {
        fused_blobs(
            way_blobs
                .iter()
                .map(|blob| (blob.entry, blob.claim, blob.planned(), None, None)),
        )
    } else {
        None
    };
    // Whether any region matched a way, for the unsorted write schedule.
    let mut any_way = false;
    if let Some(fused) = way_fused {
        host.invocation.marker("MULTI_WAY_FUSED_START");
        let select = super::multi_fused::MultiSelect::Ways {
            nodes: &node_members,
            all: &all_regions,
            coords,
        };
        super::multi_fused::multi_fused_pass(
            &shared_file,
            &fused,
            &select,
            n,
            clean,
            &framing,
            &mut writers,
            &mut stats,
            |s| &mut s.ways_written,
            Some(&mut way_members),
            host,
        )?;
        way_members.freeze();
        host.invocation.marker("MULTI_WAY_FUSED_END");
    } else {
        host.invocation.marker("MULTI_WAY_CLASSIFY_START");
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            &way_schedule,
            None,
            || (BatchBuilder::new(n), vec![0u64; mw]),
            |_, buffer, (builder, acc): &mut (BatchBuilder, Vec<u64>)| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut any = false;
                for w in block.ways() {
                    acc.fill(0);
                    for node_id in w.refs() {
                        if node_members.or_into(node_id, acc) && *acc == all_regions {
                            break;
                        }
                    }
                    any |= !sorted && acc.iter().any(|&word| word != 0);
                    builder.push_mask(w.id(), acc);
                }
                Ok((builder.finish(), any))
            },
            |_seq, (batch, any): (PageBatch, bool)| {
                any_way |= any;
                way_members.install(batch);
            },
            host,
        )?;
        way_members.freeze();
        host.invocation.marker("MULTI_WAY_CLASSIFY_END");

        // Phase 2 write: parallel decode, write matching ways to N writers.
        if sorted {
            host.invocation.marker("MULTI_WAY_WRITE_START");
            multi_extract_pread_write(
                &shared_file,
                &write_entries(&way_blobs, &way_members),
                n,
                |block, bbs, output, way| {
                    let mut counts = vec![0u64; n];
                    let mask = std::cell::RefCell::new(vec![0; mw]);
                    block.visit_retained(
                        |kind, id| {
                            kind == ElementKind::Way
                                && way_members.mask_into(id, &mut mask.borrow_mut())
                        },
                        |element| {
                            let mask = mask.borrow();
                            if let Element::Way(w) = &element {
                                let wid = w.id();
                                way.prepare(w, coords)?;
                                let meta = clean_partial_metadata(
                                    element_metadata(ElementKind::Way, wid, &w.info())?,
                                    clean,
                                );
                                for i in regions_of(&mask) {
                                    ensure_way_capacity_local(&mut bbs[i], &mut output[i])?;
                                    way.write(&mut bbs[i], w.tags(), meta.as_ref());
                                    counts[i] += 1;
                                }
                            }
                            Ok(())
                        },
                    )?;
                    Ok(counts)
                },
                &framing,
                &mut writers,
                &mut stats,
                |s| &mut s.ways_written,
                host,
            )?;
            host.invocation.marker("MULTI_WAY_WRITE_END");
        }
    }

    // Phase 3: Parallel relation classification → relation membership.
    //
    // A relation's mask is the OR of its node members' and way members'
    // masks (the member rule `relation_has_matched_member` applies per
    // region). Streamed per blob like the other kinds: classification reads
    // only the finished node and way memberships.
    //
    let relation_fused = if sorted {
        fused_blobs(
            relation_blobs
                .iter()
                .map(|blob| (blob.entry, blob.claim, blob.planned(), None, None)),
        )
    } else {
        None
    };
    // Whether any region matched a relation, for the unsorted write schedule.
    let mut any_relation = false;
    if let Some(fused) = relation_fused {
        // Nothing reads relation membership after this pass.
        host.invocation.marker("MULTI_REL_FUSED_START");
        let select = super::multi_fused::MultiSelect::Relations {
            nodes: &node_members,
            ways: &way_members,
            all: &all_regions,
        };
        super::multi_fused::multi_fused_pass(
            &shared_file,
            &fused,
            &select,
            n,
            clean,
            &framing,
            &mut writers,
            &mut stats,
            |s| &mut s.relations_written,
            None,
            host,
        )?;
        host.invocation.marker("MULTI_REL_FUSED_END");
    } else {
        host.invocation.marker("MULTI_REL_CLASSIFY_START");
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            &relation_schedule,
            None,
            || (BatchBuilder::new(n), vec![0u64; mw]),
            |_, buffer, (builder, acc): &mut (BatchBuilder, Vec<u64>)| {
                let buffer = buffer.for_selection()?;
                let block = buffer.classify()?;
                let mut any = false;
                for r in block.relations() {
                    acc.fill(0);
                    for member in matchable_members(r.members()) {
                        let hit = match member {
                            MatchableMember::Node(id) => node_members.or_into(id, acc),
                            MatchableMember::Way(id) => way_members.or_into(id, acc),
                        };
                        if hit && *acc == all_regions {
                            break;
                        }
                    }
                    any |= !sorted && acc.iter().any(|&word| word != 0);
                    builder.push_mask(r.id(), acc);
                }
                Ok((builder.finish(), any))
            },
            |_seq, (batch, any): (PageBatch, bool)| {
                any_relation |= any;
                relation_members.install(batch);
            },
            host,
        )?;
        relation_members.freeze();
        host.invocation.marker("MULTI_REL_CLASSIFY_END");

        // Phase 3 write: parallel decode, write matching relations to N writers.
        if sorted {
            host.invocation.marker("MULTI_REL_WRITE_START");
            multi_extract_pread_write(
                &shared_file,
                &write_entries(&relation_blobs, &relation_members),
                n,
                |block, bbs, output, _scratch| {
                    let mut counts = vec![0u64; n];
                    let mut members_buf: Vec<MemberData<'_>> = Vec::new();
                    let mask = std::cell::RefCell::new(vec![0; mw]);
                    block.visit_retained(
                        |kind, id| {
                            kind == ElementKind::Relation
                                && relation_members.mask_into(id, &mut mask.borrow_mut())
                        },
                        |element| {
                            let mask = mask.borrow();
                            if let Element::Relation(r) = &element {
                                let rid = r.id();
                                r.members_into(&mut members_buf)?;
                                let meta = clean_partial_metadata(
                                    element_metadata(ElementKind::Relation, rid, &r.info())?,
                                    clean,
                                );
                                for i in regions_of(&mask) {
                                    ensure_relation_capacity_local(&mut bbs[i], &mut output[i])?;
                                    bbs[i].add_relation_partial(
                                        rid,
                                        r.tags(),
                                        &members_buf,
                                        meta.as_ref(),
                                    );
                                    counts[i] += 1;
                                }
                            }
                            Ok(())
                        },
                    )?;
                    Ok(counts)
                },
                &framing,
                &mut writers,
                &mut stats,
                |s| &mut s.relations_written,
                host,
            )?;
            host.invocation.marker("MULTI_REL_WRITE_END");
        }
    }

    if !sorted {
        host.invocation.marker("MULTI_UNSORTED_WRITE_START");
        let observed: rustc_hash::FxHashMap<u64, KindExtents> = node_blobs
            .iter()
            .filter_map(|blob| blob.seen.map(|seen| (blob.entry.frame_start(), seen)))
            .collect();
        unsorted_write(
            input,
            file_order,
            &node_regions,
            any_way,
            any_relation,
            [&node_members, &way_members, &relation_members],
            &observed,
            clean,
            coords,
            &framing,
            &mut writers,
            &mut stats,
            host,
        )?;
        host.invocation.marker("MULTI_UNSORTED_WRITE_END");
    }

    // Flush all writers (workers already flushed their BlockBuilders per blob).
    for (writer, output) in writers.iter_mut().zip(outputs.iter()) {
        let display_path = output.destination();
        writer
            .flush()
            .map_err(|e| e.context(format!("failed to flush {}", display_path.display())))?;
    }

    // Counters: schedule sizes + cross-region totals. Parallels the single-region
    // `extract()` wrapper at the bottom of `pub fn extract` - the single-pass
    // path bypasses that wrapper, so without this block `brokkr sidecar
    // --counters` is empty for multi-extract runs.
    host.invocation.counter("multi_extract_region_count", n);
    host.invocation
        .counter("multi_extract_node_blobs", node_schedule.len());
    host.invocation
        .counter("multi_extract_way_blobs", way_schedule.len());
    host.invocation
        .counter("multi_extract_relation_blobs", relation_schedule.len());
    let total_nodes: u64 = stats.iter().map(|s| s.nodes_in_bbox).sum();
    let total_ways: u64 = stats.iter().map(|s| s.ways_written).sum();
    let total_relations: u64 = stats.iter().map(|s| s.relations_written).sum();
    host.invocation
        .counter("multi_extract_nodes_written", total_nodes);
    host.invocation
        .counter("multi_extract_ways_written", total_ways);
    host.invocation
        .counter("multi_extract_relations_written", total_relations);
    host.invocation.marker("MULTI_EXTRACT_END");

    Ok(stats)
}

/// The regions of `0..n` for which `hit` holds, as a mask of `mw` words,
/// when `wanted` (the unsorted write schedule reads it); empty otherwise, so
/// the sorted route does no work for it.
fn hit_regions(wanted: bool, mw: usize, n: usize, hit: impl Fn(usize) -> bool) -> Vec<u64> {
    if !wanted {
        return Vec::new();
    }
    let mut mask = vec![0u64; mw];
    for region in (0..n).filter(|&r| hit(r)) {
        mask[region / 64] |= 1u64 << (region % 64);
    }
    mask
}

/// Unsorted simple's write: one pass in file order over the union of the
/// regions' single-extract write schedules (`simple::extract_simple_two_pass`),
/// through the dependency engine's writer with no completion sets.
///
/// A region's single extract writes every unindexed blob, an indexed node
/// blob whose bbox claim meets the region when the region selected a node,
/// and an indexed way or relation blob when the region matched that kind.
/// The union is therefore: every unindexed blob, each admitted node blob
/// whose admission meets a region with a selected node, and the way and
/// relation blobs when any region matched that kind. The writer restricts
/// each node occurrence to its blob's admission, so a region never writes an
/// occurrence from a node blob its single extract skips.
#[allow(clippy::too_many_arguments)]
fn unsorted_write(
    input: &PinnedInput,
    file_order: Vec<(BlobDesc, Option<Box<[u64]>>)>,
    node_regions: &[u64],
    any_way: bool,
    any_relation: bool,
    [nodes, ways, relations]: [&Membership; 3],
    observed: &rustc_hash::FxHashMap<u64, KindExtents>,
    clean: &crate::cat::CleanAttrs,
    coords: crate::owned::WayCoords,
    framing: &RegionFraming<'_>,
    writers: &mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &mut [ExtractStats],
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let n = writers.len();
    // An unindexed blob is written when one of its observed kind extents
    // may hold a member of that kind's final membership (`observed`, by
    // frame): one written for none would select nothing and be checked only
    // as node classify already checked it, empty dense messages included.
    let may_write = |desc: &BlobDesc| -> Result<bool> {
        let seen = observed.get(&desc.frame_offset).ok_or_else(|| {
            crate::error::Error::internal("multi-extract: an unindexed blob was not observed")
        })?;
        Ok([
            (seen.nodes, nodes),
            (seen.ways, ways),
            (seen.relations, relations),
        ]
        .into_iter()
        .any(|(extent, members)| {
            extent.is_some_and(|(lo, hi)| super::common::MayHold::may_hold(members, lo, hi))
        }))
    };
    let mut unobserved = None;
    let (schedule, admit): (Vec<_>, Vec<_>) = file_order
        .into_iter()
        .filter(|(desc, admit)| match desc.kind {
            None => may_write(desc).unwrap_or_else(|e| {
                unobserved.get_or_insert(e);
                false
            }),
            Some(ElementKind::Node) => admit.as_deref().map_or_else(
                || node_regions.iter().any(|&word| word != 0),
                |admit| admit.iter().zip(node_regions).any(|(a, r)| a & r != 0),
            ),
            Some(ElementKind::Way) => any_way,
            Some(ElementKind::Relation) => any_relation,
        })
        .unzip();
    if let Some(e) = unobserved {
        return Err(e);
    }
    let empty = Membership::new(n);
    let sets = super::multi_dep::WriteSets {
        spatial: nodes,
        way_nodes: &empty,
        relation_nodes: &empty,
        matched_way: ways,
        extra_way: &empty,
        relations,
        mw: mask_words(n),
        clean,
        coords,
        strategy: "simple",
    };
    host.invocation
        .counter("multi_extract_write_blobs", schedule.len());
    super::multi_dep::write_pass(
        input,
        &schedule,
        Some(&admit),
        &sets,
        framing,
        writers,
        stats,
        super::multi_dep::RetainedBlobs::default(),
        host,
    )
}

// ---------------------------------------------------------------------------
// Pieces shared with the dependency engine (multi_dep.rs)
// ---------------------------------------------------------------------------

/// The multi-region run's leading `OsmHeader`, read as a single extract
/// reads it (`leading_header`): an empty input, a leading data blob or an
/// unreadable first blob is refused here, as each single extract would
/// refuse it. Every input takes the shared run, sorted or not.
pub(super) fn probe_header(
    input: &PinnedInput,
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<crate::HeaderBlock> {
    let mut reader = crate::BlobReader::open_in(input, direct_io, host)?;
    let blob = reader.leading_header()?;
    let source = reader.source().cloned();
    blob.to_headerblock()
        .map_err(|e| blob.locate_error(source.as_ref(), e))
}

/// The smallest box holding every region's blob-selection box, for the
/// blob-level spatial skip.
pub(super) fn union_bbox(bbox_ints: &[BboxInt]) -> BboxInt {
    BboxInt {
        min_lon: bbox_ints
            .iter()
            .map(|b| b.min_lon)
            .min()
            .unwrap_or(i32::MIN),
        min_lat: bbox_ints
            .iter()
            .map(|b| b.min_lat)
            .min()
            .unwrap_or(i32::MIN),
        max_lon: bbox_ints
            .iter()
            .map(|b| b.max_lon)
            .max()
            .unwrap_or(i32::MAX),
        max_lat: bbox_ints
            .iter()
            .map(|b| b.max_lat)
            .max()
            .unwrap_or(i32::MAX),
    }
}

/// The regions a node blob is read for: those whose blob-selection box
/// (`bbox_ints`, `BboxInt::from_bbox`, the box a single-region extract of
/// every strategy admits node blobs by) meets the blob's claimed bbox.
/// `None` means every region: no claim, no bbox in it, or every box met,
/// the normal case at scale, where an ID-sorted node blob is near
/// planet-wide. `Some` of an all-zero mask means no region; the caller
/// drops such a blob, which only the union box admitted (it lies between
/// regions), as every single extract skips it.
///
/// The multi passes admit node blobs by the union of the boxes, so this
/// mask is what keeps each region to its single extract's schedule: an
/// occurrence in the blob is classified for, and written to, only the
/// regions it admits. Without it a node ID repeated in two blobs of
/// disjoint claimed bboxes (history-shaped input) was written to a region
/// from a blob that region's single extract never reads, and an
/// understated bbox claim let a region classify nodes its single extract
/// skips unread.
pub(super) fn node_blob_regions(
    bbox_ints: &[BboxInt],
    claim: Option<&crate::blob_meta::BlobIndex>,
) -> Option<Box<[u64]>> {
    let blob = claim?.bbox.as_ref()?;
    let mut mask = vec![0u64; mask_words(bbox_ints.len())];
    let mut every = true;
    for (region, b) in bbox_ints.iter().enumerate() {
        if crate::BlobBbox::new(b.min_lat, b.max_lat, b.min_lon, b.max_lon).intersects(blob) {
            mask[region / 64] |= 1u64 << (region % 64);
        } else {
            every = false;
        }
    }
    (!every).then(|| mask.into_boxed_slice())
}

/// The N sync-mode output writers, each with its region's header written,
/// and the pool-side framing that feeds them.
///
/// Each owns a 256 KiB buffer; publication syncs each staged output after
/// the final flush. The writers only copy frames: compression runs inside
/// the ordered pool's tasks (`RegionFraming`), so all N regions share the
/// pool's one task window and its ordinal order is each region's block
/// order. Compressing on the consumer thread made every write phase run at
/// 2-3 cores with the workers parked on result send (planet 5-region: 613 s
/// of write phases, 608 s of it compression). N pipelined writers would
/// instead give each region its own permits, delivery window and writer
/// thread - N buffering allowances for one stream of tasks.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub(super) fn open_region_writers<'a>(
    header: &crate::HeaderBlock,
    regions: &[Region],
    outputs: &'a crate::output::BoundOutputSet,
    set_bounds: bool,
    coords: crate::owned::WayCoords,
    compression: Compression,
    overrides: &HeaderOverrides,
    host: &'a crate::host::Entered<'_>,
) -> Result<(
    Vec<PbfWriter<std::io::BufWriter<std::fs::File>>>,
    RegionFraming<'a>,
)> {
    let mut writers = Vec::with_capacity(regions.len());
    for (region, output) in regions.iter().zip(outputs.iter()) {
        let bbox = region.bbox();
        let header_bytes = super::super::output_header::build_one(
            header,
            &super::output_facts(set_bounds, bbox, coords),
            overrides,
            host,
        )?
        .bytes;
        // The session and the writer under the run's one token.
        let mut w = output.sync_pbf_writer(compression)?;
        // The writer names its output in any error it returns.
        w.write_header(&header_bytes)?;
        writers.push(w);
    }
    Ok((writers, RegionFraming::new(outputs, compression, host)))
}

// ---------------------------------------------------------------------------
// Parallel batch infrastructure
// ---------------------------------------------------------------------------

/// One node blob of the node pass: its schedule entry (which also locates
/// its raw frame for passthrough) and its passthrough state.
struct NodeBlob {
    entry: ScheduledBlob,
    /// The blob's indexdata claim, for the fused pass's gate and exact check.
    claim: Option<crate::blob_meta::BlobIndex>,
    /// The regions the blob is read for (`node_blob_regions`; `None` for
    /// every region): its occurrences are classified for and written to
    /// these alone, on the fused and the two-phase form.
    admit: Option<Box<[u64]>>,
    /// The regions whose inside box holds the indexdata bbox claim
    /// (`raw_candidates`); `None` for none.
    candidates: Option<Box<[u64]>>,
    /// Set after node classify for a candidate that verified for at least
    /// one region.
    raw: Option<RawCopy>,
    /// On an unindexed file, set after node classify: the kinds the blob
    /// holds and their ID extents, which route and plan the later kinds.
    seen: Option<KindExtents>,
}

impl NodeBlob {
    /// The regions the write pass rebuilds the blob for: those it is read
    /// for, less those it is copied raw to.
    fn rebuild_admit(&self) -> Option<&[u64]> {
        match &self.raw {
            Some(raw) => Some(&raw.rebuild),
            None => self.admit.as_deref(),
        }
    }

    /// Whether every region the blob is read for copies it raw, so the
    /// write pass does not decode it.
    fn raw_everywhere(&self) -> bool {
        self.raw
            .as_ref()
            .is_some_and(|raw| raw.rebuild.iter().all(|&word| word == 0))
    }
}

/// A verified candidate's raw destinations: the regions whose single
/// extract would copy the blob raw (DenseNodes alone, every occurrence in
/// the region by its own coordinates), and the rest it is read for.
struct RawCopy {
    /// Regions the input frame is copied to.
    mask: Box<[u64]>,
    /// Regions read for and not copied to; the write pass rebuilds these.
    rebuild: Box<[u64]>,
    /// The node occurrences classify observed, each raw region's count.
    nodes: u64,
}

impl RawCopy {
    fn new(mask: Box<[u64]>, nodes: u64, admit: Option<&[u64]>, n: usize) -> Self {
        let read = admit.map_or_else(|| full_mask(n), <[u64]>::to_vec);
        let rebuild = read
            .iter()
            .zip(mask.iter())
            .map(|(r, m)| r & !m)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            mask,
            rebuild,
            nodes,
        }
    }
}

/// The regions a node blob is a raw-copy candidate for, as each single
/// extract nominates: a bbox region (a polygon can exclude nodes inside its
/// bbox) whose inside box holds the blob's claimed bbox. `None` for none.
/// The caller passes no claim under cleaning, which rewrites metadata a raw
/// frame carries.
fn raw_candidates(
    inside_bbox_ints: &[BboxInt],
    regions: &[Region],
    claim: &crate::blob_meta::BlobIndex,
) -> Option<Box<[u64]>> {
    let blob_bbox = claim.bbox.as_ref()?;
    let mut mask = vec![0u64; mask_words(regions.len())];
    let mut any = false;
    for (region, (bi, r)) in inside_bbox_ints.iter().zip(regions).enumerate() {
        if matches!(r, Region::Bbox(_))
            && crate::BlobBbox::new(bi.min_lat, bi.max_lat, bi.min_lon, bi.max_lon)
                .contains(blob_bbox)
        {
            mask[region / 64] |= 1u64 << (region % 64);
            any = true;
        }
    }
    any.then(|| mask.into_boxed_slice())
}

/// A candidate's verified regions and its observed node count.
type Verified = (Box<[u64]>, u64);

/// One node blob's classification: its membership batch, its verified raw
/// regions, the regions it hit, and (an unindexed file only) what it holds.
type NodeClassified = (PageBatch, Option<Verified>, Vec<u64>, Option<KindExtents>);

/// The candidate regions holding every one of a blob's `observed` node
/// occurrences (`hits(region)` counts the region's occurrence hits), with
/// `observed`; `None` when none does. The caller has proved the payload is
/// DenseNodes alone.
fn verified_regions(
    candidates: &[u64],
    hits: impl Fn(usize) -> usize,
    observed: usize,
) -> Option<Verified> {
    let mut mask = vec![0u64; candidates.len()];
    let mut any = false;
    for region in regions_of(candidates) {
        if hits(region) == observed {
            mask[region / 64] |= 1u64 << (region % 64);
            any = true;
        }
    }
    any.then(|| (mask.into_boxed_slice(), observed as u64))
}

/// One way or relation blob: its schedule entry, its indexdata claim, and
/// on an unindexed file the extent of its kind node classify observed.
#[derive(Clone, Copy)]
struct KindBlob {
    entry: ScheduledBlob,
    claim: Option<crate::blob_meta::BlobIndex>,
    range: Option<(i64, i64)>,
}

impl KindBlob {
    /// The range the fused planner plans the blob by.
    fn planned(&self) -> Option<(i64, i64)> {
        self.range.or(self.claim.map(|c| (c.min_id, c.max_id)))
    }
}

/// `classify` for a node phase: on an unindexed file the observing classify,
/// with the later kinds' extents and the write pass's checks on empty dense
/// messages, since the write phases routed by the observation may never read
/// a blob.
fn classify_for(
    buffer: &SelectionBlock,
    unindexed: bool,
) -> Result<(
    ClassificationBlock<'_>,
    Option<crate::scan::classify::LaterKinds>,
)> {
    if unindexed {
        let (block, later) = buffer.classify_observing()?;
        Ok((block, Some(later)))
    } else {
        Ok((buffer.classify()?, None))
    }
}

/// The fused pass's blobs and overlap components for a kind the planner
/// admits (`fused::components`), else `None`: the kind then runs the
/// classify-then-write form. Each item is a blob's entry, claim, planned
/// range (its claim's, or on an unindexed file the extent of the kind node
/// classify observed in it), raw-copy candidates and admission.
fn fused_blobs<'a>(
    blobs: impl ExactSizeIterator<
        Item = (
            ScheduledBlob,
            Option<crate::blob_meta::BlobIndex>,
            Option<(i64, i64)>,
            Option<&'a [u64]>,
            Option<&'a [u64]>,
        ),
    > + Clone,
) -> Option<super::multi_fused::FusedKind<'a>> {
    let components = super::fused::components(blobs.clone().map(|(_, _, range, _, _)| range))?;
    let blobs = blobs
        .map(
            |(entry, claim, _, candidates, admit)| super::multi_fused::FusedBlob {
                entry,
                claim,
                candidates,
                admit,
            },
        )
        .collect();
    Some(super::multi_fused::FusedKind { blobs, components })
}

/// The node write of a sorted unindexed file: the node phase's output, in
/// file order, from the blobs whose observed node extent may hold a node a
/// region selected (a walk over any other would select nothing and check
/// only what the observing classify already checked), with the per-region
/// frames node classify kept for blobs whose extent meets no other node
/// blob's taken from memory instead of a reread. Such blobs carry no
/// admission, raw-copy candidates or raw copy, so the shared write pass
/// with only the node membership writes exactly the node phase's output.
#[allow(clippy::too_many_arguments)]
fn observed_node_write(
    input: &PinnedInput,
    node_blobs: &[NodeBlob],
    node_members: &Membership,
    mut retained: super::multi_dep::RetainedBlobs,
    clean: &crate::cat::CleanAttrs,
    coords: crate::owned::WayCoords,
    framing: &RegionFraming<'_>,
    writers: &mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &mut [ExtractStats],
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let desc_of = |entry: ScheduledBlob| BlobDesc {
        frame_offset: entry.frame_start(),
        frame_size: entry.frame_size(),
        offset: entry.data_offset(),
        size: entry.data_size(),
        kind: None,
        bbox: None,
        index: None,
        passthrough: Passthrough::No,
    };
    // Isolation against every observed node extent, no-hit and unkept blobs
    // included: a blob sharing a node ID with another needs the union of
    // both blobs' selections, which only the write pass has.
    let all: Vec<BlobDesc> = node_blobs.iter().map(|blob| desc_of(blob.entry)).collect();
    let extents: Vec<crate::scan::classify::Extent> = node_blobs
        .iter()
        .map(|blob| blob.seen.and_then(|seen| seen.nodes))
        .collect();
    super::node_frames::retain_isolated(&extents, &all, &mut retained);
    let schedule: Vec<BlobDesc> = node_blobs
        .iter()
        .filter(|blob| {
            blob.seen
                .and_then(|seen| seen.nodes)
                .is_some_and(|(lo, hi)| super::common::MayHold::may_hold(node_members, lo, hi))
        })
        .map(|blob| desc_of(blob.entry))
        .collect();
    let n = writers.len();
    let empty = Membership::new(n);
    let sets = super::multi_dep::WriteSets {
        spatial: node_members,
        way_nodes: &empty,
        relation_nodes: &empty,
        matched_way: &empty,
        extra_way: &empty,
        relations: &empty,
        mw: mask_words(n),
        clean,
        coords,
        strategy: "simple",
    };
    super::multi_dep::write_pass(
        input, &schedule, None, &sets, framing, writers, stats, retained, host,
    )
}

/// The entries a kind's write pass reads once its membership is final:
/// every blob of an indexed file, and of an unindexed one the blobs whose
/// observed extent of the kind may hold a member (a write over any other
/// would select nothing and check only what node classify already checked).
fn write_entries(blobs: &[KindBlob], members: &Membership) -> Vec<ScheduledBlob> {
    blobs
        .iter()
        .filter(|blob| {
            blob.range
                .is_none_or(|(lo, hi)| super::common::MayHold::may_hold(members, lo, hi))
        })
        .map(|blob| blob.entry)
        .collect()
}

/// One kind's blobs after node classify: the walk's claimed ones on an
/// indexed file, else the node blobs node classify saw holding `kind`,
/// claimless, each with its extent of it (the walk listed none for an
/// unindexed file).
fn kind_blobs(
    blobs: Vec<KindBlob>,
    node_blobs: &[NodeBlob],
    unindexed: bool,
    kind: ElementKind,
) -> Result<Vec<KindBlob>> {
    if !unindexed {
        return Ok(blobs);
    }
    if !blobs.is_empty() {
        return Err(crate::error::Error::internal(
            "multi-extract: an unindexed file's walk listed claimed blobs",
        ));
    }
    node_blobs
        .iter()
        .filter_map(|blob| match blob.seen {
            Some(seen) => seen.of(kind).map(|range| {
                Ok(KindBlob {
                    entry: blob.entry,
                    claim: None,
                    range: Some(range),
                })
            }),
            None => Some(Err(crate::error::Error::internal(
                "multi-extract: an unindexed blob was not observed",
            ))),
        })
        .collect()
}

/// Node write phase with raw passthrough for verified blobs.
///
/// A verified blob's input frame goes to each region it verified for,
/// counted by the node count classify observed. A blob copied raw to every
/// region it is read for is not decoded; any other goes through the
/// parallel decode workers, which rebuild it only for the regions not
/// copied to. Workers compress and frame the decoded blobs' per-region
/// blocks; both streams are interleaved in sequence order by the ordered
/// pool.
#[allow(clippy::too_many_lines)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn multi_extract_pread_write_nodes<F>(
    input: &InputFile,
    blobs: &[NodeBlob],
    n: usize,
    block_fn: F,
    framing: &RegionFraming<'_>,
    writers: &mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &mut [ExtractStats],
    host: &crate::host::Entered<'_>,
) -> Result<()>
where
    F: Fn(
            &SelectionBlock,
            Option<&[u64]>,
            &mut Vec<BlockBuilder>,
            &mut Vec<Vec<OwnedBlock>>,
            &mut crate::owned::WayScratch,
        ) -> crate::Result<Vec<u64>>
        + Send
        + Sync,
{
    // Blobs copied raw to every region they are read for skip decode
    // entirely - the consumer writes their raw frame between the decoded
    // ones. Other blobs go through the parallel decode workers.
    let decode_at =
        crate::ordered_pool::DecodeSchedule::from_items(blobs, |blob| !blob.raw_everywhere());

    let pt = decode_at.passthrough_count();
    if pt > 0 {
        let dc = decode_at.decode_count();
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "extract.multi.node_blobs",
            "  node blobs: {pt} passthrough, {dc} decoded"
        );
    }

    let decode_threads = crate::host::sized_workers(
        &*host.resources,
        crate::tunables::DECODE_WORKERS_RESERVED,
        crate::tunables::DECODE_WORKERS_MIN,
        crate::tunables::DECODE_WORKERS_FALLBACK,
    );
    let decode_at = &decode_at;
    let mut consumer = MultiNodeConsumer {
        interleaved: crate::ordered_pool::Interleaved::new(decode_at),
        decode_at,
        blobs,
        input,
        frame_buf: crate::read::read_buf::ReadBuf::default(),
        writers,
        stats,
        cancel: &host.invocation,
    };
    let mut workers = vec![(); decode_threads];
    crate::ordered_pool::run_ordered(
        consumer.interleaved.decode_count(),
        &mut workers,
        crate::ordered_pool::PoolConfig {
            window: crate::ordered_pool::default_window(decode_threads),
            cancel: &host.invocation,
            waits: crate::ordered_pool::Waits::default(),
        },
        |_| MultiLocal::new(n, &host.invocation),
        |(), local: &mut MultiLocal, ordinal| {
            let blob = &blobs[decode_at.position(ordinal)];
            let entry = &blob.entry;
            let block = local.decode(input, entry, &host.invocation)?;
            local
                .classify(&block, blob.rebuild_admit(), n, &block_fn, framing)
                .map_err(|e| input.locate_blob(entry, e))
        },
        &mut consumer,
    )?;
    for position in consumer.interleaved.rest() {
        consumer.passthrough(position)?;
    }
    Ok(())
}

/// One multi-extract worker's thread-local state: per-region builders and
/// output, plus the decode scratch.
struct MultiLocal {
    read_buf: crate::read::read_buf::ReadBuf,
    bbs: Vec<BlockBuilder>,
    output: Vec<Vec<OwnedBlock>>,
    pool: std::sync::Arc<crate::blob::DecompressPool>,
    st_scratch: Vec<(u32, u32)>,
    gr_scratch: Vec<(u32, u32)>,
    way: crate::owned::WayScratch,
}

impl MultiLocal {
    fn new(n: usize, invocation: &crate::host::Recorder) -> Self {
        Self {
            read_buf: crate::read::read_buf::ReadBuf::default(),
            bbs: (0..n).map(|_| BlockBuilder::new()).collect(),
            output: (0..n).map(|_| Vec::new()).collect(),
            pool: crate::blob::DecompressPool::new(invocation),
            st_scratch: Vec::new(),
            gr_scratch: Vec::new(),
            way: crate::owned::WayScratch::default(),
        }
    }

    /// pread, decompress and parse `entry`, located with the input on failure.
    /// The read buffer follows its retention limit once the blob is
    /// decompressed (read/read_buf.rs).
    fn decode(
        &mut self,
        input: &InputFile,
        entry: &ScheduledBlob,
        invocation: &crate::host::Recorder,
    ) -> Result<SelectionBlock> {
        let block = (|| {
            let raw = self.read_buf.read_exact_at(
                &**input.file(),
                entry.data_offset(),
                entry.data_size(),
            )?;
            let mut buf = crate::blob::pool_get(Some(&self.pool), 0);
            crate::blob::decompress_blob_raw_into(raw, &mut buf)?;
            BlockBuffer::new(
                buf,
                Some(&self.pool),
                &mut self.st_scratch,
                &mut self.gr_scratch,
                None,
            )
            .for_selection()
        })()
        .map_err(|e| input.locate_blob(entry, e));
        self.read_buf.release_outlier(invocation);
        block
    }

    /// Classify `block` against the N regions and take each region's blocks.
    fn classify<F>(
        &mut self,
        block: &SelectionBlock,
        admit: Option<&[u64]>,
        n: usize,
        block_fn: &F,
        framing: &RegionFraming<'_>,
    ) -> crate::Result<RegionFrames>
    where
        F: Fn(
            &SelectionBlock,
            Option<&[u64]>,
            &mut Vec<BlockBuilder>,
            &mut Vec<Vec<OwnedBlock>>,
            &mut crate::owned::WayScratch,
        ) -> crate::Result<Vec<u64>>,
    {
        for v in &mut self.output {
            v.clear();
        }
        let counts = block_fn(block, admit, &mut self.bbs, &mut self.output, &mut self.way)?;
        for i in 0..n {
            flush_local(&mut self.bbs[i], &mut self.output[i])?;
        }
        let mut frames = Vec::with_capacity(n);
        for (i, blocks) in self.output.iter_mut().enumerate() {
            frames.push(framing.frame_region(i, blocks.drain(..))?);
        }
        Ok((frames, counts))
    }
}

/// One task's output: each region's framed blobs, in region order and
/// block order within a region, and each region's element count.
pub(super) type RegionFrames = (Vec<Vec<Vec<u8>>>, Vec<u64>);

/// Compression and framing of the regions' blocks inside the pool's tasks.
///
/// The bytes are the sync writer's own: both go through the one framing
/// core with the block's given index, tagdata and way members. A frame
/// travels as one whole owned buffer, the pipelined framing's shape.
///
/// The pool's window is the regions' one shared bound: a task carries every
/// region's frames for its input blob and returns its credit only once the
/// consumer has handed all of them to the writers. It counts tasks, not
/// bytes; a slot holds that blob's whole framed fanout.
///
/// Re-decoding and packing rebuilt tails across source blobs cut bytes.
/// The warm write path took longer with both the synchronous packer and
/// shared output workers. See reference/performance/extract.md.
pub(super) struct RegionFraming<'a> {
    compression: Compression,
    destinations: Vec<&'a std::path::Path>,
    invocation: &'a crate::host::Recorder,
}

impl<'a> RegionFraming<'a> {
    pub(super) fn new(
        outputs: &'a crate::output::BoundOutputSet,
        compression: Compression,
        host: &'a crate::host::Entered<'_>,
    ) -> Self {
        Self {
            compression,
            destinations: outputs
                .iter()
                .map(crate::output::BoundOutput::destination)
                .collect(),
            invocation: &host.invocation,
        }
    }

    /// Frame region `region`'s blocks, consuming each as it is framed so a
    /// task never holds the uncompressed and framed copies of all its
    /// blocks at once. Checks cancellation before each frame; a framing
    /// error names the region's output.
    pub(super) fn frame_region(
        &self,
        region: usize,
        blocks: impl Iterator<Item = OwnedBlock>,
    ) -> Result<Vec<Vec<u8>>> {
        let mut frames = Vec::new();
        for block in blocks {
            self.invocation.check()?;
            let OwnedBlock {
                bytes,
                index,
                tagdata,
                way_members,
            } = block;
            match self.frame(&bytes, &index, tagdata.as_deref(), way_members.as_deref()) {
                Ok(frame) => frames.push(frame),
                Err(error) if crate::commands::is_block_overflow(&error) => {
                    // The writer refused the block as too large: cut it
                    // between elements (`commands/split.rs`) and frame each
                    // piece; a block no plan fits keeps the refusal.
                    let limits = crate::commands::split::Limits::new(self.compression);
                    let cut = crate::commands::split::cut(
                        &bytes,
                        index.kind,
                        index.count,
                        way_members.as_deref(),
                        &limits,
                        &mut |piece, _| {
                            self.invocation.check()?;
                            frames.push(self.frame(
                                &piece.bytes,
                                &piece.index,
                                piece.tagdata.as_deref(),
                                piece.way_members.as_deref(),
                            )?);
                            Ok(())
                        },
                    )
                    .map_err(|e| e.writing(self.destinations[region]))?;
                    if !cut {
                        return Err(error.writing(self.destinations[region]));
                    }
                }
                Err(error) => return Err(error.writing(self.destinations[region])),
            }
            drop(bytes);
        }
        Ok(frames)
    }

    fn frame(
        &self,
        bytes: &[u8],
        index: &crate::blob_meta::BlobIndex,
        tagdata: Option<&[u8]>,
        way_members: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let indexdata = index.serialize();
        crate::writer::frame_blob_pipelined(
            bytes,
            &self.compression,
            Some(indexdata.as_slice()),
            tagdata,
            way_members,
            &self.invocation.metrics().writer,
        )
    }
}

/// Write one decoded blob's per-region frames to the N writers, adding each
/// region's count through `stat_field`.
pub(super) fn write_regions(
    (region_frames, counts): RegionFrames,
    writers: &mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &mut [ExtractStats],
    stat_field: fn(&mut ExtractStats) -> &mut u64,
) -> Result<()> {
    for (i, frames) in region_frames.into_iter().enumerate() {
        *stat_field(&mut stats[i]) += counts[i];
        for frame in frames {
            writers[i].write_raw_owned(frame)?;
        }
    }
    Ok(())
}

/// The node pass's consumer: decoded per-region blocks and verified
/// passthrough frames, merged in schedule order.
///
/// A raw frame keeps the input's BlobHeader, sidecars included: verified
/// passthrough proved region membership, not that the header is true, so a
/// false `count` or ID range carries into every region's output (see the
/// matching note in `common::pread_execute`).
struct MultiNodeConsumer<'a> {
    interleaved: crate::ordered_pool::Interleaved<'a>,
    decode_at: &'a crate::ordered_pool::DecodeSchedule,
    blobs: &'a [NodeBlob],
    input: &'a InputFile,
    frame_buf: crate::read::read_buf::ReadBuf,
    writers: &'a mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &'a mut [ExtractStats],
    cancel: &'a crate::host::Recorder,
}

impl MultiNodeConsumer<'_> {
    /// Copy the verified raw frame at schedule position `position` to each
    /// region it verified for.
    fn passthrough(&mut self, position: usize) -> Result<()> {
        self.cancel.check()?;
        let blob = &self.blobs[position];
        let Some(raw) = &blob.raw else {
            return Err(crate::error::Error::internal(
                "multi-extract: a decode blob was scheduled as passthrough",
            ));
        };
        // This rereads the frame classify verified, from the same schedule
        // entry, so on an input unchanged during the run the copy is the body
        // classify decoded. An in-place rewrite of the input between the two
        // reads would copy bytes nobody verified, credited with classify's
        // membership and count; that is outside the stable-input contract
        // every multipass route shares (a pin identifies a file, it is not a
        // snapshot: read/input.rs, reference/pipeline.md), and the decode
        // route has the same exposure through its frozen membership. Not
        // guarded on purpose: carrying the frame would retain every verified
        // candidate of the kind across the classify-to-write boundary, and a
        // recheck would only cover part of the frame or cost a per-byte hash.
        let frame_start = blob.entry.frame_start();
        let frame = self
            .frame_buf
            .read_exact_at(&**self.input.file(), frame_start, blob.entry.frame_size())
            .map_err(|e| self.input.locate_at(frame_start, e.into()))?;
        for region in regions_of(&raw.mask) {
            self.cancel.check()?;
            self.writers[region].write_raw(frame)?;
            self.stats[region].nodes_in_bbox += raw.nodes;
        }
        // Every region has its copy; the frame buffer follows its retention
        // limit (read/read_buf.rs).
        self.frame_buf.release_outlier(self.cancel);
        Ok(())
    }
}

impl crate::ordered_pool::OrderedConsumer<RegionFrames> for MultiNodeConsumer<'_> {
    fn before_item(&mut self, ordinal: usize) -> crate::Result<()> {
        for position in self.interleaved.before(ordinal) {
            self.passthrough(position)?;
        }
        Ok(())
    }

    fn consume(&mut self, ordinal: usize, item: RegionFrames) -> crate::Result<()> {
        // A decoded blob copied raw to some regions: their copies belong to
        // this schedule position (`before_item` covers only skipped ones).
        // The rebuild skipped those regions, so each writer gets one form.
        let position = self.decode_at.position(ordinal);
        if self.blobs[position].raw.is_some() {
            self.passthrough(position)?;
        }
        write_regions(item, self.writers, self.stats, |s| &mut s.nodes_in_bbox)
    }
}

/// Multi-region pread-from-workers write pass.
///
/// Workers pread blob data, decompress, frame a selective block, then call
/// the provided closure to classify elements against N regions and produce
/// N × `Vec<OwnedBlock>`, then compress and frame those blocks
/// (`RegionFraming`). The consumer copies each region's frames to its
/// writer in sequence order.
#[allow(clippy::too_many_lines)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn multi_extract_pread_write<F>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    n: usize,
    block_fn: F,
    framing: &RegionFraming<'_>,
    writers: &mut [PbfWriter<std::io::BufWriter<std::fs::File>>],
    stats: &mut [ExtractStats],
    stat_field: fn(&mut ExtractStats) -> &mut u64,
    host: &crate::host::Entered<'_>,
) -> Result<()>
where
    F: Fn(
            &SelectionBlock,
            &mut Vec<BlockBuilder>,
            &mut Vec<Vec<OwnedBlock>>,
            &mut crate::owned::WayScratch,
        ) -> crate::Result<Vec<u64>>
        + Send
        + Sync,
{
    // The ordered classify pool: per-region results in schedule order,
    // bounded by its window. Each worker keeps its per-region builders,
    // output vectors and ID scratch across blobs, built on its own thread.
    // Way and relation blobs have no spatial admission: every region reads
    // them.
    let block_fn =
        |block: &SelectionBlock,
         _admit: Option<&[u64]>,
         bbs: &mut Vec<BlockBuilder>,
         output: &mut Vec<Vec<OwnedBlock>>,
         way: &mut crate::owned::WayScratch| block_fn(block, bbs, output, way);
    crate::scan::classify::parallel_project_phase_ordered(
        input,
        schedule,
        None,
        None,
        || MultiLocal::new(n, &host.invocation),
        |buffer, local: &mut MultiLocal| {
            local.classify(&buffer.for_selection()?, None, n, &block_fn, framing)
        },
        |_position, item| write_regions(item, writers, stats, stat_field),
        host,
    )
}
