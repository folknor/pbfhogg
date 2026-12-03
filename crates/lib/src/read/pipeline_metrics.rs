//! Sidecar counters for the 3-stage pipelined PBF reader (`run_pipeline`).
//!
//! # Invocation totals, re-emitted at the end of every pipelined read
//!
//! [`PipelineMetrics`] is one set per invocation
//! (`crate::counters::InvocationMetrics`), never reset. Every pipelined read
//! of the invocation adds into it (sums for the counts and waits, the
//! maximum for the high-water and peak counters), and every pipelined read
//! emits the whole set once its stages have joined, on success and error
//! alike. Every counter only grows, so for pipelined reads that run one
//! after another each emission is a snapshot of the invocation so far and
//! the last is its total. Concurrent reads of one invocation can emit out of
//! order (one loads a value, the other emits a later total first), but the
//! maximum of each name is still the total, and that is what the sidecar
//! reads: `brokkr sidecar --stalls` takes the maximum of each `*_wait_ns`
//! name as its total. A command that ran several pipelined reads reports
//! their sum.
//!
//! One instance per pipeline was weighed and declined. Emitting per-run
//! values would make `--stalls` report only the largest pass of an
//! invocation that reads twice and change what every stored run's counters
//! mean; per-pass names would split each stall category by pass and break
//! name-keyed comparisons. Two invocations, concurrent or not, record into
//! two sets.
//!
//! Only the pipelined engines record here: `par_map_reduce` and the
//! sequential `for_each` have none of these stages and emit nothing.
//! Pool-drop counters are invocation totals of every decompression pool, not
//! only this pipeline's, emitted after dispatch through
//! [`crate::read::emit_read_counters`]. Existing `pipeline_*` counter names
//! remain stable for sidecar consumers.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::counters::record_max;

