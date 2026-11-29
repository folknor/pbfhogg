//! Stage 1: Single-pass way scan + node-blob mapping.
//!
//!   Pass A: parallel scan of way blobs. Per ref it emits one record
//!     into the appropriate id-bucket shard (1 of 256, by the ref's node
//!     key; see `keys.rs`) and accumulates a per-way refcount sidecar plus
//!     the total ref count. A ref no node blob's claim can hold (outside
//!     its key family's range, or in a family the input has no node of) is
//!     soft-skipped: the slot index still advances so stage 4 fills zero
//!     coords for those positions, matching the existing missing-ref
//!     behaviour.
//!   Node blob mapping: header-only walk of node blobs that records
//!     each blob's `(data_offset, data_size, min_id, max_id)`.
//!     Stage 2 partitions the slice by `[min_id, max_id]` to find
//!     blobs intersecting each id bucket.

use std::io::{self, BufWriter, Write as _};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

use super::super::Result;
use super::blob_meta::BlobMeta;
use super::keys::NodeKeyLayout;
use super::{ID_WORD_SIZE, NodeBlobInfo, ShardCodec, ShardFormat};
use crate::error::Error;
use crate::scratch::{RunScratch, ScratchFile, ScratchPath};
use crate::tunables::{
    BUCKET_BUF_SIZE, DECODE_WORKERS_FALLBACK, DECODE_WORKERS_MIN, DECODE_WORKERS_RESERVED,
    NUM_BUCKETS, PER_WAY_REFCOUNT_SIDECAR_BUF_BYTES, REF_COUNT_SIDECAR_BUF_BYTES,
    STAGE1_HEADROOM_FDS, STAGE1_VARINT_BUF_CAPACITY,
};

crate::counters::counter_set! {
    /// Pass A counters, shared by every pass A worker; bumped once per way
    /// blob (or per shard drain), never per ref.
    struct PassACounters {
        pread_ns => "s1a_pread_ns",
        decompress_ns => "s1a_decompress_ns",
        scan_way_refs_ns => "s1a_scan_way_refs_ns",
        bytes_read => "s1a_bytes_read",
        pread_calls => "s1a_pread_calls",
        per_way_sidecar_bytes => "s1a_per_way_sidecar_bytes",
        /// Per-ref record emission to id-bucket shards. Refs no node blob's
        /// claim can hold are skipped;
        /// those slots fall through to stage 4 as zero-coord missing
        /// locations, matching the existing missing-ref behaviour pinned by
        /// `missing_node_refs_get_zero_coordinates`.
        id_emit_ns => "s1a_id_emit_ns",
        id_records_emitted => "s1a_id_records_emitted",
        id_records_skipped => "s1a_id_records_skipped",
        /// Records whose slot did not fit the packed word and took a second
        /// one (see [`super::IdCodec`]); `s1a_id_shard_bytes_written`
        /// includes them. Zero under the wide record, whose two words are
        /// its fixed size, not an escape.
        id_records_escaped => "s1a_id_records_escaped",
        id_shard_bytes_written => "s1a_id_shard_bytes_written",
        id_shard_write_ns => "s1a_id_shard_write_ms" / 1_000_000,
        id_shard_write_calls => "s1a_id_shard_write_calls",
        id_shard_open_calls => "s1a_id_shard_open_calls",
        id_shard_reopen_calls => "s1a_id_shard_reopen_calls",
        id_shard_open_ns => "s1a_id_shard_open_ns",
        id_shard_reopen_ns => "s1a_id_shard_reopen_ns",
    }
}

enum ShardFile {
    Open(ScratchFile),
    Cached {
        path: ScratchPath,
        bucket: usize,
        cache: Arc<Mutex<DescriptorCache>>,
        opened: bool,
    },
}

/// One worker's cache. All shard buffers survive eviction, so draining
/// still writes the existing batches to independent inodes. The mutex
/// is only taken on drains and belongs to one worker at a time, including
/// when the shard moves to the final drain thread.
struct DescriptorCache(Vec<Option<(usize, ScratchFile)>>);

impl DescriptorCache {
    fn file(
        &mut self,
        bucket: usize,
        path: &ScratchPath,
        opened: &mut bool,
        counters: &PassACounters,
    ) -> io::Result<&mut ScratchFile> {
        let index = bucket % self.0.len();
        let slot = &mut self.0[index];
        let file = match slot.take() {
            Some((cached, file)) if cached == bucket => file,
            evicted => {
                // Close before opening so the cap also holds on misses.
                drop(evicted);
                let t = crate::counters::Stopwatch::start();
                let file = crate::scratch::open_append(path, !*opened)?;
                if *opened {
                    t.record_ns(&counters.id_shard_reopen_ns);
                    counters.id_shard_reopen_calls.fetch_add(1, Relaxed);
                } else {
                    t.record_ns(&counters.id_shard_open_ns);
                    counters.id_shard_open_calls.fetch_add(1, Relaxed);
                    *opened = true;
                }
                file
            }
        };
        Ok(&mut slot.insert((bucket, file)).1)
    }
}

