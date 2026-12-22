//! Stage 3: Reorder and validate slot buckets, then publish whole-blob
//! coordinate slices or encoded fallback payloads.

use super::super::Result;
use crate::error::Error;

use super::blob_bucket_index::{BlobBucketIntersection, classify_blobs_in_bucket};
use super::coord_payloads::{
    AbortOnDrop, ConcurrentBlobLocationRouter, PerWayRcs, StraddlerSide,
    encode_blob_payload_from_record, validate_blob_slots,
};
use super::reply_frame::Format;
use super::stage2::{SlotBucket, SlotBucketManifest};
use super::{COORD_SLOT_SIZE, RESOLVED_ENTRY_SIZE};

/// Inputs needed for the integrated dual-emit path. In the streaming
/// design (Commit B of #2), stage 3 publishes directly to the
/// `ConcurrentBlobLocationRouter` instead of returning manifests; the
/// `worker_tmp_paths` and `straddler_slots` members of the pre-streaming
/// shape are gone - worker tmp files live as `Arc<File>` inside the
/// router, and straddler halves are staged by `router.publish_straddler_half`.
pub(super) struct IntegratedInputs<'a> {
    pub way_slot_starts: &'a [u64],
    pub per_way_rcs: &'a PerWayRcs,
    pub router: &'a ConcurrentBlobLocationRouter,
    pub inject_prepass: bool,
}

crate::counters::counter_set! {
    /// Stage 3 counters, shared by every slot-reorder worker; bumped per
    /// slot bucket or per way blob it emits, never per slot.
    struct Stage3Counters {
        open_ns => "s3_open_ns",
        read_ns => "s3_read_ns",
        scatter_ns => "s3_scatter_ns",
        buckets_loaded => "s3_buckets_loaded",
        bytes_read => "s3_bytes_read",
        scatter_stores => "s3_scatter_stores",
        max_worker_buf_bytes => "s3_max_worker_buf_bytes",
        /// Slot buckets advised out of the page cache; zero off Linux.
        fadvise_calls => "s3_fadvise_calls",
        /// Bytes of those buckets; zero off Linux.
        fadvise_bytes => "s3_fadvise_bytes",
        encode_ns => "s3_encode_ns",
        whole_blob_buckets => "s3_whole_blob_buckets",
        whole_blobs => "s3_whole_blobs",
        whole_blob_slot_bytes => "s3_whole_blob_slot_bytes",
        whole_blob_fallback_buckets => "s3_whole_blob_fallback_buckets",
        straddler_copy_ns => "s3_straddler_copy_ns",
        worker_tmp_bytes => "s3_worker_tmp_bytes",
        tmp_pwrite_ns => "s3_tmp_pwrite_ms" / 1_000_000,
        tmp_pwrite_calls => "s3_tmp_pwrite_calls",
    }
}

const SLOT_READ_BYTES: usize = crate::tunables::ALTW_STAGE3_SLOT_READ_BYTES;
const _: () = assert!(SLOT_READ_BYTES >= RESOLVED_ENTRY_SIZE);

struct ScatterStats {
    stores: u64,
    scatter_ns: u64,
}

