//! Shared types and helpers across extract strategies.

use std::path::Path;

use crate::block_builder::{BlockBuilder, MemberData};
use crate::commands::clean::CleanAttrs;
use crate::read::block::{ClassificationBlock, SelectionBlock};
use crate::read::columnar::DenseNodeColumns;
use crate::read::input::PinnedInput;
use crate::read::wire::{Cursor, WIRE_LEN};
use crate::writer::PbfWriter;
use crate::{BlobFilter, Element, MemberId};

use super::super::Result;
use crate::commands::framed_blocks::FramedBlocks;
use crate::commands::pbf_output::{
    BlockSink, ensure_node_capacity_local, ensure_relation_capacity_local,
    ensure_way_capacity_local, flush_local,
};
pub(super) use crate::commands::spatial::BboxInt;
use crate::idset::IdSet;

use super::ExtractStats;
use super::node_frames::RetainedFrames;

// ---------------------------------------------------------------------------
// Node coordinates
// ---------------------------------------------------------------------------

/// Checked coordinates, using the same scaling rule as the node scanner
/// and dense column decoder. Emission also checks dependency nodes from
/// blobs that classification skipped on a disjoint bbox claim.
#[inline]
pub(super) fn dense_coords(node: &crate::DenseNode<'_>) -> crate::error::Result<(i32, i32)> {
    Ok((node.decimicro_lat()?, node.decimicro_lon()?))
}

/// Checked coordinates of a plain node.
#[inline]
pub(super) fn plain_coords(node: &crate::Node<'_>) -> crate::error::Result<(i32, i32)> {
    Ok((node.decimicro_lat()?, node.decimicro_lon()?))
}