/// `io::Write` shim between the id-shard `BufWriter`s and their files
/// that attributes real write calls (BufWriter buffer drains, 256 KB
/// granularity). `s1a_id_emit_ns` times the whole emission loop -
/// locate + closure staging + record encode + BufWriter memcpy + any
/// drains it triggers - so without this split, "CPU-limited emit" and
/// "disk-limited writeback" are indistinguishable in one run. The
/// atomics are shared across workers; at ~583 K drains per planet run
/// the fetch_add cost is noise.
struct TimedShardWriter<'a> {
    file: ShardFile,
    counters: &'a PassACounters,
}

impl std::io::Write for TimedShardWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut self.file {
            ShardFile::Open(file) => Self::write_file(file, self.counters, buf),
            ShardFile::Cached {
                path,
                bucket,
                cache,
                opened,
            } => {
                let mut cache = cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let file = cache.file(*bucket, path, opened, self.counters)?;
                Self::write_file(file, self.counters, buf)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            ShardFile::Open(file) => file.flush(),
            ShardFile::Cached { .. } => Ok(()),
        }
    }
}

impl TimedShardWriter<'_> {
    fn write_file(
        file: &mut ScratchFile,
        counters: &PassACounters,
        buf: &[u8],
    ) -> io::Result<usize> {
        let t = crate::counters::Stopwatch::start();
        let n = file.write(buf)?;
        t.record_ns(&counters.id_shard_write_ns);
        counters.id_shard_write_calls.fetch_add(1, Relaxed);
        Ok(n)
    }
}

/// Way-blob schedule entry for the parallel way scans.
pub(super) struct WayBlobTask {
    pub(super) seq: u32,
    pub(super) data_offset: u64,
    pub(super) data_size: usize,
    /// The blob's indexdata claim, which pass A holds to the ways it scans.
    pub(super) claim: crate::blob_meta::BlobIndex,
}

/// One pass A worker's shard, owned by the caller so the id-shard writers
/// can be flushed (and their errors surfaced) after the workers join.
struct Stage1Shard<'a> {
    worker_id: usize,
    /// The worker installs its entire writer set on the first blob. Each
    /// cached writer opens its file when its first buffer drains.
    id_shard_writers: Vec<BufWriter<TimedShardWriter<'a>>>,
    id_rec_buf: [u8; 2 * ID_WORD_SIZE],
    id_bucket_local_counts: Vec<u64>,
}

/// One pass A worker's thread-local decode buffers.
struct Stage1Local {
    read_buf: crate::read::read_buf::ReadBuf,
    decompress_buf: Vec<u8>,
    refs_buf: Vec<i64>,
    group_starts: Vec<(usize, usize)>,
}

/// Pass A's consumer: writes the ref-count and per-way refcount sidecars in
/// blob order.
struct Stage1Consumer<'a> {
    sidecar_writer: BufWriter<crate::scratch::ScratchFile>,
    per_way_writer: BufWriter<crate::scratch::ScratchFile>,
    varint_buf: Vec<u8>,
    total_refs: u64,
    counters: &'a PassACounters,
    /// The way blobs in input order, held to the sorted header across blob
    /// boundaries by their decoded first ways. Each blob's own walk checks
    /// the order inside it, and its claim's exact range bounds its last key,
    /// but a mixed-sign range cannot name its first element (blobs `[-1]`
    /// then `[0, -2, 1]` pass the metadata scan's range watermark).
    schedule: &'a [WayBlobTask],
    order: crate::osm_id::OrderWatermark,
    input: &'a std::path::Path,
}

impl Stage1Consumer<'_> {
    /// Write the ref-count sidecar's trailer and flush both sidecars;
    /// returns the total ref count.
    fn finish(mut self) -> Result<u64> {
        self.sidecar_writer
            .write_all(&self.total_refs.to_le_bytes())?;
        self.sidecar_writer.flush()?;
        self.per_way_writer.flush()?;
        Ok(self.total_refs)
    }
}

impl crate::ordered_pool::OrderedConsumer<(u64, Vec<u32>, Option<i64>)> for Stage1Consumer<'_> {
    fn consume(
        &mut self,
        task: usize,
        (ref_count, per_way_rcs, first): (u64, Vec<u32>, Option<i64>),
    ) -> crate::Result<()> {
        // A way blob holds at least one way (its exact claim was checked),
        // so `first` is always present here.
        if let Some(first) = first {
            let claim = &self.schedule[task].claim;
            if let Err(v) = self.order.observe_keys(
                crate::ElementKind::Way.ordinal(),
                crate::osm_id::osm_id_key(first),
                crate::osm_id::blob_osm_last_key(claim.min_id, claim.max_id),
            ) {
                return Err(crate::error::new_unsorted(format!(
                    "altw external: refusing an input whose blob contradicts its \
                     Sort.Type_then_ID header - a way blob starting at way {} follows way \
                     blobs already reaching way {}",
                    v.first_id, v.previous_id
                ))
                .locate_blob(crate::error::Location::at_offset(
                    self.input,
                    self.schedule[task].data_offset,
                )));
            }
        }
        self.sidecar_writer.write_all(&ref_count.to_le_bytes())?;
        self.total_refs += ref_count;

        self.varint_buf.clear();
        protohoggr::encode_varint(&mut self.varint_buf, per_way_rcs.len() as u64);
        for rc in &per_way_rcs {
            protohoggr::encode_varint(&mut self.varint_buf, u64::from(*rc));
        }
        self.per_way_writer.write_all(&self.varint_buf)?;
        self.counters.per_way_sidecar_bytes.fetch_add(
            self.varint_buf.len() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(())
    }
}

