//! Node locations for ways, by the sparse join: the coordinate stores, the
//! passes that fill them and the indexed pass that writes the located ways.
//!
//! Two callers: `add-locations-to-ways` writes a PBF ([`Target::Pbf`]), and
//! `locate_and_export_ways` takes only the ways, formatted by a sink of its own
//! ([`Target::Export`]). What each admits, in which order, and what it does
//! when the store would not fit the page cache is theirs. The sequence that
//! finds out ([`choose_store`]) and the join ([`run_join`], [`write_indexed`])
//! are here once.

mod eager;
mod passthrough;
pub(in crate::commands) mod reframe;
pub(in crate::commands) mod sparse;
mod spill;

use std::convert::Infallible;
use std::path::Path;

use crate::blob_meta::BlobIndex;
use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{
    ensure_node_capacity_local, ensure_relation_capacity_local, ensure_way_capacity_local,
};
use crate::error::{Error, Result};
use crate::idset::IdSet;
use crate::owned::{dense_node_metadata, element_metadata};
use crate::read::input::PinnedInput;
use crate::tunables::{AUTO_ANON_HEADROOM_BYTES, AUTO_STORE_BUDGET_PCT};
use crate::write::OutputBackend;
use crate::writer::Compression;
use crate::{Element, ElementKind, MemberId, PrimitiveBlock};

use self::passthrough::write_output_passthrough;
use self::sparse::SparseArrayIndex;

/// Every block produced for one input blob, with each the writer would
/// refuse cut between elements by the shared cut (`commands/split.rs`).
/// Splicing coordinates grows a way block, so a way blob that framed can
/// come out too large for one blob, and a block carrying a field-5 bitmap
/// can hold more ways than its BlobHeader has room for. A block that fits
/// costs one length comparison. Returns the field-5 bytes written, summed
/// over the final blocks, for the injected-prepass counter.
pub(in crate::commands) fn fit_output(
    blocks: Vec<OwnedBlock>,
    limits: &crate::commands::split::Limits,
) -> Result<(Vec<OwnedBlock>, usize)> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut field5_bytes = 0usize;
    for block in blocks {
        crate::commands::split::fit_scanned(block, limits, |piece, _| {
            field5_bytes += piece.way_members.as_ref().map_or(0, Vec::len);
            out.push(piece);
            Ok(())
        })?;
    }
    Ok((out, field5_bytes))
}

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
         to choose one as the location of the ways that reference it.",
        a.0, a.1, b.0, b.1
    ))
}

/// What ALTW states about its output: input order, and every way written with
/// inline coordinates (plus the injected prepass fields when asked).
///
/// The sorted claim is carried unchecked on the sparse path, deliberately:
/// sparse cannot see most disorder (way IDs are never compared, relation
/// blobs may stay raw, the indexed header is written before pass 2), so
/// dropping the claim on the node disorder pass 1 could see would only change
/// which false claims survive, and a false claim puts the file outside the
/// contract (`reference/indexdata-trust.md`, "Raw copies carry claims
/// forward"; osmium carries it the same way). External checks order because
/// its join depends on it.
pub(in crate::commands) fn altw_output_facts(
    inject_prepass: bool,
) -> crate::commands::output_header::OutputFacts {
    use crate::commands::output_header::{OutputFacts, Ways};
    OutputFacts::carry(Ways::Located {
        prepass: inject_prepass,
    })
}

/// Relations need no edits; nodes can bypass filtering only when all are kept.
/// Unknown kinds must decode, and ways always need location splicing.
pub(in crate::commands) fn blob_is_passthrough(
    kind: Option<crate::ElementKind>,
    keep_untagged_nodes: bool,
) -> bool {
    matches!(kind, Some(ElementKind::Relation))
        || matches!(kind, Some(ElementKind::Node) if keep_untagged_nodes)
}

