//! Parallel blob classification over completed schedules or streamed discovery.
//!
//! Workers read blob payloads with positional I/O, decompress them as needed,
//! and call a caller-supplied closure. The consumer merges per-blob results
//! or worker accumulators.
//!
//! # Completed schedules
//!
//! Build the schedules before dispatching workers with
//! [`build_classify_schedule`] or [`build_classify_schedules_split`].
//!
//! - [`parallel_classify_phase_abortable`]: per-blob result `R` is sent to the
//!   consumer for each blob (worker holds only persistent scratch state
//!   `S`). Use for dense paths where per-worker accumulation would be
//!   unbounded at planet scale.
//!
//! - [`parallel_classify_phase_ordered`]: the same, with `merge` called in
//!   schedule order and dispatch held at most a fixed window ahead of the
//!   earliest unmerged blob, which bounds the reorder memory. Use where the
//!   merge's output must not depend on worker timing.
//!
//! - [`parallel_project_accumulate`]: per-worker accumulator `S` is held
//!   for the whole scan and merged once at completion. Use for sparse
//!   paths where the accumulator has a known small bound.
//!
//! The per-blob modes have projection twins ([`parallel_project_phase`]
//! and [`parallel_project_phase_ordered`]). Like the accumulator, they
//! hand the caller a decompressed `BlockBuffer` to validate for its pass.
//!
//! - [`parallel_scan_blobs_raw`]: same unordered shape
//!   but the worker hands the caller `&[u8]` of decompressed blob bytes,
//!   skipping `PrimitiveBlock` construction. Use when the caller only
//!   needs a small wire-format subset (a couple of fields per element)
//!   and parsing the full block is wasted work.
//!
//! # Streamed discovery
//!
//! The header walk feeds workers descriptors as it discovers blobs.
//! [`stream_project_phase_ordered`] merges projections in file order,
//! [`stream_project_phase_unordered`] merges them in completion order, and
//! [`stream_project_accumulate`] folds projections into per-worker state.
//! [`stream_node_phase`] feeds node descriptors to the first phase of an
//! indexed kind-phased pass and keeps way and relation descriptors for
//! later phases; [`run_stream_ordered`] is the ordered pool over such a
//! stream. [`stream_scan_blobs_raw`] is the raw-bytes unordered form.
//! Every one of them runs on [`stream_discovery`], which owns the walk's
//! thread and arbitrates its verdict against the consumer's; a command
//! whose walk is its own (renumber's) runs that walk on it directly.

use crate::error::{Error, Result};
use crate::read::header_walker::HeaderWalker;
use crate::read::input::{InputFile, InputSource};

/// One blob of a pread schedule: where its frame starts, which blob of the
/// file it is, and how to reach its payload. Carries the same location the
/// header walker stamps on its own errors, so a pool that fails on this
/// blob names the file, the blob ordinal and the frame offset.
///
/// 24 bytes, the size of the `(seq, offset, size)` tuple it replaced: the
/// ordering key the tuple carried is the entry's position in its schedule,
/// which the pools pass to their merge instead of storing it. `data_size`
/// fits `u32` because the header parse refuses a datasize at or above
/// `MAX_BLOB_DATASIZE` (32 MiB), and the header length fits `u16` because
/// `check_header_len` refuses 64 KiB and above; both constructors convert
/// checked all the same. The byte this frees holds the blob's kind claim.
///
/// # Kind claims
///
/// An entry built with [`KindClaims::Refuse`] carries the kind its blob's
/// indexdata claims (never the kind the phase wants: an unindexed blob
/// routed to a kind's phase by an observation stays claimless), and every
/// block-decoding pool refuses the blob, after validating it, when it holds
/// an element of another kind: the phase that scheduled it on the claim would drop
/// that element, and the phase that needed it never sees the blob. One
/// compare per blob. An entry built with [`KindClaims::Unchecked`] carries
/// no claim and nothing is checked; every `Unchecked` at a call site is a
/// phase that has not yet adopted the refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledBlob {
    frame_start: u64,
    blob: u64,
    data_size: u32,
    header_len: u16,
    /// `0` for no enforced claim, else `1 +` the claimed kind's ordinal.
    claim: u8,
}

const _: () = assert!(std::mem::size_of::<ScheduledBlob>() == 24);

/// Whether a schedule's entries carry their blobs' kind claims for the
/// decoding pools to enforce. See [`ScheduledBlob`], "Kind claims".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KindClaims {
    /// Carry each indexed blob's claimed kind; a decoded element of another
    /// kind is `ErrorKind::IndexdataMismatch` with a `KindContradiction`.
    Refuse,
    /// Carry no claim. The phase believes its schedule unchecked.
    Unchecked,
    /// Carry no claim, and schedule as if no blob had indexdata or tag keys:
    /// for a run told not to believe them. The walk still refuses a
    /// partially indexed file, and still judges and notes missing indexdata
    /// by what the headers carry.
    Ignored,
}

impl KindClaims {
    /// What a schedule may go by of the claims in a blob's header, for the
    /// filters, the routes and the recorder: nothing under
    /// [`KindClaims::Ignored`].
    fn visible<T>(self, claim: Option<T>) -> Option<T> {
        match self {
            Self::Refuse | Self::Unchecked => claim,
            Self::Ignored => None,
        }
    }
}

impl ScheduledBlob {
    /// The schedule entry for the blob a header walk returned, carrying its
    /// indexdata kind claim under [`KindClaims::Refuse`].
    pub(crate) fn from_meta(
        meta: &crate::read::header_walker::BlobHeaderMeta,
        claims: KindClaims,
    ) -> Result<Self> {
        Self::build(
            meta.frame_start,
            meta.blob_index,
            meta.data_offset,
            meta.data_size,
            meta.index.as_ref().map(|i| i.kind),
            claims,
        )
        .ok_or_else(|| {
            Error::internal(format!(
                "blob {} at offset {} has a header length or datasize the walker should have \
                 refused",
                meta.blob_index, meta.frame_start
            ))
        })
    }

    /// An entry for a blob known by its frame and payload position (a schedule
    /// of extract `BlobDesc`s). Without `blob`, its ordinal, its failures are
    /// located with the file and the frame offset only. `claim` is the kind
    /// its indexdata claims, kept under [`KindClaims::Refuse`].
    pub(crate) fn at_frame(
        frame_start: u64,
        blob: Option<u64>,
        data_offset: u64,
        data_size: usize,
        claim: Option<crate::ElementKind>,
        claims: KindClaims,
    ) -> Result<Self> {
        Self::build(
            frame_start,
            blob.unwrap_or(Self::UNKNOWN_ORDINAL),
            data_offset,
            data_size,
            claim,
            claims,
        )
        .ok_or_else(|| {
            Error::internal(format!(
                "blob at offset {frame_start} has a header length or datasize the walker \
                 should have refused"
            ))
        })
    }

    fn build(
        frame_start: u64,
        blob: u64,
        data_offset: u64,
        data_size: usize,
        claim: Option<crate::ElementKind>,
        claims: KindClaims,
    ) -> Option<Self> {
        let header_len = data_offset
            .checked_sub(frame_start.checked_add(4)?)
            .and_then(|len| u16::try_from(len).ok())?;
        let data_size = u32::try_from(data_size).ok()?;
        let claim = match (claims, claim) {
            (KindClaims::Refuse, Some(kind)) => 1 + kind.ordinal(),
            _ => 0,
        };
        Some(Self {
            frame_start,
            blob,
            data_size,
            header_len,
            claim,
        })
    }

    /// The kind claim this entry enforces, if any.
    #[inline]
    pub(crate) fn claim(&self) -> Option<crate::ElementKind> {
        self.claim
            .checked_sub(1)
            .and_then(crate::ElementKind::from_ordinal)
    }

    /// This entry's decompressed blob as a [`BlockBuffer`], refusing what
    /// contradicts the entry's enforced claim once validated. Every
    /// block-decoding pool hands its caller a block or a projection through
    /// this, so the kind claim applies to both full and selective reads.
    ///
    /// [`BlockBuffer`]: crate::read::block::BlockBuffer
    /// The worker's parse scratch is lent for `f` alone and held to the
    /// retention rule when it returns.
    #[inline]
    fn buffer<R>(
        &self,
        buf: Vec<u8>,
        pool: &std::sync::Arc<crate::blob::DecompressPool>,
        scratch: &mut crate::read::parse_scratch::ParseScratch,
        f: impl FnOnce(crate::read::block::BlockBuffer<'_>) -> R,
    ) -> R {
        scratch.buffer(buf, Some(pool), self.claim(), f)
    }

    /// The ordinal of an entry built without one.
    const UNKNOWN_ORDINAL: u64 = u64::MAX;

    /// Byte offset of the blob's `Blob` message (its payload).
    #[inline]
    pub(crate) fn data_offset(&self) -> u64 {
        self.frame_start + 4 + u64::from(self.header_len)
    }

    /// Length of the blob's payload.
    #[inline]
    pub(crate) fn data_size(&self) -> usize {
        self.data_size as usize
    }

    /// Byte offset of the blob's frame (its length prefix).
    #[inline]
    pub(crate) fn frame_start(&self) -> u64 {
        self.frame_start
    }

    /// Length of the blob's whole frame: the 4-byte length prefix, the
    /// `BlobHeader` and the payload, the span a raw passthrough copies (the
    /// header walker's `frame_size`).
    #[inline]
    pub(crate) fn frame_size(&self) -> usize {
        4 + usize::from(self.header_len) + self.data_size()
    }

    /// 0-based ordinal of the blob in its file, when the schedule knew it.
    #[inline]
    pub(crate) fn blob_index(&self) -> Option<u64> {
        (self.blob != Self::UNKNOWN_ORDINAL).then_some(self.blob)
    }

    /// An entry whose payload is `data_size` bytes at `data_offset`, with a
    /// zero-length header (tests of the prefetch arithmetic).
    #[cfg(test)]
    fn at(data_offset: u64, data_size: u32) -> Self {
        Self {
            frame_start: data_offset - 4,
            blob: 0,
            data_size,
            header_len: 0,
            claim: 0,
        }
    }

    /// This blob's location in `path`, for an error about it.
    #[cold]
    pub(crate) fn location(
        &self,
        path: &std::sync::Arc<std::path::Path>,
    ) -> crate::error::Location {
        crate::error::Location::new(
            Some(path),
            self.blob_index(),
            Some(crate::ByteOffset(self.frame_start)),
        )
    }
}

use crate::tunables::{
    DECODE_WORKERS_FALLBACK, DECODE_WORKERS_MIN, DECODE_WORKERS_RESERVED,
    POOL_DESCRIPTOR_CHANNEL_DEPTH, POOL_RESULT_CHANNEL_DEPTH, SCHEDULE_STREAM_BATCH_BLOBS,
    SCHEDULE_STREAM_QUEUE_BATCHES, WILLNEED_COALESCE_GAP_BYTES, WILLNEED_WINDOW_BYTES,
};

/// Coalesce body ranges in a walker-derived schedule. Schedule entries retain
/// file order, so bodies separated by up to a BlobHeader-sized gap are joined.
/// A zero-sized body has no range to advise: passing length zero to
/// `posix_fadvise` would instead mean through EOF.
fn coalesce_willneed_ranges(schedule: &[ScheduledBlob]) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for entry in schedule {
        let (offset, size) = (entry.data_offset(), entry.data_size() as u64);
        if size == 0 {
            continue;
        }
        let Some(end) = offset.checked_add(size) else {
            continue;
        };
        if let Some((previous_offset, previous_size)) = ranges.last_mut()
            && previous_offset
                .checked_add(*previous_size)
                .and_then(|previous_end| previous_end.checked_add(WILLNEED_COALESCE_GAP_BYTES))
                .is_some_and(|end_with_gap| offset <= end_with_gap)
            && let Some(previous_end) = previous_offset.checked_add(*previous_size)
            && let Some(extension) = end.checked_sub(previous_end)
            && let Some(extended_size) = previous_size.checked_add(extension)
        {
            *previous_size = extended_size;
        } else {
            ranges.push((offset, size));
        }
    }
    ranges
}

/// Sliding WILLNEED state for a pread dispatcher. The dispatcher advises about
/// 256 MiB ahead as it hands entries to workers, rather than prefetching the
/// entire schedule before any reads begin.
pub(crate) struct WillneedPrefetch {
    ranges: Vec<(u64, u64)>,
    next_range: usize,
    next_offset: u64,
    /// The invocation a failed advice counts into.
    invocation: crate::host::Invocation,
}

impl WillneedPrefetch {
    /// Prepare unconditional sliding WILLNEED prefetching for a dispatch
    /// schedule of `invocation`.
    pub(crate) fn new(schedule: &[ScheduledBlob], invocation: &crate::host::Recorder) -> Self {
        Self {
            ranges: coalesce_willneed_ranges(schedule),
            next_range: 0,
            next_offset: 0,
            invocation: invocation.handle().clone(),
        }
    }

    /// Advise enough coalesced ranges to keep the window ahead of `entry`.
    pub(crate) fn before_dispatch(
        &mut self,
        shared_file: &std::sync::Arc<std::fs::File>,
        entry: &ScheduledBlob,
    ) {
        self.advise_until(shared_file, entry, None);
    }

    /// [`Self::before_dispatch`], giving up once `stop` returns true. With a
    /// `stop`, each piece handed to `will_need` ends at the next multiple of
    /// `WILLNEED_CALL_BYTES`, so `stop` is checked between single syscalls
    /// (the same calls `will_need` would make, one `fstat` each) and a run
    /// that ends does not wait out a long range. The advice is cumulative: a
    /// cursor through the coalesced ranges in file order, so advising for a
    /// later entry covers every earlier one skipped.
    fn advise_until(
        &mut self,
        shared_file: &std::sync::Arc<std::fs::File>,
        entry: &ScheduledBlob,
        stop: Option<&dyn Fn() -> bool>,
    ) {
        use crate::tunables::WILLNEED_CALL_BYTES;
        let Some(window_end) = entry
            .data_offset()
            .checked_add(entry.data_size() as u64)
            .and_then(|end| end.checked_add(WILLNEED_WINDOW_BYTES))
        else {
            return;
        };

        while let Some(&(range_offset, range_size)) = self.ranges.get(self.next_range) {
            if stop.is_some_and(|stop| stop()) {
                return;
            }
            let Some(range_end) = range_offset.checked_add(range_size) else {
                self.next_range += 1;
                self.next_offset = 0;
                continue;
            };
            let offset = if self.next_offset == 0 {
                range_offset
            } else {
                self.next_offset
            };
            if offset >= window_end {
                break;
            }
            let mut end = range_end.min(window_end);
            if stop.is_some()
                && let Some(chunk_end) =
                    (offset / WILLNEED_CALL_BYTES + 1).checked_mul(WILLNEED_CALL_BYTES)
            {
                end = end.min(chunk_end);
            }
            let Some(size) = end.checked_sub(offset) else {
                self.next_range += 1;
                self.next_offset = 0;
                continue;
            };
            if end == range_end {
                self.next_range += 1;
                self.next_offset = 0;
            } else {
                self.next_offset = end;
            }

            // `size` is never zero here (zero-sized bodies are not coalesced
            // and the window end lies past `offset`). A coalesced range on a
            // dense file spans many MB; `will_need` splits it into calls the
            // kernel honours whole, where one call would be cut to its first
            // readahead-cap's worth.
            crate::fadvise::will_need(shared_file, offset, size, &self.invocation);
        }
    }
}

/// Emits the invocation's `fadvise_willneed_wait_ns` total as the advising
/// pass ends (the pools' `WILLNEED` all goes through this type), so
/// the sidecar sees the time the advising thread spent in the syscall. The
/// total only grows, so a later pass's emission supersedes this one.
impl Drop for WillneedPrefetch {
    fn drop(&mut self) {
        if let Ok(call) = self.invocation.call() {
            call.metrics().fadvise.emit_willneed(&call);
        }
    }
}

/// Resolve a caller-supplied `threads: Option<usize>` override into a
/// concrete decode-thread count. `None` (the default for every existing
/// caller) picks `host::sized_workers` over the host resources, the
/// convention established by the pipelined reader and matching the
/// comment in `crates/lib/src/read/pipeline.rs::run_pipeline`. `Some(0)` is
/// treated identically to `None` so CLI flags that map "0 = auto"
/// pass through cleanly. `Some(n)` forces exactly `n` threads, up to the
/// ceiling every pool has.
fn resolve_thread_count(threads: Option<usize>, resources: &dyn crate::host::Resources) -> usize {
    match threads {
        Some(n) if n > 0 => n.min(crate::tunables::MAX_WORKER_THREADS),
        _ => crate::host::sized_workers(
            resources,
            DECODE_WORKERS_RESERVED,
            DECODE_WORKERS_MIN,
            DECODE_WORKERS_FALLBACK,
        ),
    }
}

/// Classify-phase blob filter. Returns `(skip, tag_skip)`: `skip=true` means
/// the caller should skip the blob; `tag_skip=true` means the skip was driven
/// by the tag-index filter (the caller should bump its tag-skip counter).
///
/// Takes the already-parsed `BlobIndex` and raw `tagdata` bytes so callers
/// can feed it from either a `BlobHeader` (via `hdr.index()` / `hdr.tag_index()`
/// materialisation) or a `HeaderWalker` `BlobHeaderMeta` (which already
/// parses `index` up-front and holds raw `tagdata` bytes).
///
/// The index rule is `BlobFilter::wants_index`, the one the pipelined reader
/// and extract apply, so a node bbox prunes here exactly as it does there;
/// the tag rule follows it. A blob without indexdata reaches the tag rule
/// only.
///
/// Lives here rather than in `tags_filter` because the tag index is a
/// schedule-building concern: `tags_count` reaches the same blobs through
/// the streamed schedule walk ([`visit_schedule`]) and must apply the identical rule,
/// and two copies of "when may I skip this blob" is exactly how a filter starts
/// dropping matches on one path and not the other.
pub(crate) fn blob_filter_check(
    index: Option<&crate::blob_meta::BlobIndex>,
    tagdata: Option<&[u8]>,
    filter: Option<&crate::blob_meta::BlobFilter>,
) -> (bool, bool) {
    let Some(filter) = filter else {
        return (false, false);
    };
    if let Some(idx) = index
        && !filter.wants_index(idx)
    {
        return (true, false);
    }
    if filter.has_tag_filter()
        && let Some(bytes) = tagdata
        && let Some(tag_idx) = crate::blob_meta::TagIndex::deserialize(bytes)
        && !filter.wants_tag_index(&tag_idx)
    {
        return (true, true);
    }
    (false, false)
}

/// Build a classification schedule from a header-only scan, optionally
/// filtering by element type. Returns `(schedule, shared_file)` ready for
/// [`parallel_project_phase`].
///
/// Only OsmData blobs are included. When `kind_filter` is `Some`, only blobs
/// whose indexdata matches the given element type (plus blobs without
/// indexdata) are included. A file whose data blobs carry indexdata on some
/// and not others is refused, as every command-input walk refuses it
/// (`Frames::refuse_partial_index`); a wholly unindexed one is scheduled.
///
/// Walks headers via [`HeaderWalker`](crate::read::header_walker::HeaderWalker)
/// so blob bodies are not dragged into the page cache during the scan. The
/// [`InputFile`] handed back for `pread`-based body reads is the walker's own
/// file handle (opened with `posix_fadvise(RANDOM)`) and path, reused to
/// avoid a second `open` at scan end. A pinned `input` is opened from its
/// pin, so the walk and the workers read the file the run pinned.
///
/// Test-only: every production pass that reads a whole kind runs on the
/// walk's stream ([`stream_project_phase_unordered`] and its siblings), or
/// needs the claims beside the schedule.
#[cfg(test)]
pub(crate) fn build_classify_schedule<'a>(
    input: impl Into<InputSource<'a>>,
    kind_filter: Option<crate::ElementKind>,
    claims: KindClaims,
    host: &crate::host::Entered<'_>,
) -> Result<(Vec<ScheduledBlob>, InputFile)> {
    let (schedule, file, _skipped) = schedule_walk(input, kind_filter, None, claims, None, host)?;
    Ok((schedule, file))
}

