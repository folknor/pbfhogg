//! Relation rewrite pipeline.
//!
//! - **R1**: sequential relation scan to collect all relation IDs into
//!   an `IdSet` + rank index, refusing any relation ID that does not come
//!   canonically after the one before it in file order. It runs on a thread
//!   of its own beside stage 2d; [`R1Scan`] holds it until the caller admits
//!   its result where the scan used to start.
//! - **R2d**: parallel wire-format splice rewriter for relations on the
//!   shared ordered pool. Resolves node/way/relation member refs inline.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use protohoggr::{Cursor, WIRE_LEN};

use super::super::Result;
use super::pool::{Rewritten, run_rewrite_stage};
use super::schedule::BlobTask;
use super::wire_rewrite::{
    RelationIdSpaces, Scratch, order_error, reframe_relations_with_new_ids, relation_id,
};
use super::{BlobBuffers, Phase, StageCounters};
use crate::idset::IdSet;

// ---------------------------------------------------------------------------
// R1: collect relation IDs
// ---------------------------------------------------------------------------

/// R1 pass: collect relation IDs into an `IdSet`. New IDs are derived from
/// the start and `rank(old_id)` in canonical order, which equals each
/// relation's position only because this pass proves the IDs strictly
/// ascend canonically.
///
/// Each id is read with [`relation_id`], the same rule R2d's rewriter
/// applies, so the set holds exactly the ids R2d will look up.
///
/// `stop` abandons the scan at the next blob boundary, for a caller that
/// will not read the result (an earlier stage failed); the scan then
/// returns an internal error nobody reports.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn relation_r1_collect_ids(
    shared_file: &crate::read::input::InputFile,
    source: &std::sync::Arc<std::path::Path>,
    relation_schedule: &[BlobTask],
    stop: &AtomicBool,
    cancel: &crate::host::Recorder,
) -> Result<IdSet> {
    let counters = StageCounters::new();
    let mut buffers = BlobBuffers::default();
    let mut relation_id_set = IdSet::new();
    // Strict increase over the whole relation section, in file order.
    let mut prev: Option<i64> = None;

    for task in relation_schedule {
        // Checked before the cancellation checkpoint, so an abandoned scan
        // runs no further cancellation hook.
        if stop.load(Relaxed) {
            return Err(crate::Error::internal(
                "renumbering: relation scan abandoned",
            ));
        }
        // Once per relation blob, before it is read.
        cancel.check()?;
        let blob = (|| -> Result<()> {
            let payload = buffers
                .load(shared_file, task, &counters)
                .map_err(|e| e.context("R1"))?;

            let t = crate::counters::Stopwatch::start();
            let mut cursor = Cursor::new(payload.as_bytes());
            while let Some((field, wire_type)) = cursor
                .read_tag()
                .map_err(|e| crate::Error::from(e).context("R1 block"))?
            {
                if field != 2 || wire_type != WIRE_LEN {
                    cursor
                        .skip_field(wire_type)
                        .map_err(|e| crate::Error::from(e).context("R1 skip"))?;
                    continue;
                }
                let group = cursor
                    .read_len_delimited()
                    .map_err(|e| crate::Error::from(e).context("R1 group"))?;
                let mut gcursor = Cursor::new(group);
                while let Some((gfield, gwire)) = gcursor
                    .read_tag()
                    .map_err(|e| crate::Error::from(e).context("R1 gfield"))?
                {
                    if gfield != 4 || gwire != WIRE_LEN {
                        gcursor
                            .skip_field(gwire)
                            .map_err(|e| crate::Error::from(e).context("R1 gskip"))?;
                        continue;
                    }
                    let rel_bytes = gcursor
                        .read_len_delimited()
                        .map_err(|e| crate::Error::from(e).context("R1 rel"))?;
                    let rel_id = relation_id(rel_bytes)?;
                    if let Some(p) = prev
                        && crate::osm_id::osm_id_le(rel_id, p)
                    {
                        return Err(order_error("relation", p, rel_id));
                    }
                    prev = Some(rel_id);
                    relation_id_set.insert(rel_id);
                }
            }
            t.record_ns(&counters.reframe_ns);
            counters.bump_blobs();
            Ok(())
        })();
        buffers.release_outliers(cancel);
        blob.map_err(|e| task.locate(source, e))?;
    }

    counters.emit(Phase::R1, cancel);
    Ok(relation_id_set)
}

/// The R1 scan running beside stage 2d, held until it is admitted.
///
/// R1 needs only the relation blobs, so it starts with stage 2d instead of
/// after it, and its serial pread and inflate leave the critical path
/// (reference/performance/renumber.md, "R1 beside stage 2d"). Its result is
/// speculative until [`Self::admit`], called where the scan used to start:
/// every earlier failure (stage 2d, the way count check) outranks anything
/// the scan found, as in file order. Dropping an unadmitted scan, on an
/// early return or an unwind, stops it at its next blob boundary and joins
/// it, disposing of its result and any panic, before the enclosing
/// `threads::scope` reaches its own join.
pub(super) struct R1Scan<'w, 'scope, 'env> {
    started: Option<std::io::Result<crate::threads::Handle<'w, 'scope, 'env, Result<IdSet>>>>,
    stop: &'env AtomicBool,
}

