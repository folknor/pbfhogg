//! Blob-level index: lightweight element type + ID range scanning and serialization.
//!
//! Used by the write path to embed per-blob metadata in the BlobHeader's `indexdata`
//! field, and by the merge read path to classify blobs without decompression.
//!
//! **Format versions:**
//! - v1 (26 bytes): element type, ID range, count.
//! - v2 (42 bytes): v1 fields + spatial bbox (min/max lat/lon in decimicrodegrees)
//!   for node blobs. Enables the pipeline to skip decompression of node blobs
//!   outside an extraction bbox. Spells "no bbox" as four zero words, which is
//!   also the exact bbox of a blob at (0, 0) - see [`BBOX_ABSENT`].
//! - v3 (42 bytes, current): identical layout, absence spelled as an inverted
//!   box instead of zeros, so every real bbox is representable. The box
//!   contains the stored coordinates of every node record in the blob.
//! - v4 (42 bytes, current): the v3 layout, written only for a node blob whose
//!   box covers its visible records alone - see [`BlobBbox`]'s coverage.
//!
//! All four versions are read. New indexdata is written as v3, or v4 for a
//! node blob whose claim leaves a deleted record's coordinates out. A reader
//! that predates v4 treats such a blob as unindexed rather than believe a box
//! narrower than the one it understands.
//!
//! A version byte fixes the field's length: v1 is exactly 26 bytes, v2 to v4
//! exactly 42. A field whose length disagrees with its version byte is not an
//! index of either shape and is refused - see [`classify_wire_indexdata`].

use crate::ElementKind;

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod scan;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod tag_index;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod tally;

#[cfg(feature = "inspect")]
pub(crate) use scan::scan_index_claims;
pub(crate) use scan::try_scan_block_ids_and_tags;
#[cfg(test)]
pub(crate) use scan::try_scan_block_ids_checked;
#[cfg(feature = "transform")]
pub(crate) use scan::versions_ascend;
#[cfg(any(feature = "transform", test))]
pub(crate) use scan::{IdOrder, try_scan_block_claims, try_scan_block_tags};
pub(crate) use tag_index::{TagIndex, encode_tag_index};
#[cfg(any(feature = "subset", feature = "transform", feature = "inspect"))]
pub(crate) use tally::IdTally;
#[cfg(any(feature = "changes", feature = "transform"))]
pub(crate) use tally::{AscendingTally, hold_claim};
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "geojson"
))]
pub(crate) use tally::{ClaimWalk, Order};

/// The `N` bytes of `data` at `at`, or `None` when they run past its end.
/// The fixed-width field read for the indexdata decoders: no slice-to-array
/// conversion whose impossible failure has to be swallowed.
#[inline]
fn le_at<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..)?.first_chunk::<N>().copied()
}

/// Scan a decompressed PrimitiveBlock for its [`BlobIndex`], or `None`.
///
/// `None` covers both "this blob cannot be described by one index" and "the
/// block bytes are malformed" - see [`try_scan_block_ids_checked`], which keeps
/// the two apart. Never a partial index: a parse failure anywhere in the block
/// yields `None`, not an index built from the part that parsed.
#[cfg(test)]
pub(crate) fn scan_block_ids(raw: &[u8]) -> Option<BlobIndex> {
    scan_block_ids_checked(raw).map(|(index, _sorted)| index)
}

/// A decompressed PrimitiveBlock's [`BlobIndex`] and the [`IdOrder`] of its
/// elements, or `None`. `None` collapses
/// malformed bytes into "no index", which no production caller wants: they
/// use [`try_scan_block_ids_checked`] and treat its `Err` as an error.
#[cfg(test)]
pub(crate) fn scan_block_ids_checked(raw: &[u8]) -> Option<(BlobIndex, IdOrder)> {
    try_scan_block_ids_checked(raw).ok().flatten() // ok-deliberate: advisory, see doc
}

/// Scan a decompressed PrimitiveBlock for its tag key set, or `None`.
///
/// Same collapse as [`scan_block_ids_checked`]; [`try_scan_block_tags`] keeps
/// malformed bytes as an `Err`. Never a truncated key set.
#[cfg(test)]
pub(crate) fn scan_block_tags(raw: &[u8]) -> Option<TagIndex> {
    try_scan_block_tags(raw).ok().flatten() // ok-deliberate: advisory, see doc
}

/// Scan IDs and tags in one walk, preserving malformed-block errors for
/// index-generating callers. A valid unsupported shape still has no index.
pub(crate) fn scan_block_ids_and_tags(
    raw: &[u8],
) -> crate::Result<(Option<BlobIndex>, Option<TagIndex>)> {
    let (index, tags) = try_scan_block_ids_and_tags(raw)?;
    Ok((index.map(|(index, _sorted)| index), tags))
}

/// Spatial bounding box in decimicrodegrees (10⁻⁷ degrees).
///
/// Stored in the v2 indexdata format for node blobs. Enables spatial blob
/// filtering: the pipeline can skip decompression of node blobs whose bbox
/// does not intersect the extraction region.
///
/// # Coverage
///
/// A box read from indexdata, or computed for it, claims to contain either
/// the stored coordinates of every node record in its blob (v2, v3) or those
/// of its visible records only (v4). A deleted record (`visible` false) has
/// no location: libosmium reads none for it and writes its undefined location,
/// and extract never places one inside a region. Its stored coordinates are
/// therefore left out of a claim wherever that narrows it, so one deleted
/// record at the undefined location (214.7 degrees on both axes) does not
/// widen its blob's box over nearly every region. Both coverages contain
/// every visible record, so a spatial filter treats them alike; they differ
/// only in what `check --index` verifies and in the version byte written.
/// A box built with [`BlobBbox::new`] has the all-records coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobBbox {
    pub(crate) min_lat: i32,
    pub(crate) max_lat: i32,
    pub(crate) min_lon: i32,
    pub(crate) max_lon: i32,
    /// The box claims to contain the visible records only (v4).
    pub(crate) visible_only: bool,
}

impl BlobBbox {
    /// Create a new bounding box from decimicrodegree coordinates.
    pub fn new(min_lat: i32, max_lat: i32, min_lon: i32, max_lon: i32) -> Self {
        Self {
            min_lat,
            max_lat,
            min_lon,
            max_lon,
            visible_only: false,
        }
    }

    /// The southern edge, in units of 10^-7 degrees.
    #[must_use]
    pub const fn min_lat(&self) -> i32 {
        self.min_lat
    }

    /// The northern edge, in units of 10^-7 degrees.
    #[must_use]
    pub const fn max_lat(&self) -> i32 {
        self.max_lat
    }

