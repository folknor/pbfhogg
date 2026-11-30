//! Stage 4: Assembly - emit enriched PBF.
//!
//! Re-reads the PBF and attaches coordinates from scattered slots or encoded
//! fallback payloads.
//! P2c: pread-from-workers with pre-scan schedule for parallel decompress + assembly.
//! Way blobs use wire-format reframe (no full decode); non-way blobs use BlockBuilder.

use std::path::Path;

use crate::block_builder::{BlockBuilder, OwnedBlock};
use crate::write::WriteOptions;
use crate::writer::EncodedFrame;
use crate::{Element, PrimitiveBlock};

use super::super::Stats;
use super::super::inject_metrics::{InjectMetrics, PinTally};
use super::super::{
    HeaderOverrides, Result, ensure_node_capacity_local, flush_local, writer_from_header,
};
use crate::ElementKind;
use crate::counters::record_max;
use crate::error::Error;
use crate::idset::IdSet;
use crate::owned::{dense_node_metadata, element_metadata};

use super::COORD_SLOT_SIZE;
use super::blob_meta::BlobMeta;
use super::coord_payloads::{AbortOnDrop, LoadedCoords, encode_slot_deltas};

/// Blob descriptor for the stage 4 pre-scan schedule.
///
/// Unlike sparse pass 2, external requires a known kind and a way-sidecar
/// index. Share eligibility policy, but keep these backend-specific fields
/// and the measured dispatch/reorder pipelines local.
struct BlobDescriptor {
    /// Start of the on-disk 4-byte length prefix. Used by the consumer-side
    /// raw passthrough path to pread the entire framed blob (header + data)
    /// and hand it verbatim to `PbfWriter::write_raw_owned`.
    frame_offset: u64,
    /// `(data_offset - frame_offset) + data_size`. The exact number of
    /// bytes to pread for raw passthrough.
    frame_size: usize,
    data_offset: u64,
    data_size: usize,
    is_way_blob: bool,
    /// `true` when the blob can be passed through as raw compressed bytes
    /// without decompress + PrimitiveBlock decode + re-encode. Relations
    /// always qualify; node blobs qualify only when `keep_untagged_nodes`.
    /// Ways never qualify (they need coord_payloads splicing).
    is_passthrough: bool,
    /// Blob kind from indexdata. External join requires indexdata.
    kind: crate::ElementKind,
    /// Element count from indexdata, used to populate Stats on the
    /// passthrough path (no decode available for a live count).
    count: u64,
    /// Index of this way blob within `way_slot_starts` (0 for non-way blobs;
    /// only meaningful when `is_way_blob`).
    way_blob_idx: usize,
    /// The whole indexdata claim, held to what a decoded blob holds.
    claim: crate::blob_meta::BlobIndex,
}

crate::counters::counter_set! {
    /// Stage 4 decode-worker counters, shared by every worker; bumped once
    /// per scheduled blob. Consumer-side counters stay plain locals on the
    /// single consumer thread.
    struct Stage4WorkerCounters {
        pread_ns => "s4_pread_ns",
        decompress_ns => "s4_decompress_ns",
        assemble_ns => "s4_assemble_ns",
        way_reframe_ns => "s4_way_reframe_ns",
        nonway_assemble_ns => "s4_nonway_assemble_ns",
        way_blobs_processed => "s4_way_blobs_processed",
        nonway_blobs_processed => "s4_nonway_blobs_processed",
        /// Total send time, including fast paths.
        result_send_ns => "s4_result_send_ns",
        blobs => "s4_blobs",
        bytes_read => "s4_bytes_read",
        pread_calls => "s4_pread_calls",
        max_worker_buf_bytes => "s4_max_worker_buf_bytes",
        coord_payload_pread_ns => "s4_coord_payload_pread_ns",
        coord_payload_bytes => "s4_coord_payload_bytes",
        coord_payload_file_bytes => "s4_coord_payload_file_bytes",
        /// Streaming-router readiness wait. `wait_ready` is called at the
        /// top of the way-blob branch, ahead of the input pread, so a decode
        /// worker never holds a decompressed block + StringTable resident
        /// while blocked. Timed around every successful way-blob call, the
        /// already-published fast path included (any positive elapsed sample), so `_blobs` counts way
        /// blobs rather than blocked ones; a call that returns an error is
        /// not recorded. The gated `--stalls` view of the same wait is the
        /// router's `s4_readiness_wait_ns`, which counts only real parks.
        readiness_wait_ns => "s4_readiness_wait_ms" / 1_000_000,
        readiness_wait_blobs => "s4_readiness_wait_blobs",
        readiness_wait_max_ns => "s4_readiness_wait_max_ms" / 1_000_000,
        /// Result-channel depth high-water as the workers count it: up
        /// before a send, down after the consumer's receive, so blocked
        /// senders count and it can exceed the channel's capacity by up to
        /// one per worker. A worker counts before it tries to send, so a
        /// value at or past capacity does not by itself prove the channel
        /// filled (the `WAIT_S4_SEND` span and
        /// `ordered_pool_result_send_wait_ns` are that evidence); staying
        /// well below it says the workers never could.
        channel_high_water => "s4_channel_high_water",
    }
}

/// Load the ref-count sidecar and compute prefix sums for slot_start values.
pub(super) fn load_ref_count_sidecar(
    path: &crate::scratch::ScratchPath,
    total_slots: u64,
) -> Result<Vec<u64>> {
    load_ref_count_sidecar_in(path, total_slots)
        .map_err(|e| e.locate(crate::error::Location::in_file(path.as_path())))
}

fn load_ref_count_sidecar_in(
    path: &crate::scratch::ScratchPath,
    total_slots: u64,
) -> Result<Vec<u64>> {
    use std::io::Read as _;
    let file = crate::scratch::open_file(path)?;
    let bytes = file.metadata()?.len();
    if bytes < 8 {
        return Err(Error::internal("ref count sidecar is too small"));
    }
    if bytes % 8 != 0 {
        return Err(Error::internal("ref count sidecar has non-aligned entries"));
    }
    let num_entries: usize = (bytes / 8 - 1)
        .try_into()
        .map_err(|_| Error::internal("ref count sidecar has too many entries"))?;
    // Only the prefix vector must survive: stages 2/3 use it for random
    // blob-to-slot lookup. Stream the counts instead of holding a second,
    // equally large encoded byte vector during prefix construction.
    let mut reader = std::io::BufReader::new(file);
    let mut slot_starts = Vec::with_capacity(num_entries);
    let mut cumulative: u64 = 0;
    let mut chunk = [0_u8; 8];
    for _ in 0..num_entries {
        reader.read_exact(&mut chunk)?;
        slot_starts.push(cumulative);
        cumulative = cumulative
            .checked_add(u64::from_le_bytes(chunk))
            .ok_or_else(|| Error::internal("ref count sidecar cumulative count overflow"))?;
    }
    reader.read_exact(&mut chunk)?;
    let trailer_total = u64::from_le_bytes(chunk);
    if trailer_total != total_slots {
        return Err(Error::internal(format!(
            "ref count sidecar total ({trailer_total}) != stage 1 total_slots ({total_slots})"
        )));
    }
    if cumulative != total_slots {
        return Err(Error::internal(format!(
            "ref count sidecar cumulative ({cumulative}) != total_slots ({total_slots})"
        )));
    }
    Ok(slot_starts)
}

// ---------------------------------------------------------------------------
// Stage 4: Assembly
// ---------------------------------------------------------------------------

/// One stage 4 decode worker's thread-local buffers, reused across blobs.
struct S4Local {
    read_buf: crate::read::read_buf::ReadBuf,
    /// A way blob decodes into it and reframes from it in place; a non-way
    /// blob moves it into its block, which drops before the task returns.
    decompress_buf: Vec<u8>,
    /// Block-parse scratch for the non-way blocks.
    st_scratch: Vec<(u32, u32)>,
    gr_scratch: Vec<(u32, u32)>,
    bb: BlockBuilder,
    output_blocks: Vec<OwnedBlock>,
    way_reframe_scratch: WayReframeScratch,
    reframe_output: Vec<u8>,
    /// Per-blob coord payload buffer.
    coord_payload_buf: Vec<u8>,
}

