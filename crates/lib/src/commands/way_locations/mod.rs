//! The locations of the nodes of ways: which nodes a table of them holds, how
//! large it may be, the pass over the ways that finds that out, and the table
//! ([`store`]).
//!
//! Two callers look locations up in it: `add-locations-to-ways` writes them
//! into a PBF, and `locate_and_export_ways` formats them. What each admits, in
//! which order, which ways it asks for ([`WayRefs`]), and what it does when the
//! store would not fit the page cache is theirs.

pub(in crate::commands) mod eager;
pub(in crate::commands) mod sparse;
mod spill;
pub(in crate::commands) mod store;

use std::path::Path;

use crate::ElementKind;
use crate::blob_meta::BlobIndex;
use crate::element_kind::ElementKindSet;
use crate::error::{Error, Result};
use crate::idset::IdSet;
use crate::read::input::PinnedInput;
use crate::tunables::{AUTO_ANON_HEADROOM_BYTES, AUTO_STORE_BUDGET_PCT};

/// Bytes available to an unprivileged writer on the filesystem holding `dir`
/// (`statvfs` `f_bavail * f_frsize`). `purpose` names the caller in the
/// error text. The one free-space probe for both backends: sparse checks it
/// before preallocating, external before stage 2.
#[cfg(target_os = "linux")]
pub(in crate::commands) fn filesystem_available_bytes(dir: &Path, purpose: &str) -> Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    let path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| Error::invalid_argument("scratch directory path contains a NUL byte"))?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // Safety: `path` is NUL-terminated and `stats` points to writable storage.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(
            Error::from(std::io::Error::last_os_error()).context(format!(
                "failed to query free space for {purpose} in {}",
                dir.display()
            )),
        );
    }
    // Safety: statvfs initialized `stats` on success.
    let stats = unsafe { stats.assume_init() };
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// Shared refusal text for a referenced node rejected by the coordinate owner.
pub(in crate::commands) fn node_coordinate_domain_error(node_id: i64, lat: i32, lon: i32) -> Error {
    Error::invalid_data(format!(
        "node {node_id} has coordinates outside the geographic domain \
         (lat {lat}, lon {lon} in decimicrodegrees; latitude must be \
         within +/-90 degrees and longitude within +/-180). Refusing \
         to build a node index from it."
    ))
}

/// Two records for one referenced node ID at different coordinates. Neither
/// is evidence the other is wrong, and stream order is not evidence either,
/// so no winner is picked: every index strategy refuses the same inputs,
/// whatever order its workers see the records in. Identical duplicates are
/// accepted, since they cannot change an answer.
pub(in crate::commands) fn conflicting_node_coordinates_error(
    node_id: i64,
    a: (i32, i32),
    b: (i32, i32),
) -> Error {
    Error::invalid_data(format!(
        "node {node_id} occurs more than once with different coordinates \
         (lat {}, lon {} and lat {}, lon {} in decimicrodegrees). Refusing \
         to choose one as the location of the ways that reference it. If the \
         file has history, cut it to one point in time first.",
        a.0, a.1, b.0, b.1
    ))
}

// ---------------------------------------------------------------------------
// Choosing the store
// ---------------------------------------------------------------------------

/// What one walk of the blob headers learned about an indexed input.
pub(in crate::commands) struct NodeCounts {
    /// The sparse store's estimated bytes, `None` when a data blob carries no
    /// indexdata: the walk stops there, since its sum would silently
    /// undercount.
    pub(in crate::commands) store_estimate: Option<u64>,
    node_blobs: u64,
    saw_way: bool,
}