/// Visit every node record's ID and classification location (checked stored
/// coordinates, or the undefined location for a deleted record; see
/// `ClassificationBlock::decode_dense_columns`) for ID membership and
/// occurrence counts. Dense occurrences precede plain ones. Emission still
/// walks the original block in source order.
pub(super) fn visit_node_coordinates(
    block: &ClassificationBlock<'_>,
    columns: &mut DenseNodeColumns,
    mut visit: impl FnMut(i64, i32, i32),
) -> crate::error::Result<()> {
    block.decode_dense_columns(columns)?;
    for ((&id, &lat), &lon) in columns.ids.iter().zip(&columns.lats).zip(&columns.lons) {
        visit(id, lat, lon);
    }
    for located in block.plain_locations() {
        let (id, lat, lon) = located?;
        visit(id, lat, lon);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Integer bbox + spatial filter
// ---------------------------------------------------------------------------

/// Build a [`BlobFilter`] that accepts all element types but spatially filters
/// node blobs: only node blobs whose coordinate bbox intersects the extraction
/// bbox are decompressed. Way and relation blobs always pass through.
///
/// Requires v2 indexdata with spatial bounds. Blobs without spatial indexdata
/// are conservatively passed through.
pub(super) fn spatial_blob_filter(bbox_int: &BboxInt) -> BlobFilter {
    BlobFilter::new(true, true, true).with_node_bbox(crate::BlobBbox::new(
        bbox_int.min_lat,
        bbox_int.max_lat,
        bbox_int.min_lon,
        bbox_int.max_lon,
    ))
}

// ---------------------------------------------------------------------------
// Blob schedule
// ---------------------------------------------------------------------------

/// Whether a node blob may be copied to the output as a raw frame.
///
/// Raw passthrough skips the decode/re-encode of a blob whose every node is
/// inside the region. The schedule builder can only nominate a blob, from
/// its indexdata bbox - an unverified claim (`check --index` exists to check
/// it). Nothing may be copied or counted on that claim alone: a lying bbox
/// used to put out-of-region nodes in the output, and a lying `count` used
/// to land in the "N in bbox" headline as if it had been observed.
///
/// So the classify phase, which decodes every node blob anyway, upgrades a
/// [`Candidate`](Passthrough::Candidate) to [`Verified`](Passthrough::Verified)
/// only after [`dense_only_payload`] has proved the payload holds nothing
/// but DenseNodes and every one of them landed in the region. The count
/// carried by `Verified` is the number of nodes that classify decoded, so
/// the stats stay observation. Only `Verified` is passed through; a
/// `Candidate` that was never verified is decoded like any other blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Passthrough {
    /// Decode and filter.
    No,
    /// The indexdata bbox claims containment; not yet checked.
    Candidate,
    /// Checked against the decoded payload: copy raw, count `nodes`.
    Verified { nodes: u64 },
}

/// Blob descriptor for pread schedule.
#[derive(Clone, Copy)]
pub(super) struct BlobDesc {
    /// Byte offset of the 4-byte frame length prefix (start of the entire blob frame).
    pub(super) frame_offset: u64,
    /// Total size of the blob frame (4-byte len + header + blob body).
    pub(super) frame_size: usize,
    pub(super) offset: u64,
    pub(super) size: usize,
    pub(super) kind: Option<crate::ElementKind>,
    /// Spatial bbox from indexdata (node blobs only, v2 format).
    pub(super) bbox: Option<crate::BlobBbox>,
    /// The blob's whole indexdata claim (kind, ID range, count), `None` for
    /// an unindexed blob. Sorted simple extract's fused kind passes rely on
    /// the ID range and check it exactly at decode.
    pub(super) index: Option<crate::blob_meta::BlobIndex>,
    /// Raw-passthrough state. See [`Passthrough`].
    pub(super) passthrough: Passthrough,
    /// The blob's place in the file, to locate a failure of the work on it.
    pub(super) blob_index: Option<u64>,
}

impl BlobDesc {
    /// Locate a failure of the work on this blob of `source`.
    #[cold]
    pub(super) fn locate(
        &self,
        source: &std::sync::Arc<Path>,
        err: crate::error::Error,
    ) -> crate::error::Error {
        err.locate_blob(crate::error::Location::new(
            Some(source),
            self.blob_index,
            Some(crate::ByteOffset(self.frame_offset)),
        ))
    }
}

// ---------------------------------------------------------------------------
// Sparse dependency schedules
// ---------------------------------------------------------------------------

pub(super) use crate::scan::classify::{Extent, KindExtents, widen};

/// An ID set a dependency schedule is cut against: whether any member may
/// lie in the inclusive signed range. A superset answer is safe (the
/// per-element test still decides); a false `false` drops a blob.
pub(super) trait MayHold {
    fn may_hold(&self, min_id: i64, max_id: i64) -> bool;
}

impl MayHold for IdSet {
    fn may_hold(&self, min_id: i64, max_id: i64) -> bool {
        self.any_in_numeric_range(min_id, max_id)
    }
}

pub(super) fn any_may_hold(sets: &[&dyn MayHold], extent: Extent) -> bool {
    extent.is_some_and(|(lo, hi)| sets.iter().any(|s| s.may_hold(lo, hi)))
}

/// What decides whether a complete-ways or smart write-schedule blob is
/// read. Way and relation extents are observed: the classify phases decode
/// every way and relation blob and tally every occurrence's ID, so no claim
/// is believed for them. A node blob's extent is its claimed
/// `min_id`/`max_id`, believed as its bbox is
/// (reference/indexdata-trust.md): node classify skips blobs by bbox, so it
/// cannot observe every node blob, and tallying the ones it decodes was
/// measured at planet (Berlin box, bygg) to add 2.4 s to a 12.7 s node
/// classify, for a check that only refuses false claims.
#[derive(Clone, Copy)]
pub(super) enum WriteSpan {
    Nodes(Extent),
    Ways(Extent),
    Relations(Extent),
    /// A blob of a file without indexdata, by what node classify, which
    /// decodes every such blob, observed of every kind it holds: it is read
    /// when any kind's extent may hold a member of that kind's sets. One
    /// holding no element is never read; the observing classify gave its
    /// empty dense messages the write pass's checks.
    Observed(KindExtents),
}

impl WriteSpan {
    /// Whether an observed blob may hold a member of the node, way or
    /// relation sets: the union over its kinds, so a mixed blob is read
    /// when any one of them may be selected.
    pub(super) fn observed_may_hold(
        seen: &KindExtents,
        nodes: &[&dyn MayHold],
        ways: &[&dyn MayHold],
        relations: &[&dyn MayHold],
    ) -> bool {
        any_may_hold(nodes, seen.nodes)
            || any_may_hold(ways, seen.ways)
            || any_may_hold(relations, seen.relations)
    }
}

/// A blob of a file without indexdata as a dependency engine's header walk
/// scheduled it: the node classify entry that observes it and its
/// write-schedule position, bound together so the observation reaches the
/// later phases and the write slot of that blob and no other.
#[derive(Clone, Copy, Debug)]
pub(super) struct Placed {
    pub(super) blob: crate::scan::classify::ScheduledBlob,
    pub(super) write: usize,
}

/// The later classify schedules of a file without indexdata, from what node
/// classify observed: the blobs holding ways (each with whether it holds
/// ways only) and the blobs holding relations, in file order.
pub(super) struct ObservedRoutes {
    pub(super) ways: Vec<crate::scan::classify::ScheduledBlob>,
    /// Per `ways` entry: the blob holds ways and no other element, so its
    /// write slot holds nothing a way classify does not see.
    pub(super) ways_only: Vec<bool>,
    pub(super) relations: Vec<crate::scan::classify::ScheduledBlob>,
}

/// Route each observed blob to the way and relation phases of the kinds it
/// holds, and resolve its write slot to its observation. A blob that holds
/// neither reaches neither phase; `slots` must hold
/// [`WriteSlot::Unobserved`] at every observed blob's write position.
pub(super) fn route_observed(
    observed: &crate::scan::classify::ObservedFile<Placed, KindExtents>,
    slots: &mut [WriteSlot],
) -> Result<ObservedRoutes> {
    let mut routes = ObservedRoutes {
        ways: Vec::new(),
        ways_only: Vec::new(),
        relations: Vec::new(),
    };
    for (placed, seen) in observed.iter() {
        match slots.get_mut(placed.write) {
            Some(slot @ WriteSlot::Unobserved) => *slot = WriteSlot::Observed(*seen),
            _ => {
                return Err(crate::error::Error::internal(
                    "extract: an observed blob names no unobserved write slot",
                ));
            }
        }
        if seen.ways.is_some() {
            routes.ways.push(placed.blob);
            routes
                .ways_only
                .push(seen.nodes.is_none() && seen.relations.is_none());
        }
        if seen.relations.is_some() {
            routes.relations.push(placed.blob);
        }
    }
    Ok(routes)
}

/// The entries of `schedule` (frame order kept) whose span may hold a
/// member of its kind's sets. `spans` holds one span per entry. Dropping a
/// blob drops only elements no set holds, so output and stats are those of
/// the full schedule.
pub(super) fn select_write_schedule(
    schedule: &[BlobDesc],
    spans: &[WriteSpan],
    nodes: &[&dyn MayHold],
    ways: &[&dyn MayHold],
    relations: &[&dyn MayHold],
) -> Result<Vec<BlobDesc>> {
    if spans.len() != schedule.len() {
        return Err(crate::error::Error::internal(
            "extract: write spans do not match the write schedule entry for entry",
        ));
    }
    Ok(schedule
        .iter()
        .zip(spans)
        .filter(|(_, span)| match **span {
            WriteSpan::Nodes(e) => any_may_hold(nodes, e),
            WriteSpan::Ways(e) => any_may_hold(ways, e),
            WriteSpan::Relations(e) => any_may_hold(relations, e),
            WriteSpan::Observed(seen) => {
                WriteSpan::observed_may_hold(&seen, nodes, ways, relations)
            }
        })
        .map(|(d, _)| *d)
        .collect())
}

/// The entries of a classify `schedule` whose observed extent (one per
/// entry) may hold a member of `sets`, in schedule order.
pub(super) fn select_by_extent(
    schedule: &[crate::scan::classify::ScheduledBlob],
    extents: &[Extent],
    sets: &[&dyn MayHold],
) -> Result<Vec<crate::scan::classify::ScheduledBlob>> {
    if extents.len() != schedule.len() {
        return Err(crate::error::Error::internal(
            "extract: observed extents do not match the classify schedule entry for entry",
        ));
    }
    Ok(schedule
        .iter()
        .zip(extents)
        .filter(|(_, e)| any_may_hold(sets, **e))
        .map(|(d, _)| *d)
        .collect())
}

/// One way blob's IDs as the repeat sweep sees them, observed in block
/// order across its groups: the first and last, and whether they strictly
/// increase in canonical order (`osm_id`). Canonical, not signed, so a
/// canonically sorted blob of negative IDs (`-1, -2`) counts as increasing.
#[derive(Clone, Copy)]
pub(super) struct WayOrder {
    ends: Option<(i64, i64)>,
    increasing: bool,
}

impl Default for WayOrder {
    fn default() -> Self {
        Self {
            ends: None,
            increasing: true,
        }
    }
}

impl WayOrder {
    #[inline]
    pub(super) fn observe(&mut self, id: i64) {
        self.ends = Some(match self.ends {
            None => (id, id),
            Some((first, last)) => {
                self.increasing &= !crate::osm_id::osm_id_le(id, last);
                (first, id)
            }
        });
    }

    /// Whether the blob's IDs strictly increase, so that none repeats in it.
    pub(super) fn is_increasing(self) -> bool {
        self.increasing
    }

    /// The span of canonical ordinals (`osm_id_ordinal`) the blob's IDs
    /// cover: exact when they increase, otherwise the ordinals of its whole
    /// signed `extent`, a superset (a mixed-sign extent covers 0, every
    /// negative down to its minimum, and the positives up to its maximum).
    fn span(self, extent: Extent) -> Option<(u64, u64)> {
        use crate::osm_id::osm_id_ordinal as ord;
        if self.increasing {
            return self.ends.map(|(first, last)| (ord(first), ord(last)));
        }
        extent.map(|(lo, hi)| {
            if lo >= 0 {
                (ord(lo), ord(hi))
            } else if hi <= 0 {
                (ord(hi), ord(lo))
            } else {
                (0, ord(hi))
            }
        })
    }
}

/// The entries of a way classify `schedule` that may hold another
/// occurrence of a way ID some other record also carries, cut to those whose
/// observed extent may hold a member of `sets`, in schedule order.
///
/// The write passes select ways by ID, so every record of a selected way ID
/// is written, and the refs of every one of those records must reach the
/// node sets, not only those of the record that matched (history files and
/// undeclared repeats). An ID with two occurrences lies either twice in one
/// blob, whose IDs then do not strictly increase, or in two blobs whose
/// inclusive ordinal spans then intersect (`orders`, one per schedule
/// entry). Every other blob holds each of its way IDs once in the whole
/// file, so its classify already saw every record of them. On canonically
/// sorted input without repeats no blob qualifies and the repair sweep reads
/// nothing.
pub(super) fn select_repeat_risky(
    schedule: &[crate::scan::classify::ScheduledBlob],
    extents: &[Extent],
    orders: &[WayOrder],
    sets: &[&dyn MayHold],
) -> Result<Vec<crate::scan::classify::ScheduledBlob>> {
    if extents.len() != schedule.len() || orders.len() != schedule.len() {
        return Err(crate::error::Error::internal(
            "extract: observed extents do not match the classify schedule entry for entry",
        ));
    }
    let risky = repeat_risky(orders, extents);
    Ok(schedule
        .iter()
        .zip(extents)
        .zip(&risky)
        .filter(|((_, e), risky)| **risky && any_may_hold(sets, **e))
        .map(|((d, _), _)| *d)
        .collect())
}

/// Per entry of `orders` (with its signed observed extent), whether that
/// blob may hold a way ID another record also carries (see
/// [`select_repeat_risky`]).
pub(super) fn repeat_risky(orders: &[WayOrder], extents: &[Extent]) -> Vec<bool> {
    let mut risky: Vec<bool> = orders.iter().map(|o| !o.increasing).collect();
    let mut by_lo: Vec<(u64, u64, usize)> = orders
        .iter()
        .zip(extents)
        .enumerate()
        .filter_map(|(at, (o, e))| o.span(*e).map(|(lo, hi)| (lo, hi, at)))
        .collect();
    by_lo.sort_unstable();
    // An extent meets an earlier one when it starts at or below the
    // earlier extents' furthest end, and a later one when its successor in
    // `lo` order starts at or below its own end.
    let mut reach: Option<u64> = None;
    for (i, &(lo, hi, at)) in by_lo.iter().enumerate() {
        let meets_earlier = reach.is_some_and(|r| lo <= r);
        let meets_later = by_lo.get(i + 1).is_some_and(|&(next, _, _)| next <= hi);
        if meets_earlier || meets_later {
            risky[at] = true;
        }
        reach = Some(reach.map_or(hi, |r| r.max(hi)));
    }
    risky
}

/// Where a write-schedule blob's span comes from once the classify phases
/// have run: a node blob's claim, a way or relation blob's
/// classify-schedule position, or, on a file without indexdata, what node
/// classify observed of the blob.
#[derive(Clone, Copy)]
pub(super) enum WriteSlot {
    Node((i64, i64)),
    Way(usize),
    Relation(usize),
    /// A blob without indexdata, until [`route_observed`] resolves it.
    Unobserved,
    Observed(KindExtents),
}

impl WriteSlot {
    /// The slot a header walk records for an indexed OsmData blob, given
    /// the way and relation classify schedules' lengths before and after
    /// it handled the blob: both phases schedule every blob of their kind,
    /// and a way or relation blob left unscheduled is an internal error, not
    /// a slot pointing at a neighbour's extent.
    pub(super) fn of(
        idx: &crate::blob_meta::BlobIndex,
        ways: (usize, usize),
        relations: (usize, usize),
    ) -> Result<Self> {
        let pushed = |(before, after): (usize, usize)| {
            (after == before + 1).then_some(before).ok_or_else(|| {
                crate::error::Error::internal(
                    "extract: an indexed way or relation blob was not classify-scheduled",
                )
            })
        };
        Ok(match idx.kind {
            crate::ElementKind::Node => Self::Node((idx.min_id, idx.max_id)),
            crate::ElementKind::Way => Self::Way(pushed(ways)?),
            crate::ElementKind::Relation => Self::Relation(pushed(relations)?),
        })
    }

    /// The span, from the way and relation classify phases' observed
    /// extents.
    pub(super) fn span(self, ways: &[Extent], relations: &[Extent]) -> Result<WriteSpan> {
        let at = |v: &[Extent], i: usize| {
            v.get(i).copied().ok_or_else(|| {
                crate::error::Error::internal("extract: a write slot names no classify position")
            })
        };
        Ok(match self {
            Self::Node(claim) => WriteSpan::Nodes(Some(claim)),
            Self::Way(i) => WriteSpan::Ways(at(ways, i)?),
            Self::Relation(i) => WriteSpan::Relations(at(relations, i)?),
            Self::Observed(seen) => WriteSpan::Observed(seen),
            Self::Unobserved => {
                return Err(crate::error::Error::internal(
                    "extract: a write slot without indexdata was never observed",
                ));
            }
        })
    }
}

/// Decide whether a passthrough candidate's decompressed payload is
/// structurally eligible to be copied raw.
///
/// Returns `Ok(true)` only when every `PrimitiveGroup` holds nothing but at
/// most one DenseNodes message, and that message at most one DenseInfo -
/// the shape `BlockBuilder` writes. Under that shape the dense column decoder
/// (`decode_dense_columns`) sees every element the raw copy would carry, so
/// comparing the in-region count to the column length proves the whole blob
/// is in the region. Anything else makes the blob ineligible (`Ok(false)`),
/// not an error: plain `Node` messages (classified beside the dense columns,
/// so the column length that verification compares against cannot vouch for
/// them), ways or relations in a blob whose indexdata says nodes,
/// changesets and unknown group fields (which no element iterator reports),
/// and a repeated DenseNodes or DenseInfo
/// (the decoder refuses a repeated DenseNodes and keeps only the last
/// DenseInfo, while the raw bytes would carry both).
///
/// This is a structural walk only. A raw copy also needs full payload
/// validation with the same checks as [`crate::PrimitiveBlock`] construction.
///
/// A framing error in the walk itself is returned as an error, distinct
/// from ineligibility.
pub(super) fn dense_only_payload(decompressed: &[u8]) -> crate::error::Result<bool> {
    let mut cursor = Cursor::new(decompressed);
    while let Some((field, wire_type)) = cursor.read_tag()? {
        if field == 2 && wire_type == WIRE_LEN {
            if !dense_only_group(cursor.read_len_delimited()?)? {
                return Ok(false);
            }
        } else {
            // Block-level fields: stringtable, granularity, offsets.
            cursor.skip_field(wire_type)?;
        }
    }
    Ok(true)
}

/// One `PrimitiveGroup` of [`dense_only_payload`]: zero or one DenseNodes
/// (field 2) and nothing else.
fn dense_only_group(group: &[u8]) -> crate::error::Result<bool> {
    let mut cursor = Cursor::new(group);
    let mut dense_seen = false;
    while let Some((field, wire_type)) = cursor.read_tag()? {
        if field != 2 || wire_type != WIRE_LEN || dense_seen {
            return Ok(false);
        }
        dense_seen = true;
        if !single_dense_info(cursor.read_len_delimited()?)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A DenseNodes message carries at most one DenseInfo (field 5).
/// `WireDenseNodes::parse` refuses two data-bearing occurrences, while a raw
/// copy would carry all of them past this decoder to a merging protobuf
/// reader downstream, so a blob holding any repeat is not copied raw.
fn single_dense_info(dense: &[u8]) -> crate::error::Result<bool> {
    let mut cursor = Cursor::new(dense);
    let mut info_seen = false;
    while let Some((field, wire_type)) = cursor.read_tag()? {
        if field == 5 {
            if info_seen {
                return Ok(false);
            }
            info_seen = true;
        }
        cursor.skip_field(wire_type)?;
    }
    Ok(true)
}

/// Whether a decompressed node payload holds a dense record its DenseInfo
/// marks deleted, read by the rule classification applies
/// (`for_each_invisible_row`). A deleted record has no location and is
/// never inside a region, so a blob holding one is never wholly inside it:
/// fused simple's raw-copy proof, which counts the node scanner's stored
/// coordinates rather than classification locations, needs this to agree
/// with the other routes, whose proof fails on the record's undefined
/// location by itself.
pub(super) fn holds_deleted_dense_record(decompressed: &[u8]) -> crate::error::Result<bool> {
    let mut cursor = Cursor::new(decompressed);
    while let Some((field, wire_type)) = cursor.read_tag()? {
        if field != 2 || wire_type != WIRE_LEN {
            cursor.skip_field(wire_type)?;
            continue;
        }
        let mut group = Cursor::new(cursor.read_len_delimited()?);
        while let Some((field, wire_type)) = group.read_tag()? {
            if field != 2 || wire_type != WIRE_LEN {
                group.skip_field(wire_type)?;
                continue;
            }
            let dense = crate::read::wire::WireDenseNodes::parse(group.read_len_delimited()?)?;
            let rows = crate::read::block::packed_varint_count(dense.id_data)?;
            let mut deleted = false;
            crate::read::block::for_each_invisible_row(dense.info_data, rows, |_| deleted = true)?;
            if deleted {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Report the outcome of passthrough verification: counters always, and a
/// warning when a candidate failed: either its indexdata bbox claimed a
/// containment its own payload contradicts, or the payload has a shape no
/// raw copy can be proved safe for (see [`dense_only_payload`]).
pub(super) fn warn_passthrough_demotions(
    verified: u64,
    demoted: u64,
    host: &crate::host::Entered<'_>,
) {
    host.invocation
        .counter("extract_passthrough_verified_blobs", verified);
    host.invocation
        .counter("extract_passthrough_demoted_blobs", demoted);
    if demoted > 0 {
        crate::host::diag!(
            host.diagnostics,
            Warning,
            "extract.passthrough_demoted",
            "{demoted} node blob(s) whose indexdata bbox lies inside a region \
             hold nodes outside it (a deleted node record is never inside a region) \
             or content other than DenseNodes, so they were filtered instead of \
             copied raw for that region. Unless they hold deleted node records, the \
             input's indexdata may be wrong."
        );
    }
}

/// Build a blob schedule, optionally tagging node blobs eligible for raw passthrough.
/// A node blob is eligible if its bbox is fully contained in the extract bbox.
///
/// Walks via the pread-only `HeaderWalker` so blob bodies stay out of the
/// page cache during the scan - extract's later `pread_execute` pass opens
/// a fresh fd and reads only the blobs it actually needs.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn build_blob_schedule_with_passthrough(
    input: &PinnedInput,
    extract_bbox: Option<&crate::BlobBbox>,
    host: &crate::host::Entered<'_>,
) -> Result<Vec<BlobDesc>> {
    host.invocation.marker("EXTRACT_SCHEDULE_SCAN_START");
    let mut walker = crate::read::header_walker::HeaderWalker::open(input, host)?;
    let _ = walker
        .next_header()?
        .ok_or_else(|| crate::error::new_missing_header(input.path()))?;

    let mut schedule = Vec::new();
    let mut passthrough_candidates: u64 = 0;
    walker.with_header_helpers(&host.invocation, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
                continue;
            }
            walker.observe_filter_index(meta.index.as_ref());
            let idx = meta.index.as_ref();
            let kind = idx.map(|i| i.kind);

            // Nominate node blobs whose indexdata bbox claims containment in the
            // extract bbox. Only a nomination: see `Passthrough`.
            let candidate = extract_bbox.is_some_and(|ebbox| {
                idx.is_some_and(|i| {
                    matches!(i.kind, crate::ElementKind::Node)
                        && i.bbox.as_ref().is_some_and(|bb| ebbox.contains(bb))
                })
            });
            if candidate {
                passthrough_candidates += 1;
            }

            schedule.push(BlobDesc {
                frame_offset: meta.frame_start,
                frame_size: meta.frame_size,
                offset: meta.data_offset,
                size: meta.data_size,
                kind,
                bbox: idx.and_then(|i| i.bbox),
                index: idx.copied(),
                passthrough: if candidate {
                    Passthrough::Candidate
                } else {
                    Passthrough::No
                },
                blob_index: Some(meta.blob_index),
            });
        }
        Ok(())
    })?;
    host.invocation.marker("EXTRACT_SCHEDULE_SCAN_END");

    host.invocation
        .counter("extract_schedule_blobs", schedule.len());
    host.invocation.counter(
        "extract_passthrough_candidate_blobs",
        passthrough_candidates,
    );
    Ok(schedule)
}

// ---------------------------------------------------------------------------
// pread execute + write passes
// ---------------------------------------------------------------------------

pub(super) fn merge_extract_stats(target: &mut ExtractStats, source: &ExtractStats) {
    target.nodes_in_region += source.nodes_in_region;
    target.nodes_from_ways += source.nodes_from_ways;
    target.nodes_from_relations += source.nodes_from_relations;
    target.ways_matched += source.ways_matched;
    target.ways_from_relations += source.ways_from_relations;
    target.relations += source.relations;
}

/// Execute a pread-from-workers write pass on a pre-built schedule.
///
/// Each worker frames its blocks as they complete (`FramedBlocks`) and the
/// consumer writes the frames raw, so no extract write pass hands the
/// writer's executor a job. That is deliberate. A pool started lazily by its
/// first job takes the malloc arenas a just-ended worker set left, free
/// memory and all, and strands them if it then idles while the next phase
/// runs on its own workers (`reference/performance/memory.md`, "Idle executor
/// threads take exited workers' arenas"). Simple extract alternates classify
/// pools with these write pools, and a node write whose blobs are mostly
/// verified raw copies would start the executor for a handful of rebuilt
/// blocks and then leave it idle through the way classify. Framing on the
/// workers keeps the executor out of every phase boundary here.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn pread_execute<F>(
    input: &PinnedInput,
    schedule: &[BlobDesc],
    retained_nodes: Option<RetainedFrames>,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &mut ExtractStats,
    block_fn: F,
    host: &crate::host::Entered<'_>,
) -> Result<()>
where
    F: Fn(&SelectionBlock, &mut BlockBuilder, &mut FramedBlocks<'_>) -> crate::Result<ExtractStats>
        + Send
        + Sync,
{
    if schedule.is_empty() {
        report_reused_frames(retained_nodes.as_ref(), 0, host)?;
        return Ok(());
    }

    // Shared file for pread. Uses buffered (non-O_DIRECT) I/O because O_DIRECT
    // requires aligned buffers for pread, which we don't have - our read buffers
    // are plain Vec<u8> without alignment guarantees.
    //
    // wontfix(fd-per-call): simple extract calls `pread_execute` three times
    // (nodes, ways, relations) and each call opens a fresh fd, derived from
    // the run's pin. The cost is a few us per open (with the pin's fstat
    // check) - invisible against the ~tens of seconds of pread+decode work.
    // Hoisting to the caller is possible but buys nothing measurable; the
    // local-scope Arc keeps the API simple.
    let shared_file = std::sync::Arc::new(input.open()?);
    // The input's identity, captured once; each worker borrows it to locate a
    // failure with what the schedule says of the blob.
    let source: std::sync::Arc<Path> = std::sync::Arc::from(input.path());
    let source = &source;

    let decode_threads = crate::host::sized_workers(
        &*host.resources,
        crate::tunables::DECODE_WORKERS_RESERVED,
        crate::tunables::DECODE_WORKERS_MIN,
        crate::tunables::DECODE_WORKERS_FALLBACK,
    );

    // The consumer interleaves retained output and verified input frames
    // between worker results in schedule order. An unverified `Candidate`
    // still goes to a worker for decoding.
    let decode_at = crate::ordered_pool::DecodeSchedule::from_items(schedule, |d| {
        !matches!(d.passthrough, Passthrough::Verified { .. })
            && !retained_nodes
                .as_ref()
                .is_some_and(|frames| frames.contains_key(&d.frame_offset))
    });
    let decode_at = &decode_at;
    let compression = writer.compression();
    let metrics = &host.invocation.metrics().writer;
    let mut consumer = PreadConsumer {
        interleaved: crate::ordered_pool::Interleaved::new(decode_at),
        schedule,
        file: &shared_file,
        source,
        frame_read_buf: Vec::new(),
        retained_nodes,
        reused_frames: 0,
        writer,
        stats,
        cancel: &host.invocation,
    };

    let mut workers = vec![(); decode_threads];
    crate::ordered_pool::run_ordered(
        consumer.interleaved.decode_count(),
        &mut workers,
        crate::ordered_pool::PoolConfig {
            window: crate::ordered_pool::default_window(decode_threads),
            cancel: &host.invocation,
            waits: crate::ordered_pool::Waits::default(),
        },
        |_| PreadLocal {
            read_buf: crate::read::read_buf::ReadBuf::default(),
            bb: BlockBuilder::new(),
            pool: crate::blob::DecompressPool::new(&host.invocation),
            parse: crate::read::parse_scratch::ParseScratch::default(),
        },
        |(), local: &mut PreadLocal, ordinal| {
            let d = &schedule[decode_at.position(ordinal)];
            // Workers: pread -> decompress -> scoped write walk -> extract -> framed blocks.
            let result = (|| -> crate::error::Result<(Vec<Vec<u8>>, ExtractStats)> {
                let raw = local
                    .read_buf
                    .read_exact_at(&*shared_file, d.offset, d.size)?;
                let mut buf = crate::blob::pool_get(Some(&local.pool), 0);
                crate::blob::decompress_blob_raw_into(raw, &mut buf)?;
                let block = local.parse.selection(buf, Some(&local.pool), None)?;
                let mut output = FramedBlocks::new(compression, metrics).cutting();
                let block_stats = block_fn(&block, &mut local.bb, &mut output)?;
                flush_local(&mut local.bb, &mut output)?;
                let frames = output.frames.into_iter().map(|(_, frame)| frame).collect();
                Ok((frames, block_stats))
            })()
            // Cold: only a failure builds the location.
            .map_err(|e| d.locate(source, e));
            // The read buffer follows its retention limit (read/read_buf.rs).
            local.read_buf.release_outlier(&host.invocation);
            result
        },
        &mut consumer,
    )?;
    for position in consumer.interleaved.rest() {
        consumer.passthrough(position)?;
    }
    report_reused_frames(
        consumer.retained_nodes.as_ref(),
        consumer.reused_frames,
        host,
    )
}

fn report_reused_frames(
    retained: Option<&RetainedFrames>,
    reused: usize,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    if let Some(frames) = retained {
        if !frames.is_empty() {
            return Err(crate::Error::internal(
                "extract: retained node frames were absent from the write schedule",
            ));
        }
        host.invocation
            .counter("extract_node_frames_reused", reused);
    }
    Ok(())
}

/// One `pread_execute` worker's thread-local state.
struct PreadLocal {
    read_buf: crate::read::read_buf::ReadBuf,
    bb: BlockBuilder,
    pool: std::sync::Arc<crate::blob::DecompressPool>,
    parse: crate::read::parse_scratch::ParseScratch,
}

/// `pread_execute`'s consumer: the workers' framed blocks and passthrough raw
/// frames, merged in schedule order.
///
/// A raw frame keeps the input's BlobHeader, indexdata and tagdata
/// included. Verification (see `Passthrough`) proved the payload belongs in
/// the region, not that its header is true, so a false `count` or ID range
/// carries into the output, where the next run believes it again.
/// Deliberate: re-indexing would cost the scan the raw copy exists to skip,
/// and claims are believed, not verified (reference/indexdata-trust.md).
struct PreadConsumer<'a> {
    interleaved: crate::ordered_pool::Interleaved<'a>,
    schedule: &'a [BlobDesc],
    file: &'a std::fs::File,
    source: &'a std::sync::Arc<Path>,
    frame_read_buf: Vec<u8>,
    retained_nodes: Option<RetainedFrames>,
    reused_frames: usize,
    writer: &'a mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &'a mut ExtractStats,
    cancel: &'a crate::host::Recorder,
}

impl PreadConsumer<'_> {
    /// Write the retained output or read and copy the verified input frame
    /// at this schedule position.
    fn passthrough(&mut self, position: usize) -> Result<()> {
        use std::os::unix::fs::FileExt as _;
        self.cancel.check()?;
        let d = &self.schedule[position];
        if let Some(frame) = self
            .retained_nodes
            .as_mut()
            .and_then(|frames| frames.remove(&d.frame_offset))
        {
            self.writer.write_raw_owned(frame.bytes)?;
            self.stats.nodes_in_region += frame.nodes;
            self.reused_frames += 1;
            return Ok(());
        }
        let Passthrough::Verified { nodes } = d.passthrough else {
            return Err(crate::error::Error::internal(
                "extract: a decode blob was scheduled as passthrough",
            ));
        };
        // A reread of the frame classify verified, from the same header-walk
        // descriptor. Sound for an input unchanged during the run; an in-place
        // rewrite between the reads is outside the stable-input contract (a
        // pin is not a snapshot: read/input.rs, reference/pipeline.md) and is
        // not guarded, since carrying every verified frame across the phase
        // boundary or hashing it would cost on the measured path for a case
        // the decode route is equally exposed to.
        self.frame_read_buf.resize(d.frame_size, 0);
        self.file
            .read_exact_at(&mut self.frame_read_buf, d.frame_offset)
            .map_err(|e| d.locate(self.source, e.into()))?;
        self.writer
            .write_raw_owned(std::mem::take(&mut self.frame_read_buf))?;
        self.stats.nodes_in_region += nodes;
        Ok(())
    }
}

impl crate::ordered_pool::OrderedConsumer<(Vec<Vec<u8>>, ExtractStats)> for PreadConsumer<'_> {
    fn before_item(&mut self, ordinal: usize) -> crate::Result<()> {
        for position in self.interleaved.before(ordinal) {
            self.passthrough(position)?;
        }
        Ok(())
    }

    fn consume(
        &mut self,
        _ordinal: usize,
        (frames, block_stats): (Vec<Vec<u8>>, ExtractStats),
    ) -> crate::Result<()> {
        merge_extract_stats(self.stats, &block_stats);
        for frame in frames {
            self.writer.write_raw_owned(frame)?;
        }
        Ok(())
    }
}

