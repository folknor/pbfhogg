//! Rank-indexed flat node coordinate store.
//!
//! Pre-allocates a `referenced.total_count() * 8`-byte temp file and
//! mmaps it `MmapMut`. Node-pass workers write `(lat, lon)` at byte offset
//! `numeric_rank_if_set(node_id) << 3` via `AtomicU64::swap(Relaxed)`
//! directly into the mmap; pass 2's `get(node_id)` is
//! `numeric_rank_if_set(node_id)` plus
//! an `AtomicU64::load(Relaxed)` at the same offset. No chunk format,
//! no `start_pad`, no sentinel padding inside chunks (unwritten slots
//! stay zero, which is the existing sentinel).
//!
//! Trade-offs vs the previous chunk-indexed encoding (Planetiler-style):
//! - Disk shrinks ~2.4x at japan density (5.7 GB -> 2.4 GB; 8 bytes /
//!   referenced node, no chunk-padding overhead).
//! - Pass 1 becomes parallel: workers write directly via mmap with no
//!   serial consumer, so the dispatcher / merge bottleneck disappears.
//! - The strictly-increasing-id precondition is gone. Random insertion
//!   order works because each rank slot is unique and the AtomicU64
//!   swaps are race-free per slot; a duplicate ID whose coordinates
//!   disagree is refused rather than resolved by worker timing.
//! - At the cost of carrying the IdSet (and its rank index) into pass 2:
//!   ~440 MB + ~100 MB at planet, vs the chunk format's ~440 MB
//!   `offsets`+`start_pad`. Net RAM is roughly flat.
//!
//! # Absence is a flag bit, not a coordinate
//!
//! "Referenced but never written" used to be spelled `(lat, lon) == (0, 0)`,
//! which is Null Island - a real, legal OSM coordinate. A node genuinely at
//! `0, 0` was reported missing, and a missing node was written into a way as
//! if it sat in the Gulf of Guinea. All-zero as an absence sentinel is the
//! same mistake indexdata v3 already corrected by spelling an absent bbox as
//! an inverted box rather than an all-zero one.
//!
//! The slot is still eight bytes and `set_len` still zero-fills, so an
//! untouched slot still reads as absent - but presence is now carried by an
//! explicit bit that no coordinate can set by accident. Latitude is stored
//! biased by 90 degrees, which puts every legal latitude in `0 ..= 1.8e9`,
//! below `2^31`; bit 31 is therefore free and means "written". Longitude
//! occupies the upper word verbatim. The encoding itself lives in
//! [`crate::coord_pack`] and is shared with the geocode builder.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::idset::{IdSet, RankedIdSet};

use super::Result;
use crate::error::Error;

#[cfg(target_os = "linux")]
fn preallocate_sparse_file(file: &std::fs::File, scratch_dir: &Path, bytes: u64) -> Result<()> {
    use std::os::fd::AsRawFd as _;

    let available = super::filesystem_available_bytes(scratch_dir, "sparse index")?;
    preallocate_sparse_file_with(file, scratch_dir, bytes, available, |file, length| {
        // Safety: `file` owns a valid writable descriptor and length is nonnegative.
        unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, length) }
    })
}

