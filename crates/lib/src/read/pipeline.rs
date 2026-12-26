//! Three-stage pipelined PBF reader.
//!
//! Overlaps sequential I/O with parallel decompression and protobuf parsing,
//! delivering decoded `PrimitiveBlock`s to a caller-supplied closure in file order.

#[cfg(feature = "changes")]
pub(crate) mod pair;

use super::blob::{BlobReader, BlobType, DecompressPool, Step, UnknownFrames, WireBlobHeader};
use super::block::PrimitiveBlock;
use super::pipeline_metrics::PipelineMetrics;
use crate::blob_meta::{BlobFilter, BlobIndex};
use crate::error::Result;
use crate::reorder_buffer::ReorderBuffer;
use crate::tunables::{
    DECODE_WORKERS_FALLBACK, DECODE_WORKERS_MIN, DECODE_WORKERS_RESERVED, DEFAULT_DECODE_AHEAD,
    DEFAULT_READ_AHEAD,
};
use std::cell::RefCell;
use std::io::Read;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

type RawItem = (usize, crate::error::Result<crate::blob::Blob>);

use crate::tunables::FILTER_DRAIN_BUF_BYTES;

/// Notes, once per run (checked at most once per pipeline), that a selection
/// can skip nothing because the input's first data blob carries no indexdata
/// (the common "why is my filtered read slow" case). Pending for a blob
/// filter with an indexdata-backed part (a kind unwanted or a bbox: a
/// tag-key-only filter skips through tagdata, which this note does not
/// cover), and for a transform that asks for it
/// ([`DecodeTransform::notes_unindexed`]); inert otherwise. Costs one branch
/// per blob on the reader thread after the first data blob.
struct UnindexedFilterNote {
    pending: bool,
}

impl UnindexedFilterNote {
    fn new(filter: Option<&BlobFilter>, transform_notes: bool) -> Self {
        Self {
            pending: transform_notes || filter.is_some_and(BlobFilter::uses_index),
        }
    }

    fn observe(
        &mut self,
        indexed: Option<bool>,
        diagnostics: &crate::host::Diagnostics,
        invocation: &crate::host::Recorder,
    ) {
        if !self.pending {
            return;
        }
        let Some(indexed) = indexed else { return };
        self.pending = false;
        if !indexed {
            // Once per invocation: multi-pass commands open several
            // filtered pipelines over the same input.
            super::header_walker::emit_unindexed_filter_note(diagnostics, invocation);
            invocation.counter("pipeline_filter_without_indexdata", 1);
        }
    }
}

/// One decode slot's result as it crosses to the consumer: `None` delivers
/// nothing (a transform declined the blob), and the permit rides with it until
/// the consumer has handled it.
type DecodedItem<T> = (usize, Option<Result<T>>, Option<Permit>);

/// Returns `true` if the blob should be skipped based on the filter.
///
/// Checks indexdata (element type + spatial bbox) and tagdata (tag key presence).
/// Only readable metadata can rule a blob out.
pub(super) fn should_skip_blob(
    filter: &BlobFilter,
    header: &WireBlobHeader,
    index: Option<&BlobIndex>,
) -> bool {
    if let Some(idx) = index
        && !filter.wants_index(idx)
    {
        return true;
    }
    if filter.has_tag_filter()
        && let Some(tag_idx) = header.tag_index()
        && !filter.wants_tag_index(&tag_idx)
    {
        return true;
    }
    false
}

/// What stage 1 passes over by header: the blob filter's rejections and the
/// transform's ([`DecodeTransform::wants`]).
struct Selection<'a, X> {
    filter: Option<&'a BlobFilter>,
    transform: Option<&'a X>,
}

impl<X: DecodeTransform> Selection<'_, X> {
    fn new<'a>(
        filter: Option<&'a BlobFilter>,
        transform: &'a X,
        selects: bool,
    ) -> Selection<'a, X> {
        Selection {
            filter,
            transform: selects.then_some(transform),
        }
    }

    /// Whether anything can be rejected by header.
    fn can_reject(&self) -> bool {
        self.transform.is_some() || self.filter.is_some_and(BlobFilter::can_reject)
    }

    /// Whether a frame is decided by header at all.
    fn active(&self) -> bool {
        self.transform.is_some() || self.filter.is_some()
    }

    /// Whether the data frame with `header` (its indexdata `index`) is
    /// passed over.
    fn skips(&self, header: &WireBlobHeader, index: Option<&BlobIndex>) -> bool {
        self.rejection(header, index).is_some()
    }

    /// Which part of the selection passes the frame over: the blob filter
    /// first.
    fn rejection(&self, header: &WireBlobHeader, index: Option<&BlobIndex>) -> Option<Rejection> {
        if self
            .filter
            .is_some_and(|filter| should_skip_blob(filter, header, index))
        {
            return Some(Rejection::Filter);
        }
        self.transform
            .is_some_and(|transform| !transform.wants(header))
            .then_some(Rejection::Transform)
    }
}

/// Who passed a frame over.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rejection {
    Filter,
    Transform,
}

/// Stage 1 of [`run_pipeline`]: the blobs of `reader` (those `selection`
/// keeps) into `raw_tx` in file order, the first error as the last item.
fn feed_raw<R: Read + Send, X: DecodeTransform>(
    mut reader: BlobReader<R>,
    selection: &Selection<'_, X>,
    raw_tx: &SyncSender<RawItem>,
    diagnostics: &crate::host::Diagnostics,
    invocation: &crate::host::Recorder,
    shutdown: &AtomicBool,
) {
    let metrics = &invocation.metrics().pipeline;
    let mut unindexed = UnindexedFilterNote::new(
        selection.filter,
        selection
            .transform
            .is_some_and(DecodeTransform::notes_unindexed),
    );
    let mut scratch = [0; FILTER_DRAIN_BUF_BYTES];
    let mut seq = 0;
    // loop-ends: each pass takes one frame; EOF, an error or a closed channel breaks out
    while !shutdown.load(Relaxed) {
        let mut indexed = None;
        let mut rejection = None;
        let step = reader.step(
            |header| {
                if !selection.active() {
                    return false;
                }
                let index = header.index();
                indexed = Some(index.is_some());
                rejection = selection.rejection(header, index.as_ref());
                rejection.is_some()
            },
            &mut scratch,
        );
        let Some(step) = step else { break };
        if step.is_ok() {
            unindexed.observe(indexed, diagnostics, invocation);
        }
        let result = match step {
            Ok(Step::Blob(blob)) => Ok(blob),
            Ok(Step::Rejected) => {
                metrics.blobs_skipped_by_filter.fetch_add(1, Relaxed);
                if rejection == Some(Rejection::Transform)
                    && let Some(transform) = selection.transform
                {
                    transform.passed_over();
                }
                continue;
            }
            Ok(Step::Opaque) => continue,
            Err(e) => Err(e),
        };
        let failed = result.is_err();
        if crate::counters::send_recording_wait(raw_tx, (seq, result), &metrics.raw_send_wait_ns)
            .is_err()
            || failed
        {
            break;
        }
        // This key counts only channel items. Frames tracks the physical
        // ordinal and offset, including the filtered frames.
        seq += 1;
    }
}

/// Bounds decode items admitted but not yet delivered from the reorder buffer.
///
/// Today only the one stage-2 dispatcher thread calls `acquire`, so a single
/// wakeup would suffice - but `release` notifies all waiters anyway. With one
/// waiter the two are the same call; with two, `notify_one` can wake the thread
/// that still cannot proceed and leave the pipeline hung with permits free.
/// Paying nothing now to remove a load-bearing invariant that nothing in the
/// type could enforce is the better trade: a future second acquirer is a
/// correctness question about *this* comment, not a silent deadlock under load.
struct AdmissionGate {
    state: Mutex<GateState>,
    cond: Condvar,
    cap: NonZeroUsize,
    #[cfg(test)]
    observer: Condvar,
}

struct GateState {
    count: usize,
    #[cfg(test)]
    parked: crate::test_support::Parked,
}

impl AdmissionGate {
    fn new(cap: NonZeroUsize) -> Self {
        Self {
            state: Mutex::new(GateState {
                count: 0,
                #[cfg(test)]
                parked: crate::test_support::Parked::default(),
            }),
            cond: Condvar::new(),
            cap,
            #[cfg(test)]
            observer: Condvar::new(),
        }
    }

    /// Take one permit, waiting while the cap is reached. Returns `None` when
    /// a permit was free, else the nanoseconds spent from first finding the
    /// cap full to taking one (spurious wakes included): the clock starts
    /// only on that slow path, so an admission that does not wait reads no
    /// clock.
    fn acquire(&self) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut blocked: Option<crate::counters::Stopwatch> = None;
        while state.count >= self.cap.get() {
            if blocked.is_none() {
                blocked = Some(crate::counters::Stopwatch::start());
            }
            #[cfg(test)]
            state.parked.enter(&self.observer);
            state = self
                .cond
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            state.parked.leave();
        }
        state.count += 1;
        blocked.map(|watch| watch.elapsed_ns())
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            state.count > 0,
            "decode admission permit released below zero"
        );
        state.count -= 1;
        drop(state);
        self.cond.notify_all();
    }
}

struct Permit(Arc<AdmissionGate>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Runtime-tunable pipeline buffering configuration.
///
/// Depths stay nonzero because `sync_channel(0)` is a rendezvous channel, not
/// an empty buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PipelineConfig {
    read_ahead: NonZeroUsize,
    decode_ahead: NonZeroUsize,
    /// Whether each decoded data block is checked against its blob's
    /// indexdata kind claim. Under [`KindClaims::Refuse`] the reader parses
    /// every blob's indexdata, and a decoded block holding an element of a
    /// kind other than the claim is refused inside the decode step, before
    /// the transform sees it (`IndexdataMismatch` with a `KindContradiction`,
    /// located at the blob). A blob the filter skips, or a transform declines
    /// to decode, is not checked: the refusal costs no decode. `Unchecked`
    /// (the default) checks nothing. Sequential iteration (`for_each`,
    /// `par_map_reduce`) never runs this engine and is unaffected.
    ///
    /// [`KindClaims::Refuse`]: crate::scan::classify::KindClaims::Refuse
    kind_claims: crate::scan::classify::KindClaims,
}

impl PipelineConfig {
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn set_kind_claims(&mut self, claims: crate::scan::classify::KindClaims) {
        self.kind_claims = claims;
    }

    fn depth(value: usize) -> NonZeroUsize {
        NonZeroUsize::new(value).unwrap_or(NonZeroUsize::MIN)
    }

    pub(crate) fn set_read_ahead(&mut self, value: usize) {
        self.read_ahead = Self::depth(value);
    }

    pub(crate) fn set_decode_ahead(&mut self, value: usize) {
        self.decode_ahead = Self::depth(value);
    }
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            read_ahead: Self::depth(DEFAULT_READ_AHEAD),
            decode_ahead: Self::depth(DEFAULT_DECODE_AHEAD),
            kind_claims: crate::scan::classify::KindClaims::Unchecked,
        }
    }
}

/// What the engine runs on a decode worker for each blob.
///
/// [`apply`](Self::apply) is called for every data blob the reader yields
/// after the leading header ([`DataBlob`]), concurrently and in unspecified
/// order (the consumer still sees the results in file order), except one the
/// blob filter
/// or [`wants`](Self::wants) passes over, which never reaches it. It runs inside the engine's
/// `catch_unwind`, and an error it returns is located at the blob by the
/// engine.
///
/// The plain pipelined surfaces run [`Blocks`], which hands the decoded
/// block itself to the consumer; full-scan commands run their per-block
/// work here instead, so only the compact result crosses to the ordered
/// consumer (ADR-0009).
pub(crate) trait DecodeTransform: Sync {
    type Out: Send;

    /// Whether the reader parses each blob header's indexdata, so
    /// [`crate::blob::Blob::index`] answers in `apply`. With no blob filter
    /// set, the engine skips parsing it otherwise.
    const PARSE_INDEXDATA: bool;

    /// Whether [`Self::wants`] can reject a data blob. When it can, the
    /// engine decides each data frame by its header with it, as it does with
    /// a blob filter, before fetching anything.
    /// Asked once per read.
    fn selects(&self) -> bool {
        false
    }

    /// Whether a read whose first data blob has no indexdata notes that
    /// [`Self::wants`] cannot skip unindexed blobs, as a read with a blob
    /// filter that uses indexdata does. Off by default: a command that
    /// proceeds without indexdata silently (export) leaves it so. Consulted
    /// only when [`Self::selects`].
    fn notes_unindexed(&self) -> bool {
        false
    }

    /// Whether this transform needs the data blob whose header is `header`
    /// (its indexdata parsed when [`Self::PARSE_INDEXDATA`]), judged from the
    /// header alone. A blob it rejects is passed over like one the blob filter
    /// skips: on a regular file its payload is never read
    /// (`super::positional_source`), and it never reaches [`Self::apply`].
    /// Consulted only when [`Self::selects`].
    fn wants(&self, _header: &WireBlobHeader) -> bool {
        true
    }

    /// Stage 1 passed over a data blob [`Self::wants`] rejected (and the
    /// blob filter, if any, did not), its framing and extent accounted for:
    /// once per such blob, on the read's own walk only.
    fn passed_over(&self) {}

    /// The slot's result: `None` delivers nothing for this blob. `decode`
    /// decodes the blob as a data block, or runs a projection over its
    /// decompressed bytes (both on the worker's reused scratch).
    fn apply(&self, blob: DataBlob<'_>, decode: Decoder<'_>) -> Option<Result<Self::Out>>;
}

/// A blob the engine hands a transform: always an `OsmData` blob, which is
/// all a pipelined read delivers (a later `OSMHeader` is refused by the frame
/// walk, and a frame of unknown type is passed over or refused by the
/// reader before it is read). Its indexdata and provenance are the blob's.
#[derive(Clone, Copy)]
pub(crate) struct DataBlob<'a>(&'a crate::blob::Blob);

impl<'a> DataBlob<'a> {
    /// `blob` as a data blob; any other type reaching a transform is a
    /// breach of the engine's own invariant.
    fn of(blob: &'a crate::blob::Blob) -> Result<Self> {
        if blob.get_type() == BlobType::OsmData {
            Ok(Self(blob))
        } else {
            Err(crate::Error::internal(
                "a pipelined read handed a transform a blob that is not OSMData",
            ))
        }
    }
}

impl std::ops::Deref for DataBlob<'_> {
    type Target = crate::blob::Blob;

    fn deref(&self) -> &crate::blob::Blob {
        self.0
    }
}

