//! Merge-joins for sorted PBF operations, used by `diff` and
//! `derive_changes`.
//!
//! [`block_pair_merge_phase`] is the blob-level merge over two indexed
//! inputs, run once per work unit (an OSM-order key [`Window`] of one kind
//! and the in-memory [`Frame`]s of both inputs that intersect it, read in
//! file order from each input's [`BlobCursor`] stream; see
//! `super::units`). [`stream_merge_phase`] is the
//! element-level merge over two [`StreamingBlocks`] cursors, for inputs
//! without indexdata. Both hand the caller borrowed elements through the
//! same [`BlockMergeAction`] variants to one [`MergeSink`] per command, so
//! an element prints the same way whichever path found it.

use super::view::{BlockView, MetadataCursor, Pair, Row, Rows};
use crate::ElementKind;
use crate::osm_id::OsmIdKey;
use crate::owned::TypeFilter;
use crate::read::block::{BlockBuffer, DiffContentBlock, validate_diff_content};
use crate::read::input::PinnedInput;
use crate::read::pipeline::pair::{self, LocatedBlock, OrderedBlocks, RangeRead};
use crate::{Element, PrimitiveBlock};
use std::collections::VecDeque;
use std::sync::Arc;

use crate::error::{Location, Result};

// ---------------------------------------------------------------------------
// StreamingBlocks - block-level cursor with stashing
// ---------------------------------------------------------------------------

/// Block source shared across all type phases of a streaming merge-join over
/// an input without indexdata.
///
/// Without indexdata a block's kind is known only once it is decoded, so
/// every block of the file is decompressed and parsed, whatever the caller
/// selects: that is what lets a block of an earlier kind turning up late be
/// refused instead of lost. What a caller does not select is classified and
/// dropped without converting its elements ([`StreamingBlocks::skip_kind`]).
/// A block of a later kind than the running phase is stashed for the phase
/// or skip that takes it next, which classifies it again.
pub(crate) struct StreamingBlocks<'a> {
    reader: OrderedBlocks<'a>,
    /// Captured once; failures are located with the blob's true index and
    /// offset in this input.
    source: Option<std::sync::Arc<std::path::Path>>,
    stashed: Option<Arc<LocatedBlock>>,
    /// Lookahead handed back by the range planner before a serial suffix.
    replay: VecDeque<Arc<LocatedBlock>>,
    deferred: Option<crate::Error>,
    replay_cut: Option<u64>,
    /// `(blob index, offset)` of the block read last. The stash, when there
    /// is one, is that block, and so is any block being classified or
    /// converted, so errors about a block are located here.
    last_blob: (Option<u64>, Option<crate::blob::ByteOffset>),
    /// Kind ordinal and key of the last element converted, for the element
    /// order check of the selected kinds.
    last_element: Option<(u8, crate::osm_id::OsmIdKey)>,
}

impl StreamingBlocks<'_> {
    /// Open and check both headers in cursor order before the readers start.
    pub(crate) fn with_pair<T>(
        old: &PinnedInput,
        new: &PinnedInput,
        direct_io: bool,
        jobs: usize,
        range_kinds: TypeFilter,
        host: &crate::host::Entered<'_>,
        consume: impl for<'feed> FnOnce(
            &mut StreamingBlocks<'feed>,
            &mut StreamingBlocks<'feed>,
        ) -> Result<T>,
    ) -> Result<T> {
        let open = |source: &PinnedInput| {
            let mut reader = crate::blob::BlobReader::open_in(source, direct_io, host)?;
            reader.set_parse_indexdata(true);
            reader.leading_header()?;
            // After the leading header, frames of unknown type carry no
            // elements: passed by their extent, as the indexed arm's cursor
            // passes them.
            reader.set_unknown_frames(crate::blob::UnknownFrames::Pass);
            Ok::<_, crate::Error>(reader)
        };
        let readers = [open(old)?, open(new)?];
        let [old_source, new_source] = readers.each_ref().map(|reader| reader.source().cloned());
        pair::run(readers, jobs, range_kinds, host, |[old, new]| {
            let make = |reader, source| StreamingBlocks {
                reader,
                source,
                stashed: None,
                replay: VecDeque::new(),
                deferred: None,
                replay_cut: None,
                last_blob: (None, None),
                last_element: None,
            };
            consume(&mut make(old, old_source), &mut make(new, new_source))
        })
    }

    fn next_block(&mut self) -> Result<Option<Arc<LocatedBlock>>> {
        let next = if let Some(block) = self.replay.pop_front() {
            Some(block)
        } else if let Some(err) = self.deferred.take() {
            return Err(err);
        } else if let Some(block) = self.stashed.take() {
            Some(block)
        } else {
            self.reader.next_block()?.map(Arc::new)
        };
        if let Some(block) = &next {
            self.last_blob = (block.index, block.offset);
        }
        Ok(next)
    }

    /// Speculative range reads have no externally visible effects. Put any
    /// refusal back at its block position for the serial merge to encounter.
    pub(crate) fn plan_block(&mut self, kind: ElementKind) -> PlannedBlock {
        loop {
            // The preceding phase may already have pulled this phase's
            // first block. Process it before asking the reader for more.
            let read = match self.stashed.take() {
                Some(block) => Ok(RangeRead::Block(block)),
                None => self.reader.next_for_range(),
            };
            let block = match read {
                Ok(RangeRead::Block(block)) => block,
                Ok(RangeRead::End) => return PlannedBlock::End,
                Ok(RangeRead::Warning) => return PlannedBlock::Serial,
                Err(err) => {
                    self.deferred = Some(err);
                    return PlannedBlock::Serial;
                }
            };
            let kinds = block.block.element_kinds();
            if kinds.is_empty() {
                continue;
            }
            match kinds.single() {
                Some(found) if found == kind => return PlannedBlock::Block(block),
                Some(found) if found > kind => {
                    self.stashed = Some(block);
                    return PlannedBlock::End;
                }
                _ => {
                    self.replay.push_back(block);
                    return PlannedBlock::Serial;
                }
            }
        }
    }

    pub(crate) fn replay_range(
        &mut self,
        mut blocks: VecDeque<Arc<LocatedBlock>>,
        cut: Option<u64>,
    ) {
        self.replay_cut = cut;
        blocks.append(&mut self.replay);
        self.replay = blocks;
    }

    /// Locate an error at the block read last.
    #[cold]
    fn locate(&self, err: crate::Error) -> crate::Error {
        err.locate(crate::error::Location::new(
            self.source.as_ref(),
            self.last_blob.0,
            self.last_blob.1,
        ))
    }

    /// Read past every block of `kind`, a kind the caller excludes, up to
    /// the first block of a later kind (stashed) or the end of the file.
    ///
    /// Each block is classified by the element kinds it actually yields,
    /// never by [`PrimitiveBlock::block_type`], which reads only the first
    /// field of each group: a group starting with a way and holding a node
    /// after it classifies as ways, and dropping it as a way block would lose
    /// the node. So a block of `kind` alone is dropped; an empty one is
    /// neutral; a later kind ends the skip; an earlier kind, or a block
    /// holding several, is refused as unsorted - the same verdicts the
    /// selected phases give, so no element of a selected kind can leave the
    /// stream unseen.
    ///
    /// A dropped block is classified by the kinds its validation counted;
    /// its elements are never compared or printed, so element-level faults (a tag or role whose
    /// string index is out of range) and the order of elements within an
    /// excluded kind go unchecked: they cannot change an answer about the
    /// selected kinds. Decompression and block parsing still run
    /// on every block, because without indexdata they are the only way to
    /// know where a kind ends.
    pub(crate) fn skip_kind(&mut self, kind: ElementKind) -> Result<()> {
        loop {
            let Some(block) = self.next_block()? else {
                return Ok(());
            };
            let kinds = block.block.element_kinds();
            if kinds.is_empty() {
                continue;
            }
            match kinds.single() {
                Some(k) if k == kind => {}
                Some(k) if k > kind => {
                    self.stashed = Some(block);
                    return Ok(());
                }
                Some(k) => return Err(self.locate(unsorted_block(k, kind))),
                None => return Err(self.locate(mixed_block())),
            }
        }
    }

    /// The next block of the phase's `kind`, or `None` when this side's
    /// phase is over (end of file, or the first block of a later kind,
    /// stashed for the phase or skip that takes it next).
    ///
    /// Every block is classified by the element kinds it actually yields
    /// ([`PrimitiveBlock::element_kinds`]; see
    /// [`StreamingBlocks::skip_kind`] for why the block type cannot decide):
    /// no elements is skipped, `kind` alone is taken, a later kind is
    /// stashed and ends the phase, an earlier kind or several kinds is
    /// refused as unsorted. So a block of one kind is taken whatever its
    /// groups' first fields say (dense and plain node groups side by side,
    /// an empty dense group beside ways), and a block of several is refused
    /// before any of its elements reaches the merge.
    fn next_phase_block(&mut self, kind: ElementKind) -> Result<Option<Arc<LocatedBlock>>> {
        loop {
            let Some(block) = self.next_block()? else {
                return Ok(None);
            };
            let kinds = block.block.element_kinds();
            if kinds.is_empty() {
                continue;
            }
            match kinds.single() {
                Some(k) if k == kind => return Ok(Some(block)),
                Some(k) if k > kind => {
                    self.stashed = Some(block);
                    return Ok(None);
                }
                Some(k) => return Err(self.locate(unsorted_block(k, kind))),
                None => return Err(self.locate(mixed_block())),
            }
        }
    }

    /// Check an element just pulled from this side's current block before
    /// the merge may look at it: it must be of the phase's `kind` (anything
    /// else is the mixed-block error), and it must not go backwards in OSM
    /// order within the kind. An equal id passes, as in the blob-order
    /// checks (duplicates are a separate concern). Without indexdata this is
    /// the only order evidence the stream has, and a merge over a backwards
    /// stream pairs the wrong elements.
    fn admit<'b>(&mut self, element: Element<'b>, kind: ElementKind) -> Result<Element<'b>> {
        if element.kind() != kind {
            return Err(self.locate(mixed_block()));
        }
        let id = element.id();
        let key = crate::osm_id::osm_id_key(id);
        let ordinal = kind.ordinal();
        if let Some((last_kind, last_key)) = self.last_element
            && last_kind == ordinal
            && key < last_key
        {
            return Err(self.locate(crate::error::new_unsorted(format!(
                "streaming merge-join: {} {} follows {} {}. The input's header claims \
                 Sort.Type_then_ID but its elements are not in canonical order.",
                kind.as_str(),
                id,
                kind.as_str(),
                crate::osm_id::osm_id_from_key(last_key),
            ))));
        }
        self.last_element = Some((ordinal, key));
        Ok(element)
    }
}

