//! The default pair of `check`: the ID check and the reference check over
//! one read of the file.
//!
//! Run as two calls ([`check_ids`](super::verify_ids::check_ids) then
//! [`check_references`](super::refs::check_references)), the pair walks the header chain
//! twice and preads, decompresses and validates every node and way blob
//! twice. Here one walk schedules the blobs and each kind's phase reads its
//! blobs once, for every check that reads that kind: the node phase for both
//! (the ID check only where its type filter selects nodes), the way phase
//! likewise, the relation phase for the ID check where it selects relations
//! and for the reference check under `check_relations`. Both checks use
//! the same validation scope as their standalone scans (`read::project_ids`).
//!
//! The node phase reads the node blobs as the walk publishes them, while
//! the walk records the rest, as the reference check alone does. Its
//! outcome is applied to the two checks once the walk has ended cleanly; a
//! walk refusal outranks it, a defect in pbfhogg excepted. A cancelled walk
//! yields to a read failure that ends the pair (one that is not a finding,
//! while the ID check reads nodes).
//! Within a kind's phase, which of several failing blobs is met first is a
//! draw of the unordered pool, as for the reference check alone; the ID
//! check alone now reports the first in file order, so on a file with
//! competing failures the two calls and the pair can name different
//! blobs.
//!
//! # Each check decides alone
//!
//! The scan is shared; the verdicts are not. A failure of the read itself
//! (pread, decompression, validation, a contradicted kind claim) belongs to
//! every check still consuming the phase it ended, and ends that phase. A
//! failure of one check's judgement of an accepted blob - the reference
//! check's refusal of a member type no set can resolve, the one such
//! judgement an accepted blob can fail - belongs to that check alone: the
//! phase goes on for the other, and the failed check consumes nothing more.
//! Each check keeps the first terminal event it receives. A check not
//! reading a phase is untouched by it and runs on into the later phases, so
//! `-t r` with a lie in a node blob stops the reference check while the ID
//! check completes, as the two calls would. A read failure that is not a
//! finding (`CheckOutcome::stop_on_finding`) is each such check's error.
//!
//! An error the ID check meets ends the scan: a reference check still
//! running would consume the phase too, so it has the same error, and one
//! that has ended keeps its outcome. [`IdAndReferenceOutcomes::settled`] is
//! the one rule for what the call returns: an error only where neither check
//! has an outcome, the ID check's where both failed, since the ID check runs
//! first and its error is what the two calls would have reported. Internal
//! invariant failures (a span read against the wrong blob, an unfilled result
//! slot) end the call whichever check met them.
//!
//! # Distrusted indexdata
//!
//! The checks share the read, so where either is told to distrust the
//! indexdata both take the unindexed route below.
//!
//! # Memory
//!
//! The reference check's sets live from its first phase to its last (the
//! way phase unless `check_relations`), and are dropped before any later
//! phase and before `--full`'s duplicate pass allocates its own sets, so
//! those never coexist. What does coexist with the reference sets is the ID
//! check's per-blob results, one slot per scheduled blob of the phase, each
//! retaining at most the limit's violation details (all of them without
//! one), as in the ID check alone.
//!
//! # Unindexed input
//!
//! An unindexed file is read once for both checks: every blob validated
//! once through one projection carrying the node IDs (and, without
//! `check_relations`, the relation IDs the ID check selects), the way spans,
//! the relation spans under `check_relations` and the group kinds the ID
//! check's type order is judged from. Each accepted blob is judged by the ID
//! check as its own unindexed pass judges it and by the reference check
//! through the rule its combined phase applies (`refs::judge_unindexed`);
//! the reference check then reads again only the blobs whose judgement it
//! dropped, and finishes, before `--full`'s duplicate pass. Failures are
//! attributed as in the indexed phases. What the two checks see of
//! completion order (which failure a check meets first, which capped
//! `--show-ids` details it retains) is a draw some run of the two calls
//! could also make.
//!
//! # Why `--index` is not in the pair
//!
//! The index check reads through another engine on purpose: front to back
//! through one open (so alone it reads a FIFO), accepting a partially
//! indexed file and reporting its coverage instead of stopping, never
//! routing a blob by its claim, and decoding with the raw scanners rather
//! than the block validator. Sharing this scan would make it inherit the
//! claim routing and the partial-index stop it exists to judge, so it keeps
//! its own read.

use std::sync::atomic::{AtomicBool, Ordering};

use super::refs::{
    self, CheckReferencesOptions, Judge, PhaseBlobs, ReferenceReport, RelBlobResult, Sets, Tally,
    WayBlobResult,
};
use super::verify_ids::{
    self, BlobVerifyResult, CheckIdsOptions, GroupKinds, IdReport, KINDS, KindJudge, KindSpans,
    Scanned,
};
use super::{CheckOutcome, StoppedCheck};
use crate::ElementKind;
use crate::error::Result;
use crate::read::input::{InputSource, PinnedInput};
use crate::read::project_ids::{IdScratch, KindIds};
use crate::read::project_spans::{RelationSpan, RelationSpans, WaySpan, WaySpans};
use crate::retention::ScratchRetention;
use crate::scan::classify::{
    KindSchedules, PhasedRest, ScheduledBlob, parallel_project_phase, run_stream_unordered,
};

/// How the two checks of [`check_ids_and_references`] ended.
///
/// At least one of the two is `Ok`. If one check failed with an error, the
/// other could still have been made to its end.
#[must_use = "a file that fails a check is not an error, and neither is a check that failed alone"]
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct IdAndReferenceOutcomes {
    /// The check of the IDs, or its error.
    pub ids: Result<CheckOutcome<IdReport>>,
    /// The check of the references, or its error.
    pub references: Result<CheckOutcome<ReferenceReport>>,
}

impl IdAndReferenceOutcomes {
    /// What the call returns: the outcomes, or where neither check has one,
    /// the ID check's error. An internal error, or a panic, ends the call
    /// whichever check met it: what the other found with the same code and the
    /// same read is not to be relied on.
    fn settled(
        ids: Result<CheckOutcome<IdReport>>,
        references: Result<CheckOutcome<ReferenceReport>>,
    ) -> Result<Self> {
        match (ids, references) {
            (Err(error), _) if error.is_defect() => Err(error),
            (_, Err(error)) if error.is_defect() => Err(error),
            (Err(error), Err(_)) => Err(error),
            (ids, references) => Ok(Self { ids, references }),
        }
    }
}

