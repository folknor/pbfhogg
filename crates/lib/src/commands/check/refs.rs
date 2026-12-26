//! Validate referential integrity in a PBF file. Equivalent to `osmium check-refs`.

use crate::counters::Stopwatch;

use crate::{ElementId, ElementKind, MemberId};

use crate::error::Result;
use crate::idset::{AtomicWordBatch, IdSet};
use crate::read::input::{InputFile, InputSource};
use crate::read::project_ids::{IdScratch, KindIds, SpanSource};
use crate::read::project_spans::{RelationSpan, RelationSpans, WaySpan, WaySpans};
use crate::retention::ScratchRetention;
use crate::scan::classify::{
    PhasedRest, ScheduledBlob, parallel_project_phase, run_stream_unordered,
};
use crate::tunables::{NODE_ID_FLOOR, RELATION_ID_FLOOR, WAY_ID_FLOOR};

/// A reference to an element that is not in the file.
///
/// As text it is the two elements, such as `n123 in w456`.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingReference {
    /// The element that is not there.
    pub missing: ElementId,
    /// The way or relation that refers to it.
    pub referenced_by: ElementId,
}

impl std::fmt::Display for MissingReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} in {}", self.missing, self.referenced_by)
    }
}

/// How much is missing, of one kind, from the ways or from the relations.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MissingCount {
    /// How many elements are missing, each counted once. A node that is missing
    /// both from a way and from a relation counts in both numbers.
    pub elements: u64,
    /// How many references there are to them. A way that uses a missing node
    /// twice counts twice.
    pub references: u64,
}

/// What [`check_references`] found out about the members of relations.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationReferences {
    /// How many relations there are.
    pub relations: u64,
    /// The nodes that are members and are not in the file.
    pub missing_nodes: MissingCount,
    /// The ways that are members and are not in the file.
    pub missing_ways: MissingCount,
    /// The relations that are members and are not in the file.
    pub missing_relations: MissingCount,
}

/// What [`check_references`] found.
#[must_use = "a file that fails a check is not an error"]
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct ReferenceReport {
    /// How many nodes there are.
    pub nodes: u64,
    /// How many ways there are.
    pub ways: u64,
    /// The nodes that ways use and that are not in the file.
    pub missing_nodes: MissingCount,
    /// The relations and their members, or `None` if
    /// [`relations`](CheckReferencesOptions::relations) was off.
    pub relations: Option<RelationReferences>,
    /// Some of the missing references, up to
    /// [`max_violations`](CheckReferencesOptions::max_violations).
    ///
    /// They are in no particular order. If there are more, which ones are here
    /// can differ from run to run. An element that refers twice to the same
    /// missing one can be here twice.
    pub missing: Vec<MissingReference>,
}

impl super::CheckOutcome<ReferenceReport> {
    /// Whether the check was made to its end and [found nothing
    /// missing](ReferenceReport::passed).
    #[must_use]
    pub fn passed(&self) -> bool {
        self.report().is_some_and(ReferenceReport::passed)
    }
}

impl ReferenceReport {
    /// Whether nothing is missing of what was checked. Without
    /// [`relations`](CheckReferencesOptions::relations), that is the nodes of
    /// ways.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.missing_nodes.elements == 0
            && self.relations.is_none_or(|relations| {
                relations.missing_nodes.elements == 0
                    && relations.missing_ways.elements == 0
                    && relations.missing_relations.elements == 0
            })
    }
}

/// Per-way-blob classify result. Its retained references follow the contents
/// of that input blob. Streamed back to the main thread for merge.
#[derive(Default)]
pub(super) struct WayBlobResult {
    way_count: u64,
    overflow_ids: Vec<i64>,
    way_refs_checked: u64,
    /// Missing node refs in this blob, counted before `missing_node_refs`
    /// is deduplicated.
    missing_node_ref_occurrences: u64,
    /// The distinct missing node IDs, sorted (`sort_dedup`).
    missing_node_refs: Vec<i64>,
    /// The described ones, up to the limit.
    missing_refs: Vec<MissingReference>,
}

/// Per-relation-blob classify result. The two missing-ID vectors are sorted
/// and deduplicated like `WayBlobResult::missing_node_refs`, their
/// occurrences counted first.
#[derive(Default)]
pub(super) struct RelBlobResult {
    relation_count: u64,
    overflow_ids: Vec<i64>,
    rel_node_members_checked: u64,
    rel_way_members_checked: u64,
    rel_rel_members_deferred: u64,
    missing_node_member_occurrences: u64,
    missing_way_ref_occurrences: u64,
    missing_node_members: Vec<i64>,
    missing_way_refs: Vec<i64>,
    deferred_relation_refs: Vec<i64>,
    /// Parallel to `deferred_relation_refs`, populated only
    /// when references are described.
    deferred_relation_ref_sources: Vec<i64>,
    /// The described ones, up to the limit.
    missing_refs: Vec<MissingReference>,
}

/// Options of [`check_references`].
#[derive(Debug, Clone, Copy)]
pub struct CheckReferencesOptions {
    /// Check the members of relations too, not only the nodes of ways.
    ///
    /// This is off by default, since a file with a part of the world usually
    /// lacks members of some relations.
    pub relations: bool,
    /// How many missing references to describe in
    /// [`missing`](ReferenceReport::missing). `None` is all, `Some(0)` none,
    /// and the default 100. All are counted.
    ///
    /// Unless this is `Some(0)`, a check of relations remembers which relation
    /// each member that is a relation belongs to, however low the number is.
    pub max_violations: Option<usize>,
    /// Decode every blob, instead of trusting what its indexdata says it holds.
    ///
    /// [`check_references`] says what trusting it can cost. This option costs
    /// time: the blobs with relations are then decoded even where
    /// [`relations`](Self::relations) is off, and some blobs with missing
    /// references are decoded again.
    pub distrust_blob_indexes: bool,
    /// Accepted and has no effect: the check reads only through the schedule
    /// walk and the parallel readers' unaligned blob preads. Kept as the
    /// place O_DIRECT reaches once those reads take it.
    #[doc(hidden)]
    pub direct_reads: bool,
}

