//! Way classification of a dependency multi-extract, and the way output encoded
//! in the same walk.

use std::cell::RefCell;

use crate::block_builder::{BlockBuilder, OwnedBlock};
use crate::commands::clean::CleanAttrs;
use crate::commands::clean::clean_partial_metadata;
use crate::commands::pbf_output::{ensure_way_capacity_local, flush_local};
use crate::commands::prepared::{Admission, may_lose_tag_index};
use crate::owned::{WayCoords, WayScratch, element_metadata};
use crate::read::blob_wire::MAX_BLOB_DATASIZE;
use crate::read::block::{SelectionBlock, SelectionRefs};
use crate::{Element, ElementKind, Result, Way};

use super::common::{Extent, WayOrder, widen};
use super::membership::{BatchBuilder, Membership, PageBatch, regions_of};
use super::multi::RegionFraming;
use super::multi_dep::and_not;
use super::node_frames::RegionFrame;

/// Add `way` to the builder of every region in `mask`, as each region's output
/// takes it.
pub(super) fn add_way<'a>(
    way: &Way<'a>,
    mask: &[u64],
    coords: WayCoords,
    clean: &CleanAttrs,
    scratch: &mut WayScratch,
    builders: &mut [BlockBuilder],
    output: &mut [Vec<OwnedBlock>],
) -> Result<()> {
    scratch.prepare(way, coords)?;
    let meta = clean_partial_metadata(
        element_metadata(ElementKind::Way, way.id(), &way.info())?,
        clean,
    );
    for i in regions_of(mask) {
        ensure_way_capacity_local(&mut builders[i], &mut output[i])?;
        scratch.write(&mut builders[i], way.tags(), meta.as_ref());
    }
    Ok(())
}

/// What one way blob adds to the memberships: the matched ways, the nodes they
/// pull in, and the ID extent and order of every way, matched or not.
pub(super) struct WayMatches {
    pub(super) ways: PageBatch,
    pub(super) nodes: PageBatch,
    pub(super) extent: Extent,
    pub(super) order: WayOrder,
}

/// One worker's way classifier.
pub(super) struct WayMatcher<'a> {
    spatial: &'a Membership,
    all_regions: &'a [u64],
    ways: BatchBuilder,
    nodes: BatchBuilder,
    extent: Extent,
    order: WayOrder,
    /// The regions the record at hand matches.
    record: Vec<u64>,
    ref_mask: Vec<u64>,
    add: Vec<u64>,
}

impl<'a> WayMatcher<'a> {
    pub(super) fn new(regions: usize, spatial: &'a Membership, all_regions: &'a [u64]) -> Self {
        let words = all_regions.len();
        Self {
            spatial,
            all_regions,
            ways: BatchBuilder::new(regions),
            nodes: BatchBuilder::new(regions),
            extent: None,
            order: WayOrder::default(),
            record: vec![0; words],
            ref_mask: vec![0; words],
            add: vec![0; words],
        }
    }

    /// Classify one way record by its refs. Returns whether it matches a region.
    fn classify(&mut self, id: i64, refs: impl Iterator<Item = i64> + Clone) -> bool {
        self.order.observe(id);
        widen(&mut self.extent, id);
        self.record.fill(0);
        for r in refs.clone() {
            if self.spatial.or_into(r, &mut self.record) && self.record == self.all_regions {
                break;
            }
        }
        if self.record.iter().all(|&word| word == 0) {
            return false;
        }
        self.ways.push_mask(id, &self.record);
        // This record's refs join its regions, less those each ref is already
        // spatial in (`outside_way_node_ids`' rule, per region).
        for r in refs {
            self.spatial.mask_into(r, &mut self.ref_mask);
            if and_not(&self.record, &self.ref_mask, &mut self.add) {
                self.nodes.push_mask(r, &self.add);
            }
        }
        true
    }

