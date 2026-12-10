//! The one engine of the block-pair merge over two indexed inputs, for the
//! text diff and derive (`diff --format osc`) alike, at every `-j`.
//!
//! A planner thread reads each input once, in file order, as one
//! sequential stream ([`BlobCursor`]: every header checked as it arrives,
//! `--direct-io` and page-cache eviction honoured), and cuts each kind into
//! work units: an OSM-order key [`Window`] `[start, end)` and the frames of
//! both inputs that intersect it. Units run on the ordered pool
//! ([`run_ordered_streams_started`]); each worker merges its unit
//! ([`block_pair_merge_phase`]) and streams its output in bounded chunks,
//! which the calling thread hands to the command in unit order. The engine
//! writes no scratch (a command's sink may: derive spills a unit's output
//! once its channel is full), and no header is walked ahead of the merge.
//!
//! # Cuts
//!
//! A unit of kind `k` takes frames from both inputs in order of their
//! claimed first keys, and closes once it holds [`DIFF_UNIT_TARGET_BYTES`]
//! at the next cut its closure rule allows: the end is the smaller of the
//! two inputs' next first keys, and it must lie past every first key the
//! unit took, so every frame intersecting `[start, end)` is in the unit and
//! every later frame lies at or past `end` (blobs ascend, and a claimed
//! first key bounds a blob's elements from below). A frame whose claim
//! reaches `end` or beyond is carried into the next unit too, sharing one
//! allocation, and each unit clips it to its own window, so every element
//! falls in exactly one unit and a carried blob is read once but decoded
//! once per unit it touches. Cuts may fall at either input's blobs, so a
//! long one-sided stretch, a kind one input lacks and a huge blob on one
//! side all cut normally. Keys rather than raw IDs order negative IDs the
//! way the merge does; a mixed-sign blob's claimed first key is
//! conservatively key 0, which can only delay a cut.
//!
//! The only stretch no cut can split is a run of blobs starting at one ID
//! (duplicate IDs across blobs). A unit that reaches
//! [`DIFF_UNIT_CAP_BYTES`] without a cut is refused as a resource limit,
//! naming the ID; that is far above what duplicate-free input reaches.
//!
//! # Trust
//!
//! Membership is planned from indexdata ranges before any body is decoded
//! (reference/indexdata-trust.md). Every block a worker decodes is refused
//! unless its claim is exact and its elements in order, before it is
//! clipped, so no element can fall outside every unit's window: a carried
//! frame's last unit is the one its exact claimed last lies in. A
//! byte-identical pair skipped undecoded is believed.
//!
//! # Progress and failures
//!
//! The planner blocks only on its bounded queue; a worker holds its whole
//! unit and never waits on the planner; the calling thread pulls the next
//! unit only when the pool's window has room. A planner failure (an input
//! defect, a cancellation) becomes the run's failure at the position of the
//! unit it did not produce, after every earlier unit, so an earlier unit's
//! own failure is reported first. A planner that ends without a terminal
//! message panicked; its panic is surfaced at the join.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::ElementKind;
use crate::error::{Error, Result};
use crate::ordered_pool::{Emitter, StreamConfig, StreamConsumer, run_ordered_streams_started};
use crate::osc::merge_join::{
    BlobCursor, BlockDecode, BlockPairMergeStats, BlockPairSide, ElementDetail, Frame,
    MergeDetails, MergeSink, Window, block_pair_merge_phase,
};
use crate::osm_id::OsmIdKey;
use crate::read::input::PinnedInput;
use crate::tunables::{
    DIFF_OUTPUT_CHUNK_DEPTH, DIFF_UNIT_CAP_BYTES, DIFF_UNIT_LONE_ELEMENTS, DIFF_UNIT_QUEUE_DEPTH,
    DIFF_UNIT_TARGET_BYTES, DIFF_UNIT_WINDOW_SLACK,
};

/// One kind's pass and its sidecar markers.
pub(super) struct Phase {
    pub(super) kind: ElementKind,
    pub(super) start_marker: &'static str,
    pub(super) end_marker: &'static str,
}