/// Estimate the sparse store size for an indexed input: total node count
/// from per-blob indexdata, times 8 bytes per rank slot. The store is
/// sized by the way-referenced IDs, so the estimate is close when most
/// nodes are way-referenced, high when many are standalone, and low by one
/// slot for each referenced ID the input does not hold. Overestimating routes
/// `add-locations-to-ways` toward external, which is not free: a file of
/// mostly standalone nodes can be sent to external, whose scratch demand (per
/// way reference, see `reference/pipeline.md`) a tiny real store would never
/// have needed, and whose scratch check can then refuse a run sparse would
/// complete. Indexdata counts elements, not references, so no tighter bound
/// is available before pass 0 decodes the ways; the check after pass 0 then
/// judges the exact store, which also counts the referenced IDs the input
/// does not hold. Any missing indexdata disables the estimate, leaving the
/// consuming pass to apply its policy.
///
/// `observe` is shown every data blob's index, in file order, for a caller
/// with a judgement of its own to make on the same walk. It cannot stop the
/// walk: a verdict is not a failure to read the file.
pub(in crate::commands) fn count_nodes(
    input: &PinnedInput,
    mut observe: impl FnMut(&BlobIndex),
    host: &crate::host::Entered<'_>,
) -> Result<NodeCounts> {
    let mut walker = crate::read::header_walker::HeaderWalker::open(input, host)?;
    walker.with_header_helpers(&host.invocation, |walker| -> Result<NodeCounts> {
        let mut node_count: u64 = 0;
        let mut node_blobs: u64 = 0;
        let mut saw_way = false;
        while let Some(meta) = walker.next_header()? {
            if meta.blob_type != crate::blob::BlobKind::OsmData {
                continue;
            }
            let Some(idx) = meta.index.as_ref() else {
                return Ok(NodeCounts {
                    store_estimate: None,
                    node_blobs,
                    saw_way,
                });
            };
            if idx.kind == ElementKind::Node {
                node_count = node_count.saturating_add(idx.count);
                node_blobs += 1;
            }
            saw_way |= idx.kind == ElementKind::Way;
            observe(idx);
        }
        Ok(NodeCounts {
            store_estimate: Some(store_estimate_bytes(node_count, saw_way)),
            node_blobs,
            saw_way,
        })
    })
}

/// The header estimate of the sparse store. Only way node references take
/// store slots (relation node members are collected separately and never
/// enter it), so a file with no way blob has an empty store whatever its
/// node count, and is judged after the whole walk so a late way blob still
/// counts. Otherwise every indexed node is charged.
///
/// No tighter bound on the referenced-ID count exists in the headers:
/// indexdata gives element counts and ID ranges, which cannot tell ways
/// that share nodes from ways that reference disjoint ones, and a bound
/// from way payload sizes (at least one byte per reference) is far looser
/// than the node count on any real file. Running sparse's reference pass
/// before an external route to judge the exact store was weighed and
/// refused: at planet scale the referenced-ID count is within a few percent
/// of the node count, so the pass would add its full cost to every large
/// external run to correct only standalone-heavy files, which
/// `--index-type sparse` already serves.
pub(in crate::commands) fn store_estimate_bytes(node_count: u64, saw_way: bool) -> u64 {
    if saw_way {
        node_count.saturating_mul(8)
    } else {
        0
    }
}

/// The rule for the counted store, pure: `referenced_count` slots of 8 bytes
/// and `anon` bytes outside the allowance, against `budget`. Returns the
/// verdict and the store's bytes. Widened, so no input can wrap it into a
/// verdict. A store of no slot has no file (`StoreBuild::create`), so nothing is
/// what it is charged.
fn exact_store_exceeds(referenced_count: u64, anon: u128, budget: u64) -> (bool, u128) {
    let store = u128::from(referenced_count) * 8;
    let pct = u128::from(AUTO_STORE_BUDGET_PCT);
    (store * 100 + anon * pct > u128::from(budget) * pct, store)
}

