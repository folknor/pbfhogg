//! Stage 3 to stage 4 coordinate handoff.
//!
//! A wholly contained way blob can take a byte range in its validated
//! scatter allocation. The fallback payload is one contiguous sequence per
//! blob, in a worker scratch file or in memory for a straddler. Each way
//! contributes interleaved zigzag latitude and longitude deltas, reset to
//! zero at the start of the way. In prepass mode a way's deltas are followed
//! by a bitmap with one pin bit per ref. The per-way refcount sidecar gives
//! both routes their way boundaries.

use super::super::Result;
use super::COORD_SLOT_SIZE;
use crate::error::Error;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

// ---------------------------------------------------------------------------
// Integrated path types
// ---------------------------------------------------------------------------

/// Coordinates of one way blob published by stage 3. `Slots` borrows a
/// range in a validated scatter allocation; `Worker` points into a
/// worker file and `Straddler` holds encoded bytes in RAM.
/// `Empty` is pre-populated at router construction for zero-ref blobs
/// so stage 4 never waits on a slot that will never be published.
enum BlobLocation {
    Slots(BlobSlots),
    Worker {
        worker_id: usize,
        byte_offset: u64,
        byte_length: u64,
    },
    Straddler {
        bytes: Vec<u8>,
    },
    Empty,
    Consumed,
}

pub(super) struct BlobSlots {
    bucket: Arc<ScatteredBucket>,
    range: Range<usize>,
}

impl BlobSlots {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.bucket.bytes[self.range.clone()]
    }
}

pub(super) enum LoadedCoords {
    Slots(BlobSlots),
    Encoded { file_bytes: usize },
}

struct SlotBudget {
    limit: usize,
    live: AtomicUsize,
    peak: AtomicUsize,
}

/// Published blobs share this allocation and its charge. It can outlive
/// the stage 3 worker and stays charged until the last slice is dropped.
pub(super) struct ScatteredBucket {
    bytes: Vec<u8>,
    budget: Arc<SlotBudget>,
}

impl ScatteredBucket {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for ScatteredBucket {
    fn drop(&mut self) {
        let capacity = self.bytes.capacity();
        drop(std::mem::take(&mut self.bytes));
        self.budget.live.fetch_sub(capacity, Relaxed);
    }
}

// ====================================================================
// ConcurrentBlobLocationRouter
// ====================================================================
//
// Stage 3 publishes per-blob entries as it produces them; stage 4 workers
// call `wait_ready(blob_idx)` before preading the input PBF way blob, so a
// stalled decode thread never holds a decompressed block + StringTable
// resident while waiting.
//
// Three terminal states: populated (serve), aborted (return recorded
// error), producer_done with empty slot (return deterministic missing-
// publication error so a consumer cannot wait forever for a missing entry).

/// Side of a straddler this worker is contributing.
#[derive(Clone, Copy, Debug)]
pub(super) enum StraddlerSide {
    Left,
    Right,
}

/// In-flight straddler state (only populated for the few hundred way blobs
/// that actually straddle a slot-bucket boundary).
enum StraddlerPartial {
    Left(Vec<u8>),
    Right(Vec<u8>),
}

/// One stage 3 worker's payload file: a live scratch store, written by its
/// stage 3 worker and read by stage 4 at once, so it stays the
/// [`ScratchFile`](crate::scratch::ScratchFile) it was created as rather
/// than being reopened. The path names it in a failed read or write.
pub(super) struct PayloadFile {
    pub(super) file: std::sync::Arc<crate::scratch::ScratchFile>,
    pub(super) path: crate::scratch::ScratchPath,
}

/// Blob-ordered concurrent router. Stage 3 producers publish; stage 4
/// consumers wait.
pub(super) struct ConcurrentBlobLocationRouter {
    /// Each stage-3 worker's payload file.
    worker_files: Vec<PayloadFile>,
    slots: Vec<std::sync::Mutex<Option<BlobLocation>>>,
    slot_budget: Arc<SlotBudget>,
    // Partial-straddler staging. Only way-blob indices that actually
    // straddle a slot-bucket boundary appear in this map (a few hundred
    // at planet scale). A single global Mutex is fine: publish count is
    // O(straddlers) not O(way_blobs), so lock contention is negligible
    // compared to the earlier per-blob-Mutex Vec sized for all way blobs
    // (~3 MB committed at planet for <1% live entries).
    straddler_partials: std::sync::Mutex<rustc_hash::FxHashMap<usize, StraddlerPartial>>,
    // Single global Condvar: at most one waiter per stage 4 decode worker at
    // any moment, and it avoids a Condvar per way blob (megabytes of them at
    // planet). Each publish wakes every waiter, so the wakeups grow with the
    // decode worker count; that cost has not been measured.
    notify: std::sync::Condvar,
    // Notification gate: every publisher locks this after changing its
    // predicate, before notifying. Waiters hold it from their final predicate
    // check until Condvar::wait atomically unlocks it and starts waiting.
    // Slot locks are released before publishers take this gate.
    notify_mu: std::sync::Mutex<()>,
    aborted: std::sync::atomic::AtomicBool,
    producer_done: std::sync::atomic::AtomicBool,
    abort_error: std::sync::Mutex<Option<Error>>,
    // Depth-gated WAIT span for stage-4 threads waiting in `wait_ready`
    // (stage 3 behind stage 4). Its marker pair appears in
    // `brokkr sidecar --durations`; `--stalls` reads `*_wait_ns` counters.
    // Only a waiter that reaches the Condvar touches the gauge.
    wait_gauge: crate::counters::StallGauge,
    // Emitted as `s4_readiness_wait_ns`, the `--stalls` view of the stage 3
    // to stage 4 handoff: nanoseconds from a `wait_ready` caller's first
    // Condvar park to its return, summed across stage 4 threads, waits that
    // end in an abort or a missing publication included. A call that never
    // parks adds nothing. Not a unit twin of `s4_readiness_wait_ms`, which
    // times every successful way-blob call, fast path included, and skips
    // error-ending waits; neither bounds the other.
    readiness_wait_ns: std::sync::atomic::AtomicU64,
    /// Notifications made, counted inside the gate scope that makes them
    /// (test builds only), so a test can tell a delivered notification
    /// from a spurious wake.
    #[cfg(test)]
    notifications: std::sync::atomic::AtomicU64,
    /// Publishers that have reached the notification gate, counted and rung
    /// before they lock it (test builds only), so a test holding the gate
    /// knows the publisher has updated its predicate and is at the gate.
    #[cfg(test)]
    gate_arrivals: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    arrived: pbfhogg_test_scratch::Bell,
    /// The invocation whose fault plan an abort rings (hook builds only):
    /// a stage 3 hook waits on the plan's bell for the abort.
    #[cfg(pbfhogg_test_hooks)]
    plan: crate::host::Permit,
    // Counters emitted by mod.rs after the scope joins.
    pub(super) stats: std::sync::Mutex<ConcurrentRouterStats>,
}

#[derive(Default)]
pub(super) struct ConcurrentRouterStats {
    pub num_worker: u64,
    pub num_straddlers: u64,
    pub num_empty: u64,
    pub worker_bytes: u64,
    pub straddler_bytes: u64,
    pub straddler_encode_ns: u64,
}

impl ConcurrentBlobLocationRouter {
    /// Build the router, pre-populating `Empty` entries for every zero-ref
    /// way blob. After construction, call `publish_worker` /
    /// `publish_straddler_half` as stage 3 produces entries, and
    /// `mark_producer_done` after stage 3 joins.
    pub(super) fn new(
        per_way_rcs: &PerWayRcs,
        worker_files: Vec<PayloadFile>,
        slot_budget_bytes: usize,
        invocation: &crate::host::Recorder,
    ) -> Result<Self> {
        let num_way_blobs = per_way_rcs.num_blobs();
        let mut slots: Vec<std::sync::Mutex<Option<BlobLocation>>> =
            Vec::with_capacity(num_way_blobs);
        let mut num_empty: u64 = 0;
        for blob_idx in 0..num_way_blobs {
            if per_way_rcs.blob_has_nonzero_refs(blob_idx)? {
                slots.push(std::sync::Mutex::new(None));
            } else {
                slots.push(std::sync::Mutex::new(Some(BlobLocation::Empty)));
                num_empty += 1;
            }
        }
        let straddler_partials: std::sync::Mutex<rustc_hash::FxHashMap<usize, StraddlerPartial>> =
            std::sync::Mutex::new(rustc_hash::FxHashMap::default());
        let stats = ConcurrentRouterStats {
            num_empty,
            ..Default::default()
        };
        Ok(Self {
            worker_files,
            slots,
            slot_budget: Arc::new(SlotBudget {
                limit: slot_budget_bytes,
                live: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
            }),
            straddler_partials,
            notify: std::sync::Condvar::new(),
            notify_mu: std::sync::Mutex::new(()),
            aborted: std::sync::atomic::AtomicBool::new(false),
            producer_done: std::sync::atomic::AtomicBool::new(false),
            abort_error: std::sync::Mutex::new(None),
            wait_gauge: crate::counters::StallGauge::new(
                "WAIT_S4_ROUTER_START",
                "WAIT_S4_ROUTER_END",
                invocation,
            ),
            readiness_wait_ns: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            notifications: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            gate_arrivals: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            arrived: pbfhogg_test_scratch::Bell::new(),
            #[cfg(pbfhogg_test_hooks)]
            plan: invocation.permit(),
            stats: std::sync::Mutex::new(stats),
        })
    }

