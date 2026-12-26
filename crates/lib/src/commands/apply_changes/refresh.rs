//! Refreshing the inline coordinates of surviving base ways under
//! `--locations-on-ways`.
//!
//! A way stores node IDs, and its version changes only when its tags or node
//! list change, so an OSC routinely moves a node without touching the ways
//! that use it. Under LocationsOnWays every such way carries the node's old
//! position inline. This module finds those ways and gives them the OSC's
//! coordinate.
//!
//! # The rule
//!
//! A surviving base way (one the OSC neither modifies nor deletes) needs a
//! refresh exactly when some ref names a node the OSC creates or modifies and
//! the way's inline coordinate at that position differs from the OSC's.
//! Each such position takes the OSC coordinate; every other position keeps
//! its own. Coordinates are compared and written in decimicrodegrees, the
//! unit every coordinate in this codebase is carried in: an inline value is
//! scaled under its block's framing (`offset + granularity * raw`
//! nanodegrees) and truncated to decimicrodegrees, as the base nodes of a
//! rewritten blob are. Under the default framing every producer writes, that
//! is exact.
//!
//! This is incremental maintenance, not validation: a coordinate that was
//! already stale for a node this OSC does not carry stays stale.
//!
//! - A ref to a node the OSC deletes keeps its coordinate and is counted.
//!   The OSM API refuses to delete a node a way still uses, so on a matched
//!   replication chain it does not happen; when it does, base and OSC
//!   disagree, and that alone never causes a rewrite.
//! - A tag-only node modify compares equal, so it causes no rewrite.
//! - A way with no coordinate arrays (both absent) is left as it is: there is
//!   no inline coordinate to compare or refresh. One array without the other,
//!   or arrays whose length differs from the refs', is malformed and refused,
//!   as `PrimitiveBlock` construction refuses it.
//!
//! # Who uses it
//!
//! The [`StaleProbe`] is built once from the OSC, before the pipeline
//! starts. It is deliberately separate from the coordinate map the drain
//! publishes at the node-to-way barrier: that map holds only nodes OSC ways
//! reference, and `loc_missing` is computed from its size, so it must not
//! grow with nodes only base ways use.
//!
//! Two callers share [`evaluate_way`], so they cannot disagree about which
//! way is stale:
//!
//! - detection ([`detect_stale_wire`], [`detect_stale_block`]), which decides
//!   whether a way blob the merge would otherwise pass through untouched has
//!   to be rewritten;
//! - the rewrite's surviving-base-way writer (`element_writes.rs`), which
//!   writes the refreshed coordinates through [`refreshed_locations`].

use std::sync::Arc;

use protohoggr::{encode_varint, zigzag_decode_64, zigzag_encode_64};

use crate::error::{Result, new_wire_error};
use crate::osc::sorted::SortedDiff;
use crate::read::wire::{Cursor, WIRE_LEN, WIRE_VARINT, WireWay};

/// What the OSC says about one node a base way references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeEntry {
    /// Created or modified, with this `(lat, lon)` in decimicrodegrees.
    Upserted(i32, i32),
    /// Deleted by the OSC.
    Deleted,
}

/// Every node the OSC creates, modifies or deletes: a Bloom filter over the
/// node IDs in front of the run's [`SortedDiff`], which already holds them
/// sorted with each upsert's record. On real daily diffs about one way ref
/// in ten thousand names such a node, so almost every probe is a miss that
/// the filter alone answers.
///
/// The probe is random access (one lookup per ref of a way, refs in no ID
/// order), so an admitted ID is found by binary search, not by a cursor.
/// The filter is blocked: the four bits of a key live in one 64-bit word, so
/// a miss costs one memory access. At the default bits per key
/// (`APPLY_CHANGES_REFRESH_FILTER_BITS_PER_KEY`) about 0.35 % of absent IDs
/// pass it, and each costs a search of the upserts and then the deletes.
///
/// A separate hash map of the same nodes was dropped: at a planet daily
/// diff it was 92 MB beside the 29 MB of sorted IDs the diff holds anyway,
/// and the searches that replaced it measured within noise
/// (reference/performance/apply-changes.md, "Inline-location refresh"). One filter, not
/// one per list: a second filter word on every ref would cost the hot miss
/// path more than the delete searches it saves.
pub(super) struct StaleProbe {
    /// `None` when the OSC carries no node, or without
    /// `--locations-on-ways`: every lookup is a miss without touching memory.
    nodes: Option<ProbeNodes>,
}

struct ProbeNodes {
    diff: Arc<SortedDiff>,
    words: Vec<u64>,
    /// `64 - log2(words.len())`: the hash's top bits pick the word.
    shift: u32,
    /// Where the positive IDs start in `upserts(Node)` and `deleted(Node)`.
    /// OSM order puts 0 and the negatives first, so the positive suffix is
    /// numerically sorted and is searched with plain integer comparisons.
    upserts_positive: usize,
    deleted_positive: usize,
}

const NODE: crate::ElementKind = crate::ElementKind::Node;