/// [`build_classify_schedule`] under [`KindClaims::Refuse`], also returning
/// each entry's whole indexdata claim (kind, range, count), by schedule
/// position, `None` for an unindexed blob. For a phase that checks the range
/// and count of the blobs it decodes against their claims
/// ([`ClaimWalk`](crate::blob_meta::ClaimWalk)): [`ScheduledBlob`] carries
/// only the kind.
pub(crate) fn build_classify_schedule_with_claims<'a>(
    input: impl Into<InputSource<'a>>,
    kind_filter: Option<crate::ElementKind>,
    host: &crate::host::Entered<'_>,
) -> Result<(
    Vec<ScheduledBlob>,
    Vec<Option<crate::blob_meta::BlobIndex>>,
    InputFile,
)> {
    let mut indexes = Vec::new();
    let (schedule, file, _skipped) = schedule_walk(
        input,
        kind_filter,
        None,
        KindClaims::Refuse,
        Some(&mut indexes),
        host,
    )?;
    Ok((schedule, indexes, file))
}

/// Read the first frame of `input`, require it to be the OSMHeader, and
/// decode it. The decoded header is discarded: decoding is the admission
/// check (an unsupported required feature is refused there), and every
/// schedule user reads data blobs on the strength of it, some without any
/// other header read.
fn consume_leading_header(
    walker: &mut crate::read::header_walker::HeaderWalker,
    input: &std::path::Path,
) -> Result<()> {
    let first = walker
        .next_header()?
        .ok_or_else(|| crate::error::new_missing_header(input))?;
    if first.blob_type != crate::blob::BlobKind::OsmHeader {
        return Err(crate::error::new_missing_header(input));
    }
    let mut buf = crate::read::read_buf::ReadBuf::default();
    let data = walker
        .pread_data(first.data_offset, first.data_size, &mut buf)
        .map_err(|e| walker.locate_meta(&first, e))?;
    crate::blob::decode_blob_to_headerblock(data).map_err(|e| walker.locate_meta(&first, e))?;
    Ok(())
}

/// The one schedule walk. `indexes`, when given, receives each scheduled
/// entry's indexdata claim at the entry's position.
fn schedule_walk<'a>(
    input: impl Into<InputSource<'a>>,
    kind_filter: Option<crate::ElementKind>,
    blob_filter: Option<&crate::blob_meta::BlobFilter>,
    claims: KindClaims,
    mut indexes: Option<&mut Vec<Option<crate::blob_meta::BlobIndex>>>,
    host: &crate::host::Entered<'_>,
) -> Result<(Vec<ScheduledBlob>, InputFile, u64)> {
    let walker = open_schedule_walker(input.into(), false, host)?;
    let mut schedule = Vec::new();
    let (file, skipped) = visit_schedule(
        walker,
        kind_filter,
        blob_filter,
        false,
        false,
        claims,
        &crate::read::header_walker::Admission::opened(),
        |entry, index, _| {
            schedule.push(entry);
            if let Some(indexes) = indexes.as_deref_mut() {
                indexes.push(index);
            }
        },
        host,
    )?;
    Ok((schedule, file, skipped))
}

fn open_schedule_walker(
    source: InputSource<'_>,
    accept_partial: bool,
    host: &crate::host::Entered<'_>,
) -> Result<HeaderWalker> {
    let input = source.path();
    host.invocation.marker("SCHEDULE_SCANNER_OPEN_START");
    let mut walker = HeaderWalker::open(source, host)?;
    if accept_partial {
        walker = walker.accepting_partial_index();
    }
    // Consume the first blob, which must be the OSMHeader: an empty file or
    // one that opens with anything else is MissingHeader.
    // `HeaderWalker::next_header` enforces header position (an OSMHeader
    // anywhere after the first frame is a hard error) but does not require
    // the first frame to be one, so that is checked here; without it a file
    // that opens with an OSMData blob would have that blob dropped unread.
    // Subsequent non-OsmData blobs are filtered below.
    consume_leading_header(&mut walker, input)?;
    host.invocation.marker("SCHEDULE_SCANNER_OPEN_END");
    Ok(walker)
}

/// Walk `walker` to its end, handing `visit` each data entry the kind and
/// blob filters select (`true`), and under `visit_skipped` also each one
/// they skip (`false`), in file order. The filters, the unindexed note and
/// the tag-skip count are the same either way. Header helpers start once
/// `admission` opens.
#[allow(clippy::too_many_arguments)]
fn visit_schedule(
    mut walker: HeaderWalker,
    kind_filter: Option<crate::ElementKind>,
    blob_filter: Option<&crate::blob_meta::BlobFilter>,
    note_unindexed: bool,
    visit_skipped: bool,
    claims: KindClaims,
    admission: &crate::read::header_walker::Admission,
    mut visit: impl FnMut(ScheduledBlob, Option<crate::blob_meta::BlobIndex>, bool),
    host: &crate::host::Entered<'_>,
) -> Result<(InputFile, u64)> {
    host.invocation.marker("SCHEDULE_SCAN_LOOP_START");
    let mut scheduled = 0_usize;
    let mut blobs_skipped_by_tag: u64 = 0;
    walker.with_header_helpers_when(&host.invocation, admission, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
                continue;
            }
            // A tag-key-only blob filter prunes through tagdata, so missing
            // indexdata only matters to a kind filter or an index-backed blob
            // filter (same predicate as the pipelined reader's note).
            if note_unindexed
                || kind_filter.is_some()
                || blob_filter.is_some_and(crate::blob_meta::BlobFilter::uses_index)
            {
                walker.observe_filter_index(meta.index.as_ref());
            }
            let index = claims.visible(meta.index);
            let skip = if let Some(filter_kind) = kind_filter
                && let Some(idx) = &index
                && idx.kind != filter_kind
            {
                true
            } else {
                let (skip, tag_skip) = blob_filter_check(
                    index.as_ref(),
                    claims.visible(meta.tagdata.as_deref()),
                    blob_filter,
                );
                if skip && tag_skip {
                    blobs_skipped_by_tag += 1;
                }
                skip
            };
            if skip {
                if visit_skipped {
                    visit(ScheduledBlob::from_meta(&meta, claims)?, index, false);
                }
                continue;
            }
            // No payload-extent check here: `next_header` already refused a
            // body running past EOF, located at this blob's frame (see
            // `reference/truncation-handling.md`, shape 4). Every walker-built
            // schedule inherits that, so no builder repeats it.
            visit(ScheduledBlob::from_meta(&meta, claims)?, index, true);
            scheduled += 1;
        }
        Ok(())
    })?;
    host.invocation.marker("SCHEDULE_SCAN_LOOP_END");

    host.invocation.marker("SCHEDULE_SCANNER_DROP_START");
    let shared_file = walker.input();
    drop(walker);
    host.invocation.marker("SCHEDULE_SCANNER_DROP_END");

    host.invocation.counter("schedule_blobs", scheduled);
    host.invocation
        .counter("schedule_tagidx_skipped_blobs", blobs_skipped_by_tag);
    Ok((shared_file, blobs_skipped_by_tag))
}

/// What one header walk knows about a file's data blobs, by kind: the blobs
/// of each kind its indexdata claims, or, for a file without indexdata or a
/// walk under [`KindClaims::Ignored`], only the blobs in file order. A partially indexed file is refused by the walk
/// (`Frames::refuse_partial_index`), so no file is both; a file with no data
/// blob is `Indexed` with three empty schedules.
///
/// No kind is assumed for an unindexed blob: each caller says what it does
/// with blobs whose kind is unknown until they are decoded. The per-kind
/// commands read every such blob once in their first phase, observe the
/// kinds it holds (and, where a later phase selects by ID, their extents:
/// [`KindExtents`]), and route it to only those kinds' phases
/// ([`ObservedFile`]).
#[derive(Debug)]
pub(crate) enum KindSchedules {
    /// Every data blob carries indexdata; each schedule holds the blobs
    /// claiming its kind, in file order.
    Indexed {
        nodes: Vec<ScheduledBlob>,
        ways: Vec<ScheduledBlob>,
        relations: Vec<ScheduledBlob>,
    },
    /// The walk goes by no indexdata, since no data blob carries any or the
    /// claims are ignored: every data blob, in file order, claimless.
    Unindexed(Vec<ScheduledBlob>),
}

/// The signed ID extent of one blob's elements of one kind, `None` when it
/// holds none: the numeric minimum and maximum over every occurrence of the
/// kind (every version, visible or not, selected or not).
///
/// An extent is observed, never claimed: a phase that decoded the blob
/// tallied it, so a later phase that plans by it relies on nothing it has
/// not seen. It is kept apart from a blob's indexdata claim
/// ([`BlobIndex`](crate::blob_meta::BlobIndex)), which a run believes and
/// checks when it decodes; an observation never stands in for a claim's
/// exactness check, and never changes how the input's indexing is judged.
pub(crate) type Extent = Option<(i64, i64)>;

/// Widen `extent` to hold `id`.
#[inline]
pub(crate) fn widen(extent: &mut Extent, id: i64) {
    *extent = Some(match *extent {
        None => (id, id),
        Some((lo, hi)) => (lo.min(id), hi.max(id)),
    });
}

/// What a phase that decoded every blob of an unindexed file observed of
/// one blob: the [`Extent`] of each kind it holds. A blob may hold several
/// kinds (pbfhogg writes one kind per block, other writers need not), so
/// it is routed to every kind with an extent, and to none of a kind it
/// does not hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KindExtents {
    pub(crate) nodes: Extent,
    pub(crate) ways: Extent,
    pub(crate) relations: Extent,
}

impl KindExtents {
    /// The extent of `kind`.
    pub(crate) fn of(&self, kind: crate::ElementKind) -> Extent {
        match kind {
            crate::ElementKind::Node => self.nodes,
            crate::ElementKind::Way => self.ways,
            crate::ElementKind::Relation => self.relations,
        }
    }

    /// Widen `kind`'s extent to hold `id`.
    #[inline]
    pub(crate) fn widen(&mut self, kind: crate::ElementKind, id: i64) {
        widen(
            match kind {
                crate::ElementKind::Node => &mut self.nodes,
                crate::ElementKind::Way => &mut self.ways,
                crate::ElementKind::Relation => &mut self.relations,
            },
            id,
        );
    }
}

/// The way and relation extents a classify observed, before its node extent
/// is known: a node phase reduces its node IDs on its own column route and
/// completes the observation with [`Self::with_nodes`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LaterKinds {
    pub(crate) ways: Extent,
    pub(crate) relations: Extent,
}

impl LaterKinds {
    pub(crate) fn with_nodes(self, nodes: Extent) -> KindExtents {
        KindExtents {
            nodes,
            ways: self.ways,
            relations: self.relations,
        }
    }
}

/// What a phase can observe of a blob, at least which kinds it holds:
/// [`KindExtents`] where a later phase selects by ID range, the cheaper
/// [`ElementKindSet`](crate::ElementKindSet) where kind presence decides.
pub(crate) trait Holds: Copy {
    /// Whether the blob holds an element of `kind`.
    fn holds(&self, kind: crate::ElementKind) -> bool;
    /// Whether the blob holds no element at all.
    fn holds_nothing(&self) -> bool;
}

impl Holds for KindExtents {
    fn holds(&self, kind: crate::ElementKind) -> bool {
        self.of(kind).is_some()
    }
    fn holds_nothing(&self) -> bool {
        self.nodes.is_none() && self.ways.is_none() && self.relations.is_none()
    }
}

impl Holds for crate::ElementKindSet {
    fn holds(&self, kind: crate::ElementKind) -> bool {
        self.has(kind)
    }
    fn holds_nothing(&self) -> bool {
        self.is_empty()
    }
}

/// The slots of a phase that observes every entry of an unindexed file's
/// schedule (`E`, a schedule entry), one per entry, filled by the phase's
/// merge by schedule position as results arrive (in any order), then bound
/// to their entries once by [`Self::finish`]: no later phase pairs an entry
/// with its observation by position.
pub(crate) struct Observing<E, T> {
    entries: Vec<E>,
    seen: Vec<Option<T>>,
    /// The first misuse [`Self::install`] met, reported by [`Self::finish`]
    /// (a phase's merge cannot return an error).
    broken: Option<&'static str>,
}

impl<E: Copy, T: Holds> Observing<E, T> {
    pub(crate) fn new(entries: Vec<E>) -> Self {
        Self {
            seen: (0..entries.len()).map(|_| None).collect(),
            entries,
            broken: None,
        }
    }

    /// The entries the phase reads, in schedule order.
    pub(crate) fn entries(&self) -> &[E] {
        &self.entries
    }

    /// Record what the phase saw of the entry at schedule `position`. A
    /// position outside the schedule, or one reported twice, is a pbfhogg
    /// bug, which [`Self::finish`] reports.
    pub(crate) fn install(&mut self, position: usize, seen: T) {
        match self.seen.get_mut(position) {
            Some(slot @ None) => *slot = Some(seen),
            Some(Some(_)) => {
                self.broken
                    .get_or_insert("an observing phase reported one entry twice");
            }
            None => {
                self.broken
                    .get_or_insert("an observing phase reported an entry outside its schedule");
            }
        }
    }

    /// Each entry bound to what was seen of it, in schedule order; an
    /// internal error if the phase misreported or left an entry unobserved.
    pub(crate) fn finish(self) -> Result<ObservedFile<E, T>> {
        if let Some(broken) = self.broken {
            return Err(crate::error::Error::internal(broken));
        }
        self.entries
            .into_iter()
            .zip(self.seen)
            .map(|(entry, seen)| {
                seen.map(|seen| (entry, seen)).ok_or_else(|| {
                    crate::error::Error::internal("an observing phase skipped an entry")
                })
            })
            .collect::<Result<Vec<_>>>()
            .map(ObservedFile)
    }
}

/// An unindexed file's entries, each bound to what its first decoding
/// phase observed of it, in file order: what every later phase routes and
/// selects by.
#[derive(Debug)]
pub(crate) struct ObservedFile<E, T>(Vec<(E, T)>);

impl<E: Copy, T: Holds> ObservedFile<E, T> {
    /// Every entry with its observation, in file order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &(E, T)> {
        self.0.iter()
    }

    /// The entries holding `kind`, in file order, and with `and_empty`
    /// those that hold no element at all.
    pub(crate) fn holding(&self, kind: crate::ElementKind, and_empty: bool) -> Vec<E> {
        self.0
            .iter()
            .filter(|(_, seen)| seen.holds(kind) || (and_empty && seen.holds_nothing()))
            .map(|(entry, _)| *entry)
            .collect()
    }
}

/// Like [`build_classify_schedule`] but sorts every data blob by kind from a
/// single header pass. A cold header walk over a large file costs seconds;
/// callers that need all three kinds would otherwise pay that cost three
/// times.
///
/// An indexed file yields one schedule per claimed kind and an unindexed one
/// a single schedule of every blob ([`KindSchedules`]); a partially indexed
/// file is refused, as by every walk. Positions are local to each schedule
/// (each is a contiguous 0..n range for the pools).
///
/// The third return value is the highest `max_id` indexdata reports per kind,
/// indexed `[node, way, relation]`, or 0 for a kind whose blobs carry no
/// indexdata. It is a *sizing hint only* - indexdata is not verified anywhere,
/// so a consumer that allocates from it must still cope with an ID that
/// exceeds it (see `check_ids`, which reports such an ID rather than
/// panicking). It exists so allocations track the file instead of a hard-coded
/// ceiling that the passage of time invalidates.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn build_classify_schedules_split<'a>(
    input: impl Into<InputSource<'a>>,
    claims: KindClaims,
    host: &crate::host::Entered<'_>,
) -> Result<(KindSchedules, InputFile, [i64; 3])> {
    split_walk(input, claims, None, host)
}

/// Each indexed entry's whole indexdata claim, by kind and schedule
/// position, beside a [`KindSchedules::Indexed`]: `nodes[i]` is the claim of
/// the `i`th node-schedule entry. Empty for an unindexed file.
#[derive(Debug, Default)]
pub(crate) struct KindIndexes {
    pub(crate) nodes: Vec<crate::blob_meta::BlobIndex>,
    pub(crate) ways: Vec<crate::blob_meta::BlobIndex>,
    pub(crate) relations: Vec<crate::blob_meta::BlobIndex>,
}

/// [`build_classify_schedules_split`] under [`KindClaims::Refuse`], also
/// returning each indexed entry's whole claim (kind, range, count): for a
/// caller that selects blobs by their claimed ID range, or holds a decoded
/// blob to its exact claim ([`ClaimWalk`](crate::blob_meta::ClaimWalk)).
pub(crate) fn build_classify_schedules_split_with_claims<'a>(
    input: impl Into<InputSource<'a>>,
    host: &crate::host::Entered<'_>,
) -> Result<(KindSchedules, KindIndexes, InputFile)> {
    let mut indexes = KindIndexes::default();
    let (schedules, file, _) = split_walk(input, KindClaims::Refuse, Some(&mut indexes), host)?;
    Ok((schedules, indexes, file))
}

/// The one split walk; `indexes`, when given, receives each indexed entry's
/// claim at its position in its kind's schedule.
fn split_walk<'a>(
    input: impl Into<InputSource<'a>>,
    claims: KindClaims,
    indexes: Option<&mut KindIndexes>,
    host: &crate::host::Entered<'_>,
) -> Result<(KindSchedules, InputFile, [i64; 3])> {
    let source = input.into();
    let input = source.path();
    host.invocation.marker("SCHEDULE_SCANNER_OPEN_START");
    let mut walker = crate::read::header_walker::HeaderWalker::open(source, host)?;
    consume_leading_header(&mut walker, input)?;
    host.invocation.marker("SCHEDULE_SCANNER_OPEN_END");

    host.invocation.marker("SCHEDULE_SCAN_LOOP_START");
    let mut recorder = KindRecorder::new(true, indexes.is_some());
    walker.with_header_helpers(&host.invocation, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
                continue;
            }
            if meta.index.is_none() {
                walker.observe_filter_index(None);
            }
            let entry = ScheduledBlob::from_meta(&meta, claims)?;
            recorder.record(entry, claims.visible(meta.index.as_ref()));
        }
        Ok(())
    })?;
    host.invocation.marker("SCHEDULE_SCAN_LOOP_END");

    host.invocation.marker("SCHEDULE_SCANNER_DROP_START");
    let shared_file = walker.input();
    drop(walker);
    host.invocation.marker("SCHEDULE_SCANNER_DROP_END");

    let recorded = recorder.finish(&host.invocation)?;
    if let (Some(indexes), Some(recorded_indexes)) = (indexes, recorded.indexes) {
        *indexes = recorded_indexes;
    }
    Ok((recorded.schedules, shared_file, recorded.max_ids))
}

/// What a header walk records about the data blobs it visits, by the kind
/// each one's indexdata names: the one rule the completed split walk and
/// the streamed routes that keep a view of the whole file
/// ([`stream_node_phase`], `check --ids --full`) record by.
///
/// Routing reads the raw indexdata kind, not the entry's enforced claim
/// (under [`KindClaims::Unchecked`] an entry claims nothing even when its
/// header carries indexdata). Under [`KindClaims::Ignored`] the walk hands it
/// no indexdata, so it records every blob as unindexed.
pub(crate) struct KindRecorder {
    /// Whether node entries are kept, or only counted: a route whose node
    /// phase consumes them as they stream has no use for a second copy.
    keep_nodes: bool,
    nodes: Vec<ScheduledBlob>,
    node_count: usize,
    ways: Vec<ScheduledBlob>,
    relations: Vec<ScheduledBlob>,
    unindexed: Vec<ScheduledBlob>,
    max_ids: [i64; 3],
    indexes: Option<KindIndexes>,
}

