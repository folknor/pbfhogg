//! Block builder for constructing PBF `PrimitiveBlock` messages.
//!
//! Accumulates OSM elements (nodes, ways, relations) and serializes them into
//! protobuf `PrimitiveBlock` bytes suitable for [`PbfWriter`](crate::writer::PbfWriter).
//!
//! Handles string table construction, delta encoding, dense node packing,
//! and per-block element caps. The default cap matches the PBF interop
//! convention used by osmium.
//! Callers that choose a different cap also provide a bound on pre-allocation
//! through [`BlockBuilder::with_element_cap_prealloc`].

use crate::DenseColumns;
use crate::ElementKind;
use crate::PrimitiveBlock;
use crate::blob_meta::BlobIndex;
use crate::error::Result;

/// Encoded block bytes plus the metadata needed to frame them into a blob.
///
/// The worker-to-consumer vehicle: rayon workers build these, the writer
/// thread frames them. `way_members` carries the optional `BlobHeader`
/// field-5 (`pbfhogg.WayMembers-v1`) payload; every current producer sets it
/// to `None` (a later landing populates it for enriched output).
pub(crate) struct OwnedBlock {
    /// Serialized `PrimitiveBlock` bytes.
    pub bytes: Vec<u8>,
    /// Pre-computed blob index (element type, ID range, count).
    pub index: BlobIndex,
    /// Optional pre-serialized tagdata (`BlobHeader` field 4 tag key index).
    pub tagdata: Option<Vec<u8>>,
    /// Optional full field-5 way-member payload (preamble included).
    pub way_members: Option<Vec<u8>>,
}

/// An encoded block lent from its [`BlockBuilder`]'s buffers: what
/// [`BlockBuilder::lend_encoded`] hands its caller, for the duration of that
/// call.
pub(crate) struct EncodedBlock<'a> {
    /// Serialized `PrimitiveBlock` bytes.
    pub bytes: &'a [u8],
    /// Pre-computed blob index (element type, ID range, count).
    pub index: BlobIndex,
    /// Optional pre-serialized tagdata (`BlobHeader` field 4 tag key index).
    pub tagdata: Option<&'a [u8]>,
}

use crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY;
use protohoggr::{encode_bytes_field, encode_varint, zigzag_encode_32};

use super::encode::{
    KeySet, WayRefs, collect_checked_keys, encode_relation, encode_relation_prefix,
    encode_relation_raw_bytes, encode_way, encode_way_raw_bytes,
    encode_way_raw_bytes_with_locations, encode_way_with_locations, len_field_size, push_delta,
    write_len_prefix,
};
use super::string_table::StringTable;

// Preserve the public builder import path for downstream callers.
pub use crate::write::header_builder::HeaderBuilder;

/// Default per-block element cap used by [`BlockBuilder::new`]; owned by
/// `crate::tunables`, re-exported here so the public path is unchanged.
pub use crate::tunables::DEFAULT_ELEMENT_CAP;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// The type of elements in the current block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BlockType {
    DenseNodes,
    Ways,
    Relations,
}

/// Complete metadata for an element. For individually absent source fields,
/// use [`PartialMetadata`] and the `add_*_partial` methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata<'a> {
    /// Element version (starts at 1, incremented on each edit).
    pub version: i32,
    /// Timestamp in seconds since the Unix epoch.
    pub timestamp: i64,
    /// Changeset ID.
    pub changeset: i64,
    /// User ID.
    pub uid: i32,
    /// User name.
    pub user: &'a str,
    /// Whether the element is visible (true) or deleted (false).
    pub visible: bool,
}

/// Metadata whose individual fields may be absent. Unlike [`Metadata`], this
/// representation preserves partial source metadata, including explicit zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PartialMetadata<'a> {
    /// Element version.
    pub version: Option<i32>,
    /// Timestamp in seconds since the Unix epoch.
    pub timestamp: Option<i64>,
    /// Changeset ID.
    pub changeset: Option<i64>,
    /// User ID.
    pub uid: Option<i32>,
    /// User name, including an explicitly empty name.
    pub user: Option<&'a str>,
    /// Visibility when explicitly specified.
    pub visible: Option<bool>,
}

impl<'a> PartialMetadata<'a> {
    /// The complete [`Metadata`] when all five of version, timestamp,
    /// changeset, uid and user are present. Absent visibility is visible,
    /// the PBF default, so it does not make the metadata partial.
    pub fn complete(&self) -> Option<Metadata<'a>> {
        Some(Metadata {
            version: self.version?,
            timestamp: self.timestamp?,
            changeset: self.changeset?,
            uid: self.uid?,
            user: self.user?,
            visible: self.visible.unwrap_or(true),
        })
    }

    /// The complete metadata a node may be written dense with: complete
    /// and with a version of at least 1. A DenseInfo slot with version 0
    /// claims only its non-zero fields (`DenseNodeInfo::claims`), so a
    /// version-0 node with an explicit uid 0, changeset 0 or empty user
    /// would lose those claims in a dense slot; it is written plain.
    /// Absent visibility still goes dense as visible, the PBF default.
    fn dense_route(&self) -> Option<Metadata<'a>> {
        self.complete().filter(|m| m.version >= 1)
    }

    /// How [`BlockBuilder::add_node_partial`] writes a node with this
    /// metadata; see [`partial_columns`] for the partial rule.
    fn route(&self) -> NodeRoute<Metadata<'a>> {
        if *self == Self::default() {
            return NodeRoute::NoMeta;
        }
        if let Some(full) = self.dense_route() {
            return NodeRoute::Complete(full);
        }
        partial_columns(
            self.version,
            self.timestamp,
            self.changeset,
            self.uid,
            self.user.map(|u| !u.is_empty()),
            self.visible,
        )
        .map_or(NodeRoute::Plain, NodeRoute::Partial)
    }
}

/// Where a node with possibly partial metadata goes.
enum NodeRoute<M> {
    /// No field at all: dense, without `DenseInfo`.
    NoMeta,
    /// Complete with a version of at least 1: dense with every column, as
    /// it always was.
    Complete(M),
    /// Dense with exactly these columns is claim-equivalent to the plain
    /// node, so the run may go either way (`dense_run_is_smaller`).
    Partial(DenseColumns),
    /// Only a plain `Node` keeps what the node claims.
    Plain,
}

/// The `DenseInfo` columns a node with partial metadata may be written dense
/// with, exactly its present fields, or `None` when a dense slot would read
/// back a different claim than the plain `Info` (`MetaClaims::from_info`
/// against `DenseNodeInfo::claims`). `user` is `Some(non-empty)` when a user
/// is present.
///
/// - Version 1 or more: a dense slot claims every present column as
///   decoded, so the fields agree, but it claims `visible` true when the
///   column is absent, where the plain `Info` claims nothing; and it claims a
///   changeset of -1 as 0, where the plain `Info` reads it absent. So
///   `visible` must be present and the changeset other than -1. (Complete
///   metadata keeps its older route, absent `visible` written true; see
///   DEVIATIONS.md.)
/// - Otherwise (no version, 0 or negative): a dense slot claims a field only
///   by a value no padding slot holds, so every present field must hold one:
///   a timestamp non-zero (the readers scale it exactly, so only 0 reads
///   as padding; one whose scaling overflows reads as the same refused claim
///   in either encoding), a positive changeset and uid, a non-empty user,
///   `visible` false.
fn partial_columns(
    version: Option<i32>,
    timestamp: Option<i64>,
    changeset: Option<i64>,
    uid: Option<i32>,
    user: Option<bool>,
    visible: Option<bool>,
) -> Option<DenseColumns> {
    let ok = if version.is_some_and(|v| v >= 1) {
        visible.is_some() && changeset != Some(-1)
    } else {
        timestamp.is_none_or(|t| t != 0)
            && changeset.is_none_or(|c| c > 0)
            && uid.is_none_or(|u| u > 0)
            && user.is_none_or(|nonempty| nonempty)
            && visible.is_none_or(|v| !v)
    };
    ok.then(|| {
        DenseColumns::from_presence([
            version.is_some(),
            timestamp.is_some(),
            changeset.is_some(),
            uid.is_some(),
            user.is_some(),
            visible.is_some(),
        ])
    })
}

/// [`RawMetadata`] whose fields may each be absent, for re-encoding a source
/// plain node's `Info` with its field presence intact. `timestamp` is in
/// seconds, `user_sid` a pre-seeded string table index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawPartialMetadata {
    pub version: Option<i32>,
    pub timestamp: Option<i64>,
    pub changeset: Option<i64>,
    pub uid: Option<i32>,
    pub user_sid: Option<i32>,
    pub visible: Option<bool>,
}

impl RawPartialMetadata {
    /// The complete [`RawMetadata`], under [`PartialMetadata::complete`]'s rule.
    pub(crate) fn complete(&self) -> Option<RawMetadata> {
        Some(RawMetadata {
            version: self.version?,
            timestamp: self.timestamp?,
            changeset: self.changeset?,
            uid: self.uid?,
            user_sid: self.user_sid?,
            visible: self.visible.unwrap_or(true),
            columns: DenseColumns::ALL,
            zero_timestamp_claim: false,
        })
    }

    /// [`PartialMetadata::dense_route`]'s rule for raw metadata.
    fn dense_route(&self) -> Option<RawMetadata> {
        self.complete().filter(|m| m.version >= 1)
    }
}

use crate::elements::{MemberId, MemberType};

/// A relation member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberData<'a> {
    /// The typed member reference (element type + ID).
    pub id: MemberId,
    /// The member's role string.
    pub role: &'a str,
}

/// Metadata with a raw string table index for the user name.
///
/// Used by the raw-index `add_*_raw` methods where user strings are passed
/// through as pre-seeded indices rather than re-interned via [`StringTable::add`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawMetadata {
    pub version: i32,
    pub timestamp: i64,
    pub changeset: i64,
    pub uid: i32,
    pub user_sid: i32,
    pub visible: bool,
    /// The `DenseInfo` columns written for this node: [`DenseColumns::ALL`]
    /// for complete metadata, a source group's partial set when re-encoding
    /// one.
    pub columns: DenseColumns,
    /// The source slot claims a non-zero timestamp that re-encoding rounded
    /// down to 0 ([`DenseMetadata::explicit`]'s timestamp case; the raw
    /// writers never clean, so rounding is the only way they lose a claim).
    pub zero_timestamp_claim: bool,
}

impl RawMetadata {
    /// [`DenseMetadata::writes_plain`] for raw metadata.
    #[inline]
    fn writes_plain(&self) -> bool {
        self.zero_timestamp_claim && self.version < 1
    }

    /// [`DenseMetadata::plain_claim_metadata`] for raw metadata: a user index
    /// other than 0 is a claimed name (the conversion that sets
    /// `zero_timestamp_claim` on a versionless slot writes an index naming
    /// the empty string as 0).
    fn plain_claim_metadata(&self) -> RawPartialMetadata {
        let c = self.columns;
        RawPartialMetadata {
            version: None,
            timestamp: c.timestamp().then_some(self.timestamp),
            changeset: (c.changeset() && self.changeset > 0).then_some(self.changeset),
            uid: (c.uid() && self.uid > 0).then_some(self.uid),
            user_sid: (c.user() && self.user_sid != 0).then_some(self.user_sid),
            visible: (c.visible() && !self.visible).then_some(false),
        }
    }
}

/// Complete [`Metadata`] of a dense source node with the `DenseInfo`
/// columns its group carried, for [`BlockBuilder::add_node_dense`]. Fields
/// outside `columns` are ignored (they read as 0 at the source).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DenseMetadata<'a> {
    pub meta: Metadata<'a>,
    pub columns: DenseColumns,
    /// Columns (among timestamp, changeset, uid and user) whose value is a
    /// claim even where a versionless slot would read it as padding: a
    /// timestamp that re-encoding rounded down from a non-zero claim to 0
    /// under a non-default `date_granularity`, and every kept column of a
    /// versioned source slot whose version `--clean version` dropped (a
    /// versioned slot claims a present 0, uid 0 or empty user; see
    /// `DenseNodeInfo::claims`). Written with a version these values are
    /// claims; written without one, a dense slot holding such a padding value
    /// would lose it, so the node is written plain instead
    /// ([`writes_plain`](Self::writes_plain)). Empty everywhere else, which
    /// is the whole hot-path cost. Never contains `version` or `visible`.
    pub explicit: DenseColumns,
}

impl DenseMetadata<'_> {
    /// Whether the builder writes this node plain, with
    /// [`plain_claim_metadata`](Self::plain_claim_metadata), rather than
    /// dense: the slot is written without a version and an
    /// [`explicit`](Self::explicit) column holds a value a versionless slot
    /// reads as padding.
    #[inline]
    pub(crate) fn writes_plain(&self) -> bool {
        !self.explicit.is_empty() && self.meta.version < 1 && self.loses_explicit_claim()
    }

    #[cold]
    #[inline(never)]
    fn loses_explicit_claim(&self) -> bool {
        let (m, e) = (&self.meta, self.explicit);
        (e.timestamp() && m.timestamp == 0)
            || (e.changeset() && m.changeset <= 0)
            || (e.uid() && m.uid <= 0)
            || (e.user() && m.user.is_empty())
    }

    /// The plain metadata that keeps what this node claims when written
    /// without a version: no version; an [`explicit`](Self::explicit)
    /// column as its value, whatever it is; any other column as
    /// `DenseNodeInfo::claims` reads a versionless slot - a timestamp only
    /// when non-zero, changeset and uid only when positive, a user only when
    /// non-empty - and `visible` only when false.
    pub(crate) fn plain_claim_metadata(&self) -> PartialMetadata<'_> {
        let (m, c, e) = (&self.meta, self.columns, self.explicit);
        PartialMetadata {
            version: None,
            timestamp: (c.timestamp() && (e.timestamp() || m.timestamp != 0))
                .then_some(m.timestamp),
            changeset: (c.changeset() && (e.changeset() || m.changeset > 0)).then_some(m.changeset),
            uid: (c.uid() && (e.uid() || m.uid > 0)).then_some(m.uid),
            user: (c.user() && (e.user() || !m.user.is_empty())).then_some(m.user),
            visible: (c.visible() && !m.visible).then_some(false),
        }
    }
}

/// Map a MemberType to its protobuf enum integer value.
///
/// MemberType enum: NODE=0, WAY=1, RELATION=2.
pub(super) fn member_type_value(mt: MemberType) -> i32 {
    match mt {
        MemberType::Node => 0,
        MemberType::Way => 1,
        MemberType::Relation => 2,
        // Unreachable on the encode path: `BlockBuilder::add_relation` rejects
        // a member whose type has no enum value and poisons the builder, so no
        // `Unknown` ever reaches the encoder. The arm exists only because the
        // enum is non-exhaustive by construction; 0 is never written for one.
        MemberType::Unknown(_) => 0,
    }
}

/// The packed bodies of a single dense run, with deltas accumulated as
/// nodes are added. `count` is independent of the byte lengths and lets the
/// first tagged node pad the omitted tag column for earlier tagless nodes.
#[derive(Clone)]
struct PackedDenseNodes {
    ids: Vec<u8>,
    lats: Vec<u8>,
    lons: Vec<u8>,
    keys_vals: Vec<u8>,
    versions: Vec<u8>,
    timestamps: Vec<u8>,
    changesets: Vec<u8>,
    uids: Vec<u8>,
    user_sids: Vec<u8>,
    visibles: Vec<u8>,
    count: usize,
    last_id: i64,
    last_lat: i64,
    last_lon: i64,
    last_timestamp: i64,
    last_changeset: i64,
    last_uid: i32,
    last_user_sid: i32,
}

struct DenseGroupLengths {
    info: usize,
    dense: usize,
    group: usize,
    total: usize,
}

impl PackedDenseNodes {
    fn with_capacity(prealloc: usize) -> Self {
        Self {
            ids: Vec::with_capacity(prealloc),
            lats: Vec::with_capacity(prealloc),
            lons: Vec::with_capacity(prealloc),
            // Preserve the historical reservation for mixed tag runs.
            keys_vals: Vec::with_capacity(prealloc.saturating_mul(2)),
            versions: Vec::with_capacity(prealloc),
            timestamps: Vec::with_capacity(prealloc),
            changesets: Vec::with_capacity(prealloc),
            uids: Vec::with_capacity(prealloc),
            user_sids: Vec::with_capacity(prealloc),
            visibles: Vec::with_capacity(prealloc),
            count: 0,
            last_id: 0,
            last_lat: 0,
            last_lon: 0,
            last_timestamp: 0,
            last_changeset: 0,
            last_uid: 0,
            last_user_sid: 0,
        }
    }

    #[inline]
    fn push_position(&mut self, id: i64, lat: i32, lon: i32) {
        push_delta(&mut self.ids, id, &mut self.last_id);
        push_delta(&mut self.lats, i64::from(lat), &mut self.last_lat);
        push_delta(&mut self.lons, i64::from(lon), &mut self.last_lon);
        self.count += 1;
    }

    #[inline]
    fn push_tag(&mut self, preceding: usize, key: u32, value: u32) {
        if self.keys_vals.is_empty() {
            self.keys_vals.resize(preceding, 0);
        }
        encode_varint(
            &mut self.keys_vals,
            i64::from(key.cast_signed()).cast_unsigned(),
        );
        encode_varint(
            &mut self.keys_vals,
            i64::from(value.cast_signed()).cast_unsigned(),
        );
    }

    #[inline]
    fn finish_tags(&mut self) {
        if !self.keys_vals.is_empty() {
            self.keys_vals.push(0);
        }
    }

    fn push_metadata(&mut self, meta: &RawMetadata) {
        // Keep the full-metadata add path branch-free. The run's column
        // set controls which packed columns are used when it is sealed.
        encode_varint(&mut self.versions, i64::from(meta.version).cast_unsigned());
        push_delta(
            &mut self.timestamps,
            meta.timestamp,
            &mut self.last_timestamp,
        );
        push_delta(
            &mut self.changesets,
            meta.changeset,
            &mut self.last_changeset,
        );
        encode_varint(
            &mut self.uids,
            u64::from(zigzag_encode_32(meta.uid.wrapping_sub(self.last_uid))),
        );
        self.last_uid = meta.uid;
        encode_varint(
            &mut self.user_sids,
            u64::from(zigzag_encode_32(
                meta.user_sid.wrapping_sub(self.last_user_sid),
            )),
        );
        self.last_user_sid = meta.user_sid;
        self.visibles.push(u8::from(meta.visible));
    }

    fn info_fields(&self, columns: DenseColumns) -> impl Iterator<Item = (u32, &[u8])> {
        [
            (columns.version(), 1, self.versions.as_slice()),
            (columns.timestamp(), 2, self.timestamps.as_slice()),
            (columns.changeset(), 3, self.changesets.as_slice()),
            (columns.uid(), 4, self.uids.as_slice()),
            (columns.user(), 5, self.user_sids.as_slice()),
            (columns.visible(), 6, self.visibles.as_slice()),
        ]
        .into_iter()
        .filter_map(|(present, field, bytes)| present.then_some((field, bytes)))
    }

    fn tail_fields(&self) -> [(u32, &[u8]); 3] {
        [(8, &self.lats), (9, &self.lons), (10, &self.keys_vals)]
    }

    fn lengths(&self, columns: DenseColumns) -> Result<DenseGroupLengths> {
        let overflow = || crate::error::Error::internal("dense node group length overflows usize");
        let info = nonempty_fields_len(self.info_fields(columns).map(|(_, bytes)| bytes.len()))
            .ok_or_else(overflow)?;
        let dense = nonempty_fields_len(
            [self.ids.len(), info]
                .into_iter()
                .chain(self.tail_fields().map(|(_, bytes)| bytes.len())),
        )
        .ok_or_else(overflow)?;
        let group = len_field_size(dense).ok_or_else(overflow)?;
        let total = len_field_size(group).ok_or_else(overflow)?;
        Ok(DenseGroupLengths {
            info,
            dense,
            group,
            total,
        })
    }

    /// Emit each packed column behind its known length. The same lengths
    /// let an optional run compare its two forms before writing the group.
    /// A width prepass over typed columns slowed the planet cat node phase
    /// by 5-6% on plantasjen at `9ebcfa97`. Here sizing only visits the
    /// packed fields. See reference/performance/write-pipeline.md.
    fn encode_to(
        &self,
        buf: &mut Vec<u8>,
        columns: DenseColumns,
        lengths: &DenseGroupLengths,
    ) -> Result<()> {
        buf.reserve(lengths.total);
        let start = buf.len();
        write_len_prefix(buf, 2, lengths.group);
        write_len_prefix(buf, 2, lengths.dense);
        encode_bytes_field(buf, 1, &self.ids);
        if lengths.info != 0 {
            write_len_prefix(buf, 5, lengths.info);
            for (field, bytes) in self.info_fields(columns) {
                encode_bytes_field(buf, field, bytes);
            }
        }
        for (field, bytes) in self.tail_fields() {
            encode_bytes_field(buf, field, bytes);
        }
        if buf.len() - start != lengths.total {
            return Err(crate::error::Error::internal(
                "dense node group lengths do not match packed columns",
            ));
        }
        Ok(())
    }

    fn buffers(&mut self) -> [&mut Vec<u8>; 10] {
        [
            &mut self.ids,
            &mut self.lats,
            &mut self.lons,
            &mut self.keys_vals,
            &mut self.versions,
            &mut self.timestamps,
            &mut self.changesets,
            &mut self.uids,
            &mut self.user_sids,
            &mut self.visibles,
        ]
    }

    fn clear(&mut self) {
        for buf in self.buffers() {
            buf.clear();
        }
        self.count = 0;
        self.last_id = 0;
        self.last_lat = 0;
        self.last_lon = 0;
        self.last_timestamp = 0;
        self.last_changeset = 0;
        self.last_uid = 0;
        self.last_user_sid = 0;
    }
}

fn nonempty_fields_len(lengths: impl IntoIterator<Item = usize>) -> Option<usize> {
    lengths
        .into_iter()
        .filter(|&len| len != 0)
        .try_fold(0usize, |sum, len| sum.checked_add(len_field_size(len)?))
}

// ---------------------------------------------------------------------------
// BlockBuilder
// ---------------------------------------------------------------------------

/// Builds `PrimitiveBlock` protobuf messages for PBF output.
///
/// Elements are added one at a time. When the block reaches the cap
/// (default [`DEFAULT_ELEMENT_CAP`]; configurable via
/// [`Self::with_element_cap_prealloc`]),
/// [`should_flush`](Self::should_flush) returns `true` and
/// [`take`](Self::take) should be called to serialize and reset.
///
/// Each block contains only one element type (nodes OR ways OR relations).
/// Adding a different type when the block is non-empty, or adding at the
/// cap, is refused: the element is not encoded and the builder is poisoned,
/// so every later `take` / `take_owned` fails. Check `can_add_*` and flush
/// first.
///
/// Dropping a builder is cleanup only: what it holds, a refusal included,
/// is discarded without an error. A refusal reaches the caller only through
/// finalization, so finalize every builder whose output counts.
///
/// A clone holds the block in progress as it stands, so finalizing it and
/// the original after different additions gives two alternative blocks that
/// share a prefix without encoding the prefix twice (the history
/// `time-filter` uses this for a blob's two possible endings).
#[derive(Clone)]
pub struct BlockBuilder {
    string_table: StringTable,
    block_type: Option<BlockType>,
    count: usize,
    cap: usize,