#[inline]
fn probe_hash(id: i64) -> u64 {
    id.cast_unsigned().wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// The position of `id` in `ids`, sorted by `osm_id_cmp` with its positive
/// IDs starting at `positive`.
#[inline]
fn find(ids: &[i64], positive: usize, id: i64) -> Option<usize> {
    if id > 0 {
        ids[positive..]
            .binary_search(&id)
            .ok()
            .map(|i| i + positive)
    } else {
        ids[..positive]
            .binary_search_by(|&x| crate::osm_id::osm_id_cmp(x, id))
            .ok()
    }
}

impl ProbeNodes {
    fn new(diff: &Arc<SortedDiff>) -> Self {
        let upserts = diff.upserts(NODE);
        let deleted = diff.deleted(NODE);
        let keys = upserts.len() + deleted.len();
        let bits = (keys * crate::tunables::APPLY_CHANGES_REFRESH_FILTER_BITS_PER_KEY)
            .next_power_of_two()
            .max(128);
        let words_len = bits / 64;
        let mut nodes = Self {
            words: vec![0; words_len],
            shift: 64 - words_len.trailing_zeros(),
            upserts_positive: upserts.partition_point(|&id| id <= 0),
            deleted_positive: deleted.partition_point(|&id| id <= 0),
            diff: Arc::clone(diff),
        };
        for &id in upserts.iter().chain(deleted) {
            let (word, mask) = nodes.slot(id);
            nodes.words[word] |= mask;
        }
        nodes
    }

    /// The word and the four bits of `id`. The word comes from the hash's
    /// top bits and the bit positions from bits 8 to 31, which do not
    /// overlap while the filter has at most 2^32 words.
    #[inline]
    fn slot(&self, id: i64) -> (usize, u64) {
        let h = probe_hash(id);
        #[allow(clippy::cast_possible_truncation)]
        let word = (h >> self.shift) as usize;
        let mask = (1u64 << ((h >> 8) & 63))
            | (1u64 << ((h >> 14) & 63))
            | (1u64 << ((h >> 20) & 63))
            | (1u64 << ((h >> 26) & 63));
        (word, mask)
    }

    #[inline]
    fn admits(&self, id: i64) -> bool {
        let (word, mask) = self.slot(id);
        self.words[word] & mask == mask
    }

    /// The exact answer for an ID the filter admitted. The diff holds one
    /// final state per node (an upsert removes a delete and the reverse), so
    /// an ID found among the upserts is not among the deletes.
    #[inline]
    fn lookup(&self, id: i64) -> Option<ProbeEntry> {
        if let Some(i) = find(self.diff.upserts(NODE), self.upserts_positive, id) {
            let node = self.diff.node(i);
            return Some(ProbeEntry::Upserted(
                node.decimicro_lat(),
                node.decimicro_lon(),
            ));
        }
        find(self.diff.deleted(NODE), self.deleted_positive, id).map(|_| ProbeEntry::Deleted)
    }
}

impl StaleProbe {
    /// Build over the parsed OSC's nodes; the probe shares `diff`.
    pub(super) fn from_diff(diff: &Arc<SortedDiff>) -> Self {
        let any = !diff.upserts(NODE).is_empty() || !diff.deleted(NODE).is_empty();
        Self {
            nodes: any.then(|| ProbeNodes::new(diff)),
        }
    }

    /// A probe that matches nothing, for runs without `--locations-on-ways`.
    pub(super) fn empty() -> Self {
        Self { nodes: None }
    }

    /// True when the OSC creates, modifies or deletes no node: no ref can hit
    /// the probe, so evaluating a way finds nothing.
    pub(super) fn is_empty(&self) -> bool {
        self.nodes.is_none()
    }

    /// True when the OSC creates or modifies some node, so a way can be
    /// stale. Without one, only deleted-node refs could be found, which never
    /// cause a rewrite, so way blobs are not searched for them: the
    /// deleted-node diagnostic then covers only blobs rewritten anyway.
    pub(super) fn has_upserts(&self) -> bool {
        self.nodes
            .as_ref()
            .is_some_and(|n| !n.diff.upserts(NODE).is_empty())
    }

    /// Heap bytes the probe holds of its own: the filter. The sorted node
    /// lists it searches belong to the diff and are counted there
    /// (`merge_diff_heap_bytes`).
    pub(super) fn heap_bytes(&self) -> usize {
        self.nodes
            .as_ref()
            .map_or(0, |n| n.words.capacity() * std::mem::size_of::<u64>())
    }

    /// Whether the Bloom filter alone admits `id` (test-only view of the
    /// prefilter the lookup consults first).
    #[cfg(test)]
    fn filter_admits(&self, id: i64) -> bool {
        self.nodes.as_ref().is_some_and(|n| n.admits(id))
    }

    /// What the OSC says about node `id`, if anything.
    #[inline]
    pub(super) fn get(&self, id: i64) -> Option<ProbeEntry> {
        let nodes = self.nodes.as_ref()?;
        if !nodes.admits(id) {
            return None;
        }
        nodes.lookup(id)
    }
}

/// A block's coordinate framing: a coordinate is `offset + granularity *
/// raw` nanodegrees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CoordFraming {
    pub(super) granularity: i64,
    pub(super) lat_offset: i64,
    pub(super) lon_offset: i64,
}