// Static dispatch keeps the platform adapter free of runtime fault checks.
#[cfg(target_os = "linux")]
fn preallocate_sparse_file_with(
    file: &std::fs::File,
    scratch_dir: &Path,
    bytes: u64,
    available: u64,
    allocate: impl FnOnce(&std::fs::File, libc::off_t) -> i32,
) -> Result<()> {
    if available < bytes {
        return Err(Error::io_kind(
            std::io::ErrorKind::StorageFull,
            format!(
                "insufficient free space for sparse node index: need {bytes} bytes, have {available} bytes in {}",
                scratch_dir.display()
            ),
        ));
    }
    let length: libc::off_t = bytes.try_into().map_err(|_| {
        Error::internal("sparse index size does not fit the platform file-offset type")
    })?;
    let rc = allocate(file, length);
    if rc != 0 {
        return Err(
            Error::from(std::io::Error::from_raw_os_error(rc)).context(format!(
                "failed to allocate {bytes} bytes for sparse node index"
            )),
        );
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn preallocate_sparse_file(file: &std::fs::File, _scratch_dir: &Path, bytes: u64) -> Result<()> {
    file.set_len(bytes).map_err(|e| {
        Error::from(e).context(format!("failed to size sparse index file ({bytes} bytes)"))
    })
}

/// Create, preallocate and immediately unlink the sparse node store, handing
/// back the still-open descriptor: the store is anonymous, so a run killed
/// outright gives its space back with the process. The file lives in the
/// run's scratch directory, so a failure between creation and unlink leaves
/// nothing outside it for the directory's guard to miss.
fn open_anonymous_sparse_file(
    scratch: &crate::scratch::RunScratch,
    total_bytes: u64,
) -> Result<crate::scratch::ScratchFile> {
    open_anonymous_sparse_file_with(scratch, total_bytes, preallocate_sparse_file)
}

// The allocator is monomorphized; production adds no hook lookup or branch.
fn open_anonymous_sparse_file_with(
    scratch: &crate::scratch::RunScratch,
    total_bytes: u64,
    allocate: impl FnOnce(&std::fs::File, &Path, u64) -> Result<()>,
) -> Result<crate::scratch::ScratchFile> {
    let temp_path = scratch.file("sparse-index")?;
    let file = crate::scratch::create_read_write(&temp_path, true).map_err(|e| {
        Error::from(e).context(format!(
            "failed to create sparse index temp file {}",
            temp_path.display()
        ))
    })?;
    allocate(&file, scratch.path(), total_bytes)?;
    scratch.unlink(&temp_path).map_err(|e| {
        Error::from(e).context(format!(
            "failed to unlink sparse index temp file {} after allocation",
            temp_path.display()
        ))
    })?;
    Ok(file)
}

// The slot encoding - biased latitude, presence bit, verbatim longitude -
// lives in `crate::coord_pack` and is shared with the geocode builder's way
// coordinate collection. It is not restated here: two copies of a bit
// layout are two things that can drift, and a drift corrupts coordinates
// silently. The layout, domain and Null Island tests live beside it.
use crate::coord_pack::{pack, unpack};

/// Rank-indexed flat node coordinate store.
pub(super) struct SparseArrayIndex {
    /// Carries the referenced IDs and their rank index. `get` uses
    /// `numeric_rank_if_set(node_id)` to find the slot in numeric ID order
    /// (negative IDs first), then loads the atomic value at `rank * 8`.
    referenced: RankedIdSet,
    mmap: memmap2::MmapMut,
    /// The unlinked store, kept as the scratch file it was created as.
    _file: crate::scratch::ScratchFile,
}

impl SparseArrayIndex {
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn get(&self, node_id: i64) -> Option<(i32, i32)> {
        // Japan's ranked way pass often looked up adjacent refs in the
        // same 512-key block. All of those rank calls accounted for about
        // 88 ms at the measured core rate in a 5.66 s run, before the cost
        // of keeping a per-worker cache.
        let rank = self.referenced.numeric_rank_if_set(node_id)?;
        let byte_offset = (rank * 8) as usize;
        // `numeric_rank_if_set` found the ID in the set that sized the
        // store, so a rank past the end is a broken invariant. Reporting `None` here made a store/IdSet
        // mismatch indistinguishable from an unreferenced node - it became a
        // missing location and then a (0, 0) coordinate in the output.
        assert!(
            byte_offset + 8 <= self.mmap.len(),
            "sparse index rank {rank} for node {node_id} is outside the {} \
             byte store built from the same IdSet",
            self.mmap.len()
        );
        // SAFETY: byte_offset + 8 <= mmap.len(), pointer is 8-byte aligned
        // (page-aligned base + 8*rank). Atomic load pairs with atomic
        // stores in `SharedSparseWriter::insert` to eliminate data-race UB.
        let packed = unsafe {
            let ptr = self.mmap.as_ptr().add(byte_offset).cast::<AtomicU64>();
            (*ptr).load(Ordering::Relaxed)
        };
        unpack(packed)
    }
}

/// Thread-safe writer for parallel sparse-rank index population.
///
/// Borrows the `SparseArrayIndex` mmap as atomic slots for the duration of
/// pass 1. Each referenced node id maps to an 8-byte slot
/// (`numeric_rank_if_set(id) * 8`). All writes use `AtomicU64::swap(Relaxed)`,
/// which keeps duplicate node IDs free of data races and lets `insert`
/// refuse a duplicate whose coordinates disagree.
struct SharedSparseWriter<'a> {
    slots: &'a [AtomicU64],
}

impl<'a> SharedSparseWriter<'a> {
    fn new(mmap: &'a mut memmap2::MmapMut, capacity_bytes: usize) -> Self {
        assert!(capacity_bytes <= mmap.len());
        assert!(capacity_bytes.is_multiple_of(8));
        // SAFETY: mmap is page-aligned, initialized, and covers capacity_bytes.
        // Every u64 bit pattern is valid. All access during this exclusive
        // mapping borrow is through atomics, including duplicate node IDs.
        // The returned lifetime keeps the mmap borrowed until workers finish.
        let slots = unsafe {
            std::slice::from_raw_parts(mmap.as_mut_ptr().cast::<AtomicU64>(), capacity_bytes / 8)
        };
        Self { slots }
    }

    /// Insert a referenced node's coordinates at byte offset `rank * 8`.
    ///
    /// Errors when the coordinate is outside the geographic domain, because
    /// the slot encoding cannot represent it and storing a truncated value
    /// would put the node somewhere else on Earth without saying so.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn insert(&self, node_id: i64, rank: u64, lat: i32, lon: i32) -> crate::error::Result<()> {
        let packed =
            pack(lat, lon).ok_or_else(|| super::node_coordinate_domain_error(node_id, lat, lon))?;
        // A broken invariant, not a refusal: the rank comes from the IdSet
        // the store was sized from. Dropping the coordinate instead would
        // silently turn a missing location into a (0, 0) way vertex.
        let slot = self.slots.get(rank as usize).unwrap_or_else(|| {
            panic!(
                "sparse index rank {rank} is outside the {} slot store",
                self.slots.len()
            )
        });
        // A swap, not a store: duplicate node IDs reach the same slot, and
        // the store must notice when they disagree. The slot's modification
        // order holds every value written to it, so a sequence holding two
        // distinct coordinates has an adjacent unequal pair, and whichever
        // insert writes the second of that pair sees the first. The refusal
        // therefore depends on the records, not on which worker ran last.
        let prev = slot.swap(packed, Ordering::Relaxed);
        if prev != 0 && prev != packed {
            return Err(conflict_from_packed(node_id, prev, packed));
        }
        Ok(())
    }
}