thread_local! {
    // Thread-local scratch buffers for a block's string table and group
    // ranges, one pair per decode worker, avoiding a fresh pair of
    // Vec<(u32, u32)> per blob. They live on the read's own decode pool,
    // which is joined (thread-local destructors included) before the read
    // ends, so what they retain lasts one read, never across reads; for
    // `into_blocks_pipelined` that read runs in the background, so it lasts
    // while a paused iterator holds the read open.
    //
    // They follow the retention rule (`retention::release_scratch` against
    // `MAX_RETAINED_SCRATCH_CAPACITY`) after every blob (`ScratchGrowth`), as
    // every other worker that reuses the same two lists does, through
    // `read::parse_scratch::ParseScratch` or, in apply-changes, by hand. They
    // stay raw here because `ScratchGrowth` counts growth before it releases
    // (`parse_scratch` says why). On the measured planet file the largest any worker
    // reached was 2 MiB for the string table and 4 KiB for the groups
    // (`pipeline_scratch_*_capacity_peak_bytes` of a planet pipelined read,
    // bygg, 30 decode workers, at 82be10a4; table sizes are the data's),
    // so the 4 MiB line never fires there and costs one capacity compare
    // per list per blob. What each worker keeps below the line is the
    // working set the next large block needs. Above it, inputs the planet
    // file does not contain (an entry is at least two wire bytes, so a
    // 32 MiB block can grow the table to 128 MiB, four times its payload;
    // hostile input, or a writer packing far more strings per block) would
    // otherwise leave every worker that ever parsed one holding it for the
    // rest of the read, including while a paused `into_blocks_pipelined`
    // iterator holds the read open. Releasing bounds that to the workers
    // holding such a block at once; it does not lower the peak of a wave of
    // them, for which a whole-read memory budget would be the control.
    //
    // What the whole pool holds is `pipeline_scratch_pool_capacity_peak_bytes`
    // (the per-worker maxima above bound one worker only). Planet
    // `inspect --extended` (bygg, 30 decode workers, on 26db96fe plus that
    // counter) measured 31.6 MiB of capacity against a 277 MiB peak anon.
    // Building a block's offset tables straight into its payload tail (a
    // count pass per block, or resumable scanning into a growing payload)
    // would remove this list only where the block is built: projections
    // and `validate_in_place` read the tables from scratch, and so does
    // that measured run, so it would remove none of those 31.6 MiB there.
    // On the block-building paths (plain pipelined reads, geocode pass 1,
    // time-filter, the fused altw and tags-filter transforms, getid's
    // accepted projections) it would save the list's working set, which the
    // retention rule already caps between blocks, no peak there is set by
    // this scratch, and it
    // would cost a count pass or extra payload growth on every block plus a
    // validator that reads the tables from two representations. Declined
    // on that evidence, not as impossible: a workload whose peak is this
    // scratch would reopen it.
    static ST_SCRATCH: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
    static GR_SCRATCH: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
}

/// A data blob's decode, as the engine runs it on a decode worker: the
/// decompression buffer from the run's pool, the worker's scratch (its
/// growth recorded for the invocation's peaks) and the run's kind-claim
/// refusal, whichever form the transform asks for.
pub(crate) struct Decoder<'a> {
    blob: &'a crate::blob::Blob,
    pool: Option<&'a Arc<DecompressPool>>,
    /// Refuse a decoded block that contradicts its blob's kind claim.
    refuse_kinds: bool,
    metrics: &'a PipelineMetrics,
    /// The read's running sum of its decode workers' scratch capacity.
    scratch_pool: &'a AtomicU64,
}

/// Byte capacity of a scratch list of `(u32, u32)` pairs.
fn scratch_bytes(list: &Vec<(u32, u32)>) -> usize {
    list.capacity().saturating_mul(size_of::<(u32, u32)>())
}

/// Records a worker's scratch growth over one blob when dropped, so growth
/// made before a transform panics (which the task's `catch_unwind` turns
/// into an error) is counted like any other, then applies the retention
/// rule to both lists and records what it released.
struct ScratchGrowth<'s> {
    st: &'s mut Vec<(u32, u32)>,
    gr: &'s mut Vec<(u32, u32)>,
    before: (usize, usize),
    metrics: &'s PipelineMetrics,
    scratch_pool: &'s AtomicU64,
}

impl Drop for ScratchGrowth<'_> {
    fn drop(&mut self) {
        let grown = (scratch_bytes(self.st), scratch_bytes(self.gr));
        if grown != self.before {
            self.metrics
                .record_scratch_growth(self.scratch_pool, self.before, grown);
        }
        // The blob is done with both lists (whatever it built owns its
        // tables), so an outlier is released here, after its growth counted.
        crate::retention::release_scratch(self.st);
        crate::retention::release_scratch(self.gr);
        let kept = scratch_bytes(self.st).saturating_add(scratch_bytes(self.gr));
        let released = grown.0.saturating_add(grown.1).saturating_sub(kept);
        if released != 0 {
            self.metrics
                .record_scratch_release(self.scratch_pool, released);
        }
    }
}

impl Decoder<'_> {
    /// Run `f` on the worker's two scratch lists, recording what they grew
    /// by.
    fn with_scratch<R>(
        &self,
        f: impl FnOnce(&mut Vec<(u32, u32)>, &mut Vec<(u32, u32)>) -> R,
    ) -> R {
        ST_SCRATCH.with_borrow_mut(|st| {
            GR_SCRATCH.with_borrow_mut(|gr| {
                let before = (scratch_bytes(st), scratch_bytes(gr));
                let growth = ScratchGrowth {
                    st,
                    gr,
                    before,
                    metrics: self.metrics,
                    scratch_pool: self.scratch_pool,
                };
                f(&mut *growth.st, &mut *growth.gr)
            })
        })
    }

    /// The blob as a validated data block.
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the method path `BlockBuffer::block` is not generic over the buffer's lifetime"
    )]
    pub(crate) fn block(self) -> Result<PrimitiveBlock> {
        self.buffer(|buffer| buffer.block())
    }

    /// Run `f` on the blob decompressed into a buffer from the run's pool,
    /// with the worker's string table and group scratch and the run's
    /// kind-claim refusal: `f` validates it as a block
    /// ([`BlockBuffer::block`](super::block::BlockBuffer::block)) or through
    /// a projection ([`BlockBuffer::project`](super::block::BlockBuffer::project)),
    /// which refuse the same blobs, and may build the block from a
    /// projection's validated bytes.
    pub(crate) fn buffer<R>(
        self,
        f: impl FnOnce(super::block::BlockBuffer<'_>) -> Result<R>,
    ) -> Result<R> {
        let buf = if let Some(pool) = self.pool {
            self.blob.decompress_pooled(pool)?
        } else {
            let mut buf = Vec::new();
            self.blob.decompress_into(&mut buf)?;
            buf
        };
        self.with_scratch(|st, gr| {
            f(super::block::BlockBuffer::new(
                buf,
                self.pool,
                st,
                gr,
                self.kind_claim(),
            ))
        })
    }

    /// Validate and summarize without owning the payload. Raw blobs can
    /// lend their bytes for the duration of the worker's projection.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn project<P: super::block::GroupProjection>(
        self,
        make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
    ) -> Result<(P, super::block::BlockScan, usize)> {
        let Some(bytes) = self.blob.checked_raw_payload()? else {
            return self.buffer(|buffer| {
                let (projection, accepted) = buffer.project(make)?;
                Ok((projection, *accepted.scan(), accepted.bytes().len()))
            });
        };
        self.with_scratch(|st, gr| {
            let (projection, scan) =
                super::block::validate_in_place(bytes, st, gr, self.kind_claim(), make)?;
            Ok((projection, scan, bytes.len()))
        })
    }

    fn kind_claim(&self) -> Option<crate::ElementKind> {
        if self.refuse_kinds {
            self.blob.index().map(|index| index.kind)
        } else {
            None
        }
    }
}

/// The identity transform: each data blob decodes and the block itself is
/// delivered. What the plain pipelined surfaces (`for_each_block_pipelined`,
/// `into_blocks_pipelined`) run.
pub(crate) struct Blocks;

impl DecodeTransform for Blocks {
    type Out = PrimitiveBlock;
    const PARSE_INDEXDATA: bool = false;

    #[inline]
    fn apply(&self, _blob: DataBlob<'_>, decode: Decoder<'_>) -> Option<Result<PrimitiveBlock>> {
        Some(decode.block())
    }
}

/// The block-only command transform: each data blob decodes and goes
/// through the closure. What `ElementReader::for_each_fused_block` runs.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) struct BlockOnly<X>(pub(crate) X);

impl<T, X> DecodeTransform for BlockOnly<X>
where
    T: Send,
    X: Fn(PrimitiveBlock) -> Result<T> + Sync,
{
    type Out = T;
    const PARSE_INDEXDATA: bool = false;

    #[inline]
    fn apply(&self, _blob: DataBlob<'_>, decode: Decoder<'_>) -> Option<Result<T>> {
        Some(decode.block().and_then(&self.0))
    }
}

/// Forwards a reader error as a sequenced item. Only a send that finds the
/// channel full records its wait, like every other send in the engine.
fn send_direct_error<T>(
    tx: &SyncSender<DecodedItem<T>>,
    seq: usize,
    e: crate::error::Error,
    metrics: &PipelineMetrics,
) -> bool {
    crate::counters::send_recording_wait(
        tx,
        (seq, Some(Err(e)), None),
        &metrics.decoded_send_wait_ns,
    )
    .is_ok()
}

struct DecodeTask<'scope, X: DecodeTransform> {
    seq: usize,
    blob: crate::blob::Blob,
    tx: SyncSender<DecodedItem<X::Out>>,
    buffer_pool: Arc<DecompressPool>,
    /// Refuse a decoded block that contradicts its blob's kind claim.
    refuse_kinds: bool,
    permit: Permit,
    shutdown: &'scope AtomicBool,
    /// The run's transform, borrowed from the caller for the whole scope.
    transform: &'scope X,
    /// The path of the reader the blob came from, borrowed from the
    /// dispatcher (captured once per pipeline, no per-blob refcounting) so a
    /// decode failure can be located with the blob's true provenance.
    source: Option<&'scope Arc<Path>>,
    /// The invocation's pipeline counters, borrowed like `source`.
    metrics: &'scope PipelineMetrics,
    /// The read's running scratch sum, borrowed like `source`.
    scratch_pool: &'scope AtomicU64,
    /// The run's fault plan (the decode gate), borrowed like `source`.
    #[cfg(pbfhogg_test_hooks)]
    faults: &'scope crate::test_hooks::FaultPlan,
}

fn spawn_decode_task<'scope, X: DecodeTransform>(
    scope: &rayon::Scope<'scope>,
    task: DecodeTask<'scope, X>,
) {
    let DecodeTask {
        seq,
        blob,
        tx,
        buffer_pool,
        refuse_kinds,
        permit,
        shutdown,
        transform,
        source,
        metrics,
        scratch_pool,
        #[cfg(pbfhogg_test_hooks)]
        faults,
    } = task;
    scope.spawn(move |_| {
        let item = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Inside catch_unwind so the hook's park-timeout panic becomes a
            // decode error on the pipeline instead of escaping the rayon
            // spawn, which has no panic handler and would abort the process.
            #[cfg(pbfhogg_test_hooks)]
            faults.maybe_block_decode(seq);
            let decode = Decoder {
                blob: &blob,
                pool: Some(&buffer_pool),
                refuse_kinds,
                metrics,
                scratch_pool,
            };
            match DataBlob::of(&blob) {
                Ok(data) => transform.apply(data, decode),
                Err(breach) => Some(Err(breach)),
            }
        }));
        let item = match item {
            Ok(item) => item,
            Err(payload) => Some(Err(crate::error::panic_error("decode task", payload))),
        };
        // Cold: only a failure pays for the location. The blob carries its
        // true index and offset; `seq` is a pipeline-internal ordering key
        // and is never reported as a location.
        let item = item.map(|r| r.map_err(|e| blob.locate_error(source, e)));
        // A failed send hands the permit back; it is released only after
        // `shutdown` is stored, so the dispatcher its release wakes sees the
        // flag (it checks again after every admission) rather than spawning
        // the task that release admitted. A sender failing just after that
        // check can still see one more task spawned; it fails its own send
        // and returns its permit, so the window costs one decode, never a
        // leak or a hang.
        if let Err(std::sync::mpsc::SendError((_, _, permit))) =
            crate::counters::send_recording_wait(
                &tx,
                (seq, item, Some(permit)),
                &metrics.decoded_send_wait_ns,
            )
        {
            shutdown.store(true, Relaxed);
            drop(permit);
        }
    });
}

#[allow(clippy::needless_pass_by_value)]
fn drain_decoded<T, F>(
    decoded_rx: Receiver<DecodedItem<T>>,
    decode_ahead: usize,
    cancel: &crate::host::Recorder,
    consume: &mut F,
) -> Result<()>
where
    F: FnMut(T) -> Result<()>,
{
    // Cancellation is checked here, on the consumer, before each wait and on
    // each arrival (a gap in the reorder buffer can hold back every pop, so a
    // pop-only check could starve), and returns through the same early exit
    // as a `consume` error. Stage 1's reader also stops on the token and
    // delivers `Cancelled` as a sequenced error item; this check only makes
    // the stop independent of how many decoded items are queued ahead of it.
    // Normal completion: the dispatcher drops its sender after raw EOF, task
    // clones finish, and recv returns Err once the last sender is gone.
    //
    // Early exit: returning from this helper drops `decoded_rx` before scoped
    // threads join. Blocked senders then fail, set shutdown, release permits,
    // wake the dispatcher, and let stage 1 stop at the raw channel.
    // The admission gate is this buffer's bound, not its ceiling: at most
    // `decode_ahead` decode tasks are admitted and not yet delivered, so
    // `with_capacity`'s generous runaway ceiling is a safety net that never
    // fires, and `decode_ahead` also sizing the decoded channel adds nothing
    // the gate does not already cap. Deliberately not pinned with
    // `with_max_window`: a reader error item rides without a permit, and an
    // exact ceiling would turn any miscount in that reasoning into a panic on
    // the hottest read path for no bound the gate does not already give.
    // This engine keeps its own permit gate rather than the ordered pool's
    // (`crate::ordered_pool`): the permit travels with each decoded item and
    // is released on delivery or drop.
    let mut pending: ReorderBuffer<(Option<Result<T>>, Option<Permit>)> =
        ReorderBuffer::with_capacity(decode_ahead);

    let metrics = &cancel.metrics().pipeline;
    loop {
        cancel.check()?;
        let next = crate::counters::recv_recording_wait(&decoded_rx, &metrics.decoded_recv_wait_ns);
        let (seq, item, permit) = match next {
            Ok(pair) => pair,
            Err(_) => break,
        };
        cancel.check()?;
        pending.push(seq, (item, permit));
        metrics.record_reorder_levels(pending.filled_len(), pending.pending_len());
        #[cfg(pbfhogg_test_hooks)]
        cancel.faults().on_reorder_filled(pending.filled_len());

        while let Some((item, permit)) = pending.pop_ready() {
            match item {
                Some(Ok(item)) => {
                    let result = consume(item);
                    drop(permit);
                    result?;
                }
                Some(Err(e)) => return Err(e),
                None => drop(permit),
            }
        }
    }
    cancel.check()
}

