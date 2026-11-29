//! Stage 3: Slot reorder - emit per-blob coord_payloads via the integrated
//! pipeline (the flat coord_slots intermediate was retired 2026-04).

use super::super::Result;
use crate::error::Error;

use super::blob_bucket_index::{BlobBucketIntersection, classify_blobs_in_bucket};
use super::coord_payloads::{
    AbortOnDrop, ConcurrentBlobLocationRouter, PerWayRcs, StraddlerSide,
    encode_blob_payload_from_record,
};
use super::{COORD_SLOT_SIZE, RE_OFF_LAT, RE_OFF_LOCAL_SLOT_POS, RE_OFF_LON, RESOLVED_ENTRY_SIZE};

use super::stage2::SlotBucketManifest;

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
        open_ms => "s3_open_ms",
        read_ms => "s3_read_ms",
        scatter_ms => "s3_scatter_ms",
        buckets_loaded => "s3_buckets_loaded",
        bytes_read => "s3_bytes_read",
        scatter_stores => "s3_scatter_stores",
        max_worker_buf_bytes => "s3_max_worker_buf_bytes",
        /// Slot buckets advised out of the page cache; zero off Linux.
        fadvise_calls => "s3_fadvise_calls",
        /// Bytes of those buckets; zero off Linux.
        fadvise_bytes => "s3_fadvise_bytes",
        encode_ms => "s3_encode_ms",
        straddler_copy_ms => "s3_straddler_copy_ms",
        worker_tmp_bytes => "s3_worker_tmp_bytes",
        tmp_pwrite_ns => "s3_tmp_pwrite_ms" / 1_000_000,
        tmp_pwrite_calls => "s3_tmp_pwrite_calls",
    }
}

const SLOT_READ_BYTES: usize =
    crate::tunables::ALTW_STAGE3_SLOT_READ_BYTES / RESOLVED_ENTRY_SIZE * RESOLVED_ENTRY_SIZE;
const _: () = assert!(SLOT_READ_BYTES >= RESOLVED_ENTRY_SIZE);

struct ScatterStats {
    stores: u64,
    scatter_ns: u64,
}

/// Read the number of bytes committed by stage 2, scattering each complete
/// chunk before reading the next. The whole file is still held to the
/// manifest. A one-byte probe catches trailing data without allocating
/// from the file length. As before, scratch contents are trusted
/// (ADR-0018), and I/O and length errors precede invalid slot positions.
fn read_and_scatter_slot_bucket(
    file: &crate::scratch::ScratchFile,
    path: &crate::scratch::ScratchPath,
    bucket_idx: usize,
    expected_len: usize,
    read_buf: &mut Vec<u8>,
    scatter_buf: &mut [u8],
) -> Result<ScatterStats> {
    use std::io::Read;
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
    let mut read_len = 0;
    let mut scatter_ns = 0;
    let mut stores: Result<u64> = Ok(0);
    // loop-ends: a complete chunk advances read_len; early EOF or an I/O error returns
    while read_len < expected_len {
        let chunk_len = chunk_bytes.min(expected_len - read_len);
        let chunk = &mut read_buf[..chunk_len];
        let mut filled = 0;
        // loop-ends: each read advances filled or returns on EOF or error
        while filled < chunk_len {
            let n = read(&mut chunk[filled..])?;
            if n == 0 {
                return Err(wrong_length(read_len + filled, ""));
            }
            filled += n;
        }
        read_len += chunk_len;

        // Keep reading after an out-of-range position so the manifest guard
        // still decides first. No payload is published until both succeed.
        stores = stores.and_then(|prior| {
            let timer = crate::counters::Stopwatch::start();
            let next = scatter_bucket_entries(chunk, bucket_idx, scatter_buf)?;
            scatter_ns += timer.elapsed_ns();
            Ok(prior + next)
        });
    }
    if read(&mut [0])? != 0 {
        return Err(wrong_length(read_len, " or more"));
    }
    Ok(ScatterStats {
        stores: stores?,
        scatter_ns,
    })
}

