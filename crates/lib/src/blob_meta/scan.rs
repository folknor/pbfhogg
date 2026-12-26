//! Strict PrimitiveBlock scanner for blob sidecar metadata: element kind, ID
//! range, count, spatial bbox, intra-blob sortedness, and the tag key set.
//!
//! # Contract
//!
//! Both entry points return `Result<Option<_>>`, and the three outcomes are
//! distinct facts about the block:
//!
//! * `Err` - the bytes the scan reads are malformed. Never a partial result.
//! * `Ok(None)` - the block is well-formed (as far as the scan reads it) but no
//!   single index can describe it: no groups, no elements (ID scan only), a
//!   group carrying more than one element field, or (ID scan only) different
//!   element kinds across groups. A second `DenseNodes` in one group is an
//!   `Err`, as it is for the decoder (`WireGroup::dense`).
//! * `Ok(Some(_))` - the exact metadata of the whole block.
//!
//! A scan never stops early. An unsupported shape is recorded and the walk
//! continues, so a mixed group followed by truncated bytes is an `Err`, not an
//! `Ok(None)`; and a group that fails to parse is an `Err` for the whole block
//! rather than a group that silently drops out of the result. The previous
//! scanners did the latter, which made an under-claiming index - a `count` or
//! ID range missing a group, a tag key set missing every key after the first
//! bad tag - and an under-claiming index is a wrong answer for every consumer
//! that skips blobs on it (`tags-filter`, the spatial filter, `cat --type`,
//! `renumber`).
//!
//! # Agreement with the decoder
//!
//! Element messages go through the decoder's own parsers
//! ([`WireNode`]/[`WireWay`]/[`WireRelation`]/[`WireDenseNodes`]), so field
//! decoding is identical by construction: `Node.id` is `sint64` (zigzag), a
//! repeated scalar keeps its last occurrence, a missing ID or plain-node
//! coordinate is an `Err`, and packed fields are accepted in both the packed
//! and the unpacked wire form. Every packed array the scan reads is decoded
//! with fallible varint reads.
//! `DenseNodes` deltas are summed modulo 2^64, as the decoder and the writer
//! do, so the ID range and raw coordinate extent are exactly the values a
//! decode yields - including for a block the writer produced with deltas
//! that wrap (IDs `i64::MIN` then `i64::MAX`). A checked sum here would make
//! indexdata generation refuse, and the writer fail on, a block every reader
//! accepts. The bbox scales the extent exactly (`offset + granularity * raw`
//! in `i128`), and an extreme outside the `i32` decimicrodegree range means
//! no bbox, never a refusal.
//!
//! The bbox walk also reads each node's visibility, the one metadata field
//! it reads (a dense `visible` column by classification's rule, a plain
//! `Info` by the decoder's parse), because a claim leaves deleted records
//! out wherever that narrows it ([`super::BlobBbox`]'s coverage). Visibility
//! it cannot read counts as visible: it never refuses, it only keeps a box
//! wider.
//!
//! Both scanners run the same walk, so they agree on what is an `Err`.
//! What the walk validates is the index-relevant structure, not full decoder
//! acceptance. Not checked here, and accepted where the decoder
//! (`validate_block` in `read/block.rs`) rejects: `Info`/`DenseInfo`
//! contents, way geometry and relation member arrays, string-table UTF-8,
//! equal `keys`/`vals` counts on Node/Way/Relation, and the `int32` width of
//! dense `keys_vals` value indices. None of those can make an
//! index omit something a successful decode yields - the decoder refuses such
//! a block outright - so the gap can only cost an index over a block nobody
//! can read, never a wrong skip. Tag string indices are checked as the
//! decoder checks them: a key or value index past the string table is an
//! `Err`, so a blob whose tags no decode reads in full gets no index.

use protohoggr::{Cursor, PackedBoolIter};

use super::{BlobBbox, BlobIndex, ElementKind, Extent, ObservedBoxes, TagIndex};
use crate::error::{Result, new_stringtable_index_out_of_bounds, new_wire_error};
use crate::read::block::packed_varint_count;
use crate::read::wire::{
    WIRE_LEN, WIRE_VARINT, WireDenseInfo, WireDenseNodes, WireInfo, WireNode, WireRelation,
    WireWay, read_int32,
};

/// The order of a block's element IDs, in wire order across all groups,
/// under `osm_id_cmp`. IDs only: versions are not read by the walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdOrder {
    /// Every ID above its predecessor.
    Ascending,
    /// No ID below its predecessor, and at least one equal to it: the
    /// block holds several records of one object (a history file, or
    /// duplicates), whose versions the walk has not looked at. Only an
    /// ID-monotone block reports this; a descent anywhere is [`Descends`].
    ///
    /// [`Descends`]: IdOrder::Descends
    Repeated,
    /// Some ID below its predecessor.
    Descends,
}

/// Scan a PrimitiveBlock for its [`BlobIndex`] and the [`IdOrder`] of its
/// elements. `sort` routes a [`IdOrder::Descends`] blob into decode +
/// re-encode, and a [`IdOrder::Repeated`] one too when
/// [`versions_ascend`] fails on it; `cat --dedupe` routes only the first.
///
/// See the module docs for what `Err` and `Ok(None)` mean. Production
/// callers take [`try_scan_block_claims`], which adds the observed extents.
#[cfg(test)]
pub(crate) fn try_scan_block_ids_checked(raw: &[u8]) -> Result<Option<(BlobIndex, IdOrder)>> {
    Ok(Walk::<true, true>::run(raw, false)?.index())
}

/// The index with its ID order, and the tag key set, of one block.
pub(crate) type BlockScan = (Option<(BlobIndex, IdOrder)>, Option<TagIndex>);

/// Whether, in a block whose IDs are monotone ([`IdOrder::Repeated`]),
/// every record of one ID carries a version at or above its predecessor's:
/// the block is then in `sort`'s canonical (type, ID, version) order and
/// passes through as the sweep would have written it, records of one
/// (ID, version) keeping their stored order there as here.
///
/// Versions are read as the sweep keys them: an absent `Info`, an absent
/// version and the `-1` sentinel are 0, a dense slot without a version
/// column or with `-1` is 0, and any other value compares signed.
///
/// `false` is also the answer for anything this walk cannot read exactly -
/// an `Info` that does not parse, a dense version column that is present but
/// not one value per ID, a malformed varint - so such a block is routed to the
/// rewrite, whose decoder refuses or reads it, and never passes on a prefix.
/// `true` attests version order only; the other metadata columns are unread.
///
/// Cold: run only for a block with a repeated ID, so input without one never
/// pays it.
#[cold]
pub(crate) fn versions_ascend(raw: &[u8]) -> bool {
    versions_walk(raw).unwrap_or(false)
}

fn versions_walk(raw: &[u8]) -> Result<bool> {
    let mut groups: Vec<&[u8]> = Vec::new();
    let mut cur = Cursor::new(raw);
    while let Some((field, wire_type)) = cur.read_tag()? {
        if (field, wire_type) == (2, WIRE_LEN) {
            groups.push(cur.read_len_delimited()?);
        } else {
            cur.skip_field(wire_type)?;
        }
    }
    let mut prev: Option<(i64, i32)> = None;
    let mut ascend = |id: i64, version: i32| -> bool {
        let holds = prev.is_none_or(|(pid, pv)| pid != id || version >= pv);
        prev = Some((id, version));
        holds
    };
    let plain = |info: Option<&[u8]>| -> Result<i32> {
        Ok(match info {
            Some(data) => WireInfo::parse(data)?.version.unwrap_or(0),
            None => 0,
        })
    };
    for group in groups {
        let mut cur = Cursor::new(group);
        while let Some((field, wire_type)) = cur.read_tag()? {
            let holds = match (field, wire_type) {
                (1, WIRE_LEN) => {
                    let node = WireNode::parse(cur.read_len_delimited()?)?;
                    ascend(node.id, plain(node.info_data)?)
                }
                (3, WIRE_LEN) => {
                    let way = WireWay::parse(cur.read_len_delimited()?)?;
                    ascend(way.id, plain(way.info_data)?)
                }
                (4, WIRE_LEN) => {
                    let rel = WireRelation::parse(cur.read_len_delimited()?)?;
                    ascend(rel.id, plain(rel.info_data)?)
                }
                (2, WIRE_LEN) => {
                    let dense = WireDenseNodes::parse(cur.read_len_delimited()?)?;
                    let versions = match dense.info_data {
                        Some(data) => WireDenseInfo::parse(data)?.version_data,
                        None => &[],
                    };
                    let mut ids = Cursor::new(dense.id_data);
                    let mut vs = Cursor::new(versions);
                    let mut id: i64 = 0;
                    let mut holds = true;
                    while !ids.is_empty() {
                        id = id.wrapping_add(ids.read_sint64()?);
                        let version = if versions.is_empty() {
                            0
                        } else if vs.is_empty() {
                            return Ok(false);
                        } else {
                            #[expect(
                                clippy::cast_possible_truncation,
                                reason = "protobuf int32: a negative value is sign-extended \
                                          to 64 bits, and narrowing is how the decoder reads it"
                            )]
                            let v = vs.read_varint()? as i32;
                            if v == -1 { 0 } else { v }
                        };
                        holds &= ascend(id, version);
                    }
                    if !vs.is_empty() {
                        return Ok(false);
                    }
                    holds
                }
                _ => {
                    cur.skip_field(wire_type)?;
                    true
                }
            };
            if !holds {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// One walk's index, ID order and observed extents.
pub(crate) type ScannedClaims = (BlobIndex, IdOrder, ObservedBoxes);

/// The block's [`BlobIndex`] and [`IdOrder`], with `with_tags` its tag key
/// set too (as [`try_scan_block_ids_and_tags`]), and the extents a stored
/// bbox claim is judged against ([`BlobIndex::bbox_claim`]): for the merge
/// engine, which keeps a claim exactly when it holds. See the module docs for
/// what `Err` and `Ok(None)` mean.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn try_scan_block_claims(
    raw: &[u8],
    with_tags: bool,
) -> Result<(Option<ScannedClaims>, Option<TagIndex>)> {
    let walk = Walk::<true, true>::run(raw, with_tags)?;
    let tags = if with_tags { walk.tags() } else { None };
    Ok((
        walk.index()
            .map(|(index, order)| (index, order, walk.observed_boxes())),
        tags,
    ))
}

/// Both scans from one walk: the [`BlobIndex`] with its sortedness flag, and
/// the tag key set. Equal to calling [`try_scan_block_claims`] without tags
/// and [`try_scan_block_tags`] separately (the walk is the same, so the two agree
/// on what is an `Err`), at the cost of one walk instead of two. Callers that
/// need both, the indexdata-generating passthrough paths, use this.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn try_scan_block_ids_and_tags(raw: &[u8]) -> Result<BlockScan> {
    let walk = Walk::<true, true>::run(raw, true)?;
    Ok((walk.index(), walk.tags()))
}