/// Flush every shard's id-shard writers, one thread per shard; the first
/// failure (in shard order) names its shard file.
///
/// The flushes share nothing, so a refused spawn stops spawning, lets the
/// flushes already running finish at the join below, and is the result: it
/// is the only failure known when the spawning stops.
fn flush_shards(
    shards: &mut [Stage1Shard<'_>],
    scratch: &RunScratch,
    invocation: &crate::host::Invocation,
) -> Result<()> {
    crate::threads::scope(invocation, |scope| {
        let mut handles = Vec::with_capacity(shards.len());
        let mut refused = None;
        for (index, shard) in shards.iter_mut().enumerate() {
            let spawned = scope.spawn(move || -> Result<()> {
                for (bucket_idx, w) in shard.id_shard_writers.iter_mut().enumerate() {
                    w.flush().map_err(|e| {
                        shard_error(e, "flush", scratch, shard.worker_id, bucket_idx)
                    })?;
                }
                Ok(())
            });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(e) => {
                    refused = Some(
                        crate::Error::from(e).context(format!("spawn stage 1 shard flush {index}")),
                    );
                    break;
                }
            }
        }
        let mut first = refused.map_or(Ok(()), Err);
        for handle in handles {
            let result = handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            if first.is_ok() {
                first = result;
            }
        }
        first
    })
}

/// Stage 1 output handed to stage 2: slot and id-bucket record counts,
/// the shard worker count, and the per-node-blob mapping.
pub(super) struct Stage1Output {
    pub total_slots: u64,
    /// Per-(id-bucket) IdRecord counts produced by pass A. Stage 2
    /// reads it to skip empty buckets without a probe.
    pub id_bucket_counts: Vec<u64>,
    pub num_shard_workers: usize,
    /// The id-shard wire format pass A wrote, for stage 2 to read back.
    pub format: ShardFormat,
    pub node_blob_mapping: Vec<NodeBlobInfo>,
}

/// A failed write or flush of one id shard, naming the shard file (its path
/// is recomputed here, on the error path only).
#[cold]
fn shard_error(
    err: std::io::Error,
    what: &str,
    scratch: &RunScratch,
    worker_id: usize,
    bucket_idx: usize,
) -> Error {
    let shard = super::radix::id_shard_path(scratch, worker_id, bucket_idx).map_or_else(
        |_| format!("worker {worker_id} bucket {bucket_idx}"),
        |path| path.display().to_string(),
    );
    Error::from(err).context(format!("failed to {what} id shard {shard}"))
}

/// One way blob's refs, as pass A emits them.
struct BlobRefs<'b> {
    ids: &'b [i64],
    /// Per ref, whether it closes a ring; empty unless `inject_prepass`.
    closure: &'b [bool],
    inject_prepass: bool,
    /// The blob's way-blob ordinal.
    seq: u32,
}

/// Where one pass A worker writes its records.
struct EmitSink<'s, 'a> {
    writers: &'s mut [BufWriter<TimedShardWriter<'a>>],
    counts: &'s mut [u64],
    buf: &'s mut [u8; 2 * ID_WORD_SIZE],
    scratch: &'s RunScratch,
    worker_id: usize,
}

/// What one blob's emission did.
struct EmitTally {
    emitted: u64,
    skipped: u64,
    escaped: u64,
    bytes: u64,
}

/// Emit one record per ref of `refs` that a node blob's claim can hold;
/// every other ref is skipped, its slot left unresolved.
#[inline]
fn emit_refs<C: ShardCodec>(
    codec: C,
    layout: &NodeKeyLayout,
    refs: &BlobRefs<'_>,
    sink: &mut EmitSink<'_, '_>,
) -> Result<EmitTally> {
    let mut tally = EmitTally {
        emitted: 0,
        skipped: 0,
        escaped: 0,
        bytes: 0,
    };
    for (i, &node_id) in refs.ids.iter().enumerate() {
        let blob_local_slot = u32::try_from(i)
            .map_err(|_| Error::invalid_data(format!("way blob has > u32::MAX refs (i={i})")))?;
        let location = if C::WIDE {
            layout.locate_wide(node_id)
        } else {
            layout.locate_compact(node_id)
        };
        let Some((bucket_idx, local)) = location else {
            tally.skipped += 1;
            continue;
        };
        let closure = refs.inject_prepass && refs.closure[i];
        let len = codec.encode(local, closure, refs.seq, blob_local_slot, sink.buf)?;
        sink.writers[bucket_idx]
            .write_all(&sink.buf[..len])
            .map_err(|e| shard_error(e, "write", sink.scratch, sink.worker_id, bucket_idx))?;
        sink.counts[bucket_idx] += 1;
        tally.emitted += 1;
        tally.escaped += u64::from(!C::WIDE && len > ID_WORD_SIZE);
        tally.bytes += len as u64;
    }
    Ok(tally)
}