/// A [`KindRecorder`]'s record once the walk has ended cleanly.
pub(crate) struct Recorded {
    /// The schedules; under `keep_nodes == false` the node schedule is empty
    /// and `node_count` says how many there were.
    pub(crate) schedules: KindSchedules,
    pub(crate) node_count: usize,
    /// The highest `max_id` indexdata reports per kind, `[node, way,
    /// relation]`, 0 for a kind without indexed blobs: a sizing hint only
    /// (see [`build_classify_schedules_split`]).
    pub(crate) max_ids: [i64; 3],
    pub(crate) indexes: Option<KindIndexes>,
}

impl KindRecorder {
    pub(crate) fn new(keep_nodes: bool, keep_indexes: bool) -> Self {
        Self {
            keep_nodes,
            nodes: Vec::new(),
            node_count: 0,
            ways: Vec::new(),
            relations: Vec::new(),
            unindexed: Vec::new(),
            max_ids: [0; 3],
            indexes: keep_indexes.then(KindIndexes::default),
        }
    }

    /// Record one data entry, in file order, with its raw indexdata.
    pub(crate) fn record(
        &mut self,
        entry: ScheduledBlob,
        index: Option<&crate::blob_meta::BlobIndex>,
    ) {
        let Some(index) = index else {
            self.unindexed.push(entry);
            return;
        };
        let slot = usize::from(index.kind.ordinal());
        self.max_ids[slot] = self.max_ids[slot].max(index.max_id);
        if let Some(indexes) = self.indexes.as_mut() {
            match index.kind {
                crate::ElementKind::Node => indexes.nodes.push(*index),
                crate::ElementKind::Way => indexes.ways.push(*index),
                crate::ElementKind::Relation => indexes.relations.push(*index),
            }
        }
        match index.kind {
            crate::ElementKind::Node => {
                self.node_count += 1;
                if self.keep_nodes {
                    self.nodes.push(entry);
                }
            }
            crate::ElementKind::Way => self.ways.push(entry),
            crate::ElementKind::Relation => self.relations.push(entry),
        }
    }

    /// The record, with the per-kind `schedule_*_blobs` counters. The walk
    /// refuses a partially indexed file, so a record holding both indexed
    /// and unindexed entries is an internal error.
    pub(crate) fn finish(self, invocation: &crate::host::Recorder) -> Result<Recorded> {
        invocation.counter("schedule_node_blobs", self.node_count);
        invocation.counter("schedule_way_blobs", self.ways.len());
        invocation.counter("schedule_relation_blobs", self.relations.len());
        invocation.counter("schedule_unindexed_blobs", self.unindexed.len());
        let schedules = if self.unindexed.is_empty() {
            KindSchedules::Indexed {
                nodes: self.nodes,
                ways: self.ways,
                relations: self.relations,
            }
        } else if self.node_count == 0 && self.ways.is_empty() && self.relations.is_empty() {
            KindSchedules::Unindexed(self.unindexed)
        } else {
            return Err(Error::internal(
                "schedule walk: a partially indexed file passed the walk's refusal",
            ));
        };
        Ok(Recorded {
            schedules,
            node_count: self.node_count,
            max_ids: self.max_ids,
            indexes: self.indexes,
        })
    }
}

/// Run a parallel classification phase: pread workers decompress and classify
/// blobs, sending compact results to a consumer that merges them into ID sets.
///
/// Workers pread each scheduled blob's compressed data, decompress, build a
/// `PrimitiveBlock`, run the `classify` closure, and send the result. The
/// consumer calls `merge(position, r)` for each result, forwarding the blob's
/// position in `schedule` so callers that care (e.g. `check_ids`, which
/// needs cross-blob monotonicity) can index by it. Callers that don't care
/// ignore it. A caller that needs results in schedule order uses
/// [`parallel_classify_phase_ordered`], whose window bounds what waits for a
/// slow blob; reordering here by hand bounds nothing.
///
/// `classify` is fallible: a failure of the work on one blob - the pread, the
/// decompression, the decode or the callback itself - is located with the
/// input, the blob ordinal and its frame offset (cold, only on the error
/// path) and ends the phase. A callback that read another file locates its
/// own error; that location is kept.
///
/// **Note:** `merge` is called in arbitrary worker-completion order, not blob
/// file order. Callers that need file-order processing must buffer by position.
/// Per-blob streaming classify: workers send `R` per blob, keep `S` for scratch.
///
/// Use for dense/hot paths (node classify, way classify) where per-worker
/// accumulation would be unbounded at planet scale. Each per-blob `R` is
/// bounded by the contents of one input blob. `S` persists across blobs for
/// scratch reuse (DenseNodeColumns, decompress buffers, etc.).
///
/// For sparse paths that want per-worker accumulation, use
/// [`parallel_project_accumulate`].
#[cfg(test)]
pub(crate) fn parallel_classify_phase<S: Send, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    classify: impl Fn(&crate::PrimitiveBlock, &mut S) -> Result<R> + Send + Sync,
    mut merge: impl FnMut(usize, R),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    parallel_classify_phase_abortable(
        input,
        schedule,
        threads,
        worker_init,
        classify,
        |seq, r| {
            merge(seq, r);
            std::ops::ControlFlow::Continue(())
        },
        host,
    )
}

/// Unordered per-blob classification through a projection. `project`
/// receives the decompressed [`BlockBuffer`](crate::read::block::BlockBuffer)
/// and chooses the validation its projection needs. It may build a block
/// from fully validated bytes where it needs one.
/// `project` also gets the blob's schedule position, for a caller that
/// treats some blobs differently (multi-extract's passthrough candidates).
/// Errors are located at the blob as in [`parallel_classify_phase_abortable`].
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn parallel_project_phase<S: Send, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    project: impl Fn(usize, crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Send + Sync,
    mut merge: impl FnMut(usize, R),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    run_unordered_decoded(
        input,
        schedule,
        threads,
        worker_init,
        project,
        |seq, r| {
            merge(seq, r);
            std::ops::ControlFlow::Continue(())
        },
        host,
    )
}

/// Project blobs from a streaming header walk and merge the bounded
/// per-blob results in completion order. The caller keeps merged effects
/// private until the full framing walk and the worker pool both succeed.
pub(crate) fn stream_project_phase_unordered<S: Send, R: Send>(
    source: InputSource<'_>,
    filter: StreamFilter<'_>,
    worker_init: impl Fn() -> S + Send + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Send + Sync,
    mut merge: impl FnMut(R),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    with_schedule_stream(
        source,
        filter,
        StreamIndex::RefusePartial(KindClaims::Refuse),
        host,
        publish_selected,
        |input, _, rx| {
            host.invocation.check()?;
            let ready = rx.admission();
            run_unordered_per_blob_from(
                input,
                rx.into_iter().flatten().enumerate(),
                |job| job,
                None,
                || DecodeLocal::new(&worker_init, &host.invocation),
                |local, _, entry, raw| local.project(entry, raw, &project),
                |_, result| {
                    merge(result);
                    std::ops::ControlFlow::Continue(())
                },
                host,
                &host.invocation.metrics().unordered,
                Some(ready),
            )
        },
    )?
    .work
}

crate::counters::counter_set! {
    /// Blocking time in this module's two unordered pools,
    /// [`run_unordered_per_blob`] (behind [`parallel_project_phase`],
    /// [`parallel_classify_phase_abortable`] and [`parallel_scan_blobs_raw`])
    /// and [`run_accumulate_decoded`] (behind [`parallel_project_accumulate`]
    /// and [`stream_project_accumulate`]), for `brokkr sidecar --stalls`.
    /// The ordered phase runs on `crate::ordered_pool`, which records into
    /// that engine's own set (`ordered_pool_*_wait_ns`) instead.
    ///
    /// Every field is a `*_wait_ns` stall counter recorded through the gated
    /// operations in `crate::counters`: an operation that does not block costs
    /// only its `try_*` attempt, and one that blocks adds its wait once. Sums
    /// across threads, so a total can exceed wall time.
    ///
    /// One set for every caller, not one per command or phase: the pools are
    /// the same mechanism whoever runs them, and the question these answer
    /// (does the shared-receiver fan-out, the result channel or the consumer
    /// stall) is a question about the mechanism. Per-caller names would need a
    /// name threaded through every call site and would split one stall
    /// category per phase. One set per invocation
    /// (`crate::counters::InvocationMetrics`). Phase attribution comes instead
    /// from when the set is emitted: the invocation's totals so far, at the
    /// end of every run (success or failure), so each emission lands inside
    /// the caller's own phase markers, where it has them, and the step from
    /// the previous emission is that run's share.
    /// Every counter only grows, so the last emission is the invocation's
    /// total and the maximum per name, which `--stalls` reads, is that total;
    /// the read pipeline's `PipelineMetrics` set is emitted the same way.
    pub(crate) struct UnorderedPoolMetrics {
        /// The dispatcher blocked on a full descriptor channel: every worker
        /// busy and the channel's queue of schedule positions full. Expected
        /// on any decode-bound phase (one thread parked, by design); it is
        /// the read pipeline's `pipeline_raw_send_wait_ns` analogue.
        dispatch_send_wait_ns => "classify_unordered_dispatch_send_wait_ns",
        /// A worker blocked acquiring the mutex over the shared descriptor
        /// receiver, queued behind a peer that holds it. The holder keeps the
        /// lock across its receive, so this is the fan-out's queueing. Read
        /// it against `classify_unordered_desc_recv_wait_ns`, but never by
        /// subtraction: a holder's receive wait of t with n peers queued adds
        /// up to n x t here, so even a small receive wait can account for much
        /// of this. Only the slow path is timed (a failed `try_lock`);
        /// uncontended acquisitions record nothing.
        desc_lock_wait_ns => "classify_unordered_desc_lock_wait_ns",
        /// A worker holding the descriptor receiver blocked on an empty
        /// channel: the dispatcher (and its `WILLNEED` advice) behind the
        /// workers.
        desc_recv_wait_ns => "classify_unordered_desc_recv_wait_ns",
        /// A per-blob worker blocked sending its result on a full result
        /// channel: the consumer's merge behind the workers. The accumulate
        /// pool records none: its result channel holds one slot per worker
        /// and each worker sends at most once, so that send never blocks.
        result_send_wait_ns => "classify_unordered_result_send_wait_ns",
        /// The per-blob pool's consumer blocked on an empty result channel:
        /// the calling thread idle for want of a decoded blob to merge
        /// (workers, or the dispatcher feeding them, behind the merge). The
        /// accumulate pool records none: its consumer has nothing to merge
        /// until workers finish their whole share, so its wait is the scan
        /// itself rather than a stall.
        result_recv_wait_ns => "classify_unordered_result_recv_wait_ns",
        /// Test builds only, never emitted: how often the dispatcher, and the
        /// per-blob pool's consumer, entered the blocking slow path, so a
        /// test can hold its work until a block has provably begun.
        dispatch_send_blocks,
        result_recv_blocks,
    }
    extra {
        /// Rung after each tally (test builds; zero-sized elsewhere).
        blocked: crate::counters::TestBell = crate::counters::TestBell::new(),
    }
}

/// Counts one entry into a blocking slow path and rings `bell`, in test
/// builds only: other builds pass an empty observer, so the pools'
/// instructions do not change.
#[inline]
fn tally_block(_blocks: &std::sync::atomic::AtomicU64, _bell: &crate::counters::TestBell) {
    #[cfg(test)]
    {
        _blocks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        _bell.ring();
    }
}

/// A worker's next job from the shared descriptor receiver, or
/// `None` once the dispatcher has finished (or gone). The guard covers only
/// the receive; the blob's work, the caller's callbacks and any send run
/// after it is released. The mutex guards no application state that recovery
/// could expose half updated, so a poisoned guard lets the remaining workers
/// go on; a worker's panic still propagates when the scope joins.
///
/// One lock per blob is not a measured cost: stored planet extract and
/// tags-filter cells on bygg (through `141bb4c4`) record well under half a
/// second of descriptor lock wait per invocation, summed over every worker,
/// on walls above 50 s (reference/performance/classify.md, "Mutex<Receiver>
/// blob dispatch is not a bottleneck"). A batch drain or an atomic claim
/// needs a measurement showing this lock binding first; an atomic claim
/// would also have to re-home the dispatcher's advancing `WILLNEED` cursor.
fn next_descriptor<D>(
    rx: &std::sync::Mutex<std::sync::mpsc::Receiver<D>>,
    metrics: &UnorderedPoolMetrics,
) -> Option<D> {
    let guard = crate::counters::lock_recording_wait(rx, &metrics.desc_lock_wait_ns);
    crate::counters::recv_recording_wait(&guard, &metrics.desc_recv_wait_ns).ok()
}

/// The consumer's cancellation checkpoint for the pread pools: before each
/// wait for a result, after each arrival and after normal closure, with the
/// receive gated through `crate::counters::recv_recording_wait` (a wait on
/// an empty channel added to `wait_ns`). Returning the error from the
/// consumer is the pools' existing early exit: the result receiver drops,
/// the workers' sends fail, and the dispatcher's send fails once the last
/// worker has gone.
fn recv_checked_recording_wait<T>(
    rx: &std::sync::mpsc::Receiver<T>,
    cancel: &crate::host::Recorder,
    wait_ns: &std::sync::atomic::AtomicU64,
    blocks: (&std::sync::atomic::AtomicU64, &crate::counters::TestBell),
) -> Result<Option<T>> {
    cancel.check()?;
    let received = crate::counters::recv_recording_wait_observing(
        rx,
        wait_ns,
        || tally_block(blocks.0, blocks.1),
        |watch| watch.elapsed_ns(),
    );
    cancel.check()?;
    Ok(received.ok())
}

/// Unordered per-blob classification through a fully validated block.
///
/// The merge runs on the calling thread and cannot return a `Result`, so
/// callers that write output from it capture the first write error in a local
/// and check it once the phase returns. Capturing alone does not *stop*
/// anything: the schedule still ran to completion, so a planet-scale run whose
/// very first write failed paid the entire decode before surfacing the error.
/// Returning `Break` drops the result receiver, which fails the workers' sends
/// and then the dispatcher's, unwinding the scan promptly.
///
/// Aborting is not cancellation: blobs already in flight still finish, and the
/// caller remains responsible for reporting why it stopped.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn parallel_classify_phase_abortable<S: Send, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    classify: impl Fn(&crate::PrimitiveBlock, &mut S) -> Result<R> + Send + Sync,
    merge: impl FnMut(usize, R) -> std::ops::ControlFlow<()>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    run_unordered_decoded(
        input,
        schedule,
        threads,
        worker_init,
        |_position, buffer, state| classify(&buffer.block()?, state),
        merge,
        host,
    )
}

/// The unordered pool's decoding worker, shared by the block and the
/// projection phases: each blob decompressed into the worker's pooled
/// buffer and handed to `work` as a [`BlockBuffer`](crate::read::block::BlockBuffer)
/// carrying the entry's claim.
fn run_unordered_decoded<S: Send, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    work: impl Fn(usize, crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Send + Sync,
    merge: impl FnMut(usize, R) -> std::ops::ControlFlow<()>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    run_unordered_per_blob(
        input,
        schedule,
        threads,
        || DecodeLocal::new(&worker_init, &host.invocation),
        |local, position, raw| {
            local.project(&schedule[position], raw, |buffer, state| {
                work(position, buffer, state)
            })
        },
        merge,
        host,
        &host.invocation.metrics().unordered,
    )
}

/// One unordered per-blob worker's block-decode state: its decompress pool
/// and block-parse scratch, beside the caller's state.
struct DecodeLocal<S> {
    pool: std::sync::Arc<crate::blob::DecompressPool>,
    parse: crate::read::parse_scratch::ParseScratch,
    state: S,
}

impl<S> DecodeLocal<S> {
    fn new(worker_init: impl FnOnce() -> S, invocation: &crate::host::Recorder) -> Self {
        Self {
            pool: crate::blob::DecompressPool::new(invocation),
            parse: crate::read::parse_scratch::ParseScratch::default(),
            state: worker_init(),
        }
    }

    fn project<R>(
        &mut self,
        entry: &ScheduledBlob,
        raw: &[u8],
        project: impl FnOnce(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R>,
    ) -> Result<R> {
        let mut buf = crate::blob::pool_get(Some(&self.pool), 0);
        crate::blob::decompress_blob_raw_into(raw, &mut buf)?;
        let state = &mut self.state;
        entry.buffer(buf, &self.pool, &mut self.parse, |buffer| {
            project(buffer, state)
        })
    }
}

/// The unordered per-blob pool behind [`parallel_classify_phase_abortable`]
/// and [`parallel_scan_blobs_raw`]: one dispatcher thread feeds schedule
/// positions through a bounded channel to `threads` workers, each of which
/// preads the blob's payload, runs `work` on it with its own local state and
/// sends one located result per blob through a second bounded channel; the
/// calling thread merges results in completion order.
///
/// `local` runs on each worker's own thread. The dispatcher, not the
/// workers, advances the sliding `WILLNEED` advice, so the advice stays
/// coupled to dispatch through the descriptor channel's bound. A merge
/// returning `Break` drops the result receiver, which fails the workers'
/// sends and then the dispatcher's. The ordered pools moved to
/// `crate::ordered_pool`; this one keeps its dispatcher because that is
/// where the advice lives, and no dispatch cost has been shown to recover.
/// For extract simple's node and way classify, removing the advice
/// measured neutral on planet and europe (bygg, 2026-11-08, at `e91e5f11`,
/// reference/performance/classify.md): it is kept, not proven to pay there. That
/// reading predates the advice being issued in calls the kernel honours
/// whole; with them, planet `check --refs` ran 15 % faster (2026-11-09,
/// "Classify WILLNEED in honoured calls").
///
/// Its four blocking points (dispatcher send, descriptor lock and receive,
/// result send, consumer receive) record into `metrics`, which is emitted
/// once the run's threads have joined; production callers pass the
/// invocation's set, a test its own.
#[expect(
    clippy::too_many_arguments,
    reason = "a private driver: the wrappers' parameters plus the counter set a test substitutes"
)]
fn run_unordered_per_blob<L, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    local: impl Fn() -> L + Sync,
    work: impl Fn(&mut L, usize, &[u8]) -> Result<R> + Sync,
    merge: impl FnMut(usize, R) -> std::ops::ControlFlow<()>,
    host: &crate::host::Entered<'_>,
    metrics: &UnorderedPoolMetrics,
) -> Result<()> {
    let mut willneed = WillneedPrefetch::new(schedule, &host.invocation);
    host.invocation.check()?;
    if schedule.is_empty() {
        return Ok(());
    }
    let positions = schedule.iter().enumerate().map(move |(position, entry)| {
        willneed.before_dispatch(input.file(), entry);
        position
    });
    run_unordered_per_blob_from(
        input,
        positions,
        |position| (position, schedule[position]),
        threads,
        local,
        |local, position, _, raw| work(local, position, raw),
        merge,
        host,
        metrics,
        None,
    )
}