/// The index fields, the extents a stored bbox is judged against (`None`
/// unless asked for), and the optional tag key set: what verifying stored
/// claims needs.
#[cfg(feature = "inspect")]
pub(crate) type IndexClaims = (Option<(BlobIndex, Option<ObservedBoxes>)>, Option<TagIndex>);

/// Scan the payload for claims that the stored metadata can make.
#[cfg(feature = "inspect")]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn scan_index_claims(
    raw: &[u8],
    compare_tags: bool,
    compare_bbox: bool,
) -> Result<IndexClaims> {
    fn claims<const BBOX: bool>(raw: &[u8], compare_tags: bool) -> Result<IndexClaims> {
        let walk = Walk::<false, BBOX>::run(raw, compare_tags)?;
        Ok((
            walk.blob_index()
                .map(|index| (index, BBOX.then(|| walk.observed_boxes()))),
            if compare_tags { walk.tags() } else { None },
        ))
    }

    if compare_bbox {
        claims::<true>(raw, compare_tags)
    } else {
        claims::<false>(raw, compare_tags)
    }
}

/// Scan a PrimitiveBlock for the set of unique tag keys its elements carry.
///
/// Empty-string keys are included: the decoder yields them, and a tag
/// expression can require one (`-e ',highway'` keeps the empty alternative),
/// so leaving them out would make the index under-claim. Groups of different
/// element kinds are fine here - each group is scanned in full - so only a
/// group mixing element fields makes the result `Ok(None)` (a second
/// `DenseNodes` in one group is an `Err`).
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn try_scan_block_tags(raw: &[u8]) -> Result<Option<TagIndex>> {
    Ok(Walk::<true, true>::run(raw, true)?.tags())
}

/// Raw coordinate extremes of every node seen, before the block's
/// granularity/offset transform.
#[derive(Clone, Copy)]
struct RawExtent {
    min_lat: i64,
    max_lat: i64,
    min_lon: i64,
    max_lon: i64,
}

/// One pass over a whole block, accumulating everything both scanners need.
struct Walk<'a, const ORDER: bool, const BBOX: bool> {
    collect_keys: bool,
    /// Entries of the block's one data-bearing `StringTable` occurrence,
    /// selected by the decoder's rule.
    strings: Vec<&'a [u8]>,
    granularity: i32,
    lat_offset: i64,
    lon_offset: i64,
    groups: usize,

    kind: Option<ElementKind>,
    kinds_differ: bool,
    unsupported_group: bool,
    count: u64,
    min_id: i64,
    max_id: i64,
    prev_id: Option<i64>,
    order: IdOrder,

    /// Every node not marked deleted; `None` until the first.
    extent: Option<RawExtent>,
    /// Every node marked deleted (`visible` false); `None` until the first.
    hidden: Option<RawExtent>,

    /// One flag per string-table entry, set when the entry is used as a key.
    /// Sized once the string table is read; empty unless `collect_keys`. A
    /// flag vector instead of a hash set: this is set once per tag of every
    /// element of every blob on the indexdata-generating paths.
    key_seen: Vec<bool>,
    /// Largest tag key or value sid referenced anywhere, checked against the
    /// string table in both modes so this walk refuses the tag index block
    /// construction refuses.
    max_tag_sid: Option<u64>,
}

impl<'a, const ORDER: bool, const BBOX: bool> Walk<'a, ORDER, BBOX> {
    fn run(raw: &'a [u8], collect_keys: bool) -> Result<Self> {
        let mut walk = Self {
            collect_keys,
            strings: Vec::new(),
            granularity: 100, // PrimitiveBlock default
            lat_offset: 0,
            lon_offset: 0,
            groups: 0,
            kind: None,
            kinds_differ: false,
            unsupported_group: false,
            count: 0,
            min_id: i64::MAX,
            max_id: i64::MIN,
            prev_id: None,
            order: IdOrder::Ascending,
            extent: None,
            hidden: None,
            key_seen: Vec::new(),
            max_tag_sid: None,
        };

        let (stringtable, groups) = walk.block_fields(raw)?;

        let mut st = Cursor::new(stringtable);
        while let Some((field, wire_type)) = st.read_tag()? {
            if field == 1 && wire_type == WIRE_LEN {
                walk.strings.push(st.read_len_delimited()?);
            } else {
                st.skip_field(wire_type)?;
            }
        }
        if walk.collect_keys {
            walk.key_seen = vec![false; walk.strings.len()];
        }

        walk.groups = groups.len();
        for group in groups {
            walk.group(group)?;
        }

        if let Some(sid) = walk.max_tag_sid {
            let index = usize::try_from(sid).unwrap_or(usize::MAX);
            if index >= walk.strings.len() {
                return Err(new_stringtable_index_out_of_bounds(index));
            }
        }
        Ok(walk)
    }

    /// Read the block-level fields, returning the one data-bearing StringTable
    /// (`take_string_table`, the decoder's rule) and every
    /// group in order. Groups are walked only afterwards because granularity
    /// and the offsets may follow them on the wire.
    fn block_fields(&mut self, raw: &'a [u8]) -> Result<(&'a [u8], Vec<&'a [u8]>)> {
        let mut stringtable: Option<&[u8]> = None;
        let mut groups: Vec<&[u8]> = Vec::new();
        let mut cur = Cursor::new(raw);
        while let Some((field, wire_type)) = cur.read_tag()? {
            match (field, wire_type) {
                (1, WIRE_LEN) => {
                    crate::read::wire::take_string_table(
                        cur.read_len_delimited()?,
                        &mut stringtable,
                    )?;
                }
                (2, WIRE_LEN) => groups.push(cur.read_len_delimited()?),
                (17, WIRE_VARINT) => {
                    self.granularity =
                        read_int32(&mut cur, "PrimitiveBlock.granularity exceeds int32")?;
                }
                (18, WIRE_VARINT) => {
                    // Unused by the ID scan, but checked so this scan refuses
                    // exactly the blocks the decoder refuses.
                    read_int32(&mut cur, "PrimitiveBlock.date_granularity exceeds int32")?;
                }
                (19, WIRE_VARINT) => self.lat_offset = cur.read_varint_i64()?,
                (20, WIRE_VARINT) => self.lon_offset = cur.read_varint_i64()?,
                _ => cur.skip_field(wire_type)?,
            }
        }
        Ok((stringtable.unwrap_or(&[]), groups))
    }

