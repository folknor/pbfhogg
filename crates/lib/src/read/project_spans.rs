//! Reference arrays and ID extents read through the block validator instead
//! of a built block: [`WaySpans`] (the way phase of `check --refs`,
//! `getid --add-referenced`'s first pass), [`RelationSpans`] (the relation
//! phase of `check --refs`) and [`KindTally`].
//!
//! Each records positions in the validated bytes, not copies, and reads them
//! back only from the accepted blob, as `project_ids` does.

use super::block::{GroupProjection, Span};
use super::elements::{MemberIdIter, WayRefIter};
use super::project_ids::SpanSource;
use super::wire::{WireDenseInfo, WireDenseNodes, WireInfo, WireNode, WireRelation, WireWay};
use crate::ElementKind;
use crate::idset::IdSet;

/// A way's ID and the position of its `refs` array.
#[derive(Clone, Copy)]
pub(crate) struct WaySpan {
    pub(crate) id: i64,
    refs: Span,
}

impl WaySpan {
    /// The way's node refs, decoded from `bytes` (the accepted blob) as
    /// [`Way::refs`](super::elements::Way::refs) decodes them.
    pub(crate) fn refs(
        self,
        source: &(impl SpanSource + ?Sized),
    ) -> crate::error::Result<WayRefIter<'_>> {
        Ok(WayRefIter::delta_decoded(source.span(self.refs)?))
    }
}

/// The ways of a block, each as its ID and the position of its `refs`
/// array, in element-walk order (the validator hands ways over in the order
/// the walk yields them). With `only`, just the ways whose ID it holds: a
/// read-only test on a set nobody mutates during the scan, so the hook stays
/// provisional.
pub(crate) struct WaySpans<'s> {
    only: Option<&'s IdSet>,
    ways: &'s mut Vec<WaySpan>,
}

impl<'s> WaySpans<'s> {
    /// The projection recording into `ways`, which it clears.
    pub(crate) fn new(only: Option<&'s IdSet>, ways: &'s mut Vec<WaySpan>) -> Self {
        ways.clear();
        WaySpans { only, ways }
    }
}

impl GroupProjection for WaySpans<'_> {
    fn way(&mut self, way: &WireWay<'_>, _info: Option<&WireInfo>, _: usize) {
        if self.only.is_none_or(|only| only.get(way.id)) {
            self.ways.push(WaySpan {
                id: way.id,
                refs: Span::of(way.refs_data),
            });
        }
    }
}

/// A relation's ID and the positions of its `memids` and `types` arrays.
#[derive(Clone, Copy)]
pub(crate) struct RelationSpan {
    pub(crate) id: i64,
    memids: Span,
    types: Span,
}

impl RelationSpan {
    /// The relation's typed member IDs, decoded from `bytes` (the accepted
    /// blob) as [`Relation::members`](super::elements::Relation::members)
    /// decodes them, roles aside.
    pub(crate) fn members(
        self,
        source: &(impl SpanSource + ?Sized),
    ) -> crate::error::Result<MemberIdIter<'_>> {
        Ok(MemberIdIter::new(
            source.span(self.memids)?,
            source.span(self.types)?,
        ))
    }
}

/// The relations of a block, each as its ID and its member arrays'
/// positions, in element-walk order.
pub(crate) struct RelationSpans<'s> {
    relations: &'s mut Vec<RelationSpan>,
}

impl<'s> RelationSpans<'s> {
    /// The projection recording into `relations`, which it clears.
    pub(crate) fn new(relations: &'s mut Vec<RelationSpan>) -> Self {
        relations.clear();
        RelationSpans { relations }
    }
}

impl GroupProjection for RelationSpans<'_> {
    fn relation(&mut self, relation: &WireRelation<'_>, _info: Option<&WireInfo>) {
        self.relations.push(RelationSpan {
            id: relation.id,
            memids: Span::of(relation.memids_data),
            types: Span::of(relation.types_data),
        });
    }
}

/// The [`KindExtents`](crate::scan::classify::KindExtents) of a block: the
/// numeric minimum and maximum ID of every kind it holds, over every
/// occurrence, for a phase that observes an unindexed file's blobs so that
/// later phases can route and select them. It reads only the IDs the
/// validator already checked (a dense group's at its `dense` hook, after
/// its `id` array passed), so it adds no check and moves no error. Like
/// every projection it is handed back only with an accepted block.
#[derive(Default)]
pub(crate) struct KindTally {
    pub(crate) seen: crate::scan::classify::KindExtents,
}

impl GroupProjection for KindTally {
    fn node(&mut self, node: &WireNode<'_>, _info: Option<&WireInfo>) {
        self.seen.widen(ElementKind::Node, node.id);
    }

    fn way(&mut self, way: &WireWay<'_>, _info: Option<&WireInfo>, _: usize) {
        self.seen.widen(ElementKind::Way, way.id);
    }

    fn relation(&mut self, relation: &WireRelation<'_>, _info: Option<&WireInfo>) {
        self.seen.widen(ElementKind::Relation, relation.id);
    }

    fn dense(
        &mut self,
        dense: &WireDenseNodes<'_>,
        _ids: usize,
        _info: Option<&WireDenseInfo<'_>>,
    ) {
        // The array passed its varint checks before this hook fires, and
        // decodes as the element walk decodes it (wrapping signed deltas).
        for id in WayRefIter::delta_decoded(dense.id_data) {
            self.seen.widen(ElementKind::Node, id);
        }
    }
}