/// Page-cache budget for the sparse store: the host's available memory
/// (`MachineProbe`: `MemAvailable`, capped on Linux by visible cgroup v2
/// headroom) minus the anon allowance the sparse run itself needs. The
/// caller owns the memory facts: fixed resources can route on any platform
/// without procfs.
///
/// `None` when memory is unknown, and also when it does not exceed the
/// allowance. The second is a compatibility rule, not a resource model:
/// the fixed allowance was measured at large scale, so below it the model
/// would send even a store of a few megabytes to external, and it cannot
/// justify departing from sparse, the default before auto. The rule is not
/// monotonic in memory (a large store routes external just above the
/// allowance and sparse just below it), and it is documented as such in
/// `reference/pipeline.md`.
///
/// Making it monotonic (external whenever a known budget is small) was
/// weighed and refused: the model charges only sparse's page-cache store,
/// and neither backend's input-dependent anon. Stage 1's shard buffers and
/// the default stage 2 table cap are known. The sorted prepass join needs the
/// largest ID-bucket request count and stage 3 needs the widest slot bucket,
/// both learned by scanning ways. A reference-selected sparse store is
/// file-backed; its bitmaps are anonymous and depend on which chunks the
/// refs touch. Germany's prepass used identical bitmap bytes for 415 million
/// referenced IDs and 101 million shared IDs. See
/// `reference/performance/add-locations-to-ways.md`, "Memory terms before
/// ALTW routing".
///
/// The located export uses the budget to refuse, once it has counted the
/// nodes, having no other index to turn to, and there too a host at or below the allowance is not judged. That is
/// deliberate: the refusal is there to avoid a run that pages all the time,
/// not a wrong result, says nothing of whether a run it lets pass fits in
/// memory, and where it is made without need costs the caller the export.
/// Judging against all of the available memory, with or without a change to
/// the range just above the allowance, was weighed and refused. The
/// allowance stands for the ID sets and everything else in memory, and giving
/// it back without pricing those would call memory page cache that is not:
/// the sets' size follows from the chunks of the ID space the refs touch, not
/// from the size of the store. A rule for small hosts has to charge the sets
/// that pass 0 made and needs a measured figure for the rest.
pub(in crate::commands) fn page_cache_budget_bytes(available: Option<u64>) -> Option<u64> {
    available
        .filter(|&bytes| bytes > AUTO_ANON_HEADROOM_BYTES)
        .map(|bytes| bytes.saturating_sub(AUTO_ANON_HEADROOM_BYTES))
}

/// What [`choose_store`] needs to know.
pub(in crate::commands) struct StoreRequest {
    /// Whether the input is indexed. Only then can every node be stored.
    pub(in crate::commands) indexed: bool,
    /// Prepass injection needs the IDs referenced more than once, which only
    /// pass 0 finds, so it rules the all-node store out.
    pub(in crate::commands) inject_prepass: bool,
    /// The page-cache budget ([`page_cache_budget_bytes`]), probed once for
    /// the whole decision: a fresh probe after pass 0 would charge pass 0's
    /// own sets against the allowance a second time.
    pub(in crate::commands) budget: Option<u64>,
    /// The header walk, where the caller has made it. One that ended without
    /// an estimate is still a walk made.
    pub(in crate::commands) counts: Option<NodeCounts>,
    /// Whether the exact store, counted by pass 0, is refused if it is over the
    /// budget. The header estimate never refuses it here: that counts every node,
    /// so a file whose nodes are mostly in no way would be refused without need.
    pub(in crate::commands) limited: bool,
}

/// The nodes the store will hold.
pub(in crate::commands) enum SparseNodes {
    AllNodes,
    Referenced(IdSet),
}

/// A sparse store that was refused, nothing of it created.
pub(in crate::commands) struct OverBudget {
    pub(in crate::commands) store_bytes: u128,
    /// Anonymous memory outside the measured allowance.
    pub(in crate::commands) extra_anon_bytes: u128,
    pub(in crate::commands) budget_bytes: u64,
}

#[expect(
    clippy::large_enum_variant,
    reason = "a run makes one, and takes it apart at once"
)]
pub(in crate::commands) enum StoreChoice {
    /// The nodes to store, and the IDs referenced more than once when prepass
    /// injection asked for them.
    Ready(
        SparseNodes,
        #[cfg_attr(not(feature = "transform"), allow(dead_code))] Option<IdSet>,
    ),
    /// Refused. Pass 0's sets are already dropped.
    OverBudget(OverBudget),
}