/// Build the way-blob schedule from the shared blob metadata scan.
///
/// A way blob's ordinal travels as the `u32` `blob_idx` of every
/// [`IdRecord`] its refs emit, so an input with more than 2^32 way blobs is
/// refused here, before any record is written: a wrapped ordinal would join
/// one blob's refs to another blob's slots with no later check able to tell.
/// Empty way blobs make that reachable in a file of some tens of GB, so it
/// is an input limit of this backend, not an invariant.
pub(super) fn build_way_schedule(
    blob_meta: &[BlobMeta],
    invocation: &crate::host::Recorder,
) -> Result<Vec<WayBlobTask>> {
    invocation.marker("EXTJOIN_S1_WAY_SCHEDULE_START");
    let t0 = crate::counters::Stopwatch::start();
    let mut schedule: Vec<WayBlobTask> = Vec::new();
    for meta in blob_meta {
        if !matches!(meta.kind, crate::ElementKind::Way) {
            continue;
        }
        let seq = way_blob_ordinal(schedule.len())?;
        schedule.push(WayBlobTask {
            seq,
            data_offset: meta.data_offset,
            data_size: meta.data_size,
            claim: meta.claim(),
        });
    }
    invocation.counter("s1_way_schedule_blobs", schedule.len());
    invocation.counter("s1_way_schedule_build_ms", t0.elapsed_ms());
    invocation.marker("EXTJOIN_S1_WAY_SCHEDULE_END");
    Ok(schedule)
}

/// The `u32` ordinal of the way blob at schedule position `position`, or
/// the refusal of an input with more way blobs than that can number.
pub(super) fn way_blob_ordinal(position: usize) -> Result<u32> {
    u32::try_from(position).map_err(|_| {
        Error::invalid_data(format!(
            "add-locations-to-ways, external index: the input has more than {} way \
             blobs, more than this backend can number. The sparse index has no such \
             limit.",
            1u64 << 32,
        ))
    })
}