/// The complete-ways and smart write pass over the schedule pass 1's header
/// walk built and cut by span, so no pass after pass 1 walks the headers
/// again (a post-pass-1 walk cost a cold-arena-page residency cascade,
/// commits `d4ea760`, `0b085b1`, 2026-04-10/11). Flushes the writer after
/// execution (assumes single-use - don't call on a writer that will be
/// reused for subsequent phases).
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn pread_write_pass_with_schedule<F>(
    input: &PinnedInput,
    schedule: &[BlobDesc],
    retained_nodes: Option<RetainedFrames>,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    stats: &mut ExtractStats,
    block_fn: F,
    host: &crate::host::Entered<'_>,
) -> Result<()>
where
    F: Fn(&SelectionBlock, &mut BlockBuilder, &mut FramedBlocks<'_>) -> crate::Result<ExtractStats>
        + Send
        + Sync,
{
    host.invocation.marker("PREAD_WRITE_EXECUTE_START");
    pread_execute(
        input,
        schedule,
        retained_nodes,
        writer,
        stats,
        block_fn,
        host,
    )?;
    host.invocation.marker("PREAD_WRITE_EXECUTE_END");
    // Brokkr stores named counters generically and reports changes in sidecar
    // comparisons; this sample is inert unless the invocation has a sink.
    crate::debug::emit_mallinfo2(&host.invocation, "MI_POST_EXECUTE");
    host.invocation.marker("PREAD_WRITE_FLUSH_START");
    writer.flush()?;
    host.invocation.marker("PREAD_WRITE_FLUSH_END");
    Ok(())
}

// ---------------------------------------------------------------------------
// Pass 2 block processing (shared by simple + complete)
// ---------------------------------------------------------------------------

/// Read-only ID sets for Pass 2 of complete-ways strategy, shared across rayon threads.
pub(super) struct ExtractPass2IdSets<'a> {
    pub(super) bbox_node_ids: &'a IdSet,
    pub(super) outside_way_node_ids: &'a IdSet,
    pub(super) matched_way_ids: &'a IdSet,
    pub(super) matched_relation_ids: &'a IdSet,
}