crate::counters::counter_set! {
    pub(crate) struct PipelineMetrics {
        /// Cumulative time stage-1 (I/O reader) blocked on a full
        /// `read_ahead` raw-blob channel. Like every `*_wait_ns` here, only
        /// an operation that found the channel or gate unready is timed
        /// (`crate::counters` gated helpers), so an uncontended run adds
        /// nothing; runs recorded before 2026-11-26 timed every call.
        pub raw_send_wait_ns => "pipeline_raw_send_wait_ns",
        /// Cumulative time stage-2 dispatcher spent waiting for decode
        /// admission permits, from first finding the cap full. This is where
        /// backpressure from the decode cap is accounted.
        pub decode_admit_wait_ns => "pipeline_decode_admit_wait_ns",
        /// Number of decode admission acquisitions that found the cap full,
        /// the gate-engaged signal; each adds its wait to
        /// `decode_admit_wait_ns`.
        pub decode_admit_blocked => "pipeline_decode_admit_blocked",
        /// Cumulative time stage-2 decode workers blocked sending decoded
        /// blocks toward the reorder buffer (channel bound by `decode_ahead`).
        pub decoded_send_wait_ns => "pipeline_decoded_send_wait_ns",
        /// Cumulative time stage-3 (consumer thread, runs `block_fn`)
        /// spent blocked in `decoded_rx.recv()` on an empty channel for the
        /// next decoded block.
        /// Combined with `block_fn`'s own time this localises whether the
        /// consumer is starved by decode or by its own work.
        pub decoded_recv_wait_ns => "pipeline_decoded_recv_wait_ns",
        /// Maximum filled slots any in-order reorder buffer of the
        /// invocation has reached. This is the live decoded-block memory diagnostic. For
        /// cross-run comparison with pre-change UUIDs, use
        /// `reorder_window_high_water` instead; old runs recorded window
        /// length including gaps under this counter name.
        pub reorder_high_water => "pipeline_reorder_high_water",
        /// Maximum window length any in-order reorder buffer of the
        /// invocation has reached, including gaps. This preserves the old
        /// `reorder_high_water` meaning as a completion-skew diagnostic.
        pub reorder_window_high_water => "pipeline_reorder_window_high_water",
        /// Maximum capacity (bytes) of the per-decode-thread `ST_SCRATCH`
        /// Vec (string-table entries in `scan_block_fields`), observed at
        /// the end of a blob before the retention rule may release it: the
        /// largest any one decode thread has reached, not a sum across
        /// threads (that is `scratch_pool_capacity_peak_bytes`).
        pub scratch_st_capacity_peak_bytes => "pipeline_scratch_st_capacity_peak_bytes",
        /// Maximum capacity (bytes) of the per-decode-thread `GR_SCRATCH`
        /// Vec (group-range kv pairs), observed as for the string table.
        pub scratch_gr_capacity_peak_bytes => "pipeline_scratch_gr_capacity_peak_bytes",
        /// Maximum accounted scratch capacity (bytes) of one read's decode
        /// pool: the sum over its workers of both lists' capacity, sampled
        /// as each blob ends its scratch use, before the retention rule
        /// releases an outlier list (which then leaves the sum); the maximum
        /// over the invocation's pipelined reads. Being sampled, it can miss
        /// two outliers live at once on different workers whose blobs end
        /// apart. It is the largest single read's pool, not
        /// what overlapping reads of one invocation hold together, and it is
        /// allocated capacity, not resident memory: pages past the most
        /// entries a list has held need not be touched.
        pub scratch_pool_capacity_peak_bytes => "pipeline_scratch_pool_capacity_peak_bytes",
        /// Number of decode tasks dispatched. A transform may decline to
        /// decode a dispatched blob. Reader-filtered blobs are counted below.
        pub decode_tasks => "pipeline_decode_tasks",
        /// Number of data blobs stage 1 passed over by header, the blob
        /// filter's rejections and a selecting transform's alike
        /// (`DecodeTransform::wants`): on a stream after validating their
        /// envelopes, in the positional mode (`read::positional_source`)
        /// from their header alone.
        pub blobs_skipped_by_filter => "pipeline_blobs_skipped_by_filter",
        /// Completed payload reads of a walk in `FileReader`'s positional
        /// mode (`read::positional_source`), one per kept frame, and their
        /// bytes: every walk in the mode counts here, a command's serial
        /// walk and its front probe as well as the pipeline's stage 1, though
        /// only the pipeline emits the set. Not every byte read: header
        /// probes, `O_DIRECT` alignment and the helpers' reads are outside
        /// these.
        pub positional_body_reads => "pipeline_positional_body_reads",
        pub positional_body_bytes => "pipeline_positional_body_bytes",
        /// Header steps the positional walk's cache warmers attempted ahead
        /// of discovery (one per frame they walk, however many reads that
        /// took).
        pub positional_speculative_steps => "pipeline_positional_speculative_steps",
        /// Bytes the warmers' frame-start searches returned, each
        /// successful read counted, buffered partial ones and overlapping
        /// re-reads included: logical search bytes, not device traffic.
        pub positional_seed_search_bytes => "pipeline_positional_seed_search_bytes",
        /// Header reads of a positional walk on `O_DIRECT` input (probes and
        /// header continuations) served from a helper's read of the same
        /// range (discovery's or a warmer's), rather than read by the walk.
        pub positional_probe_cache_hits => "pipeline_positional_probe_cache_hits",
        /// Header reads of that same walk that no helper's read served, so
        /// the walk read the device itself, and the time it spent in those
        /// reads.
        pub positional_probe_cache_misses => "pipeline_positional_probe_cache_misses",
        pub positional_probe_miss_wait_ns => "pipeline_positional_probe_miss_wait_ns",
        /// Time payload reads on `O_DIRECT` input spent: the body readers'
        /// prefetches (their device reads and the copy out of the aligned
        /// scratch) and the walk's own reads of bodies no prefetch served,
        /// summed.
        pub positional_direct_body_wait_ns => "pipeline_positional_direct_body_wait_ns",
        /// Where each completed positional payload read got its bytes,
        /// exclusive sources summing to `positional_body_reads`: the walk's
        /// header probe already held it whole; a body reader's read was
        /// moved in (`O_DIRECT`); the walk read it itself.
        pub positional_body_from_probe => "pipeline_positional_body_from_probe",
        pub positional_body_from_helper => "pipeline_positional_body_from_helper",
        pub positional_body_walk_reads => "pipeline_positional_body_walk_reads",
        /// Why the walk read a body itself on `O_DIRECT` input, which has
        /// body readers (buffered walk reads have no cause and count only in
        /// `positional_body_walk_reads`): none was held for it; it was
        /// queued and taken over before a reader claimed it; its read failed
        /// while the walk waited; the helpers stopped with it in flight.
        pub positional_body_absent => "pipeline_positional_body_absent",
        pub positional_body_taken_over => "pipeline_positional_body_taken_over",
        pub positional_body_failed => "pipeline_positional_body_failed",
        pub positional_body_stopped => "pipeline_positional_body_stopped",
        /// Times the walk waited on a body a reader had in flight, whatever
        /// came of it, and the time it waited.
        pub positional_body_helper_waits => "pipeline_positional_body_helper_waits",
        pub positional_body_helper_wait_ns => "pipeline_positional_body_helper_wait_ns",
        /// Time the stage-2 dispatcher waited on an empty raw channel for
        /// the next blob, timed only after a non-blocking receive found it
        /// empty; a wait that ended in the channel closing (the end of the
        /// read, or stage 1 stopping) is counted apart. An empty channel
        /// says the dispatcher had nothing to admit, not that decode workers
        /// were idle: work already submitted may still run. These are
        /// totals, so they cannot say when the waits fell relative to decode
        /// activity.
        pub raw_recv_wait_ns => "pipeline_raw_recv_wait_ns",
        pub raw_recv_end_wait_ns => "pipeline_raw_recv_end_wait_ns",
        /// Bytes a buffered stream's read-ahead passed to `WILLNEED` calls
        /// (`read::stream_ahead`), whether or not a call succeeded; 0 when no
        /// adviser ran.
        pub stream_ahead_bytes => "pipeline_stream_ahead_bytes",
    }
}

