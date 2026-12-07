//! Worker pool for the descriptor-first streaming pipeline.
//!
//! Spawns `worker_count` long-lived threads that pull [`ScannedBlob`]
//! candidates from the scanner over `candidate_rx` and emit
//! [`DrainItem`]s to the drain over `drain_tx`. Each worker owns a
//! thread-local [`BlockBuilder`] (a `WorkerBuilder`, kept for the run),
//! decompress and parse scratch buffers,
//! and (under `--locations-on-ways`) a private `FxHashMap` accumulator
//! published into a per-worker `Arc<Mutex<_>>` slot for the drain to
//! merge at the node→way barrier.
//!
//! ## Per-blob worker logic
//!
//! - [`ScannedBlob::Candidate`]: pread the Blob protobuf body via
//!   `(frame_start + blob_offset, data_size)` (on the owned route an
//!   indexed blob's whole frame, `(frame_start, frame_len)`, so that it can
//!   leave as read), decompress through the
//!   thread-local scratch, extract node coords (checked, dense and plain
//!   encodings, see `node_coords.rs`) if the blob is a Node and
//!   `--locations-on-ways` is active, parse via
//!   the shared block validator (the decode buffer returns to the worker's
//!   pool when the block drops), and try a wire rewrite of indexed hits.
//!   Candidates on the element path precise-check via [`block_overlaps_diff`].
//!   False positives emit a `DrainItem::CopyRange`
//!   carrying the original descriptor so the drain can `copy_file_range`
//!   the raw frame, or on the owned route a verbatim `DrainItem::OwnedBytes`
//!   of the frame already read. An unindexed blob (`--force`) is scanned for the
//!   sidecars the writer would give it, and a false positive among those
//!   is reframed with them (`DrainItem::OwnedBytes`), so the output is
//!   wholly indexed; one no index can describe is re-encoded, omitted when
//!   it holds no element, or refused when it mixes kinds. True overlaps compute
//!   the inline-upsert range from the descriptor's `id_range` against the
//!   diff's sorted upsert vector and call [`rewrite_block_parallel`] on the
//!   worker's persistent `BlockBuilder`, emitting
//!   `DrainItem::Rewritten`.
//! - Under `--locations-on-ways`, when the OSC creates or modifies a node, every
//!   indexed way blob is a Candidate, so that surviving base ways whose
//!   inline coordinates the OSC makes stale are refreshed (`refresh.rs`). A
//!   way blob whose range misses the diff reads its whole frame once (on
//!   both routes),
//!   decompresses, and is searched without a full parse; it is passed
//!   through (`CopyRange`, or `OwnedBytes` from that frame) unless a way in
//!   it is stale, and parsed and rewritten if one is. A false positive among
//!   the range-overlapping way candidates is searched on its parsed block
//!   the same way before it is passed through.
//! - [`ScannedBlob::Passthrough`]: only routed through workers under
//!   `--direct-io` output (where the drain can't `copy_file_range`).
//!   Workers pread the **full framed bytes** via
//!   `(frame_start, frame_len)` and emit
//!   `DrainItem::OwnedBytes`.
//!
//! ## Failure
//!
//! Every error the pool returns - setup or per-blob - is published into
//! the shared [`FailureSlot`] while the failing thread still holds its
//! drain sender. The drain returns it as its own error, which unblocks the
//! scanner and the surviving workers. Per-blob errors carry the blob's
//! seq and frame offset.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::ElementKind;
use crate::blob::decompress_blob_raw;
use crate::block_builder::BlockBuilder;
use crate::commands::WorkerBuilder;
use crate::error::{Error, Result};
use crate::read::block::{BlockBuffer, NoProjection};
use crate::writer::{Compression, reframe_raw_with_index};

use super::classify::{blob_walk, block_overlaps_diff};
use super::descriptor::{
    BlobDescriptor, DrainItem, DrainMessage, RewrittenFrames, Route, ScannedBlob,
};
use super::drain::LocMapHandle;
use super::element_writes::RefreshScratch;
use super::failure::FailureSlot;
use super::loc_mode::LocMode;
use super::node_coords::extract_node_coords;
use super::overflow::{Inputs, StreamSlot, StreamTx};
use super::refresh::{StaleProbe, detect_stale_block, detect_stale_wire};
use super::rewrite::RewriteMode;
use super::rewrite_block::{RewriteOutput, rewrite_block_parallel};
use super::wire_rewrite::{WireInputs, WireRewrite, try_rewrite};

use crate::osc::sorted::SortedDiff;

/// One worker's shared coord accumulator. Workers hold their own; the
/// drain holds clones of every slot.
pub(super) type CoordSlot = Arc<Mutex<FxHashMap<i64, (i32, i32)>>>;

/// Per-worker shared coord accumulator slots. The drain holds clones of
/// every slot; each worker writes only into its own. At the node→way
/// barrier the drain acquires every mutex, takes each map whole, merges into
/// `Arc<loc_map>`, and signals the scanner.
pub(super) type CoordSlots = Vec<CoordSlot>;

/// The worker pool's share of `--locations-on-ways`. Built with the
/// scanner's and the drain's shares by `rewrite::wire_locations`, so either
/// all of it is there or the mode is off.
pub(super) struct WorkerLocations {
    /// One slot per worker, sized to the pool's `worker_count`. Each worker
    /// writes into `coord_slots[worker_id]`; the drain holds clones of every
    /// slot and merges them at the node→way barrier.
    pub coord_slots: CoordSlots,
    /// Drain → workers post-barrier `loc_map`. Workers reading way/relation
    /// blobs check `get()` on this; the scanner barrier protocol guarantees
    /// the lock is set before any way descriptor is dispatched.
    pub loc_map: LocMapHandle,
    /// Node IDs the workers extract coordinates for: `extract_node_coords`
    /// output is filtered against it so a worker's map does not grow with
    /// every coordinate in the file.
    pub needed: Arc<FxHashSet<i64>>,
    /// The OSC's node upserts and deletes, for refreshing surviving base
    /// ways' inline coordinates (`refresh.rs`). Empty when the OSC changes
    /// no node; whether the mode is on is this payload's presence, never the
    /// probe's emptiness.
    pub probe: Arc<StaleProbe>,
}

/// One worker's view of [`WorkerLocations`]: its own coordinate slot and the
/// shared resources.
#[derive(Clone, Copy)]
struct WorkerLoc<'a> {
    slot: &'a CoordSlot,
    loc_map: &'a LocMapHandle,
    needed: &'a FxHashSet<i64>,
    probe: &'a StaleProbe,
}

/// Streaming pool configuration. Channels are passed separately
/// ([`StreamingChannels`]).
pub(super) struct StreamingConfig {
    pub(super) rewrite_mode: RewriteMode,
    /// The run's pinned base; the pool opens one description of it.
    pub base: crate::read::input::PinnedInput,
    /// Open that description `O_DIRECT` (the run's `direct_reads`).
    pub direct_reads: bool,
    pub diff: Arc<SortedDiff>,
    /// Number of worker threads (`MergeOptions::parallelism`, one included).
    pub worker_count: usize,
    /// `Some` under `--locations-on-ways`: workers extract node coordinates
    /// in the node phase, search way blobs for stale inline coordinates and
    /// write ways with locations once the map is published.
    pub locations: Option<WorkerLocations>,
    /// Output compression. Workers frame each rewrite output via
    /// `frame_blob_pipelined` so the drain side avoids the writer's
    /// `rayon::spawn`-per-block dispatch (P1.5).
    pub compression: Compression,
    /// `Splice` when the output backend supports `copy_file_range` (so the
    /// drain accepts `DrainItem::CopyRange`). On `Owned` (when
    /// `--direct-io` is selected) the drain rejects `CopyRange` items up
    /// front, so an indexed candidate's whole frame is read and a blob that
    /// passes through leaves as that frame, a verbatim `OwnedBytes`.
    pub route: Route<()>,
    /// Shared with the drain; see the module doc's "Failure" section.
    pub failure: Arc<FailureSlot>,
    /// The run's invocation: its writer counters record the workers'
    /// framing, and under the `pbfhogg_test_hooks` cfg its fault plan is
    /// consulted at each dequeue (`FaultPlan::on_apply_changes_dequeue`:
    /// panic, park or hold).
    pub cancel: crate::host::Permit,
    /// Opened once every worker has started, admitting the scanner walk's
    /// optional header helpers, which must not take a worker's place. A
    /// failed start leaves it closed.
    pub helpers: Arc<crate::read::header_walker::Admission>,
}