/// Read the byte count committed by stage 2. Decode complete replies in
/// each chunk and carry only the unfinished suffix. A one-byte probe detects
/// trailing data. I/O and length errors precede decode and scatter errors.
fn read_and_scatter_slot_bucket(
    file: &crate::scratch::ScratchFile,
    bucket: &SlotBucket,
    bucket_idx: usize,
    format: Format,
    read_buf: &mut Vec<u8>,
    scatter_buf: &mut [u8],
    seen: &mut Vec<u64>,
) -> Result<ScatterStats> {
    use std::io::Read;
    let path = &bucket.path;
    let expected_len = usize::try_from(bucket.bytes)
        .map_err(|_| Error::internal("slot bucket byte count exceeds usize"))?;
    let mut reader = file;
    let mut read = |destination: &mut [u8]| {
        // loop-ends: retry only an interrupted read; every other result returns
        loop {
            match reader.read(destination) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                result => {
                    return result.map_err(|e| {
                        Error::from(e)
                            .context(format!("failed to read slot bucket {}", path.display()))
                    });
                }
            }
        }
    };
    let wrong_length = |actual, suffix| {
        Error::internal(format!(
            "slot bucket {} holds {actual}{suffix} bytes, but stage 2 wrote {expected_len}",
            path.display(),
        ))
    };

    let chunk_bytes = expected_len.min(SLOT_READ_BYTES);
    read_buf.reserve_exact(chunk_bytes.saturating_sub(read_buf.len()));
    read_buf.resize(chunk_bytes, 0);
    let (slots, _) = scatter_buf.as_chunks_mut::<COORD_SLOT_SIZE>();
    seen.clear();
    seen.resize(slots.len().div_ceil(u64::BITS as usize), 0);
    let mut read_len = 0;
    let mut scatter_ns = 0;
    let mut stores = 0;
    let mut pending: Result<usize> = Ok(0);
    // loop-ends: a complete chunk advances read_len; early EOF or an I/O error returns
    while read_len < expected_len {
        let carried = pending.as_ref().copied().unwrap_or(0);
        let chunk_len = chunk_bytes.min(expected_len - read_len + carried);
        let mut filled = carried;
        // loop-ends: each read advances filled or returns on EOF or error
        while filled < chunk_len {
            let n = read(&mut read_buf[filled..chunk_len])?;
            if n == 0 {
                return Err(wrong_length(read_len + filled - carried, ""));
            }
            filled += n;
        }
        read_len += chunk_len - carried;

        pending = pending.and_then(|_| {
            let timer = crate::counters::Stopwatch::start();
            let (tail, count) =
                scatter_bucket_entries(&read_buf[..chunk_len], bucket_idx, format, slots, seen)?;
            stores += count;
            if tail != 0 {
                read_buf.copy_within(chunk_len - tail..chunk_len, 0);
            }
            scatter_ns += timer.elapsed_ns();
            Ok(tail)
        });
    }
    if read(&mut [0])? != 0 {
        return Err(wrong_length(read_len, " or more"));
    }
    if pending? != 0 {
        return Err(Error::internal(format!(
            "slot bucket {} ends inside a reply",
            path.display(),
        )));
    }
    if stores != bucket.entries {
        return Err(Error::internal(format!(
            "slot bucket {} has {stores} replies, but stage 2 wrote {}",
            path.display(),
            bucket.entries,
        )));
    }
    Ok(ScatterStats { stores, scatter_ns })
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn scatter_bucket_entries(
    bytes: &[u8],
    bucket_idx: usize,
    format: Format,
    slots: &mut [[u8; COORD_SLOT_SIZE]],
    seen: &mut [u64],
) -> Result<(usize, u64)> {
    let bucket_slots = slots.len();
    let mut stores = 0;
    let tail = format.visit_prefix(bytes, |slot, coords| {
        let slot = slot as usize;
        let dest = slots.get_mut(slot).ok_or_else(|| {
            Error::internal(format!(
                "slot bucket {bucket_idx} local_pos {slot} outside bucket slot span {bucket_slots}"
            ))
        })?;
        // Presence is independent of coordinates, including a real (0, 0).
        let word = &mut seen[slot / u64::BITS as usize];
        let bit = 1u64 << (slot % u64::BITS as usize);
        if *word & bit != 0 {
            return Err(Error::internal(format!(
                "slot bucket {bucket_idx} repeats local_pos {slot}"
            )));
        }
        *word |= bit;
        *dest = *coords;
        stores += 1;
        Ok(())
    })?;
    Ok((tail.len(), stores))
}