/// A unit's way out to the consumer, as its sink sees it.
pub(super) trait UnitOut<T> {
    /// Hand one item over, blocking while the unit's channel is full.
    fn send(&mut self, item: T) -> Result<()>;
    /// Hand one item over if the channel has room; `Some(item)` back when
    /// it is full.
    fn try_send(&mut self, item: T) -> Result<Option<T>>;
    /// Nothing this unit produces can be delivered any more.
    fn abandoned(&self) -> bool;
}

/// A command's worker-side sink: it records one unit's merge actions and
/// hands its output over in chunks as it goes.
pub(super) trait UnitSink: Send {
    /// One chunk of output.
    type Item: Send;
    /// The unit's counts.
    type Stats: Send;

    /// Record one merge action, handing over any chunks it made due.
    fn record_into(
        &mut self,
        kind: ElementKind,
        action: crate::osc::merge_join::BlockMergeAction<'_>,
        out: &mut dyn UnitOut<Self::Item>,
    ) -> Result<()>;

    /// The unit is merged: hand over the remaining output, return the
    /// counts.
    fn finish_into(self, out: &mut dyn UnitOut<Self::Item>) -> Result<Self::Stats>;

    /// The equality the merge judges same-ID pairs by (see
    /// [`MergeSink::equality`]). No default, as there.
    fn equality(&self) -> crate::content::Equality;

    fn details(&self) -> MergeDetails;
}

/// A command's side of the run, on the calling thread: it receives every
/// unit's chunks and counts in unit order.
pub(super) trait UnitConsumer {
    type Sink: UnitSink;

    /// Names a worker panic in the error it becomes.
    const WORKER: &'static str;

    /// A chunk of the current unit's output.
    fn item(&mut self, item: <Self::Sink as UnitSink>::Item) -> Result<()>;

    /// The current unit's counts, after its last chunk.
    fn finish_unit(&mut self, stats: <Self::Sink as UnitSink>::Stats) -> Result<()>;

    /// A kind's units are all consumed: how many there were, and the most
    /// and fewest blobs one held (sidecar counters).
    fn on_kind_end(
        &mut self,
        _kind: ElementKind,
        _units: usize,
        _max_blobs: usize,
        _min_blobs: usize,
        _invocation: &crate::host::Recorder,
    ) {
    }

    /// The fault plan's unit-panic hook for this command.
    #[cfg(pbfhogg_test_hooks)]
    fn panic_hook(faults: &crate::test_hooks::FaultPlan) -> &std::sync::atomic::AtomicUsize;

    /// The panic message of an armed unit.
    #[cfg(pbfhogg_test_hooks)]
    fn panic_message(idx: usize) -> String;
}

/// One work unit: a window of one kind and both inputs' frames meeting it.
struct Unit {
    kind: ElementKind,
    window: Window,
    old: Vec<Frame>,
    new: Vec<Frame>,
}

/// What a finished unit hands back besides its chunks.
struct UnitEnd<S> {
    stats: S,
    merge: BlockPairMergeStats,
}

/// The planner's messages, in order: units, then exactly one terminal.
enum PlanMsg {
    Unit(Unit),
    Done,
    Failed(Error),
}