/// Stage 4's consumer: decoded blobs from the workers and passthrough raw
/// frames it preads itself, written in schedule order. `write_raw_owned`
/// hands the pre-framed bytes to the writer thread verbatim. Its counters
/// are plain fields on the single consumer thread.
///
/// It holds the router because a failing run must abort it before the pool
/// joins its workers: an admitted worker may be parked in `wait_ready` for a
/// slot stage 3 has not published, and the join would otherwise wait for
/// stage 3 to get there. A returned error aborts through `abandon`; a panic
/// in either callback aborts through the guard each one holds, during the
/// unwind, which also runs before the join. A worker panic aborts through
/// the guard around each worker body (see `stage4_assembly`).
struct S4Consumer<'a> {
    router: &'a super::coord_payloads::ConcurrentBlobLocationRouter,
    interleaved: crate::ordered_pool::Interleaved<'a>,
    schedule: &'a [BlobDescriptor],
    file: &'a std::fs::File,
    input: &'a Path,
    writer: &'a mut crate::writer::PbfWriter<crate::file_writer::FileWriter>,
    total_stats: Stats,
    /// Wire bytes of every frame handed to the writer, decoded and
    /// passthrough alike (`s4_bytes_written`): the output less its header.
    bytes_written: u64,
    write_calls: u64,
    write_ns: u64,
    passthrough_blobs: u64,
    passthrough_pread_ns: u64,
    passthrough_bytes: u64,
    cancel: &'a crate::host::Recorder,
}

impl S4Consumer<'_> {
    /// pread the passthrough frame at schedule position `position` and write
    /// it verbatim.
    ///
    /// In the indexed Germany keep-untagged run, allocation and these reads
    /// took 307 ms, about 2.3% of wall. `s4_passthrough_pread_ns` sums
    /// these allocation and read times across all passthrough frames. See
    /// reference/performance/add-locations-to-ways.md.
    fn passthrough(&mut self, position: usize) -> Result<()> {
        use std::os::unix::fs::FileExt as _;
        #[cfg(pbfhogg_test_hooks)]
        self.cancel
            .faults()
            .on_altw_stage4_passthrough(position, || self.router.is_aborted());
        // The router abort as well as the token: a stage 3 failure does not
        // trip the token, and this loop is the whole passthrough prefix.
        self.router.check()?;
        self.cancel.check()?;
        let desc = &self.schedule[position];
        let (frame_offset, frame_size) = (desc.frame_offset, desc.frame_size);
        let t_pread = crate::counters::Stopwatch::start();
        // The frame is handed to the writer whole, so it is read into a
        // buffer of its own and the consumer keeps none between blobs.
        let mut frame = vec![0_u8; frame_size];
        #[cfg(pbfhogg_test_hooks)]
        self.cancel.faults().on_altw_stage4_passthrough_io();
        self.file
            .read_exact_at(&mut frame, frame_offset)
            .map_err(|e| {
                Error::from(e).locate(crate::error::Location::at_offset(self.input, frame_offset))
            })?;
        self.passthrough_pread_ns += t_pread.elapsed_ns();
        self.passthrough_bytes += frame_size as u64;

        let t_w = crate::counters::Stopwatch::start();
        self.bytes_written += frame_size as u64;
        self.write_calls += 1;
        self.writer.write_raw_owned(frame)?;
        self.write_ns += t_w.elapsed_ns();

        self.passthrough_blobs += 1;
        // Credited by the claimed count, checked: the claim is unbounded.
        let mut delta = Stats {
            blobs_passthrough: 1,
            ..Stats::default()
        };
        match desc.kind {
            crate::ElementKind::Node => {
                delta.nodes_read = desc.count;
                delta.nodes_written = desc.count;
            }
            crate::ElementKind::Relation => {
                delta.relations_written = desc.count;
            }
            crate::ElementKind::Way => {
                // Ways never pass through (they need coord_payloads
                // splicing). Fall through without touching element stats;
                // unreachable in practice but we avoid a hard panic here
                // since this is on the output path.
            }
        }
        self.total_stats.merge(&delta)
    }
}

impl S4Consumer<'_> {
    fn before_item_inner(&mut self, ordinal: usize) -> crate::Result<()> {
        for position in self.interleaved.before(ordinal) {
            self.passthrough(position)?;
        }
        Ok(())
    }

    fn consume_inner(
        &mut self,
        ordinal: usize,
        (frames, block_stats): (Vec<EncodedFrame>, Stats),
    ) -> crate::Result<()> {
        #[cfg(pbfhogg_test_hooks)]
        self.cancel.faults().on_altw_stage4_consume(ordinal)?;
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = ordinal;
        self.total_stats.merge(&block_stats)?;
        for frame in frames {
            // Each output handoff is a boundary for the router abort.
            self.router.check()?;
            self.bytes_written += frame.len();
            self.write_calls += 1;
            let t_w = crate::counters::Stopwatch::start();
            self.writer.write_encoded_frame(frame)?;
            self.write_ns += t_w.elapsed_ns();
        }
        Ok(())
    }
}

impl crate::ordered_pool::OrderedConsumer<(Vec<EncodedFrame>, Stats)> for S4Consumer<'_> {
    // Each callback disarms its guard on every return, an error included, so
    // only a panic aborts through it; a returned error reaches the router
    // through `abandon` with its own message.
    fn before_item(&mut self, ordinal: usize) -> crate::Result<()> {
        let guard = AbortOnDrop::new(self.router, "stage 4 consumer");
        let result = self.before_item_inner(ordinal);
        guard.disarm();
        result
    }

    fn consume(&mut self, ordinal: usize, item: (Vec<EncodedFrame>, Stats)) -> crate::Result<()> {
        let guard = AbortOnDrop::new(self.router, "stage 4 consumer");
        let result = self.consume_inner(ordinal, item);
        guard.disarm();
        result
    }

    fn abandon(&mut self, error: &Error) {
        self.router.abort(error.clone());
    }
}