/// Runs a three-stage pipeline over a PBF file:
///
/// 1. **Reader thread**: an ordered producer that sends the kept `Blob`s,
///    numbered in file order, to the dispatcher: [`feed_raw`], deciding each
///    data frame by its header (the blob filter, the transform's
///    [`DecodeTransform::wants`]). On a stream it reads sequentially and
///    validates the envelopes of skipped frames; for a selective read of a
///    regular file the same walk runs with the file in `FileReader`'s
///    positional mode (`super::positional_source`: a skipped payload is not
///    read, a kept one is read by position), with speculative helpers
///    reading ahead (`super::positional`). A buffered stream that can reject
///    nothing has one thread advising ahead of it (`super::stream_ahead`).
/// 2. **Rayon pool**: parallel decompression (zlib) + protobuf parse, then
///    the [`DecodeTransform`] on the same worker. The pool is built for this
///    run and joined before it returns, thread-local destructors included.
/// 3. **Main thread**: reorder buffer delivers the transform's results in
///    file order to `consume`.
///
/// This is the one ordered read engine: the plain pipelined surfaces run it
/// with [`Blocks`] (the decoded block itself is the result), full-scan
/// commands with their own transform. `consume` runs on the calling thread
/// and may hold mutable state. PBF ordering (nodes → ways → relations) is
/// preserved.
///
/// # Memory: decoded-block working set
///
/// Each decoded `PrimitiveBlock` is built through `BlockBuffer`: validation
/// records the string-table entries and group ranges as `(u32, u32)` pairs in
/// reused thread-local scratch, construction appends them as bytes to the end
/// of the decompressed buffer (`WireBlock::inline_tables`), and the buffer
/// returns to `DecompressPool` on drop. There is
/// no per-block ~10 KB `WireStringTable::entries` heap Vec allocated on a
/// decode thread and freed on the consumer thread, so the earlier cross-thread
/// "free but mapped" retention pathology (once measured at 25+ GB at
/// Europe/planet scale) no longer occurs. The decoded working set is bounded
/// by the admission window below, not by file size.
///
/// Decode admission is bounded by `decode_ahead`: at most `decode_ahead`
/// decode tasks are admitted but not yet delivered from the reorder buffer.
/// The permit rides with decoded items through the channel and any reorder
/// slot, so completion skew cannot grow decoded-block memory with file size.
/// The bound counts items, not bytes: a transform whose output is larger
/// than its input block (add-locations-to-ways' decode-all fallback) holds
/// up to `decode_ahead` of its outputs, which the admission window does not
/// size. Backpressure from a slow consumer propagates through the decoded
/// channel to the admission gate, then to the raw channel and stage 1.
#[allow(
    clippy::needless_pass_by_value,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn run_pipeline<R, X, F>(
    mut blob_reader: BlobReader<R>,
    rec: &crate::host::Recorder,
    decode_thread_count: Option<usize>,
    pipeline_config: PipelineConfig,
    stop: Option<&AtomicBool>,
    blob_filter: Option<BlobFilter>,
    resources: Option<crate::host::ResourcesHandle>,
    diagnostics: crate::host::Diagnostics,
    transform: X,
    mut consume: F,
) -> Result<()>
where
    R: Read + Send,
    X: DecodeTransform,
    F: FnMut(X::Out) -> Result<()>,
{
    // Borrowed by every decode task for the whole scope.
    let transform = &transform;
    // Enable tagdata parsing only when the filter needs tag key matching.
    // Retain indexdata for filtering and transforms that read it.
    let has_tag_filter = blob_filter.as_ref().is_some_and(BlobFilter::has_tag_filter);
    blob_reader.set_parse_tagdata(has_tag_filter);
    // A pipelined read hands its transform data blobs only ([`DataBlob`]): a
    // reader that would yield frames of unknown type passes them instead,
    // and one that refuses them keeps refusing.
    if blob_reader.unknown_frames() == UnknownFrames::Yield {
        blob_reader.set_unknown_frames(UnknownFrames::Pass);
    }
    let refuse_kinds = pipeline_config.kind_claims == crate::scan::classify::KindClaims::Refuse;
    let selects = transform.selects();
    blob_reader.set_parse_indexdata(
        blob_filter.is_some() || X::PARSE_INDEXDATA || selects || refuse_kinds,
    );
    let source = blob_reader.source().cloned();
    // The capability the caller runs the read under (a reader method's call,
    // a block iterator thread's permit), borrowed by every stage through
    // teardown. Stage 1 walks without a call of its own, so a read blocked
    // in a caller's stream holds no admission.
    let cancel = rec;
    // Borrowed into the decode tasks; the dispatcher closure moves the
    // reference, not the token.
    #[cfg(pbfhogg_test_hooks)]
    let faults = cancel.faults();
    let metrics: &PipelineMetrics = &cancel.metrics().pipeline;
    // The decode pool's buffers count their drops into the same invocation.
    let invocation = cancel;
    let (raw_tx, raw_rx) = sync_channel::<RawItem>(pipeline_config.read_ahead.get());
    let (decoded_tx, decoded_rx) =
        sync_channel::<DecodedItem<X::Out>>(pipeline_config.decode_ahead.get());

    // This read's decode workers' scratch capacity, summed as it grows
    // (`PipelineMetrics::record_scratch_growth`); per read, because each
    // read has its own decode pool.
    let scratch_pool = &AtomicU64::new(0);
    // Every stage's stop flag. A caller that must stop the read from outside
    // it (a block iterator dropped early) supplies its own, which stage 1
    // then sees between frames, those that deliver nothing included.
    let own_shutdown = AtomicBool::new(false);
    let shutdown = stop.unwrap_or(&own_shutdown);
    // Declared before the pool and the scope so it drops after both have
    // joined their threads.
    let _emit = EmitOnDrop(metrics, invocation);
    cancel.check()?;
    // The decode pool exists before any stage does, so no optional thread
    // stage 1 starts (the positional read's helpers, a stream's adviser, a
    // direct stream's read-ahead; `ElementReader`'s `read_file_header` has the
    // exception) takes a thread the pool needs, and a pool that cannot be
    // built reads nothing. The executor a writer frames on is not covered:
    // under `Executor::Ambient` it can start later.
    //
    // We use a dedicated rayon pool rather than the global rayon pool so that
    // the caller's own parallelism (e.g. geometry processing, tile generation)
    // is not starved by decode work. The global pool is left entirely free,
    // and so is the host's `Executor`: this pool is a dedicated per-read
    // worker set, which the `Executor` rustdoc names as outside it. It is a
    // `JoinedPool` owned by this call and lent to the dispatcher: it drops once
    // the scope has joined the stages, on every path, and joins its workers,
    // thread-local destructors included, so none outlives the read.
    //
    // Thread count rationale:
    //   The pipeline occupies 2 threads beyond this pool: the Stage 1 I/O reader
    //   thread and the Stage 3 main/consumer thread (which runs `consume`).
    //   We subtract those 2 from the available hardware parallelism so the total
    //   thread count stays close to the physical core count, avoiding excessive
    //   context switching. The minimum is clamped to 1 to handle tiny VMs / CI.
    //   The positional filtered read (`super::positional`) adds threads of
    //   its own to stage 1, every one optional: discovery, body readers on
    //   `O_DIRECT` input and cache warmers, mostly blocked on I/O, which this
    //   count does not reserve for. A buffered stream that can reject nothing
    //   adds one such thread (`super::stream_ahead`). Refused, they leave the
    //   walk on stage 1 unaided.
    //
    //   Previously this was hardcoded to 4, which under-utilized machines with
    //   many cores and over-subscribed 2-core machines. Dynamic sizing ensures
    //   the decode pool scales with the hardware.
    //
    //   This pool is the primary bottleneck for pipelined reads: each blob
    //   requires zlib decompression followed by protobuf deserialization, both
    //   of which are CPU-bound. Maximizing the thread count here directly
    //   reduces wall-clock time for large files.
    let decode_threads = decode_thread_count.unwrap_or_else(|| {
        crate::host::sized_workers(
            resources.as_ref().map_or(
                &crate::host::MachineProbe as &dyn crate::host::Resources,
                |r| &*r.0,
            ),
            DECODE_WORKERS_RESERVED,
            DECODE_WORKERS_MIN,
            DECODE_WORKERS_FALLBACK,
        )
    });
    let decode_pool =
        crate::joined_pool::JoinedPool::build("decode pool", decode_threads, invocation)?;
    let decode_pool = &decode_pool;
    // Hooks waiting on the pipeline's progress observe it.
    #[cfg(pbfhogg_test_hooks)]
    faults.ring();
    let result = crate::threads::scope(invocation, |scope| {
        // Stage 1: Sequential I/O reader thread. Spawned LAST, after the
        // dispatcher: the reader runs the caller's `Read`, which no drop can
        // interrupt, so on a refused spawn it must not have started. A
        // refused dispatcher spawn leaves nothing born; a refused reader
        // spawn drops this closure and its `raw_tx`, the dispatcher's receive
        // loop ends, and the scope joins it.
        let reader = move || {
            let mut blob_reader = blob_reader;
            let selection = &Selection::new(blob_filter.as_ref(), transform, selects);
            // A selective read of a regular file goes positional: the frames
            // the blob filter or the transform rejects by header are never
            // fetched (`super::positional_source`), and speculative helpers
            // read ahead for the walk (`super::positional`). A selection that
            // cannot reject anything keeps the stream and its sequential
            // readahead. The test is static: one that can reject but rejects
            // nothing in this file (a kind filter without indexdata) still
            // goes positional and reads every body by position, the helpers
            // below reading ahead for it. reference/pipeline.md, "Blob
            // Filtering", says how that measured against the stream.
            if selection.can_reject() {
                blob_reader = blob_reader.into_positional();
                if let Some(seed) = blob_reader.speculation_seed() {
                    let authorize =
                        |header: &WireBlobHeader| !selection.skips(header, header.index().as_ref());
                    let authorize = &authorize;
                    crate::threads::scope(invocation, |scope| {
                        // Every one is optional.
                        let helpers =
                            super::positional::speculate(scope, seed, Some(authorize), invocation);
                        feed_raw(
                            blob_reader,
                            selection,
                            &raw_tx,
                            &diagnostics,
                            invocation,
                            shutdown,
                        );
                        // Stopped before the scope joins them.
                        drop(helpers);
                    });
                    return;
                }
            } else if let Some(ahead) = blob_reader.stream_ahead() {
                // The stream reads everything it reaches of a buffered
                // regular file but frames of unknown type, so one optional
                // thread advises ahead of it (`super::stream_ahead`).
                let ahead = &Arc::new(ahead);
                crate::threads::scope(invocation, |scope| {
                    let adviser = ahead.start(scope, shutdown, invocation);
                    if adviser.is_some() {
                        blob_reader = blob_reader.reading_ahead(Arc::clone(ahead));
                    }
                    feed_raw(
                        blob_reader,
                        selection,
                        &raw_tx,
                        &diagnostics,
                        invocation,
                        shutdown,
                    );
                    // Stopped before the scope joins it.
                    drop(adviser);
                });
                return;
            }
            feed_raw(
                blob_reader,
                selection,
                &raw_tx,
                &diagnostics,
                invocation,
                shutdown,
            );
        };

        // Stage 2: Dispatcher thread - fans out to the decode pool.
        let dispatch_tx = decoded_tx.clone();
        // `move` captures `raw_rx` into the stage-2 closure, so any exit of it
        // drops `raw_rx` and wakes a stage 1 blocked sending, which then ends.
        // Do not refactor this into a form where `raw_rx` outlives the closure:
        // the reader thread will block forever on a full channel.
        let dispatcher = scope.spawn(move || {
            let buffer_pool = DecompressPool::new(invocation);
            let gate = Arc::new(AdmissionGate::new(pipeline_config.decode_ahead));
            // Tasks borrow the reader's path from this scope: one capture per
            // pipeline, no refcounting per blob.
            let source = source.as_ref();
            // One rayon task per admitted blob, submitted from this thread.
            // Replacing that hop with long-lived workers claiming admitted
            // work was proposed on source reading alone. The nearest
            // measured shape, a byte-bounded ordered batch engine with
            // long-lived workers that replaced the per-blob channel, task,
            // admission and reorder seams together (2026-07, planet-8k at
            // 1.45 M blobs, reverted), found those seams were not the
            // binding cost and gave its savings back in its own
            // coordination (`reference/performance/read-pipeline.md`,
            // "Env-gated read-path batch"). That does not isolate the
            // submission itself, but nothing since attributes wall to it:
            // a rewrite of this hop wants that attribution first.
            #[allow(
                clippy::disallowed_methods,
                reason = "the read's own joined decode pool, not the host executor"
            )]
            decode_pool.pool().in_place_scope(|task_scope| {
                // loop-ends: stage 1 closing the raw channel, or a break below
                while let Ok((seq, blob_result)) = crate::counters::recv_recording_wait_apart(
                    &raw_rx,
                    &metrics.raw_recv_wait_ns,
                    &metrics.raw_recv_end_wait_ns,
                ) {
                    if shutdown.load(Relaxed) {
                        break;
                    }
                    match blob_result {
                        Ok(blob) => {
                            if let Some(waited_ns) = gate.acquire() {
                                metrics.decode_admit_wait_ns.fetch_add(waited_ns, Relaxed);
                                metrics.decode_admit_blocked.fetch_add(1, Relaxed);
                            }
                            let permit = Permit(Arc::clone(&gate));
                            // A decode task that failed its send set
                            // `shutdown` before releasing the permit this
                            // admission may have waited for: spawn nothing
                            // more (the permit releases on drop).
                            if shutdown.load(Relaxed) {
                                drop(permit);
                                break;
                            }
                            metrics.decode_tasks.fetch_add(1, Relaxed);
                            spawn_decode_task(
                                task_scope,
                                DecodeTask {
                                    seq,
                                    blob,
                                    tx: dispatch_tx.clone(),
                                    buffer_pool: Arc::clone(&buffer_pool),
                                    refuse_kinds,
                                    permit,
                                    shutdown,
                                    transform,
                                    source,
                                    metrics,
                                    scratch_pool,
                                    #[cfg(pbfhogg_test_hooks)]
                                    faults,
                                },
                            );
                        }
                        Err(e) => {
                            if !send_direct_error(&dispatch_tx, seq, e, metrics) {
                                break;
                            }
                        }
                    }
                }
            });
            // `dispatch_tx` drops with this closure: the decoded channel closes
            // once every task clone is gone too.
        });
        dispatcher
            .map_err(|e| crate::Error::from(e).context("spawn the read pipeline dispatcher"))?;
        scope
            .spawn(reader)
            .map_err(|e| crate::Error::from(e).context("spawn the read pipeline reader"))?;

        // Drop the original so the channel closes when all rayon task clones are done
        drop(decoded_tx);

        let _stop_reader = StopReaderOnDrop(shutdown);
        drain_decoded(
            decoded_rx,
            pipeline_config.decode_ahead.get(),
            cancel,
            &mut consume,
        )
    });
    // `_emit` drops here, after the scope has joined every stage, on every
    // path: success, error, and a stage thread's panic re-raised by the scope
    // (the guard emits on unwind). So the snapshot includes the waits
    // recorded while the stages shut down (an error, a cancellation or an
    // early drop wakes blocked senders, which record their waits after the
    // consumer has returned). The invocation's pool-drop totals are emitted
    // separately, after dispatch.
    result
}

/// Stop a run of consecutive filter skips when the consumer exits.
struct StopReaderOnDrop<'a>(&'a AtomicBool);

impl Drop for StopReaderOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// Emits the invocation's [`PipelineMetrics`] when dropped: after a run's
/// scope has joined its stages, whether the run returned or unwound. The same
/// mechanism as the ordered pool engine's and the unordered classify pools'
/// guards.
struct EmitOnDrop<'a>(&'a PipelineMetrics, &'a crate::host::Recorder);