    /// Total way-blob count (for caller diagnostics).
    pub(super) fn num_blobs(&self) -> usize {
        self.slots.len()
    }

    /// Shared write/read handle for a stage-3 worker's tmp file. Stage 3
    /// workers call `write_all_at` on this; stage 4 workers' preads
    /// come through `load_blob_coords` on the same `&File`.
    pub(super) fn worker_file(&self, worker_id: usize) -> &crate::scratch::ScratchFile {
        &self.worker_files[worker_id].file
    }

    /// The path of a stage-3 worker's payload file, for naming it in an
    /// error.
    pub(super) fn worker_path(&self, worker_id: usize) -> &crate::scratch::ScratchPath {
        &self.worker_files[worker_id].path
    }

    /// A producer never waits for space. In particular, a later bucket may
    /// hold the budget while the ordered consumer is waiting for this one.
    pub(super) fn try_retain_bucket(&self, scatter: &mut Vec<u8>) -> Option<Arc<ScatteredBucket>> {
        let capacity = scatter.capacity();
        let budget = &self.slot_budget;
        let previous = budget
            .live
            .try_update(Relaxed, Relaxed, |live| {
                live.checked_add(capacity)
                    .filter(|&total| total <= budget.limit)
            })
            .ok()?;
        budget.peak.fetch_max(previous + capacity, Relaxed);
        Some(Arc::new(ScatteredBucket {
            bytes: std::mem::take(scatter),
            budget: Arc::clone(budget),
        }))
    }

    pub(super) fn peak_slot_bytes(&self) -> usize {
        self.slot_budget.peak.load(Relaxed)
    }

    pub(super) fn publish_slots(
        &self,
        blob_idx: usize,
        bucket: &Arc<ScatteredBucket>,
        range: Range<usize>,
    ) -> Result<()> {
        let mut guard = self.slots[blob_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return Err(Error::internal(format!(
                "router publish_slots: blob {blob_idx} already has a location \
                 (likely duplicate emission across workers)"
            )));
        }
        *guard = Some(BlobLocation::Slots(BlobSlots {
            bucket: Arc::clone(bucket),
            range,
        }));
        drop(guard);
        self.notify_waiters();
        Ok(())
    }

    /// Publish a fully-contained blob's payload location. Called by
    /// stage 3 workers right after the payload bytes have been `pwrite`d.
    pub(super) fn publish_worker(
        &self,
        blob_idx: usize,
        worker_id: usize,
        byte_offset: u64,
        byte_length: u64,
    ) -> Result<()> {
        let mut guard = self.slots[blob_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return Err(Error::internal(format!(
                "router publish_worker: blob {blob_idx} already has a location \
                 (likely duplicate emission across workers)"
            )));
        }
        *guard = Some(BlobLocation::Worker {
            worker_id,
            byte_offset,
            byte_length,
        });
        drop(guard);
        {
            let mut s = self
                .stats
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.num_worker += 1;
            s.worker_bytes += byte_length;
        }
        self.notify_waiters();
        Ok(())
    }