/// Assembly pass: re-read the PBF, attach coordinates from per-blob
/// coord_payloads preads to ways.
/// P2c: pread-from-workers with pre-scan schedule for parallel decompress + assembly.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn stage4_assembly(
    input: &crate::read::input::PinnedInput,
    output: &crate::output::BoundOutput,
    // The input's header, from the run's one front read; stage 4 does not
    // reopen the input for it.
    header: &crate::HeaderBlock,
    blob_meta: &[BlobMeta],
    coord_payloads_reader: &super::coord_payloads::ConcurrentBlobLocationRouter,
    per_way_rcs: &super::coord_payloads::PerWayRcs,
    way_slot_starts: &[u64],
    keep_untagged_nodes: bool,
    relation_member_node_ids: Option<&IdSet>,
    member_way_ids: Option<&IdSet>,
    // Selects the pin encoding for both published coordinate sources.
    inject_prepass: bool,
    inject_metrics: &InjectMetrics,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<Stats> {
    let WriteOptions {
        compression,
        backend,
        ..
    } = *write;
    #[cfg(pbfhogg_test_hooks)]
    host.invocation.faults().on_altw_stage4_start()?;
    // Build the blob schedule from the shared metadata scan.
    host.invocation.marker("EXTJOIN_S4_SCHEDULE_START");
    let t_schedule = crate::counters::Stopwatch::start();

    let mut schedule: Vec<BlobDescriptor> = Vec::new();
    let mut way_sidecar_idx: usize = 0;
    let mut skipped_node_blobs: u64 = 0;
    // Node statistics of the blobs dropped whole, seeding the consumer's.
    let mut skipped_stats = Stats::default();

    // Stage 4 schedule diagnostics.
    let mut s4_node_blobs_total: u64 = 0;
    let mut s4_node_blobs_no_tagindex: u64 = 0;
    let mut s4_node_blobs_empty_tags: u64 = 0;
    let mut s4_node_blobs_kept_by_members: u64 = 0;
    let mut s4_node_blobs_kept_by_tags: u64 = 0;
    let mut s4_way_blobs: u64 = 0;
    let mut s4_relation_blobs: u64 = 0;

    for meta in blob_meta {
        // Count blob types for diagnostics.
        match meta.kind {
            crate::ElementKind::Node => s4_node_blobs_total += 1,
            crate::ElementKind::Way => s4_way_blobs += 1,
            crate::ElementKind::Relation => s4_relation_blobs += 1,
        }

        // P1b: skip node blobs with only untagged non-member nodes.
        // Both tests read claims, believed without a decode: a tagdata key
        // set falsely empty drops tagged nodes, and an understated ID range
        // hides relation members (reference/indexdata-trust.md).
        if !keep_untagged_nodes && matches!(meta.kind, crate::ElementKind::Node) {
            if !meta.has_tagindex {
                s4_node_blobs_no_tagindex += 1;
            } else if !meta.has_tags {
                s4_node_blobs_empty_tags += 1;
            }
            if meta.has_tags {
                s4_node_blobs_kept_by_tags += 1;
            } else {
                let has_members = relation_member_node_ids
                    .is_some_and(|ids| ids.any_in_numeric_range(meta.min_id, meta.max_id));
                if has_members {
                    s4_node_blobs_kept_by_members += 1;
                }
                if !has_members {
                    // Every node in it is read and dropped: credited by the
                    // claimed count, so the summary counts the same nodes
                    // a decode would (sparse counts them one by one).
                    skipped_node_blobs += 1;
                    skipped_stats.merge(&Stats {
                        nodes_read: meta.count,
                        nodes_dropped: meta.count,
                        ..Stats::default()
                    })?;
                    continue;
                }
            }
        }

        // Way blobs consume one sidecar entry each.
        let way_blob_idx = if matches!(meta.kind, crate::ElementKind::Way) {
            if way_sidecar_idx >= way_slot_starts.len() {
                return Err(Error::internal(
                    "ref count sidecar has fewer entries than way blobs in PBF",
                ));
            }
            let this_way_blob_idx = way_sidecar_idx;
            way_sidecar_idx += 1;
            this_way_blob_idx
        } else {
            0
        };

        let is_way_blob = matches!(meta.kind, crate::ElementKind::Way);
        let is_passthrough =
            super::super::blob_is_passthrough(Some(meta.kind), keep_untagged_nodes);

        #[allow(clippy::cast_possible_truncation)]
        let frame_size = (meta.data_offset - meta.frame_offset) as usize + meta.data_size;

        schedule.push(BlobDescriptor {
            frame_offset: meta.frame_offset,
            frame_size,
            data_offset: meta.data_offset,
            data_size: meta.data_size,
            is_way_blob,
            is_passthrough,
            kind: meta.kind,
            count: meta.count,
            way_blob_idx,
            claim: meta.claim(),
        });
    }

    // Verify all sidecar entries were consumed.
    if way_sidecar_idx != way_slot_starts.len() {
        return Err(Error::internal(format!(
            "ref count sidecar has {} entries but only {} way blobs seen in PBF",
            way_slot_starts.len(),
            way_sidecar_idx,
        )));
    }
    host.invocation.marker("EXTJOIN_S4_SCHEDULE_END");

    // Open shared file for worker pread, a plain description of the pinned
    // input. Its advice does not matter here: blobs are dispatched one at a
    // time across the pool, and advising it RANDOM measured neutral on
    // europe (bygg, 2026-11-09, at `3d980bee`: stage 4 44.9 s against
    // 44.6 s, summed pread 64.6 s against 65.2 s).
    let shared_file = std::sync::Arc::new(crate::read::input::InputSource::from(input).open()?);
    let input = input.path();

    let mut writer = writer_from_header(
        output,
        compression,
        header,
        &super::super::altw_output_facts(inject_prepass),
        overrides,
        backend,
        host,
    )?;
    // Test-only: the stage 3 and 4 peak rendezvous, held with the shared
    // input and the output writer open, before the decode pool starts.
    #[cfg(pbfhogg_test_hooks)]
    host.invocation
        .faults()
        .on_altw_stage34_peak(crate::test_hooks::FleetParty::Stage4, || {
            host.invocation.is_cancelled() || coord_payloads_reader.is_aborted()
        });

    let decode_threads = crate::host::sized_workers(
        &*host.resources,
        crate::tunables::DECODE_WORKERS_RESERVED,
        crate::tunables::DECODE_WORKERS_MIN,
        crate::tunables::DECODE_WORKERS_FALLBACK,
    );
    // Pre-streaming baseline had no cap (ran 22 threads on a 24-core
    // host); the initial Commit B run capped at .min(4) and measured a
    // +11.5% Europe regression because stage 4 decode throughput fell
    // off a cliff. Keep uncapped. Whether these workers park on stage 3
    // depends on how fast they drain: with writer-side framing planet
    // parked hundreds of worker-seconds in readiness, and with the workers
    // compressing their own output both planet cells parked none (bygg,
    // 2026-11-30; reference/performance/add-locations-to-ways.md, "Stage 4
    // worker framing"). A change that speeds these workers up can bring
    // the park back; read s4_readiness_wait_ns on planet after one. A zero
    // park does not price the synchronous reads of encoded fallback
    // payloads these workers still make.
    host.invocation
        .counter("s4_decode_thread_count", decode_threads);

    // Split schedule: passthrough-eligible blobs (relations always; node
    // blobs when keep_untagged_nodes=true) are copied by the consumer
    // thread via direct pread + write_raw_owned, between the decoded ones.
    // Decode blobs (ways and the remaining filtered node blobs) go to the
    // workers of the ordered pool, which runs over them alone, so raw-frame
    // traffic never takes a worker, a channel slot or a window slot. This
    // mirrors extract's `pread_execute`. Moving node output onto the
    // capped join workers slowed the default planet case, and moving
    // keep-all passthrough there was neutral. Keep-all does no node
    // reconstruction here. Germany spent 292 ms reading and allocating
    // node frames at the head of the schedule, under 3% of command wall.
    let decode_at =
        crate::ordered_pool::DecodeSchedule::from_items(&schedule, |d| !d.is_passthrough);
    let decode_at = &decode_at;
    let schedule = &schedule;
    let output_compression = writer.compression();
    let compression = &output_compression;
    let limits = &crate::commands::split::Limits::new(output_compression);
    let writer_metrics = &host.invocation.metrics().writer;

    // Worker-side cumulative counters.
    let worker_counters = Stage4WorkerCounters::new();
    let c = &worker_counters;
    let way_reframe_counters = WayReframeCounters::new();
    let way_reframe_cref = &way_reframe_counters;

    // Depth-gated WAIT span for decode workers blocked handing results
    // to the consumer (writer backpressure). Its marker pair appears in
    // `brokkr sidecar --durations`; `--stalls` reads `*_wait_ns` counters,
    // not these spans. Entered only after a failed try_send,
    // so unblocked sends never touch the gauge lock.
    let s4_send_stall = crate::counters::StallGauge::new(
        "WAIT_S4_SEND_START",
        "WAIT_S4_SEND_END",
        &host.invocation,
    );
    // Total receive time, including calls that find a ready result.
    let s4_result_recv_ns = std::sync::atomic::AtomicU64::new(0);

    let mut consumer = S4Consumer {
        router: coord_payloads_reader,
        interleaved: crate::ordered_pool::Interleaved::new(decode_at),
        schedule,
        file: &shared_file,
        input,
        writer: &mut writer,
        total_stats: skipped_stats,
        bytes_written: 0,
        write_calls: 0,
        write_ns: 0,
        passthrough_blobs: 0,
        passthrough_pread_ns: 0,
        passthrough_bytes: 0,
        cancel: &host.invocation,
    };

    // Worker errors are located against the input once per worker pool, not
    // per blob.
    let source_arc: std::sync::Arc<Path> = std::sync::Arc::from(input);
    let source = &source_arc;
    // Worker threads: pread -> decompress -> PrimitiveBlock -> assemble.
    // Dedicated threads, which also compress their own output. Cancellation is checked on the consumer; workers parked
    // in `wait_ready` are woken by stage 3, which observes the same token
    // per bucket and aborts the router. A worker panic (task body or local
    // init) aborts the router through the worker's own guard.
    //
    // Framing on these workers rather than on the writer's pool is a
    // memory-for-time trade the maintainer took. April 2026 (b641095a,
    // reverted) lost 30 s of planet stage 4. On bygg at 5d4e90ef it wrote
    // identical bytes; Germany wall was level with 0.2-0.4 GB less peak
    // anon, and planet's stage 3/4 span grew 4.5-8% (118.1/123.3 s against
    // 127.5/128.9 s) for 1.8 GB (22%) less peak anon, about 2-3% of
    // command wall. The writer-framing planet cells parked on stage 3
    // readiness; the worker-framing cells did not. See
    // reference/performance/add-locations-to-ways.md, "Stage 4 worker
    // framing".
    let mut workers = vec![(); decode_threads];
    crate::ordered_pool::run_ordered(
        decode_at.decode_count(),
        &mut workers,
        crate::ordered_pool::PoolConfig {
            window: crate::ordered_pool::default_window(decode_threads),
            cancel: &host.invocation,
            waits: crate::ordered_pool::Waits {
                recv: Some(&s4_result_recv_ns),
                send: Some(&c.result_send_ns),
                send_stall: Some(&s4_send_stall),
                queue_high_water: Some(&c.channel_high_water),
                ..crate::ordered_pool::Waits::default()
            },
        },
        |_| {
            let guard = AbortOnDrop::new(coord_payloads_reader, "stage 4 worker");
            let local = S4Local {
                read_buf: crate::read::read_buf::ReadBuf::default(),
                decompress_buf: Vec::new(),
                st_scratch: Vec::new(),
                gr_scratch: Vec::new(),
                bb: BlockBuilder::new(),
                output_blocks: Vec::new(),
                way_reframe_scratch: WayReframeScratch::new(),
                reframe_output: Vec::new(),
                coord_payload_buf: Vec::new(),
            };
            guard.disarm();
            local
        },
        |(), l: &mut S4Local, ordinal| {
            use std::sync::atomic::Ordering::Relaxed;
            // A worker panic aborts the router during its unwind, so the
            // other workers parked in `wait_ready` wake and stage 3 stops.
            // The pool alone would not: it learns of a worker panic only
            // once every other worker has finished its admitted task, and
            // a parked one finishes only when stage 3 publishes its slot.
            // Disarmed only at the one return below, Ok or Err alike: a
            // returned error stays an ordered failure and reaches the
            // router through `abandon`.
            let guard = AbortOnDrop::new(coord_payloads_reader, "stage 4 worker");
            #[cfg(pbfhogg_test_hooks)]
            host.invocation.faults().on_altw_stage4_work(ordinal);
            let desc = &schedule[decode_at.position(ordinal)];
            let file = &shared_file;

            // Only errors about the input frame itself are located
            // there. A router abort or a read of a worker scratch
            // file says nothing about this input blob and stays
            // unlocated.
            let at_frame = |e: Error| {
                e.locate(crate::error::Location::new(
                    Some(source),
                    None,
                    Some(crate::ByteOffset(desc.frame_offset)),
                ))
            };
            let S4Local {
                read_buf,
                decompress_buf,
                st_scratch,
                gr_scratch,
                bb,
                output_blocks,
                way_reframe_scratch,
                reframe_output,
                coord_payload_buf,
            } = l;
            // Each output block is framed here, on the worker that built
            // it, so the ordered window and the writer hold finished frames
            // rather than uncompressed blocks waiting for compression. On
            // bygg Germany at 5d4e90ef, against the writer's framing jobs:
            // identical bytes, wall within 1%, peak anonymous memory
            // 2.27-2.41 GB against 2.50-2.70 GB, writer permit wait 4.40 s
            // to 2 ms. Stage 4 is CPU-bound there, so the pool that
            // compresses does not change throughput. On planet it cost
            // 4.5-8% of the stage 3/4 span for 22% less peak anonymous
            // memory there; see reference/performance/add-locations-to-ways.md,
            // "Stage 4 worker framing".
            let frame_blocks =
                |blocks: Vec<OwnedBlock>| -> crate::error::Result<Vec<EncodedFrame>> {
                    blocks
                        .into_iter()
                        .map(|block| {
                            crate::writer::frame_owned_block_pipelined(
                                block,
                                compression,
                                writer_metrics,
                            )
                        })
                        .collect()
                };
            let result: crate::error::Result<(Vec<EncodedFrame>, Stats)> =
                (|| -> crate::error::Result<(Vec<EncodedFrame>, Stats)> {
                    // For way blobs: block on the router's readiness
                    // BEFORE the input pread/decompress so a stalled
                    // decode thread never holds an already-expanded
                    // block + StringTable resident. Non-way blobs skip
                    // this entirely - they never consume a coord payload.
                    if desc.is_way_blob {
                        #[cfg(pbfhogg_test_hooks)]
                        host.invocation
                            .faults()
                            .on_altw_stage4_ready_wait(desc.way_blob_idx);
                        let t_wait = crate::counters::Stopwatch::start();
                        coord_payloads_reader.wait_ready(desc.way_blob_idx)?;
                        // One sample feeds the total, the count and
                        // the maximum.
                        let wait_ns = t_wait.elapsed_ns();
                        if wait_ns > 0 {
                            c.readiness_wait_ns.fetch_add(wait_ns, Relaxed);
                            c.readiness_wait_blobs.fetch_add(1, Relaxed);
                            record_max(&c.readiness_wait_max_ns, wait_ns);
                        }
                    } else {
                        // A non-way blob skips the readiness wait, so it
                        // observes the router abort here, before its read.
                        coord_payloads_reader.check()?;
                    }

                    let t0 = crate::counters::Stopwatch::start();
                    let raw = read_buf
                        .read_exact_at(&**file, desc.data_offset, desc.data_size)
                        .map_err(|e| at_frame(Error::from(e)))?;
                    t0.record_ns(&c.pread_ns);
                    c.bytes_read.fetch_add(desc.data_size as u64, Relaxed);
                    c.pread_calls.fetch_add(1, Relaxed);

                    let t1 = crate::counters::Stopwatch::start();
                    let payload =
                        crate::blob::decompress_blob_raw(raw, decompress_buf).map_err(at_frame)?;
                    t1.record_ns(&c.decompress_ns);

                    let t2 = crate::counters::Stopwatch::start();
                    output_blocks.clear();

                    if desc.is_way_blob {
                        let t_cpread = crate::counters::Stopwatch::start();
                        let loaded = coord_payloads_reader
                            .load_blob_coords(desc.way_blob_idx, coord_payload_buf)?;
                        let coords = match &loaded {
                            LoadedCoords::Slots(slots) => WayCoordinates::Slots(slots.bytes()),
                            LoadedCoords::Encoded { file_bytes } => {
                                t_cpread.record_ns(&c.coord_payload_pread_ns);
                                c.coord_payload_bytes
                                    .fetch_add(coord_payload_buf.len() as u64, Relaxed);
                                c.coord_payload_file_bytes
                                    .fetch_add(*file_bytes as u64, Relaxed);
                                WayCoordinates::payload(coord_payload_buf)
                            }
                        };

                        // Wire-format reframe: splice locations without
                        // full PrimitiveBlock decode or BlockBuilder.
                        let (way_count, min_id, max_id) = reframe_way_blob_with_locations(
                            payload.as_bytes(),
                            coords,
                            per_way_rcs.blob_record(desc.way_blob_idx),
                            desc.way_blob_idx,
                            reframe_output,
                            way_reframe_scratch,
                            way_reframe_cref,
                            member_way_ids,
                            inject_prepass,
                        )
                        .map_err(at_frame)?;
                        // Fitting and writing need only the assembled block.
                        drop(loaded);
                        // The output index below is the reframe's count
                        // and range: a claim it does not match exactly (a
                        // blob claiming ways that holds none above all) is
                        // refused rather than re-indexed. Stage 1 refused
                        // it already; this guards what is written.
                        crate::blob_meta::IdTally::of(way_count, min_id, max_id)
                            .refuse_inexact(&desc.claim)
                            .map_err(at_frame)?;

                        let index = crate::blob_meta::BlobIndex {
                            kind: crate::ElementKind::Way,
                            min_id,
                            max_id,
                            count: way_count,
                            bbox: None,
                        };
                        let taken = std::mem::take(reframe_output);
                        reframe_output.reserve(taken.len());
                        output_blocks.push(OwnedBlock {
                            bytes: taken,
                            index,
                            tagdata: None,
                            way_members: inject_prepass.then(|| {
                                crate::commands::altw::reframe::way_members_payload(
                                    way_count,
                                    &way_reframe_scratch.member_ways,
                                )
                            }),
                        });
                        let (blocks, field5_bytes) = crate::commands::altw::fit_output(
                            std::mem::take(output_blocks),
                            limits,
                        )
                        .map_err(at_frame)?;
                        if inject_prepass {
                            inject_metrics.record_blob(way_reframe_scratch.pin_tally, field5_bytes);
                        }

                        let block_stats = Stats {
                            ways_written: way_count,
                            blobs_decoded: 1,
                            ..Stats::default()
                        };
                        // One sample, so the pair agrees exactly.
                        let elapsed = t2.elapsed_ns();
                        c.assemble_ns.fetch_add(elapsed, Relaxed);
                        c.way_reframe_ns.fetch_add(elapsed, Relaxed);
                        c.blobs.fetch_add(1, Relaxed);
                        c.way_blobs_processed.fetch_add(1, Relaxed);
                        return Ok((frame_blocks(blocks).map_err(at_frame)?, block_stats));
                    }

                    // Non-way blobs: full PrimitiveBlock decode + BlockBuilder.
                    // Inflated scratch moves into the block and is not pooled: the
                    // next blob allocates afresh, a cost inside noise
                    // (read/decompress.rs, "Take loops").
                    let block = PrimitiveBlock::from_vec_with_scratch(
                        payload.into_vec(),
                        st_scratch,
                        gr_scratch,
                    )
                    .map_err(at_frame)?;
                    // A way or relation under the node claim would be
                    // re-encoded among the nodes with no coordinate source
                    // and outside the member scan: refused, as the sparse
                    // backend refuses it. The tally holds the claim and the
                    // header's order to every node, since stage 2 decodes
                    // only the node blobs a referenced bucket reaches. On a
                    // non-negative claim one raw compare per node decides
                    // it; a claim reaching below zero is walked in
                    // canonical order (`hold_claim`).
                    block
                        .refuse_foreign_kind(Some(desc.kind))
                        .map_err(at_frame)?;
                    let mut tally = crate::blob_meta::AscendingTally::default();
                    let mut block_stats = assemble_block(
                        &block,
                        bb,
                        output_blocks,
                        keep_untagged_nodes,
                        relation_member_node_ids,
                        &mut tally,
                    )
                    .map_err(at_frame)?;
                    crate::blob_meta::hold_claim(
                        &tally,
                        &desc.claim,
                        super::blob_meta::EXTERNAL_ORDER,
                        || {
                            block.elements_skip_metadata().map(|e| match e {
                                Element::DenseNode(n) => n.id(),
                                Element::Node(n) => n.id(),
                                Element::Way(w) => w.id(),
                                Element::Relation(r) => r.id(),
                            })
                        },
                    )
                    .map_err(at_frame)?;
                    block_stats.blobs_decoded = 1;
                    flush_local(bb, output_blocks).map_err(at_frame)?;
                    let elapsed = t2.elapsed_ns();
                    c.assemble_ns.fetch_add(elapsed, Relaxed);
                    c.nonway_assemble_ns.fetch_add(elapsed, Relaxed);
                    c.nonway_blobs_processed.fetch_add(1, Relaxed);
                    c.blobs.fetch_add(1, Relaxed);

                    let (blocks, _) =
                        crate::commands::altw::fit_output(std::mem::take(output_blocks), limits)
                            .map_err(at_frame)?;
                    Ok((frame_blocks(blocks).map_err(at_frame)?, block_stats))
                })();

            // Track max live buffer bytes for this worker.
            {
                let worker_bytes = read_buf.capacity() as u64
                    + decompress_buf.capacity() as u64
                    + reframe_output.capacity() as u64;
                record_max(&c.max_worker_buf_bytes, worker_bytes);
            }
            // After the sample above, so the peak still sees the outlier.
            read_buf.release_outlier(&host.invocation);
            crate::blob::release_decode_outlier(decompress_buf, &host.invocation);
            crate::retention::release_scratch(st_scratch);
            crate::retention::release_scratch(gr_scratch);

            guard.disarm();
            // The pool times the send (`s4_result_send_ns`), opens the
            // WAIT_S4_SEND span only when the result channel is full,
            // and records the channel's depth high-water
            // (`s4_channel_high_water`): workers count up before a
            // send and the consumer down after a receive.
            result
        },
        &mut consumer,
    )?;
    for position in consumer.interleaved.rest() {
        consumer.passthrough(position)?;
    }
    let S4Consumer {
        total_stats,
        bytes_written: s4_bytes_written,
        write_calls: s4_write_calls,
        write_ns: s4_write_ns,
        passthrough_blobs: s4_passthrough_blobs,
        passthrough_pread_ns: s4_passthrough_pread_ns,
        passthrough_bytes: s4_passthrough_bytes,
        ..
    } = consumer;
    let s4_result_recv_ns = s4_result_recv_ns.into_inner();

    // Time the final writer flush. The consumer hands finished frames to
    // the writer, which only orders and writes them; were the pool's result
    // channel made deeper, backpressure would move from
    // `ordered_pool_result_send_wait_ns` into the writer pipeline. Timing
    // this flush helps attribute that time.
    let t_flush = crate::counters::Stopwatch::start();
    // An abort that landed after the last handoff stops the run before the
    // flush finalizes an output the run will report as failed.
    coord_payloads_reader.check()?;
    writer.flush()?;
    let s4_flush_ms: u64 = t_flush.elapsed_ms();
    let s4_output_bytes = std::fs::metadata(output.path())
        .map_err(|e| {
            Error::from(e).context(format!("stat output {}", output.destination().display()))
        })?
        .len();

    worker_counters.emit_all(&host.invocation);
    host.invocation
        .counter("s4_bytes_written", s4_bytes_written);
    host.invocation.counter("s4_write_calls", s4_write_calls);
    host.invocation
        .counter("s4_passthrough_blobs", s4_passthrough_blobs);
    host.invocation
        .counter("s4_passthrough_pread_ns", s4_passthrough_pread_ns);
    host.invocation
        .counter("s4_passthrough_bytes", s4_passthrough_bytes);
    host.invocation
        .counter("s4_result_recv_ns", s4_result_recv_ns);
    host.invocation.counter("s4_consumer_write_ns", s4_write_ns);
    host.invocation.counter("s4_flush_ms", s4_flush_ms);
    host.invocation.counter("s4_decode_threads", decode_threads);
    host.invocation.counter("s4_output_bytes", s4_output_bytes);
    host.invocation
        .counter("extjoin_skipped_node_blobs", skipped_node_blobs);
    host.invocation
        .counter("s4_node_blobs_total", s4_node_blobs_total);
    host.invocation
        .counter("s4_node_blobs_no_tagindex", s4_node_blobs_no_tagindex);
    host.invocation
        .counter("s4_node_blobs_empty_tags", s4_node_blobs_empty_tags);
    host.invocation
        .counter("s4_node_blobs_kept_by_tags", s4_node_blobs_kept_by_tags);
    host.invocation.counter(
        "s4_node_blobs_kept_by_members",
        s4_node_blobs_kept_by_members,
    );
    host.invocation.counter("s4_way_blobs", s4_way_blobs);
    host.invocation
        .counter("s4_relation_blobs", s4_relation_blobs);
    host.invocation
        .counter("s4_schedule_scan_ms", t_schedule.elapsed_ms());
    way_reframe_counters.emit(&host.invocation);

    Ok(total_stats)
}