    /// The western edge, in units of 10^-7 degrees.
    #[must_use]
    pub const fn min_lon(&self) -> i32 {
        self.min_lon
    }

    /// The eastern edge, in units of 10^-7 degrees.
    #[must_use]
    pub const fn max_lon(&self) -> i32 {
        self.max_lon
    }

    /// Whether the box is only about nodes that are not deleted. If not, it
    /// is about every node of its blob. Two boxes with the same edges are
    /// equal only if this is the same too.
    #[must_use]
    pub const fn visible_only(&self) -> bool {
        self.visible_only
    }

    /// This box as a claim covering the visible records only.
    pub(crate) const fn of_visible_records(self) -> Self {
        Self {
            visible_only: true,
            ..self
        }
    }

    /// The smallest box containing this one and the point (`lat`, `lon`),
    /// or just the point for `None`. The coverage is all records: a caller
    /// folding coordinates decides coverage when it makes the claim.
    pub(crate) fn fold(this: Option<Self>, lat: i32, lon: i32) -> Self {
        match this {
            None => Self::new(lat, lat, lon, lon),
            Some(b) => Self::new(
                b.min_lat.min(lat),
                b.max_lat.max(lat),
                b.min_lon.min(lon),
                b.max_lon.max(lon),
            ),
        }
    }

    /// The smallest box containing both, visible-only when either is: a
    /// box over parts one of which leaves deleted records out still contains
    /// every visible record, and need not contain every record.
    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            min_lat: self.min_lat.min(other.min_lat),
            max_lat: self.max_lat.max(other.max_lat),
            min_lon: self.min_lon.min(other.min_lon),
            max_lon: self.max_lon.max(other.max_lon),
            visible_only: self.visible_only || other.visible_only,
        }
    }

    /// Returns `true` if `inner` is fully contained within this bbox.
    pub fn contains(&self, inner: &BlobBbox) -> bool {
        self.min_lat <= inner.min_lat
            && self.max_lat >= inner.max_lat
            && self.min_lon <= inner.min_lon
            && self.max_lon >= inner.max_lon
    }

    /// Returns `true` if this bbox intersects `other` (AABB intersection test).
    pub fn intersects(&self, other: &BlobBbox) -> bool {
        self.min_lat <= other.max_lat
            && self.max_lat >= other.min_lat
            && self.min_lon <= other.max_lon
            && self.max_lon >= other.min_lon
    }
}

/// Blob-level index: element type, ID range, element count, and optional spatial bbox.
///
/// Produced by [`try_scan_block_claims`] and its siblings from decompressed PrimitiveBlock bytes,
/// or deserialized from BlobHeader `indexdata`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlobIndex {
    pub kind: ElementKind,
    pub min_id: i64,
    pub max_id: i64,
    pub count: u64,
    /// Spatial bbox for node blobs (decimicrodegrees). `None` for way/relation
    /// blobs and for v1 indexdata.
    pub bbox: Option<BlobBbox>,
}

/// The coordinates of one set of node records, as a box: none, a box in the
/// `i32` decimicrodegree range, or a coordinate outside it, which no box can
/// contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Extent {
    Empty,
    Bounded(BlobBbox),
    Unbounded,
}

/// The two extents of a node blob's records that a bbox claim is judged
/// against, and from which a writer computes one ([`Self::claim`]):
/// `visible` over every record not marked deleted, `all` over every record.
/// A writer that cannot tell (a malformed visibility field) counts the record
/// as visible, which only widens `visible`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ObservedBoxes {
    pub visible: Extent,
    pub all: Extent,
}

impl ObservedBoxes {
    /// The claim a writer computing it from these extents stores: the
    /// all-records box (v3) when it is also the visible box, or when no
    /// record is visible (any box holds for an empty visible set, and the
    /// all-records one, an osmium-written blob of deleted records at the
    /// undefined location, misses every region); otherwise the
    /// visible-records box (v4); no box when the one it would claim is
    /// unbounded. So a blob without a deleted record outside its visible box
    /// gets exactly the box and the version it always got.
    pub(crate) fn claim(&self) -> Option<BlobBbox> {
        match (self.visible, self.all) {
            (Extent::Empty, Extent::Bounded(all)) => Some(all),
            (Extent::Bounded(visible), Extent::Bounded(all)) if visible == all => Some(all),
            (Extent::Bounded(visible), _) => Some(visible.of_visible_records()),
            _ => None,
        }
    }
}

/// The two extents of a node blob a writer assembles from parts, records or
/// boxes, before choosing its claim ([`Self::claim`]).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NodeExtents {
    visible: Option<BlobBbox>,
    deleted: Option<BlobBbox>,
    /// A visible-records claim was added, whose deleted records are not in
    /// either extent, so the claim cannot be all-records.
    visible_claim: bool,
}

impl NodeExtents {
    /// Add the box of some records, all visible or all deleted.
    pub(crate) fn add(&mut self, b: BlobBbox, deleted: bool) {
        let extent = if deleted {
            &mut self.deleted
        } else {
            &mut self.visible
        };
        *extent = Some(extent.map_or(b, |e| e.union(b)));
    }

    /// Add another writer's claim over some records. Its box contains their
    /// visible records, and every record unless visible-only, so counting it
    /// as visible only widens: the claim stays sound, though it is the one a
    /// scan writes only when that part holds no deleted record. A
    /// visible-only claim leaves deleted records out of both extents, so the
    /// whole claim stays visible-only.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn add_claim(&mut self, claim: BlobBbox) {
        self.visible_claim |= claim.visible_only;
        self.add(
            BlobBbox::new(claim.min_lat, claim.max_lat, claim.min_lon, claim.max_lon),
            false,
        );
    }

    /// The claim [`ObservedBoxes::claim`] chooses from these extents,
    /// visible-only after a visible-only claim was added.
    pub(crate) fn claim(&self) -> Option<BlobBbox> {
        let all = match (self.visible, self.deleted) {
            (Some(v), Some(d)) => Some(v.union(d)),
            (v, d) => v.or(d),
        };
        let extent = |b: Option<BlobBbox>| b.map_or(Extent::Empty, Extent::Bounded);
        let claim = ObservedBoxes {
            visible: extent(self.visible),
            all: extent(all),
        }
        .claim();
        if self.visible_claim {
            claim.map(BlobBbox::of_visible_records)
        } else {
            claim
        }
    }
}

