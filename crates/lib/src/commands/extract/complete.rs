//! Complete-ways extraction strategy (two passes).

use crate::read::input::PinnedInput;
use crate::write::OutputBackend;

use super::super::Result;
use crate::commands::pbf_output::writer_from_header;

use super::common::{ExtractPass2IdSets, extract_block_pass2, pread_write_pass_with_schedule};
use super::node_frames;
use super::smart::{CompleteRelationHandler, collect_pass1_generic, write_schedule_for};
use super::{ExtractOptions, ExtractStats, Region};

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn extract_complete_ways(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    region: &Region,
    options: &ExtractOptions,
    frame_limits: Option<node_frames::Limits>,
    host: &crate::host::Entered<'_>,
) -> Result<ExtractStats> {
    let &ExtractOptions {
        set_bounds,
        ref clean,
        compression,
        backend,
        direct_reads: direct_io,
        header: ref overrides,
        ..
    } = options;
    let mut stats = ExtractStats::default();

    // --- Pass 1: Collect matches ---
    host.invocation.marker("COMPLETE_PASS1_START");
    let mut handler = CompleteRelationHandler;
    let node_frame_options = frame_limits.map(|limits| node_frames::Options {
        limits,
        clean,
        compression,
    });
    let result = collect_pass1_generic(
        input,
        region,
        direct_io,
        node_frame_options,
        &mut handler,
        host,
    )?;
    host.invocation.marker("COMPLETE_PASS1_END");

    // --- Pass 2: Write matching elements via pread-from-workers ---
    host.invocation.marker("COMPLETE_PASS2_START");
    host.invocation.marker("COMPLETE_PASS2_SETUP_START");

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

    let (pass1_blob_schedule, retained_nodes) = write_schedule_for(
        result.schedules,
        &[&result.bbox_node_ids, &result.outside_way_node_ids],
        &[&result.matched_way_ids],
        &[&result.matched_relation_ids],
        host,
    )?;

    let ids = ExtractPass2IdSets {
        bbox_node_ids: &result.bbox_node_ids,
        outside_way_node_ids: &result.outside_way_node_ids,
        matched_way_ids: &result.matched_way_ids,
        matched_relation_ids: &result.matched_relation_ids,
    };

    host.invocation.marker("COMPLETE_PASS2_SETUP_END");
    host.invocation.marker("COMPLETE_PASS2_WRITE_START");
    pread_write_pass_with_schedule(
        input,
        &pass1_blob_schedule,
        retained_nodes,
        &mut writer,
        &mut stats,
        |block, bb, output_blocks| {
            extract_block_pass2(block, &ids, clean, coords, None, bb, output_blocks)
        },
        host,
    )?;
    host.invocation.marker("COMPLETE_PASS2_WRITE_END");

    host.invocation.marker("COMPLETE_PASS2_END");
    Ok(stats)
}