/// Channels owned by the streaming pool.
pub(super) struct StreamingChannels {
    /// Candidate descriptors from the scanner. Closed when the scanner
    /// finishes (which signals workers to drain and exit).
    pub candidate_rx: mpsc::Receiver<ScannedBlob>,
    /// Drain inputs. Workers send `DrainItem`s directly so the drain has
    /// one unified input stream (the
    /// scanner's fast-path `DrainItem::CopyRange` and worker outputs
    /// merge into the same reorder buffer keyed by global seq). Bounded
    /// by `DRAIN_CHANNEL_CAPACITY`: a worker blocks sending while the
    /// drain is behind the writer.
    pub drain_tx: super::descriptor::DrainTx,
}

crate::counters::counter_set! {
    /// Worker-pool counters, summed across workers and surfaced as sidecar
    /// counters when the pool finishes. A separate set (and allocation) from
    /// the drain thread's `DrainCounters`.
    pub(super) struct WorkerCounters {
        pub blobs_processed => "merge_streaming_blobs_processed",
        pub blobs_rewritten => "merge_streaming_blobs_rewritten",
        pub blobs_false_positive => "merge_streaming_blobs_false_positive",
        /// Candidates whose base elements the diff does not touch but whose ID
        /// span holds inline upserts (pure creates), so they are rewritten
        /// rather than passed through to keep the output sorted, plus
        /// unindexed blobs no single index describes, re-encoded so the
        /// output is indexed. A subset of `blobs_rewritten`.
        pub blobs_forced_rewrite => "merge_streaming_blobs_forced_rewrite",
        pub blobs_owned_passthrough => "merge_streaming_blobs_owned_passthrough",
        /// Base preads the workers issued, a body or a whole frame each: one
        /// per blob a worker handles.
        pub blob_reads => "merge_streaming_blob_reads",
        /// Decompress wall summed across all workers (cumulative ns).
        pub decompress_ns => "merge_streaming_decompress_ns",
        /// Parse wall summed across all workers.
        pub parse_ns => "merge_streaming_parse_ns",
        /// Precise-check wall summed across all workers.
        pub precise_ns => "merge_streaming_precise_ns",
        /// Rewrite wall summed across all workers.
        pub rewrite_ns => "merge_streaming_rewrite_ns",
        /// Coord-extraction wall summed across all workers (LOW only).
        pub coord_extract_ns => "merge_streaming_coord_extract_ns",
        /// Node coord pairs extracted across all workers (LOW only).
        pub coord_pairs_extracted => "merge_streaming_coord_pairs_extracted",
        /// Node blobs decompressed for coordinate extraction (LOW only).
        /// Bumped once per blob on the extraction branch, unlike
        /// `blobs_processed`, which counts every candidate and owned
        /// passthrough of every kind. Not emitted by this set: `merge`
        /// reads it into the stats it emits as `merge_loc_node_blobs_scanned`.
        pub loc_node_blobs_scanned,
        /// Way blobs with no merge work of their own, searched under
        /// `--locations-on-ways` for ways whose inline coordinates the OSC
        /// makes stale (`refresh.rs`): those whose range misses the diff,
        /// decompressed only for this, and range-overlapping false positives.
        /// Emitted through the stats as `merge_loc_refresh_blobs_scanned`.
        pub loc_refresh_blobs_scanned,
        /// Blobs rewritten only because a way in them is stale: no element
        /// of theirs is in the OSC and no create lands in their range. Not
        /// counted in `blobs_forced_rewrite`. A subset of `blobs_rewritten`.
        pub loc_refresh_only_blobs,
        /// Surviving base ways written with at least one coordinate changed
        /// to the OSC's, on every rewritten blob.
        pub loc_refreshed_ways,
        /// Positions whose coordinate changed to the OSC's.
        pub loc_refreshed_refs,
        /// Surviving base ways' refs to nodes the OSC deletes, which keep
        /// their coordinate (base and OSC disagree), counted in rewritten
        /// and searched way blobs only; see `MergeStats::loc_deleted_node_refs`.
        pub loc_deleted_node_refs,
        /// Staleness-detection wall summed across all workers.
        pub refresh_scan_ns => "merge_streaming_refresh_scan_ns",
        /// In-line framing wall summed across all workers (P1.5: avoids
        /// the writer's rayon-spawn-per-block dispatch).
        pub frame_ns => "merge_streaming_frame_ns",
        /// The largest base-read buffer capacity each worker held, summed
        /// over the workers. Sampled when a buffer is sized for a read, so a
        /// frame an owned passthrough hands on counts too. A sum of
        /// historical per-worker peaks, not the bytes held at any one moment:
        /// a buffer released between blobs still counts at its peak.
        pub read_buf_peak_bytes => "merge_streaming_read_buf_peak_bytes",
        /// Reads that needed a fresh read buffer: the frame outgrew the one
        /// held, or none was held (first read, after an owned passthrough
        /// took it, or after a release).
        pub read_buf_allocs => "merge_streaming_read_buf_allocs",
        /// The largest capacity each worker's other kept scratch held at the
        /// end of a blob, before the retention limit is applied (group
        /// scratch, node-group scratch, refresh scratch and the coordinate
        /// accumulator, its table estimated from its capacity), summed over
        /// the workers: what one blob grew them to, not what they keep after
        /// the release. Excludes the decode buffer, which the decode pool
        /// accounts, the block builder and the coordinate slots.
        pub scratch_peak_bytes => "merge_streaming_scratch_peak_bytes",
        /// A worker blocked acquiring the mutex over the shared candidate
        /// receiver, queued behind a peer that holds it. The holder keeps the
        /// lock across its receive, so this is the fan-out's queueing: a
        /// receive wait of t with n peers queued adds up to n x t here, and
        /// under `--locations-on-ways` the scanner's barrier wait lands here
        /// multiplied by the idle workers. Read it against
        /// `merge_streaming_candidate_recv_wait_ns`, never by subtraction.
        /// Only the slow path is timed (a failed `try_lock`).
        pub candidate_lock_wait_ns => "merge_streaming_candidate_lock_wait_ns",
        /// A worker holding the candidate receiver blocked on an empty
        /// channel: the scanner (or its barrier) behind the workers. A
        /// receive that finds an item records nothing.
        pub candidate_recv_wait_ns => "merge_streaming_candidate_recv_wait_ns",
    }
}