/// What a stored bbox claim amounts to against the blob's payload: the one
/// rule `check --index` reports on and the `sort` / `cat --dedupe` merge
/// engine keeps or replaces indexdata by.
///
/// A bbox claims to contain the blob's exact coordinates, `offset +
/// granularity * raw` nanodegrees, which is what the scan's outward-rounded
/// box contains: every record's for an all-records claim (v2, v3), the
/// visible records' for a visible-records one (v4), which an empty visible
/// set satisfies whatever the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) enum BboxClaim {
    /// The stored index carries no bbox: no spatial claim (every v1 index,
    /// and v2 and v3 spelling absence).
    Absent,
    /// The payload holds no nodes, so there is no box to compare. A stored
    /// bbox exists only on an index claiming nodes, so its kind claim is
    /// already false, and that is the finding.
    NotNodes,
    /// The stored box contains the scanned one.
    Holds,
    /// The stored box, `claimed`, does not contain the scanned one,
    /// `observed`.
    TooSmall {
        claimed: BlobBbox,
        observed: BlobBbox,
    },
    /// A node coordinate lies outside the `i32` decimicrodegree range, so no
    /// box can contain it and the stored one, `claimed`, is false.
    OutOfRange { claimed: BlobBbox },
}

impl BlobIndex {
    /// Compare this stored index's bbox claim with the scan of its payload:
    /// `scanned`, the scan's index, and `observed`, the extents the same
    /// walk saw (`try_scan_block_claims`, `scan_index_claims`). The claim's
    /// coverage picks the extent it must contain.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn bbox_claim(&self, scanned: &BlobIndex, observed: &ObservedBoxes) -> BboxClaim {
        let Some(claimed) = self.bbox else {
            return BboxClaim::Absent;
        };
        if scanned.kind != ElementKind::Node {
            return BboxClaim::NotNodes;
        }
        let extent = if claimed.visible_only {
            observed.visible
        } else {
            observed.all
        };
        match extent {
            Extent::Empty => BboxClaim::Holds,
            Extent::Bounded(observed) if claimed.contains(&observed) => BboxClaim::Holds,
            Extent::Bounded(observed) => BboxClaim::TooSmall { claimed, observed },
            Extent::Unbounded => BboxClaim::OutOfRange { claimed },
        }
    }
}

/// Indexdata wire format version.
const INDEX_VERSION_V1: u8 = 0x01;
/// v2: adds the spatial bbox, with all-zero meaning "no bbox".
const INDEX_VERSION_V2: u8 = 0x02;
/// Current version. Same 42-byte layout as v2; the only change is how an
/// absent bbox is spelled - see [`BBOX_ABSENT`].
const INDEX_VERSION: u8 = 0x03;
/// v3 with a node bbox covering the visible records only (see
/// [`BlobBbox`]'s coverage). A new version rather than a reinterpretation of
/// v3, because a v3 box claims every record, and a reader that knows only
/// that claim would trust the narrower box with a deleted record's position.
const INDEX_VERSION_VISIBLE: u8 = 0x04;

/// The bbox an index writes when it has none: an inverted (empty) box.
///
/// v2 spelled "no bbox" as four zero words, a sentinel drawn from the value
/// space it was describing - `(0, 0, 0, 0)` is also the exact, legal bbox of a
/// single-node blob at Null Island, and v2 cannot tell the two apart. The
/// consequence was small but real and one-directional: such a blob read back
/// with `bbox: None` and lost spatial filtering, and the encoding had no way to
/// say what was true.
///
/// v3 picks a value the field genuinely cannot take. A bbox is well-formed only
/// when `min <= max` on both axes, so `min = i32::MAX`, `max = i32::MIN` is
/// unconstructible as a real box - it describes the empty set - and every real
/// box, `(0, 0, 0, 0)` included, is now distinguishable from absence.
///
/// v2 files keep their original reading (all-zero means absent), because that
/// is what their writer meant; only v3 files get the exact one.
const BBOX_ABSENT: [i32; 4] = [i32::MAX, i32::MIN, i32::MAX, i32::MIN];

/// v1 serialized size: 1 version + 1 type + 8 min_id + 8 max_id + 8 count = 26 bytes.
pub(crate) const INDEX_SIZE_V1: usize = 26;

/// v2/v3 serialized size: v1 fields + 4×i32 bbox = 42 bytes.
pub const INDEX_SIZE: usize = 42;

/// The serialized size a version byte declares, or `None` for a version this
/// crate does not read.
///
/// The single table both [`classify_wire_indexdata`] and
/// [`BlobIndex::deserialize`] consult, so a new version cannot be readable by
/// one and length-unchecked by the other.
const fn version_size(version: u8) -> Option<usize> {
    match version {
        INDEX_VERSION_V1 => Some(INDEX_SIZE_V1),
        INDEX_VERSION_V2 | INDEX_VERSION | INDEX_VERSION_VISIBLE => Some(INDEX_SIZE),
        _ => None,
    }
}

/// What a non-empty `BlobHeader.indexdata` field (field 2) amounts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireIndexdata {
    /// The field, stored in the fixed-size carrier every reader passes to
    /// [`BlobIndex::deserialize`]. A 26-byte field is zero-padded.
    Carrier([u8; INDEX_SIZE]),
    /// A length that is neither 26 nor 42.
    UnrecognisedLength(usize),
    /// A recognised length whose version byte declares the other one: a
    /// 26-byte field claiming v2/v3, or a 42-byte field claiming v1.
    VersionLengthMismatch,
}

/// Classify the raw bytes of a non-empty indexdata field.
///
/// # Why the carrier needs this
///
/// Readers hold indexdata in a `[u8; INDEX_SIZE]`, so a 26-byte field arrives
/// zero-padded and its original length is gone. `deserialize` must then read
/// the version byte to know the layout - and a 26-byte field whose version
/// byte says v3 would read four zero padding words as the bbox `(0, 0, 0, 0)`,
/// which under v3 is a real box at Null Island (absence is [`BBOX_ABSENT`]).
/// A spatial filter would then skip the blob for every region away from
/// (0, 0): a wrong answer manufactured by the padding.
///
/// Refusing every known version whose declared size differs from the field's
/// length makes the carrier lossless: for any carrier that holds a known
/// version, the original length is the one that version declares, so
/// deserialising the padded bytes reads exactly what the field said. A
/// version this crate does not know passes into the carrier unchanged and is
/// refused by `deserialize`, which is where unknown versions have always been
/// rejected.
pub(crate) fn classify_wire_indexdata(bytes: &[u8]) -> WireIndexdata {
    let len = bytes.len();
    if len != INDEX_SIZE_V1 && len != INDEX_SIZE {
        return WireIndexdata::UnrecognisedLength(len);
    }
    if let Some(declared) = bytes.first().copied().and_then(version_size)
        && declared != len
    {
        return WireIndexdata::VersionLengthMismatch;
    }
    let mut carrier = [0u8; INDEX_SIZE];
    carrier[..len].copy_from_slice(bytes);
    WireIndexdata::Carrier(carrier)
}