impl Default for CheckReferencesOptions {
    fn default() -> Self {
        Self {
            relations: false,
            max_violations: Some(crate::tunables::CHECK_MAX_VIOLATIONS),
            distrust_blob_indexes: false,
            direct_reads: false,
        }
    }
}

fn node(id: i64) -> ElementId {
    ElementId {
        kind: ElementKind::Node,
        id,
    }
}

fn way_id(id: i64) -> ElementId {
    ElementId {
        kind: ElementKind::Way,
        id,
    }
}

fn relation_id(id: i64) -> ElementId {
    ElementId {
        kind: ElementKind::Relation,
        id,
    }
}

/// Sort and deduplicate one blob's missing IDs in the worker, so the serial
/// merge inserts each distinct ID once and in order.
fn sort_dedup(ids: &mut Vec<i64>) {
    ids.sort_unstable();
    ids.dedup();
}

/// A relation member of a type the check cannot resolve against any of its
/// sets. Passing it unchecked would certify a reference nobody looked at.
#[cold]
fn unknown_member_error(rid: i64, raw_type: i32, id: i64) -> crate::Error {
    crate::Error::invalid_data(format!(
        "r{rid} has member {id} of unsupported member type {raw_type}; the \
         reference check resolves only node, way and relation members"
    ))
}

fn append_capped_missing_refs(
    target: &mut Vec<MissingReference>,
    entries: impl IntoIterator<Item = MissingReference>,
    limit: Option<usize>,
) {
    let remaining = limit.map_or(usize::MAX, |limit| limit.saturating_sub(target.len()));
    target.extend(entries.into_iter().take(remaining));
}

/// Check that the elements that ways and relations refer to are in the file.
///
/// By default this checks the nodes of ways. With
/// [`relations`](CheckReferencesOptions::relations) it checks the members of
/// relations too.
///
/// A file that lacks elements is not broken: it can be a part of a larger one.
/// But what draws or measures its ways needs all of their nodes.
///
/// # Input
///
/// The input is read by position, so it cannot be a pipe. It can be in any
/// order, and needs no indexdata. It is opened once.
///
/// If it has indexdata, the check takes the kind of element that each blob
/// holds from there:
///
/// - It stops at a blob that it decodes and that holds another kind. The
///   outcome is then [`Stopped`](super::CheckOutcome::Stopped).
/// - Without [`relations`](CheckReferencesOptions::relations), a blob that
///   claims to hold relations is not decoded. If the claim is false, ways in it
///   go unchecked and nodes in it count as missing, so the outcome can be wrong
///   either way.
///
/// [`distrust_blob_indexes`](CheckReferencesOptions::distrust_blob_indexes)
/// makes the check go by the elements alone. It stops at a file of which only
/// some blobs have indexdata, whatever the options.
///
/// # Memory
///
/// The check remembers which IDs there are, with one bit for each number in the
/// ranges that are used. For nodes that can be more than a gigabyte, and not only
/// for the whole planet: the IDs in a part of it are as high, and spread as wide.
/// With [`relations`](CheckReferencesOptions::relations) it also keeps every
/// member that is a relation until the end.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidData`](crate::ErrorKind::InvalidData): a relation has a member
///   that is neither a node nor a way nor a relation. Only with
///   [`relations`](CheckReferencesOptions::relations).
///
/// # Example
///
/// Tell whether every way has all of its nodes.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{CheckOutcome, CheckReferencesOptions, check_references};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let options = CheckReferencesOptions::default();
/// match check_references(Path::new("extract.osm.pbf"), &options, host)? {
///     CheckOutcome::Complete(report) => {
///         let missing = report.missing_nodes;
///         println!("{} nodes missing, used {} times", missing.elements, missing.references);
///         for reference in &report.missing {
///             println!("{reference}");
///         }
///     }
///     CheckOutcome::Stopped(stopped) => println!("cannot tell: {stopped}"),
/// }
/// # Ok(())
/// # }
/// ```
// One header walk sorts the blobs by kind. The node phase reads the node
// blobs as the walk publishes them (`stream_node_phase`, on the unordered
// pool `parallel_project_phase` runs), while the walk records the way and
// relation blobs; each later phase dispatches through
// `parallel_project_phase` once the walk has ended. A refusal from the
// walk outranks every phase error, a defect in pbfhogg excepted. Workers pread
// and decompress each blob and validate it through a projection on the block
// validator instead of building a block (`read::project_ids`: the node IDs,
// each way's ID and `refs` position, each relation's ID and member-array
// positions). The projection checks framing, array lengths, string-table
// UTF-8 and kind claims. Only after the blob is accepted does the worker
// replay what the projection recorded, in element-walk order, through the
// same checks the element walk ran (shared-set insertion, the
// unknown-member refusal, missing references), so a blob's first refusal is the one the walk
// found first. The main thread merges per-blob results in completion order.
//
// On an indexed file, phase 1 reads the node blobs and writes `node_ids` via
// a word batch per blob. Phase 2 reads the way blobs, checks their refs
// against `node_ids` and, under `check_relations`, writes `way_ids`. Phase 3
// (only under `check_relations`) reads the relation blobs, checks their
// members against both and populates `relation_ids`. Forward
// relation-relation references are deferred to a post-pass when
// `relation_ids` is complete.
//
// # Unindexed input
//
// A blob without indexdata could hold any kind, and a way cannot be judged
// before every node is in `node_ids`. Rather than read such a blob in every
// phase, an unindexed file is read once by a combined phase that records
// node IDs, ways and (under `check_relations`) relations in one validation
// pass, and replays each accepted blob's nodes, then its ways, then its
// relations, each way's and relation's ID inserted as it is judged. A
// reference found in its set is final, since the sets only grow and only
// accepted elements enter them. A miss is not, as the node blob holding the
// target may not have been replayed yet (or holds an ID above the
// pre-allocation, which joins the set only after the phase), so a blob whose
// way judgement found any missing reference has that judgement dropped
// whole and is read again by phase 2, after `node_ids` is complete; one
// whose relation judgement missed a node or way member likewise by phase 3.
// The refusal of an unknown member type does not depend on order, so it
// stands wherever it is met.
// A sorted file re-reads only the blobs whose references raced the blobs
// still being replayed and the blobs with references that are missing in
// fact; no blob is read more than once per phase, so no order costs more
// than reading every blob in every phase would.
//
// # Planet-scale memory usage
//
// Uses `IdSet` for all three ID sets, each reserved as a bitset over the
// ID range `check::id_alloc_bound` chooses from the file's size (at least
// the live-OSM range for the kind) and grown after each phase by the
// IDs above it, which the phase's merge collects into a side set as results
// arrive. The node set is about 1.6 GB, ways about 175 MB and relations
// about 3 MB.
//
// Missing node and way references go into one `IdSet` per reported
// category, so their cost follows the range of missing IDs, not the number
// of missing references: a ways-only planet, every ref missing, costs about
// one node-range bitset. Workers keep the `Vec` push in their hot loop and
// sort and deduplicate each blob's misses; the serial merge inserts them
// (the push-then-drain shape `reference/performance/classify.md` records,
// never a set insertion per element). A file with no missing references
// allocates nothing for them.
//
// Two stores still grow with occurrences. Relation-to-relation members are
// deferred until every relation ID is known, one `i64` each (plus their
// source when references are described); a valid file holds few, but nothing bounds
// them. And `max_violations` caps retained details only when set: `None`
// keeps one per missing occurrence.
//
// # Negative IDs
//
// A negative ID is checked like any other: the sets are signed. No
// pre-allocation covers a negative, so every negative element ID takes the
// path an ID above the allocation takes (the phase's side set, merged after
// the phase), and on an unindexed file a reference to a negative element
// that the combined phase met before the merge is judged again by the next
// phase, as one above the allocation is. A positive-only file pays nothing
// for this. A member of an unknown type is refused, since no set can
// resolve it.
//
// # What a phase reads
//
// Node IDs; each way's ID and node refs; each relation's ID and member IDs
// and types. Coordinates, tags, metadata and roles supply no values to
// the verdict. The projection checks their outer framing and countable
// packed arrays.
//
// # Input
//
// Opened once (the schedule walk, whose descriptor the worker pools
// preread), so this takes no pin of its own; a caller that composes it with
// other checks on the same input pins once and hands the pin here, and the
// walk opens through it. That walk reads by position, so the input has to be
// seekable: a FIFO is not checked.
//
// # Kind claims
//
// Each phase reads the blobs whose indexdata claims its kind, and a decoded
// element of another kind in one of them stops the check
// (`CheckOutcome::Stopped`): the phase that needed that element never reads
// the blob. A blob claiming relations is decoded only under
// `check_relations`, so without it a lie there goes unseen; a run that
// distrusts the indexdata takes the unindexed route for every file
// (`KindClaims::Ignored`). An unindexed blob claims
// nothing, and the combined phase takes each element by its own kind.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn check_references<'a>(
    input: impl Into<InputSource<'a>>,
    options: &CheckReferencesOptions,
    host: &crate::host::Host,
) -> Result<super::CheckOutcome<ReferenceReport>> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation
        .decided(|| super::CheckOutcome::stop_on_finding(check_refs_inner(input, options, host)))
}