/// Run the worker pool to completion. Returns once the candidate channel
/// is closed and every worker has exited.
/// Called by `rewrite::merge` after the scanner and drain channels are ready.
///
/// Errors are not returned: every one, setup or per-blob, is published to
/// `cfg.failure` while the failing thread still holds a drain sender (the
/// drain's post-disconnect check relies on that ordering), and the drain
/// returns it. Worker panics are caught and published before sender release.
///
/// The `drain_tx` clone owned by this function is dropped on return;
/// downstream drain sees `Disconnected` once every worker's clone is
/// also dropped.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn run_workers(
    cfg: StreamingConfig,
    channels: StreamingChannels,
    counters: &WorkerCounters,
) {
    let StreamingConfig {
        base,
        direct_reads,
        diff,
        worker_count,
        locations,
        compression,
        route,
        failure,
        cancel,
        rewrite_mode,
        helpers,
    } = cfg;
    let StreamingChannels {
        candidate_rx,
        drain_tx,
    } = channels;

    // Setup failures publish while `drain_tx` is still bound here; it is
    // dropped by the return that follows. The slots are built for this pool
    // by `rewrite::wire_locations`, so a mismatch is a broken wiring, refused
    // before any worker indexes its slot.
    if let Some(loc) = locations.as_ref()
        && loc.coord_slots.len() != worker_count
    {
        failure.publish(Error::internal(format!(
            "streaming: {worker_count} workers but {} coordinate slots",
            loc.coord_slots.len()
        )));
        return;
    }

    cancel.marker("MERGE_STREAMING_START");

    // One plain description of the pinned base for the whole pool, kept
    // separate from the scanner walker's FADV_RANDOM one and the drain's
    // splice source (advice and readahead state are per description; see
    // the copy-input comment in `rewrite::merge_to`). Advice sensitivity is
    // unmeasured for this pool. Under direct reads it is `O_DIRECT`, and each
    // worker's `BaseRead` reads it in aligned spans.
    let shared_file = match crate::read::input::InputFile::for_reads(&base, direct_reads, &cancel) {
        Ok(file) => file,
        Err(e) => {
            failure.publish(e);
            return;
        }
    };

    // mpsc::Receiver isn't Sync, so workers serialize their `recv()` calls
    // through this Mutex. The guard spans a blocking `recv()`, so an idle
    // worker can hold it for as long as the channel stays empty (the whole
    // scanner barrier wait, under `--locations-on-ways`) while the others
    // queue behind it; it serializes only dequeueing, and every blob's work
    // runs after the guard is released.
    let candidate_rx = Mutex::new(candidate_rx);
    // Worker errors are located against the base PBF; captured once, not per
    // blob.
    let source: Arc<Path> = Arc::from(base.path());

    crate::threads::scope(&cancel, |scope| {
        for worker_id in 0..worker_count {
            let drain_tx = Arc::clone(&drain_tx);
            let loc = locations.as_ref().map(|l| WorkerLoc {
                slot: &l.coord_slots[worker_id],
                loc_map: &l.loc_map,
                needed: &l.needed,
                probe: &l.probe,
            });
            let file = &shared_file;
            let source = &source;
            let candidate_rx = &candidate_rx;
            let failure = &*failure;
            let diff = &*diff;
            let cancel = &cancel;

            let spawned = scope.spawn(move || {
                // Outside the unwind boundary, like `drain_tx`: a deferred
                // blob's stream sender, dropped only after publication.
                let stream_slot: StreamSlot = std::cell::RefCell::new(None);
                let stream = StreamTx {
                    slot: &stream_slot,
                    failure,
                    cancel,
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    worker_loop(
                        worker_id,
                        file,
                        source,
                        candidate_rx,
                        &drain_tx,
                        counters,
                        diff,
                        loc,
                        &compression,
                        route,
                        cancel,
                        &stream,
                        rewrite_mode,
                    )
                }));
                // Publish before this closure returns: `drain_tx` and the
                // stream slot (both bound above) are only dropped after it.
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => failure.publish(e),
                    Err(payload) => failure.publish_panic("streaming worker", payload),
                }
                drop(stream_slot);
                drop(drain_tx);
            });
            if let Err(e) = spawned {
                // Published while this function's `drain_tx` is still held,
                // as the failure protocol requires: the drain wakes, returns
                // the refusal and drops its endpoints, the scanner then stops
                // and drops the candidate sender, and the workers already
                // born leave their receive before this scope joins them.
                failure.publish(
                    Error::from(e)
                        .context(format!("spawn apply-changes streaming worker {worker_id}")),
                );
                return;
            }
        }
        // Every worker exists: the scanner's optional helpers can no longer
        // take one's place.
        helpers.open(&cancel);
    });

    // Drop our SyncSender clone explicitly so the drain sees end-of-input
    // once every worker's clone is also dropped.
    drop(drain_tx);

    cancel.marker("MERGE_STREAMING_END");
    counters.emit_all(&cancel);
    // Test-only: the same counters, kept on the run's token, so a test can
    // assert on them without an instrumentation sink.
    #[cfg(pbfhogg_test_hooks)]
    record_worker_counters(counters, &cancel);
}

#[cfg(pbfhogg_test_hooks)]
fn record_worker_counters(counters: &WorkerCounters, cancel: &crate::host::Recorder) {
    let mut recorded = Vec::new();
    counters.for_each(|name, value| recorded.push((name, value)));
    cancel
        .faults()
        .record_apply_changes_worker_counters(recorded);
}

/// Per-worker hot loop. Pulls candidates until the channel closes; for
/// each candidate dispatches to the appropriate handler.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn worker_loop(
    _worker_id: usize,
    file: &crate::read::input::InputFile,
    source: &Arc<Path>,
    candidate_rx: &Mutex<mpsc::Receiver<ScannedBlob>>,
    drain_tx: &mpsc::SyncSender<DrainMessage>,
    counters: &WorkerCounters,
    diff: &SortedDiff,
    loc: Option<WorkerLoc<'_>>,
    compression: &Compression,
    route: Route<()>,
    cancel: &crate::host::Recorder,
    stream: &StreamTx<'_>,
    rewrite_mode: RewriteMode,
) -> Result<()> {
    // The decode buffer moves into each parsed block and comes back through
    // this worker's pool when the block drops, so one buffer serves every
    // candidate instead of a fresh allocation per blob.
    let decode_pool = crate::blob::DecompressPool::new(cancel);
    let mut scratch = WorkerScratch::default();
    let mut builder = WorkerBuilder::new(BlockBuilder::new());
    // What a rewrite consults for stale inline coordinates when the mode is
    // off: nothing. It is read only under `LocMode::Required`, so it never
    // stands in for the mode itself.
    let no_probe = StaleProbe::empty();

    loop {
        let item = {
            // Poison recovery keeps the channel usable for the remaining
            // workers. Nothing can panic while the guard is held (it covers
            // only the receive), and a worker that panics elsewhere is caught
            // and published to the failure slot by `run_workers`. Both waits
            // are stall counters for `brokkr sidecar --stalls`; see their
            // docs on `WorkerCounters`.
            let rx = crate::counters::lock_recording_wait(
                candidate_rx,
                &counters.candidate_lock_wait_ns,
            );
            match crate::counters::recv_recording_wait(&rx, &counters.candidate_recv_wait_ns) {
                Ok(item) => item,
                Err(_) => break, // channel closed by scanner
            }
        };

        // Test-only: the fault plan (`crate::test_hooks`) can panic, park or
        // hold this worker at a deterministic point, exercising panic
        // publication, barrier shutdown, cancellation and scratch cleanup.
        // Production builds don't compile this block.
        #[cfg(pbfhogg_test_hooks)]
        {
            let seq = match &item {
                ScannedBlob::Candidate(d) | ScannedBlob::Passthrough(d) => d.seq,
            };
            cancel
                .faults()
                .on_apply_changes_dequeue(seq, _worker_id, || cancel.is_cancelled());
        }

        match item {
            ScannedBlob::Candidate(mut desc) => {
                handle_candidate(
                    file,
                    &mut desc,
                    drain_tx,
                    counters,
                    diff,
                    &mut builder,
                    &decode_pool,
                    &mut scratch,
                    loc,
                    &no_probe,
                    compression,
                    route,
                    &cancel.metrics().writer,
                    stream,
                    rewrite_mode,
                )
                .map_err(|e| blob_err(&desc, source, e))?;
                // Only a sent end closes a stream, so one left open after a
                // successful blob would leave the drain waiting.
                if stream.slot.borrow().is_some() {
                    return Err(Error::internal(
                        "streaming: a deferred blob returned with its stream open",
                    ));
                }
                #[cfg(pbfhogg_test_hooks)]
                cancel.faults().on_apply_changes_candidate_done(desc.seq);
            }
            ScannedBlob::Passthrough(mut desc) => {
                // Only seen here under --direct-io output (scanner routes
                // splice-capable passthroughs straight to the drain).
                // Scanner only emits Passthrough for indexed blobs
                // (`scanner.rs::is_fastpath` requires `has_indexdata`),
                // so `desc.index.count`, `desc.kind` and `desc.id_range`
                // are present and are used as given: they are indexdata
                // claims, believed and never checked against this
                // undecoded blob (reference/indexdata-trust.md).
                handle_owned_passthrough(file, &mut desc, drain_tx, counters, &mut scratch.read)
                    .map_err(|e| blob_err(&desc, source, e))?;
            }
        }
        scratch.between_tasks(counters, cancel)?;
    }

    Ok(())
}

/// Storage a worker keeps from one blob to the next, and the rule for what
/// it keeps.
///
/// Every buffer here follows a retention limit, checked once per blob after
/// its handler returns, so no single blob pins its size in the worker for the
/// rest of the run. The decode buffer follows the decode pool's own limit;
/// everything else follows `MAX_RETAINED_SCRATCH_CAPACITY`, the limit the
/// block builder applies to itself. The small scratch is sized by a block's
/// string table, its groups, one way's refs or one node blob's kept
/// coordinates, so on real data that limit never engages for it. The read
/// buffer is different: it holds an input frame, and under
/// `--locations-on-ways` ordinary way frames exceed the limit, so it is
/// released after about every way blob and regrown by the next. That was
/// measured at planet against a line that kept every frame, and the churn
/// cost no wall time above noise while the released capacity lowered the
/// peak (see `MAX_RETAINED_SCRATCH_CAPACITY` in `tunables.rs`), so the read
/// buffer takes the common limit rather than one of its own.
#[derive(Default)]
struct WorkerScratch {
    read: BaseRead,
    /// Owned here only between a decompress and the parse that moves it into
    /// its block (whose drop returns it to the decode pool), or after a
    /// refresh scan that passed its blob through without a parse; empty
    /// (capacity 0) means fetch one from the pool.
    decompress_buf: Vec<u8>,
    st_scratch: Vec<(u32, u32)>,
    gr_scratch: Vec<(u32, u32)>,
    /// Per-worker coord accumulator: one node blob's kept coordinates, flushed
    /// into the worker's shared slot before the blob's item is sent. Empty
    /// without `--locations-on-ways`.
    local_coords: FxHashMap<i64, (i32, i32)>,
    node_groups_scratch: Vec<(usize, usize)>,
    refresh_scratch: RefreshScratch,
    /// The largest `kept_bytes` seen, the share already added to
    /// `scratch_peak_bytes`.
    scratch_peak: usize,
}