impl BlobIndex {
    /// Serialize to the 42-byte v3 indexdata format, or v4 for a bbox
    /// covering the visible records only.
    ///
    /// Node blobs include their spatial bbox. Way/relation blobs, and node
    /// blobs whose coordinates could not be scanned, write [`BBOX_ABSENT`].
    pub fn serialize(&self) -> [u8; INDEX_SIZE] {
        let mut buf = [0u8; INDEX_SIZE];
        buf[0] = if self.bbox.is_some_and(|b| b.visible_only) {
            INDEX_VERSION_VISIBLE
        } else {
            INDEX_VERSION
        };
        buf[1] = self.kind.ordinal();
        buf[2..10].copy_from_slice(&self.min_id.to_le_bytes());
        buf[10..18].copy_from_slice(&self.max_id.to_le_bytes());
        buf[18..26].copy_from_slice(&self.count.to_le_bytes());
        // Always write all four bbox words. Absence is the explicit
        // `BBOX_ABSENT` inverted box, never a run of zeros that a real box at
        // (0, 0) would also produce.
        let bbox = self.bbox.map_or(BBOX_ABSENT, |b| {
            [b.min_lat, b.max_lat, b.min_lon, b.max_lon]
        });
        buf[26..30].copy_from_slice(&bbox[0].to_le_bytes());
        buf[30..34].copy_from_slice(&bbox[1].to_le_bytes());
        buf[34..38].copy_from_slice(&bbox[2].to_le_bytes());
        buf[38..42].copy_from_slice(&bbox[3].to_le_bytes());
        buf
    }

    /// The indexdata of a blob as every reader takes it: [`parse`](Self::parse)
    /// and then admission.
    ///
    /// `None` also for a record that parses but that no framed blob can be true
    /// to, as for an inverted ID range. Elements were counted for the blob or
    /// they were not, so a reader has nothing to believe in such a claim:
    ///
    /// - it claims no element: no index describes a blob without any, and a run
    ///   that copied or skipped the blob would report no number that it did not
    ///   verify;
    /// - it claims one element with two IDs;
    /// - it claims more elements than a decompressed blob may have bytes
    ///   ([`MAX_BLOB_MESSAGE_SIZE`](crate::MAX_BLOB_MESSAGE_SIZE)), where every
    ///   element takes some. The bound is generous on purpose: it catches what
    ///   cannot be, not what is unlikely.
    ///
    /// `check --index` reads the record all the same
    /// ([`IndexField`](crate::read::frame::IndexField)), to say what is wrong
    /// with it. The verifier (`crates/verify`) has the same rule in its own
    /// decoder.
    pub fn deserialize(data: &[u8]) -> Option<Self> {
        Self::parse(data).filter(Self::is_possible)
    }

    /// Whether nothing in the record itself rules out that a framed blob is true
    /// to it; see [`deserialize`](Self::deserialize). That none is can still be.
    pub(crate) fn is_possible(&self) -> bool {
        match self.count {
            0 => false,
            1 => self.min_id == self.max_id,
            count => count <= crate::read::blob_wire::MAX_BLOB_MESSAGE_SIZE,
        }
    }

    /// Parse indexdata bytes. Accepts v1 (26 bytes), v2, v3 and v4 (42 bytes).
    ///
    /// `data` is either a field of exactly the length its version declares, or
    /// the 42-byte reader carrier built by [`classify_wire_indexdata`]. The
    /// second form is a carrier convention, not a raw-field rule: a 42-byte
    /// slice holding a v1 index is accepted here because that is what a padded
    /// 26-byte field looks like, and the classifier is the place a genuine
    /// 42-byte v1 *field* is refused.
    ///
    /// Returns `None` for an unrecognised version, a length that fits neither
    /// form, an unknown element kind, or an inverted ID range (`min_id >
    /// max_id`). An inverted range cannot describe any set of elements, and
    /// every range-based skip would act on it in the skipping direction.
    ///
    /// It does not judge `count`, which [`deserialize`](Self::deserialize) does.
    /// An ID range of either sign is valid for every kind (ADR-0028).
    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let version = *data.first()?;
        let declared = version_size(version)?;
        if data.len() != declared && data.len() != INDEX_SIZE {
            return None;
        }
        let kind = ElementKind::from_ordinal(data[1])?;
        let min_id = i64::from_le_bytes(le_at(data, 2)?);
        let max_id = i64::from_le_bytes(le_at(data, 10)?);
        let count = u64::from_le_bytes(le_at(data, 18)?);
        if min_id > max_id {
            return None;
        }

        // v2/v3: parse the spatial bbox for node blobs. Keyed on the declared
        // size, never on the slice length: a carrier holding a v1 index is 42
        // bytes long and its last 16 are padding.
        let bbox = if declared == INDEX_SIZE && kind == ElementKind::Node {
            let min_lat = i32::from_le_bytes(le_at(data, 26)?);
            let max_lat = i32::from_le_bytes(le_at(data, 30)?);
            let min_lon = i32::from_le_bytes(le_at(data, 34)?);
            let max_lon = i32::from_le_bytes(le_at(data, 38)?);
            let words = [min_lat, max_lat, min_lon, max_lon];
            // v3 spells absence as the inverted box; v2 spelled it with zeros,
            // so v2 files keep that reading - and keep the ambiguity their
            // writer baked in. Any inverted box is absence under both versions,
            // since no well-formed bbox can be inverted.
            let absent = (version == INDEX_VERSION_V2 && words == [0, 0, 0, 0])
                || min_lat > max_lat
                || min_lon > max_lon;
            if absent {
                None
            } else {
                Some(BlobBbox {
                    min_lat,
                    max_lat,
                    min_lon,
                    max_lon,
                    visible_only: version == INDEX_VERSION_VISIBLE,
                })
            }
        } else {
            None
        };

        Some(BlobIndex {
            kind,
            min_id,
            max_id,
            count,
            bbox,
        })
    }
}

/// `total` and the `count` that one more blob claims. `what` names the blobs
/// that are added up, such as "copied blobs".
///
/// A sum of claims that a run reports is checked: one that does not fit is
/// refused, never wrapped or cut off. An admitted claim is bounded
/// ([`BlobIndex::deserialize`]), so that takes tens of terabytes of small blobs
/// with false claims, and no fixture reaches it. The sum says nothing of which blob
/// lies, so the caller names the input, where all the claims are of one, and no
/// blob. A claim is never added to a counted number. An estimate that only
/// sizes or schedules work, or a diagnostic counter, saturates instead.
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "inspect"
))]
pub(crate) fn add_claimed(total: u64, count: u64, what: &str) -> crate::Result<u64> {
    total.checked_add(count).ok_or_else(|| {
        crate::Error::invalid_data(format!(
            "by their indexdata, the {what} hold more elements together than 64 bits can count"
        ))
    })
}