    /// Publish one half of a straddler. When the second half arrives, the
    /// caller's `encode_scratch` is used to inline-encode the full payload
    /// via `encode_blob_payload_from_record`, and the slot transitions to
    /// `Straddler { bytes }`.
    pub(super) fn publish_straddler_half(
        &self,
        blob_idx: usize,
        side: StraddlerSide,
        raw_bytes: Vec<u8>,
        per_way_rcs: &PerWayRcs,
        inject_prepass: bool,
        encode_scratch: &mut Vec<u8>,
    ) -> Result<()> {
        let mut map = self
            .straddler_partials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (left_bytes, right_bytes) = match (map.remove(&blob_idx), side) {
            (None, StraddlerSide::Left) => {
                map.insert(blob_idx, StraddlerPartial::Left(raw_bytes));
                return Ok(());
            }
            (None, StraddlerSide::Right) => {
                map.insert(blob_idx, StraddlerPartial::Right(raw_bytes));
                return Ok(());
            }
            (Some(StraddlerPartial::Left(left)), StraddlerSide::Right) => (left, raw_bytes),
            (Some(StraddlerPartial::Right(right)), StraddlerSide::Left) => (raw_bytes, right),
            (Some(StraddlerPartial::Left(_)), StraddlerSide::Left) => {
                return Err(Error::internal(format!(
                    "router straddler blob {blob_idx}: duplicate left half"
                )));
            }
            (Some(StraddlerPartial::Right(_)), StraddlerSide::Right) => {
                return Err(Error::internal(format!(
                    "router straddler blob {blob_idx}: duplicate right half"
                )));
            }
        };
        // Both halves present - encode inline and publish.
        drop(map);
        let t_enc = crate::counters::Stopwatch::start();
        let mut coord_bytes = left_bytes;
        coord_bytes.extend_from_slice(&right_bytes);
        encode_scratch.clear();
        encode_blob_payload_from_record(
            &coord_bytes,
            per_way_rcs.blob_record(blob_idx),
            blob_idx,
            inject_prepass,
            encode_scratch,
        )
        .map_err(|e| e.context(format!("router straddler encode blob {blob_idx}")))?;
        let encode_ns = t_enc.elapsed_ns();
        let bytes = std::mem::take(encode_scratch);
        let byte_len = bytes.len() as u64;
        let mut slot_guard = self.slots[blob_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot_guard.is_some() {
            return Err(Error::internal(format!(
                "router straddler blob {blob_idx}: slot already populated at encode time"
            )));
        }
        *slot_guard = Some(BlobLocation::Straddler { bytes });
        drop(slot_guard);
        {
            let mut s = self
                .stats
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.num_straddlers += 1;
            s.straddler_bytes += byte_len;
            s.straddler_encode_ns += encode_ns;
        }
        self.notify_waiters();
        Ok(())
    }

    /// Pair notifications with the waiter's final predicate check. Updating
    /// slots before taking this gate keeps publication and encoding parallel;
    /// the gate only prevents a notification from passing a waiter between
    /// its last check and the atomic unlock-and-wait operation.
    fn notify_waiters(&self) {
        #[cfg(test)]
        {
            self.gate_arrivals
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.arrived.ring();
        }
        let _guard = self
            .notify_mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(test)]
        self.notifications
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_all();
    }

    /// Signal that stage 3 has finished producing. Any `wait_ready` caller
    /// whose slot is still empty after this will return a deterministic
    /// missing-publication error.
    pub(super) fn mark_producer_done(&self) {
        self.producer_done
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify_waiters();
    }

    /// Signal a terminal failure. Wakes all waiters; subsequent waits,
    /// preads and [`check`](Self::check) calls observe the recorded error.
    pub(super) fn abort(&self, error: Error) {
        {
            let mut guard = self
                .abort_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_none() {
                *guard = Some(error);
            }
        }
        self.aborted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify_waiters();
        #[cfg(pbfhogg_test_hooks)]
        self.plan.faults().ring();
    }

    pub(super) fn is_aborted(&self) -> bool {
        self.aborted.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The recorded abort error once the router is aborted, else `Ok`.
    ///
    /// An abort is terminal for stage 4: it does not trip the invocation
    /// token, so every stage 4 boundary (a passthrough frame, a decoded
    /// blob's output, a worker's input read, the final flush) calls this as
    /// well as the token check. Without it a stage 3 failure left stage 4
    /// copying the whole passthrough prefix, gigabytes at planet scale under
    /// `keep_untagged_nodes`, before the error surfaced. One SeqCst load per
    /// blob.
    pub(super) fn check(&self) -> Result<()> {
        if !self.is_aborted() {
            return Ok(());
        }
        Err(self.abort_error())
    }

    fn abort_error(&self) -> Error {
        self.abort_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| Error::internal("router aborted (no message recorded)"))
    }