impl Drop for EmitOnDrop<'_> {
    fn drop(&mut self) {
        self.0.emit(self.1);
        // What the read-ahead threads spent in advice calls; they are joined.
        self.1.metrics().fadvise.emit_willneed(self.1);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::block_builder::BlockBuilder;
    use crate::write::HeaderBuilder;
    use crate::writer::{Compression, PbfWriter};
    use crate::{BlobFilter, ElementReader};
    use std::io::{Cursor, Read, Seek, SeekFrom};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};

    #[derive(Clone)]
    struct CountingRead {
        inner: Cursor<Vec<u8>>,
        bytes_read: Arc<AtomicUsize>,
    }

    impl CountingRead {
        fn new(bytes: Vec<u8>, bytes_read: Arc<AtomicUsize>) -> Self {
            Self {
                inner: Cursor::new(bytes),
                bytes_read,
            }
        }
    }

    impl Read for CountingRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let read = self.inner.read(buf)?;
            self.bytes_read.fetch_add(read, Ordering::Relaxed);
            Ok(read)
        }
    }

    impl Seek for CountingRead {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    impl crate::blob::BlobReaderSource for CountingRead {}

    /// Run `f` under a fail-stop hang bound: a hang ends the test binary
    /// with `label` and the test's name instead of detaching a hung thread.
    fn assert_completes<T>(label: &str, f: impl FnOnce() -> T) -> T {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            label,
        );
        f()
    }

    fn fused_pbf(blocks: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut bytes, Compression::None);
            writer
                .write_header(&HeaderBuilder::new().build().unwrap())
                .unwrap();
            for id in 0..blocks {
                let mut builder = BlockBuilder::new();
                builder.add_node(
                    i64::try_from(id).unwrap(),
                    0,
                    0,
                    std::iter::empty::<(&str, &str)>(),
                    None,
                );
                writer
                    .write_primitive_block(builder.take().unwrap().unwrap())
                    .unwrap();
            }
            writer.flush().unwrap();
        }
        bytes
    }

    fn fused_counts(reader: ElementReader<Cursor<Vec<u8>>>) -> Result<Vec<usize>> {
        let mut counts = Vec::new();
        reader.for_each_fused_block(
            |block| Ok::<_, crate::Error>(block.elements().count()),
            |count| {
                counts.push(count);
                Ok(())
            },
        )?;
        Ok(counts)
    }

    #[test]
    fn fused_output_matches_block_pipelined() {
        let bytes = fused_pbf(3);
        let mut pipelined = Vec::new();
        ElementReader::for_tests(Cursor::new(bytes.clone()))
            .unwrap()
            .for_each_block_pipelined(|block| {
                pipelined.push(block.elements().count());
                Ok(())
            })
            .unwrap();
        assert_eq!(
            fused_counts(ElementReader::for_tests(Cursor::new(bytes)).unwrap()).unwrap(),
            pipelined
        );
    }

    #[test]
    fn fused_transform_error_surfaces_after_prior_blocks() {
        let mut consumed = Vec::new();
        let result = ElementReader::for_tests(Cursor::new(fused_pbf(4)))
            .unwrap()
            .decode_threads(1)
            .for_each_fused_block(
                |block| {
                    let id = match block.elements().next().expect("fixture element") {
                        crate::Element::DenseNode(node) => node.id(),
                        crate::Element::Node(node) => node.id(),
                        crate::Element::Way(way) => way.id(),
                        crate::Element::Relation(relation) => relation.id(),
                    };
                    if id == 2 {
                        Err(crate::Error::internal("transform failure"))
                    } else {
                        Ok(id)
                    }
                },
                |seq| {
                    consumed.push(seq);
                    Ok(())
                },
            );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("transform failure")
        );
        assert_eq!(consumed, [0, 1]);
    }

    #[test]
    fn fused_transform_panic_reports_error() {
        let result = assert_completes("fused transform panic", || {
            ElementReader::for_tests(Cursor::new(fused_pbf(1)))
                .unwrap()
                .for_each_fused_block(
                    |_| -> crate::Result<()> { panic!("test panic") },
                    |_| Ok(()),
                )
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("decode task panicked: test panic")
        );
    }

    /// The consumer fails at its first block; the read stops long before the
    /// input is drained. Nothing paces the reader: with one decode thread, a
    /// read-ahead of one and a decode-ahead of one, the reader can run only a
    /// few blobs ahead of the consumer (the admission permit rides each item
    /// until it is consumed, and the raw channel holds one), so draining all
    /// 128 blobs could only be a pipeline that ignored the error.
    #[test]
    fn fused_early_consumer_error_stops_promptly() {
        let bytes = fused_pbf(128);
        let full_len = bytes.len();
        let bytes_read = Arc::new(AtomicUsize::new(0));
        let result = ElementReader::for_tests(CountingRead::new(bytes, Arc::clone(&bytes_read)))
            .unwrap()
            .decode_threads(1)
            .read_ahead(1)
            .decode_ahead(1)
            .for_each_fused_block(
                |_| Ok::<_, crate::Error>(()),
                |_| Err(crate::Error::internal("stop")),
            );
        assert!(result.unwrap_err().to_string().contains("stop"));
        assert!(bytes_read.load(Ordering::Relaxed) < full_len);
    }

    #[test]
    fn fused_tiny_count_bounds_complete_in_order() {
        assert_eq!(
            fused_counts(
                ElementReader::for_tests(Cursor::new(fused_pbf(3)))
                    .unwrap()
                    .read_ahead(1)
                    .decode_ahead(1)
            )
            .unwrap(),
            [1, 1, 1]
        );
    }

    /// A one-way flag a test raises and another thread waits on.
    #[derive(Default)]
    struct Flag {
        value: AtomicBool,
        bell: pbfhogg_test_scratch::Bell,
    }

    impl Flag {
        fn raise(&self) {
            self.value.store(true, Ordering::SeqCst);
            self.bell.ring();
        }

        /// Wait until raised, at most one observation bound: whether it was.
        fn wait(&self) -> bool {
            let deadline = std::time::Instant::now() + crate::test_support::OBSERVE_BOUND;
            self.bell
                .wait(deadline, || self.value.load(Ordering::SeqCst))
        }
    }

    /// Release the transform before joining, including when observing the
    /// stall times out and a decode worker reaches the transform later.
    struct ReleaseTransform {
        release: Arc<Flag>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for ReleaseTransform {
        fn drop(&mut self) {
            self.release.raise();
            if let Some(handle) = self.handle.take() {
                drop(handle.join());
            }
        }
    }

    #[test]
    fn stalled_transform_guard_releases_and_joins_on_unwind() {
        let release = Arc::new(Flag::default());
        let finished = Arc::new(AtomicBool::new(false));
        let worker_release = Arc::clone(&release);
        let worker_finished = Arc::clone(&finished);
        let result = std::panic::catch_unwind(move || {
            let handle = std::thread::spawn(move || {
                // This worker may only get scheduled after the assertion
                // unwinds: release must remain set for that late arrival.
                if worker_release.wait() {
                    worker_finished.store(true, Ordering::Relaxed);
                }
            });
            let _release = ReleaseTransform {
                release,
                handle: Some(handle),
            };
            panic!("failed before observing the stalled transform");
        });
        let payload = result.expect_err("the test's own panic unwinds");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("failed before observing the stalled transform")
        );
        assert!(finished.load(Ordering::Relaxed), "worker joined on unwind");
    }

    #[test]
    fn fused_stalled_transform_preserves_order() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "the released fused read did not return",
        );
        let stalled = Arc::new(Flag::default());
        let release = Arc::new(Flag::default());
        let worker_stalled = Arc::clone(&stalled);
        let worker_release = Arc::clone(&release);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            let mut ids = Vec::new();
            let result = ElementReader::for_tests(Cursor::new(fused_pbf(3)))
                .unwrap()
                .decode_threads(2)
                .for_each_fused_block(
                    |block| {
                        let id = match block.elements().next().expect("fixture element") {
                            crate::Element::DenseNode(node) => node.id(),
                            crate::Element::Node(node) => node.id(),
                            crate::Element::Way(way) => way.id(),
                            crate::Element::Relation(relation) => relation.id(),
                        };
                        if id == 0 {
                            worker_stalled.raise();
                            if !worker_release.wait() {
                                return Err(crate::Error::internal("the stall was never released"));
                            }
                        }
                        Ok::<_, crate::Error>(id)
                    },
                    |id| {
                        ids.push(id);
                        Ok(())
                    },
                );
            done_tx.send((result, ids)).expect("result receiver open");
        });
        let _release = ReleaseTransform {
            release: Arc::clone(&release),
            handle: Some(handle),
        };
        assert!(stalled.wait(), "transform did not stall");
        release.raise();
        let (result, ids) = done_rx.recv().unwrap();
        result.unwrap();
        assert_eq!(ids, [0, 1, 2]);
    }

    /// What a decode worker's thread-local holds, torn down when its thread
    /// exits: it parks (bounded) until the test releases it.
    #[cfg(pbfhogg_test_hooks)]
    struct Teardown(Arc<TeardownState>);

    #[cfg(pbfhogg_test_hooks)]
    #[derive(Default)]
    struct TeardownState {
        installed: AtomicUsize,
        finished: AtomicUsize,
        /// Teardowns started, and whether the test has released them: one
        /// lock, so the test's wait for a start and a teardown's wait for
        /// the release each wake on the other's write.
        gate: std::sync::Mutex<(usize, bool)>,
        changed: std::sync::Condvar,
    }

    #[cfg(pbfhogg_test_hooks)]
    impl TeardownState {
        fn gate(&self) -> std::sync::MutexGuard<'_, (usize, bool)> {
            self.gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        fn release(&self) {
            self.gate().1 = true;
            self.changed.notify_all();
        }
    }

    #[cfg(pbfhogg_test_hooks)]
    impl Drop for Teardown {
        fn drop(&mut self) {
            let mut gate = self.0.gate();
            gate.0 += 1;
            self.0.changed.notify_all();
            // Bounded so a test that never releases fails at its join
            // assertion instead of hanging the worker forever.
            drop(
                self.0
                    .changed
                    // wait-deliberate: ends at the test's release; the bound only stops a lost release
                    .wait_timeout_while(gate, crate::tunables::TEST_HOOK_WAIT, |g| !g.1)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            self.0.finished.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Releases every parked teardown and joins the reading thread on every
    /// exit path, a failed assertion included.
    #[cfg(pbfhogg_test_hooks)]
    struct ReleaseTeardowns(Arc<TeardownState>, Option<std::thread::JoinHandle<()>>);

    #[cfg(pbfhogg_test_hooks)]
    impl Drop for ReleaseTeardowns {
        fn drop(&mut self) {
            self.0.release();
            if let Some(handle) = self.1.take() {
                drop(handle.join());
            }
        }
    }

    /// The decode pool is joined before the read returns, thread teardown
    /// included: a worker parked in a thread-local destructor keeps the call
    /// from returning until it is released, so nothing a worker's
    /// thread-locals hold outlives the read. The release waits until the
    /// read has reached its decode pool's join (the pool's test hook), so
    /// the read is provably at its join while a teardown is still parked.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_decode_worker_tearing_down_holds_the_read() {
        thread_local! {
            static TEARDOWN: RefCell<Option<Teardown>> = const { RefCell::new(None) };
        }
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "the released read did not return",
        );
        let state = Arc::new(TeardownState::default());
        let worker_state = Arc::clone(&state);
        let invocation = crate::host::Invocation::new();
        let reader_invocation = invocation.clone();
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            let result = ElementReader::for_tests(Cursor::new(fused_pbf(8)))
                .unwrap()
                .invocation(reader_invocation)
                .decode_threads(2)
                .for_each_fused_block(
                    |_| {
                        TEARDOWN.with_borrow_mut(|slot| {
                            if slot.is_none() {
                                worker_state.installed.fetch_add(1, Ordering::SeqCst);
                                *slot = Some(Teardown(Arc::clone(&worker_state)));
                            }
                        });
                        Ok::<_, crate::Error>(())
                    },
                    |()| Ok(()),
                );
            let finished_at_return = worker_state.finished.load(Ordering::SeqCst);
            done_tx.send((result, finished_at_return)).unwrap();
        });
        let _release = ReleaseTeardowns(Arc::clone(&state), Some(handle));

        let (gate, observed) = state
            .changed
            // wait-deliberate: ends when a teardown starts; the bound fails the test
            .wait_timeout_while(state.gate(), crate::test_support::OBSERVE_BOUND, |g| {
                g.0 == 0
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Released before the release below takes the same lock.
        drop(gate);
        assert!(!observed.timed_out(), "no decode worker began tearing down");
        assert!(
            invocation.faults().wait_for(|| invocation
                .faults()
                .built_pool_joins_started
                .load(Ordering::SeqCst)
                > 0),
            "the read never reached its join"
        );
        state.release();
        let (result, finished_at_return) = done_rx.recv().unwrap();
        result.unwrap();
        assert_eq!(
            finished_at_return,
            state.installed.load(Ordering::SeqCst),
            "every decode worker's teardown ends before the read returns"
        );
    }

    /// The pool peak is the largest single read's sum over its workers,
    /// never a sum across reads, and the per-worker maxima stay one
    /// worker's.
    #[test]
    fn scratch_pool_peak_is_the_largest_reads_worker_sum() {
        let metrics = PipelineMetrics::new();
        let first = AtomicU64::new(0);
        metrics.record_scratch_growth(&first, (0, 0), (64, 8));
        metrics.record_scratch_growth(&first, (0, 0), (32, 8));
        metrics.record_scratch_growth(&first, (32, 8), (128, 8));
        let second = AtomicU64::new(0);
        metrics.record_scratch_growth(&second, (0, 0), (100, 0));
        let peak = |c: &AtomicU64| c.load(Ordering::Relaxed);
        assert_eq!(
            peak(&metrics.scratch_pool_capacity_peak_bytes),
            64 + 8 + 128 + 8
        );
        assert_eq!(peak(&metrics.scratch_st_capacity_peak_bytes), 128);
        assert_eq!(peak(&metrics.scratch_gr_capacity_peak_bytes), 8);
    }

    /// An outlier list is counted at its peak, then released after its
    /// blob, and leaves the read's running sum: a second outlier on another
    /// worker afterwards does not raise the pool peak above one of them.
    #[test]
    fn an_outlier_scratch_list_counts_then_leaves_the_pool() {
        let metrics = PipelineMetrics::new();
        let pool = AtomicU64::new(0);
        let pair = size_of::<(u32, u32)>();
        let outlier = crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY / pair + 1;
        let mut peaks = Vec::new();
        for _ in 0..2 {
            let mut st = Vec::new();
            let mut gr = Vec::new();
            {
                let growth = ScratchGrowth {
                    st: &mut st,
                    gr: &mut gr,
                    before: (0, 0),
                    metrics: &metrics,
                    scratch_pool: &pool,
                };
                growth.st.reserve_exact(outlier);
                peaks.push(growth.st.capacity() * pair);
            }
            assert_eq!(st.capacity(), 0, "the outlier list was released");
            assert_eq!(pool.load(Ordering::Relaxed), 0);
        }
        let largest = peaks.iter().copied().max().unwrap() as u64;
        assert_eq!(
            metrics
                .scratch_pool_capacity_peak_bytes
                .load(Ordering::Relaxed),
            largest
        );
        assert_eq!(
            metrics
                .scratch_st_capacity_peak_bytes
                .load(Ordering::Relaxed),
            largest
        );
    }

    /// Growth made before a transform panics is still counted, and a list
    /// below the retention line is kept for the next blob.
    #[test]
    fn scratch_growth_before_a_panic_is_counted() {
        let metrics = PipelineMetrics::new();
        let pool = AtomicU64::new(0);
        let mut st = Vec::new();
        let mut gr = Vec::new();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let growth = ScratchGrowth {
                st: &mut st,
                gr: &mut gr,
                before: (0, 0),
                metrics: &metrics,
                scratch_pool: &pool,
            };
            growth.st.reserve_exact(16);
            panic!("transform failed after growing the scratch");
        }));
        let payload = outcome.expect_err("the test's own panic unwinds");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("transform failed after growing the scratch")
        );
        let bytes = st.capacity() * size_of::<(u32, u32)>();
        assert!(bytes >= 128);
        assert_eq!(pool.load(Ordering::Relaxed), bytes as u64);
        assert_eq!(
            metrics
                .scratch_pool_capacity_peak_bytes
                .load(Ordering::Relaxed),
            bytes as u64
        );
    }

    #[test]
    fn fused_thread_count_parity() {
        let one = fused_counts(
            ElementReader::for_tests(Cursor::new(fused_pbf(8)))
                .unwrap()
                .decode_threads(1),
        )
        .unwrap();
        let many = fused_counts(
            ElementReader::for_tests(Cursor::new(fused_pbf(8)))
                .unwrap()
                .decode_threads(8),
        )
        .unwrap();
        assert_eq!(one, many);
    }

    /// A node blob, then a way blob whose indexdata claims nodes.
    fn pbf_with_a_way_blob_claiming_nodes() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut bytes, Compression::None);
            writer
                .write_header(&HeaderBuilder::new().build().unwrap())
                .unwrap();
            let mut nodes = BlockBuilder::new();
            nodes.add_node(1, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            writer
                .write_primitive_block(nodes.take().unwrap().unwrap())
                .unwrap();
            let mut ways = BlockBuilder::new();
            ways.add_way(5, std::iter::empty::<(&str, &str)>(), &[1], None);
            let mut lying = ways.take_owned().unwrap().unwrap();
            lying.index.kind = crate::ElementKind::Node;
            writer.write_primitive_block_owned(lying).unwrap();
            writer.flush().unwrap();
        }
        bytes
    }

    /// The pipelined adoption seam refuses a decoded block that contradicts
    /// its blob's kind claim, naming the claim and the blob; without it the
    /// same read delivers the block, and a kind filter that keeps the blob
    /// (it claims nodes) is what a believing caller would have used.
    #[test]
    fn refusing_kind_claims_refuses_a_block_holding_another_kind() {
        let bytes = pbf_with_a_way_blob_claiming_nodes();

        let unchecked = fused_counts(ElementReader::for_tests(Cursor::new(bytes.clone())).unwrap());
        assert_eq!(unchecked.unwrap(), [1, 1], "unchecked reads deliver both");

        for filtered in [false, true] {
            let mut reader = ElementReader::for_tests(Cursor::new(bytes.clone()))
                .unwrap()
                .refusing_kind_claims();
            if filtered {
                reader = reader.with_blob_filter(BlobFilter::new(true, false, false));
            }
            let err = fused_counts(reader).unwrap_err();
            assert_eq!(
                err.kind_contradiction(),
                Some(crate::KindContradiction {
                    claimed: crate::ElementKind::Node,
                    found: crate::ElementKind::Way,
                }),
                "filtered {filtered}: {err}"
            );
            assert_eq!(err.blob_index(), Some(2), "filtered {filtered}: {err}");
        }
    }

    #[test]
    fn fused_blobfilter_skips_blobs() {
        let reader = ElementReader::for_tests(Cursor::new(fused_pbf(2)))
            .unwrap()
            .with_blob_filter(BlobFilter::new(false, true, false));
        assert!(fused_counts(reader).unwrap().is_empty());
    }

    fn append_data_frame(
        pbf: &mut Vec<u8>,
        body: &[u8],
        index: Option<&BlobIndex>,
        tagdata: Option<&[u8]>,
        missing_bytes: usize,
    ) {
        use crate::read::wire_schema::blob_header;
        use protohoggr::{encode_bytes_field, encode_int32_field};

        let mut header = Vec::new();
        encode_bytes_field(&mut header, blob_header::TYPE, b"OSMData");
        if let Some(index) = index {
            encode_bytes_field(&mut header, blob_header::INDEXDATA, &index.serialize());
        }
        encode_int32_field(
            &mut header,
            blob_header::DATASIZE,
            i32::try_from(body.len() + missing_bytes).unwrap(),
        );
        if let Some(tagdata) = tagdata {
            encode_bytes_field(&mut header, blob_header::TAGDATA, tagdata);
        }
        pbf.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
        pbf.extend_from_slice(&header);
        pbf.extend_from_slice(body);
    }

    fn append_way(pbf: &mut Vec<u8>, id: i64) {
        let mut builder = BlockBuilder::new();
        builder.add_way(id, std::iter::empty::<(&str, &str)>(), &[1], None);
        let block = builder.take_owned().unwrap().unwrap();
        let mut body = Vec::new();
        protohoggr::encode_bytes_field(
            &mut body,
            crate::read::wire_schema::blob::RAW,
            &block.bytes,
        );
        append_data_frame(pbf, &body, Some(&block.index), block.tagdata.as_deref(), 0);
    }

    fn node_index() -> BlobIndex {
        BlobIndex {
            kind: crate::ElementKind::Node,
            min_id: 1,
            max_id: 1,
            count: 1,
            bbox: None,
        }
    }

    struct BlobIds;

    impl DecodeTransform for BlobIds {
        type Out = (Option<u64>, Vec<i64>);
        const PARSE_INDEXDATA: bool = false;

        fn apply(&self, blob: DataBlob<'_>, decode: Decoder<'_>) -> Option<Result<Self::Out>> {
            Some(decode.block().map(|block| {
                let ids = block
                    .elements()
                    .map(|element| match element {
                        crate::Element::DenseNode(node) => node.id(),
                        crate::Element::Node(node) => node.id(),
                        crate::Element::Way(way) => way.id(),
                        crate::Element::Relation(relation) => relation.id(),
                    })
                    .collect();
                (blob.blob_index(), ids)
            }))
        }
    }

    type DeliveredIds = Vec<<BlobIds as DecodeTransform>::Out>;

    fn filtered_ids<R: Read + Send>(
        reader: ElementReader<R>,
        filter: Option<BlobFilter>,
        call: &crate::host::Invocation,
    ) -> (Result<()>, DeliveredIds) {
        let mut reader = reader
            .invocation(call.clone())
            .decode_threads(2)
            .read_ahead(1)
            .decode_ahead(1);
        if let Some(filter) = filter {
            reader = reader.with_blob_filter(filter);
        }
        let mut ids = Vec::new();
        let result = reader.for_each_fused_blob(BlobIds, |item| {
            ids.push(item);
            Ok(())
        });
        (result, ids)
    }

    fn assert_filtered_refusal<R: Read + Send>(
        open: impl Fn() -> ElementReader<R>,
        filter: BlobFilter,
        expected: &str,
        offset: Option<crate::blob::ByteOffset>,
    ) {
        let (baseline, baseline_ids) = filtered_ids(open(), None, &crate::host::Invocation::new());
        let invocation = crate::host::Invocation::new();
        let (filtered, filtered_ids) = filtered_ids(open(), Some(filter), &invocation);
        let filtered = filtered.unwrap_err();
        assert!(filtered.to_string().contains(expected), "{filtered}");
        assert_eq!(filtered.to_string(), baseline.unwrap_err().to_string());
        assert_eq!(filtered.blob_index(), Some(2));
        assert_eq!(filtered.byte_offset(), offset);
        assert_eq!(filtered_ids, baseline_ids);
        assert_eq!(filtered_ids, [(Some(1), vec![12])]);
        let call = invocation.call().unwrap();
        assert_eq!(
            call.metrics()
                .pipeline
                .blobs_skipped_by_filter
                .load(Relaxed),
            0
        );
    }

    /// A filtered read of `open` delivers the way blob and passes over the
    /// rejected frame without a refusal: the positional read never fetches
    /// a rejected payload, so a malformed envelope there is not reported.
    fn assert_filtered_skip<R: Read + Send>(
        open: impl Fn() -> ElementReader<R>,
        filter: BlobFilter,
    ) {
        let invocation = crate::host::Invocation::new();
        let (filtered, filtered_ids) = filtered_ids(open(), Some(filter), &invocation);
        filtered.unwrap();
        assert_eq!(filtered_ids, [(Some(1), vec![12])]);
        let call = invocation.call().unwrap();
        let pipeline = &call.metrics().pipeline;
        assert_eq!(pipeline.blobs_skipped_by_filter.load(Relaxed), 1);
        assert_eq!(pipeline.positional_body_reads.load(Relaxed), 1);
        assert!(pipeline.positional_body_bytes.load(Relaxed) > 0);
    }

    /// The stream validates a rejected frame's envelope and refuses what the
    /// unfiltered read refuses. The positional read of a file refuses only
    /// what its framing and declared extent show: a truncated payload, not a
    /// malformed envelope it never fetched.
    #[test]
    fn filtered_blobs_refuse_by_route() {
        let cases: &[(&[u8], usize, &str)] = &[
            (&[0x00], 0, "tag has field number 0"),
            (&[0x80], 0, "truncated varint"),
            (&[0x88, 0x80, 0x80, 0x80, 0x10], 0, "varint overflows u32"),
            (&[0x0b], 0, "unknown wire type"),
            (&[0x4d, 0], 0, "truncated 32-bit fixed-width value"),
            (&[0x49, 0], 0, "truncated 64-bit fixed-width value"),
            (&[0x48, 0x80], 0, "truncated varint"),
            (&[0x0a, 2, 0], 0, "length-delimited field extends past end"),
            (
                &[0x10, 0x80, 0x80, 0x80, 0x80, 0x10],
                0,
                "raw_size exceeds int32",
            ),
            (&[0x0a, 0, 0x22, 0], 0, "more than one"),
            (
                &[0x22, 0, 0x0a, 2, 0],
                0,
                "length-delimited field extends past end",
            ),
            (&[0x22, 0], 0, "unsupported compression"),
            (&[0x2a, 0], 0, "unsupported compression"),
            (&[0x32, 0], 0, "unsupported compression"),
            (&[0x0a, 2, 0], 1, "frame truncated"),
            (&[0x00], 1, "frame truncated"),
        ];
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("filtered.osm.pbf");
        for &(body, missing, message) in cases {
            let mut pbf = fused_pbf(0);
            append_way(&mut pbf, 12);
            let start = u64::try_from(pbf.len()).unwrap();
            append_data_frame(&mut pbf, body, Some(&node_index()), None, missing);
            std::fs::write(&path, &pbf).unwrap();
            if missing == 0 {
                assert_filtered_skip(
                    || ElementReader::from_path(&path).unwrap(),
                    BlobFilter::new(false, true, false),
                );
            } else {
                assert_filtered_refusal(
                    || ElementReader::from_path(&path).unwrap(),
                    BlobFilter::new(false, true, false),
                    message,
                    Some(crate::blob::ByteOffset(start)),
                );
            }
            assert_filtered_refusal(
                || ElementReader::for_tests(Cursor::new(&pbf)).unwrap(),
                BlobFilter::new(false, true, false),
                message,
                None,
            );
        }
    }

    /// A rejected, unindexed frame with a malformed envelope, on a reader
    /// that refuses a partially indexed input. The stream validates every
    /// envelope but commits the partial-index observation first; the
    /// positional read never fetches the envelope. Both refuse the partial
    /// index at the frame. Without the refusal the stream reports the
    /// envelope, so the guard's precedence is what the first run shows.
    #[test]
    fn filtered_blobs_keep_partial_index_refusal_ahead_of_envelope_errors() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("partial.osm.pbf");
        let host = crate::host::Host::for_tests();
        let entered = host.enter().unwrap();
        let tagdata =
            crate::blob_meta::encode_tag_index(std::iter::once(b"other".as_slice())).unwrap();
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        let start = u64::try_from(pbf.len()).unwrap();
        append_data_frame(&mut pbf, &[0x00], None, Some(&tagdata), 0);
        std::fs::write(&path, &pbf).unwrap();
        let filter =
            || BlobFilter::new(true, true, true).with_required_tag_keys(vec!["keep".to_owned()]);
        let open = |stream: bool, refusing: bool| {
            let mut blobs = BlobReader::open_in(&path, false, &entered).unwrap();
            if !refusing {
                blobs = blobs.accepting_partial_index();
            }
            if stream {
                blobs = blobs.streaming();
            }
            ElementReader::with_blobs(blobs, &entered).unwrap()
        };
        for stream in [true, false] {
            let invocation = crate::host::Invocation::new();
            let (result, ids) = filtered_ids(open(stream, true), Some(filter()), &invocation);
            let err = result.unwrap_err();
            assert!(err.to_string().contains("partially indexed"), "{err}");
            assert_eq!(err.blob_index(), Some(2));
            assert_eq!(err.byte_offset(), Some(crate::blob::ByteOffset(start)));
            assert_eq!(ids, [(Some(1), vec![12])]);
            // The route: only the positional read reads bodies by position.
            let call = invocation.call().unwrap();
            assert_eq!(
                call.metrics().pipeline.positional_body_reads.load(Relaxed),
                u64::from(!stream),
                "stream {stream}"
            );
        }
        let (permissive, _) = filtered_ids(
            open(true, false),
            Some(filter()),
            &crate::host::Invocation::new(),
        );
        let err = permissive.unwrap_err();
        assert!(err.to_string().contains("tag has field number 0"), "{err}");
    }

    /// A kept frame (unindexed, so a kind filter cannot reject it) whose
    /// envelope is malformed, after an indexed one, on a refusing reader: the
    /// positional read reads its body, then commits the partial-index
    /// observation before judging the envelope, as the stream does.
    #[test]
    fn a_kept_frame_meets_the_partial_index_refusal_before_its_envelope() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("kept-partial.osm.pbf");
        let host = crate::host::Host::for_tests();
        let entered = host.enter().unwrap();
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        let start = u64::try_from(pbf.len()).unwrap();
        append_data_frame(&mut pbf, &[0x00], None, None, 0);
        std::fs::write(&path, &pbf).unwrap();
        assert_filtered_refusal(
            || ElementReader::open_in(&path, false, &entered).unwrap(),
            BlobFilter::new(false, true, false),
            "partially indexed",
            Some(crate::blob::ByteOffset(start)),
        );
        // It was the positional read that refused, having read the body.
        let invocation = crate::host::Invocation::new();
        let (result, _) = filtered_ids(
            ElementReader::open_in(&path, false, &entered).unwrap(),
            Some(BlobFilter::new(false, true, false)),
            &invocation,
        );
        let err = result.unwrap_err();
        assert!(err.to_string().contains("partially indexed"), "{err}");
        let call = invocation.call().unwrap();
        assert_eq!(
            call.metrics().pipeline.positional_body_reads.load(Relaxed),
            2
        );
    }

    /// A filter that can reject nothing keeps the stream: an all-kinds
    /// filter, and a tag clause with an empty key, read no body by position.
    /// The test is on the filter's configuration, not on this file: a
    /// filter that can reject goes positional even where it rejects nothing.
    #[test]
    fn a_filter_that_cannot_reject_keeps_the_stream() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("all-pass.osm.pbf");
        let mut pbf = fused_pbf(2);
        append_way(&mut pbf, 12);
        std::fs::write(&path, &pbf).unwrap();
        for filter in [
            BlobFilter::new(true, true, true),
            BlobFilter::new(true, true, true).with_required_tag_keys(vec![String::new()]),
        ] {
            assert!(!filter.can_reject());
            let invocation = crate::host::Invocation::new();
            let (result, ids) = filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                Some(filter),
                &invocation,
            );
            result.unwrap();
            assert_eq!(ids.len(), 3);
            let call = invocation.call().unwrap();
            assert_eq!(
                call.metrics().pipeline.positional_body_reads.load(Relaxed),
                0
            );
        }
        assert!(
            BlobFilter::new(true, true, true)
                .with_required_tag_keys(vec!["keep".to_owned()])
                .can_reject()
        );
    }

    /// A buffered stream that reads every byte of a large regular file starts
    /// one optional read-ahead thread; refused, the read is the same without
    /// it. A file with less to read than the thread would keep advised starts
    /// none.
    #[cfg(all(pbfhogg_test_hooks, target_os = "linux"))]
    #[test]
    fn a_stream_that_rejects_nothing_reads_ahead_on_one_optional_thread() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("large.osm.pbf");
        let frame = 8 * 1024 * 1024;
        let frames = 2 + usize::try_from(crate::tunables::STREAM_AHEAD_BYTES).unwrap() / frame;
        let mut pbf = fused_pbf(0);
        for id in (1..).take(frames) {
            let mut builder = BlockBuilder::new();
            builder.add_way(id, std::iter::empty::<(&str, &str)>(), &[1], None);
            let block = builder.take_owned().unwrap().unwrap();
            let mut body = Vec::new();
            protohoggr::encode_bytes_field(
                &mut body,
                crate::read::wire_schema::blob::RAW,
                &block.bytes,
            );
            // Field 15 is not in the Blob schema: skipped as unknown.
            protohoggr::encode_bytes_field(&mut body, 15, &vec![0; frame]);
            append_data_frame(&mut pbf, &body, Some(&block.index), None, 0);
        }
        std::fs::write(&path, &pbf).unwrap();
        drop(pbf);
        let last = i64::try_from(frames).unwrap();
        for refuse_at in [usize::MAX, 0] {
            let invocation = crate::host::Invocation::new();
            let faults = invocation.faults();
            faults.optional_spawn_refuse_at.store(refuse_at, Relaxed);
            let advised = || {
                let call = invocation.call().unwrap();
                call.metrics().pipeline.stream_ahead_bytes.load(Relaxed)
            };
            let reader = ElementReader::from_path(&path)
                .unwrap()
                .invocation(invocation.clone())
                .decode_threads(2)
                .read_ahead(1)
                .decode_ahead(1);
            let mut ids = Vec::new();
            assert_completes("a stream reading ahead", || {
                reader.for_each_fused_blob(BlobIds, |item| {
                    // The first blob is held until advice is issued: more
                    // frames are left than the queues hold, so the walk
                    // cannot end, and stop the adviser, before it.
                    if refuse_at != 0 {
                        let batches = || faults.stream_ahead_batches.load(Relaxed);
                        assert!(faults.wait_for(|| batches() > 0), "no advice was issued");
                    }
                    ids.push(item);
                    Ok(())
                })
            })
            .unwrap();
            assert_eq!(ids, way_ids(1, 1..=last), "refused at {refuse_at}");
            assert_eq!(faults.optional_spawns.load(Relaxed), 1);
            assert_eq!(advised() == 0, refuse_at == 0);
        }

        let small = dir.path().join("small.osm.pbf");
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 1);
        std::fs::write(&small, &pbf).unwrap();
        let invocation = crate::host::Invocation::new();
        let reader = ElementReader::from_path(&small).unwrap();
        let (result, ids) = filtered_ids(reader, None, &invocation);
        result.unwrap();
        assert_eq!(ids, way_ids(1, 1..=1));
        assert_eq!(invocation.faults().optional_spawns.load(Relaxed), 0);
    }

    /// A filter that can reject goes positional even where it rejects
    /// nothing: a kind filter over a wholly unindexed file has no header to
    /// rule a blob out by, yet the routing test is on the filter, so every
    /// data frame is delivered, none is skipped, and each payload is read
    /// in the positional mode. Which route is faster for such a read
    /// depends on the file (`reference/pipeline.md`, "Blob Filtering").
    #[test]
    fn a_filter_that_can_reject_goes_positional_where_it_rejects_nothing() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("unindexed.osm.pbf");
        let mut pbf = fused_pbf(0);
        for id in [12, 13, 14] {
            let mut builder = BlockBuilder::new();
            builder.add_way(id, std::iter::empty::<(&str, &str)>(), &[1], None);
            let block = builder.take_owned().unwrap().unwrap();
            let mut body = Vec::new();
            protohoggr::encode_bytes_field(
                &mut body,
                crate::read::wire_schema::blob::RAW,
                &block.bytes,
            );
            append_data_frame(&mut pbf, &body, None, None, 0);
        }
        std::fs::write(&path, &pbf).unwrap();
        let filter = BlobFilter::only_relations();
        assert!(filter.can_reject());
        let invocation = crate::host::Invocation::new();
        let (result, ids) = filtered_ids(
            ElementReader::from_path(&path).unwrap(),
            Some(filter),
            &invocation,
        );
        result.unwrap();
        assert_eq!(ids.len(), 3, "every unindexed frame is kept");
        let call = invocation.call().unwrap();
        let pipeline = &call.metrics().pipeline;
        assert_eq!(pipeline.blobs_skipped_by_filter.load(Relaxed), 0);
        assert_eq!(
            pipeline.positional_body_reads.load(Relaxed),
            3,
            "one positional payload read per data frame"
        );
    }

    /// A consumer that ends the read early ends its speculation too: the
    /// helpers stop and are joined before the read returns, whatever they
    /// were doing, and the consumer's error is the read's.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_consumer_error_ends_the_positional_read_and_its_helpers() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("early-end.osm.pbf");
        let mut pbf = fused_pbf(0);
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 0);
        for id in 1..=40 {
            append_way(&mut pbf, id);
        }
        std::fs::write(&path, &pbf).unwrap();
        let invocation = crate::host::Invocation::new();
        let reader = ElementReader::from_path(&path)
            .unwrap()
            .invocation(invocation.clone())
            .decode_threads(2)
            .read_ahead(1)
            .decode_ahead(1)
            .with_blob_filter(BlobFilter::new(false, true, false));
        let result = assert_completes("positional early end", || {
            reader.for_each_fused_blob(BlobIds, |_| Err(crate::Error::internal("consumer stop")))
        });
        let err = result.unwrap_err();
        assert!(err.to_string().contains("consumer stop"), "{err}");
    }

    /// A failed wide header probe, by a device error or a short read, is
    /// retried for exactly the bytes the walk needs, and the walk reads
    /// every frame as with no fault; a failure of that narrowed read too is
    /// the walk's error.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_failed_wide_probe_is_retried_for_exactly_what_the_walk_needs() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("probes.osm.pbf");
        let mut pbf = fused_pbf(0);
        for id in 1..=8 {
            append_way(&mut pbf, id);
        }
        std::fs::write(&path, &pbf).unwrap();
        let ways = || BlobFilter::new(false, true, false);
        let read = |invocation: &crate::host::Invocation| {
            filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                Some(ways()),
                invocation,
            )
        };
        let (control, expected) = read(&crate::host::Invocation::new());
        control.unwrap();
        assert_eq!(expected.len(), 8);

        for short in [false, true] {
            let invocation = crate::host::Invocation::new();
            let faults = invocation.faults();
            faults.positional_wide_probes_to_fail.store(3, Relaxed);
            faults
                .positional_wide_probe_fails_short
                .store(short, Relaxed);
            let (result, ids) = assert_completes("failed wide probes", || read(&invocation));
            result.unwrap();
            assert_eq!(ids, expected, "short {short}");
            let failed = faults.positional_wide_probes_failed.lock().unwrap().clone();
            assert_eq!(
                failed.len(),
                3,
                "short {short}: the walk met every armed probe"
            );
            assert_eq!(
                *faults.positional_probe_retries.lock().unwrap(),
                failed,
                "short {short}: each retry reads exactly the needed bytes where it failed"
            );
        }

        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        faults.positional_wide_probes_to_fail.store(1, Relaxed);
        faults.positional_narrow_probe_fail.store(true, Relaxed);
        let (result, _) = assert_completes("failed narrow probe", || read(&invocation));
        let err = result.unwrap_err();
        assert!(
            matches!(
                err.kind(),
                crate::ErrorKind::Io(e) if e.raw_os_error() == Some(libc::ETIMEDOUT)
            ),
            "the retry's own error is the walk's: {err}"
        );
        let failed = faults.positional_wide_probes_failed.lock().unwrap().clone();
        assert_eq!(failed.len(), 1);
        assert_eq!(*faults.positional_probe_retries.lock().unwrap(), failed);
    }

    /// A walk completes while speculative discovery is parked at its
    /// lookahead: the consumer holds the first blob until discovery's wait at
    /// its horizon blocks, in a wait pinned so that no advance of the walk
    /// ends it, then lets the walk read to the end of the input. Discovery
    /// waited there once, and the helpers' shutdown at the walk's end ended
    /// that wait; the read returns after the helpers are joined.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_walk_completes_while_discovery_is_parked_at_its_lookahead() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("parked.osm.pbf");
        let mut pbf = fused_pbf(0);
        let frames: i64 = 200;
        for id in 1..=frames {
            append_way(&mut pbf, id);
        }
        std::fs::write(&path, &pbf).unwrap();
        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        // A few frames past the walk, where production runs megabytes.
        faults
            .positional_discovery_horizon_bytes
            .store(512, Relaxed);
        faults.positional_lookahead_pinned.store(true, Relaxed);
        let reader = ElementReader::from_path(&path)
            .unwrap()
            .invocation(invocation.clone())
            .decode_threads(2)
            .read_ahead(1)
            .decode_ahead(1)
            .with_blob_filter(BlobFilter::new(false, true, false));
        let mut delivered = 0_i64;
        let mut parked_first = None;
        let result = assert_completes("a walk past a parked discovery", || {
            reader.for_each_fused_blob(BlobIds, |_| {
                if parked_first.is_none() {
                    parked_first = Some(
                        faults.wait_for(|| faults.positional_lookahead_parks.load(Relaxed) > 0),
                    );
                }
                delivered += 1;
                Ok(())
            })
        });
        result.unwrap();
        assert_eq!(
            parked_first,
            Some(true),
            "discovery parked at its lookahead while the walk was held"
        );
        assert_eq!(delivered, frames, "the walk read every frame");
        // A spurious wake blocks again, so at least once.
        assert!(faults.positional_lookahead_parks.load(Relaxed) >= 1);
        assert_eq!(
            faults.positional_lookahead_unpinned.load(Relaxed),
            1,
            "discovery waited at its horizon once and never moved again"
        );
        assert_eq!(
            faults.positional_lookahead_unpinned_by_stop.load(Relaxed),
            1,
            "only the helpers' stop ended the wait"
        );
    }

    /// One way blob per id, numbered from blob `first`.
    #[cfg(pbfhogg_test_hooks)]
    fn way_ids(first: u64, ids: std::ops::RangeInclusive<i64>) -> DeliveredIds {
        ids.zip(first..)
            .map(|(id, blob)| (Some(blob), vec![id]))
            .collect()
    }

    /// An earlier kept frame's body failure is reported ahead of a later
    /// frame's refusal, which speculative discovery may have reached first:
    /// the walk alone reports, in its own order.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn an_earlier_body_failure_precedes_a_later_refusal() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("two-faults.osm.pbf");
        let mut pbf = fused_pbf(0);
        let kept = u64::try_from(pbf.len()).unwrap();
        append_padded_way(&mut pbf, 12);
        // Rejected by the filter and truncated: a discovery-side refusal.
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 5);
        std::fs::write(&path, &pbf).unwrap();
        let ways = || BlobFilter::new(false, true, false);

        let (control, _) = filtered_ids(
            ElementReader::from_path(&path).unwrap(),
            Some(ways()),
            &crate::host::Invocation::new(),
        );
        let control = control.unwrap_err();
        assert!(control.to_string().contains("frame truncated"), "{control}");
        assert_eq!(control.blob_index(), Some(2));

        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        faults.positional_body_read_fail.store(true, Relaxed);
        let (failed, ids) = assert_completes("two positional faults", || {
            filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                Some(ways()),
                &invocation,
            )
        });
        let failed = failed.unwrap_err();
        assert!(
            matches!(failed.kind(), crate::ErrorKind::Io(e) if e.raw_os_error() == Some(libc::EIO)),
            "{failed}"
        );
        assert_eq!(failed.blob_index(), Some(1));
        assert_eq!(failed.byte_offset(), Some(crate::blob::ByteOffset(kept)));
        assert!(ids.is_empty());
    }

    /// A data frame of `body` whose header carries `indexdata` verbatim.
    #[cfg(pbfhogg_test_hooks)]
    fn append_frame_with_indexdata(pbf: &mut Vec<u8>, body: &[u8], indexdata: &[u8]) {
        use crate::read::wire_schema::blob_header;
        use protohoggr::{encode_bytes_field, encode_int32_field};

        let mut header = Vec::new();
        encode_bytes_field(&mut header, blob_header::TYPE, b"OSMData");
        encode_bytes_field(&mut header, blob_header::INDEXDATA, indexdata);
        encode_int32_field(
            &mut header,
            blob_header::DATASIZE,
            i32::try_from(body.len()).unwrap(),
        );
        pbf.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
        pbf.extend_from_slice(&header);
        pbf.extend_from_slice(body);
    }

    /// The `Blob` envelope of one way, padded with an unknown field past the
    /// positional walk's header probe, so the walk reads part of it from
    /// the device (where an injected body-read fault lands) rather than
    /// wholly from its probe.
    #[cfg(pbfhogg_test_hooks)]
    fn way_body(id: i64) -> Vec<u8> {
        let mut builder = BlockBuilder::new();
        builder.add_way(id, std::iter::empty::<(&str, &str)>(), &[1], None);
        let block = builder.take_owned().unwrap().unwrap();
        let mut body = Vec::new();
        protohoggr::encode_bytes_field(
            &mut body,
            crate::read::wire_schema::blob::RAW,
            &block.bytes,
        );
        // Field 15 is not in the Blob schema: skipped as unknown.
        protohoggr::encode_bytes_field(
            &mut body,
            15,
            &vec![0; 2 * crate::tunables::HEADER_PROBE_SIZE],
        );
        body
    }

    /// [`append_way`] with the padded envelope of [`way_body`].
    #[cfg(pbfhogg_test_hooks)]
    fn append_padded_way(pbf: &mut Vec<u8>, id: i64) {
        let mut builder = BlockBuilder::new();
        builder.add_way(id, std::iter::empty::<(&str, &str)>(), &[1], None);
        let block = builder.take_owned().unwrap().unwrap();
        append_data_frame(
            pbf,
            &way_body(id),
            Some(&block.index),
            block.tagdata.as_deref(),
            0,
        );
    }

    /// Diagnostic events, by key and text.
    #[cfg(pbfhogg_test_hooks)]
    #[derive(Default)]
    struct Collect(std::sync::Mutex<Vec<(&'static str, String)>>);

    #[cfg(pbfhogg_test_hooks)]
    impl crate::host::DiagnosticSink for Collect {
        fn event(&self, event: &crate::host::Event<'_>) {
            self.0
                .lock()
                .unwrap()
                .push((event.key, event.args.to_string()));
        }
    }

    #[cfg(pbfhogg_test_hooks)]
    fn warnings_of(collect: &Collect) -> Vec<String> {
        collect
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(key, _)| *key == "indexdata.unrecognised_length")
            .map(|(_, text)| text.clone())
            .collect()
    }

    /// A frame's indexdata warning is published when the walk reaches the
    /// frame, as the stream reports it: before a later frame's refusal, and
    /// never for a frame after the one that failed, though speculative
    /// discovery may have read its header first.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn indexdata_warnings_follow_the_walk_order() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("warnings.osm.pbf");
        let ways = || BlobFilter::new(false, true, false);
        // The read's outcome, the warnings, and how many had been published
        // when each blob reached the consumer.
        let read = |invocation: &crate::host::Invocation| {
            let collect = Arc::new(Collect::default());
            let reader = ElementReader::from_path(&path)
                .unwrap()
                .diagnostics(crate::host::Diagnostics::new(Arc::<Collect>::clone(
                    &collect,
                )))
                .invocation(invocation.clone())
                .decode_threads(2)
                .read_ahead(1)
                .decode_ahead(1)
                .with_blob_filter(ways());
            let mut seen = Vec::new();
            let result = assert_completes("positional warnings", || {
                reader.for_each_fused_blob(BlobIds, |(blob, _)| {
                    seen.push((blob, warnings_of(&collect).len()));
                    Ok(())
                })
            });
            (result, seen, warnings_of(&collect))
        };

        // The warning-bearing frame, then a later refusal: the warning is
        // visible by the time that frame's blob is delivered. (The
        // first blob's callback can run before or after the walk reaches the
        // second frame, and the second's before or after it reaches the
        // refusal, so neither bound is pinned tighter here. Nor should it
        // be: the walk runs ahead of the consumer by design, no contract
        // promises a warning is unseen by an earlier blob's callback, and the
        // consumer cannot observe where the walk stands. Visible by its own
        // frame's delivery, suppressed after an earlier failure and
        // published with its own frame's failure is the whole contract.)
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        let warned = pbf.len();
        append_frame_with_indexdata(&mut pbf, &way_body(34), &[0; 5]);
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 5);
        std::fs::write(&path, &pbf).unwrap();
        let (result, seen, warnings) = read(&crate::host::Invocation::new());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("frame truncated"), "{err}");
        assert_eq!(err.blob_index(), Some(3));
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_eq!(seen[1], (Some(2), 1));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("(5 bytes"), "{warnings:?}");
        assert!(
            warnings[0].contains(&format!(" at byte offset {warned}")),
            "{warnings:?}"
        );

        // A failed frame, then the warning-bearing one: with the fault off
        // the warning is real; with it on, the walk fails first and the
        // warning is never published.
        let mut pbf = fused_pbf(0);
        append_padded_way(&mut pbf, 12);
        append_frame_with_indexdata(&mut pbf, &way_body(34), &[0; 5]);
        std::fs::write(&path, &pbf).unwrap();
        let (result, _, warnings) = read(&crate::host::Invocation::new());
        result.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        faults.positional_body_read_fail.store(true, Relaxed);
        let (result, _, warnings) = read(&invocation);
        let err = result.unwrap_err();
        assert_eq!(err.blob_index(), Some(1), "{err}");
        assert!(warnings.is_empty(), "{warnings:?}");

        // The warning-bearing frame is the one that fails: its header was
        // read whole, so its warning is published with its error, as the
        // stream reports a header warning before its payload's failure.
        let mut pbf = fused_pbf(0);
        let warned = pbf.len();
        append_frame_with_indexdata(&mut pbf, &way_body(34), &[0; 5]);
        std::fs::write(&path, &pbf).unwrap();
        let invocation = crate::host::Invocation::new();
        invocation
            .faults()
            .positional_body_read_fail
            .store(true, Relaxed);
        let (result, seen, warnings) = read(&invocation);
        let err = result.unwrap_err();
        assert_eq!(err.blob_index(), Some(1), "{err}");
        assert!(seen.is_empty(), "{seen:?}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains(&format!(" at byte offset {warned}")),
            "{warnings:?}"
        );
    }

    /// With eviction asked for, the positional read advises away what it read
    /// once per kept frame, and nothing for a rejected one, whose header page
    /// stays for the next walk; without, never.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_positional_read_evicts_behind_every_kept_frame_when_asked() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("evict.osm.pbf");
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 0);
        append_way(&mut pbf, 34);
        std::fs::write(&path, &pbf).unwrap();
        for evict in [false, true] {
            let invocation = crate::host::Invocation::new();
            let (result, ids) = filtered_ids(
                ElementReader::from_path_with_eviction(&path, evict).unwrap(),
                Some(BlobFilter::new(false, true, false)),
                &invocation,
            );
            result.unwrap();
            assert_eq!(ids, [(Some(1), vec![12]), (Some(3), vec![34])]);
            let mut evictions = None;
            invocation.for_each_counter(|name, value| {
                if name == "fadvise_input_evictions" {
                    evictions = Some(value);
                }
            });
            let call = invocation.call().unwrap();
            assert_eq!(
                call.metrics().pipeline.positional_body_reads.load(Relaxed),
                2
            );
            assert_eq!(evictions, Some(if evict { 2 } else { 0 }), "evict {evict}");
        }
    }

    /// The positional read of `path` with a ways filter, after `resize`
    /// changed the file through a second handle once the reader had entered
    /// the positional mode and captured its size: what it delivered, and its
    /// body reads.
    fn read_resized(
        path: &std::path::Path,
        resize: impl FnOnce(&std::fs::File),
    ) -> ((Result<()>, DeliveredIds), u64) {
        let host = crate::host::Host::for_tests();
        let entered = host.enter().unwrap();
        let mut blobs = BlobReader::open_in(path, false, &entered).unwrap();
        blobs.leading_header().unwrap();
        let blobs = blobs.into_positional();
        assert!(
            blobs.speculation_seed().is_some(),
            "a regular file's reader goes positional"
        );
        resize(&std::fs::OpenOptions::new().write(true).open(path).unwrap());
        let call = &entered.invocation;
        let mut ids = Vec::new();
        let result = run_pipeline(
            blobs,
            call,
            Some(1),
            PipelineConfig::default(),
            None,
            Some(BlobFilter::new(false, true, false)),
            None,
            crate::host::Diagnostics::discard(),
            BlobIds,
            |item| {
                ids.push(item);
                Ok(())
            },
        );
        let reads = call.metrics().pipeline.positional_body_reads.load(Relaxed);
        ((result, ids), reads)
    }

    /// One blob delivered, then `want` located at the file alone.
    fn assert_one_blob_then(
        (result, ids): &(Result<()>, DeliveredIds),
        kind: std::io::ErrorKind,
        want: &str,
    ) {
        assert_eq!(ids.len(), 1, "one blob, then an error: {ids:?}");
        let Err(err) = result else {
            panic!("one blob, then an error: {result:?}");
        };
        assert!(
            matches!(err.kind(), crate::ErrorKind::Io(e) if e.kind() == kind),
            "{err}"
        );
        assert!(err.to_string().contains(want), "{err}");
        assert!(err.source_path().is_some(), "{err}");
        assert_eq!(err.blob_index(), None);
        assert_eq!(err.byte_offset(), None);
    }

    /// The positional read checks every extent against the size it captured
    /// at its start, and at the end refuses an input whose size moved: one
    /// that shrank (its tail read finds nothing where the captured size had
    /// bytes), one whose tail read returns bytes past the captured size, and
    /// a kept frame whose extent ran past it but whose body, read whole at
    /// its declared length, was there after all.
    #[test]
    fn the_positional_read_refuses_an_input_whose_size_moved() {
        use std::os::unix::fs::FileExt as _;
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("moved.osm.pbf");
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        let end = u64::try_from(pbf.len()).unwrap();

        let mut tailed = pbf.clone();
        tailed.extend_from_slice(&[0xAA, 0xAA]);
        std::fs::write(&path, &tailed).unwrap();
        let (items, _) = read_resized(&path, |file| file.set_len(end).unwrap());
        assert_one_blob_then(
            &items,
            std::io::ErrorKind::UnexpectedEof,
            &format!("shrank from {} to {end} bytes", end + 2),
        );

        std::fs::write(&path, &pbf).unwrap();
        let (items, _) = read_resized(&path, |file| file.set_len(end + 2).unwrap());
        assert_one_blob_then(
            &items,
            std::io::ErrorKind::InvalidData,
            &format!("past its reported size of {end} bytes"),
        );

        let mut grown = pbf.clone();
        append_way(&mut grown, 34);
        let short = grown.len() - 3;
        std::fs::write(&path, &grown[..short]).unwrap();
        let (items, reads) = read_resized(&path, |file| {
            file.write_all_at(&grown[short..], u64::try_from(short).unwrap())
                .unwrap();
        });
        assert_one_blob_then(
            &items,
            std::io::ErrorKind::InvalidData,
            &format!("past its reported size of {short} bytes"),
        );
        // The overrun frame's body was read whole.
        assert_eq!(reads, 2);
    }

    /// The cache warmers at the smallest window, which the fixture's tiny
    /// frames size. A sparse file: kept way frames, then rejected frames
    /// whose payloads are holes, sized so the next frames start just inside
    /// the second window's seed search, and last rejected hole frames
    /// reaching into a third window. Discovery waits once it has sampled the
    /// frame size until a warmer has walked a frame, so the second window
    /// stays ahead of it. The second warmer's spawn is refused, and the read
    /// is unaffected.
    /// Buffered, the warmer's probes go to the page cache; `O_DIRECT`, where
    /// the scratch accepts it, they go to the walk's probe cache, and the
    /// walk takes at least one header from there.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_cache_warmer_walks_a_window_ahead_of_discovery() {
        warmer_walks_ahead(false);
        #[cfg(feature = "linux-direct-io")]
        {
            let dir = pbfhogg_test_scratch::scratch();
            if crate::test_support::direct_reads_supported(dir.path(), "the O_DIRECT warmer") {
                warmer_walks_ahead(true);
            }
        }
    }

    #[cfg(pbfhogg_test_hooks)]
    #[allow(clippy::too_many_lines, reason = "one fixture, one read, its checks")]
    fn warmer_walks_ahead(direct: bool) {
        use crate::tunables::POSITIONAL_WINDOW_MIN_BYTES;
        use std::os::unix::fs::FileExt as _;
        const STEP: u64 = 28 * 1024 * 1024;
        let hole_header = |datasize: u64| {
            let mut header = Vec::new();
            append_data_frame(
                &mut header,
                &[],
                Some(&node_index()),
                None,
                usize::try_from(datasize).unwrap(),
            );
            header
        };

        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("warm.osm.pbf");
        let mut head = fused_pbf(0);
        let start = u64::try_from(head.len()).unwrap();
        for id in 1..=200 {
            append_way(&mut head, id);
        }
        let file = std::fs::File::create(&path).unwrap();
        file.write_all_at(&head, 0).unwrap();
        // Rejected frames with hole payloads from `at` to exactly `target`.
        let holes_to = |mut at: u64, target: u64| {
            let mut holes = 0;
            while at < target {
                let left = target - at;
                let datasize = if left > STEP + 4 * 1024 * 1024 {
                    STEP
                } else {
                    left - u64::try_from(hole_header(left).len()).unwrap()
                };
                let header = hole_header(datasize);
                file.write_all_at(&header, at).unwrap();
                at += u64::try_from(header.len()).unwrap() + datasize;
                holes += 1;
            }
            assert_eq!(at, target, "the holes end where the next frames start");
            holes
        };
        // Inside the second window's seed search, past its first chunk.
        let target = start + POSITIONAL_WINDOW_MIN_BYTES + POSITIONAL_WINDOW_MIN_BYTES / 32;
        let holes = holes_to(u64::try_from(head.len()).unwrap(), target);
        let mut tail = Vec::new();
        for id in 1001..=1003 {
            append_way(&mut tail, id);
        }
        file.write_all_at(&tail, target).unwrap();
        // More holes carry the file past a second speculative window, so a
        // second warmer is attempted.
        let at = target + u64::try_from(tail.len()).unwrap();
        holes_to(at, at + POSITIONAL_WINDOW_MIN_BYTES);
        file.set_len(at + POSITIONAL_WINDOW_MIN_BYTES).unwrap();
        drop(file);

        let invocation = crate::host::Invocation::new();
        let faults = invocation.faults();
        faults
            .positional_discovery_waits_for_warmer
            .store(true, Relaxed);
        // On O_DIRECT input one body reader comes first; then discovery;
        // then warmers and readers alternate; the second warmer is refused,
        // which ends the spawning.
        let second_warmer = if direct { 4 } else { 2 };
        let spawns = second_warmer + 1;
        faults
            .optional_spawn_refuse_at
            .store(second_warmer, Relaxed);
        #[cfg(feature = "linux-direct-io")]
        let opened = if direct {
            ElementReader::from_path_direct(&path)
        } else {
            ElementReader::from_path(&path)
        };
        #[cfg(not(feature = "linux-direct-io"))]
        let opened = ElementReader::from_path(&path);
        let reader = opened
            .unwrap()
            .invocation(invocation.clone())
            .decode_threads(2)
            .read_ahead(1)
            .decode_ahead(1)
            .with_blob_filter(BlobFilter::new(false, true, false));
        let mut ids = Vec::new();
        let mut warmed = None;
        let result = assert_completes("positional warmers", || {
            reader.for_each_fused_blob(BlobIds, |item| {
                if warmed.is_none() {
                    warmed =
                        Some(faults.wait_for(|| faults.positional_warm_steps.load(Relaxed) > 0));
                }
                ids.push(item);
                Ok(())
            })
        });
        result.unwrap();
        assert_eq!(warmed, Some(true), "no warmer walked a frame");
        assert!(!faults.positional_hook_timed_out.load(Relaxed));
        let mut expected = way_ids(1, 1..=200);
        expected.extend(way_ids(201 + holes, 1001..=1003));
        assert_eq!(ids, expected);
        assert_eq!(faults.optional_spawns.load(Relaxed), spawns);
        let call = invocation.call().unwrap();
        let pipeline = &call.metrics().pipeline;
        assert_eq!(pipeline.positional_body_reads.load(Relaxed), 203);
        assert!(pipeline.positional_seed_search_bytes.load(Relaxed) > 0);
        assert!(pipeline.positional_speculative_steps.load(Relaxed) > 0);
        let hits = pipeline.positional_probe_cache_hits.load(Relaxed);
        if direct {
            assert!(hits > 0, "the O_DIRECT walk took no probe a warmer read");
        } else {
            assert_eq!(hits, 0, "a buffered walk consulted the probe cache");
        }
    }

    /// The positional read's helpers are optional and change nothing but
    /// timing: with every helper, with discovery refused (so none), or with
    /// the first body reader refused on `O_DIRECT` input, it reads the
    /// same: the same blobs, the same refusal of the partial index at the
    /// same frame (after indexed frames the guard has observed, a rejected
    /// one among them), the same bodies read. Run buffered and, where the
    /// scratch accepts it, `O_DIRECT`.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn the_positional_read_reads_the_same_whatever_helpers_start() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("handoff.osm.pbf");
        let host = crate::host::Host::for_tests();
        let entered = host.enter().unwrap();
        let mut pbf = fused_pbf(0);
        for id in 1..=3 {
            append_way(&mut pbf, id);
        }
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 0);
        for id in 4..=6 {
            append_way(&mut pbf, id);
        }
        let refused_at = u64::try_from(pbf.len()).unwrap();
        // Unindexed, so kept; malformed, but the guard refuses it first.
        append_data_frame(&mut pbf, &[0x00], None, None, 0);
        std::fs::write(&path, &pbf).unwrap();
        let mut expected = way_ids(1, 1..=3);
        expected.extend(way_ids(5, 4..=6));
        // Optional spawn refused: none; spawn 0 (discovery on buffered
        // input, the first body reader on O_DIRECT input, which then runs
        // discovery on headers alone); spawn 1 (discovery, on O_DIRECT
        // input). The file is under one window: no warmers.
        let schedules: &[usize] = &[usize::MAX, 0, 1];
        #[cfg(feature = "linux-direct-io")]
        let modes = if crate::test_support::direct_reads_supported(dir.path(), "the O_DIRECT runs")
        {
            vec![false, true]
        } else {
            vec![false]
        };
        #[cfg(not(feature = "linux-direct-io"))]
        let modes = vec![false];
        for direct in modes {
            for &refuse_at in schedules {
                // On O_DIRECT input one body reader, then discovery, then the
                // other readers (none without discovery, or without the
                // first); buffered, discovery alone.
                let spawns = match (direct, refuse_at) {
                    (false, _) => 1,
                    (true, 0 | 1) => 2,
                    (true, _) => crate::tunables::POSITIONAL_BODY_READERS + 1,
                };
                let label = format!("direct {direct}, refuse {refuse_at}");
                let invocation = crate::host::Invocation::new();
                let faults = invocation.faults();
                faults.optional_spawn_refuse_at.store(refuse_at, Relaxed);
                let reader = ElementReader::open_in(&path, direct, &entered).unwrap();
                let (result, ids) = assert_completes(&label, || {
                    filtered_ids(
                        reader,
                        Some(BlobFilter::new(false, true, false)),
                        &invocation,
                    )
                });
                let err = result.unwrap_err();
                assert!(
                    err.to_string().contains("partially indexed"),
                    "{label}: {err}"
                );
                assert_eq!(err.blob_index(), Some(8), "{label}");
                assert_eq!(
                    err.byte_offset(),
                    Some(crate::blob::ByteOffset(refused_at)),
                    "{label}"
                );
                assert_eq!(ids, expected, "{label}");
                assert_eq!(faults.optional_spawns.load(Relaxed), spawns, "{label}");
                let call = invocation.call().unwrap();
                let pipeline = &call.metrics().pipeline;
                assert_eq!(pipeline.positional_body_reads.load(Relaxed), 7, "{label}");
                assert_eq!(pipeline.blobs_skipped_by_filter.load(Relaxed), 1, "{label}");
            }
        }
    }

    /// A frame of an unknown type with `body` as its payload, `missing_bytes`
    /// of it cut off the end of the input.
    fn append_unknown_frame(pbf: &mut Vec<u8>, body: &[u8], missing_bytes: usize) {
        use crate::read::wire_schema::blob_header;
        use protohoggr::{encode_bytes_field, encode_int32_field};

        let mut header = Vec::new();
        encode_bytes_field(&mut header, blob_header::TYPE, b"Extension");
        encode_int32_field(
            &mut header,
            blob_header::DATASIZE,
            i32::try_from(body.len() + missing_bytes).unwrap(),
        );
        pbf.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
        pbf.extend_from_slice(&header);
        pbf.extend_from_slice(body);
    }

    /// Every element reader passes a frame of unknown type by its extent,
    /// whatever its route: positional (a filter that can reject), a
    /// buffered file stream (no filter), a stream that can only be read, the
    /// sequential and parallel element reads and an O_DIRECT stream.
    /// A body that is not a `Blob` message fails none of them, the way after
    /// it is delivered, and a truncated one is refused by all of them at
    /// that frame. The public blob iterator still yields the frame, and so
    /// parses its body.
    #[test]
    fn element_readers_pass_unknown_frames_by_extent() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("unknown.osm.pbf");
        let ways = || Some(BlobFilter::new(false, true, false));

        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        append_unknown_frame(&mut pbf, &[0x00; 4096], 0);
        append_way(&mut pbf, 34);
        std::fs::write(&path, &pbf).unwrap();

        let positional = crate::host::Invocation::new();
        let routes = [
            filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                ways(),
                &positional,
            ),
            filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                None,
                &crate::host::Invocation::new(),
            ),
            filtered_ids(
                ElementReader::for_tests(Cursor::new(&pbf)).unwrap(),
                ways(),
                &crate::host::Invocation::new(),
            ),
        ];
        for (result, ids) in routes {
            result.unwrap();
            assert_eq!(ids, [(Some(1), vec![12]), (Some(3), vec![34])]);
        }
        // Positional: the two ways' bodies were read, the unknown one not.
        let call = positional.call().unwrap();
        assert_eq!(
            call.metrics().pipeline.positional_body_reads.load(Relaxed),
            2
        );
        drop(call);
        // The sequential and parallel element reads skip it too.
        let mut elements = 0;
        ElementReader::from_path(&path)
            .unwrap()
            .for_each(|_| elements += 1)
            .unwrap();
        assert_eq!(elements, 2);
        let parallel = ElementReader::from_path(&path)
            .unwrap()
            .decode_threads(2)
            .par_map_reduce(|_| 1_usize, || 0, |a, b| a + b)
            .unwrap();
        assert_eq!(parallel, 2);
        // An O_DIRECT stream passes it by its discarding read.
        #[cfg(feature = "linux-direct-io")]
        if crate::test_support::direct_reads_supported(dir.path(), "the O_DIRECT stream") {
            let (result, ids) = filtered_ids(
                ElementReader::from_path_direct(&path).unwrap(),
                None,
                &crate::host::Invocation::new(),
            );
            result.unwrap();
            assert_eq!(ids, [(Some(1), vec![12]), (Some(3), vec![34])]);
        }

        // The public iterator yields the third frame, and its body is not a
        // `Blob` message.
        let err = crate::BlobReader::new(Cursor::new(&pbf))
            .nth(2)
            .unwrap()
            .unwrap_err();
        assert!(err.to_string().contains("tag has field number 0"), "{err}");
        assert_eq!(err.blob_index(), Some(2));
    }

    /// A frame of unknown type the input ends inside is refused at that
    /// frame by every element reader, on every route.
    #[test]
    fn a_truncated_unknown_frame_is_refused_on_every_route() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("unknown.osm.pbf");
        let ways = || Some(BlobFilter::new(false, true, false));
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        append_unknown_frame(&mut pbf, &[0x00; 4096], 1);
        std::fs::write(&path, &pbf).unwrap();
        let routes = [
            filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                ways(),
                &crate::host::Invocation::new(),
            ),
            filtered_ids(
                ElementReader::from_path(&path).unwrap(),
                None,
                &crate::host::Invocation::new(),
            ),
            filtered_ids(
                ElementReader::for_tests(Cursor::new(&pbf)).unwrap(),
                ways(),
                &crate::host::Invocation::new(),
            ),
        ];
        let sequential = ElementReader::from_path(&path).unwrap().for_each(|_| {});
        let parallel = ElementReader::from_path(&path)
            .unwrap()
            .decode_threads(2)
            .par_map_reduce(|_| 1_usize, || 0, |a, b| a + b)
            .map(|_| ());
        let mut errors: Vec<_> = routes.into_iter().map(|(result, _)| result).collect();
        errors.extend([sequential, parallel]);
        #[cfg(feature = "linux-direct-io")]
        if crate::test_support::direct_reads_supported(dir.path(), "the O_DIRECT stream") {
            let (direct, _) = filtered_ids(
                ElementReader::from_path_direct(&path).unwrap(),
                None,
                &crate::host::Invocation::new(),
            );
            errors.push(direct);
        }
        for result in errors {
            let err = result.unwrap_err();
            assert!(err.to_string().contains("frame truncated"), "{err}");
            assert_eq!(err.blob_index(), Some(2));
        }
    }

    /// A seekable stream passes a frame of unknown type by seeking past it:
    /// its body is not read through the source, unlike a source that can
    /// only be read, which drains it.
    #[test]
    fn a_seekable_stream_seeks_past_an_unknown_frame() {
        let body = vec![0x00; 64 * 1024];
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        append_unknown_frame(&mut pbf, &body, 0);
        append_way(&mut pbf, 34);

        let count = |seekable: bool| {
            let bytes_read = Arc::new(AtomicUsize::new(0));
            let source = CountingRead::new(pbf.clone(), Arc::clone(&bytes_read));
            let mut reader = if seekable {
                crate::BlobReader::new_seekable(source).unwrap()
            } else {
                crate::BlobReader::new(source)
            }
            .skipping_unknown_frames();
            let kinds: Vec<_> = std::iter::from_fn(|| reader.next_blob())
                .map(|blob| blob.unwrap().get_type() == crate::BlobType::OsmData)
                .collect();
            assert_eq!(kinds, [false, true, true]);
            bytes_read.load(Ordering::Relaxed)
        };
        let (sought, drained) = (count(true), count(false));
        assert_eq!(drained, pbf.len());
        assert!(sought + body.len() <= drained + 1, "{sought} of {drained}");
    }

    /// An `O_DIRECT` reader goes positional too, reading kept bodies through
    /// aligned scratch, and delivers what the stream delivers, rejected and
    /// unaligned frames included.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_positional_read_delivers_what_the_stream_delivers() {
        let dir = pbfhogg_test_scratch::scratch();
        if !crate::test_support::direct_reads_supported(dir.path(), "the whole test") {
            return;
        }
        let path = dir.path().join("direct.osm.pbf");
        let mut pbf = fused_pbf(3);
        append_way(&mut pbf, 12);
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 0);
        append_way(&mut pbf, 34);
        std::fs::write(&path, &pbf).unwrap();
        let ways = || BlobFilter::new(false, true, false);
        let invocation = crate::host::Invocation::new();
        let (direct, direct_ids) = filtered_ids(
            ElementReader::from_path_direct(&path).unwrap(),
            Some(ways()),
            &invocation,
        );
        let stream_invocation = crate::host::Invocation::new();
        let (stream, stream_ids) = filtered_ids(
            ElementReader::for_tests(Cursor::new(&pbf)).unwrap(),
            Some(ways()),
            &stream_invocation,
        );
        direct.unwrap();
        stream.unwrap();
        assert_eq!(direct_ids, stream_ids);
        assert!(direct_ids.iter().any(|(_, ids)| ids == &[12]));
        let call = invocation.call().unwrap();
        let pipeline = &call.metrics().pipeline;
        assert_eq!(pipeline.positional_body_reads.load(Relaxed), 2);
        let stream_call = stream_invocation.call().unwrap();
        assert_eq!(
            pipeline.blobs_skipped_by_filter.load(Relaxed),
            stream_call
                .metrics()
                .pipeline
                .blobs_skipped_by_filter
                .load(Relaxed)
        );
        assert_eq!(
            stream_call
                .metrics()
                .pipeline
                .positional_body_reads
                .load(Relaxed),
            0
        );
    }

    /// A kept frame whose declared payload runs past the input is still read
    /// at its declared length, so a device error inside the bytes that are
    /// there is reported before the truncation, as on the stream.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_body_read_error_precedes_the_overrun_of_a_kept_frame() {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("overrun.osm.pbf");
        let mut pbf = fused_pbf(0);
        append_way(&mut pbf, 12);
        let start = u64::try_from(pbf.len()).unwrap();
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 5);
        std::fs::write(&path, &pbf).unwrap();
        let nodes = || BlobFilter::new(true, false, false);

        let (plain, _) = filtered_ids(
            ElementReader::from_path(&path).unwrap(),
            Some(nodes()),
            &crate::host::Invocation::new(),
        );
        let plain = plain.unwrap_err();
        assert!(plain.to_string().contains("frame truncated"), "{plain}");

        let invocation = crate::host::Invocation::new();
        invocation
            .faults()
            .positional_body_read_fail
            .store(true, Relaxed);
        let (failed, _) = filtered_ids(
            ElementReader::from_path(&path).unwrap(),
            Some(nodes()),
            &invocation,
        );
        let failed = failed.unwrap_err();
        assert!(!failed.to_string().contains("frame truncated"), "{failed}");
        assert_eq!(failed.byte_offset(), Some(crate::blob::ByteOffset(start)));
    }

    #[test]
    fn skipped_blobs_preserve_output_ordinals_and_skip_counts() {
        let mut pbf = fused_pbf(0);
        let tagdata =
            crate::blob_meta::encode_tag_index(std::iter::once(b"other".as_slice())).unwrap();
        let mut opaque = Vec::new();
        protohoggr::encode_bytes_field(
            &mut opaque,
            crate::read::wire_schema::blob::ZSTD_DATA,
            &vec![0xff; crate::tunables::IO_BUF_BYTES * 2],
        );
        // A known field under the wrong wire type and an overlong unknown
        // varint are accepted as unknown fields, even after the payload.
        opaque.extend_from_slice(&[0x08, 0x01, 0x48]);
        opaque.extend_from_slice(&[0x80; 11]);
        opaque.push(0);
        append_data_frame(&mut pbf, &opaque, Some(&node_index()), None, 0);
        append_way(&mut pbf, 12);
        append_data_frame(&mut pbf, &opaque, None, Some(&tagdata), 0);
        append_way(&mut pbf, 34);
        // A missing payload is an error only when decoded. A skipped Blob
        // envelope with a legal raw_size is still accepted.
        append_data_frame(&mut pbf, &[0x10, 1], Some(&node_index()), None, 0);

        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("filtered.osm.pbf");
        std::fs::write(&path, &pbf).unwrap();
        let filter =
            || BlobFilter::new(false, true, false).with_required_tag_keys(vec!["keep".to_owned()]);
        let inv = crate::host::Invocation::new();
        let (result, file_ids) = filtered_ids(
            ElementReader::from_path(&path).unwrap(),
            Some(filter()),
            &inv,
        );
        result.unwrap();
        let (result, stream_ids) = filtered_ids(
            ElementReader::for_tests(Cursor::new(&pbf)).unwrap(),
            Some(filter()),
            &inv,
        );
        result.unwrap();
        let call = inv.call().unwrap();
        assert_eq!(file_ids, [(Some(2), vec![12]), (Some(4), vec![34])]);
        assert_eq!(stream_ids, file_ids);
        assert_eq!(call.metrics().pipeline.decode_tasks.load(Relaxed), 4);
        assert_eq!(
            call.metrics()
                .pipeline
                .blobs_skipped_by_filter
                .load(Relaxed),
            6
        );

        let (result, _) = filtered_ids(
            ElementReader::for_tests(Cursor::new(&pbf)).unwrap(),
            None,
            &crate::host::Invocation::new(),
        );
        assert_eq!(result.unwrap_err().blob_index(), Some(1));
    }

    #[test]
    fn seekable_filter_does_not_read_opaque_payloads() {
        let mut pbf = fused_pbf(0);
        let mut body = Vec::new();
        protohoggr::encode_bytes_field(
            &mut body,
            crate::read::wire_schema::blob::RAW,
            &vec![0; crate::tunables::IO_BUF_BYTES],
        );
        append_data_frame(&mut pbf, &body, Some(&node_index()), None, 0);
        append_way(&mut pbf, 56);
        let bytes_read = Arc::new(AtomicUsize::new(0));
        let mut reader =
            BlobReader::new_seekable(CountingRead::new(pbf, Arc::clone(&bytes_read))).unwrap();
        reader.leading_header().unwrap();
        let mut output = Vec::new();
        run_pipeline(
            reader,
            &crate::host::Call::detached(),
            Some(1),
            PipelineConfig::default(),
            None,
            Some(BlobFilter::new(false, true, false)),
            None,
            crate::host::Diagnostics::discard(),
            BlobIds,
            |item| {
                output.push(item);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(output, [(Some(2), vec![56])]);
        assert!(bytes_read.load(Relaxed) < body.len());
    }

    #[test]
    fn gate_blocks_at_cap_and_release_unblocks() {
        let gate = Arc::new(AdmissionGate::new(NonZeroUsize::new(2).unwrap()));
        assert!(gate.acquire().is_none());
        assert!(gate.acquire().is_none());

        let (blocked, ()) = crate::test_support::with_parked_thread(
            "the child did not acquire after release",
            || gate.acquire(),
            || gate.release(),
            || {
                // The child found the gate full and parked, so the release
                // below is what admits it, and `acquire` reports that it
                // blocked.
                drop(crate::test_support::wait_parked(
                    &gate.state,
                    &gate.observer,
                    |s| &s.parked,
                    1,
                ));
                gate.release();
            },
        );
        assert!(blocked.is_some(), "the child acquired without blocking");
    }

    #[test]
    fn pipeline_config_keeps_zero_depths_at_one() {
        let mut config = PipelineConfig::default();
        config.set_read_ahead(0);
        config.set_decode_ahead(0);

        assert_eq!(config.read_ahead.get(), 1);
        assert_eq!(config.decode_ahead.get(), 1);
    }

    #[test]
    fn permit_drop_releases() {
        let gate = Arc::new(AdmissionGate::new(NonZeroUsize::new(1).unwrap()));
        {
            assert!(gate.acquire().is_none());
            let _permit = Permit(Arc::clone(&gate));
        }
        assert!(gate.acquire().is_none());
        gate.release();
    }
}