/// Process a single block for assembly.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn assemble_block(
    block: &PrimitiveBlock,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
    keep_untagged_nodes: bool,
    relation_member_node_ids: Option<&IdSet>,
    tally: &mut crate::blob_meta::AscendingTally,
) -> crate::Result<Stats> {
    let mut stats = Stats::default();

    for element in block.elements() {
        match &element {
            Element::DenseNode(dn) => {
                tally.add(dn.id());
                stats.nodes_read += 1;
                let has_tags = dn.tags().next().is_some();
                if keep_untagged_nodes
                    || has_tags
                    || relation_member_node_ids.is_some_and(|ids| ids.get(dn.id()))
                {
                    ensure_node_capacity_local(bb, output)?;
                    let meta = dense_node_metadata(dn)?;
                    bb.add_node_dense(
                        dn.id(),
                        dn.decimicro_lat()?,
                        dn.decimicro_lon()?,
                        dn.tags(),
                        meta.as_ref(),
                    );
                    stats.nodes_written += 1;
                } else {
                    stats.nodes_dropped += 1;
                }
            }
            Element::Node(n) => {
                tally.add(n.id());
                stats.nodes_read += 1;
                let has_tags = n.tags().next().is_some();
                if keep_untagged_nodes
                    || has_tags
                    || relation_member_node_ids.is_some_and(|ids| ids.get(n.id()))
                {
                    ensure_node_capacity_local(bb, output)?;
                    let meta = element_metadata(ElementKind::Node, n.id(), &n.info())?;
                    bb.add_node_partial(
                        n.id(),
                        n.decimicro_lat()?,
                        n.decimicro_lon()?,
                        n.tags(),
                        meta.as_ref(),
                    );
                    stats.nodes_written += 1;
                } else {
                    stats.nodes_dropped += 1;
                }
            }
            // Only node blobs are decoded here (relation blobs pass through,
            // way blobs are reframed), and the caller refused a block holding
            // another kind under the node claim.
            Element::Way(_) | Element::Relation(_) => {
                return Err(Error::internal(
                    "altw external stage 4: a decoded node blob holds a way or relation \
                     its kind check should have refused",
                ));
            }
        }
    }

    Ok(stats)
}