/// Decide what the sparse store holds and whether it may be built, before
/// anything of it is created: every node when they fit in memory, else the
/// ones `refs` finds in the ways, which pass 0 collects.
pub(in crate::commands) fn choose_store(
    input: &PinnedInput,
    request: &StoreRequest,
    refs: &impl WayRefs,
    host: &crate::host::Entered<'_>,
) -> Result<StoreChoice> {
    let mut all_nodes = false;
    if request.indexed
        && !request.inject_prepass
        && let Some(budget) = request.budget
    {
        let walked;
        let counts = if let Some(counts) = &request.counts {
            counts
        } else {
            host.invocation.marker("ALTW_SPARSE_ESTIMATE_WALK_START");
            walked = count_nodes(input, |_| {}, host)?;
            host.invocation.marker("ALTW_SPARSE_ESTIMATE_WALK_END");
            &walked
        };
        all_nodes = counts.saw_way
            && counts
                .store_estimate
                .is_some_and(|bytes| eager::fits(bytes, counts.node_blobs, budget));
    }
    let (nodes, shared) = if all_nodes {
        (SparseNodes::AllNodes, None)
    } else {
        // Pass 0 shrinks the store to the way-referenced working set and
        // supplies the shared-reference set when prepass injection is on.
        host.invocation.marker("ALTW_PASS0_START");
        let (referenced, shared) =
            collect_way_referenced_node_ids(input, refs, request.inject_prepass, host)?;
        host.invocation.marker("ALTW_PASS0_END");
        // Counted once: the count walks every chunk of the set.
        let referenced_count = referenced.len();
        host.invocation
            .counter("altw_referenced_node_ids", referenced_count);
        if request.limited
            && let Some(budget) = request.budget
            && let Some(over) =
                judge_exact_store(referenced_count, &referenced, shared.as_ref(), budget, host)
        {
            return Ok(StoreChoice::OverBudget(over));
        }
        (SparseNodes::Referenced(referenced), shared)
    };
    host.invocation.counter("altw_index_kind", 1);
    host.invocation
        .counter("altw_sparse_all_nodes", u64::from(all_nodes));
    Ok(StoreChoice::Ready(nodes, shared))
}

/// Judge the exact sparse store, now that pass 0 has counted it, against the
/// share of the page-cache budget sparse was chosen on.
///
/// The header estimate counts indexed nodes, so it misses referenced IDs
/// the input does not hold (each takes a slot all the same) and charges
/// standalone ones that take none; `referenced_count * 8` is the store
/// exactly. The negative families of `referenced` (with the rank index
/// the node pass builds) and of `shared` are anon memory outside the measured
/// allowance the budget already subtracts, so they come off the page cache
/// the store is judged against: over when
/// `100 * store + PCT * anon > PCT * budget`. Both are zero without a
/// negative ID.
fn judge_exact_store(
    referenced_count: u64,
    referenced: &IdSet,
    shared: Option<&IdSet>,
    budget: u64,
    host: &crate::host::Entered<'_>,
) -> Option<OverBudget> {
    let anon = u128::from(referenced.negative_footprint_bytes(true))
        + u128::from(shared.map_or(0, |s| s.negative_footprint_bytes(false)));
    let (over, store) = exact_store_exceeds(referenced_count, anon, budget);
    host.invocation.counter(
        "altw_auto_recheck_store_bytes",
        u64::try_from(store).unwrap_or(u64::MAX),
    );
    host.invocation.counter(
        "altw_auto_recheck_anon_bytes",
        u64::try_from(anon).unwrap_or(u64::MAX),
    );
    over.then_some(OverBudget {
        store_bytes: store,
        extra_anon_bytes: anon,
        budget_bytes: budget,
    })
}

// ---------------------------------------------------------------------------
// Pass 0: the IDs the store and the output need
// ---------------------------------------------------------------------------

/// Which node IDs pass 0 takes from a blob of ways.
pub(in crate::commands) trait WayRefs: Sync {
    /// What a worker keeps between blobs.
    type Scratch: Default + Send;

    /// Append the IDs in `block`, the decompressed bytes of a data blob, to
    /// `ids`, and return the kinds of element the blob holds.
    fn collect(
        &self,
        block: &[u8],
        scratch: &mut Self::Scratch,
        ids: &mut Vec<i64>,
    ) -> Result<ElementKindSet>;
}

/// Reserve pass 0's sets for the worker-side atomic insertion, from the
/// node blobs' claimed highest ID capped by the input size and the
/// plain or injected-prepass IDs-per-byte limit. Both sets get the same bound, which
/// is what lets one repeat batch write them. For ordinary dense IDs this
/// reservation removed the serial union from the bulk of pass 0. Spill
/// remains for IDs outside the bound, including under the split reservation.
/// Reserve pass 0's sets from the size the header walker captured
/// (`file_len`) alone: the workers start before the walk has claimed any
/// node maximum. `IdSet::lazy_file_bound` stays below the direct
/// directory's edge, where a reservation is vacant cells and a chunk
/// materialises on its first write, so the refs decide how many bit arrays
/// the sets own; on an honest file the reservation covers beyond what the
/// node claim covered only refs above the file's highest node (dangling
/// refs), which now materialise their chunks densely instead of spilling.
/// Refs above the reservation, and negative ones, spill to the owners.
fn reserve_pass0_sets(file_len: u64, referenced: &mut IdSet, shared: Option<&mut IdSet>) {
    let per_byte = if shared.is_some() {
        crate::tunables::ALTW_PASS0_PREPASS_IDS_PER_BYTE
    } else {
        crate::tunables::ALTW_PASS0_PREALLOC_IDS_PER_BYTE
    };
    let bound = IdSet::lazy_file_bound(file_len, per_byte);
    referenced.pre_allocate(bound);
    if let Some(shared) = shared {
        shared.pre_allocate(bound);
    }
}