    /// Walk one `PrimitiveGroup`, every field of it.
    fn group(&mut self, data: &'a [u8]) -> Result<()> {
        // Bit n set = element field n (1 nodes, 2 dense, 3 ways, 4 relations)
        // occurred in this group.
        let mut seen: u8 = 0;
        let mut cur = Cursor::new(data);
        while let Some((field, wire_type)) = cur.read_tag()? {
            match (field, wire_type) {
                (1, WIRE_LEN) => {
                    let node = WireNode::parse(cur.read_len_delimited()?)?;
                    self.packed_keys(node.keys_data, node.vals_data)?;
                    if BBOX {
                        // Deleted when its `Info` parses as the decoder
                        // parses it and says so; an `Info` that does not
                        // parse counts as visible, which only widens the
                        // box (classification's lighter `WireInfo::invisible`
                        // reads some of those as deleted).
                        let deleted = node.info_data.is_some_and(|info| {
                            WireInfo::parse(info).is_ok_and(|i| i.visible == Some(false))
                        });
                        self.coordinate(node.lat, node.lon, deleted);
                    }
                    self.element(ElementKind::Node, node.id);
                }
                (2, WIRE_LEN) => {
                    // Protobuf would merge a repeated DenseNodes; the decoder
                    // cannot represent that merge and refuses the group
                    // (`WireGroup::dense`), so the index refuses it too rather
                    // than describe a block no reader yields.
                    if seen & (1 << 2) != 0 {
                        return Err(new_wire_error(crate::read::wire::DUP_GROUP_DENSE));
                    }
                    let dense = WireDenseNodes::parse(cur.read_len_delimited()?)?;
                    self.dense(&dense)?;
                }
                (3, WIRE_LEN) => {
                    let way = WireWay::parse(cur.read_len_delimited()?)?;
                    self.packed_keys(way.keys_data, way.vals_data)?;
                    self.element(ElementKind::Way, way.id);
                }
                (4, WIRE_LEN) => {
                    let rel = WireRelation::parse(cur.read_len_delimited()?)?;
                    self.packed_keys(rel.keys_data, rel.vals_data)?;
                    self.element(ElementKind::Relation, rel.id);
                }
                _ => {
                    cur.skip_field(wire_type)?;
                    continue;
                }
            }
            seen |= 1 << field;
        }
        // The OSM PBF spec says a group holds exactly one kind; nothing on the
        // wire enforces it. A group mixing element fields cannot be described
        // by one (kind, count) pair - `cat --type way` would pass its
        // relations through raw, `renumber` would leave them unrenumbered -
        // so it is not described at all.
        if seen.count_ones() > 1 {
            self.unsupported_group = true;
        }
        Ok(())
    }

    /// Record one element's kind and ID.
    fn element(&mut self, kind: ElementKind, id: i64) {
        match self.kind {
            None => self.kind = Some(kind),
            // Mixed-kind blobs cannot be indexed: the fast paths (raw
            // passthrough, ID-range skip) trust `kind` as exact.
            Some(k) if k != kind => self.kinds_differ = true,
            Some(_) => {}
        }
        if ORDER {
            self.record_order(id);
        }
        self.min_id = self.min_id.min(id);
        self.max_id = self.max_id.max(id);
        self.count += 1;
    }

    fn record_order(&mut self, id: i64) {
        if let Some(prev) = self.prev_id {
            match crate::osm_id::osm_id_cmp(id, prev) {
                std::cmp::Ordering::Less => self.order = IdOrder::Descends,
                // A descent stays a descent whatever follows it.
                std::cmp::Ordering::Equal if self.order == IdOrder::Ascending => {
                    self.order = IdOrder::Repeated;
                }
                _ => {}
            }
        }
        self.prev_id = Some(id);
    }

    /// Fold one node's raw coordinate into the extent of its visibility.
    #[inline]
    fn coordinate(&mut self, lat: i64, lon: i64, deleted: bool) {
        let extent = if deleted {
            &mut self.hidden
        } else {
            &mut self.extent
        };
        *extent = Some(match *extent {
            None => RawExtent {
                min_lat: lat,
                max_lat: lat,
                min_lon: lon,
                max_lon: lon,
            },
            Some(e) => RawExtent {
                min_lat: e.min_lat.min(lat),
                max_lat: e.max_lat.max(lat),
                min_lon: e.min_lon.min(lon),
                max_lon: e.max_lon.max(lon),
            },
        });
    }

    /// Validate a Node/Way/Relation `keys` and `vals` pair, recording keys.
    ///
    /// Both arrays are decoded with fallible reads. A key or value index above
    /// `u32::MAX` is an error, as it is for the decoder, whose block
    /// validation refuses it (`packed_uint32_count` in `read/block.rs`) because
    /// `PackedUint32Iter` would narrow it to a different, possibly valid, sid.
    /// The two counts are not compared - see the module docs.
    fn packed_keys(&mut self, keys: &[u8], vals: &[u8]) -> Result<()> {
        let mut cur = Cursor::new(keys);
        while !cur.is_empty() {
            let sid = u64::from(cur.read_varint_u32()?);
            self.key(sid);
        }
        let mut cur = Cursor::new(vals);
        while !cur.is_empty() {
            let sid = u64::from(cur.read_varint_u32()?);
            self.value(sid);
        }
        Ok(())
    }

    /// A tag value sid: bounded against the table in `run`, never recorded.
    fn value(&mut self, sid: u64) {
        self.max_tag_sid = Some(self.max_tag_sid.map_or(sid, |m| m.max(sid)));
    }

    fn key(&mut self, sid: u64) {
        self.value(sid);
        // An out-of-range sid has no flag; `run` turns it into an `Err`.
        if self.collect_keys
            && let Ok(i) = usize::try_from(sid)
            && let Some(seen) = self.key_seen.get_mut(i)
        {
            *seen = true;
        }
    }

    /// The blob's index and ID order, or `None` when no single index
    /// describes it.
    fn index(&self) -> Option<(BlobIndex, IdOrder)> {
        self.blob_index().map(|index| (index, self.order))
    }

    fn blob_index(&self) -> Option<BlobIndex> {
        if self.unsupported_group || self.kinds_differ {
            return None;
        }
        let kind = self.kind?;
        Some(BlobIndex {
            kind,
            min_id: self.min_id,
            max_id: self.max_id,
            count: self.count,
            bbox: if BBOX { self.bbox(kind) } else { None },
        })
    }

    /// The tag key set, or `None` when it cannot be described. Requires a
    /// walk run with `collect_keys`.
    fn tags(&self) -> Option<TagIndex> {
        if self.groups == 0 || self.unsupported_group {
            return None;
        }
        Some(TagIndex::from_keys(
            self.key_seen
                .iter()
                .zip(&self.strings)
                .filter(|(seen, _)| **seen)
                .map(|(_, &s)| s.into())
                .collect(),
        ))
    }

    /// Walk one `DenseNodes` message: IDs, coordinates, and `keys_vals`.
    ///
    /// The decoder zips `id`, `lat` and `lon` and refuses a group whose three
    /// arrays differ in length, so they must agree here too - otherwise
    /// `count` would claim nodes no decode yields. `keys_vals` must describe
    /// exactly one tag run per node, under the decoder's own rules (see
    /// `validate_dense_keys_vals` in `read/block.rs`).
    fn dense(&mut self, dense: &WireDenseNodes<'a>) -> Result<()> {
        let mut ids = Cursor::new(dense.id_data);
        let mut lats = Cursor::new(dense.lat_data);
        let mut lons = Cursor::new(dense.lon_data);
        let mut id: i64 = 0;
        let mut lat: i64 = 0;
        let mut lon: i64 = 0;
        let mut nodes: u64 = 0;
        let mut shown = if BBOX {
            deletion_column(dense).map(PackedBoolIter::new)
        } else {
            None
        };
        while !ids.is_empty() {
            let did = ids.read_sint64()?;
            if lats.is_empty() || lons.is_empty() {
                return Err(dense_length_mismatch());
            }
            let dlat = lats.read_sint64()?;
            let dlon = lons.read_sint64()?;
            // Modulo 2^64, matching the decoder; see the module docs.
            id = id.wrapping_add(did);
            // Read both varints even without a bbox claim, for validation.
            if BBOX {
                lat = lat.wrapping_add(dlat);
                lon = lon.wrapping_add(dlon);
                let deleted = shown.as_mut().and_then(Iterator::next) == Some(false);
                self.coordinate(lat, lon, deleted);
            }
            self.element(ElementKind::Node, id);
            nodes += 1;
        }
        if !lats.is_empty() || !lons.is_empty() {
            return Err(dense_length_mismatch());
        }
        self.dense_keys_vals(dense.keys_vals_data, nodes)
    }