// ---------------------------------------------------------------------------
// Blob-type filter
// ---------------------------------------------------------------------------

/// Filter for skipping blobs by element type during pipelined reads.
///
/// When a `BlobFilter` is set on an [`ElementReader`](crate::ElementReader),
/// the pipeline skips decompressing blobs its header rules out: readable
/// indexdata can reject a blob on its element kind or, for node blobs, its
/// spatial bounds, and readable tagdata can reject one on its tag keys,
/// independently. A blob with neither passes through, so a kind or bbox
/// filter over a file without indexdata decodes every blob.
///
/// # Example
/// ```no_run
/// use pbfhogg::{ElementReader, BlobFilter};
///
/// let reader = ElementReader::from_path("data.osm.pbf")?;
/// let reader = reader.with_blob_filter(BlobFilter::only_ways());
/// // On a file with indexdata, only way blobs are decompressed; node and
/// // relation blobs are skipped.
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct BlobFilter {
    pub(crate) want_nodes: bool,
    pub(crate) want_ways: bool,
    pub(crate) want_relations: bool,
    /// Optional spatial bbox for node blob filtering. When set, node blobs
    /// whose bbox does not intersect this bbox are skipped.
    pub(crate) node_bbox: Option<BlobBbox>,
    /// Required tag keys for blob-level filtering. Blobs whose tag index
    /// contains none of these keys are skipped. `None` = no tag key filter.
    pub(crate) required_tag_keys: Option<Box<[Box<[u8]>]>>,
    /// Required tag key prefixes for blob-level filtering. Blobs whose tag
    /// index contains no key starting with any prefix are skipped.
    pub(crate) required_tag_prefixes: Option<Box<[Box<[u8]>]>>,
    /// Required non-empty tag key substrings for blob-level filtering.
    /// Blobs whose tag index contains no key containing any substring are
    /// skipped.
    pub(crate) required_tag_substrings: Option<Box<[Box<[u8]>]>>,
}

impl BlobFilter {
    /// Create a filter that accepts only the specified element types.
    pub fn new(want_nodes: bool, want_ways: bool, want_relations: bool) -> Self {
        Self {
            want_nodes,
            want_ways,
            want_relations,
            node_bbox: None,
            required_tag_keys: None,
            required_tag_prefixes: None,
            required_tag_substrings: None,
        }
    }

    /// Filter that accepts only node blobs.
    pub fn only_nodes() -> Self {
        Self::new(true, false, false)
    }

    /// Filter that accepts only way blobs.
    pub fn only_ways() -> Self {
        Self::new(false, true, false)
    }

    /// Filter that accepts only relation blobs.
    pub fn only_relations() -> Self {
        Self::new(false, false, true)
    }

    /// Add a spatial bbox filter for node blobs. Node blobs whose coordinate
    /// bbox does not intersect the given bbox are skipped (no decompression).
    ///
    /// The spatial filter uses node bounds from v2, v3 or v4 indexdata.
    /// Blobs without spatial bounds pass the spatial check.
    ///
    /// A stored box contains the coordinates of a blob's visible node
    /// records; it may, but need not, contain those of its deleted records
    /// (`visible` false), which have no location. A blob is admitted on its
    /// box, and everything in it rides along, so whether a deleted record
    /// whose stored coordinates lie inside `bbox` is read depends on the box
    /// its blob was indexed with.
    ///
    /// The kind and bbox are the blob's own indexdata claims and are not
    /// checked: a blob whose bbox understates its nodes, or that is
    /// mislabelled as nodes, is skipped with everything in it. See
    /// `reference/indexdata-trust.md` in the repository; `check --index`
    /// verifies a file's claims.
    pub fn with_node_bbox(mut self, bbox: BlobBbox) -> Self {
        self.node_bbox = Some(bbox);
        self
    }

    /// Returns true if the filter accepts blobs of the given element kind.
    pub(crate) fn wants(&self, kind: ElementKind) -> bool {
        match kind {
            ElementKind::Node => self.want_nodes,
            ElementKind::Way => self.want_ways,
            ElementKind::Relation => self.want_relations,
        }
    }

    /// Returns true if any part of this filter prunes through indexdata (a
    /// kind is unwanted, or a node bbox is set). A tag-key-only filter prunes
    /// through tagdata alone, so missing indexdata costs it nothing; the
    /// "filter cannot skip unindexed blobs" notes key off this.
    pub(crate) fn uses_index(&self) -> bool {
        !(self.want_nodes && self.want_ways && self.want_relations) || self.node_bbox.is_some()
    }

    /// Returns true if the filter accepts the blob described by `index`.
    ///
    /// Checks element type first, then spatial intersection for node blobs
    /// when a `node_bbox` is set and the index has spatial data.
    pub(crate) fn wants_index(&self, index: &BlobIndex) -> bool {
        if !self.wants(index.kind) {
            return false;
        }
        // Spatial check for node blobs only
        if let Some(ref filter_bbox) = self.node_bbox
            && index.kind == ElementKind::Node
            && let Some(ref blob_bbox) = index.bbox
        {
            return filter_bbox.intersects(blob_bbox);
        }
        true
    }