    /// Block until `blob_idx`'s slot is populated, the router is aborted,
    /// or the producer is done with the slot still empty. Returns `Ok(())`
    /// when the slot is known to be populated; returns `Err` on abort or
    /// missing-publication. An abort wins over a published slot: the
    /// abort is checked before the fast path.
    pub(super) fn wait_ready(&self, blob_idx: usize) -> Result<()> {
        self.check()?;
        // Fast path: slot already populated.
        {
            let guard = self.slots[blob_idx]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_some() {
                return Ok(());
            }
        }
        // Slow path: wait on the global Condvar, re-checking predicates.
        // A publication, abort or completion seen on the first recheck
        // returns without waiting and records neither a span nor stall time.
        let mut blocked = None;
        // loop-ends: parks on `notify` under notify_mu; every publication,
        // abort and producer-done notifies under that lock, rechecked here
        let outcome = loop {
            let mu_guard = self
                .notify_mu
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Publishers release their predicate locks before taking
            // notify_mu to notify. A change after this check therefore cannot
            // notify until wait has atomically released notify_mu and parked.
            if self.aborted.load(std::sync::atomic::Ordering::SeqCst) {
                drop(mu_guard);
                break Err(self.abort_error());
            }
            {
                let guard = self.slots[blob_idx]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.is_some() {
                    break Ok(());
                }
                if self.producer_done.load(std::sync::atomic::Ordering::SeqCst) {
                    break Err(Error::internal(format!(
                        "router: no publication for blob {blob_idx} after producer finished"
                    )));
                }
            }
            if blocked.is_none() {
                blocked = Some((self.wait_gauge.track(), crate::counters::Stopwatch::start()));
            }
            // Test-only: the gate is still held, so a terminal change the
            // witness lets through must notify after this thread parks.
            #[cfg(pbfhogg_test_hooks)]
            self.plan.faults().on_altw_router_park();
            drop(
                self.notify
                    .wait(mu_guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        };
        if let Some((_stall, stopwatch)) = blocked {
            stopwatch.record_ns(&self.readiness_wait_ns);
        }
        outcome
    }

    /// Nanoseconds of `wait_ready` wait episodes (first Condvar park through
    /// the final predicate check, wakeups and lock reacquisition included),
    /// summed across threads; see the field.
    pub(super) fn readiness_wait_ns(&self) -> u64 {
        self.readiness_wait_ns
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Claim a ready blob after the input read and decompression. Recheck
    /// readiness here so an abort during that work has the same precedence
    /// as it does for a scratch pread.
    pub(super) fn load_blob_coords(
        &self,
        blob_idx: usize,
        buf: &mut Vec<u8>,
    ) -> Result<LoadedCoords> {
        self.wait_ready(blob_idx)?;
        use std::os::unix::fs::FileExt as _;
        let loc = self.slots[blob_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(BlobLocation::Consumed);
        match loc {
            Some(BlobLocation::Slots(slots)) => Ok(LoadedCoords::Slots(slots)),
            Some(BlobLocation::Worker {
                worker_id,
                byte_offset,
                byte_length,
            }) => {
                #[allow(clippy::cast_possible_truncation)]
                let len = byte_length as usize;
                buf.resize(len, 0);
                if len > 0 {
                    let worker = &self.worker_files[worker_id];
                    worker.file.read_exact_at(buf, byte_offset).map_err(|e| {
                        Error::from(e).context(format!(
                            "failed to read way blob {blob_idx}'s payload at byte offset \
                             {byte_offset} of {}",
                            worker.path.display()
                        ))
                    })?;
                }
                Ok(LoadedCoords::Encoded { file_bytes: len })
            }
            Some(BlobLocation::Straddler { bytes }) => {
                buf.clear();
                buf.extend_from_slice(&bytes);
                Ok(LoadedCoords::Encoded { file_bytes: 0 })
            }
            Some(BlobLocation::Empty) => {
                buf.clear();
                Ok(LoadedCoords::Encoded { file_bytes: 0 })
            }
            None | Some(BlobLocation::Consumed) => Err(Error::internal(format!(
                "router: no unconsumed coordinates for blob {blob_idx} after wait_ready"
            ))),
        }
    }
}

/// Panic-safe bilateral cancellation guard. Each stage 3 worker, the stage 4
/// thread, stage 4's consumer callbacks and stage 4's worker bodies (task
/// and local init) build one on entry and call
/// `disarm` on every return, an error included. If the holder panics
/// instead, the `Drop` impl fires `router.abort`, which wakes every
/// `wait_ready` caller via `notify_all` and stops stage 3 at its next bucket
/// claim.
pub(super) struct AbortOnDrop<'a> {
    router: &'a ConcurrentBlobLocationRouter,
    label: &'static str,
    armed: std::cell::Cell<bool>,
}

impl<'a> AbortOnDrop<'a> {
    pub(super) fn new(router: &'a ConcurrentBlobLocationRouter, label: &'static str) -> Self {
        Self {
            router,
            label,
            armed: std::cell::Cell::new(true),
        }
    }

    pub(super) fn disarm(&self) {
        self.armed.set(false);
    }
}

impl Drop for AbortOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed.get() {
            // Unwinding: the holder panicked, and the guard has no payload
            // (the join that later collects the unwind holds it). Not
            // unwinding: the holder returned without disarming, a broken
            // invariant rather than a panic.
            let error = if std::thread::panicking() {
                Error::panicked(
                    self.label,
                    "payload held by the join (AbortOnDrop guard fired)".to_owned(),
                )
            } else {
                Error::internal(format!(
                    "{} returned without disarming its AbortOnDrop guard",
                    self.label
                ))
            };
            self.router.abort(error);
        }
    }
}

/// Indexed per-way ref-count sidecar.
///
/// Maps the original varint-encoded sidecar bytes and records only the
/// per-blob byte offsets. Callers decode one blob's refcounts on demand,
/// avoiding the planet-scale flat `Vec<u32>` residency that stage 3/finalize
/// used to keep alive simultaneously.
pub(super) struct PerWayRcs {
    data: RefCountBytes,
    offsets: Vec<usize>, // len == num_blobs + 1; offsets[num_blobs] == data.len()
}

enum RefCountBytes {
    Empty,
    Mapped(memmap2::Mmap),
    #[cfg(test)]
    Owned(Vec<u8>),
}

impl RefCountBytes {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Mapped(data) => data,
            #[cfg(test)]
            Self::Owned(data) => data,
        }
    }
}

impl PerWayRcs {
    pub(super) fn blob_record(&self, blob_idx: usize) -> &[u8] {
        &self.data.as_bytes()[self.offsets[blob_idx]..self.offsets[blob_idx + 1]]
    }

    pub(super) fn num_blobs(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[cfg(test)]
    pub(super) fn decode_blob_into<'a>(
        &self,
        blob_idx: usize,
        scratch: &'a mut Vec<u32>,
    ) -> Result<&'a [u32]> {
        decode_blob_record_into(self.blob_record(blob_idx), blob_idx, scratch)?;
        Ok(scratch.as_slice())
    }

    pub(super) fn blob_has_nonzero_refs(&self, blob_idx: usize) -> Result<bool> {
        blob_record_has_nonzero_refs(self.blob_record(blob_idx), blob_idx)
    }
}

fn scan_blob_record(cursor: &mut protohoggr::Cursor<'_>, blob_idx: usize) -> Result<()> {
    let num_ways = cursor
        .read_varint()
        .map_err(|e| Error::from(e).context(format!("per-way sidecar blob {blob_idx} num_ways")))?;
    #[allow(clippy::cast_possible_truncation)]
    let num_ways_usize = num_ways as usize;
    for way_idx in 0..num_ways_usize {
        cursor.read_varint().map_err(|e| {
            Error::from(e).context(format!("per-way sidecar blob {blob_idx} way {way_idx}"))
        })?;
    }
    Ok(())
}