impl WorkerScratch {
    /// Apply the retention limits after a blob's handler returned.
    ///
    /// Refuses a coordinate accumulator still holding entries. Every node
    /// candidate flushes before it sends its item, so a leftover means that
    /// rule broke; once the scanner has taken the barrier signal the drain has
    /// merged every slot, so coordinates flushed later would never reach the
    /// published map, and the run fails rather than silently losing them. (A
    /// late node on a base that lies about its order flushes into a slot
    /// after the merge; the drain's order guard refuses it, so those
    /// coordinates are never needed.)
    fn between_tasks(
        &mut self,
        counters: &WorkerCounters,
        invocation: &crate::host::Recorder,
    ) -> Result<()> {
        use crate::retention::release_scratch;

        if !self.local_coords.is_empty() {
            return Err(Error::internal(format!(
                "streaming: {} node coordinates were extracted but never flushed \
                 before their blob's item was sent",
                self.local_coords.len()
            )));
        }
        let kept = self.kept_bytes();
        if kept > self.scratch_peak {
            counters
                .scratch_peak_bytes
                .fetch_add((kept - self.scratch_peak) as u64, Ordering::Relaxed);
            self.scratch_peak = kept;
        }

        // The stricter scratch limit, not the read buffers' default line:
        // measured at planet under `-l` as wall-neutral with a lower peak
        // (see `MAX_RETAINED_SCRATCH_CAPACITY` in `tunables.rs`). Counted
        // with every read buffer's, in `pipeline_read_buf_releases`.
        self.read
            .buf
            .release_past(crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY, invocation);
        // The decode pool applies its limit when a parsed block returns the
        // buffer; one a refresh scan kept without a parse is checked here
        // against the same limit, and the next candidate refetches from the
        // pool.
        crate::blob::release_decode_outlier(&mut self.decompress_buf, invocation);
        release_scratch(&mut self.st_scratch);
        release_scratch(&mut self.gr_scratch);
        release_scratch(&mut self.node_groups_scratch);
        self.refresh_scratch.release_outliers();
        if map_table_bytes(&self.local_coords) > crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY {
            self.local_coords = FxHashMap::default();
        }
        Ok(())
    }

    /// Bytes of capacity the small scratch holds (everything but the read and
    /// decode buffers).
    fn kept_bytes(&self) -> usize {
        let pair = std::mem::size_of::<(u32, u32)>();
        (self.st_scratch.capacity() + self.gr_scratch.capacity()) * pair
            + self.node_groups_scratch.capacity() * std::mem::size_of::<(usize, usize)>()
            + self.refresh_scratch.capacity_bytes()
            + map_table_bytes(&self.local_coords)
    }
}

/// The worker's base-read buffer: the crate's worker read buffer
/// (`crate::read::read_buf`, exact growth), held to the scratch limit rather
/// than the read buffers' default line (`WorkerScratch::between_tasks`), with
/// this command's allocation and peak counters around it.
#[derive(Default)]
struct BaseRead {
    buf: crate::read::read_buf::ReadBuf,
    /// The largest capacity held, the share already added to
    /// `read_buf_peak_bytes`.
    peak: usize,
}

impl BaseRead {
    /// Size the buffer to `len` and pread `len` bytes at `offset`, counted in
    /// `blob_reads`.
    fn read_at(
        &mut self,
        file: &crate::read::input::InputFile,
        offset: u64,
        len: usize,
        counters: &WorkerCounters,
    ) -> Result<()> {
        counters.blob_reads.fetch_add(1, Ordering::Relaxed);
        let before = self.buf.capacity();
        let read = self.buf.read_input_at(file, offset, len).map(|_| ());
        let capacity = self.buf.capacity();
        if capacity != before {
            counters.read_buf_allocs.fetch_add(1, Ordering::Relaxed);
            if capacity > self.peak {
                counters
                    .read_buf_peak_bytes
                    .fetch_add((capacity - self.peak) as u64, Ordering::Relaxed);
                self.peak = capacity;
            }
        }
        Ok(read?)
    }
}

/// Estimated bytes of a hash table's allocation from its capacity: hashbrown
/// keeps a power-of-two bucket count at most seven-eighths full (below eight
/// buckets, one bucket short of full), with one control byte per bucket plus
/// one trailing group of control bytes. An estimate for the retention rule
/// and the peak counter, not an allocator figure.
pub(super) fn map_table_bytes<K, V>(map: &FxHashMap<K, V>) -> usize {
    let capacity = map.capacity();
    if capacity == 0 {
        return 0;
    }
    let buckets = if capacity < 8 {
        (capacity + 1).next_power_of_two()
    } else {
        (capacity.saturating_mul(8) / 7).next_power_of_two()
    };
    buckets.saturating_mul(std::mem::size_of::<(K, V)>() + 1) + 16
}