    /// Add required tag keys for blob-level tag filtering.
    ///
    /// Blobs whose tag index contains none of these keys are skipped.
    /// Only effective on files with tag index data (BlobHeader field 4).
    /// Blobs without tag data always pass through (conservative).
    pub fn with_required_tag_keys(mut self, keys: Vec<String>) -> Self {
        self.required_tag_keys = Some(
            keys.into_iter()
                .map(|s| s.into_bytes().into_boxed_slice())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        self
    }

    /// Add required tag key prefixes for blob-level tag filtering.
    ///
    /// Blobs whose tag index contains no key starting with any of these
    /// prefixes are skipped (e.g. `addr:` matches `addr:city`, `addr:street`).
    pub fn with_required_tag_prefixes(mut self, prefixes: Vec<String>) -> Self {
        self.required_tag_prefixes = Some(
            prefixes
                .into_iter()
                .map(|s| s.into_bytes().into_boxed_slice())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        self
    }

    /// Add required tag key substrings for blob-level tag filtering.
    ///
    /// Blobs whose tag index contains no key containing any of these
    /// substrings are skipped. An empty substring passes every blob (see
    /// [`Self::wants_tag_index`]); callers do not pass one.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn with_required_tag_substrings(mut self, substrings: Vec<String>) -> Self {
        self.required_tag_substrings = Some(
            substrings
                .into_iter()
                .map(|s| s.into_bytes().into_boxed_slice())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        self
    }

    /// Whether this filter can reject a blob from its header at all: a kind
    /// is unwanted, a node bbox is set, or a tag clause is configured with no
    /// empty key, prefix or substring (an empty one passes every blob under
    /// the union rule of [`Self::wants_tag_index`]). A filter that cannot
    /// reject keeps every frame, and the pipelined reader streams it.
    pub(crate) fn can_reject(&self) -> bool {
        let empty = |list: &Option<Box<[Box<[u8]>]>>| {
            list.as_ref()
                .is_some_and(|list| list.iter().any(|entry| entry.is_empty()))
        };
        let tags_can_reject = self.has_tag_filter()
            && !empty(&self.required_tag_keys)
            && !empty(&self.required_tag_prefixes)
            && !empty(&self.required_tag_substrings);
        self.uses_index() || tags_can_reject
    }

    /// Returns true if a tag-based blob filter is configured.
    pub(crate) fn has_tag_filter(&self) -> bool {
        self.required_tag_keys.is_some()
            || self.required_tag_prefixes.is_some()
            || self.required_tag_substrings.is_some()
    }

    /// Returns true if the blob's tag index contains any required key or prefix.
    ///
    /// Returns true (conservative) if no tag filter is set. When both keys and
    /// prefixes are configured, the blob passes if ANY key OR ANY prefix matches
    /// (union semantics - each expression contributes either a key or prefix).
    ///
    /// A required empty key or empty prefix always passes: tagdata is never
    /// used to prove a blob lacks the empty key. pbfhogg 0.5.0 and earlier
    /// dropped an explicit empty tag key from the tagdata they wrote, and raw
    /// copies (plain `cat`, add-locations-to-ways node passthrough) carry such
    /// tagdata into newer files, so on those files a key set without `""`
    /// says nothing about it. `check --index` still compares the stored set
    /// exactly and reports the omission; `cat --reindex` repairs it.
    pub(crate) fn wants_tag_index(&self, tag_index: &TagIndex) -> bool {
        if let Some(ref keys) = self.required_tag_keys
            && (keys.iter().any(|k| k.is_empty()) || tag_index.has_any_key(keys))
        {
            return true;
        }
        if let Some(ref prefixes) = self.required_tag_prefixes
            && (prefixes.iter().any(|p| p.is_empty()) || tag_index.has_any_prefix(prefixes))
        {
            return true;
        }
        if let Some(ref substrings) = self.required_tag_substrings
            && (substrings.iter().any(|s| s.is_empty()) || tag_index.has_any_substring(substrings))
        {
            return true;
        }
        // If no filter was configured, pass through (conservative)
        !self.has_tag_filter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_scanner_error_keeps_the_scanner_failure() {
        let error = match scan_block_ids_and_tags(&[0x80]) {
            Err(error) => error,
            Ok(_) => panic!("malformed block should fail scanning"),
        };

        assert!(
            matches!(error.kind(), crate::error::ErrorKind::WireFormat { .. }),
            "a malformed block must surface the wire-format failure, got {:?}",
            error.kind()
        );
    }

    #[test]
    fn roundtrip_v2_way_no_bbox() {
        let index = BlobIndex {
            kind: ElementKind::Way,
            min_id: 100,
            max_id: 9999,
            count: 42,
            bbox: None,
        };
        let bytes = index.serialize();
        assert_eq!(bytes.len(), INDEX_SIZE);
        assert_eq!(bytes[0], INDEX_VERSION);
        let recovered = BlobIndex::deserialize(&bytes).expect("deserialize should succeed");
        assert_eq!(recovered.kind, ElementKind::Way);
        assert_eq!(recovered.min_id, 100);
        assert_eq!(recovered.max_id, 9999);
        assert_eq!(recovered.count, 42);
        assert!(recovered.bbox.is_none());
    }

    /// A part's visible-only claim keeps the assembled claim visible-only,
    /// even where the assembled extents would make an all-records one.
    #[test]
    fn an_added_visible_only_claim_stays_visible_only() {
        let mut extents = NodeExtents::default();
        extents.add_claim(BlobBbox::new(10, 10, 10, 10).of_visible_records());
        assert_eq!(
            extents.claim(),
            Some(BlobBbox::new(10, 10, 10, 10).of_visible_records())
        );
        let mut extents = NodeExtents::default();
        extents.add_claim(BlobBbox::new(10, 10, 10, 10));
        extents.add(BlobBbox::new(30, 30, 30, 30), true);
        assert_eq!(
            extents.claim(),
            Some(BlobBbox::new(10, 10, 10, 10).of_visible_records())
        );
        extents.add(BlobBbox::new(0, 40, 0, 40), false);
        assert_eq!(extents.claim(), Some(BlobBbox::new(0, 40, 0, 40)));
    }

    /// A visible-records box is written as v4 and read back with its
    /// coverage; the same words with the all-records coverage stay v3.
    #[test]
    fn a_visible_records_bbox_round_trips_as_v4() {
        let b = BlobBbox::new(1, 2, 3, 4);
        for (bbox, version) in [(b, 3), (b.of_visible_records(), 4)] {
            let index = BlobIndex {
                kind: ElementKind::Node,
                min_id: 1,
                max_id: 2,
                count: 2,
                bbox: Some(bbox),
            };
            let bytes = index.serialize();
            assert_eq!(bytes[0], version);
            assert_eq!(BlobIndex::deserialize(&bytes), Some(index));
            assert!(matches!(
                classify_wire_indexdata(&bytes),
                WireIndexdata::Carrier(_)
            ));
        }
    }

    #[test]
    fn roundtrip_v2_node_with_bbox() {
        let index = BlobIndex {
            kind: ElementKind::Node,
            min_id: 1,
            max_id: 8000,
            count: 8000,
            bbox: Some(BlobBbox::new(
                510_000_000,
                520_000_000,
                -1_000_000,
                10_000_000,
            )),
        };
        let bytes = index.serialize();
        let recovered = BlobIndex::deserialize(&bytes).expect("deserialize should succeed");
        assert_eq!(recovered.kind, ElementKind::Node);
        assert_eq!(recovered.min_id, 1);
        assert_eq!(recovered.max_id, 8000);
        assert_eq!(recovered.count, 8000);
        let bbox = recovered.bbox.expect("should have bbox");
        assert_eq!(bbox.min_lat, 510_000_000);
        assert_eq!(bbox.max_lat, 520_000_000);
        assert_eq!(bbox.min_lon, -1_000_000);
        assert_eq!(bbox.max_lon, 10_000_000);
    }

    #[test]
    fn v1_backward_compat() {
        // Simulate v1 data: 26 bytes with version 0x01
        let v1_index = BlobIndex {
            kind: ElementKind::Node,
            min_id: 1,
            max_id: 100,
            count: 100,
            bbox: None,
        };
        let mut v1_bytes = [0u8; INDEX_SIZE_V1];
        v1_bytes[0] = INDEX_VERSION_V1;
        v1_bytes[1] = 0; // Node
        v1_bytes[2..10].copy_from_slice(&v1_index.min_id.to_le_bytes());
        v1_bytes[10..18].copy_from_slice(&v1_index.max_id.to_le_bytes());
        v1_bytes[18..26].copy_from_slice(&v1_index.count.to_le_bytes());

        let recovered = BlobIndex::deserialize(&v1_bytes).expect("v1 should deserialize");
        assert_eq!(recovered.kind, ElementKind::Node);
        assert_eq!(recovered.min_id, 1);
        assert_eq!(recovered.max_id, 100);
        assert_eq!(recovered.count, 100);
        assert!(recovered.bbox.is_none(), "v1 data should have no bbox");
    }

    /// The bug v3 exists to fix: a genuine single-node blob at exactly
    /// (0, 0) has the exact bbox `(0, 0, 0, 0)`, which v2 wrote as four zero
    /// words and read back as "no bbox" - silently dropping spatial filtering
    /// for that blob, with no way for the encoding to say what was true.
    #[test]
    fn a_real_bbox_at_null_island_survives_the_roundtrip() {
        let index = BlobIndex {
            kind: ElementKind::Node,
            min_id: 1,
            max_id: 1,
            count: 1,
            bbox: Some(BlobBbox::new(0, 0, 0, 0)),
        };
        let bytes = index.serialize();
        let recovered = BlobIndex::deserialize(&bytes).expect("deserialize should succeed");
        let bbox = recovered
            .bbox
            .expect("a real (0,0,0,0) bbox must not read back as absence");
        assert_eq!(
            (bbox.min_lat, bbox.max_lat, bbox.min_lon, bbox.max_lon),
            (0, 0, 0, 0)
        );

        // Paired counterpart, so this is not satisfied by "always report a
        // bbox": a genuinely absent bbox must still read back as absent, and
        // must NOT be spelled with zeros any more.
        let none = BlobIndex {
            bbox: None,
            ..index
        };
        let none_bytes = none.serialize();
        assert_ne!(
            &none_bytes[26..42],
            &[0u8; 16],
            "v3 must not spell absence with the zero bytes that a real \
             (0,0,0,0) box also produces"
        );
        assert!(
            BlobIndex::deserialize(&none_bytes)
                .expect("deserialize should succeed")
                .bbox
                .is_none()
        );
    }

    /// v2 files keep the reading their writer intended. Decoding an old file
    /// under the new rules would change what existing indexed PBFs mean.
    #[test]
    fn v2_still_reads_all_zero_as_absence() {
        let mut bytes = BlobIndex {
            kind: ElementKind::Node,
            min_id: 1,
            max_id: 1,
            count: 1,
            bbox: Some(BlobBbox::new(0, 0, 0, 0)),
        }
        .serialize();
        bytes[0] = INDEX_VERSION_V2;
        bytes[26..42].fill(0);
        assert!(
            BlobIndex::deserialize(&bytes)
                .expect("v2 must still deserialize")
                .bbox
                .is_none(),
            "a v2 index's all-zero bbox means absence, as its writer meant"
        );

        // Counterpart: a v2 index with a real box still reads it.
        let mut bytes = BlobIndex {
            kind: ElementKind::Node,
            min_id: 1,
            max_id: 1,
            count: 1,
            bbox: Some(BlobBbox::new(10, 20, 30, 40)),
        }
        .serialize();
        bytes[0] = INDEX_VERSION_V2;
        let bbox = BlobIndex::deserialize(&bytes)
            .expect("v2 must still deserialize")
            .bbox
            .expect("a v2 index with a real box still carries it");
        assert_eq!(bbox.min_lat, 10);
        assert_eq!(bbox.max_lon, 40);
    }

    #[test]
    fn deserialize_rejects_bad_version() {
        let mut bytes = BlobIndex {
            kind: ElementKind::Node,
            min_id: 0,
            max_id: 0,
            count: 0,
            bbox: None,
        }
        .serialize();
        bytes[0] = 0xFF;
        assert!(BlobIndex::deserialize(&bytes).is_none());
    }

    #[test]
    fn deserialize_rejects_short_data() {
        assert!(BlobIndex::deserialize(&[0x02, 0x00]).is_none());
    }

    #[test]
    fn deserialize_rejects_bad_type() {
        let mut bytes = BlobIndex {
            kind: ElementKind::Node,
            min_id: 0,
            max_id: 0,
            count: 0,
            bbox: None,
        }
        .serialize();
        bytes[1] = 5; // invalid element type
        assert!(BlobIndex::deserialize(&bytes).is_none());
    }

    fn node_index_bytes(version: u8, len: usize) -> Vec<u8> {
        let mut f = vec![0u8; len];
        f[0] = version;
        f[1] = 0; // node
        f[2..10].copy_from_slice(&1i64.to_le_bytes());
        f[10..18].copy_from_slice(&5i64.to_le_bytes());
        f[18..26].copy_from_slice(&5u64.to_le_bytes());
        f
    }

    /// The length a version byte declares is binding. A 26-byte v3
    /// slice would otherwise read past its end (or, in the padded carrier,
    /// read zeros) as the real Null Island bbox `(0, 0, 0, 0)`.
    #[test]
    fn deserialize_rejects_a_length_its_version_does_not_declare() {
        assert!(BlobIndex::deserialize(&node_index_bytes(INDEX_VERSION, INDEX_SIZE_V1)).is_none());
        assert!(
            BlobIndex::deserialize(&node_index_bytes(INDEX_VERSION_V2, INDEX_SIZE_V1)).is_none()
        );
        assert!(BlobIndex::deserialize(&node_index_bytes(INDEX_VERSION_V1, 30)).is_none());
        // Counterparts: each version at its own length reads.
        assert!(
            BlobIndex::deserialize(&node_index_bytes(INDEX_VERSION_V1, INDEX_SIZE_V1)).is_some()
        );
        assert!(BlobIndex::deserialize(&node_index_bytes(INDEX_VERSION, INDEX_SIZE)).is_some());
        // And the v1 carrier (a 26-byte field padded to 42) reads with no bbox.
        let carrier = BlobIndex::deserialize(&node_index_bytes(INDEX_VERSION_V1, INDEX_SIZE))
            .expect("the padded v1 carrier is accepted");
        assert!(carrier.bbox.is_none());
    }

    #[test]
    fn classifier_refuses_a_version_length_mismatch() {
        for version in [INDEX_VERSION_V2, INDEX_VERSION] {
            assert_eq!(
                classify_wire_indexdata(&node_index_bytes(version, INDEX_SIZE_V1)),
                WireIndexdata::VersionLengthMismatch
            );
        }
        assert_eq!(
            classify_wire_indexdata(&node_index_bytes(INDEX_VERSION_V1, INDEX_SIZE)),
            WireIndexdata::VersionLengthMismatch
        );
        assert_eq!(
            classify_wire_indexdata(&[0x03; 30]),
            WireIndexdata::UnrecognisedLength(30)
        );
        // A v1 field is padded into the carrier, and the padding stays inert.
        let WireIndexdata::Carrier(c) =
            classify_wire_indexdata(&node_index_bytes(INDEX_VERSION_V1, INDEX_SIZE_V1))
        else {
            panic!("an honest v1 field must be accepted");
        };
        assert_eq!(BlobIndex::deserialize(&c).expect("v1 carrier").count, 5);
        // An unknown version passes into the carrier; deserialize refuses it.
        let WireIndexdata::Carrier(c) = classify_wire_indexdata(&[0xAB; INDEX_SIZE_V1]) else {
            panic!("unknown versions are deserialize's to reject");
        };
        assert!(BlobIndex::deserialize(&c).is_none());
    }

    /// A record that rules itself out parses and is not admitted, and the bounds
    /// of what is.
    #[test]
    fn deserialize_admits_no_record_that_rules_itself_out() {
        let most = crate::MAX_BLOB_MESSAGE_SIZE;
        for (ids, count, admitted) in [
            ((1, 5), 0, false),
            ((0, 0), 0, false),
            ((1, 5), 1, false),
            ((i64::MIN, i64::MAX), 1, false),
            ((5, 5), 1, true),
            // Two versions of one node.
            ((5, 5), 2, true),
            ((1, 5), 2, true),
            // Several versions again: more elements than IDs.
            ((1, 5), most, true),
            ((1, 5), most + 1, false),
            ((1, 5), u64::MAX, false),
        ] {
            let index = BlobIndex {
                kind: ElementKind::Way,
                min_id: ids.0,
                max_id: ids.1,
                count,
                bbox: None,
            };
            let bytes = index.serialize();
            assert_eq!(BlobIndex::parse(&bytes), Some(index));
            assert_eq!(
                BlobIndex::deserialize(&bytes),
                admitted.then_some(index),
                "{ids:?} {count}"
            );
        }
    }

    /// Claims that do not fit together are refused, not wrapped or cut off.
    #[cfg(any(
        feature = "changes",
        feature = "subset",
        feature = "transform",
        feature = "inspect"
    ))]
    #[test]
    fn a_sum_of_claims_has_to_fit() {
        let most = add_claimed(u64::MAX - 1, 1, "blobs").expect("fits");
        assert_eq!(most, u64::MAX);
        crate::test_support::assert_err_kind!(
            add_claimed(u64::MAX, 1, "copied blobs"),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("the copied blobs hold"),
        );
    }

