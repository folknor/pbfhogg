//! The fallback for an unindexed input: a node pass of its own that fills the
//! sparse store, then a full decode and re-encode of every blob.

use crate::ElementReader;
use crate::block_builder::BlockBuilder;
use crate::commands::pbf_output::{flush_local, writer_from_header};
use crate::commands::way_locations::SparseNodes;
use crate::commands::way_locations::store::{NodeStore, read_node_store};
use crate::error::Result;
use crate::idset::IdSet;
use crate::read::input::PinnedInput;
use crate::write::OutputBackend;

use super::AddLocationsToWaysOptions;
use super::join::{JoinStats, JoinTotals, NodeIndex, altw_output_facts, fit_output, process_block};

/// Read the locations of the referenced nodes in a pass of its own. Only this
/// fallback (unindexed input under `--force`) does so for a PBF: the indexed
/// path fills the same store inside its node output pass
/// (`passthrough::write_output_passthrough`), so each node blob is
/// decompressed once for both.
fn build_node_index(
    input: &PinnedInput,
    scratch: &crate::scratch::RunScratch,
    referenced: IdSet,
    host: &crate::host::Entered<'_>,
) -> Result<NodeStore> {
    let (schedule, claims, shared_input) =
        crate::scan::classify::build_classify_schedule_with_claims(
            input,
            Some(crate::ElementKind::Node),
            host,
        )?;
    read_node_store(
        &shared_input,
        &schedule,
        |position| claims[position].as_ref(),
        SparseNodes::Referenced(referenced),
        scratch,
        host,
    )
}

/// Fill the store from `referenced`, then rewrite the whole input with it
/// (`run_join`'s `write`).
#[allow(clippy::too_many_arguments)]
pub(super) fn write_output(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    referenced: IdSet,
    relation_member_node_ids: Option<&IdSet>,
    options: &AddLocationsToWaysOptions,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<JoinTotals> {
    host.invocation.marker("ALTW_PASS1_START");
    let index = build_node_index(input, scratch, referenced, host)?;
    host.invocation.marker("ALTW_PASS1_END");
    host.invocation.marker("ALTW_PASS2_START");
    let counted = write_output_decode_all(
        input,
        output,
        &index,
        relation_member_node_ids,
        options,
        host,
    )?;
    host.invocation.marker("ALTW_PASS2_END");
    // Every blob was decoded, so there is no claim.
    Ok(JoinTotals {
        counted,
        ..JoinTotals::default()
    })
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn write_output_decode_all(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    index: &NodeStore,
    relation_member_node_ids: Option<&IdSet>,
    options: &AddLocationsToWaysOptions,
    host: &crate::host::Entered<'_>,
) -> Result<JoinStats> {
    let mut stats = JoinStats::default();

    let reader = ElementReader::open_in(input, options.direct_reads, host)?;
    let mut writer = writer_from_header(
        output,
        options.compression,
        reader.header(),
        &altw_output_facts(false),
        &options.header,
        options.backend.unwrap_or(OutputBackend::Parallel),
        host,
    )?;

    let mut decoded_blocks = 0_u64;
    let limits = &crate::commands::split::Limits::new(writer.compression());
    let source = &std::sync::Arc::from(input.path());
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
            let mut block_stats = process_block(
                &block,
                &mut bb,
                &mut output,
                &NodeIndex::of(index, source),
                options.keep_untagged_nodes,
                relation_member_node_ids,
                &mut refs_buf,
                &mut locations_buf,
            )?;
            block_stats.blobs_decoded = 1;
            flush_local(&mut bb, &mut output)?;
            let (output, _) = fit_output(output, limits)?;
            Ok((output, block_stats))
        },
        |(blocks, block_stats)| {
            for block in blocks {
                writer.write_primitive_block_owned(block)?;
            }
            stats.add(&block_stats);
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