pub(crate) enum PlannedBlock {
    Block(Arc<LocatedBlock>),
    End,
    Serial,
}

/// A block holding more than one kind, in a merge that requires one kind per
/// block. Consuming it in one phase would discard its other-kind elements for
/// good: the block is gone by the time the later phase for its kind runs, and
/// a partially-consumed block cannot be stashed. This used to be waved
/// through with a comment calling it "acceptable lossy behavior", which made
/// a mixed block silently shorten the diff.
fn mixed_block() -> crate::Error {
    crate::error::new_unsorted(
        "streaming merge-join: input contains a mixed-type block, so elements \
         of a later type would be consumed and discarded by an earlier phase. \
         This merge requires Sort.Type_then_ID input with one element type per \
         block.",
    )
}

/// A block of an earlier kind than the phase or skip running. It used to be
/// stashed like a later kind's block and then dropped when no later phase
/// wanted it, so a node block after the ways vanished from the comparison.
fn unsorted_block(found: ElementKind, phase: ElementKind) -> crate::Error {
    crate::error::new_unsorted(format!(
        "streaming merge-join: found a {} block during the {} phase. The input's header \
         claims Sort.Type_then_ID but its blobs are not in canonical order (nodes, then \
         ways, then relations).",
        found.as_str(),
        phase.as_str(),
    ))
}

// ---------------------------------------------------------------------------
// Element-level streaming merge (inputs without indexdata)
// ---------------------------------------------------------------------------

/// Pull the next element of one side, refilling its block as needed, and
/// admit it ([`StreamingBlocks::admit`]). `None` once this side's phase is
/// over, which also sets `ended` so the phase never asks this side again.
///
/// A macro rather than a function because the side's block and the
/// iterator borrowing it are separate locals of [`stream_merge_phase`]: the
/// block is replaced while the other side's iterator, borrowing the other
/// side's block, stays alive. On every path below, `$iter` and `$head` are
/// written before they are read again once `$block` is reassigned, which is
/// what lets the borrow checker see that no borrow of the old block
/// survives its replacement. The exhausted block is dropped before the next
/// one is pulled, so a cursor holds only one block outside read-ahead.
macro_rules! pull_head {
    ($src:expr, $block:ident, $iter:ident, $ended:ident, $kind:expr) => {
        loop {
            if let Some(it) = $iter.as_mut()
                && let Some(element) = it.next()
            {
                let element = $src.admit(element, $kind)?;
                if let Some(cut) = $src.replay_cut {
                    if crate::osm_id::osm_id_ordinal(element.id()) < cut {
                        continue;
                    }
                    $src.replay_cut = None;
                }
                break Some(element);
            }
            drop($block.take());
            $block = $src.next_phase_block($kind)?;
            $iter = $block.as_ref().map(|block| block.block.elements());
            if $iter.is_none() {
                $src.replay_cut = None;
                $ended = true;
                break None;
            }
        }
    };
}

/// Run one type phase of the element-level merge over two inputs without
/// indexdata, handing each element to `on_action` borrowed, through the
/// same [`BlockMergeAction`] element variants [`block_pair_merge_phase`]
/// emits (never the blob variants: without indexdata no block's range is
/// known before it is decoded).
///
/// Each side holds its current decoded block and one validated head
/// element. A head is pulled only when the side has none, and is admitted
/// (kind and order checks) before the merge compares it, so nothing the
/// checks would refuse can influence what is emitted. "No head" has two
/// states, needs-refill and phase-ended; once a side's phase has ended
/// (end of file, or a later kind's block stashed) it is never asked again in
/// this phase, so the stashed block is not reclassified per remaining
/// element of the other side.
///
/// Outside read-ahead, only the current block of each side is held. The
/// merge compares and prints borrowed elements straight from it. A failure
/// found mid-block (a wrong-kind element, a backwards id) surfaces after
/// the earlier elements of that block were handed to `on_action`; the run
/// still fails.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn stream_merge_phase(
    old_src: &mut StreamingBlocks<'_>,
    new_src: &mut StreamingBlocks<'_>,
    kind: ElementKind,
    sink: &mut impl MergeSink,
) -> Result<()> {
    let equality = sink.equality();
    let common_version = sink.details().common_version;
    let mut on_action = |action: BlockMergeAction<'_>| sink.record(kind, action);
    let mut old_block: Option<Arc<LocatedBlock>> = None;
    let mut new_block: Option<Arc<LocatedBlock>> = None;
    let mut old_iter: Option<crate::BlockElementsIter<'_>> = None;
    let mut new_iter: Option<crate::BlockElementsIter<'_>> = None;
    let mut old_head: Option<Element<'_>> = None;
    let mut new_head: Option<Element<'_>> = None;
    let mut old_ended = false;
    let mut new_ended = false;

    loop {
        if old_head.is_none() && !old_ended {
            old_head = pull_head!(old_src, old_block, old_iter, old_ended, kind);
        }
        if new_head.is_none() && !new_ended {
            new_head = pull_head!(new_src, new_block, new_iter, new_ended, kind);
        }
        match (old_head.take(), new_head.take()) {
            (None, None) => return Ok(()),
            (Some(o), None) => on_action(BlockMergeAction::ElementOldOnly(ChangeElement::Full(o)))?,
            (None, Some(n)) => on_action(BlockMergeAction::ElementNewOnly(ChangeElement::Full(n)))?,
            (Some(o), Some(n)) => match crate::osm_id::osm_id_cmp(o.id(), n.id()) {
                std::cmp::Ordering::Less => {
                    on_action(BlockMergeAction::ElementOldOnly(ChangeElement::Full(o)))?;
                    new_head = Some(n);
                }
                std::cmp::Ordering::Greater => {
                    on_action(BlockMergeAction::ElementNewOnly(ChangeElement::Full(n)))?;
                    old_head = Some(o);
                }
                std::cmp::Ordering::Equal => {
                    on_action(compare_elements(o, n, equality, common_version)?)?;
                }
            },
        }
    }
}

pub(crate) fn compare_elements<'a>(
    old: Element<'a>,
    new: Element<'a>,
    equality: crate::content::Equality,
    common_version: bool,
) -> Result<BlockMergeAction<'a>> {
    if equality.equal(&old, &new)? {
        Ok(BlockMergeAction::ElementEqual {
            id: old.id(),
            version: common_version.then(|| element_version(&old)).flatten(),
        })
    } else {
        Ok(BlockMergeAction::ElementModified {
            old: ChangeElement::Full(old),
            new: ChangeElement::Full(new),
        })
    }
}

// ---------------------------------------------------------------------------
// Borrowed element equality - zero-alloc comparison via iterators
// ---------------------------------------------------------------------------

/// The version any Element variant claims, for printing (the text diff's
/// `vN`). A version below 1 is "no version" - 0 from pbfhogg's
/// `BlockBuilder` and libosmium, -1 from Osmosis - so it is `None`.
pub(crate) fn element_version(e: &Element<'_>) -> Option<i32> {
    match e {
        Element::DenseNode(dn) => dn.info().and_then(crate::DenseNodeInfo::claimed_version),
        Element::Node(n) => n.info().claimed_version(),
        Element::Way(w) => w.info().claimed_version(),
        Element::Relation(r) => r.info().claimed_version(),
    }
}

// ---------------------------------------------------------------------------
// Block-pair merge engine - blob-level comparison with borrowed elements
// ---------------------------------------------------------------------------

/// Actions emitted by both merges, to a [`MergeSink`].
pub(crate) enum BlockMergeAction<'a> {
    /// All elements in this blob are unchanged. `count` is its claim.
    /// Emitted by the compressed-byte comparison when `skip_equal_blobs` is
    /// true and a fresh old/new blob pair has identical compressed bytes.
    /// `first` and `last` are the pair's first and last IDs in OSM order, as
    /// its claim has them, believed like the count. The claim names them because
    /// a mixed-sign one (whose first ID the range cannot name) is never skipped.
    BlobEqual { count: u64, first: i64, last: i64 },
    /// Every element of the run exists only in old.
    BlobOldOnly(BlockRun<'a>),
    /// Every element of the run exists only in new.
    BlobNewOnly(BlockRun<'a>),
    /// Single element unchanged. Only common text requests the old version.
    ElementEqual { id: i64, version: Option<i32> },
    /// Single element modified (different content, same ID).
    ElementModified {
        old: ChangeElement<'a>,
        new: ChangeElement<'a>,
    },
    /// Single element only in old.
    ElementOldOnly(ChangeElement<'a>),
    /// Single element only in new.
    ElementNewOnly(ChangeElement<'a>),
}

/// The material a sink requests for an element it will report.
#[derive(Clone, Copy)]
pub(crate) enum ElementDetail {
    Id,
    Version,
    Content,
    Full,
}

#[derive(Clone, Copy)]
pub(crate) struct MergeDetails {
    pub(crate) common_version: bool,
    /// One detail per side, in old and new order.
    pub(crate) modified: [ElementDetail; 2],
    pub(crate) only: [ElementDetail; 2],
}

pub(crate) enum ChangeElement<'a> {
    Compact {
        id: i64,
        version: Option<i32>,
    },
    Content {
        element: Element<'a>,
        version: Option<i32>,
    },
    Full(Element<'a>),
}

impl<'a> ChangeElement<'a> {
    pub(crate) fn id(&self) -> i64 {
        match self {
            Self::Compact { id, .. } => *id,
            Self::Content { element, .. } | Self::Full(element) => element.id(),
        }
    }

    pub(crate) fn version(&self) -> Option<i32> {
        match self {
            Self::Compact { version, .. } | Self::Content { version, .. } => *version,
            Self::Full(element) => element_version(element),
        }
    }

    pub(crate) fn full(&self) -> Result<&Element<'a>> {
        match self {
            Self::Full(element) => Ok(element),
            _ => Err(crate::Error::internal("diff sink needs a full element")),
        }
    }

    pub(crate) fn content(&self) -> Result<&Element<'a>> {
        match self {
            Self::Content { element, .. } | Self::Full(element) => Ok(element),
            _ => Err(crate::Error::internal("diff sink needs element content")),
        }
    }
}

/// A single-sided run of a decoded block: the rest of its window part, as
/// the cursor the merge left it at.
pub(crate) struct BlockRun<'a> {
    cursor: ElementCursor<'a>,
    /// Elements in the run, counted from the decoded block (its window
    /// part less what the merge consumed), never the blob's claimed count.
    pub(crate) count: u64,
}