/// Pass A: parallel way scan that emits one [`IdRecord`] per ref to
/// the appropriate id-bucket shard, writes the two ref-count sidecars
/// in blob order, and tracks per-bucket record counts.
///
/// Returns `(total_refs, id_bucket_counts)`.
/// `id_bucket_counts[k]` is the number of IdRecords pass A wrote to
/// id-bucket `k` across all workers; stage 2 reads it to skip empty
/// buckets.
#[hotpath::measure]
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
pub(super) fn stage1_pass_a(
    input: &crate::read::input::PinnedInput,
    schedule: &[WayBlobTask],
    num_workers: usize,
    fds_per_worker: usize,
    scratch: &RunScratch,
    layout: &NodeKeyLayout,
    format: ShardFormat,
    ref_count_sidecar: &ScratchPath,
    per_way_refcount_sidecar: &ScratchPath,
    inject_prepass: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(u64, Vec<u64>)> {
    let shared_file = std::sync::Arc::new(crate::read::input::InputSource::from(input).open()?);
    let input = input.path();

    host.invocation.marker("EXTJOIN_S1_PASS_A_START");

    let counters = PassACounters::new();
    let counters_ref = &counters;
    let layout_ref = layout;
    let scratch_ref = scratch;
    // One shard per worker, owned here: the id-shard writers and the
    // per-(id-bucket) record counts. Each worker tallies into its shard's
    // `Vec<u64>` (no atomic in the hot loop - the per-record cost would
    // dominate; europe sees ~4.7B records and a contended
    // AtomicU64::fetch_add adds ~25 ns each, which alone explains a 30s+
    // wall regression vs the pre-A1 pass B baseline that used local
    // counters); they are merged after the run.
    let mut shards: Vec<Stage1Shard<'_>> = (0..num_workers)
        .map(|worker_id| Stage1Shard {
            worker_id,
            id_shard_writers: Vec::new(),
            id_rec_buf: [0u8; 2 * ID_WORD_SIZE],
            id_bucket_local_counts: vec![0; NUM_BUCKETS],
        })
        .collect();
    let mut consumer = Stage1Consumer {
        sidecar_writer: BufWriter::with_capacity(
            REF_COUNT_SIDECAR_BUF_BYTES,
            crate::scratch::create_file(ref_count_sidecar)?,
        ),
        per_way_writer: BufWriter::with_capacity(
            PER_WAY_REFCOUNT_SIDECAR_BUF_BYTES,
            crate::scratch::create_file(per_way_refcount_sidecar)?,
        ),
        varint_buf: Vec::with_capacity(STAGE1_VARINT_BUF_CAPACITY),
        total_refs: 0,
        counters: counters_ref,
        schedule,
        order: crate::osm_id::OrderWatermark::default(),
        input,
    };

    // The ordered pool writes the two sidecars in blob order; cancellation
    // is checked on its consumer. The window buys no memory here (results
    // are small), but it is not dropped for an unbounded run: in the
    // planet runs recorded in reference/performance/add-locations-to-ways.md its admission wait
    // is zero, so workers do not
    // park behind a slow head, and it stays the bound if one ever stalls.
    let pool_result = crate::ordered_pool::run_ordered(
        schedule.len(),
        &mut shards,
        crate::ordered_pool::PoolConfig {
            window: crate::ordered_pool::default_window(num_workers),
            cancel: &host.invocation,
            waits: crate::ordered_pool::Waits::default(),
        },
        |_| Stage1Local {
            read_buf: crate::read::read_buf::ReadBuf::default(),
            decompress_buf: Vec::new(),
            refs_buf: Vec::new(),
            group_starts: Vec::new(),
        },
        |shard: &mut Stage1Shard<'_>, local: &mut Stage1Local, idx| {
            let Stage1Local {
                read_buf,
                decompress_buf,
                refs_buf,
                group_starts,
            } = local;
            let Stage1Shard {
                worker_id,
                id_shard_writers,
                id_rec_buf,
                id_bucket_local_counts,
            } = shard;
            let worker_id = *worker_id;
            let file = &shared_file;
            let task = &schedule[idx];
            // A failure reading this blob is about the input:
            // located with its path and the blob's payload
            // offset (cold). Scratch failures name their shard.
            let in_input = |e: Error| {
                e.locate_blob(crate::error::Location::at_offset(input, task.data_offset))
            };

            let result: crate::Result<(u64, Vec<u32>, Option<i64>)> = (|| {
                let t0 = crate::counters::Stopwatch::start();
                let raw = read_buf
                    .read_exact_at(&**file, task.data_offset, task.data_size)
                    .map_err(|e| in_input(Error::from(e).context("pass A pread")))?;
                t0.record_ns(&counters_ref.pread_ns);
                counters_ref
                    .bytes_read
                    .fetch_add(task.data_size as u64, Relaxed);
                counters_ref.pread_calls.fetch_add(1, Relaxed);

                let t1 = crate::counters::Stopwatch::start();
                crate::blob::decompress_blob_raw(raw, decompress_buf)
                    .map_err(|e| in_input(e.context("pass A decompress")))?;
                t1.record_ns(&counters_ref.decompress_ns);

                let t2 = crate::counters::Stopwatch::start();
                // Stage one blob's refs so scan and claim errors surface
                // before opening the worker's shards or appending these refs.
                // On Europe the copies took about 2.45 worker-seconds over 453
                // million ways. Shard emission took about 90 worker-seconds.
                let mut blob_node_ids: Vec<i64> = Vec::new();
                let mut per_way_rcs: Vec<u32> = Vec::new();
                let mut closure_slots: Vec<bool> = Vec::new();
                // Every way blob is scanned here, so each one's claim is held
                // to its ways: no foreign kind (the reframe would copy it
                // through unindexed), the exact range and count, and the
                // header's order.
                let mut walk = crate::blob_meta::ClaimWalk::new(
                    Some(&task.claim),
                    super::blob_meta::EXTERNAL_ORDER,
                );
                let mut walk_error: Option<Error> = None;
                let kinds = crate::scan::way::scan_way_refs(
                    decompress_buf,
                    refs_buf,
                    group_starts,
                    |way_id, refs| {
                        if walk_error.is_none()
                            && let Err(e) = walk.observe(way_id)
                        {
                            walk_error = Some(e);
                        }
                        blob_node_ids.extend_from_slice(refs);
                        // Closure flags exist only to feed the
                        // stage-2 pin logic, which is gated on
                        // the flag. Staging them unconditionally
                        // cost 12.4 B pushes per planet run on
                        // the plain path; `closure_slots` stays
                        // empty when the flag is off and the
                        // emission loop below must not index it.
                        if inject_prepass {
                            let closed = refs.len() >= 4 && refs.first() == refs.last();
                            closure_slots
                                .extend((0..refs.len()).map(|i| closed && i + 1 == refs.len()));
                        }
                        #[allow(clippy::cast_possible_truncation)]
                        per_way_rcs.push(refs.len() as u32);
                    },
                )
                .map_err(in_input)?;
                kinds
                    .refuse_under(Some(crate::ElementKind::Way))
                    .map_err(in_input)?;
                if let Some(e) = walk_error {
                    return Err(in_input(e));
                }
                let first_way = walk.finish().map_err(in_input)?;
                t2.record_ns(&counters_ref.scan_way_refs_ns);

                // Emit one record per ref into id-bucket
                // shards. Refs no node blob's claim can hold
                // are skipped; those slots stay unresolved
                // and stage 4 fills zero coordinates.
                let t_id = crate::counters::Stopwatch::start();
                if id_shard_writers.is_empty() {
                    let mut fresh = Vec::with_capacity(NUM_BUCKETS);
                    let cache = (fds_per_worker < NUM_BUCKETS).then(|| {
                        Arc::new(Mutex::new(DescriptorCache(
                            std::iter::repeat_with(|| None)
                                .take(fds_per_worker)
                                .collect(),
                        )))
                    });
                    for bucket_idx in 0..NUM_BUCKETS {
                        let path = super::radix::id_shard_path(scratch_ref, worker_id, bucket_idx)?;
                        let file = if let Some(cache) = &cache {
                            ShardFile::Cached {
                                path,
                                bucket: bucket_idx,
                                cache: Arc::clone(cache),
                                opened: false,
                            }
                        } else {
                            ShardFile::Open(crate::scratch::create(&path).map_err(|e| {
                                Error::from(e)
                                    .context(format!("create id shard {}", path.display()))
                            })?)
                        };
                        fresh.push(BufWriter::with_capacity(
                            BUCKET_BUF_SIZE,
                            TimedShardWriter {
                                file,
                                counters: counters_ref,
                            },
                        ));
                    }
                    *id_shard_writers = fresh;
                    // Test-only: hold this worker with its fleet open until
                    // every armed party has opened its own (bounded).
                    #[cfg(pbfhogg_test_hooks)]
                    host.invocation.faults().on_altw_stage1_fleet(
                        crate::test_hooks::FleetParty::Worker(worker_id),
                        || host.invocation.is_cancelled(),
                    );
                }
                let mut sink = EmitSink {
                    writers: id_shard_writers,
                    counts: id_bucket_local_counts,
                    buf: id_rec_buf,
                    scratch: scratch_ref,
                    worker_id,
                };
                let refs = BlobRefs {
                    ids: &blob_node_ids,
                    closure: &closure_slots,
                    inject_prepass,
                    seq: task.seq,
                };
                // One dispatch per blob: each format's loop is compiled on
                // its own, so the packed loop carries no wide branch.
                let tally = match format {
                    ShardFormat::Packed(codec) => emit_refs(codec, layout_ref, &refs, &mut sink)?,
                    ShardFormat::Wide(codec) => emit_refs(codec, layout_ref, &refs, &mut sink)?,
                };
                let EmitTally {
                    emitted: blob_emitted,
                    skipped: blob_skipped,
                    escaped: blob_escaped,
                    bytes: blob_bytes,
                } = tally;
                t_id.record_ns(&counters_ref.id_emit_ns);
                counters_ref
                    .id_records_emitted
                    .fetch_add(blob_emitted, Relaxed);
                counters_ref
                    .id_records_skipped
                    .fetch_add(blob_skipped, Relaxed);
                counters_ref
                    .id_records_escaped
                    .fetch_add(blob_escaped, Relaxed);
                counters_ref
                    .id_shard_bytes_written
                    .fetch_add(blob_bytes, Relaxed);

                Ok((blob_node_ids.len() as u64, per_way_rcs, first_way))
            })();
            read_buf.release_outlier(&host.invocation);
            crate::blob::release_decode_outlier(decompress_buf, &host.invocation);
            result
        },
        &mut consumer,
    );

    // Flush the id-shard writers now the workers have joined: explicitly,
    // since Drop would silently swallow a flush error, and in parallel, one
    // thread per shard, as each worker used to flush its own on exit. Also
    // after a pool error; that error wins over a flush failure.
    let flush_result = flush_shards(&mut shards, scratch_ref, &host.invocation);
    pool_result?;
    flush_result?;
    let total_refs = consumer.finish()?;

    counters.emit_all(&host.invocation);
    host.invocation.marker("EXTJOIN_S1_PASS_A_END");

    let mut id_bucket_counts: Vec<u64> = vec![0; NUM_BUCKETS];
    for shard in &shards {
        for (i, &c) in shard.id_bucket_local_counts.iter().enumerate() {
            id_bucket_counts[i] += c;
        }
    }

    Ok((total_refs, id_bucket_counts))
}