/// The conflicting-duplicate refusal, from two presence-flagged slot words.
#[cold]
fn conflict_from_packed(node_id: i64, prev: u64, packed: u64) -> Error {
    match (unpack(prev), unpack(packed)) {
        (Some(a), Some(b)) => super::conflicting_node_coordinates_error(node_id, a, b),
        _ => Error::internal("sparse index slot holds a word without its presence bit"),
    }
}

/// Build the rank-indexed flat sparse array index from node blobs, as a pass
/// of its own. Only the decode-all fallback (unindexed input under `--force`)
/// runs it: the indexed path fills the same store inside its node output pass
/// (`passthrough::write_output_passthrough`), so each node blob is
/// decompressed once for both.
///
/// Steps:
///   1. `referenced.into_ranked()` builds the rank index (~100 MB at
///      planet) and freezes the set.
///   2. Pre-allocate a `total * 8`-byte temp file via `set_len`,
///      mmap it `MmapMut`.
///   3. `parallel_scan_blobs_raw` over node blobs: workers extract
///      `(id, lat, lon)` tuples via `scan::node::extract_node_tuples`
///      (wire-only, no `PrimitiveBlock`). Each worker stores 8 bytes
///      into the mmap at `referenced.numeric_rank_if_set(id) << 3` for every
///      referenced id, via `AtomicU64::swap(Relaxed)`. Workers do
///      not coordinate beyond the shared `&RankedIdSet` and
///      `SharedSparseWriter`.
///      Duplicate node IDs can touch the same rank more than once; the
///      swap keeps those writes race-free and refuses a pair that
///      disagrees, so no coordinate is picked by worker timing.
///   4. Wrap the mmap into `SparseArrayIndex`, return.
///
/// This scan uses the buffered handle opened by the schedule's
/// `HeaderWalker::open`, regardless of `direct_io`. The worker pool reads
/// through `ReadBuf`, which handles alignment for direct inputs.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
pub(super) fn build_node_index_sparse(
    input: &crate::read::input::PinnedInput,
    _direct_io: bool,
    scratch: &crate::scratch::RunScratch,
    referenced: IdSet,
    host: &crate::host::Entered<'_>,
) -> Result<SparseArrayIndex> {
    let mut store = StoreBuild::create(scratch, referenced, host)?;
    let counters = Pass1Counters::new();
    let sink = store.sink(&counters);

    // Every node blob is decoded here, so each one's claim is held to what
    // it holds: no foreign kind (the scanner reads only nodes, so a way or
    // relation under a node claim is one no pass would see), and the exact
    // range and count (a passed-through node blob's count is the run's
    // statistics, and its header is copied into the output). Order is not
    // checked: the rank-indexed store takes nodes in any order, and the
    // output carries the input's sorted claim unchecked by decision (see
    // `altw_output_facts`), so no order verdict is wanted here either.
    let (schedule, claims, shared_input) =
        crate::scan::classify::build_classify_schedule_with_claims(
            input,
            Some(crate::ElementKind::Node),
            host,
        )?;
    let claims_ref = &claims;
    let sink = &sink;
    type Scratch = (Vec<crate::scan::node::NodeTuple>, Vec<(usize, usize)>);
    crate::scan::classify::parallel_scan_blobs_raw(
        &shared_input,
        &schedule,
        None,
        || -> Scratch { (Vec::new(), Vec::new()) },
        |position, decompressed, (tuples, group_starts), gate| {
            // The blob is decoded into tuples first and the store written
            // after, not fed from the scanner's callback: a shared slot
            // write must wait for `gate.admit`, which needs the whole blob's
            // kinds, so the tuple buffer is what keeps admission ahead of
            // every shared write. Each node is ranked from scratch with
            // `numeric_rank_if_set`; a per-blob merge cursor over
            // `iter_numeric_from` seeded with `numeric_rank` was measured
            // neutral (japan, pass 1 597 and 592 ms against 608 and 597 ms
            // at 406d8e1f, bygg; see the add-locations-to-ways performance
            // record): pass 1 is decode-bound and rank arithmetic is not
            // what it waits on.
            tuples.clear();
            let kinds = crate::scan::node::extract_node_tuples(decompressed, tuples, group_starts)?;
            let admitted = gate.admit(kinds)?;
            sink.store_blob(tuples, claims_ref[position].as_ref())?;
            Ok((admitted, ()))
        },
        |_seq, ()| {},
        host,
    )?;

    Ok(store.finish(&counters, host))
}

