//! Types shared between the scanner, worker pool, and drain actor of the
//! descriptor-first streaming pipeline.
//!
//! The scanner emits one [`BlobDescriptor`] per OsmData blob via a
//! [`ScannedBlob`] message, tagging each as either a fast-path passthrough
//! (bypasses the worker pool entirely - drain receives it directly) or an
//! overlap candidate (routes to the worker pool for decompress + precise
//! check + maybe rewrite).
//!
//! Workers emit [`DrainItem`]s after processing candidates: indexed false
//! positives become `CopyRange` items (`OwnedBytes` under `--direct-io`
//! output), unindexed ones reframed `OwnedBytes`, and true overlaps
//! rewritten blocks. Under `--direct-io` output,
//! passthrough descriptors also route through workers so they can pread the
//! full frame bytes and emit `OwnedBytes`.
//!
//! The drain actor consumes a unified [`DrainItem`] stream (scanner's
//! passthrough stream + worker outputs merged into an unbounded reorder
//! buffer keyed by global seq) and produces the output PBF in file order.

use crate::ElementKind;
use crate::blob_meta::BlobIndex;

/// How untouched (non-overlapping) blobs travel from the input to the output.
///
/// Decided once in `apply_changes_to` from the output backend's
/// `supports_copy_range()` and handed to the scanner, the worker pool and the
/// drain, so the three cannot disagree. `T` is whatever the stage needs on the
/// splice route: the scanner's `drain_tx` sender, the drain's input file, or
/// `()` for the workers, which only need to know which route they are on.
#[derive(Clone, Copy)]
pub(super) enum Route<T> {
    /// Kernel-space splice: the scanner sends `DrainItem::CopyRange` straight
    /// to the drain, and the drain coalesces adjacent ranges into
    /// `write_raw_copy` calls.
    Splice(T),
    /// Owned bytes: the backend that cannot splice (`Direct`).
    /// Passthroughs go through the worker pool,
    /// which preads the full frame and emits `DrainItem::OwnedBytes`.
    Owned,
}

impl<T> Route<T> {
    /// True on the splice route.
    pub(super) fn is_splice(&self) -> bool {
        matches!(self, Self::Splice(_))
    }
}

/// Per-blob metadata produced by the scanner from a single `HeaderWalker`
/// probe. Workers pread the compressed body from
/// `(frame_start + blob_offset, data_size)` only for `Candidate`
/// descriptors; `Passthrough` descriptors never have their body read in
/// userspace (the kernel copies them via `copy_file_range`).
///
/// Under `--direct-io` output, passthrough still needs body bytes because
/// `copy_file_range` is incompatible with the backend; workers pread the
/// **full framed bytes** from `(frame_start, frame_len)` and emit an
/// [`DrainItem::OwnedBytes`] carrying the complete frame, so the
/// drain can forward it without re-framing.
pub(super) struct BlobDescriptor {
    /// Monotonic sequence number assigned by the scanner in file order.
    /// The drain's reorder buffer keys on this.
    pub seq: u64,
    /// The blob's file-wide ordinal as counted by the header walker (the
    /// OsmHeader blob is blob 0, so this is not `seq`). Error provenance.
    pub blob_index: u64,
    /// Byte offset of the 4-byte length prefix at the start of the frame.
    pub frame_start: u64,
    /// Total framed bytes: `4 + header_len + data_size`.
    pub frame_len: usize,
    /// Byte offset within the frame where the Blob protobuf starts
    /// (equivalently, `4 + header_len`). Used by workers to compute the
    /// pread target for the compressed body.
    pub blob_offset: usize,
    /// Size of the Blob protobuf payload in bytes.
    pub data_size: usize,
    /// Element kind from indexdata. A placeholder `Node` on an unindexed
    /// blob (`--force`), which the worker replaces from the decompressed
    /// payload.
    pub kind: ElementKind,
    /// Inclusive `(min_id, max_id)` from indexdata. `None` on an unindexed
    /// blob until the worker derives it from the payload.
    pub id_range: Option<(i64, i64)>,
    /// The indexdata the input blob carries, if any. `None` on an unindexed
    /// blob (`--force`); only a descriptor with one may become a
    /// [`DrainItem::CopyRange`], since that copies the input header as-is.
    pub index: Option<BlobIndex>,
    // No tagdata: a passthrough copies the input frame with its header, and
    // a rewrite or reframe derives its own, so the scanner skips field 4.
}