/// What judging a blob's ways and relations needs besides the sets.
#[derive(Clone, Copy)]
pub(super) struct Judge {
    pub(super) check_relations: bool,
    /// How many missing references to describe.
    pub(super) limit: Option<usize>,
}

impl Judge {
    pub(super) fn new(options: &CheckReferencesOptions) -> Self {
        Self {
            check_relations: options.relations,
            limit: options.max_violations,
        }
    }

    /// Whether any missing reference is described.
    fn keeps_details(self) -> bool {
        self.limit != Some(0)
    }

    /// Whether a missing reference found with `retained` details already
    /// held is retained as one more.
    fn keeps_detail(self, retained: usize) -> bool {
        super::has_room(retained, self.limit)
    }
}

/// The ID sets every judgement reads, and the phases write.
pub(super) struct Sets {
    pub(super) nodes: IdSet,
    pub(super) ways: IdSet,
    pub(super) relations: IdSet,
}

impl Sets {
    /// The three sets, reserved over the ranges `check::id_alloc_bound`
    /// chooses from `file_len`, the size the header walker captured when it
    /// opened the file every phase reads (no claim, and no stat that could
    /// fail or describe another file). The way and relation sets only under
    /// `check_relations`.
    pub(super) fn allocate(file_len: u64, judge: Judge) -> Self {
        let mut sets = Sets {
            nodes: IdSet::new(),
            ways: IdSet::new(),
            relations: IdSet::new(),
        };
        sets.nodes
            .pre_allocate(super::id_alloc_bound(NODE_ID_FLOOR, file_len));
        if judge.check_relations {
            sets.ways
                .pre_allocate(super::id_alloc_bound(WAY_ID_FLOOR, file_len));
            sets.relations
                .pre_allocate(super::id_alloc_bound(RELATION_ID_FLOOR, file_len));
        }
        sets
    }
}

/// The blobs each phase of a reference check read, for its structural
/// counters.
pub(super) struct PhaseBlobs {
    pub(super) node: u64,
    pub(super) unindexed: u64,
    pub(super) way: u64,
    pub(super) relation: u64,
}

/// Insert one accepted blob's node IDs into `node_ids`, returning how many
/// there were and those the pre-allocation does not cover (above it, or
/// negative), for the serial merge. The last word is published when the
/// batch drops, before the combined phase checks this blob's ways.
/// Planet wall was within 3% after word batching. Revisit additional
/// insertion workers only if replay itself is measured to bound a check.
pub(super) fn replay_nodes(
    scratch: &IdScratch,
    source: &(impl SpanSource + ?Sized),
    node_ids: &IdSet,
) -> Result<(u64, Vec<i64>)> {
    let mut count: u64 = 0;
    let mut overflow = Vec::new();
    let mut batch = AtomicWordBatch::new(node_ids);
    // The scratch may hold other kinds' IDs too (the default pair's
    // unindexed pass records relation IDs for the ID check beside them).
    scratch.each(source, |kind, id| {
        if kind != ElementKind::Node {
            return Ok(());
        }
        if !batch.insert(id) {
            overflow.push(id);
        }
        count += 1;
        Ok(())
    })?;
    Ok((count, overflow))
}