#[cfg(test)]
fn decode_blob_record_into(record: &[u8], blob_idx: usize, scratch: &mut Vec<u32>) -> Result<()> {
    let mut cursor = protohoggr::Cursor::new(record);
    let num_ways = cursor
        .read_varint()
        .map_err(|e| Error::from(e).context(format!("per-way sidecar blob {blob_idx} num_ways")))?;
    #[allow(clippy::cast_possible_truncation)]
    let num_ways_usize = num_ways as usize;
    scratch.clear();
    scratch.reserve(num_ways_usize);
    for way_idx in 0..num_ways_usize {
        let rc = cursor.read_varint().map_err(|e| {
            Error::from(e).context(format!("per-way sidecar blob {blob_idx} way {way_idx}"))
        })?;
        #[allow(clippy::cast_possible_truncation)]
        scratch.push(rc as u32);
    }
    if cursor.remaining() != 0 {
        return Err(Error::internal(format!(
            "per-way sidecar blob {blob_idx} has {} trailing bytes",
            cursor.remaining()
        )));
    }
    Ok(())
}

fn blob_record_has_nonzero_refs(record: &[u8], blob_idx: usize) -> Result<bool> {
    let mut cursor = protohoggr::Cursor::new(record);
    let num_ways = cursor
        .read_varint()
        .map_err(|e| Error::from(e).context(format!("per-way sidecar blob {blob_idx} num_ways")))?;
    #[allow(clippy::cast_possible_truncation)]
    let num_ways_usize = num_ways as usize;
    for way_idx in 0..num_ways_usize {
        let rc = cursor.read_varint().map_err(|e| {
            Error::from(e).context(format!("per-way sidecar blob {blob_idx} way {way_idx}"))
        })?;
        if rc != 0 {
            return Ok(true);
        }
    }
    if cursor.remaining() != 0 {
        return Err(Error::internal(format!(
            "per-way sidecar blob {blob_idx} has {} trailing bytes",
            cursor.remaining()
        )));
    }
    Ok(false)
}

fn build_per_way_refcount_index(data: RefCountBytes, num_way_blobs: usize) -> Result<PerWayRcs> {
    let mut cursor = protohoggr::Cursor::new(data.as_bytes());
    let mut offsets: Vec<usize> = Vec::with_capacity(num_way_blobs + 1);
    offsets.push(0);
    let data_len = data.as_bytes().len();

    for blob_idx in 0..num_way_blobs {
        scan_blob_record(&mut cursor, blob_idx)?;
        offsets.push(data_len - cursor.remaining());
    }

    if cursor.remaining() != 0 {
        return Err(Error::internal(format!(
            "per-way refcount sidecar has {} trailing bytes",
            cursor.remaining()
        )));
    }

    Ok(PerWayRcs { data, offsets })
}

/// Parse the per-way refcount sidecar bytes into an indexed `PerWayRcs`.
#[cfg(test)]
pub(super) fn parse_per_way_refcount_sidecar_bytes(
    data: &[u8],
    num_way_blobs: usize,
) -> Result<PerWayRcs> {
    build_per_way_refcount_index(RefCountBytes::Owned(data.to_vec()), num_way_blobs)
}

/// Load the per-way refcount sidecar into an indexed `PerWayRcs`.
pub(super) fn load_per_way_refcount_sidecar_indexed(
    path: &crate::scratch::ScratchPath,
    num_way_blobs: usize,
) -> Result<PerWayRcs> {
    load_per_way_refcount_sidecar_in(path, num_way_blobs)
        .map_err(|e| e.locate(crate::error::Location::in_file(path.as_path())))
}

fn load_per_way_refcount_sidecar_in(
    path: &crate::scratch::ScratchPath,
    num_way_blobs: usize,
) -> Result<PerWayRcs> {
    let file = crate::scratch::open_file(path)?;
    let data = if file.metadata()?.len() == 0 {
        RefCountBytes::Empty
    } else {
        // Safety: stage 1 has joined and closed its writers before this
        // read-only mapping is created. This run's private sidecar is never
        // modified again, and the run's `RunScratch` is dropped after stage
        // 3/4 join.
        // Encoded bytes remain file-backed and reclaimable; anonymous memory
        // here is only (num_way_blobs + 1) * size_of::<usize>() for offsets.
        // Both stages revisit records out of order, so retaining these byte
        // offsets avoids a seek/read or reparsing preceding ways per blob.
        RefCountBytes::Mapped(
            unsafe { memmap2::Mmap::map(&file) }
                .map_err(|e| Error::from(e).context("map per-way refcount sidecar"))?,
        )
    };
    build_per_way_refcount_index(data, num_way_blobs)
}

const _: () = {
    assert!(COORD_SLOT_SIZE == 8);
};

/// Delta-encode one blob's coord slice into `output` from a pre-decoded
/// `per_way_rcs` slice. Reference implementation that tests assert against
/// the production streaming `encode_blob_payload_from_record` path.
#[cfg(test)]
pub(super) fn encode_blob_payload(
    coord_bytes: &[u8],
    per_way_rcs: &[u32],
    output: &mut Vec<u8>,
) -> crate::Result<()> {
    let expected_bytes: u64 = per_way_rcs.iter().map(|&r| u64::from(r)).sum::<u64>() * 8;
    if coord_bytes.len() as u64 != expected_bytes {
        return Err(Error::internal(format!(
            "coord_bytes length mismatch: got {} bytes, expected {} (8 * sum(per_way_rcs))",
            coord_bytes.len(),
            expected_bytes
        )));
    }
    let mut cursor: usize = 0;
    for &rc in per_way_rcs {
        let mut last_lat: i32 = 0;
        let mut last_lon: i32 = 0;
        for _ in 0..rc {
            let off = cursor;
            cursor += COORD_SLOT_SIZE;
            let lat = i32::from_le_bytes([
                coord_bytes[off],
                coord_bytes[off + 1],
                coord_bytes[off + 2],
                coord_bytes[off + 3],
            ]);
            let lon = i32::from_le_bytes([
                coord_bytes[off + 4],
                coord_bytes[off + 5],
                coord_bytes[off + 6],
                coord_bytes[off + 7],
            ]);
            let dlat = i64::from(lat) - i64::from(last_lat);
            let dlon = i64::from(lon) - i64::from(last_lon);
            protohoggr::encode_varint(output, protohoggr::zigzag_encode_64(dlat));
            protohoggr::encode_varint(output, protohoggr::zigzag_encode_64(dlon));
            last_lat = lat;
            last_lon = lon;
        }
    }
    Ok(())
}

/// Check the entire sidecar record against the blob's slot range in stage
/// 3, before the blob becomes ready for input reads in stage 4.
pub(super) fn validate_blob_slots(byte_len: usize, record: &[u8], blob_idx: usize) -> Result<()> {
    walk_blob_slot_ways(byte_len, record, blob_idx, |_| {})
}