/// Merge both pinned inputs over `phases`, at up to `jobs` workers, into
/// `consumer`. Returns the merge's shadow counters summed over every unit.
/// A phase whose kind neither input holds is skipped, markers included.
///
/// `prints_every_element` says the command's output holds a line for every
/// element, common ones included (a text diff without `-c`). The planner
/// then counts every frame's claimed elements toward the element cut, not
/// only single-sided frames', which limits a unit's run-ahead text to about
/// its channel (verbose details, or frames on both inputs too large for any
/// cut between them, can still pass it; the text diff's sink absorbs that in
/// memory up to `DIFF_TEXT_OVERFLOW_BYTES`); see [`DIFF_UNIT_LONE_ELEMENTS`]. It steers scheduling only, never the bytes.
#[allow(clippy::too_many_arguments)]
pub(super) fn run<C: UnitConsumer>(
    old: &PinnedInput,
    new: &PinnedInput,
    phases: &[Phase],
    jobs: usize,
    direct_io: bool,
    skip_equal_blobs: bool,
    prints_every_element: bool,
    make_sink: &(dyn Fn(usize) -> C::Sink + Sync),
    consumer: &mut C,
    host: &crate::host::Entered<'_>,
) -> Result<BlockPairMergeStats> {
    let kinds: Vec<ElementKind> = phases.iter().map(|p| p.kind).collect();
    // A kind restriction leaves whole sections of both inputs unread: the
    // cursors read by position and pass over excluded payloads unread.
    // Without one every body is read, which the stream does with readahead.
    let restricted = [ElementKind::Node, ElementKind::Way, ElementKind::Relation]
        .iter()
        .any(|kind| !kinds.contains(kind));
    let old_cursor = BlobCursor::open(old.into(), direct_io, restricted, host)?;
    let new_cursor = BlobCursor::open(new.into(), direct_io, restricted, host)?;
    let old_path = Arc::clone(old_cursor.path());
    let new_path = Arc::clone(new_cursor.path());
    let cut = UnitCut::new(&host.invocation, prints_every_element);
    let workers = jobs.max(1);
    let invocation = &host.invocation;
    let stop = Arc::new(AtomicBool::new(false));
    let old_cursor = old_cursor.stopping_on(Arc::clone(&stop));
    let new_cursor = new_cursor.stopping_on(Arc::clone(&stop));

    crate::threads::scope(invocation, |scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<PlanMsg>(DIFF_UNIT_QUEUE_DEPTH);
        // The planner is spawned once the pool's workers exist, so that no
        // optional thread its reads start (speculative helpers, a direct
        // stream's read-ahead) takes a thread the pool needs.
        let mut planner = None;
        let mut plan_parts = Some(([old_cursor, new_cursor], kinds, tx, Arc::clone(&stop)));
        let mut start_planner = || -> Result<()> {
            let Some((mut cursors, kinds, tx, stop)) = plan_parts.take() else {
                return Err(Error::internal("diff unit planner started twice"));
            };
            let spawned = scope.spawn(move || {
                let planned = plan_with_helpers(&mut cursors, &kinds, cut, &tx, invocation);
                // The consumer is gone and told the walk to stop: there is
                // nobody to tell, and the walk's error is only how it ended.
                if stop.load(Relaxed) {
                    return;
                }
                let msg = match planned {
                    Ok(()) => PlanMsg::Done,
                    Err(e) => PlanMsg::Failed(e),
                };
                // A refused send means the consumer is gone; nothing to tell.
                tx.send(msg).ok();
            });
            planner = Some(spawned.map_err(|e| Error::from(e).context("spawn diff unit planner"))?);
            Ok(())
        };

        let result = {
            // Dropped once `drive` has returned or unwound, before the join.
            let _end = EndPlanner {
                stop: &stop,
                #[cfg(pbfhogg_test_hooks)]
                faults: invocation.faults(),
            };
            drive::<C>(
                rx,
                &mut start_planner,
                phases,
                workers,
                skip_equal_blobs,
                make_sink,
                consumer,
                (&old_path, &new_path),
                invocation,
            )
        };
        // `drive` consumed the receiver, so a planner blocked sending has
        // already been released; one still walking stops at its next frame.
        match planner.map(crate::threads::Handle::join) {
            None | Some(Ok(())) => result,
            Some(Err(payload)) => Err(crate::error::panic_error("diff unit planner", payload)),
        }
    })
}

/// Stops a planner still walking when the calling thread's side ends, on a
/// return and on an unwind alike.
struct EndPlanner<'a> {
    stop: &'a AtomicBool,
    #[cfg(pbfhogg_test_hooks)]
    faults: &'a crate::test_hooks::FaultPlan,
}

impl Drop for EndPlanner<'_> {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        // A planner held by a test waits for the flag.
        #[cfg(pbfhogg_test_hooks)]
        self.faults.ring();
    }
}