/// Header-only walk of node blobs that builds the `NodeBlobInfo` mapping
/// stage 2 uses to find which blobs cover each id bucket.
///
/// Replaces the historical 82 GB `coords_by_rank` file. No decompression
/// happens here - for each node blob we read its indexdata `(min_id, max_id)`.
/// Stage 2 partitions this slice by `[min_id, max_id]` to find blobs
/// that intersect each id bucket, through the per-family key spans
/// (`keys::NodeSpans`) that index this mapping. The ranges are well-formed
/// and in canonical order (equal boundaries allowed) because
/// `blob_meta::scan_blob_metadata` refused the input otherwise; that scan
/// is the trust boundary, so nothing is re-checked here.
#[hotpath::measure]
pub(super) fn build_node_blob_mapping(
    blob_meta: &[BlobMeta],
    invocation: &crate::host::Recorder,
) -> Vec<NodeBlobInfo> {
    invocation.marker("EXTJOIN_S1_NODE_MAP_START");
    let t0 = crate::counters::Stopwatch::start();

    let mut mapping: Vec<NodeBlobInfo> = Vec::new();

    for meta in blob_meta {
        if !matches!(meta.kind, crate::ElementKind::Node) {
            continue;
        }
        mapping.push(NodeBlobInfo {
            data_offset: meta.data_offset,
            data_size: meta.data_size,
            min_id: meta.min_id,
            max_id: meta.max_id,
            count: meta.count,
        });
    }

    invocation.counter("s1_node_map_blobs", mapping.len());
    invocation.counter("s1_node_map_build_ms", t0.elapsed_ms());
    invocation.marker("EXTJOIN_S1_NODE_MAP_END");
    mapping
}