impl CoordFraming {
    /// The PBF default, the only framing `BlockBuilder` writes.
    pub(super) const DEFAULT: Self = Self {
        granularity: 100,
        lat_offset: 0,
        lon_offset: 0,
    };

    pub(super) fn of_block(block: &crate::PrimitiveBlock) -> Self {
        let (granularity, lat_offset, lon_offset) = block.coord_framing();
        Self {
            granularity: i64::from(granularity),
            lat_offset,
            lon_offset,
        }
    }

    /// True when raw values already are decimicrodegrees, so raw bytes can be
    /// copied into a default-framed output block unchanged.
    pub(super) fn is_default(self) -> bool {
        self == Self::DEFAULT
    }

    /// `(lat, lon)` in decimicrodegrees from accumulated raw values, by the
    /// node scanner's exact scaling (`scan::node::scale_to_decimicro`).
    /// Truncates toward zero, like the node scanners.
    ///
    /// Granularity is any `int32`, as the node scanner and every reader
    /// take it. No geographic-domain check is made here, on purpose: a
    /// refreshed position takes the OSC coordinate (domain-checked at OSC
    /// parse), and every other position keeps the base way's own inline
    /// value, the same content an untouched way passes through with. The
    /// domain is judged where a base node is joined into a way (the
    /// kept-node sink in `streaming.rs`).
    #[inline]
    fn decimicro(self, raw_lat: i64, raw_lon: i64) -> Result<(i32, i32)> {
        Ok((
            scale(self.lat_offset, self.granularity, raw_lat)?,
            scale(self.lon_offset, self.granularity, raw_lon)?,
        ))
    }
}

#[inline]
fn scale(offset: i64, granularity: i64, raw: i64) -> Result<i32> {
    crate::scan::node::scale_to_decimicro(offset, granularity, raw).ok_or_else(|| {
        new_wire_error(
            "way node location does not fit in an i32 decimicrodegree; the \
             block's granularity, offset, or coordinate deltas are corrupt",
        )
    })
}

#[cold]
#[inline(never)]
pub(super) fn refs_err() -> crate::error::Error {
    new_wire_error("way refs array holds a truncated or overlong varint")
}

#[cold]
#[inline(never)]
fn coords_err() -> crate::error::Error {
    new_wire_error(
        "way has a node-location array that is truncated, overlong, or of a \
         different length than its node references",
    )
}

/// Per-way outcome of [`evaluate_way`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WayEval {
    /// Positions whose inline coordinate differs from the OSC's. Nonzero
    /// means the way must be refreshed.
    pub(super) stale_refs: u64,
    /// Positions naming a node the OSC deletes.
    pub(super) deleted_refs: u64,
    /// The way carries coordinate arrays.
    pub(super) has_coords: bool,
    /// Positions validated by the refs scan.
    pub(super) ref_count: usize,
}

/// Evaluate one surviving base way from its raw packed `refs`, `lat` and
/// `lon` arrays under `framing`. `hits` is caller scratch.
///
/// The refs are always decoded, fallibly, and the coordinate arrays always
/// checked as `PrimitiveBlock` construction checks them: both absent, or
/// both made of complete varints and as long as the refs. They are decoded
/// only when some ref names a node the OSC upserts, and then every
/// coordinate is scaled checked, as [`refreshed_locations`] scales it.
pub(super) fn evaluate_way(
    refs_data: &[u8],
    lat_data: &[u8],
    lon_data: &[u8],
    framing: CoordFraming,
    probe: &StaleProbe,
    hits: &mut Vec<(usize, (i32, i32))>,
) -> Result<WayEval> {
    hits.clear();
    let mut eval = WayEval {
        has_coords: !(lat_data.is_empty() && lon_data.is_empty()),
        ..WayEval::default()
    };
    let mut refs = Cursor::new(refs_data);
    let mut current: i64 = 0;
    let mut index = 0usize;
    while !refs.is_empty() {
        let delta = zigzag_decode_64(refs.read_varint().map_err(|_| refs_err())?);
        current = current.wrapping_add(delta);
        match probe.get(current) {
            None => {}
            Some(ProbeEntry::Deleted) => eval.deleted_refs += 1,
            Some(ProbeEntry::Upserted(lat, lon)) => hits.push((index, (lat, lon))),
        }
        index += 1;
    }
    eval.ref_count = index;
    if !eval.has_coords {
        return Ok(eval);
    }
    if hits.is_empty() {
        let count = |data| crate::read::block::packed_varint_count(data).map_err(|_| coords_err());
        if count(lat_data)? != index || count(lon_data)? != index {
            return Err(coords_err());
        }
        return Ok(eval);
    }

    let mut lats = Cursor::new(lat_data);
    let mut lons = Cursor::new(lon_data);
    let mut raw_lat: i64 = 0;
    let mut raw_lon: i64 = 0;
    let mut next_hit = 0usize;
    for position in 0..index {
        let dlat = zigzag_decode_64(lats.read_varint().map_err(|_| coords_err())?);
        let dlon = zigzag_decode_64(lons.read_varint().map_err(|_| coords_err())?);
        raw_lat = raw_lat.wrapping_add(dlat);
        raw_lon = raw_lon.wrapping_add(dlon);
        let inline = framing.decimicro(raw_lat, raw_lon)?;
        if let Some(&(hit_position, osc)) = hits.get(next_hit)
            && hit_position == position
        {
            next_hit += 1;
            if inline != osc {
                eval.stale_refs += 1;
            }
        }
    }
    if !lats.is_empty() || !lons.is_empty() {
        return Err(coords_err());
    }
    Ok(eval)
}