/// Judge one accepted blob's ways, in element-walk order: each way's ID into
/// `way_ids` (under `check_relations`), then its refs against `node_ids`.
/// The way batch drops before the combined phase checks this blob's relations.
pub(super) fn judge_ways(
    ways: &[WaySpan],
    source: &(impl SpanSource + ?Sized),
    sets: &Sets,
    judge: Judge,
) -> Result<WayBlobResult> {
    let mut r = WayBlobResult::default();
    let mut way_ids = AtomicWordBatch::new(&sets.ways);
    for way in ways {
        let wid = way.id;
        // Way IDs are tracked only for the relation phase.
        if judge.check_relations && !way_ids.insert(wid) {
            r.overflow_ids.push(wid);
        }
        r.way_count += 1;
        for nref in way.refs(source)? {
            r.way_refs_checked += 1;
            if !sets.nodes.get(nref) {
                r.missing_node_refs.push(nref);
                if judge.keeps_detail(r.missing_refs.len()) {
                    r.missing_refs.push(MissingReference {
                        missing: node(nref),
                        referenced_by: way_id(wid),
                    });
                }
            }
        }
    }
    r.missing_node_ref_occurrences = r.missing_node_refs.len() as u64;
    sort_dedup(&mut r.missing_node_refs);
    Ok(r)
}

/// Judge one accepted blob's relations, in element-walk order: each
/// relation's ID into `relation_ids`, then its node and way members against
/// their sets, its relation members deferred.
pub(super) fn judge_relations(
    relations: &[RelationSpan],
    source: &(impl SpanSource + ?Sized),
    sets: &Sets,
    judge: Judge,
) -> Result<RelBlobResult> {
    let mut r = RelBlobResult::default();
    let mut relation_ids = AtomicWordBatch::new(&sets.relations);
    for rel in relations {
        let rid = rel.id;
        if !relation_ids.insert(rid) {
            r.overflow_ids.push(rid);
        }
        r.relation_count += 1;
        for member in rel.members(source)? {
            match member {
                MemberId::Node(id) => {
                    r.rel_node_members_checked += 1;
                    if !sets.nodes.get(id) {
                        r.missing_node_members.push(id);
                        if judge.keeps_detail(r.missing_refs.len()) {
                            r.missing_refs.push(MissingReference {
                                missing: node(id),
                                referenced_by: relation_id(rid),
                            });
                        }
                    }
                }
                MemberId::Way(id) => {
                    r.rel_way_members_checked += 1;
                    if !sets.ways.get(id) {
                        r.missing_way_refs.push(id);
                        if judge.keeps_detail(r.missing_refs.len()) {
                            r.missing_refs.push(MissingReference {
                                missing: way_id(id),
                                referenced_by: relation_id(rid),
                            });
                        }
                    }
                }
                MemberId::Relation(id) => {
                    r.rel_rel_members_deferred += 1;
                    r.deferred_relation_refs.push(id);
                    // Every deferred reference keeps its source, uncapped:
                    // which of them turn out missing is known only after
                    // the relation phase.
                    if judge.keeps_details() {
                        r.deferred_relation_ref_sources.push(rid);
                    }
                }
                // A member type this check has no set to resolve against (a
                // newer producer's, or a corrupt one). Skipping it would pass
                // a reference nobody checked.
                MemberId::Unknown(raw_type, id) => {
                    return Err(unknown_member_error(rid, raw_type, id));
                }
            }
        }
    }
    r.missing_node_member_occurrences = r.missing_node_members.len() as u64;
    r.missing_way_ref_occurrences = r.missing_way_refs.len() as u64;
    sort_dedup(&mut r.missing_node_members);
    sort_dedup(&mut r.missing_way_refs);
    Ok(r)
}

/// Everything the serial merges accumulate, and the side sets holding each
/// kind's IDs above its pre-allocation until its phase ends.
#[derive(Default)]
pub(super) struct Tally {
    node_count: u64,
    way_count: u64,
    relation_count: u64,
    // One set per reported category - `total_missing` sums the categories,
    // so a node missing from a way and from a relation counts in both. The
    // merge inserts each blob's distinct missing IDs, so memory follows the
    // missing ID range rather than the reference count: a ways-only file,
    // where every ref is missing, used to retain 8 bytes per reference.
    missing_nodes_in_ways: IdSet,
    missing_ways_in_relations: IdSet,
    missing_nodes_in_relations: IdSet,
    missing_node_refs_occurrences: u64,
    missing_way_refs_occurrences: u64,
    missing_node_members_occurrences: u64,
    deferred_relation_refs: Vec<i64>,
    deferred_relation_ref_sources: Vec<i64>,
    missing_refs: Vec<MissingReference>,
    way_refs_checked: u64,
    rel_node_members_checked: u64,
    rel_way_members_checked: u64,
    rel_rel_members_deferred: u64,
    pub(super) node_overflow: IdSet,
    pub(super) way_overflow: IdSet,
    pub(super) relation_overflow: IdSet,
}

impl Tally {
    // Each phase inserts IDs above its pre-allocation into a side set from
    // its serial merge and moves it into the kind's own set after the join
    // (see `check::insert_overflow_ids`).
    pub(super) fn merge_nodes(
        &mut self,
        count: u64,
        overflow_ids: Vec<i64>,
        host: &crate::host::Entered<'_>,
    ) {
        super::insert_overflow_ids(&mut self.node_overflow, overflow_ids, host);
        self.node_count += count;
    }

    pub(super) fn merge_ways(
        &mut self,
        r: WayBlobResult,
        judge: Judge,
        host: &crate::host::Entered<'_>,
    ) {
        super::insert_overflow_ids(&mut self.way_overflow, r.overflow_ids, host);
        self.way_count += r.way_count;
        self.way_refs_checked += r.way_refs_checked;
        self.missing_node_refs_occurrences += r.missing_node_ref_occurrences;
        for id in r.missing_node_refs {
            self.missing_nodes_in_ways.insert(id);
        }
        append_capped_missing_refs(&mut self.missing_refs, r.missing_refs, judge.limit);
    }