impl<'a> BlockRun<'a> {
    /// Walk only this window's remaining elements, starting at the
    /// cursor left by the merge. A sink that only counts never calls this.
    pub(crate) fn try_for_each(
        self,
        detail: ElementDetail,
        mut record: impl FnMut(ChangeElement<'a>) -> Result<()>,
    ) -> Result<()> {
        let mut cursor = self.cursor;
        while let Some(row) = cursor.take()? {
            record(cursor.change(&row, detail)?)?;
        }
        Ok(())
    }
}

/// A resumable position in a decoded block's window part.
///
/// The merge keeps one per side across its rounds, so a block that outlives
/// several of the peer's blocks is walked once, never restarting at a peer
/// block boundary. The comparison walk has no full metadata. Verbose
/// content and full OSC elements are built from the row being emitted:
/// its decoded geometry, tag run and parsed record, plus dense metadata
/// folded forward column by column from the group start, including across
/// the prefix before a clipped window. A separate forward walk building
/// every skipped element cost 9.99 worker-seconds over 344 million skipped
/// node rows on Germany indexed OSC (bygg, `f48ba9a6`), against 0.29 s for
/// the rows it returned. See `reference/performance/diff.md`.
struct ElementCursor<'a> {
    block: &'a BlockState,
    view: BlockView<'a>,
    rows: Rows<'a>,
    metadata: MetadataCursor<'a>,
    elements: Option<crate::read::block::RowElements<'a>>,
    /// Leading elements still to pass over before the first yield.
    skip: usize,
    next: usize,
    end: usize,
    head: Option<Row<'a>>,
}

impl<'a> ElementCursor<'a> {
    fn new(block: &'a BlockState) -> Self {
        let view = block.view();
        Self {
            rows: view.rows(),
            block,
            view,
            metadata: MetadataCursor::new(block.scoped.is_some()),
            elements: None,
            skip: block.skip,
            next: block.skip,
            end: block.end,
            head: None,
        }
    }

    /// The next element, left in place.
    fn peek_id(&mut self) -> Result<Option<i64>> {
        if self.head.is_none() && self.next < self.end {
            let skip = std::mem::take(&mut self.skip);
            self.head = Some(self.rows.nth(skip).ok_or_else(short_comparison_block)?);
        }
        Ok(self.head.as_ref().map(|row| row.id))
    }

    /// Elements left, the peeked head included.
    fn len(&self) -> usize {
        self.end - self.next
    }

    fn take(&mut self) -> Result<Option<Row<'a>>> {
        if self.peek_id()?.is_none() {
            return Ok(None);
        }
        self.take_head().map(Some)
    }

    fn take_head(&mut self) -> Result<Row<'a>> {
        let row = self.head.take().ok_or_else(short_comparison_block)?;
        self.next += 1;
        Ok(row)
    }

    /// The element of `row`, the row this cursor last took.
    fn output(&mut self, row: &Row<'a>, detail: ElementDetail) -> Result<Element<'a>> {
        let block = self.block;
        let elements = match self.elements {
            Some(ref mut elements) => elements,
            None => self
                .elements
                .insert(if matches!(detail, ElementDetail::Content) {
                    block.content()?.row_elements()
                } else {
                    block.full()?.row_elements()
                }),
        };
        Ok(row.element(elements))
    }

    fn version(&mut self, row: &Row<'a>) -> Result<Option<i32>> {
        row.version(&mut self.metadata)
            .map_err(|err| err.locate(self.block.scoped.clone().unwrap_or_default()))
    }

    fn change(&mut self, row: &Row<'a>, detail: ElementDetail) -> Result<ChangeElement<'a>> {
        let version = match detail {
            ElementDetail::Id => None,
            ElementDetail::Version => self.version(row)?,
            ElementDetail::Content | ElementDetail::Full => {
                let element = self.output(row, detail)?;
                return if matches!(detail, ElementDetail::Content) {
                    Ok(ChangeElement::Content {
                        element,
                        version: self.version(row)?,
                    })
                } else {
                    Ok(ChangeElement::Full(element))
                };
            }
        };
        Ok(ChangeElement::Compact {
            id: row.id,
            version,
        })
    }
}

fn short_comparison_block() -> crate::Error {
    crate::Error::internal("diff cursor ended before the validated block count")
}

/// Where a merge's actions go: diff's text and counts, or derive's OSC
/// fragments. One implementation per command serves every path, so an
/// element prints the same whichever merge found it. Generic rather than
/// `dyn` so the per-element call inlines.
pub(crate) trait MergeSink {
    /// By value: a single-sided run hands over the merge's cursor, so the
    /// sink walks it once from where the merge left it.
    fn record(&mut self, kind: ElementKind, action: BlockMergeAction<'_>) -> Result<()>;

    /// The equality a same-ID pair is judged "equal" or "modified" by. No
    /// default: every sink names its own (see [`crate::content::Equality`]).
    fn equality(&self) -> crate::content::Equality;

    /// The metadata and full elements the indexed cursor must prepare.
    fn details(&self) -> MergeDetails;
}

/// One OsmData blob's provenance and index metadata, from its frame header.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BlobDesc {
    /// File-wide ordinal and frame start; provenance for errors, never used
    /// for scheduling.
    pub(crate) blob_index: u64,
    pub(crate) frame_offset: u64,
    pub(crate) index: crate::blob_meta::BlobIndex,
    /// The claimed last key of the blob before this one in file order, when
    /// that blob is of the same kind. A mixed-sign claim cannot name its
    /// first element, so the header guard cannot see such a blob start
    /// before its predecessor ends; decoding checks its actual first element
    /// against this.
    pub(crate) prev_last: Option<OsmIdKey>,
}

impl BlobDesc {
    /// The OSM-order key of the first element the claim allows: exact for a
    /// single-sign range, conservatively key 0 for a mixed-sign one.
    pub(crate) fn first_key(&self) -> OsmIdKey {
        crate::osm_id::blob_osm_first_key(self.index.min_id, self.index.max_id)
    }

    /// The OSM-order key of the last element the claim allows.
    pub(crate) fn last_key(&self) -> OsmIdKey {
        crate::osm_id::blob_osm_last_key(self.index.min_id, self.index.max_id)
    }
}

/// One data blob read from its input: its descriptor and its body (the raw
/// `Blob` envelope), shared by every work unit whose window it intersects,
/// so a blob crossing a cut is read and held once.
#[derive(Clone)]
pub(crate) struct Frame {
    pub(crate) desc: BlobDesc,
    pub(crate) body: std::sync::Arc<Vec<u8>>,
}

/// The OSM-order key interval `[start, end)` a work unit owns, each bound
/// `None` when unbounded. Keys, not raw IDs, so negative IDs window in the
/// order the merge orders them (`osm_id_cmp`), and every element falls in
/// exactly one unit of its kind.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    pub(crate) start: Option<OsmIdKey>,
    pub(crate) end: Option<OsmIdKey>,
}

impl Window {
    /// Whether a blob's claimed range reaches outside the window, so its
    /// decoded block must be clipped. Claim-based, which decoding has proved
    /// exact by then ([`hold_decoded_claim`]), with the conservative key 0
    /// for a mixed-sign range: a crossing claim costs a clip, never an
    /// element.
    fn crosses(self, desc: &BlobDesc) -> bool {
        self.start.is_some_and(|s| desc.first_key() < s)
            || self.end.is_some_and(|e| desc.last_key() >= e)
    }
}

/// A decoded block of one side and its window part. The merge reads it
/// through an [`ElementCursor`] borrowing it.
struct BlockState {
    payload: BlockPayload,
    scoped: Option<Location>,
    strings: Vec<(u32, u32)>,
    groups: Vec<(u32, u32)>,
    scan: crate::read::block::BlockScan,
    /// Elements before the window part (an earlier unit owns them).
    skip: usize,
    /// Exclusive bound of the window part.
    end: usize,
    /// For a clipped block, the ID of the last element inside the window:
    /// the furthest the block can still offer this unit.
    clip_last: Option<i64>,
    index: crate::blob_meta::BlobIndex,
}

enum BlockPayload {
    Comparison {
        bytes: Vec<u8>,
        content: std::cell::OnceCell<DiffContentBlock>,
    },
    Shared(PrimitiveBlock),
}

impl BlockState {
    /// Nothing of the block is left in the window.
    fn spent(&self) -> bool {
        self.skip >= self.end
    }

    /// A cursor at the start of the window part.
    fn cursor(&self) -> ElementCursor<'_> {
        ElementCursor::new(self)
    }

    fn view(&self) -> BlockView<'_> {
        let bytes = match &self.payload {
            BlockPayload::Comparison { bytes, .. } => bytes.as_slice(),
            BlockPayload::Shared(block) => block.payload(),
        };
        BlockView::new(bytes, &self.groups, &self.strings, self.scan.fields)
    }

    fn full(&self) -> Result<&PrimitiveBlock> {
        match &self.payload {
            BlockPayload::Shared(block) => Ok(block),
            _ => Err(crate::Error::internal("diff block has no full reader")),
        }
    }

    /// Verbose text builds a content reader only on the first detail row.
    fn content(&self) -> Result<&DiffContentBlock> {
        match &self.payload {
            BlockPayload::Comparison { bytes, content } => Ok(content.get_or_init(|| {
                DiffContentBlock::new(bytes, &self.strings, &self.groups, self.scan.fields)
            })),
            _ => Err(crate::Error::internal("diff block has no content reader")),
        }
    }
}