/// Slow-path candidate: pread body, decompress, coord extraction
/// (Node + LOW), parse, precise check, false-positive or rewrite.
#[allow(clippy::too_many_arguments)]
// Sequential slow-path handler - the stages (pread, decompress, coord
// extract, parse, precise check, rewrite) share enough scratch state
// (the worker's `WorkerScratch`) that a split
// would fragment the descriptor pipeline without clarifying it.
#[allow(clippy::too_many_lines)]
fn handle_candidate(
    file: &crate::read::input::InputFile,
    desc: &mut BlobDescriptor,
    drain_tx: &mpsc::SyncSender<DrainMessage>,
    counters: &WorkerCounters,
    diff: &SortedDiff,
    builder: &mut WorkerBuilder,
    decode_pool: &std::sync::Arc<crate::blob::DecompressPool>,
    scratch: &mut WorkerScratch,
    loc: Option<WorkerLoc<'_>>,
    no_probe: &StaleProbe,
    compression: &Compression,
    route: Route<()>,
    metrics: &crate::write::metrics::WriterMetrics,
    stream: &StreamTx<'_>,
    rewrite_mode: RewriteMode,
) -> Result<()> {
    counters.blobs_processed.fetch_add(1, Ordering::Relaxed);
    let WorkerScratch {
        read,
        decompress_buf,
        st_scratch,
        gr_scratch,
        local_coords,
        node_groups_scratch,
        refresh_scratch,
        scratch_peak: _,
    } = scratch;

    // Under --locations-on-ways an OSC that moves a node makes every way
    // using it stale, whether or not the OSC touches the way. So the scanner
    // sends every indexed way blob here, not only those whose range meets
    // the diff (`scanner.rs`). One whose range misses the diff would have
    // been passed through untouched: it is decompressed and searched for a
    // stale way without a full parse, and passed through as before when it
    // holds none (see `refresh::detect_stale_wire`).
    // The probe a rewrite consults: the OSC's nodes under the mode, the empty
    // one otherwise (read only under `LocMode::Required`).
    let probe = loc.map_or(no_probe, |l| l.probe);
    let refresh_scan = loc.is_some()
        && probe.has_upserts()
        && desc.kind == ElementKind::Way
        && desc.index.is_some()
        && desc
            .id_range
            .is_some_and(|(min, max)| !diff.range_overlaps(ElementKind::Way, min, max));
    // Set when the only reason to rewrite this blob is a stale way.
    let mut refresh_only = false;

    // One read per blob. An indexed blob on the owned route may leave as its
    // own frame (a false positive, or a refresh scan that finds nothing), so
    // the whole frame is read once and shipped from `read_buf` without a
    // second pread; only the body is decompressed. A refresh scan reads the
    // whole frame on both routes. Every other read, every splice-route
    // candidate's included, is the body alone, which is all a rewrite, a
    // `CopyRange` or an unindexed blob's reframe needs.
    let whole_frame = refresh_scan || (!route.is_splice() && desc.index.is_some());
    let body = if whole_frame {
        read.read_at(file, desc.frame_start, desc.frame_len, counters)?;
        desc.blob_offset
            .checked_add(desc.data_size)
            .filter(|&end| end <= read.buf.bytes().len())
            .map(|end| desc.blob_offset..end)
            .ok_or_else(|| Error::internal("streaming: blob body outside its frame"))?
    } else {
        let body_offset = desc.frame_start + desc.blob_offset as u64;
        read.read_at(file, body_offset, desc.data_size, counters)?;
        0..desc.data_size
    };
    let read_buf = &mut read.buf;
    let t_decompress = crate::counters::Stopwatch::start();
    if decompress_buf.capacity() == 0 {
        // The last parsed block took the buffer; fetch it back.
        *decompress_buf = crate::blob::pool_get(Some(decode_pool), 0);
    }
    let payload = decompress_blob_raw(&read_buf.bytes()[body.clone()], decompress_buf)?;
    t_decompress.record_ns(&counters.decompress_ns);

    // The blob's indexdata claim, `None` for an unindexed blob. Every
    // decoded candidate checks it on the one complete walk of its elements
    // it makes anyway, and its order against the header's sort claim
    // (`classify::BlobWalk`), before its item leaves this worker.
    let claim = desc.index;

    if refresh_scan {
        counters
            .loc_refresh_blobs_scanned
            .fetch_add(1, Ordering::Relaxed);
        let t_scan = crate::counters::Stopwatch::start();
        let mut walk = blob_walk(claim.as_ref());
        let detection = detect_stale_wire(
            payload.as_bytes(),
            probe,
            node_groups_scratch,
            &mut refresh_scratch.hits,
            &mut walk,
        )?;
        t_scan.record_ns(&counters.refresh_scan_ns);
        if !detection.stale {
            let first = walk.finish()?;
            counters
                .loc_deleted_node_refs
                .fetch_add(detection.deleted_refs, Ordering::Relaxed);
            return pass_through_indexed(desc, drain_tx, counters, read_buf, route, first);
        }
        refresh_only = true;
    }

    // An unindexed blob (`--force`; the scanner sends every one here) gets
    // the sidecars the writer would give it, derived from the payload by the
    // same scan plain `cat` uses. They replace the scanner's placeholder
    // kind and range below, and a blob the diff leaves alone is reframed
    // with them rather than copied: a raw copy would leave it unindexed
    // beside the indexed blobs the rewrites produce, a partially indexed
    // output that every command but cat (diff, sort, apply-changes itself)
    // refuses. Indexed blobs skip this; their claims are checked by the walk
    // instead (reference/indexdata-trust.md, "Range, count and order claims
    // refused at decode").
    let scanned = if desc.index.is_none() {
        Some(crate::blob_meta::scan_block_ids_and_tags(
            payload.as_bytes(),
        )?)
    } else {
        None
    };

    if let Some(loc) = loc
        && desc.kind == ElementKind::Node
    {
        let needed = loc.needed;
        let t_extract = crate::counters::Stopwatch::start();
        let mut hits = 0u64;
        // Every node is decoded and validated; only the ones an OSC way
        // references are kept, so the per-worker map doesn't grow with
        // the whole base PBF's coord population. An extraction error is
        // fatal: dropping this blob's coordinates would surface later
        // only as an unexplained count of unresolved references.
        //
        // A kept node is about to become an inline way location this
        // command writes, so it must lie in the geographic domain, the
        // rule the altw sparse and external stores apply to the nodes
        // they join. It is judged here, on the kept nodes only, not in
        // the scanner, so the per-node cost of the scan is unchanged; an
        // unreferenced out-of-domain node is passed through like any
        // other node content. Like the altw stores, it judges the
        // truncated decimicrodegree, so a value within 100 nanodegrees
        // past a limit is accepted at the limit (`check --locations`
        // judges the exact value and reports it). OSC node coordinates
        // are domain-checked at OSC parse and replace base ones in the
        // drain; `needed` holds no OSC-upserted node.
        //
        // A base node can occur more than once. Identical records are
        // harmless; records at different coordinates are refused here, at
        // the worker flush and at the drain merge - every point where one
        // value could replace another - so no coordinate is chosen by blob
        // order or by worker assignment.
        let mut out_of_domain: Option<(i64, i32, i32)> = None;
        let mut conflict: Option<Conflict> = None;
        extract_node_coords(payload.as_bytes(), node_groups_scratch, |id, lat, lon| {
            if !needed.contains(&id) {
                return;
            }
            if !crate::coord_pack::in_domain(lat, lon) {
                out_of_domain.get_or_insert((id, lat, lon));
                return;
            }
            if let Some(prev) = local_coords.insert(id, (lat, lon))
                && prev != (lat, lon)
            {
                conflict.get_or_insert((id, prev, (lat, lon)));
            }
            hits += 1;
        })?;
        if let Some((id, lat, lon)) = out_of_domain {
            return Err(out_of_domain_node_err(id, lat, lon));
        }
        if let Some((id, a, b)) = conflict {
            return Err(conflicting_base_node_err(id, a, b));
        }
        counters
            .loc_node_blobs_scanned
            .fetch_add(1, Ordering::Relaxed);
        counters
            .coord_pairs_extracted
            .fetch_add(hits, Ordering::Relaxed);
        t_extract.record_ns(&counters.coord_extract_ns);
    }

    // The barrier publishes the map before it dispatches a way candidate.
    // A node candidate can still see Pending, which refuses any way add.
    let loc_arc = loc.and_then(|l| l.loc_map.get().cloned());
    let loc_mode = match loc {
        None => LocMode::Off,
        Some(_) => LocMode::on(loc_arc.as_deref()),
    };
    let t_parse = crate::counters::Stopwatch::start();
    let raw = payload.into_vec();
    let (_, validated) = BlockBuffer::new(
        raw,
        Some(decode_pool),
        st_scratch,
        gr_scratch,
        claim.map(|c| c.kind),
    )
    .project(|_, _| NoProjection)?;
    t_parse.record_ns(&counters.parse_ns);
    if rewrite_mode == RewriteMode::Wire
        && let Some(index) = claim.as_ref()
    {
        let t_rewrite = crate::counters::Stopwatch::start();
        let inputs = WireInputs {
            claim: index,
            diff,
            loc: loc_mode,
            probe,
            compression,
            metrics,
        };
        let wire = try_rewrite(&validated, inputs, builder.task()?, refresh_only);
        let elapsed = t_rewrite.elapsed_ns();
        if let Some(wire) = wire {
            if let Some(loc) = loc
                && !local_coords.is_empty()
            {
                flush_local_coords(loc.slot, local_coords)?;
            }
            record_wire_rewrite(counters, &wire, elapsed, refresh_only);
            return publish_rewrite(
                drain_tx,
                desc.seq,
                index.kind,
                (index.min_id, index.max_id),
                wire.first,
                wire.output,
            );
        }
        counters.rewrite_ns.fetch_add(elapsed, Ordering::Relaxed);
    }
    let t_parse = crate::counters::Stopwatch::start();
    let block = validated.into_block();
    t_parse.record_ns(&counters.parse_ns);

    // What an unindexed blob's payload makes of it, decided before either
    // output branch below so an overlapping blob cannot bypass it.
    let derived = match scanned {
        None => None,
        Some((Some(index), tags)) => Some(Derived::Indexed {
            index,
            tagdata: tags
                .as_ref()
                .and_then(crate::blob_meta::TagIndex::serialize),
        }),
        Some((None, _)) => match single_kind_range(&block)? {
            Some((kind, min_id, max_id)) => Some(Derived::Reencode {
                kind,
                min_id,
                max_id,
            }),
            None => return send_drain(drain_tx, DrainItem::Omitted { seq: desc.seq }),
        },
    };

    let t_precise = crate::counters::Stopwatch::start();
    let mut walk = blob_walk(claim.as_ref());
    let overlaps = block_overlaps_diff(&block, diff, &mut walk)?;
    if !overlaps {
        // A miss visited every element: the walk is complete.
        walk.finish()?;
    }
    t_precise.record_ns(&counters.precise_ns);
    // The first element, which the precise check visits before any early
    // return. An indexed blob with none was refused by `finish` (a miss);
    // an unindexed one with none was omitted above.
    let first = walk
        .first()
        .ok_or_else(|| Error::internal("streaming: a decoded candidate without an element"))?;

    // Sync per-worker coords into the shared slot before emitting the
    // DrainItem. This guarantees the drain's barrier merge (which fires
    // once it has processed every seq below the scanner's node boundary)
    // sees coords for every node blob
    // whose output has been processed - the `local_coords` map is
    // private and the drain reads only the shared `CoordSlot`s. For
    // non-Node blobs `local_coords` is empty so this is a no-op.
    if let Some(loc) = loc
        && !local_coords.is_empty()
    {
        flush_local_coords(loc.slot, local_coords)?;
    }

    // On the --force path the scanner fills `desc` with a placeholder
    // `kind=Node` and `id_range=None` because it can't distinguish blob
    // kinds without decompressing. The payload's own values replace them
    // so the drain credits `base_*` on the real kind, the rewrite slice
    // lookup and create dispatch see correct values, and type-transition
    // logic doesn't fire spurious Way->Node/Relation->Node flushes that
    // would drain remaining upserts as trailing creates. Indexed
    // descriptors carry their claimed values (the scanner sets `id_range`
    // exactly when `index` is present).
    let (effective_kind, effective_min_id, effective_max_id) = match (&derived, desc.id_range) {
        (Some(Derived::Indexed { index, .. }), _) => (index.kind, index.min_id, index.max_id),
        (
            Some(Derived::Reencode {
                kind,
                min_id,
                max_id,
            }),
            _,
        ) => (*kind, *min_id, *max_id),
        (None, Some((min, max))) => (desc.kind, min, max),
        (None, None) => {
            return Err(Error::internal(
                "streaming: indexed descriptor without an id range",
            ));
        }
    };
    let inline_upserts = upsert_slice(
        diff,
        effective_kind,
        first,
        effective_min_id,
        effective_max_id,
    );
    // A blob no single index describes cannot be copied with one, so it is
    // re-encoded even when the diff leaves it alone: `BlockBuilder` writes
    // indexed single-kind blocks.
    let must_reencode = matches!(derived, Some(Derived::Reencode { .. }));

    // Passthrough is only sound when the blob needs no edit AND no create
    // lands inside its ID span. `block_overlaps_diff` answers the first
    // question only: a pure create whose ID falls in the blob's interior
    // matches no base element, so `overlaps` is false while
    // `inline_upserts` is non-empty. Shipping the blob verbatim then
    // leaves that create to the *next* blob's gap-create pass (or to the
    // type transition), i.e. emitted after larger IDs - and
    // `build_header_bytes` stamps `Sort.Type_then_ID` unconditionally, so
    // the result is a PBF that claims an ordering it does not have.
    // Forcing the rewrite lets `rewrite_block_parallel` interleave the
    // create at its sorted position and lets the drain advance the upsert
    // cursor past this blob's range.
    // A candidate that needs no merge work may still hold a stale way under
    // --locations-on-ways; its ways all survive (none is in the diff).
    if !overlaps
        && inline_upserts.is_empty()
        && !must_reencode
        && !refresh_only
        && loc.is_some()
        && probe.has_upserts()
        && effective_kind == ElementKind::Way
    {
        counters
            .loc_refresh_blobs_scanned
            .fetch_add(1, Ordering::Relaxed);
        let t_scan = crate::counters::Stopwatch::start();
        let detection = detect_stale_block(&block, probe, &mut refresh_scratch.hits)?;
        t_scan.record_ns(&counters.refresh_scan_ns);
        if detection.stale {
            refresh_only = true;
        } else {
            counters
                .loc_deleted_node_refs
                .fetch_add(detection.deleted_refs, Ordering::Relaxed);
        }
    }

    if !overlaps && inline_upserts.is_empty() && !must_reencode && !refresh_only {
        counters
            .blobs_false_positive
            .fetch_add(1, Ordering::Relaxed);
        if let Some(Derived::Indexed { index, tagdata }) = &derived {
            // The original compressed body under a rebuilt header carrying
            // the scanned sidecars: no recompression, on either route. Any
            // prepass sidecar the input header carried is dropped, which
            // the output header allows: it declares no way enrichment
            // (`Ways::Reencoded` in `build_header_bytes`).
            let frame_bytes = reframe_raw_with_index(
                &read_buf.bytes()[body],
                &index.serialize(),
                tagdata.as_deref(),
                metrics,
            )?;
            return send_drain(
                drain_tx,
                DrainItem::OwnedBytes {
                    seq: desc.seq,
                    frame_bytes,
                    kind: effective_kind,
                    id_range: (effective_min_id, effective_max_id),
                    observed_first: Some(first),
                    count: index.count,
                    verbatim: false,
                },
            );
        }
        // An indexed blob, which leaves as it came: spliced, or on the owned
        // route shipped from the frame read above.
        return pass_through_indexed(desc, drain_tx, counters, read_buf, route, Some(first));
    }
    if refresh_only {
        counters
            .loc_refresh_only_blobs
            .fetch_add(1, Ordering::Relaxed);
    } else if !overlaps {
        counters
            .blobs_forced_rewrite
            .fetch_add(1, Ordering::Relaxed);
    }

    let t_rewrite = crate::counters::Stopwatch::start();
    // P1.5: the rewrite frames each output block in-line, on this worker,
    // so drain submissions bypass the writer's
    // `rayon::spawn`-per-block dispatch (which was the dominant contributor
    // to `writer_pipeline_send_wait_ns` at planet). The rewrite makes its
    // own complete walk (on a precise-check hit the walk above stopped at
    // the hit) and returns frames only once that walk has ended, so a framing
    // error can outrank a later walk refusal of the same blob; either way
    // the run fails unpublished.
    let seq = desc.seq;
    let id_range = (effective_min_id, effective_max_id);
    // A deferred blob's item, sent before its frames are written again:
    // the stream's sender goes into the worker's slot, which outlives any
    // failure publication (`StreamSlot`).
    let open = |stats| {
        let (tx, rx) = mpsc::sync_channel(crate::tunables::APPLY_CHANGES_REWRITE_STREAM_FRAMES);
        if stream.slot.replace(Some(tx)).is_some() {
            return Err(Error::internal(
                "streaming: a deferred blob opened a stream while another was open",
            ));
        }
        send_drain(
            drain_tx,
            DrainItem::Rewritten {
                seq,
                frames: RewrittenFrames::Stream(rx),
                kind: effective_kind,
                id_range,
                observed_first: first,
                stats,
            },
        )
    };
    let inputs = Inputs {
        block: &block,
        diff,
        kind: effective_kind,
        loc: loc_mode,
        probe,
        compression,
        metrics,
        rewrite_mode,
    };
    let output = rewrite_block_parallel(
        inputs,
        builder.task()?,
        inline_upserts,
        refresh_scratch,
        claim.as_ref(),
        stream,
        open,
    )?;
    record_rewrite(counters, &output, t_rewrite.elapsed_ns());
    publish_rewrite(drain_tx, seq, effective_kind, id_range, first, output)
}