/// Scatters each slot bucket into a zero-filled buffer and emits the way
/// blobs it covers to the router. A bucket's entry count comes from the
/// stage 2 manifest: a zero-count bucket is not opened, and its slots stay
/// zero.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
pub(super) fn stage3_slot_reorder(
    slot_buckets: &SlotBucketManifest,
    total_slots: u64,
    integrated: &IntegratedInputs<'_>,
    num_workers: usize,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    // Floor division: every bucket is `range_size` slots wide except
    // the LAST, which extends to `total_slots` and may be wider. This
    // keeps the smallest-bucket-width = range_size, which the caller
    // sized so that range_size >= max_blob_slots - preserving the
    // 2-piece straddler invariant for small inputs. See `super::slot_bucket`
    // for stage 2's matching routing logic.
    let format = slot_buckets.format;
    let buckets = slot_buckets.buckets.as_slice();
    let slot_bucket_count = buckets.len();
    let range_size = total_slots / slot_bucket_count as u64;

    // `num_workers` is sized by the caller, which opens exactly that many
    // router worker files; `router.worker_file(worker_id)` relies on it.
    //
    // A hand-built claim-counter pool, deliberately not on
    // `crate::ordered_pool`: workers claim slot buckets with one
    // `fetch_add`, each bound for the run to its own router worker file, and
    // stage 4 consumes the router concurrently. Two error stores serve two
    // recipients: `s3_error` keeps this stage's cause for its caller, however
    // the handles join, and the router's abort error (raised here, and by
    // `AbortOnDrop` on a panic) wakes stage 4's readiness waits. A stage 4
    // failure aborts the router and stops these workers without becoming a
    // stage 3 error, and `external_join_in` prefers a stage 3 error when both
    // fail; so "first error" means first recorded, not lowest bucket, and the
    // two stores can name different concurrent causes. Work in flight
    // finishes after another worker fails.
    //
    // No `*_wait_ns` stall counter: nothing here blocks on another thread.
    // The claim is a `fetch_add`, the bucket reads and payload `pwrite`s go to
    // per-bucket and per-worker files, and the first-error slot is locked once
    // per bucket, held for a load. Publishing to the router takes its locks
    // (a per-blob slot, the straddler map, its stats and notify gate) only
    // around a store, a counter bump or a `notify_all`, never across I/O or
    // encoding. The blocking side of the router is stage 4's readiness wait,
    // recorded on stage 4's side (`s4_readiness_wait_ns` for genuine parks,
    // the older ungated `s4_readiness_wait_ms`).
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let counters = Stage3Counters::new();
    let s3_error: std::sync::Mutex<Option<Error>> = std::sync::Mutex::new(None);

    let next_ref = &next_idx;
    let c = &counters;
    let err_ref = &s3_error;

    let ctx = integrated;
    let router = ctx.router;

    crate::threads::scope(cancel, |scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for worker_id in 0..num_workers {
            // A refused spawn is this stage's failure, recorded and broadcast
            // before the workers already born are joined: they stop at their
            // next claim, and stage 4's readiness waits see the abort. Each
            // worker's own guard below exists only once it runs, so creation
            // is owned here (and any other unwind by the stage 3 parent's
            // guard in `external_join_in`).
            #[cfg(pbfhogg_test_hooks)]
            let allowed = cancel.faults().on_altw_stage3_spawn(worker_id);
            #[cfg(not(pbfhogg_test_hooks))]
            let allowed: std::io::Result<()> = Ok(());
            let spawned = allowed.and_then(|()| scope.spawn(move || -> crate::Result<()> {
                use std::sync::atomic::Ordering::Relaxed;

                // Panic-safety: if this closure unwinds before `disarm`,
                // the Drop impl calls `router.abort(...)`, waking every
                // stage-4 wait_ready caller. Without this, a panicking
                // worker would leave stage 4 blocked indefinitely.
                let abort_guard = AbortOnDrop::new(router, "stage 3 worker");

                let mut read_buf: Vec<u8> = Vec::new();
                let mut scatter_buf: Vec<u8> = Vec::new();
                let mut seen = Vec::new();
                let mut payloads = PayloadWriter {
                    worker_id,
                    file: router.worker_file(worker_id),
                    byte_pos: 0,
                    encode_scratch: Vec::new(),
                };

                // loop-ends: claims one bucket per pass by fetch_add; ends when
                // the buckets run out, on abort or on a peer's error; the only
                // wait is a test hook's bounded hold, released by router abort
                loop {
                    // The first-error mutex is locked once per bucket claim.
                    if router.is_aborted()
                        || err_ref
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_some()
                    {
                        break;
                    }
                    let bucket_idx = next_ref.fetch_add(1, Relaxed);
                    if bucket_idx >= slot_bucket_count { break; }

                    // Cancellation, once per bucket, leaves through the same
                    // path as a bucket failure: record the cause first, then
                    // abort the router (waking stage 4's `wait_ready`).
                    // There is no check inside a bucket: after the token
                    // trips each worker finishes the bucket in hand, so the
                    // stop latency is that bucket's work, which depends on
                    // its population (buckets can be skewed, and there may
                    // be fewer than 256). A check inside would be per element
                    // in the hot loop; if a stop proves too slow, split the
                    // bucket and check per chunk, with a matched A/B.
                    if let Err(e) = cancel.check() {
                        err_ref
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get_or_insert_with(|| e.clone());
                        router.abort(e.clone());
                        abort_guard.disarm();
                        return Err(e);
                    }

                    // Test-only: hold this bucket, before any of its work,
                    // until stage 4 aborts the router (bounded).
                    #[cfg(pbfhogg_test_hooks)]
                    cancel
                        .faults()
                        .on_altw_stage3_bucket(bucket_idx, || router.is_aborted());

                    // Test-only: the fault plan's
                    // `altw_stage3_panic_at_bucket`. Simulates a mid-phase
                    // stage 3 worker crash. The surrounding `AbortOnDrop`
                    // guard calls `router.abort(...)` on unwind, waking
                    // stage 4 waiters; dropping the run's `RunScratch`
                    // removes the scratch directory. Release builds compile this out
                    // entirely.
                    #[cfg(pbfhogg_test_hooks)]
                    if cancel.faults().altw_stage3_panic_at_bucket.load(Relaxed) == bucket_idx {
                        panic!(
                            "test-hooks: altw stage 3 worker {worker_id} panicking at bucket {bucket_idx}"
                        );
                    }

                    let bucket_start = bucket_idx as u64 * range_size;
                    let bucket_end = if bucket_idx == slot_bucket_count - 1 {
                        total_slots
                    } else {
                        ((bucket_idx as u64 + 1) * range_size).min(total_slots)
                    };
                    // `validate_slot_layout` checked before stage 2 that the
                    // widest bucket's slot count, times `COORD_SLOT_SIZE` (the
                    // scatter buffer) and times `RESOLVED_ENTRY_SIZE` (at most
                    // one entry per slot, the manifest's bucket file length), are
                    // representable byte lengths, so the `usize` casts below
                    // and the local-slot offsets cannot wrap.
                    let bucket_slots = bucket_end - bucket_start;

                    let bucket = &buckets[bucket_idx];
                    let bucket_path = &bucket.path;
                    let result: crate::Result<()> = (|| {
                        let bucket_bytes = bucket_slots as usize * COORD_SLOT_SIZE;
                        if bucket.entries > bucket_slots {
                            return Err(Error::internal(format!(
                                "slot bucket {bucket_idx} manifest count {} exceeds its {bucket_slots} slots",
                                bucket.entries,
                            )));
                        }
                        let fixed_bytes = bucket.entries * RESOLVED_ENTRY_SIZE as u64;
                        if bucket.bytes > fixed_bytes
                            || (format == Format::Fixed && bucket.bytes != fixed_bytes)
                            || (bucket.entries != 0 && bucket.bytes == 0)
                        {
                            return Err(Error::internal(format!(
                                "slot bucket {bucket_idx} manifest has {} bytes for {} replies",
                                bucket.bytes, bucket.entries,
                            )));
                        }
                        if bucket.entries != 0 {
                            scatter_buf.clear();
                            scatter_buf.resize(bucket_bytes, 0);
                            let t_open = crate::counters::Stopwatch::start();
                            let bucket_file =
                                crate::scratch::open(bucket_path).map_err(|e| {
                                    Error::from(e).context(format!(
                                        "failed to open slot bucket {}",
                                        bucket_path.display()
                                    ))
                                })?;
                            t_open.record_ns(&c.open_ns);
                            // Test-only: the stage 3 and 4 peak rendezvous,
                            // held with this bucket's file open.
                            #[cfg(pbfhogg_test_hooks)]
                            cancel.faults().on_altw_stage34_peak(
                                crate::test_hooks::FleetParty::Stage3Worker(worker_id),
                                || cancel.is_cancelled() || router.is_aborted(),
                            );

                            let t_read = crate::counters::Stopwatch::start();
                            let scatter = read_and_scatter_slot_bucket(
                                &bucket_file, bucket, bucket_idx, format,
                                &mut read_buf, &mut scatter_buf, &mut seen,
                            )?;
                            if crate::fadvise::evict_scratch(&bucket_file, cancel) {
                                c.fadvise_calls.fetch_add(1, Relaxed);
                                c.fadvise_bytes.fetch_add(bucket.bytes, Relaxed);
                            }
                            let read_ns = t_read.elapsed_ns().saturating_sub(scatter.scatter_ns);
                            c.read_ns.fetch_add(read_ns, Relaxed);
                            c.scatter_ns.fetch_add(scatter.scatter_ns, Relaxed);
                            c.bytes_read.fetch_add(bucket.bytes, Relaxed);
                            c.scatter_stores.fetch_add(scatter.stores, Relaxed);
                            let worker_bytes = (read_buf.capacity() + scatter_buf.capacity()
                                + seen.capacity() * size_of::<u64>()) as u64;
                            crate::counters::record_max(&c.max_worker_buf_bytes, worker_bytes);

                            c.buckets_loaded.fetch_add(1, Relaxed);
                        }

                        // No coordinates become visible before the manifest
                        // and local slot positions have both been checked.
                        let intersections = classify_blobs_in_bucket(
                            bucket_start, bucket_end,
                            ctx.way_slot_starts, total_slots,
                        ).map_err(|e| e.context(format!("classify bucket {bucket_idx}")))?;
                        if bucket.entries == 0 {
                            // An empty bucket has unwritten (zero) slots and
                            // no file to open, but may still contain way blobs.
                            scatter_buf.clear();
                            scatter_buf.resize(bucket_bytes, 0);
                        }
                        emit_integrated_intersections(
                            &intersections, &mut scatter_buf, bucket_start,
                            total_slots, ctx, &mut payloads, c,
                        )?;

                        Ok(())
                    })();

                    if let Err(e) = result {
                        err_ref
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get_or_insert_with(|| e.clone());
                        router.abort(e.clone().context(format!("stage 3 worker {worker_id} error")));
                        abort_guard.disarm();
                        return Err(e);
                    }
                }

                abort_guard.disarm();
                Ok(())
            }));
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(e) => {
                    let e = Error::from(e).context(format!("spawn stage 3 worker {worker_id}"));
                    err_ref
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get_or_insert_with(|| e.clone());
                    router.abort(e);
                    break;
                }
            }
        }

        // Propagate first worker error or panic. No manifests to collect -
        // each worker published directly to the router.
        let mut first_err: Option<Error> = None;
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(payload) => {
                    // A later panic behind an earlier failure is still
                    // disposed of under the payload policy, never dropped.
                    if first_err.is_none() {
                        first_err = Some(crate::error::panic_error("worker thread", payload));
                    } else {
                        crate::error::discard_panic(payload);
                    }
                }
            }
        }
        // Only fills an empty slot: a cause a worker recorded before it woke
        // its peers outranks whatever the join loop meets first in handle
        // order (a panic is the one cause no worker records itself).
        if let Some(e) = first_err {
            s3_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert(e);
        }
    });

    if let Some(e) = s3_error.into_inner().unwrap_or(None) {
        return Err(e);
    }

    counters.emit_all(cancel);

    Ok(())
}