/// The refreshed packed `lat` / `lon` arrays of one way, in the default
/// framing, into `out_lats` / `out_lons` (cleared first): every inline
/// coordinate scaled to decimicrodegrees, with each position naming a node
/// the OSC upserts taking the OSC's coordinate. Returns how many positions
/// changed value, which equals [`evaluate_way`]'s `stale_refs`.
///
/// Hit positions are strictly increasing, as produced by [`evaluate_way`].
/// The way must carry coordinate arrays; one without them is written as it
/// is by the caller.
pub(super) fn refreshed_locations(
    ref_count: usize,
    lat_data: &[u8],
    lon_data: &[u8],
    framing: CoordFraming,
    hits: &[(usize, (i32, i32))],
    out_lats: &mut Vec<u8>,
    out_lons: &mut Vec<u8>,
) -> Result<u64> {
    out_lats.clear();
    out_lons.clear();
    let mut lats = Cursor::new(lat_data);
    let mut lons = Cursor::new(lon_data);
    let (mut raw_lat, mut raw_lon) = (0i64, 0i64);
    let (mut last_lat, mut last_lon) = (0i64, 0i64);
    let mut changed = 0u64;
    let mut remaining_hits = hits;
    for position in 0..ref_count {
        raw_lat = raw_lat.wrapping_add(zigzag_decode_64(
            lats.read_varint().map_err(|_| coords_err())?,
        ));
        raw_lon = raw_lon.wrapping_add(zigzag_decode_64(
            lons.read_varint().map_err(|_| coords_err())?,
        ));
        let inline = framing.decimicro(raw_lat, raw_lon)?;
        let (lat, lon) = match remaining_hits.split_first() {
            Some((&(hit_position, coord), rest)) if hit_position == position => {
                remaining_hits = rest;
                if coord != inline {
                    changed += 1;
                }
                coord
            }
            _ => inline,
        };
        let (lat, lon) = (i64::from(lat), i64::from(lon));
        encode_varint(out_lats, zigzag_encode_64(lat - last_lat));
        encode_varint(out_lons, zigzag_encode_64(lon - last_lon));
        last_lat = lat;
        last_lon = lon;
    }
    if !lats.is_empty() || !lons.is_empty() {
        return Err(coords_err());
    }
    if !remaining_hits.is_empty() {
        return Err(crate::Error::internal(
            "way refresh hits are unordered or out of range",
        ));
    }
    Ok(changed)
}

/// Outcome of detection over one way blob.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Detection {
    /// Some way needs a refresh. Detection stops at the first one, so the
    /// counts below are partial then; the caller discards them and the
    /// rewrite counts for itself.
    pub(super) stale: bool,
    /// Refs to OSC-deleted nodes. Complete when `stale` is false.
    pub(super) deleted_refs: u64,
}

/// Detection on a decompressed way blob that is not parsed into a
/// `PrimitiveBlock`: the blob would be passed through untouched unless a way
/// in it is stale, and a full parse of every such blob would cost more than
/// the refs walk detection needs.
///
/// Only what detection reads is validated: the block and group framing, each
/// Way message, its refs and the shape of its coordinate arrays (as
/// [`evaluate_way`] checks them), and the coordinate values of ways with a
/// probe hit. Tags, Info and the string table are not read. A blob found clean is copied as it is, exactly as before this detection
/// existed, when it was not even decompressed; a stale one is parsed in full
/// before it is rewritten. The framing fields may follow the groups and the
/// last occurrence wins, as in the block parser, so groups are collected
/// before any way is evaluated.
///
/// The blob is one its claim says holds ways and nothing the diff touches,
/// and a clean one leaves under that claim, so the walk checks it: every
/// way's ID goes to `walk`, and a group field of another kind (by the
/// shared kind rule, `scan::kinds::skip_recording_kind`) refuses the blob.
/// A clean return has walked every way, and the caller ends the walk; a
/// stale one stops at the first stale way, and the rewrite that follows
/// parses the blob and checks it whole.
pub(super) fn detect_stale_wire(
    decompressed: &[u8],
    probe: &StaleProbe,
    groups: &mut Vec<(usize, usize)>,
    hits: &mut Vec<(usize, (i32, i32))>,
    walk: &mut super::classify::BlobWalk<'_>,
) -> Result<Detection> {
    groups.clear();
    let mut framing = CoordFraming::DEFAULT;
    let mut cursor = Cursor::new(decompressed);
    while let Some((field, wire_type)) = cursor.read_tag()? {
        match (field, wire_type) {
            (2, WIRE_LEN) => {
                let data = cursor.read_len_delimited()?;
                let offset = data.as_ptr() as usize - decompressed.as_ptr() as usize;
                groups.push((offset, data.len()));
            }
            (17, WIRE_VARINT) => {
                framing.granularity = i64::from(crate::read::wire::read_int32(
                    &mut cursor,
                    "PrimitiveBlock.granularity exceeds int32",
                )?);
            }
            (19, WIRE_VARINT) => framing.lat_offset = cursor.read_varint_i64()?,
            (20, WIRE_VARINT) => framing.lon_offset = cursor.read_varint_i64()?,
            _ => cursor.skip_field(wire_type)?,
        }
    }

    let mut detection = Detection::default();
    let mut kinds = crate::element_kind::ElementKindSet::default();
    for &(offset, len) in groups.iter() {
        let mut group = Cursor::new(&decompressed[offset..offset + len]);
        while let Some((field, wire_type)) = group.read_tag()? {
            if field == 3 && wire_type == WIRE_LEN {
                let way = WireWay::parse(group.read_len_delimited()?)?;
                walk.observe(way.id)?;
                let eval = evaluate_way(
                    way.refs_data,
                    way.lat_data,
                    way.lon_data,
                    framing,
                    probe,
                    hits,
                )?;
                if eval.stale_refs > 0 {
                    detection.stale = true;
                    return Ok(detection);
                }
                detection.deleted_refs += eval.deleted_refs;
            } else {
                crate::scan::kinds::skip_recording_kind(&mut group, field, wire_type, &mut kinds)?;
                if let Some(found) = kinds.foreign_to(crate::ElementKind::Way) {
                    return Err(crate::error::new_kind_contradiction(
                        crate::ElementKind::Way,
                        found,
                    ));
                }
            }
        }
    }
    Ok(detection)
}