/// Delta-encode a blob for the scratch and straddler routes. Whole blobs
/// admitted in memory use the same slot codec to build the output fields
/// directly in stage 4.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn encode_blob_payload_from_record(
    coord_bytes: &[u8],
    record: &[u8],
    blob_idx: usize,
    inject_prepass: bool,
    output: &mut Vec<u8>,
) -> Result<()> {
    let mut pins = Vec::new();
    walk_blob_slot_ways(coord_bytes.len(), record, blob_idx, |range| {
        encode_slot_deltas(
            &coord_bytes[range],
            inject_prepass,
            &mut pins,
            |lat, lon| {
                protohoggr::encode_varint(output, lat);
                protohoggr::encode_varint(output, lon);
            },
        );
        output.extend_from_slice(&pins);
    })
}

fn walk_blob_slot_ways(
    byte_len: usize,
    record: &[u8],
    blob_idx: usize,
    mut visit: impl FnMut(Range<usize>),
) -> Result<()> {
    let mut cursor = protohoggr::Cursor::new(record);
    let num_ways = cursor
        .read_varint()
        .map_err(|e| Error::from(e).context(format!("per-way sidecar blob {blob_idx} num_ways")))?;
    #[allow(clippy::cast_possible_truncation)]
    let num_ways = num_ways as usize;

    let mut coord_cursor = 0_usize;
    for way_idx in 0..num_ways {
        let rc = cursor.read_varint().map_err(|e| {
            Error::from(e).context(format!("per-way sidecar blob {blob_idx} way {way_idx}"))
        })?;
        #[allow(clippy::cast_possible_truncation)]
        let rc = rc as usize;
        let end = rc
            .checked_mul(COORD_SLOT_SIZE)
            .and_then(|bytes| coord_cursor.checked_add(bytes))
            .ok_or_else(|| {
                Error::internal(format!(
                    "blob {blob_idx} way {way_idx}: refcount byte size overflow"
                ))
            })?;
        if end > byte_len {
            return Err(Error::internal(format!(
                "coord_bytes length mismatch for blob {blob_idx}: got {byte_len} bytes, \
                 need at least {end} bytes by way {way_idx}"
            )));
        }
        visit(coord_cursor..end);
        coord_cursor = end;
    }
    if cursor.remaining() != 0 {
        return Err(Error::internal(format!(
            "per-way sidecar blob {blob_idx} has {} trailing bytes",
            cursor.remaining()
        )));
    }
    if coord_cursor != byte_len {
        return Err(Error::internal(format!(
            "coord_bytes length mismatch for blob {blob_idx}: got {byte_len} bytes, expected {coord_cursor}"
        )));
    }
    Ok(())
}