/// Running canonical-order check over one file's blob sequence, in FILE
/// order.
///
/// Each input's [`BlobCursor`] runs it over every data blob as its header
/// arrives, of a selected kind or not. Without it a merge sees only kind
/// transitions, so blobs out of order within one kind gave a wrong answer
/// (50 created and 50 deleted on identical content) where another path
/// refused the file.
///
/// Sorted blob order is also a precondition of the unit planner, which cuts
/// each kind's stream at blob first keys assuming they ascend, and of the
/// merge, which decides from blob ranges which blobs overlap.
///
/// The ranges are compared by `osm_id` keys, not raw `i64`, so negative IDs
/// order the way `osm_id_cmp` orders them everywhere else, and only disorder
/// the ranges prove is refused (`OrderWatermark`): every valid layout passes,
/// mixed-sign ones included.
///
/// It goes by what the blobs claim, where `check --ids` goes by the elements, so
/// a false range is refused here in a file that passes that check. This is
/// deliberate on both sides: the merge relies on the claims, and a check of the
/// elements that judged claims too would do `check --index`'s work by halves.
/// A file that passes both checks, every kind included, never fails here: each
/// blob then holds its claimed lowest and highest ID, which are all that the
/// watermark compares, and they are in order.
pub(crate) struct BlobOrderGuard {
    watermark: crate::osm_id::OrderWatermark,
}

impl BlobOrderGuard {
    pub(crate) fn new() -> Self {
        Self {
            watermark: crate::osm_id::OrderWatermark::default(),
        }
    }