/// Select relation dependencies without owning their accumulation strategy.
/// Sparse streams per-blob vectors into one IdSet; external inserts directly
/// while preading its existing metadata table. Keep those measured shapes.
///
/// Every relation's ID goes to `walk`, memberless ones included, so the
/// caller can hold the blob's claim to what it holds. The block holds only
/// relations: both callers refuse a foreign kind first. Members of either
/// sign are emitted as they are: the sets they go into are signed, so a
/// negative member node is retained and a negative member way marked like
/// any other, where osmium's `--keep-member-nodes` folds a member onto its
/// absolute value.
///
/// A built block on purpose, not a projection on the block validator: it
/// reads the `type` tag as well as the members, and the scan is not worth
/// moving. External runs it on its own thread beside stage 1's pass A
/// (planet: about 10 s inside a 32 s pass A), off the critical path; sparse
/// runs it on the parallel pool over the relation blobs only, which
/// extract's relation classify reads in about 1 s at planet (an estimate:
/// no planet sparse cell is recorded), under that command's noise floor.
pub(in crate::commands) fn relation_member_ids(
    block: &PrimitiveBlock,
    want_nodes: bool,
    want_ways: bool,
    walk: &mut crate::blob_meta::ClaimWalk<'_>,
    mut emit: impl FnMut(bool, i64),
) -> Result<()> {
    for element in block.elements_skip_metadata() {
        if let Element::Relation(r) = element {
            walk.observe(r.id())?;
            let complete = r
                .tags()
                .any(|(key, value)| key == "type" && matches!(value, "multipolygon" | "boundary"));
            for member in r.members() {
                match member.id {
                    MemberId::Node(id) if want_nodes => emit(false, id),
                    MemberId::Way(id) if want_ways && complete => emit(true, id),
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

pub(in crate::commands) enum NodeIndex<'a> {
    Sparse(&'a SparseArrayIndex),
    Eager(eager::Lookup<'a>),
    // Keep the reframe wire-format tests independent of a node store.
    #[cfg(test)]
    InMemory(std::collections::HashMap<i64, (i32, i32)>),
}

impl NodeIndex<'_> {
    pub(in crate::commands) fn get(&self, node_id: i64) -> Option<(i32, i32)> {
        match self {
            Self::Sparse(index) => index.get(node_id),
            Self::Eager(index) => index.get(node_id),
            #[cfg(test)]
            Self::InMemory(map) => map.get(&node_id).copied(),
        }
    }
}

/// What a join read and wrote, summed blob by blob. The public result of
/// `add_locations_to_ways` is worked out from it once, after the run, which is
/// when it separates counted elements from claimed ones: which blobs of a run
/// were credited unchecked follows from its route and options.
///
/// Every input node is counted once in `nodes_read` and once in either
/// `nodes_written` or `nodes_dropped`. A node blob copied raw or dropped
/// whole without a decode is credited by its indexdata `count` claim
/// (reference/indexdata-trust.md); decoded blobs are counted per element.
#[derive(Default)]
pub(in crate::commands) struct JoinStats {
    pub(in crate::commands) nodes_read: u64,
    pub(in crate::commands) nodes_written: u64,
    pub(in crate::commands) nodes_dropped: u64,
    pub(in crate::commands) ways_written: u64,
    pub(in crate::commands) relations_written: u64,
    pub(in crate::commands) missing_locations: u64,
    pub(in crate::commands) blobs_passthrough: u64,
    pub(in crate::commands) blobs_decoded: u64,
}

impl JoinStats {
    /// Accumulate stats from another `JoinStats` instance into this one.
    ///
    /// Claimed indexdata counts feed these sums unbounded, so a sum that
    /// does not fit is refused as invalid data rather than wrapped or
    /// saturated into a wrong summary. On error `self` is unchanged.
    pub(in crate::commands) fn merge(&mut self, src: &JoinStats) -> crate::Result<()> {
        fn add(a: u64, b: u64, field: &str) -> crate::Result<u64> {
            a.checked_add(b).ok_or_else(|| {
                crate::Error::invalid_data(format!(
                    "add-locations-to-ways statistics overflow in {field} \
                     (indexdata count claims too large)"
                ))
            })
        }
        let merged = JoinStats {
            nodes_read: add(self.nodes_read, src.nodes_read, "nodes_read")?,
            nodes_written: add(self.nodes_written, src.nodes_written, "nodes_written")?,
            nodes_dropped: add(self.nodes_dropped, src.nodes_dropped, "nodes_dropped")?,
            ways_written: add(self.ways_written, src.ways_written, "ways_written")?,
            relations_written: add(
                self.relations_written,
                src.relations_written,
                "relations_written",
            )?,
            missing_locations: add(
                self.missing_locations,
                src.missing_locations,
                "missing_locations",
            )?,
            blobs_passthrough: add(
                self.blobs_passthrough,
                src.blobs_passthrough,
                "blobs_passthrough",
            )?,
            blobs_decoded: add(self.blobs_decoded, src.blobs_decoded, "blobs_decoded")?,
        };
        *self = merged;
        Ok(())
    }
}

/// Where the indexed join sends what it writes.
pub(in crate::commands) enum Target<'a, S> {
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    Pbf {
        output: &'a crate::output::BoundOutput,
        compression: Compression,
        /// `None` is the parallel writer.
        backend: Option<OutputBackend>,
        header: &'a HeaderOverrides,
    },
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    Export(S),
}

/// The indexed join hands off only blocks that passed the PBF output checks.
pub(in crate::commands) trait WaySink {
    type Options: Sync;
    type Batch: Send;

    fn options(&self) -> Self::Options;
    fn prepare(blocks: Vec<OwnedBlock>, options: &Self::Options) -> Self::Batch;
    /// `missing` is how many references of the ways so far have no node, those
    /// of this batch included. Their locations are placeholders.
    fn consume(&mut self, batch: Self::Batch, missing: u64) -> Result<()>;
}

impl WaySink for Infallible {
    type Options = Infallible;
    type Batch = Infallible;

    fn options(&self) -> Self::Options {
        match *self {}
    }

    fn prepare(_blocks: Vec<OwnedBlock>, options: &Self::Options) -> Self::Batch {
        match *options {}
    }

    fn consume(&mut self, batch: Self::Batch, _missing: u64) -> Result<()> {
        match batch {}
    }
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

/// Whether the estimated store exceeds [`AUTO_STORE_BUDGET_PCT`] of a known
/// page-cache budget. An estimate that is not available never does.
///
/// Widened, so that neither an extreme estimate, which sums claims, nor an
/// extreme budget can turn the verdict.
pub(in crate::commands) fn estimate_exceeds(store_bytes: Option<u64>, budget_bytes: u64) -> bool {
    store_bytes.is_some_and(|store| {
        u128::from(store) * 100 > u128::from(budget_bytes) * u128::from(AUTO_STORE_BUDGET_PCT)
    })
}

/// The rule for the counted store, pure: `referenced_count` slots of 8 bytes
/// and `anon` bytes outside the allowance, against `budget`. Returns the
/// verdict and the store's bytes. Widened, so no input can wrap it into a
/// verdict.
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
/// The located export uses the budget to refuse, having no other index to turn
/// to, and there too a host at or below the allowance is not judged. That is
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

/// Which of its two sizes, the header estimate and the exact count after
/// pass 0, may refuse the sparse store against the page-cache budget.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::commands) enum StoreLimit {
    /// Neither: sparse whatever its size.
    None,
    /// The exact store: the caller has already judged the estimate.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    Exact,
    /// Both. The estimate alone would not do: missing references make it low.
    EstimateAndExact,
}

/// What [`choose_store`] needs to know.
pub(in crate::commands) struct StoreRequest {
    pub(in crate::commands) direct_reads: bool,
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
    pub(in crate::commands) limit: StoreLimit,
}

/// The nodes the store will hold.
pub(in crate::commands) enum SparseNodes {
    AllNodes,
    Referenced(IdSet),
}

/// A sparse store that a [`StoreLimit`] refused, nothing of it created.
pub(in crate::commands) struct OverBudget {
    pub(in crate::commands) store_bytes: u128,
    /// Anonymous memory outside the measured allowance.
    pub(in crate::commands) extra_anon_bytes: u128,
    pub(in crate::commands) budget_bytes: u64,
    /// The referenced IDs pass 0 counted; `None` when the estimate refused,
    /// before anything was counted.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(in crate::commands) referenced: Option<u64>,
}

pub(in crate::commands) enum StoreChoice {
    /// The nodes to store, and the IDs referenced more than once when prepass
    /// injection asked for them.
    Ready(SparseNodes, Option<IdSet>),
    /// Refused. Pass 0's sets are already dropped.
    OverBudget(OverBudget),
}

/// Decide what the sparse store holds and whether it may be built, before
/// anything of it is created: every node when they fit in memory, else the
/// way-referenced ones, which pass 0 collects.
pub(in crate::commands) fn choose_store(
    input: &PinnedInput,
    request: &StoreRequest,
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
        if request.limit == StoreLimit::EstimateAndExact
            && let Some(store) = counts.store_estimate
            && estimate_exceeds(Some(store), budget)
        {
            return Ok(StoreChoice::OverBudget(OverBudget {
                store_bytes: u128::from(store),
                extra_anon_bytes: 0,
                budget_bytes: budget,
                referenced: None,
            }));
        }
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
        let (referenced, shared) = collect_way_referenced_node_ids(
            input,
            request.direct_reads,
            request.inject_prepass,
            host,
        )?;
        host.invocation.marker("ALTW_PASS0_END");
        // Counted once: the count walks every chunk of the set.
        let referenced_count = referenced.len();
        host.invocation
            .counter("altw_referenced_node_ids", referenced_count);
        if request.limit != StoreLimit::None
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
        referenced: Some(referenced_count),
    })
}

// ---------------------------------------------------------------------------
// Pass 0: the IDs the store and the output need
// ---------------------------------------------------------------------------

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

/// Collect all node IDs referenced by ways (pass 0).
///
/// The pread-only `HeaderWalker` publishes the way blobs (every blob of an
/// unindexed file) to `stream_scan_blobs_raw` workers. Each worker
/// decompresses one blob and walks the wire format
/// directly via `scan_way_refs` - skipping `PrimitiveBlock` construction
/// (no StringTable parse, no `(u32, u32)` group_ranges allocation) - and,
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
fn collect_way_referenced_node_ids(
    input: &PinnedInput,
    _direct_io: bool,
    inject_prepass: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(IdSet, Option<IdSet>)> {
    // Prepass needs two independent facts: whether an ID has been seen at
    // all, and whether it was referenced again (a closed ring's repeated last
    // ref is stripped in the scan closure below and does not count).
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
            || (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            |_position,
             _entry,
             decompressed,
             (refs_buf, group_starts, blob_refs, batches),
             gate| {
                let Some((referenced_ref, shared_ref)) = sets_ref.get() else {
                    return Err(crate::Error::internal(
                        "altw pass 0: a worker ran before the sets were reserved",
                    ));
                };
                blob_refs.clear();
                let kinds = crate::scan::way::scan_way_refs(
                    decompressed,
                    refs_buf,
                    group_starts,
                    |_way_id, refs| {
                        let refs = if refs.len() >= 4 && refs.first() == refs.last() {
                            &refs[..refs.len() - 1]
                        } else {
                            refs
                        };
                        blob_refs.extend_from_slice(refs);
                    },
                )?;
                // The way claim's range and count are checked where the
                // reframe counts them (`passthrough::decode_one`). A kind
                // contradiction must be refused before any shared writes.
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

/// Collect all node IDs referenced by relation members.
///
/// Per-blob node-id streaming via `parallel_classify_phase`: workers emit
/// `Vec<i64>` of relation-member node ids per blob through the bounded
/// result channel; the main thread unions them into one shared `IdSet`.
/// Memory is bounded to one IdSet plus per-blob transient vectors rather
/// than one `IdSet` per worker (the previous shape, which measured +9.7 GB
/// anon at europe scale). Same
/// migration template as `tags_filter::collect_way_node_dependencies`
/// (commit `17b116c`). Set-union is commutative, so the worker-arrival
/// order does not affect the final IdSet contents.
///
/// This scan uses the buffered handle opened by the schedule's
/// `HeaderWalker::open`, regardless of `direct_io`. The worker pool reads
/// through `ReadBuf`, which handles alignment for direct inputs.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn collect_relation_member_ids(
    input: &PinnedInput,
    _direct_io: bool,
    want_nodes: bool,
    want_ways: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(Option<IdSet>, Option<IdSet>)> {
    // Every relation blob is decoded here, so its claim is held to what it
    // holds: a foreign kind by the pool (`KindClaims::Refuse`), range and
    // count in the merge, which knows the blob's position. Order is not
    // checked: the sparse path does not depend on it.
    let (schedule, claims, shared_file) =
        crate::scan::classify::build_classify_schedule_with_claims(
            input,
            Some(crate::ElementKind::Relation),
            host,
        )?;
    let mut member_node_ids = want_nodes.then(IdSet::new);
    let mut member_way_ids = want_ways.then(IdSet::new);
    let mut refused: Option<Error> = None;
    crate::scan::classify::parallel_classify_phase_abortable(
        &shared_file,
        &schedule,
        None,
        || (),
        |block, _state| {
            let mut ids: Vec<(bool, i64)> = Vec::new();
            let mut walk = crate::blob_meta::ClaimWalk::new(None, crate::blob_meta::Order::Free);
            relation_member_ids(block, want_nodes, want_ways, &mut walk, |way, id| {
                ids.push((way, id));
            })?;
            Ok((ids, walk.tally()))
        },
        |seq, (ids, tally)| {
            if let Some(claim) = &claims[seq]
                && let Err(e) = tally.refuse_inexact(claim)
            {
                refused = Some(shared_file.locate_blob(&schedule[seq], e));
                return std::ops::ControlFlow::Break(());
            }
            for (way, id) in ids {
                // A kind that was not requested has no set and nothing to
                // record.
                let set = if way {
                    &mut member_way_ids
                } else {
                    &mut member_node_ids
                };
                if let Some(set) = set {
                    set.insert(id);
                }
            }
            std::ops::ControlFlow::Continue(())
        },
        host,
    )?;
    if let Some(e) = refused {
        return Err(e);
    }
    Ok((member_node_ids, member_way_ids))
}

// ---------------------------------------------------------------------------
// The join
// ---------------------------------------------------------------------------

/// What a join keeps, adds and accepts.
#[derive(Clone, Copy)]
pub(in crate::commands) struct JoinOptions {
    pub(in crate::commands) keep_untagged_nodes: bool,
    pub(in crate::commands) inject_prepass: bool,
    pub(in crate::commands) ignore_missing_nodes: bool,
    pub(in crate::commands) direct_reads: bool,
}

/// Whether a join decodes the relations, for their member nodes when it drops
/// untagged ones and for their member ways when it injects the prepass
/// fields. If it does, the claim of every relation blob is held exact; if not,
/// nothing checks them before they are copied.
pub(in crate::commands) fn scans_relations(
    keep_untagged_nodes: bool,
    inject_prepass: bool,
) -> bool {
    !keep_untagged_nodes || inject_prepass
}

/// The ID sets a join's output pass reads, each `None` where the options do
/// not need it.
#[derive(Clone, Copy)]
pub(in crate::commands) struct JoinSets<'a> {
    /// Nodes a relation holds, kept whatever their tags.
    pub(in crate::commands) relation_member_nodes: Option<&'a IdSet>,
    relation_member_ways: Option<&'a IdSet>,
    shared_nodes: Option<&'a IdSet>,
    metrics: &'a inject_metrics::InjectMetrics,
}

/// Run a sparse join around `write`, the pass that fills the store and writes
/// the output: collect the relation members it needs, then publish its
/// counters and apply the missing-location policy.
pub(in crate::commands) fn run_join(
    input: &PinnedInput,
    options: &JoinOptions,
    shared: Option<&IdSet>,
    write: impl FnOnce(JoinSets<'_>) -> Result<JoinStats>,
    host: &crate::host::Entered<'_>,
) -> Result<JoinStats> {
    // Relation members are collected before any node is read: the node pass
    // writes retained nodes as it stores coordinates, and a relation member
    // is retained whatever its tags. Nothing in the scan depends on the
    // store.
    let relation_scan = if !scans_relations(options.keep_untagged_nodes, options.inject_prepass) {
        (None, None)
    } else {
        host.invocation.marker("ALTW_REL_MEMBER_SCAN_START");
        let ids = collect_relation_member_ids(
            input,
            options.direct_reads,
            !options.keep_untagged_nodes,
            options.inject_prepass,
            host,
        )?;
        host.invocation.marker("ALTW_REL_MEMBER_SCAN_END");
        host.invocation.counter(
            "altw_relation_member_node_ids",
            ids.0.as_ref().map_or(0, IdSet::len),
        );
        ids
    };
    let inject_metrics = inject_metrics::InjectMetrics::default();
    let stats = write(JoinSets {
        relation_member_nodes: relation_scan.0.as_ref(),
        relation_member_ways: relation_scan.1.as_ref(),
        shared_nodes: shared,
        metrics: &inject_metrics,
    })?;
    emit_stats_counters(&stats, &host.invocation);
    if options.inject_prepass {
        let member_ways = relation_scan.1.as_ref().map_or(0, IdSet::len);
        inject_metrics.emit(member_ways, &host.invocation);
    }
    enforce_missing_locations_policy(stats.missing_locations, options.ignore_missing_nodes)?;
    Ok(stats)
}

/// The output pass over an indexed input ([`run_join`]'s `write`): build the
/// store `nodes` chose and send the located ways, with the rest of the file
/// for a PBF, to `target`.
#[allow(clippy::too_many_arguments)]
pub(in crate::commands) fn write_indexed<S: WaySink>(
    input: &PinnedInput,
    target: Target<'_, S>,
    nodes: SparseNodes,
    sets: JoinSets<'_>,
    options: &JoinOptions,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<JoinStats> {
    let store = match nodes {
        SparseNodes::AllNodes => None,
        SparseNodes::Referenced(referenced) => {
            Some(sparse::StoreBuild::create(scratch, referenced, host)?)
        }
    };
    write_output_passthrough(
        input,
        target,
        store,
        options.keep_untagged_nodes,
        sets.relation_member_nodes,
        sets.relation_member_ways,
        sets.shared_nodes,
        options.inject_prepass,
        sets.metrics,
        host,
    )
}

/// Refuse an output that carries placeholder vertices, unless the caller
/// explicitly asked for them.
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
/// goes to the caller's writer as the run goes, so under this policy its sink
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
) -> Result<()> {
    if missing_locations == 0 || ignore_missing_nodes {
        return Ok(());
    }
    // Every backend counts per reference: each unresolved position in each
    // way, so a node used twice counts twice.
    Err(crate::error::new_missing_node_locations(
        missing_locations,
        crate::error::Unresolved::WayNodeReferences,
    ))
}

/// Per-run instrumentation for the injected-prepass producer.
///
/// The values feed brokkr sidecar counters only (a no-op without the FIFO),
/// so they are diagnostic and never surface in `JoinStats` or the CLI summary.
///
/// Each run owns one [`InjectMetrics`], so two runs in one process - one
/// after another or concurrently - never fold into each other's totals. The
/// counting is two-level to keep it off the per-way hot path: each reframe
/// worker tallies its current blob into a plain [`PinTally`] held in its
/// reusable scratch, and publishes that tally into the run's atomics once
/// per blob. This is the same blob-local pattern external stage 4 uses for
/// its `WayReframeCounters`; the previous process-global statics took two
/// contended atomic adds per pinned way.
pub(in crate::commands) mod inject_metrics {
    use std::sync::atomic::Ordering::Relaxed;

    /// One blob's field-20 tally, accumulated by a single worker without
    /// atomics. Reset at the start of every way-blob reframe, so a blob
    /// that fails part-way never leaks its partial count into the next.
    #[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::commands) struct PinTally {
        pinned_refs: u64,
        field20_ways: u64,
    }

    impl PinTally {
        /// Fold one way's field-20 pin bitmap: total set bits into
        /// `pinned_refs`, and one into `field20_ways` when any bit is set.
        /// A full-width all-zero bitmap is not emitted and counts nothing.
        #[inline]
        pub(in crate::commands) fn record_way(&mut self, pins: &[u8]) {
            let popcount: u32 = pins.iter().map(|b| b.count_ones()).sum();
            if popcount > 0 {
                self.pinned_refs += u64::from(popcount);
                self.field20_ways += 1;
            }
        }
    }

    crate::counters::counter_set! {
        /// One run's injected-prepass totals, shared by reference across that
        /// run's reframe workers.
        #[derive(Debug)]
        pub(in crate::commands) struct InjectMetrics {
            pinned_refs => "altw_pinned_refs",
            field20_ways => "altw_field20_ways_emitted",
            field5_bytes => "altw_field5_bytes",
        }
    }

    impl InjectMetrics {
        /// Publish one successfully reframed way blob: its pin tally and
        /// the length of its field-5 payload. A blob with no pinned refs
        /// touches only the field-5 total.
        pub(in crate::commands) fn record_blob(&self, pins: PinTally, field5_bytes: usize) {
            if pins.pinned_refs > 0 {
                self.pinned_refs.fetch_add(pins.pinned_refs, Relaxed);
                self.field20_ways.fetch_add(pins.field20_ways, Relaxed);
            }
            self.field5_bytes.fetch_add(field5_bytes as u64, Relaxed);
        }

        /// Emit the four injected-prepass counters. `member_ways` is the
        /// size of the relation member-way IdSet, computed by the caller.
        pub(in crate::commands) fn emit(
            &self,
            member_ways: u64,
            invocation: &crate::host::Recorder,
        ) {
            invocation.counter("altw_member_ways", member_ways);
            self.emit_all(invocation);
        }

        #[cfg(test)]
        fn totals(&self) -> (u64, u64, u64) {
            (
                self.pinned_refs.load(Relaxed),
                self.field20_ways.load(Relaxed),
                self.field5_bytes.load(Relaxed),
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{InjectMetrics, PinTally};

        #[test]
        fn tally_counts_set_bits_and_only_ways_with_a_pin() {
            let mut tally = PinTally::default();
            tally.record_way(&[0b1010_0001, 0b0000_0001]);
            tally.record_way(&[0, 0, 0]);
            tally.record_way(&[]);
            tally.record_way(&[0b1000_0000]);
            assert_eq!(
                tally,
                PinTally {
                    pinned_refs: 5,
                    field20_ways: 2,
                }
            );
        }

        #[test]
        fn runs_do_not_share_totals() {
            let mut tally = PinTally::default();
            tally.record_way(&[0b11]);

            let first = InjectMetrics::default();
            first.record_blob(tally, 7);
            first.record_blob(tally, 3);

            let second = InjectMetrics::default();
            second.record_blob(PinTally::default(), 4);

            assert_eq!(first.totals(), (4, 2, 10));
            assert_eq!(second.totals(), (0, 0, 4));
        }

        #[test]
        fn concurrent_publishers_into_one_run_sum_exactly() {
            let mut tally = PinTally::default();
            tally.record_way(&[0b1]);
            let run = InjectMetrics::default();
            let other = InjectMetrics::default();
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        for _ in 0..1000 {
                            run.record_blob(tally, 2);
                            other.record_blob(tally, 1);
                        }
                    });
                }
            });
            assert_eq!(run.totals(), (4000, 4000, 8000));
            assert_eq!(other.totals(), (4000, 4000, 4000));
        }
    }
}

fn emit_stats_counters(stats: &JoinStats, invocation: &crate::host::Recorder) {
    invocation.counter("altw_nodes_read", stats.nodes_read);
    invocation.counter("altw_nodes_written", stats.nodes_written);
    invocation.counter("altw_nodes_dropped", stats.nodes_dropped);
    invocation.counter("altw_ways_written", stats.ways_written);
    invocation.counter("altw_relations_written", stats.relations_written);
    invocation.counter("altw_missing_locations", stats.missing_locations);
    invocation.counter("altw_blobs_passthrough", stats.blobs_passthrough);
    invocation.counter("altw_blobs_decoded", stats.blobs_decoded);
}

// ---------------------------------------------------------------------------
// Per-block fused transform
// ---------------------------------------------------------------------------

/// Write one retained node.
///
/// It keeps its content at the OSM data model's precision, not its source
/// framing: a rebuilt block is default-framed (docs/cli/commands.md "PBF
/// rebuild precision"). Both engines write through here, so they stay
/// digest-equal.
fn write_node(
    node: &Element<'_>,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
) -> crate::Result<()> {
    match node {
        Element::DenseNode(dn) => {
            ensure_node_capacity_local(bb, output)?;
            let meta = dense_node_metadata(dn)?;
            bb.add_node_dense(
                dn.id(),
                dn.decimicro_lat()?,
                dn.decimicro_lon()?,
                dn.tags(),
                meta.as_ref(),
            );
        }
        Element::Node(n) => {
            ensure_node_capacity_local(bb, output)?;
            let meta = element_metadata(ElementKind::Node, n.id(), &n.info())?;
            bb.add_node_partial(
                n.id(),
                n.decimicro_lat()?,
                n.decimicro_lon()?,
                n.tags(),
                meta.as_ref(),
            );
        }
        Element::Way(_) | Element::Relation(_) => {
            return Err(Error::internal("a way or relation reached the node writer"));
        }
    }
    Ok(())
}

/// Whether a node stays in the output when untagged nodes are dropped.
fn is_kept(row: crate::read::dense::NodeRow, relation_member_node_ids: Option<&IdSet>) -> bool {
    row.tagged || relation_member_node_ids.is_some_and(|ids| ids.get(row.id))
}

/// Rebuild a block of nodes without the untagged ones no relation holds,
/// flushing complete blocks into `output`. `seen` is shown every node, the
/// dropped ones too. A block holding another kind is a broken invariant: the
/// caller refuses one that contradicts its claim.
///
/// Only the kept nodes are built, about 5% of Germany's. Packed runs have
/// little room to save work on those: retained-node encoding plus the entire
/// final builder flush accounts for about 3% of command wall at the measured
/// worker rate. A packed writer would still emit the compact dictionary and
/// indexdata. See reference/performance/add-locations-to-ways.md.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(in crate::commands) fn rebuild_kept_nodes(
    block: &PrimitiveBlock,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
    relation_member_node_ids: Option<&IdSet>,
    mut seen: impl FnMut(crate::read::dense::NodeRow) -> crate::Result<()>,
) -> crate::Result<JoinStats> {
    if block
        .element_kinds()
        .foreign_to(ElementKind::Node)
        .is_some()
    {
        return Err(Error::internal(
            "a way or relation reached the node rebuild past its blob's kind check",
        ));
    }
    let mut read = 0_u64;
    let mut written = 0_u64;
    block.visit_elements(
        true,
        |row| {
            seen(row)?;
            read += 1;
            Ok(is_kept(row, relation_member_node_ids))
        },
        |node| {
            written += 1;
            write_node(&node, bb, output)
        },
    )?;
    Ok(JoinStats {
        nodes_read: read,
        nodes_written: written,
        nodes_dropped: read - written,
        ..JoinStats::default()
    })
}

/// Process a single `PrimitiveBlock` of any kinds, writing elements into the
/// thread-local `BlockBuilder` and flushing complete blocks into `output`.
///
/// Way refs resolve via inline `SparseArrayIndex::get`. The earlier
/// `resolve_batch_locations` pre-pass that converted random sparse mmap
/// I/O to a sorted sequential scan was removed in favour of straight
/// parallel inline lookups: the parallelism win (sparse pass 2 went from
/// avg cores ~4 with the serial resolve to ~16 with inline lookups)
/// dominates whatever cache-friendliness the sort provided. Pages get
/// faulted in either way; only the order changes, and the amortised
/// page-touch cost is the same once each page is hot.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
pub(in crate::commands) fn process_block(
    block: &PrimitiveBlock,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
    node_index: &NodeIndex<'_>,
    keep_untagged_nodes: bool,
    relation_member_node_ids: Option<&IdSet>,
    refs_buf: &mut Vec<i64>,
    locations_buf: &mut Vec<(i32, i32)>,
) -> crate::Result<JoinStats> {
    let mut stats = JoinStats::default();

    let mut members_buf: Vec<MemberData<'_>> = Vec::new();

    let mut nodes_read = 0;
    let keep = |row| {
        nodes_read += 1;
        Ok(keep_untagged_nodes || is_kept(row, relation_member_node_ids))
    };
    block.visit_elements(true, keep, |element| {
        match &element {
            Element::DenseNode(_) | Element::Node(_) => {
                write_node(&element, bb, output)?;
                stats.nodes_written += 1;
            }
            Element::Way(w) => {
                ensure_way_capacity_local(bb, output)?;
                refs_buf.clear();
                refs_buf.extend(w.refs());
                locations_buf.clear();
                for node_id in refs_buf.iter() {
                    match node_index.get(*node_id) {
                        Some(loc) => locations_buf.push(loc),
                        None => {
                            stats.missing_locations += 1;
                            locations_buf.push((0, 0));
                        }
                    }
                }
                let meta = element_metadata(ElementKind::Way, w.id(), &w.info())?;
                bb.add_way_with_locations_partial(
                    w.id(),
                    w.tags(),
                    refs_buf,
                    locations_buf,
                    meta.as_ref(),
                );
                stats.ways_written += 1;
            }
            Element::Relation(r) => {
                ensure_relation_capacity_local(bb, output)?;
                r.members_into(&mut members_buf)?;
                let meta = element_metadata(ElementKind::Relation, r.id(), &r.info())?;
                bb.add_relation_partial(r.id(), r.tags(), &members_buf, meta.as_ref());
                stats.relations_written += 1;
            }
        }
        crate::Result::Ok(())
    })?;
    stats.nodes_read = nodes_read;
    stats.nodes_dropped = nodes_read - stats.nodes_written;

    Ok(stats)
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
    use crate::block_builder::BlockBuilder;
    use crate::commands::pbf_output::flush_local;
    use crate::tunables::AUTO_STORE_BUDGET_PCT;

    const GB: u64 = 1_000_000_000;

    /// Several groups, dense and plain nodes, equal-coordinate duplicates
    /// that differ in their tags and more kept nodes than one output block
    /// holds.
    fn wide_node_block() -> Vec<u8> {
        use crate::read::wire_fixtures::{Group, block, dense, plain_node};

        let mut rows = Vec::new();
        let mut keys_vals = Vec::new();
        for i in 0..9_000_i64 {
            let id = i / 2;
            rows.push((id, id * 3, -id * 5));
            if i % 10 != 0 {
                keys_vals.extend([1, if i % 2 == 0 { 2 } else { 3 }]);
            }
            keys_vals.push(0);
        }
        block(
            &["", "k", "v", "w"],
            &[
                Group {
                    nodes: vec![
                        plain_node(9_001, 4, 4, &[(1, 2)], Some([2, 7, 9, 3, 1])),
                        plain_node(9_002, 5, 5, &[], Some([3, 8, 9, 3, 1])),
                    ],
                    dense: Some(dense(&rows, &keys_vals)),
                    ..Group::default()
                },
                Group {
                    dense: Some(dense(&[(9_003, 6, 6), (9_004, 7, 7)], &[])),
                    ..Group::default()
                },
            ],
        )
    }

    /// The column walk shows the same nodes and writes the same blocks as
    /// building every element and filtering afterwards.
    #[test]
    fn kept_node_rebuild_matches_the_element_walk() {
        use crate::{Element, PrimitiveBlock};

        let mut members = crate::idset::IdSet::new();
        for id in [-9, -4, 2, 3, 9, 9_002, 9_004] {
            members.insert(id);
        }
        let mut fixtures = crate::read::wire_fixtures::projection_fixtures();
        fixtures.push(("more kept nodes than a block holds", wide_node_block()));
        for (name, bytes) in fixtures {
            let block = PrimitiveBlock::from_vec(bytes).expect("fixture");
            let kinds = block.element_kinds();
            if kinds.foreign_to(crate::ElementKind::Node).is_some() {
                // A block of another kind never reaches the rebuild.
                let refused = super::rebuild_kept_nodes(
                    &block,
                    &mut BlockBuilder::new(),
                    &mut Vec::new(),
                    None,
                    |_| panic!("{name}: the block was walked"),
                );
                assert!(
                    refused
                        .err()
                        .is_some_and(|e| e.to_string().contains("node rebuild")),
                    "{name}"
                );
                continue;
            }
            for members in [None, Some(&members)] {
                let (mut bb, mut expected, mut nodes) = (BlockBuilder::new(), Vec::new(), vec![]);
                let mut written = 0;
                for element in block.elements() {
                    let (id, lat, lon, tagged) = match &element {
                        Element::DenseNode(n) => (
                            n.id(),
                            n.decimicro_lat().unwrap(),
                            n.decimicro_lon().unwrap(),
                            n.tags().next().is_some(),
                        ),
                        Element::Node(n) => (
                            n.id(),
                            n.decimicro_lat().unwrap(),
                            n.decimicro_lon().unwrap(),
                            n.tags().next().is_some(),
                        ),
                        Element::Way(_) | Element::Relation(_) => continue,
                    };
                    nodes.push((id, i64::from(lat), i64::from(lon)));
                    if tagged || members.is_some_and(|m| m.get(id)) {
                        super::write_node(&element, &mut bb, &mut expected).unwrap();
                        written += 1;
                    }
                }
                flush_local(&mut bb, &mut expected).unwrap();

                let (mut bb, mut output, mut seen) = (BlockBuilder::new(), Vec::new(), vec![]);
                let stats =
                    super::rebuild_kept_nodes(&block, &mut bb, &mut output, members, |row| {
                        // The fixtures use the default framing, whose stored
                        // coordinate is the decimicrodegree.
                        seen.push((row.id, row.raw_lat, row.raw_lon));
                        Ok(())
                    })
                    .unwrap();
                flush_local(&mut bb, &mut output).unwrap();

                assert_eq!(seen, nodes, "{name}");
                let read = nodes.len() as u64;
                assert_eq!(
                    (stats.nodes_read, stats.nodes_written, stats.nodes_dropped),
                    (read, written, read - written),
                    "{name}"
                );
                let bytes = |blocks: &[super::OwnedBlock]| -> Vec<Vec<u8>> {
                    blocks.iter().map(|b| b.bytes.clone()).collect()
                };
                assert_eq!(bytes(&output), bytes(&expected), "{name}");
            }
        }
    }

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

    /// A claimed count that overflows a statistic is refused, and the
    /// refused merge leaves the receiver as it was.
    #[test]
    fn stats_merge_refuses_overflow_and_leaves_receiver_intact() {
        let mut stats = super::JoinStats {
            nodes_read: 1,
            ways_written: 7,
            ..super::JoinStats::default()
        };
        let claim = super::JoinStats {
            nodes_read: u64::MAX,
            ways_written: 1,
            ..super::JoinStats::default()
        };
        crate::test_support::assert_err_kind!(
            stats.merge(&claim),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("overflow in nodes_read"),
        );
        assert_eq!((stats.nodes_read, stats.ways_written), (1, 7));
        stats
            .merge(&super::JoinStats {
                nodes_dropped: 2,
                ..super::JoinStats::default()
            })
            .expect("fits");
        assert_eq!(stats.nodes_dropped, 2);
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