struct PayloadWriter<'a> {
    worker_id: usize,
    file: &'a crate::scratch::ScratchFile,
    byte_pos: u64,
    encode_scratch: Vec<u8>,
}

// A packed per-way handoff would add 279 MB on Germany at 499b7f53
// on bygg, against a 3% ceiling for removing the entire rebuild. Keep
// the interleaved encoding for fallback and straddlers. Whole blobs
// with memory admission already bypass this scratch.
impl PayloadWriter<'_> {
    fn write_blob(
        &mut self,
        blob_idx: usize,
        slots: &[u8],
        record: &[u8],
        ctx: &IntegratedInputs<'_>,
        counters: &Stage3Counters,
    ) -> Result<()> {
        use std::os::unix::fs::FileExt as _;
        use std::sync::atomic::Ordering::Relaxed;

        let t_enc = crate::counters::Stopwatch::start();
        self.encode_scratch.clear();
        encode_blob_payload_from_record(
            slots,
            record,
            blob_idx,
            ctx.inject_prepass,
            &mut self.encode_scratch,
        )
        .map_err(|e| e.context(format!("encode blob {blob_idx}")))?;
        t_enc.record_ns(&counters.encode_ns);

        let byte_offset = self.byte_pos;
        let byte_length = self.encode_scratch.len() as u64;
        let t_pw = crate::counters::Stopwatch::start();
        self.file
            .write_all_at(&self.encode_scratch, byte_offset)
            .map_err(|e| {
                Error::from(e).context(format!(
                    "failed to write way blob {blob_idx}'s payload to {}",
                    ctx.router.worker_path(self.worker_id).display()
                ))
            })?;
        t_pw.record_ns(&counters.tmp_pwrite_ns);
        counters.tmp_pwrite_calls.fetch_add(1, Relaxed);
        self.byte_pos += byte_length;
        counters.worker_tmp_bytes.fetch_add(byte_length, Relaxed);
        // The reader uses the same file after the successful positional write.
        ctx.router
            .publish_worker(blob_idx, self.worker_id, byte_offset, byte_length)
            .map_err(|e| e.context(format!("publish blob {blob_idx}")))
    }
}