    /// Walk `keys_vals`: an empty array means no node has tags; otherwise one
    /// zero-terminated run of (key, value) pairs per node, where the last run
    /// may omit its terminator. Zero is a delimiter only in key position - a
    /// value of 0 is a value.
    ///
    /// Index width is not checked here: a key or value past the string table
    /// is an `Err` through `max_tag_sid` in `run`, and the decoder's `int32` bound
    /// on values (`validate_dense_keys_vals` in `read/block.rs`) is one of
    /// the decoder-only refusals listed in the module docs.
    fn dense_keys_vals(&mut self, keys_vals: &[u8], nodes: u64) -> Result<()> {
        if keys_vals.is_empty() {
            return Ok(());
        }
        let mut kv = Cursor::new(keys_vals);
        let mut runs: u64 = 0;
        let mut in_run = false;
        while !kv.is_empty() {
            let key = kv.read_varint()?;
            if key == 0 {
                runs += 1;
                in_run = false;
                continue;
            }
            if kv.is_empty() {
                return Err(new_wire_error(
                    "dense keys_vals ends with a key that has no value",
                ));
            }
            let value = kv.read_varint()?;
            self.key(key);
            self.value(value);
            in_run = true;
        }
        if in_run {
            runs += 1;
        }
        if runs != nodes {
            return Err(new_wire_error(
                "dense keys_vals describes a different number of nodes than the id array",
            ));
        }
        Ok(())
    }

    /// The blob's bbox claim in decimicrodegrees ([`ObservedBoxes::claim`]),
    /// or `None` when it has none: not a node blob, or the extent it would
    /// claim holds a coordinate outside the `i32` decimicrodegree range
    /// ([`transform_range`]).
    fn bbox(&self, kind: ElementKind) -> Option<BlobBbox> {
        if kind != ElementKind::Node {
            return None;
        }
        self.observed_boxes().claim()
    }

    /// The visible-records and all-records extents, scaled.
    fn observed_boxes(&self) -> ObservedBoxes {
        let all = match (self.extent, self.hidden) {
            (Some(v), Some(h)) => Some(RawExtent {
                min_lat: v.min_lat.min(h.min_lat),
                max_lat: v.max_lat.max(h.max_lat),
                min_lon: v.min_lon.min(h.min_lon),
                max_lon: v.max_lon.max(h.max_lon),
            }),
            (v, h) => v.or(h),
        };
        ObservedBoxes {
            visible: self.scaled(self.extent),
            all: self.scaled(all),
        }
    }

    fn scaled(&self, extent: Option<RawExtent>) -> Extent {
        let Some(e) = extent else {
            return Extent::Empty;
        };
        let boxed = || {
            let (min_lat, max_lat) =
                transform_range(e.min_lat, e.max_lat, self.lat_offset, self.granularity)?;
            let (min_lon, max_lon) =
                transform_range(e.min_lon, e.max_lon, self.lon_offset, self.granularity)?;
            Some(BlobBbox::new(min_lat, max_lat, min_lon, max_lon))
        };
        boxed().map_or(Extent::Unbounded, Extent::Bounded)
    }
}

/// The `visible` column of a dense group, when it can mark rows deleted:
/// present, well-formed (classification's rule, `WireDenseInfo::visible_column`)
/// and one value per ID. Anything else marks no row deleted, so its rows
/// count as visible, which only widens a bbox claim; classification refuses
/// such a group, and the scan does not refuse what it does not need.
/// Counting the IDs is a second pass over their column, paid only by a
/// group that carries a visibility column, which is history input.
fn deletion_column<'b>(dense: &WireDenseNodes<'b>) -> Option<&'b [u8]> {
    let visible = WireDenseInfo::visible_column(dense.info_data?).ok()?; // ok-deliberate: no deletions, see doc
    let count = packed_varint_count(visible).ok()?; // ok-deliberate: no deletions, see doc
    let ids = packed_varint_count(dense.id_data).ok()?; // ok-deliberate: the walk reports it
    (count != 0 && count == ids).then_some(visible)
}

fn dense_length_mismatch() -> crate::error::Error {
    new_wire_error("dense group has mismatched id/lat/lon array lengths")
}

/// Map a raw coordinate range through `offset + granularity * raw`
/// (nanodegrees) to decimicrodegrees, rounding outward.
///
/// Both endpoints are transformed and then ordered, because a negative
/// granularity maps the raw minimum to the coordinate maximum.
///
/// The affine value is computed exactly, in `i128`: `|granularity| <= 2^31`
/// and `|raw|, |offset| <= 2^63`, so it cannot overflow there. Checking the
/// multiplication and the addition separately in `i64` would refuse a box to
/// an honest encoding whose product overflows and whose offset cancels it
/// (granularity 100, raw `92_233_720_368_547_759`, offset
/// `-9_223_372_036_854_775_800` is latitude 100 nanodegrees). So `None` here
/// means exactly one thing: an extreme coordinate lies outside the `i32`
/// decimicrodegree range, where no box can contain it. When a box is
/// returned every nanodegree value fits `i64`, so the decoder's wrapping
/// accessors (`DenseNode::nano_lat`) yield the same exact values. Outward
/// rounding keeps the box sound for the truncating decimicrodegree accessors
/// too: `floor(n/100) <= trunc(n/100) <= ceil(n/100)`. `granularity` and the
/// offsets are attacker-controllable; a coordinate out of range means no
/// bbox rather than a wrapped one that every spatial filter would trust.
fn transform_range(lo: i64, hi: i64, offset: i64, granularity: i32) -> Option<(i32, i32)> {
    let gran = i128::from(granularity);
    let offset = i128::from(offset);
    let a = offset + gran * i128::from(lo);
    let b = offset + gran * i128::from(hi);
    let (min_nano, max_nano) = if a <= b { (a, b) } else { (b, a) };
    Some((
        i32::try_from(floor_div(min_nano, 100)).ok()?, // ok-deliberate: no bbox, see doc
        i32::try_from(ceil_div(max_nano, 100)).ok()?,  // ok-deliberate: no bbox, see doc
    ))
}

/// Floor division for signed integers (rounds toward negative infinity).
fn floor_div(a: i128, b: i128) -> i128 {
    let d = a / b;
    let r = a % b;
    if (r != 0) && ((r ^ b) < 0) { d - 1 } else { d }
}