/// Keep the first failure of a check, or the first defect after it.
fn note_failure(failed: &mut Option<crate::Error>, error: crate::Error) {
    if failed
        .as_ref()
        .is_none_or(|first| error.is_defect() && !first.is_defect())
    {
        *failed = Some(error);
    }
}

/// Check the IDs and the references of a PBF, and share the work that the two
/// checks have in common.
///
/// This is [`check_ids`](crate::inspect::check_ids) and
/// [`check_references`](crate::inspect::check_references) in one call, with the
/// options of each. Where both need a blob, the first read of it is for both.
/// Either can still have to read some again by itself. Each check finds, stops
/// at and fails on its own what it would alone, with these exceptions:
///
/// - If either is told to distrust the indexdata, both do, and decode every
///   blob. What [`type_filter`](CheckIdsOptions::type_filter) and
///   [`relations`](CheckReferencesOptions::relations) choose stays as it is.
/// - Where a file has several faults that stop a check or make it fail, another
///   one of them can be named.
/// - What keeps the call from starting, such as an input that cannot be opened,
///   and a defect in pbfhogg, end both.
///
/// # Input
///
/// The input must be a regular file, sorted or not, and is pinned for the run:
/// see [`InputSource::pin`]. It needs no indexdata. Each check says what it does
/// with a file that has it.
///
/// # Errors
///
/// If neither check has an outcome, this returns the error of the check of the
/// IDs. If one has, the error of the other is beside it in
/// [`IdAndReferenceOutcomes`]. Only a defect in pbfhogg and a cancelled host
/// end the call whatever there is to show. The kinds are
/// those of [`check_ids`](crate::inspect::check_ids#errors) and
/// [`check_references`](crate::inspect::check_references#errors).
///
/// # Example
///
/// Tell whether a file passes both.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{CheckIdsOptions, CheckReferencesOptions, check_ids_and_references};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<bool> {
/// let outcomes = check_ids_and_references(
///     Path::new("denmark.osm.pbf"),
///     &CheckIdsOptions::default(),
///     &CheckReferencesOptions::default(),
///     host,
/// )?;
/// let (ids, references) = (outcomes.ids?, outcomes.references?);
/// Ok(ids.passed() && references.passed())
/// # }
/// ```
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn check_ids_and_references<'a>(
    input: impl Into<InputSource<'a>>,
    ids: &CheckIdsOptions,
    references: &CheckReferencesOptions,
    host: &crate::host::Host,
) -> Result<IdAndReferenceOutcomes> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation
        .decided(|| pair_inner(input, ids, references, host))
}

/// The reference check's state through the pair: still consuming phases
/// (its sets and tally), or terminal.
#[expect(
    clippy::large_enum_variant,
    reason = "one value per call, never moved in a loop or stored in bulk"
)]
enum RefsState {
    Live { sets: Sets, tally: Tally },
    Done(Result<CheckOutcome<ReferenceReport>>),
}

impl RefsState {
    fn is_live(&self) -> bool {
        matches!(self, Self::Live { .. })
    }

    /// What the reference check has to show once the ID check has failed
    /// with `error`: its outcome if it had ended, else the same error, since
    /// it was reading what the ID check failed to read.
    fn after(self, error: &crate::Error) -> Result<CheckOutcome<ReferenceReport>> {
        match self {
            Self::Done(outcome) => outcome,
            Self::Live { .. } => Err(error.clone()),
        }
    }

    /// The sets the workers judge against and the tally the merge writes,
    /// when the check is live and `reads` the phase.
    fn reading(&mut self, reads: bool) -> (Option<&Sets>, Option<&mut Tally>) {
        match self {
            Self::Live { sets, tally } if reads => (Some(&*sets), Some(tally)),
            _ => (None, None),
        }
    }
}

/// One blob's contribution to the reference check.
enum RefsBlob {
    Nodes(u64, Vec<i64>),
    Ways(WayBlobResult),
    Relations(RelBlobResult),
}

/// What one blob of a shared phase yields: the ID check's judgement where
/// it reads the phase, the reference check's (or its judgement failure)
/// where it reads it and has not failed.
struct PairBlob {
    ids: Option<BlobVerifyResult>,
    refs: Option<Result<RefsBlob>>,
}

/// A worker's scratch: one projection's worth of each.
#[derive(Default)]
struct PairScratch {
    ids: IdScratch,
    ways: Vec<WaySpan>,
    relations: Vec<RelationSpan>,
}

fn pair_inner(
    input: InputSource<'_>,
    ids_opts: &CheckIdsOptions,
    refs_opts: &CheckReferencesOptions,
    host: &crate::host::Entered<'_>,
) -> Result<IdAndReferenceOutcomes> {
    // The ID check opens its input twice (front probe, schedule walk), so
    // it pins; the reference check reads through the same walk.
    let pin = input.pin(host)?;
    // The span is the attempt, however it ends: what became of it is the
    // result's to say, not the marker's.
    host.invocation.marker("CHECKPAIR_SCAN_START");
    let outcomes = pair_scan(&pin, ids_opts, refs_opts, host);
    host.invocation.marker("CHECKPAIR_SCAN_END");
    outcomes
}