/// Scanner routing decision: based on `id_range` overlap against the OSC
/// `DiffRanges`, either send to the worker pool for precise check or to
/// the drain directly as a passthrough.
pub(super) enum ScannedBlob {
    /// Overlap candidate. Dispatched to the worker pool.
    Candidate(BlobDescriptor),
    /// No overlap, indexed. Fast-path - bypasses the worker pool.
    ///
    /// Under splice-capable output backends (buffered / io_uring), the
    /// drain forwards this directly as `DrainItem::CopyRange`.
    /// Under `--direct-io`, the scanner routes this through the worker
    /// pool instead (workers pread the full frame and emit
    /// [`DrainItem::OwnedBytes`]).
    Passthrough(BlobDescriptor),
}

/// Unified drain input. Arrives from two sources:
/// - Scanner's passthrough stream (splice-capable backends) emits
///   [`DrainItem::CopyRange`].
/// - Workers emit [`DrainItem::CopyRange`] for indexed false positives on
///   the splice route, [`DrainItem::OwnedBytes`] for every indexed
///   passthrough on the owned route (`--direct-io`) and for reframed
///   unindexed blobs on either route, and [`DrainItem::Rewritten`] for
///   actual rewrites.
///
/// The drain's reorder buffer keys on `seq` and processes items in file
/// order. Handles type transitions, gap creates, passthrough coalescing,
/// and writer submission from this unified stream.
pub(super) enum DrainItem {
    /// Raw frame bytes at `(frame_start, frame_len)` in the input file.
    /// Drain extends a contiguous-range coalescer; flushes as one queued
    /// range copy when the next item breaks the run (type
    /// transition, gap create, rewrite, or buffer cap).
    CopyRange {
        seq: u64,
        frame_start: u64,
        frame_len: usize,
        kind: ElementKind,
        id_range: (i64, i64),
        elements: CopiedElements,
    },
    /// A complete frame held in memory, which the drain writes via
    /// its passthrough chunk buffer. Two producers, both workers:
    ///
    /// - On the owned route (`--direct-io`), an indexed blob that leaves
    ///   unchanged - a scanner passthrough, a precise-check false positive,
    ///   or a way blob a refresh scan found clean - as the frame the worker
    ///   read (`verbatim`). This is the owned route's `CopyRange`.
    /// - On either route, an unindexed blob (`--force`) the diff leaves
    ///   alone, its original body under a rebuilt header carrying the
    ///   sidecars derived from its payload (not `verbatim`).
    ///
    /// The drain credits `elements` as it does a `CopyRange`'s, so the stats
    /// do not depend on the route.
    OwnedBytes {
        seq: u64,
        frame_bytes: Vec<u8>,
        kind: ElementKind,
        id_range: (i64, i64),
        elements: CopiedElements,
        /// The bytes are the input blob's own indexed frame, unchanged: the
        /// drain counts the blob as an index hit, as it counts a
        /// `CopyRange`.
        verbatim: bool,
    },
    /// Rewritten blob, with each output block already framed by the
    /// worker (compression + protobuf framing applied in-line via
    /// `frame_blob_pipelined`). The drain batches consecutive frames
    /// for the writer, bypassing its per-block framing dispatch.
    Rewritten {
        seq: u64,
        /// The output blocks' frames, in output order.
        frames: RewrittenFrames,
        kind: ElementKind,
        /// The input blob's range, verified exact by the rewrite's walk (or
        /// derived from an unindexed payload), not the output blocks'.
        id_range: (i64, i64),
        /// The input blob's first element, whether or not the rewrite kept
        /// it (see [`Placement::first`]).
        observed_first: i64,
        stats: super::stats::ElementCounts,
    },
    /// An unindexed input blob (`--force`) whose payload holds no element.
    /// No index can describe it, so it is left out of the output rather
    /// than copied unindexed, as plain `cat` does. It still holds its seq
    /// so the reorder buffer advances, but it has no kind: it must not
    /// move the drain's type transitions, gap creates or order watermark.
    Omitted { seq: u64 },
}

/// What is known of the elements of a blob that is copied. The one place that
/// says whether a worker decoded it, for the blob's placement and for the
/// statistics alike.
#[derive(Clone, Copy, Debug)]
pub(super) enum CopiedElements {
    /// A worker decoded the blob and found nothing to change. `first` is its
    /// first element (see [`Placement::first`]), and `count` was counted, or is
    /// the blob's claim after a complete walk has held it exact.
    Counted { first: i64, count: u64 },
    /// No one decoded it: `count` is what its indexdata claims, believed. The
    /// rest says where the blob is, for the refusal of claims that do not add up.
    Claimed {
        count: u64,
        blob_index: u64,
        frame_start: u64,
    },
}

impl CopiedElements {
    fn first(&self) -> Option<i64> {
        match self {
            Self::Counted { first, .. } => Some(*first),
            Self::Claimed { .. } => None,
        }
    }
}