/// Detection on a way blob already parsed (and so validated) into a
/// `PrimitiveBlock`, whose ways all survive the merge. It walks that block
/// rather than a projection on purpose: the block exists already (the
/// precise check built it), so a projection would validate the blob a
/// second time to save a walk, and a stale verdict needs the block for the
/// rewrite.
pub(super) fn detect_stale_block(
    block: &crate::PrimitiveBlock,
    probe: &StaleProbe,
    hits: &mut Vec<(usize, (i32, i32))>,
) -> Result<Detection> {
    let framing = CoordFraming::of_block(block);
    let mut detection = Detection::default();
    for element in block.elements_skip_metadata() {
        if let crate::Element::Way(way) = element {
            let eval = evaluate_way(
                way.refs_data(),
                way.lat_data(),
                way.lon_data(),
                framing,
                probe,
                hits,
            )?;
            if eval.stale_refs > 0 {
                detection.stale = true;
                return Ok(detection);
            }
            detection.deleted_refs += eval.deleted_refs;
        }
    }
    Ok(detection)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn packed(values: &[i64]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut last = 0i64;
        for &v in values {
            encode_varint(&mut out, zigzag_encode_64(v.wrapping_sub(last)));
            last = v;
        }
        out
    }

    /// A probe over a diff holding exactly `entries`, each ID once.
    fn probe(entries: &[(i64, ProbeEntry)]) -> StaleProbe {
        let mut upserts = Vec::new();
        let mut deletes = Vec::new();
        for &(id, entry) in entries {
            match entry {
                ProbeEntry::Upserted(lat, lon) => upserts.push((id, lat, lon)),
                ProbeEntry::Deleted => deletes.push(id),
            }
        }
        StaleProbe::from_diff(&Arc::new(SortedDiff::of_nodes(&upserts, &deletes)))
    }

    #[test]
    fn probe_filter_admits_every_key_and_rejects_most_absent_ones() {
        // Clustered runs of consecutive IDs, as real node IDs are, with
        // every fifth key a delete.
        let entries: Vec<(i64, ProbeEntry)> = (0..20_000i64)
            .map(|i| {
                let id = (i / 100) * 1_000_003 + i % 100;
                let entry = if i % 5 == 0 {
                    ProbeEntry::Deleted
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    ProbeEntry::Upserted(i as i32, -(i as i32))
                };
                (id, entry)
            })
            .collect();
        let p = probe(&entries);
        for &(id, entry) in &entries {
            assert!(p.filter_admits(id), "the filter must never reject a key");
            assert_eq!(p.get(id), Some(entry));
        }
        // The filter itself, not the exact lookup behind it, turns away
        // nearly every absent ID: about 0.35 % at 16 bits and four bits per
        // key; absent IDs both inside the clusters' gaps and far from them.
        let absent = (0..200_000i64).map(|i| (i / 100) * 1_000_003 + 100 + i % 100 * 7);
        let admitted = absent.clone().filter(|&id| p.filter_admits(id)).count();
        assert!(
            admitted < 200_000 / 100,
            "{admitted} of 200000 absent IDs admitted"
        );
        assert!(absent.into_iter().all(|id| p.get(id).is_none()));

        assert!(probe(&[]).is_empty());
        assert_eq!(probe(&[]).get(5), None);
        assert_eq!(StaleProbe::empty().get(5), None);
        assert_eq!(StaleProbe::empty().heap_bytes(), 0);
        let deletes = probe(&[(5, ProbeEntry::Deleted)]);
        assert!(!deletes.is_empty() && !deletes.has_upserts());
        assert_eq!(deletes.get(5), Some(ProbeEntry::Deleted));
        assert!(p.has_upserts());
    }

    /// The exact lookup behind the filter finds IDs of every sign, the
    /// extremes included, in lists whose positive suffix starts past zero,
    /// and an ID absent from the upserts still finds its delete.
    #[test]
    fn probe_finds_every_sign_and_falls_through_to_deletes() {
        let entries = [
            (0, ProbeEntry::Upserted(1, 1)),
            (-1, ProbeEntry::Deleted),
            (-2, ProbeEntry::Upserted(i32::MIN, i32::MAX)),
            (i64::MIN, ProbeEntry::Upserted(3, 3)),
            (-7, ProbeEntry::Deleted),
            (i64::MIN + 1, ProbeEntry::Deleted),
            (4, ProbeEntry::Upserted(4, -4)),
            (9, ProbeEntry::Deleted),
            (i64::MAX, ProbeEntry::Upserted(-5, 5)),
            (i64::MAX - 1, ProbeEntry::Deleted),
        ];
        let p = probe(&entries);
        for &(id, entry) in &entries {
            assert_eq!(p.get(id), Some(entry), "id {id}");
        }
        for id in [-3, -6, 1, 5, 8, 10, i64::MAX - 2, i64::MIN + 2] {
            assert_eq!(p.get(id), None, "id {id}");
        }
        assert!(p.has_upserts());
    }

    /// The final state of each node decides: a delete then a create is an
    /// upsert, an upsert then a delete is a delete.
    #[test]
    fn probe_reads_the_final_state_of_each_node() {
        let diff =
            SortedDiff::of_changes(&[(3, Some((1, 1))), (3, None), (6, None), (6, Some((2, 2)))]);
        let p = StaleProbe::from_diff(&Arc::new(diff));
        assert_eq!(p.get(3), Some(ProbeEntry::Deleted));
        assert_eq!(p.get(6), Some(ProbeEntry::Upserted(2, 2)));
    }

    fn varint(v: u64, out: &mut Vec<u8>) {
        encode_varint(out, v);
    }

    fn field_len(field: u32, payload: &[u8], out: &mut Vec<u8>) {
        varint(u64::from((field << 3) | 2), out);
        varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    fn field_varint(field: u32, value: i64, out: &mut Vec<u8>) {
        varint(u64::from(field << 3), out);
        varint(value.cast_unsigned(), out);
    }

    /// A Way message with raw coordinate values.
    fn way(id: i64, refs: &[i64], lats: &[i64], lons: &[i64]) -> Vec<u8> {
        let mut out = Vec::new();
        field_varint(1, id, &mut out);
        field_len(8, &packed(refs), &mut out);
        field_len(9, &packed(lats), &mut out);
        field_len(10, &packed(lons), &mut out);
        out
    }

    fn group(ways: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for w in ways {
            field_len(3, w, &mut out);
        }
        out
    }

    /// A block: string table, the groups, then the framing fields in the
    /// order given (after the groups, as the format allows).
    fn block(groups: &[Vec<u8>], framing: &[(u32, i64)]) -> Vec<u8> {
        let mut out = Vec::new();
        field_len(1, &[0x0A, 0x00], &mut out);
        for g in groups {
            field_len(2, g, &mut out);
        }
        for &(field, value) in framing {
            field_varint(field, value, &mut out);
        }
        out
    }

    fn detect(block: &[u8], p: &StaleProbe) -> Detection {
        let mut walk = super::super::classify::blob_walk(None);
        detect_stale_wire(block, p, &mut Vec::new(), &mut Vec::new(), &mut walk).unwrap()
    }

    /// Way 2, in the second group, refs node 7 at raw (3, 1). Under
    /// granularity 1000 and lat_offset 500 that is (35, 10) decimicro; under
    /// the default it would be (3, 1).
    fn two_group_block(framing: &[(u32, i64)]) -> Vec<u8> {
        block(
            &[
                group(&[way(1, &[6], &[9], &[9])]),
                group(&[way(2, &[5, 7], &[0, 3], &[0, 1])]),
            ],
            framing,
        )
    }

    const SCALED: [(u32, i64); 2] = [(17, 1000), (19, 500)];

    /// The wire detector reads the framing fields wherever they sit, after
    /// the groups included, and scales before comparing: an OSC coordinate
    /// equal to the scaled value is clean, one equal only to the raw value is
    /// stale. Ignoring the framing would invert both answers.
    #[test]
    fn wire_detection_applies_framing_that_follows_the_groups() {
        let block = two_group_block(&SCALED);
        let scaled = probe(&[(7, ProbeEntry::Upserted(35, 10))]);
        let raw = probe(&[(7, ProbeEntry::Upserted(3, 1))]);
        assert!(!detect(&block, &scaled).stale);
        assert!(detect(&block, &raw).stale);
        // And the default framing reads raw values as decimicro.
        let plain = two_group_block(&[]);
        assert!(!detect(&plain, &raw).stale);
        assert!(detect(&plain, &scaled).stale);
    }

    /// A framing field given twice takes its last value, as in the block
    /// parser.
    #[test]
    fn wire_detection_takes_the_last_of_repeated_framing_fields() {
        let scaled = probe(&[(7, ProbeEntry::Upserted(35, 10))]);
        let last_scaled = two_group_block(&[(17, 100), (19, 0), (17, 1000), (19, 500)]);
        assert!(!detect(&last_scaled, &scaled).stale);
        let last_default = two_group_block(&[(17, 1000), (19, 500), (17, 100), (19, 0)]);
        assert!(detect(&last_default, &scaled).stale);
    }

    /// Way locations scale exactly, like the node scanner: a raw latitude
    /// whose product with the granularity overflows `i64` but which the
    /// offset cancels to 100 nanodegrees reads as 1 decimicrodegree, where
    /// the old checked `i64` arithmetic refused the blob.
    #[test]
    fn wire_detection_accepts_the_cancelling_encoding() {
        let block = block(
            &[group(&[way(2, &[7], &[92_233_720_368_547_759], &[0])])],
            &[(19, -9_223_372_036_854_775_800)],
        );
        let exact = probe(&[(7, ProbeEntry::Upserted(1, 0))]);
        assert!(!detect(&block, &exact).stale);
        let other = probe(&[(7, ProbeEntry::Upserted(2, 0))]);
        assert!(detect(&block, &other).stale);
    }

    /// A clean blob's deleted-node refs are counted across every group.
    #[test]
    fn wire_detection_counts_deleted_refs_in_every_group() {
        let p = probe(&[(6, ProbeEntry::Deleted), (5, ProbeEntry::Deleted)]);
        let found = detect(&two_group_block(&SCALED), &p);
        assert!(!found.stale);
        assert_eq!(found.deleted_refs, 2);
    }

    #[test]
    fn a_differing_upserted_ref_is_stale_and_an_equal_one_is_not() {
        let refs = packed(&[1, 2, 3]);
        let lats = packed(&[10, 20, 30]);
        let lons = packed(&[11, 21, 31]);
        let mut hits = Vec::new();
        let p = probe(&[(2, ProbeEntry::Upserted(20, 21))]);
        let eval = evaluate_way(&refs, &lats, &lons, CoordFraming::DEFAULT, &p, &mut hits).unwrap();
        assert_eq!(eval.stale_refs, 0, "a tag-only modify compares equal");
        let p = probe(&[(2, ProbeEntry::Upserted(20, 99))]);
        let eval = evaluate_way(&refs, &lats, &lons, CoordFraming::DEFAULT, &p, &mut hits).unwrap();
        assert_eq!(eval.stale_refs, 1, "a longitude-only move is one stale ref");
    }

    #[test]
    fn repeated_refs_count_and_refresh_every_occurrence() {
        let refs = packed(&[5, 6, 5]);
        let lats = packed(&[10, 20, 10]);
        let lons = packed(&[11, 21, 11]);
        let p = probe(&[(5, ProbeEntry::Upserted(-7, 8)), (6, ProbeEntry::Deleted)]);
        let mut hits = Vec::new();
        let eval = evaluate_way(&refs, &lats, &lons, CoordFraming::DEFAULT, &p, &mut hits).unwrap();
        assert_eq!((eval.stale_refs, eval.deleted_refs), (2, 1));
        let (mut out_lats, mut out_lons) = (Vec::new(), Vec::new());
        let changed = refreshed_locations(
            eval.ref_count,
            &lats,
            &lons,
            CoordFraming::DEFAULT,
            &hits,
            &mut out_lats,
            &mut out_lons,
        )
        .unwrap();
        assert_eq!(changed, 2);
        assert_eq!(out_lats, packed(&[-7, 20, -7]));
        assert_eq!(out_lons, packed(&[8, 21, 8]));
    }

    #[test]
    fn coordinates_compare_under_the_block_framing() {
        // granularity 1000 nanodegrees, lat offset 500 nanodegrees: raw 3
        // is 3500 nanodegrees = 35 decimicrodegrees.
        let framing = CoordFraming {
            granularity: 1000,
            lat_offset: 500,
            lon_offset: 0,
        };
        let refs = packed(&[1, 2]);
        let lats = packed(&[3, 4]);
        let lons = packed(&[1, 2]);
        let p = probe(&[(1, ProbeEntry::Upserted(35, 10))]);
        let mut hits = Vec::new();
        let eval = evaluate_way(&refs, &lats, &lons, framing, &p, &mut hits).unwrap();
        assert_eq!(
            eval.stale_refs, 0,
            "equal once scaled, though the raw bytes differ"
        );
        let (mut out_lats, mut out_lons) = (Vec::new(), Vec::new());
        let changed = refreshed_locations(
            eval.ref_count,
            &lats,
            &lons,
            framing,
            &hits,
            &mut out_lats,
            &mut out_lons,
        )
        .unwrap();
        assert_eq!(changed, 0);
        assert_eq!(
            out_lats,
            packed(&[35, 45]),
            "normalized to the default framing"
        );
        assert_eq!(out_lons, packed(&[10, 20]));
    }

    #[test]
    fn refresh_without_probe_rescales_all_positions() {
        let framing = CoordFraming {
            granularity: 1000,
            lat_offset: 500,
            lon_offset: 0,
        };
        let lats = packed(&[3, 4]);
        let lons = packed(&[1, 2]);
        let (mut out_lats, mut out_lons) = (Vec::new(), Vec::new());
        assert_eq!(
            refreshed_locations(2, &lats, &lons, framing, &[], &mut out_lats, &mut out_lons)
                .unwrap(),
            0
        );
        assert_eq!(out_lats, packed(&[35, 45]));
        assert_eq!(out_lons, packed(&[10, 20]));
    }

    #[test]
    fn refresh_checks_base_coordinates_even_at_replaced_positions() {
        let mut lats = Vec::new();
        let mut lons = Vec::new();
        let hits = [(0, (3, 4))];
        let invalid_lats = [packed(&[i64::from(i32::MAX) + 1]), vec![0x80]];
        for invalid in &invalid_lats {
            assert!(
                // any-error-deliberate: the claim is that a base coordinate is still validated at a replaced position; out-of-range and truncated varints refuse through different kinds
                refreshed_locations(
                    1,
                    invalid,
                    &packed(&[2]),
                    CoordFraming::DEFAULT,
                    &hits,
                    &mut lats,
                    &mut lons,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn coordinate_free_ways_are_exempt_and_partial_arrays_are_refused() {
        let refs = packed(&[1, 2]);
        let p = probe(&[(1, ProbeEntry::Upserted(1, 1)), (2, ProbeEntry::Deleted)]);
        let eval =
            evaluate_way(&refs, &[], &[], CoordFraming::DEFAULT, &p, &mut Vec::new()).unwrap();
        assert_eq!(
            (eval.stale_refs, eval.deleted_refs, eval.has_coords),
            (0, 1, false)
        );
        let lats = packed(&[5, 6]);
        crate::test_support::assert_err_kind!(
            evaluate_way(
                &refs,
                &lats,
                &[],
                CoordFraming::DEFAULT,
                &p,
                &mut Vec::new()
            ),
            crate::ErrorKind::WireFormat { msg } if msg.contains("node-location array that is truncated")
        );
        let short = packed(&[5]);
        crate::test_support::assert_err_kind!(
            evaluate_way(
                &refs,
                &short,
                &short,
                CoordFraming::DEFAULT,
                &p,
                &mut Vec::new()
            ),
            crate::ErrorKind::WireFormat { msg } if msg.contains("node-location array that is truncated")
        );
        let long = packed(&[5, 6, 7]);
        crate::test_support::assert_err_kind!(
            evaluate_way(
                &refs,
                &long,
                &long,
                CoordFraming::DEFAULT,
                &p,
                &mut Vec::new()
            ),
            crate::ErrorKind::WireFormat { msg } if msg.contains("node-location array that is truncated")
        );
    }

    /// Array shapes are checked whether or not a ref hits the probe, and a
    /// hit way's every coordinate is scaled checked, not only the hit's.
    #[test]
    fn malformed_coordinates_are_refused_without_an_upsert_hit() {
        let refs = packed(&[1, 2]);
        let p = probe(&[(1, ProbeEntry::Deleted), (9, ProbeEntry::Upserted(0, 0))]);
        let lats = packed(&[5, 6]);
        let short = packed(&[5]);
        let d = CoordFraming::DEFAULT;
        crate::test_support::assert_err_kind!(
            evaluate_way(&refs, &lats, &[], d, &p, &mut Vec::new()),
            crate::ErrorKind::WireFormat { msg } if msg.contains("node-location array that is truncated")
        );
        crate::test_support::assert_err_kind!(
            evaluate_way(&refs, &lats, &short, d, &p, &mut Vec::new()),
            crate::ErrorKind::WireFormat { msg } if msg.contains("node-location array that is truncated")
        );
        crate::test_support::assert_err_kind!(
            evaluate_way(&refs, &lats, &[0x80], d, &p, &mut Vec::new()),
            crate::ErrorKind::WireFormat { msg } if msg.contains("node-location array that is truncated")
        );
        assert!(evaluate_way(&refs, &lats, &lats, d, &p, &mut Vec::new()).is_ok());

        let p = probe(&[(1, ProbeEntry::Upserted(5, 5))]);
        let wild = packed(&[5, i64::from(i32::MAX) * 1000]);
        crate::test_support::assert_err_kind!(
            evaluate_way(&refs, &wild, &lats, d, &p, &mut Vec::new()),
            crate::ErrorKind::WireFormat { msg } if msg.contains("does not fit in an i32 decimicrodegree")
        );
    }

    #[test]
    fn truncated_refs_are_refused() {
        let p = probe(&[(1, ProbeEntry::Deleted)]);
        crate::test_support::assert_err_kind!(
            evaluate_way(
                &[0x02, 0x80],
                &[],
                &[],
                CoordFraming::DEFAULT,
                &p,
                &mut Vec::new()
            ),
            crate::ErrorKind::WireFormat {
                msg: "way refs array holds a truncated or overlong varint"
            }
        );
    }
}