#[allow(clippy::too_many_lines)]
fn pair_scan(
    pin: &crate::read::input::PinnedInput,
    ids_opts: &CheckIdsOptions,
    refs_opts: &CheckReferencesOptions,
    host: &crate::host::Entered<'_>,
) -> Result<IdAndReferenceOutcomes> {
    let judge = Judge::new(refs_opts);
    // The front probe is the ID check's alone: its finding stops only that
    // check, its error ends the call as it ends the ID check's run.
    let mut ids_stopped: Option<StoppedCheck> = None;
    let mut front = None;
    match CheckOutcome::stop_on_finding(crate::commands::input_front::sorted_and_indexed(
        pin,
        ids_opts.direct_reads,
        host,
    ))? {
        CheckOutcome::Complete(probe) => front = Some(probe),
        CheckOutcome::Stopped(stopped) => ids_stopped = Some(stopped),
    }

    let type_filter = ids_opts.type_filter;
    let limit = ids_opts.max_violations;

    // One walk, which both checks would have made identically, with the
    // shared node phase on its stream while it records the rest: a walk
    // finding stops both, a walk error is the ID check's where it is live.
    // The node phase hands back as an error only what ends the pair (a defect
    // in pbfhogg, or a read failure that is not a finding while the ID check
    // reads nodes), so a cancelled walk yields to it; every other node-phase outcome is applied once the walk
    // has ended cleanly. The reference sets are reserved from the walk's
    // size inside the stream, so nothing about them can fail.
    host.invocation.marker("CHECKPAIR_NODES_START");
    let ids_reads_nodes =
        ids_stopped.is_none() && verify_ids::selects(&type_filter, ElementKind::Node);
    let walked = CheckOutcome::stop_on_finding(crate::scan::classify::stream_node_phase(
        pin.into(),
        super::kind_claims(ids_opts.distrust_blob_indexes || refs_opts.distrust_blob_indexes),
        true,
        host,
        |file, size, entries, ready| {
            let mut refs = RefsState::Live {
                sets: Sets::allocate(size, judge),
                tally: Tally::default(),
            };
            let mut run = PhaseRun::new(ElementKind::Node, ids_reads_nodes, true);
            run.phase = {
                let (sets, mut tally) = refs.reading(true);
                let refs_dead = &run.refs_dead;
                let (per_blob, refs_failed) = (&mut run.per_blob, &mut run.refs_failed);
                run_stream_unordered(
                    file,
                    entries,
                    None,
                    PairScratch::default,
                    |buffer, scratch| {
                        let sets = sets.filter(|_| !refs_dead.load(Ordering::Relaxed));
                        judge_blob(
                            ElementKind::Node,
                            buffer,
                            scratch,
                            ids_reads_nodes.then_some(limit),
                            sets,
                            judge,
                        )
                    },
                    |seq, entry, blob| {
                        merge_blob(
                            file,
                            entry,
                            seq,
                            blob,
                            per_blob,
                            tally.as_deref_mut(),
                            refs_failed,
                            refs_dead,
                            judge,
                            host,
                        );
                    },
                    host,
                    Some(ready),
                )
            };
            // A defect of either check ends the pair whatever the walk finds
            // later: kept inside the result, it would be lost with it.
            if let Some(defect) = run.take_defect() {
                return Err(defect);
            }
            match run.phase {
                Err(error) if ids_reads_nodes && StoppedCheck::from_error(&error).is_none() => {
                    Err(error)
                }
                phase => {
                    run.phase = phase;
                    Ok((file.clone(), refs, run))
                }
            }
        },
    ));
    let ((file, mut refs, node_run), rest) = match walked {
        Ok(CheckOutcome::Complete(walk)) => walk,
        Ok(CheckOutcome::Stopped(stopped)) => {
            host.invocation.marker("CHECKPAIR_NODES_END");
            return IdAndReferenceOutcomes::settled(
                Ok(CheckOutcome::Stopped(
                    ids_stopped.unwrap_or_else(|| stopped.clone()),
                )),
                Ok(CheckOutcome::Stopped(stopped)),
            );
        }
        Err(error) => {
            host.invocation.marker("CHECKPAIR_NODES_END");
            if let Some(stopped) = ids_stopped {
                return IdAndReferenceOutcomes::settled(
                    Ok(CheckOutcome::Stopped(stopped)),
                    Err(error),
                );
            }
            return Err(error);
        }
    };
    host.invocation.marker("CHECKPAIR_NODES_END");

    let (nodes, ways, relations) = match rest {
        PhasedRest::Unindexed(blobs) => {
            // The node phase read nothing: the walk found no indexdata.
            let (scanned, refs) =
                unindexed_pass(&file, &blobs, refs, &mut ids_stopped, ids_opts, judge, host)?;
            let schedules = KindSchedules::Unindexed(blobs);
            let ids = ids_outcome(
                ids_stopped,
                front,
                scanned,
                &file,
                &schedules,
                pin,
                ids_opts,
                host,
            );
            return IdAndReferenceOutcomes::settled(ids, refs);
        }
        PhasedRest::Indexed {
            node_entries,
            ways,
            relations,
            ..
        } => (node_entries, ways, relations),
    };

    let mut scanned = Scanned {
        type_order: Vec::new(),
        type_order_total: 0,
        kinds: [None, None, None],
    };
    verify_ids::check_type_order(
        &[
            verify_ids::schedule_span(&nodes),
            verify_ids::schedule_span(&ways),
            verify_ids::schedule_span(&relations),
        ],
        &mut scanned.type_order,
        &mut scanned.type_order_total,
        limit,
    );
    let refs_blobs = PhaseBlobs {
        node: nodes.len() as u64,
        unindexed: 0,
        way: ways.len() as u64,
        relation: if judge.check_relations {
            relations.len() as u64
        } else {
            0
        },
    };
    let mut settle = Settle {
        refs: &mut refs,
        ids_stopped: &mut ids_stopped,
        scanned: &mut scanned,
        limit,
        judge,
        refs_blobs: &refs_blobs,
        host,
    };
    let mut physical_blobs = nodes.len() as u64;
    if let Err(error) = settle.apply(node_run, nodes.len()) {
        let refs = refs.after(&error);
        return IdAndReferenceOutcomes::settled(Err(error), refs);
    }

    for (kind, schedule) in [
        (ElementKind::Way, &ways),
        (ElementKind::Relation, &relations),
    ] {
        let ids_reads = settle.ids_stopped.is_none() && verify_ids::selects(&type_filter, kind);
        let refs_reads =
            settle.refs.is_live() && (kind != ElementKind::Relation || judge.check_relations);
        if !ids_reads && !refs_reads {
            continue;
        }
        let (start, end) = PHASE_MARKERS[usize::from(kind.ordinal())];
        host.invocation.marker(start);
        physical_blobs += schedule.len() as u64;
        let mut run = PhaseRun::new(kind, ids_reads, refs_reads);
        run.phase = {
            let (sets, mut tally) = settle.refs.reading(refs_reads);
            let refs_dead = &run.refs_dead;
            let (per_blob, refs_failed) = (&mut run.per_blob, &mut run.refs_failed);
            parallel_project_phase(
                &file,
                schedule,
                None,
                PairScratch::default,
                |_, buffer, scratch| {
                    let sets = sets.filter(|_| !refs_dead.load(Ordering::Relaxed));
                    judge_blob(
                        kind,
                        buffer,
                        scratch,
                        ids_reads.then_some(limit),
                        sets,
                        judge,
                    )
                },
                |seq, blob| {
                    merge_blob(
                        &file,
                        &schedule[seq],
                        seq,
                        blob,
                        per_blob,
                        tally.as_deref_mut(),
                        refs_failed,
                        refs_dead,
                        judge,
                        host,
                    );
                },
                host,
            )
        };
        host.invocation.marker(end);
        if let Err(error) = settle.apply(run, schedule.len()) {
            let refs = refs.after(&error);
            return IdAndReferenceOutcomes::settled(Err(error), refs);
        }
    }
    host.invocation
        .counter("checkpair_physical_blobs", physical_blobs);
    let schedules = KindSchedules::Indexed {
        nodes,
        ways,
        relations,
    };

    let refs = match refs {
        RefsState::Done(outcome) => outcome,
        RefsState::Live { .. } => {
            return Err(crate::Error::internal(
                "check pair: the reference check never reached its last phase",
            ));
        }
    };

    let ids = ids_outcome(
        ids_stopped,
        front,
        scanned,
        &file,
        &schedules,
        pin,
        ids_opts,
        host,
    );
    IdAndReferenceOutcomes::settled(ids, refs)
}

