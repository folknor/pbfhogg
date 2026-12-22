//! Stage 2d: parallel way rewrite - fused ref resolve + wire-format splice.
//!
//! Single pass over way blobs on the shared ordered pool: resolves refs
//! inline through the node `IdSpace` and splices new IDs into the wire
//! format. Old way IDs go into one shared, pre-allocated `IdSet` via
//! `try_insert_atomic`, as pass 1 does for nodes; an ID outside the
//! pre-allocation travels with its blob's result and is returned for the
//! caller to insert after the stage. The set's dense storage therefore does not grow
//! with the worker count: per-worker shards each materialised a bit array
//! for every chunk the work-stealing order sent them into, which at planet
//! width cost a 4 MiB chunk per worker per way chunk. The price is the one
//! pass 1 already pays: a reserved chunk any way touches becomes a 4 MiB bit
//! array, where a shard could keep a sparsely covered chunk as an array.

use super::super::Result;
use super::pool::{Rewritten, run_rewrite_stage};
use super::schedule::BlobTask;
use super::wire_rewrite::{IdSpace, Scratch, reframe_ways_with_new_ids};
use super::{BlobBuffers, Phase, StageCounters, blob_index, positional_bases};
use crate::idset::IdSet;

struct Stage2dWorker {
    buffers: BlobBuffers,
    scratch: Scratch,
    reframe_buf: Vec<u8>,
}

impl super::RewriteWorker for Stage2dWorker {
    fn buffers(&mut self) -> &mut BlobBuffers {
        &mut self.buffers
    }
}

/// What stage 2d produced besides the output blobs.
pub(super) struct Stage2dResult {
    pub(super) ways_written: u64,
    pub(super) orphan_refs: u64,
    /// Way IDs `way_id_set` had no pre-allocated chunk for. The caller must
    /// `insert` them before building the rank index.
    pub(super) overflow: Vec<Vec<i64>>,
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
pub(super) fn stage2d_parallel_way_assembly(
    shared_file: &crate::read::input::InputFile,
    source: &std::sync::Arc<std::path::Path>,
    writer: &mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
    way_id_set: &IdSet,
    way_schedule: &[BlobTask],
    nodes: &IdSpace<'_>,
    start_way_id: i64,
    width: usize,
) -> Result<Stage2dResult> {
    let bases = positional_bases(start_way_id, way_schedule, "way")?;
    let counters = StageCounters::new();
    let mut workers: Vec<Stage2dWorker> = (0..width)
        .map(|_| Stage2dWorker {
            buffers: BlobBuffers::default(),
            scratch: Scratch::default(),
            reframe_buf: Vec::new(),
        })
        .collect();

    let totals = run_rewrite_stage(
        "way",
        Phase::Stage2d,
        source,
        way_schedule.len(),
        &mut workers,
        &counters,
        writer,
        |w: &mut Stage2dWorker, idx| {
            let task = &way_schedule[idx];
            let base = bases[idx];
            (|| {
                // Deliberately load only payload bytes and emit no tagdata. Carrying
                // header key lists would change output and add per-blob rewrite work.
                let payload = w.buffers.load(shared_file, task, &counters)?;

                let t = crate::counters::Stopwatch::start();
                let mut overflow = Vec::new();
                let outcome = reframe_ways_with_new_ids(
                    payload.as_bytes(),
                    base,
                    nodes,
                    way_id_set,
                    &mut overflow,
                    &mut w.reframe_buf,
                    &mut w.scratch,
                )?;
                t.record_ns(&counters.reframe_ns);

                if outcome.count != task.element_count {
                    return Err(crate::Error::invalid_data(format!(
                        "stage 2d decoded {} ways, indexdata said {}",
                        outcome.count, task.element_count
                    )));
                }
                counters.bump_blobs();
                let block = if outcome.count == 0 {
                    None
                } else {
                    let bytes = std::mem::take(&mut w.reframe_buf);
                    w.reframe_buf.reserve(bytes.len());
                    let index = blob_index(crate::ElementKind::Way, base, outcome.count, None)?;
                    Some((bytes, index))
                };
                Ok(Rewritten {
                    blob_index: task.blob_index,
                    frame_offset: task.frame_offset,
                    block,
                    numbering: super::split::Numbering::From(base),
                    span: outcome.span,
                    count: outcome.count,
                    orphans: outcome.orphans,
                    overflow,
                })
            })()
            .map_err(|e| task.locate(source, e))
        },
    )?;

    Ok(Stage2dResult {
        ways_written: totals.written,
        orphan_refs: totals.orphans,
        overflow: totals.overflow,
    })
}