#[hotpath::measure]
fn scatter_bucket_entries(
    data_buf: &[u8],
    bucket_idx: usize,
    scatter_buf: &mut [u8],
) -> crate::Result<u64> {
    if !data_buf.len().is_multiple_of(RESOLVED_ENTRY_SIZE) {
        return Err(Error::internal(format!(
            "slot bucket {bucket_idx} has {} trailing bytes (entry size {})",
            data_buf.len() % RESOLVED_ENTRY_SIZE,
            RESOLVED_ENTRY_SIZE,
        )));
    }

    let bucket_slots = scatter_buf.len() / COORD_SLOT_SIZE;
    let mut stores: u64 = 0;
    let (chunks, _rem) = data_buf.as_chunks::<RESOLVED_ENTRY_SIZE>();
    for chunk in chunks {
        let local_slot_pos = u32::from_le_bytes([
            chunk[RE_OFF_LOCAL_SLOT_POS],
            chunk[RE_OFF_LOCAL_SLOT_POS + 1],
            chunk[RE_OFF_LOCAL_SLOT_POS + 2],
            chunk[RE_OFF_LOCAL_SLOT_POS + 3],
        ]) as usize;
        if local_slot_pos >= bucket_slots {
            return Err(Error::internal(format!(
                "slot bucket {bucket_idx} local_pos {local_slot_pos} outside bucket slot span {bucket_slots}"
            )));
        }
        let offset = local_slot_pos * COORD_SLOT_SIZE;
        // Preserve the private ResolvedEntry latitude/pin encoding verbatim.
        // Zero-filled unwritten slots deliberately yield unpinned (0, 0)
        // orphan vertices. Presence/missing counts come from the stage-2
        // join, not a test of these bytes, so Null Island remains resolved.
        scatter_buf[offset..offset + 4].copy_from_slice(&chunk[RE_OFF_LAT..RE_OFF_LON]);
        scatter_buf[offset + 4..offset + 8]
            .copy_from_slice(&chunk[RE_OFF_LON..RESOLVED_ENTRY_SIZE]);
        stores += 1;
    }

    Ok(stores)
}