    /// Observe the next blob in file order. Returns the error message a
    /// caller should surface, or `Ok(())`.
    pub(crate) fn observe(&mut self, index: &crate::blob_meta::BlobIndex) -> crate::Result<()> {
        if let Err(v) = self
            .watermark
            .observe(index.kind.ordinal(), index.min_id, index.max_id)
        {
            return Err(crate::error::new_unsorted(format!(
                "block-pair merge: a {} blob placed from id {} on follows {} blobs \
                 already reaching id {} earlier in this file. The input's header \
                 claims Sort.Type_then_ID but, according to its indexdata, its \
                 blobs are not in canonical order.",
                index.kind.as_str(),
                v.first_id,
                ElementKind::from_ordinal(v.previous_kind).map_or("unknown", ElementKind::as_str),
                v.previous_id,
            )));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Block-pair merge engine - blob-level comparison with borrowed elements
// ---------------------------------------------------------------------------

/// Counters for block-pair merge classification.
///
/// Accumulated per work unit and summed across the run.
/// What fraction of blobs hit the byte-equal fast path, how many get
/// element-merged after decoding both sides, and how many are emitted as
/// entirely single-sided.
///
/// Element counts come from the runs' counts (no per-element increments),
/// so the overhead is a handful of u64 adds per blob.
#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct BlockPairMergeStats {
    /// Blob pairs that matched via compressed-byte equality (no decode).
    pub pairs_byte_equal: u64,
    /// By the claims of the blobs, so this stops at the largest number: it is
    /// for the sidecar alone. The caller gets a sum that is checked
    /// (`DiffStats::common_claimed`).
    pub elements_byte_equal: u64,
    /// Overlapping blob pairs that required decoding both sides for element merge.
    pub pairs_overlapping_decoded: u64,
    /// Sum of both sides' element counts for overlapping pairs.
    pub elements_overlapping_decoded: u64,
    /// Runs emitted as BlobOldOnly (entirely single-sided, all code paths).
    /// Covers fast-path non-overlap, end-of-unit drain, and residuals.
    pub blobs_old_only: u64,
    pub elements_old_only: u64,
    /// Runs emitted as BlobNewOnly (entirely single-sided, all code paths).
    pub blobs_new_only: u64,
    pub elements_new_only: u64,
}

impl BlockPairMergeStats {
    /// Fold another unit's counters into these.
    pub(crate) fn add(&mut self, other: &Self) {
        self.pairs_byte_equal += other.pairs_byte_equal;
        self.elements_byte_equal = self
            .elements_byte_equal
            .saturating_add(other.elements_byte_equal);
        self.pairs_overlapping_decoded += other.pairs_overlapping_decoded;
        self.elements_overlapping_decoded += other.elements_overlapping_decoded;
        self.blobs_old_only += other.blobs_old_only;
        self.elements_old_only += other.elements_old_only;
        self.blobs_new_only += other.blobs_new_only;
        self.elements_new_only += other.elements_new_only;
    }
}

/// The refusal used by the planner's blob cursor when an OsmData header
/// lacks readable indexdata. The cursor adds the blob location.
pub(crate) fn missing_index_error() -> crate::Error {
    crate::error::new_missing_indexdata(
        "block-pair merge requires readable indexdata on every data blob \
         (this blob has none, or its indexdata has an unknown version, \
         an unknown kind, an inverted id range or a count that no blob can have)",
    )
}

/// One input of a block-pair merge, read once front to back across every
/// kind, taking each header as it arrives and reading the bodies of the
/// selected kinds. A merge of every kind streams it; one restricted to some
/// kinds reads it by position, with speculative helpers reading ahead
/// (`read::positional`), and passes over the other kinds unread.
///
/// There is no up-front walk: a whole-file header walk is a chain of
/// dependent `pread`s, one per blob, which cost about a quarter of a planet
/// diff's wall before any merge started. The reader is a command-input
/// [`crate::blob::BlobReader`], so it honours `--direct-io` and the host's
/// page-cache eviction, and refuses a partially indexed file through the
/// frame walk's own guard.
/// With warm Denmark common output, the caller spent only 17.5 ms waiting
/// for steady refills and 769 ms waiting on the ordered head. On cold
/// Germany, body reads dominated the planner's active time, yet the cold
/// wall matched the warm one (4.32 s against 4.28-4.29 s on bygg at
/// `826fc69b`) with the comparison workers holding nearly every core: the
/// planner's buffered reads overlap that work and are not what sets the
/// wall, so concurrent readers were declined for a stream. Under `--direct-io`
/// they were: one synchronous 256 KiB read at a time ran Germany at 6.6 s,
/// and the direct stream's whole-extent read-ahead brought it to 4.5 s,
/// level with buffered. See `reference/performance/diff.md` for the
/// separate waits and both records.
///
/// Every check is made as each header arrives, in file order: every data
/// header, of a selected kind or not, is observed once by
/// [`BlobOrderGuard`] and must carry readable indexdata; the first frame is
/// the OsmHeader the caller's front read already judged and is skipped
/// unread, as are frames of other types. [`Self::finish`] walks what no
/// kind consumed, so a defect past the last selected kind is still refused
/// before success. A defect late in a file is therefore reported after the
/// output written before it.
pub(crate) struct BlobCursor {
    reader: crate::blob::BlobReader<crate::file_reader::FileReader>,
    path: std::sync::Arc<std::path::Path>,
    order: BlobOrderGuard,
    /// The leading frame has been passed over.
    started: bool,
    /// Clean EOF was reached; never polled again.
    exhausted: bool,
    /// An observed data header whose payload is still pending in the
    /// reader: the next blob, of the running kind or a later one.
    lookahead: Option<BlobDesc>,
    /// The kind and claimed last key of the last data blob observed, which
    /// becomes the next blob's [`BlobDesc::prev_last`] when it is of that
    /// kind.
    last_of_kind: Option<(ElementKind, OsmIdKey)>,
    /// Set once nobody wants the walk any more ([`Self::stopping_on`]).
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl BlobCursor {
    /// Open `source` as a command input, buffered or `O_DIRECT` per
    /// `direct_io`, under `host`'s eviction policy. `positional` reads it by
    /// position, so the payloads of excluded kinds are passed over unread
    /// (`read::positional_source`): for a merge restricted to some kinds.
    pub(crate) fn open(
        source: crate::read::input::InputSource<'_>,
        direct_io: bool,
        positional: bool,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let path: std::sync::Arc<std::path::Path> = std::sync::Arc::from(source.path());
        let mut reader = crate::blob::BlobReader::open_in(source, direct_io, host)?;
        if positional {
            reader = reader.positional();
        }
        reader.set_parse_indexdata(true);
        Ok(Self {
            reader,
            path,
            order: BlobOrderGuard::new(),
            started: false,
            exhausted: false,
            lookahead: None,
            last_of_kind: None,
            stop: None,
        })
    }

    /// Fail the walk at its next frame once `stop` is set, by a consumer that
    /// is gone and reads no more of it, the failure included.
    pub(crate) fn stopping_on(
        mut self,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.stop = Some(stop);
        self
    }

    /// What speculative helpers need for this walk
    /// (`read::positional::speculate`), when it reads by position.
    pub(crate) fn speculation_seed(&self) -> Option<crate::read::positional::Seed> {
        self.reader.speculation_seed()
    }

    #[cold]
    fn locate(&self, blob_index: u64, frame_offset: u64, err: crate::Error) -> crate::Error {
        err.locate(crate::error::Location::new(
            Some(&self.path),
            Some(blob_index),
            Some(crate::ByteOffset(frame_offset)),
        ))
    }

    /// Ensure a data header is pending in `lookahead`, unless at EOF.
    fn advance(&mut self) -> Result<()> {
        if self.lookahead.is_some() || self.exhausted {
            return Ok(());
        }
        // loop-ends: each pass takes one frame; a data header, the end of the
        // input, an error or a stop ends it
        loop {
            if let Some(stop) = &self.stop
                && stop.load(std::sync::atomic::Ordering::Relaxed)
            {
                #[cfg(pbfhogg_test_hooks)]
                self.reader
                    .faults()
                    .diff_planner_stopped
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(crate::Error::internal(
                    "block-pair stream: walked on after its consumer ended",
                ));
            }
            let Some(header) = self.reader.next_frame_header()? else {
                self.exhausted = true;
                return Ok(());
            };
            if !self.started {
                self.started = true;
                self.reader.skip_frame_payload()?;
                continue;
            }
            if !matches!(header.header.blob_type, crate::blob::BlobKind::OsmData) {
                self.reader.skip_frame_payload()?;
                continue;
            }
            // A walk from offset 0 that has not seeked always knows both.
            let frame_offset = header.id.start.unwrap_or(0);
            let blob_index = header.id.ordinal.unwrap_or(0);
            let index = header
                .header
                .indexdata
                .as_ref()
                .and_then(|data| crate::blob_meta::BlobIndex::deserialize(data));
            let Some(index) = index else {
                // The frame is completed first, as the walk does, so a
                // truncated payload or a partially indexed file is that
                // error rather than this one.
                self.reader.skip_frame_payload()?;
                return Err(self.locate(blob_index, frame_offset, missing_index_error()));
            };
            if let Err(e) = self.order.observe(&index) {
                return Err(self.locate(blob_index, frame_offset, e));
            }
            #[cfg(pbfhogg_test_hooks)]
            if let Some(stop) = &self.stop {
                self.reader.faults().on_diff_planner_blob(index.kind, stop);
            }
            let prev_last = self
                .last_of_kind
                .filter(|(kind, _)| *kind == index.kind)
                .map(|(_, key)| key);
            self.last_of_kind = Some((
                index.kind,
                crate::osm_id::blob_osm_last_key(index.min_id, index.max_id),
            ));
            self.lookahead = Some(BlobDesc {
                blob_index,
                frame_offset,
                index,
                prev_last,
            });
            return Ok(());
        }
    }

    /// Pass over blobs of kinds before `kind` (excluded by the caller's type
    /// filter; the order guard has seen them) and say whether the next blob
    /// is of `kind`. After it, the cursor is at EOF or holds a blob of
    /// `kind` or a later kind.
    pub(crate) fn reaches(&mut self, kind: ElementKind) -> Result<bool> {
        loop {
            self.advance()?;
            match self.lookahead {
                None => return Ok(false),
                Some(desc) if desc.index.kind.ordinal() < kind.ordinal() => {
                    self.lookahead = None;
                    self.reader.skip_frame_payload()?;
                }
                Some(desc) => return Ok(desc.index.kind == kind),
            }
        }
    }

    /// The descriptor of the next blob of `kind`, its body not yet read;
    /// `None` once the next blob is of a later kind or the file ends.
    pub(crate) fn peek(&mut self, kind: ElementKind) -> Result<Option<BlobDesc>> {
        if !self.reaches(kind)? {
            return Ok(None);
        }
        Ok(self.lookahead)
    }

    /// The next blob of `kind` with its body (the raw `Blob` envelope);
    /// `None` once the next blob is of a later kind or the file ends.
    pub(crate) fn next_of(&mut self, kind: ElementKind) -> Result<Option<Frame>> {
        if !self.reaches(kind)? {
            return Ok(None);
        }
        let Some(desc) = self.lookahead.take() else {
            return Err(crate::Error::internal(
                "block-pair stream: no pending blob after reaching its kind",
            ));
        };
        let mut body = Vec::new();
        #[cfg(pbfhogg_test_hooks)]
        if let Some(e) = self
            .reader
            .faults()
            .on_diff_body_read(&self.path, desc.blob_index)
        {
            return Err(self.locate(desc.blob_index, desc.frame_offset, e.into()));
        }
        self.reader.read_frame_payload(&mut body)?;
        Ok(Some(Frame {
            desc,
            body: std::sync::Arc::new(body),
        }))
    }

    /// The path this cursor reads, for locating errors.
    pub(crate) fn path(&self) -> &std::sync::Arc<std::path::Path> {
        &self.path
    }
    /// Walk the rest of the file, headers checked and bodies skipped.
    pub(crate) fn finish(&mut self) -> Result<()> {
        loop {
            self.advance()?;
            if self.lookahead.take().is_none() {
                return Ok(());
            }
            self.reader.skip_frame_payload()?;
        }
    }
}

/// One input of a block-pair merge over one work unit: the unit's frames of
/// that input, in file order, clipped to the unit's window.
///
/// The merge takes a fresh blob from each side before it decides whether to
/// decode, compare or emit it, and hands one back ([`Self::hold`]) when only
/// the other is emitted, so the next round can still try the byte
/// comparison on it.
pub(crate) struct BlockPairSide<'a> {
    frames: &'a [Frame],
    /// Index of the next frame [`Self::next_blob`] yields.
    next: usize,
    /// Index of the frame [`Self::next_blob`] yielded last.
    current: usize,
    /// The current frame was handed back: yield it again.
    held: bool,
    path: &'a std::sync::Arc<std::path::Path>,
    window: Window,
    decode: BlockDecode,
    ids: crate::read::project_ids::IdScratch,
}

#[derive(Clone, Copy)]
pub(crate) enum BlockDecode {
    Text,
    Osc,
    OscShared,
}

impl<'a> BlockPairSide<'a> {
    /// A side over `frames`, one kind's blobs of one input intersecting
    /// `window`, in file order. Errors are located in `path`.
    pub(crate) fn new(
        frames: &'a [Frame],
        path: &'a std::sync::Arc<std::path::Path>,
        window: Window,
        decode: BlockDecode,
    ) -> Self {
        Self {
            frames,
            next: 0,
            current: 0,
            held: false,
            path,
            window,
            decode,
            ids: crate::read::project_ids::IdScratch::default(),
        }
    }

    #[cold]
    fn locate(&self, desc: &BlobDesc, err: crate::Error) -> crate::Error {
        locate_in(self.path, desc, err)
    }

    /// The next blob of the unit, its body not yet parsed.
    fn next_blob(&mut self) -> Option<BlobDesc> {
        if self.held {
            self.held = false;
            return self.frames.get(self.current).map(|f| f.desc);
        }
        let frame = self.frames.get(self.next)?;
        self.current = self.next;
        self.next += 1;
        Some(frame.desc)
    }

    /// Hand the blob [`Self::next_blob`] returned last back, undecoded.
    fn hold(&mut self) {
        self.held = true;
    }

    /// The body of the blob [`Self::next_blob`] returned last.
    fn body(&self) -> &[u8] {
        self.frames
            .get(self.current)
            .map_or(&[], |f| f.body.as_slice())
    }

    /// The payload of the current blob, for the byte comparison.
    fn payload(&self, desc: &BlobDesc) -> Result<Option<crate::blob::BlobDecodeKey<'_>>> {
        crate::blob::raw_blob_payload(self.body()).map_err(|e| self.locate(desc, e))
    }

    /// Decompress and parse the current blob, refuse it unless its claim is
    /// exact and its elements in order ([`hold_decoded_claim`], before any
    /// clip can hide an element), and clip it to the window when its claimed
    /// range crosses it. Every [`BlockState`] is built here, so every block
    /// the merge reads, emits or residualises has passed that check.
    ///
    /// Keep the validated payload and offsets for comparison. When the
    /// sink needs full elements even for single-sided runs, append the
    /// reader tables to that payload so both cursors borrow the same bytes.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn decode(&mut self, desc: BlobDesc) -> Result<BlockState> {
        let mut decompressed: Vec<u8> = Vec::new();
        if let Err(e) = crate::blob::decompress_blob_raw_into(self.body(), &mut decompressed) {
            return Err(self.locate(&desc, e));
        }
        // The planner placed this blob by its claimed kind, so an element of
        // another kind would be merged against the wrong file's blobs of
        // that kind (spurious created/deleted) or dropped: the claimed kind
        // is refused by validation itself.
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let path = self.path;
        let window = self.window;
        let decode = self.decode;
        let kind = desc.index.kind;
        let comparison = |bytes| BlockPayload::Comparison {
            bytes,
            content: std::cell::OnceCell::new(),
        };
        // Both formats validate content and exact claims before clipping.
        // Text defers metadata to the printed version. OSC uses full
        // validation for visibility comparisons and full new-side output.
        self.ids.lend(|ids| {
            let (payload, scan, (skip, end, clip_last), scoped) = match decode {
                BlockDecode::Text => {
                    let scan = validate_diff_content(
                        &decompressed,
                        &mut strings,
                        &mut groups,
                        kind,
                        |_, _| crate::read::project_ids::KindIds::of(kind, ids),
                    )
                    .map_err(|e| locate_in(path, &desc, e))?;
                    let window = Self::checked_window(
                        ids,
                        path,
                        window,
                        &desc,
                        &decompressed,
                        scan.element_count,
                    )?;
                    (
                        comparison(decompressed),
                        scan,
                        window,
                        Some(blob_location(path, &desc)),
                    )
                }
                BlockDecode::Osc | BlockDecode::OscShared => {
                    let buffer =
                        BlockBuffer::new(decompressed, None, &mut strings, &mut groups, Some(kind));
                    let (_, accepted) = buffer
                        .project(|_, _| crate::read::project_ids::KindIds::of(kind, ids))
                        .map_err(|e| locate_in(path, &desc, e))?;
                    let scan = *accepted.scan();
                    let window @ (skip, end, _) = Self::checked_window(
                        ids,
                        path,
                        window,
                        &desc,
                        accepted.bytes(),
                        scan.element_count,
                    )?;
                    let payload = if matches!(decode, BlockDecode::OscShared) && skip < end {
                        BlockPayload::Shared(accepted.into_block())
                    } else {
                        comparison(accepted.into_payload())
                    };
                    (payload, scan, window, None)
                }
            };
            Ok(BlockState {
                payload,
                scoped,
                strings,
                groups,
                scan,
                skip,
                end,
                clip_last,
                index: desc.index,
            })
        })
    }

    fn checked_window(
        ids: &crate::read::project_ids::IdScratch,
        path: &Arc<std::path::Path>,
        window: Window,
        desc: &BlobDesc,
        bytes: &[u8],
        count: u64,
    ) -> Result<(usize, usize, Option<i64>)> {
        hold_decoded_claim(ids, bytes, desc).map_err(|e| locate_in(path, desc, e))?;
        let count = usize::try_from(count)
            .map_err(|_| crate::Error::internal("diff block count does not fit in usize"))?;
        if window.crosses(desc) {
            clip(ids, bytes, window, count).map_err(|e| locate_in(path, desc, e))
        } else {
            Ok((0, count, None))
        }
    }

    /// The next blob of the unit, decoded, passing over any that holds
    /// nothing inside the window.
    fn next_decoded(&mut self) -> Result<Option<BlockState>> {
        while let Some(desc) = self.next_blob() {
            let state = self.decode(desc)?;
            if !state.spent() {
                return Ok(Some(state));
            }
        }
        Ok(None)
    }
}