/// One shared phase's outcome, before it is applied to the two checks:
/// which checks read it, the ID check's per-blob judgements by position,
/// the reference check's own failure, and the read's verdict.
struct PhaseRun {
    kind: ElementKind,
    ids_reads: bool,
    refs_reads: bool,
    per_blob: Vec<Option<BlobVerifyResult>>,
    refs_failed: Option<crate::Error>,
    /// Set once the reference check has failed, so workers stop judging
    /// for it.
    refs_dead: AtomicBool,
    phase: Result<()>,
}

impl PhaseRun {
    fn new(kind: ElementKind, ids_reads: bool, refs_reads: bool) -> Self {
        Self {
            kind,
            ids_reads,
            refs_reads,
            per_blob: Vec::new(),
            refs_failed: None,
            refs_dead: AtomicBool::new(false),
            phase: Ok(()),
        }
    }

    /// The defect in pbfhogg this phase met, if it met one: the read's own,
    /// else the reference check's.
    fn take_defect(&mut self) -> Option<crate::Error> {
        if self.phase.as_ref().is_err_and(crate::Error::is_defect) {
            return std::mem::replace(&mut self.phase, Ok(())).err();
        }
        self.refs_failed.take_if(|error| error.is_defect())
    }
}

/// Merge one blob's judgement into its phase: the ID check's at its
/// position, the reference check's into `tally` until the check fails.
#[allow(clippy::too_many_arguments)]
fn merge_blob(
    file: &crate::read::input::InputFile,
    entry: &ScheduledBlob,
    seq: usize,
    blob: PairBlob,
    per_blob: &mut Vec<Option<BlobVerifyResult>>,
    tally: Option<&mut Tally>,
    refs_failed: &mut Option<crate::Error>,
    refs_dead: &AtomicBool,
    judge: Judge,
    host: &crate::host::Entered<'_>,
) {
    if let Some(r) = blob.ids {
        if per_blob.len() <= seq {
            per_blob.resize_with(seq + 1, || None);
        }
        per_blob[seq] = Some(r);
    }
    let (Some(tally), Some(result)) = (tally, blob.refs) else {
        return;
    };
    match result {
        Ok(_) if refs_failed.is_some() => {}
        Ok(RefsBlob::Nodes(count, overflow)) => tally.merge_nodes(count, overflow, host),
        Ok(RefsBlob::Ways(r)) => tally.merge_ways(r, judge, host),
        Ok(RefsBlob::Relations(r)) => tally.merge_relations(r, judge, host),
        Err(error) => {
            refs_dead.store(true, Ordering::Relaxed);
            note_failure(refs_failed, file.locate_blob(entry, error));
        }
    }
}

/// What applying a phase's outcome to the two checks updates.
struct Settle<'s, 'h> {
    refs: &'s mut RefsState,
    ids_stopped: &'s mut Option<StoppedCheck>,
    scanned: &'s mut Scanned,
    limit: Option<usize>,
    judge: Judge,
    refs_blobs: &'s PhaseBlobs,
    host: &'s crate::host::Entered<'h>,
}