/// Drive the same per-blob pool from materialized positions or descriptors.
#[allow(clippy::too_many_arguments)]
fn run_unordered_per_blob_from<L, R: Send, D: Send>(
    input: &InputFile,
    descriptors: impl Iterator<Item = D> + Send,
    scheduled: impl Fn(D) -> (usize, ScheduledBlob) + Sync,
    threads: Option<usize>,
    local: impl Fn() -> L + Sync,
    work: impl Fn(&mut L, usize, &ScheduledBlob, &[u8]) -> Result<R> + Sync,
    mut merge: impl FnMut(usize, R) -> std::ops::ControlFlow<()>,
    host: &crate::host::Entered<'_>,
    metrics: &UnorderedPoolMetrics,
    ready: Option<&crate::read::header_walker::Admission>,
) -> Result<()> {
    let decode_threads = resolve_thread_count(threads, &*host.resources);

    let (desc_tx, desc_rx) = std::sync::mpsc::sync_channel(POOL_DESCRIPTOR_CHANNEL_DEPTH);
    let desc_rx = std::sync::Arc::new(std::sync::Mutex::new(desc_rx));
    let (result_tx, result_rx) = std::sync::mpsc::sync_channel::<(usize, crate::error::Result<R>)>(
        POOL_RESULT_CHANNEL_DEPTH,
    );
    let shared_file = input.file();
    let bodies = ready.and_then(crate::read::header_walker::Admission::bodies);

    // Declared before the scope, so it emits after the scope has joined the
    // workers, on a return or an unwind alike.
    let _emit = EmitOnDrop(metrics, &host.invocation);
    crate::threads::scope(&host.invocation, |scope| -> Result<()> {
        // A refused spawn returns at once: this closure owns `desc_tx`,
        // `desc_rx` and `result_rx`, so the return drops them, born workers'
        // receives and sends fail, and the join finds every thread leaving.
        // The workers start first and the dispatcher last, whose first act
        // opens `ready`, a streamed walk's helper admission: every thread of
        // the pool exists by then.
        for worker in 0..decode_threads {
            let rx = std::sync::Arc::clone(&desc_rx);
            let tx = result_tx.clone();
            let file = std::sync::Arc::clone(shared_file);
            let work_ref = &work;
            let local_ref = &local;
            let scheduled = &scheduled;
            let spawned = scope.spawn(move || {
                let mut read_buf = crate::read::read_buf::ReadBuf::default();
                let mut state = local_ref();

                while let Some(descriptor) = next_descriptor(&rx, metrics) {
                    let (position, entry) = scheduled(descriptor);

                    let r: crate::error::Result<R> = (|| {
                        let raw =
                            read_body(&mut read_buf, &file, &entry, bodies, &host.invocation)?;
                        work_ref(&mut state, position, &entry, raw)
                    })()
                    .map_err(|e| input.locate_blob(&entry, e));
                    read_buf.release_outlier(&host.invocation);
                    if crate::counters::send_recording_wait(
                        &tx,
                        (position, r),
                        &metrics.result_send_wait_ns,
                    )
                    .is_err()
                    {
                        break;
                    }
                }
            });
            if let Err(e) = spawned {
                return Err(
                    crate::error::Error::from(e).context(format!("spawn classify worker {worker}"))
                );
            }
        }
        #[cfg(pbfhogg_test_hooks)]
        host.invocation.faults().on_pool_started(scope.mark());
        scope
            .spawn(move || {
                if let Some(ready) = ready {
                    ready.open(&host.invocation);
                }
                for descriptor in descriptors {
                    if crate::counters::send_recording_wait_observing(
                        &desc_tx,
                        descriptor,
                        &metrics.dispatch_send_wait_ns,
                        || tally_block(&metrics.dispatch_send_blocks, &metrics.blocked),
                        |watch| watch.elapsed_ns(),
                    )
                    .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|e| crate::error::Error::from(e).context("spawn classify dispatcher"))?;
        // Optional, so after every required thread: a local of this closure,
        // so any return or unwind ends the advice before the scope joins.
        let _bodies = bodies.map(|bodies| bodies.start(scope, &host.invocation));
        drop(desc_rx);
        drop(result_tx);

        // Moved into this closure so every return drops it before the scope
        // joins the workers (a borrow would keep it alive past the join and
        // leave a worker parked in `send`).
        let result_rx = result_rx;
        while let Some((seq, result)) = recv_checked_recording_wait(
            &result_rx,
            &host.invocation,
            &metrics.result_recv_wait_ns,
            (&metrics.result_recv_blocks, &metrics.blocked),
        )? {
            if merge(seq, result?).is_break() {
                // Dropping the receiver - it falls out of scope when this
                // closure returns, before the scope joins - fails the workers'
                // `tx.send`, breaking their loops, which in turn fails the
                // dispatcher's `desc_tx.send`.
                break;
            }
        }
        Ok(())
    })
}

/// Emits an unordered metrics set when dropped: after a run's scope has
/// joined its threads, whether the run returned or unwound.
struct EmitOnDrop<'a>(&'a UnorderedPoolMetrics, &'a crate::host::Recorder);

impl Drop for EmitOnDrop<'_> {
    fn drop(&mut self) {
        self.0.emit_all(self.1);
    }
}

/// One ordered-classify worker's thread-local state: its read buffer,
/// decompress pool and block-parse scratch, beside the caller's state.
struct ClassifyLocal<S> {
    read_buf: crate::read::read_buf::ReadBuf,
    pool: std::sync::Arc<crate::blob::DecompressPool>,
    parse: crate::read::parse_scratch::ParseScratch,
    state: S,
}

/// The calling thread's side of [`parallel_classify_phase_ordered`]: the
/// caller's consumer, and the window's edge (the furthest position a worker may
/// be admitted to next), handed to the [`advise_behind`] thread that issues
/// the sliding `WILLNEED` advice.
///
/// The advice used to run here, after each credit. Where this thread is
/// idle that costs nothing: planet `cat --clean` (bygg) spends about 15 s
/// of its 141 s wall in the syscall with the consumer waiting on results
/// 90 % of the time, and moving the call before or after the credit made no
/// difference (`reference/performance/classify.md`, "Read-ahead advice after the
/// credit", "Classify WILLNEED in honoured calls"). Where the merge binds it
/// is a third of the bottleneck: geocode Phase 2a on planet waited on
/// results 0.75 s of 21.7 s and spent 7.2 s of it in the syscall (sidecar
/// `4dc30ff2`). A worker-side cursor would put the syscall and a shared lock
/// on threads 80 % busy there, so the advice has its own thread.
struct ClassifyConsumer<'a, C> {
    inner: C,
    advisor: Option<AdvisorLink<'a>>,
}

/// The consumer's end of an [`advise_behind`] thread.
struct AdvisorLink<'a> {
    shared: &'a AdvisorShared,
    thread: std::thread::Thread,
    /// The last edge handed over, so a repeated edge (clamped at the end of
    /// the schedule) does not wake the advisor.
    last: usize,
}

/// State the consumer and the advisor thread share.
struct AdvisorShared {
    /// The latest window edge. One writer, the consumer, and nothing else is
    /// published through it, so `Relaxed` suffices.
    edge: std::sync::atomic::AtomicUsize,
    /// Set (with an unpark) once the run has ended, however it ended.
    done: std::sync::atomic::AtomicBool,
}

/// Ends the advisor on every exit from the run, unwinding included. Lives
/// inside the scope, so it drops before the scope joins the advisor, which
/// would otherwise stay parked and hang the join.
struct StopAdvisor<'a> {
    shared: &'a AdvisorShared,
    thread: std::thread::Thread,
}

impl Drop for StopAdvisor<'_> {
    fn drop(&mut self) {
        self.shared
            .done
            .store(true, std::sync::atomic::Ordering::Release);
        self.thread.unpark();
    }
}

/// The advisor thread: advise up to the latest edge, park when caught up.
/// Skipping intermediate edges advises the same bytes, as the advice is
/// cumulative through a file-ordered schedule. Its `WillneedPrefetch` drops
/// here, emitting `fadvise_willneed_wait_ns` before the scope joins.
fn advise_behind(
    shared: &AdvisorShared,
    mut willneed: WillneedPrefetch,
    schedule: &[ScheduledBlob],
    file: &std::sync::Arc<std::fs::File>,
    mut served: usize,
) {
    use std::sync::atomic::Ordering;
    let stopped = || shared.done.load(Ordering::Acquire);
    // loop-ends: parks when caught up; on_advance and StopAdvisor::drop
    // store, then unpark, and a retained unpark token means no lost wake
    while !stopped() {
        let edge = shared.edge.load(Ordering::Relaxed);
        if edge > served {
            if let Some(entry) = edge.checked_sub(1).and_then(|last| schedule.get(last)) {
                willneed.advise_until(file, entry, Some(&stopped));
            }
            served = edge;
        } else {
            // An unpark since the last park returns at once, so an edge
            // stored between the load and here is not missed.
            std::thread::park();
        }
    }
}

impl<R, C: crate::ordered_pool::OrderedConsumer<R>> crate::ordered_pool::OrderedConsumer<R>
    for ClassifyConsumer<'_, C>
{
    fn before_item(&mut self, position: usize) -> crate::Result<()> {
        self.inner.before_item(position)
    }

    fn consume(&mut self, position: usize, item: R) -> crate::Result<()> {
        self.inner.consume(position, item)
    }

    fn abandon(&mut self, error: &crate::error::Error) {
        self.inner.abandon(error);
    }

    fn on_advance(&mut self, edge: usize) {
        self.inner.on_advance(edge);
        if let Some(link) = &mut self.advisor
            && edge > link.last
        {
            link.last = edge;
            link.shared
                .edge
                .store(edge, std::sync::atomic::Ordering::Relaxed);
            link.thread.unpark();
        }
    }
}

/// Per-blob classification whose `merge` runs in schedule order, with
/// memory bounded by `window`, on the crate's ordered pool
/// (`crate::ordered_pool`).
///
/// Results still complete in worker order, and ordering alone would not bound
/// them - one slow blob at the head lets workers race arbitrarily far ahead -
/// so a worker may only start schedule position `k` once `k < merged +
/// window`. At most `window` results are therefore alive between classify
/// and the end of their merge. Workers stall in two places: sending into the
/// pool's result channel when the merge is behind (the channel is shallower
/// than a wide window), and at the window when the head blob is a full
/// window behind the fastest one. `None` takes the pool's default window for
/// the thread count.
///
/// The workers persist (with their `S` state, scratch and decompress pools)
/// across the whole schedule, and merge overlaps classification; a batch
/// barrier would idle every worker on the slowest blob of each batch and
/// serialize the merge behind the workers, which matters on merge-heavy
/// phases. `worker_init` runs on each worker's own thread, so `S` need not be
/// `Send`.
///
/// `merge` receives each entry's position in `schedule`, in order, and may
/// fail: its error ends the run at once. Failures surface in schedule order
/// (the lowest failing position's classify error, or the merge's own at its
/// position). A classify error is located at the input blob. The merge's
/// error is returned as the callback made it. The sliding
/// `WILLNEED` advice tracks the window's edge on a thread of its own (see
/// [`ClassifyConsumer`]): the first window before any worker starts, every
/// later edge asynchronously, normally well ahead of the claims it covers
/// since the advice reaches a byte window past the edge.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn parallel_classify_phase_ordered<S, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    window: Option<std::num::NonZeroUsize>,
    worker_init: impl Fn() -> S + Sync,
    classify: impl Fn(&crate::PrimitiveBlock, &mut S) -> Result<R> + Sync,
    merge: impl FnMut(usize, R) -> Result<()>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    parallel_project_phase_ordered(
        input,
        schedule,
        threads,
        window,
        worker_init,
        |buffer, state| classify(&buffer.block()?, state),
        merge,
        host,
    )
}

/// [`parallel_classify_phase_ordered`] for a caller that reads each blob
/// through a projection. As in [`parallel_project_phase`], `project` receives
/// the decompressed [`BlockBuffer`](crate::read::block::BlockBuffer). The projection
/// chooses full validation or a selective read and builds a
/// `PrimitiveBlock` only where it needs one.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn parallel_project_phase_ordered<S, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    window: Option<std::num::NonZeroUsize>,
    worker_init: impl Fn() -> S + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Sync,
    merge: impl FnMut(usize, R) -> Result<()>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    parallel_consume_phase_ordered(
        input,
        schedule,
        threads,
        window,
        worker_init,
        project,
        crate::ordered_pool::ConsumeFn(merge),
        host,
    )
}

/// [`parallel_project_phase_ordered`] for a caller with output of its own to
/// place between the results
/// ([`before_item`](crate::ordered_pool::OrderedConsumer::before_item)).
#[allow(clippy::too_many_arguments)]
pub(crate) fn parallel_consume_phase_ordered<S, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    window: Option<std::num::NonZeroUsize>,
    worker_init: impl Fn() -> S + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Sync,
    consumer: impl crate::ordered_pool::OrderedConsumer<R>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let decode_threads = resolve_thread_count(threads, &*host.resources);
    let window = window.unwrap_or_else(|| crate::ordered_pool::default_window(decode_threads));
    let file = input.file();
    if schedule.is_empty() {
        // Nothing to advise; the pool returns at once.
        return run_project_ordered(
            input,
            schedule,
            decode_threads,
            window,
            worker_init,
            project,
            ClassifyConsumer {
                inner: consumer,
                advisor: None,
            },
            host,
        );
    }
    host.invocation.check()?;
    // The first window is advised here, before any worker starts, as it
    // always was; the advisor thread takes every later edge.
    let mut willneed = WillneedPrefetch::new(schedule, &host.invocation);
    let first_edge = window.get().min(schedule.len());
    if let Some(entry) = first_edge
        .checked_sub(1)
        .and_then(|last| schedule.get(last))
    {
        willneed.before_dispatch(file, entry);
    }
    let shared = AdvisorShared {
        edge: std::sync::atomic::AtomicUsize::new(first_edge),
        done: std::sync::atomic::AtomicBool::new(false),
    };
    crate::threads::scope(&host.invocation, |scope| {
        let shared = &shared;
        // The scope's first thread: a refusal leaves nothing born.
        let advisor = scope
            .spawn(move || advise_behind(shared, willneed, schedule, file, first_edge))
            .map_err(|e| crate::error::Error::from(e).context("spawn classify advice worker"))?;
        let thread = advisor.thread().clone();
        let _stop = StopAdvisor {
            shared,
            thread: thread.clone(),
        };
        let consumer = ClassifyConsumer {
            inner: consumer,
            advisor: Some(AdvisorLink {
                shared,
                thread,
                last: first_edge,
            }),
        };
        run_project_ordered(
            input,
            schedule,
            decode_threads,
            window,
            worker_init,
            project,
            consumer,
            host,
        )
    })
}

/// Indexdata policy of a dense schedule.
#[derive(Clone, Copy)]
pub(crate) enum StreamIndex {
    RefusePartial(KindClaims),
    /// Cat repairs partially indexed inputs and rebuilds their kind claims.
    AcceptPartial,
}

/// Project every selected data blob as the header walk discovers it. For a
/// pass that needs neither the final schedule size nor another view of its
/// entries. `merge` must stage its effects until this returns successfully:
/// the full walk still takes precedence over payload and merge refusals
/// (a defect in pbfhogg excepted),
/// which are themselves delivered in source order. Returns how many blobs
/// the walk skipped by tag index.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_project_phase_ordered<S, R: Send>(
    source: InputSource<'_>,
    filter: StreamFilter<'_>,
    index: StreamIndex,
    threads: Option<usize>,
    window: Option<std::num::NonZeroUsize>,
    worker_init: impl Fn() -> S + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Sync,
    merge: impl FnMut(&InputFile, &ScheduledBlob, R) -> Result<()>,
    host: &crate::host::Entered<'_>,
) -> Result<u64> {
    stream_project_phase_ordered_routed(
        source,
        filter,
        index,
        threads,
        window,
        publish_all,
        worker_init,
        project,
        merge,
        host,
    )
    .map(|(skipped, _)| skipped)
}

/// [`stream_project_phase_ordered`] with a `route` that sees every entry
/// the filter selects, in file order on the walk's thread, with its
/// indexdata claim, and says whether to publish it: for a pass that keeps
/// a fact about every blob (`check --ids`' type order covers kinds it does
/// not read) while reading only some. Returns the tag-skip count and the
/// walk's file, for a pass after it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_project_phase_ordered_routed<S, R: Send>(
    source: InputSource<'_>,
    filter: StreamFilter<'_>,
    index: StreamIndex,
    threads: Option<usize>,
    window: Option<std::num::NonZeroUsize>,
    mut route: impl FnMut(&ScheduledBlob, Option<&crate::blob_meta::BlobIndex>) -> bool + Send,
    worker_init: impl Fn() -> S + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Sync,
    merge: impl FnMut(&InputFile, &ScheduledBlob, R) -> Result<()>,
    host: &crate::host::Entered<'_>,
) -> Result<(u64, InputFile)> {
    let route = move |entry: &ScheduledBlob, index: Option<&crate::blob_meta::BlobIndex>, _| {
        route(entry, index)
    };
    let streamed = with_schedule_stream(source, filter, index, host, route, |input, _, rx| {
        let ready = rx.admission();
        run_stream_ordered(
            input,
            &mut rx.into_iter().flatten(),
            threads,
            window,
            worker_init,
            project,
            merge,
            host,
            Some(ready),
        )
        .map(|()| input.clone())
    })?;
    let file = streamed.work?;
    Ok((streamed.tag_skipped, file))
}

/// The ordered pool over a stream of entries, merging each result in the
/// stream's order.
///
/// Every task here ends in one result and emits no items, so the streamed
/// pool's window is also its bound on finished results waiting for `merge`.
/// Without a caller window it is therefore
/// [`crate::ordered_pool::single_terminal_window`], the counted pool's
/// ordinary run-ahead, not the deeper `default_window`.
///
/// The workers start before the first entry is pulled; `ready`, a streamed
/// walk's helper admission, opens once they all exist.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_stream_ordered<S, R: Send>(
    input: &InputFile,
    entries: &mut dyn Iterator<Item = ScheduledBlob>,
    threads: Option<usize>,
    window: Option<std::num::NonZeroUsize>,
    worker_init: impl Fn() -> S + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Sync,
    merge: impl FnMut(&InputFile, &ScheduledBlob, R) -> Result<()>,
    host: &crate::host::Entered<'_>,
    ready: Option<&crate::read::header_walker::Admission>,
) -> Result<()> {
    let workers = resolve_thread_count(threads, &*host.resources);
    let mut consumer = ScheduleConsumer { input, merge };
    let bodies = ready.and_then(crate::read::header_walker::Admission::bodies);
    crate::ordered_pool::run_ordered_streams_started(
        &mut || {
            if let Some(ready) = ready {
                ready.open(&host.invocation);
            }
            Ok(())
        },
        bodies,
        &mut || Ok(entries.next()),
        workers,
        crate::ordered_pool::StreamConfig {
            window: window.unwrap_or_else(|| crate::ordered_pool::single_terminal_window(workers)),
            depth: 1,
            start_workers_after_first: true,
            cancel: &host.invocation,
        },
        |_| project_local(worker_init(), &host.invocation),
        |local, _, entry, _| {
            project_entry(input, &entry, local, &project, &host.invocation, bodies)
                .map(|result| (entry, result))
        },
        &mut consumer,
    )
}

/// Which data blobs a streamed schedule delivers: the same kind and blob
/// filters, applied by the same rule, as the completed walks'.
#[derive(Clone, Copy, Default)]
pub(crate) struct StreamFilter<'f> {
    pub(crate) kind: Option<crate::ElementKind>,
    pub(crate) blob: Option<&'f crate::blob_meta::BlobFilter>,
    /// Report an unindexed data blob as a filter that cannot skip it, as
    /// the walk does for a kind or index-backed blob filter: for a caller
    /// that prunes by kind in its own `route` instead.
    pub(crate) note_unindexed: bool,
    /// Hand the route each entry the filters skip too, flagged unselected:
    /// for a caller that keeps a catalog of every data blob while reading
    /// only the selected ones (tags-filter's later phases are cut from it).
    pub(crate) route_skipped: bool,
}