/// The window part of a block whose claim crosses the window: the number of
/// leading elements before the window's start (an earlier unit owns them),
/// the index of the first element at or past its end (the block's length
/// when none is), and the ID of the last element inside. Counted from the
/// elements, so a clipped run's count is exact. The validated ID
/// projection is in the same element order as the comparison cursor.
fn clip(
    ids: &crate::read::project_ids::IdScratch,
    bytes: &[u8],
    window: Window,
    count: usize,
) -> Result<(usize, usize, Option<i64>)> {
    let mut skip = 0usize;
    let mut end = count;
    let mut slot = 0usize;
    let mut last_inside = None;
    ids.each(bytes, |_, id| {
        if slot < end {
            let key = crate::osm_id::osm_id_key(id);
            if window.end.is_some_and(|bound| key >= bound) {
                end = slot;
            } else if window.start.is_some_and(|start| key < start) {
                skip = slot + 1;
            } else {
                last_inside = Some(id);
            }
        }
        slot += 1;
        Ok(())
    })?;
    Ok((skip, end, last_inside))
}

/// `err` located at blob `desc` of the input at `path`.
#[cold]
fn locate_in(
    path: &std::sync::Arc<std::path::Path>,
    desc: &BlobDesc,
    err: crate::Error,
) -> crate::Error {
    err.locate(blob_location(path, desc))
}

fn blob_location(path: &Arc<std::path::Path>, desc: &BlobDesc) -> Location {
    Location::new(
        Some(path),
        Some(desc.blob_index),
        Some(crate::ByteOffset(desc.frame_offset)),
    )
}

/// The order a decoded block must hold, named in its refusal.
const DECODED_ORDER: crate::blob_meta::Order =
    crate::blob_meta::Order::Required("diff pairs each input's elements in canonical order");

/// Refuse a decoded block whose claim is not exact for its elements, whose
/// elements are out of canonical order, or which starts before the blob
/// preceding it in its file ends. ADR-0013: a run that decodes a blob
/// checks the claim it relied on, and every placement this engine makes
/// rests on the claim being exact. The planner carries a blob only while
/// its claimed last key reaches the next unit, so an element past an
/// understated claim would belong to no unit; a claim-disjoint blob is
/// emitted whole as one-sided, so an element past its claim would appear
/// created and deleted at once; and the merge boundary is a claimed last,
/// which decides elements below it single-sided on the strength of the
/// peer's next blob starting at or past it. Exact claims and in-order
/// blocks make each of those true. `ids` is the block's IDs of the claimed
/// kind, recorded by validation in `bytes`, so dense IDs are reconstructed
/// from their column alone.
///
/// A mixed-sign claim proves neither its first element nor, so, that the
/// blob starts after its predecessor's last: the header guard compares the
/// claim's present first key, its `min_id`, and the blob's elements may
/// start at any smaller key. Its actual first element is checked here
/// instead. A blob of one sign has an exact claimed first, which the guard
/// already weighed.
///
/// A byte-identical pair skipped undecoded is not checked; its claim is
/// believed (reference/indexdata-trust.md).
fn hold_decoded_claim(
    ids: &crate::read::project_ids::IdScratch,
    bytes: &[u8],
    desc: &BlobDesc,
) -> Result<()> {
    let claim = &desc.index;
    // Whether the claim names its first element: false only for a
    // mixed-sign range, whose conservative first key is not one it proves.
    let names_first = crate::osm_id::blob_osm_first_key(claim.min_id, claim.max_id)
        == crate::osm_id::blob_osm_present_first_key(claim.min_id, claim.max_id);
    if names_first {
        // `hold_claim` decides a non-negative claim from the tally and walks
        // any other through the canonical replay.
        let mut tally = crate::blob_meta::AscendingTally::default();
        ids.each(bytes, |_, id| {
            tally.add(id);
            Ok(())
        })?;
        return crate::blob_meta::hold_claim(&tally, claim, DECODED_ORDER, || {
            let mut all = Vec::new();
            // Already walked once without error; a second walk of the same
            // accepted bytes yields the same IDs, so this cannot fail. Were
            // it to, the empty replay still refuses.
            if ids
                .each(bytes, |_, id| {
                    all.push(id);
                    Ok(())
                })
                .is_err()
            {
                all.clear();
            }
            all
        });
    }
    let mut walk = crate::blob_meta::ClaimWalk::new(Some(claim), DECODED_ORDER);
    ids.each(bytes, |_, id| walk.observe(id))?;
    let first = walk.finish()?;
    if let (Some(first), Some(prev_last)) = (first, desc.prev_last)
        && crate::osm_id::osm_id_key(first) < prev_last
    {
        return Err(crate::error::new_unsorted(format!(
            "block-pair merge: a {} blob starts at id {first}, before the id {} that the \
             preceding blob reaches by its indexdata. The input's header claims \
             Sort.Type_then_ID but its blobs are not in canonical order, or that \
             indexdata is wrong.",
            claim.kind.as_str(),
            crate::osm_id::osm_id_from_key(prev_last),
        )));
    }
    Ok(())
}

/// Drain the rest of one side of the unit as single-sided runs.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn drain_remaining<S: MergeSink>(
    side: &mut BlockPairSide<'_>,
    is_old: bool,
    kind: ElementKind,
    sink: &mut S,
    stats: &mut BlockPairMergeStats,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    while let Some(bs) = side.next_decoded()? {
        cancel.check()?;
        emit_block(&bs, is_old, kind, sink, stats)?;
    }
    Ok(())
}

/// Emit a decoded block's remaining run as BlobOldOnly or BlobNewOnly.
/// The range claim decided routing, and decoding proved it exact
/// ([`hold_decoded_claim`]), so no element of the run can lie in the
/// peer's range.
fn emit_block<S: MergeSink>(
    bs: &BlockState,
    is_old: bool,
    kind: ElementKind,
    sink: &mut S,
    stats: &mut BlockPairMergeStats,
) -> Result<()> {
    if bs.spent() {
        return Ok(());
    }
    emit_run(bs.cursor(), is_old, kind, sink, stats)
}

/// Emit what is left at `cursor` as BlobOldOnly or BlobNewOnly: a fresh
/// block's window part, or a residual's rest from where the merge left it.
fn emit_run<S: MergeSink>(
    cursor: ElementCursor<'_>,
    is_old: bool,
    kind: ElementKind,
    sink: &mut S,
    stats: &mut BlockPairMergeStats,
) -> Result<()> {
    let run = BlockRun {
        count: cursor.len() as u64,
        cursor,
    };
    if is_old {
        stats.blobs_old_only += 1;
        stats.elements_old_only += run.count;
        sink.record(kind, BlockMergeAction::BlobOldOnly(run))
    } else {
        stats.blobs_new_only += 1;
        stats.elements_new_only += run.count;
        sink.record(kind, BlockMergeAction::BlobNewOnly(run))
    }
}

/// The OSM-order last ID a decoded block can still offer: its claimed last,
/// exact once decoded, or, for a block clipped to the window, the earlier
/// of that and its last element inside the window.
fn state_last(bs: &BlockState) -> i64 {
    let last = blob_last(&bs.index);
    match bs.clip_last {
        Some(inside) if crate::osm_id::osm_id_cmp(inside, last).is_lt() => inside,
        _ => last,
    }
}

/// Merge a pair of decoded overlapping blocks from where their cursors
/// stand, up to the earlier of their lasts; the outcome says which side
/// keeps a residual, its cursor left at the residual's head.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn merge_decoded_pair<S: MergeSink>(
    os: &BlockState,
    ns: &BlockState,
    old_cur: &mut ElementCursor<'_>,
    new_cur: &mut ElementCursor<'_>,
    kind: ElementKind,
    sink: &mut S,
) -> Result<MergePairOutcome> {
    // The merge boundary is the earlier of the two blocks' OSM-order last
    // IDs. `osm_id_cmp` (not raw `i64` order) throughout, because the merge
    // itself orders by `osm_id_cmp`: for negative IDs, which `osm_id.rs`
    // explicitly supports as 0, -1, -2, ..., 1, 2, ..., a raw `min` picks a
    // boundary that cuts the streams in a different place than the order
    // they are being merged in.
    let old_last = state_last(os);
    let new_last = state_last(ns);
    let merge_up_to = if crate::osm_id::osm_id_cmp(old_last, new_last).is_le() {
        old_last
    } else {
        new_last
    };

    let outcome = element_merge_pair(old_cur, new_cur, merge_up_to, kind, sink)?;

    // Decoding proved both claims exact and both blocks in order
    // ([`hold_decoded_claim`]), so the side whose last is the boundary ends
    // there, and only the other keeps elements past it; a side held at the
    // boundary key is one whose peer ran out. Both keeping one is a broken
    // engine invariant, and retrying the same pair would never progress.
    if outcome.old_has_more && outcome.new_has_more {
        return Err(crate::Error::internal(format!(
            "block-pair merge: both blocks still hold elements after merging up to ID \
             {merge_up_to}, though both claims were checked exact"
        )));
    }
    Ok(outcome)
}

/// The OSM-order last ID a blob's index claims to cover.
fn blob_last(index: &crate::blob_meta::BlobIndex) -> i64 {
    crate::osm_id::blob_osm_last_id(index.min_id, index.max_id)
}

/// True when blob `a` ends, in OSM order, strictly before blob `b` begins -
/// i.e. the two ID spans do not overlap and `a` comes first.
///
/// Uses the `osm_id` blob-range keys rather than raw `max_id < min_id`, so
/// the non-overlap test agrees with the order the elements are merged in.
/// Claimed ranges, also for a clipped block: conservative, since a decoded
/// block's claim is exact ([`hold_decoded_claim`]) and its remaining
/// elements lie inside it. A fresh blob compared before decoding is decoded
/// before it is emitted, so the claim it was routed by is checked then.
fn blob_entirely_before(a: &crate::blob_meta::BlobIndex, b: &crate::blob_meta::BlobIndex) -> bool {
    crate::osm_id::blob_osm_last_key(a.min_id, a.max_id)
        < crate::osm_id::blob_osm_first_key(b.min_id, b.max_id)
}