fn record_wire_rewrite(
    counters: &WorkerCounters,
    wire: &WireRewrite,
    elapsed: u64,
    refresh_only: bool,
) {
    if refresh_only {
        counters
            .loc_refresh_only_blobs
            .fetch_add(1, Ordering::Relaxed);
    } else if wire.forced {
        counters
            .blobs_forced_rewrite
            .fetch_add(1, Ordering::Relaxed);
    }
    record_rewrite(counters, &wire.output, elapsed);
}

fn record_rewrite(counters: &WorkerCounters, output: &RewriteOutput, elapsed: u64) {
    counters
        .rewrite_ns
        .fetch_add(elapsed.saturating_sub(output.frame_ns), Ordering::Relaxed);
    counters
        .frame_ns
        .fetch_add(output.frame_ns, Ordering::Relaxed);
    counters
        .loc_refreshed_ways
        .fetch_add(output.refresh.ways, Ordering::Relaxed);
    counters
        .loc_refreshed_refs
        .fetch_add(output.refresh.refs, Ordering::Relaxed);
    counters
        .loc_deleted_node_refs
        .fetch_add(output.refresh.deleted_refs, Ordering::Relaxed);

    counters.blobs_rewritten.fetch_add(1, Ordering::Relaxed);
}

fn publish_rewrite(
    drain_tx: &mpsc::SyncSender<DrainMessage>,
    seq: u64,
    kind: ElementKind,
    id_range: (i64, i64),
    first: i64,
    output: RewriteOutput,
) -> Result<()> {
    let Some(frames) = output.frames else {
        // Streamed: the item went with the stream.
        return Ok(());
    };
    send_drain(
        drain_tx,
        DrainItem::Rewritten {
            seq,
            frames: RewrittenFrames::Held(frames),
            kind,
            id_range,
            observed_first: first,
            stats: output.stats,
        },
    )
}

