//! Pass 1: parallel node rewrite on the streamed ordered pool, fed by the
//! schedule walk while it is still discovering.
//!
//! Workers rewrite node blobs in any order; each blob's base new id comes
//! with its task, a prefix sum over the claimed element counts the walk has
//! taken so far, so no worker waits on another. Old node IDs go into one
//! shared, pre-allocated `IdSet` via `try_insert_atomic`; an ID outside the
//! pre-allocation travels with its blob's result and is returned for the
//! caller to insert after the pass.

use super::super::Result;
use super::pool::{Rewritten, StageTotals, run_rewrite_stream};
use super::schedule::NodeTask;
use super::wire_rewrite::{Scratch, reframe_dense_with_new_ids};
use super::{BlobBuffers, Phase, StageCounters, blob_index};
use crate::idset::IdSet;

/// Per-worker state: I/O and rewrite buffers.
#[derive(Default)]
struct Pass1Worker {
    buffers: BlobBuffers,
    scratch: Scratch,
    reframe_buf: Vec<u8>,
}

impl super::RewriteWorker for Pass1Worker {
    fn buffers(&mut self) -> &mut BlobBuffers {
        &mut self.buffers
    }
}

/// Rewrite every node blob `tasks` hands out, in its order. The totals'
/// overflow holds the node IDs `node_id_set` had no pre-allocated chunk for,
/// which the caller must `insert` before building the rank index.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn pass1_parallel_scan(
    tasks: &mut dyn Iterator<Item = NodeTask>,
    shared_file: &crate::read::input::InputFile,
    source: &std::sync::Arc<std::path::Path>,
    node_id_set: &IdSet,
    writer: &mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
    width: usize,
    ready: &crate::read::header_walker::Admission,
) -> Result<StageTotals> {
    let counters = StageCounters::new();
    #[cfg(pbfhogg_test_hooks)]
    let invocation = writer.cancel_token().permit();
    run_rewrite_stream(
        "node",
        Phase::Pass1,
        source,
        &mut || Ok(tasks.next()),
        width,
        &counters,
        writer,
        Pass1Worker::default,
        |w: &mut Pass1Worker, NodeTask { task, base }| {
            (|| {
                #[cfg(pbfhogg_test_hooks)]
                invocation
                    .faults()
                    .before_worker_body(Some(task.blob_index))?;
                // Deliberately load only payload bytes and emit no tagdata. Carrying
                // header key lists would change output and add per-blob rewrite work.
                let payload = w.buffers.load(shared_file, &task, &counters)?;

                let t = crate::counters::Stopwatch::start();
                let mut overflow = Vec::new();
                let outcome = reframe_dense_with_new_ids(
                    payload.as_bytes(),
                    base,
                    node_id_set,
                    &mut overflow,
                    &mut w.reframe_buf,
                    &mut w.scratch,
                )?;
                t.record_ns(&counters.reframe_ns);

                if outcome.count != task.element_count {
                    return Err(crate::Error::invalid_data(format!(
                        "pass1 decoded {} nodes, indexdata said {}",
                        outcome.count, task.element_count
                    )));
                }
                counters.bump_blobs();
                let block = if outcome.count == 0 {
                    None
                } else {
                    let bytes = std::mem::take(&mut w.reframe_buf);
                    w.reframe_buf.reserve(bytes.len());
                    // The bbox is the input's indexdata claim, carried over
                    // unchecked (renumber does not move nodes); a false one
                    // survives into the output (reference/indexdata-trust.md).
                    let index =
                        blob_index(crate::ElementKind::Node, base, outcome.count, task.bbox)?;
                    Some((bytes, index))
                };
                Ok(Rewritten {
                    blob_index: task.blob_index,
                    frame_offset: task.frame_offset,
                    block,
                    numbering: super::split::Numbering::From(base),
                    span: outcome.span,
                    count: outcome.count,
                    orphans: 0,
                    overflow,
                })
            })()
            .map_err(|e| task.locate(source, e))
        },
        ready,
    )
}