/// Insert one admitted blob's (closed-ring-trimmed) refs into the reserved
/// sets, returning the refs the reservation does not cover, in order, for
/// the spill owners.
fn insert_admitted_refs(refs: &[i64], referenced: &IdSet, shared: Option<&IdSet>) -> Vec<i64> {
    let mut spill = Vec::new();
    match shared {
        Some(shared) => {
            let mut batch = crate::idset::AtomicRepeatBatch::new(referenced, shared);
            for &node_id in refs {
                if !batch.insert(node_id) {
                    spill.push(node_id);
                }
            }
            batch.finish();
        }
        None => {
            let mut batch = crate::idset::AtomicWordBatch::new(referenced);
            for &node_id in refs {
                if !batch.insert(node_id) {
                    spill.push(node_id);
                }
            }
        }
    }
    spill
}

/// Collect the node IDs that `refs` finds in the ways (pass 0).
///
/// The pread-only `HeaderWalker` publishes the way blobs (every blob of an
/// unindexed file) to `stream_scan_blobs_raw` workers. Each worker
/// decompresses one blob, hands it to `refs` and,
/// once the blob is admitted, inserts its refs into the shared sets
/// word-batched and atomically, as far as the size-based reservation
/// covers them. Uncovered refs go to exclusive signed-chunk owners.
/// Store size and peak memory depend on the input; see
/// `reference/performance/add-locations-to-ways.md` for measurements.
///
/// This scan uses the buffered handle opened by the schedule's
/// `HeaderWalker::open`, regardless of `direct_io`. The worker pool reads
/// through `ReadBuf`, which handles alignment for direct inputs.
///
/// The workers read the way blobs as the header walk publishes them
/// (`stream_scan_blobs_raw`), so they overlap the walk over the way and
/// relation tail, which on a cold file is a large share of the walk (about
/// a third of Germany's). Under `--index-type auto` with a known budget the
/// route estimate has walked the headers just before, so this walk is warm
/// and the overlap small; explicit sparse and an unknown budget walk cold.
/// The sets are reserved from the file's size inside the stream, before
/// the first worker, and keep that coverage for the whole pass: an ID stays
/// on one side of it, which the repeat detection across the atomic sets and
/// the spill owners depends on. A refusal from the walk outranks every
/// worker error (a defect in pbfhogg excepted), and the sets stay private until
/// the walk, the workers and the owners have all finished.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn collect_way_referenced_node_ids<W: WayRefs>(
    input: &PinnedInput,
    refs: &W,
    inject_prepass: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(IdSet, Option<IdSet>)> {
    // Prepass needs two independent facts: whether an ID has been seen at
    // all, and whether it was referenced again (a closed ring's repeated last
    // ref is stripped by add-locations-to-ways' `WayRefs` and does not count).
    // A single membership bit cannot retain both. Opting into injection thus
    // allocates a second IdSet over the same node-ID range; its populated
    // chunks can approach referenced's footprint, roughly doubling pass-0
    // set memory in the worst case. The default path allocates no second set
    // and uses a cheaper set-only spill loop. Retain this explicit
    // opt-in cost rather than replacing measured default-path membership
    // with a multi-state encoding or a per-worker duplicate set.
    //
    // Reserved by the stream's setup, before any worker reads them.
    let sets: std::sync::OnceLock<(IdSet, Option<IdSet>)> = std::sync::OnceLock::new();
    let mut refs_total = 0;
    let mut spilled_refs_total = 0;
    let worker_insert_ns = std::sync::atomic::AtomicU64::new(0);
    let sets_ref = &sets;
    let spills = spill::Owners::collect(inject_prepass, host, |owners| {
        crate::scan::classify::stream_scan_blobs_raw(
            input.into(),
            crate::scan::classify::KindClaims::Refuse,
            // Way blobs, or every blob of an unindexed file; the walk
            // refuses a mixture.
            |_, index| index.is_none_or(|index| index.kind == crate::ElementKind::Way),
            |size| {
                let mut referenced = IdSet::new();
                let mut shared = inject_prepass.then(IdSet::new);
                reserve_pass0_sets(size, &mut referenced, shared.as_mut());
                sets_ref.set((referenced, shared)).map_err(|_| {
                    crate::Error::internal("altw pass 0: the sets were reserved twice")
                })
            },
            || (W::Scratch::default(), Vec::new(), Vec::new()),
            |_position, _entry, decompressed, (scratch, blob_refs, batches), gate| {
                let Some((referenced_ref, shared_ref)) = sets_ref.get() else {
                    return Err(crate::Error::internal(
                        "altw pass 0: a worker ran before the sets were reserved",
                    ));
                };
                blob_refs.clear();
                let kinds = refs.collect(decompressed, scratch, blob_refs)?;
                // A pass that writes the ways checks their claim's range and
                // count. A kind contradiction must be refused before any
                // shared writes.
                let admitted = gate.admit(kinds)?;
                let blob_ref_count = blob_refs.len() as u64;
                let insert = crate::counters::Stopwatch::start();
                let spill = insert_admitted_refs(blob_refs, referenced_ref, shared_ref.as_ref());
                worker_insert_ns
                    .fetch_add(insert.elapsed_ns(), std::sync::atomic::Ordering::Relaxed);
                owners.route(&spill, batches)?;
                Ok((admitted, (blob_ref_count, spill.len() as u64)))
            },
            |_seq, (blob_ref_count, spilled_refs)| {
                refs_total += blob_ref_count;
                spilled_refs_total += spilled_refs;
            },
            host,
        )
        .map(drop)
    })?;
    let Some((mut referenced, mut shared)) = sets.into_inner() else {
        return Err(crate::Error::internal(
            "altw pass 0: the stream ended without reserving its sets",
        ));
    };
    // Coverage and owner routing are both determined by the chunk. Sets
    // are disjoint, so merge moves populated chunk buffers whole.
    for (spill_referenced, spill_shared) in spills {
        referenced.merge(spill_referenced);
        if let (Some(shared), Some(spill_shared)) = (&mut shared, spill_shared) {
            shared.merge(spill_shared);
        }
    }
    host.invocation.counter(
        "altw_pass0_worker_insert_ms",
        worker_insert_ns.into_inner() / 1_000_000,
    );
    host.invocation.counter("altw_pass0_refs_total", refs_total);
    host.invocation
        .counter("altw_pass0_spilled_refs", spilled_refs_total);
    if let Some(shared_set) = &shared {
        host.invocation
            .counter("altw_pass0_shared_node_ids", shared_set.len());
    }
    Ok((referenced, shared))
}