/// [`plan`], with speculative helpers reading ahead of each cursor that reads
/// by position (`read::positional`): the headers, and the bodies of the
/// selected kinds. A stream, which reads every body, has none.
fn plan_with_helpers(
    cursors: &mut [BlobCursor; 2],
    kinds: &[ElementKind],
    cut: UnitCut,
    tx: &std::sync::mpsc::SyncSender<PlanMsg>,
    invocation: &crate::host::Recorder,
) -> Result<()> {
    let seeds = [cursors[0].speculation_seed(), cursors[1].speculation_seed()];
    if seeds.iter().all(Option::is_none) {
        return plan(cursors, kinds, cut, tx, invocation);
    }
    let reads = |header: &crate::blob::WireBlobHeader| {
        header.index().is_some_and(|idx| kinds.contains(&idx.kind))
    };
    crate::threads::scope(invocation, |scope| {
        let helpers = seeds.map(|seed| {
            seed.map(|seed| {
                crate::read::positional::speculate(scope, seed, Some(&reads), invocation)
            })
        });
        let planned = plan(cursors, kinds, cut, tx, invocation);
        // Stopped before the scope joins them.
        drop(helpers);
        planned
    })
}

/// The calling thread's side: pull units from the planner into the pool and
/// consume their output in unit order.
#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn drive<C: UnitConsumer>(
    rx: std::sync::mpsc::Receiver<PlanMsg>,
    start_planner: &mut dyn FnMut() -> Result<()>,
    phases: &[Phase],
    workers: usize,
    skip_equal_blobs: bool,
    make_sink: &(dyn Fn(usize) -> C::Sink + Sync),
    consumer: &mut C,
    paths: (&Arc<std::path::Path>, &Arc<std::path::Path>),
    invocation: &crate::host::Recorder,
) -> Result<BlockPairMergeStats> {
    // The kind and blob count of every issued unit, in issue order, for the
    // consumer side to read as it reaches each unit (both on this thread).
    let issued: Rc<RefCell<VecDeque<(ElementKind, usize)>>> = Rc::default();
    let mut source = {
        let issued = Rc::clone(&issued);
        // A kind's start marker fires as its first unit is issued to the
        // pool, when its merge work can begin; its end marker fires once its
        // last unit is consumed. Kinds overlap between the two.
        let mut last_issued: Option<ElementKind> = None;
        move || -> Result<Option<Unit>> {
            match rx.recv() {
                Ok(PlanMsg::Unit(unit)) => {
                    if last_issued != Some(unit.kind) {
                        last_issued = Some(unit.kind);
                        if let Some(phase) = phases.iter().find(|p| p.kind == unit.kind) {
                            invocation.marker(phase.start_marker);
                        }
                    }
                    issued
                        .borrow_mut()
                        .push_back((unit.kind, unit.old.len() + unit.new.len()));
                    Ok(Some(unit))
                }
                Ok(PlanMsg::Done) => Ok(None),
                Ok(PlanMsg::Failed(e)) => Err(e),
                // The planner always ends with a terminal unless it
                // panicked; the join reports the panic itself.
                Err(_) => Err(Error::internal("diff unit planner ended without finishing")),
            }
        }
    };

    let mut adapter = Adapter {
        consumer,
        phases,
        issued,
        current: None,
        merge: BlockPairMergeStats::default(),
        invocation,
    };
    let (old_path, new_path) = paths;
    let config = StreamConfig {
        window: std::num::NonZeroUsize::new(workers + DIFF_UNIT_WINDOW_SLACK)
            .unwrap_or(std::num::NonZeroUsize::MIN),
        depth: DIFF_OUTPUT_CHUNK_DEPTH,
        // Indexed units carry both bodies. Merge the first units while
        // the planner reads enough frames to fill the rest of the window.
        start_workers_after_first: true,
        cancel: invocation,
    };
    let work = |(): &mut (),
                task: usize,
                unit: Unit,
                emitter: &Emitter<
        '_,
        <C::Sink as UnitSink>::Item,
        UnitEnd<<C::Sink as UnitSink>::Stats>,
    >|
     -> Result<UnitEnd<<C::Sink as UnitSink>::Stats>> {
        // A panic in a unit becomes that unit's failure, in unit order. A
        // unit waits on nothing outside the pool, so no other task can be
        // left parked behind it.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Test-only: the fault plan's unit-panic hook simulates a unit
            // worker crash mid-run. Release builds compile this out.
            #[cfg(pbfhogg_test_hooks)]
            if C::panic_hook(invocation.faults()).load(std::sync::atomic::Ordering::Relaxed) == task
            {
                panic!("{}", C::panic_message(task));
            }
            merge_unit(
                &unit,
                (old_path, new_path),
                skip_equal_blobs,
                make_sink(task),
                emitter,
                invocation,
            )
        }))
        .unwrap_or_else(|payload| Err(crate::error::panic_error(C::WORKER, payload)))
    };
    run_ordered_streams_started(
        start_planner,
        // No body advice: the planner's units already carry both inputs'
        // bodies, so the pool's workers fetch none.
        None,
        &mut source,
        workers,
        config,
        |_| (),
        work,
        &mut adapter,
    )?;
    adapter.close_kind();
    Ok(adapter.merge)
}