/// Run the block-pair merge over one work unit of one kind.
///
/// `old` and `new` hold the unit's blobs of `kind`, whose headers the input
/// cursors checked for indexdata and canonical order. Falls through to
/// element-level comparison for overlapping blocks.
///
/// When `skip_equal_blobs` is true, a fresh overlapping blob pair (neither
/// side partly consumed, neither crossing the window) with identical claims
/// and identical compressed payload emits `BlobEqual` without
/// decompression. Text diff with `!suppress_common` prints unchanged
/// elements and passes `false`; text diff with `suppress_common`, the
/// count-only `diff_stats` and derive pass `true`.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_lines)]
pub(crate) fn block_pair_merge_phase<S: MergeSink>(
    old: &mut BlockPairSide<'_>,
    new: &mut BlockPairSide<'_>,
    kind: ElementKind,
    skip_equal_blobs: bool,
    sink: &mut S,
    stats: &mut BlockPairMergeStats,
    cancel: &crate::host::Recorder,
) -> Result<()> {
    // Each side's decoded block and the cursor borrowing it are separate
    // locals, as in `stream_merge_phase`: a block that outlives several of
    // the peer's is read on from where the last round left it. A cursor is
    // `None` exactly when its side has no residual, and every write of a
    // block slot is followed by a write of its cursor before the cursor is
    // read again, which is what lets the borrow checker see that no
    // borrow of the replaced block survives.
    let mut old_state: Option<BlockState> = None;
    let mut new_state: Option<BlockState> = None;
    let mut old_cur: Option<ElementCursor<'_>> = None;
    let mut new_cur: Option<ElementCursor<'_>> = None;

    loop {
        // Once per merge step, each of which decodes at most one blob per
        // side.
        cancel.check()?;
        // Fast path: both sides need fresh blobs (no residuals). Taken
        // without decompressing so the compressed bytes can be compared.
        // Only here: a residual is partly consumed, and comparing it whole
        // against a fresh blob would count its consumed elements twice.
        if old_cur.is_none() && new_cur.is_none() {
            let op = old.next_blob();
            let np = new.next_blob();

            match (op, np) {
                (None, None) => break,
                (Some(op), None) => {
                    let os = old.decode(op)?;
                    emit_block(&os, true, kind, sink, stats)?;
                    drain_remaining(old, true, kind, sink, stats, cancel)?;
                    break;
                }
                (None, Some(np)) => {
                    let ns = new.decode(np)?;
                    emit_block(&ns, false, kind, sink, stats)?;
                    drain_remaining(new, false, kind, sink, stats, cancel)?;
                    break;
                }
                (Some(op), Some(np)) => {
                    if blob_entirely_before(&op.index, &np.index) {
                        let os = old.decode(op)?;
                        emit_block(&os, true, kind, sink, stats)?;
                        // Hold the new blob undecoded - the next round can
                        // try the byte comparison on it.
                        new.hold();
                        continue;
                    }
                    if blob_entirely_before(&np.index, &op.index) {
                        let ns = new.decode(np)?;
                        emit_block(&ns, false, kind, sink, stats)?;
                        old.hold();
                        continue;
                    }
                    if skip_equal_blobs && blobs_byte_equal(old, &op, new, &np)? {
                        stats.pairs_byte_equal += 1;
                        stats.elements_byte_equal =
                            stats.elements_byte_equal.saturating_add(op.index.count);
                        sink.record(
                            kind,
                            BlockMergeAction::BlobEqual {
                                count: op.index.count,
                                first: crate::osm_id::blob_osm_first_id(
                                    op.index.min_id,
                                    op.index.max_id,
                                ),
                                last: blob_last(&op.index),
                            },
                        )?;
                        continue;
                    }
                    stats.pairs_overlapping_decoded += 1;
                    let os = old.decode(op)?;
                    let ns = new.decode(np)?;
                    stats.elements_overlapping_decoded +=
                        os.scan.element_count + ns.scan.element_count;
                    old_state = Some(os).filter(|bs| !bs.spent());
                    old_cur = old_state.as_ref().map(BlockState::cursor);
                    new_state = Some(ns).filter(|bs| !bs.spent());
                    new_cur = new_state.as_ref().map(BlockState::cursor);
                }
            }
        }

        // Slow path: at least one side has a decoded residual block. A side
        // without one takes its next block, and a cursor over it, here; the
        // cursor is always rewritten right after its block is replaced.
        if old_cur.is_none() {
            old_state = old.next_decoded()?;
            old_cur = old_state.as_ref().map(BlockState::cursor);
        }
        if new_cur.is_none() {
            new_state = new.next_decoded()?;
            new_cur = new_state.as_ref().map(BlockState::cursor);
        }

        match (old_cur.take(), new_cur.take()) {
            (None, None) => break,
            (Some(oc), None) => emit_run(oc, true, kind, sink, stats)?,
            (None, Some(nc)) => emit_run(nc, false, kind, sink, stats)?,
            (Some(mut oc), Some(mut nc)) => {
                let (Some(os), Some(ns)) = (old_state.as_ref(), new_state.as_ref()) else {
                    return Err(crate::Error::internal(
                        "block-pair merge: a cursor outlived its block",
                    ));
                };
                if blob_entirely_before(&os.index, &ns.index) {
                    emit_run(oc, true, kind, sink, stats)?;
                    new_cur = Some(nc);
                    continue;
                }
                if blob_entirely_before(&ns.index, &os.index) {
                    emit_run(nc, false, kind, sink, stats)?;
                    old_cur = Some(oc);
                    continue;
                }
                let outcome = merge_decoded_pair(os, ns, &mut oc, &mut nc, kind, sink)?;
                if outcome.old_has_more {
                    old_cur = Some(oc);
                }
                if outcome.new_has_more {
                    new_cur = Some(nc);
                }
            }
        }
    }

    Ok(())
}

/// Whether a fresh pending pair has identical index claims, compression kind,
/// declared `raw_size` and compressed bytes - every envelope input the
/// decoder reads, so the two decode alike or fail alike, and the pair is
/// believed without decoding either (a corrupt payload or a false claim in a
/// skipped pair goes unseen; nothing here validates). Never for a
/// pair crossing the window: a clipped block's count is not its claim.
/// The envelopes are parsed (and a malformed one refused) only for a pair
/// whose claims match.
///
/// Never for a claim whose range cannot name its first ID either, a range
/// spanning negative and positive IDs, whose elements start at 0 or at any
/// negative: there the lower bound on its first key and the first key it
/// proves present differ. Derive needs the skipped pair's exact first ID to
/// see an ID that repeats across its edge. That pair is decoded; a sorted input holds at most one such
/// blob per kind.
fn blobs_byte_equal(
    old: &BlockPairSide<'_>,
    op: &BlobDesc,
    new: &BlockPairSide<'_>,
    np: &BlobDesc,
) -> Result<bool> {
    if op.index.min_id != np.index.min_id
        || op.index.max_id != np.index.max_id
        || op.index.count != np.index.count
        || crate::osm_id::blob_osm_first_key(op.index.min_id, op.index.max_id)
            != crate::osm_id::blob_osm_present_first_key(op.index.min_id, op.index.max_id)
    {
        return Ok(false);
    }
    if old.window.crosses(op) {
        return Ok(false);
    }
    let a = old.payload(op)?;
    let b = new.payload(np)?;
    Ok(match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    })
}

/// Two-pointer element merge over a pair of decoded blocks, each bounded to
/// its window part.
///
/// Processes elements up to `merge_up_to` ID (inclusive). Elements beyond that
/// boundary in either block are left unconsumed for the caller to handle.
///
/// Both cursors advance past what is consumed and stay at the first element
/// left, so the next round resumes there. Returns a [`MergePairOutcome`]:
/// whether either side still holds elements past the boundary.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn element_merge_pair<S: MergeSink>(
    old_iter: &mut ElementCursor<'_>,
    new_iter: &mut ElementCursor<'_>,
    merge_up_to: i64,
    kind: ElementKind,
    sink: &mut S,
) -> Result<MergePairOutcome> {
    // `osm_id_cmp`, not raw `<=`: every ordering decision below already
    // uses it, and for negative IDs the two disagree - a raw boundary test
    // would cut the streams somewhere the merge order does not.
    let in_range = |&id: &i64| crate::osm_id::osm_id_cmp(id, merge_up_to).is_le();
    let pair = Pair::new(&old_iter.view, &new_iter.view);
    let equality = sink.equality();
    let details = sink.details();

    loop {
        let old_head = old_iter.peek_id()?;
        let new_head = new_iter.peek_id()?;
        // Equal IDs pair in the order they occur on each side, as on the
        // element stream, wherever the blobs happen to end. An ID may repeat
        // in canonical order, and a block that has run out may be followed
        // by a blob starting with the same ID: its next blob starts at or
        // after its claimed last, which is at or after the boundary. So a
        // head at the boundary ID whose peer's block is exhausted is not
        // single-sided yet; it waits, as a residual, for the peer's next
        // blob. A head below the boundary cannot meet that next blob, and a
        // peer still holding an element (necessarily past the boundary)
        // has no more of the ID, so both are decided here.
        let order = match (old_head.filter(in_range), new_head.filter(in_range)) {
            (None, None) => break,
            (Some(o_id), None) => {
                if o_id == merge_up_to && new_head.is_none() {
                    break;
                }
                std::cmp::Ordering::Less
            }
            (None, Some(n_id)) => {
                if n_id == merge_up_to && old_head.is_none() {
                    break;
                }
                std::cmp::Ordering::Greater
            }
            (Some(o_id), Some(n_id)) => crate::osm_id::osm_id_cmp(o_id, n_id),
        };
        match order {
            std::cmp::Ordering::Less => {
                let row = old_iter.take_head()?;
                let old = old_iter.change(&row, details.only[0])?;
                sink.record(kind, BlockMergeAction::ElementOldOnly(old))?;
            }
            std::cmp::Ordering::Greater => {
                let row = new_iter.take_head()?;
                let new = new_iter.change(&row, details.only[1])?;
                sink.record(kind, BlockMergeAction::ElementNewOnly(new))?;
            }
            std::cmp::Ordering::Equal => {
                let old = old_iter.take_head()?;
                let new = new_iter.take_head()?;
                let action = if pair.equal(
                    (&old_iter.view, &new_iter.view),
                    &old,
                    &new,
                    equality,
                    (&mut old_iter.metadata, &mut new_iter.metadata),
                )? {
                    BlockMergeAction::ElementEqual {
                        id: old.id,
                        version: details
                            .common_version
                            .then(|| old_iter.version(&old))
                            .transpose()?
                            .flatten(),
                    }
                } else {
                    BlockMergeAction::ElementModified {
                        old: old_iter.change(&old, details.modified[0])?,
                        new: new_iter.change(&new, details.modified[1])?,
                    }
                };
                sink.record(kind, action)?;
            }
        }
    }

    Ok(MergePairOutcome {
        old_has_more: old_iter.peek_id()?.is_some(),
        new_has_more: new_iter.peek_id()?.is_some(),
    })
}