    /// The blob's matches, leaving the classifier ready for the next blob.
    fn finish(&mut self) -> WayMatches {
        WayMatches {
            ways: self.ways.finish(),
            nodes: self.nodes.finish(),
            extent: self.extent.take(),
            order: std::mem::take(&mut self.order),
        }
    }

    /// Classify every way of `block`.
    pub(super) fn classify_block(&mut self, block: &SelectionBlock) -> Result<WayMatches> {
        for way in block.classify()?.ways() {
            self.classify(way.id(), way.refs());
        }
        Ok(self.finish())
    }
}

/// What the workers need to encode ways as the write pass does.
pub(super) struct WayFraming<'a> {
    pub(super) framing: &'a RegionFraming<'a>,
    pub(super) admission: Admission,
    pub(super) coords: WayCoords,
    pub(super) clean: &'a CleanAttrs,
}

/// One worker's output under construction, by region.
pub(super) struct WayFrameLocal {
    builders: Vec<BlockBuilder>,
    output: Vec<Vec<OwnedBlock>>,
    counts: Vec<u64>,
    way: WayScratch,
}

impl WayFrameLocal {
    pub(super) fn new(regions: usize) -> Self {
        Self {
            builders: (0..regions).map(|_| BlockBuilder::new()).collect(),
            output: (0..regions).map(|_| Vec::new()).collect(),
            counts: vec![0; regions],
            way: WayScratch::default(),
        }
    }

    /// Drop what a blob left behind.
    fn reset(&mut self) {
        for (builder, output) in self.builders.iter_mut().zip(&mut self.output) {
            if !builder.is_empty() {
                *builder = BlockBuilder::new();
            }
            output.clear();
        }
        self.counts.fill(0);
    }
}