impl PipelineMetrics {
    /// Maxima for reorder-buffer fill and window levels. Called from the
    /// consumer thread on every push, so kept lock-free.
    pub fn record_reorder_levels(&self, filled: usize, window: usize) {
        record_max(&self.reorder_high_water, filled as u64);
        record_max(&self.reorder_window_high_water, window as u64);
    }

    /// Record a decode worker's scratch growth over one blob: its two
    /// lists' capacities in bytes `before` and `after` the blob, as
    /// `(string table, groups)`. Called only when a capacity changed, so a
    /// blob that grows nothing costs no atomic operation. The per-worker
    /// maxima take `after`; `read_pool` is the read's own running sum of
    /// its workers' capacities, which this moves by the change and whose
    /// new total raises the invocation's pool peak. Each read's workers
    /// start empty, and a maximum (not a sum) across reads never counts a
    /// pool already joined.
    pub fn record_scratch_growth(
        &self,
        read_pool: &AtomicU64,
        before: (usize, usize),
        after: (usize, usize),
    ) {
        record_max(&self.scratch_st_capacity_peak_bytes, after.0 as u64);
        record_max(&self.scratch_gr_capacity_peak_bytes, after.1 as u64);
        // The scratch never shrinks within a blob (release comes after this
        // record, through `record_scratch_release`), so the delta is a growth.
        // Wrapping arithmetic would keep the running balance right if a
        // capacity ever fell (the delta a two's-complement negative), but a
        // list that grew and shrank within one blob would then peak unseen.
        let before = (before.0 as u64).wrapping_add(before.1 as u64);
        let after = (after.0 as u64).wrapping_add(after.1 as u64);
        let delta = after.wrapping_sub(before);
        let total = read_pool.fetch_add(delta, Relaxed).wrapping_add(delta);
        record_max(&self.scratch_pool_capacity_peak_bytes, total);
    }

    /// Record that a decode worker released `released` bytes of scratch
    /// capacity after a blob (the retention rule dropping an outlier list):
    /// the read's running sum falls by it, so successive outliers on
    /// different workers are not counted as held at once. The peaks are
    /// untouched; the growth before the release already raised them.
    pub fn record_scratch_release(&self, read_pool: &AtomicU64, released: usize) {
        read_pool.fetch_sub(released as u64, Relaxed);
    }