/// Refuse an output that carries placeholder vertices, unless the caller
/// explicitly asked for them. `locations_on_ways` is whether the input
/// declares that its ways carry locations.
///
/// Every backend that cannot resolve a way's node reference pushes `(0, 0)`
/// and bumps `missing_locations`. `(0, 0)` is Null Island - a legal
/// coordinate in the Gulf of Guinea - so the placeholder is not
/// distinguishable from real data by anything downstream: the file is
/// well-formed, the numbers are plausible, and no reader can tell. Absence
/// has to be reported as absence, so the run fails.
///
/// Each backend calls it as soon as its count is final. The sparse paths
/// (indexed passthrough and the decode-all fallback) count while they write,
/// so they call it after the write; the external join knows its count when
/// stage 2 returns and calls it there, before stages 3 and 4 encode and
/// write anything. A PBF written before a refusal is never published: it
/// sits at the [`Output`](crate::output::Output)'s staging path, and
/// `add_locations_to_ways` publishes only after the run returns. An export
/// goes to the caller's writer as the run goes, so under this policy it
/// withholds everything from the first blob with a missing location on. No
/// caller is left holding fabricated coordinates it did not ask for.
///
/// The message deliberately does not name the output path: nothing is
/// published, so there is no output to point at. The error is the typed
/// [`ErrorKind::MissingNodeLocations`](crate::ErrorKind::MissingNodeLocations);
/// how to allow the placeholders is the front end's advice.
pub(in crate::commands) fn enforce_missing_locations_policy(
    missing_locations: u64,
    ignore_missing_nodes: bool,
    locations_on_ways: bool,
) -> Result<()> {
    if missing_locations == 0 || ignore_missing_nodes {
        return Ok(());
    }
    // Every backend counts per reference: each unresolved position in each
    // way, so a node used twice counts twice.
    Err(crate::error::new_missing_node_locations(
        missing_locations,
        crate::error::Unresolved::WayNodeReferences { locations_on_ways },
    ))
}