// ---------------------------------------------------------------------------
// Wire-format way reframe for stage 4
// ---------------------------------------------------------------------------

crate::counters::counter_set! {
    /// Sub-phase counters for the way reframe hot path.
    ///
    /// Timing is captured per blob (parse_block), per PrimitiveGroup
    /// (group_reframe) and per non-way field inside a group
    /// (unknown_field_copy), never per
    /// way. The earlier per-way timers were stripped after they confirmed
    /// the way path is not the wall-critical segment; per-way
    /// `Instant::now()` samples were a measurable cost at 1.16B ways/planet
    /// and provided no actionable signal beyond the blob-level attribution.
    /// Nanosecond accumulators, emitted in milliseconds.
    struct WayReframeCounters {
        parse_block_ns => "s4_way_parse_block_ms" / 1_000_000,
        unknown_field_copy_ns => "s4_way_unknown_field_copy_ms" / 1_000_000,
        group_reframe_ns => "s4_way_group_reframe_ms" / 1_000_000,
        refs_total => "s4_way_refs_total",
        refs_present => "s4_way_refs_present",
        max_refs_per_way => "s4_way_max_refs_per_way",
        lat_bytes => "s4_way_lat_bytes",
        lon_bytes => "s4_way_lon_bytes",
        ways_total => "s4_way_messages_total",
    }
}

