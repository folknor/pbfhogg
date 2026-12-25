//! The fallback for an unindexed input: a node pass of its own that fills the
//! sparse store, then a full decode and re-encode of every blob.

use crate::ElementReader;
use crate::block_builder::BlockBuilder;
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{flush_local, writer_from_header};
use crate::commands::way_locations::sparse::{Pass1Counters, SparseArrayIndex, StoreBuild};
use crate::commands::way_locations::{
    NodeIndex, Stats, altw_output_facts, fit_output, process_block,
};
use crate::error::Result;
use crate::idset::IdSet;
use crate::read::input::PinnedInput;
use crate::write::{OutputBackend, WriteOptions};

/// Build the rank-indexed flat sparse array index from node blobs, as a pass
/// of its own. Only the decode-all fallback (unindexed input under `--force`)
/// runs it: the indexed path fills the same store inside its node output pass
/// (`passthrough::write_output_passthrough`), so each node blob is
/// decompressed once for both.
///
/// Steps:
///   1. `referenced.into_ranked()` builds the rank index (~100 MB at
///      planet) and freezes the set.
///   2. Pre-allocate a `total * 8`-byte temp file via `set_len`,
///      mmap it `MmapMut`.
///   3. `parallel_scan_blobs_raw` over node blobs: workers extract
///      `(id, lat, lon)` tuples via `scan::node::extract_node_tuples`
///      (wire-only, no `PrimitiveBlock`). Each worker stores 8 bytes
///      into the mmap at `referenced.numeric_rank_if_set(id) << 3` for every
///      referenced id, via `AtomicU64::swap(Relaxed)`. Workers do
///      not coordinate beyond the shared `&RankedIdSet` and
///      `SharedSparseWriter`.
///      Duplicate node IDs can touch the same rank more than once; the
///      swap keeps those writes race-free and refuses a pair that
///      disagrees, so no coordinate is picked by worker timing.
///   4. Wrap the mmap into `SparseArrayIndex`, return.
///
/// This scan uses the buffered handle opened by the schedule's
/// `HeaderWalker::open`, regardless of the direct-read option. The worker pool reads
/// through `ReadBuf`, which handles alignment for direct inputs.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
fn build_node_index(
    input: &PinnedInput,
    scratch: &crate::scratch::RunScratch,
    referenced: IdSet,
    host: &crate::host::Entered<'_>,
) -> Result<SparseArrayIndex> {
    let mut store = StoreBuild::create(scratch, referenced, host)?;
    let counters = Pass1Counters::new();
    let sink = store.sink(&counters);

    // Every node blob is decoded here, so each one's claim is held to what
    // it holds: no foreign kind (the scanner reads only nodes, so a way or
    // relation under a node claim is one no pass would see), and the exact
    // range and count (a passed-through node blob's count is the run's
    // statistics, and its header is copied into the output). Order is not
    // checked: the rank-indexed store takes nodes in any order, and the
    // output carries the input's sorted claim unchecked by decision (see
    // `altw_output_facts`), so no order verdict is wanted here either.
    let (schedule, claims, shared_input) =
        crate::scan::classify::build_classify_schedule_with_claims(
            input,
            Some(crate::ElementKind::Node),
            host,
        )?;
    let claims_ref = &claims;
    let sink = &sink;
    type Scratch = (Vec<crate::scan::node::NodeTuple>, Vec<(usize, usize)>);
    crate::scan::classify::parallel_scan_blobs_raw(
        &shared_input,
        &schedule,
        None,
        || -> Scratch { (Vec::new(), Vec::new()) },
        |position, decompressed, (tuples, group_starts), gate| {
            // The blob is decoded into tuples first and the store written
            // after, not fed from the scanner's callback: a shared slot
            // write must wait for `gate.admit`, which needs the whole blob's
            // kinds, so the tuple buffer is what keeps admission ahead of
            // every shared write. Each node is ranked from scratch with
            // `numeric_rank_if_set`; a per-blob merge cursor over
            // `iter_numeric_from` seeded with `numeric_rank` was measured
            // neutral (japan, pass 1 597 and 592 ms against 608 and 597 ms
            // at 406d8e1f, bygg; see the add-locations-to-ways performance
            // record): pass 1 is decode-bound and rank arithmetic is not
            // what it waits on.
            tuples.clear();
            let kinds = crate::scan::node::extract_node_tuples(decompressed, tuples, group_starts)?;
            let admitted = gate.admit(kinds)?;
            sink.store_blob(tuples, claims_ref[position].as_ref())?;
            Ok((admitted, ()))
        },
        |_seq, ()| {},
        host,
    )?;

    Ok(store.finish(&counters, host))
}

/// Fill the store from `referenced`, then rewrite the whole input with it
/// (`way_locations::run_join`'s `write`).
#[allow(clippy::too_many_arguments)]
pub(super) fn write_output(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    referenced: IdSet,
    keep_untagged_nodes: bool,
    relation_member_node_ids: Option<&IdSet>,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<Stats> {
    host.invocation.marker("ALTW_PASS1_START");
    let index = build_node_index(input, scratch, referenced, host)?;
    host.invocation.marker("ALTW_PASS1_END");
    host.invocation.marker("ALTW_PASS2_START");
    let stats = write_output_decode_all(
        input,
        output,
        &index,
        keep_untagged_nodes,
        relation_member_node_ids,
        write,
        overrides,
        host,
    )?;
    host.invocation.marker("ALTW_PASS2_END");
    Ok(stats)
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn write_output_decode_all(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    index: &SparseArrayIndex,
    keep_untagged_nodes: bool,
    relation_member_node_ids: Option<&IdSet>,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<Stats> {
    let mut stats = Stats::default();

    let reader = ElementReader::open_in(input, write.direct_reads, host)?;
    let mut writer = writer_from_header(
        output,
        write.compression,
        reader.header(),
        &altw_output_facts(false),
        overrides,
        write.backend.unwrap_or(OutputBackend::Parallel),
        host,
    )?;

    let mut decoded_blocks = 0_u64;
    let limits = &crate::commands::split::Limits::new(writer.compression());
    // Blocks cross to the writer's framing jobs. Framing them inside the
    // transform instead, on the decode pool, measured on bygg Germany at
    // 5d4e90ef: identical bytes, pass 2 median about 1% slower (noise)
    // and about 80 MB (2.5%) less median anon. Not taken: the same move
    // slowed renumber and external stage 4 on planet, where the writer's
    // pool overlaps compression with the workers' waits. See
    // reference/performance/add-locations-to-ways.md, "Stage 4 worker
    // framing".
    reader.for_each_fused_block(
        |block| {
            let mut bb = BlockBuilder::new();
            let mut output = Vec::new();
            let mut refs_buf = Vec::new();
            let mut locations_buf = Vec::new();
            let block_stats = process_block(
                &block,
                &mut bb,
                &mut output,
                &NodeIndex::Sparse(index),
                keep_untagged_nodes,
                relation_member_node_ids,
                &mut refs_buf,
                &mut locations_buf,
            )?;
            flush_local(&mut bb, &mut output)?;
            let (output, _) = fit_output(output, limits)?;
            Ok((output, block_stats))
        },
        |(blocks, block_stats)| {
            for block in blocks {
                writer.write_primitive_block_owned(block)?;
            }
            stats.merge(&block_stats)?;
            decoded_blocks += 1;
            if decoded_blocks.is_multiple_of(64) {
                host.invocation.counter("altw_pass2_blocks", decoded_blocks);
            }
            Ok(())
        },
    )?;
    host.invocation.counter("altw_pass2_blocks", decoded_blocks);

    writer.flush()?;
    Ok(stats)
}