impl StreamFilter<'_> {
    pub(crate) const ALL: Self = Self {
        kind: None,
        blob: None,
        note_unindexed: false,
        route_skipped: false,
    };

    pub(crate) fn kind(kind: Option<crate::ElementKind>) -> Self {
        Self { kind, ..Self::ALL }
    }
}

/// A streamed pass whose framing walk completed cleanly: the pool's own
/// verdict, still to be applied, and how many blobs the walk skipped by tag
/// index. A failed walk never produces one: its refusal is the pass's.
pub(crate) struct Streamed<T> {
    pub(crate) work: Result<T>,
    pub(crate) tag_skipped: u64,
}

/// Own the framing producer and arbitrate its verdict against the pool's.
/// `consume` drops its receiver before returning, so an early worker error
/// releases the producer to finish checking framing.
///
/// `route` sees every selected entry in file order, with its indexdata
/// claim, before it is published, and says whether to publish it; a caller
/// that keeps a view of the whole schedule (a later phase's entries) records
/// it there, and reads it back once this returns. Under
/// [`StreamFilter::route_skipped`] it also sees each entry the filters
/// skip, flagged `false`, which is never published whatever it returns.
///
/// `consume` receives the walk's file and the size the walker captured at
/// open, the size every published entry's payload extent was checked
/// against: a pass that sizes from the file needs no fallible stat of its
/// own.
fn with_schedule_stream<T>(
    source: InputSource<'_>,
    filter: StreamFilter<'_>,
    index: StreamIndex,
    host: &crate::host::Entered<'_>,
    mut route: impl FnMut(&ScheduledBlob, Option<&crate::blob_meta::BlobIndex>, bool) -> bool + Send,
    consume: impl FnOnce(&InputFile, u64, StreamRx<'_, ScheduledBlob>) -> Result<T>,
) -> Result<Streamed<T>> {
    let (accept_partial, claims) = match index {
        StreamIndex::RefusePartial(claims) => (false, claims),
        StreamIndex::AcceptPartial => (true, KindClaims::Unchecked),
    };
    let mut walker = open_schedule_walker(source, accept_partial, host)?;
    // Only a tag rule reads tagdata; without one the walk need not keep it.
    if !filter
        .blob
        .is_some_and(crate::blob_meta::BlobFilter::has_tag_filter)
    {
        walker = walker.skipping_tagdata();
    }
    let input = walker.input();
    let size = walker.file_size();
    // Every published body is one the pool reads: the walk offers each to
    // the pool's read-ahead as it publishes it. The walker is always
    // buffered here; a direct stream must not get this advice, which would
    // fill the page cache with bytes its reads never use.
    let bodies =
        crate::read::body_advice::BodyAdvice::of(std::sync::Arc::clone(input.file()), size)
            .map(std::sync::Arc::new);
    let offers = bodies.clone();
    let finishing = bodies.clone();
    let discovered = stream_discovery(
        &host.invocation,
        bodies,
        move |publisher: &mut Publisher<'_, ScheduledBlob>| {
            let admission = publisher.admission();
            let (_, skipped) = visit_schedule(
                walker,
                filter.kind,
                filter.blob,
                filter.note_unindexed,
                filter.route_skipped,
                claims,
                admission,
                |entry, index, selected| {
                    if route(&entry, index.as_ref(), selected) && selected {
                        if let Some(offers) = &offers {
                            offers.offer(entry.data_offset(), entry.data_size() as u64);
                        }
                        publisher.push(entry);
                    }
                },
                host,
            )?;
            Ok(skipped)
        },
        |rx| consume(&input, size, rx),
    );
    // The walk has ended and the pool's scope has joined its adviser,
    // whatever either did: the pass's advice tallies are final.
    if let Some(finishing) = &finishing {
        finishing.finish(&host.invocation);
    }
    let (tag_skipped, work) = discovered?;
    Ok(Streamed { work, tag_skipped })
}

/// The producer side of [`stream_discovery`]: entries go out in batches of
/// [`SCHEDULE_STREAM_BATCH_BLOBS`]. Once the consumer is gone it drops what
/// it is handed, so a walk keeps validating without anyone to publish to.
pub(crate) struct Publisher<'a, P> {
    tx: std::sync::mpsc::SyncSender<Vec<P>>,
    batch: Vec<P>,
    sending: bool,
    admission: &'a crate::read::header_walker::Admission,
}

impl<'a, P> Publisher<'a, P> {
    /// The admission for the walk's header helpers, opened by the consumer's
    /// pool once the threads it requires exist ([`StreamRx::admission`]).
    pub(crate) fn admission(&self) -> &'a crate::read::header_walker::Admission {
        self.admission
    }

    pub(crate) fn push(&mut self, entry: P) {
        if !self.sending {
            return;
        }
        self.batch.push(entry);
        if self.batch.len() == SCHEDULE_STREAM_BATCH_BLOBS {
            self.flush();
        }
    }

    /// Send the partial batch now, so the consumer does not wait for the
    /// batch to fill: for a producer that knows no entry is coming soon.
    pub(crate) fn flush(&mut self) {
        if !self.sending || self.batch.is_empty() {
            return;
        }
        let full = std::mem::replace(
            &mut self.batch,
            Vec::with_capacity(SCHEDULE_STREAM_BATCH_BLOBS),
        );
        self.sending = self.tx.send(full).is_ok();
    }
}

/// Run a discovery walk (`produce`) on a thread of its own, handing what it
/// publishes to `consume` on the calling thread while it is still walking,
/// and arbitrate the two verdicts: a consumer's failure that is a defect in
/// pbfhogg (`Error::is_defect`) comes first, so that no refusal of the input
/// hides it; a walk refusal that is not a cancellation outranks the rest of
/// the consumer's result; a cancelled walk yields to the consumer's failure; a
/// clean walk returns its own result beside the consumer's, which the caller
/// has still to apply.
///
/// So `consume` must not make an internal error of the entries ending early:
/// they do when the walk refuses the file. A check that every blob was seen
/// belongs after the return. And a failure that `consume` keeps inside an `Ok`
/// takes no part: it must return a defect as its error.
///
/// `consume` must drop its receiver before returning (it owns it), so an
/// early consumer error releases the producer, which stops publishing but
/// keeps validating framing to the end, as a completed walk would have
/// before any work ran. A partial-index error can then name a blob earlier
/// than the one where the walker detected the mixture.
///
/// The producer's header helpers wait for an admission
/// ([`Publisher::admission`]) that `consume`'s pool opens
/// ([`StreamRx::admission`]) at the point where every thread it requires
/// exists, so none of them can take the place of one; an early demand for an
/// entry only delays the helpers. Once `consume` returns, the admission opens
/// for the rest of the walk whatever the consumer did.
///
/// `bodies`, the read advice for the bodies the walk publishes, travels to
/// the consumer's pool with the admission.
pub(crate) fn stream_discovery<P: Send, X: Send, T>(
    invocation: &crate::host::Recorder,
    bodies: Option<std::sync::Arc<crate::read::body_advice::BodyAdvice>>,
    produce: impl FnOnce(&mut Publisher<'_, P>) -> Result<X> + Send,
    consume: impl FnOnce(StreamRx<'_, P>) -> Result<T>,
) -> Result<(X, Result<T>)> {
    let admission = crate::read::header_walker::Admission::advising(bodies);
    let admission = &admission;
    crate::threads::scope(invocation, |scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<P>>(SCHEDULE_STREAM_QUEUE_BATCHES);
        let producer = scope
            .spawn(move || {
                let mut publisher = Publisher {
                    tx,
                    batch: Vec::with_capacity(SCHEDULE_STREAM_BATCH_BLOBS),
                    sending: true,
                    admission,
                };
                let found = produce(&mut publisher)?;
                publisher.flush();
                Ok(found)
            })
            .map_err(|e| Error::from(e).context("spawn schedule scanner"))?;

        let work = consume(StreamRx { rx, admission });
        // The consumer has returned and starts no thread now: whatever the
        // walk has left, a validation run included, can be helped.
        admission.open(invocation);

        let discovery: Result<X> = match producer.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        match discovery {
            Err(walk) => Err(match work {
                Err(work) if walk.is_cancelled() || work.is_defect() => work,
                _ => walk,
            }),
            Ok(found) => Ok((found, work)),
        }
    })
}

/// The consumer side of [`stream_discovery`]: the batches the walk
/// publishes, and the admission of the walk's header helpers, which the
/// consumer's pool opens once every thread it requires exists (or
/// `stream_discovery` once the consumer has returned).
pub(crate) struct StreamRx<'a, P> {
    rx: std::sync::mpsc::Receiver<Vec<P>>,
    admission: &'a crate::read::header_walker::Admission,
}

impl<'a, P> StreamRx<'a, P> {
    /// The next batch, or `Err` once the walk has ended and every batch has
    /// been received.
    pub(crate) fn recv(&self) -> std::result::Result<Vec<P>, std::sync::mpsc::RecvError> {
        self.rx.recv()
    }

    /// The walk's helper admission, for the consumer's pool to open at its
    /// ready point.
    pub(crate) fn admission(&self) -> &'a crate::read::header_walker::Admission {
        self.admission
    }
}

impl<'a, P> IntoIterator for StreamRx<'a, P> {
    type Item = Vec<P>;
    type IntoIter = StreamBatches<'a, P>;

    fn into_iter(self) -> StreamBatches<'a, P> {
        StreamBatches(self)
    }
}

/// [`StreamRx`] as an iterator of batches.
pub(crate) struct StreamBatches<'a, P>(StreamRx<'a, P>);

impl<P> Iterator for StreamBatches<'_, P> {
    type Item = Vec<P>;

    fn next(&mut self) -> Option<Vec<P>> {
        self.0.recv().ok()
    }
}

/// Publish every entry the walk selects.
fn publish_all(_: &ScheduledBlob, _: Option<&crate::blob_meta::BlobIndex>) -> bool {
    true
}

/// [`publish_all`] in [`with_schedule_stream`]'s route shape.
fn publish_selected(_: &ScheduledBlob, _: Option<&crate::blob_meta::BlobIndex>, _: bool) -> bool {
    true
}

/// A streamed pass whose route sees every data entry, the ones the filter
/// skips included (flagged `false`), and whose consumer receives the
/// selected ones it publishes on the unordered per-blob pool. Returns the
/// walk's summary with the pool's verdict beside it, still to be applied:
/// a caller that reports what a clean walk found (tags-filter's tag-skip
/// note) does so before a pool failure ends it. A walk refusal outranks
/// everything but a defect in pbfhogg, and `merge` must stage its effects,
/// as on every streamed route.
///
/// `consume` runs on the calling thread with the walk's file and size, and
/// is handed the published entries to drive through
/// [`run_stream_unordered`] after any setup of its own, so that setup
/// stays behind a walk refusal.
pub(crate) fn stream_catalog<T>(
    source: InputSource<'_>,
    filter: StreamFilter<'_>,
    index: StreamIndex,
    route: impl FnMut(&ScheduledBlob, Option<&crate::blob_meta::BlobIndex>, bool) -> bool + Send,
    consume: impl FnOnce(
        &InputFile,
        u64,
        &mut (dyn Iterator<Item = ScheduledBlob> + Send),
        &crate::read::header_walker::Admission,
    ) -> Result<T>,
    host: &crate::host::Entered<'_>,
) -> Result<Streamed<T>> {
    with_schedule_stream(
        source,
        StreamFilter {
            route_skipped: true,
            ..filter
        },
        index,
        host,
        route,
        |input, size, rx| {
            let ready = rx.admission();
            consume(input, size, &mut rx.into_iter().flatten(), ready)
        },
    )
}

/// The unordered per-blob pool over a stream of entries: each published
/// entry preread, decompressed and projected by `project`, and merged in
/// completion order with its position in the stream and its descriptor.
/// The pool [`parallel_project_phase`] runs over a completed schedule, so a
/// port from it keeps its result channel, its stall counters and its error
/// rule (the first failure a worker reports). The workers start before the
/// first entry is asked for, so an empty stream starts them too, and
/// `ready`, a streamed walk's helper admission, opens once every thread of
/// the pool exists. The walk's body advice
/// ([`crate::read::body_advice`]), carried by `ready`, starts after the
/// pool's threads and is told of each body read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_stream_unordered<S, R: Send>(
    input: &InputFile,
    entries: &mut (dyn Iterator<Item = ScheduledBlob> + Send),
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Send + Sync,
    mut merge: impl FnMut(usize, &ScheduledBlob, R),
    host: &crate::host::Entered<'_>,
    ready: Option<&crate::read::header_walker::Admission>,
) -> Result<()> {
    host.invocation.check()?;
    run_unordered_per_blob_from(
        input,
        entries.enumerate(),
        |job| job,
        threads,
        || DecodeLocal::new(&worker_init, &host.invocation),
        |local, _, entry, raw| {
            local
                .project(entry, raw, &project)
                .map(|result| (*entry, result))
        },
        |position, (entry, result)| {
            merge(position, &entry, result);
            std::ops::ControlFlow::Continue(())
        },
        host,
        &host.invocation.metrics().unordered,
        ready,
    )
}

/// The schedule of a pass that runs kinds in phases, node then way then
/// relation, of which the node phase ran on the stream while the walk
/// discovered the rest. Built by [`stream_node_phase`].
#[derive(Debug)]
pub(crate) enum PhasedRest {
    /// Every data blob carries indexdata. The node phase received every
    /// node-claimed blob; these are the way and relation schedules, each in
    /// file order, and the number of node blobs the phase received.
    Indexed {
        nodes: usize,
        /// The node entries in file order when the caller asked to keep
        /// them, else empty.
        node_entries: Vec<ScheduledBlob>,
        ways: Vec<ScheduledBlob>,
        relations: Vec<ScheduledBlob>,
    },
    /// No data blob carries indexdata, or the walk ignores it
    /// ([`KindClaims::Ignored`]), so the node phase received nothing:
    /// a phase cannot be chosen for a blob whose kind is unknown. Every
    /// blob, in file order, for the caller's unindexed route.
    Unindexed(Vec<ScheduledBlob>),
}

/// Run the node phase of a kind-phased pass on the header walk's stream: its
/// entries are published as the walk finds them, while the way and relation
/// entries are kept for the phases after it ([`PhasedRest`]). The walk
/// refuses a partially indexed file, so the first data entry decides the
/// route; a file whose first data blob is unindexed publishes nothing.
///
/// `node_phase` receives the node entries in file order, with the walk's
/// file and the size the walker captured at open, and must stage its
/// effects: a framing refusal from the full walk outranks its errors
/// (a defect in pbfhogg excepted), as it does on every streamed route. The
/// walk notes unindexed data blobs as the completed split walk does. Under `keep_nodes` the walk also keeps
/// the node entries it publishes, for a caller that needs the node schedule
/// whole whatever its node phase consumed.
pub(crate) fn stream_node_phase<T>(
    source: InputSource<'_>,
    claims: KindClaims,
    keep_nodes: bool,
    host: &crate::host::Entered<'_>,
    node_phase: impl FnOnce(
        &InputFile,
        u64,
        &mut (dyn Iterator<Item = ScheduledBlob> + Send),
        &crate::read::header_walker::Admission,
    ) -> Result<T>,
) -> Result<(T, PhasedRest)> {
    let mut recorder = KindRecorder::new(keep_nodes, false);
    let streamed = with_schedule_stream(
        source,
        StreamFilter {
            note_unindexed: true,
            ..StreamFilter::ALL
        },
        StreamIndex::RefusePartial(claims),
        host,
        |entry, index, _| {
            let node = index.is_some_and(|index| index.kind == crate::ElementKind::Node);
            recorder.record(*entry, index);
            node
        },
        |input, size, rx| {
            let ready = rx.admission();
            node_phase(input, size, &mut rx.into_iter().flatten(), ready)
        },
    )?;
    let done = streamed.work?;
    let rest = match recorder.finish(&host.invocation)? {
        Recorded {
            schedules:
                KindSchedules::Indexed {
                    nodes,
                    ways,
                    relations,
                },
            node_count,
            ..
        } => PhasedRest::Indexed {
            nodes: node_count,
            node_entries: nodes,
            ways,
            relations,
        },
        Recorded {
            schedules: KindSchedules::Unindexed(blobs),
            ..
        } => PhasedRest::Unindexed(blobs),
    };
    Ok((done, rest))
}

struct ScheduleConsumer<'a, M> {
    input: &'a InputFile,
    merge: M,
}

impl<R, M: FnMut(&InputFile, &ScheduledBlob, R) -> Result<()>>
    crate::ordered_pool::StreamConsumer<std::convert::Infallible, (ScheduledBlob, R)>
    for ScheduleConsumer<'_, M>
{
    fn item(&mut self, _: usize, item: std::convert::Infallible) -> Result<()> {
        match item {}
    }

    fn finish_task(&mut self, _: usize, (entry, result): (ScheduledBlob, R)) -> Result<()> {
        (self.merge)(self.input, &entry, result)
    }
}

/// The pool run behind [`parallel_consume_phase_ordered`], given its
/// consumer.
#[allow(clippy::too_many_arguments)]
fn run_project_ordered<S, R: Send, C: crate::ordered_pool::OrderedConsumer<R>>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    decode_threads: usize,
    window: std::num::NonZeroUsize,
    worker_init: impl Fn() -> S + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R> + Sync,
    mut consumer: ClassifyConsumer<'_, C>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let mut workers = vec![(); decode_threads];
    crate::ordered_pool::run_ordered(
        schedule.len(),
        &mut workers,
        crate::ordered_pool::PoolConfig {
            window,
            cancel: &host.invocation,
            waits: crate::ordered_pool::Waits::default(),
        },
        |_| project_local(worker_init(), &host.invocation),
        |(), local: &mut ClassifyLocal<S>, position| {
            project_entry(
                input,
                &schedule[position],
                local,
                &project,
                &host.invocation,
                None,
            )
        },
        &mut consumer,
    )
}

fn project_local<S>(state: S, invocation: &crate::host::Recorder) -> ClassifyLocal<S> {
    ClassifyLocal {
        read_buf: crate::read::read_buf::ReadBuf::default(),
        pool: crate::blob::DecompressPool::new(invocation),
        parse: crate::read::parse_scratch::ParseScratch::default(),
        state,
    }
}

/// Read `entry`'s body into `read_buf`: a read the walk's body advice, if
/// any, is told of from its start to its end, whether it succeeds or fails.
/// Every streamed engine reads its bodies here.
fn read_body<'b>(
    read_buf: &'b mut crate::read::read_buf::ReadBuf,
    file: &std::fs::File,
    entry: &ScheduledBlob,
    bodies: Option<&crate::read::body_advice::BodyAdvice>,
    invocation: &crate::host::Recorder,
) -> Result<&'b [u8]> {
    #[cfg(pbfhogg_test_hooks)]
    {
        let faults = invocation.faults();
        if bodies.is_some() {
            faults.hold_body_read();
        }
        faults.before_worker_body(entry.blob_index())?;
    }
    #[cfg(not(pbfhogg_test_hooks))]
    let _ = invocation;
    let _reading = bodies.map(|bodies| bodies.reading(entry.data_offset()));
    Ok(read_buf.read_exact_at(file, entry.data_offset(), entry.data_size())?)
}