/// The sparse store while pass 1 fills it: the frozen referenced set, the
/// mapped slots and their unlinked file. [`StoreBuild::sink`] lends the
/// workers their shared writer; [`StoreBuild::finish`] ends that borrow and
/// turns the store into the lookup index, so no lookup can run while a slot
/// may still be written or refused.
pub(super) struct StoreBuild {
    referenced: RankedIdSet,
    mmap: memmap2::MmapMut,
    file: crate::scratch::ScratchFile,
    capacity_bytes: usize,
}

impl StoreBuild {
    /// Rank the referenced set and allocate and map its `8 * count` store.
    pub(super) fn create(
        scratch: &crate::scratch::RunScratch,
        referenced: IdSet,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let t_rank = crate::counters::Stopwatch::start();
        let referenced = referenced.into_ranked();
        host.invocation
            .counter("altw_pass1_rank_index_ms", t_rank.elapsed_ms());
        let total_bytes = referenced.total_count().saturating_mul(8);
        host.invocation
            .counter("altw_pass1_store_bytes", total_bytes);

        // No referenced nodes (e.g. every way has zero refs): posix_fallocate
        // and mmap both reject a zero length, so back the store with one
        // unused slot. The borrowed slot slice stays at `total_bytes`, so no
        // rank can address it.
        let file = open_anonymous_sparse_file(scratch, total_bytes.max(8))?;

        // SAFETY: file is exclusively owned, opened read+write, sized to total_bytes.
        let mmap = unsafe {
            memmap2::MmapMut::map_mut(&file)
                .map_err(|e| Error::from(e).context("failed to mmap sparse index values"))?
        };
        let capacity_bytes = usize::try_from(total_bytes)
            .map_err(|_| Error::internal("sparse index total_bytes does not fit in usize"))?;
        Ok(Self {
            referenced,
            mmap,
            file,
            capacity_bytes,
        })
    }