/// A sparse run's host at a fixed memory size, with a sink that reports which
/// store it chose.
#[cfg(test)]
pub(in crate::commands) mod test_host {
    use crate::host::{Fixed, Host, Invocation};
    use std::num::NonZeroUsize;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};

    pub(in crate::commands) struct SparseMode {
        pub(in crate::commands) all_nodes: AtomicI64,
        pub(in crate::commands) collected_refs: AtomicBool,
    }

    impl crate::debug::InstrumentSink for SparseMode {
        fn marker(&self, name: &str) {
            if name == "ALTW_PASS0_START" {
                self.collected_refs.store(true, Relaxed);
            }
        }

        fn counter(&self, name: &str, value: i64) {
            if name == "altw_sparse_all_nodes" {
                self.all_nodes.store(value, Relaxed);
            }
        }
    }

    pub(in crate::commands) fn sparse_test_host(memory: Option<u64>) -> (Host, Arc<SparseMode>) {
        let mut host = Host::for_tests();
        host.resources = Arc::new(Fixed {
            parallelism: NonZeroUsize::new(4),
            memory_available: memory,
        });
        let mode = Arc::new(SparseMode {
            all_nodes: AtomicI64::new(-1),
            collected_refs: AtomicBool::new(false),
        });
        host.invocation = Invocation::with_sink(Arc::clone(&mode) as _);
        (host, mode)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::exact_store_exceeds;
    use crate::tunables::AUTO_STORE_BUDGET_PCT;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn pass0_prepass_reserves_both_sets_and_spills_outside_the_cap() {
        let mut referenced = crate::idset::IdSet::new();
        let mut shared = crate::idset::IdSet::new();
        super::reserve_pass0_sets(6 << 20, &mut referenced, Some(&mut shared));

        // Six IDs per byte of a 6 MiB file covers the second chunk. Four
        // only covered the first. The file's size cannot reserve the third.
        let covered = 1 << 25;
        let outside = 1 << 26;
        let refs = vec![covered, outside, -7, covered];
        let spill = super::insert_admitted_refs(&refs, &referenced, Some(&shared));
        assert_eq!(spill, [outside, -7]);
        assert!(referenced.get(covered));
        assert!(shared.get(covered));
        assert!(!referenced.get(outside));
        assert!(!shared.get(outside));
    }

    /// The exact check uses the estimate route's threshold on the exact store,
    /// and takes extra anon off the budget: `store <= 80 % of (budget -
    /// anon)` stays sparse.
    #[test]
    fn recheck_judges_the_exact_store_and_charges_extra_anon() {
        let budget = 10 * GB;
        let threshold_slots = budget * AUTO_STORE_BUDGET_PCT / 100 / 8;
        assert!(!exact_store_exceeds(threshold_slots, 0, budget).0);
        assert!(exact_store_exceeds(threshold_slots + 1, 0, budget).0);
        // 1 GB of anon off a 10 GB budget leaves 7.2 GB for the store.
        let anon = u128::from(GB);
        let fits = 7_200_000_000 / 8;
        assert!(!exact_store_exceeds(fits, anon, budget).0);
        assert!(exact_store_exceeds(fits + 1, anon, budget).0);
        assert_eq!(exact_store_exceeds(3, 0, 1).1, 24);
        assert!(
            exact_store_exceeds(u64::MAX, u128::from(u64::MAX), u64::MAX).0,
            "widened arithmetic: the largest store never wraps to sparse"
        );
        assert!(!exact_store_exceeds(0, 0, 0).0);
    }
}
