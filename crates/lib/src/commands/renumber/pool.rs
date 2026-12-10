//! The ordered rewrite stage every parallel renumber stage runs as.
//!
//! Pass 1, stage 2d and R2d share one shape: workers rewrite blobs on the
//! crate's ordered pool (`crate::ordered_pool`; pass 1 on its streamed entry
//! point, beside the schedule walk), and the calling thread
//! checks cross-blob ID order and writes the results strictly in schedule
//! order. The pool supplies the bounded window, the ordered failures and the
//! prompt exit this pool was first written to have (three hand-rolled copies
//! once parked every worker in `send` forever on a mid-stream error, and let
//! one slow blob grow the reorder buffer without limit); this module adds
//! what is renumber's own.

use super::super::Result;
use super::{Phase, StageCounters};
use crate::blob_meta::BlobIndex;
use crate::error::Error;
use crate::ordered_pool::{ConsumeFn, PoolConfig, Waits, default_window, run_ordered};

/// One rewritten blob, as a parallel stage's worker hands it to the writer.
pub(super) struct Rewritten {
    /// File-wide ordinal and frame start of the blob this was rewritten from.
    /// Plain integers: the consumer turns them into a location with the
    /// stage's single captured path, only if an order error needs one.
    pub(super) blob_index: u64,
    pub(super) frame_offset: u64,
    /// The block to write, or `None` for a blob that holds no elements.
    pub(super) block: Option<(Vec<u8>, BlobIndex)>,
    /// How the block's new ids were assigned, for indexing its pieces if it
    /// has to be cut (`super::split`).
    pub(super) numbering: super::split::Numbering,
    /// First and last *input* ID the blob held, `None` when empty.
    pub(super) span: Option<(i64, i64)>,
    pub(super) count: u64,
    pub(super) orphans: u64,
    /// Input IDs of this blob the stage's shared atomic set had no
    /// pre-allocated chunk for (negative, or above the reservation), for the
    /// caller to insert once no worker holds the set. Empty on most input.
    /// They travel with the blob rather than in per-worker state because a
    /// streamed stage's worker state dies on its thread; only accepted
    /// results contribute, and a failed stage discards the set anyway.
    pub(super) overflow: Vec<i64>,
}

/// What a rewrite stage reports once every blob is written.
pub(super) struct StageTotals {
    pub(super) written: u64,
    pub(super) orphans: u64,
    /// The non-empty [`Rewritten::overflow`] lists, in schedule order.
    pub(super) overflow: Vec<Vec<i64>>,
}

impl StageTotals {
    /// How many overflow IDs the stage collected, for its counter.
    pub(super) fn overflow_ids(&self) -> u64 {
        self.overflow.iter().fold(0_u64, |acc, ids| {
            acc.saturating_add(u64::try_from(ids.len()).unwrap_or(u64::MAX))
        })
    }
}

/// Enforces that input IDs of one element kind strictly ascend in canonical
/// order across blobs, in schedule order.
///
/// Renumber assigns a new ID by *position* (blob base plus offset) while
/// every reference is resolved by *canonical rank* in the set of input IDs.
/// The two agree exactly when the IDs strictly ascend over the whole kind
/// section;
/// a duplicate or a step backwards silently points references at the wrong
/// element. Within a blob the rewriters check each element against the one
/// before; this is the cross-blob half, fed with the IDs the blob actually
/// held rather than its indexdata range, which nothing verifies.
pub(super) struct StrictOrder {
    kind: &'static str,
    last: Option<i64>,
}

impl StrictOrder {
    pub(super) fn new(kind: &'static str) -> Self {
        Self { kind, last: None }
    }

    pub(super) fn admit(&mut self, span: Option<(i64, i64)>) -> std::result::Result<(), Error> {
        let Some((first, last)) = span else {
            return Ok(());
        };
        if let Some(prev) = self.last
            && crate::osm_id::osm_id_le(first, prev)
        {
            return Err(super::wire_rewrite::order_error(self.kind, prev, first));
        }
        self.last = Some(last);
        Ok(())
    }
}