/// Stage 1 entry point: pass A + node-blob mapping construction.
///
/// **Pass A**: parallel way scan that emits one IdRecord per ref to
/// the right id-bucket shard, plus the per-way refcount sidecar and
/// total ref-count sidecar in blob order.
///
/// **Mapping**: header-only walk of node blobs to compute the
/// `NodeBlobInfo` table stage 2 partitions by `[min_id, max_id]`.
#[hotpath::measure]
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(super) fn stage1_way_pass(
    blob_meta: &[BlobMeta],
    input: &crate::read::input::PinnedInput,
    _direct_io: bool,
    scratch: &RunScratch,
    layout: &NodeKeyLayout,
    ref_count_sidecar: &ScratchPath,
    per_way_refcount_sidecar: &ScratchPath,
    inject_prepass: bool,
    host: &crate::host::Entered<'_>,
) -> Result<Stage1Output> {
    let schedule = build_way_schedule(blob_meta, &host.invocation)?;

    // Pass A prefers to keep one descriptor per shard open. Ask the
    // caller's process actions how many descriptors the run may open on top
    // of those already open. The CLI raises the soft limit to the hard cap;
    // NoProcessActions only probes it. Report the result through the
    // caller's diagnostics.
    // Do not restore the process limit here: ADR-0016 leaves mutation and
    // its lifetime with the caller, and restoring a snapshot could undo a
    // concurrent host adjustment. Fixed host grants also make this arithmetic
    // exercisable without mutating the test process.
    //
    // Private per-worker shards keep pass A's writes on independent inodes,
    // and that is measured, not assumed. One shared file per id bucket (256
    // files whatever the worker count, worker-local 128 KiB batches appended
    // under a per-bucket mutex, stage 2 streaming one file per bucket) was
    // built and run on planet: pass A went from 22.2 to 28.2 s after a trim
    // and from 22.6 to 35.1 s untrimmed, with 241 and 386 summed thread-seconds
    // of append-lock waiting while the summed write time fell to a tenth.
    // Workers queue on common buckets; whether that is reference locality,
    // holder stalls or the final drain was not separated. A buffered ext4
    // write holds the inode lock for its copy, so lock-free appends at
    // reserved offsets to one shared file would queue the same way. Private
    // descriptor caches restored 30 workers at a hard limit of 1,024 with
    // about 1 ms of summed reopen time and 12% less wall on Denmark.
    // See reference/performance/add-locations-to-ways.md for both trials.
    //
    // Unlike stages 2 and 3, the CPU-side count carries no fixed cap, on
    // purpose. A cap of 8 (30 workers uncapped on a 32-CPU host) was tried
    // against whole-command planet wall in alternating cells and did not
    // show a reliable improvement: pass A tied when the scratch drive was
    // slow and lost about a quarter when it was fast, where more workers
    // overlap each one's serial pread, decode and emit chain; later-phase
    // deltas were mixed in sign and smaller than cell-to-cell drift. The
    // run is in reference/performance/add-locations-to-ways.md, "External stage 1 worker cap".
    let cpu_cap = crate::host::sized_workers(
        &*host.resources,
        DECODE_WORKERS_RESERVED,
        DECODE_WORKERS_MIN,
        DECODE_WORKERS_FALLBACK,
    );
    // The request covers stage 1's shard files only, which pass A closes
    // before it returns (error and unwind included), so the reservation is
    // held to the end of this function and a reserving host has it back
    // when stage 1 ends. Later stages' descriptors are not asked for: they
    // are the caller's outside the grant (see `host::FdPool`).
    let reservation = host
        .process
        .fd_allowance(cpu_cap as u64 * NUM_BUCKETS as u64 + STAGE1_HEADROOM_FDS);
    let fd_budget = reservation.allowance();
    crate::host::diag!(
        host.diagnostics,
        Developer,
        "altw.external.nofile",
        "[altw external] {fd_budget}"
    );
    let available = fd_budget.descriptors;
    let buckets_per_worker = NUM_BUCKETS as u64;
    let min_needed = STAGE1_HEADROOM_FDS + buckets_per_worker;
    if available < min_needed {
        return Err(Error::invalid_argument(fd_allowance_too_low(
            &fd_budget, min_needed,
        )));
    }
    let shard_budget = usize::try_from(available - STAGE1_HEADROOM_FDS).unwrap_or(usize::MAX);
    let fd_cap = shard_budget / NUM_BUCKETS;
    // A probed process cap can limit how many files we can keep open.
    // Divide the shard budget among private caches to retain CPU concurrency.
    // An explicit host grant continues to size full shard fleets, so a
    // caller can use it to control worker count and its buffer footprint.
    let (num_workers, fds_per_worker) = if fd_cap < cpu_cap && fd_budget.probe.is_some() {
        let workers = cpu_cap.min(shard_budget);
        (workers, shard_budget / workers)
    } else {
        (cpu_cap.min(fd_cap), NUM_BUCKETS)
    };
    if fds_per_worker < NUM_BUCKETS {
        crate::host::diag!(
            host.diagnostics,
            Developer,
            "altw.external.workers",
            "[altw external] num_workers = {num_workers} with {fds_per_worker} cached shard descriptors each"
        );
    } else if num_workers < cpu_cap {
        crate::host::diag!(
            host.diagnostics,
            Developer,
            "altw.external.workers",
            "[altw external] num_workers = {num_workers} \
             (capped from cpu={cpu_cap} by fd budget; each worker holds {NUM_BUCKETS} ID shards)"
        );
    } else {
        crate::host::diag!(
            host.diagnostics,
            Developer,
            "altw.external.workers",
            "[altw external] num_workers = {num_workers} \
             (cpu-bound; fd budget allows up to {fd_cap} workers)"
        );
    }
    if let Some(probe) = fd_budget.probe {
        host.invocation
            .counter("extjoin_nofile_soft_cap", probe.soft_limit);
    }
    host.invocation.counter("extjoin_fd_available", available);
    host.invocation.counter("extjoin_cpu_cap_workers", cpu_cap);
    host.invocation.counter("extjoin_fd_cap_workers", fd_cap);
    host.invocation
        .counter("extjoin_stage1_fds_per_worker", fds_per_worker);

    let format = ShardFormat::for_layout(layout, schedule.len() as u64)?;
    if let ShardFormat::Packed(codec) = format {
        host.invocation
            .counter("extjoin_id_codec_slot_bits", u64::from(codec.slot_bits()));
    }
    let (total_refs, id_bucket_counts) = stage1_pass_a(
        input,
        &schedule,
        num_workers,
        fds_per_worker,
        scratch,
        layout,
        format,
        ref_count_sidecar,
        per_way_refcount_sidecar,
        inject_prepass,
        host,
    )?;

    // Build the per-blob mapping (header-only walk - no decompression).
    let node_blob_mapping = build_node_blob_mapping(blob_meta, &host.invocation);
    drop(reservation);

    Ok(Stage1Output {
        total_slots: total_refs,
        id_bucket_counts,
        num_shard_workers: num_workers,
        format,
        node_blob_mapping,
    })
}