    // ID range tracking for BlobIndex (avoids scan_block_ids on the write path).
    min_id: i64,
    max_id: i64,

    // Coordinate range tracking for the BlobIndex spatial bbox (node blobs
    // only): the scalars over every node the wire does not mark deleted,
    // `deleted_box` over those it does. The claim is chosen from both by
    // `ObservedBoxes::claim`, the scanner's rule.
    min_lat: i32,
    max_lat: i32,
    min_lon: i32,
    max_lon: i32,
    deleted_box: Option<crate::blob_meta::BlobBbox>,

    // Tag key string table indices (for pre-computed tagdata, avoids scan_block_tags rescan).
    tag_key_indices: KeySet,
    // Scratch buffer for sorting tag key indices during tagdata serialization.
    tag_key_scratch: Vec<u32>,
    // Pre-serialized tagdata from the last encode_block() call.
    last_tagdata: Option<Vec<u8>>,

    dense: PackedDenseNodes,
    /// The pending dense run's `DenseInfo` columns; empty when its nodes
    /// carry no metadata.
    dense_columns: DenseColumns,
    /// The pending dense run holds partial-metadata nodes that could equally
    /// be written plain (`NodeRoute::Partial`): `shadow_plain` holds their
    /// plain `Node` messages, and sealing the run keeps the smaller form
    /// (`dense_run_is_smaller`). Such a run never shares a group with
    /// nodes that must be dense, even with the same columns.
    dense_optional: bool,
    shadow_plain: Vec<u8>,
    // A raw plain-source node's checked tags, staged so its route can be
    // chosen after every index is checked.
    raw_tags_scratch: Vec<(u32, u32)>,

    // Node groups already closed, in insertion order (dense runs sealed by a
    // metadata-presence change or a plain node, and plain groups), and the
    // body of the pending plain node group. At most one of `plain_group` and
    // a mandatory dense run is pending at a time; an optional run
    // (`dense_optional`) may follow a pending plain group, which it can still
    // join when it resolves plain.
    node_groups: Vec<u8>,
    plain_group: Vec<u8>,
    // Serialized way or relation messages and scratch for one element.
    group_buf: Vec<u8>,
    elem_scratch: Vec<u8>,
    packed_scratch: Vec<u8>, // per-field packed content (refs in location path)
    packed_vals_scratch: Vec<u8>, // tag values packed encoding (dual-buffer single-pass)
    packed_lat_scratch: Vec<u8>, // way latitudes or streamed relation member IDs
    packed_lon_scratch: Vec<u8>, // way longitudes or streamed relation member types
    info_scratch: Vec<u8>,   // Info sub-message body

    // The block encode buffer. `take` and `lend_encoded` lend it and keep it
    // for the next block; `take_owned` moves it out, and the next block then
    // reserves `encode_reserve` up front instead of regrowing from empty.
    encode_buf: Vec<u8>,
    // Up-front reservation for the encode buffer after a `take_owned`: the
    // last owned block's length plus slack, never above the retention limit.
    encode_reserve: usize,

    // How the table of the block in progress was seeded from a source block,
    // with that table's length, so a raw string index can be checked against
    // the source slots rather than the grown table. Cleared by every flush
    // (`reset`); apply-changes' raw writers re-seed after a mid-block flush.
    seeded: Option<Seed>,
    // Under `Seed::Subset`, the output slot of each source slot, or
    // `UNSEEDED_SLOT` for one the seed did not take. Stale (and unread) once
    // a flush clears `seeded`; kept for its allocation.
    subset_map: Vec<u32>,
    // Under `Seed::Subset`, a raw element's indices translated to output
    // slots, handed to the identity bodies in place of the source's.
    subset_scratch: SubsetScratch,

    // Sticky poison. Set by an `add_*` method that was handed input it cannot
    // encode without corrupting the output (a way whose ref and location
    // counts disagree, a relation member whose type has no protobuf enum
    // value), or called when `can_add_*` says no (the block holds another
    // kind, or is at its cap). The offending element is not encoded, and
    // `encode_block` refuses to produce a block from that point on, so no
    // such element can reach a file. Deliberately NOT cleared by `reset()`:
    // once a caller has fed the builder something unencodable, every later
    // block from the same builder is suspect, and a writer that keeps going
    // has already lost the element. Later `add_*` calls are not checked
    // against it (that would cost every element a load and a branch): they
    // may still mutate the doomed block's buffers, but nothing is emitted.
    //
    // Dropping a builder is cleanup and checks nothing, poisoned or not.
    // Finalization is where the poison is enforced; abandonment is legal,
    // because a caller abandons its builder on every `?` bail-out, and the
    // builder cannot tell that from a caller that dropped it instead of
    // finalizing. A drop-time assert was tried: compiled into every debug
    // build, it turned bad input (a relation member of an unknown type,
    // poisoning the builder) plus a later unrelated error into a panic that
    // replaced the caller's error, the reason `PbfWriter`'s `Drop` keeps
    // its forgot-to-flush check to the crate's unit tests.
    poison: Option<String>,
}

impl Default for BlockBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockBuilder {
    /// Create a new, empty block builder with the default element cap.
    ///
    /// Equivalent to `BlockBuilder::with_element_cap_prealloc(
    /// DEFAULT_ELEMENT_CAP, DEFAULT_ELEMENT_CAP.get())`.
    pub fn new() -> Self {
        Self::with_element_cap_prealloc(DEFAULT_ELEMENT_CAP, DEFAULT_ELEMENT_CAP.get())
    }

    /// Create a new, empty block builder with a caller-supplied per-block
    /// element cap and a separate ceiling on how much is *pre-allocated*.
    ///
    /// `cap` is a policy: how many elements go in a block before it is flushed.
    /// The pre-allocation is only an optimization - the vectors grow if they
    /// need to - so the two do not have to be the same number, and on an
    /// attacker-shaped input they must not be. `repack --elements-per-blob N`
    /// takes N straight off the command line and hands it to one `BlockBuilder`
    /// per worker plus a central one; at `N = usize::MAX / 2` that was several
    /// unbounded allocations requested by a single integer, before a byte of
    /// input had been read.
    ///
    /// `prealloc_bound` limits the initial reservation for packed node columns.
    /// `repack` derives this budget from the input file size, so a tiny input
    /// with a huge requested cap cannot demand unbounded initial allocations.
    /// Compressed input may contain more elements than bytes; the vectors can
    /// still grow beyond the budget, and `cap` remains the flush threshold.
    ///
    /// A zero cap is unrepresentable (`NonZeroUsize`), so neither this
    /// constructor nor the commands that take a cap from their caller check
    /// for one.
    pub fn with_element_cap_prealloc(cap: std::num::NonZeroUsize, prealloc_bound: usize) -> Self {
        let cap = cap.get();
        let prealloc = cap.min(prealloc_bound.max(1));
        BlockBuilder {
            string_table: StringTable::new(),
            block_type: None,
            count: 0,
            cap,
            min_id: i64::MAX,
            max_id: i64::MIN,
            min_lat: i32::MAX,
            max_lat: i32::MIN,
            min_lon: i32::MAX,
            max_lon: i32::MIN,
            deleted_box: None,

            tag_key_indices: KeySet::default(),
            tag_key_scratch: Vec::new(),
            last_tagdata: None,

            dense: PackedDenseNodes::with_capacity(prealloc),
            dense_columns: DenseColumns::default(),
            dense_optional: false,
            shadow_plain: Vec::new(),
            raw_tags_scratch: Vec::new(),

            node_groups: Vec::new(),
            plain_group: Vec::new(),
            group_buf: Vec::new(),
            elem_scratch: Vec::new(),
            packed_scratch: Vec::new(),
            packed_vals_scratch: Vec::new(),
            packed_lat_scratch: Vec::new(),
            packed_lon_scratch: Vec::new(),
            info_scratch: Vec::new(),

            encode_buf: Vec::new(),
            encode_reserve: 0,

            seeded: None,
            subset_map: Vec::new(),
            subset_scratch: SubsetScratch::default(),
            poison: None,
        }
    }

    /// Returns `true` if the block contains no elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Record an unencodable element and refuse to produce blocks from here on.
    ///
    /// First poison wins: the earliest unencodable element is the one that
    /// explains the failure, and a later one is just a consequence of the
    /// caller not having checked yet.
    fn poison(&mut self, reason: String) {
        if self.poison.is_none() {
            self.poison = Some(reason);
        }
    }

    /// Refuse an element the current block cannot take, because the block
    /// holds another kind or is at its cap.
    ///
    /// The `add_*` methods used to `assert!` here. Every caller is required
    /// to check `can_add_*` first and every caller in this crate does, so
    /// this is a caller bug rather than a data condition - but a library
    /// caller's bug should be an error, not a panic. It poisons rather than
    /// returning a `Result` from `add_*`: the poison is the builder's one
    /// failure model, finalization (`take` / `take_owned`) is its error
    /// boundary, and no block can be emitted after a refusal. Kept out of
    /// line and cold so the per-element guard costs what the assert did.
    #[cold]
    #[inline(never)]
    fn refuse(&mut self, attempted: BlockType, id: i64) {
        let reason = self.refusal(attempted, id);
        self.poison(reason);
    }

    /// [`refuse`](Self::refuse)'s reason, which the raw adds return as an
    /// error instead of poisoning.
    #[cold]
    #[inline(never)]
    fn refusal(&self, attempted: BlockType, id: i64) -> String {
        let what = match attempted {
            BlockType::DenseNodes => "node",
            BlockType::Ways => "way",
            BlockType::Relations => "relation",
        };
        // A block of another kind is reported as that, whether or not it is
        // also full: its fullness is not why this element was refused.
        match self.block_type {
            Some(held) if held != attempted => {
                let held = match held {
                    BlockType::DenseNodes => "nodes",
                    BlockType::Ways => "ways",
                    BlockType::Relations => "relations",
                };
                format!(
                    "{what} {id} added to a block holding {held}; a block holds one \
                     element kind, so take the block before adding another kind"
                )
            }
            _ => format!(
                "{what} {id} added to a full block ({} element cap); take the \
                 block when can_add returns false",
                self.cap
            ),
        }
    }

    /// Track an element ID for BlobIndex min/max range.
    #[inline]
    fn track_id(&mut self, id: i64) {
        if id < self.min_id {
            self.min_id = id;
        }
        if id > self.max_id {
            self.max_id = id;
        }
    }

    /// Track a node's coordinates for the BlobIndex spatial bbox. `deleted`
    /// must be what the bytes written for it say, `visible` false, in
    /// whichever form the node is finally encoded: a node counted deleted
    /// that reads back visible would leave a visible coordinate out of the
    /// claim (the other direction only widens it).
    #[inline]
    fn track_coords(&mut self, decimicro_lat: i32, decimicro_lon: i32, deleted: bool) {
        if deleted {
            self.track_deleted_coords(decimicro_lat, decimicro_lon);
            return;
        }
        if decimicro_lat < self.min_lat {
            self.min_lat = decimicro_lat;
        }
        if decimicro_lat > self.max_lat {
            self.max_lat = decimicro_lat;
        }
        if decimicro_lon < self.min_lon {
            self.min_lon = decimicro_lon;
        }
        if decimicro_lon > self.max_lon {
            self.max_lon = decimicro_lon;
        }
    }

    /// The node block's bbox claim, by the scanner's rule
    /// ([`ObservedBoxes::claim`](crate::blob_meta::ObservedBoxes::claim)), so
    /// that a rescan of the block finds the claim it would write.
    fn bbox_claim(&self) -> Option<crate::blob_meta::BlobBbox> {
        use crate::blob_meta::{BlobBbox, NodeExtents};
        let mut extents = NodeExtents::default();
        if self.min_lat <= self.max_lat {
            let visible = BlobBbox::new(self.min_lat, self.max_lat, self.min_lon, self.max_lon);
            extents.add(visible, false);
        }
        if let Some(deleted) = self.deleted_box {
            extents.add(deleted, true);
        }
        extents.claim()
    }

    #[cold]
    #[inline(never)]
    fn track_deleted_coords(&mut self, decimicro_lat: i32, decimicro_lon: i32) {
        self.deleted_box = Some(crate::blob_meta::BlobBbox::fold(
            self.deleted_box,
            decimicro_lat,
            decimicro_lon,
        ));
    }

    /// Returns `true` if the string table has been pre-seeded from an input block.
    ///
    /// Cleared by every flush, encoding or not. apply-changes' raw writers
    /// use it to tell when the block in progress can take raw string
    /// indices and when it must be flushed and re-seeded first (after a
    /// mid-block flush, or behind diff elements that started a block).
    #[inline]
    pub(crate) fn is_pre_seeded(&self) -> bool {
        self.seeded.is_some()
    }

    /// Whether the block in progress already holds more than the PBF data
    /// payload limit (string content and serialized element groups; dense
    /// node columns, a few bytes per node, are not counted), so it cannot be
    /// framed whatever is added next. O(1). apply-changes asks before adding
    /// an OSC element, so an attempt that is bound to overflow is cut there
    /// instead of growing without bound before framing would refuse it.
    ///
    /// It is a lower bound on the payload, not a fit test: it omits each
    /// string-table entry's tag and length, the group and string-table
    /// wrappers and the dense columns, so `false` does not mean the block
    /// frames. apply-changes relies on its replay for that, not on this.
    #[inline]
    pub(crate) fn content_over_payload_limit(&self) -> bool {
        self.content_len() as u64 > crate::read::blob_wire::MAX_BLOB_MESSAGE_SIZE
    }

    /// The bytes [`content_over_payload_limit`](Self::content_over_payload_limit)
    /// counts.
    #[inline]
    pub(crate) fn content_len(&self) -> usize {
        self.string_table
            .content_len()
            .saturating_add(self.group_buf.len())
            .saturating_add(self.node_groups.len())
            .saturating_add(self.plain_group.len())
    }

    /// Drop the block in progress without encoding it, as a flush resets
    /// the builder; for a caller that will write its elements again in
    /// other blocks. Poison is kept, as by every reset.
    pub(crate) fn abandon_block(&mut self) {
        self.reset();
    }

    /// Intern strings in the order the semantic dense encoder encounters
    /// them, while a caller assembles one packed group. A caller with a
    /// source-SID map can record a key once even if that SID recurs.
    pub(crate) fn intern_packed_node_string(&mut self, value: &str) -> u32 {
        self.string_table.add(value)
    }

    pub(crate) fn track_packed_node_key(&mut self, output_sid: u32) {
        self.tag_key_indices.insert(output_sid);
    }

    /// Stage a fully checked DenseNodes body under default framing. The
    /// caller supplies its fresh index and interns every referenced string
    /// before staging. The ordinary block finalizer writes the dictionary,
    /// tagdata and blob, including the usual overflow cutting path.
    pub(crate) fn stage_packed_dense(&mut self, index: BlobIndex, dense: &[u8]) -> Result<()> {
        let count = usize::try_from(index.count).unwrap_or(usize::MAX);
        if !self.is_empty() || count == 0 || count > self.cap || index.kind != ElementKind::Node {
            return Err(crate::error::Error::internal(
                "cannot stage packed dense nodes",
            ));
        }
        let bbox = index.bbox.ok_or_else(|| {
            crate::error::Error::internal("packed dense nodes have no bounding box")
        })?;
        // The staged box becomes the visible extent, which is the
        // all-records claim when no deleted coordinate is tracked beside it;
        // a visible-records box cannot be staged as one.
        if bbox.visible_only {
            return Err(crate::error::Error::internal(
                "packed dense nodes carry a visible-records bounding box",
            ));
        }
        append_dense_group(&mut self.node_groups, dense)?;
        self.block_type = Some(BlockType::DenseNodes);
        self.count = count;
        (self.min_id, self.max_id) = (index.min_id, index.max_id);
        (self.min_lat, self.max_lat) = (bbox.min_lat, bbox.max_lat);
        (self.min_lon, self.max_lon) = (bbox.min_lon, bbox.max_lon);
        Ok(())
    }

    /// Write a snapshot way or relation with canonical packed target IDs.
    /// Tags, metadata and roles still pass through the ordinary interner.
    pub(crate) fn add_snapshot_packed<'t>(
        &mut self,
        kind: ElementKind,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        metadata: Option<&PartialMetadata<'_>>,
        packed_ids: &[u8],
        relation: Option<(&[MemberData<'_>], &[u8])>,
    ) -> Result<()> {
        let (block_type, field, fits) = match kind {
            ElementKind::Way => (BlockType::Ways, 3, self.can_add_way()),
            ElementKind::Relation => (BlockType::Relations, 4, self.can_add_relation()),
            ElementKind::Node => {
                return Err(crate::error::Error::internal("expected way or relation"));
            }
        };
        if !fits {
            return Err(self.raw_refusal(block_type, id));
        }
        encode_relation_prefix(
            &mut self.string_table,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            metadata,
        );
        if let Some((members, types)) = relation {
            self.packed_scratch.clear();
            for member in members {
                let role = self.string_table.add(member.role);
                protohoggr::encode_varint(&mut self.packed_scratch, u64::from(role));
            }
            encode_bytes_field(&mut self.elem_scratch, 8, &self.packed_scratch);
            encode_bytes_field(&mut self.elem_scratch, 9, packed_ids);
            encode_bytes_field(&mut self.elem_scratch, 10, types);
        } else {
            // Snapshot ways drop embedded locations because the node
            // coordinates they describe need not have survived at the cutoff.
            encode_bytes_field(&mut self.elem_scratch, 8, packed_ids);
        }
        protohoggr::encode_bytes_field_always(&mut self.group_buf, field, &self.elem_scratch);
        self.block_type = Some(block_type);
        self.track_id(id);
        self.count += 1;
        Ok(())
    }

    /// Returns `true` if the block has reached its per-block element cap
    /// (default [`DEFAULT_ELEMENT_CAP`]; configurable via
    /// [`Self::with_element_cap_prealloc`]).
    #[inline]
    pub fn should_flush(&self) -> bool {
        self.count >= self.cap
    }

    /// Returns `true` if a node can be added to the current block.
    ///
    /// The `can_add_*` methods answer kind and capacity only, not whether the
    /// builder has been poisoned. Capacity is the element cap, not bytes: a
    /// block within its cap can still hold more than a PBF blob payload may,
    /// and is then refused when it is framed (`BlobTooLarge`). The `add_*`
    /// guards use these same predicates, so a size rule added here would
    /// also poison every caller that adds by count arithmetic. When one returns `false`, call
    /// [`take`](Self::take) (or flush however the caller flushes) before
    /// adding: an `add_*` the block cannot take is refused rather than
    /// encoded, and the builder is poisoned - the element is lost and every
    /// later `take` / `take_owned` returns an error, so no block is emitted
    /// after the refusal. Subsequent additions may still modify the
    /// builder's internal buffers.
    pub fn can_add_node(&self) -> bool {
        match self.block_type {
            None => true,
            Some(BlockType::DenseNodes) => !self.should_flush(),
            Some(_) => false,
        }
    }

    /// Returns `true` if a way can be added to the current block.
    pub fn can_add_way(&self) -> bool {
        match self.block_type {
            None => true,
            Some(BlockType::Ways) => !self.should_flush(),
            Some(_) => false,
        }
    }

    /// Returns `true` if a relation can be added to the current block.
    pub fn can_add_relation(&self) -> bool {
        match self.block_type {
            None => true,
            Some(BlockType::Relations) => !self.should_flush(),
            Some(_) => false,
        }
    }

    /// Add a node using dense encoding.
    ///
    /// Coordinates are in decimicrodegrees (10⁻⁷ degrees, i.e. 100 nanodegrees),
    /// matching the default PBF granularity of 100.
    pub fn add_node<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        metadata: Option<&Metadata<'_>>,
    ) {
        self.add_node_columns(
            id,
            decimicro_lat,
            decimicro_lon,
            tags,
            metadata,
            DenseColumns::ALL,
        );
    }