    /// The workers' shared writer, borrowing the store until it is dropped.
    pub(super) fn sink<'a>(&'a mut self, counters: &'a Pass1Counters) -> StoreSink<'a> {
        StoreSink {
            referenced: &self.referenced,
            writer: SharedSparseWriter::new(&mut self.mmap, self.capacity_bytes),
            counters,
        }
    }

    /// Every node blob has been stored and its workers joined: emit pass 1's
    /// counters, advise random access and hand back the lookup index.
    pub(super) fn finish(
        self,
        counters: &Pass1Counters,
        host: &crate::host::Entered<'_>,
    ) -> SparseArrayIndex {
        counters.emit_all(&host.invocation);
        advise_random_store(&self.mmap, &host.invocation);
        SparseArrayIndex {
            referenced: self.referenced,
            mmap: self.mmap,
            _file: self.file,
        }
    }
}

/// One pass-1 writer, shared by every worker: the frozen referenced set, the
/// slot writer and the pass-1 counters.
pub(super) struct StoreSink<'a> {
    referenced: &'a RankedIdSet,
    writer: SharedSparseWriter<'a>,
    counters: &'a Pass1Counters,
}

impl StoreSink<'_> {
    /// Store one node blob's tuples, holding the blob to its claim's exact
    /// range and count. The caller has already admitted the blob's kinds:
    /// no slot is written for a blob whose kinds contradict its claim.
    ///
    /// Per-blob rank-span accounting: on sorted inputs each blob's
    /// referenced nodes occupy one contiguous rank interval, so
    /// sum(span) / stored is the write-amplification a per-blob
    /// buffered-pwrite pass 1 would pay before it starts. Ratio near 1.0 =
    /// dense intervals; materially above 1.0 = hole-heavy. On sorted +
    /// indexed input whose node IDs are non-negative and whose way refs all
    /// resolve it reads exactly 1.000 by construction - ranks are assigned in
    /// ascending id order over disjoint blob id ranges. Referenced IDs the
    /// input lacks leave holes, and so do negative IDs: ranks are numeric
    /// (negatives first, descending by key) while a sorted file holds them
    /// canonically (`0, -1, -2, ...` then positives), so a blob holding `-2`
    /// and `1` spans every rank between. The counter only describes write
    /// locality; the store's correctness rests on the rank bijection.
    pub(super) fn store_blob(
        &self,
        tuples: &[crate::scan::node::NodeTuple],
        claim: Option<&crate::blob_meta::BlobIndex>,
    ) -> crate::error::Result<()> {
        let mut walk = crate::blob_meta::ClaimWalk::new(claim, crate::blob_meta::Order::Free);
        let mut blob_stored: u64 = 0;
        let mut blob_min_rank: u64 = u64::MAX;
        let mut blob_max_rank: u64 = 0;
        for tup in tuples {
            walk.observe(tup.id)?;
            if let Some(rank) = self.referenced.numeric_rank_if_set(tup.id) {
                self.writer.insert(tup.id, rank, tup.lat, tup.lon)?;
                blob_stored += 1;
                blob_min_rank = blob_min_rank.min(rank);
                blob_max_rank = blob_max_rank.max(rank);
            }
        }
        walk.finish()?;
        let c = self.counters;
        c.tuples_scanned
            .fetch_add(tuples.len() as u64, Ordering::Relaxed);
        if blob_stored > 0 {
            c.coords_stored.fetch_add(blob_stored, Ordering::Relaxed);
            c.rank_span_slots
                .fetch_add(blob_max_rank - blob_min_rank + 1, Ordering::Relaxed);
        }
        Ok(())
    }
}