    pub(super) fn merge_relations(
        &mut self,
        r: RelBlobResult,
        judge: Judge,
        host: &crate::host::Entered<'_>,
    ) {
        super::insert_overflow_ids(&mut self.relation_overflow, r.overflow_ids, host);
        self.relation_count += r.relation_count;
        self.rel_node_members_checked += r.rel_node_members_checked;
        self.rel_way_members_checked += r.rel_way_members_checked;
        self.rel_rel_members_deferred += r.rel_rel_members_deferred;
        self.missing_node_members_occurrences += r.missing_node_member_occurrences;
        self.missing_way_refs_occurrences += r.missing_way_ref_occurrences;
        for id in r.missing_node_members {
            self.missing_nodes_in_relations.insert(id);
        }
        for id in r.missing_way_refs {
            self.missing_ways_in_relations.insert(id);
        }
        self.deferred_relation_refs.extend(r.deferred_relation_refs);
        self.deferred_relation_ref_sources
            .extend(r.deferred_relation_ref_sources);
        append_capped_missing_refs(&mut self.missing_refs, r.missing_refs, judge.limit);
    }
}

/// Phase 1 of an indexed file: the node blobs into `node_ids`, read as the
/// header walk publishes them.
fn node_phase(
    file: &InputFile,
    entries: &mut (dyn Iterator<Item = ScheduledBlob> + Send),
    ready: &crate::read::header_walker::Admission,
    sets: &Sets,
    tally: &mut Tally,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    run_stream_unordered(
        file,
        entries,
        None,
        IdScratch::default,
        |buffer, scratch| {
            scratch.lend(|scratch| {
                let (KindIds { .. }, accepted) = buffer
                    .project_ids_and_refs(|_, _| KindIds::of(ElementKind::Node, &mut *scratch))?;
                replay_nodes(scratch, &accepted, &sets.nodes)
            })
        },
        |_, _, (count, overflow_ids)| tally.merge_nodes(count, overflow_ids, host),
        host,
        Some(ready),
    )
}