impl Settle<'_, '_> {
    /// Apply `run`, a phase over `len` blobs, to each check reading it. An
    /// error is the ID check's, and ends the scan ([`RefsState::after`]): a
    /// read failure that is not a finding while it reads the phase.
    fn apply(&mut self, run: PhaseRun, len: usize) -> Result<()> {
        let PhaseRun {
            kind,
            ids_reads,
            refs_reads,
            mut per_blob,
            refs_failed,
            phase,
            ..
        } = run;
        // The reference check's own failure came first, whatever ended
        // the phase after it.
        if let Some(error) = refs_failed {
            *self.refs = RefsState::Done(Err(error));
        }
        if let Err(error) = phase {
            if error.is_defect() {
                return Err(error);
            }
            match StoppedCheck::from_error(&error) {
                Some(stopped) => {
                    if refs_reads && self.refs.is_live() {
                        *self.refs = RefsState::Done(Ok(CheckOutcome::Stopped(stopped.clone())));
                    }
                    if ids_reads {
                        *self.ids_stopped = Some(stopped);
                    }
                }
                None if ids_reads => return Err(error),
                None => {
                    if self.refs.is_live() {
                        *self.refs = RefsState::Done(Err(error));
                    }
                }
            }
            return Ok(());
        }
        if ids_reads {
            per_blob.resize_with(len, || None);
            self.scanned.kinds[usize::from(kind.ordinal())] =
                Some(verify_ids::merge_kind(per_blob, kind, self.limit)?);
        }
        let refs_last = if self.judge.check_relations {
            ElementKind::Relation
        } else {
            ElementKind::Way
        };
        if refs_reads && let RefsState::Live { sets, tally } = &mut *self.refs {
            match kind {
                ElementKind::Node => sets.nodes.merge(std::mem::take(&mut tally.node_overflow)),
                ElementKind::Way => sets.ways.merge(std::mem::take(&mut tally.way_overflow)),
                ElementKind::Relation => sets
                    .relations
                    .merge(std::mem::take(&mut tally.relation_overflow)),
            }
            if kind == refs_last {
                // Finished here, so its sets are gone before any later
                // phase and before the duplicate pass allocates.
                let RefsState::Live { sets, tally } = std::mem::replace(
                    self.refs,
                    RefsState::Done(Err(crate::Error::internal(
                        "check pair: the reference check was not finished",
                    ))),
                ) else {
                    return Err(crate::Error::internal(
                        "check pair: reference state changed",
                    ));
                };
                *self.refs = RefsState::Done(Ok(CheckOutcome::Complete(refs::finish(
                    tally,
                    &sets,
                    self.judge,
                    self.refs_blobs,
                    self.host,
                ))));
            }
        }
        Ok(())
    }
}