    /// Add a dense node read from a dense source, writing exactly the
    /// `DenseInfo` columns its metadata carries
    /// ([`DenseMetadata::columns`]), so a partial-column source group is
    /// re-encoded dense without inventing a column. Nodes with different
    /// column sets never share a group.
    pub(crate) fn add_node_dense<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        metadata: Option<&DenseMetadata<'_>>,
    ) {
        if let Some(m) = metadata
            && m.writes_plain()
        {
            return self.add_node_partial(
                id,
                decimicro_lat,
                decimicro_lon,
                tags,
                Some(&m.plain_claim_metadata()),
            );
        }
        let (meta, columns) = match metadata {
            Some(m) => (Some(&m.meta), m.columns),
            None => (None, DenseColumns::default()),
        };
        self.add_node_columns(id, decimicro_lat, decimicro_lon, tags, meta, columns);
    }

    // Pack varints as nodes arrive so sealing can copy whole columns. On
    // bygg at 254a57ae this saved 2.2-2.3% of the planet cat --clean node
    // phase in cold-cache pairs, with much less CPU time in serialization.
    // See reference/performance/write-pipeline.md.
    fn add_node_columns<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        metadata: Option<&Metadata<'_>>,
        columns: DenseColumns,
    ) {
        if !self.can_add_node() {
            self.refuse(BlockType::DenseNodes, id);
            return;
        }
        self.block_type = Some(BlockType::DenseNodes);
        self.begin_dense_node(if metadata.is_some() {
            columns
        } else {
            DenseColumns::default()
        });

        let preceding = self.dense.count;
        self.dense.push_position(id, decimicro_lat, decimicro_lon);
        // The run writes the visible column exactly when its columns hold it.
        let deleted = metadata.is_some_and(|m| !m.visible) && self.dense_columns.visible();
        self.track_coords(decimicro_lat, decimicro_lon, deleted);

        // Tags: interleaved [key_sid, val_sid, ...] terminated by 0
        for (key, val) in tags {
            let key_idx = self.string_table.add(key);
            self.tag_key_indices.insert(key_idx);
            let val_idx = self.string_table.add(val);
            self.dense.push_tag(preceding, key_idx, val_idx);
        }
        self.dense.finish_tags();

        // Metadata: `begin_dense_node` keeps every dense run homogeneous in
        // metadata presence, so a node without metadata never needs
        // fabricated DenseInfo entries beside nodes that have it.
        if let Some(meta) = metadata {
            self.add_dense_metadata(meta);
        }

        self.track_id(id);
        self.count += 1;
    }

    /// Add a node whose metadata fields may each be absent.
    ///
    /// A node with no metadata, or with all five of version, timestamp,
    /// changeset, uid and user and a version of at least 1 (visibility
    /// defaulting to visible), is written dense, exactly as
    /// [`add_node`](Self::add_node) writes it. A complete node with version 0
    /// is written plain, since a version-0 dense slot does not claim its zero
    /// fields. Any other node carries a partial field set, which a dense
    /// group can hold only as a column set shared by the whole group. Where
    /// a dense slot with exactly the node's columns claims what its plain
    /// `Info` would (`partial_columns`), consecutive nodes with the same
    /// field set form a candidate dense run, also encoded plain, and the run
    /// is written in whichever form is smaller when it closes. Otherwise the
    /// node is written as a plain `Node` message with an `Info` carrying only
    /// the present fields. Consecutive plain nodes share one group, and plain
    /// and dense nodes never share a group, so the block's groups keep
    /// insertion order.
    pub fn add_node_partial<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        metadata: Option<&PartialMetadata<'_>>,
    ) {
        let Some(meta) = metadata else {
            return self.add_node(id, decimicro_lat, decimicro_lon, tags, None);
        };
        match meta.route() {
            NodeRoute::NoMeta => self.add_node(id, decimicro_lat, decimicro_lon, tags, None),
            NodeRoute::Complete(full) => {
                self.add_node(id, decimicro_lat, decimicro_lon, tags, Some(&full));
            }
            NodeRoute::Partial(columns) => {
                self.add_optional_node(id, decimicro_lat, decimicro_lon, tags, meta, columns);
            }
            NodeRoute::Plain => {
                self.add_plain_node(id, decimicro_lat, decimicro_lon, tags, metadata);
            }
        }
    }

    /// Add a node with no metadata as a plain `Node` message with no `Info`,
    /// where [`add_node_partial`](Self::add_node_partial) would write it
    /// dense. Both forms claim exactly the same (no metadata, the same tags
    /// and position); a lone plain node is a few bytes smaller. Only
    /// apply-changes' overflow recovery uses it, to retry a lone node that
    /// overflowed the blob limit dense.
    pub(crate) fn add_node_bare_plain<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
    ) {
        self.add_plain_node(id, decimicro_lat, decimicro_lon, tags, None);
    }

    /// Add a node routed `NodeRoute::Partial` to the optional dense run.
    fn add_optional_node<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        meta: &PartialMetadata<'_>,
        columns: DenseColumns,
    ) {
        if !self.can_add_node() {
            self.refuse(BlockType::DenseNodes, id);
            return;
        }
        self.block_type = Some(BlockType::DenseNodes);
        self.begin_optional_node(columns);
        // One traversal feeds both forms with the same interned indices, in
        // the order the plain path interns them: each key, its value, then
        // the user. An absent user is not interned.
        self.packed_scratch.clear();
        self.packed_vals_scratch.clear();
        for (key, val) in tags {
            let key_idx = self.string_table.add(key);
            let val_idx = self.string_table.add(val);
            self.tag_key_indices.insert(key_idx);
            self.dense.push_tag(self.dense.count, key_idx, val_idx);
            protohoggr::encode_varint(&mut self.packed_scratch, u64::from(key_idx));
            protohoggr::encode_varint(&mut self.packed_vals_scratch, u64::from(val_idx));
        }
        self.dense.finish_tags();
        let raw = RawPartialMetadata {
            version: meta.version,
            timestamp: meta.timestamp,
            changeset: meta.changeset,
            uid: meta.uid,
            // `StringTable::add` keeps indices far below `i32::MAX`.
            user_sid: meta.user.map(|u| self.string_table.add(u).cast_signed()),
            visible: meta.visible,
        };
        self.push_optional_node(id, decimicro_lat, decimicro_lon, &raw);
    }

    /// Start or continue an optional run with `columns`. A mandatory run, or
    /// an optional one with other columns, is sealed first; a pending plain
    /// group is left open.
    #[inline]
    fn begin_optional_node(&mut self, columns: DenseColumns) {
        if self.dense.count != 0 && (!self.dense_optional || columns != self.dense_columns) {
            self.seal_dense_run();
        }
        self.dense_columns = columns;
        self.dense_optional = true;
    }

    /// The common tail of an optional node, whose tags are already in
    /// `dense.keys_vals` and, packed for a plain `Node`, in `packed_scratch`
    /// and `packed_vals_scratch`: its dense slot (absent fields as
    /// placeholders the run's columns leave unwritten) and its plain `Node`
    /// in `shadow_plain`, byte for byte what `add_plain_node` writes.
    fn push_optional_node(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        meta: &RawPartialMetadata,
    ) {
        self.dense.push_position(id, decimicro_lat, decimicro_lon);
        self.dense.push_metadata(&RawMetadata {
            version: meta.version.unwrap_or(0),
            timestamp: meta.timestamp.unwrap_or(0),
            changeset: meta.changeset.unwrap_or(0),
            uid: meta.uid.unwrap_or(0),
            user_sid: meta.user_sid.unwrap_or(0),
            visible: meta.visible.unwrap_or(true),
            columns: self.dense_columns,
            zero_timestamp_claim: false,
        });

        self.elem_scratch.clear();
        protohoggr::encode_tag(&mut self.elem_scratch, 1, protohoggr::WIRE_VARINT);
        protohoggr::encode_varint(&mut self.elem_scratch, protohoggr::zigzag_encode_64(id));
        if !self.packed_scratch.is_empty() {
            encode_bytes_field(&mut self.elem_scratch, 2, &self.packed_scratch);
            encode_bytes_field(&mut self.elem_scratch, 3, &self.packed_vals_scratch);
        }
        super::encode::encode_raw_partial_info(&mut self.info_scratch, meta);
        encode_bytes_field(&mut self.elem_scratch, 4, &self.info_scratch);
        for (field, value) in [(8, decimicro_lat), (9, decimicro_lon)] {
            protohoggr::encode_tag(&mut self.elem_scratch, field, protohoggr::WIRE_VARINT);
            protohoggr::encode_varint(
                &mut self.elem_scratch,
                protohoggr::zigzag_encode_64(i64::from(value)),
            );
        }
        encode_bytes_field(&mut self.shadow_plain, 1, &self.elem_scratch);
        // Both forms the run may seal to write a present `visible` as it is:
        // the plain `Info` field, and the dense column, which
        // `partial_columns` includes exactly when `visible` is present.
        self.track_coords(decimicro_lat, decimicro_lon, meta.visible == Some(false));
        self.track_id(id);
        self.count += 1;
    }

    /// Append a plain `Node` message to the pending plain group.
    fn add_plain_node<'t>(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        metadata: Option<&PartialMetadata<'_>>,
    ) {
        if !self.can_add_node() {
            self.refuse(BlockType::DenseNodes, id);
            return;
        }
        self.block_type = Some(BlockType::DenseNodes);
        self.seal_dense_run();
        self.elem_scratch.clear();
        protohoggr::encode_tag(&mut self.elem_scratch, 1, protohoggr::WIRE_VARINT);
        protohoggr::encode_varint(&mut self.elem_scratch, protohoggr::zigzag_encode_64(id));
        super::encode::encode_tags(
            &mut self.string_table,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.tag_key_indices,
            tags,
        );
        if let Some(meta) = metadata {
            super::encode::EncodeMetadata::encode_info(
                meta,
                &mut self.info_scratch,
                &mut self.string_table,
            );
            encode_bytes_field(&mut self.elem_scratch, 4, &self.info_scratch);
        }
        for (field, value) in [(8, decimicro_lat), (9, decimicro_lon)] {
            protohoggr::encode_tag(&mut self.elem_scratch, field, protohoggr::WIRE_VARINT);
            protohoggr::encode_varint(
                &mut self.elem_scratch,
                protohoggr::zigzag_encode_64(i64::from(value)),
            );
        }
        encode_bytes_field(&mut self.plain_group, 1, &self.elem_scratch);
        let deleted = metadata.is_some_and(|m| m.visible == Some(false));
        self.track_coords(decimicro_lat, decimicro_lon, deleted);
        self.track_id(id);
        self.count += 1;
    }

    fn add_dense_metadata(&mut self, meta: &Metadata<'_>) {
        self.dense.push_metadata(&RawMetadata {
            version: meta.version,
            timestamp: meta.timestamp,
            changeset: meta.changeset,
            uid: meta.uid,
            user_sid: self.string_table.add(meta.user).cast_signed(),
            visible: meta.visible,
            columns: self.dense_columns,
            zero_timestamp_claim: false,
        });
    }

    /// Prepare for one more dense node whose metadata carries `columns`
    /// (empty: no metadata). A pending plain group is closed first, so groups
    /// keep insertion order. A dense run is homogeneous in its `DenseInfo`
    /// column set: a node that differs from the current run seals it into
    /// its own group and starts a new one, so a node without metadata never
    /// gets fabricated zero DenseInfo entries beside nodes that have it (nor
    /// the reverse), and a partial-column node never gains a column. On
    /// uniform input both conditions are one untaken branch.
    #[inline]
    fn begin_dense_node(&mut self, columns: DenseColumns) {
        // An optional run resolves first, since it may still join the
        // pending plain group, which precedes it.
        if self.dense_optional {
            self.seal_dense_run();
        }
        if !self.plain_group.is_empty() {
            self.flush_plain_group();
        }
        if columns != self.dense_columns && self.dense.count != 0 {
            self.seal_dense_run();
        }
        // Set after the seal, which clears the run's state.
        self.dense_columns = columns;
    }

    /// Close the pending plain node group into `node_groups`.
    #[cold]
    fn flush_plain_group(&mut self) {
        encode_bytes_field(&mut self.node_groups, 2, &self.plain_group);
        self.plain_group.clear();
    }

    /// Add a way.
    ///
    /// `refs` are absolute node IDs (the builder handles delta encoding internally).
    pub fn add_way<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        refs: &[i64],
        metadata: Option<&Metadata<'_>>,
    ) {
        self.add_way_refs(id, tags, WayRefs::Ids(refs), metadata);
    }

    /// Add an element while preserving each metadata field's presence.
    pub fn add_way_partial<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        refs: &[i64],
        metadata: Option<&PartialMetadata<'_>>,
    ) {
        self.add_way_refs(id, tags, WayRefs::Ids(refs), metadata);
    }

    /// Add a way with its validated canonical refs and rebuild its strings
    /// and metadata in the destination block's dictionary.
    pub(crate) fn add_way_partial_with_packed_refs<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        refs: &[u8],
        metadata: Option<&PartialMetadata<'_>>,
    ) {
        self.add_way_refs(id, tags, WayRefs::Packed(refs), metadata);
    }

    fn add_way_refs<'t, M: super::encode::EncodeMetadata>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        refs: WayRefs<'_>,
        metadata: Option<&M>,
    ) {
        if !self.can_add_way() {
            self.refuse(BlockType::Ways, id);
            return;
        }
        self.block_type = Some(BlockType::Ways);
        encode_way(
            &mut self.string_table,
            &mut self.group_buf,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            refs,
            metadata,
        );
        self.track_id(id);
        self.count += 1;
    }

    /// Add a way with node locations embedded.
    ///
    /// `refs` are absolute node IDs, `locations` are `(decimicro_lat, decimicro_lon)` pairs.
    /// Both slices must have the same length.
    ///
    /// A length mismatch is not encoded: the encoder zips the two slices, so
    /// the shorter one would silently decide the way's node count and the way
    /// would be written with refs missing. The builder is poisoned instead and
    /// the next [`take`](Self::take) / `take_owned` fails.
    #[allow(clippy::too_many_arguments)]
    pub fn add_way_with_locations<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        refs: &[i64],
        locations: &[(i32, i32)],
        metadata: Option<&Metadata<'_>>,
    ) {
        if refs.len() != locations.len() {
            self.poison(format!(
                "way {id}: {} node ref(s) but {} location(s); encoding it would \
                 silently drop refs",
                refs.len(),
                locations.len(),
            ));
            return;
        }
        if !self.can_add_way() {
            self.refuse(BlockType::Ways, id);
            return;
        }
        self.block_type = Some(BlockType::Ways);
        encode_way_with_locations(
            &mut self.string_table,
            &mut self.group_buf,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.packed_lat_scratch,
            &mut self.packed_lon_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            refs,
            locations,
            metadata,
        );
        self.track_id(id);
        self.count += 1;
    }

    /// Add an element while preserving each metadata field's presence.
    #[allow(clippy::too_many_arguments)]
    pub fn add_way_with_locations_partial<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        refs: &[i64],
        locations: &[(i32, i32)],
        metadata: Option<&PartialMetadata<'_>>,
    ) {
        if refs.len() != locations.len() {
            self.poison(format!(
                "way {id}: {} node ref(s) but {} location(s); encoding it would \
                 silently drop refs",
                refs.len(),
                locations.len(),
            ));
            return;
        }
        if !self.can_add_way() {
            self.refuse(BlockType::Ways, id);
            return;
        }
        self.block_type = Some(BlockType::Ways);
        encode_way_with_locations(
            &mut self.string_table,
            &mut self.group_buf,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.packed_lat_scratch,
            &mut self.packed_lon_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            refs,
            locations,
            metadata,
        );
        self.track_id(id);
        self.count += 1;
    }

    /// Add a relation.
    ///
    /// `members` are absolute member IDs (the builder handles delta encoding internally).
    ///
    /// Every member type must be one of node / way / relation. A
    /// [`MemberType::Unknown`] carries a wire value the `Relation.MemberType`
    /// protobuf enum cannot express, and writing it as anything else produces
    /// a file that is valid PBF and semantically wrong - no downstream check
    /// catches that. Such a member poisons the builder instead, and the next
    /// [`take`](Self::take) / `take_owned` fails.
    ///
    /// [`MemberType::Unknown`]: crate::MemberType::Unknown
    pub fn add_relation<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        members: &[MemberData<'_>],
        metadata: Option<&Metadata<'_>>,
    ) {
        if let Some(raw) = members.iter().find_map(|m| match m.id.member_type() {
            MemberType::Unknown(raw) => Some(raw),
            _ => None,
        }) {
            self.poison(format!(
                "relation {id}: member type {raw} has no Relation.MemberType enum \
                 value; encoding it would rewrite the member as a node",
            ));
            return;
        }
        if !self.can_add_relation() {
            self.refuse(BlockType::Relations, id);
            return;
        }
        self.block_type = Some(BlockType::Relations);
        encode_relation(
            &mut self.string_table,
            &mut self.group_buf,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            members,
            metadata,
        );
        self.track_id(id);
        self.count += 1;
    }

    /// Add an element while preserving each metadata field's presence.
    #[allow(clippy::too_many_arguments)]
    pub fn add_relation_partial<'t>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        members: &[MemberData<'_>],
        metadata: Option<&PartialMetadata<'_>>,
    ) {
        if let Some(raw) = members.iter().find_map(|m| match m.id.member_type() {
            MemberType::Unknown(raw) => Some(raw),
            _ => None,
        }) {
            self.poison(format!(
                "relation {id}: member type {raw} has no Relation.MemberType enum \
                 value; encoding it would rewrite the member as a node",
            ));
            return;
        }
        if !self.can_add_relation() {
            self.refuse(BlockType::Relations, id);
            return;
        }
        self.block_type = Some(BlockType::Relations);
        encode_relation(
            &mut self.string_table,
            &mut self.group_buf,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            members,
            metadata,
        );
        self.track_id(id);
        self.count += 1;
    }

    /// Encode members from a source block into reusable packed columns.
    /// Tags and the user are interned ahead of roles, as in the slice encoder.
    pub(crate) fn add_relation_partial_iter<'t, 'm>(
        &mut self,
        id: i64,
        tags: impl IntoIterator<Item = (&'t str, &'t str)>,
        members: impl IntoIterator<Item = Result<MemberData<'m>>>,
        metadata: Option<&PartialMetadata<'_>>,
    ) -> Result<()> {
        if !self.can_add_relation() {
            return Err(self.raw_refusal(BlockType::Relations, id));
        }
        encode_relation_prefix(
            &mut self.string_table,
            &mut self.elem_scratch,
            &mut self.packed_scratch,
            &mut self.packed_vals_scratch,
            &mut self.info_scratch,
            &mut self.tag_key_indices,
            id,
            tags,
            metadata,
        );
        if let Err(err) = self.pack_relation_members(id, members) {
            self.poison(err.to_string());
            return Err(err);
        }
        for (field, data) in [
            (8, &self.packed_scratch),
            (9, &self.packed_lat_scratch),
            (10, &self.packed_lon_scratch),
        ] {
            encode_bytes_field(&mut self.elem_scratch, field, data);
        }
        protohoggr::encode_bytes_field_always(&mut self.group_buf, 4, &self.elem_scratch);
        self.block_type = Some(BlockType::Relations);
        self.track_id(id);
        self.count += 1;
        Ok(())
    }

    fn pack_relation_members<'m>(
        &mut self,
        id: i64,
        members: impl IntoIterator<Item = Result<MemberData<'m>>>,
    ) -> Result<()> {
        use protohoggr::{encode_varint, zigzag_encode_64};

        self.packed_scratch.clear();
        self.packed_lat_scratch.clear();
        self.packed_lon_scratch.clear();
        let mut last_id = 0;
        let mut unknown = None;
        for member in members {
            let member = member?;
            let kind = member.id.member_type();
            if let MemberType::Unknown(raw) = kind {
                unknown.get_or_insert(raw);
                continue;
            }
            let role = self.string_table.add(member.role).cast_signed();
            encode_varint(&mut self.packed_scratch, i64::from(role).cast_unsigned());
            let member_id = member.id.id();
            // PBF member deltas wrap at the signed boundary.
            encode_varint(
                &mut self.packed_lat_scratch,
                zigzag_encode_64(member_id.wrapping_sub(last_id)),
            );
            last_id = member_id;
            encode_varint(
                &mut self.packed_lon_scratch,
                u64::from(member_type_value(kind).cast_unsigned()),
            );
        }
        if let Some(raw) = unknown {
            return Err(crate::error::Error::invalid_data(format!(
                "relation {id}: member type {raw} has no Relation.MemberType enum \
                 value; encoding it would rewrite the member as a node",
            )));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Raw string indices, copied from a pre-seeded source block (apply-changes)
    // -----------------------------------------------------------------------
    //
    // apply-changes rewrites a base blob the diff touches by copying each
    // surviving element's string indices unresolved: the output table starts
    // as a slot-for-slot copy of the source block's (`pre_seed_string_table`),
    // so source index N names output slot N. The diff's own elements in the
    // same output block intern their strings behind that copy. A source index
    // at or past the source table therefore does not stay out of range in the
    // output: it names one of the diff's strings (a valid file with the wrong
    // tag, role or user), or, past those too, a slot that does not exist (a
    // tag key there would make the tagdata build index past the table).
    // `PrimitiveBlock` construction (`validate_block`) resolves tag indices
    // against the source table, but not role or user indices, and a raw
    // source need not be a constructed block; the builder's boundary is its
    // own: the raw adds check every index they copy against the seeded
    // length and refuse a bad one with an error naming the element. A refusal also poisons the builder (already surfaced: the
    // caller has the error), since the block in progress may hold part of
    // the refused element: no later take can emit it. The raw adds are the
    // only way a raw index enters a block, so the bound holds for every block
    // they build.
    //
    // The comparison is the reader's own rule for each field: tag keys and
    // values as the `u32` construction fits them to, relation roles and
    // `Info` users as the `i32` they narrow to (negative refused, as
    // `RelMember::role` and `Info::user` refuse it), dense users as the
    // running sum of their deltas. Dense and plain nodes arrive with their
    // indices decoded; a way or relation costs one varint pass over its
    // values and roles, a scan of its `Info` for the user, and the key pass
    // the tag key tracking already made.
    //
    // A second seed serves apply-changes' overflow replay
    // (`pre_seed_subset_string_table`): the table takes only the source
    // slots the caller names, interned by content, so an output block need
    // not carry a large string none of its elements uses. Every raw index is
    // then checked against the source table exactly as above (same errors,
    // same poison) and translated once, at the public raw add, to its output
    // slot; the identity bodies below run on the translated indices with the
    // output table as their bound. Slot zero maps to zero, so a plain node's
    // empty key and the empty user keep their meaning.

    /// Pre-seed the string table from an input block for index passthrough.
    ///
    /// After this, raw string indices from `block` can be written with the
    /// `add_*_raw*` methods: the output table holds every source slot at its
    /// source index (duplicates and empty strings included), and the methods
    /// check each index against the source table's length.
    ///
    /// The builder must hold no element: its state is reset here (sticky
    /// poison aside), so a builder left mid-way by a failed earlier task
    /// starts clean. A source table whose slot zero is
    /// missing or not the empty string is refused: an output block's slot
    /// zero is always the empty string (it is the dense end-of-tags marker,
    /// and the diff's elements and default dense metadata use index zero as
    /// the empty user), so a source reference to a nonempty slot zero would
    /// change meaning in the copy.
    pub(crate) fn pre_seed_string_table(&mut self, block: &PrimitiveBlock) -> Result<()> {
        if !self.is_empty() {
            return Err(crate::error::Error::internal(
                "a block builder holding elements was pre-seeded from another block",
            ));
        }
        if block.string_table_entry(0) != Some("") {
            return Err(crate::error::Error::invalid_data(
                "a rewritten block's string table does not begin with the empty string",
            ));
        }
        self.reset();
        self.string_table.pre_seed(block);
        self.seeded = Some(Seed::Identity(block.string_table_len()));
        Ok(())
    }

    /// Pre-seed the string table with only the source slots `used` marks
    /// (`used[i]` for source slot `i`; slots past `used` are not taken),
    /// for raw string indices from `block` written by the `add_*_raw*`
    /// methods, which translate each to its output slot.
    ///
    /// The slots are interned by content in source order, so duplicates
    /// share one output slot and the table is an ordinary one that later
    /// strings join; slot zero maps to slot zero. A raw index past `block`'s
    /// table is refused as under an identity seed; one inside it that `used`
    /// does not mark is an internal error, since the caller collected the
    /// slots from the elements it writes. The same emptiness and slot-zero
    /// rules apply.
    /// The raw adds must be given elements of `block` only: the translation
    /// cannot tell another block's indices apart.
    pub(crate) fn pre_seed_subset_string_table(
        &mut self,
        block: &PrimitiveBlock,
        used: &[bool],
    ) -> Result<()> {
        if !self.is_empty() {
            return Err(crate::error::Error::internal(
                "a block builder holding elements was pre-seeded from another block",
            ));
        }
        if block.string_table_entry(0) != Some("") {
            return Err(crate::error::Error::invalid_data(
                "a rewritten block's string table does not begin with the empty string",
            ));
        }
        self.reset();
        let len = block.string_table_len();
        self.subset_map.clear();
        self.subset_map.resize(len, UNSEEDED_SLOT);
        if let Some(zero) = self.subset_map.first_mut() {
            *zero = 0;
        }
        for (i, slot) in self.subset_map.iter_mut().enumerate().skip(1) {
            if used.get(i) == Some(&true)
                && let Some(s) = block.string_table_entry(i)
            {
                *slot = self.string_table.add(s);
            }
        }
        self.seeded = Some(Seed::Subset(len));
        Ok(())
    }

    /// The bound a raw index is checked against in the identity bodies: the
    /// source table under an identity seed; under a subset seed, whose
    /// indices the public raw adds have already checked and translated, the
    /// output table.
    fn seeded_len(&self) -> Result<usize> {
        match self.seeded {
            Some(Seed::Identity(len)) => Ok(len),
            Some(Seed::Subset(_)) => Ok(self.string_table.len()),
            None => Err(crate::error::Error::internal(
                "a raw string index was added to a block builder that is not pre-seeded",
            )),
        }
    }

    /// The source table length under a subset seed, `None` otherwise: the
    /// public raw adds translate when this is `Some`.
    #[inline]
    fn subset_len(&self) -> Option<usize> {
        match self.seeded {
            Some(Seed::Subset(len)) => Some(len),
            _ => None,
        }
    }

    /// The output slot of checked source slot `sid` under a subset seed.
    fn subset_slot(&self, sid: usize) -> Result<u32> {
        match self.subset_map.get(sid) {
            Some(&slot) if slot != UNSEEDED_SLOT => Ok(slot),
            _ => Err(crate::error::Error::internal(format!(
                "raw string index {sid} names a source slot the subset seed did not take"
            ))),
        }
    }

    /// Check an unsigned raw index (a tag key or value) against the source
    /// table of length `len` and translate it; a bad one poisons.
    fn translate_unsigned(
        &mut self,
        kind: &'static str,
        id: i64,
        field: &'static str,
        sid: u32,
        len: usize,
    ) -> Result<u32> {
        if !index_in(sid, len) {
            let e = bad_unsigned_sid(kind, id, field, sid);
            return Err(self.refuse_raw_index(e));
        }
        self.subset_slot(sid as usize)
    }

    /// Check a signed raw index (a user) against the source table of length
    /// `len` and translate it; a bad one poisons, its error carrying
    /// `context`'s text.
    fn translate_signed(
        &mut self,
        sid: i32,
        len: usize,
        context: impl FnOnce() -> String,
    ) -> Result<i32> {
        if let Err(e) = check_signed_sid(sid, len) {
            let e = e.context(context());
            return Err(self.refuse_raw_index(e));
        }
        // Checked nonnegative and below a table length.
        let slot = self.subset_slot(sid.unsigned_abs() as usize)?;
        Ok(slot.cast_signed())
    }

    /// Translate a raw node's tags into the `subset_scratch.tags` buffer,
    /// handed back for the caller to return once the node is added.
    fn translate_node_tags(
        &mut self,
        id: i64,
        raw_tags: impl Iterator<Item = (u32, u32)>,
        len: usize,
    ) -> Result<Vec<(u32, u32)>> {
        let mut tags = std::mem::take(&mut self.subset_scratch.tags);
        tags.clear();
        for (key, val) in raw_tags {
            let translated = self
                .translate_unsigned("node", id, "tag key", key, len)
                .and_then(|k| {
                    self.translate_unsigned("node", id, "tag value", val, len)
                        .map(|v| (k, v))
                });
            match translated {
                Ok(pair) => tags.push(pair),
                Err(e) => {
                    self.subset_scratch.tags = tags;
                    return Err(e);
                }
            }
        }
        Ok(tags)
    }

    /// Translate a raw way's or relation's keys, values, roles and `Info`
    /// user into `subset_scratch`, checked in the identity bodies' order
    /// (values, roles, user, keys) with their errors.
    #[allow(clippy::too_many_arguments)]
    fn translate_raw_strings(
        &mut self,
        kind: &'static str,
        id: i64,
        keys: &[u8],
        vals: &[u8],
        roles: &[u8],
        info: Option<&[u8]>,
        len: usize,
    ) -> Result<SubsetScratch> {
        use crate::read::wire::{PackedInt32Iter, PackedUint32Iter};
        let mut out = std::mem::take(&mut self.subset_scratch);
        out.keys.clear();
        out.vals.clear();
        out.roles.clear();
        out.info.clear();
        let result = (|| {
            for sid in PackedUint32Iter::new(vals) {
                let slot = self.translate_unsigned(kind, id, "tag value", sid, len)?;
                protohoggr::encode_varint(&mut out.vals, u64::from(slot));
            }
            for (position, sid) in PackedInt32Iter::new(roles).enumerate() {
                let slot = self.translate_signed(sid, len, || {
                    format!("relation {id} member {position}: role string index {sid}")
                })?;
                protohoggr::encode_varint(&mut out.roles, i64::from(slot).cast_unsigned());
            }
            if let Some(info) = info {
                translate_info_user(info, &mut out.info, |sid| {
                    self.translate_signed(sid, len, || raw_sid_context(kind, id, "user name", sid))
                })?;
            }
            for sid in PackedUint32Iter::new(keys) {
                let slot = self.translate_unsigned(kind, id, "tag key", sid, len)?;
                protohoggr::encode_varint(&mut out.keys, u64::from(slot));
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(out),
            Err(e) => {
                self.subset_scratch = out;
                Err(e)
            }
        }
    }

    /// A raw add the current block cannot take (another kind, or full): an
    /// error rather than [`refuse`](Self::refuse)'s poison, since the raw
    /// adds already return one.
    #[cold]
    #[inline(never)]
    fn raw_refusal(&self, attempted: BlockType, id: i64) -> crate::error::Error {
        crate::error::Error::internal(self.refusal(attempted, id))
    }

    /// Refuse a raw add over a bad string index: the error goes back to the
    /// caller, and the builder is poisoned with it, so the block in progress,
    /// which may hold part of the refused element, is never emitted.
    #[cold]
    #[inline(never)]
    fn refuse_raw_index(&mut self, err: crate::error::Error) -> crate::error::Error {
        self.poison(err.to_string());
        err
    }

    /// Add a dense node using pre-seeded string table indices.
    ///
    /// `raw_tags` are `(key_sid, val_sid)` pairs as the reader yields them
    /// (`DenseNode::raw_tags`, cast to `u32`, or a plain `Node`'s
    /// `raw_tags`), from the block the table was pre-seeded from. An index
    /// at or past that block's table, or a user index outside it, is an
    /// error, and poisons the builder.
    ///
    /// A plain node's tag may have key index zero (the empty string), which
    /// a dense node cannot carry: zero ends a dense node's tags. Such a key
    /// is written as the empty string's nonzero slot (`StringTable::add`
    /// never returns zero), which reads back as the same key.
    pub(crate) fn add_node_raw(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        raw_tags: impl Iterator<Item = (u32, u32)>,
        metadata: Option<&RawMetadata>,
    ) -> Result<()> {
        let Some(len) = self.subset_len() else {
            return self.node_raw_body(id, decimicro_lat, decimicro_lon, raw_tags, metadata);
        };
        if !self.can_add_node() {
            return Err(self.raw_refusal(BlockType::DenseNodes, id));
        }
        // The identity body's order: the user, then the tags.
        let meta = match metadata {
            Some(m) => {
                let mut m = *m;
                m.user_sid = self.translate_signed(m.user_sid, len, || {
                    raw_sid_context("node", id, "user name", m.user_sid)
                })?;
                Some(m)
            }
            None => None,
        };
        let tags = self.translate_node_tags(id, raw_tags, len)?;
        let added = self.node_raw_body(
            id,
            decimicro_lat,
            decimicro_lon,
            tags.iter().copied(),
            meta.as_ref(),
        );
        self.subset_scratch.tags = tags;
        added
    }

    /// [`add_node_raw`](Self::add_node_raw) on indices the seed's bound
    /// checks: source indices under an identity seed, translated ones under
    /// a subset seed.
    fn node_raw_body(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        raw_tags: impl Iterator<Item = (u32, u32)>,
        metadata: Option<&RawMetadata>,
    ) -> Result<()> {
        if let Some(m) = metadata
            && m.writes_plain()
        {
            return self.node_raw_partial_body(
                id,
                decimicro_lat,
                decimicro_lon,
                raw_tags,
                Some(&m.plain_claim_metadata()),
            );
        }
        if !self.can_add_node() {
            return Err(self.raw_refusal(BlockType::DenseNodes, id));
        }
        let seeded = self.seeded_len()?;
        if let Some(meta) = metadata
            && let Err(e) = check_signed_sid(meta.user_sid, seeded)
        {
            let e = e.context(raw_sid_context("node", id, "user name", meta.user_sid));
            return Err(self.refuse_raw_index(e));
        }
        self.block_type = Some(BlockType::DenseNodes);
        self.begin_dense_node(metadata.map_or_else(DenseColumns::default, |m| m.columns));

        let preceding = self.dense.count;
        self.dense.push_position(id, decimicro_lat, decimicro_lon);
        let deleted = metadata.is_some_and(|m| !m.visible) && self.dense_columns.visible();
        self.track_coords(decimicro_lat, decimicro_lon, deleted);

        for (key_sid, val_sid) in raw_tags {
            if !index_in(key_sid, seeded) {
                let e = bad_unsigned_sid("node", id, "tag key", key_sid);
                return Err(self.refuse_raw_index(e));
            }
            if !index_in(val_sid, seeded) {
                let e = bad_unsigned_sid("node", id, "tag value", val_sid);
                return Err(self.refuse_raw_index(e));
            }
            let key_sid = if key_sid == 0 {
                self.string_table.add("")
            } else {
                key_sid
            };
            self.tag_key_indices.insert(key_sid);
            // Both are below a table length, which a block's byte limit
            // keeps far below `i32::MAX`.
            self.dense.push_tag(preceding, key_sid, val_sid);
        }
        self.dense.finish_tags();

        if let Some(meta) = metadata {
            self.dense.push_metadata(meta);
        }

        self.track_id(id);
        self.count += 1;
        Ok(())
    }

    /// Add a node using pre-seeded string table indices whose metadata
    /// fields may each be absent: dense through
    /// [`add_node_raw`](Self::add_node_raw) when the metadata is absent or
    /// complete with a version of at least 1 (the rule of
    /// [`add_node_partial`](Self::add_node_partial)), otherwise under
    /// `add_node_partial`'s partial rule: an optional dense run with exactly
    /// its columns where that keeps its claims, else a plain `Node` carrying
    /// only the present `Info` fields. The user's emptiness is judged by the
    /// string its checked index names. Indices are checked as `add_node_raw`
    /// checks them, all before the node touches the builder. A node with a
    /// tag key index of zero stays plain, which keeps that index as it is:
    /// only a dense node cannot carry one.
    pub(crate) fn add_node_raw_partial(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        raw_tags: impl Iterator<Item = (u32, u32)>,
        metadata: Option<&RawPartialMetadata>,
    ) -> Result<()> {
        let Some(len) = self.subset_len() else {
            return self.node_raw_partial_body(
                id,
                decimicro_lat,
                decimicro_lon,
                raw_tags,
                metadata,
            );
        };
        if !self.can_add_node() {
            return Err(self.raw_refusal(BlockType::DenseNodes, id));
        }
        let meta = match metadata {
            Some(m) => {
                let mut m = *m;
                if let Some(sid) = m.user_sid {
                    m.user_sid = Some(self.translate_signed(sid, len, || {
                        raw_sid_context("node", id, "user name", sid)
                    })?);
                }
                Some(m)
            }
            None => None,
        };
        let tags = self.translate_node_tags(id, raw_tags, len)?;
        let added = self.node_raw_partial_body(
            id,
            decimicro_lat,
            decimicro_lon,
            tags.iter().copied(),
            meta.as_ref(),
        );
        self.subset_scratch.tags = tags;
        added
    }

    /// [`add_node_raw_partial`](Self::add_node_raw_partial) on indices the
    /// seed's bound checks (see [`node_raw_body`](Self::node_raw_body)).
    fn node_raw_partial_body(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        raw_tags: impl Iterator<Item = (u32, u32)>,
        metadata: Option<&RawPartialMetadata>,
    ) -> Result<()> {
        let meta = match metadata {
            None => return self.node_raw_body(id, decimicro_lat, decimicro_lon, raw_tags, None),
            Some(meta) if *meta == RawPartialMetadata::default() => {
                return self.node_raw_body(id, decimicro_lat, decimicro_lon, raw_tags, None);
            }
            Some(meta) => match meta.dense_route() {
                Some(full) => {
                    return self.node_raw_body(
                        id,
                        decimicro_lat,
                        decimicro_lon,
                        raw_tags,
                        Some(&full),
                    );
                }
                None => meta,
            },
        };
        if !self.can_add_node() {
            return Err(self.raw_refusal(BlockType::DenseNodes, id));
        }
        let seeded = self.seeded_len()?;
        if let Some(sid) = meta.user_sid
            && let Err(e) = check_signed_sid(sid, seeded)
        {
            let e = e.context(raw_sid_context("node", id, "user name", sid));
            return Err(self.refuse_raw_index(e));
        }
        // Every index is checked before the node touches the builder, so its
        // route can be chosen from the checked tags.
        let mut tags = std::mem::take(&mut self.raw_tags_scratch);
        tags.clear();
        for (key_sid, val_sid) in raw_tags {
            if !index_in(key_sid, seeded) {
                self.raw_tags_scratch = tags;
                let e = bad_unsigned_sid("node", id, "tag key", key_sid);
                return Err(self.refuse_raw_index(e));
            }
            if !index_in(val_sid, seeded) {
                self.raw_tags_scratch = tags;
                let e = bad_unsigned_sid("node", id, "tag value", val_sid);
                return Err(self.refuse_raw_index(e));
            }
            tags.push((key_sid, val_sid));
        }
        // A tag key index of zero would be rewritten to a fresh empty-string
        // slot in a dense node, a string the plain form does not need, so
        // such a node stays plain and both forms keep one string table.
        let user_nonempty = meta.user_sid.map(|sid| {
            usize::try_from(sid).is_ok_and(|sid| !self.string_table.get(sid).is_empty())
        });
        let columns = if tags.iter().any(|&(key, _)| key == 0) {
            None
        } else {
            partial_columns(
                meta.version,
                meta.timestamp,
                meta.changeset,
                meta.uid,
                user_nonempty,
                meta.visible,
            )
        };
        self.block_type = Some(BlockType::DenseNodes);
        if let Some(columns) = columns {
            self.add_raw_optional_node(id, decimicro_lat, decimicro_lon, &tags, meta, columns);
            self.raw_tags_scratch = tags;
            return Ok(());
        }
        self.push_raw_plain_node(id, decimicro_lat, decimicro_lon, tags, Some(meta));
        Ok(())
    }

    /// Add a raw node with no metadata as a plain `Node` message with no
    /// `Info`, where [`add_node_raw`](Self::add_node_raw) and
    /// [`add_node_raw_partial`](Self::add_node_raw_partial) would write it
    /// dense; indices are translated and checked as those check them, and
    /// a tag key index of zero stays zero. Both forms claim the same; a lone
    /// plain node is a few bytes smaller. Only apply-changes' overflow
    /// recovery uses it, for a lone surviving node that overflowed dense.
    pub(crate) fn add_node_raw_bare_plain(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        raw_tags: impl Iterator<Item = (u32, u32)>,
    ) -> Result<()> {
        if !self.can_add_node() {
            return Err(self.raw_refusal(BlockType::DenseNodes, id));
        }
        // Cold (a retry after an overflow), so the tags take a vector of
        // their own rather than the builder's scratch.
        let raw_tags: Vec<(u32, u32)> = match self.subset_len() {
            Some(len) => self.translate_node_tags(id, raw_tags, len)?,
            None => raw_tags.collect(),
        };
        let seeded = self.seeded_len()?;
        for &(key_sid, val_sid) in &raw_tags {
            if !index_in(key_sid, seeded) {
                let e = bad_unsigned_sid("node", id, "tag key", key_sid);
                return Err(self.refuse_raw_index(e));
            }
            if !index_in(val_sid, seeded) {
                let e = bad_unsigned_sid("node", id, "tag value", val_sid);
                return Err(self.refuse_raw_index(e));
            }
        }
        self.block_type = Some(BlockType::DenseNodes);
        self.push_raw_plain_node(id, decimicro_lat, decimicro_lon, raw_tags, None);
        Ok(())
    }

    /// Append a plain `Node` of checked raw `tags` to the pending plain
    /// group, with an `Info` of `meta`'s present fields, or none for `None`.
    fn push_raw_plain_node(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: Vec<(u32, u32)>,
        meta: Option<&RawPartialMetadata>,
    ) {
        // Seal first: sealing a run with metadata encodes its DenseInfo
        // through `packed_scratch`, which would overwrite the staged keys.
        self.seal_dense_run();
        self.packed_scratch.clear();
        self.packed_vals_scratch.clear();
        for &(key_sid, val_sid) in &tags {
            self.tag_key_indices.insert(key_sid);
            protohoggr::encode_varint(&mut self.packed_scratch, u64::from(key_sid));
            protohoggr::encode_varint(&mut self.packed_vals_scratch, u64::from(val_sid));
        }
        self.raw_tags_scratch = tags;

        self.elem_scratch.clear();
        protohoggr::encode_tag(&mut self.elem_scratch, 1, protohoggr::WIRE_VARINT);
        protohoggr::encode_varint(&mut self.elem_scratch, protohoggr::zigzag_encode_64(id));
        if !self.packed_scratch.is_empty() {
            encode_bytes_field(&mut self.elem_scratch, 2, &self.packed_scratch);
            encode_bytes_field(&mut self.elem_scratch, 3, &self.packed_vals_scratch);
        }
        if let Some(meta) = meta {
            super::encode::encode_raw_partial_info(&mut self.info_scratch, meta);
            encode_bytes_field(&mut self.elem_scratch, 4, &self.info_scratch);
        }
        for (field, value) in [(8, decimicro_lat), (9, decimicro_lon)] {
            protohoggr::encode_tag(&mut self.elem_scratch, field, protohoggr::WIRE_VARINT);
            protohoggr::encode_varint(
                &mut self.elem_scratch,
                protohoggr::zigzag_encode_64(i64::from(value)),
            );
        }
        encode_bytes_field(&mut self.plain_group, 1, &self.elem_scratch);
        let deleted = meta.is_some_and(|m| m.visible == Some(false));
        self.track_coords(decimicro_lat, decimicro_lon, deleted);
        self.track_id(id);
        self.count += 1;
    }

    /// Add a raw node with checked tags, none with key index zero, to the
    /// optional dense run.
    fn add_raw_optional_node(
        &mut self,
        id: i64,
        decimicro_lat: i32,
        decimicro_lon: i32,
        tags: &[(u32, u32)],
        meta: &RawPartialMetadata,
        columns: DenseColumns,
    ) {
        self.begin_optional_node(columns);
        self.packed_scratch.clear();
        self.packed_vals_scratch.clear();
        for &(key_sid, val_sid) in tags {
            self.tag_key_indices.insert(key_sid);
            // Below a table length, which a block's byte limit keeps far
            // below `i32::MAX`.
            self.dense.push_tag(self.dense.count, key_sid, val_sid);
            protohoggr::encode_varint(&mut self.packed_scratch, u64::from(key_sid));
            protohoggr::encode_varint(&mut self.packed_vals_scratch, u64::from(val_sid));
        }
        self.dense.finish_tags();
        self.push_optional_node(id, decimicro_lat, decimicro_lon, meta);
    }

    /// Check a raw way's or relation's copied values, member roles (empty for
    /// a way) and `Info` user against the source table, and track its keys,
    /// checked the same way; on a bad index the builder is poisoned.
    fn check_raw_strings(
        &mut self,
        kind: &'static str,
        id: i64,
        keys: &[u8],
        vals: &[u8],
        roles: &[u8],
        info: Option<&[u8]>,
    ) -> Result<()> {
        let seeded = self.seeded_len()?;
        let checked = check_raw_values(kind, id, vals, roles, info, seeded).and_then(|()| {
            collect_checked_keys(keys, seeded, &mut self.tag_key_indices)
                .map_err(|sid| bad_unsigned_sid(kind, id, "tag key", sid))
        });
        checked.map_err(|e| self.refuse_raw_index(e))
    }

    /// Add a way using raw wire-format bytes from the input PBF.
    ///
    /// All byte slices are raw protobuf packed field content from the source
    /// `WireWay`, passed through without decode or re-encode. Requires a
    /// pre-seeded string table (identity mapping of indices); a string index
    /// outside the source table is an error, and poisons the builder.
    pub(crate) fn add_way_raw_bytes(
        &mut self,
        id: i64,
        keys_data: &[u8],
        vals_data: &[u8],
        refs_data: &[u8],
        info_data: Option<&[u8]>,
    ) -> Result<()> {
        if !self.can_add_way() {
            return Err(self.raw_refusal(BlockType::Ways, id));
        }
        if let Some(len) = self.subset_len() {
            let t =
                self.translate_raw_strings("way", id, keys_data, vals_data, &[], info_data, len)?;
            let info = info_data.map(|_| t.info.as_slice());
            let added = self.add_way_raw_bytes_body(id, &t.keys, &t.vals, refs_data, info);
            self.subset_scratch = t;
            return added;
        }
        self.add_way_raw_bytes_body(id, keys_data, vals_data, refs_data, info_data)
    }

    fn add_way_raw_bytes_body(
        &mut self,
        id: i64,
        keys_data: &[u8],
        vals_data: &[u8],
        refs_data: &[u8],
        info_data: Option<&[u8]>,
    ) -> Result<()> {
        self.check_raw_strings("way", id, keys_data, vals_data, &[], info_data)?;
        self.block_type = Some(BlockType::Ways);
        encode_way_raw_bytes(
            &mut self.group_buf,
            &mut self.elem_scratch,
            id,
            keys_data,
            vals_data,
            refs_data,
            info_data,
        );
        self.track_id(id);
        self.count += 1;
        Ok(())
    }

    /// Add a way using raw wire-format bytes, including LocationsOnWays data.
    ///
    /// Like `add_way_raw_bytes` but also passes through raw lat/lon packed field
    /// bytes (protobuf fields 9 and 10) for LocationsOnWays preservation.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_way_raw_bytes_with_locations(
        &mut self,
        id: i64,
        keys_data: &[u8],
        vals_data: &[u8],
        refs_data: &[u8],
        lat_data: &[u8],
        lon_data: &[u8],
        info_data: Option<&[u8]>,
    ) -> Result<()> {
        if !self.can_add_way() {
            return Err(self.raw_refusal(BlockType::Ways, id));
        }
        if let Some(len) = self.subset_len() {
            let t =
                self.translate_raw_strings("way", id, keys_data, vals_data, &[], info_data, len)?;
            let info = info_data.map(|_| t.info.as_slice());
            let added = self.add_way_raw_bytes_with_locations_body(
                id, &t.keys, &t.vals, refs_data, lat_data, lon_data, info,
            );
            self.subset_scratch = t;
            return added;
        }
        self.add_way_raw_bytes_with_locations_body(
            id, keys_data, vals_data, refs_data, lat_data, lon_data, info_data,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn add_way_raw_bytes_with_locations_body(
        &mut self,
        id: i64,
        keys_data: &[u8],
        vals_data: &[u8],
        refs_data: &[u8],
        lat_data: &[u8],
        lon_data: &[u8],
        info_data: Option<&[u8]>,
    ) -> Result<()> {
        self.check_raw_strings("way", id, keys_data, vals_data, &[], info_data)?;
        self.block_type = Some(BlockType::Ways);
        encode_way_raw_bytes_with_locations(
            &mut self.group_buf,
            &mut self.elem_scratch,
            id,
            keys_data,
            vals_data,
            refs_data,
            lat_data,
            lon_data,
            info_data,
        );
        self.track_id(id);
        self.count += 1;
        Ok(())
    }

    /// Add a relation using raw wire-format bytes from the input PBF.
    ///
    /// All byte slices are raw protobuf packed field content from the source
    /// `WireRelation`, passed through without decode or re-encode. Requires a
    /// pre-seeded string table (identity mapping of indices); a string index
    /// outside the source table is an error, and poisons the builder.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_relation_raw_bytes(
        &mut self,
        id: i64,
        keys_data: &[u8],
        vals_data: &[u8],
        roles_sid_data: &[u8],
        memids_data: &[u8],
        types_data: &[u8],
        info_data: Option<&[u8]>,
    ) -> Result<()> {
        if !self.can_add_relation() {
            return Err(self.raw_refusal(BlockType::Relations, id));
        }
        if let Some(len) = self.subset_len() {
            let t = self.translate_raw_strings(
                "relation",
                id,
                keys_data,
                vals_data,
                roles_sid_data,
                info_data,
                len,
            )?;
            let info = info_data.map(|_| t.info.as_slice());
            let added = self.add_relation_raw_bytes_body(
                id,
                &t.keys,
                &t.vals,
                &t.roles,
                memids_data,
                types_data,
                info,
            );
            self.subset_scratch = t;
            return added;
        }
        self.add_relation_raw_bytes_body(
            id,
            keys_data,
            vals_data,
            roles_sid_data,
            memids_data,
            types_data,
            info_data,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn add_relation_raw_bytes_body(
        &mut self,
        id: i64,
        keys_data: &[u8],
        vals_data: &[u8],
        roles_sid_data: &[u8],
        memids_data: &[u8],
        types_data: &[u8],
        info_data: Option<&[u8]>,
    ) -> Result<()> {
        self.check_raw_strings(
            "relation",
            id,
            keys_data,
            vals_data,
            roles_sid_data,
            info_data,
        )?;
        self.block_type = Some(BlockType::Relations);
        encode_relation_raw_bytes(
            &mut self.group_buf,
            &mut self.elem_scratch,
            id,
            keys_data,
            vals_data,
            roles_sid_data,
            memids_data,
            types_data,
            info_data,
        );
        self.track_id(id);
        self.count += 1;
        Ok(())
    }

    /// Encode the current block into `encode_buf` and reset block state.
    ///
    /// Returns `None` if the block is empty (nothing to encode).
    /// After this returns `Some(index)`, `encode_buf` contains the serialized
    /// `PrimitiveBlock` bytes and the returned `BlobIndex` describes the block
    /// contents (element type, ID range, count).
    fn encode_block(&mut self) -> Result<Option<BlobIndex>> {
        if let Some(reason) = self.poison.as_deref() {
            return Err(crate::error::Error::invalid_data(format!(
                "BlockBuilder refused to encode a block: {reason}"
            )));
        }
        let Some(block_type) = self.block_type else {
            // Nothing to encode, but the builder is reset all the same, so
            // every flush ends a block: a pre-seeded table left behind by a
            // block that took no element (a blob the diff deletes whole)
            // would otherwise be the next pre-seed's starting point.
            self.reset();
            return Ok(None);
        };

        // An optional run chooses its form before the groups are copied
        // below, which write a pending dense run directly.
        if self.dense_optional {
            self.seal_dense_run();
            if let Some(reason) = self.poison.as_deref() {
                return Err(crate::error::Error::invalid_data(format!(
                    "BlockBuilder refused to encode a block: {reason}"
                )));
            }
        }

        // Every tracked key is in the table: `add` returns slots it has, and
        // the raw adds refuse a key at or past the seeded source table, which
        // the table only grows from. The tagdata build below indexes them.

        let kind = match block_type {
            BlockType::DenseNodes => ElementKind::Node,
            BlockType::Ways => ElementKind::Way,
            BlockType::Relations => ElementKind::Relation,
        };
        let bbox = if kind == ElementKind::Node {
            self.bbox_claim()
        } else {
            None
        };
        let index = BlobIndex {
            kind,
            min_id: self.min_id,
            max_id: self.max_id,
            count: self.count as u64,
            bbox,
        };

        // All block types: direct wire-format encoding. The previous block's
        // bytes (lent by `take` / `lend_encoded`) are dead from here, so this
        // is where an outlier encode buffer is released - never in `reset`,
        // which runs before the caller reads the block it just encoded.
        if self.encode_buf.capacity() > MAX_RETAINED_SCRATCH_CAPACITY {
            self.encode_buf = Vec::new();
        }
        self.encode_buf.clear();
        self.encode_buf.reserve(self.encode_reserve);

        // PrimitiveBlock field 1: StringTable submessage
        self.string_table.encode_to(&mut self.encode_buf)?;

        match block_type {
            BlockType::DenseNodes => {
                // PrimitiveBlock field 2: PrimitiveGroup submessage
                // containing DenseNodes (field 2 of PrimitiveGroup).
                //
                // Note: we do NOT set granularity, lat_offset, lon_offset, or
                // date_granularity. Omitting them uses the protobuf defaults
                // (granularity=100, offsets=0, date_gran=1000).
                // Closed groups first, then whichever one group is pending.
                self.encode_buf.extend_from_slice(&self.node_groups);
                if !self.plain_group.is_empty() {
                    encode_bytes_field(&mut self.encode_buf, 2, &self.plain_group);
                }
                if self.dense.count != 0 {
                    let lengths = self.dense.lengths(self.dense_columns)?;
                    self.dense
                        .encode_to(&mut self.encode_buf, self.dense_columns, &lengths)?;
                }
            }
            BlockType::Ways | BlockType::Relations => {
                // PrimitiveBlock field 2: PrimitiveGroup submessage
                // group_buf already contains the Way/Relation field entries
                // that form the body of the PrimitiveGroup.
                encode_bytes_field(&mut self.encode_buf, 2, &self.group_buf);
            }
        }

        // Build tagdata from tracked tag key indices. Sorting indices by their
        // string table byte content avoids per-key Box<[u8]> allocations and
        // the TagIndex intermediary; the encoding itself routes through
        // `blob_meta::encode_tag_index` so the wire format has exactly one
        // implementation. This used to be a second copy of it, carrying its own
        // pair of silent `as u16` truncations on the key count and each key
        // length - the encoder now refuses to emit an index it cannot
        // represent, and a `None` tagdata simply means "decode this blob".
        self.last_tagdata = if self.tag_key_indices.is_empty() {
            None
        } else {
            self.tag_key_scratch.clear();
            // An empty string is still an explicit tag key; retain it.
            self.tag_key_scratch
                .extend_from_slice(self.tag_key_indices.members());
            let strings = &self.string_table;
            self.tag_key_scratch
                .sort_by(|&a, &b| strings.get(a as usize).cmp(strings.get(b as usize)));
            if self.seeded.is_some() {
                // Identity-preserving source tables can hold the same key at
                // multiple indices. Tagdata encodes a set of key strings,
                // so collapse equal strings (by content, not slot) after
                // sorting their source slots.
                self.tag_key_scratch
                    .dedup_by(|a, b| strings.get(*a as usize) == strings.get(*b as usize));
            }
            crate::blob_meta::encode_tag_index(
                self.tag_key_scratch
                    .iter()
                    .map(|&idx| strings.get(idx as usize)),
            )
        };

        self.reset();
        Ok(Some(index))
    }

    /// Serialize the current block to `PrimitiveBlock` bytes and reset.
    ///
    /// Returns `None` if the block is empty. The returned slice borrows from
    /// an internal encode buffer that is reused across calls, eliminating
    /// per-block allocation after the first `take()`.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn take(&mut self) -> Result<Option<&[u8]>> {
        if self.encode_block()?.is_some() {
            Ok(Some(&self.encode_buf))
        } else {
            Ok(None)
        }
    }

    /// Serialize the current block and return owned bytes with a [`BlobIndex`]
    /// and optional pre-serialized tagdata.
    ///
    /// Like [`take`](Self::take) but returns an owned `Vec<u8>` instead of a
    /// borrow, plus a pre-computed [`BlobIndex`] describing the block contents
    /// (element type, ID range, count) and optional tagdata bytes for the
    /// BlobHeader tag key index. This eliminates the need for the writer to
    /// rescan the serialized bytes via `scan_block_ids` and `scan_block_tags`.
    ///
    /// Unlike `take()`, this moves the encode buffer out: the caller owns
    /// the bytes and may send them to another thread. The next block then
    /// starts from a buffer reserved at this block's length plus an eighth
    /// (at most the retention limit), so a long-lived builder pays one
    /// allocation per owned block rather than regrowing from empty by
    /// doubling. A caller that frames on the encoding thread should use
    /// [`lend_encoded`](Self::lend_encoded), which allocates nothing.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn take_owned(&mut self) -> Result<Option<OwnedBlock>> {
        if let Some(index) = self.encode_block()? {
            let tagdata = self.last_tagdata.take();
            let bytes = std::mem::take(&mut self.encode_buf);
            self.encode_reserve = bytes
                .len()
                .saturating_add(bytes.len() / 8)
                .min(MAX_RETAINED_SCRATCH_CAPACITY);
            Ok(Some(OwnedBlock {
                bytes,
                index,
                tagdata,
                way_members: None,
            }))
        } else {
            Ok(None)
        }
    }

    /// Serialize the current block and lend it to `use_block`, with its
    /// [`BlobIndex`] and tagdata, from the builder's own buffers, which stay
    /// with the builder for the next block. For callers that frame the block
    /// before touching the builder again (a worker framing its own output),
    /// so no encode buffer changes hands. Returns `None`, without calling
    /// `use_block`, when the block is empty.
    ///
    /// Once `use_block` has returned, an encode buffer grown past
    /// `MAX_RETAINED_SCRATCH_CAPACITY` by this block is released, so a
    /// builder kept for a run never sits on its last outlier block between
    /// tasks (the lent bytes are dead by then; `take`, whose borrow outlives
    /// the call, leaves that release to the next `encode_block`). It is not
    /// released when `use_block` fails: the caller is then failing its run
    /// and drops the builder.
    pub(crate) fn lend_encoded<R>(
        &mut self,
        use_block: impl FnOnce(EncodedBlock<'_>) -> Result<R>,
    ) -> Result<Option<R>> {
        let Some(index) = self.encode_block()? else {
            return Ok(None);
        };
        let used = use_block(EncodedBlock {
            bytes: &self.encode_buf,
            index,
            tagdata: self.last_tagdata.as_deref(),
        })?;
        if self.encode_buf.capacity() > MAX_RETAINED_SCRATCH_CAPACITY {
            self.encode_buf = Vec::new();
        }
        Ok(Some(used))
    }

    fn reset(&mut self) {
        self.block_type = None;
        self.count = 0;
        self.min_id = i64::MAX;
        self.max_id = i64::MIN;
        self.min_lat = i32::MAX;
        self.max_lat = i32::MIN;
        self.min_lon = i32::MAX;
        self.max_lon = i32::MIN;
        self.deleted_box = None;
        self.tag_key_indices.clear();
        self.seeded = None;

        // Clear wire-format accumulators for ways/relations.
        self.group_buf.clear();

        self.clear_dense_run();
        self.node_groups.clear();
        self.plain_group.clear();

        // Reset string table (reuse allocation, clear content).
        self.string_table.clear();
        self.release_outliers();
    }

    fn clear_dense_run(&mut self) {
        self.dense_columns = DenseColumns::default();
        self.dense_optional = false;
        self.shadow_plain.clear();
        self.dense.clear();
    }

    // Close the pending dense run into `node_groups` and reset its delta
    // state, so the next run starts its deltas from zero. Runs on a plain
    // node and on a metadata-presence change (`begin_dense_node`).
    #[cold]
    fn seal_dense_run(&mut self) {
        if self.dense.count == 0 {
            return;
        }
        if let Err(err) = self.write_sealed_dense_run() {
            self.poison(err.to_string());
        }
        self.clear_dense_run();
    }

    // The packed columns give exact wrapped lengths here. An eager width
    // prepass slowed the node phase on bygg (see the packed dense
    // re-judgment in reference/performance/write-pipeline.md). The optional
    // plain shadow still provides the bytes when that form wins.
    fn write_sealed_dense_run(&mut self) -> Result<()> {
        let lengths = self.dense.lengths(self.dense_columns)?;
        if self.dense_optional {
            if !self.dense_run_is_smaller(lengths.total)? {
                self.plain_group.extend_from_slice(&self.shadow_plain);
                return Ok(());
            }
            self.flush_plain_group();
        }
        self.dense
            .encode_to(&mut self.node_groups, self.dense_columns, &lengths)
    }

    /// Close an optional run in the smaller of its two forms: the dense
    /// group (after the pending plain group, closed into its own group), or
    /// its plain `Node` messages appended to the pending plain group, which
    /// stays open. Both forms intern the same strings, so the string table
    /// does not depend on the choice. Compared by encoded length, wrappers
    /// included; a tie goes plain. The choice is local: a later plain node
    /// that would have joined the plain form opens a new group after a
    /// dense one, which this does not foresee.
    fn dense_run_is_smaller(&self, dense_len: usize) -> Result<bool> {
        let pending = if self.plain_group.is_empty() {
            Some(0)
        } else {
            len_field_size(self.plain_group.len())
        };
        let dense = pending.and_then(|p| p.checked_add(dense_len));
        let plain = self
            .plain_group
            .len()
            .checked_add(self.shadow_plain.len())
            .and_then(len_field_size)
            .ok_or_else(|| {
                crate::error::Error::internal("plain node group length overflows usize")
            })?;
        Ok(dense.is_some_and(|dense| dense < plain))
    }

    /// Drop every retained buffer that one block grew past the retention
    /// limit (`MAX_RETAINED_SCRATCH_CAPACITY` per buffer, the frame scratch's
    /// rule), back to empty, so a builder kept across blocks - a worker's,
    /// for a whole run - holds a fixed bound per buffer rather than the
    /// union of every outlier it ever met. A released buffer regrows only if
    /// a later block needs it. Normal blocks never trip it: at the default
    /// cap the packed dense columns are typically much smaller than the limit.
    ///
    /// Runs inside [`reset`](Self::reset), so it excludes the two buffers
    /// that still hold the block just encoded: `encode_buf` (released at the
    /// start of the next `encode_block`) and `last_tagdata` (replaced there).
    fn release_outliers(&mut self) {
        const LIMIT: usize = MAX_RETAINED_SCRATCH_CAPACITY;
        fn release<T>(v: &mut Vec<T>) {
            if v.capacity().saturating_mul(std::mem::size_of::<T>()) > LIMIT {
                drop(std::mem::take(v));
            }
        }
        for buf in self.dense.buffers() {
            release(buf);
        }
        release(&mut self.node_groups);
        release(&mut self.plain_group);
        release(&mut self.shadow_plain);
        release(&mut self.raw_tags_scratch);
        release(&mut self.group_buf);
        release(&mut self.elem_scratch);
        release(&mut self.packed_scratch);
        release(&mut self.packed_vals_scratch);
        release(&mut self.packed_lat_scratch);
        release(&mut self.packed_lon_scratch);
        release(&mut self.info_scratch);
        release(&mut self.tag_key_scratch);
        // Both the bitset (grown by the highest key index) and the member
        // list (grown by the distinct key count) count against the limit.
        if self.tag_key_indices.retained_bytes() > LIMIT {
            self.tag_key_indices = KeySet::default();
        }
        self.string_table.release_outliers(LIMIT);
    }
}

/// How a builder's string table was seeded from a source block, with the
/// source table's length.
#[derive(Clone, Copy, Debug)]
enum Seed {
    /// Slot for slot (`pre_seed_string_table`): source index N is output
    /// slot N.
    Identity(usize),
    /// Only the slots a caller named (`pre_seed_subset_string_table`),
    /// reached through `subset_map`.
    Subset(usize),
}

/// A `subset_map` entry for a source slot the subset seed did not take.
const UNSEEDED_SLOT: u32 = u32::MAX;

/// One raw element's indices translated to output slots under a subset
/// seed, the buffers kept across elements.
#[derive(Clone, Debug, Default)]
struct SubsetScratch {
    tags: Vec<(u32, u32)>,
    keys: Vec<u8>,
    vals: Vec<u8>,
    roles: Vec<u8>,
    info: Vec<u8>,
}

fn append_dense_group(output: &mut Vec<u8>, dense: &[u8]) -> Result<()> {
    let overflow = || crate::error::Error::internal("dense node group length overflows usize");
    let group_len = super::encode::len_field_size(dense.len()).ok_or_else(overflow)?;
    output.reserve(super::encode::len_field_size(group_len).ok_or_else(overflow)?);
    for len in [group_len, dense.len()] {
        write_len_prefix(output, 2, len);
    }
    output.extend_from_slice(dense);
    Ok(())
}

/// Copy a raw `Info` message into `out` with its user index passed through
/// `translate`, under the reader's semantics (`WireInfo::parse`, which
/// validates the message first and so decides every error): the user is
/// the last varint field 5, narrowed to `i32`. That one entry is rewritten
/// in place, keeping its tag bytes; earlier varint field-5 entries, which
/// the reader never sees, are dropped; every other field, a field 5 of
/// another wire type included, is copied byte for byte. A message with no
/// user is copied whole.
fn translate_info_user(
    info: &[u8],
    out: &mut Vec<u8>,
    mut translate: impl FnMut(i32) -> Result<i32>,
) -> Result<()> {
    out.clear();
    let Some(user) = crate::read::wire::WireInfo::parse(info)?.user_sid else {
        out.extend_from_slice(info);
        return Ok(());
    };
    let translated = translate(user)?;
    let mut spans = Vec::new();
    let mut last_user = None;
    let mut i = 0;
    while i < info.len() {
        let start = i;
        let (tag, tag_len) = read_raw_varint(&info[i..])?;
        i += tag_len;
        let rest = &info[i..];
        let value_len = match tag & 7 {
            0 => read_raw_varint(rest)?.1,
            1 => 8,
            2 => {
                let (len, n) = read_raw_varint(rest)?;
                usize::try_from(len)
                    .ok()
                    .and_then(|len| len.checked_add(n))
                    .ok_or_else(|| crate::error::new_wire_error("Info field length overflows"))?
            }
            5 => 4,
            _ => {
                return Err(crate::error::new_wire_error(
                    "Info field of an unsupported wire type",
                ));
            }
        };
        if value_len > rest.len() {
            return Err(crate::error::new_wire_error(
                "Info field runs past its message",
            ));
        }
        i += value_len;
        if tag == 5 << 3 {
            last_user = Some(spans.len());
        }
        spans.push((start, start + tag_len, i, tag == 5 << 3));
    }
    for (n, &(start, value_start, end, is_user)) in spans.iter().enumerate() {
        if !is_user {
            out.extend_from_slice(&info[start..end]);
        } else if last_user == Some(n) {
            out.extend_from_slice(&info[start..value_start]);
            protohoggr::encode_varint(out, i64::from(translated).cast_unsigned());
        }
    }
    Ok(())
}

/// One varint at the start of `data`: its value and its length in bytes.
fn read_raw_varint(data: &[u8]) -> Result<(u64, usize)> {
    let mut value = 0u64;
    for (n, &byte) in data.iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7F) << (7 * n);
        if byte & 0x80 == 0 {
            return Ok((value, n + 1));
        }
    }
    Err(crate::error::new_wire_error(
        "truncated or overlong varint in Info",
    ))
}

/// Whether an unsigned raw string index (a tag key or value) names a slot of
/// the source table.
#[inline]
fn index_in(sid: u32, seeded: usize) -> bool {
    usize::try_from(sid).is_ok_and(|sid| sid < seeded)
}

/// Check a signed raw string index (a role or user) as the reader resolves
/// it: negative is a wire error, as `RelMember::role` and `Info::user`
/// report it, and past the source table is out of bounds.
#[inline]
fn check_signed_sid(sid: i32, seeded: usize) -> Result<()> {
    match usize::try_from(sid) {
        Ok(index) if index < seeded => Ok(()),
        Ok(index) => Err(crate::error::new_stringtable_index_out_of_bounds(index)),
        Err(_) => Err(crate::error::new_wire_error("negative string index")),
    }
}

/// Check a raw way's or relation's tag values, member roles and `Info` user
/// against `seeded` slots of the source table, as the reader decodes each
/// (`PackedUint32Iter`, `PackedInt32Iter`, `WireInfo::user_sid_of`).
#[inline]
fn check_raw_values(
    kind: &'static str,
    id: i64,
    vals: &[u8],
    roles: &[u8],
    info: Option<&[u8]>,
    seeded: usize,
) -> Result<()> {
    for sid in crate::read::wire::PackedUint32Iter::new(vals) {
        if !index_in(sid, seeded) {
            return Err(bad_unsigned_sid(kind, id, "tag value", sid));
        }
    }
    for (position, sid) in crate::read::wire::PackedInt32Iter::new(roles).enumerate() {
        if let Err(e) = check_signed_sid(sid, seeded) {
            return Err(e.context(format!(
                "relation {id} member {position}: role string index {sid}"
            )));
        }
    }
    if let Some(info) = info
        && let Some(sid) = crate::read::wire::WireInfo::user_sid_of(info)?
        && let Err(e) = check_signed_sid(sid, seeded)
    {
        return Err(e.context(raw_sid_context(kind, id, "user name", sid)));
    }
    Ok(())
}

/// The context a refused raw string index carries: the element, the field
/// and the index as the reader decodes it.
#[cold]
#[inline(never)]
fn raw_sid_context(kind: &str, id: i64, field: &str, sid: impl std::fmt::Display) -> String {
    format!("{kind} {id}: {field} string index {sid}")
}

/// A tag key or value index past the source table.
#[cold]
#[inline(never)]
fn bad_unsigned_sid(kind: &str, id: i64, field: &str, sid: u32) -> crate::error::Error {
    crate::error::new_stringtable_index_out_of_bounds(usize::try_from(sid).unwrap_or(usize::MAX))
        .context(raw_sid_context(kind, id, field, sid))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        BlockBuilder, MemberData, Metadata, NodeRoute, PartialMetadata, RawMetadata,
        RawPartialMetadata,
    };
    use crate::{MemberId, MemberType, PrimitiveBlock};
    use protohoggr::encode_bytes_field;

    #[test]
    fn dense_tag_column_round_trips() -> crate::Result<()> {
        use crate::read::wire::{Cursor, WireGroup};

        type Tags = [Option<(&'static str, &'static str)>; 3];
        let tag = ("key", "value");
        let cases: [(Tags, &[u8]); 4] = [
            ([None, None, None], &[]),
            ([None, None, Some(tag)], &[0, 0, 1, 2, 0]),
            ([Some(tag), None, None], &[1, 2, 0, 0, 0]),
            ([Some(tag), None, Some(tag)], &[1, 2, 0, 0, 1, 2, 0]),
        ];
        let mut bb = BlockBuilder::new();
        for (tags, expected_column) in cases {
            for (id, tag) in (1..).zip(tags) {
                bb.add_node(id, 0, 0, tag, None);
            }
            let bytes = bb.take()?.expect("block").to_vec();
            let mut block_wire = Cursor::new(&bytes);
            assert_eq!(block_wire.read_tag()?.map(|(field, _)| field), Some(1));
            block_wire.read_len_delimited()?;
            assert_eq!(block_wire.read_tag()?.map(|(field, _)| field), Some(2));
            let group = WireGroup::new(block_wire.read_len_delimited()?);
            let mut dense = Cursor::new(group.dense()?.expect("dense group"));
            let mut column = None;
            while let Some((field, wire_type)) = dense.read_tag()? {
                if field == 10 {
                    assert!(column.is_none());
                    column = Some(dense.read_len_delimited()?);
                } else {
                    dense.skip_field(wire_type)?;
                }
            }
            assert_eq!(
                column,
                (!expected_column.is_empty()).then_some(expected_column)
            );

            let block = PrimitiveBlock::from_vec(bytes)?;
            let group = block.groups().next().expect("group");
            let decoded: Vec<_> = group
                .dense_nodes()
                .map(|node| (node.id(), node.tags().collect::<Vec<_>>()))
                .collect();
            let expected: Vec<_> = (1..)
                .zip(tags.map(|tag| tag.into_iter().collect::<Vec<_>>()))
                .collect();
            assert_eq!(decoded, expected);
        }
        Ok(())
    }

    #[test]
    fn omitted_dense_tag_column_breaks_optional_run_size_tie() -> crate::Result<()> {
        let meta = PartialMetadata {
            version: Some(1),
            visible: Some(true),
            ..PartialMetadata::default()
        };
        let mut bb = BlockBuilder::new();
        for id in 1..=2 {
            bb.add_node_partial(id, 0, 0, [], Some(&meta));
        }
        // With a two-byte tag column and its prefix the forms tie at 30
        // bytes. Omitting the column makes the dense group the smaller one.
        let block = PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(node_ids(&block), [(1, true), (2, true)]);
        Ok(())
    }

    #[cfg(feature = "commands")]
    #[test]
    fn streamed_relation_members_match_slice_encoding() -> crate::Result<()> {
        let members = [
            MemberData {
                id: MemberId::Node(i64::MAX),
                role: "role",
            },
            MemberData {
                id: MemberId::Way(i64::MIN),
                role: "",
            },
            MemberData {
                id: MemberId::Relation(-1),
                role: "role",
            },
        ];
        let meta = PartialMetadata {
            version: Some(1),
            user: Some("user"),
            ..PartialMetadata::default()
        };
        let tags = [("key", "value")];
        let mut streamed = BlockBuilder::new();
        let mut sliced = BlockBuilder::new();
        for (id, members) in [(1, members.as_slice()), (2, &[]), (3, members.as_slice())] {
            streamed.add_relation_partial_iter(
                id,
                tags,
                members.iter().copied().map(Ok),
                Some(&meta),
            )?;
            sliced.add_relation_partial(id, tags, members, Some(&meta));
        }
        assert_eq!(streamed.take()?, sliced.take()?);
        Ok(())
    }

    #[test]
    fn partial_metadata_preserves_absence_zero_and_node_order() -> crate::Result<()> {
        use super::PartialMetadata;
        let partials = [
            PartialMetadata {
                version: Some(4),
                ..PartialMetadata::default()
            },
            PartialMetadata {
                timestamp: Some(0),
                changeset: Some(0),
                uid: Some(0),
                user: Some(""),
                visible: Some(false),
                ..PartialMetadata::default()
            },
            PartialMetadata::default(),
        ];
        for kind in 0..4 {
            let mut bb = BlockBuilder::new();
            for (id, meta) in (1..).zip(partials.iter()) {
                match kind {
                    0 => bb.add_node_partial(id, 0, 0, [], Some(meta)),
                    1 => bb.add_way_partial(id, [], &[], Some(meta)),
                    2 => bb.add_way_with_locations_partial(id, [], &[1], &[(0, 0)], Some(meta)),
                    _ => bb.add_relation_partial(id, [], &[], Some(meta)),
                }
            }
            let block = crate::PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
            let mut count = 0;
            for (element, expected) in block.elements().zip(partials) {
                let info = match element {
                    crate::Element::Node(n) => n.info(),
                    crate::Element::Way(w) => w.info(),
                    crate::Element::Relation(r) => r.info(),
                    // A node with no field at all claims nothing either way,
                    // so it goes dense without DenseInfo.
                    crate::Element::DenseNode(n) if expected == PartialMetadata::default() => {
                        assert!(n.info().is_none());
                        count += 1;
                        continue;
                    }
                    _ => panic!("partial metadata must use plain Info"),
                };
                assert_eq!(info.version(), expected.version);
                assert_eq!(info.milli_timestamp(), expected.timestamp);
                assert_eq!(info.changeset(), expected.changeset);
                assert_eq!(info.uid(), expected.uid);
                assert_eq!(info.user().transpose()?, expected.user);
                assert_eq!(info.visible(), expected.visible.unwrap_or(true));
                count += 1;
            }
            assert_eq!(count, 3);
            assert!(bb.take()?.is_none());
        }
        // Dense runs on both sides must keep their own delta state and order.
        let mut bb = BlockBuilder::new();
        bb.add_node(10, 1, 2, [], None);
        bb.add_node_partial(20, 3, 4, [], Some(&partials[0]));
        bb.add_node(30, 5, 6, [], None);
        let full = Metadata {
            version: 7,
            timestamp: 8,
            changeset: 9,
            uid: 10,
            user: "mapper",
            visible: true,
        };
        bb.add_node(40, 7, 8, [], Some(&full));
        let block = crate::PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(
            block
                .elements()
                .map(|e| match e {
                    crate::Element::Node(n) => n.id(),
                    crate::Element::DenseNode(n) => n.id(),
                    _ => panic!("node"),
                })
                .collect::<Vec<_>>(),
            [10, 20, 30, 40]
        );
        let last = block.elements().last().expect("last dense node");
        let crate::Element::DenseNode(last) = last else {
            panic!("dense node")
        };
        let info = last.info().expect("metadata");
        assert_eq!((info.version(), info.uid(), info.changeset()), (7, 10, 9));
        bb.add_node(50, 9, 10, [], None);
        let block = crate::PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(
            block
                .elements()
                .map(|e| match e {
                    crate::Element::Node(n) => n.id(),
                    crate::Element::DenseNode(n) => n.id(),
                    _ => panic!("node"),
                })
                .collect::<Vec<_>>(),
            [50]
        );
        Ok(())
    }

    fn node_ids(block: &crate::PrimitiveBlock) -> Vec<(i64, bool)> {
        block
            .elements()
            .map(|e| match e {
                crate::Element::Node(n) => (n.id(), false),
                crate::Element::DenseNode(n) => (n.id(), true),
                _ => panic!("node"),
            })
            .collect()
    }

    /// A node without metadata beside nodes with it gets no fabricated
    /// DenseInfo, in either order, and the run after it deltas from zero.
    #[test]
    fn dense_runs_split_on_metadata_presence() -> crate::Result<()> {
        let meta = |v: i32, ts: i64| Metadata {
            version: v,
            timestamp: ts,
            changeset: 100 + i64::from(v),
            uid: 7,
            user: "u",
            visible: true,
        };
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 0, 0, [], Some(&meta(1, 1000)));
        bb.add_node(2, 0, 0, [], None);
        bb.add_node(3, 0, 0, [], Some(&meta(3, 3000)));
        bb.add_node(4, 0, 0, [], Some(&meta(4, 4000)));
        let block = crate::PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(block.block_type(), crate::BlockType::DenseNodes);
        let mut seen = Vec::new();
        for e in block.elements() {
            let crate::Element::DenseNode(n) = e else {
                panic!("dense")
            };
            seen.push((
                n.id(),
                n.info().map(|i| (i.version(), i.milli_timestamp() / 1000)),
            ));
        }
        assert_eq!(
            seen,
            [
                (1, Some((1, 1000))),
                (2, None),
                (3, Some((3, 3000))),
                (4, Some((4, 4000)))
            ]
        );
        Ok(())
    }

    /// Complete partial metadata is dense; consecutive partial nodes and
    /// the dense runs around them keep insertion order.
    #[test]
    fn partial_nodes_route_by_completeness() -> crate::Result<()> {
        use super::PartialMetadata;
        let complete = PartialMetadata {
            version: Some(2),
            timestamp: Some(0),
            changeset: Some(0),
            uid: Some(0),
            user: Some(""),
            visible: None,
        };
        let partial = PartialMetadata {
            version: Some(2),
            ..PartialMetadata::default()
        };
        let mut bb = BlockBuilder::new();
        bb.add_node_partial(1, 0, 0, [], Some(&complete));
        bb.add_node_partial(2, 0, 0, [], Some(&partial));
        bb.add_node_partial(3, 0, 0, [("k", "v")], Some(&partial));
        bb.add_node_partial(4, 0, 0, [], None);
        bb.add_node_partial(5, 0, 0, [], Some(&partial));
        let block = crate::PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(
            block.element_kinds().single(),
            Some(crate::ElementKind::Node)
        );
        assert_eq!(
            node_ids(&block),
            [(1, true), (2, false), (3, false), (4, true), (5, false)]
        );
        for e in block.elements() {
            match e {
                crate::Element::DenseNode(n) if n.id() == 1 => {
                    let info = n.info().expect("complete metadata");
                    assert_eq!((info.version(), info.uid(), info.changeset()), (2, 0, 0));
                }
                crate::Element::DenseNode(n) => assert!(n.info().is_none()),
                crate::Element::Node(n) => {
                    let info = n.info();
                    assert_eq!(
                        (info.version(), info.uid(), info.changeset()),
                        (Some(2), None, None)
                    );
                    if n.id() == 3 {
                        assert_eq!(n.tags().collect::<Vec<_>>(), [("k", "v")]);
                    }
                }
                _ => panic!("node"),
            }
        }
        Ok(())
    }

    /// The raw rewrite of a plain node keeps its `Info` field presence and
    /// its tags; a complete one goes dense.
    #[test]
    fn raw_partial_nodes_keep_field_presence() -> crate::Result<()> {
        use super::PartialMetadata;
        let mut src = BlockBuilder::new();
        let partials = [
            PartialMetadata {
                version: Some(3),
                ..PartialMetadata::default()
            },
            PartialMetadata {
                timestamp: Some(60),
                user: Some("m"),
                visible: Some(false),
                ..PartialMetadata::default()
            },
        ];
        src.add_node_partial(1, 10, 20, [("a", "b")], Some(&partials[0]));
        src.add_node_partial(2, 30, 40, [], Some(&partials[1]));
        let source = crate::PrimitiveBlock::from_vec(src.take()?.expect("block").to_vec())?;

        let complete = RawPartialMetadata {
            version: Some(1),
            timestamp: Some(5),
            changeset: Some(6),
            uid: Some(7),
            user_sid: Some(0),
            visible: None,
        };
        let mut bb = BlockBuilder::new();
        bb.pre_seed_string_table(&source)?;
        // Each plain node follows a dense node with metadata, whose sealing
        // must not disturb the plain node's staged tags.
        for e in source.elements() {
            let crate::Element::Node(n) = e else {
                panic!("plain")
            };
            bb.add_node_raw_partial(10 + n.id(), 0, 0, std::iter::empty(), Some(&complete))?;
            let meta = crate::owned::element_raw_partial_metadata(
                crate::ElementKind::Node,
                n.id(),
                &n.info(),
            )?;
            bb.add_node_raw_partial(
                n.id(),
                n.decimicro_lat()?,
                n.decimicro_lon()?,
                n.raw_tags(),
                meta.as_ref(),
            )?;
        }
        let out = crate::PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(
            node_ids(&out),
            [(11, true), (1, false), (12, true), (2, false)]
        );
        let plain = out
            .elements()
            .filter(|e| matches!(e, crate::Element::Node(_)));
        for (e, expected) in plain.zip(partials) {
            let crate::Element::Node(n) = e else {
                panic!("plain")
            };
            let info = n.info();
            assert_eq!(info.version(), expected.version);
            assert_eq!(
                info.milli_timestamp().map(|ms| ms / 1000),
                expected.timestamp
            );
            assert_eq!(info.changeset(), None);
            assert_eq!(info.uid(), None);
            assert_eq!(info.user().transpose()?, expected.user);
            assert_eq!(info.visible_opt(), expected.visible);
            let (coords, tags) = if n.id() == 1 {
                ((10, 20), vec![("a", "b")])
            } else {
                ((30, 40), vec![])
            };
            assert_eq!((n.decimicro_lat()?, n.decimicro_lon()?), coords);
            assert_eq!(n.tags().collect::<Vec<_>>(), tags);
        }
        Ok(())
    }

    type Claimed = (
        Option<i32>,
        Option<Option<i64>>,
        Option<i64>,
        Option<i32>,
        Option<String>,
        Option<bool>,
    );

    /// What one node element claims, as every metadata output reads it.
    fn claims_of(e: &crate::Element<'_>) -> Claimed {
        use crate::read::claims::MetaClaims;
        let claims = match e {
            crate::Element::Node(n) => Some(MetaClaims::from_info(&n.info())),
            crate::Element::DenseNode(n) => n.info().map(crate::DenseNodeInfo::claims),
            _ => panic!("node"),
        };
        claims.map_or((None, None, None, None, None, None), |c| {
            (
                c.version,
                // An overflowing scaling is an inner None, so both
                // encodings must agree on refusing it too.
                c.milli_timestamp.map(Result::ok),
                c.changeset,
                c.uid,
                c.user.map(|u| u.expect("user resolves").to_owned()),
                c.visible,
            )
        })
    }

    fn metadata_grid() -> Vec<PartialMetadata<'static>> {
        let mut grid = Vec::new();
        for version in [None, Some(0), Some(-1), Some(3)] {
            for timestamp in [None, Some(0), Some(5), Some(1_i64 << 61)] {
                for changeset in [None, Some(0), Some(-1), Some(7)] {
                    for uid in [None, Some(0), Some(-2), Some(9)] {
                        for user in [None, Some(""), Some("m")] {
                            for visible in [None, Some(true), Some(false)] {
                                grid.push(PartialMetadata {
                                    version,
                                    timestamp,
                                    changeset,
                                    uid,
                                    user,
                                    visible,
                                });
                            }
                        }
                    }
                }
            }
        }
        grid
    }

    /// Every metadata shape, in a run long enough that a dense form wins
    /// wherever one is allowed, claims exactly what the plain encoding of
    /// the same node claims, and keeps it through a dense re-encode. Shapes
    /// `partial_columns` admits are written dense with exactly their present
    /// columns; the others stay plain.
    #[test]
    fn uniform_partial_runs_go_dense_without_changing_a_claim() -> crate::Result<()> {
        const RUN: i64 = 40;
        let mut dense_shapes = 0;
        for meta in metadata_grid() {
            let mut plain = BlockBuilder::new();
            let mut routed = BlockBuilder::new();
            for id in 1..=RUN {
                plain.add_plain_node(id, 10, 20, [("k", "v")], Some(&meta));
                routed.add_node_partial(id, 10, 20, [("k", "v")], Some(&meta));
            }
            let plain_bytes = plain.take()?.expect("block").to_vec();
            let routed_bytes = routed.take()?.expect("block").to_vec();
            let smaller = routed_bytes.len() < plain_bytes.len();
            let plain = PrimitiveBlock::from_vec(plain_bytes)?;
            let routed = PrimitiveBlock::from_vec(routed_bytes)?;
            let route = meta.route();
            let mut expected: Vec<Claimed> = plain.elements().map(|e| claims_of(&e)).collect();
            if matches!(route, NodeRoute::Complete(_)) {
                // The complete route's standing deviations (DEVIATIONS.md):
                // absent visibility is written visible, and a changeset of
                // -1, absent to a plain reader, is a dense 0.
                for c in &mut expected {
                    c.5 = c.5.or(Some(true));
                    if meta.changeset == Some(-1) {
                        c.2 = Some(0);
                    }
                }
            }
            let got: Vec<Claimed> = routed.elements().map(|e| claims_of(&e)).collect();
            assert_eq!(got, expected, "{meta:?}");

            let dense = node_ids(&routed).iter().all(|&(_, d)| d);
            match route {
                NodeRoute::Partial(columns) => {
                    assert!(dense, "{meta:?} must win dense in a run of {RUN}");
                    dense_shapes += 1;
                    for e in routed.elements() {
                        let crate::Element::DenseNode(n) = e else {
                            panic!("dense")
                        };
                        assert_eq!(n.info().expect("info").columns(), columns, "{meta:?}");
                        assert_eq!(n.tags().collect::<Vec<_>>(), [("k", "v")]);
                        assert_eq!((n.decimicro_lat()?, n.decimicro_lon()?), (10, 20));
                    }
                    assert!(smaller, "{meta:?}");
                    // A dense re-encode keeps the columns and the claims.
                    let mut again = BlockBuilder::new();
                    for e in routed.elements() {
                        let crate::Element::DenseNode(n) = e else {
                            panic!("dense")
                        };
                        let m = crate::owned::dense_node_metadata(&n)?;
                        again.add_node_dense(n.id(), 10, 20, n.tags(), m.as_ref());
                    }
                    let again = PrimitiveBlock::from_vec(again.take()?.expect("block").to_vec())?;
                    let reread: Vec<Claimed> = again.elements().map(|e| claims_of(&e)).collect();
                    assert_eq!(reread, expected, "re-encoded {meta:?}");
                }
                NodeRoute::Plain => assert!(node_ids(&routed).iter().all(|&(_, d)| !d)),
                NodeRoute::NoMeta | NodeRoute::Complete(_) => assert!(dense),
            }
        }
        assert!(dense_shapes > 0);
        Ok(())
    }

    /// The shapes the claim rule turns away, named.
    #[test]
    fn partial_shapes_whose_dense_claim_differs_stay_plain() {
        let versioned = PartialMetadata {
            version: Some(2),
            timestamp: Some(9),
            ..PartialMetadata::default()
        };
        let cases = [
            // A versioned slot claims visible true without its column.
            versioned,
            // A versioned slot claims a changeset of -1 as 0.
            PartialMetadata {
                changeset: Some(-1),
                visible: Some(true),
                ..versioned
            },
            // Below version 1 a zero uid reads as padding.
            PartialMetadata {
                uid: Some(0),
                ..PartialMetadata::default()
            },
            // Below version 1 an explicit empty user reads as padding.
            PartialMetadata {
                timestamp: Some(9),
                user: Some(""),
                ..PartialMetadata::default()
            },
            // Below version 1 a visible true is not claimed.
            PartialMetadata {
                timestamp: Some(9),
                visible: Some(true),
                ..PartialMetadata::default()
            },
        ];
        for meta in cases {
            assert!(matches!(meta.route(), NodeRoute::Plain), "{meta:?}");
        }
        let admitted = [
            PartialMetadata {
                visible: Some(true),
                ..versioned
            },
            PartialMetadata {
                timestamp: Some(9),
                uid: Some(4),
                user: Some("m"),
                visible: Some(false),
                ..PartialMetadata::default()
            },
            // Seconds whose millisecond scaling overflows: both encodings
            // claim the same refused timestamp, never dense padding.
            PartialMetadata {
                timestamp: Some(1 << 61),
                ..PartialMetadata::default()
            },
        ];
        for meta in admitted {
            assert!(matches!(meta.route(), NodeRoute::Partial(_)), "{meta:?}");
        }
    }

    /// A lone partial node is smaller plain, so it stays plain and joins
    /// the plain group around it; the dense form is taken only where it is
    /// smaller.
    #[test]
    fn a_lone_partial_node_stays_plain_when_plain_is_smaller() -> crate::Result<()> {
        let partial = PartialMetadata {
            version: Some(2),
            timestamp: Some(9),
            visible: Some(true),
            ..PartialMetadata::default()
        };
        let other = PartialMetadata {
            version: Some(2),
            ..PartialMetadata::default()
        };
        let mut bb = BlockBuilder::new();
        bb.add_node_partial(1, 0, 0, [], Some(&other));
        bb.add_node_partial(2, 0, 0, [], Some(&partial));
        bb.add_node_partial(3, 0, 0, [], Some(&other));
        let block = PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert_eq!(node_ids(&block), [(1, false), (2, false), (3, false)]);
        // One plain group: the optional node joined the pending one.
        assert_eq!(block.groups().count(), 1);

        // A run that wins dense between plain nodes keeps insertion order.
        let mut bb = BlockBuilder::new();
        bb.add_node_partial(1, 0, 0, [], Some(&other));
        for id in 2..30 {
            bb.add_node_partial(id, 0, 0, [], Some(&partial));
        }
        bb.add_node_partial(30, 0, 0, [], Some(&other));
        let block = PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        let ids = node_ids(&block);
        assert_eq!(ids.first(), Some(&(1, false)));
        assert!(ids[1..29].iter().all(|&(_, d)| d));
        assert_eq!(ids.last(), Some(&(30, false)));
        assert_eq!(
            ids.iter().map(|&(id, _)| id).collect::<Vec<_>>(),
            (1..=30).collect::<Vec<_>>()
        );
        Ok(())
    }

    /// Complete metadata is written exactly as `add_node` writes it, before
    /// and after an optional run, so complete-metadata output is unchanged.
    #[test]
    fn complete_partial_metadata_bytes_match_add_node() -> crate::Result<()> {
        let complete = PartialMetadata {
            version: Some(2),
            timestamp: Some(5),
            changeset: Some(6),
            uid: Some(7),
            user: Some("u"),
            visible: None,
        };
        let full = complete.complete().expect("complete");
        let mut a = BlockBuilder::new();
        let mut b = BlockBuilder::new();
        for id in 1..100 {
            a.add_node(id, 1, 2, [("k", "v")], Some(&full));
            b.add_node_partial(id, 1, 2, [("k", "v")], Some(&complete));
        }
        assert_eq!(a.take()?.map(<[u8]>::to_vec), b.take()?.map(<[u8]>::to_vec));
        Ok(())
    }

    /// The raw rewrite of uniform partial plain nodes goes dense with their
    /// columns, keeping claims and tags; a node with tag key index zero
    /// stays plain.
    #[test]
    fn raw_uniform_partial_nodes_go_dense() -> crate::Result<()> {
        let meta = PartialMetadata {
            version: Some(2),
            timestamp: Some(9),
            user: Some("m"),
            visible: Some(true),
            ..PartialMetadata::default()
        };
        let mut src = BlockBuilder::new();
        for id in 1..=30 {
            src.add_plain_node(id, 10, 20, [("a", "b")], Some(&meta));
        }
        let source = PrimitiveBlock::from_vec(src.take()?.expect("block").to_vec())?;
        let mut bb = BlockBuilder::new();
        bb.pre_seed_string_table(&source)?;
        for e in source.elements() {
            let crate::Element::Node(n) = e else {
                panic!("plain")
            };
            let raw = crate::owned::element_raw_partial_metadata(
                crate::ElementKind::Node,
                n.id(),
                &n.info(),
            )?;
            bb.add_node_raw_partial(n.id(), 10, 20, n.raw_tags(), raw.as_ref())?;
        }
        let out = PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert!(node_ids(&out).iter().all(|&(_, d)| d));
        let want: Vec<Claimed> = source.elements().map(|e| claims_of(&e)).collect();
        let got: Vec<Claimed> = out.elements().map(|e| claims_of(&e)).collect();
        assert_eq!(got, want);
        for e in out.elements() {
            let crate::Element::DenseNode(n) = e else {
                panic!("dense")
            };
            assert_eq!(n.tags().collect::<Vec<_>>(), [("a", "b")]);
        }

        let raw = RawPartialMetadata {
            version: Some(2),
            timestamp: Some(9),
            visible: Some(true),
            ..RawPartialMetadata::default()
        };
        let mut bb = BlockBuilder::new();
        bb.pre_seed_string_table(&source_table(&["", "v"]))?;
        for id in 1..=30 {
            bb.add_node_raw_partial(id, 0, 0, [(0, 1)].into_iter(), Some(&raw))?;
        }
        let out = PrimitiveBlock::from_vec(bb.take()?.expect("block").to_vec())?;
        assert!(node_ids(&out).iter().all(|&(_, d)| !d));
        Ok(())
    }

    /// Every node path leaves a node its bytes mark deleted out of the bbox
    /// claim, and only such a node, so the claim is the one a rescan of the
    /// block writes: the visible box as v4 beside a deleted node outside it,
    /// the all-records box (v3) when every node is deleted.
    #[test]
    fn every_node_path_claims_the_bbox_a_rescan_of_its_block_claims() -> crate::error::Result<()> {
        use crate::blob_meta::BlobBbox;
        const FAR: i32 = i32::MAX;
        let full = |visible| Metadata {
            version: 1,
            timestamp: 1,
            changeset: 1,
            uid: 1,
            user: "u",
            visible,
        };
        let raw_full = |visible| RawMetadata {
            version: 1,
            timestamp: 1,
            changeset: 1,
            uid: 1,
            user_sid: 1,
            visible,
            columns: crate::DenseColumns::ALL,
            zero_timestamp_claim: false,
        };
        // Path, then whether the first node is deleted too.
        for path in 0..6 {
            for all_deleted in [false, true] {
                let mut bb = BlockBuilder::new();
                bb.pre_seed_string_table(&source_table(&["", "u"]))?;
                for (id, lat, deleted) in [(1, 10, all_deleted), (2, FAR, true)] {
                    let visible = !deleted;
                    let partial = |uid: Option<i32>| PartialMetadata {
                        version: uid.is_none().then_some(1),
                        uid,
                        visible: Some(visible),
                        ..PartialMetadata::default()
                    };
                    let raw_partial = RawPartialMetadata {
                        uid: Some(0),
                        visible: Some(visible),
                        ..RawPartialMetadata::default()
                    };
                    match path {
                        0 => bb.add_node(id, lat, lat, [], Some(&full(visible))),
                        // An optional dense run, written dense or plain.
                        1 => bb.add_node_partial(id, lat, lat, [], Some(&partial(None))),
                        // Plain: a versionless uid 0 cannot go dense.
                        2 => bb.add_node_partial(id, lat, lat, [], Some(&partial(Some(0)))),
                        3 => bb.add_node_raw(
                            id,
                            lat,
                            lat,
                            std::iter::empty(),
                            Some(&raw_full(visible)),
                        )?,
                        4 => bb.add_node_raw_partial(
                            id,
                            lat,
                            lat,
                            std::iter::empty(),
                            Some(&RawPartialMetadata {
                                version: Some(1),
                                uid: None,
                                ..raw_partial
                            }),
                        )?,
                        _ => bb.add_node_raw_partial(
                            id,
                            lat,
                            lat,
                            std::iter::empty(),
                            Some(&raw_partial),
                        )?,
                    }
                }
                let owned = bb.take_owned()?.expect("block");
                let (scanned, _) = crate::blob_meta::try_scan_block_claims(&owned.bytes, false)?;
                let (scanned, _, _) = scanned.expect("one node index");
                assert_eq!(
                    owned.index, scanned,
                    "path {path}, all deleted {all_deleted}"
                );
                let expected = if all_deleted {
                    BlobBbox::new(10, FAR, 10, FAR)
                } else {
                    BlobBbox::new(10, 10, 10, 10).of_visible_records()
                };
                assert_eq!(
                    owned.index.bbox,
                    Some(expected),
                    "path {path}, all deleted {all_deleted}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn raw_rewrites_preserve_duplicate_and_empty_source_strings() {
        let mut strings = Vec::new();
        for value in ["", "key", "value", "key", "", "tail"] {
            protohoggr::encode_bytes_field_always(&mut strings, 1, value.as_bytes());
        }
        let mut bytes = Vec::new();
        encode_bytes_field(&mut bytes, 1, &strings);
        let source = PrimitiveBlock::from_vec(bytes).expect("valid source table");
        for kind in 0..4 {
            let mut bb = BlockBuilder::new();
            bb.pre_seed_string_table(&source).expect("pre-seed");
            let added = match kind {
                0 => bb.add_node_raw(1, 0, 0, [(3, 5), (1, 4)].into_iter(), None),
                1 => bb.add_way_raw_bytes(1, &[3, 1], &[5, 4], &[], None),
                2 => bb.add_way_raw_bytes_with_locations(1, &[3, 1], &[5, 4], &[], &[], &[], None),
                _ => bb.add_relation_raw_bytes(1, &[3, 1], &[5, 4], &[4], &[2], &[0], None),
            };
            added.expect("in-range raw indices");
            let bytes = bb.take().expect("encode raw rewrite").expect("one block");
            let output = PrimitiveBlock::from_vec(bytes.to_vec()).expect("valid output");
            let tagdata = bb.last_tagdata.as_deref().expect("tag key index");
            let tag_index =
                crate::blob_meta::TagIndex::deserialize(tagdata).expect("valid tag key index");
            assert_eq!(tag_index.keys().len(), 1);
            assert_eq!(tag_index.keys()[0].as_ref(), b"key");
            assert_eq!(output.string_table_len(), source.string_table_len());
            for i in 0..source.string_table_len() {
                assert_eq!(output.string_table_entry(i), source.string_table_entry(i));
            }
            let element = output.elements().next().expect("one element");
            let tags: Vec<_> = match element {
                crate::Element::DenseNode(node) => node.tags().collect(),
                crate::Element::Way(way) => way.tags().collect(),
                crate::Element::Relation(relation) => relation.tags().collect(),
                crate::Element::Node(_) => panic!("expected dense node"),
            };
            assert_eq!(tags, [("key", "tail"), ("key", "")]);
        }
    }

    /// Every `add_*` path refuses an element the block cannot take.
    ///
    /// These used to `assert!`, so a caller that skipped `can_add_*` panicked
    /// the thread. Each path is driven separately - eight copies of the guard
    /// exist, and one left as an assert would leave the other seven green -
    /// on a block of another kind. The public paths poison, and the refusal
    /// must reach both emit paths; the raw paths return it as their error and
    /// leave the block as it was, which then still encodes. The paired success
    /// is the first add on each fresh builder, which the refusal must not have
    /// disturbed: the message names the second element, not the first.
    #[test]
    fn every_add_path_refuses_a_block_of_another_kind() {
        let empty = std::iter::empty::<(&str, &str)>;
        let members = [MemberData {
            id: MemberId::Node(1),
            role: "",
        }];
        for path in 0..8 {
            let mut bb = BlockBuilder::new();
            // Seed a block of a kind the path under test does not add. The
            // raw paths need no pre-seeded table: the guard runs first.
            let held = if [2, 3, 4, 6].contains(&path) {
                bb.add_node(1, 0, 0, empty(), None);
                "nodes"
            } else {
                bb.add_way(1, empty(), &[1, 2], None);
                "ways"
            };
            let raw = match path {
                0 => {
                    bb.add_node(7, 0, 0, empty(), None);
                    None
                }
                1 => Some(bb.add_node_raw(7, 0, 0, std::iter::empty(), None)),
                2 => {
                    bb.add_way(7, empty(), &[1, 2], None);
                    None
                }
                3 => {
                    bb.add_way_with_locations(7, empty(), &[1], &[(0, 0)], None);
                    None
                }
                4 => Some(bb.add_way_raw_bytes(7, &[], &[], &[2], None)),
                5 => {
                    bb.add_relation(7, empty(), &members, None);
                    None
                }
                6 => Some(bb.add_way_raw_bytes_with_locations(7, &[], &[], &[2], &[0], &[0], None)),
                _ => Some(bb.add_relation_raw_bytes(7, &[], &[], &[0], &[2], &[0], None)),
            };
            let needle = format!(" 7 added to a block holding {held}");
            if let Some(raw) = raw {
                let msg = raw
                    .expect_err("a raw add the block cannot take is an error")
                    .to_string();
                assert!(
                    msg.contains(&needle),
                    "path {path}: the error must name the element and the held kind, got: {msg}"
                );
                assert!(
                    bb.take_owned().expect("unpoisoned").is_some(),
                    "path {path}: the held block still encodes"
                );
                continue;
            }
            let msg = match bb.take_owned() {
                Ok(_) => panic!("path {path}: a refused element must stop the block"),
                Err(e) => e.to_string(),
            };
            assert!(
                msg.contains(&needle),
                "path {path}: the error must name the element and the held kind, got: {msg}"
            );
            crate::test_support::assert_err_kind!(
                bb.take(),
                crate::ErrorKind::InvalidData { msg, .. } if msg.contains(&needle),
                "path {path}: take must refuse it too",
            );
        }
    }

    /// A source table of `strings` as a block with no elements.
    fn source_table(strings: &[&str]) -> PrimitiveBlock {
        let mut table = Vec::new();
        for s in strings {
            protohoggr::encode_bytes_field_always(&mut table, 1, s.as_bytes());
        }
        let mut bytes = Vec::new();
        encode_bytes_field(&mut bytes, 1, &table);
        PrimitiveBlock::from_vec(bytes).expect("valid source table")
    }

    /// A raw index is checked against the source table it was seeded from,
    /// not the table the diff's strings grew, on every field and in both
    /// orders (the diff's string before and after the copied element), and
    /// a refused add poisons the builder, so the block is never emitted.
    #[test]
    fn raw_indices_past_the_source_table_are_refused_after_growth() {
        let source = source_table(&["", "k", "v"]);
        let user = |user_sid| RawMetadata {
            version: 1,
            timestamp: 0,
            changeset: 0,
            uid: 0,
            user_sid,
            visible: true,
            columns: crate::DenseColumns::ALL,
            zero_timestamp_claim: false,
        };
        let mut info = Vec::new();
        for (field, value) in [(1u32, 1u64), (5, 3)] {
            protohoggr::encode_tag(&mut info, field, protohoggr::WIRE_VARINT);
            protohoggr::encode_varint(&mut info, value);
        }
        // The diff's element 1, of the case's kind; index 3 is the first
        // slot its strings take.
        let add_diff = |bb: &mut BlockBuilder, case: usize| {
            let tags = [("name", "new")];
            let members = [MemberData {
                id: MemberId::Node(1),
                role: "new",
            }];
            match case {
                0..=3 => bb.add_node(1, 0, 0, tags, None),
                4..=6 => bb.add_way(1, tags, &[1, 2], None),
                _ => bb.add_relation(1, tags, &members, None),
            }
        };
        for (subset, diff_first) in [(false, true), (false, false), (true, true), (true, false)] {
            for case in 0..8 {
                let mut bb = BlockBuilder::new();
                if subset {
                    // A subset seed checks against the source table the same
                    // way, whatever it took.
                    bb.pre_seed_subset_string_table(&source, &[true; 3])
                        .expect("pre-seed");
                } else {
                    bb.pre_seed_string_table(&source).expect("pre-seed");
                }
                if diff_first {
                    add_diff(&mut bb, case);
                }
                let (result, needle) = match case {
                    0 => (
                        bb.add_node_raw(2, 0, 0, [(3, 2)].into_iter(), None),
                        "node 2: tag key string index 3",
                    ),
                    1 => (
                        bb.add_node_raw(2, 0, 0, [(1, 3)].into_iter(), None),
                        "node 2: tag value string index 3",
                    ),
                    2 => (
                        bb.add_node_raw(2, 0, 0, [(1, 2)].into_iter(), Some(&user(3))),
                        "node 2: user name string index 3",
                    ),
                    3 => (
                        bb.add_node_raw(2, 0, 0, [(1, 2)].into_iter(), Some(&user(-1))),
                        "node 2: user name string index -1",
                    ),
                    4 => (
                        bb.add_way_raw_bytes(2, &[3], &[2], &[2], None),
                        "way 2: tag key string index 3",
                    ),
                    5 => (
                        bb.add_way_raw_bytes(2, &[1], &[3], &[2], None),
                        "way 2: tag value string index 3",
                    ),
                    6 => (
                        bb.add_way_raw_bytes(2, &[1], &[2], &[2], Some(&info)),
                        "way 2: user name string index 3",
                    ),
                    _ => (
                        bb.add_relation_raw_bytes(2, &[1], &[2], &[3], &[2], &[0], None),
                        "relation 2 member 0: role string index 3",
                    ),
                };
                let msg = result
                    .expect_err("an index past the source table")
                    .to_string();
                assert!(msg.contains(needle), "case {case}: got {msg}");
                if !diff_first {
                    add_diff(&mut bb, case);
                }
                let poisoned = bb.take().expect_err("a refused raw add poisons the block");
                assert!(
                    poisoned.to_string().contains(needle),
                    "case {case}: the poison carries the refusal, got {poisoned}"
                );
            }
        }
    }

    /// A subset seed carries only the slots it was given, interned by
    /// content, and every raw field reads back as the string its source
    /// index named: dense and plain node tags and users, way and relation
    /// keys, values, roles and `Info` users (the effective one, rewritten in
    /// place, every other `Info` byte kept), and a plain node's empty key.
    #[test]
    fn a_subset_seed_translates_every_raw_index_to_its_string() {
        use crate::Element;
        // Slot 1 is a large string nobody uses; 6 duplicates 2.
        let big = "x".repeat(1 << 16);
        let source = source_table(&["", &big, "k", "v", "alice", "role", "k", ""]);
        let mut used = [false; 8];
        for slot in [2, 3, 4, 5, 6, 7] {
            used[slot] = true;
        }
        let user = |user_sid| RawMetadata {
            version: 1,
            timestamp: 0,
            changeset: 0,
            uid: 7,
            user_sid,
            visible: true,
            columns: crate::DenseColumns::ALL,
            zero_timestamp_claim: false,
        };
        // version 1, a shadowed user 1 (dropped), an unknown field 9, the
        // effective user 4.
        let mut info = Vec::new();
        for (field, value) in [(1u32, 1u64), (5, 1), (9, 42), (5, 4)] {
            protohoggr::encode_tag(&mut info, field, protohoggr::WIRE_VARINT);
            protohoggr::encode_varint(&mut info, value);
        }
        let blocks: Vec<PrimitiveBlock> = (0..4)
            .map(|case| {
                let mut bb = BlockBuilder::new();
                bb.pre_seed_subset_string_table(&source, &used)
                    .expect("pre-seed");
                match case {
                    0 => bb.add_node_raw(1, 0, 0, [(6, 3), (2, 7)].into_iter(), Some(&user(4))),
                    1 => bb.add_node_raw_partial(
                        1,
                        0,
                        0,
                        [(0, 3)].into_iter(),
                        Some(&RawPartialMetadata {
                            version: Some(1),
                            user_sid: Some(4),
                            ..RawPartialMetadata::default()
                        }),
                    ),
                    2 => bb.add_way_raw_bytes(1, &[2, 6], &[3, 7], &[2], Some(&info)),
                    _ => bb.add_relation_raw_bytes(
                        1,
                        &[2],
                        &[3],
                        &[5, 5],
                        &[2, 2],
                        &[0, 0],
                        Some(&info),
                    ),
                }
                .expect("raw add");
                // A diff string joins the table behind the subset.
                let tags = [("k", "new")];
                match case {
                    0 | 1 => bb.add_node(2, 0, 0, tags, None),
                    2 => bb.add_way(2, tags, &[1], None),
                    _ => bb.add_relation(2, tags, &[], None),
                }
                PrimitiveBlock::from_vec(bb.take().unwrap().expect("block").to_vec()).unwrap()
            })
            .collect();
        for (case, block) in blocks.iter().enumerate() {
            assert!(
                (0..block.string_table_len()).all(|i| block.string_table_entry(i) != Some(&big)),
                "case {case}: the unused string stays out"
            );
            let element = block.elements().next().expect("the raw element");
            let (tags, user, roles) = element_strings(&element);
            if case == 3 {
                assert_eq!(roles, ["role", "role"], "case {case}");
            }
            let expected_tags: Vec<(String, String)> = match case {
                0 => vec![("k".into(), "v".into()), ("k".into(), String::new())],
                1 => vec![(String::new(), "v".into())],
                2 => vec![("k".into(), "v".into()), ("k".into(), String::new())],
                _ => vec![("k".into(), "v".into())],
            };
            assert_eq!(tags, expected_tags, "case {case}");
            assert_eq!(user.as_deref(), Some("alice"), "case {case}");
        }
        // The rewritten Info keeps its other fields' bytes, in order.
        let Some(Element::Way(w)) = blocks[2].elements().next() else {
            panic!("a way");
        };
        let alice = (0..blocks[2].string_table_len())
            .find(|&i| blocks[2].string_table_entry(i) == Some("alice"))
            .unwrap();
        let mut expected = Vec::new();
        for (field, value) in [(1u32, 1u64), (9, 42), (5, alice as u64)] {
            protohoggr::encode_tag(&mut expected, field, protohoggr::WIRE_VARINT);
            protohoggr::encode_varint(&mut expected, value);
        }
        assert_eq!(w.info_data(), Some(expected.as_slice()));
    }

    /// An element's tags, user and member roles, as strings.
    #[allow(clippy::type_complexity)]
    fn element_strings(
        element: &crate::Element<'_>,
    ) -> (Vec<(String, String)>, Option<String>, Vec<String>) {
        use crate::Element;
        let pairs = |tags: &mut dyn Iterator<Item = (&str, &str)>| -> Vec<(String, String)> {
            tags.map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
        };
        match element {
            Element::DenseNode(n) => (
                pairs(&mut n.tags()),
                n.info().map(|i| i.user().unwrap().to_owned()),
                Vec::new(),
            ),
            Element::Node(n) => (
                pairs(&mut n.tags()),
                n.info().user().transpose().unwrap().map(str::to_owned),
                Vec::new(),
            ),
            Element::Way(w) => (
                pairs(&mut w.tags()),
                w.info().user().transpose().unwrap().map(str::to_owned),
                Vec::new(),
            ),
            Element::Relation(r) => (
                pairs(&mut r.tags()),
                r.info().user().transpose().unwrap().map(str::to_owned),
                r.members().map(|m| m.role().unwrap().to_owned()).collect(),
            ),
        }
    }

    /// A plain node's tag with key index zero (the empty string) is written
    /// under the empty string's nonzero slot, since zero ends a dense node's
    /// tags, also when the source table holds nothing but slot zero.
    #[test]
    fn a_plain_node_empty_key_survives_the_dense_copy() {
        let mut bb = BlockBuilder::new();
        bb.pre_seed_string_table(&source_table(&[""]))
            .expect("pre-seed");
        bb.add_node_raw(1, 0, 0, [(0, 0)].into_iter(), None)
            .expect("in range");
        let bytes = bb.take().expect("encode").expect("one block");
        let block = PrimitiveBlock::from_vec(bytes.to_vec()).expect("valid output");
        let tags: Vec<_> = match block.elements().next().expect("one element") {
            crate::Element::DenseNode(n) => n.tags().collect(),
            _ => panic!("expected a dense node"),
        };
        assert_eq!(tags, [("", "")]);

        let source = source_table(&["", "v"]);
        let mut bb = BlockBuilder::new();
        bb.pre_seed_string_table(&source).expect("pre-seed");
        bb.add_node_raw(2, 0, 0, [(0, 1), (1, 0)].into_iter(), None)
            .expect("in range");
        let bytes = bb.take().expect("encode").expect("one block");
        let block = PrimitiveBlock::from_vec(bytes.to_vec()).expect("valid output");
        let nodes: Vec<(i64, Vec<(String, String)>)> = block
            .elements()
            .map(|e| match e {
                crate::Element::DenseNode(n) => (
                    n.id(),
                    n.tags()
                        .map(|(k, v)| (k.to_owned(), v.to_owned()))
                        .collect(),
                ),
                _ => panic!("expected a dense node"),
            })
            .collect();
        assert_eq!(
            nodes,
            [(
                2,
                vec![
                    (String::new(), "v".to_owned()),
                    ("v".to_owned(), String::new())
                ]
            )]
        );
    }

    /// The plain retry of a bare node writes a plain `Node` without `Info`
    /// under either seed: its tags read back as the strings their source
    /// indices named, a key index of zero stays zero (the empty key, which
    /// a dense node would move to a fresh slot), a subset seed moves the
    /// slots past the dropped string down, and the block's index and
    /// tagdata cover every node written.
    #[test]
    #[allow(clippy::type_complexity)]
    fn a_bare_plain_raw_node_keeps_its_strings_under_both_seeds() {
        let big = "x".repeat(1 << 12);
        let source = source_table(&["", &big, "k", "v"]);
        let used = [true, false, true, true];
        for subset in [false, true] {
            let mut bb = BlockBuilder::new();
            if subset {
                bb.pre_seed_subset_string_table(&source, &used)
                    .expect("pre-seed");
            } else {
                bb.pre_seed_string_table(&source).expect("pre-seed");
            }
            bb.add_node_raw_bare_plain(5, -20, 30, [(0, 3), (2, 3), (2, 0)].into_iter())
                .expect("in range");
            bb.add_node_raw_bare_plain(9, 40, -10, [(2, 3)].into_iter())
                .expect("in range");
            let owned = bb.take_owned().expect("encode").expect("one block");
            let block = PrimitiveBlock::from_vec(owned.bytes.clone()).expect("valid output");
            let has_big =
                (0..block.string_table_len()).any(|i| block.string_table_entry(i) == Some(&big));
            assert_eq!(has_big, !subset, "subset {subset}: the unused string");
            let (k_slot, v_slot) = if subset { (1, 2) } else { (2, 3) };
            let nodes: Vec<(i64, Vec<(u32, u32)>, Vec<(String, String)>)> = block
                .elements()
                .map(|e| match e {
                    crate::Element::Node(n) => {
                        assert!(n.info().version().is_none(), "no Info claimed");
                        (
                            n.id(),
                            n.raw_tags().collect(),
                            n.tags()
                                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                                .collect(),
                        )
                    }
                    _ => panic!("subset {subset}: expected a plain node"),
                })
                .collect();
            let s = |a: &str, b: &str| (a.to_owned(), b.to_owned());
            assert_eq!(
                nodes,
                [
                    (
                        5,
                        vec![(0, v_slot), (k_slot, v_slot), (k_slot, 0)],
                        vec![s("", "v"), s("k", "v"), s("k", "")]
                    ),
                    (9, vec![(k_slot, v_slot)], vec![s("k", "v")]),
                ],
                "subset {subset}"
            );
            assert_eq!(
                (owned.index.kind, owned.index.min_id, owned.index.max_id),
                (crate::ElementKind::Node, 5, 9),
                "subset {subset}"
            );
            assert_eq!(owned.index.count, 2, "subset {subset}");
            assert_eq!(
                owned.index.bbox,
                Some(crate::blob_meta::BlobBbox::new(-20, 40, -10, 30)),
                "subset {subset}"
            );
            let tagdata = owned.tagdata.as_deref().expect("tagged block has tagdata");
            let keys = crate::blob_meta::TagIndex::deserialize(tagdata)
                .expect("readable tagdata")
                .keys()
                .to_vec();
            assert_eq!(keys.len(), 2, "subset {subset}: keys {keys:?}");
            assert!(keys.iter().any(|k| k.is_empty()), "subset {subset}");
            assert!(keys.iter().any(|k| &**k == b"k"), "subset {subset}");
        }
    }

    /// A copied `Info` user is judged as the reader resolves it: the last
    /// varint user field wins, so an earlier bad one it overrides passes and
    /// a later bad one is refused; a user field of another wire type is not
    /// a user.
    #[test]
    fn a_raw_info_user_is_judged_by_its_last_varint_field() {
        use protohoggr::{WIRE_LEN, WIRE_VARINT, encode_tag, encode_varint};
        let source = source_table(&["", "u"]);
        let info = |users: &[u64], len_user: bool| {
            let mut info = Vec::new();
            encode_tag(&mut info, 1, WIRE_VARINT);
            encode_varint(&mut info, 1);
            for &user in users {
                encode_tag(&mut info, 5, WIRE_VARINT);
                encode_varint(&mut info, user);
            }
            if len_user {
                encode_tag(&mut info, 5, WIRE_LEN);
                encode_varint(&mut info, 1);
                info.push(9);
            }
            info
        };
        for (users, len_user, ok) in [
            (&[9, 1][..], false, true),
            (&[1, 9][..], false, false),
            (&[1][..], true, true),
            (&[(1 << 32) | 1][..], false, true),
        ] {
            let mut bb = BlockBuilder::new();
            bb.pre_seed_string_table(&source).expect("pre-seed");
            let added = bb.add_way_raw_bytes(1, &[], &[], &[2], Some(&info(users, len_user)));
            assert_eq!(added.is_ok(), ok, "users {users:?}, len_user {len_user}");
        }
    }

    /// Pre-seeding refuses a source table whose slot zero is not the empty
    /// string, and a builder holding elements.
    #[test]
    fn pre_seeding_refuses_a_nonempty_slot_zero_and_a_nonempty_builder() {
        let mut bb = BlockBuilder::new();
        crate::test_support::assert_err_kind!(
            bb.pre_seed_string_table(&source_table(&["x", "k"])),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("does not begin with the empty string")
        );
        crate::test_support::assert_err_kind!(
            bb.pre_seed_string_table(&source_table(&[])),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("does not begin with the empty string"),
        );
        bb.add_node(1, 0, 0, [("k", "v")], None);
        crate::test_support::assert_err_kind!(
            bb.pre_seed_string_table(&source_table(&["", "k"])),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("holding elements was pre-seeded"),
        );
        assert!(bb.take().expect("encode").is_some());
    }

    /// A flush with nothing to encode still ends the block: a pre-seeded
    /// table that took no element is gone, so the next pre-seed starts at
    /// slot one and a raw index names its own source string.
    #[test]
    fn an_empty_flush_clears_the_pre_seeded_table() {
        let first = source_table(&["", "gone", "one"]);
        let second = source_table(&["", "kept", "yes"]);
        let mut bb = BlockBuilder::new();
        bb.pre_seed_string_table(&first).expect("pre-seed");
        assert!(bb.take().expect("encode").is_none());
        assert!(!bb.is_pre_seeded(), "an empty flush resets the seed");
        bb.pre_seed_string_table(&second).expect("pre-seed");
        bb.add_node_raw(1, 0, 0, [(1, 2)].into_iter(), None)
            .expect("in range");
        let bytes = bb.take().expect("encode").expect("one block");
        let block = PrimitiveBlock::from_vec(bytes.to_vec()).expect("valid output");
        let tags: Vec<_> = match block.elements().next().expect("one element") {
            crate::Element::DenseNode(n) => n.tags().collect(),
            _ => panic!("expected a dense node"),
        };
        assert_eq!(tags, [("kept", "yes")]);
    }

    /// A full block refuses one more element of its own kind, and the
    /// refusal is sticky across a later legal block.
    #[test]
    fn a_full_block_refuses_the_next_element_and_stays_refused() {
        let cap = std::num::NonZeroUsize::new(2).expect("non-zero");
        let mut bb = BlockBuilder::with_element_cap_prealloc(cap, 2);
        bb.add_node(1, 0, 0, [("k", "v")], None);
        bb.add_node(2, 0, 0, [("k", "v")], None);
        assert!(!bb.can_add_node(), "fixture: the block is at its cap");
        bb.add_node(3, 0, 0, [("k", "v")], None);
        let msg = match bb.take() {
            Ok(_) => panic!("an over-cap block must not encode"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("node 3 added to a full block (2 element cap)"),
            "the error must name the element and the cap, got: {msg}"
        );
        // Sticky: the block is gone, and a fresh legal add cannot flush past
        // the refusal into a file with node 3 missing.
        bb.add_way(10, [("k", "v")], &[1, 2], None);
        crate::test_support::assert_err_kind!(
            bb.take_owned(),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("node 3 added to a full block"),
            "the refusal must survive",
        );
    }

    #[test]
    fn explicit_empty_dense_tag_key_round_trips() {
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 0, 0, [("", "value")], None);
        let bytes = bb.take().expect("encode node").expect("one block");
        let output = PrimitiveBlock::from_vec(bytes.to_vec()).expect("valid dense tags");
        let crate::Element::DenseNode(node) = output.elements().next().expect("one node") else {
            panic!("expected dense node");
        };
        assert_eq!(node.tags().collect::<Vec<_>>(), [("", "value")]);
    }

    /// A ref/location length mismatch must not reach the encoder.
    ///
    /// `encode_way_with_locations` zips the two slices, so the shorter one
    /// decides the way's node count: a way silently written with fewer refs
    /// than it has. Only a `debug_assert_eq!` stood between that and a
    /// release build. The assertion here is on the refusal to produce the
    /// block at all, not on any message the builder shares with another
    /// guard - the way count and the location count are strings only this
    /// check can produce.
    #[test]
    fn a_way_whose_refs_and_locations_disagree_never_reaches_a_block() {
        let mut bb = BlockBuilder::new();
        bb.add_way_with_locations(
            42,
            [("highway", "residential")],
            &[1, 2, 3],
            &[(10, 20), (30, 40)],
            None,
        );
        let err = bb
            .take()
            .expect_err("a way with 3 refs and 2 locations must not encode");
        let msg = err.to_string();
        assert!(
            msg.contains("way 42") && msg.contains("3 node ref(s) but 2 location(s)"),
            "the error must name the way and the two counts, got: {msg}"
        );

        // Sticky: the caller cannot flush past it into a later block.
        bb.add_node(1, 0, 0, [("k", "v")], None);
        crate::test_support::assert_err_kind!(
            bb.take(),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("3 node ref(s) but 2 location(s)"),
            "poison must survive reset - a builder that was handed an \
             unencodable element stays refused"
        );
    }

    /// `take_owned` must refuse a poisoned builder too.
    ///
    /// The poison doc promises "the next `take` / `take_owned` fails", and
    /// `take_owned` is the emit path production actually uses - the flush
    /// helper in `commands` and every `time_filter` flush go through it,
    /// while `take` is the borrowing convenience. Testing only `take`
    /// establishes nothing about the path that carries the data: if the
    /// guard had been placed in `take` rather than in the shared
    /// `encode_block`, every real writer would still have emitted the
    /// corrupt block and the existing tests would still be green.
    #[test]
    fn take_owned_refuses_a_poisoned_builder_as_well_as_take() {
        let mut bb = BlockBuilder::new();
        bb.add_way_with_locations(
            42,
            [("highway", "residential")],
            &[1, 2, 3],
            &[(10, 20)],
            None,
        );
        // `OwnedBlock` is not `Debug`, so unwrap the Result by hand.
        let msg = match bb.take_owned() {
            Ok(_) => panic!("take_owned must refuse a poisoned builder"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("way 42") && msg.contains("3 node ref(s) but 1 location(s)"),
            "take_owned must surface the same diagnosis as take, got: {msg}"
        );

        // The relation poison must reach `take_owned` as well - both setters
        // funnel through the same check, and that is the claim under test.
        let mut bb = BlockBuilder::new();
        let members = [MemberData {
            id: MemberId::Unknown(7, 99),
            role: "future",
        }];
        bb.add_relation(500, [("type", "multipolygon")], &members, None);
        crate::test_support::assert_err_kind!(
            bb.take_owned(),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("relation 500: member type 7"),
            "an unmodelled member type must not slip out through take_owned"
        );
    }

    /// Dropping a poisoned builder without finalizing it is cleanup, as on
    /// any `?` bail-out after bad input poisoned it: nothing panics, in a
    /// debug build either (a drop-time check used to, replacing the
    /// caller's error).
    #[test]
    fn a_poisoned_builder_dropped_without_a_take_is_cleanup() {
        let members = [MemberData {
            id: MemberId::Unknown(7, 99),
            role: "future",
        }];
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 0, 0, [("k", "v")], None);
        let mut other = BlockBuilder::new();
        other.add_relation(499, [("type", "route")], &[], None);
        other.add_relation(500, [("type", "multipolygon")], &members, None);
        drop(other);
        // A builder poisoned while empty, abandoned the same way.
        let mut empty = BlockBuilder::new();
        empty.add_relation(501, [("type", "route")], &members, None);
        assert!(empty.is_empty());
        drop(empty);
        // The unrelated builder is untouched by either drop.
        assert!(bb.take().expect("unpoisoned").is_some());
    }

    /// Passing counterpart: `take_owned` on a clean builder still yields a
    /// block. Without it, a regression that poisoned every builder would
    /// leave the refusal tests above green.
    #[test]
    fn take_owned_still_encodes_an_unpoisoned_builder() {
        let mut bb = BlockBuilder::new();
        bb.add_way_with_locations(
            42,
            [("highway", "residential")],
            &[1, 2, 3],
            &[(10, 20), (30, 40), (50, 60)],
            None,
        );
        assert!(
            bb.take_owned().unwrap().is_some(),
            "matched refs and locations must encode exactly as before"
        );
    }

    /// A builder kept across blocks (a worker's) lends the same bytes a
    /// fresh builder hands out owned, and does not pin an outlier block's
    /// buffers: a lent outlier's encode buffer is released when the lend
    /// ends, and after a block above the retention limit the next ordinary
    /// block leaves every buffer it grew within the limit again. An owned
    /// take after an outlier reserves no more than the limit for the next
    /// block either.
    #[test]
    fn a_reused_builder_lends_identical_bytes_and_releases_outliers() {
        use crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY as LIMIT;
        let big = "x".repeat(LIMIT + 1);
        let encode = |bb: &mut BlockBuilder, value: &str| {
            bb.add_way(7, [("note", value)], &[1, 2, 3], None);
        };

        let mut fresh = BlockBuilder::new();
        encode(&mut fresh, "small");
        let owned = fresh.take_owned().unwrap().unwrap();

        let mut kept = BlockBuilder::new();
        encode(&mut kept, &big);
        let lent_len = kept.lend_encoded(|lent| Ok(lent.bytes.len())).unwrap();
        assert!(lent_len.is_some_and(|len| len > LIMIT));
        assert!(
            kept.encode_buf.capacity() <= LIMIT,
            "a lent outlier is released once its borrower is done"
        );
        encode(&mut kept, "small");
        kept.lend_encoded(|lent| {
            assert_eq!(lent.bytes, owned.bytes.as_slice(), "same block bytes");
            assert_eq!(lent.tagdata, owned.tagdata.as_deref(), "same tagdata");
            assert_eq!(lent.index.count, owned.index.count);
            Ok(())
        })
        .unwrap()
        .unwrap();
        assert!(
            kept.encode_buf.capacity() <= LIMIT,
            "outlier encode buffer released"
        );
        assert!(
            kept.group_buf.capacity() <= LIMIT,
            "outlier group buffer released"
        );
        assert!(
            kept.elem_scratch.capacity() <= LIMIT,
            "outlier scratch released"
        );

        let mut owning = BlockBuilder::new();
        encode(&mut owning, &big);
        let outlier = owning.take_owned().unwrap().unwrap();
        assert!(outlier.bytes.len() > LIMIT);
        assert!(
            owning.encode_reserve <= LIMIT,
            "reservation capped at the limit"
        );
        encode(&mut owning, "small");
        let next = owning.take_owned().unwrap().unwrap();
        assert_eq!(next.bytes, owned.bytes, "an owned take after an outlier");
        assert!(
            owning.encode_reserve < 1024,
            "the reservation follows the last block"
        );
    }

    /// A relation member whose type has no enum value must not be encoded.
    ///
    /// `member_type_value` mapped `Unknown(_)` to 0, i.e. NODE. That writes a
    /// file that is valid PBF and semantically wrong: no reader, no
    /// `check --index`, no osmium cross-validation catches a member that
    /// changed kind. The rejection has to happen at the encode boundary.
    #[test]
    fn a_relation_member_with_no_enum_value_never_reaches_a_block() {
        let mut bb = BlockBuilder::new();
        let members = [
            MemberData {
                id: MemberId::Node(1),
                role: "outer",
            },
            MemberData {
                id: MemberId::Unknown(7, 99),
                role: "future",
            },
        ];
        bb.add_relation(500, [("type", "multipolygon")], &members, None);
        let err = bb
            .take()
            .expect_err("a member of type 7 must not be encoded as a node");
        let msg = err.to_string();
        assert!(
            msg.contains("relation 500") && msg.contains("member type 7"),
            "the error must name the relation and the unmodelled wire value, got: {msg}"
        );
    }

    /// The three modelled member types must still encode - the guard above
    /// must reject exactly `Unknown`, not relations in general.
    #[test]
    fn a_relation_with_only_modelled_member_types_still_encodes() {
        let mut bb = BlockBuilder::new();
        let members = [
            MemberData {
                id: MemberId::Node(1),
                role: "a",
            },
            MemberData {
                id: MemberId::Way(2),
                role: "b",
            },
            MemberData {
                id: MemberId::Relation(3),
                role: "c",
            },
        ];
        bb.add_relation(500, [("type", "multipolygon")], &members, None);
        assert!(
            bb.take().unwrap().is_some(),
            "node/way/relation members must encode as they always did"
        );
        assert_eq!(
            MemberId::Unknown(7, 99).member_type(),
            MemberType::Unknown(7),
            "fixture sanity: Unknown must survive the MemberId round-trip, \
             or the rejection test above proves nothing"
        );
    }

    /// The pre-allocation bound must clamp only the pre-allocation.
    ///
    /// `cap` is a policy - how many elements go in a block before it is
    /// flushed - and it lands verbatim in the output's blob sizes.
    /// `prealloc_bound` is an allocation ceiling and nothing else. Conflating
    /// them would not be a memory bug but a *format* bug: a builder whose cap
    /// had silently become the byte-derived bound would write blobs of a
    /// different size than the caller asked for, on some inputs and not
    /// others. The split shipped with no test at all, which is how a
    /// conflation would have reached a release unnoticed.
    fn cap(n: usize) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::new(n).expect("test caps are non-zero")
    }

    #[test]
    fn the_prealloc_bound_clamps_allocation_without_moving_the_cap() {
        // Bound far below the cap: the flush point must still be the cap.
        let mut bb = BlockBuilder::with_element_cap_prealloc(cap(5), 1);
        for id in 1..=5 {
            assert!(
                !bb.should_flush(),
                "the builder wanted to flush after {} elements with a cap of \
                 5, so the pre-allocation bound has been mistaken for the cap",
                id - 1
            );
            bb.add_node(id, 0, 0, [("k", "v")], None);
        }
        assert!(bb.should_flush(), "a cap of 5 must flush at 5 elements");

        // A bound of zero is still a legal request and must not panic or
        // collapse the cap.
        let mut bb = BlockBuilder::with_element_cap_prealloc(cap(2), 0);
        bb.add_node(1, 0, 0, [("k", "v")], None);
        assert!(!bb.should_flush());
        bb.add_node(2, 0, 0, [("k", "v")], None);
        assert!(bb.should_flush());

        // Paired counterpart: a bound above the cap changes nothing, so the
        // assertions above are about the clamp rather than about the cap
        // having been broken generally.
        let mut bb = BlockBuilder::with_element_cap_prealloc(cap(5), usize::MAX);
        for id in 1..=4 {
            bb.add_node(id, 0, 0, [("k", "v")], None);
        }
        assert!(!bb.should_flush());
        bb.add_node(5, 0, 0, [("k", "v")], None);
        assert!(bb.should_flush());
    }

    /// A cap no input can reach must not be pre-allocated.
    ///
    /// `repack --elements-per-blob N` takes N off the command line and builds
    /// one `BlockBuilder` per worker plus a central one. Before the bound
    /// existed, a single integer requested several unbounded allocations
    /// before a byte of input had been read. This constructs at the shape that
    /// used to abort the process and asserts the builder is merely empty.
    #[test]
    fn an_absurd_cap_does_not_allocate_absurdly() {
        let bb = BlockBuilder::with_element_cap_prealloc(cap(usize::MAX / 2), 64);
        assert!(
            !bb.should_flush(),
            "a fresh builder holds nothing regardless of its cap"
        );
    }

    #[test]
    fn tagdata_keeps_an_explicit_empty_tag_key() {
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 0, 0, [("", "value")], None);

        let block = bb.take_owned().unwrap().unwrap();
        let tagdata = block.tagdata.as_deref().expect("tagged block has tagdata");
        let tag_index = crate::blob_meta::TagIndex::deserialize(tagdata)
            .expect("builder tagdata must be readable");
        assert_eq!(tag_index.keys().len(), 1);
        assert!(
            tag_index.keys()[0].is_empty(),
            "an empty string is a real tag key when a tag uses it"
        );
    }

    fn packed_sint64(bytes: &[u8]) -> Vec<i64> {
        crate::read::wire::PackedSint64Iter::new(bytes).collect()
    }

    fn packed_sint32(bytes: &[u8]) -> Vec<i32> {
        crate::read::wire::PackedSint32Iter::new(bytes).collect()
    }

    #[test]
    fn dense_node_id_deltas_wrap_at_signed_boundaries() {
        let mut bb = BlockBuilder::new();
        bb.add_node(-1, 0, 0, [], None);
        bb.add_node(i64::MAX, 0, 0, [], None);

        assert_eq!(packed_sint64(&bb.dense.ids), [-1, i64::MIN]);
        assert!(bb.take().unwrap().is_some());
    }

    #[test]
    fn dense_metadata_deltas_wrap_at_signed_boundaries() {
        let mut bb = BlockBuilder::new();
        let first = Metadata {
            version: 1,
            timestamp: i64::MAX,
            changeset: i64::MAX,
            uid: i32::MAX,
            user: "first",
            visible: true,
        };
        let next = Metadata {
            version: 1,
            timestamp: -1,
            changeset: -1,
            uid: -1,
            user: "next",
            visible: true,
        };
        bb.add_node(1, 0, 0, [], Some(&first));
        bb.add_node(2, 0, 0, [], Some(&next));

        assert_eq!(packed_sint64(&bb.dense.timestamps), [i64::MAX, i64::MIN]);
        assert_eq!(packed_sint64(&bb.dense.changesets), [i64::MAX, i64::MIN]);
        assert_eq!(packed_sint32(&bb.dense.uids), [i32::MAX, i32::MIN]);
        assert!(bb.take().unwrap().is_some());
    }

    #[test]
    fn raw_dense_metadata_deltas_wrap_at_signed_boundaries() {
        let mut bb = BlockBuilder::new();
        let first = RawMetadata {
            version: 1,
            timestamp: i64::MAX,
            changeset: i64::MAX,
            uid: i32::MAX,
            user_sid: i32::MAX,
            visible: true,
            columns: crate::DenseColumns::ALL,
            zero_timestamp_claim: false,
        };
        let next = RawMetadata {
            version: 1,
            timestamp: -1,
            changeset: -1,
            uid: -1,
            user_sid: -1,
            visible: true,
            columns: crate::DenseColumns::ALL,
            zero_timestamp_claim: false,
        };
        bb.dense.push_metadata(&first);
        bb.dense.push_metadata(&next);

        assert_eq!(packed_sint64(&bb.dense.timestamps), [i64::MAX, i64::MIN]);
        assert_eq!(packed_sint64(&bb.dense.changesets), [i64::MAX, i64::MIN]);
        assert_eq!(packed_sint32(&bb.dense.uids), [i32::MAX, i32::MIN]);
        assert_eq!(packed_sint32(&bb.dense.user_sids), [i32::MAX, i32::MIN]);
    }

    /// A metadata-less node after signed-minimum metadata seals the run, so
    /// no transition delta back to zero is written and both read back.
    #[test]
    fn missing_dense_metadata_after_signed_minimum_seals_the_run() {
        let mut bb = BlockBuilder::new();
        let min_metadata = Metadata {
            version: 1,
            timestamp: i64::MIN,
            changeset: i64::MIN,
            uid: i32::MIN,
            user: "minimum",
            visible: true,
        };
        bb.add_node(1, 0, 0, [], Some(&min_metadata));
        bb.add_node(2, 0, 0, [], None);

        assert!(
            bb.dense.timestamps.is_empty(),
            "the second run has no DenseInfo"
        );
        let block = PrimitiveBlock::from_vec(bb.take().unwrap().unwrap().to_vec()).unwrap();
        let infos: Vec<_> = block
            .elements()
            .map(|e| match e {
                crate::Element::DenseNode(n) => n.info().map(|i| (i.changeset(), i.uid())),
                _ => panic!("dense"),
            })
            .collect();
        assert_eq!(infos, [Some((i64::MIN, i32::MIN)), None]);
    }
}