/// Phase 2: the way blobs (an indexed file's, or the unindexed blobs the
/// combined phase could not judge), after `node_ids` is complete.
fn way_phase(
    file: &InputFile,
    schedule: &[ScheduledBlob],
    sets: &Sets,
    judge: Judge,
    tally: &mut Tally,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    parallel_project_phase(
        file,
        schedule,
        None,
        Vec::new,
        |_, buffer, ways| -> Result<WayBlobResult> {
            let ways = ScratchRetention(ways);
            let ways = &mut *ways.0;
            let (WaySpans { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| WaySpans::new(None, &mut *ways))?;
            judge_ways(ways, &accepted, sets, judge)
        },
        |_seq, r| tally.merge_ways(r, judge, host),
        host,
    )
}

/// Phase 3: the relation blobs (an indexed file's, or the unindexed blobs
/// the combined phase could not judge), after `node_ids` and `way_ids` are
/// complete.
fn relation_phase(
    file: &InputFile,
    schedule: &[ScheduledBlob],
    sets: &Sets,
    judge: Judge,
    tally: &mut Tally,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    parallel_project_phase(
        file,
        schedule,
        None,
        Vec::new,
        |_, buffer, relations| -> Result<RelBlobResult> {
            let relations = ScratchRetention(relations);
            let relations = &mut *relations.0;
            let (RelationSpans { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| RelationSpans::new(&mut *relations))?;
            judge_relations(relations, &accepted, sets, judge)
        },
        |_seq, r| tally.merge_relations(r, judge, host),
        host,
    )
}

/// A worker's scratch for the combined phase: one projection's worth each.
#[derive(Default)]
struct UnindexedScratch {
    ids: IdScratch,
    ways: Vec<WaySpan>,
    relations: Vec<RelationSpan>,
}

/// One kind's judgement of an unindexed blob in the combined phase.
enum Judged<R> {
    /// The blob holds none of the kind (or the run does not judge it).
    Absent,
    /// Every reference resolved, so the judgement is final.
    Final(R),
    /// A reference missed while its target may not yet have been in its
    /// set: the judgement is dropped and the blob read again by the kind's
    /// phase.
    Again,
}

/// What the combined phase found in one unindexed blob.
pub(super) struct UnindexedBlobResult {
    node_count: u64,
    node_overflow: Vec<i64>,
    ways: Judged<WayBlobResult>,
    relations: Judged<RelBlobResult>,
}

/// Judge one accepted unindexed blob for the combined phase: its node IDs
/// (from `ids`, other kinds there skipped) inserted, its ways and (from
/// `relations`, recorded only under `check_relations`) relations judged
/// against the sets as they stand, each judgement with a miss marked to be
/// made again. The one rule both the reference check alone and the default
/// pair apply to an unindexed blob.
pub(super) fn judge_unindexed(
    ids: &IdScratch,
    ways: &[WaySpan],
    relations: &[RelationSpan],
    source: &(impl SpanSource + ?Sized),
    sets: &Sets,
    judge: Judge,
) -> Result<UnindexedBlobResult> {
    let (node_count, node_overflow) = replay_nodes(ids, source, &sets.nodes)?;
    let ways = if ways.is_empty() {
        Judged::Absent
    } else {
        let r = judge_ways(ways, source, sets, judge)?;
        if r.missing_node_ref_occurrences > 0 {
            Judged::Again
        } else {
            Judged::Final(r)
        }
    };
    let relations = if !judge.check_relations || relations.is_empty() {
        Judged::Absent
    } else {
        let r = judge_relations(relations, source, sets, judge)?;
        if r.missing_node_member_occurrences + r.missing_way_ref_occurrences > 0 {
            Judged::Again
        } else {
            Judged::Final(r)
        }
    };
    Ok(UnindexedBlobResult {
        node_count,
        node_overflow,
        ways,
        relations,
    })
}

/// The blobs of an unindexed file whose way or relation judgement the
/// combined phase dropped, by blob position, gathered by its serial merge.
#[derive(Default)]
pub(super) struct Again {
    ways: Vec<usize>,
    relations: Vec<usize>,
}

impl Again {
    /// Merge blob `seq`'s combined-phase result into `tally`, noting the
    /// judgements to make again.
    pub(super) fn merge(
        &mut self,
        seq: usize,
        r: UnindexedBlobResult,
        tally: &mut Tally,
        judge: Judge,
        host: &crate::host::Entered<'_>,
    ) {
        tally.merge_nodes(r.node_count, r.node_overflow, host);
        match r.ways {
            Judged::Absent => {}
            Judged::Final(w) => tally.merge_ways(w, judge, host),
            Judged::Again => self.ways.push(seq),
        }
        match r.relations {
            Judged::Absent => {}
            Judged::Final(rel) => tally.merge_relations(rel, judge, host),
            Judged::Again => self.relations.push(seq),
        }
    }

    /// The way and relation blobs to read again, completion order back to
    /// file order, which the next phases' read-ahead advice coalesces.
    pub(super) fn into_schedules(
        self,
        blobs: &[ScheduledBlob],
    ) -> (Vec<ScheduledBlob>, Vec<ScheduledBlob>) {
        let again = |mut positions: Vec<usize>| -> Vec<ScheduledBlob> {
            positions.sort_unstable();
            positions.into_iter().map(|p| blobs[p]).collect()
        };
        (again(self.ways), again(self.relations))
    }
}

/// The combined phase of an unindexed file (see `check_references`, "Unindexed
/// input"): every blob read once, its nodes inserted and its ways and
/// relations judged against the sets as they stand. Returns the blobs whose
/// way and whose relation judgements have to be made again, in file order.
fn unindexed_phase(
    file: &InputFile,
    blobs: &[ScheduledBlob],
    sets: &Sets,
    judge: Judge,
    tally: &mut Tally,
    host: &crate::host::Entered<'_>,
) -> Result<(Vec<ScheduledBlob>, Vec<ScheduledBlob>)> {
    let mut again = Again::default();
    parallel_project_phase(
        file,
        blobs,
        None,
        UnindexedScratch::default,
        |_, buffer, scratch| -> Result<UnindexedBlobResult> {
            let UnindexedScratch {
                ids,
                ways,
                relations,
            } = scratch;
            let ways = ScratchRetention(ways);
            let relations = ScratchRetention(relations);
            let ways = &mut *ways.0;
            let relations = &mut *relations.0;
            ids.lend(|ids| {
                let (_, accepted) = buffer.project_ids_and_refs(|_, _| {
                    (
                        (
                            KindIds::of(ElementKind::Node, &mut *ids),
                            WaySpans::new(None, &mut *ways),
                        ),
                        judge
                            .check_relations
                            .then(|| RelationSpans::new(&mut *relations)),
                    )
                })?;
                judge_unindexed(ids, ways, relations, &accepted, sets, judge)
            })
        },
        |seq, r| again.merge(seq, r, tally, judge, host),
        host,
    )?;
    Ok(again.into_schedules(blobs))
}

#[allow(clippy::too_many_lines)]
pub(super) fn check_refs_inner(
    input: InputSource<'_>,
    opts: &CheckReferencesOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ReferenceReport> {
    let judge = Judge::new(opts);
    // `opts.direct_reads` is accepted and has no effect: every read here
    // is the schedule walk or a `parallel_project_phase` pread of an
    // unaligned blob range, neither of which takes O_DIRECT. The field stays
    // as plumbing for when those reads honour it. The CLI refuses
    // `--direct-io` where no selected check reads it, and beside the ID or
    // index check passes it here unread.

    host.invocation.marker("CHECKREFS_SCAN_START");

    let mut tally = Tally::default();

    // ------------------------------------------------------------------
    // Phase 1 - the node blobs of an indexed file, read on the header
    // walk's stream while the walk records the way and relation blobs for
    // the phases after it; or, once the walk has found the file unindexed,
    // every blob, judging what it can. Afterwards `node_ids` is complete.
    //
    // The sets are reserved from the file's size inside the stream, so a
    // walk refusal outranks everything the phase did but a defect in
    // pbfhogg; observed IDs outside
    // the reservation (above it, or negative) are inserted after each phase
    // joins. A regional extract retains global IDs; its file size is not a
    // validity ceiling.
    // ------------------------------------------------------------------
    host.invocation.marker("CHECKREFS_NODES_START");
    let ((shared_file, mut sets), rest) = crate::scan::classify::stream_node_phase(
        input,
        super::kind_claims(opts.distrust_blob_indexes),
        false,
        host,
        |file, size, entries, ready| {
            let sets = Sets::allocate(size, judge);
            node_phase(file, entries, ready, &sets, &mut tally, host)?;
            Ok((file.clone(), sets))
        },
    )?;
    let mut unindexed_blobs: u64 = 0;
    let (node_blobs, way_schedule, rel_schedule) = match rest {
        PhasedRest::Indexed {
            nodes,
            ways,
            relations,
            ..
        } => {
            sets.nodes.merge(std::mem::take(&mut tally.node_overflow));
            host.invocation.marker("CHECKREFS_NODES_END");
            (nodes as u64, ways, relations)
        }
        PhasedRest::Unindexed(blobs) => {
            host.invocation.marker("CHECKREFS_NODES_END");
            unindexed_blobs = blobs.len() as u64;
            host.invocation.marker("CHECKREFS_UNINDEXED_START");
            let (ways, relations) =
                unindexed_phase(&shared_file, &blobs, &sets, judge, &mut tally, host)?;
            sets.nodes.merge(std::mem::take(&mut tally.node_overflow));
            host.invocation.marker("CHECKREFS_UNINDEXED_END");
            (0, ways, relations)
        }
    };
    // Brokkr stores named counters generically and reports changes in sidecar
    // comparisons; this sample is inert unless the invocation has a sink.
    crate::debug::emit_mallinfo2(&host.invocation, "checkrefs_after_nodes");

    let result = later_phases(
        &shared_file,
        &mut sets,
        tally,
        judge,
        node_blobs,
        unindexed_blobs,
        &way_schedule,
        &rel_schedule,
        host,
    )?;
    host.invocation.marker("CHECKREFS_SCAN_END");
    Ok(result)
}

/// The reference check from the point `node_ids` is complete: the way
/// phase over `way_schedule` (an indexed file's way blobs, or the unindexed
/// blobs whose way judgement was dropped), the relation phase likewise under
/// `check_relations`, and the report. `node_blobs` and `unindexed_blobs` are
/// what the first phase read, for the counters.
#[allow(clippy::too_many_arguments)]
pub(super) fn later_phases(
    shared_file: &InputFile,
    sets: &mut Sets,
    mut tally: Tally,
    judge: Judge,
    node_blobs: u64,
    unindexed_blobs: u64,
    way_schedule: &[ScheduledBlob],
    rel_schedule: &[ScheduledBlob],
    host: &crate::host::Entered<'_>,
) -> Result<ReferenceReport> {
    // ------------------------------------------------------------------
    // Phase 2 - way scan. Workers read the complete `node_ids`, optionally
    // write `way_ids`, and collect per-blob missing-ref vecs.
    // ------------------------------------------------------------------
    host.invocation.marker("CHECKREFS_WAYS_START");
    way_phase(shared_file, way_schedule, sets, judge, &mut tally, host)?;
    sets.ways.merge(std::mem::take(&mut tally.way_overflow));
    host.invocation.marker("CHECKREFS_WAYS_END");
    // Brokkr stores named counters generically and reports changes in sidecar
    // comparisons; this sample is inert unless the invocation has a sink.
    crate::debug::emit_mallinfo2(&host.invocation, "checkrefs_after_ways");

    // ------------------------------------------------------------------
    // Phase 3 - relation scan (only when `check_relations`). Workers read
    // both complete sets, write `relation_ids`, and collect per-blob
    // missing/deferred vecs.
    // ------------------------------------------------------------------
    let relation_blobs: u64 = if judge.check_relations {
        rel_schedule.len() as u64
    } else {
        0
    };
    if judge.check_relations {
        host.invocation.marker("CHECKREFS_RELATIONS_START");
        relation_phase(shared_file, rel_schedule, sets, judge, &mut tally, host)?;
        sets.relations
            .merge(std::mem::take(&mut tally.relation_overflow));
        host.invocation.marker("CHECKREFS_RELATIONS_END");
        // Brokkr stores named counters generically and reports changes in sidecar
        // comparisons; this sample is inert unless the invocation has a sink.
        crate::debug::emit_mallinfo2(&host.invocation, "checkrefs_after_relations");
    }

    let blobs = PhaseBlobs {
        node: node_blobs,
        unindexed: unindexed_blobs,
        way: way_schedule.len() as u64,
        relation: relation_blobs,
    };
    Ok(finish(tally, sets, judge, &blobs, host))
}

/// The deferred relation members that are not in the complete relation set,
/// described in `missing_refs` up to the limit.
fn resolve_deferred(
    tally: &Tally,
    sets: &Sets,
    judge: Judge,
    missing_refs: &mut Vec<MissingReference>,
) -> MissingCount {
    let mut missing = IdSet::new();
    let mut references: u64 = 0;
    // `deferred_relation_ref_sources` is parallel to `deferred_relation_refs`
    // when references are described, and empty otherwise.
    for (i, &id) in tally.deferred_relation_refs.iter().enumerate() {
        if !sets.relations.get(id) {
            missing.insert(id);
            references += 1;
            if judge.keeps_detail(missing_refs.len()) {
                missing_refs.push(MissingReference {
                    missing: relation_id(id),
                    referenced_by: relation_id(tally.deferred_relation_ref_sources[i]),
                });
            }
        }
    }
    MissingCount {
        elements: missing.len(),
        references,
    }
}

/// The report of a reference check whose phases have all run and merged
/// into `tally` and `sets`: the unique-missing counts, the deferred
/// relation-to-relation references resolved against the complete relation
/// set, and the check's counters.
pub(super) fn finish(
    mut tally: Tally,
    sets: &Sets,
    judge: Judge,
    blobs: &PhaseBlobs,
    host: &crate::host::Entered<'_>,
) -> ReferenceReport {
    // Unique-missing counts are the sets' cardinalities. The timer keeps its
    // `missing_dedup` name from the sort-and-dedup it replaced.
    let t_dedup = Stopwatch::start();
    let missing_nodes = MissingCount {
        elements: tally.missing_nodes_in_ways.len(),
        references: tally.missing_node_refs_occurrences,
    };
    let missing_way_members = MissingCount {
        elements: tally.missing_ways_in_relations.len(),
        references: tally.missing_way_refs_occurrences,
    };
    let missing_node_members = MissingCount {
        elements: tally.missing_nodes_in_relations.len(),
        references: tally.missing_node_members_occurrences,
    };
    let missing_dedup_ms = t_dedup.elapsed_ms();

    // Resolve deferred relation refs against the complete relation_ids set.
    host.invocation.marker("CHECKREFS_DEFERRED_RESOLVE_START");
    let t_deferred = Stopwatch::start();
    let mut missing_refs = std::mem::take(&mut tally.missing_refs);
    let relations = judge.check_relations.then(|| RelationReferences {
        relations: tally.relation_count,
        missing_nodes: missing_node_members,
        missing_ways: missing_way_members,
        missing_relations: resolve_deferred(&tally, sets, judge, &mut missing_refs),
    });
    let deferred_resolve_ms = t_deferred.elapsed_ms();
    host.invocation.marker("CHECKREFS_DEFERRED_RESOLVE_END");

    // Brokkr stores named counters generically and reports changes in sidecar
    // comparisons; this sample is inert unless the invocation has a sink.
    crate::debug::emit_mallinfo2(&host.invocation, "checkrefs_final");
    host.invocation
        .counter("checkrefs_node_count", tally.node_count);
    host.invocation
        .counter("checkrefs_way_count", tally.way_count);
    host.invocation
        .counter("checkrefs_relation_count", tally.relation_count);
    host.invocation
        .counter("checkrefs_missing_node_refs", missing_nodes.elements);
    host.invocation
        .counter("checkrefs_missing_way_refs", missing_way_members.elements);
    host.invocation.counter(
        "checkrefs_missing_node_members",
        missing_node_members.elements,
    );
    host.invocation.counter(
        "checkrefs_missing_relation_members",
        relations.map_or(0, |relations| relations.missing_relations.elements),
    );

    // One-shot post-pass timers, sampled where each step ended.
    host.invocation
        .counter("checkrefs_missing_dedup_ms", missing_dedup_ms);
    host.invocation
        .counter("checkrefs_deferred_resolve_ms", deferred_resolve_ms);

    // Structural counters: the blobs each phase read. On an unindexed file
    // the combined phase read every blob once and the way and relation
    // phases only the blobs it could not judge.
    host.invocation.counter("checkrefs_node_blobs", blobs.node);
    host.invocation
        .counter("checkrefs_unindexed_blobs", blobs.unindexed);
    host.invocation.counter("checkrefs_way_blobs", blobs.way);
    host.invocation
        .counter("checkrefs_relation_blobs", blobs.relation);
    host.invocation
        .counter("checkrefs_way_refs_checked", tally.way_refs_checked);
    host.invocation.counter(
        "checkrefs_rel_node_members_checked",
        tally.rel_node_members_checked,
    );
    host.invocation.counter(
        "checkrefs_rel_way_members_checked",
        tally.rel_way_members_checked,
    );
    host.invocation.counter(
        "checkrefs_rel_rel_members_deferred",
        tally.rel_rel_members_deferred,
    );
    host.invocation.counter(
        "checkrefs_missing_node_refs_occurrences",
        tally.missing_node_refs_occurrences,
    );
    host.invocation.counter(
        "checkrefs_missing_way_refs_occurrences",
        tally.missing_way_refs_occurrences,
    );
    host.invocation.counter(
        "checkrefs_missing_node_members_occurrences",
        tally.missing_node_members_occurrences,
    );

    ReferenceReport {
        nodes: tally.node_count,
        ways: tally.way_count,
        missing_nodes,
        relations,
        missing: missing_refs,
    }
}

#[cfg(test)]
mod tests {
    use super::{CheckReferencesOptions, check_refs_inner, replay_nodes};
    use crate::ElementKind;
    use crate::block_builder::HeaderBuilder;
    use crate::idset::IdSet;
    use crate::read::block::BlockBuffer;
    use crate::read::project_ids::{IdScratch, KindIds};
    use crate::read::wire_fixtures::{Group, block, dense, field_bytes, plain_node, relation, way};
    use crate::writer::{Compression, PbfWriter};

    #[test]
    fn ref_verdict_ignores_tag_values_metadata_and_roles() {
        let dir = crate::path_guard::tests::scratch();
        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let fixture = |name, tag, info: &[u8], role, member_type| {
            let mut referenced_way = way(10, &[1, 1], (1, tag));
            field_bytes(&mut referenced_way, 4, info);
            let payload = block(
                &["", "k", "v"],
                &[Group {
                    dense: Some(dense(&[(1, 0, 0)], &[1, tag, 0])),
                    ways: vec![referenced_way],
                    relations: vec![relation(20, &[(role, 10, member_type)])],
                    ..Group::default()
                }],
            );
            let path = dir.path().join(name);
            let mut writer = PbfWriter::new(
                std::fs::File::create(&path).expect("fixture"),
                Compression::None,
            );
            writer
                .write_header(&HeaderBuilder::new().build().expect("header"))
                .expect("write header");
            writer
                .write_primitive_block_no_indexdata(&payload)
                .expect("write fixture");
            writer.flush().expect("flush fixture");
            path
        };
        let options = CheckReferencesOptions {
            relations: true,
            ..CheckReferencesOptions::default()
        };
        for path in [
            fixture("good.pbf", 2, &[], 0, 1),
            fixture("ignored.pbf", 127, &[0x08], 127, 1),
        ] {
            let report =
                check_refs_inner(path.as_path().into(), &options, &entered).expect("ref verdict");
            assert!(report.passed());
            assert_eq!(
                (
                    report.nodes,
                    report.ways,
                    report.relations.map(|relations| relations.relations)
                ),
                (1, 1, Some(1))
            );
        }
        let bad_type = fixture("bad-type.pbf", 127, &[0x08], 127, 7);
        let error = check_refs_inner(bad_type.as_path().into(), &options, &entered)
            .map(drop)
            .expect_err("unknown member type must refuse");
        assert!(
            error
                .to_string()
                .contains(&super::unknown_member_error(20, 7, 10).to_string())
        );
    }

    #[test]
    fn batched_node_replay_matches_per_node_insertion() {
        let far = 1_i64 << 25;
        let ids = [-1, -64, 62, 63, 64, 65, 65, 127, 128, far, 129];
        let group = Group {
            dense: Some(dense(&ids.map(|id| (id, 0, 0)), &[])),
            nodes: vec![plain_node(192, 0, 0, &[], None)],
            ..Group::default()
        };
        let mut scratch = IdScratch::default();
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let bytes = block(&[""], &[group]);
        let buffer = BlockBuffer::new(bytes, None, &mut strings, &mut groups, None);
        let (_, accepted) = buffer
            .project_ids_and_refs(|_, _| KindIds::of(ElementKind::Node, &mut scratch))
            .expect("valid node block");

        let mut plain = IdSet::new();
        let mut batched = IdSet::new();
        plain.pre_allocate(64);
        batched.pre_allocate(64);
        let expected_overflow: Vec<_> = ids
            .into_iter()
            .chain([192])
            .filter(|&id| !plain.try_insert_atomic(id))
            .collect();

        let (count, overflow) =
            replay_nodes(&scratch, &accepted, &batched).expect("accepted node replay");
        assert_eq!(count, 12);
        assert_eq!(overflow, expected_overflow);
        assert_eq!(overflow, [-1, -64, far]);
        assert!(batched.get(192));
        assert_eq!(
            batched.iter_canonical().collect::<Vec<_>>(),
            plain.iter_canonical().collect::<Vec<_>>()
        );
    }
}