/// The up-front error when the allowance cannot hold even one shard
/// worker. It names what the allowance was derived from, and suggests a
/// `ulimit` only where raising the process limit is the remedy.
fn fd_allowance_too_low(allowance: &crate::process::FdAllowance, need: u64) -> String {
    use crate::process::{FdAdjustment, FdCount};
    let available = allowance.descriptors;
    let Some(probe) = allowance.probe else {
        return format!(
            "altw external: the host granted {available} file descriptors, \
             need >= {need} for even a single shard worker"
        );
    };
    let soft = probe.soft_limit;
    let assumed = matches!(probe.adjustment, Some(FdAdjustment::ProbeFailed));
    let limit = if assumed {
        format!("RLIMIT_NOFILE unreadable, assumed {soft}")
    } else {
        format!("RLIMIT_NOFILE = {soft}")
    };
    let estimate = if assumed {
        " (an estimate: the limit could not be read)"
    } else {
        ""
    };
    match probe.open {
        FdCount::Counted(open) => format!(
            "altw external: file descriptor limit too low ({limit}, {open} already \
             open, {available} available; need >= {need} free for even a single \
             shard worker). Raise with `ulimit -n {}`{estimate} (or higher) and retry.",
            open + need
        ),
        FdCount::Uncounted => format!(
            "altw external: file descriptor limit too low ({limit}, need >= {need} \
             for even a single shard worker). Raise with `ulimit -n {need}`{estimate} \
             (or higher) and retry."
        ),
        FdCount::Failed(errno) => format!(
            "altw external: counting the process's open file descriptors failed \
             ({}), so no descriptor budget can be granted ({limit})",
            std::io::Error::from_raw_os_error(errno)
        ),
        FdCount::Exhausted(errno) if errno == libc::ENFILE => format!(
            "altw external: no file descriptor free ({}): the system-wide file table \
             is full; raising {limit} will not help",
            std::io::Error::from_raw_os_error(errno)
        ),
        FdCount::Exhausted(errno) => format!(
            "altw external: no file descriptor free ({}): the process already holds \
             every descriptor {limit} allows; close descriptors or raise the limit",
            std::io::Error::from_raw_os_error(errno)
        ),
    }
}

#[cfg(test)]
mod descriptor_cache_tests {
    use super::{DescriptorCache, PassACounters, Relaxed};
    use std::io::{Read as _, Write as _};

    #[test]
    fn evicted_id_shard_reopens_for_append() {
        let dir = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            dir.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let first = scratch.file("first").expect("name");
        let second = scratch.file("second").expect("name");
        let counters = PassACounters::new();
        let mut cache = DescriptorCache(vec![None]);
        let (mut first_opened, mut second_opened) = (false, false);
        for (bucket, path, opened, bytes) in [
            (0, &first, &mut first_opened, b"one"),
            (1, &second, &mut second_opened, b"two"),
        ] {
            cache
                .file(bucket, path, opened, &counters)
                .expect("create")
                .write_all(bytes)
                .expect("write");
        }
        cache
            .file(0, &first, &mut first_opened, &counters)
            .expect("reopen")
            .write_all(b"end")
            .expect("append");
        let mut bytes = Vec::new();
        crate::scratch::open(&first)
            .expect("open")
            .read_to_end(&mut bytes)
            .expect("read");
        assert_eq!(bytes, b"oneend");
        assert_eq!(counters.id_shard_open_calls.load(Relaxed), 2);
        assert_eq!(counters.id_shard_reopen_calls.load(Relaxed), 1);
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod way_ordinal_tests {
    use super::way_blob_ordinal;

    /// Ordinals 0 to `u32::MAX` number exactly 2^32 way blobs; the next
    /// blob is an input limit, refused, never a wrapped ordinal.
    #[test]
    fn way_blob_ordinals_stop_at_the_u32_range() {
        assert_eq!(way_blob_ordinal(0).expect("first"), 0);
        let last = usize::try_from(u32::MAX).expect("64-bit");
        assert_eq!(way_blob_ordinal(last).expect("last"), u32::MAX);
        let err = way_blob_ordinal(last + 1).expect_err("one past");
        assert!(
            matches!(err.kind(), crate::ErrorKind::InvalidData { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("sparse index"), "{err}");
    }
}