use super::super::clean::{clean_metadata, clean_partial_metadata};
use crate::owned::{dense_node_metadata, element_metadata};

pub(super) fn add_dense_node(
    bb: &mut BlockBuilder,
    node: &crate::DenseNode<'_>,
    clean: &CleanAttrs,
) -> Result<()> {
    let (lat, lon) = dense_coords(node)?;
    let meta = clean_metadata(dense_node_metadata(node)?, clean);
    bb.add_node_dense(node.id(), lat, lon, node.tags(), meta.as_ref());
    Ok(())
}

pub(super) fn add_plain_node(
    bb: &mut BlockBuilder,
    node: &crate::Node<'_>,
    clean: &CleanAttrs,
) -> Result<()> {
    let (lat, lon) = plain_coords(node)?;
    let meta = clean_partial_metadata(
        element_metadata(crate::ElementKind::Node, node.id(), &node.info())?,
        clean,
    );
    bb.add_node_partial(node.id(), lat, lon, node.tags(), meta.as_ref());
    Ok(())
}

/// Process a single block for Pass 2 of complete-ways: write elements whose IDs
/// were collected in Pass 1. Uses thread-local BlockBuilder and output buffer.
///
/// `phase_kind` scopes which element kinds this call may emit. `None` emits
/// every matching element in the block (single-pass write: complete, smart,
/// simple-unsorted-fallback). `Some(kind)` emits only that kind, needed by
/// simple's per-kind sorted write where a non-indexed blob holding several
/// kinds is fed to the phase of each kind it holds: without the filter, the
/// growing id sets would emit its nodes again in its way and relation
/// phases. For indexed PBFs the filter is a no-op (each blob is homogeneous
/// by type, pre-routed to its phase).
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn extract_block_pass2<O: BlockSink + ?Sized>(
    block: &SelectionBlock,
    ids: &ExtractPass2IdSets<'_>,
    clean: &CleanAttrs,
    coords: crate::owned::WayCoords,
    phase_kind: Option<crate::ElementKind>,
    bb: &mut BlockBuilder,
    output: &mut O,
) -> crate::Result<ExtractStats> {
    let mut stats = ExtractStats::default();
    let mut way = crate::owned::WayScratch::default();
    let mut members_buf: Vec<MemberData<'_>> = Vec::new();

    let selected = |kind, id| {
        phase_kind.is_none_or(|phase| phase == kind)
            && match kind {
                crate::ElementKind::Node => {
                    ids.bbox_node_ids.get(id) || ids.outside_way_node_ids.get(id)
                }
                crate::ElementKind::Way => ids.matched_way_ids.get(id),
                crate::ElementKind::Relation => ids.matched_relation_ids.get(id),
            }
    };

    block.visit_retained(selected, |element| {
        match &element {
            Element::DenseNode(dn) => {
                ensure_node_capacity_local(bb, output)?;
                add_dense_node(bb, dn, clean)?;
                if ids.bbox_node_ids.get(dn.id()) {
                    stats.nodes_in_region += 1;
                } else {
                    stats.nodes_from_ways += 1;
                }
            }
            Element::Node(n) => {
                ensure_node_capacity_local(bb, output)?;
                add_plain_node(bb, n, clean)?;
                if ids.bbox_node_ids.get(n.id()) {
                    stats.nodes_in_region += 1;
                } else {
                    stats.nodes_from_ways += 1;
                }
            }
            Element::Way(w) => {
                ensure_way_capacity_local(bb, output)?;
                way.prepare(w, coords)?;
                let meta = clean_partial_metadata(
                    element_metadata(crate::ElementKind::Way, w.id(), &w.info())?,
                    clean,
                );
                way.write(bb, w.tags(), meta.as_ref());
                stats.ways_matched += 1;
            }
            Element::Relation(r) => {
                ensure_relation_capacity_local(bb, output)?;
                r.members_into(&mut members_buf)?;
                let meta = clean_partial_metadata(
                    element_metadata(crate::ElementKind::Relation, r.id(), &r.info())?,
                    clean,
                );
                bb.add_relation_partial(r.id(), r.tags(), &members_buf, meta.as_ref());
                stats.relations += 1;
            }
        }
        Ok(())
    })?;
    Ok(stats)
}