/// Transfer the validated scatter allocation when the whole-blob budget
/// has room. Each wholly contained blob gets a slice of it. When admission
/// fails, encode those blobs into the worker file; straddlers always use
/// the existing two-half handoff.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::cast_possible_truncation)]
fn emit_integrated_intersections(
    intersections: &[BlobBucketIntersection],
    scatter: &mut Vec<u8>,
    bucket_start: u64,
    total_slots: u64,
    ctx: &IntegratedInputs<'_>,
    payloads: &mut PayloadWriter<'_>,
    counters: &Stage3Counters,
) -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;

    let router = ctx.router;
    let bucket = if intersections
        .iter()
        .any(|i| matches!(i, BlobBucketIntersection::FullyContained { .. }))
    {
        let bucket = router.try_retain_bucket(scatter);
        if bucket.is_some() {
            counters.whole_blob_buckets.fetch_add(1, Relaxed);
        } else {
            counters.whole_blob_fallback_buckets.fetch_add(1, Relaxed);
        }
        bucket
    } else {
        None
    };
    let scatter_buf = bucket.as_ref().map_or(scatter.as_slice(), |b| b.bytes());
    let bucket_bytes = scatter_buf.len();

    for intersection in intersections {
        match intersection {
            BlobBucketIntersection::FullyContained { blob_idx } => {
                let blob_idx = *blob_idx;
                let blob_start = ctx.way_slot_starts[blob_idx];
                let blob_end = ctx
                    .way_slot_starts
                    .get(blob_idx + 1)
                    .copied()
                    .unwrap_or(total_slots);
                let local_start = ((blob_start - bucket_start) as usize) * COORD_SLOT_SIZE;
                let local_end = ((blob_end - bucket_start) as usize) * COORD_SLOT_SIZE;
                let record = ctx.per_way_rcs.blob_record(blob_idx);
                if let Some(bucket) = &bucket {
                    let len = local_end - local_start;
                    validate_blob_slots(len, record, blob_idx)
                        .map_err(|e| e.context(format!("encode blob {blob_idx}")))?;
                    router
                        .publish_slots(blob_idx, bucket, local_start..local_end)
                        .map_err(|e| e.context(format!("publish blob {blob_idx}")))?;
                    counters.whole_blobs.fetch_add(1, Relaxed);
                    counters
                        .whole_blob_slot_bytes
                        .fetch_add(len as u64, Relaxed);
                    continue;
                }
                payloads.write_blob(
                    blob_idx,
                    &scatter_buf[local_start..local_end],
                    record,
                    ctx,
                    counters,
                )?;
            }
            BlobBucketIntersection::LeftHalf { blob_idx } => {
                let blob_idx = *blob_idx;
                let blob_start = ctx.way_slot_starts[blob_idx];
                let local_start = ((blob_start - bucket_start) as usize) * COORD_SLOT_SIZE;
                let slice = &scatter_buf[local_start..bucket_bytes];

                let t_copy = crate::counters::Stopwatch::start();
                let bytes = slice.to_vec();
                t_copy.record_ns(&counters.straddler_copy_ns);
                router
                    .publish_straddler_half(
                        blob_idx,
                        StraddlerSide::Left,
                        bytes,
                        ctx.per_way_rcs,
                        ctx.inject_prepass,
                        &mut payloads.encode_scratch,
                    )
                    .map_err(|e| e.context(format!("straddler left blob {blob_idx}")))?;
            }
            BlobBucketIntersection::RightHalf { blob_idx } => {
                let blob_idx = *blob_idx;
                let blob_end = ctx
                    .way_slot_starts
                    .get(blob_idx + 1)
                    .copied()
                    .unwrap_or(total_slots);
                let local_end = ((blob_end - bucket_start) as usize) * COORD_SLOT_SIZE;
                let slice = &scatter_buf[..local_end];

                let t_copy = crate::counters::Stopwatch::start();
                let bytes = slice.to_vec();
                t_copy.record_ns(&counters.straddler_copy_ns);
                router
                    .publish_straddler_half(
                        blob_idx,
                        StraddlerSide::Right,
                        bytes,
                        ctx.per_way_rcs,
                        ctx.inject_prepass,
                        &mut payloads.encode_scratch,
                    )
                    .map_err(|e| e.context(format!("straddler right blob {blob_idx}")))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Format, SlotBucket, SlotBucketManifest};
    use super::{IntegratedInputs, stage3_slot_reorder};
    use crate::commands::altw::external::coord_payloads::{
        ConcurrentBlobLocationRouter, LoadedCoords, PayloadFile,
        parse_per_way_refcount_sidecar_bytes,
    };
    use std::sync::Arc;

    fn empty_manifest(scratch: &crate::scratch::RunScratch) -> SlotBucketManifest {
        SlotBucketManifest {
            format: Format::Fixed,
            buckets: (0..2)
                .map(|i| SlotBucket {
                    path: scratch.file(&format!("slots-{i}")).expect("name"),
                    entries: 0,
                    bytes: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn whole_blobs_share_one_bucket_charge_and_fall_back_when_full() {
        let temp = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            temp.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let worker_path = scratch.file("payloads-W0").expect("name");
        let worker_file =
            Arc::new(crate::scratch::create_read_write(&worker_path, false).expect("worker file"));
        let worker = PayloadFile {
            file: Arc::clone(&worker_file),
            path: worker_path,
        };
        let call = crate::host::Call::detached();
        let per_way_rcs =
            parse_per_way_refcount_sidecar_bytes(&[1, 2, 1, 0, 1, 2, 1, 4, 1, 2, 1, 2], 6)
                .expect("sidecar");
        let router = ConcurrentBlobLocationRouter::new(&per_way_rcs, vec![worker], 48, &call)
            .expect("router");
        let integrated = IntegratedInputs {
            way_slot_starts: &[0, 2, 2, 4, 8, 10],
            per_way_rcs: &per_way_rcs,
            router: &router,
            inject_prepass: false,
        };
        let slot_buckets = empty_manifest(&scratch);
        stage3_slot_reorder(&slot_buckets, 12, &integrated, 1, &call).expect("produce");
        router.mark_producer_done();
        assert_eq!(router.peak_slot_bytes(), 48);
        assert_eq!(worker_file.metadata().expect("payload file").len(), 8);

        let mut payload = Vec::new();
        let whole = |idx, buf: &mut Vec<u8>| {
            let LoadedCoords::Slots(slots) = router.load_blob_coords(idx, buf).expect("whole")
            else {
                panic!("blob {idx} should have retained slots");
            };
            assert_eq!(slots.bytes(), &[0; 16]);
            slots
        };
        let mut reserve = vec![0; 8];
        let first = whole(0, &mut payload);
        drop(first);
        assert!(router.try_retain_bucket(&mut reserve).is_none());

        for (idx, file_bytes, payload_len) in [(1, 0, 0), (3, 0, 8), (4, 4, 4), (5, 4, 4)] {
            let LoadedCoords::Encoded { file_bytes: actual } =
                router.load_blob_coords(idx, &mut payload).expect("encoded")
            else {
                panic!("blob {idx} should use the encoded route");
            };
            assert_eq!(actual, file_bytes);
            assert_eq!(payload, vec![0; payload_len]);
        }
        let last = whole(2, &mut payload);
        assert!(router.try_retain_bucket(&mut reserve).is_none());
        drop(last);
        assert!(router.try_retain_bucket(&mut reserve).is_some());
        assert!(router.try_retain_bucket(&mut vec![0; 49]).is_none());
    }

    #[test]
    fn empty_bucket_error_aborts_router_with_the_actual_error() {
        let per_way_rcs = parse_per_way_refcount_sidecar_bytes(&[1, 1], 1).expect("sidecar");
        let temp = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            temp.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let worker_path = scratch.file("payloads-W0").expect("name");
        let worker = PayloadFile {
            file: Arc::new(
                crate::scratch::create_read_write(&worker_path, false).expect("worker file"),
            ),
            path: worker_path,
        };
        let router = ConcurrentBlobLocationRouter::new(
            &per_way_rcs,
            vec![worker],
            0,
            &crate::host::Call::detached(),
        )
        .expect("router");
        let way_slot_starts = [0];
        let integrated = IntegratedInputs {
            way_slot_starts: &way_slot_starts,
            per_way_rcs: &per_way_rcs,
            router: &router,
            inject_prepass: false,
        };
        // Named but never created: a zero-count bucket must not be opened.
        let slot_buckets = empty_manifest(&scratch);

        let err = stage3_slot_reorder(
            &slot_buckets,
            100,
            &integrated,
            1,
            &crate::host::Call::detached(),
        )
        .expect_err("oversized blob must fail classification");
        assert!(err.to_string().contains("blob 0 slot range"));

        let router_err = router.wait_ready(0).expect_err("router must be aborted");
        assert!(router_err.to_string().contains("stage 3 worker 0 error"));
        assert!(router_err.to_string().contains("blob 0 slot range"));
        assert!(!router_err.to_string().contains("panicked"));
    }

    /// A slot bucket is held to the length stage 2 committed: a file
    /// shorter or longer than the manifest says is refused, not read as
    /// fewer or more entries.
    #[test]
    fn slot_bucket_read_is_held_to_the_manifest_length() {
        let temp = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            temp.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let path = scratch.file("slots-0").expect("name");
        // Invalid local slot positions must not outrank a wrong file length.
        std::fs::write(path.as_path(), [7u8; 24]).expect("write bucket");
        let read = |expected: u64| {
            let file = crate::scratch::open(&path).expect("open bucket");
            let bucket = SlotBucket {
                path: path.clone(),
                entries: expected / 12,
                bytes: expected,
            };
            super::read_and_scatter_slot_bucket(
                &file,
                &bucket,
                0,
                Format::Fixed,
                &mut Vec::new(),
                &mut [0; 16],
                &mut Vec::new(),
            )
            .map(|stats| stats.stores)
        };

        let bad_slot = read(24).expect_err("an out-of-bounds slot must be refused");
        assert!(
            bad_slot.to_string().contains("outside bucket slot span"),
            "{bad_slot}"
        );
        let short = read(36).expect_err("a short file must be refused");
        assert!(
            short
                .to_string()
                .contains("holds 24 bytes, but stage 2 wrote 36"),
            "{short}"
        );
        let long = read(12).expect_err("a long file must be refused");
        assert!(
            long.to_string().contains("holds 12 or more bytes"),
            "{long}"
        );
    }
    #[test]
    fn slot_bucket_scatter_crosses_chunks_with_bounded_scratch() {
        use super::{COORD_SLOT_SIZE, RESOLVED_ENTRY_SIZE, SLOT_READ_BYTES};
        let temp = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            temp.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let path = scratch.file("slots-0").expect("name");
        use super::super::reply_frame::Buffer;

        let count = SLOT_READ_BYTES / 9 + 3;
        let count_u32 = u32::try_from(count).expect("fixture fits in u32");
        for format in [Format::Fixed, Format::Delta] {
            let mut replies = Buffer::default();
            for slot in 0..count_u32 {
                let lat = i32::try_from(slot).expect("latitude");
                replies.push(format, slot, lat, !lat);
            }
            replies.seal();
            assert!(replies.bytes.len() > SLOT_READ_BYTES);
            assert!(replies.bytes.len() <= count * RESOLVED_ENTRY_SIZE);
            std::fs::write(path.as_path(), &replies.bytes).expect("write bucket");
            let file = crate::scratch::open(&path).expect("open bucket");
            let bucket = SlotBucket {
                path: path.clone(),
                entries: replies.entries,
                bytes: replies.bytes.len() as u64,
            };
            let mut read = Vec::new();
            let mut scatter = vec![0; count * COORD_SLOT_SIZE];
            let stats = super::read_and_scatter_slot_bucket(
                &file,
                &bucket,
                0,
                format,
                &mut read,
                &mut scatter,
                &mut Vec::new(),
            )
            .expect("scatter bucket");
            assert_eq!(stats.stores, count as u64);
            assert_eq!(read.capacity(), SLOT_READ_BYTES);
            let (slots, trailing) = scatter.as_chunks::<COORD_SLOT_SIZE>();
            assert!(trailing.is_empty());
            for (slot, coords) in (0..count_u32).zip(slots) {
                assert_eq!(
                    coords,
                    [slot.to_le_bytes(), (!slot).to_le_bytes()].as_flattened()
                );
            }
        }
    }

    #[test]
    fn framed_slot_bucket_checks_duplicates_and_logical_count() {
        use super::super::reply_frame::Buffer;

        let temp = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            temp.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let path = scratch.file("slots-0").expect("name");
        let mut replies = Buffer::default();
        replies.push(Format::Delta, 0, 0, 0);
        replies.push(Format::Delta, 1, -1, 2);
        replies.seal();
        let read = |entries, bytes: &[u8]| {
            std::fs::write(path.as_path(), bytes).expect("write bucket");
            let bucket = SlotBucket {
                path: path.clone(),
                entries,
                bytes: bytes.len() as u64,
            };
            let file = crate::scratch::open(&path).expect("open bucket");
            let mut scatter = [0; 24];
            super::read_and_scatter_slot_bucket(
                &file,
                &bucket,
                0,
                Format::Delta,
                &mut Vec::new(),
                &mut scatter,
                &mut Vec::new(),
            )
            .map(|stats| stats.stores)
        };
        assert_eq!(read(2, replies.bytes.as_slice()).expect("two replies"), 2);
        let err = read(3, replies.bytes.as_slice()).expect_err("wrong count");
        assert!(
            err.to_string()
                .contains("has 2 replies, but stage 2 wrote 3")
        );
        let err = read(2, &replies.bytes[..replies.bytes.len() - 1]).expect_err("partial frame");
        assert!(err.to_string().contains("ends inside a reply"));
        replies.push(Format::Delta, 0, 7, 8);
        let err = read(3, replies.bytes.as_slice()).expect_err("duplicate Null Island slot");
        assert!(err.to_string().contains("repeats local_pos 0"));
    }
}