impl WayFraming<'_> {
    /// [`WayMatcher::classify_block`], and the blob's output for every region if
    /// it could be encoded and kept. Plans of at most 64 regions only.
    ///
    /// The output holds as long as no other record of these way IDs exists and no
    /// later phase adds a way to the blob, which the caller checks. Only a failure
    /// the classification meets is reported. Any other is the write pass's, which
    /// then reads the blob.
    pub(super) fn classify_block(
        &self,
        block: &SelectionBlock,
        matcher: &mut WayMatcher<'_>,
        local: &mut WayFrameLocal,
    ) -> Result<(WayMatches, Option<Vec<RegionFrame>>)> {
        if !self.admission.is_open() {
            return Ok((matcher.classify_block(block)?, None));
        }
        local.reset();
        if self.encode(block, matcher, local).is_err() {
            drop(matcher.finish());
            return Ok((matcher.classify_block(block)?, None));
        }
        let matches = matcher.finish();
        // A blob that repeats an ID may have matched by one record alone.
        let frames = matches
            .order
            .is_increasing()
            .then(|| self.frame(local).ok().flatten())
            .flatten()
            .filter(|frames| {
                let held = frames.capacity() * size_of::<RegionFrame>()
                    + frames.iter().map(|f| f.bytes.capacity()).sum::<usize>();
                self.admission.admit(held)
            });
        Ok((matches, frames))
    }

    /// Classify and encode in one walk. The matches are provisional until this
    /// succeeds.
    fn encode(
        &self,
        block: &SelectionBlock,
        matcher: &mut WayMatcher<'_>,
        local: &mut WayFrameLocal,
    ) -> Result<()> {
        let WayFrameLocal {
            builders,
            output,
            counts,
            way: scratch,
        } = local;
        // The way at hand: its ID is offered first, then its refs, then itself.
        let at_hand = RefCell::new((matcher, 0));
        block.visit_retained_by_refs(
            |id| at_hand.borrow_mut().1 = id,
            &|refs: SelectionRefs<'_>| {
                let (matcher, id) = &mut *at_hand.borrow_mut();
                match refs {
                    SelectionRefs::Way(refs) => matcher.classify(*id, refs),
                    SelectionRefs::Relation(_) => false,
                }
            },
            |element| {
                let Element::Way(way) = &element else {
                    return Err(crate::Error::internal("extract: expected a matched way"));
                };
                let mask = [at_hand.borrow().0.record[0]];
                for i in regions_of(&mask) {
                    counts[i] += 1;
                }
                add_way(
                    way,
                    &mask,
                    self.coords,
                    self.clean,
                    scratch,
                    builders,
                    output,
                )
            },
        )
    }

    /// The blob's finished output, or `None` if there is none to keep.
    fn frame(&self, local: &mut WayFrameLocal) -> Result<Option<Vec<RegionFrame>>> {
        for (builder, output) in local.builders.iter_mut().zip(&mut local.output) {
            flush_local(builder, output)?;
        }
        // A block near the blob limit may be cut, and each piece gets a tag
        // index of its own, which `may_lose_tag_index` cannot judge from here.
        let may_be_cut = |block: &OwnedBlock| block.bytes.len() as u64 >= MAX_BLOB_DATASIZE / 2;
        if local.output.iter().all(Vec::is_empty)
            || local
                .output
                .iter()
                .flatten()
                .any(|block| may_be_cut(block) || may_lose_tag_index(block))
        {
            return Ok(None);
        }
        let mut frames = Vec::new();
        for (region, output) in local.output.iter_mut().enumerate() {
            // The region's count goes with its first frame.
            let mut elements = local.counts[region];
            for bytes in self.framing.frame_region(region, output.drain(..))? {
                frames.push(RegionFrame {
                    region,
                    elements: std::mem::take(&mut elements),
                    bytes,
                });
            }
        }
        Ok(Some(frames))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::{Cell, RefCell};

    use crate::ElementKind;
    use crate::read::block::{BlockBuffer, SelectionRefs};
    use crate::read::wire_fixtures::{
        Group, block, dense, field_bytes, mutations, projection_fixtures, way,
    };

    /// A block whose ways are kept is never read by the write pass, so the walk
    /// that encodes them must refuse whatever that read or the classification
    /// refuses.
    #[test]
    fn the_merged_walk_accepts_only_what_both_single_walks_accept() {
        let mut inputs = Vec::new();
        for (_, bytes) in projection_fixtures() {
            inputs.extend(mutations(&bytes).into_iter().map(|(_, b)| b));
            inputs.push(bytes);
        }
        // Metadata for no nodes, beside a way.
        let mut empty = dense(&[], &[]);
        field_bytes(&mut empty, 5, &[0x0a, 1, 2]);
        let group = Group {
            dense: Some(empty),
            ways: vec![way(10, &[1], (1, 2))],
            ..Group::default()
        };
        inputs.push(block(&["", "k", "v"], &[group]));

        let mut accepted = 0;
        let mut last = [None, None];
        for input in inputs {
            let (mut strings, mut groups) = (Vec::new(), Vec::new());
            let buffer = BlockBuffer::new(input, None, &mut strings, &mut groups, None);
            let Ok(block) = buffer.for_selection() else {
                continue;
            };
            let at_hand = Cell::new(0);
            let matched = RefCell::new(Vec::new());
            let merged = block.visit_retained_by_refs(
                |id| at_hand.set(id),
                &|refs| {
                    let SelectionRefs::Way(_) = refs else {
                        return false;
                    };
                    matched.borrow_mut().push(at_hand.get());
                    true
                },
                |_| Ok(()),
            );
            let matched = matched.borrow();
            let written = block.visit_retained(
                |kind, id| kind == ElementKind::Way && matched.contains(&id),
                |_| Ok(()),
            );
            if merged.is_ok() {
                accepted += 1;
                written.as_ref().unwrap();
                block.classify().unwrap();
            }
            last = [merged, written].map(|result| result.err().map(|e| e.to_string()));
        }
        assert!(accepted > 0);
        let [merged, written] = last;
        assert!(written.is_some(), "metadata for no nodes was accepted");
        assert_eq!(merged, written);
    }
}