// ---------------------------------------------------------------------------
// Relation member matching
// ---------------------------------------------------------------------------

/// A relation member that can make the relation match: a node or a way.
/// Relation and unknown members never do (no relation closure; see
/// DEVIATIONS.md, "extract: per-strategy membership against osmium").
pub(super) enum MatchableMember {
    Node(i64),
    Way(i64),
}

/// The members of `r` that can match it, in member order. The one member
/// dispatch both [`relation_has_matched_member`] and multi-extract's
/// per-region mask reduction use.
pub(super) fn matchable_members(
    members: impl Iterator<Item = MemberId>,
) -> impl Iterator<Item = MatchableMember> {
    members.filter_map(|member| match member {
        MemberId::Node(id) => Some(MatchableMember::Node(id)),
        MemberId::Way(id) => Some(MatchableMember::Way(id)),
        MemberId::Relation(_) | MemberId::Unknown(_, _) => None,
    })
}

/// Check if a relation has any member whose ID is in the matched node or way sets.
pub(super) fn relation_has_matched_member(
    members: impl Iterator<Item = MemberId>,
    node_ids: &IdSet,
    way_ids: &IdSet,
) -> bool {
    matchable_members(members).any(|m| match m {
        MatchableMember::Node(id) => node_ids.get(id),
        MatchableMember::Way(id) => way_ids.get(id),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn order_of(ids: &[i64]) -> (WayOrder, Extent) {
        let mut order = WayOrder::default();
        let mut extent = None;
        for &id in ids {
            order.observe(id);
            widen(&mut extent, id);
        }
        (order, extent)
    }

    /// A repeated way ID lies only in blobs the rule flags, and
    /// canonically sorted blobs without repeats (negative IDs included,
    /// `-1, -2` before `1`) are never flagged.
    #[test]
    fn repeat_risk_flags_exactly_the_blobs_a_repeat_can_lie_in() {
        let risky = |blobs: &[&[i64]]| {
            let (orders, extents): (Vec<WayOrder>, Vec<Extent>) =
                blobs.iter().map(|ids| order_of(ids)).unzip();
            repeat_risky(&orders, &extents)
        };
        assert_eq!(risky(&[&[-1, -2], &[-3], &[1, 2], &[]]), vec![false; 4]);
        // In one blob: a repeat, or any step back.
        assert_eq!(risky(&[&[1, 1], &[2]]), vec![true, false]);
        assert_eq!(risky(&[&[1, 3, 2], &[4]]), vec![true, false]);
        // Across blobs, including a wide blob covering a later narrow one
        // past its immediate successor.
        assert_eq!(risky(&[&[20], &[20], &[21]]), vec![true, true, false]);
        assert_eq!(
            risky(&[&[1, 100], &[2, 3], &[4, 5], &[200]]),
            vec![true, true, true, false]
        );
        // An unordered blob's span still flags the blobs it overlaps.
        assert_eq!(risky(&[&[5, 1], &[3], &[9]]), vec![true, true, false]);
        // Canonical, not signed: [-1] then [-2, 1] holds no repeat.
        assert_eq!(risky(&[&[-1], &[-2, 1]]), vec![false, false]);
        // An unordered blob's span is a superset of its IDs' ordinals, so
        // it flags every ordered blob that could share one: mixed-sign
        // covers 0 and every negative down to its minimum, all-negative
        // runs from its maximum to its minimum.
        assert_eq!(risky(&[&[3, -4], &[-4], &[9]]), vec![true, true, false]);
        assert_eq!(risky(&[&[3, -4], &[-2]]), vec![true, true]);
        assert_eq!(risky(&[&[-4, -2], &[-3], &[-5]]), vec![true, true, false]);
    }

    fn node_block() -> Vec<u8> {
        let mut bb = BlockBuilder::new();
        for id in 1..=3 {
            bb.add_node(id, 556_500_000, 125_000_000, std::iter::empty(), None);
        }
        bb.take().unwrap().unwrap().to_vec()
    }

    fn way_block() -> Vec<u8> {
        let mut bb = BlockBuilder::new();
        bb.add_way(10, std::iter::empty(), &[1, 2], None);
        bb.take().unwrap().unwrap().to_vec()
    }

    /// The first field-2 group's content, and the first DenseNodes message
    /// inside it (empty if the group has none).
    fn first_group_and_dense(block: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut cursor = Cursor::new(block);
        while let Some((field, wire_type)) = cursor.read_tag().unwrap() {
            if field == 2 && wire_type == WIRE_LEN {
                let group = cursor.read_len_delimited().unwrap();
                let mut g = Cursor::new(group);
                let mut dense = Vec::new();
                while let Some((gf, gw)) = g.read_tag().unwrap() {
                    if gf == 2 && gw == WIRE_LEN {
                        dense = g.read_len_delimited().unwrap().to_vec();
                        break;
                    }
                    g.skip_field(gw).unwrap();
                }
                return (group.to_vec(), dense);
            }
            cursor.skip_field(wire_type).unwrap();
        }
        panic!("block has no group");
    }

    /// Append one more `PrimitiveGroup` with the given content.
    fn with_extra_group(block: &[u8], group: &[u8]) -> Vec<u8> {
        let mut out = block.to_vec();
        protohoggr::encode_bytes_field_always(&mut out, 2, group);
        out
    }

    #[test]
    fn a_builder_node_block_is_eligible() {
        let block = node_block();
        assert!(dense_only_payload(&block).unwrap());
        crate::PrimitiveBlock::from_vec(block).unwrap();
    }

    /// Ways in a blob whose indexdata says nodes are invisible to the dense
    /// scanners, so the in-region count cannot cover them.
    #[test]
    fn a_way_group_makes_the_blob_ineligible() {
        let (way_group, _) = first_group_and_dense(&way_block());
        let mixed = with_extra_group(&node_block(), &way_group);
        assert!(!dense_only_payload(&mixed).unwrap());
    }

    /// The decoder refuses a repeated DenseNodes in one group; a raw copy
    /// would carry the second one unchecked.
    #[test]
    fn a_second_dense_message_in_one_group_makes_the_blob_ineligible() {
        let (_, dense) = first_group_and_dense(&node_block());
        let mut group = Vec::new();
        protohoggr::encode_bytes_field_always(&mut group, 2, &dense);
        protohoggr::encode_bytes_field_always(&mut group, 2, &dense);
        assert!(!dense_only_payload(&with_extra_group(&node_block(), &group)).unwrap());

        // One per group, in several groups, is the normal shape.
        let mut single = Vec::new();
        protohoggr::encode_bytes_field_always(&mut single, 2, &dense);
        assert!(dense_only_payload(&with_extra_group(&node_block(), &single)).unwrap());
    }

    #[test]
    fn a_repeated_dense_info_makes_the_blob_ineligible() {
        let (_, dense) = first_group_and_dense(&node_block());
        let mut once = dense.clone();
        protohoggr::encode_bytes_field_always(&mut once, 5, &[]);
        let mut twice = once.clone();
        protohoggr::encode_bytes_field_always(&mut twice, 5, &[]);
        for (dense, eligible) in [(once, true), (twice, false)] {
            let mut group = Vec::new();
            protohoggr::encode_bytes_field_always(&mut group, 2, &dense);
            assert_eq!(
                dense_only_payload(&with_extra_group(&node_block(), &group)).unwrap(),
                eligible
            );
        }
    }

    /// Plain `Node` messages and changeset groups are not dense nodes.
    #[test]
    fn non_dense_group_fields_make_the_blob_ineligible() {
        for field in [1_u32, 5, 9] {
            let mut group = Vec::new();
            protohoggr::encode_bytes_field_always(&mut group, field, &[]);
            assert!(
                !dense_only_payload(&with_extra_group(&node_block(), &group)).unwrap(),
                "group field {field}"
            );
        }
        // An empty group carries nothing and stays eligible.
        assert!(dense_only_payload(&with_extra_group(&node_block(), &[])).unwrap());
    }

    #[test]
    fn broken_framing_is_an_error_not_ineligibility() {
        let mut block = node_block();
        block.extend_from_slice(&[0x12, 0x7f]); // a group claiming 127 bytes
        crate::test_support::assert_err_kind!(
            dense_only_payload(&block),
            crate::ErrorKind::WireFormat {
                msg: "length-delimited field extends past end"
            }
        );
    }
}