/// Scatters each slot bucket into a zero-filled buffer and emits the way
/// blobs it covers to the router. A bucket's entry count comes from the
/// stage 2 manifest: a zero-count bucket is not opened, and its slots stay
/// zero.
#[hotpath::measure]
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
    // 2-piece straddler invariant for small inputs. (See
    // `ResolvedEntry::slot_bucket` for the matching routing logic.)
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
                let mut encode_scratch: Vec<u8> = Vec::new();
                let mut tmp_byte_pos: u64 = 0;

                let tmp_file = router.worker_file(worker_id);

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

                    let (bucket_path, bucket_entries) = &buckets[bucket_idx];
                    if *bucket_entries == 0 {
                        // No resolved entries landed in this bucket, but blobs
                        // can still overlap its slot range (all-zero coords).
                        // Classify intersections and emit matching zero-coord
                        // bytes so the FullyContained and straddler paths stay
                        // consistent with what the per-blob coord slice looked
                        // like under the pre-integration coord_slots reader.
                        let result: crate::Result<()> = (|| {
                            let intersections = classify_blobs_in_bucket(
                                bucket_start, bucket_end,
                                ctx.way_slot_starts, total_slots,
                            ).map_err(|e| e.context(format!("classify bucket {bucket_idx}")))?;
                            let bucket_bytes = bucket_slots as usize * COORD_SLOT_SIZE;
                            scatter_buf.clear();
                            scatter_buf.resize(bucket_bytes, 0);
                            emit_integrated_intersections(
                                &intersections, &scatter_buf, bucket_start,
                                total_slots, ctx, &mut encode_scratch,
                                #[allow(clippy::cast_possible_truncation)]
                                { worker_id as u32 },
                                &mut tmp_byte_pos, tmp_file, c,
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
                        continue;
                    }

                    let result: crate::Result<()> = (|| {
                        let bucket_bytes = bucket_slots as usize * COORD_SLOT_SIZE;
                        scatter_buf.clear();
                        scatter_buf.resize(bucket_bytes, 0);

                        // At most one entry per slot, so a count above the
                        // span is a stage 2 bug; within it, the byte length
                        // is representable (`validate_slot_layout`).
                        let expected_len = (*bucket_entries <= bucket_slots)
                            .then(|| bucket_entries.checked_mul(RESOLVED_ENTRY_SIZE as u64))
                            .flatten()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or_else(|| Error::internal(format!(
                                "slot bucket {bucket_idx} manifest count {bucket_entries} \
                                 exceeds its {bucket_slots} slots"
                            )))?;
                        let t_open = crate::counters::Stopwatch::start();
                        let bucket_file =
                            crate::scratch::open(bucket_path).map_err(|e| {
                                Error::from(e).context(format!(
                                    "failed to open slot bucket {}",
                                    bucket_path.display()
                                ))
                            })?;
                        t_open.record_ms(&c.open_ms);
                        // Test-only: the stage 3 and 4 peak rendezvous,
                        // held with this bucket's file open.
                        #[cfg(pbfhogg_test_hooks)]
                        cancel.faults().on_altw_stage34_peak(
                            crate::test_hooks::FleetParty::Stage3Worker(worker_id),
                            || cancel.is_cancelled() || router.is_aborted(),
                        );

                        let t_read = crate::counters::Stopwatch::start();
                        let scatter = read_and_scatter_slot_bucket(
                            &bucket_file, bucket_path, bucket_idx, expected_len,
                            &mut read_buf, &mut scatter_buf,
                        )?;
                        if crate::fadvise::evict_scratch(&bucket_file, cancel) {
                            c.fadvise_calls.fetch_add(1, Relaxed);
                            c.fadvise_bytes.fetch_add(expected_len as u64, Relaxed);
                        }
                        let read_ns = t_read.elapsed_ns().saturating_sub(scatter.scatter_ns);
                        c.read_ms.fetch_add(read_ns / 1_000_000, Relaxed);
                        c.scatter_ms.fetch_add(scatter.scatter_ns / 1_000_000, Relaxed);
                        c.bytes_read.fetch_add(expected_len as u64, Relaxed);
                        c.scatter_stores.fetch_add(scatter.stores, Relaxed);
                        let worker_bytes = (read_buf.capacity() + scatter_buf.capacity()) as u64;
                        crate::counters::record_max(&c.max_worker_buf_bytes, worker_bytes);

                        c.buckets_loaded.fetch_add(1, Relaxed);

                        // Classify blobs in this bucket and encode/stage them
                        // into worker temp files + straddler staging.
                        let intersections = classify_blobs_in_bucket(
                            bucket_start, bucket_end,
                            ctx.way_slot_starts, total_slots,
                        ).map_err(|e| e.context(format!("classify bucket {bucket_idx}")))?;
                        emit_integrated_intersections(
                            &intersections, &scatter_buf, bucket_start,
                            total_slots, ctx, &mut encode_scratch,
                            #[allow(clippy::cast_possible_truncation)]
                            { worker_id as u32 },
                            &mut tmp_byte_pos, tmp_file, c,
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

/// Emit integrated intersections for one bucket. Fully-contained blobs
/// are encoded, pwritten to this worker's tmp file, and published to the
/// router as `BlobLocation::Worker`. Straddler halves are published via
/// `router.publish_straddler_half`; the worker that lands the second
/// half also encodes and transitions the slot to `Straddler`.
#[hotpath::measure]
#[allow(clippy::too_many_arguments, clippy::cast_possible_truncation)]
fn emit_integrated_intersections(
    intersections: &[BlobBucketIntersection],
    scatter_buf: &[u8],
    bucket_start: u64,
    total_slots: u64,
    ctx: &IntegratedInputs<'_>,
    encode_scratch: &mut Vec<u8>,
    worker_id: u32,
    tmp_byte_pos: &mut u64,
    tmp_file: &crate::scratch::ScratchFile,
    counters: &Stage3Counters,
) -> crate::Result<()> {
    use std::os::unix::fs::FileExt as _;
    use std::sync::atomic::Ordering::Relaxed;

    let bucket_bytes = scatter_buf.len();
    let router = ctx.router;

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
                #[allow(clippy::cast_possible_truncation)]
                let local_start = ((blob_start - bucket_start) as usize) * COORD_SLOT_SIZE;
                #[allow(clippy::cast_possible_truncation)]
                let local_end = ((blob_end - bucket_start) as usize) * COORD_SLOT_SIZE;
                let slice = &scatter_buf[local_start..local_end];

                let t_enc = crate::counters::Stopwatch::start();
                encode_scratch.clear();
                encode_blob_payload_from_record(
                    slice,
                    ctx.per_way_rcs.blob_record(blob_idx),
                    blob_idx,
                    ctx.inject_prepass,
                    encode_scratch,
                )
                .map_err(|e| e.context(format!("encode blob {blob_idx}")))?;
                t_enc.record_ms(&counters.encode_ms);

                let byte_offset = *tmp_byte_pos;
                let byte_length = encode_scratch.len() as u64;
                let t_pw = crate::counters::Stopwatch::start();
                tmp_file
                    .write_all_at(encode_scratch, byte_offset)
                    .map_err(|e| {
                        Error::from(e).context(format!(
                            "failed to write way blob {blob_idx}'s payload to {}",
                            router.worker_path(worker_id as usize).display()
                        ))
                    })?;
                t_pw.record_ns(&counters.tmp_pwrite_ns);
                counters.tmp_pwrite_calls.fetch_add(1, Relaxed);
                *tmp_byte_pos += byte_length;
                counters.worker_tmp_bytes.fetch_add(byte_length, Relaxed);
                // Publish immediately: the pwrite has durably landed the
                // bytes in the kernel page cache at [byte_offset, +byte_length),
                // so stage 4's pread via the router's worker_files[worker_id]
                // will see them.
                router
                    .publish_worker(blob_idx, worker_id, byte_offset, byte_length)
                    .map_err(|e| e.context(format!("publish blob {blob_idx}")))?;
            }
            BlobBucketIntersection::LeftHalf { blob_idx } => {
                let blob_idx = *blob_idx;
                let blob_start = ctx.way_slot_starts[blob_idx];
                #[allow(clippy::cast_possible_truncation)]
                let local_start = ((blob_start - bucket_start) as usize) * COORD_SLOT_SIZE;
                let slice = &scatter_buf[local_start..bucket_bytes];

                let t_copy = crate::counters::Stopwatch::start();
                let bytes = slice.to_vec();
                t_copy.record_ms(&counters.straddler_copy_ms);
                router
                    .publish_straddler_half(
                        blob_idx,
                        StraddlerSide::Left,
                        bytes,
                        ctx.per_way_rcs,
                        ctx.inject_prepass,
                        encode_scratch,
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
                #[allow(clippy::cast_possible_truncation)]
                let local_end = ((blob_end - bucket_start) as usize) * COORD_SLOT_SIZE;
                let slice = &scatter_buf[..local_end];

                let t_copy = crate::counters::Stopwatch::start();
                let bytes = slice.to_vec();
                t_copy.record_ms(&counters.straddler_copy_ms);
                router
                    .publish_straddler_half(
                        blob_idx,
                        StraddlerSide::Right,
                        bytes,
                        ctx.per_way_rcs,
                        ctx.inject_prepass,
                        encode_scratch,
                    )
                    .map_err(|e| e.context(format!("straddler right blob {blob_idx}")))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{IntegratedInputs, stage3_slot_reorder};
    use crate::commands::altw::external::coord_payloads::{
        ConcurrentBlobLocationRouter, PayloadFile, parse_per_way_refcount_sidecar_bytes,
    };
    use crate::commands::altw::external::stage2::SlotBucketManifest;
    use std::sync::Arc;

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
        let slot_buckets = SlotBucketManifest {
            buckets: vec![
                (scratch.file("slots-0").expect("name"), 0),
                (scratch.file("slots-1").expect("name"), 0),
            ],
        };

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
        let read = |expected: usize| {
            let file = crate::scratch::open(&path).expect("open bucket");
            super::read_and_scatter_slot_bucket(
                &file,
                &path,
                0,
                expected,
                &mut Vec::new(),
                &mut [0; 16],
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
        let count = SLOT_READ_BYTES / RESOLVED_ENTRY_SIZE + 3;
        let mut entries = Vec::with_capacity(count * RESOLVED_ENTRY_SIZE);
        let coordinates = |slot: u32| {
            let mut bytes = [0; COORD_SLOT_SIZE];
            bytes[..4].copy_from_slice(&slot.to_le_bytes());
            bytes[4..].copy_from_slice(&(!slot).to_le_bytes());
            bytes
        };
        let count_u32 = u32::try_from(count).expect("fixture fits in u32");
        for slot in (0..count_u32).rev() {
            entries.extend_from_slice(&slot.to_le_bytes());
            entries.extend_from_slice(&coordinates(slot));
        }
        std::fs::write(path.as_path(), &entries).expect("write bucket");
        let file = crate::scratch::open(&path).expect("open bucket");
        let mut read = Vec::new();
        let mut scatter = vec![0; count * COORD_SLOT_SIZE];
        let stats = super::read_and_scatter_slot_bucket(
            &file,
            &path,
            0,
            entries.len(),
            &mut read,
            &mut scatter,
        )
        .expect("scatter bucket");
        assert_eq!(stats.stores, count as u64);
        assert_eq!(read.capacity(), SLOT_READ_BYTES);
        let (slots, trailing) = scatter.as_chunks::<COORD_SLOT_SIZE>();
        assert!(trailing.is_empty());
        for (slot, coordinates_out) in (0..count_u32).zip(slots) {
            assert_eq!(*coordinates_out, coordinates(slot));
        }
    }
}