/// Ceiling division for signed integers (rounds toward positive infinity).
fn ceil_div(a: i128, b: i128) -> i128 {
    let d = a / b;
    let r = a % b;
    if (r != 0) && ((r ^ b) >= 0) { d + 1 } else { d }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
mod tests {
    use super::*;
    use crate::blob_meta::{scan_block_ids, scan_block_ids_checked, scan_block_tags};
    use crate::test_support::assert_err_kind;

    // --- Minimal protobuf wire-format builders --------------------------

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    fn zigzag(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }

    fn write_tag(field: u32, wire: u32, out: &mut Vec<u8>) {
        encode_varint(u64::from((field << 3) | wire), out);
    }

    fn write_len_delimited(field: u32, payload: &[u8], out: &mut Vec<u8>) {
        write_tag(field, 2, out);
        encode_varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    fn packed_delta_sint64(values: &[i64]) -> Vec<u8> {
        let mut packed = Vec::new();
        let mut prev = 0i64;
        for &v in values {
            // Modular, as the writer encodes.
            encode_varint(zigzag(v.wrapping_sub(prev)), &mut packed);
            prev = v;
        }
        packed
    }

    fn packed_uint(values: &[u64]) -> Vec<u8> {
        let mut packed = Vec::new();
        for &v in values {
            encode_varint(v, &mut packed);
        }
        packed
    }

    /// DenseNodes message with ids and matching (lat, lon) per node, plus an
    /// optional raw `keys_vals` array.
    fn dense_msg(ids: &[i64], coords: &[(i64, i64)], keys_vals: &[u64]) -> Vec<u8> {
        let lats: Vec<i64> = coords.iter().map(|c| c.0).collect();
        let lons: Vec<i64> = coords.iter().map(|c| c.1).collect();
        let mut msg = Vec::new();
        write_len_delimited(1, &packed_delta_sint64(ids), &mut msg);
        write_len_delimited(8, &packed_delta_sint64(&lats), &mut msg);
        write_len_delimited(9, &packed_delta_sint64(&lons), &mut msg);
        if !keys_vals.is_empty() {
            write_len_delimited(10, &packed_uint(keys_vals), &mut msg);
        }
        msg
    }

    /// PrimitiveGroup body wrapping a DenseNodes for `ids`, each node at
    /// (id, id) raw coordinates.
    fn dense_group_body(ids: &[i64]) -> Vec<u8> {
        let coords: Vec<(i64, i64)> = ids.iter().map(|&i| (i, i)).collect();
        let mut group_body = Vec::new();
        write_len_delimited(2, &dense_msg(ids, &coords, &[]), &mut group_body);
        group_body
    }

    /// Way/Relation message: id (plain int64) plus optional packed keys and
    /// vals.
    fn element_msg(id: i64, keys: &[u64], vals: &[u64]) -> Vec<u8> {
        let mut msg = Vec::new();
        write_tag(1, 0, &mut msg);
        encode_varint(id as u64, &mut msg);
        if !keys.is_empty() {
            write_len_delimited(2, &packed_uint(keys), &mut msg);
        }
        if !vals.is_empty() {
            write_len_delimited(3, &packed_uint(vals), &mut msg);
        }
        msg
    }

    /// Non-dense Node message: `Node.id`, `lat` and `lon` are `sint64`.
    fn node_msg(id: i64, lat: i64, lon: i64) -> Vec<u8> {
        let mut msg = Vec::new();
        write_tag(1, 0, &mut msg);
        encode_varint(zigzag(id), &mut msg);
        write_tag(8, 0, &mut msg);
        encode_varint(zigzag(lat), &mut msg);
        write_tag(9, 0, &mut msg);
        encode_varint(zigzag(lon), &mut msg);
        msg
    }

    /// PrimitiveGroup body holding repeated way (3) or relation (4) messages.
    fn repeated_group_body(field: u32, ids: &[i64]) -> Vec<u8> {
        let mut group_body = Vec::new();
        for &id in ids {
            write_len_delimited(field, &element_msg(id, &[], &[]), &mut group_body);
        }
        group_body
    }

    fn node_group_body(ids: &[i64]) -> Vec<u8> {
        let mut group_body = Vec::new();
        for &id in ids {
            write_len_delimited(1, &node_msg(id, 0, 0), &mut group_body);
        }
        group_body
    }

    fn stringtable(strings: &[&[u8]]) -> Vec<u8> {
        let mut st = Vec::new();
        for s in strings {
            write_len_delimited(1, s, &mut st);
        }
        st
    }

    /// PrimitiveBlock wrapping the given PrimitiveGroup bodies in order.
    fn block_from_groups(groups: &[&[u8]]) -> Vec<u8> {
        let mut block = Vec::new();
        for g in groups {
            write_len_delimited(2, g, &mut block);
        }
        block
    }

    fn block_with_strings(strings: &[&[u8]], groups: &[&[u8]]) -> Vec<u8> {
        let mut block = Vec::new();
        write_len_delimited(1, &stringtable(strings), &mut block);
        block.extend_from_slice(&block_from_groups(groups));
        block
    }

    // --- DenseNodes: order checks ---------------------------------------

    #[test]
    fn dense_two_groups_in_order_stay_sorted() {
        let a = dense_group_body(&[1, 2]);
        let b = dense_group_body(&[3, 4]);
        let block = block_from_groups(&[&a, &b]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert_eq!(
            sorted,
            IdOrder::Ascending,
            "two ascending same-kind groups must be sorted"
        );
        assert_eq!(index.kind, ElementKind::Node);
        assert_eq!(index.min_id, 1);
        assert_eq!(index.max_id, 4);
        assert_eq!(index.count, 4);
    }

    #[test]
    fn dense_cross_group_inversion_detected() {
        // Each group is internally monotone, but group B's first id (15) sorts
        // before group A's last id (20): the cross-group seam check must fire.
        let a = dense_group_body(&[10, 20]);
        let b = dense_group_body(&[15, 25]);
        let block = block_from_groups(&[&a, &b]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(
            sorted == IdOrder::Descends,
            "an inversion across two same-kind groups must be detected"
        );
        assert_eq!(index.min_id, 10);
        assert_eq!(index.max_id, 25);
        assert_eq!(index.count, 4);
    }

    #[test]
    fn dense_within_group_inversion_detected() {
        let g = dense_group_body(&[1, 3, 2, 4]);
        let block = block_from_groups(&[&g]);
        let (_, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(
            sorted == IdOrder::Descends,
            "a within-group DenseNodes inversion must be detected"
        );
    }

    #[test]
    fn dense_canonical_negative_order_not_flagged() {
        // Canonical OSM order for negatives is ascending absolute value.
        let g = dense_group_body(&[-1, -2, -3]);
        let block = block_from_groups(&[&g]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert_eq!(
            sorted,
            IdOrder::Ascending,
            "canonical -1,-2,-3 order must not be flagged"
        );
        assert_eq!(index.min_id, -3);
        assert_eq!(index.max_id, -1);
        assert_eq!(index.count, 3);
    }

    #[test]
    fn dense_negative_inversion_detected() {
        let g = dense_group_body(&[-2, -1, -3]);
        let block = block_from_groups(&[&g]);
        let (_, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(
            sorted == IdOrder::Descends,
            "a negative-ID inversion must be detected"
        );
    }

    #[test]
    fn dense_cross_group_negative_seam_detected() {
        let a = dense_group_body(&[-2, -3]);
        let b = dense_group_body(&[-1, -4]);
        let block = block_from_groups(&[&a, &b]);
        let (_, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(
            sorted == IdOrder::Descends,
            "a negative cross-group seam inversion must be detected"
        );
    }

    // --- Repeated Way/Relation/non-dense-Node message path --------------

    #[test]
    fn way_repeated_in_order_sorted() {
        let g = repeated_group_body(3, &[1, 2, 3]);
        let block = block_from_groups(&[&g]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert_eq!(sorted, IdOrder::Ascending);
        assert_eq!(index.kind, ElementKind::Way);
        assert_eq!((index.min_id, index.max_id, index.count), (1, 3, 3));
        assert!(index.bbox.is_none(), "ways carry no bbox");
    }

    #[test]
    fn way_repeated_inversion_detected() {
        let g = repeated_group_body(3, &[1, 3, 2]);
        let block = block_from_groups(&[&g]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(sorted == IdOrder::Descends);
        assert_eq!(index.kind, ElementKind::Way);
    }

    #[test]
    fn relation_repeated_inversion_detected() {
        let g = repeated_group_body(4, &[5, 4]);
        let block = block_from_groups(&[&g]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(sorted == IdOrder::Descends);
        assert_eq!(index.kind, ElementKind::Relation);
    }

    #[test]
    fn non_dense_node_repeated_inversion_detected() {
        let g = node_group_body(&[2, 1]);
        let block = block_from_groups(&[&g]);
        let (index, sorted) = scan_block_ids_checked(&block).unwrap();
        assert!(sorted == IdOrder::Descends);
        assert_eq!(index.kind, ElementKind::Node);
    }

    // --- Repeated IDs and their versions --------------------------------

    /// A Way message with `Info { version }`, or no `Info` for `None`.
    fn way_with_version(id: i64, version: Option<i32>) -> Vec<u8> {
        let mut msg = element_msg(id, &[], &[]);
        if let Some(v) = version {
            let mut info = Vec::new();
            write_tag(1, 0, &mut info);
            encode_varint(i64::from(v) as u64, &mut info);
            write_len_delimited(4, &info, &mut msg);
        }
        msg
    }

    fn ways_block(records: &[(i64, Option<i32>)]) -> Vec<u8> {
        let mut g = Vec::new();
        for &(id, v) in records {
            write_len_delimited(3, &way_with_version(id, v), &mut g);
        }
        block_from_groups(&[&g])
    }

    /// A dense group at `coords` (IDs 1, 2, ...) whose `DenseInfo` carries
    /// exactly the `visible` column given.
    fn dense_visibility_block(coords: &[(i64, i64)], visible: &[u64]) -> Vec<u8> {
        let ids: Vec<i64> = (1..=coords.len() as i64).collect();
        let mut dense = dense_msg(&ids, coords, &[]);
        let mut info = Vec::new();
        write_len_delimited(6, &packed_uint(visible), &mut info);
        write_len_delimited(5, &info, &mut dense);
        let mut g = Vec::new();
        write_len_delimited(2, &dense, &mut g);
        block_from_groups(&[&g])
    }

    /// The bbox claim leaves out a row the `visible` column marks deleted,
    /// as a visible-records (v4) claim, only when that narrows it; a column
    /// that is not one value per ID marks nothing deleted. Plain nodes read
    /// `Info.visible`.
    #[test]
    fn deleted_rows_narrow_the_bbox_claim_to_the_visible_records() {
        let claim = |block: &[u8]| {
            let (scanned, _) = try_scan_block_claims(block, false).unwrap();
            let (index, _, boxes) = scanned.unwrap();
            (index.bbox, boxes)
        };
        // At the default granularity a raw coordinate is decimicrodegrees,
        // and libosmium's undefined location is i32::MAX on both axes.
        let far = i64::from(i32::MAX);
        let (bbox, boxes) = claim(&dense_visibility_block(&[(10, 20), (far, far)], &[1, 0]));
        assert_eq!(
            bbox,
            Some(BlobBbox::new(10, 10, 20, 20).of_visible_records())
        );
        assert_eq!(
            boxes.visible,
            Extent::Bounded(BlobBbox::new(10, 10, 20, 20))
        );
        assert_eq!(
            boxes.all,
            Extent::Bounded(BlobBbox::new(10, i32::MAX, 20, i32::MAX))
        );

        // A deleted row inside the visible box changes nothing: v3, as ever.
        let (bbox, _) = claim(&dense_visibility_block(
            &[(10, 20), (30, 40), (20, 30)],
            &[1, 1, 0],
        ));
        assert_eq!(bbox, Some(BlobBbox::new(10, 30, 20, 40)));

        // Every row deleted: the all-records box, v3.
        let (bbox, boxes) = claim(&dense_visibility_block(&[(10, 20), (30, 40)], &[0, 0]));
        assert_eq!(bbox, Some(BlobBbox::new(10, 30, 20, 40)));
        assert_eq!(boxes.visible, Extent::Empty);

        // A column one value short marks nothing deleted.
        let (bbox, _) = claim(&dense_visibility_block(&[(10, 20), (30, 40)], &[0]));
        assert_eq!(bbox, Some(BlobBbox::new(10, 30, 20, 40)));

        // Plain nodes: `Info { visible: false }` on the second.
        let mut g = Vec::new();
        write_len_delimited(1, &node_msg(1, 10, 20), &mut g);
        let mut deleted = node_msg(2, 30, 40);
        let mut info = Vec::new();
        write_tag(6, 0, &mut info);
        encode_varint(0, &mut info);
        write_len_delimited(4, &info, &mut deleted);
        write_len_delimited(1, &deleted, &mut g);
        let (bbox, _) = claim(&block_from_groups(&[&g]));
        assert_eq!(
            bbox,
            Some(BlobBbox::new(10, 10, 20, 20).of_visible_records())
        );
    }

    /// A dense group whose `DenseInfo` carries exactly `versions` (packed,
    /// not delta coded), or no `DenseInfo` for `None`.
    fn dense_versions_block(ids: &[i64], versions: Option<&[i32]>) -> Vec<u8> {
        let coords: Vec<(i64, i64)> = ids.iter().map(|&i| (i, i)).collect();
        let mut dense = dense_msg(ids, &coords, &[]);
        if let Some(vs) = versions {
            let packed: Vec<u64> = vs.iter().map(|&v| i64::from(v) as u64).collect();
            let mut info = Vec::new();
            write_len_delimited(1, &packed_uint(&packed), &mut info);
            write_len_delimited(5, &info, &mut dense);
        }
        let mut g = Vec::new();
        write_len_delimited(2, &dense, &mut g);
        block_from_groups(&[&g])
    }

    #[test]
    fn an_equal_id_is_repeated_and_a_descent_stays_a_descent() {
        let (_, order) = scan_block_ids_checked(&ways_block(&[(7, None), (7, None)])).unwrap();
        assert_eq!(order, IdOrder::Repeated);
        let (_, order) =
            scan_block_ids_checked(&ways_block(&[(8, None), (7, None), (7, None)])).unwrap();
        assert_eq!(order, IdOrder::Descends);
    }

    #[test]
    fn plain_versions_must_not_descend_within_an_id() {
        assert!(!versions_ascend(&ways_block(&[(7, Some(2)), (7, Some(1))])));
        assert!(versions_ascend(&ways_block(&[
            (7, Some(1)),
            (7, Some(2)),
            (8, Some(1))
        ])));
        // Equal versions keep their stored order on both routes.
        assert!(versions_ascend(&ways_block(&[(7, Some(2)), (7, Some(2))])));
        // Absent Info and the -1 sentinel are 0, as the sweep keys them.
        assert!(versions_ascend(&ways_block(&[(7, None), (7, Some(1))])));
        assert!(!versions_ascend(&ways_block(&[
            (7, Some(1)),
            (7, Some(-1))
        ])));
        // A version drop across IDs is not a descent.
        assert!(versions_ascend(&ways_block(&[(7, Some(5)), (8, Some(1))])));
    }

    #[test]
    fn dense_versions_must_not_descend_within_an_id() {
        assert!(!versions_ascend(&dense_versions_block(
            &[3, 3],
            Some(&[2, 1])
        )));
        assert!(versions_ascend(&dense_versions_block(
            &[3, 3, 4],
            Some(&[1, 2, 1])
        )));
        assert!(versions_ascend(&dense_versions_block(&[3, 3], None)));
        assert!(!versions_ascend(&dense_versions_block(
            &[3, 3],
            Some(&[1, -1])
        )));
    }

    #[test]
    fn a_dense_version_column_not_one_per_id_is_rerouted() {
        assert!(!versions_ascend(&dense_versions_block(&[3, 3], Some(&[1]))));
        assert!(!versions_ascend(&dense_versions_block(
            &[3, 3],
            Some(&[1, 2, 3])
        )));
    }

    /// `Node.id` is `sint64`, so its wire value is zigzag-encoded. The old
    /// scanner read it as a plain varint and indexed node 3 as 6 and node -1
    /// as 1 - a wrong ID range written into every `cat`-reframed non-dense
    /// node blob, and trusted by sort/dedupe overlap detection.
    #[test]
    fn non_dense_node_ids_are_zigzag_decoded() {
        let g = node_group_body(&[3, 7]);
        let block = block_from_groups(&[&g]);
        let index = scan_block_ids(&block).unwrap();
        assert_eq!((index.min_id, index.max_id, index.count), (3, 7, 2));

        let g = node_group_body(&[-1, -5]);
        let block = block_from_groups(&[&g]);
        let index = scan_block_ids(&block).unwrap();
        assert_eq!((index.min_id, index.max_id), (-5, -1));
    }

    /// Non-dense nodes now get a bbox, and it is derived exactly like the
    /// dense one.
    #[test]
    fn non_dense_nodes_get_a_bbox() {
        let mut g = Vec::new();
        write_len_delimited(1, &node_msg(1, 10, 20), &mut g);
        write_len_delimited(1, &node_msg(2, 30, -40), &mut g);
        let block = block_from_groups(&[&g]);
        let bbox = scan_block_ids(&block).unwrap().bbox.unwrap();
        // granularity 100: decimicro = raw.
        assert_eq!(
            (bbox.min_lat, bbox.max_lat, bbox.min_lon, bbox.max_lon),
            (10, 30, -40, 20)
        );
    }

    // --- Unpacked wire forms --------------------------------------------

    #[test]
    fn unpacked_dense_ids_are_indexed_not_read_as_absent() {
        // DenseNodes with every array in the UNPACKED form (individually
        // tagged varints). A single unpacked value is byte-identical to a
        // one-element packed segment.
        let mut dense = Vec::new();
        for field in [1, 8, 9] {
            write_tag(field, 0, &mut dense);
            encode_varint(zigzag(7), &mut dense);
        }
        let mut g = Vec::new();
        write_len_delimited(2, &dense, &mut g);
        let block = block_from_groups(&[&g]);
        let (index, _) = scan_block_ids_checked(&block)
            .expect("an unpacked DenseNodes.id array must still produce a BlobIndex");
        assert_eq!(
            (index.kind, index.count, index.min_id),
            (ElementKind::Node, 1, 7)
        );

        let packed = block_from_groups(&[&dense_group_body(&[7])]);
        let (packed_index, _) = scan_block_ids_checked(&packed).unwrap();
        assert_eq!(packed_index.count, index.count);
        assert_eq!(packed_index.min_id, index.min_id);
    }

    /// Unpacked `Way.keys` used to be skipped by the tag scanner, which then
    /// emitted an index without that key.
    #[test]
    fn unpacked_way_keys_are_in_the_tag_index() {
        let mut way = Vec::new();
        write_tag(1, 0, &mut way);
        encode_varint(1, &mut way);
        write_tag(2, 0, &mut way); // keys, unpacked
        encode_varint(1, &mut way);
        write_tag(3, 0, &mut way); // vals, unpacked
        encode_varint(2, &mut way);
        let mut g = Vec::new();
        write_len_delimited(3, &way, &mut g);
        let block = block_with_strings(&[b"", b"highway", b"primary"], &[&g]);
        let ti = scan_block_tags(&block).unwrap();
        assert!(ti.has_any_key(&[b"highway"[..].into()]));
    }

    // --- Mixed kinds and unsupported shapes -----------------------------

    fn mixed_way_relation_group_body(way_id: i64, rel_id: i64) -> Vec<u8> {
        let mut group_body = Vec::new();
        write_len_delimited(3, &element_msg(way_id, &[], &[]), &mut group_body);
        write_len_delimited(4, &element_msg(rel_id, &[], &[]), &mut group_body);
        group_body
    }

    #[test]
    fn a_group_mixing_ways_and_relations_is_not_indexed() {
        let g = mixed_way_relation_group_body(1, 2);
        let block = block_from_groups(&[&g]);
        assert!(
            matches!(try_scan_block_ids_checked(&block), Ok(None)),
            "a group holding both a way and a relation cannot be described by a \
             single (kind, count) pair, so it must yield no indexdata at all"
        );
    }

    #[test]
    fn a_mixed_group_poisons_the_whole_blob_not_just_itself() {
        let clean = repeated_group_body(3, &[10, 11]);
        let mixed = mixed_way_relation_group_body(12, 2);
        let block = block_from_groups(&[&clean, &mixed]);
        assert!(scan_block_ids_checked(&block).is_none());
    }

    #[test]
    fn single_kind_groups_still_index() {
        let a = repeated_group_body(3, &[1, 2]);
        let b = repeated_group_body(3, &[3, 4]);
        let block = block_from_groups(&[&a, &b]);
        let (index, sorted) = scan_block_ids_checked(&block)
            .expect("two single-kind way groups must still be indexable");
        assert_eq!(sorted, IdOrder::Ascending);
        assert_eq!((index.kind, index.count), (ElementKind::Way, 4));
    }

    #[test]
    fn different_kinds_across_groups_block_ids_but_not_tags() {
        let ways = repeated_group_body(3, &[1]);
        let rels = repeated_group_body(4, &[1]);
        let block = block_with_strings(&[b""], &[&ways, &rels]);
        assert!(matches!(try_scan_block_ids_checked(&block), Ok(None)));
        // Each group is scanned in full for tags, so the key set is complete.
        assert!(matches!(try_scan_block_tags(&block), Ok(Some(_))));
    }

    #[test]
    fn a_second_dense_in_one_group_is_refused_like_the_decoder() {
        let mut g = Vec::new();
        write_len_delimited(2, &dense_msg(&[1], &[(0, 0)], &[]), &mut g);
        write_len_delimited(2, &dense_msg(&[2], &[(0, 0)], &[]), &mut g);
        let block = block_with_strings(&[b""], &[&g]);
        assert_err_kind!(
            try_scan_block_ids_checked(&block),
            crate::ErrorKind::WireFormat {
                msg: "PrimitiveGroup.dense appears twice"
            }
        );
        assert_err_kind!(
            try_scan_block_tags(&block),
            crate::ErrorKind::WireFormat {
                msg: "PrimitiveGroup.dense appears twice"
            }
        );
        assert_err_kind!(
            crate::PrimitiveBlock::from_vec(block),
            crate::ErrorKind::WireFormat {
                msg: "PrimitiveGroup.dense appears twice"
            }
        );
    }

    /// Deltas sum modulo 2^64 like the decoder's: a dense block the writer
    /// produces for IDs `i64::MIN` then `i64::MAX` (second delta -1) indexes
    /// with exactly that range instead of being refused.
    #[test]
    fn wrapping_dense_id_deltas_index_the_decoded_range() {
        let mut dense = Vec::new();
        write_len_delimited(1, &packed_delta_sint64(&[i64::MIN, i64::MAX]), &mut dense);
        write_len_delimited(8, &packed_delta_sint64(&[0, 0]), &mut dense);
        write_len_delimited(9, &packed_delta_sint64(&[0, 0]), &mut dense);
        let mut g = Vec::new();
        write_len_delimited(2, &dense, &mut g);
        let block = block_from_groups(&[&g]);
        let index = scan_block_ids(&block).unwrap();
        assert_eq!(
            (index.min_id, index.max_id, index.count),
            (i64::MIN, i64::MAX, 2)
        );
    }

    /// An unsupported shape must not end the walk: what follows it still has
    /// to parse, or the answer is `Err`, not `Ok(None)`.
    #[test]
    fn an_unsupported_shape_does_not_hide_later_malformed_bytes() {
        let mixed = mixed_way_relation_group_body(1, 2);
        let mut block = block_from_groups(&[&mixed]);
        assert!(matches!(try_scan_block_ids_checked(&block), Ok(None)));
        block.extend_from_slice(&[0x12, 0x05, 0x1A]); // group claims 5 bytes, has 1
        assert_err_kind!(
            try_scan_block_ids_checked(&block),
            crate::ErrorKind::WireFormat {
                msg: "length-delimited field extends past end"
            }
        );
        assert_err_kind!(
            try_scan_block_tags(&block),
            crate::ErrorKind::WireFormat {
                msg: "length-delimited field extends past end"
            }
        );
    }

    // --- A parse failure is an error, never a short result ---------------

    /// A group that fails to parse used to vanish, and the blob was indexed
    /// from the remaining groups with an understated `count` and range.
    #[test]
    fn a_malformed_group_is_an_error_not_a_dropped_group() {
        let good = repeated_group_body(3, &[1, 2]);
        // A way message whose id varint is truncated (continuation bit set,
        // nothing after it).
        let mut bad = Vec::new();
        write_len_delimited(3, &[0x08, 0x80], &mut bad);
        let block = block_from_groups(&[&good, &bad]);
        assert_err_kind!(
            try_scan_block_ids_checked(&block),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        );

        // Passing counterpart: the good group alone indexes.
        let block = block_from_groups(&[&good]);
        assert_eq!(scan_block_ids(&block).unwrap().count, 2);
    }

    /// The tag scanner used to stop at the first bad tag inside a group and
    /// return the keys it had seen so far - an index that under-claims, which
    /// makes `tags-filter` skip blobs that do carry the key.
    #[test]
    fn a_malformed_key_array_is_an_error_not_a_short_index() {
        let w1 = element_msg(1, &[1], &[2]);
        // keys array whose second varint is truncated.
        let mut w2 = Vec::new();
        write_tag(1, 0, &mut w2);
        encode_varint(2, &mut w2);
        write_len_delimited(2, &[0x03, 0x80], &mut w2);
        let mut g = Vec::new();
        write_len_delimited(3, &w1, &mut g);
        write_len_delimited(3, &w2, &mut g);
        let block = block_with_strings(&[b"", b"highway", b"primary", b"amenity"], &[&g]);
        assert_err_kind!(
            try_scan_block_tags(&block),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        );
        assert_err_kind!(
            try_scan_block_ids_checked(&block),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            },
            "both scanners agree"
        );
    }

    #[test]
    fn a_malformed_dense_keys_vals_is_an_error() {
        // One node, keys_vals [1] - a key with no value.
        let mut g = Vec::new();
        write_len_delimited(2, &dense_msg(&[1], &[(0, 0)], &[1]), &mut g);
        let block = block_with_strings(&[b"", b"highway"], &[&g]);
        assert_err_kind!(
            try_scan_block_tags(&block),
            crate::ErrorKind::WireFormat {
                msg: "dense keys_vals ends with a key that has no value"
            }
        );

        // Two nodes but only one tag run.
        let mut g = Vec::new();
        write_len_delimited(
            2,
            &dense_msg(&[1, 2], &[(0, 0), (0, 0)], &[1, 1, 0]),
            &mut g,
        );
        let block = block_with_strings(&[b"", b"highway"], &[&g]);
        assert_err_kind!(
            try_scan_block_tags(&block),
            crate::ErrorKind::WireFormat {
                msg: "dense keys_vals describes a different number of nodes than the id array"
            }
        );

        // Passing counterparts: one run per node, with and without the final
        // terminator, and a value of 0 is a value, not a delimiter.
        for kv in [&[1u64, 1, 0, 1, 0][..], &[1, 1, 0, 1, 0, 0][..]] {
            let mut g = Vec::new();
            write_len_delimited(2, &dense_msg(&[1, 2], &[(0, 0), (0, 0)], kv), &mut g);
            let block = block_with_strings(&[b"", b"highway"], &[&g]);
            let ti = try_scan_block_tags(&block).unwrap().unwrap();
            assert!(ti.has_any_key(&[b"highway"[..].into()]), "{kv:?}");
        }
    }

    #[test]
    fn dense_arrays_of_different_lengths_are_an_error() {
        let mut dense = Vec::new();
        write_len_delimited(1, &packed_delta_sint64(&[1, 2]), &mut dense);
        write_len_delimited(8, &packed_delta_sint64(&[0]), &mut dense);
        write_len_delimited(9, &packed_delta_sint64(&[0, 0]), &mut dense);
        let mut g = Vec::new();
        write_len_delimited(2, &dense, &mut g);
        let block = block_from_groups(&[&g]);
        assert_err_kind!(
            try_scan_block_ids_checked(&block),
            crate::ErrorKind::WireFormat {
                msg: "dense group has mismatched id/lat/lon array lengths"
            }
        );
    }

    #[test]
    fn a_key_outside_the_string_table_is_an_error() {
        let mut g = Vec::new();
        write_len_delimited(3, &element_msg(1, &[5], &[1]), &mut g);
        let block = block_with_strings(&[b"", b"highway"], &[&g]);
        assert_err_kind!(
            try_scan_block_tags(&block),
            crate::ErrorKind::StringtableIndexOutOfBounds { .. }
        );
        assert_err_kind!(
            try_scan_block_ids_checked(&block),
            crate::ErrorKind::StringtableIndexOutOfBounds { .. },
            "both scanners agree"
        );
    }

    /// A value index past the table is refused as block construction
    /// refuses it, on plain and dense tags, by both scanners; value index 0
    /// on a dense node is a value, and resolves.
    #[test]
    fn a_value_outside_the_string_table_is_an_error() {
        let strings: &[&[u8]] = &[b"", b"highway"];
        let mut plain = Vec::new();
        write_len_delimited(3, &element_msg(1, &[1], &[7]), &mut plain);
        let mut dense = Vec::new();
        write_len_delimited(2, &dense_msg(&[1], &[(0, 0)], &[1, 7, 0]), &mut dense);
        for g in [&plain, &dense] {
            let block = block_with_strings(strings, &[g]);
            assert_err_kind!(
                try_scan_block_tags(&block),
                crate::ErrorKind::StringtableIndexOutOfBounds { .. }
            );
            assert_err_kind!(
                try_scan_block_ids_checked(&block),
                crate::ErrorKind::StringtableIndexOutOfBounds { .. }
            );
            assert_err_kind!(
                crate::PrimitiveBlock::from_vec(block),
                crate::ErrorKind::StringtableIndexOutOfBounds { .. }
            );
        }
        let mut zero = Vec::new();
        write_len_delimited(2, &dense_msg(&[1], &[(0, 0)], &[1, 0, 0]), &mut zero);
        let block = block_with_strings(strings, &[&zero]);
        assert!(try_scan_block_tags(&block).is_ok());
        assert!(crate::PrimitiveBlock::from_vec(block).is_ok());
    }

    #[test]
    fn a_second_populated_string_table_is_refused_like_the_decoder() {
        let mut g = Vec::new();
        write_len_delimited(3, &element_msg(1, &[1], &[1]), &mut g);
        let mut block = Vec::new();
        write_len_delimited(1, &stringtable(&[b"", b"original"]), &mut block);
        write_len_delimited(2, &g, &mut block);
        write_len_delimited(1, &stringtable(&[b"", b"replacement"]), &mut block);
        let err = try_scan_block_tags(&block).unwrap_err();
        assert!(
            err.to_string()
                .contains(crate::read::wire::DUP_STRING_TABLE),
            "{err}"
        );
        let err = crate::PrimitiveBlock::from_vec(block)
            .err()
            .map(|e| e.to_string());
        assert!(
            err.as_deref()
                .is_some_and(|e| e.contains(crate::read::wire::DUP_STRING_TABLE)),
            "{err:?}"
        );
    }

    /// An empty occurrence merges to nothing in either position, so the
    /// populated table is the one every index resolves against.
    #[test]
    fn an_empty_string_table_occurrence_is_ignored_in_either_position() {
        let mut g = Vec::new();
        write_len_delimited(3, &element_msg(1, &[1], &[1]), &mut g);
        for empty_first in [true, false] {
            let mut block = Vec::new();
            if empty_first {
                write_len_delimited(1, &[], &mut block);
            }
            write_len_delimited(1, &stringtable(&[b"", b"amenity"]), &mut block);
            write_len_delimited(2, &g, &mut block);
            if !empty_first {
                write_len_delimited(1, &[], &mut block);
            }
            let ti = scan_block_tags(&block).unwrap();
            assert_eq!(ti.keys(), &[Box::<[u8]>::from(&b"amenity"[..])]);
            let pb = crate::PrimitiveBlock::from_vec(block).unwrap();
            assert_eq!(pb.string_table_len(), 2);
            assert_eq!(pb.string_table_entry(1), Some("amenity"));
        }
    }

    /// The decoder yields empty-string keys, so the scanned index lists one;
    /// `check --index` compares a stored set against this exactly.
    #[test]
    fn empty_string_keys_are_in_the_tag_index() {
        let mut g = Vec::new();
        write_len_delimited(3, &element_msg(1, &[1], &[2]), &mut g);
        let block = block_with_strings(&[b"", b"", b"v"], &[&g]);
        let ti = scan_block_tags(&block).unwrap();
        assert_eq!(ti.keys(), &[Box::<[u8]>::from(&b""[..])]);
    }

    // --- bbox -----------------------------------------------------------

    /// A node blob whose second group's coordinates lie outside the `i32`
    /// decimicrodegree range must not carry the first group's box alone: a
    /// query near the second group's decoded positions would skip the blob.
    #[test]
    fn an_unscalable_coordinate_drops_the_whole_bbox() {
        let a = dense_group_body(&[1]);
        let mut dense = Vec::new();
        write_len_delimited(1, &packed_delta_sint64(&[2, 3]), &mut dense);
        // lat deltas: i64::MAX then 1 - the second sum wraps to i64::MIN, as
        // it does in the decoder, and neither extreme survives granularity
        // scaling.
        let mut lats = Vec::new();
        encode_varint(zigzag(i64::MAX), &mut lats);
        encode_varint(zigzag(1), &mut lats);
        write_len_delimited(8, &lats, &mut dense);
        write_len_delimited(9, &packed_delta_sint64(&[0, 0]), &mut dense);
        let mut b = Vec::new();
        write_len_delimited(2, &dense, &mut b);
        let block = block_from_groups(&[&a, &b]);
        let index = scan_block_ids(&block).unwrap();
        assert_eq!(index.count, 3);
        assert!(index.bbox.is_none());

        // Counterpart: two ordinary groups union their boxes.
        let block = block_from_groups(&[&dense_group_body(&[1]), &dense_group_body(&[50])]);
        let bbox = scan_block_ids(&block).unwrap().bbox.unwrap();
        assert_eq!((bbox.min_lat, bbox.max_lat), (1, 50));
    }

    #[test]
    fn negative_granularity_orders_the_bbox() {
        let g = dense_group_body(&[10, 20]); // raw coordinates 10 and 20
        let mut block = block_from_groups(&[&g]);
        write_tag(17, 0, &mut block);
        encode_varint(-100i64 as u64, &mut block);
        let bbox = scan_block_ids(&block).unwrap().bbox.unwrap();
        assert_eq!((bbox.min_lat, bbox.max_lat), (-20, -10));
        assert!(bbox.min_lon <= bbox.max_lon);
    }

    #[test]
    fn floor_ceil_div_correctness() {
        assert_eq!(floor_div(7, 2), 3);
        assert_eq!(floor_div(-7, 2), -4);
        assert_eq!(floor_div(6, 2), 3);
        assert_eq!(floor_div(-6, 2), -3);
        assert_eq!(ceil_div(7, 2), 4);
        assert_eq!(ceil_div(-7, 2), -3);
        assert_eq!(ceil_div(6, 2), 3);
        assert_eq!(ceil_div(-6, 2), -3);
        assert_eq!(floor_div(510_000_050, 100), 5_100_000);
        assert_eq!(ceil_div(510_000_050, 100), 5_100_001);
        assert_eq!(floor_div(-510_000_050, 100), -5_100_001);
        assert_eq!(ceil_div(-510_000_050, 100), -5_100_000);
    }

    /// The affine value is exact: a product past `i64` that the offset
    /// cancels is an ordinary coordinate, and only a coordinate outside the
    /// `i32` decimicrodegree range has no box.
    #[test]
    fn the_coordinate_transform_is_exact_and_refuses_only_out_of_range() {
        // 100 * raw overflows i64; the offset brings it back to 100 nanodegrees.
        let raw = 92_233_720_368_547_759;
        let offset = -9_223_372_036_854_775_800;
        assert_eq!(transform_range(raw, raw, offset, 100), Some((1, 1)));
        // 4 * 2^62 is 2^64 nanodegrees, far out of range; i64 wrapping
        // arithmetic would call it 0.
        assert_eq!(transform_range(1 << 62, 1 << 62, 0, 4), None);
        // The extremes of every input never panic.
        assert_eq!(
            transform_range(i64::MIN, i64::MAX, i64::MIN, i32::MIN),
            None
        );
        assert_eq!(
            transform_range(i64::MIN, i64::MAX, i64::MAX, i32::MAX),
            None
        );
        // The edge of the range: i32::MAX decimicrodegrees is representable,
        // one nanodegree past it is not (ceil takes it to i32::MAX + 1).
        let edge = i64::from(i32::MAX) * 100;
        assert_eq!(
            transform_range(edge, edge, 0, 1),
            Some((i32::MAX, i32::MAX))
        );
        assert_eq!(transform_range(edge + 1, edge + 1, 0, 1), None);
    }

    /// The same cancellation inside a real block: the scan gives it a box.
    #[test]
    fn a_cancelling_offset_gets_a_bbox() {
        let mut dense = Vec::new();
        write_len_delimited(1, &packed_delta_sint64(&[1]), &mut dense);
        write_len_delimited(
            8,
            &packed_delta_sint64(&[92_233_720_368_547_759]),
            &mut dense,
        );
        write_len_delimited(9, &packed_delta_sint64(&[0]), &mut dense);
        let mut g = Vec::new();
        write_len_delimited(2, &dense, &mut g);
        let mut block = block_from_groups(&[&g]);
        write_tag(19, 0, &mut block);
        encode_varint(-9_223_372_036_854_775_800i64 as u64, &mut block);
        let bbox = scan_block_ids(&block).unwrap().bbox.unwrap();
        assert_eq!((bbox.min_lat, bbox.max_lat), (1, 1));
        assert_eq!((bbox.min_lon, bbox.max_lon), (0, 0));
    }
}