impl WayReframeCounters {
    /// Emit the set, then the derived average, which is present only when
    /// at least one way was reframed.
    fn emit(&self, invocation: &crate::host::Recorder) {
        use std::sync::atomic::Ordering::Relaxed;
        self.emit_all(invocation);
        let total_refs = self.refs_total.load(Relaxed);
        let total_ways = self.ways_total.load(Relaxed);
        if let Some(avg) = total_refs.checked_div(total_ways) {
            invocation.counter("s4_way_avg_refs_per_way", avg);
        }
    }
}

/// Reusable scratch buffers for the way reframe path.
struct WayReframeScratch {
    group_ranges: Vec<(usize, usize)>,
    scalar_fields: Vec<u8>,
    reframed_way: Vec<u8>,
    packed_lats: Vec<u8>,
    packed_lons: Vec<u8>,
    pins: Vec<u8>,
    member_ways: Vec<bool>,
    group_out: Vec<u8>,
    /// This blob's field-20 tally under `--inject-prepass`; reset at the
    /// start of every reframe, read by the worker once it succeeds.
    pin_tally: PinTally,
}

impl WayReframeScratch {
    fn new() -> Self {
        Self {
            group_ranges: Vec::new(),
            scalar_fields: Vec::new(),
            reframed_way: Vec::new(),
            packed_lats: Vec::new(),
            packed_lons: Vec::new(),
            pins: Vec::new(),
            member_ways: Vec::new(),
            group_out: Vec::new(),
            pin_tally: PinTally::default(),
        }
    }
}