/// What an unindexed blob's payload says about it, for the sidecars the
/// output needs.
enum Derived {
    /// One index describes the blob: the scan's index and tag key set.
    Indexed {
        index: crate::blob_meta::BlobIndex,
        tagdata: Option<Vec<u8>>,
    },
    /// No index describes the blob, but its elements are all one kind (one
    /// group carries more than one element field), so a re-encode through
    /// `BlockBuilder` turns it into indexed single-kind blocks. The kind and
    /// numeric ID range come from its decoded elements.
    Reencode {
        kind: ElementKind,
        min_id: i64,
        max_id: i64,
    },
}

/// The kind and numeric `(min, max)` ID range of a block no single index
/// describes, walked from its decoded elements; `None` when it yields none.
///
/// The kind comes from the first decoded element, never `block_type()`:
/// that reads only each group's first field, so a group holding an empty
/// `DenseNodes` and then a way would pass for nodes.
///
/// Elements of more than one kind are refused. The drain places each blob
/// by one kind (type transitions, gap creates, the upsert cursor and the
/// order watermark), so another kind's modifications would be written
/// twice and its creates out of type order under the sorted stamp. Such a
/// blob reaches this only on `--force`: on indexed input it carries no
/// indexdata, and the scanner's walk refuses the partially indexed base.
fn single_kind_range(block: &crate::PrimitiveBlock) -> Result<Option<(ElementKind, i64, i64)>> {
    use crate::Element;

    let mut found: Option<(ElementKind, i64, i64)> = None;
    for element in block.elements_skip_metadata() {
        let (kind, id) = match &element {
            Element::DenseNode(dn) => (ElementKind::Node, dn.id()),
            Element::Node(n) => (ElementKind::Node, n.id()),
            Element::Way(w) => (ElementKind::Way, w.id()),
            Element::Relation(r) => (ElementKind::Relation, r.id()),
        };
        found = match found {
            None => Some((kind, id, id)),
            Some((k, min_id, max_id)) if k == kind => Some((k, min_id.min(id), max_id.max(id))),
            Some((k, _, _)) => {
                return Err(Error::invalid_data(format!(
                    "the blob mixes {} and {} elements, which apply-changes cannot \
                     place in type order. Re-encode the base so that each blob holds \
                     one kind of element (a plain cat splits such blobs), and rerun",
                    k.as_str(),
                    kind.as_str()
                )));
            }
        };
    }
    Ok(found)
}

/// The scanner's passthrough of an indexed blob on the owned route
/// (`--direct-io`): pread the **full framed bytes** and ship them so the
/// drain can forward the frame without re-framing.
fn handle_owned_passthrough(
    file: &crate::read::input::InputFile,
    desc: &mut BlobDescriptor,
    drain_tx: &mpsc::SyncSender<DrainMessage>,
    counters: &WorkerCounters,
    read: &mut BaseRead,
) -> Result<()> {
    counters.blobs_processed.fetch_add(1, Ordering::Relaxed);
    read.read_at(file, desc.frame_start, desc.frame_len, counters)?;
    // Read but never decoded: no observed first element.
    pass_through_indexed(desc, drain_tx, counters, &mut read.buf, Route::Owned, None)
}

/// Pass an indexed blob through unchanged. On the splice route the drain
/// copies its frame (`CopyRange`); on the owned route `read_buf` must hold
/// that whole frame, which moves into a verbatim `OwnedBytes` without
/// another read, leaving `read_buf` empty for the next pread. Either way
/// the drain credits the blob's indexdata `count` to `base_<kind>` (a zero
/// would make the per-kind totals drift, gap #7), and counts it as an index
/// hit. `observed_first` is the first element of a blob a worker decoded,
/// whose claim, `count` included, its walk has verified; `None` for one
/// never decoded, whose claim is believed (reference/indexdata-trust.md).
fn pass_through_indexed(
    desc: &mut BlobDescriptor,
    drain_tx: &mpsc::SyncSender<DrainMessage>,
    counters: &WorkerCounters,
    read_buf: &mut crate::read::read_buf::ReadBuf,
    route: Route<()>,
    observed_first: Option<i64>,
) -> Result<()> {
    if route.is_splice() {
        let item = desc.take_copy_range(observed_first).ok_or_else(|| {
            Error::internal("streaming: a blob without indexdata reached the splice")
        })?;
        return send_drain(drain_tx, item);
    }
    let (Some(index), Some(id_range)) = (desc.index.as_ref(), desc.id_range) else {
        return Err(Error::internal(
            "streaming: owned passthrough of a blob without indexdata",
        ));
    };
    if read_buf.bytes().len() != desc.frame_len {
        return Err(Error::internal(
            "streaming: owned passthrough without its whole frame read",
        ));
    }
    counters
        .blobs_owned_passthrough
        .fetch_add(1, Ordering::Relaxed);
    send_drain(
        drain_tx,
        DrainItem::OwnedBytes {
            seq: desc.seq,
            // Moved on whole, not released: the drain holds it now.
            frame_bytes: read_buf.take(),
            kind: desc.kind,
            id_range,
            observed_first,
            count: index.count,
            verbatim: true,
        },
    )
}

/// Compute the inline-upsert slice for one decoded blob: upserts whose OSM
/// ID key falls in `[key(first), blob_osm_last_key(min, max)]`, `first`
/// being the blob's first element.
///
/// Not the range's conservative first key: for a mixed-sign range that is
/// key 0, which reaches back over the previous blob's span, so blobs
/// `[-1]` and `[-2, 1]` (holding -2 and 1) would both take an upsert of -1
/// and write it twice. From the first element on, the slices of
/// consecutive blobs are disjoint once the drain's order guard has held
/// (equality is one ID held twice by the base, each copy replaced where it
/// stands). Upserts between the previous blob and `first` are the drain's
/// gap creates, bounded by the same first element
/// (`descriptor::Placement::gap_bound`).
///
/// Returned as an index range into `diff.upserts(kind)`.
fn upsert_slice(
    diff: &SortedDiff,
    kind: ElementKind,
    first: i64,
    min_id: i64,
    max_id: i64,
) -> std::ops::Range<usize> {
    diff.upsert_range(
        kind,
        first,
        crate::osm_id::blob_osm_last_key(min_id, max_id),
    )
}

/// Drain `local` into the worker's shared coord slot. Acquires the mutex
/// for the duration of the merge; the drain reads via the same Arc so
/// the publish is atomic from its perspective.
///
/// A poisoned slot is recovered, but its contents are not evidence of a
/// complete node phase: a worker panic invalidates the run. The panicking
/// worker publishes its caught panic shortly after unwinding, and never
/// delivers the node item it was processing, so the drain cannot publish a
/// map built without it; the failure is checked again at shutdown.
/// Refusal for a base node an OSC way references whose coordinates lie
/// outside the geographic domain. Out of line: normal input never reaches it.
#[cold]
#[inline(never)]
fn out_of_domain_node_err(node_id: i64, lat: i32, lon: i32) -> Error {
    Error::invalid_data(format!(
        "node {node_id} has coordinates outside the geographic domain \
         (lat {lat}, lon {lon} in decimicrodegrees; latitude must be \
         within +/-90 degrees and longitude within +/-180). Refusing to \
         write it as an inline way location."
    ))
}

/// A node id and the two coordinates its base records disagree on.
type Conflict = (i64, (i32, i32), (i32, i32));

/// Two base records for one needed node at different coordinates. Neither
/// is evidence the other is wrong, so no winner is picked.
#[cold]
#[inline(never)]
fn conflicting_base_node_err(node_id: i64, a: (i32, i32), b: (i32, i32)) -> Error {
    Error::invalid_data(format!(
        "node {node_id} occurs more than once in the base with different \
         coordinates (lat {}, lon {} and lat {}, lon {} in decimicrodegrees). \
         Refusing to choose one as an inline way location.",
        a.0, a.1, b.0, b.1
    ))
}