fn project_entry<S, R>(
    input: &InputFile,
    entry: &ScheduledBlob,
    local: &mut ClassifyLocal<S>,
    project: &impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<R>,
    invocation: &crate::host::Recorder,
    bodies: Option<&crate::read::body_advice::BodyAdvice>,
) -> Result<R> {
    let result = (|| {
        let raw = read_body(&mut local.read_buf, input.file(), entry, bodies, invocation)?;
        let mut buf = crate::blob::pool_get(Some(&local.pool), 0);
        crate::blob::decompress_blob_raw_into(raw, &mut buf)?;
        let state = &mut local.state;
        entry.buffer(buf, &local.pool, &mut local.parse, |buffer| {
            project(buffer, state)
        })
    })()
    .map_err(|e| input.locate_blob(entry, e));
    // The read buffer follows the retention limit once the blob is done with it.
    local.read_buf.release_outlier(invocation);
    result
}

/// Per-blob streaming scan over decompressed blob bytes (no `PrimitiveBlock`
/// construction).
///
/// The worker hands the unordered scan's callback a slice of decompressed
/// blob bytes. Callers walk the wire format
/// themselves via the helpers in `crate::scan::way`, `crate::scan::node`,
/// `crate::scan::relation`, etc.
///
/// Use when the caller only needs a small subset of the blob's fields
/// and parsing the full block (StringTable, group_ranges, dense_nodes
/// columns) is wasted work. ALTW pass 0 (way-ref node-id collection)
/// is the canonical caller: it iterates only `Way.refs()` and never
/// touches strings or info, so going through `PrimitiveBlock` was
/// dropping per-blob StringTable parse + `(u32, u32)` scratch
/// allocations onto the hot path for nothing.
///
/// Builds no `PrimitiveBlock`, so the walker's scanner records the kinds it
/// met, and the pool makes the walker judge them: `classify` receives a
/// [`KindGate`] holding the entry's enforced claim and can only succeed by
/// returning the [`Admitted`] that [`KindGate::admit`] issues for this blob.
/// The walker admits the scanner's kind set right after the scan, before any
/// tally, store write or follow-up check, so a lying blob is refused as a kind
/// contradiction and touches nothing shared. Under `KindClaims::Unchecked`
/// the gate admits every set (`check --locations` judges kinds itself).
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn parallel_scan_blobs_raw<S: Send, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    classify: impl for<'b> Fn(
        usize,
        &[u8],
        &mut S,
        KindGate<'b>,
    ) -> crate::error::Result<(Admitted<'b>, R)>
    + Send
    + Sync,
    mut merge: impl FnMut(usize, R),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    run_unordered_per_blob(
        input,
        schedule,
        threads,
        || (Vec::<u8>::new(), worker_init()),
        |local: &mut (Vec<u8>, S), position, raw: &[u8]| {
            scan_raw_blob(
                local,
                &schedule[position],
                raw,
                |bytes, state, gate| classify(position, bytes, state, gate),
                host,
            )
        },
        |seq, r| {
            merge(seq, r);
            std::ops::ControlFlow::Continue(())
        },
        host,
        &host.invocation.metrics().unordered,
    )
}

/// [`parallel_scan_blobs_raw`] over the header walk's stream: each data blob
/// `route` publishes is scanned as the walk discovers it, `position` being
/// its place among the published entries, and the worker gets the entry
/// itself (a published entry's place in the file is its
/// [`ScheduledBlob::blob_index`]). `route` sees every data entry in file
/// order with its indexdata, on the walk's thread, before publication; a
/// caller records there what it needs of the whole schedule, entries it keeps
/// for a later pass among them, and reads it back once this returns.
///
/// The walk refuses a partially indexed file. Its framing and partial-index
/// refusals outrank every worker error (a defect in pbfhogg excepted),
/// as when the walk completed first, so
/// `merge` must keep its effects private until this returns successfully.
/// `setup` runs on the calling thread before any worker starts, with the
/// size the walker captured at open, for state the workers share (an ID
/// set reserved from the file's size); a walk refusal outranks its failure
/// too. Returns the input file the stream read, for the passes after it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_scan_blobs_raw<S: Send, R: Send>(
    source: InputSource<'_>,
    claims: KindClaims,
    mut route: impl FnMut(&ScheduledBlob, Option<&crate::blob_meta::BlobIndex>) -> bool + Send,
    setup: impl FnOnce(u64) -> Result<()>,
    worker_init: impl Fn() -> S + Send + Sync,
    classify: impl for<'b> Fn(
        usize,
        &ScheduledBlob,
        &[u8],
        &mut S,
        KindGate<'b>,
    ) -> crate::error::Result<(Admitted<'b>, R)>
    + Send
    + Sync,
    mut merge: impl FnMut(usize, R),
    host: &crate::host::Entered<'_>,
) -> Result<InputFile> {
    with_schedule_stream(
        source,
        StreamFilter::ALL,
        StreamIndex::RefusePartial(claims),
        host,
        move |entry: &ScheduledBlob, index: Option<&crate::blob_meta::BlobIndex>, _| {
            route(entry, index)
        },
        |input, size, rx| {
            setup(size)?;
            host.invocation.check()?;
            let ready = rx.admission();
            run_unordered_per_blob_from(
                input,
                rx.into_iter().flatten().enumerate(),
                |job| job,
                None,
                || (Vec::<u8>::new(), worker_init()),
                |local, position, entry, raw| {
                    scan_raw_blob(
                        local,
                        entry,
                        raw,
                        |bytes, state, gate| classify(position, entry, bytes, state, gate),
                        host,
                    )
                },
                |seq, r| {
                    merge(seq, r);
                    std::ops::ControlFlow::Continue(())
                },
                host,
                &host.invocation.metrics().unordered,
                Some(ready),
            )?;
            Ok(input.clone())
        },
    )?
    .work
}

/// One blob of the raw scan pools: decompress it into the worker's buffer
/// and hand the bytes to `classify` with the entry's kind gate.
fn scan_raw_blob<S, R>(
    (decompress_buf, state): &mut (Vec<u8>, S),
    entry: &ScheduledBlob,
    raw: &[u8],
    classify: impl for<'b> FnOnce(&[u8], &mut S, KindGate<'b>) -> Result<(Admitted<'b>, R)>,
    host: &crate::host::Entered<'_>,
) -> Result<R> {
    // The worker's plain decode buffer follows the decode pool's retention
    // limit, checked once the blob is done with it, so an outlier blob does
    // not pin its size in the worker for the rest of the phase
    // (read/decompress.rs, "Retention policy"). A pool would add nothing
    // here: the caller only borrows the bytes.
    let result = crate::blob::decompress_blob_raw(raw, decompress_buf).and_then(|payload| {
        let gate = KindGate {
            claim: entry.claim(),
            brand: std::marker::PhantomData,
        };
        classify(payload.as_bytes(), state, gate).map(|(_, r)| r)
    });
    crate::blob::release_decode_outlier(decompress_buf, &host.invocation);
    result
}

/// Invariant brand tying a [`KindGate`] to the [`Admitted`] it issues, so a
/// token cannot outlive or stand in for another blob's admission.
type Brand<'b> = std::marker::PhantomData<fn(&'b ()) -> &'b ()>;

/// One raw blob's enforced kind claim, handed to a
/// [`parallel_scan_blobs_raw`] walker. Built only by the pool.
#[derive(Clone, Copy)]
pub(crate) struct KindGate<'b> {
    claim: Option<crate::ElementKind>,
    brand: Brand<'b>,
}

/// Proof that this blob's scanned kinds were judged against its claim.
/// Constructible only through [`KindGate::admit`].
pub(crate) struct Admitted<'b> {
    _brand: Brand<'b>,
}

impl<'b> KindGate<'b> {
    /// Refuse `kinds` when they contradict the entry's enforced claim
    /// (`IndexdataMismatch` with the `KindContradiction`, located at the blob
    /// by the pool); otherwise admit the blob. Pass the set the scanner
    /// returned, not one built by hand.
    #[inline]
    pub(crate) fn admit(self, kinds: crate::element_kind::ElementKindSet) -> Result<Admitted<'b>> {
        kinds.refuse_under(self.claim)?;
        Ok(Admitted {
            _brand: std::marker::PhantomData,
        })
    }
}

/// Raises an accumulate run's stop flag if its worker unwinds, so a panic
/// stops the peers as an error does; the scope still re-raises the panic
/// when it joins.
struct StopOnUnwind<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for StopOnUnwind<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Per-worker accumulation classify: workers accumulate into `S` across
/// all blobs, send `S` once at completion.
#[cfg(test)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn parallel_classify_accumulate<S: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    classify: impl Fn(&crate::PrimitiveBlock, &mut S) -> Result<()> + Send + Sync,
    merge: impl FnMut(S),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    parallel_project_accumulate(
        input,
        schedule,
        threads,
        worker_init,
        |buffer, state| classify(&buffer.block()?, state),
        merge,
        host,
    )
}

/// Project each decompressed blob with its enforced kind claim. Fold each
/// successful projection into its worker's accumulator.
///
/// The per-worker `S` is held for the duration of the whole scan and only
/// merged at the end. The safe usage envelope is determined by the upper
/// bound on per-worker `S` memory at the largest scale you support,
/// multiplied by the number of decode threads.
///
/// Safe: relation classify (~68 MB per worker at planet). This is a sparse
/// path where `S` is dominated by a small set of relation-local IDs or
/// metadata.
///
/// Unsafe in practice: per-worker `IdSet` accumulation of node IDs during
/// way classify. A worker can touch node IDs across the full planet range,
/// so each worker's bitmap is bounded by ID space, not by its work. Geocode
/// pass 1.5 left this pool for that reason: it writes one shared,
/// pre-allocated `IdSet` with atomic sets from its own claim-counter pool
/// (`geocode_index::builder::pass1_5`). While it was here it shipped at a
/// 14.59 GB peak RSS (planet), a figure this comment carried from
/// `76347122` (2026-04-17) until `95eea09b` dropped it; its run and host are
/// not recorded. If you add another caller like this, measure first.
///
/// **A previous caller in this category was migrated to
/// `parallel_classify_phase` on 2026-04-28** (commit `17b116c`,
/// `tags_filter::pbf::collect_way_node_dependencies`). Per-worker IdSet was the
/// 24 GB anon RSS peak at planet `--invert-match w/highway=primary`
/// (UUID `9044c456`); after the migration to per-blob `Vec<i64>` of node
/// refs through the 32-slot result channel, the same phase peaks at
/// ~7 GB total (UUID `7e74981a`). Mechanism: per-worker bitmap × N
/// workers is bounded by ID space × N, not by element count, so a few
/// dozen workers each with a planet-wide bitmap saturates RSS. Per-blob
/// `Vec<i64>` size follows the refs in that input blob, and the bounded result
/// channel caps the queue depth.
///
/// Unsafe: per-worker `Vec<i64>` accumulation of node IDs during dense
/// node classify (would be O(billions of i64) per worker). Use
/// [`parallel_project_phase`] for a per-blob merge bounded
/// by the contents of one input blob.
///
/// # When you can't migrate to per-blob merging
///
/// `parallel_project_phase`'s `project` closure is `Fn + Sync`
/// (immutable borrow of captures) and the `merge` closure is `FnMut`
/// (mutable borrow). They run concurrently - classify on workers,
/// merge on the consumer thread. If your classify needs `&X` while
/// merge needs `&mut X` for the same `X`, the borrow checker correctly
/// rejects the closure pair. A fixed-point loop that reads a set in
/// classify and grows it in merge is the shape; staying here works
/// because the merge runs after the parallel scope. Often the better
/// answer is to freeze the set the workers read and grow a separate one,
/// as the relation closures of getid and tags-filter do
/// (`commands::relation_closure`).
///
/// # Failure
///
/// The first worker to fail (an error, or a panic) stops the others at
/// their next blob, so an early failure does not cost the rest of the
/// schedule; blobs already in hand still finish. A stopped worker sends no
/// state (one that finished before the failure may already have been
/// merged), and the run returns the failing worker's error.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn parallel_project_accumulate<S: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<()> + Send + Sync,
    merge: impl FnMut(S),
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let mut willneed = WillneedPrefetch::new(schedule, &host.invocation);
    host.invocation.check()?;
    if schedule.is_empty() {
        return Ok(());
    }
    let entries = schedule.iter().enumerate().map(move |(position, entry)| {
        willneed.before_dispatch(input.file(), entry);
        position
    });
    run_accumulate_decoded(
        input,
        entries,
        |position| schedule[position],
        threads,
        worker_init,
        project,
        merge,
        host,
        None,
    )
}

/// Accumulate through a streaming header walk. A full framing refusal
/// outranks worker errors (a defect in pbfhogg excepted), and after a clean
/// walk the existing unordered worker failure rule applies. The accumulator stays private until success.
/// The pool's verdict comes back inside [`Streamed`], beside the walk's tag
/// skip count, so a caller can report a clean walk's skips whatever the
/// workers did. A partially indexed file is refused whatever `claims` says.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_project_accumulate<S: Send>(
    source: InputSource<'_>,
    filter: StreamFilter<'_>,
    claims: KindClaims,
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    project: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<()> + Send + Sync,
    merge: impl FnMut(S),
    host: &crate::host::Entered<'_>,
) -> Result<Streamed<()>> {
    with_schedule_stream(
        source,
        filter,
        StreamIndex::RefusePartial(claims),
        host,
        publish_selected,
        |input, _, rx| {
            host.invocation.check()?;
            let ready = rx.admission();
            run_accumulate_decoded(
                input,
                rx.into_iter().flatten(),
                |entry| entry,
                threads,
                worker_init,
                project,
                merge,
                host,
                Some(ready),
            )
        },
    )
}