    /// Emit the invocation totals so far (see the module docs), after every
    /// `run_pipeline` has joined its stages.
    pub fn emit(&self, invocation: &crate::host::Recorder) {
        self.emit_all(invocation);
    }
}

crate::counters::counter_set! {
    /// Decompression-pool drop counters: invocation totals across every pool
    /// the invocation ran (classify workers, command-specific readers, altw
    /// passthrough), not only the pipelined reader, so no per-pipeline path
    /// emits them. The oversize pair also counts the plain decode buffers
    /// workers keep outside a pool, which follow the same per-buffer limit
    /// through `release_decode_outlier`. The read-buffer pair counts the
    /// compressed-frame read buffers' releases (`crate::read::read_buf`),
    /// invocation totals in the same way. Their only way out is [`emit_decompress_pool_counters`],
    /// which only the end-of-invocation emitter calls; the generated emitter
    /// is private to this module. A pool records into the invocation it was
    /// built for, also when a block it handed out is dropped after the call.
    pub(crate) struct DecompressPoolMetrics {
        /// Decompression buffers dropped because their capacity exceeded the
        /// retained-buffer limit.
        pub(crate) oversize_drops => "pipeline_decompress_pool_oversize_drops",
        /// Sum of capacities of oversized decompression buffers dropped.
        pub(crate) oversize_drop_capacity_bytes => "pipeline_decompress_pool_oversize_drop_capacity_bytes",
        /// Decompression buffers dropped because the retained pool was full.
        full_drops => "pipeline_decompress_pool_full_drops",
        /// Sum of capacities of buffers dropped because the retained pool was full.
        full_drop_capacity_bytes => "pipeline_decompress_pool_full_drop_capacity_bytes",
        /// Decompression buffers dropped because the pool mutex was poisoned.
        poisoned_drops => "pipeline_decompress_pool_poisoned_drops",
        /// Sum of capacities of buffers dropped after the pool mutex was poisoned.
        poisoned_drop_capacity_bytes => "pipeline_decompress_pool_poisoned_drop_capacity_bytes",
        /// Worker read buffers freed because one frame grew them past their
        /// retention limit (`crate::read::read_buf`).
        pub(crate) read_buf_releases => "pipeline_read_buf_releases",
        /// Sum of the capacities of those read buffers.
        pub(crate) read_buf_release_capacity_bytes => "pipeline_read_buf_release_capacity_bytes",
    }
}

impl DecompressPoolMetrics {
    /// Record a decompression buffer that could not be retained by the pool.
    /// These calls occur only on drop paths, so they add no atomic operation
    /// to the normal buffer-reuse path.
    fn record_drop(count: &AtomicU64, bytes: &AtomicU64, capacity: usize) {
        count.fetch_add(1, Relaxed);
        bytes.fetch_add(u64::try_from(capacity).unwrap_or(u64::MAX), Relaxed);
    }

    pub fn record_oversize_drop(&self, capacity: usize) {
        Self::record_drop(
            &self.oversize_drops,
            &self.oversize_drop_capacity_bytes,
            capacity,
        );
    }

    pub fn record_full_drop(&self, capacity: usize) {
        Self::record_drop(&self.full_drops, &self.full_drop_capacity_bytes, capacity);
    }

    /// Record a worker read buffer freed past its retention limit.
    pub fn record_read_buf_release(&self, capacity: usize) {
        Self::record_drop(
            &self.read_buf_releases,
            &self.read_buf_release_capacity_bytes,
            capacity,
        );
    }

    pub fn record_poisoned_drop(&self, capacity: usize) {
        Self::record_drop(
            &self.poisoned_drops,
            &self.poisoned_drop_capacity_bytes,
            capacity,
        );
    }
}

/// Emit an invocation's pool-drop totals after all its work has joined.
/// Only `crate::read::emit_read_counters` calls this.
pub(crate) fn emit_decompress_pool_counters(
    metrics: &DecompressPoolMetrics,
    invocation: &crate::host::Recorder,
) {
    metrics.emit_all(invocation);
}