/// A rewritten blob's frames: held in the item, or streamed by its worker.
pub(super) enum RewrittenFrames {
    /// Each output block's frame with the block's kind, in output order:
    /// every blob whose rewrite fit its blocks and stayed within
    /// `APPLY_CHANGES_REWRITE_RETAIN_BYTES`, which is every blob of real
    /// data.
    Held(Vec<(ElementKind, Vec<u8>)>),
    /// A blob whose output overflowed a block or the retention threshold:
    /// its worker writes the blob again once the item is sent and sends
    /// each frame here as it is framed, then [`StreamMsg::End`]
    /// (`overflow.rs`). The drain reads it when the item is the head, so
    /// at most the channel's capacity of frames is in flight. The worker
    /// keeps the sender until it has published any failure (`run_workers`),
    /// so a stream that closes without `End` always has a published cause.
    Stream(std::sync::mpsc::Receiver<StreamMsg>),
}

/// One message of a [`RewrittenFrames::Stream`].
pub(super) enum StreamMsg {
    /// One output block's frame.
    Frame(Vec<u8>),
    /// The blob's last frame has been sent.
    End,
}

/// What the drain channel carries: a blob's [`DrainItem`], or the scanner's
/// one control message.
pub(super) enum DrainMessage {
    Item(DrainItem),
    /// Under `--locations-on-ways`, sent once by the scanner, at its first
    /// way or relation descriptor or at end of input: every node descriptor
    /// it dispatched before this has a seq below `node_end_seq` (zero when
    /// there were none). The drain acts on it on receipt, outside seq order:
    /// it is never buffered, counted or given a seq. Once the drain has
    /// processed every seq below it, the node phase is complete on sorted
    /// input and the coordinate map can be published. (On unsorted input a
    /// node descriptor after a way is dispatched past the boundary, misses
    /// publication, and is refused later by the drain's output-order guard.) It travels on the drain channel
    /// itself, so the drain learns it from the one receive it already
    /// blocks on, instead of polling a second channel.
    NodeBoundary {
        node_end_seq: u64,
    },
    /// Carries nothing: a producer failure was published or the invocation
    /// was cancelled ([`DrainWake`]). The drain checks both after every
    /// receive, so a wake only has to end the one it is blocked in.
    Wake,
}

/// An owning drain sender. Every producer holds the drain channel through
/// one of these, never through a bare `SyncSender` clone, so a [`DrainWake`]
/// (a `Weak` to the same sender) reaches the drain exactly while any
/// producer can still send, and does not hold the channel open itself.
pub(super) type DrainTx = std::sync::Arc<std::sync::mpsc::SyncSender<DrainMessage>>;

/// Ends a drain receive that nothing else would end: a failed worker never
/// delivers its seq while the scanner sits in its barrier wait and the
/// surviving workers idle on the candidate channel, and a cancellation trips
/// a token nobody is checking. Never blocks: a full channel already holds a
/// message the drain will receive, after which it checks failure and token.
#[derive(Clone)]
pub(super) struct DrainWake(std::sync::Weak<std::sync::mpsc::SyncSender<DrainMessage>>);

impl DrainWake {
    pub(super) fn new(tx: &DrainTx) -> Self {
        Self(std::sync::Arc::downgrade(tx))
    }

    /// No-op once every producer has dropped its sender: the drain then
    /// wakes on the disconnect.
    pub(super) fn wake(&self) {
        if let Some(tx) = self.0.upgrade() {
            drop(tx.try_send(DrainMessage::Wake));
        }
    }
}

impl BlobDescriptor {
    /// Convert this descriptor into a [`DrainItem::CopyRange`] for the
    /// scanner's fast-path. Returns `None` when the descriptor lacks
    /// indexdata (only indexed blobs can take the splice fast-path).
    pub(super) fn into_drain_copy_range(self) -> Option<DrainItem> {
        self.take_copy_range(None)
    }

    /// Convert an indexed descriptor into a [`DrainItem::CopyRange`]: the
    /// drain splices the raw frame via `copy_file_range`, header included.
    /// `observed_first` is as in [`Self::copied_elements`].
    ///
    /// `None` when the descriptor carries no indexdata. Copying such a frame
    /// would put an unindexed blob in the output beside the indexed ones the
    /// rewrites produce, a partially indexed file every command but `cat`
    /// refuses; the worker reframes it with an index derived from the
    /// payload instead.
    pub(super) fn take_copy_range(&self, observed_first: Option<i64>) -> Option<DrainItem> {
        let index = self.index?;
        let id_range = self.id_range.unwrap_or((index.min_id, index.max_id));
        Some(DrainItem::CopyRange {
            seq: self.seq,
            frame_start: self.frame_start,
            frame_len: self.frame_len,
            kind: self.kind,
            id_range,
            elements: self.copied_elements(&index, observed_first),
        })
    }