/// The pool behind [`parallel_project_accumulate`] and [`stream_project_accumulate`].
/// Each worker carries one `S` across all its blobs, hands each blob's
/// decompressed buffer to `work`, and sends `S` once the schedule is exhausted.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_accumulate_decoded<S: Send, D: Send>(
    input: &InputFile,
    entries: impl Iterator<Item = D> + Send,
    scheduled: impl Fn(D) -> ScheduledBlob + Sync,
    threads: Option<usize>,
    worker_init: impl Fn() -> S + Send + Sync,
    work: impl Fn(crate::read::block::BlockBuffer<'_>, &mut S) -> Result<()> + Send + Sync,
    mut merge: impl FnMut(S),
    host: &crate::host::Entered<'_>,
    ready: Option<&crate::read::header_walker::Admission>,
) -> Result<()> {
    let decode_threads = resolve_thread_count(threads, &*host.resources);
    let cancel = &host.invocation;
    // Raised by the first worker to fail, or by a refused worker spawn
    // before it returns. The consumer drops its receiver on
    // the first error it sees, but that does not reach the other workers:
    // they only learn of it at their one send, after their whole share of
    // the schedule, and the dispatcher keeps feeding them until then.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let stop = &stop;

    let (desc_tx, desc_rx) = std::sync::mpsc::sync_channel(POOL_DESCRIPTOR_CHANNEL_DEPTH);
    let desc_rx = std::sync::Arc::new(std::sync::Mutex::new(desc_rx));
    // One slot per worker, and each worker sends at most once, so a send
    // never blocks: no stall counter on it, nor on the consumer's receive,
    // whose wait is the scan itself (see `UnorderedPoolMetrics`).
    let (result_tx, result_rx) =
        std::sync::mpsc::sync_channel::<crate::error::Result<S>>(decode_threads);
    let shared_file = input.file();
    let metrics = &host.invocation.metrics().unordered;
    let bodies = ready.and_then(crate::read::header_walker::Admission::bodies);

    // Emits after the scope has joined, so every thread's waits are in; on
    // a failure or an unwind too.
    let _emit = EmitOnDrop(metrics, &host.invocation);
    crate::threads::scope(&host.invocation, |scope| -> Result<()> {
        // The workers start first and the dispatcher last, whose first act
        // opens `ready`, a streamed walk's helper admission: every thread of
        // the pool exists by then. A refused dispatcher drops `desc_tx` with
        // it, so born workers find the channel closed and end.
        for worker in 0..decode_threads {
            let rx = std::sync::Arc::clone(&desc_rx);
            let tx = result_tx.clone();
            let file = std::sync::Arc::clone(shared_file);
            let work_ref = &work;
            let worker_init_ref = &worker_init;
            let scheduled = &scheduled;
            let spawned = scope.spawn(move || {
                let mut read_buf = crate::read::read_buf::ReadBuf::default();
                let worker_pool = crate::blob::DecompressPool::new(cancel);
                let mut parse = crate::read::parse_scratch::ParseScratch::default();
                let unwind_stops_peers = StopOnUnwind(stop);
                let mut state = worker_init_ref();

                // The consumer only hears from a worker once, at its end, so
                // the workers check cancellation themselves: inside the
                // closure whose result is sent, so a cancelled worker still
                // reports, and the consumer's first `?` then drops the
                // receiver. There is no sequence to keep whole. `Ok(false)`
                // is a worker stopped by a peer's failure.
                let result: crate::error::Result<bool> = (|| {
                    // loop-ends: blocks receiving the next position; ends on
                    // channel close, a peer's stop flag or cancellation
                    loop {
                        cancel.check()?;
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            return Ok(false);
                        }
                        let Some(descriptor) = next_descriptor(&rx, metrics) else {
                            return Ok(true);
                        };
                        let entry = scheduled(descriptor);

                        let blob = (|| -> crate::error::Result<()> {
                            let raw = read_body(&mut read_buf, &file, &entry, bodies, cancel)?;
                            let mut buf = crate::blob::pool_get(Some(&worker_pool), 0);
                            crate::blob::decompress_blob_raw_into(raw, &mut buf)?;
                            entry.buffer(buf, &worker_pool, &mut parse, |buffer| {
                                work_ref(buffer, &mut state)
                            })
                        })()
                        .map_err(|e| input.locate_blob(&entry, e));
                        read_buf.release_outlier(cancel);
                        blob?;
                    }
                })();

                match result {
                    Ok(true) => {
                        tx.send(Ok(state)).ok();
                    }
                    Ok(false) => {}
                    Err(e) => {
                        // Raised before the send, so no peer outlives the
                        // error by more than the blob it has in hand.
                        stop.store(true, std::sync::atomic::Ordering::Relaxed);
                        tx.send(Err(e)).ok();
                    }
                }
                drop(unwind_stops_peers);
            });
            if let Err(e) = spawned {
                // Born workers watch only `stop` until their end (see above).
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(crate::error::Error::from(e)
                    .context(format!("spawn accumulate classify worker {worker}")));
            }
        }
        scope
            .spawn(move || {
                if let Some(ready) = ready {
                    ready.open(&host.invocation);
                }
                for descriptor in entries {
                    if crate::counters::send_recording_wait_observing(
                        &desc_tx,
                        descriptor,
                        &metrics.dispatch_send_wait_ns,
                        || tally_block(&metrics.dispatch_send_blocks, &metrics.blocked),
                        |watch| watch.elapsed_ns(),
                    )
                    .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|e| {
                // Born workers end on the closed channel; a failed run's
                // states are not merged.
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                crate::error::Error::from(e).context("spawn accumulate dispatcher")
            })?;
        // Optional, so after every required thread: a local of this closure,
        // so any return or unwind ends the advice before the scope joins.
        let _bodies = bodies.map(|bodies| bodies.start(scope, cancel));
        drop(desc_rx);
        drop(result_tx);

        for result in result_rx {
            merge(result?);
        }
        Ok(())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{ScheduledBlob, WillneedPrefetch, coalesce_willneed_ranges};
    use crate::test_support::panic_text;

    const UNCHECKED: super::KindClaims = super::KindClaims::Unchecked;

    /// Write a PBF with `blobs` single-node OSMData blobs and return its path.
    fn write_many_blob_pbf(dir: &std::path::Path, blobs: usize) -> std::path::PathBuf {
        use crate::block_builder::BlockBuilder;
        use crate::write::HeaderBuilder;
        use crate::writer::{Compression, PbfWriter};

        let path = dir.join("many.osm.pbf");
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::None,
        );
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        for i in 0..blobs {
            let mut block = BlockBuilder::new();
            block.add_node(i64::try_from(i).unwrap() + 1, 0, 0, [("k", "v")], None);
            writer
                .write_primitive_block(block.take().unwrap().unwrap())
                .unwrap();
        }
        writer.flush().unwrap();
        path
    }

    /// Write a PBF whose data blobs alternate a single-node blob with a
    /// single-way blob, `pairs` of each, and return its path.
    #[cfg(pbfhogg_test_hooks)]
    fn write_mixed_blob_pbf(dir: &std::path::Path, pairs: usize) -> std::path::PathBuf {
        use crate::block_builder::BlockBuilder;
        use crate::write::HeaderBuilder;
        use crate::writer::{Compression, PbfWriter};

        let path = dir.join("mixed.osm.pbf");
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::None,
        );
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        for i in 0..pairs {
            let id = i64::try_from(i).unwrap() + 1;
            let mut nodes = BlockBuilder::new();
            nodes.add_node(id, 0, 0, [("k", "v")], None);
            writer
                .write_primitive_block(nodes.take().unwrap().unwrap())
                .unwrap();
            let mut ways = BlockBuilder::new();
            ways.add_way(id, [("k", "v")], &[id], None);
            writer
                .write_primitive_block(ways.take().unwrap().unwrap())
                .unwrap();
        }
        writer.flush().unwrap();
        path
    }

    /// A host whose streamed body reads wait for a body adviser's first
    /// call, so a test sees advice whatever the scheduling.
    #[cfg(pbfhogg_test_hooks)]
    fn holding_reads(host: &crate::host::Entered<'_>) {
        host.invocation
            .faults()
            .body_advice_hold_reads
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// What a streamed run's body advice did: calls issued, and every
    /// tracked read settled (nothing left offered and unread, which a read
    /// that never settles would leave behind).
    #[cfg(pbfhogg_test_hooks)]
    fn assert_advised_and_settled(host: &crate::host::Entered<'_>) {
        use std::sync::atomic::Ordering::Relaxed;
        let faults = host.invocation.faults();
        assert!(
            faults
                .body_advice_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0,
            "the pass issued no advice"
        );
        let metrics = &host.invocation.metrics().body_advice;
        assert!(metrics.bodies.load(Relaxed) > 0, "no body was advised");
        assert_eq!(
            metrics.unread_at_end.load(Relaxed),
            0,
            "an offered body was never read"
        );
    }

    /// The ordered streamed engine advises the bodies it reads.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn the_ordered_streamed_engine_advises_its_bodies() {
        let dir = crate::path_guard::tests::scratch();
        let path = write_many_blob_pbf(dir.path(), 2_000);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        holding_reads(&host);
        let mut seen = 0_u64;
        super::stream_project_phase_ordered(
            (&path).into(),
            super::StreamFilter::ALL,
            super::StreamIndex::RefusePartial(UNCHECKED),
            Some(2),
            None,
            || (),
            |_, ()| Ok(()),
            |_, _, ()| {
                seen += 1;
                Ok(())
            },
            &host,
        )
        .unwrap();
        assert_eq!(seen, 2_000);
        assert_advised_and_settled(&host);
    }

    /// The unordered per-blob streamed engine advises the bodies it reads.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn the_unordered_streamed_engine_advises_its_bodies() {
        let dir = crate::path_guard::tests::scratch();
        let path = write_many_blob_pbf(dir.path(), 2_000);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        holding_reads(&host);
        let mut seen = 0_u64;
        super::stream_project_phase_unordered(
            (&path).into(),
            super::StreamFilter::ALL,
            || (),
            |_, ()| Ok(()),
            |()| seen += 1,
            &host,
        )
        .unwrap();
        assert_eq!(seen, 2_000);
        assert_advised_and_settled(&host);
    }

    /// The accumulate streamed engine advises the bodies it reads.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn the_accumulate_streamed_engine_advises_its_bodies() {
        let dir = crate::path_guard::tests::scratch();
        let path = write_many_blob_pbf(dir.path(), 2_000);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        holding_reads(&host);
        let mut blobs = 0_u64;
        super::stream_project_accumulate(
            (&path).into(),
            super::StreamFilter::ALL,
            super::KindClaims::Refuse,
            Some(2),
            || 0_u64,
            |_, seen| {
                *seen += 1;
                Ok(())
            },
            |seen| blobs += seen,
            &host,
        )
        .unwrap()
        .work
        .unwrap();
        assert_eq!(blobs, 2_000);
        assert_advised_and_settled(&host);
    }

    /// A pass that reads one kind advises only bodies it publishes: every
    /// advised offset is one of the way blobs the pass read, none a node
    /// blob's, which a byte-range adviser would have read too.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_subset_pass_advises_only_the_bodies_it_selects() {
        let dir = crate::path_guard::tests::scratch();
        let path = write_mixed_blob_pbf(dir.path(), 1_000);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        holding_reads(&host);
        let mut published = std::collections::HashSet::new();
        super::stream_project_phase_ordered(
            (&path).into(),
            // The skipped node blobs reach the route too, flagged
            // unselected: an offer made before the selection would advise
            // them.
            super::StreamFilter {
                kind: Some(crate::ElementKind::Way),
                route_skipped: true,
                ..super::StreamFilter::ALL
            },
            super::StreamIndex::RefusePartial(UNCHECKED),
            Some(2),
            None,
            || (),
            |_, ()| Ok(()),
            |_, entry, ()| {
                published.insert(entry.data_offset());
                Ok(())
            },
            &host,
        )
        .unwrap();
        assert_eq!(published.len(), 1_000, "the pass read the way blobs");
        let advised = host
            .invocation
            .faults()
            .body_advice_offsets
            .lock()
            .unwrap()
            .clone();
        assert!(!advised.is_empty(), "the pass issued no advice");
        for offset in advised {
            assert!(
                published.contains(&offset),
                "advised {offset}, a body the pass did not select"
            );
        }
    }

    /// A streamed walk's header helpers start only once the consumer's pool
    /// has started its workers and its dispatcher: the run's first optional
    /// spawn comes after its last required one. They do start while the walk
    /// has frames left: the producer waits on its full queue until the
    /// pool's dispatcher, which opens their admission first, pulls.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_streamed_walks_helpers_start_after_its_pool() {
        use std::sync::atomic::Ordering::SeqCst;
        const BLOBS: usize = 2_000;
        let dir = crate::path_guard::tests::scratch();
        let path = write_many_blob_pbf(dir.path(), BLOBS);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut blobs = 0_u64;
        super::stream_project_accumulate(
            (&path).into(),
            super::StreamFilter::ALL,
            super::KindClaims::Refuse,
            Some(2),
            || 0_u64,
            |_, seen| {
                *seen += 1;
                Ok(())
            },
            |seen| blobs += seen,
            &host,
        )
        .unwrap()
        .work
        .unwrap();
        assert_eq!(blobs, BLOBS as u64);
        let faults = host.invocation.faults();
        let at_first = faults.scoped_spawns_at_first_optional.load(SeqCst);
        assert_ne!(at_first, usize::MAX, "the walk started no helper");
        assert_eq!(
            at_first,
            faults.scoped_spawns.load(SeqCst),
            "a required thread started after a helper"
        );
    }

    /// A streamed pool refused a worker or its dispatcher has started part of
    /// its threads: no helper starts before every required spawn of the run
    /// was made (the rest of the walk may be helped once the consumer has
    /// returned), a clean walk leaves the spawn refusal as the run's, and a
    /// refusal the walk meets outranks it.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_streamed_pool_refused_a_thread_admits_no_helper_before_it() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = crate::path_guard::tests::scratch();
        let path = write_many_blob_pbf(dir.path(), 2_000);
        let run = |refuse_at: usize| {
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let faults = host.invocation.faults();
            faults.scoped_spawn_refuse_at.store(refuse_at, SeqCst);
            let streamed = super::stream_project_accumulate(
                (&path).into(),
                super::StreamFilter::ALL,
                super::KindClaims::Refuse,
                Some(2),
                || (),
                |_, ()| Ok(()),
                |()| {},
                &host,
            );
            assert!(
                faults.scoped_spawn_refused.load(SeqCst),
                "no spawn was refused"
            );
            let at_first = faults.scoped_spawns_at_first_optional.load(SeqCst);
            assert!(
                at_first == usize::MAX || at_first == faults.scoped_spawns.load(SeqCst),
                "spawn {refuse_at}: a helper started before a required spawn"
            );
            match streamed {
                Ok(super::Streamed { work: Ok(()), .. }) => panic!("the refused pool succeeded"),
                Ok(super::Streamed { work: Err(e), .. }) | Err(e) => e.to_string(),
            }
        };
        // Spawn ordinals: the producer, two workers, the dispatcher.
        for refuse_at in [1, 3] {
            assert!(
                run(refuse_at).contains(crate::test_hooks::INJECTED_SCOPED_SPAWN_REFUSAL),
                "spawn {refuse_at}: a clean walk did not leave the spawn refusal"
            );
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 10);
        std::fs::write(&path, &bytes).unwrap();
        let walk_refusal = {
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let mut walker = crate::read::header_walker::HeaderWalker::open(&path, &host).unwrap();
            // loop-ends: the truncated file fails the walk at its last frame
            loop {
                match walker.next_header() {
                    Ok(Some(_)) => {}
                    Ok(None) => panic!("the truncated file walked cleanly"),
                    Err(e) => break e.to_string(),
                }
            }
        };
        for refuse_at in [1, 3] {
            assert_eq!(run(refuse_at), walk_refusal, "spawn {refuse_at}");
        }
    }

    /// A streamed consumer that fails before starting anything: the walk is
    /// helped only once the consumer has returned, and the walk's own
    /// refusal, found on its way to the end, still outranks the consumer's
    /// failure.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_consumer_failing_setup_is_outranked_by_the_walk_refusal() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = crate::path_guard::tests::scratch();
        let path = write_many_blob_pbf(dir.path(), 2_000);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 10);
        std::fs::write(&path, &bytes).unwrap();
        let walk_refusal = {
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let mut walker = crate::read::header_walker::HeaderWalker::open(&path, &host).unwrap();
            // loop-ends: the truncated file fails the walk at its last frame
            loop {
                match walker.next_header() {
                    Ok(Some(_)) => {}
                    Ok(None) => panic!("the truncated file walked cleanly"),
                    Err(e) => break e.to_string(),
                }
            }
        };
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let streamed = super::with_schedule_stream(
            (&path).into(),
            super::StreamFilter::ALL,
            super::StreamIndex::RefusePartial(UNCHECKED),
            &host,
            super::publish_selected,
            |_, _, rx| -> crate::Result<()> {
                drop(rx);
                Err(crate::Error::invalid_data("the consumer's setup failed"))
            },
        );
        let err = match streamed {
            Ok(_) => panic!("a truncated walk and a failed setup succeeded"),
            Err(e) => e,
        };
        assert_eq!(err.to_string(), walk_refusal);
        let faults = host.invocation.faults();
        let at_first = faults.scoped_spawns_at_first_optional.load(SeqCst);
        assert!(
            at_first == usize::MAX || at_first == faults.scoped_spawns.load(SeqCst),
            "a helper started before a required spawn"
        );
    }

    #[test]
    fn streaming_schedule_refuses_a_partial_index_after_payload_work() {
        use crate::block_builder::BlockBuilder;
        use crate::tunables::{SCHEDULE_STREAM_BATCH_BLOBS, SCHEDULE_STREAM_QUEUE_BATCHES};
        use crate::writer::{Compression, PbfWriter};

        let dir = crate::path_guard::tests::scratch();
        // Larger than the producer queue and issued window together. The
        // walker cannot reach the mixed tail before the first merge runs.
        let indexed = (SCHEDULE_STREAM_QUEUE_BATCHES + 2) * SCHEDULE_STREAM_BATCH_BLOBS
            + crate::ordered_pool::single_terminal_window(1).get();
        let path = write_many_blob_pbf(dir.path(), indexed);
        let tail_offset = std::fs::metadata(&path).unwrap().len();
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::None);
        let mut tail = BlockBuilder::new();
        tail.add_node(i64::try_from(indexed).unwrap() + 1, 0, 0, [], None);
        writer
            .write_primitive_block_no_indexdata(tail.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();

        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut merged = false;
        let err = super::stream_project_phase_ordered(
            path.as_path().into(),
            super::StreamFilter::ALL,
            super::StreamIndex::RefusePartial(UNCHECKED),
            Some(1),
            None,
            || (),
            |buffer, ()| Ok(buffer.block()?.elements().count()),
            |_, entry, count| {
                assert_eq!(entry.blob_index(), Some(1));
                assert_eq!(count, 1);
                merged = true;
                Err(crate::Error::invalid_data("speculative merge refusal"))
            },
            &host,
        )
        .unwrap_err();
        assert!(merged);
        assert!(matches!(
            err.kind(),
            crate::ErrorKind::MissingIndexdata { partial: true, .. }
        ));
        assert_eq!(err.blob_index(), Some(indexed as u64 + 1));
        assert_eq!(err.byte_offset(), Some(crate::ByteOffset(tail_offset)));
        assert_eq!(err.source_path(), Some(path.as_path()));
    }

    /// A walk refusal stands in for a consumer's ordinary failure, never for
    /// a defect: whoever reads "the file is partially indexed" would not
    /// learn that pbfhogg went wrong too.
    #[test]
    fn a_consumer_defect_outranks_a_walk_refusal() {
        use crate::Error;
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let settle = |walk: Error, work: Error| {
            super::stream_discovery(
                &host.invocation,
                None,
                move |_: &mut super::Publisher<'_, ()>| Err::<(), _>(walk),
                move |rx| {
                    drop(rx);
                    Err::<(), _>(work)
                },
            )
            .map(drop)
            .unwrap_err()
            .to_string()
        };
        let refusal = || Error::invalid_data("walk");
        for defect in [
            Error::internal("defect"),
            Error::panicked("pool", "boom".into()),
        ] {
            let text = defect.to_string();
            assert_eq!(settle(refusal(), defect), text);
        }
        assert_eq!(settle(refusal(), Error::invalid_data("work")), "walk");
        assert_eq!(settle(Error::internal("first"), refusal()), "first");
    }

    /// A node blob, then a way blob whose indexdata claims nodes.
    fn write_way_blob_claiming_nodes(dir: &std::path::Path) -> std::path::PathBuf {
        use crate::block_builder::BlockBuilder;
        use crate::write::HeaderBuilder;
        use crate::writer::{Compression, PbfWriter};

        let path = dir.join("lying.osm.pbf");
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::None,
        );
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        let mut nodes = BlockBuilder::new();
        nodes.add_node(1, 0, 0, [("k", "v")], None);
        writer
            .write_primitive_block(nodes.take().unwrap().unwrap())
            .unwrap();
        let mut ways = BlockBuilder::new();
        ways.add_way(5, [("k", "v")], &[1], None);
        let mut lying = ways.take_owned().unwrap().unwrap();
        lying.index.kind = crate::ElementKind::Node;
        writer.write_primitive_block_owned(lying).unwrap();
        writer.flush().unwrap();
        path
    }

    /// A walk that ignores the claims schedules by none of them: neither the
    /// kind nor the tag keys of a blob, through either walk.
    #[test]
    fn ignored_claims_neither_skip_nor_sort_a_blob() {
        use super::KindClaims::Ignored;
        use crate::blob_meta::BlobFilter;

        let dir = crate::path_guard::tests::scratch();
        let path = write_way_blob_claiming_nodes(dir.path());
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let scheduled = |kind, filter: Option<&BlobFilter>, claims| {
            let (schedule, _, skipped) =
                super::schedule_walk(&path, kind, filter, claims, None, &host).unwrap();
            assert!(schedule.iter().all(|entry| entry.claim().is_none()));
            (schedule.len(), skipped)
        };
        let absent = BlobFilter::new(true, true, true).with_required_tag_keys(vec!["x".into()]);
        let ways = Some(crate::ElementKind::Way);
        assert_eq!(scheduled(ways, None, UNCHECKED), (0, 0));
        assert_eq!(scheduled(ways, None, Ignored), (2, 0));
        assert_eq!(scheduled(None, Some(&absent), UNCHECKED), (0, 2));
        assert_eq!(scheduled(None, Some(&absent), Ignored), (2, 0));

        let (schedules, _, _) =
            super::build_classify_schedules_split(&path, Ignored, &host).unwrap();
        let super::KindSchedules::Unindexed(blobs) = schedules else {
            panic!("no claim sorts the blobs by kind");
        };
        assert_eq!(blobs.len(), 2);
    }

    /// Every block-decoding pool refuses a blob whose decoded elements
    /// contradict the kind claim its entry carries under `Refuse`, located at
    /// the blob; under `Unchecked` the same pools decode it as before, and
    /// the claimed-node schedule both modes build holds the lying blob.
    #[test]
    #[allow(clippy::too_many_lines, reason = "one call per pool, side by side")]
    fn the_decoding_pools_refuse_a_contradicted_kind_claim() {
        let dir = crate::path_guard::tests::scratch();
        let path = write_way_blob_claiming_nodes(dir.path());
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let expected = Some(crate::KindContradiction {
            claimed: crate::ElementKind::Node,
            found: crate::ElementKind::Way,
        });

        for claims in [super::KindClaims::Refuse, UNCHECKED] {
            let (schedules, input, _) =
                super::build_classify_schedules_split(&path, claims, &host).unwrap();
            let super::KindSchedules::Indexed { nodes, ways, .. } = schedules else {
                panic!("an indexed file yields per-kind schedules");
            };
            assert_eq!((nodes.len(), ways.len()), (2, 0), "{claims:?}");
            let refuse = claims == super::KindClaims::Refuse;
            assert_eq!(
                nodes[1].claim(),
                refuse.then_some(crate::ElementKind::Node),
                "{claims:?}"
            );

            let check = |result: crate::Result<()>, pool: &str| {
                if refuse {
                    let err = result.unwrap_err();
                    assert_eq!(err.kind_contradiction(), expected, "{pool}: {err}");
                    assert_eq!(err.blob_index(), Some(2), "{pool}: {err}");
                } else {
                    result.unwrap();
                }
            };
            let classify = |_: &crate::PrimitiveBlock, _: &mut ()| Ok(());
            check(
                super::parallel_classify_phase(
                    &input,
                    &nodes,
                    Some(2),
                    || (),
                    classify,
                    |_, ()| {},
                    &host,
                ),
                "unordered",
            );
            check(
                super::parallel_classify_phase_ordered(
                    &input,
                    &nodes,
                    Some(2),
                    None,
                    || (),
                    classify,
                    |_, ()| Ok(()),
                    &host,
                ),
                "ordered",
            );
            check(
                super::parallel_classify_accumulate(
                    &input,
                    &nodes,
                    Some(2),
                    || (),
                    classify,
                    |()| {},
                    &host,
                ),
                "accumulate",
            );
            let project = |buffer: crate::read::block::BlockBuffer<'_>, _: &mut ()| {
                buffer
                    .project(|_, _| crate::read::block::NoProjection)
                    .map(drop)
            };
            check(
                super::parallel_project_phase(
                    &input,
                    &nodes,
                    Some(2),
                    || (),
                    |_, buffer, state: &mut ()| project(buffer, state),
                    |_, ()| {},
                    &host,
                ),
                "unordered projection",
            );
            check(
                super::parallel_project_phase_ordered(
                    &input,
                    &nodes,
                    Some(2),
                    None,
                    || (),
                    project,
                    |_, ()| Ok(()),
                    &host,
                ),
                "ordered projection",
            );
            check(
                super::parallel_project_accumulate(
                    &input,
                    &nodes,
                    Some(2),
                    || (),
                    project,
                    |()| {},
                    &host,
                ),
                "accumulate projection",
            );
        }
    }

    /// The schedule's filter check applies a node bbox as `wants_index` does:
    /// a node blob claimed outside the box is skipped, one inside or without
    /// a bbox claim is kept, and a way blob is never judged by the box.
    #[test]
    fn the_blob_filter_check_applies_a_node_bbox() {
        use crate::blob_meta::{BlobBbox, BlobFilter, BlobIndex};
        let filter = BlobFilter::new(true, true, true).with_node_bbox(BlobBbox::new(
            500_000_000,
            520_000_000,
            100_000_000,
            120_000_000,
        ));
        let index = |kind, bbox| BlobIndex {
            kind,
            min_id: 1,
            max_id: 2,
            count: 2,
            bbox,
        };
        let outside = Some(BlobBbox::new(0, 10, 0, 10));
        let inside = Some(BlobBbox::new(
            510_000_000,
            511_000_000,
            110_000_000,
            111_000_000,
        ));
        let check = |idx: BlobIndex| super::blob_filter_check(Some(&idx), None, Some(&filter));
        assert_eq!(
            check(index(crate::ElementKind::Node, outside)),
            (true, false)
        );
        assert_eq!(
            check(index(crate::ElementKind::Node, inside)),
            (false, false)
        );
        assert_eq!(check(index(crate::ElementKind::Node, None)), (false, false));
        assert_eq!(
            check(index(crate::ElementKind::Way, outside)),
            (false, false)
        );
    }

    /// An unindexed blob carries no claim even under `Refuse`: it comes back
    /// in the one unindexed schedule, claimless, and holds every kind it
    /// likes; it is routed to the kinds an observation saw in it, and only
    /// those.
    #[test]
    fn an_unindexed_entry_carries_no_claim() {
        use crate::block_builder::BlockBuilder;
        use crate::write::HeaderBuilder;
        use crate::writer::{Compression, PbfWriter};

        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("unindexed.osm.pbf");
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::None);
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        let mut ways = BlockBuilder::new();
        ways.add_way(5, [("k", "v")], &[1], None);
        writer
            .write_primitive_block_no_indexdata(ways.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();

        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let (schedules, input, _) =
            super::build_classify_schedules_split(&path, super::KindClaims::Refuse, &host).unwrap();
        let super::KindSchedules::Unindexed(blobs) = &schedules else {
            panic!("an unindexed file yields one unindexed schedule");
        };
        assert_eq!(blobs.len(), 1);
        assert_eq!(blobs[0].claim(), None);
        let mut seen = super::KindExtents::default();
        seen.widen(crate::ElementKind::Way, 5);
        let observing = || super::Observing::<_, super::KindExtents>::new(blobs.clone());
        let unfinished = observing().finish().unwrap_err();
        assert!(
            unfinished.to_string().contains("skipped an entry"),
            "{unfinished}"
        );
        let mut twice = observing();
        twice.install(0, seen);
        twice.install(0, seen);
        let twice = twice.finish().unwrap_err();
        assert!(twice.to_string().contains("one entry twice"), "{twice}");
        let mut outside = observing();
        outside.install(0, seen);
        outside.install(1, seen);
        let outside = outside.finish().unwrap_err();
        assert!(
            outside.to_string().contains("outside its schedule"),
            "{outside}"
        );
        let mut once = observing();
        once.install(0, seen);
        let observed = once.finish().unwrap();
        let bound: Vec<_> = observed.iter().collect();
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].0.claim(), None);
        assert_eq!(bound[0].1.of(crate::ElementKind::Way), Some((5, 5)));
        for kind in [crate::ElementKind::Node, crate::ElementKind::Relation] {
            assert!(observed.holding(kind, false).is_empty());
        }
        assert_eq!(observed.holding(crate::ElementKind::Way, false).len(), 1);
        super::parallel_classify_phase(
            &input,
            blobs,
            Some(1),
            || (),
            |_, ()| Ok(()),
            |_, ()| {},
            &host,
        )
        .unwrap();
    }

    /// A merge closure returning `Break` must stop the scan, not merely stop
    /// merging.
    ///
    /// `getparents` and `repack` capture the first write error in a local
    /// because the merge cannot return a `Result`. Capturing alone left the
    /// phase running the whole schedule: at planet scale a failed first write
    /// cost the entire decode before the error surfaced. This pins that
    /// `Break` actually unwinds the dispatcher and the workers.
    #[test]
    fn a_breaking_merge_stops_the_scan_rather_than_draining_it() {
        let dir = crate::path_guard::tests::scratch();
        const BLOBS: usize = 400;
        let path = write_many_blob_pbf(dir.path(), BLOBS);

        let (schedule, shared_file) = super::build_classify_schedule(
            &path,
            None,
            UNCHECKED,
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        assert_eq!(
            schedule.len(),
            BLOBS,
            "the fixture must actually have many blobs, or 'stopped early' is \
             indistinguishable from 'finished'"
        );

        let classified = std::sync::atomic::AtomicUsize::new(0);
        let mut merged = 0_usize;
        super::parallel_classify_phase_abortable(
            &shared_file,
            &schedule,
            Some(2),
            || (),
            |_block, ()| {
                classified.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            },
            |_position, ()| {
                merged += 1;
                std::ops::ControlFlow::Break(())
            },
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();

        assert_eq!(merged, 1, "the merge broke on its first call");
        // The descriptor and result channels are bounded (16 and 32), so at
        // most a few dozen blobs can be in flight when the receiver drops.
        // Half the schedule is a wide margin that still fails decisively
        // against the old behaviour, which classified all 400.
        let classified = classified.into_inner();
        assert!(
            classified < BLOBS / 2,
            "breaking must unwind the scan; {classified} of {BLOBS} blobs were \
             decoded after the merge asked to stop"
        );

        // Paired counterpart: a merge that never breaks must still see every
        // blob, so the assertion above is about `Break` and not about the
        // phase having become lossy.
        let all = std::sync::atomic::AtomicUsize::new(0);
        super::parallel_classify_phase(
            &shared_file,
            &schedule,
            Some(2),
            || (),
            |_block, ()| Ok(()),
            |_position, ()| {
                all.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        assert_eq!(all.into_inner(), BLOBS, "a non-breaking scan is exhaustive");
    }

    /// A failing accumulate worker stops its peers instead of leaving them to
    /// drain the schedule.
    ///
    /// The consumer drops its receiver at the first error, but accumulate
    /// workers send once, at their end, so they used to notice only after
    /// scanning their whole share: an error on the first blob still cost the
    /// rest of the schedule before the run returned. Same for a panic, which
    /// the scope only re-raises once every worker has finished.
    #[test]
    fn a_failing_accumulate_worker_stops_its_peers() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = crate::path_guard::tests::scratch();
        const BLOBS: usize = 400;
        let path = write_many_blob_pbf(dir.path(), BLOBS);
        let (schedule, shared_file) = super::build_classify_schedule(
            &path,
            None,
            UNCHECKED,
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        assert_eq!(schedule.len(), BLOBS);

        // On an error the failing worker drops its accumulator after raising
        // the stop flag. Hold its peer in its first callback until that drop,
        // so the assertion measures work after the stop, not how long the
        // scheduler takes to resume the worker that is about to fail.
        struct State<'a> {
            failing: bool,
            exited: &'a (std::sync::Mutex<bool>, std::sync::Condvar),
        }
        impl Drop for State<'_> {
            fn drop(&mut self) {
                if self.failing {
                    *self.exited.0.lock().unwrap() = true;
                    self.exited.1.notify_all();
                }
            }
        }

        let run = |panic: bool| {
            let classified = AtomicUsize::new(0);
            let exited = (std::sync::Mutex::new(false), std::sync::Condvar::new());
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::parallel_classify_accumulate(
                    &shared_file,
                    &schedule,
                    Some(2),
                    || State {
                        failing: false,
                        exited: &exited,
                    },
                    |_block, state| {
                        let n = classified.fetch_add(1, Ordering::Relaxed);
                        if n == 0 {
                            state.failing = true;
                            assert!(!panic, "first blob panics");
                            return Err(crate::Error::invalid_data("first blob fails"));
                        }
                        if !panic {
                            drop(
                                exited
                                    .1
                                    .wait_while(exited.0.lock().unwrap(), |done| !*done)
                                    .unwrap(),
                            );
                        }
                        Ok(())
                    },
                    |_| {},
                    &crate::host::Host::for_tests().entered(),
                )
            }));
            (outcome, classified.into_inner())
        };

        let (outcome, classified) = run(false);
        let err = outcome
            .expect("an error is returned, not raised")
            .unwrap_err();
        assert!(err.to_string().contains("first blob fails"), "{err}");
        assert!(
            classified <= 2,
            "only the failing blob and a peer's in-flight blob may run; \
             {classified} of {BLOBS} blobs were classified"
        );

        // A panic still propagates through the pool. Do not bound work here:
        // the failing thread may be descheduled or spend time in the panic
        // hook before unwinding raises the stop flag. Test that guard directly
        // below, independently of thread scheduling and panic reporting.
        let payload = run(true).0.expect_err("the panic must still propagate");
        assert_eq!(panic_text(&*payload).as_deref(), Some("first blob panics"));
        let stop = std::sync::atomic::AtomicBool::new(false);
        let outcome = std::panic::catch_unwind(|| {
            let _guard = super::StopOnUnwind(&stop);
            panic!("worker unwinds");
        });
        let payload = outcome.expect_err("the guard's thread unwinds");
        assert_eq!(panic_text(&*payload).as_deref(), Some("worker unwinds"));
        assert!(stop.load(Ordering::Relaxed), "unwinding must stop peers");

        // Paired counterpart: a run that never fails is exhaustive.
        let all = AtomicUsize::new(0);
        super::parallel_classify_accumulate(
            &shared_file,
            &schedule,
            Some(2),
            || 0_usize,
            |_block, seen| {
                *seen += 1;
                Ok(())
            },
            |seen| {
                all.fetch_add(seen, Ordering::Relaxed);
            },
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        assert_eq!(all.into_inner(), BLOBS, "a clean run classifies every blob");
    }

    /// The per-blob pool records its stalls into the set it is given, under
    /// the names `--stalls` reads.
    ///
    /// One worker and more blobs than the descriptor channel holds. The
    /// worker holds its first blob until the dispatcher has found that
    /// channel full and the consumer the result channel empty (each counted
    /// as it enters its blocking path), so both waits are recorded by
    /// construction rather than by a probable schedule. No duration is
    /// asserted, only that a wait was recorded where the pool blocked, and
    /// that a lone worker, which no peer can hold the descriptor lock
    /// against, records no lock wait at all.
    #[test]
    fn the_unordered_pool_records_where_it_blocks() {
        use std::sync::atomic::Ordering::Relaxed;

        let dir = crate::path_guard::tests::scratch();
        let blobs = super::POOL_DESCRIPTOR_CHANNEL_DEPTH + 8;
        let path = write_many_blob_pbf(dir.path(), blobs);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let (schedule, input) =
            super::build_classify_schedule(&path, None, UNCHECKED, &host).unwrap();
        assert_eq!(schedule.len(), blobs);

        let metrics = super::UnorderedPoolMetrics::new();
        let mut merged = 0_usize;
        super::run_unordered_per_blob(
            &input,
            &schedule,
            Some(1),
            || (),
            |_: &mut (), position: usize, _: &[u8]| -> crate::Result<()> {
                if position == 0 {
                    let deadline = std::time::Instant::now() + crate::test_support::OBSERVE_BOUND;
                    assert!(
                        metrics.blocked.wait(deadline, || {
                            metrics.dispatch_send_blocks.load(Relaxed) != 0
                                && metrics.result_recv_blocks.load(Relaxed) != 0
                        }),
                        "the dispatcher or the consumer never blocked"
                    );
                }
                Ok(())
            },
            |_, ()| {
                merged += 1;
                std::ops::ControlFlow::Continue(())
            },
            &host,
            &metrics,
        )
        .unwrap();
        assert_eq!(merged, blobs);

        assert!(metrics.dispatch_send_wait_ns.load(Relaxed) > 0);
        assert!(metrics.result_recv_wait_ns.load(Relaxed) > 0);
        assert_eq!(metrics.desc_lock_wait_ns.load(Relaxed), 0);

        let mut names = Vec::new();
        metrics.for_each(|name, _| names.push(name));
        assert_eq!(
            names,
            [
                "classify_unordered_dispatch_send_wait_ns",
                "classify_unordered_desc_lock_wait_ns",
                "classify_unordered_desc_recv_wait_ns",
                "classify_unordered_result_send_wait_ns",
                "classify_unordered_result_recv_wait_ns",
            ]
        );
    }

    /// The ordered phase merges in schedule order whatever the completion
    /// order, passes each entry's position through, and never lets
    /// classification run more than `window` blobs past the earliest
    /// unmerged one.
    #[test]
    fn ordered_phase_merges_in_schedule_order_within_its_window() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = crate::path_guard::tests::scratch();
        const BLOBS: usize = 40;
        const WINDOW: usize = 4;
        let path = write_many_blob_pbf(dir.path(), BLOBS);
        let (schedule, shared_file) = super::build_classify_schedule(
            &path,
            None,
            UNCHECKED,
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        assert_eq!(schedule.len(), BLOBS);

        let classified = AtomicUsize::new(0);
        let mut merged = Vec::new();
        super::parallel_classify_phase_ordered(
            &shared_file,
            &schedule,
            Some(3),
            std::num::NonZeroUsize::new(WINDOW),
            || (),
            |_block, ()| {
                classified.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            |seq, ()| {
                // Every classified blob was admitted while fewer than
                // `merged.len() + WINDOW` positions were open.
                let seen = classified.load(Ordering::Relaxed);
                assert!(
                    seen <= merged.len() + WINDOW,
                    "{seen} blobs classified with {} merged and a window of {WINDOW}",
                    merged.len()
                );
                merged.push(seq);
                Ok(())
            },
            &crate::host::Host::for_tests().entered(),
        )
        .unwrap();
        assert_eq!(merged, (0..BLOBS).collect::<Vec<_>>());
    }

    /// Every pool of this module locates a failure of the work on one blob
    /// with the input's path, the blob's ordinal in the file and its frame
    /// offset - the location the header walker stamps - and leaves a
    /// cancellation unlocated.
    #[test]
    #[allow(clippy::too_many_lines)] // one case per pool, each with its own setup
    fn every_pool_locates_a_blob_failure_with_file_ordinal_and_offset() {
        let dir = crate::path_guard::tests::scratch();
        const BLOBS: usize = 6;
        let path = write_many_blob_pbf(dir.path(), BLOBS);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let (schedule, input) =
            super::build_classify_schedule(&path, None, UNCHECKED, &host).unwrap();
        assert_eq!(schedule.len(), BLOBS);
        // Fail on the blob holding node 4: schedule position 3, file blob 4
        // (blob 0 is the OSMHeader).
        let target = schedule[3];
        assert_eq!(target.blob_index(), Some(4));
        let fails_on_target = |block: &crate::PrimitiveBlock| -> crate::Result<()> {
            let hit = block.elements_skip_metadata().any(|e| match e {
                crate::Element::Node(n) => n.id() == 4,
                crate::Element::DenseNode(n) => n.id() == 4,
                _ => false,
            });
            if hit {
                Err(crate::Error::invalid_data("forced failure"))
            } else {
                Ok(())
            }
        };
        let check = |name: &str, err: crate::Error| {
            assert_eq!(err.source_path(), Some(path.as_path()), "{name}: {err}");
            assert_eq!(err.blob_index(), Some(4), "{name}: {err}");
            assert_eq!(
                err.byte_offset().map(|o| o.0),
                Some(target.frame_start()),
                "{name}: {err}"
            );
            let text = err.report();
            assert!(
                text.contains(&path.display().to_string()) && text.contains("blob 4"),
                "{name}: {text}"
            );
        };

        let err = super::parallel_classify_phase(
            &input,
            &schedule,
            Some(2),
            || (),
            |block, ()| fails_on_target(block),
            |_, ()| {},
            &host,
        )
        .unwrap_err();
        check("phase", err);

        let err = super::parallel_classify_phase_ordered(
            &input,
            &schedule,
            Some(2),
            std::num::NonZeroUsize::new(2),
            || (),
            |block, ()| fails_on_target(block),
            |_, ()| Ok(()),
            &host,
        )
        .unwrap_err();
        check("ordered", err);

        let err = super::parallel_classify_accumulate(
            &input,
            &schedule,
            Some(2),
            || (),
            |block, ()| fails_on_target(block),
            |()| {},
            &host,
        )
        .unwrap_err();
        check("accumulate", err);

        let err = super::parallel_project_accumulate(
            &input,
            &schedule,
            Some(2),
            || (),
            |buffer, ()| fails_on_target(&buffer.block()?),
            |()| {},
            &host,
        )
        .unwrap_err();
        check("accumulate projection", err);

        // The raw pool hands over bytes; fail on the target's position by
        // the payload length the schedule recorded for it.
        let err = super::parallel_scan_blobs_raw(
            &input,
            &schedule[3..4],
            Some(1),
            || (),
            |_position, _bytes, (), _gate| Err(crate::Error::invalid_data("forced failure")),
            |_, ()| {},
            &host,
        )
        .unwrap_err();
        check("raw", err);

        // A failed pread of a payload that is not there: the I/O error is
        // located the same way.
        let missing = [ScheduledBlob::at(1 << 40, 16)];
        let err = super::parallel_classify_phase(
            &input,
            &missing,
            Some(1),
            || (),
            |_block, ()| Ok(()),
            |_, ()| {},
            &host,
        )
        .unwrap_err();
        assert_eq!(err.source_path(), Some(path.as_path()), "{err}");
        assert_eq!(err.byte_offset().map(|o| o.0), Some((1 << 40) - 4), "{err}");

        // A cancellation is not a fault of the input.
        let cancelled_owner = crate::host::Host::for_tests();
        let cancelled = cancelled_owner.entered();
        let err = super::parallel_classify_phase(
            &input,
            &schedule,
            Some(1),
            || (),
            |_block, ()| -> crate::Result<()> {
                cancelled.invocation.cancel();
                cancelled.invocation.check()
            },
            |_, ()| {},
            &host,
        )
        .unwrap_err();
        assert!(err.is_cancelled());
        assert_eq!(err.source_path(), None, "{err}");
    }

    #[test]
    fn willneed_prefetch_defaults_to_coalesced_schedule() {
        let schedule = [ScheduledBlob::at(100, 20), ScheduledBlob::at(144, 5)];

        let prefetch = WillneedPrefetch::new(&schedule, &crate::host::Call::detached());

        assert_eq!(prefetch.ranges, vec![(100, 49)]);
        assert_eq!(prefetch.next_range, 0);
        assert_eq!(prefetch.next_offset, 0);
    }

    #[test]
    fn willneed_ranges_coalesce_abutting_body_ranges() {
        let schedule = [
            ScheduledBlob::at(100, 20),
            ScheduledBlob::at(120, 30),
            ScheduledBlob::at(5_000, 5),
        ];

        assert_eq!(
            coalesce_willneed_ranges(&schedule),
            vec![(100, 50), (5_000, 5)]
        );
    }

    #[test]
    fn willneed_ranges_coalesce_realistic_blob_header_gaps() {
        let schedule = [
            ScheduledBlob::at(100, 20),
            // Real PBF payloads have a four-byte header length plus the
            // BlobHeader between bodies. These represent 24- and 4096-byte
            // gaps, both intentionally bridged by the prefetch range.
            ScheduledBlob::at(144, 5),
            ScheduledBlob::at(4_245, 10),
            ScheduledBlob::at(8_352, 10),
        ];

        assert_eq!(
            coalesce_willneed_ranges(&schedule),
            vec![(100, 4_155), (8_352, 10)]
        );
    }
}