impl<'w, 'scope, 'env> R1Scan<'w, 'scope, 'env> {
    /// Start the scan on a thread of `scope`. An empty schedule starts no
    /// thread. A refused spawn is held, like a scan error, until admission.
    pub(super) fn start(
        scope: &'w crate::threads::Scope<'w, 'scope, 'env>,
        shared_file: &'env crate::read::input::InputFile,
        source: &'env std::sync::Arc<std::path::Path>,
        relation_schedule: &'env [BlobTask],
        stop: &'env AtomicBool,
        cancel: &'env crate::host::Recorder,
    ) -> Self {
        let started = (!relation_schedule.is_empty()).then(|| {
            scope.spawn(move || {
                cancel.marker("RENUMBER_EXT_R1_SCAN_START");
                let ids =
                    relation_r1_collect_ids(shared_file, source, relation_schedule, stop, cancel);
                cancel.marker("RENUMBER_EXT_R1_SCAN_END");
                ids
            })
        });
        Self { started, stop }
    }

    /// Take the scan's result. For a non-empty schedule this is the
    /// cancellation checkpoint the serial scan passed before its first blob:
    /// a cancellation that arrived before this point wins over whatever the
    /// scan found. After it, the scan's own result stands, as it would have
    /// for work past that checkpoint.
    pub(super) fn admit(mut self, cancel: &crate::host::Recorder) -> Result<IdSet> {
        if self.started.is_none() {
            return Ok(IdSet::new());
        }
        // The scan stays in `self` through the checkpoint, so a cancellation
        // or an unwind out of it reaches `Drop`, which stops and joins it.
        cancel.check()?;
        match self.started.take() {
            None => Ok(IdSet::new()),
            Some(Err(e)) => Err(crate::Error::from(e).context("spawn the renumber relation scan")),
            Some(Ok(handle)) => handle
                .join()
                .map_err(|payload| crate::error::panic_error("renumber relation scan", payload))?,
        }
    }
}

impl Drop for R1Scan<'_, '_, '_> {
    fn drop(&mut self) {
        if let Some(Ok(handle)) = self.started.take() {
            self.stop.store(true, Relaxed);
            crate::error::discard_join(handle.join());
        }
    }
}

// ---------------------------------------------------------------------------
// Relation pass R2d: parallel wire-format rewrite + write output
// ---------------------------------------------------------------------------

struct R2dWorker {
    buffers: BlobBuffers,
    scratch: Scratch,
    reframe_buf: Vec<u8>,
}

impl super::RewriteWorker for R2dWorker {
    fn buffers(&mut self) -> &mut BlobBuffers {
        &mut self.buffers
    }
}

/// What R2d produced besides the output blobs.
pub(super) struct R2dResult {
    pub(super) relations_written: u64,
    pub(super) orphan_refs: u64,
}

/// Parallel R2d: wire-format splice rewriter for relation blobs.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn relation_r2d_assembly(
    shared_file: &crate::read::input::InputFile,
    source: &std::sync::Arc<std::path::Path>,
    relation_schedule: &[BlobTask],
    writer: &mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
    ids: &RelationIdSpaces<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<R2dResult> {
    let decode_threads = crate::host::sized_workers(
        &*host.resources,
        crate::tunables::DECODE_WORKERS_RESERVED,
        crate::tunables::DECODE_WORKERS_MIN,
        crate::tunables::DECODE_WORKERS_FALLBACK,
    )
    .min(crate::tunables::RENUMBER_RELATIONS_WORKERS_CAP);
    let counters = StageCounters::new();
    let mut workers: Vec<R2dWorker> = (0..decode_threads.max(1))
        .map(|_| R2dWorker {
            buffers: BlobBuffers::default(),
            scratch: Scratch::default(),
            reframe_buf: Vec::new(),
        })
        .collect();

    let totals = run_rewrite_stage(
        "relation",
        Phase::R2d,
        source,
        relation_schedule.len(),
        &mut workers,
        &counters,
        writer,
        |w: &mut R2dWorker, idx| {
            let task = &relation_schedule[idx];
            (|| {
                // Deliberately load only payload bytes and emit no tagdata. Carrying
                // header key lists would change output and add per-blob rewrite work.
                let payload = w.buffers.load(shared_file, task, &counters)?;

                let t = crate::counters::Stopwatch::start();
                let outcome = reframe_relations_with_new_ids(
                    payload.as_bytes(),
                    ids,
                    &mut w.reframe_buf,
                    &mut w.scratch,
                )?;
                t.record_ns(&counters.reframe_ns);
                counters.bump_blobs();

                // Deliberately no compare of `outcome.count` with the claimed
                // `task.element_count`, unlike the node and way stages: those
                // reserve ID spans from the claim, while a relation's new ID is
                // computed from the start ID and its rank among the IDs R1
                // observed, and the index written
                // below carries the decoded count and range. A false relation
                // count claim therefore changes no output.
                let block = match outcome.new_range {
                    Some((min_id, max_id)) if outcome.count > 0 => {
                        let bytes = std::mem::take(&mut w.reframe_buf);
                        w.reframe_buf.reserve(bytes.len());
                        let index = crate::blob_meta::BlobIndex {
                            kind: crate::ElementKind::Relation,
                            min_id,
                            max_id,
                            count: outcome.count,
                            bbox: None,
                        };
                        Some((bytes, index))
                    }
                    _ => None,
                };
                Ok(Rewritten {
                    blob_index: task.blob_index,
                    frame_offset: task.frame_offset,
                    block,
                    numbering: super::split::Numbering::ReadBack,
                    span: outcome.span,
                    count: outcome.count,
                    orphans: outcome.orphans,
                    overflow: Vec::new(),
                })
            })()
            .map_err(|e| task.locate(source, e))
        },
    )?;

    Ok(R2dResult {
        relations_written: totals.written,
        orphan_refs: totals.orphans,
    })
}