/// Merge one unit on a worker, streaming its chunks through `emitter`.
fn merge_unit<S: UnitSink>(
    unit: &Unit,
    (old_path, new_path): (&Arc<std::path::Path>, &Arc<std::path::Path>),
    skip_equal_blobs: bool,
    sink: S,
    emitter: &Emitter<'_, S::Item, UnitEnd<S::Stats>>,
    cancel: &crate::host::Recorder,
) -> Result<UnitEnd<S::Stats>> {
    let [old_decode, new_decode] = if sink.equality() == crate::content::Equality::ContentVisibility
    {
        sink.details().only.map(|detail| match detail {
            ElementDetail::Full => BlockDecode::OscShared,
            _ => BlockDecode::Osc,
        })
    } else {
        [BlockDecode::Text; 2]
    };
    let mut old_side = BlockPairSide::new(&unit.old, old_path, unit.window, old_decode);
    let mut new_side = BlockPairSide::new(&unit.new, new_path, unit.window, new_decode);
    let mut chunking = Chunking {
        sink,
        out: EmitterOut(emitter),
    };
    let mut merge = BlockPairMergeStats::default();
    block_pair_merge_phase(
        &mut old_side,
        &mut new_side,
        unit.kind,
        skip_equal_blobs,
        &mut chunking,
        &mut merge,
        cancel,
    )?;
    let Chunking { sink, mut out } = chunking;
    let stats = sink.finish_into(&mut out)?;
    Ok(UnitEnd { stats, merge })
}

/// The pool's emitter as a sink's way out.
struct EmitterOut<'e, 'a, T, E>(&'e Emitter<'a, T, E>);

impl<T, E> UnitOut<T> for EmitterOut<'_, '_, T, E> {
    fn send(&mut self, item: T) -> Result<()> {
        self.0.send(item)
    }

    fn try_send(&mut self, item: T) -> Result<Option<T>> {
        self.0.try_send(item)
    }

    fn abandoned(&self) -> bool {
        self.0.abandoned()
    }
}

/// A unit sink recording the merge's actions through its way out.
struct Chunking<'e, 'a, S: UnitSink> {
    sink: S,
    out: EmitterOut<'e, 'a, S::Item, UnitEnd<S::Stats>>,
}

impl<S: UnitSink> MergeSink for Chunking<'_, '_, S> {
    fn record(
        &mut self,
        kind: ElementKind,
        action: crate::osc::merge_join::BlockMergeAction<'_>,
    ) -> Result<()> {
        self.sink.record_into(kind, action, &mut self.out)
    }

    fn equality(&self) -> crate::content::Equality {
        self.sink.equality()
    }

    fn details(&self) -> MergeDetails {
        self.sink.details()
    }
}

/// The calling thread's consumer: phase markers and per-kind counters
/// around the command's own consumer.
struct Adapter<'a, C: UnitConsumer> {
    consumer: &'a mut C,
    phases: &'a [Phase],
    issued: Rc<RefCell<VecDeque<(ElementKind, usize)>>>,
    /// The kind being consumed, its unit count and blob extremes.
    current: Option<KindTally>,
    merge: BlockPairMergeStats,
    invocation: &'a crate::host::Recorder,
}

struct KindTally {
    kind: ElementKind,
    units: usize,
    max_blobs: usize,
    min_blobs: usize,
}