/// Run one parallel rewrite stage: `work` rewrites blob `idx` on a worker,
/// and the calling thread checks cross-blob order and writes the results in
/// schedule order. Counters are emitted under `stage`'s names once the stage
/// ends.
#[allow(clippy::too_many_arguments)]
// Blocks go to the writer's framing jobs, not framed on these workers.
// Framing every fitting block on the workers (all three stages) measured
// on bygg at 5d4e90ef: Germany, which is CPU-saturated here, 1-3% faster
// with 7% less peak anon; planet, where the workers spend much of the
// stage in pread, slower in every phase (stage 2d 23.3/25.3 s against
// 25.1/36.2 s, R2d 1.33 s against 2.2 s). The writer's pool compresses
// while workers wait on reads; folded into the workers, compression
// queues behind those reads. Cutting on the worker as well would also
// let each window task hold every piece of an oversize block, each with
// its own string table. That trial ran pass 1 on this counted pool; pass 1
// now streams beside the schedule walk, and its own ruling is at
// run_rewrite_stream. See reference/performance/renumber.md.
pub(super) fn run_rewrite_stage<S, W>(
    kind: &'static str,
    stage: Phase,
    source: &std::sync::Arc<std::path::Path>,
    n_tasks: usize,
    states: &mut [S],
    counters: &StageCounters,
    writer: &mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
    work: W,
) -> Result<StageTotals>
where
    S: Send + super::RewriteWorker,
    W: Fn(&mut S, usize) -> crate::Result<Rewritten> + Sync,
{
    let cancel = writer.cancel_token().permit();
    let mut sink = RewriteSink::new(kind, source, counters, writer);
    run_ordered(
        n_tasks,
        states,
        PoolConfig {
            window: default_window(states.len()),
            cancel: &cancel,
            waits: Waits {
                window: Some(&counters.window_wait_ns),
                recv: Some(&counters.consumer_recv_wait_ns),
                ..Waits::default()
            },
        },
        |_| (),
        |state, (), idx| {
            // Nothing a result carries borrows the blob buffers, so they
            // follow their retention limits as soon as the work returns,
            // on success and failure alike.
            let result = work(state, idx);
            state.buffers().release_outliers(&cancel);
            result
        },
        &mut ConsumeFn(|_, item: Rewritten| sink.accept(item)),
    )?;
    let totals = sink.totals;
    counters.emit(stage, &cancel);
    Ok(totals)
}

/// [`run_rewrite_stage`] over tasks `tasks` hands out as they are discovered
/// (pass 1, beside the schedule walk), on the dispatching streamed pool
/// with its workers started first (`ordered_pool::run_ordered_streams_started`),
/// after which `ready`, the walk's header-helper admission, opens. Each
/// worker builds its state
/// with `local` on its own thread. The order check, the writes and the
/// failure order are the counted stage's: results are written in task
/// order, and the lowest failing task's error is the stage's, ahead of a
/// failure of `tasks` itself.
///
/// That pool records no `window_wait_ns` (no worker holds a task outside
/// the window) and times its consumer's receive waits in the engine's own
/// `ordered_pool_*` counters, so this stage leaves its two `*_wait_ns`
/// stage counters at zero.
#[allow(clippy::too_many_arguments)]
// Blocks go to the writer's framing jobs here too, although every result
// of this pool waits in its own task channel until the consumer takes it.
// Framing each fitting block on these workers (the framing result carried
// inside the task's result so the order check still outranks it) measured
// on bygg planet at 0c629b3f: command peak anon 0.55-0.83 GB lower, but
// the command 3-12% slower in all three matched pairs, the whole loss in
// pass 1 (1.5-6.6 s longer, about a quarter fewer busy cores). The walk
// overlap does not hide it: compression on a worker still delays that
// worker's next read. The run_rewrite_stage comment covers the counted
// stages; see reference/performance/renumber.md.
pub(super) fn run_rewrite_stream<P, L, I, W>(
    kind: &'static str,
    stage: Phase,
    source: &std::sync::Arc<std::path::Path>,
    tasks: &mut dyn FnMut() -> crate::Result<Option<P>>,
    width: usize,
    counters: &StageCounters,
    writer: &mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
    local: I,
    work: W,
    ready: &crate::read::header_walker::Admission,
) -> Result<StageTotals>
where
    P: Send,
    L: super::RewriteWorker,
    I: Fn() -> L + Sync,
    W: Fn(&mut L, P) -> crate::Result<Rewritten> + Sync,
{
    let cancel = writer.cancel_token().permit();
    let mut sink = RewriteSink::new(kind, source, counters, writer);
    // Workers first; once they exist, the schedule walk's optional helpers
    // are admitted, then the first task is pulled.
    crate::ordered_pool::run_ordered_streams_started(
        &mut || {
            ready.open(&cancel);
            Ok(())
        },
        None,
        tasks,
        width,
        crate::ordered_pool::StreamConfig {
            window: crate::ordered_pool::single_terminal_window(width),
            depth: 1,
            start_workers_after_first: true,
            cancel: &cancel,
        },
        |_| local(),
        |state, _, payload, _| {
            let result = work(state, payload);
            state.buffers().release_outliers(&cancel);
            result
        },
        &mut sink,
    )?;
    let totals = sink.totals;
    counters.emit(stage, &cancel);
    Ok(totals)
}