/// Move `src` into `dst`, refusing a node both hold at different
/// coordinates. Merge order then cannot decide a coordinate.
pub(super) fn merge_coords(
    dst: &mut FxHashMap<i64, (i32, i32)>,
    src: impl IntoIterator<Item = (i64, (i32, i32))>,
) -> crate::error::Result<()> {
    for (id, coord) in src {
        if let Some(prev) = dst.insert(id, coord)
            && prev != coord
        {
            return Err(conflicting_base_node_err(id, prev, coord));
        }
    }
    Ok(())
}

fn flush_local_coords(
    slot: &Arc<Mutex<FxHashMap<i64, (i32, i32)>>>,
    local: &mut FxHashMap<i64, (i32, i32)>,
) -> crate::error::Result<()> {
    if local.is_empty() {
        return Ok(());
    }
    let mut shared = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if shared.is_empty() {
        std::mem::swap(&mut *shared, local);
        Ok(())
    } else {
        merge_coords(&mut shared, local.drain())
    }
}

/// Send to the drain. Fails only once the drain has dropped its receiver,
/// which it does on its own error or cancellation; the worker propagates
/// this error, which ends it, and the drain's cause is what the run reports.
fn send_drain(drain_tx: &mpsc::SyncSender<DrainMessage>, item: DrainItem) -> Result<()> {
    drain_tx
        .send(DrainMessage::Item(item))
        .map_err(|_| Error::internal("streaming: drain closed worker-to-drain channel"))
}

/// Locate a per-blob error at the base blob that failed: the file, the
/// walker's blob ordinal and the frame offset. `source` is captured once per
/// pool, so there is no per-blob reference counting.
fn blob_err(desc: &BlobDescriptor, source: &Arc<Path>, e: Error) -> Error {
    e.context("apply-changes: base blob")
        .locate(crate::error::Location::new(
            Some(source),
            Some(desc.blob_index),
            Some(crate::ByteOffset(desc.frame_start)),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunables::{DECOMPRESS_POOL_MAX_RETAINED_CAPACITY, MAX_RETAINED_SCRATCH_CAPACITY};
    use std::os::unix::fs::FileExt as _;

    fn input(
        len: usize,
    ) -> (
        pbfhogg_test_scratch::TestScratch,
        crate::read::input::InputFile,
    ) {
        let dir = crate::path_guard::tests::scratch();
        let file = dir.anonymous_file();
        let bytes: Vec<u8> = (0..len).map(byte).collect();
        file.write_all_at(&bytes, 0).expect("write input");
        let input = crate::read::input::InputFile::buffered_for_tests(
            std::sync::Arc::new(file),
            std::sync::Arc::from(std::path::Path::new("anonymous")),
        );
        (dir, input)
    }

    /// The input's byte at offset `i`.
    fn byte(i: usize) -> u8 {
        u8::try_from(i % 251).expect("below 251")
    }

    fn load(counter: &std::sync::atomic::AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }

    /// The read buffer grows to exactly the frame it reads, allocates only
    /// when a frame outgrows it, and a smaller frame reuses it.
    #[test]
    fn read_buffer_grows_exactly_and_only_on_a_larger_frame() {
        let (_dir, file) = input(10_000);
        let counters = WorkerCounters::new();
        let mut read = BaseRead::default();

        read.read_at(&file, 0, 3_000, &counters).expect("read");
        read.read_at(&file, 100, 3_001, &counters).expect("read");
        let grown = read.buf.capacity();
        assert!(
            (3_001..6_000).contains(&grown),
            "a growth is sized to the frame, not doubled: {grown}"
        );
        read.read_at(&file, 7, 1_000, &counters).expect("read");
        assert_eq!(
            read.buf.capacity(),
            grown,
            "a smaller frame reuses the buffer"
        );
        let expected: Vec<u8> = (7..1_007).map(byte).collect();
        assert_eq!(read.buf.bytes(), expected);

        assert_eq!(load(&counters.blob_reads), 3);
        assert_eq!(load(&counters.read_buf_allocs), 2);
        assert_eq!(load(&counters.read_buf_peak_bytes), grown as u64);
    }

    /// Between blobs the small scratch past the scratch limit, and a kept
    /// decode buffer past the decode pool's limit, are released; smaller
    /// ones are kept, and the peak counter records what was held.
    #[test]
    fn between_tasks_releases_outliers_and_keeps_the_rest() {
        let counters = WorkerCounters::new();
        let mut scratch = WorkerScratch::default();
        let pairs = MAX_RETAINED_SCRATCH_CAPACITY / std::mem::size_of::<(u32, u32)>();
        scratch.st_scratch = Vec::with_capacity(pairs + 1);
        scratch.gr_scratch = Vec::with_capacity(16);
        scratch.decompress_buf = Vec::with_capacity(DECOMPRESS_POOL_MAX_RETAINED_CAPACITY + 1);
        scratch.local_coords = FxHashMap::with_capacity_and_hasher(
            MAX_RETAINED_SCRATCH_CAPACITY / std::mem::size_of::<(i64, (i32, i32))>(),
            Default::default(),
        );

        let call = crate::host::Call::detached();
        scratch
            .between_tasks(&counters, &call)
            .expect("between tasks");
        assert_eq!(scratch.st_scratch.capacity(), 0);
        assert!(scratch.gr_scratch.capacity() >= 16);
        assert_eq!(scratch.decompress_buf.capacity(), 0);
        assert_eq!(scratch.local_coords.capacity(), 0);
        assert!(load(&counters.scratch_peak_bytes) > 2 * MAX_RETAINED_SCRATCH_CAPACITY as u64);
        // Counted as the decode pool counts the buffers it drops.
        assert_eq!(load(&call.metrics().decompress.oversize_drops), 1);

        scratch.decompress_buf = Vec::with_capacity(DECOMPRESS_POOL_MAX_RETAINED_CAPACITY);
        scratch
            .between_tasks(&counters, &call)
            .expect("between tasks");
        assert_eq!(
            scratch.decompress_buf.capacity(),
            DECOMPRESS_POOL_MAX_RETAINED_CAPACITY
        );
    }

    /// The base-read buffer is held to the scratch limit, stricter than the
    /// read buffers' default line: a frame between the two is released
    /// between blobs and counted with every read buffer's release, one at
    /// the scratch limit is kept.
    #[test]
    fn between_tasks_holds_the_read_buffer_to_the_scratch_limit() {
        use crate::tunables::READ_BUF_MAX_RETAINED_CAPACITY;
        let frame = MAX_RETAINED_SCRATCH_CAPACITY + 1;
        assert!(frame <= READ_BUF_MAX_RETAINED_CAPACITY);
        let (_dir, file) = input(frame);
        let counters = WorkerCounters::new();
        let call = crate::host::Call::detached();
        let mut scratch = WorkerScratch::default();

        scratch
            .read
            .read_at(&file, 0, MAX_RETAINED_SCRATCH_CAPACITY, &counters)
            .expect("read");
        scratch
            .between_tasks(&counters, &call)
            .expect("between tasks");
        assert_eq!(scratch.read.buf.capacity(), MAX_RETAINED_SCRATCH_CAPACITY);

        scratch
            .read
            .read_at(&file, 0, frame, &counters)
            .expect("read");
        scratch
            .between_tasks(&counters, &call)
            .expect("between tasks");
        assert_eq!(scratch.read.buf.capacity(), 0);
        let metrics = &call.metrics().decompress;
        assert_eq!(load(&metrics.read_buf_releases), 1);
        assert_eq!(load(&metrics.read_buf_release_capacity_bytes), frame as u64);
    }

    /// Coordinates still in the accumulator after a blob's handler returned
    /// were never flushed, and fail the run.
    #[test]
    fn between_tasks_refuses_unflushed_coordinates() {
        let counters = WorkerCounters::new();
        let mut scratch = WorkerScratch::default();
        scratch.local_coords.insert(7, (1, 2));
        crate::test_support::assert_err_kind!(
            scratch.between_tasks(&counters, &crate::host::Call::detached()),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("never flushed")
        );
    }

    /// The merge every coordinate map goes through (worker flush and drain
    /// publish) accepts identical duplicates and refuses differing ones,
    /// whichever map holds which.
    #[test]
    fn merge_coords_refuses_only_differing_duplicates() {
        let mut dst = FxHashMap::default();
        dst.insert(1, (10, 20));
        assert!(super::merge_coords(&mut dst, [(1, (10, 20)), (2, (30, 40))]).is_ok());
        assert_eq!(dst.len(), 2);
        let Err(err) = super::merge_coords(&mut dst, [(2, (30, 41))]) else {
            panic!("a differing duplicate must be refused");
        };
        assert!(err.to_string().contains("different coordinates"), "{err}");
    }
}