impl<C: UnitConsumer> Adapter<'_, C> {
    fn phase(&self, kind: ElementKind) -> Option<&Phase> {
        self.phases.iter().find(|p| p.kind == kind)
    }

    /// End the running kind: its end marker and counters.
    fn close_kind(&mut self) {
        if let Some(tally) = self.current.take() {
            self.consumer.on_kind_end(
                tally.kind,
                tally.units,
                tally.max_blobs,
                tally.min_blobs,
                self.invocation,
            );
            if let Some(phase) = self.phase(tally.kind) {
                self.invocation.marker(phase.end_marker);
            }
        }
    }
}

impl<C: UnitConsumer>
    StreamConsumer<<C::Sink as UnitSink>::Item, UnitEnd<<C::Sink as UnitSink>::Stats>>
    for Adapter<'_, C>
{
    fn before_task(&mut self, _task: usize) -> Result<()> {
        let Some((kind, blobs)) = self.issued.borrow_mut().pop_front() else {
            return Err(Error::internal(
                "diff: a unit was consumed that was never issued",
            ));
        };
        if self.current.as_ref().is_none_or(|t| t.kind != kind) {
            // The start marker fired when this kind's first unit was issued.
            self.close_kind();
            self.current = Some(KindTally {
                kind,
                units: 0,
                max_blobs: 0,
                min_blobs: usize::MAX,
            });
        }
        if let Some(tally) = self.current.as_mut() {
            tally.units += 1;
            tally.max_blobs = tally.max_blobs.max(blobs);
            tally.min_blobs = tally.min_blobs.min(blobs);
        }
        Ok(())
    }

    fn item(&mut self, _task: usize, item: <C::Sink as UnitSink>::Item) -> Result<()> {
        self.consumer.item(item)
    }

    fn finish_task(
        &mut self,
        _task: usize,
        end: UnitEnd<<C::Sink as UnitSink>::Stats>,
    ) -> Result<()> {
        self.merge.add(&end.merge);
        self.consumer.finish_unit(end.stats)
    }
}

// ---------------------------------------------------------------------------
// The planner
// ---------------------------------------------------------------------------

/// When the planner closes a unit: the frame-byte target, the element cut,
/// and whether every taken frame's claimed elements count toward it. Both
/// thresholds steer scheduling only; neither reaches the output, the
/// unsplittable-unit cap or any decode limit.
#[derive(Clone, Copy)]
struct UnitCut {
    target: usize,
    lone_elements: u64,
    prints_every_element: bool,
}

impl UnitCut {
    /// The production thresholds, or the fault plan's nonzero overrides in
    /// a test-hooks build (so a small fixture runs every cut).
    fn new(invocation: &crate::host::Recorder, prints_every_element: bool) -> Self {
        #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_mut))]
        let mut cut = Self {
            target: DIFF_UNIT_TARGET_BYTES,
            lone_elements: DIFF_UNIT_LONE_ELEMENTS,
            prints_every_element,
        };
        #[cfg(pbfhogg_test_hooks)]
        {
            use std::sync::atomic::Ordering::Relaxed;
            let faults = invocation.faults();
            let target = faults.diff_unit_target_bytes.load(Relaxed);
            if target > 0 {
                cut.target = target;
            }
            let lone = faults.diff_unit_lone_elements.load(Relaxed);
            if lone > 0 {
                cut.lone_elements = lone;
            }
        }
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
        cut
    }
}

/// Cut every phase's kind into units and send them, then walk the rest of
/// both inputs so a defect past the last selected kind is still refused.
fn plan(
    cursors: &mut [BlobCursor; 2],
    kinds: &[ElementKind],
    cut: UnitCut,
    tx: &std::sync::mpsc::SyncSender<PlanMsg>,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    for &kind in kinds {
        // Both, not short-circuited: each cursor passes the earlier kinds.
        let [old, new] = cursors;
        let old_has = old.reaches(kind)?;
        let new_has = new.reaches(kind)?;
        if !old_has && !new_has {
            continue;
        }
        if !plan_kind(cursors, kind, cut, tx, cancel)? {
            return Ok(());
        }
    }
    let [old, new] = cursors;
    old.finish()?;
    new.finish()
}