    /// An inverted ID range describes no set of elements, and every
    /// range-based skip would act on it in the skipping direction.
    #[test]
    fn deserialize_rejects_an_inverted_id_range() {
        let mut bytes = node_index_bytes(INDEX_VERSION, INDEX_SIZE);
        bytes[2..10].copy_from_slice(&9i64.to_le_bytes());
        bytes[10..18].copy_from_slice(&3i64.to_le_bytes());
        assert!(BlobIndex::deserialize(&bytes).is_none());
        // A single-ID range is fine.
        bytes[10..18].copy_from_slice(&9i64.to_le_bytes());
        assert!(BlobIndex::deserialize(&bytes).is_some());
    }

    #[test]
    fn roundtrip_negative_ids() {
        let index = BlobIndex {
            kind: ElementKind::Node,
            min_id: -100,
            max_id: -1,
            count: 100,
            bbox: None,
        };
        let bytes = index.serialize();
        let recovered = BlobIndex::deserialize(&bytes).expect("deserialize should succeed");
        assert_eq!(recovered.min_id, -100);
        assert_eq!(recovered.max_id, -1);
    }

    #[test]
    fn bbox_intersects() {
        let a = BlobBbox::new(0, 100, 0, 100);
        let b = BlobBbox::new(50, 150, 50, 150);
        assert!(a.intersects(&b), "overlapping boxes should intersect");

        let c = BlobBbox::new(200, 300, 200, 300);
        assert!(
            !a.intersects(&c),
            "non-overlapping boxes should not intersect"
        );

        // Edge-touching
        let d = BlobBbox::new(100, 200, 100, 200);
        assert!(a.intersects(&d), "edge-touching boxes should intersect");
    }