crate::counters::counter_set! {
    /// Sparse pass-1 counters, bumped once per node blob. On sorted inputs
    /// each blob's referenced nodes occupy one contiguous rank interval, so
    /// `rank_span_slots / coords_stored` is the write amplification a
    /// per-blob buffered-pwrite pass 1 would pay (see the accounting note
    /// on `StoreSink::store_blob`).
    pub(super) struct Pass1Counters {
        tuples_scanned => "altw_pass1_tuples_scanned",
        coords_stored => "altw_pass1_coords_stored",
        rank_span_slots => "altw_pass1_rank_span_slots",
    }
}

/// Advise the kernel that subsequent access to the store is random.
///
/// Pass 2's lookups are genuinely random per ref (way refs scatter
/// uniformly over the id space), but the kernel's default readahead
/// speculates adjacent pages on every fault: europe measured ~37 KB of
/// disk read per major fault against a store where a lookup needs one
/// 4 KB page. MADV_RANDOM disables that speculation for the store.
/// Called after pass 1 completes so the near-sequential write pass
/// keeps default behaviour. Advisory only - correctness is unaffected
/// if the call fails - but the counter records whether it applied so a
/// flat measurement can be told apart from a probe that never fired.
/// Counter-signal on file: external's stage-4 coord mmap measured
/// MADV_RANDOM as a regression (killed useful readahead under 6
/// workers streaming semi-ordered payloads); sparse pass 2 has no such
/// ordering, and the matched europe pair confirmed the opposite sign here:
/// pass-2 disk read -57 %, pass-2 work -11.3 % (2026-07-16, `25cb0df`;
/// reference/performance/add-locations-to-ways.md).
fn advise_random_store(mmap: &memmap2::MmapMut, invocation: &crate::host::Recorder) {
    #[cfg(unix)]
    {
        let advised = mmap.advise(memmap2::Advice::Random).is_ok();
        invocation.counter("altw_pass1_madvise_random", i64::from(advised));
    }
    #[cfg(not(unix))]
    let _ = (mmap, invocation);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn borrowed_sparse_writer_refuses_conflicting_duplicates_from_any_thread() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let slots = [AtomicU64::new(0), AtomicU64::new(0)];
        let writer = super::SharedSparseWriter { slots: &slots };
        let refused = std::sync::atomic::AtomicU64::new(0);
        std::thread::scope(|scope| {
            for (lat, lon) in [(-900_000_000, -1_800_000_000), (900_000_000, 1_800_000_000)] {
                let writer = &writer;
                let refused = &refused;
                scope.spawn(move || {
                    for _ in 0..1000 {
                        if let Err(e) = writer.insert(1, 0, lat, lon) {
                            assert!(
                                e.to_string()
                                    .contains("more than once with different coordinates"),
                                "expected the duplicate-coordinate refusal, got: {e:?}"
                            );
                            refused.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        // Whatever the interleaving, the two values meet in the slot at
        // least once, and the insert that meets the other refuses.
        assert!(refused.load(Ordering::Relaxed) >= 1);
        // Identical duplicates are accepted.
        writer.insert(2, 1, 5, 6).unwrap();
        writer.insert(2, 1, 5, 6).unwrap();
        assert_eq!(slots[1].load(Ordering::Relaxed), super::pack(5, 6).unwrap());
        let out = [AtomicU64::new(0)];
        let writer = super::SharedSparseWriter { slots: &out };
        crate::test_support::assert_err_kind!(
            writer.insert(3, 0, 900_000_001, 0),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("outside the geographic domain")
        );
        assert_eq!(out[0].load(Ordering::Relaxed), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sparse_store_precheck_reports_insufficient_space_before_mapping() {
        let dir = crate::path_guard::tests::scratch();
        let file = std::fs::File::create(dir.path().join("store")).unwrap();
        let err = super::preallocate_sparse_file(&file, dir.path(), u64::MAX)
            .expect_err("impossible allocation must be rejected");
        assert!(
            err.to_string()
                .contains("insufficient free space for sparse node index"),
            "wrong guard: {err}"
        );
        assert_eq!(file.metadata().unwrap().len(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sparse_allocation_policy_calls_allocator_on_success_only() {
        let dir = crate::path_guard::tests::scratch();
        let file = std::fs::File::create(dir.path().join("store")).expect("create store");
        crate::test_support::assert_err_kind!(
            super::preallocate_sparse_file_with(&file, dir.path(), 8, 7, |_, _| {
                panic!("free-space refusal must precede allocation")
            }),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
            "insufficient space"
        );
        let mut called = false;
        super::preallocate_sparse_file_with(&file, dir.path(), 8, 8, |_, length| {
            called = true;
            assert_eq!(length, 8);
            0
        })
        .expect("allocator success");
        assert!(called);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sparse_preallocation_platform_adapter() {
        let dir = crate::path_guard::tests::scratch();
        let file = std::fs::File::create(dir.path().join("store")).expect("create store");
        if let Err(err) = super::preallocate_sparse_file(&file, dir.path(), 4096) {
            if matches!(err.kind(), crate::ErrorKind::Io(io)
                if matches!(io.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOSYS)))
            {
                crate::test_support::skip(format!("filesystem preallocation unsupported: {err}"));
                return;
            }
            panic!("platform allocation failed: {err}");
        }
        assert_eq!(file.metadata().expect("store metadata").len(), 4096);
    }

    /// A failed preallocation leaves its file to the run directory, and the
    /// run directory's drop removes it: nothing is left in the parent.
    #[cfg(target_os = "linux")]
    #[test]
    fn failed_preallocation_leaves_no_file_in_scratch() {
        let dir = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            dir.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        let mut called = false;
        let err = super::open_anonymous_sparse_file_with(&scratch, 4096, |file, path, bytes| {
            super::preallocate_sparse_file_with(file, path, bytes, bytes, |_, length| {
                called = true;
                assert_eq!(length, 4096);
                libc::ENOSPC
            })
        })
        .expect_err("allocator failure must be returned");
        assert!(
            called,
            "free-space policy must allow the allocation attempt"
        );
        assert!(err.to_string().contains("failed to allocate 4096 bytes"));
        drop(scratch);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert!(
            leftovers.is_empty(),
            "failed preallocation leaked scratch files: {leftovers:?}"
        );
    }

    /// And the success path must unlink too: the store is anonymous by
    /// design, held open only through the returned descriptor.
    #[test]
    fn successful_allocation_unlinks_the_store() {
        let dir = crate::path_guard::tests::scratch();
        let scratch = crate::scratch::RunScratch::create(
            dir.path(),
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        use std::io::{Read as _, Seek as _, Write as _};

        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(scratch.path())
                .expect("read scratch directory")
                .map(|e| e.expect("directory entry").file_name())
                .collect();
            names.sort();
            names
        };
        let before = names();
        let mut file = super::open_anonymous_sparse_file_with(&scratch, 4096, |file, _, bytes| {
            file.set_len(bytes).map_err(crate::error::Error::from)
        })
        .expect("injected successful allocation");
        assert_eq!(file.metadata().expect("store metadata").len(), 4096);
        assert_eq!(names(), before, "allocation must leave no directory entry");
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .expect("read anonymous store");
        assert_eq!(contents, vec![0; 4096]);
        file.rewind().expect("rewind store");
        file.write_all(b"anonymous store").expect("write store");
        file.rewind().expect("rewind store");
        let mut written = [0; 15];
        file.read_exact(&mut written).expect("read stored bytes");
        assert_eq!(&written, b"anonymous store");
        drop(file);
        assert_eq!(names(), before);
    }
}