/// Inverse of the scratch coordinate slot encoding. An unwritten slot is an
/// unpinned (0, 0), indistinguishable here from a match at Null Island.
/// Stage 2 already made the presence decision from the node matches.
pub(super) fn encode_slot_deltas(
    coord_bytes: &[u8],
    inject_prepass: bool,
    pins: &mut Vec<u8>,
    mut emit: impl FnMut(u64, u64),
) {
    let (slots, trailing) = coord_bytes.as_chunks::<COORD_SLOT_SIZE>();
    assert!(trailing.is_empty(), "way slot range is not slot-aligned");
    pins.clear();
    if inject_prepass {
        pins.resize(slots.len().div_ceil(8), 0);
    }
    let mut last_lat = 0;
    let mut last_lon = 0;
    for (i, &[a, b, c, d, e, f, g, h]) in slots.iter().enumerate() {
        let mut lat = i32::from_le_bytes([a, b, c, d]);
        let lon = i32::from_le_bytes([e, f, g, h]);
        if inject_prepass {
            if lat & 1 != 0 {
                pins[i / 8] |= 1 << (i % 8);
            }
            lat >>= 1;
        }
        emit(
            protohoggr::zigzag_encode_64(i64::from(lat) - i64::from(last_lat)),
            protohoggr::zigzag_encode_64(i64::from(lon) - i64::from(last_lon)),
        );
        last_lat = lat;
        last_lon = lon;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_err_kind;

    #[test]
    fn full_slot_budget_does_not_block_abort_or_keep_dropped_publications() {
        let per_way_rcs = make_per_way_rcs(&[&[1], &[1]]);
        let router = ConcurrentBlobLocationRouter::new(
            &per_way_rcs,
            vec![],
            16,
            &crate::host::Call::detached(),
        )
        .expect("router");
        let batch = router.try_retain_bucket(&mut vec![0; 16]).expect("admit");
        router.publish_slots(0, &batch, 0..8).expect("publish");
        router.publish_slots(1, &batch, 8..16).expect("publish");
        drop(batch);
        let LoadedCoords::Slots(in_flight) = router
            .load_blob_coords(0, &mut Vec::new())
            .expect("take first blob")
        else {
            panic!("expected a slot lease");
        };
        let budget = Arc::clone(&router.slot_budget);
        assert!(router.try_retain_bucket(&mut vec![0; 8]).is_none());
        router.abort(Error::internal("cancelled while full"));
        assert!(matches!(
            router.load_blob_coords(1, &mut Vec::new()),
            Err(e) if e.to_string().contains("cancelled while full")
        ));
        drop(router);
        assert_eq!(budget.live.load(Relaxed), 16);
        drop(in_flight);
        assert_eq!(budget.live.load(Relaxed), 0);
    }

    // In tests we use .expect() liberally; clippy::unwrap_used covers .unwrap()
    // but .expect() is always fine.

    fn make_coord_bytes(coords: &[(i32, i32)]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(coords.len() * 8);
        for &(lat, lon) in coords {
            buf.extend_from_slice(&lat.to_le_bytes());
            buf.extend_from_slice(&lon.to_le_bytes());
        }
        buf
    }

    fn decode_zigzag_varints(data: &[u8], count: usize) -> Vec<i64> {
        let mut cursor = protohoggr::Cursor::new(data);
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let v = cursor.read_varint().expect("read varint");
            out.push(protohoggr::zigzag_decode_64(v));
        }
        out
    }

    fn reconstruct_coords(output: &[u8], per_way_rcs: &[u32]) -> Vec<(i32, i32)> {
        let total_refs: usize = per_way_rcs.iter().map(|&r| r as usize).sum();
        let deltas = decode_zigzag_varints(output, total_refs * 2);
        let mut result = Vec::with_capacity(total_refs);
        let mut delta_idx = 0;
        for &rc in per_way_rcs {
            let mut last_lat: i64 = 0;
            let mut last_lon: i64 = 0;
            for _ in 0..rc {
                let lat = last_lat + deltas[delta_idx];
                let lon = last_lon + deltas[delta_idx + 1];
                delta_idx += 2;
                #[allow(clippy::cast_possible_truncation)]
                result.push((lat as i32, lon as i32));
                last_lat = lat;
                last_lon = lon;
            }
        }
        result
    }

    #[test]
    fn encode_blob_payload_single_way_single_ref() {
        let coords = [(12345_i32, 67890_i32)];
        let cb = make_coord_bytes(&coords);
        let rcs = [1u32];
        let mut out = Vec::new();
        encode_blob_payload(&cb, &rcs, &mut out).expect("encode");
        let reconstructed = reconstruct_coords(&out, &rcs);
        assert_eq!(reconstructed, coords);
    }

    #[test]
    fn encode_blob_payload_single_way_multi_ref() {
        let coords = [(100_i32, 200_i32), (150_i32, 250_i32), (90_i32, 180_i32)];
        let cb = make_coord_bytes(&coords);
        let rcs = [3u32];
        let mut out = Vec::new();
        encode_blob_payload(&cb, &rcs, &mut out).expect("encode");
        let reconstructed = reconstruct_coords(&out, &rcs);
        assert_eq!(reconstructed, coords);
    }

    #[test]
    fn encode_blob_payload_multiple_ways() {
        // Three ways of 2/3/1 refs; deltas reset at way boundaries.
        let coords = [
            (10_i32, 20_i32),
            (30_i32, 40_i32), // way 0
            (500_i32, 600_i32),
            (510_i32, 610_i32),
            (490_i32, 590_i32),    // way 1
            (9999_i32, -9999_i32), // way 2
        ];
        let cb = make_coord_bytes(&coords);
        let rcs = [2u32, 3u32, 1u32];
        let mut out = Vec::new();
        encode_blob_payload(&cb, &rcs, &mut out).expect("encode");
        let reconstructed = reconstruct_coords(&out, &rcs);
        assert_eq!(reconstructed, coords);
    }

    #[test]
    fn encode_blob_payload_empty_blob() {
        let cb: Vec<u8> = Vec::new();
        let rcs: &[u32] = &[];
        let mut out = vec![0xAAu8, 0xBBu8];
        encode_blob_payload(&cb, rcs, &mut out).expect("encode");
        // Output unchanged - only the sentinel bytes we put in.
        assert_eq!(out, [0xAAu8, 0xBBu8]);
    }

    #[test]
    fn encode_blob_payload_zero_coords() {
        let coords = [(0_i32, 0_i32), (0_i32, 0_i32)];
        let cb = make_coord_bytes(&coords);
        let rcs = [2u32];
        let mut out = Vec::new();
        encode_blob_payload(&cb, &rcs, &mut out).expect("encode");
        let reconstructed = reconstruct_coords(&out, &rcs);
        assert_eq!(reconstructed, coords);
    }

    #[test]
    fn encode_blob_payload_negative_coords() {
        let coords = [(-1_000_000_i32, -1_000_000_i32), (0_i32, 0_i32)];
        let cb = make_coord_bytes(&coords);
        let rcs = [2u32];
        let mut out = Vec::new();
        encode_blob_payload(&cb, &rcs, &mut out).expect("encode");
        let reconstructed = reconstruct_coords(&out, &rcs);
        assert_eq!(reconstructed, coords);
    }

    #[test]
    fn encode_blob_payload_length_mismatch() {
        // per_way_rcs = [2] expects 16 bytes; we pass 15.
        let cb = vec![0u8; 15];
        let rcs = [2u32];
        let result = encode_blob_payload(&cb, &rcs, &mut Vec::new());
        assert_err_kind!(
            result,
            crate::ErrorKind::Internal { msg, .. } if msg.contains("coord_bytes length mismatch"),
            "expected Err for length mismatch",
        );
    }

    /// Build a minimal per-way refcount sidecar in memory for `num_way_blobs`
    /// blobs where each blob has the per-way ref counts given by `blobs`.
    fn make_sidecar_bytes(blobs: &[&[u32]]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        for blob_rcs in blobs {
            protohoggr::encode_varint(&mut out, blob_rcs.len() as u64);
            for &rc in *blob_rcs {
                protohoggr::encode_varint(&mut out, rc as u64);
            }
        }
        out
    }

    #[test]
    fn parse_per_way_refcount_sidecar_bytes_basic() {
        // blob 0: 2 ways with ref counts [3, 1]
        // blob 1: 1 way with ref count [2]
        let sidecar = make_sidecar_bytes(&[&[3, 1], &[2]]);
        let pwr = parse_per_way_refcount_sidecar_bytes(&sidecar, 2).expect("parse");
        let mut scratch: Vec<u32> = Vec::new();
        assert_eq!(pwr.num_blobs(), 2);
        assert_eq!(
            pwr.decode_blob_into(0, &mut scratch).expect("decode 0"),
            &[3u32, 1u32]
        );
        assert_eq!(
            pwr.decode_blob_into(1, &mut scratch).expect("decode 1"),
            &[2u32]
        );
    }

    #[test]
    fn parse_per_way_refcount_sidecar_bytes_empty_blob() {
        // blob 0: 0 ways; blob 1: 1 way with 1 ref
        let sidecar = make_sidecar_bytes(&[&[], &[1]]);
        let pwr = parse_per_way_refcount_sidecar_bytes(&sidecar, 2).expect("parse");
        let mut scratch: Vec<u32> = Vec::new();
        assert_eq!(
            pwr.decode_blob_into(0, &mut scratch).expect("decode 0"),
            &[] as &[u32]
        );
        assert_eq!(
            pwr.decode_blob_into(1, &mut scratch).expect("decode 1"),
            &[1u32]
        );
    }

    #[test]
    fn encode_blob_payload_from_record_matches_decoded_path() {
        let coords = [
            (10_i32, 20_i32),
            (30_i32, 40_i32),
            (500_i32, 600_i32),
            (510_i32, 610_i32),
            (490_i32, 590_i32),
            (9999_i32, -9999_i32),
        ];
        let cb = make_coord_bytes(&coords);
        let pwr = make_per_way_rcs(&[&[2u32, 3u32, 1u32]]);
        let mut from_record = Vec::new();
        let mut from_decoded = Vec::new();
        let mut scratch: Vec<u32> = Vec::new();

        encode_blob_payload_from_record(&cb, pwr.blob_record(0), 0, false, &mut from_record)
            .expect("encode from record");
        let decoded = pwr
            .decode_blob_into(0, &mut scratch)
            .expect("decode 0")
            .to_vec();
        encode_blob_payload(&cb, &decoded, &mut from_decoded).expect("encode decoded");

        assert_eq!(from_record, from_decoded);
    }

    /// A published slot does not mask an abort: the readiness wait and the
    /// boundary check both return the recorded error.
    #[test]
    fn an_abort_wins_over_a_published_slot() {
        let pwr = make_per_way_rcs(&[&[1]]);
        let router =
            ConcurrentBlobLocationRouter::new(&pwr, vec![], 0, &crate::host::Call::detached())
                .expect("router");
        router.publish_worker(0, 0, 0, 1).expect("worker");
        router.wait_ready(0).expect("a published slot is ready");
        router.check().expect("not aborted");
        router.abort(Error::internal("stage 3 failed"));
        for result in [router.wait_ready(0), router.check()] {
            let err = result.expect_err("an aborted router refuses");
            assert!(err.to_string().contains("stage 3 failed"), "{err}");
        }
    }

    #[test]
    fn every_router_notification_waits_for_the_final_check_gate() {
        use std::sync::atomic::Ordering::SeqCst;
        use std::time::Instant;

        // Hold the gate exactly where wait_ready holds it after its last
        // predicate check. Every event must wait for the atomic unlock/wait,
        // including completion and abort, which may be the final event.
        // loop-ends: one router and one event per pass; its waits are below
        for event in 0..4 {
            let pwr = make_per_way_rcs(&[&[1]]);
            let router =
                ConcurrentBlobLocationRouter::new(&pwr, vec![], 0, &crate::host::Call::detached())
                    .expect("router");
            let gate = router.notify_mu.lock().expect("gate");
            std::thread::scope(|scope| {
                let (sent, received) = std::sync::mpsc::channel();
                let router_ref = &router;
                let pwr_ref = &pwr;
                let publisher = scope.spawn(move || {
                    let router = router_ref;
                    let pwr = pwr_ref;
                    match event {
                        0 => router.publish_worker(0, 0, 0, 1).expect("worker"),
                        1 => {
                            let coords = make_coord_bytes(&[(10, 20)]);
                            let mut scratch = Vec::new();
                            router
                                .publish_straddler_half(
                                    0,
                                    StraddlerSide::Left,
                                    coords[..4].to_vec(),
                                    pwr,
                                    false,
                                    &mut scratch,
                                )
                                .expect("left half");
                            router
                                .publish_straddler_half(
                                    0,
                                    StraddlerSide::Right,
                                    coords[4..].to_vec(),
                                    pwr,
                                    false,
                                    &mut scratch,
                                )
                                .expect("right half");
                        }
                        2 => router.mark_producer_done(),
                        _ => router.abort(Error::internal("test failure")),
                    }
                    sent.send(()).expect("publication completed");
                });
                let deadline = Instant::now() + crate::test_support::OBSERVE_BOUND;
                // The publisher counts its arrival at the gate before it
                // locks it, after updating its predicate. The wait reads
                // only that count, never the gate this thread holds.
                assert!(
                    router
                        .arrived
                        .wait(deadline, || router.gate_arrivals.load(SeqCst) > 0),
                    "event {event}: the publisher never reached the gate"
                );
                let changed = match event {
                    0 | 1 => router.slots[0].lock().expect("slot").is_some(),
                    2 => router.producer_done.load(SeqCst),
                    _ => router.aborted.load(SeqCst),
                };
                assert!(changed, "publisher did not update predicate");
                // The predicate is visible and the gate is still ours, so no
                // gated notification can have been made yet. That the
                // publisher is blocked on the gate (rather than descheduled
                // before it) is not observable in-process; what is checked
                // is that its notification arrives through the gated
                // protocol: counted under the gate, and only after this
                // thread has atomically released it inside the wait. A wake
                // with no notification counted is spurious and waits again.
                assert_eq!(router.notifications.load(SeqCst), 0);
                let mut gate = gate;
                // loop-ends: parks on `notify`; the router counts then
                // notifies under the gate, and the deadline fails the test
                while router.notifications.load(SeqCst) == 0 {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    assert!(!remaining.is_zero(), "event {event} lost its notification");
                    // wait-deliberate: waits for a counted notification; expiry fails above
                    gate = router.notify.wait_timeout(gate, remaining).expect("wait").0;
                }
                drop(gate);
                received.recv().expect("publication completed");
                publisher.join().expect("publisher");
            });
        }
    }

    #[test]
    fn mapped_sidecar_matches_owned_records_and_handles_empty_input() {
        let dir = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            dir.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("run scratch");
        let path = scratch.file("per-way-refcounts").expect("name");
        let bytes = make_sidecar_bytes(&[&[0, 3, 128], &[], &[1]]);
        std::fs::write(path.as_path(), &bytes).expect("write sidecar");
        let mapped = load_per_way_refcount_sidecar_indexed(&path, 3).expect("map");
        let owned = parse_per_way_refcount_sidecar_bytes(&bytes, 3).expect("parse");
        for blob in 0..3 {
            assert_eq!(mapped.blob_record(blob), owned.blob_record(blob));
        }
        assert_err_kind!(
            load_per_way_refcount_sidecar_indexed(&path, 2),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("trailing bytes"),
        );
        drop(mapped);
        std::fs::write(path.as_path(), b"").expect("empty sidecar");
        let empty = load_per_way_refcount_sidecar_indexed(&path, 0).expect("empty");
        assert_eq!(empty.num_blobs(), 0);
        assert_err_kind!(
            load_per_way_refcount_sidecar_indexed(&path, 1),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        );
    }

    // Helper: build a PerWayRcs directly from slice-of-slices.
    fn make_per_way_rcs(blobs: &[&[u32]]) -> PerWayRcs {
        let sidecar = make_sidecar_bytes(blobs);
        parse_per_way_refcount_sidecar_bytes(&sidecar, blobs.len()).expect("make_per_way_rcs")
    }
}