/// What one [`element_merge_pair`] call did, and what it left behind.
///
/// `*_has_more` is what the bounded cursor actually observed, not what
/// the blob's indexdata claims; the residual decision is made from these.
struct MergePairOutcome {
    /// The side keeps a residual: elements past the boundary, or repeats of
    /// the boundary ID held for the peer's next blob.
    old_has_more: bool,
    new_has_more: bool,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::block_builder::{BlockBuilder, Metadata};
    use crate::osm_id::osm_id_key;
    use crate::read::wire_fixtures::field_bytes;

    /// A header frame, then one indexed node blob per `(id, missing)`: its
    /// claim is that node, and `missing` bytes of the last one's payload
    /// are cut off the end of the file. `unindexed` drops the last one's
    /// claim.
    fn cursor_fixture(path: &Path, nodes: &[i64], missing: usize, unindexed: bool) {
        use crate::read::wire_schema::blob_header;
        use crate::write::writer::{Compression, PbfWriter};
        use protohoggr::{encode_bytes_field, encode_int32_field};
        let mut pbf = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut pbf, Compression::None);
            writer
                .write_header(&crate::write::HeaderBuilder::new().build().expect("header"))
                .expect("write header");
            writer.flush().expect("flush");
        }
        for (i, &id) in nodes.iter().enumerate() {
            let last = i + 1 == nodes.len();
            let mut builder = BlockBuilder::new();
            builder.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            let block = builder.take_owned().expect("take").expect("block");
            let mut body = Vec::new();
            encode_bytes_field(&mut body, crate::read::wire_schema::blob::RAW, &block.bytes);
            let mut header = Vec::new();
            encode_bytes_field(&mut header, blob_header::TYPE, b"OSMData");
            if !(last && unindexed) {
                encode_bytes_field(
                    &mut header,
                    blob_header::INDEXDATA,
                    &block.index.serialize(),
                );
            }
            let cut = if last { missing } else { 0 };
            encode_int32_field(
                &mut header,
                blob_header::DATASIZE,
                i32::try_from(body.len() + cut).expect("size"),
            );
            pbf.extend_from_slice(&u32::try_from(header.len()).expect("len").to_be_bytes());
            pbf.extend_from_slice(&header);
            pbf.extend_from_slice(&body);
        }
        std::fs::write(path, pbf).expect("write fixture");
    }

    /// The cursor's walk to the way section and on to the end, on the
    /// stream and by position, as (error text, blob, offset).
    fn cursor_outcome(path: &Path, positional: bool) -> Option<(String, Option<u64>, Option<u64>)> {
        let host = crate::host::Host::for_tests();
        let entered = host.enter().expect("enter");
        let mut cursor =
            BlobCursor::open(path.into(), false, positional, &entered).expect("open cursor");
        let result = cursor
            .reaches(ElementKind::Way)
            .and_then(|_| cursor.finish());
        result.err().map(|err| {
            (
                err.to_string(),
                err.blob_index(),
                err.byte_offset().map(|o| o.0),
            )
        })
    }

    /// The pair cursor reports the same fault at the same place whether it
    /// streams or reads by position (a kind-restricted `diff`): a frame both
    /// out of claimed order and truncated is the claim-order error, judged
    /// from its header before its payload is accounted for; a truncated
    /// frame without a readable claim is the truncation, its payload
    /// accounted for before the missing claim is refused.
    #[test]
    fn the_positional_cursor_refuses_as_the_stream_does() {
        let dir = crate::path_guard::tests::scratch();
        for (name, nodes, unindexed, expect) in [
            ("order", &[10_i64, 5][..], false, "order"),
            ("unindexed", &[10, 20][..], true, "truncated"),
        ] {
            let path = dir.path().join(format!("{name}.osm.pbf"));
            cursor_fixture(&path, nodes, 3, unindexed);
            let stream = cursor_outcome(&path, false).expect("the stream refuses");
            let positional = cursor_outcome(&path, true).expect("the positional walk refuses");
            assert!(stream.0.contains(expect), "{name}: {}", stream.0);
            assert_eq!(positional, stream, "{name}");
        }
    }

    /// A run drained from a pending head crosses from a visibility-only
    /// dense group into a complete one, and every emitted element is the
    /// one the block's own iterator yields at that position.
    #[test]
    fn run_elements_match_the_block_iterator_across_dense_groups() {
        use crate::block_builder::DenseMetadata;
        use crate::read::dense::DenseColumns;
        let mut builder = BlockBuilder::new();
        let meta = |id: i32| Metadata {
            version: 3,
            timestamp: 1_600_000_000 + i64::from(id),
            changeset: 100 + i64::from(id),
            uid: 10 + id,
            user: if id % 2 == 0 { "east" } else { "west" },
            visible: id % 3 != 0,
        };
        for id in 1..=3 {
            builder.add_node_dense(
                i64::from(id),
                id,
                -id,
                [("k", "v")],
                Some(&DenseMetadata {
                    meta: meta(id),
                    columns: DenseColumns::from_presence([false, false, false, false, false, true]),
                    explicit: DenseColumns::default(),
                }),
            );
        }
        for id in 4..=7 {
            builder.add_node(i64::from(id), id, -id, [], Some(&meta(id)));
        }
        let block = builder.take_owned().unwrap().unwrap();
        let mut body = Vec::new();
        field_bytes(&mut body, 1, &block.bytes);
        let frames = [Frame {
            desc: BlobDesc {
                blob_index: 0,
                frame_offset: 0,
                index: block.index,
                prev_last: None,
            },
            body: Arc::new(body),
        }];
        let path = Arc::from(Path::new("new.pbf"));
        let window = Window {
            start: Some(osm_id_key(2)),
            end: None,
        };
        let mut side = BlockPairSide::new(&frames, &path, window, BlockDecode::OscShared);
        let state = side.next_decoded().unwrap().unwrap();
        assert_eq!(state.full().unwrap().groups().count(), 2);
        let expected: Vec<String> = state
            .full()
            .unwrap()
            .elements()
            .skip(1)
            .map(|element| format!("{element:?}"))
            .collect();
        assert_eq!(expected.len(), 6);
        let mut cursor = state.cursor();
        assert_eq!(cursor.peek_id().unwrap(), Some(2));
        let run = BlockRun { cursor, count: 6 };
        let mut got = Vec::new();
        run.try_for_each(ElementDetail::Full, |change| {
            got.push(format!("{:?}", change.full()?));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, expected);
    }

    #[test]
    fn shared_full_reader_replays_dense_deltas_across_a_clipped_window() {
        let mut builder = BlockBuilder::new();
        for id in 1..=6 {
            builder.add_node(
                i64::from(id),
                10 * id,
                -10 * id,
                [("name", "bench")],
                Some(&Metadata {
                    version: 2,
                    timestamp: 1_600_000_000 + i64::from(id),
                    changeset: 100 + i64::from(id),
                    uid: 10 + id,
                    user: if id % 2 == 0 { "east" } else { "west" },
                    visible: true,
                }),
            );
        }
        let block = builder.take_owned().unwrap().unwrap();
        let mut body = Vec::new();
        field_bytes(&mut body, 1, &block.bytes);
        let mut frames = [Frame {
            desc: BlobDesc {
                blob_index: 4,
                frame_offset: 120,
                index: block.index,
                prev_last: None,
            },
            body: Arc::new(body),
        }];
        let path = Arc::from(Path::new("new.pbf"));
        let window = Window {
            start: Some(osm_id_key(3)),
            end: Some(osm_id_key(6)),
        };
        let mut side = BlockPairSide::new(&frames, &path, window, BlockDecode::OscShared);
        let state = side.next_decoded().unwrap().unwrap();
        assert!(matches!(state.payload, BlockPayload::Shared(_)));
        assert_eq!(state.full().unwrap().payload(), block.bytes);
        assert_eq!((state.skip, state.end), (2, 5));
        let mut cursor = state.cursor();
        assert_eq!(cursor.peek_id().unwrap(), Some(3));
        // Emit slots 2 and 4: the clipped prefix and the gap at slot 3 are
        // folded into the metadata, never emitted.
        for slot in [2_usize, 4] {
            let mut row = cursor.take().unwrap().unwrap();
            if slot == 4 {
                assert_eq!(row.id, 4, "slot 3 is passed over");
                row = cursor.take().unwrap().unwrap();
            }
            let Element::DenseNode(node) = cursor.output(&row, ElementDetail::Full).unwrap() else {
                panic!("expected a dense node at slot {slot}");
            };
            let id = i32::try_from(slot + 1).unwrap();
            assert_eq!(node.id(), i64::from(id));
            assert_eq!(node.decimicro_lat().unwrap(), 10 * id);
            assert_eq!(node.tags().next(), Some(("name", "bench")));
            let info = node.info().unwrap();
            assert_eq!(info.changeset(), 100 + i64::from(id));
            assert_eq!(info.uid(), 10 + id);
            assert_eq!(info.user().unwrap(), "west");
        }

        frames[0].desc.index.count += 1;
        let mut side = BlockPairSide::new(&frames, &path, window, BlockDecode::OscShared);
        let err = side.next_decoded().map(drop).unwrap_err();
        assert!(matches!(
            err.kind(),
            crate::ErrorKind::IndexdataMismatch { .. }
        ));
        assert_eq!(err.source_path(), Some(path.as_ref()));
        assert_eq!(err.blob_index(), Some(4));
        assert_eq!(err.byte_offset(), Some(crate::ByteOffset(120)));
    }
}