    /// What is known of the elements of this blob, whose claim is `index`, when
    /// it is copied. `observed_first` is the first element of a blob a worker
    /// decoded, whose claim, `count` included, its complete walk has held exact;
    /// `None` when no one decoded it.
    pub(super) fn copied_elements(
        &self,
        index: &BlobIndex,
        observed_first: Option<i64>,
    ) -> CopiedElements {
        let count = index.count;
        match observed_first {
            Some(first) => CopiedElements::Counted { first, count },
            None => CopiedElements::Claimed {
                count,
                blob_index: self.blob_index,
                frame_start: self.frame_start,
            },
        }
    }
}

/// Where a blob sits in the output's type and ID order, for the drain's
/// type transitions, gap creates, upsert cursor and order guard.
#[derive(Clone, Copy, Debug)]
pub(super) struct Placement {
    pub(super) kind: ElementKind,
    /// The blob's numeric `(min_id, max_id)`: its claim, verified exact
    /// when the blob was decoded. Its OSM-order last key is the blob's last
    /// element for every sign layout (positives sort last and the maximum
    /// is present; an all-negative range ends at its minimum).
    pub(super) id_range: (i64, i64),
    /// The blob's first element in OSM order, known when a worker decoded
    /// it. The range alone cannot name it for a mixed-sign range (`[-5, 1]`
    /// may or may not hold 0 and -1), so without it the drain falls back on
    /// conservative bounds that disagree with each other: 0 for gap creates
    /// and the inline slice, the minimum for the order guard. Those let a
    /// neighbour's upsert be written twice and hide an element sorting
    /// before the previous blob's last; the observed first does neither.
    pub(super) first: Option<i64>,
}

impl Placement {
    /// The bound gap creates are emitted below: the observed first element,
    /// else the range's conservative OSM-order first ID.
    pub(super) fn gap_bound(&self) -> i64 {
        let (min_id, max_id) = self.id_range;
        self.first
            .unwrap_or_else(|| crate::osm_id::blob_osm_first_id(min_id, max_id))
    }

    /// The first key the order guard checks: the observed first element,
    /// else the smallest key the range proves present
    /// (`osm_id::blob_osm_present_first_key`).
    pub(super) fn order_first_key(&self) -> crate::osm_id::OsmIdKey {
        let (min_id, max_id) = self.id_range;
        self.first.map_or_else(
            || crate::osm_id::blob_osm_present_first_key(min_id, max_id),
            crate::osm_id::osm_id_key,
        )
    }
}

impl DrainItem {
    /// The seq this item is keyed on in the reorder buffer.
    pub(super) fn seq(&self) -> u64 {
        match self {
            DrainItem::CopyRange { seq, .. }
            | DrainItem::OwnedBytes { seq, .. }
            | DrainItem::Rewritten { seq, .. }
            | DrainItem::Omitted { seq } => *seq,
        }
    }

    /// Where this blob sits in the output's type and ID order: its element
    /// kind (Node → Way → Relation boundaries drive flushes of pending
    /// upserts), its OSM ID range and, when decoded, its first element (gap
    /// creates before it, the order watermark). `None` for
    /// [`DrainItem::Omitted`], which writes nothing.
    pub(super) fn placement(&self) -> Option<Placement> {
        match self {
            DrainItem::CopyRange {
                kind,
                id_range,
                elements,
                ..
            }
            | DrainItem::OwnedBytes {
                kind,
                id_range,
                elements,
                ..
            } => Some(Placement {
                kind: *kind,
                id_range: *id_range,
                first: elements.first(),
            }),
            DrainItem::Rewritten {
                kind,
                id_range,
                observed_first,
                ..
            } => Some(Placement {
                kind: *kind,
                id_range: *id_range,
                first: Some(*observed_first),
            }),
            DrainItem::Omitted { .. } => None,
        }
    }

    /// Approximate retained byte cost for reorder high-water accounting.
    /// This is telemetry, not an admission permit or a memory bound.
    /// CopyRange descriptors are small; Rewritten carries
    /// the full re-encoded payload; OwnedBytes carries the compressed
    /// frame.
    pub(super) fn byte_cost(&self) -> usize {
        use crate::tunables::DESCRIPTOR_OVERHEAD;
        match self {
            DrainItem::CopyRange { .. } => DESCRIPTOR_OVERHEAD,
            DrainItem::OwnedBytes { frame_bytes, .. } => DESCRIPTOR_OVERHEAD + frame_bytes.len(),
            DrainItem::Rewritten { frames, .. } => {
                DESCRIPTOR_OVERHEAD
                    + match frames {
                        RewrittenFrames::Held(chunks) => {
                            chunks.iter().map(|(_, chunk)| chunk.len()).sum::<usize>()
                        }
                        // Its frames are not held by the item.
                        RewrittenFrames::Stream(_) => 0,
                    }
            }
            DrainItem::Omitted { .. } => DESCRIPTOR_OVERHEAD,
        }
    }
}