/// The calling thread's side of every rewrite stage: checks cross-blob ID
/// order and writes each result, in task order.
struct RewriteSink<'a> {
    order: StrictOrder,
    totals: StageTotals,
    limits: crate::commands::split::Limits,
    source: &'a std::sync::Arc<std::path::Path>,
    counters: &'a StageCounters,
    writer: &'a mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
}

impl<'a> RewriteSink<'a> {
    fn new(
        kind: &'static str,
        source: &'a std::sync::Arc<std::path::Path>,
        counters: &'a StageCounters,
        writer: &'a mut crate::writer::PbfWriter<crate::write::file_writer::FileWriter>,
    ) -> Self {
        Self {
            order: StrictOrder::new(kind),
            totals: StageTotals {
                written: 0,
                orphans: 0,
                overflow: Vec::new(),
            },
            limits: crate::commands::split::Limits::new(writer.compression()),
            source,
            counters,
            writer,
        }
    }

    fn accept(&mut self, item: Rewritten) -> crate::Result<()> {
        let source = self.source;
        let at = |e: crate::Error| {
            e.locate(crate::error::Location::new(
                Some(source),
                Some(item.blob_index),
                Some(crate::ByteOffset(item.frame_offset)),
            ))
        };
        self.order.admit(item.span).map_err(at)?;
        if let Some((bytes, index)) = item.block {
            let t = crate::counters::Stopwatch::start();
            let writer = &mut *self.writer;
            // Deliberately write no tagdata: terminal renumber output is not
            // tag-filtered. Carrying headers or rebuilding keys would add per-blob
            // or per-tag work and change the historical output bytes.
            let mut write = |bytes, index| {
                writer.write_primitive_block_owned(crate::block_builder::OwnedBlock {
                    bytes,
                    index,
                    tagdata: None,
                    way_members: None,
                })
            };
            if bytes.len() <= self.limits.sure() {
                write(bytes, index)?;
            } else {
                // The block may be past what the writer frames: `split`
                // checks it and cuts it between elements if so, one input
                // blob still one result for the order check and the totals.
                // A block no cut fits is refused there, located here at
                // its input blob.
                let pieces =
                    super::split::fit(bytes, index, item.numbering, &self.limits).map_err(at)?;
                for (bytes, index) in pieces {
                    write(bytes, index)?;
                }
            }
            t.record_ns(&self.counters.consumer_write_ns);
        }
        // Counted after the write, so on a mid-stream error the totals cover
        // only output actually emitted.
        let totals = &mut self.totals;
        totals.written = totals.written.saturating_add(item.count);
        totals.orphans = totals.orphans.saturating_add(item.orphans);
        if !item.overflow.is_empty() {
            totals.overflow.push(item.overflow);
        }
        Ok(())
    }
}

impl crate::ordered_pool::StreamConsumer<std::convert::Infallible, Rewritten> for RewriteSink<'_> {
    fn item(&mut self, _: usize, item: std::convert::Infallible) -> crate::Result<()> {
        match item {}
    }

    fn finish_task(&mut self, _: usize, item: Rewritten) -> crate::Result<()> {
        self.accept(item)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn strict_order_refuses_a_step_back_or_a_repeat_across_blobs() {
        let mut order = StrictOrder::new("node");
        order.admit(Some((1, 5))).unwrap();
        order.admit(None).unwrap();
        order.admit(Some((6, 9))).unwrap();
        crate::test_support::assert_err_kind!(
            order.admit(Some((9, 12))),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("appears twice"),
            "a repeat must be refused"
        );
        let mut order = StrictOrder::new("node");
        order.admit(Some((10, 20))).unwrap();
        crate::test_support::assert_err_kind!(
            order.admit(Some((3, 4))),
            crate::ErrorKind::Unsorted { .. },
            "a step back must be refused"
        );
        // Canonical order: 0, then negatives by magnitude, then positives.
        let mut order = StrictOrder::new("node");
        order.admit(Some((0, -3))).unwrap();
        order.admit(Some((-4, 2))).unwrap();
        crate::test_support::assert_err_kind!(
            order.admit(Some((-9, -9))),
            crate::ErrorKind::Unsorted { .. }
        );
        let mut order = StrictOrder::new("node");
        order.admit(Some((-3, -3))).unwrap();
        crate::test_support::assert_err_kind!(
            order.admit(Some((-2, -2))),
            crate::ErrorKind::Unsorted { .. }
        );
    }
}