/// Cut one kind into units. `Ok(false)` when the consumer is gone.
fn plan_kind(
    cursors: &mut [BlobCursor; 2],
    kind: ElementKind,
    cut: UnitCut,
    tx: &std::sync::mpsc::SyncSender<PlanMsg>,
    cancel: &crate::host::Recorder,
) -> Result<bool> {
    let target = cut.target;
    let mut start: Option<OsmIdKey> = None;
    let mut carry: [Vec<Frame>; 2] = [Vec::new(), Vec::new()];
    loop {
        let mut sides = std::mem::take(&mut carry);
        let mut bytes: usize = sides.iter().flatten().map(|f| f.body.len()).sum();
        // The largest first key of a frame this unit took (carried frames
        // start before `start`, so they never bound the cut).
        let mut max_first: Option<OsmIdKey> = None;
        // Per side, the largest claimed last key in the unit (carry
        // included), and the claimed elements of the frames taken here whose
        // every element becomes output: those no frame of the other side
        // can share a key with or, when common elements print too, every
        // frame taken here. Both sides are summed, an upper bound on the
        // lines (an equal pair is one line). Carried frames never count, or
        // one long carried blob would request a cut after every small frame.
        let mut max_last: [Option<OsmIdKey>; 2] =
            [0, 1].map(|s| sides[s].iter().map(|f| f.desc.last_key()).max());
        let mut lone: u64 = 0;
        let end = loop {
            cancel.check()?;
            let peeks = [cursors[0].peek(kind)?, cursors[1].peek(kind)?];
            let next = peeks
                .iter()
                .enumerate()
                .filter_map(|(side, p)| p.map(|d| (d.first_key(), side)))
                .min();
            let Some((next_first, side)) = next else {
                // The kind is over on both inputs.
                break None;
            };
            let due = bytes >= target || lone >= cut.lone_elements;
            if due && max_first.is_some_and(|m| next_first > m) {
                break Some(next_first);
            }
            if bytes >= DIFF_UNIT_CAP_BYTES {
                return Err(unsplittable(kind, next_first, bytes));
            }
            let Some(frame) = cursors[side].next_of(kind)? else {
                return Err(Error::internal(
                    "diff unit planner: a peeked blob could not be read",
                ));
            };
            bytes += frame.body.len();
            // Strictly apart from the other side, in claimed keys: its next
            // frame starts past this one and nothing of it already in the
            // unit reaches this one's start. A mixed-sign claim (first key 0)
            // is rarely lone, which only delays a cut.
            let other = 1 - side;
            let (first, last) = (frame.desc.first_key(), frame.desc.last_key());
            if cut.prints_every_element
                || (peeks[other].is_none_or(|d| d.first_key() > last)
                    && max_last[other].is_none_or(|m| m < first))
            {
                lone = lone.saturating_add(frame.desc.index.count);
            }
            max_last[side] = Some(max_last[side].map_or(last, |m| m.max(last)));
            max_first =
                Some(max_first.map_or(frame.desc.first_key(), |m| m.max(frame.desc.first_key())));
            sides[side].push(frame);
        };
        let window = Window { start, end };
        if let Some(end) = end {
            for (side, frames) in sides.iter().enumerate() {
                carry[side] = frames
                    .iter()
                    .filter(|f| f.desc.last_key() >= end)
                    .cloned()
                    .collect();
            }
        }
        let [old, new] = sides;
        let unit = Unit {
            kind,
            window,
            old,
            new,
        };
        if tx.send(PlanMsg::Unit(unit)).is_err() {
            return Ok(false);
        }
        match end {
            Some(end) => start = Some(end),
            None => return Ok(true),
        }
    }
}

/// The refusal of a unit no cut can close within the cap.
#[cold]
fn unsplittable(kind: ElementKind, at: OsmIdKey, bytes: usize) -> Error {
    Error::invalid_data(format!(
        "block-pair merge: cannot cut the {} stream into work units: {bytes} bytes of \
         blobs start at or before {} {} without a point to cut between them (one ID \
         repeated across that many blobs). This is a resource limit of the \
         comparison, not a verdict on the file.",
        kind.as_str(),
        kind.as_str(),
        crate::osm_id::osm_id_from_key(at),
    ))
}