    #[test]
    fn bbox_intersects_negative_coords() {
        let a = BlobBbox::new(-900_000_000, -800_000_000, -1_800_000_000, -1_700_000_000);
        let b = BlobBbox::new(-850_000_000, -750_000_000, -1_750_000_000, -1_650_000_000);
        assert!(a.intersects(&b));

        let c = BlobBbox::new(100_000_000, 200_000_000, 100_000_000, 200_000_000);
        assert!(!a.intersects(&c));
    }

    #[test]
    fn wants_index_spatial_filter() {
        let filter = BlobFilter::new(true, true, true).with_node_bbox(BlobBbox::new(
            500_000_000,
            520_000_000,
            100_000_000,
            120_000_000,
        ));

        // Node blob inside filter bbox → accepted
        let inside = BlobIndex {
            kind: ElementKind::Node,
            min_id: 1,
            max_id: 100,
            count: 100,
            bbox: Some(BlobBbox::new(
                510_000_000,
                515_000_000,
                110_000_000,
                115_000_000,
            )),
        };
        assert!(filter.wants_index(&inside));

        // Node blob outside filter bbox → rejected
        let outside = BlobIndex {
            kind: ElementKind::Node,
            min_id: 200,
            max_id: 300,
            count: 100,
            bbox: Some(BlobBbox::new(
                -100_000_000,
                -50_000_000,
                -100_000_000,
                -50_000_000,
            )),
        };
        assert!(!filter.wants_index(&outside));

        // Node blob without bbox (v1 data) → accepted (conservative)
        let no_bbox = BlobIndex {
            kind: ElementKind::Node,
            min_id: 400,
            max_id: 500,
            count: 100,
            bbox: None,
        };
        assert!(filter.wants_index(&no_bbox));

        // Way blob → always accepted (no spatial filtering)
        let way = BlobIndex {
            kind: ElementKind::Way,
            min_id: 1,
            max_id: 100,
            count: 100,
            bbox: None,
        };
        assert!(filter.wants_index(&way));
    }
}