/// The ID check's outcome once its scan is merged into `scanned` and the
/// reference check's sets are gone: stopped, or `--full`'s duplicate pass
/// and the report.
#[allow(clippy::too_many_arguments)]
fn ids_outcome(
    ids_stopped: Option<StoppedCheck>,
    front: Option<(bool, bool)>,
    mut scanned: Scanned,
    file: &crate::read::input::InputFile,
    schedules: &KindSchedules,
    pin: &PinnedInput,
    ids_opts: &CheckIdsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<CheckOutcome<IdReport>> {
    match (ids_stopped, front) {
        (Some(stopped), _) => Ok(CheckOutcome::Stopped(stopped)),
        (None, None) => Err(crate::Error::internal(
            "check pair: no front probe for a live ID check",
        )),
        (None, Some((header_sorted, indexed))) => {
            let duplicates = if ids_opts.find_duplicates {
                CheckOutcome::stop_on_finding(verify_ids::duplicate_pass(
                    &mut scanned,
                    file,
                    schedules,
                    pin,
                    ids_opts.max_violations,
                    host,
                ))?
            } else {
                CheckOutcome::Complete(())
            };
            Ok(match duplicates {
                CheckOutcome::Complete(()) => CheckOutcome::Complete(scanned.into_report(
                    ids_opts.max_violations,
                    header_sorted,
                    indexed,
                )),
                CheckOutcome::Stopped(stopped) => CheckOutcome::Stopped(stopped),
            })
        }
    }
}

/// The start and end markers of each shared phase, indexed by ordinal.
const PHASE_MARKERS: [(&str, &str); 3] = [
    ("CHECKPAIR_NODES_START", "CHECKPAIR_NODES_END"),
    ("CHECKPAIR_WAYS_START", "CHECKPAIR_WAYS_END"),
    ("CHECKPAIR_RELATIONS_START", "CHECKPAIR_RELATIONS_END"),
];

/// Validate one blob of `kind`'s phase once and judge it for each check
/// reading it: the ID check (`ids`, its detail limit when it reads the
/// phase) by [`KindJudge`], the reference check (`sets`, `None` when it does
/// not read the phase or has failed) as its own phase judges it. A
/// validation failure is the phase's; the reference judgement's failure
/// rides in the result.
fn judge_blob(
    kind: ElementKind,
    buffer: crate::read::block::BlockBuffer<'_>,
    scratch: &mut PairScratch,
    ids: Option<Option<usize>>,
    sets: Option<&Sets>,
    judge: Judge,
) -> Result<PairBlob> {
    let mut ids_judge = ids.map(|limit| KindJudge::new(kind, limit));
    let refs = match (kind, sets) {
        (ElementKind::Node, sets) => scratch.ids.lend(|ids| {
            let (KindIds { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| KindIds::of(ElementKind::Node, &mut *ids))?;
            let source = &accepted;
            if let Some(j) = ids_judge.as_mut() {
                ids.each(source, |_, id| {
                    j.push(id, None);
                    Ok(())
                })?;
            }
            Ok::<_, crate::Error>(sets.map(|sets| {
                refs::replay_nodes(ids, source, &sets.nodes)
                    .map(|(count, overflow)| RefsBlob::Nodes(count, overflow))
            }))
        })?,
        (ElementKind::Way, Some(sets)) => {
            let ways = ScratchRetention(&mut scratch.ways);
            let ways = &mut *ways.0;
            let (WaySpans { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| WaySpans::new(None, &mut *ways))?;
            if let Some(j) = ids_judge.as_mut() {
                for way in ways.iter() {
                    j.push(way.id, None);
                }
            }
            Some(refs::judge_ways(ways, &accepted, sets, judge).map(RefsBlob::Ways))
        }
        (ElementKind::Relation, Some(sets)) => {
            let relations = ScratchRetention(&mut scratch.relations);
            let relations = &mut *relations.0;
            let (RelationSpans { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| RelationSpans::new(&mut *relations))?;
            if let Some(j) = ids_judge.as_mut() {
                for relation in relations.iter() {
                    j.push(relation.id, None);
                }
            }
            Some(refs::judge_relations(relations, &accepted, sets, judge).map(RefsBlob::Relations))
        }
        (kind, None) => scratch.ids.lend(|ids| {
            let (KindIds { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| KindIds::of(kind, &mut *ids))?;
            if let Some(j) = ids_judge.as_mut() {
                ids.each(&accepted, |_, id| {
                    j.push(id, None);
                    Ok(())
                })?;
            }
            Ok::<_, crate::Error>(None)
        })?,
    };
    Ok(PairBlob {
        ids: ids_judge.map(|j| j.r),
        refs,
    })
}

/// What one unindexed blob yields: the ID check's per-kind judgements and
/// group spans where it is live, the reference check's combined-phase
/// result (or its judgement failure) where it is live.
struct UnindexedPairBlob {
    ids: Option<([BlobVerifyResult; 3], KindSpans<usize>)>,
    refs: Option<Result<refs::UnindexedBlobResult>>,
}

/// What each check is left with once the one read of an unindexed file is
/// over: `refs_failed` is what the reference check met in a blob, `phase` what
/// ended the read for both, and `ids_stopped` is unset exactly while the ID
/// check reads. The reference check's own failure came first, whatever ended
/// the read after it. A defect ends the call: here, or as the outcome this
/// returns for [`IdAndReferenceOutcomes::settled`] to raise.
fn settle_unindexed(
    mut refs: RefsState,
    refs_failed: Option<crate::Error>,
    phase: Result<()>,
    ids_stopped: &mut Option<StoppedCheck>,
) -> Result<RefsState> {
    let ids_reads = ids_stopped.is_none();
    if let Some(error) = refs_failed {
        refs = RefsState::Done(Err(error));
    }
    let Err(error) = phase else {
        return Ok(refs);
    };
    if error.is_defect() {
        return Err(error);
    }
    match StoppedCheck::from_error(&error) {
        Some(stopped) => {
            if refs.is_live() {
                refs = RefsState::Done(Ok(CheckOutcome::Stopped(stopped.clone())));
            }
            if ids_reads {
                *ids_stopped = Some(stopped);
            }
        }
        None if ids_reads => {
            return Err(match refs {
                RefsState::Done(Err(defect)) if defect.is_defect() => defect,
                _ => error,
            });
        }
        None => {
            if refs.is_live() {
                refs = RefsState::Done(Err(error));
            }
        }
    }
    Ok(refs)
}

/// An unindexed file (module documentation, "Unindexed input"): one pass
/// over every blob for both checks, then the reference check's re-reads of
/// the judgements it dropped and its report. Returns the ID check's merged
/// scan (empty where it is stopped, which `ids_stopped` then says) and the
/// reference check's outcome; an error is the ID check's, ending the call.
/// `refs` is the reference check's state as the walk left it.
#[allow(clippy::too_many_lines)]
fn unindexed_pass(
    file: &crate::read::input::InputFile,
    blobs: &[ScheduledBlob],
    mut refs: RefsState,
    ids_stopped: &mut Option<StoppedCheck>,
    ids_opts: &CheckIdsOptions,
    judge: Judge,
    host: &crate::host::Entered<'_>,
) -> Result<(Scanned, Result<CheckOutcome<ReferenceReport>>)> {
    let type_filter = ids_opts.type_filter;
    let limit = ids_opts.max_violations;
    let mut scanned = Scanned {
        type_order: Vec::new(),
        type_order_total: 0,
        kinds: [None, None, None],
    };
    let ids_reads = ids_stopped.is_none();
    let refs_reads = refs.is_live();
    if !ids_reads && !refs_reads {
        let RefsState::Done(outcome) = refs else {
            return Err(crate::Error::internal(
                "check pair: reference state changed",
            ));
        };
        return Ok((scanned, outcome));
    }

    // What the one projection records, fixed for the pass from who reads
    // it: node IDs for either check, way spans for the reference check's
    // judgement and the ID check's way IDs, relation spans under
    // `check_relations`, and otherwise the relation IDs the ID check
    // selects through the ID projection.
    let ids_selects = |kind| ids_reads && verify_ids::selects(&type_filter, kind);
    let relation_spans = refs_reads && judge.check_relations;
    let way_spans = refs_reads || ids_selects(ElementKind::Way);
    let mut id_kinds = crate::element_kind::ElementKindSet::default();
    if refs_reads || ids_selects(ElementKind::Node) {
        id_kinds.add(ElementKind::Node);
    }
    if ids_selects(ElementKind::Relation) && !relation_spans {
        id_kinds.add(ElementKind::Relation);
    }

    host.invocation.marker("CHECKPAIR_UNINDEXED_START");
    let mut per_kind: [Vec<Option<BlobVerifyResult>>; 3] = std::array::from_fn(|_| {
        if ids_reads {
            (0..blobs.len()).map(|_| None).collect()
        } else {
            Vec::new()
        }
    });
    let mut spans: KindSpans<(usize, usize)> = [None; 3];
    let mut again = refs::Again::default();
    let mut refs_failed: Option<crate::Error> = None;
    let refs_dead = AtomicBool::new(false);
    let phase = {
        let (sets, mut tally) = match &mut refs {
            RefsState::Live { sets, tally } => (Some(&*sets), Some(tally)),
            RefsState::Done(_) => (None, None),
        };
        let refs_dead = &refs_dead;
        let ids_selects = &ids_selects;
        parallel_project_phase(
            file,
            blobs,
            None,
            PairScratch::default,
            |_, buffer, scratch| -> Result<UnindexedPairBlob> {
                let PairScratch {
                    ids,
                    ways,
                    relations,
                } = scratch;
                let ways = ScratchRetention(ways);
                let relations = ScratchRetention(relations);
                let ways = &mut *ways.0;
                let relations = &mut *relations.0;
                ids.lend(|ids| {
                    let (((KindIds { .. }, _), (_, groups)), accepted) = buffer
                        .project_ids_and_refs(|_, _| {
                            let ids = KindIds::new(id_kinds, &mut *ids);
                            let ways = way_spans.then(|| WaySpans::new(None, &mut *ways));
                            let relations =
                                relation_spans.then(|| RelationSpans::new(&mut *relations));
                            ((ids, ways), (relations, GroupKinds::default()))
                        })?;
                    let source = &accepted;
                    let ids_blob = if ids_reads {
                        let mut judges = KINDS.map(|kind| KindJudge::new(kind, limit));
                        ids.each(source, |kind, id| {
                            if ids_selects(kind) {
                                judges[usize::from(kind.ordinal())].push(id, None);
                            }
                            Ok(())
                        })?;
                        if ids_selects(ElementKind::Way) {
                            for way in ways.iter() {
                                judges[1].push(way.id, None);
                            }
                        }
                        if ids_selects(ElementKind::Relation) && relation_spans {
                            for relation in relations.iter() {
                                judges[2].push(relation.id, None);
                            }
                        }
                        Some((judges.map(|j| j.r), groups.spans))
                    } else {
                        None
                    };
                    let refs_blob =
                        sets.filter(|_| !refs_dead.load(Ordering::Relaxed))
                            .map(|sets| {
                                refs::judge_unindexed(ids, ways, relations, source, sets, judge)
                            });
                    Ok(UnindexedPairBlob {
                        ids: ids_blob,
                        refs: refs_blob,
                    })
                })
            },
            |seq, blob| {
                if let Some((results, groups)) = blob.ids {
                    for (slots, r) in per_kind.iter_mut().zip(results) {
                        slots[seq] = Some(r);
                    }
                    verify_ids::fold_group_spans(&mut spans, seq, groups);
                }
                let (Some(tally), Some(result)) = (tally.as_deref_mut(), blob.refs) else {
                    return;
                };
                match result {
                    Ok(_) if refs_failed.is_some() => {}
                    Ok(r) => again.merge(seq, r, tally, judge, host),
                    Err(error) => {
                        refs_dead.store(true, Ordering::Relaxed);
                        note_failure(&mut refs_failed, file.locate_blob(&blobs[seq], error));
                    }
                }
            },
            host,
        )
    };
    host.invocation.marker("CHECKPAIR_UNINDEXED_END");
    host.invocation
        .counter("checkpair_physical_blobs", blobs.len() as u64);

    let refs = settle_unindexed(refs, refs_failed, phase, ids_stopped)?;
    // Unstopped, the ID check has read every blob.
    if ids_stopped.is_none() {
        verify_ids::check_type_order(
            &spans,
            &mut scanned.type_order,
            &mut scanned.type_order_total,
            limit,
        );
        for (kind, per_blob) in KINDS.into_iter().zip(per_kind) {
            if verify_ids::selects(&type_filter, kind) {
                scanned.kinds[usize::from(kind.ordinal())] =
                    Some(verify_ids::merge_kind(per_blob, kind, limit)?);
            }
        }
    }

    // The reference check's re-reads and report; its sets are gone before
    // the ID check's duplicate pass allocates.
    let refs = match refs {
        RefsState::Done(outcome) => outcome,
        RefsState::Live {
            mut sets,
            mut tally,
        } => {
            sets.nodes.merge(std::mem::take(&mut tally.node_overflow));
            let (way_again, relation_again) = again.into_schedules(blobs);
            CheckOutcome::stop_on_finding(refs::later_phases(
                file,
                &mut sets,
                tally,
                judge,
                0,
                blobs.len() as u64,
                &way_again,
                &relation_again,
                host,
            ))
        }
    };
    Ok((scanned, refs))
}

#[cfg(test)]
mod tests {
    use super::{
        CheckOutcome, IdAndReferenceOutcomes, Judge, PhaseBlobs, PhaseRun, RefsState, Scanned,
        Sets, Settle, Tally, note_failure, settle_unindexed,
    };
    use crate::commands::check::{StopReason, StoppedCheck};
    use crate::{ElementKind, Error, ErrorKind};

    fn stopped<R>() -> CheckOutcome<R> {
        CheckOutcome::Stopped(StoppedCheck {
            reason: StopReason::PartiallyIndexed,
            blob: None,
            offset: None,
        })
    }

    fn failed<R>(what: &'static str) -> crate::Result<CheckOutcome<R>> {
        Err(Error::invalid_data(what))
    }

    /// Both kinds of defect.
    const DEFECTS: [fn(&'static str) -> Error; 2] = [
        |what| Error::internal(what),
        |what| Error::panicked("a worker", what.into()),
    ];

    /// An error of one check stays beside the outcome of the other, a stop
    /// included. The call fails where neither has one, with the ID check's.
    #[test]
    fn the_call_fails_only_where_neither_check_has_an_outcome() {
        let one = IdAndReferenceOutcomes::settled(failed("ids"), Ok(stopped())).expect("one");
        crate::test_support::assert_err_kind!(
            one.ids,
            ErrorKind::InvalidData { msg, .. } if msg == "ids",
        );
        assert!(one.references.expect("an outcome").report().is_none());

        let other = IdAndReferenceOutcomes::settled(Ok(stopped()), failed("refs")).expect("one");
        crate::test_support::assert_err_kind!(
            other.references,
            ErrorKind::InvalidData { msg, .. } if msg == "refs",
        );

        crate::test_support::assert_err_kind!(
            IdAndReferenceOutcomes::settled(failed("ids"), failed("refs")),
            ErrorKind::InvalidData { msg, .. } if msg == "ids",
        );
    }

    /// A defect is kept over the failures before it, and nothing over it.
    #[test]
    fn a_defect_replaces_an_earlier_failure() {
        for defect in DEFECTS {
            for another in DEFECTS {
                let mut failed = None;
                for (error, kept) in [
                    (Error::invalid_data("first"), "first"),
                    (Error::invalid_data("second"), "first"),
                    (defect("defect"), "defect"),
                    (another("another"), "defect"),
                    (Error::invalid_data("last"), "defect"),
                ] {
                    note_failure(&mut failed, error);
                    let text = failed.as_ref().expect("a failure").to_string();
                    assert!(text.contains(kept), "{text}");
                }
            }
        }
    }

    /// The node phase looks for a defect before it defers its failures, in
    /// both places it keeps them, and leaves every other failure deferred.
    #[test]
    fn a_defect_is_found_wherever_a_phase_keeps_it() {
        let run = |phase: crate::error::Result<()>, refs_failed| {
            let mut run = PhaseRun::new(ElementKind::Node, false, true);
            run.phase = phase;
            run.refs_failed = refs_failed;
            let defect = run.take_defect().map(|e| e.to_string());
            let kept = [run.phase.err(), run.refs_failed].map(|e| e.map(|e| e.to_string()));
            (defect, kept)
        };
        let data = || Error::invalid_data("data");
        let text = |t: &str| Some(t.to_owned());
        assert_eq!(run(Ok(()), None), (None, [None, None]));
        assert_eq!(
            run(Err(data()), Some(data())),
            (None, [text("data"), text("data")])
        );
        for defect in DEFECTS {
            let expected = text(&defect("a defect").to_string());
            assert_eq!(
                run(Err(defect("a defect")), Some(data())),
                (expected.clone(), [None, text("data")])
            );
            assert_eq!(
                run(Err(data()), Some(defect("a defect"))),
                (expected, [text("data"), None])
            );
        }
    }

    /// A phase that ends in a defect ends the call, also where only the
    /// reference check read it and had failed before.
    #[test]
    fn a_defect_that_ends_a_phase_is_not_lost_behind_a_failed_check() {
        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let judge = Judge {
            check_relations: true,
            limit: Some(0),
        };
        let mut refs = RefsState::Live {
            sets: Sets::allocate(0, judge),
            tally: Tally::default(),
        };
        let mut scanned = Scanned {
            type_order: Vec::new(),
            type_order_total: 0,
            kinds: [None, None, None],
        };
        let mut settle = Settle {
            refs: &mut refs,
            ids_stopped: &mut None,
            scanned: &mut scanned,
            limit: None,
            judge,
            refs_blobs: &PhaseBlobs {
                node: 0,
                unindexed: 0,
                way: 0,
                relation: 1,
            },
            host: &entered,
        };
        let mut run = PhaseRun::new(ElementKind::Relation, false, true);
        run.refs_failed = Some(Error::invalid_data("a member"));
        run.phase = Err(Error::internal("defect"));
        crate::test_support::assert_err_kind!(
            settle.apply(run, 1),
            ErrorKind::Internal { msg, .. } if msg == "defect",
        );
    }

    /// A defect ends the call, whatever the other check has to show.
    #[test]
    fn a_defect_of_either_check_fails_the_call() {
        for defect in DEFECTS {
            for (ids, references) in [
                (Err(defect("defect")), Ok(stopped())),
                (Ok(stopped()), Err(defect("defect"))),
                (failed("ids"), Err(defect("defect"))),
                (Err(defect("defect")), failed("refs")),
            ] {
                let error = IdAndReferenceOutcomes::settled(ids, references)
                    .expect_err("a defect fails the call");
                assert!(error.is_defect(), "{error:?}");
            }
        }
    }

    /// The one read of an unindexed file: whichever way a defect reaches its
    /// end, the call fails with it, beside a check that stopped or failed
    /// before, a read that failed after it, and an ID check that still reads.
    #[allow(clippy::too_many_lines)] // one table
    #[test]
    fn a_defect_in_the_read_of_an_unindexed_file_fails_the_call() {
        let call = |ids: Option<StoppedCheck>, refs, refs_failed, phase| {
            let mut ids_stopped = ids;
            let refs = settle_unindexed(refs, refs_failed, phase, &mut ids_stopped)?;
            let RefsState::Done(references) = refs else {
                panic!("the reference check has ended");
            };
            let ids = Ok(CheckOutcome::Stopped(ids_stopped.expect("ended too")));
            IdAndReferenceOutcomes::settled(ids, references)
        };
        let live = || RefsState::Live {
            sets: Sets::allocate(
                0,
                Judge {
                    check_relations: true,
                    limit: Some(0),
                },
            ),
            tally: Tally::default(),
        };
        let stop = || {
            let CheckOutcome::Stopped(stop) = stopped::<()>() else {
                unreachable!("stopped");
            };
            stop
        };
        let partial = || crate::error::new_partial_indexdata("some blobs have none");
        assert!(
            StoppedCheck::from_error(&partial()).is_some(),
            "a stop, not a failure"
        );
        let data = || Error::invalid_data("data");

        for defect in DEFECTS {
            let defect = || defect("defect");
            for (what, ids, refs, refs_failed, phase) in [
                ("read", None, live(), None, Err(defect())),
                (
                    "read, refs failed",
                    None,
                    live(),
                    Some(data()),
                    Err(defect()),
                ),
                (
                    "read, refs stopped",
                    None,
                    RefsState::Done(Ok(stopped())),
                    None,
                    Err(defect()),
                ),
                (
                    "read, refs failed in an earlier phase",
                    None,
                    RefsState::Done(failed("earlier")),
                    None,
                    Err(defect()),
                ),
                (
                    "read, ids stopped",
                    Some(stop()),
                    live(),
                    None,
                    Err(defect()),
                ),
                (
                    "judged, then a stop",
                    None,
                    live(),
                    Some(defect()),
                    Err(partial()),
                ),
                (
                    "judged, then a failure",
                    None,
                    live(),
                    Some(defect()),
                    Err(data()),
                ),
                (
                    "judged, ids stopped",
                    Some(stop()),
                    live(),
                    Some(defect()),
                    Ok(()),
                ),
                (
                    "judged, ids stopped, then a failure",
                    Some(stop()),
                    live(),
                    Some(defect()),
                    Err(data()),
                ),
            ] {
                let error = call(ids, refs, refs_failed, phase).expect_err(what);
                assert!(error.is_defect(), "{what}: {error:?}");
            }
        }

        // Without a defect the first failure of each check is its own.
        let outcomes = call(
            Some(stop()),
            live(),
            Some(Error::invalid_data("a ref")),
            Err(data()),
        )
        .expect("the ID check has an outcome");
        crate::test_support::assert_err_kind!(
            outcomes.references,
            ErrorKind::InvalidData { msg, .. } if msg == "a ref",
        );
        crate::test_support::assert_err_kind!(
            call(None, live(), Some(Error::invalid_data("a ref")), Err(data())),
            ErrorKind::InvalidData { msg, .. } if msg == "data",
        );
        let outcomes = call(None, live(), None, Err(partial())).expect("both stopped");
        assert!(outcomes.references.expect("stopped").report().is_none());
    }
}