enum WayCoordinates<'a> {
    Slots(&'a [u8]),
    Encoded { bytes: &'a [u8], pos: usize },
}

impl<'a> WayCoordinates<'a> {
    fn payload(bytes: &'a [u8]) -> Self {
        Self::Encoded { bytes, pos: 0 }
    }

    fn read_way(
        &mut self,
        ref_count: u64,
        inject_prepass: bool,
        packed_lats: &mut Vec<u8>,
        packed_lons: &mut Vec<u8>,
        pins: &mut Vec<u8>,
    ) -> Result<()> {
        packed_lats.clear();
        packed_lons.clear();
        match self {
            Self::Slots(remaining) => {
                let bytes = usize::try_from(ref_count)
                    .ok()
                    .and_then(|count| count.checked_mul(COORD_SLOT_SIZE))
                    .and_then(|len| remaining.split_at_checked(len))
                    .ok_or_else(|| Error::internal("coord_slots: truncated way slots"))?;
                *remaining = bytes.1;
                encode_slot_deltas(bytes.0, inject_prepass, pins, |lat, lon| {
                    protohoggr::encode_varint(packed_lats, lat);
                    protohoggr::encode_varint(packed_lons, lon);
                });
            }
            Self::Encoded { bytes, pos } => {
                pins.clear();
                for _ in 0..ref_count {
                    let lat_start = *pos;
                    while *pos < bytes.len() && (bytes[*pos] & 0x80) != 0 {
                        *pos += 1;
                    }
                    if *pos >= bytes.len() {
                        return Err(Error::internal("coord_payload: truncated lat varint"));
                    }
                    *pos += 1;
                    packed_lats.extend_from_slice(&bytes[lat_start..*pos]);
                    let lon_start = *pos;
                    while *pos < bytes.len() && (bytes[*pos] & 0x80) != 0 {
                        *pos += 1;
                    }
                    if *pos >= bytes.len() {
                        return Err(Error::internal("coord_payload: truncated lon varint"));
                    }
                    *pos += 1;
                    packed_lons.extend_from_slice(&bytes[lon_start..*pos]);
                }
                if inject_prepass {
                    let pin_ref_count = usize::try_from(ref_count)
                        .map_err(|_| Error::internal("coord_payload: ref count exceeds usize"))?;
                    let pin_bytes = pin_ref_count.div_ceil(8);
                    if pin_bytes > bytes.len() - *pos {
                        return Err(Error::internal("coord_payload: truncated pin bitmap"));
                    }
                    pins.extend_from_slice(&bytes[*pos..*pos + pin_bytes]);
                    *pos += pin_bytes;
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        match self {
            Self::Slots(remaining) if !remaining.is_empty() => Err(Error::internal(format!(
                "coord_slots: {} trailing bytes",
                remaining.len()
            ))),
            Self::Encoded { bytes, pos } if pos != bytes.len() => Err(Error::internal(format!(
                "coord_payload: consumed {pos} of {} bytes (trailing bytes indicate stage 3 over-production or version skew)",
                bytes.len()
            ))),
            _ => Ok(()),
        }
    }
}

/// Wire-format reframe: splice LocationsOnWays fields (9, 10) into way
/// messages without full PrimitiveBlock decode. Copies string table, node
/// groups, relation groups, and all way fields verbatim. Per-way refcounts
/// come from the stage-1 sidecar record for this blob, so the hot path no
/// longer re-counts field-8 ref varints just to know how many coordinate
/// pairs to splice.
///
/// Returns `(way_count, min_way_id, max_way_id)`.
///
/// For admitted whole blobs, build the packed latitude and longitude
/// fields directly from the resolved slots. The encoded fallback uses
/// interleaved varints which can be copied without decoding them.
///
////// The whole-pipeline missing-location count is computed once in
/// `external_join_in`, after stage 2, from the total and resolved slot
/// counts, and a strict run is refused there before this stage starts. Stage 3 has
/// already replaced absent slots with zero coordinates in this payload;
/// those bytes cannot distinguish missing nodes from real Null Island nodes.
/// Do not derive a per-blob missing count here.
#[hotpath::measure]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn reframe_way_blob_with_locations(
    decompressed: &[u8],
    mut coords: WayCoordinates<'_>,
    per_way_refcount_record: &[u8],
    way_blob_idx: usize,
    output: &mut Vec<u8>,
    scratch: &mut WayReframeScratch,
    counters: &WayReframeCounters,
    member_way_ids: Option<&IdSet>,
    inject_prepass: bool,
) -> crate::Result<(u64, i64, i64)> {
    use protohoggr::{Cursor, WIRE_LEN, WIRE_VARINT};
    use std::sync::atomic::Ordering::Relaxed;

    scratch.member_ways.clear();
    if inject_prepass {
        scratch.pin_tally = PinTally::default();
    }

    // Level 1: PrimitiveBlock - find string table + groups. Shared with the
    // sparse reframe, including its coordinate-framing conversion: this path
    // appends decimicrodegree fields 9 / 10 and drops the source granularity
    // and offsets exactly as that one does, refusing a node it would copy
    // under a non-default framing.
    let t_block = crate::counters::Stopwatch::start();
    let (st_offset, st_len) = super::super::reframe::parse_way_block_top(
        decompressed,
        &mut scratch.group_ranges,
        &mut scratch.scalar_fields,
    )?;
    let stringtable_bytes = &decompressed[st_offset..st_offset + st_len];

    t_block.record_ns(&counters.parse_block_ns);

    let mut refcount_cursor = Cursor::new(per_way_refcount_record);
    let expected_ways = refcount_cursor.read_varint().map_err(|e| {
        Error::from(e).context(format!("per-way sidecar blob {way_blob_idx} num_ways"))
    })?;
    #[allow(clippy::cast_possible_truncation)]
    let expected_ways_usize = expected_ways as usize;
    let mut sidecar_way_idx: usize = 0;

    output.clear();
    // `_always`: the field is required, so an empty table stays present.
    protohoggr::encode_bytes_field_always(output, 1, stringtable_bytes);

    let mut total_ways: u64 = 0;
    let mut min_way_id: i64 = i64::MAX;
    let mut max_way_id: i64 = i64::MIN;
    let mut blob_refs: u64 = 0;
    // Blob-local accumulators for the previously-per-way shared atomics.
    // Published once at function exit so 453M+ way iterations produce
    // ~57K atomic publishes instead of 4× that per way × 6 contending
    // workers. The atomics were previously a real chunk of the
    // "unaccounted" time inside s4_way_reframe_ns.
    let mut blob_refs_present: u64 = 0;
    let mut blob_max_refs_per_way: u64 = 0;
    let mut blob_lat_bytes: u64 = 0;
    let mut blob_lon_bytes: u64 = 0;

    // Level 2: process each PrimitiveGroup.
    for &(gr_offset, gr_len) in &scratch.group_ranges {
        let group_bytes = &decompressed[gr_offset..gr_offset + gr_len];
        scratch.group_out.clear();

        let mut gr_cursor = Cursor::new(group_bytes);
        while let Some((field, wire_type)) = gr_cursor
            .read_tag()
            .map_err(|e| Error::from(e).context("reframe gfield"))?
        {
            if field == 3 && wire_type == WIRE_LEN {
                // Way submessage - splice locations.
                let way_bytes = gr_cursor
                    .read_len_delimited()
                    .map_err(|e| Error::from(e).context("reframe way"))?;

                if sidecar_way_idx >= expected_ways_usize {
                    return Err(Error::internal(format!(
                        "blob {way_blob_idx}: encountered more way messages than the per-way sidecar record declares ({expected_ways_usize})"
                    )));
                }
                let ref_count = refcount_cursor.read_varint().map_err(|e| {
                    Error::from(e).context(format!(
                        "per-way sidecar blob {way_blob_idx} way {sidecar_way_idx}"
                    ))
                })?;
                sidecar_way_idx += 1;

                let mut way_id: i64 = 0;
                let mut has_existing_way_locations = false;

                let mut way_cursor = Cursor::new(way_bytes);
                while let Some((wf, wt)) = way_cursor
                    .read_tag()
                    .map_err(|e| Error::from(e).context("reframe wfield"))?
                {
                    match (wf, wt) {
                        (1, WIRE_VARINT) => {
                            way_id = way_cursor
                                .read_varint_i64()
                                .map_err(|e| Error::from(e).context("reframe id"))?;
                        }
                        // Both wire forms, as the sparse splice strips them:
                        // matching only the packed form let an unpacked stale
                        // lat / lon through the whole-way copy below, beside
                        // the fresh packed fields this reframe appends.
                        (9 | 10 | 20, WIRE_LEN | WIRE_VARINT) => {
                            has_existing_way_locations = true;
                            way_cursor
                                .skip_field(wt)
                                .map_err(|e| Error::from(e).context("reframe wskip"))?;
                        }
                        _ => {
                            way_cursor
                                .skip_field(wt)
                                .map_err(|e| Error::from(e).context("reframe wskip"))?;
                        }
                    }
                }

                if way_id < min_way_id {
                    min_way_id = way_id;
                }
                if way_id > max_way_id {
                    max_way_id = way_id;
                }
                scratch
                    .member_ways
                    .push(inject_prepass && member_way_ids.is_some_and(|ids| ids.get(way_id)));

                coords.read_way(
                    ref_count,
                    inject_prepass,
                    &mut scratch.packed_lats,
                    &mut scratch.packed_lons,
                    &mut scratch.pins,
                )?;
                if inject_prepass {
                    scratch.pin_tally.record_way(&scratch.pins);
                }
                blob_refs_present += ref_count;
                if ref_count > blob_max_refs_per_way {
                    blob_max_refs_per_way = ref_count;
                }
                blob_lat_bytes += scratch.packed_lats.len() as u64;
                blob_lon_bytes += scratch.packed_lons.len() as u64;
                blob_refs += ref_count;

                // Build reframed way: original bytes + appended fields 9, 10.
                scratch.reframed_way.clear();
                if !has_existing_way_locations {
                    scratch.reframed_way.extend_from_slice(way_bytes);
                } else {
                    let mut copy_cursor = Cursor::new(way_bytes);
                    while let Some((wf, wt)) = copy_cursor
                        .read_tag()
                        .map_err(|e| Error::from(e).context("reframe copy tag"))?
                    {
                        let raw = copy_cursor
                            .read_raw_field(wt)
                            .map_err(|e| Error::from(e).context("reframe copy field"))?;
                        if !matches!((wf, wt), (9 | 10 | 20, WIRE_LEN | WIRE_VARINT)) {
                            protohoggr::encode_tag(&mut scratch.reframed_way, wf, wt);
                            scratch.reframed_way.extend_from_slice(raw);
                        }
                    }
                }
                if ref_count > 0 {
                    protohoggr::encode_bytes_field(
                        &mut scratch.reframed_way,
                        9,
                        &scratch.packed_lats,
                    );
                    protohoggr::encode_bytes_field(
                        &mut scratch.reframed_way,
                        10,
                        &scratch.packed_lons,
                    );
                    // Field order matches the sparse reframe (9, 10, 20) so the
                    // two backends produce byte-identical way payloads.
                    if inject_prepass && scratch.pins.iter().any(|&bit| bit != 0) {
                        protohoggr::encode_bytes_field(
                            &mut scratch.reframed_way,
                            20,
                            &scratch.pins,
                        );
                    }
                }

                // Always written: an empty input way body is kept, not dropped.
                protohoggr::encode_bytes_field_always(
                    &mut scratch.group_out,
                    3,
                    &scratch.reframed_way,
                );
                total_ways += 1;
            } else {
                // Non-way field in the group - copy verbatim.
                let t_copy = crate::counters::Stopwatch::start();
                let raw = gr_cursor
                    .read_raw_field(wire_type)
                    .map_err(|e| Error::from(e).context("reframe gskip"))?;
                protohoggr::encode_tag(&mut scratch.group_out, field, wire_type);
                scratch.group_out.extend_from_slice(raw);
                t_copy.record_ns(&counters.unknown_field_copy_ns);
            }
        }

        let t_group = crate::counters::Stopwatch::start();
        protohoggr::encode_bytes_field(output, 2, &scratch.group_out);
        t_group.record_ns(&counters.group_reframe_ns);
    }

    // Append the copied date_granularity; the coordinate framing is dropped.
    output.extend_from_slice(&scratch.scalar_fields);

    if sidecar_way_idx != expected_ways_usize {
        return Err(Error::internal(format!(
            "blob {way_blob_idx}: per-way sidecar record declared {expected_ways_usize} ways but the blob contained {sidecar_way_idx}"
        )));
    }
    if refcount_cursor.remaining() != 0 {
        return Err(Error::internal(format!(
            "per-way sidecar blob {way_blob_idx} has {} trailing bytes",
            refcount_cursor.remaining()
        )));
    }

    // Publish blob-local counter accumulators (one fetch_add each
    // instead of per-way). The shared-atomic `max_refs_per_way` still
    // needs a CAS loop because multiple blobs publish concurrently,
    // but now only once per blob.
    counters.refs_total.fetch_add(blob_refs, Relaxed);
    counters.refs_present.fetch_add(blob_refs_present, Relaxed);
    counters.lat_bytes.fetch_add(blob_lat_bytes, Relaxed);
    counters.lon_bytes.fetch_add(blob_lon_bytes, Relaxed);
    counters.ways_total.fetch_add(total_ways, Relaxed);
    if blob_max_refs_per_way > 0 {
        record_max(&counters.max_refs_per_way, blob_max_refs_per_way);
    }

    coords.finish()?;

    Ok((total_ways, min_way_id, max_way_id))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod reframe_tests {
    use super::{
        WayCoordinates, WayReframeCounters, WayReframeScratch, reframe_way_blob_with_locations,
    };

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            #[allow(clippy::cast_possible_truncation)]
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn len_delimited(field: u32, payload: &[u8], out: &mut Vec<u8>) {
        varint(u64::from((field << 3) | 2), out);
        varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    /// A block holding one way (id 42, one ref to node 9) followed by
    /// `stale`, raw way-field bytes the reframe must strip.
    fn way_block(stale: &[u8]) -> Vec<u8> {
        let mut way = vec![0x08, 42]; // field 1 (id) = 42
        len_delimited(8, &[18], &mut way); // refs: zigzag(9)
        way.extend_from_slice(stale);
        let mut group = Vec::new();
        len_delimited(3, &way, &mut group);
        let mut block = Vec::new();
        len_delimited(1, &[], &mut block);
        len_delimited(2, &group, &mut block);
        block
    }

    fn reframe(block: &[u8]) -> Vec<u8> {
        // One way with one ref; its coordinate pair as stage 3 encodes it.
        let refcounts = [1_u8, 1];
        let payload = [0x02_u8, 0x04]; // zigzag(1), zigzag(2)
        let mut out = Vec::new();
        let mut scratch = WayReframeScratch::new();
        let counters = WayReframeCounters::new();
        reframe_way_blob_with_locations(
            block,
            WayCoordinates::payload(&payload),
            &refcounts,
            0,
            &mut out,
            &mut scratch,
            &counters,
            None,
            false,
        )
        .unwrap();
        out
    }

    /// Existing location fields are the reframe's to replace, in either wire
    /// form. Only the packed form used to be recognised, so a way carrying an
    /// unpacked stale lat or lon was copied whole and came out with the stale
    /// value beside the fresh packed one: two field-9 occurrences, which a
    /// reader concatenates into one coordinate too many.
    #[test]
    fn stale_locations_are_stripped_in_both_wire_forms() {
        let clean = reframe(&way_block(&[]));
        let mut unpacked = Vec::new();
        unpacked.extend_from_slice(&[0x48, 0x7E]); // field 9, varint
        unpacked.extend_from_slice(&[0x50, 0x7C]); // field 10, varint
        assert_eq!(
            reframe(&way_block(&unpacked)),
            clean,
            "unpacked stale fields"
        );
        let mut mixed = Vec::new();
        len_delimited(9, &[0x7E], &mut mixed);
        mixed.extend_from_slice(&[0x50, 0x7C]); // field 10, varint
        mixed.extend_from_slice(&[0xA0, 0x01, 0x01]); // field 20, varint
        assert_eq!(reframe(&way_block(&mixed)), clean, "mixed stale fields");
        let mut packed = Vec::new();
        len_delimited(9, &[0x7E], &mut packed);
        len_delimited(10, &[0x7C], &mut packed);
        assert_eq!(reframe(&way_block(&packed)), clean, "packed stale fields");
    }

    #[test]
    fn whole_blob_and_encoded_coordinates_reframe_to_identical_bytes() {
        use super::super::coord_payloads::encode_blob_payload_from_record;

        let mut group = Vec::new();
        // First way has only stale location fields, and no refs.
        len_delimited(3, &[0x08, 41, 0x48, 5, 0xA0, 0x01, 1], &mut group);
        let mut way = vec![0x08, 42, 0x50, 7];
        len_delimited(8, &[18, 2, 2, 2, 2, 2, 2, 2, 2], &mut way);
        len_delimited(9, &[5], &mut way);
        len_delimited(20, &[0xFF, 1], &mut way);
        len_delimited(3, &way, &mut group);
        let mut block = Vec::new();
        len_delimited(1, &[], &mut block);
        len_delimited(2, &group, &mut block);

        for inject in [false, true] {
            let mut coord_slots = Vec::new();
            for i in 0_i32..9 {
                // Include a zero slot, signed coordinates, and pin the last
                // reference to exercise the second byte of the bitmap.
                let lat = -1_234_567 * i;
                let lon = 7_654_321 * i;
                let packed_lat = if inject {
                    (lat << 1) | i32::from(i == 8)
                } else {
                    lat
                };
                coord_slots.extend_from_slice(&packed_lat.to_le_bytes());
                coord_slots.extend_from_slice(&lon.to_le_bytes());
            }
            let refcounts = [2, 0, 9];
            let mut payload = Vec::new();
            encode_blob_payload_from_record(&coord_slots, &refcounts, 0, inject, &mut payload)
                .unwrap();
            let assemble = |coords| {
                let mut out = Vec::new();
                let mut scratch = WayReframeScratch::new();
                let summary = reframe_way_blob_with_locations(
                    &block,
                    coords,
                    &refcounts,
                    0,
                    &mut out,
                    &mut scratch,
                    &WayReframeCounters::new(),
                    None,
                    inject,
                )
                .unwrap();
                (out, summary, scratch.pin_tally, scratch.pins)
            };
            let whole = assemble(WayCoordinates::Slots(&coord_slots));
            assert_eq!(whole, assemble(WayCoordinates::payload(&payload)));
            assert_eq!(whole.1, (2, 41, 42));
            assert_eq!(whole.3, if inject { vec![0, 1] } else { vec![] });
        }
    }
}

#[cfg(test)]
mod ref_count_sidecar_tests {
    use super::load_ref_count_sidecar;

    #[test]
    fn streamed_prefixes_check_alignment_trailer_and_overflow() {
        let dir = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            dir.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let path = scratch.file("way-ref-counts").expect("name");
        let write = |counts: &[u64]| {
            let bytes: Vec<u8> = counts.iter().flat_map(|n| n.to_le_bytes()).collect();
            std::fs::write(path.as_path(), bytes).expect("sidecar");
        };
        write(&[3, 0, 2, 5]);
        assert_eq!(
            load_ref_count_sidecar(&path, 5).expect("prefixes"),
            [0, 3, 3]
        );
        crate::test_support::assert_err_kind!(
            load_ref_count_sidecar(&path, 4),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("!= stage 1 total_slots"),
        );
        write(&[u64::MAX, 1, 0]);
        crate::test_support::assert_err_kind!(
            load_ref_count_sidecar(&path, 0),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("overflow"),
        );
        write(&[0]);
        assert!(load_ref_count_sidecar(&path, 0).expect("empty").is_empty());
        std::fs::write(path.as_path(), [0_u8; 9]).expect("unaligned");
        crate::test_support::assert_err_kind!(
            load_ref_count_sidecar(&path, 0),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("non-aligned"),
        );
        std::fs::write(path.as_path(), b"").expect("short");
        crate::test_support::assert_err_kind!(
            load_ref_count_sidecar(&path, 0),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("too small"),
        );
    }
}
