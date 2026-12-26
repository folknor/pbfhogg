//! What both joins of add-locations-to-ways share in writing the located
//! PBF, and the frame around the sparse one ([`run_join`],
//! [`write_indexed`]).

use std::cell::OnceCell;
use std::path::Path;
use std::sync::Arc;

use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::commands::pbf_output::{
    ensure_node_capacity_local, ensure_relation_capacity_local, ensure_way_capacity_local,
};
use crate::commands::way_locations::eager;
use crate::commands::way_locations::sparse::SparseArrayIndex;
use crate::commands::way_locations::store::{NodeStore, NodeStoreBuild};
use crate::commands::way_locations::{SparseNodes, enforce_missing_locations_policy};
use crate::error::{Error, Result};
use crate::idset::IdSet;
use crate::owned::{dense_node_metadata, element_metadata};
use crate::read::input::PinnedInput;
use crate::{Element, ElementKind, MemberId, PrimitiveBlock};

use super::passthrough::{Target, write_output_passthrough};

/// Every block produced for one input blob, with each the writer would
/// refuse cut between elements by the shared cut (`commands/split.rs`).
/// Splicing coordinates grows a way block, so a way blob that framed can
/// come out too large for one blob, and a block carrying a field-5 bitmap
/// can hold more ways than its BlobHeader has room for. A block that fits
/// costs one length comparison. Returns the field-5 bytes written, summed
/// over the final blocks, for the injected-prepass counter.
pub(in crate::commands::altw) fn fit_output(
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
pub(in crate::commands::altw) fn altw_output_facts(
    inject_prepass: bool,
) -> crate::commands::output_header::OutputFacts {
    use crate::commands::output_header::{OutputFacts, Ways};
    OutputFacts::carry(Ways::Located {
        prepass: inject_prepass,
    })
}

/// Relations need no edits; nodes can bypass filtering only when all are kept.
/// Unknown kinds must decode, and ways always need location splicing.
pub(in crate::commands::altw) fn blob_is_passthrough(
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
pub(in crate::commands::altw) fn relation_member_ids(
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

pub(in crate::commands::altw) enum NodeIndex<'a> {
    Sparse(&'a SparseArrayIndex),
    Eager(Lookup<'a>),
    // Keep the reframe wire-format tests independent of a node store.
    #[cfg(test)]
    InMemory(std::collections::HashMap<i64, (i32, i32)>),
}

impl<'a> NodeIndex<'a> {
    /// One worker's view of `store` for one blob.
    pub(in crate::commands::altw) fn of(store: &'a NodeStore, source: &'a Arc<Path>) -> Self {
        match store {
            NodeStore::Referenced(index) => Self::Sparse(index),
            NodeStore::AllNodes(index) => Self::Eager(Lookup {
                index,
                source,
                error: OnceCell::new(),
            }),
        }
    }

    pub(in crate::commands::altw) fn get(&self, node_id: i64) -> Option<(i32, i32)> {
        match self {
            Self::Sparse(index) => index.get(node_id),
            Self::Eager(index) => index.get(node_id),
            #[cfg(test)]
            Self::InMemory(map) => map.get(&node_id).copied(),
        }
    }
}

/// One way blob's view of the all-node store. The shared reframe looks up
/// locations through an Option, so retain the first refusal until that
/// reframe returns. A refused blob never reaches the writer.
pub(in crate::commands::altw) struct Lookup<'a> {
    index: &'a eager::Index,
    source: &'a Arc<Path>,
    error: OnceCell<Error>,
}

impl Lookup<'_> {
    fn get(&self, id: i64) -> Option<(i32, i32)> {
        match self.index.get(id) {
            Ok(coords) => coords,
            Err(candidates) => {
                self.error
                    .get_or_init(|| eager::refused_node(id, candidates, self.source));
                None
            }
        }
    }

    pub(in crate::commands::altw) fn check(&mut self) -> Result<()> {
        self.error.take().map_or(Ok(()), Err)
    }
}

/// What a join wrote, summed blob by blob: what was counted, and apart from it
/// what blobs claim that the run did not make sure of. `add_locations_to_ways`
/// returns the two as they are.
#[derive(Default)]
pub(in crate::commands::altw) struct JoinTotals {
    pub(in crate::commands::altw) counted: JoinStats,
    pub(in crate::commands::altw) claimed: JoinClaims,
}

/// The elements of blobs that a join copied or left out on the word of their
/// indexdata. The code that knows why a blob was not taken apart credits it here
/// or to [`JoinStats`]: here unless its route holds the claim of every such blob
/// exact (reference/indexdata-trust.md).
#[derive(Default)]
pub(in crate::commands::altw) struct JoinClaims {
    pub(in crate::commands::altw) nodes_copied: u64,
    pub(in crate::commands::altw) nodes_dropped: u64,
    pub(in crate::commands::altw) relations_copied: u64,
}

impl JoinClaims {
    /// Credit a node blob copied whole. Claims that do not fit are refused; the
    /// caller locates the refusal at the blob, here and below.
    pub(in crate::commands::altw) fn copy_nodes(&mut self, count: u64) -> Result<()> {
        credit(&mut self.nodes_copied, count, "copied node blobs")
    }

    /// Credit a node blob left out whole.
    pub(in crate::commands::altw) fn drop_nodes(&mut self, count: u64) -> Result<()> {
        credit(&mut self.nodes_dropped, count, "omitted node blobs")
    }

    /// Credit a relation blob copied whole.
    pub(in crate::commands::altw) fn copy_relations(&mut self, count: u64) -> Result<()> {
        credit(&mut self.relations_copied, count, "copied relation blobs")
    }
}

fn credit(total: &mut u64, count: u64, what: &str) -> Result<()> {
    *total = crate::blob_meta::add_claimed(*total, count, what)?;
    Ok(())
}

/// What a join counted, of one blob or of a run. No claim is added here, but one
/// that was held exact, so no sum can overflow. Every node that was read is in
/// either `nodes_written` or `nodes_dropped`.
#[derive(Default)]
pub(in crate::commands::altw) struct JoinStats {
    pub(in crate::commands::altw) nodes_written: u64,
    pub(in crate::commands::altw) nodes_dropped: u64,
    pub(in crate::commands::altw) ways_written: u64,
    pub(in crate::commands::altw) relations_written: u64,
    pub(in crate::commands::altw) missing_locations: u64,
    pub(in crate::commands::altw) blobs_passthrough: u64,
    pub(in crate::commands::altw) blobs_decoded: u64,
}

impl JoinStats {
    /// Add what another blob gave.
    pub(in crate::commands::altw) fn add(&mut self, blob: &JoinStats) {
        self.nodes_written += blob.nodes_written;
        self.nodes_dropped += blob.nodes_dropped;
        self.ways_written += blob.ways_written;
        self.relations_written += blob.relations_written;
        self.missing_locations += blob.missing_locations;
        self.blobs_passthrough += blob.blobs_passthrough;
        self.blobs_decoded += blob.blobs_decoded;
    }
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

/// Pass 0 of add-locations-to-ways: every reference of every way.
///
/// The bytes are walked with `scan_way_refs`, without building a
/// `PrimitiveBlock` (no string table parse, no allocation of group ranges).
/// The last reference of a ring only repeats the first, and is left out, as it
/// is no second use of the node for the injected prepass.
pub(in crate::commands::altw) struct AllWayRefs;

impl crate::commands::way_locations::WayRefs for AllWayRefs {
    /// The references of one way, and the groups of the block.
    type Scratch = (Vec<i64>, Vec<(usize, usize)>);

    fn collect(
        &self,
        block: &[u8],
        (refs_buf, group_starts): &mut Self::Scratch,
        ids: &mut Vec<i64>,
    ) -> Result<crate::element_kind::ElementKindSet> {
        crate::scan::way::scan_way_refs(block, refs_buf, group_starts, |_way_id, refs| {
            let refs = if refs.len() >= 4 && refs.first() == refs.last() {
                &refs[..refs.len() - 1]
            } else {
                refs
            };
            ids.extend_from_slice(refs);
        })
    }
}

/// What a join keeps, adds and accepts.
#[derive(Clone, Copy)]
pub(in crate::commands::altw) struct JoinOptions {
    pub(in crate::commands::altw) keep_untagged_nodes: bool,
    pub(in crate::commands::altw) inject_prepass: bool,
    pub(in crate::commands::altw) ignore_missing_nodes: bool,
    pub(in crate::commands::altw) direct_reads: bool,
    /// Whether the input declares locations on its ways, for the advice of a
    /// refusal.
    pub(in crate::commands::altw) locations_on_ways: bool,
}

/// Whether a join decodes the relations, for their member nodes when it drops
/// untagged ones and for their member ways when it injects the prepass
/// fields. If it does, the claim of every relation blob is held exact; if not,
/// nothing checks them before they are copied.
pub(in crate::commands::altw) fn scans_relations(
    keep_untagged_nodes: bool,
    inject_prepass: bool,
) -> bool {
    !keep_untagged_nodes || inject_prepass
}

/// The ID sets a join's output pass reads, each `None` where the options do
/// not need it.
#[derive(Clone, Copy)]
pub(in crate::commands::altw) struct JoinSets<'a> {
    /// Nodes a relation holds, kept whatever their tags.
    pub(in crate::commands::altw) relation_member_nodes: Option<&'a IdSet>,
    relation_member_ways: Option<&'a IdSet>,
    shared_nodes: Option<&'a IdSet>,
    metrics: &'a inject_metrics::InjectMetrics,
}

/// Run a sparse join around `write`, the pass that fills the store and writes
/// the output: collect the relation members it needs, then publish its
/// counters and apply the missing-location policy.
pub(in crate::commands::altw) fn run_join(
    input: &PinnedInput,
    options: &JoinOptions,
    shared: Option<&IdSet>,
    write: impl FnOnce(JoinSets<'_>) -> Result<JoinTotals>,
    host: &crate::host::Entered<'_>,
) -> Result<JoinTotals> {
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
    enforce_missing_locations_policy(
        stats.counted.missing_locations,
        options.ignore_missing_nodes,
        options.locations_on_ways,
    )?;
    Ok(stats)
}

/// The output pass over an indexed input ([`run_join`]'s `write`): build the
/// store `nodes` chose and write the located ways, with the rest of the file,
/// to `target`.
#[allow(clippy::too_many_arguments)]
pub(in crate::commands::altw) fn write_indexed(
    input: &PinnedInput,
    target: &Target<'_>,
    nodes: SparseNodes,
    sets: JoinSets<'_>,
    options: &JoinOptions,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<JoinTotals> {
    let store = NodeStoreBuild::create(nodes, scratch, host)?;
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
pub(in crate::commands::altw) mod inject_metrics {
    use std::sync::atomic::Ordering::Relaxed;

    /// One blob's field-20 tally, accumulated by a single worker without
    /// atomics. Reset at the start of every way-blob reframe, so a blob
    /// that fails part-way never leaks its partial count into the next.
    #[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::commands::altw) struct PinTally {
        pinned_refs: u64,
        field20_ways: u64,
    }

    impl PinTally {
        /// Fold one way's field-20 pin bitmap: total set bits into
        /// `pinned_refs`, and one into `field20_ways` when any bit is set.
        /// A full-width all-zero bitmap is not emitted and counts nothing.
        #[inline]
        pub(in crate::commands::altw) fn record_way(&mut self, pins: &[u8]) {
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
        pub(in crate::commands::altw) struct InjectMetrics {
            pinned_refs => "altw_pinned_refs",
            field20_ways => "altw_field20_ways_emitted",
            field5_bytes => "altw_field5_bytes",
        }
    }

    impl InjectMetrics {
        /// Publish one successfully reframed way blob: its pin tally and
        /// the length of its field-5 payload. A blob with no pinned refs
        /// touches only the field-5 total.
        pub(in crate::commands::altw) fn record_blob(&self, pins: PinTally, field5_bytes: usize) {
            if pins.pinned_refs > 0 {
                self.pinned_refs.fetch_add(pins.pinned_refs, Relaxed);
                self.field20_ways.fetch_add(pins.field20_ways, Relaxed);
            }
            self.field5_bytes.fetch_add(field5_bytes as u64, Relaxed);
        }

        /// Emit the four injected-prepass counters. `member_ways` is the
        /// size of the relation member-way IdSet, computed by the caller.
        pub(in crate::commands::altw) fn emit(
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

/// The sidecar counters. Those of elements have counted and claimed ones together,
/// as in earlier records, so they are estimates and saturate.
fn emit_stats_counters(totals: &JoinTotals, invocation: &crate::host::Recorder) {
    let JoinTotals {
        counted: stats,
        claimed,
    } = totals;
    let written = stats.nodes_written.saturating_add(claimed.nodes_copied);
    let dropped = stats.nodes_dropped.saturating_add(claimed.nodes_dropped);
    let relations = stats
        .relations_written
        .saturating_add(claimed.relations_copied);
    invocation.counter("altw_nodes_read", written.saturating_add(dropped));
    invocation.counter("altw_nodes_written", written);
    invocation.counter("altw_nodes_dropped", dropped);
    invocation.counter("altw_ways_written", stats.ways_written);
    invocation.counter("altw_relations_written", relations);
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
pub(in crate::commands::altw) fn rebuild_kept_nodes(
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
pub(in crate::commands::altw) fn process_block(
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
    stats.nodes_dropped = nodes_read - stats.nodes_written;

    Ok(stats)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::block_builder::{BlockBuilder, OwnedBlock};
    use crate::commands::pbf_output::flush_local;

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
                    (stats.nodes_written, stats.nodes_dropped),
                    (written, read - written),
                    "{name}"
                );
                let bytes = |blocks: &[OwnedBlock]| -> Vec<Vec<u8>> {
                    blocks.iter().map(|b| b.bytes.clone()).collect()
                };
                assert_eq!(bytes(&output), bytes(&expected), "{name}");
            }
        }
    }

    /// Each claimed figure has to fit on its own, whatever the others are.
    #[test]
    fn claims_have_to_fit_one_by_one() {
        let mut claims = super::JoinClaims::default();
        claims.copy_nodes(u64::MAX).expect("fits");
        claims.drop_nodes(u64::MAX).expect("fits");
        claims.copy_relations(u64::MAX).expect("fits");
        crate::test_support::assert_err_kind!(
            claims.drop_nodes(1),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("omitted node blobs"),
        );
        assert_eq!(claims.nodes_dropped, u64::MAX);
    }
}
