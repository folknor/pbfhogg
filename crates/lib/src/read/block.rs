//! `HeaderBlock`, `PrimitiveBlock` and `PrimitiveGroup`s

use super::dense::DenseNodeIter;
use super::elements::{Element, Node, Relation, Way};
use super::wire::{
    WireBlock, WireBlockMeta, WireDenseInfo, WireDenseNodes, WireGroup, WireMessageIter, WireNode,
    WireRelation, WireWay,
};
use super::wire_schema::{header_bbox, header_block};
use crate::error::{
    Result, new_stringtable_index_out_of_bounds, new_stringtable_utf8, new_wire_error,
};
use bytes::Bytes;

/// The name of a feature that the header of a PBF declares.
///
/// The constants are the names pbfhogg knows. A name it does not know, as
/// another program's extension can have, is made from a `&str`.
// The constants own the spellings used by this crate. A check for the literals
// has to be scoped to feature declarations: wire fixtures and element
// diagnostics also contain some of these words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderFeature<'a>(&'a str);

impl<'a> HeaderFeature<'a> {
    /// Required feature identifying the OSM PBF schema version.
    pub const OSM_SCHEMA_V06: Self = Self("OsmSchema-V0.6");

    /// Required feature declaring dense node encoding.
    pub const DENSE_NODES: Self = Self("DenseNodes");

    /// Optional feature declaring `Sort.Type_then_ID` ordering.
    pub const SORT_TYPE_THEN_ID: Self = Self("Sort.Type_then_ID");

    /// Optional feature declaring inline way-node coordinates.
    pub const LOCATIONS_ON_WAYS: Self = Self("LocationsOnWays");

    /// Optional feature declaring BlobHeader field-5 way-member bitmaps.
    pub const WAY_MEMBERS_V1: Self = Self("pbfhogg.WayMembers-v1");

    /// Optional feature declaring Way field-20 shared-node pin bitmaps.
    pub const SHARED_NODE_PINS_V1: Self = Self("pbfhogg.SharedNodePins-v1");

    /// Required feature declaring element history metadata.
    pub const HISTORICAL_INFORMATION: Self = Self("HistoricalInformation");

    /// Return the feature name as it appears in an `OSMHeader`.
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

impl<'a, 'b> From<&'b str> for HeaderFeature<'a>
where
    'b: 'a,
{
    fn from(value: &'b str) -> Self {
        Self(value)
    }
}

// ---------------------------------------------------------------------------
// Wire-format protobuf message types for header parsing
// ---------------------------------------------------------------------------

/// Parsed HeaderBBox from a PBF header.
#[derive(Clone, Debug)]
pub(crate) struct WireHeaderBBox {
    pub left: i64,
    pub right: i64,
    pub top: i64,
    pub bottom: i64,
}

impl WireHeaderBBox {
    /// Parse one `HeaderBBox` message. Its four coordinates are `required`
    /// in osmformat.proto, so each must be present as a varint; a missing
    /// one (an empty message included, or a coordinate of another wire type,
    /// which is an unknown field) is refused rather than read as 0, as
    /// libosmium's `decode_header_bbox` refuses it. A coordinate repeated
    /// inside the one message keeps its last value, as protobuf and
    /// libosmium both read it.
    fn parse(data: &[u8]) -> Result<Self> {
        use super::wire::Cursor;
        let mut cursor = Cursor::new(data);
        let mut left: Option<i64> = None;
        let mut right: Option<i64> = None;
        let mut top: Option<i64> = None;
        let mut bottom: Option<i64> = None;

        while let Some((field, wire_type)) = cursor.read_tag()? {
            match (field, wire_type) {
                (header_bbox::LEFT, 0) => left = Some(cursor.read_sint64()?),
                (header_bbox::RIGHT, 0) => right = Some(cursor.read_sint64()?),
                (header_bbox::TOP, 0) => top = Some(cursor.read_sint64()?),
                (header_bbox::BOTTOM, 0) => bottom = Some(cursor.read_sint64()?),
                _ => cursor.skip_field(wire_type)?,
            }
        }

        match (left, right, top, bottom) {
            (Some(left), Some(right), Some(top), Some(bottom)) => Ok(WireHeaderBBox {
                left,
                right,
                top,
                bottom,
            }),
            _ => Err(new_wire_error(
                "HeaderBlock.bbox is missing a required coordinate",
            )),
        }
    }
}

/// The required features this parser implements. A header naming any other
/// is refused at parse: its blocks may mean something pbfhogg cannot read,
/// and a rewrite would rebuild the header without the requirement.
pub(crate) const SUPPORTED_REQUIRED_FEATURES: [&str; 3] = [
    HeaderFeature::OSM_SCHEMA_V06.as_str(),
    HeaderFeature::DENSE_NODES.as_str(),
    HeaderFeature::HISTORICAL_INFORMATION.as_str(),
];

/// Parsed HeaderBlock from protobuf wire format.
#[derive(Clone, Debug)]
pub(crate) struct WireHeaderBlock {
    pub bbox: Option<WireHeaderBBox>,
    pub required_features: Vec<String>,
    pub optional_features: Vec<String>,
    pub writingprogram: Option<String>,
    pub source: Option<String>,
    pub osmosis_replication_timestamp: Option<i64>,
    pub osmosis_replication_sequence_number: Option<i64>,
    pub osmosis_replication_base_url: Option<String>,
}

impl WireHeaderBlock {
    /// Parse a HeaderBlock from decompressed protobuf bytes.
    ///
    /// A required feature outside [`SUPPORTED_REQUIRED_FEATURES`] is refused
    /// here, so no decode of any kind admits a file whose blocks need a
    /// parser pbfhogg is not, as libosmium's `decode_header_block` refuses
    /// one. The match is exact; see DEVIATIONS.md "PBF decoding: required
    /// features are matched exactly".
    ///
    /// Fields are recognised by number and wire type together, as in the
    /// Blob envelope and element parsers and in libosmium's
    /// `decode_header_block`: a known number carrying another supported wire
    /// type is an unknown field and is skipped, so a length-delimited field
    /// 32 is not a replication timestamp. Invalid wire types are refused by
    /// `skip_field`.
    pub fn parse(data: &[u8]) -> Result<Self> {
        use super::wire::Cursor;
        let mut cursor = Cursor::new(data);
        let mut bbox: Option<WireHeaderBBox> = None;
        let mut required_features: Vec<String> = Vec::new();
        let mut optional_features: Vec<String> = Vec::new();
        let mut writingprogram: Option<String> = None;
        let mut source: Option<String> = None;
        let mut osmosis_replication_timestamp: Option<i64> = None;
        let mut osmosis_replication_sequence_number: Option<i64> = None;
        let mut osmosis_replication_base_url: Option<String> = None;

        while let Some((field, wire_type)) = cursor.read_tag()? {
            match (field, wire_type) {
                header_block::BBOX_TAG => {
                    // bbox: HeaderBBox submessage, at most once. Protobuf
                    // would merge a repeat field by field and libosmium
                    // keeps every occurrence as a list whose first entry is
                    // the box; the two disagree on any repeat, so a second
                    // occurrence, empty included, is refused. See
                    // DEVIATIONS.md "PBF decoding: the header bbox appears
                    // at most once, complete".
                    let sub_data = cursor.read_len_delimited()?;
                    if bbox.is_some() {
                        return Err(new_wire_error("HeaderBlock.bbox appears twice"));
                    }
                    bbox = Some(WireHeaderBBox::parse(sub_data)?);
                }
                header_block::REQUIRED_FEATURES_TAG => {
                    // required_features: repeated string
                    let bytes = cursor.read_len_delimited()?;
                    let s = String::from_utf8(bytes.to_vec())
                        .map_err(|_| new_wire_error("invalid UTF-8 in required_features"))?;
                    if !SUPPORTED_REQUIRED_FEATURES.contains(&s.as_str()) {
                        return Err(crate::error::new_unsupported_required_feature(s));
                    }
                    required_features.push(s);
                }
                header_block::OPTIONAL_FEATURES_TAG => {
                    // optional_features: repeated string
                    let bytes = cursor.read_len_delimited()?;
                    let s = String::from_utf8(bytes.to_vec())
                        .map_err(|_| new_wire_error("invalid UTF-8 in optional_features"))?;
                    optional_features.push(s);
                }
                header_block::WRITING_PROGRAM_TAG => {
                    // writingprogram: string
                    let bytes = cursor.read_len_delimited()?;
                    writingprogram = Some(
                        String::from_utf8(bytes.to_vec())
                            .map_err(|_| new_wire_error("invalid UTF-8 in writingprogram"))?,
                    );
                }
                header_block::SOURCE_TAG => {
                    // source: string
                    let bytes = cursor.read_len_delimited()?;
                    source = Some(
                        String::from_utf8(bytes.to_vec())
                            .map_err(|_| new_wire_error("invalid UTF-8 in source"))?,
                    );
                }
                header_block::REPLICATION_TIMESTAMP_TAG => {
                    // osmosis_replication_timestamp: int64
                    osmosis_replication_timestamp = Some(cursor.read_varint_i64()?);
                }
                header_block::REPLICATION_SEQUENCE_NUMBER_TAG => {
                    // osmosis_replication_sequence_number: int64
                    osmosis_replication_sequence_number = Some(cursor.read_varint_i64()?);
                }
                header_block::REPLICATION_BASE_URL_TAG => {
                    // osmosis_replication_base_url: string
                    let bytes = cursor.read_len_delimited()?;
                    osmosis_replication_base_url =
                        Some(String::from_utf8(bytes.to_vec()).map_err(|_| {
                            new_wire_error("invalid UTF-8 in replication_base_url")
                        })?);
                }
                _ => cursor.skip_field(wire_type)?,
            }
        }

        Ok(WireHeaderBlock {
            bbox,
            required_features,
            optional_features,
            writingprogram,
            source,
            osmosis_replication_timestamp,
            osmosis_replication_sequence_number,
            osmosis_replication_base_url,
        })
    }
}

/// A `HeaderBlock`. It contains metadata about following [`PrimitiveBlock`]s.
#[derive(Clone, Debug)]
pub struct HeaderBlock {
    header: WireHeaderBlock,
}

impl HeaderBlock {
    pub(crate) fn new(header: WireHeaderBlock) -> HeaderBlock {
        HeaderBlock { header }
    }

    /// Parse a HeaderBlock from decompressed protobuf bytes.
    pub(crate) fn parse_from_bytes(data: &[u8]) -> Result<HeaderBlock> {
        WireHeaderBlock::parse(data).map(HeaderBlock::new)
    }

    /// Returns the (optional) bounding box of the included features.
    #[allow(clippy::cast_precision_loss)]
    pub fn bbox(&self) -> Option<HeaderBBox> {
        self.header.bbox.as_ref().map(|bbox| HeaderBBox {
            left: (bbox.left as f64) * 1.0e-9,
            right: (bbox.right as f64) * 1.0e-9,
            top: (bbox.top as f64) * 1.0e-9,
            bottom: (bbox.bottom as f64) * 1.0e-9,
        })
    }

    /// The bounding box as stored: (left, right, top, bottom) in
    /// nanodegrees, exactly as the wire holds them.
    pub(crate) fn raw_bbox(&self) -> Option<(i64, i64, i64, i64)> {
        self.header
            .bbox
            .as_ref()
            .map(|b| (b.left, b.right, b.top, b.bottom))
    }

    /// Returns a list of required features that a parser needs to implement to parse the following
    /// [`PrimitiveBlock`]s. Every entry is one pbfhogg implements: a header
    /// naming any other fails to decode with
    /// [`ErrorKind::UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature).
    pub fn required_features(&self) -> &[String] {
        self.header.required_features.as_slice()
    }

    /// Returns a list of optional features that a parser can choose to ignore.
    pub fn optional_features(&self) -> &[String] {
        self.header.optional_features.as_slice()
    }

    /// Returns the name of the program that generated the file or `None` if unset.
    pub fn writing_program(&self) -> Option<&str> {
        self.header.writingprogram.as_deref()
    }

    /// Returns the header's `source` string (the data's origin), or `None`
    /// if unset.
    pub fn source(&self) -> Option<&str> {
        self.header.source.as_deref()
    }

    /// Returns the replication timestamp of the file, or `None` if unset.
    /// The timestamp is expressed in seconds since the UNIX epoch.
    pub fn osmosis_replication_timestamp(&self) -> Option<i64> {
        self.header.osmosis_replication_timestamp
    }

    /// Returns the replication sequence number of the file, or `None` if unset.
    pub fn osmosis_replication_sequence_number(&self) -> Option<i64> {
        self.header.osmosis_replication_sequence_number
    }

    /// Returns the replication base URL of the file, or `None` if unset.
    pub fn osmosis_replication_base_url(&self) -> Option<&str> {
        self.header.osmosis_replication_base_url.as_deref()
    }

    /// PBF optional feature string indicating entities are sorted by type then ID.
    pub const SORT_TYPE_THEN_ID: &str = HeaderFeature::SORT_TYPE_THEN_ID.as_str();

    /// Returns `true` if the header declares `Sort.Type_then_ID`.
    pub fn is_sorted(&self) -> bool {
        self.header
            .optional_features
            .iter()
            .any(|f| f == Self::SORT_TYPE_THEN_ID)
    }

    /// PBF optional feature string indicating ways contain inline node coordinates.
    pub const LOCATIONS_ON_WAYS: &str = HeaderFeature::LOCATIONS_ON_WAYS.as_str();

    /// Optional feature declaring BlobHeader field-5 way-member bitmaps.
    pub const WAY_MEMBERS_V1: &str = HeaderFeature::WAY_MEMBERS_V1.as_str();

    /// Optional feature declaring Way field-20 shared-node pin bitmaps.
    pub const SHARED_NODE_PINS_V1: &str = HeaderFeature::SHARED_NODE_PINS_V1.as_str();

    /// PBF required feature identifying the OSM schema version.
    pub const OSM_SCHEMA_V06: &str = HeaderFeature::OSM_SCHEMA_V06.as_str();

    /// PBF required feature declaring dense node encoding.
    pub const DENSE_NODES: &str = HeaderFeature::DENSE_NODES.as_str();

    /// PBF required feature string indicating history metadata (`visible`) may
    /// be present on elements.
    pub const HISTORICAL_INFORMATION: &str = HeaderFeature::HISTORICAL_INFORMATION.as_str();

    /// Returns `true` if the header declares `LocationsOnWays`.
    pub fn has_locations_on_ways(&self) -> bool {
        self.header
            .optional_features
            .iter()
            .any(|f| f == Self::LOCATIONS_ON_WAYS)
    }

    /// Returns `true` if the header declares `pbfhogg.WayMembers-v1`.
    pub fn has_way_members_v1(&self) -> bool {
        self.header
            .optional_features
            .iter()
            .any(|f| f == Self::WAY_MEMBERS_V1)
    }

    /// Returns `true` if the header declares `pbfhogg.SharedNodePins-v1`.
    pub fn has_shared_node_pins_v1(&self) -> bool {
        self.header
            .optional_features
            .iter()
            .any(|f| f == Self::SHARED_NODE_PINS_V1)
    }

    /// Returns `true` if the header declares `HistoricalInformation` as a
    /// required feature.
    pub fn has_historical_information(&self) -> bool {
        self.header
            .required_features
            .iter()
            .any(|f| f == Self::HISTORICAL_INFORMATION)
    }
}

/// A bounding box that is usually included in a [`HeaderBlock`].
/// The maximum precision of the coordinates is one nanodegree (10⁻⁹).
#[derive(Clone, Copy, Debug)]
pub struct HeaderBBox {
    /// left coordinate in degrees (minimum longitude)
    pub left: f64,
    /// right coordinate in degrees (maximum longitude)
    pub right: f64,
    /// top coordinate in degrees (maximum latitude)
    pub top: f64,
    /// bottom coordinate in degrees (minimum latitude)
    pub bottom: f64,
}

/// The element type(s) contained in a [`PrimitiveBlock`].
///
/// In well-formed sorted PBFs ([`Sort.Type_then_ID`](HeaderBlock::is_sorted)),
/// each block contains exactly one type. Unsorted or hand-crafted PBFs may
/// produce [`Mixed`](BlockType::Mixed). This is a label read from each
/// group's first field, not a kind test; see
/// [`PrimitiveBlock::element_kinds`] for the exact kinds a block holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockType {
    /// Block contains dense-encoded nodes (the common node encoding).
    DenseNodes,
    /// Block contains individually-encoded nodes (rare legacy format).
    Nodes,
    /// Block contains ways.
    Ways,
    /// Block contains relations.
    Relations,
    /// Block contains multiple element types across its groups.
    Mixed,
    /// Block contains no groups (empty block).
    Empty,
}

impl BlockType {
    /// Returns `true` if this block contains nodes (dense or non-dense).
    pub fn is_nodes(&self) -> bool {
        matches!(self, Self::DenseNodes | Self::Nodes)
    }

    /// Returns `true` if this block contains ways.
    pub fn is_ways(&self) -> bool {
        matches!(self, Self::Ways)
    }

    /// Returns `true` if this block contains relations.
    pub fn is_relations(&self) -> bool {
        matches!(self, Self::Relations)
    }
}

/// Classify a `PrimitiveGroup` by reading its first wire tag byte.
///
/// PrimitiveGroup field tags (all LEN-delimited, wire type 2):
///   field 1 = Node (0x0A), field 2 = DenseNodes (0x12),
///   field 3 = Way (0x1A), field 4 = Relation (0x22).
///
/// Cost: one byte read per group. No element parsing.
fn classify_group(data: &[u8]) -> BlockType {
    if data.is_empty() {
        return BlockType::Empty;
    }
    let tag_byte = data[0];
    let field = tag_byte >> 3;
    let wire_type = tag_byte & 0x07;
    if wire_type != 2 {
        return BlockType::Mixed; // unexpected wire type
    }
    match field {
        1 => BlockType::Nodes,
        2 => BlockType::DenseNodes,
        3 => BlockType::Ways,
        4 => BlockType::Relations,
        _ => BlockType::Mixed, // changeset (5) or unknown
    }
}

/// A `PrimitiveBlock`. It contains a sequence of groups.
///
/// # Zero-copy wire-format parsing
///
/// The block owns the decompressed bytes (`Bytes`) and contains a `WireBlock`
/// that borrows from them. The `WireBlock` stores only scalar values and byte
/// offset/length pairs - no `Vec<i64>` or `Vec<Bytes>` for packed fields.
/// Element iteration decodes packed varints on-the-fly from the buffer.
///
/// # Stringtable UTF-8 invariant
///
/// At construction (`BlockBuffer::project`, through `validate_block`), every entry in
/// the block's stringtable is validated with `std::str::from_utf8()`. This means all subsequent stringtable lookups
/// (`str_from_stringtable()`) can use `from_utf8_unchecked` - eliminating 16-48K
/// redundant UTF-8 validations per block (8000 elements × 2-6 tag lookups each).
///
/// # Why `PrimitiveBlock` does not implement `Clone`
///
/// No code in the crate needs to clone a `PrimitiveBlock`. For shared access, use
/// `Arc<PrimitiveBlock>` - a single atomic increment regardless of block size.
pub struct PrimitiveBlock {
    data: BlockData,
    /// The kinds of the elements the block holds, recorded by the
    /// construction-time validation pass.
    kinds: crate::element_kind::ElementKindSet,
    /// How many elements [`elements`](Self::elements) yields, counted by the
    /// same validation pass.
    element_count: u64,
    /// The census ticket of a block issued to the caller (`buffer`), set where
    /// a block leaves the library. Declared after `data`: a pooled buffer
    /// returns to its pool and records there, under the pool's permit, before
    /// the ticket retires.
    ticket: Option<crate::host::Ticket>,
}

/// Shared ownership for the full block and the scoped element projection.
struct BlockData {
    /// Keeps the decompressed bytes and inline tables alive and immutable.
    bytes: Bytes,
    wire: WireBlock<'static>,
}

impl BlockData {
    fn new(bytes: Bytes, meta: &WireBlockMeta) -> Self {
        let wire = WireBlock::from_inline(&bytes, meta);
        // SAFETY: the immutable backing bytes move into the same struct and
        // outlive all borrows of the wire view. Access to the view is confined
        // to this module and tied to a borrow of the owner.
        #[allow(clippy::transmute_undefined_repr)]
        let wire = unsafe { std::mem::transmute::<WireBlock<'_>, WireBlock<'static>>(wire) };
        Self { bytes, wire }
    }
}

impl std::fmt::Debug for PrimitiveBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrimitiveBlock")
            .field("groups", &self.data.wire.group_count())
            .field("stringtable_entries", &self.data.wire.stringtable.len())
            .field("granularity", &self.data.wire.granularity)
            .finish()
    }
}

impl PrimitiveBlock {
    /// Assemble a fully validated block whose offset tables are already inline.
    fn assemble(
        bytes: Bytes,
        meta: &WireBlockMeta,
        kinds: crate::element_kind::ElementKindSet,
        element_count: u64,
    ) -> PrimitiveBlock {
        PrimitiveBlock {
            data: BlockData::new(bytes, meta),
            kinds,
            element_count,
            ticket: None,
        }
    }

    /// This block, issued to the caller of a block API under `invocation`:
    /// counted in its census as a `buffer` until it is dropped. Idempotent.
    pub(crate) fn issued(mut self, invocation: &crate::host::Recorder) -> Self {
        if self.ticket.is_none() {
            self.ticket = Some(invocation.ticket(crate::host::Kind::Buffer));
        }
        self
    }

    /// Walk the block in [`elements`](Self::elements) order, building only what
    /// is wanted. `keep` is shown every node and the ones it selects go to
    /// `visit`; every way and relation goes to `visit`. Without `metadata`, a
    /// dense node is built without its `DenseInfo`, as
    /// [`elements_skip_metadata`](Self::elements_skip_metadata) builds it. An
    /// error from either closure ends the walk at once and is returned; the
    /// walk has none of its own.
    pub(crate) fn visit_elements<'a, E>(
        &'a self,
        metadata: bool,
        mut keep: impl FnMut(super::dense::NodeRow) -> std::result::Result<bool, E>,
        mut visit: impl FnMut(Element<'a>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let wire = &self.data.wire;
        for i in 0..wire.group_count() {
            let group = WireGroup::new(wire.group(i));
            if let Some(dense) = validated_dense(&group) {
                super::dense::visit_kept(wire, dense, metadata, &mut keep, &mut |node| {
                    visit(Element::DenseNode(node))
                })?;
            }
            for data in group.nodes() {
                let node = validated(WireNode::parse(data), "Node");
                let row = super::dense::NodeRow {
                    id: node.id,
                    raw_lat: node.lat,
                    raw_lon: node.lon,
                    tagged: !node.keys_data.is_empty(),
                };
                if keep(row)? {
                    visit(Element::Node(Node::new(wire, node)))?;
                }
            }
            for data in group.ways() {
                visit(Element::Way(Way::new(
                    wire,
                    validated(WireWay::parse(data), "Way"),
                )))?;
            }
            for data in group.relations() {
                visit(Element::Relation(Relation::new(
                    wire,
                    validated(WireRelation::parse(data), "Relation"),
                )))?;
            }
        }
        Ok(())
    }

    /// Refuse this block when `claim` names a kind and the block holds an
    /// element of another: the run believed the claim to route the blob, so
    /// an off-kind element is one that run would silently drop or never see.
    /// One compare when the block agrees. The caller locates the error at
    /// the blob.
    #[inline]
    pub(crate) fn refuse_foreign_kind(&self, claim: Option<crate::ElementKind>) -> Result<()> {
        self.kinds.refuse_under(claim)
    }

    /// The exact set of element kinds [`elements`](Self::elements) yields,
    /// recorded by the validation every block passes at construction, so
    /// reading it costs nothing and walks nothing. This is the kind test;
    /// [`block_type`](Self::block_type) is only a label. A block of one
    /// kind has [`ElementKindSet::single`](crate::ElementKindSet::single) set, whatever its groups' first
    /// fields say (dense beside plain node groups, an empty dense group
    /// beside ways); a block holding changeset or unknown groups alone has
    /// the empty set.
    #[must_use]
    #[inline]
    pub fn element_kinds(&self) -> crate::ElementKindSet {
        self.kinds
    }

    /// How many elements [`elements`](Self::elements) yields: one per plain
    /// node, way and relation and one per dense ID, counted when the block
    /// was validated, so it is the decoded count, never a blob's claim.
    #[inline]
    pub(crate) fn element_count(&self) -> u64 {
        self.element_count
    }

    /// Parse a `PrimitiveBlock` from decompressed protobuf bytes, inlining
    /// string table entries and group ranges into the buffer itself. Zero
    /// separate heap allocations beyond the buffer.
    ///
    /// This takes an owned `Vec<u8>` rather than `Bytes` because the buffer is
    /// extended in place with the inline entry data; a `Bytes` would have to be
    /// copied first. The former public constructor `new(Bytes)` did exactly
    /// that copy - a full decompressed-block memcpy, ~1.4 MB per block - and
    /// every internal caller had already been migrated off it. Callers holding
    /// `Bytes` should decompress into a `Vec` instead of converting.
    ///
    /// # Errors
    ///
    /// Returns `ErrorKind::StringtableUtf8` if any stringtable entry contains
    /// invalid UTF-8 bytes. Returns `ErrorKind::WireFormat` if the protobuf
    /// wire format is invalid or a group fails structural validation, and
    /// for a buffer longer than 256 MiB, the largest payload the block's
    /// `u32` offset tables can address. That is the decoder's limit, not the
    /// PBF format's: a decoded blob is capped at
    /// [`MAX_BLOB_MESSAGE_SIZE`](crate::MAX_BLOB_MESSAGE_SIZE) before
    /// it gets here.
    ///
    /// This eliminates the cross-thread `Box<[(u32, u32)]>` retention that caused
    /// 25+ GB OOM at Europe scale (520K blocks) with the pipelined reader.
    /// The temp Vecs during parsing are allocated and freed on the calling thread.
    ///
    /// The buffer is extended with inline entry data. After conversion to `Bytes`,
    /// the block references both the protobuf data and the appended entries.
    pub fn from_vec(buffer: Vec<u8>) -> Result<PrimitiveBlock> {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        BlockBuffer::new(buffer, None, &mut st, &mut gr, None).block()
    }

    /// [`from_vec`](Self::from_vec) with `projection` called on each way as
    /// construction validates it (see [`WayProjection`] for the order and
    /// the provisional contract). Accepts and refuses exactly the buffers
    /// `from_vec` does, with the same errors; returns the projection with
    /// the block only when the block is accepted.
    ///
    /// # Errors
    ///
    /// As [`from_vec`](Self::from_vec).
    pub fn from_vec_projecting<P: WayProjection>(
        buffer: Vec<u8>,
        projection: P,
    ) -> Result<(P, PrimitiveBlock)> {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let (adapter, validated) =
            BlockBuffer::new(buffer, None, &mut st, &mut gr, None).project(|fields, _| {
                WayProjectionAdapter {
                    inner: projection,
                    granularity: i64::from(fields.granularity),
                    lat_offset: fields.lat_offset,
                    lon_offset: fields.lon_offset,
                }
            })?;
        Ok((adapter.inner, validated.into_block()))
    }

    /// Returns the size of the decompressed protobuf payload in bytes.
    ///
    /// This is the raw decompressed data backing this block - useful for
    /// byte-budget accounting in batched processing pipelines. When inline
    /// entries are used, returns the original protobuf size (not the extended
    /// buffer).
    pub fn decompressed_size(&self) -> usize {
        self.data.wire.proto_len as usize
    }

    /// The block's coordinate framing as `(granularity, lat_offset,
    /// lon_offset)`: a coordinate is `offset + granularity * raw`
    /// nanodegrees. `(100, 0, 0)` unless the block declares otherwise.
    /// For writers that copy raw coordinate bytes and must know whether the
    /// output block's (default) framing reads them the same way.
    pub(crate) fn coord_framing(&self) -> (i32, i64, i64) {
        (
            self.data.wire.granularity,
            self.data.wire.lat_offset,
            self.data.wire.lon_offset,
        )
    }

    /// The block's `date_granularity` (milliseconds per raw timestamp unit,
    /// 1000 unless the block declares otherwise). For writers that copy raw
    /// `Info` bytes.
    pub(crate) fn date_granularity(&self) -> i32 {
        self.data.wire.date_granularity
    }

    /// Returns the element type contained in this block.
    ///
    /// Inspects only the first protobuf field tag of each group - typically a
    /// single byte read per group. No elements are decoded.
    ///
    /// In sorted PBFs, each block is single-type, so this returns one of
    /// [`DenseNodes`](BlockType::DenseNodes), [`Nodes`](BlockType::Nodes),
    /// [`Ways`](BlockType::Ways), or [`Relations`](BlockType::Relations).
    /// For unsorted files where groups contain different types, returns
    /// [`Mixed`](BlockType::Mixed).
    ///
    /// `Mixed` also stands for a group this classifier cannot name: a
    /// changeset group (field 5), an unknown field or an unexpected wire type.
    /// Dense plus plain node groups are `Mixed` too though they hold one kind.
    /// So `Mixed` is "look at the elements", never evidence of several kinds.
    /// Nor is any other label evidence of one: a group is named by its
    /// first field only, so a `Ways` group can also hold relations, and an
    /// empty dense message in front of ways labels the block as nodes. This
    /// is not a kind test; [`element_kinds`](Self::element_kinds) is.
    ///
    /// Empty groups carry no elements and are neutral: an empty group beside
    /// a way group is a way block, not a mixed one. A block whose groups are
    /// all empty (or that has none) is [`Empty`](BlockType::Empty).
    pub fn block_type(&self) -> BlockType {
        let mut result: Option<BlockType> = None;
        for i in 0..self.data.wire.group_count() {
            let group_data = self.data.wire.group(i);
            let group_type = classify_group(group_data);
            if group_type == BlockType::Empty {
                continue;
            }
            match result {
                None => result = Some(group_type),
                Some(prev) if prev == group_type => {} // same type, continue
                Some(_) => return BlockType::Mixed,
            }
        }
        result.unwrap_or(BlockType::Empty)
    }

    /// Returns an iterator over the elements in this `PrimitiveBlock`: groups
    /// in turn, and within a group its dense nodes, plain nodes, ways, then
    /// relations. A group the format says holds one kind but which carries
    /// several element fields is read in that kind order, not in its field
    /// order; each field's own elements keep their wire order.
    // wontfix(name-iter-convention): elements() is more descriptive than iter() here;
    // BlockElementsIter name matches established osmpbf public API.
    pub fn elements(&self) -> BlockElementsIter<'_> {
        BlockElementsIter::new(&self.data.wire)
    }

    /// Elements at rows the caller walked to, with metadata, as
    /// [`elements`](Self::elements) yields them.
    pub(crate) fn row_elements(&self) -> RowElements<'_> {
        RowElements::new(&self.data.wire, true)
    }

    /// Name a row of this block that [`elements`](Self::elements) yielded,
    /// so its content can be rebuilt later by [`attach`](Self::attach)
    /// without walking the rows before it. `record` is the plain message
    /// the iterator parsed ([`BlockElementsIter::next_with_record`]), unused for a
    /// dense node, whose sums and tag run the element already holds.
    pub(crate) fn detach(&self, element: &Element<'_>, record: &[u8]) -> DetachedRow {
        match element {
            Element::DenseNode(node) => {
                let (sums, tags) = node.located_parts();
                DetachedRow::Dense {
                    sums,
                    tags: Span::of(tags),
                }
            }
            Element::Node(_) => DetachedRow::Node(Span::of(record)),
            Element::Way(_) => DetachedRow::Way(Span::of(record)),
            Element::Relation(_) => DetachedRow::Relation(Span::of(record)),
        }
    }

    /// The content of a row [`detach`](Self::detach) named on this same
    /// block, as [`elements`](Self::elements) yields it but without
    /// metadata: a dense node carries no `DenseInfo` and a plain record
    /// loses its `Info`. A caller needing the version carries it beside.
    pub(crate) fn attach(&self, row: DetachedRow) -> Result<Element<'_>> {
        let block = &self.data.wire;
        let payload = self.payload();
        let reparsed = || crate::error::Error::internal("detached row no longer parses");
        Ok(match row {
            DetachedRow::Dense { sums, tags } => Element::DenseNode(
                super::dense::DenseNode::located(block, sums, tags.in_blob(payload)?, None),
            ),
            DetachedRow::Node(span) => {
                let mut node = WireNode::parse(span.in_blob(payload)?).map_err(|_| reparsed())?;
                node.info_data = None;
                Element::Node(Node::new(block, node))
            }
            DetachedRow::Way(span) => {
                let mut way = WireWay::parse(span.in_blob(payload)?).map_err(|_| reparsed())?;
                way.info_data = None;
                Element::Way(Way::new(block, way))
            }
            DetachedRow::Relation(span) => {
                let mut relation =
                    WireRelation::parse(span.in_blob(payload)?).map_err(|_| reparsed())?;
                relation.info_data = None;
                Element::Relation(Relation::new(block, relation))
            }
        })
    }

    /// Original protobuf bytes before the appended reader tables.
    pub(crate) fn payload(&self) -> &[u8] {
        &self.data.bytes[..self.data.wire.proto_len as usize]
    }

    /// Bounds of an accepted, single-kind block in element-walk order.
    /// A backwards ID leaves the block for the streaming cursor to refuse
    /// when it reaches that row.
    pub(crate) fn ordered_bounds(&self, filter: crate::owned::TypeFilter) -> Option<(u64, u64)> {
        use crate::ElementKind;

        let kind = self
            .element_kinds()
            .single()
            .filter(|&kind| filter.admits(kind))?;
        let mut first = None;
        let mut last = 0;
        let mut ordered = |id| {
            let key = crate::osm_id::osm_id_ordinal(id);
            first.get_or_insert(key);
            key >= std::mem::replace(&mut last, key)
        };
        for group in self.groups() {
            let group_ordered = match kind {
                ElementKind::Node => {
                    let dense = validated_dense(&group.group)
                        .map(|dense| super::elements::WayRefIter::delta_decoded(dense.id_data));
                    dense
                        .into_iter()
                        .flatten()
                        .chain(group.nodes().map(|node| node.id()))
                        .all(&mut ordered)
                }
                ElementKind::Way => group.ways().map(|way| way.id()).all(&mut ordered),
                ElementKind::Relation => group.relations().map(|rel| rel.id()).all(&mut ordered),
            };
            if !group_ordered {
                return None;
            }
        }
        first.map(|first| (first, last))
    }

    /// Returns an iterator over the elements in this `PrimitiveBlock`,
    /// skipping metadata (version, timestamp, changeset, uid, user) for
    /// dense nodes. Use this for scan-only passes that only need IDs,
    /// coordinates, refs, and tags.
    pub fn elements_skip_metadata(&self) -> BlockElementsIter<'_> {
        BlockElementsIter::new_skip_metadata(&self.data.wire)
    }

    /// Returns the number of entries in this block's string table.
    pub fn string_table_len(&self) -> usize {
        self.data.wire.stringtable.len()
    }

    /// Returns the string at the given string table index, or `None` if out of bounds.
    ///
    /// Index 0 is conventionally the empty string (writers put it there, as
    /// the dense end-of-tags marker), but construction does not require it:
    /// the entry is returned as the file stores it. Entries were validated as
    /// UTF-8 at construction time.
    pub fn string_table_entry(&self, index: usize) -> Option<&str> {
        self.data.wire.stringtable.get(index).map(|bytes| {
            // SAFETY: All stringtable entries were validated as UTF-8 in
            // validate_block, which every constructor funnels through
            // (BlockBuffer::project), and the appended table this reads
            // addresses exactly the validated entries because that scan
            // refuses a payload over `wire::MAX_BLOCK_BYTES`, the bound under
            // which no table position wraps. The PrimitiveBlock struct does
            // not expose any mutable access to the underlying buffer.
            unsafe { std::str::from_utf8_unchecked(bytes) }
        })
    }

    /// Returns an iterator over the groups in this `PrimitiveBlock`.
    pub fn groups(&self) -> GroupIter<'_> {
        GroupIter::new(&self.data.wire)
    }

    /// One kind's elements, with metadata, in [`elements`](Self::elements)
    /// order, for a caller that reaches a position within the kind: the rows
    /// before it are passed without being built, and other kinds are never
    /// built at all.
    pub(crate) fn kind_elements(&self, kind: crate::ElementKind) -> KindElements<'_> {
        KindElements {
            groups: self.groups(),
            kind,
            current: None,
        }
    }

    /// Element counts by kind (node, way, relation), from the block's
    /// validated element count when it holds one kind and from framing
    /// otherwise; no element is built.
    pub(crate) fn kind_counts(&self) -> Result<[usize; 3]> {
        let mut counts = [0; 3];
        let kinds = self.element_kinds();
        if let Some(kind) = kinds.single() {
            counts[usize::from(kind.ordinal())] = usize::try_from(self.element_count())
                .map_err(|_| crate::error::Error::internal("block element count exceeds usize"))?;
        } else if !kinds.is_empty() {
            for group in self.groups() {
                for kind in [
                    crate::ElementKind::Node,
                    crate::ElementKind::Way,
                    crate::ElementKind::Relation,
                ] {
                    counts[usize::from(kind.ordinal())] +=
                        group.kind_count(kind).map_err(|_| {
                            crate::error::Error::internal(
                                "validated dense ID column failed to count",
                            )
                        })?;
                }
            }
        }
        Ok(counts)
    }

    /// Calls the given closure on each element, in the same order as
    /// [`elements`](Self::elements): groups in turn, and within a group its
    /// dense nodes, plain nodes, ways, then relations, whatever the group's
    /// field order (see DEVIATIONS.md, "PBF decoding: a group holding several
    /// element fields is read in kind order").
    pub fn for_each_element<F>(&self, mut f: F)
    where
        F: for<'a> FnMut(Element<'a>),
    {
        for group in self.groups() {
            for dnode in group.dense_nodes() {
                f(Element::DenseNode(dnode));
            }
            for node in group.nodes() {
                f(Element::Node(node));
            }
            for way in group.ways() {
                f(Element::Way(way));
            }
            for relation in group.relations() {
                f(Element::Relation(relation));
            }
        }
    }
}

/// Count the values in a packed varint array, rejecting exactly the arrays
/// that the packed iterators would stop decoding early.
///
/// Every packed iterator reads through `protohoggr::Cursor::read_varint` and
/// turns its error into an end of iteration, so the parallel-array checks
/// built on this count are only worth anything if this accepts precisely what
/// repeated `read_varint` consumes in full. That decoder refuses three shapes:
/// an array that ends mid-varint, a tenth byte with any bit set above the
/// lowest (payload past 64 bits, or a continuation bit), and so anything
/// longer than ten bytes. A plain count of terminal bytes, which this used to
/// be, catches only the first: a ten-byte varint ending in `0x02` counted as
/// one value here and decoded as none, so a "validated" dense group yielded
/// one node fewer than its id count, and the independently decoded columnar
/// arrays could pair an id with another node's coordinates.
///
/// Byte `i` of a varint (zero-based) is accepted as-is for `i < 9` and must be
/// at most `1` at `i == 9`. Overlong encodings that stay within ten bytes are
/// accepted, as the decoder accepts them, and so are sign-extended ten-byte
/// negative `int32` values. This is a byte scan, not a decode - no value is
/// reconstructed. `packed_varint_count_matches_read_varint` pins the
/// equivalence against the decoder itself.
///
/// The tenth-byte rule needs a position within the varint, and carrying one
/// per byte makes the loop serial: it cost 15-19 % of single-threaded planet
/// decode (see "Packed varint count" in `reference/performance/read-pipeline.md`). So the
/// common case runs eight bytes at a time: terminal bytes are counted with one
/// mask and popcount per word, and the only state carried between words is
/// the length of the continuation run at the word's end. Without a run of
/// nine continuation bytes no varint reaches a tenth byte, so every terminal
/// byte ends a legal varint and the array is valid iff it does not end
/// mid-varint. An array that holds such a run - never one a PBF writer
/// emits - is judged by the exact per-byte scan instead.
#[inline]
pub(crate) fn packed_varint_count(data: &[u8]) -> Result<usize> {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let (words, tail) = data.as_chunks::<8>();
    let mut count = 0usize;
    // Continuation bytes at the end of everything scanned so far, capped at 9.
    let mut run = 0u32;
    let mut long_run = false;
    for word in words {
        // Bit 7 of byte k set iff byte k is terminal (slice order, little-endian).
        let terminals = !u64::from_le_bytes(*word) & HIGH;
        count += terminals.count_ones() as usize;
        // Continuation bytes before the word's first terminal (8 if none).
        let lead = terminals.trailing_zeros() / 8;
        long_run |= run + lead >= 9;
        run = if terminals == 0 {
            (run + 8).min(9)
        } else {
            terminals.leading_zeros() / 8
        };
    }
    for &b in tail {
        if b & 0x80 == 0 {
            count += 1;
            run = 0;
        } else {
            run += 1;
            long_run |= run >= 9;
        }
    }
    if long_run {
        return packed_varint_count_exact(data);
    }
    if run != 0 {
        return Err(truncated_packed_varint_err());
    }
    Ok(count)
}

/// The per-byte form of [`packed_varint_count`], for arrays holding a run of
/// nine or more continuation bytes.
#[cold]
#[inline(never)]
fn packed_varint_count_exact(data: &[u8]) -> Result<usize> {
    let mut count = 0usize;
    // Index of the current byte within its varint.
    let mut pos = 0u8;
    for &b in data {
        if pos == 9 {
            if b > 1 {
                return Err(overlong_varint_err());
            }
            count += 1;
            pos = 0;
        } else if b & 0x80 == 0 {
            count += 1;
            pos = 0;
        } else {
            pos += 1;
        }
    }
    if pos != 0 {
        return Err(truncated_packed_varint_err());
    }
    Ok(count)
}

#[cold]
#[inline(never)]
fn truncated_packed_varint_err() -> crate::error::Error {
    new_wire_error("packed varint array ends mid-varint")
}

/// A varint that runs past ten bytes or carries payload past bit 63 - one the
/// decoder refuses, which the packed iterators would turn into a silent end.
#[cold]
#[inline(never)]
fn overlong_varint_err() -> crate::error::Error {
    new_wire_error("packed varint array holds a varint wider than 64 bits")
}

/// A tag key or value index at or past the block's string table.
#[cold]
#[inline(never)]
fn sid_past_the_table(index: u64) -> crate::error::Error {
    new_stringtable_index_out_of_bounds(usize::try_from(index).unwrap_or(usize::MAX))
}

/// [`packed_varint_count`] for a `uint32` string-index array (`keys` / `vals`
/// on Node, Way and Relation), refusing any value above `u32::MAX` in the
/// same single byte scan.
///
/// `PackedUint32Iter` cannot report an error and narrows each varint to
/// `u32`, so an index above `u32::MAX` would silently alias a different,
/// possibly valid, string. The bound is checked here, once per block at
/// construction, rather than in `WireNode` / `WireWay` / `WireRelation`
/// parsing: those run again per element on every iteration and in the raw
/// scanners (altw's way-ref scan never reads tags at all), so a check there
/// is an extra traversal of both arrays on the decode hot path. Folding it
/// into the count walk this validation already performs costs no extra pass.
///
/// Byte `i` of a varint carries value bits `7i..7i+7`, so a value fits `u32`
/// iff byte 4 carries nothing above bit 31 (payload at most `0x0f`) and every
/// later byte carries nothing at all. An overlong encoding of a small value
/// (zero payload bytes past the fifth) therefore fits, as it does for a
/// decoding reader - up to the decoder's own ten-byte limit, past which it
/// refuses the varint (see [`packed_varint_count`]), so a continuation bit on
/// the tenth byte is refused here too.
///
/// The same scan resolves each index against the block's string table:
/// `strings` is its entry count, and an index at or past it is refused
/// (`StringtableIndexOutOfBounds`). That is what lets the infallible tag
/// iterators treat every lookup on an accepted block as one that resolves.
/// Only payload bytes 0 to 4 accumulate (the width check above already holds
/// the later ones at zero).
#[inline]
fn packed_uint32_count(data: &[u8], strings: usize) -> Result<usize> {
    let mut count = 0usize;
    // Index of the current byte within its varint; never past 9, because the
    // tenth byte either terminates the varint or is refused.
    let mut pos = 0u8;
    let mut value = 0u64;
    for &b in data {
        let payload = b & 0x7f;
        let too_wide = match pos {
            0..=3 => false,
            4 => payload > 0x0f,
            _ => payload != 0,
        };
        if too_wide {
            return Err(new_wire_error("tag string index exceeds uint32"));
        }
        if pos <= 4 {
            value |= u64::from(payload) << (7 * u32::from(pos));
        }
        if b & 0x80 == 0 {
            if value >= strings as u64 {
                return Err(sid_past_the_table(value));
            }
            value = 0;
            count += 1;
            pos = 0;
        } else if pos == 9 {
            return Err(overlong_varint_err());
        } else {
            pos += 1;
        }
    }
    if pos != 0 {
        return Err(new_wire_error("packed varint array ends mid-varint"));
    }
    Ok(count)
}

/// Structural validation of every group in a block, run once at construction.
///
/// # Why this exists
///
/// `Iterator::next` cannot return an error, so every element-level decode site
/// below the blob boundary used to swallow one: `WireMessageIter::next` ended
/// the stream on a wire error, the `GroupNodeIter` / `GroupWayIter` /
/// `GroupRelationIter` loops skipped any element whose `parse` failed, a
/// malformed `DenseNodes` message became an empty iterator, and mismatched
/// dense array lengths truncated the node run. A corrupt blob therefore
/// produced *fewer elements* and exit code 0 - the silent data loss that
/// `reference/truncation-handling.md` pins as a hard error at the frame layer
/// but which was never carried into the block layer.
///
/// Validating once at construction fixes all of them at a single fallible site
/// and leaves the iterators' signatures alone: after this passes, none of those
/// re-parses can fail. The iterators no longer skip or end on one; they treat
/// a failure as a broken construction invariant and panic through
/// [`validated`], because any fallback would be the silent loss this pass
/// exists to prevent. `WireMessageIter` is the exception: it is shared framing
/// plumbing (this pass drives it too, as does the raw node scanner), its every
/// caller walks the framing first, and its doc says why its error arms are
/// unreachable.
///
/// # What is checked
///
/// Per group, in order: the group's own top-level field framing; each `Node`,
/// `Way` and `Relation` sub-message parses; each element's `Info` sub-message
/// parses; every packed array on those elements holds only complete, bounded
/// varints, and every `keys` / `vals` string index fits `u32`; the
/// parallel-array invariants the zipping iterators depend on hold
/// (`keys`/`vals` on all three kinds, `lat`/`lon`/`refs` on ways,
/// `roles_sid`/`memids`/`types` on relations); the `DenseNodes` sub-message
/// appears at most once (`WireGroup::dense`) and parses; its packed `id`, `lat` and `lon` arrays are well-formed and of
/// equal length; its `keys_vals` array describes exactly as many per-node tag
/// runs as there are ids, and every string index in it fits a nonnegative
/// `int32` (the dense tag iterators narrow to `i32`); and every array in its
/// optional `denseinfo` sub-message is either absent or exactly as long as the
/// id array.
///
/// # What is deliberately not checked
///
/// Coordinate and timestamp *values*. The block header scan in `wire.rs`
/// checks that both scales fit their declared signed int32 type, without
/// imposing positivity or checking the scaled values. Delta reconstruction
/// is modular. Timestamp scaling (`raw * date_granularity`) also wraps in
/// the public `milli_timestamp` accessors, so debug and release agree and
/// nothing panics; the claim readings every metadata output shares
/// (`claimed_milli_timestamp`, `read::claims`) scale exactly and carry an
/// overflow as an error, at the access, like the coordinates.
/// Coordinate scaling does not wrap: `offset + granularity * raw` is
/// computed exactly by the coordinate accessors of `Node`, `DenseNode` and
/// `WayNodeLocation`, which refuse (`nano_lat`, `decimicro_lat` and kin
/// return `Result`) a value their type cannot hold, at the access, so a
/// consumer that never reads a coordinate never pays for the check.
/// Refusing at construction instead would mean decoding every `lat` / `lon`
/// array here rather than the byte count scan below - a second decode of
/// the bulk of every file, on every read. Nor can a bound come from the
/// header alone: modular deltas let an accumulated value be any `i64`, so
/// every header except granularity 0, or granularity 1 with a zero offset,
/// admits some overflowing coordinate. In-range but meaningless values (a
/// latitude of 10^6 degrees) are returned as stored, as every reader
/// returns them.
/// Paths that decode coordinates without the accessors do the same exact
/// scaling and checked `i32` narrowing during the decode they already
/// perform: the node scanner in `scan/node.rs` (altw, apply-changes
/// `--locations-on-ways`, and fused simple extract's raw-copy verification),
/// the apply-changes way refresh in `refresh.rs` and
/// [`ClassificationBlock::decode_dense_columns`]. The columnar decode, the node
/// statistics and the box of `inspect::summarize` judge a whole group or blob by its
/// lowest and highest raw value (`read::dense_coords`).
/// They read granularity as this decoder does
/// (any `int32`). The geographic domain is judged where a node coordinate is
/// joined into an output way (the altw stores and the apply-changes
/// kept-node sink), on the joined nodes, and by the geocode builder on every
/// decoded node, on its exact nanodegree value.
///
/// The framing walk comes first deliberately - it is the check that makes the
/// element iterators used below unable to terminate early, so running the
/// element walk first would silently examine a prefix.
///
/// This is a structural pass, not a decode: sub-message parsing walks field
/// headers and records slice bounds without decoding any packed array. Every
/// check but one is a byte scan; the exception is `keys_vals`, whose
/// zero-terminated per-node runs have to be walked varint by varint because
/// nothing in the encoding states how many nodes an array describes.
/// Tag string indices are the one kind of string reference this pass
/// resolves: every plain key and value and every dense key and value must
/// lie in the string table, in the same scan that checks their width (the
/// plain arrays' per-byte scan accumulates each varint; the dense walk
/// already decodes them). A tag index past the table is refused here, so
/// on an accepted block every tag lookup resolves and the infallible tag
/// iterators cannot end a tag list early; a failed lookup there is a
/// broken invariant. The table is the one `scan_block_fields` kept, the
/// same one every lookup reads.
///
/// Relation roles and Info/DenseInfo user indices are not resolved here:
/// their accessors return a `Result`, and resolving them would decode
/// arrays readers that never touch those strings skip. A raw rewrite,
/// which copies indices into a table that grows behind them, checks the
/// ones it copies itself (`BlockBuilder`'s raw adds, against the table they
/// were pre-seeded from).
///
/// No error raised here carries a byte offset. These sites sit below the
/// framing layer and cannot know their position in the file; the enclosing
/// `BlobReader` stamps the blob's offset on the way out, and the innermost-wins
/// rule means an absent inner offset never displaces a more precise one.
///
/// # One validator, many projections
///
/// The whole check is this one function: the block's top-level framing
/// (`scan_block_fields`), every group ([`validate_groups`]), then the string
/// table's UTF-8 ([`validate_stringtable_utf8`]). Block construction is the
/// projection that keeps nothing ([`NoProjection`]); a reader that needs
/// less than a block (inspect, `check --ids`, getparents) passes its own
/// [`GroupProjection`] through [`BlockBuffer::project`], or through
/// [`validate_in_place`] when it holds the bytes borrowed. Both use the
/// full scan and refuse the same blocks as construction. The dependency
/// passes of tags-filter and extract share the selective group scan.
///
/// `make` builds the projection once the top level is framed, from the
/// block's scalar fields and its string table entries (buffer-relative
/// `(offset, length)`). The tag scope can also use those entries.
/// `st` and `groups` are the caller's scratch, filled with the entries and
/// the group ranges.
///
/// Returns the projection and the [`BlockScan`]: the kinds of the elements
/// the block holds ([`ElementKindSet`](crate::element_kind::ElementKindSet)), recorded in
/// the loops this pass runs anyway (one bit-or per element, and one per dense
/// group with at least one ID), and how many elements it holds, the count
/// `PrimitiveBlock::elements` yields: one per plain node, way and relation
/// message and the dense ID count each dense group's validation computes.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn validate_block<'a, const FULL: bool, P: GroupProjection>(
    buffer: &[u8],
    st: &mut Vec<(u32, u32)>,
    groups: &mut Vec<(u32, u32)>,
    tag_scopes: impl FnOnce(&[(u32, u32)]) -> [TagScope<'a>; 3],
    make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
) -> Result<(P, BlockScan)> {
    let fields = super::wire::scan_block_fields(buffer, st, groups)?;
    let slice =
        |&(offset, len): &(u32, u32)| &buffer[offset as usize..offset as usize + len as usize];
    let mut projection = make(&fields, st);
    let (kinds, element_count) = validate_groups::<FULL, _>(
        groups.len(),
        |i| slice(&groups[i]),
        st.len(),
        tag_scopes(st),
        &mut projection,
    )?;
    validate_stringtable_utf8(st.iter().map(slice))?;
    Ok((
        projection,
        BlockScan {
            fields,
            kinds,
            element_count,
        },
    ))
}

/// Validate a block's bytes where they lie, borrowed: [`validate_block`]
/// with `make`'s projection, then the refusal of a kind `claim` denies
/// (`ElementKindSet::refuse_under`, unlocated). This is all of
/// [`BlockBuffer::project`]'s check, which runs it on the bytes it owns, so a
/// caller that needs only the verdict, the [`BlockScan`] or a projection
/// refuses exactly the blocks construction refuses, with the same error,
/// without owning the bytes: no copy into a `Vec`, no offset tables
/// appended to a buffer nobody reads them from. Ownership is needed only to
/// become a block ([`ValidatedBlock::into_block`]).
pub(crate) fn validate_in_place<P: GroupProjection>(
    buffer: &[u8],
    st: &mut Vec<(u32, u32)>,
    groups: &mut Vec<(u32, u32)>,
    claim: Option<crate::ElementKind>,
    make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
) -> Result<(P, BlockScan)> {
    let (projection, scan) =
        validate_block::<true, _>(buffer, st, groups, |_| [TagScope::Check(None); 3], make)?;
    scan.kinds.refuse_under(claim)?;
    Ok((projection, scan))
}

/// Keep all comparison content and its structural checks. Text diff
/// checks the metadata it reads when it prints a version.
pub(crate) fn validate_diff_content<P: GroupProjection>(
    buffer: &[u8],
    st: &mut Vec<(u32, u32)>,
    groups: &mut Vec<(u32, u32)>,
    claim: crate::ElementKind,
    make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
) -> Result<BlockScan> {
    let (_, scan) =
        validate_block::<false, _>(buffer, st, groups, |_| [TagScope::Check(None); 3], make)?;
    scan.kinds.refuse_under(Some(claim))?;
    Ok(scan)
}

#[cfg(feature = "geocode-builder")]
pub(crate) type TagValueSelection<'a> = (crate::ElementKind, fn(&[u8]) -> bool, &'a mut Vec<bool>);

/// Borrowed counterpart of the selective tag view used by geocode.
#[cfg(feature = "geocode-builder")]
pub(crate) fn validate_selected_tags_in_place<P: GroupProjection>(
    buffer: &[u8],
    st: &mut Vec<(u32, u32)>,
    groups: &mut Vec<(u32, u32)>,
    claim: Option<crate::ElementKind>,
    selection: TagValueSelection<'_>,
    make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
) -> Result<()> {
    let (_, scan) = validate_block::<false, _>(
        buffer,
        st,
        groups,
        move |st| {
            let (kind, predicate, matches) = selection;
            let strings = st.iter().map(|&(offset, len)| {
                let start = offset as usize;
                &buffer[start..start + len as usize]
            });
            fill_tag_matches(matches, strings, predicate);
            TagScope::for_kind(kind, matches)
        },
        make,
    )?;
    scan.kinds.refuse_under(claim)
}

/// What [`validate_block`] found in a block it accepted.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockScan {
    /// The block's scalar fields, defaults applied.
    pub(crate) fields: super::wire::BlockFields,
    /// The kinds of the elements the block holds.
    pub(crate) kinds: crate::element_kind::ElementKindSet,
    /// How many elements the block holds.
    pub(crate) element_count: u64,
}

/// A decompressed data block a decode worker holds before validating it: the
/// bytes (from `pool`, or owned outright), the worker's string table and
/// group scratch, and the kind its blob claims, when the run refuses a
/// contradicted claim (`None` under `KindClaims::Unchecked` or for an
/// unindexed blob).
///
/// Full validation goes through [`project`](Self::project),
/// [`block`](Self::block), which is `project` with [`NoProjection`] followed
/// by [`ValidatedBlock::into_block`], and
/// [`block_rescuing`](Self::block_rescuing), which runs the same check and
/// revalidates any rewrite: every `PrimitiveBlock` in the crate is
/// built this way, so a full projection and a block refuse the same input with the
/// same error, and the kind-claim refusal follows validation in both. The
/// check itself is [`validate_in_place`], which a caller holding borrowed
/// bytes it will not build a block from calls directly. Selective
/// projections expose only the fields validated for their pass.
pub(crate) struct BlockBuffer<'w> {
    buffer: Vec<u8>,
    pool: Option<&'w std::sync::Arc<crate::blob::DecompressPool>>,
    st: &'w mut Vec<(u32, u32)>,
    groups: &'w mut Vec<(u32, u32)>,
    claim: Option<crate::ElementKind>,
}

impl<'w> BlockBuffer<'w> {
    pub(crate) fn new(
        buffer: Vec<u8>,
        pool: Option<&'w std::sync::Arc<crate::blob::DecompressPool>>,
        st: &'w mut Vec<(u32, u32)>,
        groups: &'w mut Vec<(u32, u32)>,
        claim: Option<crate::ElementKind>,
    ) -> Self {
        Self {
            buffer,
            pool,
            st,
            groups,
            claim,
        }
    }

    /// Validate the block with `make`'s projection riding on the validator
    /// ([`validate_block`]), then refuse it when it holds a kind its blob's
    /// claim denies (`ElementKindSet::refuse_under`, the error unlocated: the caller
    /// locates it at the blob, as it locates a validation error). A
    /// malformed block is refused for its malformation even when it also
    /// contradicts the claim. On success returns the projection and the
    /// validated block, which still owns the bytes and can become a
    /// [`PrimitiveBlock`] without validating again.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn project<P: GroupProjection>(
        self,
        make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
    ) -> Result<(P, ValidatedBlock<'w>)> {
        self.project_fields::<true, _>([true; 3], make)
    }

    /// The two-pass tag filter's dependency projection. It reads IDs, way
    /// refs and the tag arrays of kinds with predicates. Other fields still
    /// undergo framing and packed length checks, except the contents of
    /// unread metadata messages. Hooks receive empty slices for unread tags
    /// and no metadata. The returned bytes can back the recorded spans but
    /// cannot become a `PrimitiveBlock`.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn project_tags<P: GroupProjection>(
        self,
        tags: [bool; 3],
        make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
    ) -> Result<(P, ValidatedBlock<'w, false>)> {
        self.project_fields::<false, _>(tags, make)
    }

    /// Project IDs and reference arrays with the structural checks of the
    /// tag projection. No consumer of this projection reads tags or Info.
    /// Consumers that update shared sets replay spans after acceptance.
    pub(crate) fn project_ids_and_refs<P: GroupProjection>(
        self,
        make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
    ) -> Result<(P, ValidatedBlock<'w, false>)> {
        self.project_tags([false; 3], make)
    }

    /// Visit selected IDs in element order under the ID and reference
    /// scope. The sink and group projection must keep their results local
    /// to this block and discard them on error, including late UTF-8 and
    /// kind-claim failures.
    pub(crate) fn project_ids(
        self,
        kinds: crate::element_kind::ElementKindSet,
        sink: impl FnMut(crate::ElementKind, i64),
        groups: &mut impl GroupProjection,
    ) -> Result<()> {
        self.project_ids_and_refs(|_, _| StreamingIds {
            kinds,
            sink,
            groups,
        })
        .map(drop)
    }

    fn project_fields<const FULL: bool, P: GroupProjection>(
        self,
        tags: [bool; 3],
        make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
    ) -> Result<(P, ValidatedBlock<'w, FULL>)> {
        let BlockBuffer {
            buffer,
            pool,
            st,
            groups,
            claim,
        } = self;
        let result =
            validate_block::<FULL, _>(&buffer, st, groups, |_| tags.map(TagScope::from), make)
                .and_then(|(projection, scan)| {
                    scan.kinds.refuse_under(claim)?;
                    Ok((projection, scan))
                });
        let (projection, scan) = match result {
            Ok(accepted) => accepted,
            Err(e) => {
                drop(crate::blob::pool_wrap(buffer, pool));
                return Err(e);
            }
        };
        Ok((
            projection,
            ValidatedBlock {
                buffer,
                pool,
                st,
                groups,
                scan,
            },
        ))
    }

    /// The block, validated as every block is.
    pub(crate) fn block(self) -> Result<PrimitiveBlock> {
        let (NoProjection, validated) = self.project(|_, _| NoProjection)?;
        Ok(validated.into_block())
    }

    /// The validated block and the capacity retained by its backing bytes.
    pub(crate) fn block_with_capacity(self) -> Result<(PrimitiveBlock, usize)> {
        let (NoProjection, validated) = self.project(|_, _| NoProjection)?;
        Ok(validated.into_block_with_capacity())
    }

    /// Frame a block for classification or a selective write. The returned
    /// view validates the required fields before exposing them.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn for_selection(self) -> Result<SelectionBlock> {
        let BlockBuffer {
            mut buffer,
            pool,
            st,
            groups,
            claim,
        } = self;
        let fields = match super::wire::scan_block_fields(&buffer, st, groups) {
            Ok(fields) => fields,
            Err(err) => {
                drop(crate::blob::pool_wrap(buffer, pool));
                return Err(err);
            }
        };
        // On indexed Germany tags-filter with --remove-tags, the appends
        // for blobs with no output took under 3 ms across workers. A separate
        // route would still need structural and kind-claim validation. See
        // reference/performance/tags-filter.md.
        // Handing extract's classification framing to its write pass is
        // deferred: on Germany complete-ways (bygg, 2026-11-30, f48ba9a6)
        // this whole function took 0.63 of the write pass's 17 busy
        // worker-seconds, about 0.6 % of command wall at most, before the
        // cost of carrying tables between passes. See
        // reference/performance/extract.md.
        let meta = WireBlock::inline_tables(&mut buffer, st, groups, fields);
        let data = BlockData::new(crate::blob::pool_wrap(buffer, pool), &meta);
        let utf8 = validate_stringtable_utf8(
            st.iter()
                .map(|&(at, len)| &data.bytes[at as usize..at as usize + len as usize]),
        );
        Ok(SelectionBlock { data, claim, utf8 })
    }

    /// [`block`](Self::block) for a caller that can rewrite a refused block:
    /// on a validation failure the still-owned bytes and the error go to
    /// `rescue`. `Ok(None)` from it lets the refusal stand; `Ok(Some((bytes,
    /// t)))` replaces the block with `bytes`, which are validated afresh (the
    /// scratch rebuilt from them, the same kind claim applied) and refused
    /// with `context` prefixed if they fail too. The original bytes go back
    /// to their pool on every path. Returns the block and `t` when a rewrite
    /// was used.
    ///
    /// An accepted block takes the same path [`block`](Self::block) takes;
    /// `rescue` runs only after a refusal, so a well-formed block pays
    /// nothing for it. `cat --repair` is the caller (`commands/cat/repair.rs`).
    pub(crate) fn block_rescuing<T>(
        self,
        rescue: impl FnOnce(&crate::error::Error, &[u8]) -> Result<Option<(Vec<u8>, T)>>,
        context: &'static str,
    ) -> Result<(PrimitiveBlock, Option<T>)> {
        let BlockBuffer {
            buffer,
            pool,
            st,
            groups,
            claim,
        } = self;
        let err = match validate_in_place(&buffer, st, groups, claim, |_, _| NoProjection) {
            Ok((NoProjection, scan)) => {
                let validated = ValidatedBlock {
                    buffer,
                    pool,
                    st,
                    groups,
                    scan,
                };
                return Ok((validated.into_block(), None));
            }
            Err(err) => err,
        };
        let rescued = rescue(&err, &buffer);
        drop(crate::blob::pool_wrap(buffer, pool));
        let Some((bytes, t)) = rescued? else {
            return Err(err);
        };
        let block = BlockBuffer::new(bytes, None, st, groups, claim)
            .block()
            .map_err(|e| e.context(context))?;
        Ok((block, Some(t)))
    }
}

pub(crate) struct SelectionBlock {
    data: BlockData,
    claim: Option<crate::ElementKind>,
    utf8: Result<()>,
}

impl SelectionBlock {
    /// Run the selective validator used by projected dependency scans and
    /// expose the accepted fields in element order.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn classify(&self) -> Result<ClassificationBlock<'_>> {
        let kinds = self.validate_scope::<false>(&mut NoProjection)?;
        Ok(ClassificationBlock {
            wire: &self.data.wire,
            kinds,
        })
    }

    /// [`Self::classify`] for extract's observing phase over an unindexed
    /// file: also the block's way and relation ID extents, every occurrence
    /// (its node extent comes from the caller's column route), and the write
    /// pass's full checks on every dense message that holds no ID, since a
    /// write phase routed by the observation may never read the blob.
    /// Observing and standing in for those checks are one call, so neither
    /// can be had without the other.
    pub(crate) fn classify_observing(
        &self,
    ) -> Result<(ClassificationBlock<'_>, crate::scan::classify::LaterKinds)> {
        let mut projection = ObservingLaterKinds::default();
        let kinds = self.validate_scope::<false>(&mut projection)?;
        Ok((
            ClassificationBlock {
                wire: &self.data.wire,
                kinds,
            },
            projection.0,
        ))
    }

    /// Raw copying retains every field, so it needs the full validation.
    pub(crate) fn validate_passthrough(&self) -> Result<()> {
        self.validate_scope::<true>(&mut NoProjection).map(drop)
    }

    fn validate_scope<const FULL: bool>(
        &self,
        projection: &mut impl GroupProjection,
    ) -> Result<crate::element_kind::ElementKindSet> {
        let wire = &self.data.wire;
        let (kinds, _) = validate_groups::<FULL, _>(
            wire.group_count(),
            |i| wire.group(i),
            wire.stringtable.len(),
            [TagScope::Ignore; 3],
            projection,
        )?;
        self.utf8.as_ref().map_err(Clone::clone)?;
        kinds.refuse_under(self.claim)?;
        Ok(kinds)
    }

    /// Validate the tag keys of the requested kind and the values whose
    /// keys the consumer uses, with the regular selective structural checks.
    #[cfg(feature = "geocode-builder")]
    pub(crate) fn select_tag_values<'a>(
        &'a self,
        kind: crate::ElementKind,
        predicate: fn(&[u8]) -> bool,
        matches: &'a mut Vec<bool>,
    ) -> Result<SelectedTagBlock<'a>> {
        let wire = &self.data.wire;
        fill_tag_matches(
            matches,
            (0..wire.stringtable.len()).filter_map(|i| wire.stringtable.get(i)),
            predicate,
        );
        assert_eq!(matches.len(), wire.stringtable.len(), "inline string table");
        let (kinds, _) = validate_groups::<false, _>(
            wire.group_count(),
            |i| wire.group(i),
            wire.stringtable.len(),
            TagScope::for_kind(kind, matches),
            &mut NoProjection,
        )?;
        self.utf8.as_ref().map_err(Clone::clone)?;
        kinds.refuse_under(self.claim)?;
        Ok(SelectedTagBlock {
            wire,
            kind,
            matches,
        })
    }

    pub(crate) fn payload(&self) -> &[u8] {
        &self.data.bytes[..self.data.wire.proto_len as usize]
    }

    /// Validate and visit the records extract will re-encode. Selection
    /// may probe the same ID repeatedly. Each visitor call immediately
    /// follows selection of that occurrence, so they can share mask scratch.
    /// Selection must return the same answer for an ID throughout the walk,
    /// and the caller must keep the visitor's work provisional until success.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn visit_retained<'a>(
        &'a self,
        select: impl Fn(crate::ElementKind, i64) -> bool,
        mut visit: impl FnMut(Element<'a>) -> Result<()>,
    ) -> Result<()> {
        self.visit_selected(
            DenseSelection::RetainedTags,
            |kind, id| {
                if select(kind, id) {
                    Selection::KeepTags
                } else {
                    Selection::Discard
                }
            },
            None::<&fn(SelectionRefs<'_>) -> bool>,
            |element, _| visit(element),
        )
    }

    /// [`visit_retained`](Self::visit_retained) for ways and relations selected
    /// by what they reference. `on_id` sees each element's ID ahead of its
    /// references.
    #[cfg(feature = "subset")]
    pub(crate) fn visit_retained_by_refs<'a>(
        &'a self,
        on_id: impl Fn(i64),
        matches_refs: &impl Fn(SelectionRefs<'a>) -> bool,
        mut visit: impl FnMut(Element<'a>) -> Result<()>,
    ) -> Result<()> {
        self.visit_selected(
            DenseSelection::RetainedTags,
            |_, id| {
                on_id(id);
                Selection::Discard
            },
            Some(matches_refs),
            |element, _| visit(element),
        )
    }

    /// Walk records selected for re-encoding, in element order. Structural
    /// checks cover the whole block. Metadata and tag values are checked
    /// before a retained record reaches `visit`. A dense column is shared by
    /// the group and is checked when any retained node needs it. The visitor
    /// must keep its work provisional until success. `select` must give the
    /// same answer for an ID throughout the walk. With `may_keep_dense_tags`
    /// false, the selector can only strip or discard nodes.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn visit<'a>(
        &'a self,
        may_keep_dense_tags: bool,
        select: impl Fn(crate::ElementKind, i64) -> Selection,
        visit: impl FnMut(Element<'a>, bool) -> Result<()>,
    ) -> Result<()> {
        self.visit_selected(
            DenseSelection::WholeTags {
                may_keep_dense_tags,
            },
            select,
            None::<&fn(SelectionRefs<'_>) -> bool>,
            visit,
        )
    }

    /// Select records by ID and, optionally, by their checked references.
    /// Reference matches keep their tags. When `select_nodes` is false
    /// the selector must discard nodes, so dense IDs need no selection
    /// walk. Dense tag indices are checked only on nodes whose tags are
    /// written. See [`Self::visit`] for the selector and visitor contracts.
    pub(crate) fn visit_matching<'a>(
        &'a self,
        select_nodes: bool,
        select: impl Fn(crate::ElementKind, i64) -> Selection,
        matches_refs: Option<&impl Fn(SelectionRefs<'a>) -> bool>,
        visit: impl FnMut(Element<'a>, bool) -> Result<()>,
    ) -> Result<()> {
        self.visit_selected(
            DenseSelection::Scoped { select_nodes },
            select,
            matches_refs,
            visit,
        )
    }

    fn visit_selected<'a>(
        &'a self,
        dense_fields: DenseSelection,
        select: impl Fn(crate::ElementKind, i64) -> Selection,
        matches_refs: Option<&impl Fn(SelectionRefs<'a>) -> bool>,
        mut visit: impl FnMut(Element<'a>, bool) -> Result<()>,
    ) -> Result<()> {
        let wire = &self.data.wire;
        let mut output = Ok(());
        let mut offer = |element, keep_tags| {
            // Preserve validation errors ahead of a visitor error, and
            // never lend a string view before its UTF-8 check succeeds.
            if self.utf8.is_ok() && output.is_ok() {
                output = visit(element, keep_tags);
            }
        };
        let mut kinds = crate::element_kind::ElementKindSet::default();
        for i in 0..wire.group_count() {
            kinds = kinds.union(visit_selected_group(
                wire,
                i,
                dense_fields,
                &select,
                matches_refs,
                &mut offer,
            )?);
        }
        self.utf8.as_ref().map_err(Clone::clone)?;
        kinds.refuse_under(self.claim)?;
        output
    }
}

/// Replay just the selected tag values from an accepted block. The key
/// mask is shared with validation, so a skipped value cannot reach a caller.
#[cfg(feature = "geocode-builder")]
pub(crate) struct SelectedTagBlock<'a> {
    wire: &'a WireBlock<'static>,
    kind: crate::ElementKind,
    matches: &'a [bool],
}

#[cfg(feature = "geocode-builder")]
impl<'a> SelectedTagBlock<'a> {
    pub(crate) fn visit_relations(
        &self,
        mut visit: impl FnMut(Relation<'a>, &[(&'a str, &'a str)]) -> Result<()>,
    ) -> Result<()> {
        assert_eq!(self.kind, crate::ElementKind::Relation);
        let mut tags = Vec::new();
        for group in GroupIter::new(self.wire) {
            for data in group.group.relations() {
                let mut relation = validated(WireRelation::parse(data), "Relation");
                self.plain_tags(relation.keys_data, relation.vals_data, &mut tags)?;
                relation.keys_data = &[];
                relation.vals_data = &[];
                relation.info_data = None;
                visit(Relation::new(self.wire, relation), &tags)?;
            }
        }
        Ok(())
    }

    /// Emit dense then plain nodes in each group, as the element walk does.
    /// Use the same exact scaling and modular deltas as the regular reader.
    /// The selected-tag replay took about 48 ms at Germany's observed
    /// worker rate. Including validation, the ceiling was 103 ms of
    /// 6.2 s on bygg at bd508d77. Replay keeps the visitor behind structural,
    /// string and kind-claim checks for the whole blob. See
    /// reference/performance/geocode.md, "Dense validation in Pass 2a".
    pub(crate) fn visit_nodes(
        &self,
        mut visit: impl FnMut(i64, (i128, i128), &[(&'a str, &'a str)]) -> Result<()>,
    ) -> Result<()> {
        let mut tags = Vec::new();
        assert_eq!(self.kind, crate::ElementKind::Node);
        for group in GroupIter::new(self.wire) {
            if let Some(mut dense) = validated_dense(&group.group) {
                let mut tag_runs = super::wire::Cursor::new(dense.keys_vals_data);
                dense.keys_vals_data = &[];
                for node in DenseNodeIter::new_skip_metadata(self.wire, dense) {
                    tags.clear();
                    while !tag_runs.is_empty() {
                        let key = tag_runs.read_varint()?;
                        if key == 0 {
                            break;
                        }
                        self.read_value(key, &mut tag_runs, &mut tags)?;
                    }
                    visit(
                        node.id(),
                        (node.nano_lat_exact(), node.nano_lon_exact()),
                        &tags,
                    )?;
                }
            }
            for data in group.group.nodes() {
                let node = validated(WireNode::parse(data), "Node");
                self.plain_tags(node.keys_data, node.vals_data, &mut tags)?;
                let node = Node::new(self.wire, node);
                visit(
                    node.id(),
                    (node.nano_lat_exact(), node.nano_lon_exact()),
                    &tags,
                )?;
            }
        }
        Ok(())
    }

    fn plain_tags(
        &self,
        keys: &[u8],
        vals: &[u8],
        tags: &mut Vec<(&'a str, &'a str)>,
    ) -> Result<()> {
        use super::wire::Cursor;

        tags.clear();
        let mut keys = Cursor::new(keys);
        let mut vals = Cursor::new(vals);
        while !keys.is_empty() {
            self.read_value(keys.read_varint()?, &mut vals, tags)?;
        }
        Ok(())
    }

    #[inline]
    fn read_value(
        &self,
        key: u64,
        vals: &mut super::wire::Cursor<'_>,
        tags: &mut Vec<(&'a str, &'a str)>,
    ) -> Result<()> {
        // The validator checked the key width and bound, and the value's
        // width and bound exactly when its key matched.
        let key = usize::try_from(key).map_err(|_| sid_past_the_table(key))?;
        if self.matches[key] {
            let value = vals.read_varint()?;
            let value = usize::try_from(value).map_err(|_| sid_past_the_table(value))?;
            tags.push(resolved_tag(self.wire, key, value));
        } else {
            vals.skip_field(super::wire::WIRE_VARINT)?;
        }
        Ok(())
    }
}

/// A selective projection of the fields used for spatial selection and
/// dependency matching. Full element iteration is reserved for the write walk.
pub(crate) struct ClassificationBlock<'a> {
    wire: &'a WireBlock<'static>,
    kinds: crate::element_kind::ElementKindSet,
}

impl<'a> ClassificationBlock<'a> {
    pub(crate) fn has_kind(&self, kind: crate::ElementKind) -> bool {
        self.kinds.has(kind)
    }

    /// The exact set of kinds the block holds an element of.
    pub(crate) fn element_kinds(&self) -> crate::element_kind::ElementKindSet {
        self.kinds
    }

    /// Every plain `Node` message, in element order, as its ID and its
    /// classification location: the checked stored coordinates of a visible
    /// record, [`UNDEFINED_LOCATION`] on both axes for a deleted one (see
    /// [`Self::decode_dense_columns`]). The stored coordinates are checked
    /// either way, so a record that cannot be scaled is refused whatever its
    /// visibility. Of the `Info`, only `visible` is read; a malformed `Info`
    /// framing is refused.
    pub(crate) fn plain_locations(&self) -> impl Iterator<Item = Result<(i64, i32, i32)>> + 'a {
        let wire = self.wire;
        (0..wire.group_count()).flat_map(move |i| {
            WireGroup::new(wire.group(i)).nodes().map(move |bytes| {
                let parsed = validated(WireNode::parse(bytes), "Node");
                let info = parsed.info_data;
                let node = classification_node(wire, bytes);
                let (lat, lon) = (node.decimicro_lat()?, node.decimicro_lon()?);
                match info {
                    Some(info) if super::wire::WireInfo::invisible(info)? => {
                        Ok((node.id(), UNDEFINED_LOCATION, UNDEFINED_LOCATION))
                    }
                    _ => Ok((node.id(), lat, lon)),
                }
            })
        })
    }

    pub(crate) fn ways(&self) -> impl Iterator<Item = Way<'a>> {
        let wire = self.wire;
        (0..wire.group_count()).flat_map(move |i| {
            WireGroup::new(wire.group(i)).ways().map(move |bytes| {
                let mut way = validated(WireWay::parse(bytes), "Way");
                way.info_data = None;
                way.keys_data = &[];
                way.vals_data = &[];
                Way::new(wire, way)
            })
        })
    }

    pub(crate) fn relations(&self) -> impl Iterator<Item = ClassificationRelation<'a>> {
        let wire = self.wire;
        (0..wire.group_count()).flat_map(move |i| {
            WireGroup::new(wire.group(i))
                .relations()
                .map(move |bytes| ClassificationRelation {
                    wire,
                    relation: validated(WireRelation::parse(bytes), "Relation"),
                })
        })
    }

    /// The block's [`KindExtents`](crate::scan::classify::KindExtents): the
    /// numeric minimum and maximum ID of each kind over every occurrence,
    /// read from the IDs the classify already validated (dense ID arrays,
    /// plain node, way and relation IDs). No coordinate, tag or metadata is
    /// read, so observing adds no refusal to the scan.
    pub(crate) fn observe_kinds(&self) -> crate::scan::classify::KindExtents {
        use crate::ElementKind::{Node, Relation, Way};
        let wire = self.wire;
        let mut seen = crate::scan::classify::KindExtents::default();
        for group in GroupIter::new(wire) {
            if let Some(dense) = validated_dense(&group.group) {
                for id in super::elements::WayRefIter::delta_decoded(dense.id_data) {
                    seen.widen(Node, id);
                }
            }
        }
        for i in 0..wire.group_count() {
            for bytes in WireGroup::new(wire.group(i)).nodes() {
                seen.widen(Node, validated(WireNode::parse(bytes), "Node").id);
            }
        }
        for way in self.ways() {
            seen.widen(Way, way.id());
        }
        for relation in self.relations() {
            seen.widen(Relation, relation.id());
        }
        seen
    }

    /// Fill the scratch columns from all dense groups. Plain nodes are
    /// available separately through [`Self::plain_locations`].
    ///
    /// [`DenseNodeColumns::decode_append`](super::columnar::DenseNodeColumns::decode_append)
    /// checks both axes against the exact scaling rule. If any coordinate
    /// does not fit in an `i32` decimicrodegree, return the node scanner's
    /// wire error. Callers must use the columns for membership only on success.
    ///
    /// The coordinates are each record's classification location, which is
    /// libosmium's: a deleted record (`visible` false in its group's
    /// DenseInfo) has no location, whatever coordinates its writer stored
    /// (osmium stores the undefined location, other writers may keep the
    /// last position), so its row reads [`UNDEFINED_LOCATION`] on both axes
    /// and no region, all of which lie in the WGS84 domain, contains it.
    /// The row itself stays, so IDs, extents and occurrence positions keep
    /// counting every record. Of the DenseInfo only the `visible` column is
    /// read and validated (present means one value per ID, as
    /// [`validate_dense_info_arrays`] holds it).
    #[cfg(any(feature = "subset", test))]
    pub(crate) fn decode_dense_columns(
        &self,
        columns: &mut super::columnar::DenseNodeColumns,
    ) -> Result<usize> {
        let wire = self.wire;
        columns.clear();
        for group in GroupIter::new(wire) {
            if let Some(dense) = validated_dense(&group.group) {
                let first = columns.ids.len();
                columns.decode_append(
                    &dense,
                    wire.granularity,
                    wire.lat_offset,
                    wire.lon_offset,
                )?;
                let rows = columns.ids.len() - first;
                for_each_invisible_row(dense.info_data, rows, |row| {
                    for axis in [&mut columns.lats, &mut columns.lons] {
                        if let Some(value) = axis.get_mut(first + row) {
                            *value = UNDEFINED_LOCATION;
                        }
                    }
                })?;
            }
        }
        Ok(columns.len())
    }
}

fn classification_node<'a>(wire: &'a WireBlock<'static>, bytes: &'a [u8]) -> Node<'a> {
    let mut node = validated(WireNode::parse(bytes), "Node");
    node.info_data = None;
    node.keys_data = &[];
    node.vals_data = &[];
    Node::new(wire, node)
}

/// Relation member IDs and a checked lookup of the first tag with a given key.
pub(crate) struct ClassificationRelation<'a> {
    wire: &'a WireBlock<'static>,
    relation: WireRelation<'a>,
}

impl<'a> ClassificationRelation<'a> {
    pub(crate) fn id(&self) -> i64 {
        self.relation.id
    }

    pub(crate) fn members(&self) -> super::elements::MemberIdIter<'a> {
        super::elements::MemberIdIter::new(self.relation.memids_data, self.relation.types_data)
    }

    /// The arrays' framing and cardinality have already been checked.
    /// Resolve keys only until a match and resolve only its value.
    pub(crate) fn tag_value(&self, key: &str) -> Result<Option<&'a str>> {
        use super::wire::{Cursor, WIRE_VARINT};

        let mut keys = Cursor::new(self.relation.keys_data);
        let mut vals = Cursor::new(self.relation.vals_data);
        while !keys.is_empty() {
            if self.tag_string(keys.read_varint()?)? == key {
                return self.tag_string(vals.read_varint()?).map(Some);
            }
            vals.skip_field(WIRE_VARINT)?;
        }
        Ok(None)
    }

    fn tag_string(&self, sid: u64) -> Result<&'a str> {
        let sid =
            u32::try_from(sid).map_err(|_| new_wire_error("tag string index exceeds uint32"))?;
        str_from_stringtable(self.wire, sid as usize)
    }
}

/// Which part of a record the re-encoder needs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    Discard,
    StripTags,
    KeepTags,
}

impl Selection {
    pub(crate) fn retain(keep_tags: bool) -> Self {
        if keep_tags {
            Self::KeepTags
        } else {
            Self::StripTags
        }
    }
}

/// The reference values available for selecting a way or relation.
pub(crate) enum SelectionRefs<'a> {
    Way(super::elements::WayRefIter<'a>),
    Relation(super::elements::MemberIdIter<'a>),
}

#[derive(Clone, Copy)]
enum DenseSelection {
    WholeTags { may_keep_dense_tags: bool },
    RetainedTags,
    Scoped { select_nodes: bool },
}

fn visit_selected_group<'a>(
    wire: &'a WireBlock<'static>,
    index: usize,
    dense_fields: DenseSelection,
    select: &impl Fn(crate::ElementKind, i64) -> Selection,
    matches_refs: Option<&impl Fn(SelectionRefs<'a>) -> bool>,
    visit: &mut impl FnMut(Element<'a>, bool),
) -> Result<crate::element_kind::ElementKindSet> {
    use crate::ElementKind::{Node as NodeKind, Relation as RelationKind, Way as WayKind};

    let data = wire.group(index);
    validate_group_framing(data)?;
    let group = WireGroup::new(data);
    let strings = wire.stringtable.len();
    let mut kinds = crate::element_kind::ElementKindSet::default();
    // Output is dense-first. Defer any dense validation failure until
    // after the ordinary records, matching the full validator's order.
    let dense = visit_selected_dense(wire, &group, dense_fields, select, visit);
    for bytes in group.nodes() {
        kinds.add(NodeKind);
        let mut node = WireNode::parse(bytes)?;
        let selection = select(NodeKind, node.id);
        if selection != Selection::Discard {
            validate_info(node.info_data)?;
        }
        let keep_tags = selection == Selection::KeepTags;
        project_tags(
            &mut node.keys_data,
            &mut node.vals_data,
            keep_tags,
            strings,
            "node has mismatched keys/vals tag array lengths",
        )?;
        if selection != Selection::Discard {
            visit(Element::Node(Node::new(wire, node)), keep_tags);
        }
    }
    for bytes in group.ways() {
        kinds.add(WayKind);
        let mut way = WireWay::parse(bytes)?;
        let by_id = select(WayKind, way.id);
        let by_ref = select_references(by_id, matches_refs, || {
            validate_way_geometry_arrays(&way)?;
            Ok(SelectionRefs::Way(
                super::elements::WayRefIter::delta_decoded(way.refs_data),
            ))
        })?;
        let selection = by_ref.unwrap_or(by_id);
        if selection != Selection::Discard {
            validate_info(way.info_data)?;
        }
        let keep_tags = selection == Selection::KeepTags;
        project_tags(
            &mut way.keys_data,
            &mut way.vals_data,
            keep_tags,
            strings,
            "way has mismatched keys/vals tag array lengths",
        )?;
        if by_ref.is_none() {
            validate_way_geometry_arrays(&way)?;
        }
        if selection != Selection::Discard {
            visit(Element::Way(Way::new(wire, way)), keep_tags);
        }
    }
    for bytes in group.relations() {
        kinds.add(RelationKind);
        let mut relation = WireRelation::parse(bytes)?;
        let by_id = select(RelationKind, relation.id);
        let by_ref = select_references(by_id, matches_refs, || {
            validate_relation_member_arrays(&relation)?;
            Ok(SelectionRefs::Relation(super::elements::MemberIdIter::new(
                relation.memids_data,
                relation.types_data,
            )))
        })?;
        let selection = by_ref.unwrap_or(by_id);
        if selection != Selection::Discard {
            validate_info(relation.info_data)?;
        }
        let keep_tags = selection == Selection::KeepTags;
        project_tags(
            &mut relation.keys_data,
            &mut relation.vals_data,
            keep_tags,
            strings,
            "relation has mismatched keys/vals tag array lengths",
        )?;
        if by_ref.is_none() {
            validate_relation_member_arrays(&relation)?;
        }
        if selection != Selection::Discard {
            visit(Element::Relation(Relation::new(wire, relation)), keep_tags);
        }
    }
    if dense? {
        kinds.add(NodeKind);
    }
    Ok(kinds)
}

/// When references can change the selection, validate them before handing
/// them to the matcher. `None` leaves that structural check to the caller.
fn select_references<'a>(
    selection: Selection,
    matches: Option<&impl Fn(SelectionRefs<'a>) -> bool>,
    checked_refs: impl FnOnce() -> Result<SelectionRefs<'a>>,
) -> Result<Option<Selection>> {
    let Some(matches) = matches.filter(|_| selection == Selection::Discard) else {
        return Ok(None);
    };
    Ok(Some(if matches(checked_refs()?) {
        Selection::KeepTags
    } else {
        Selection::Discard
    }))
}

fn visit_selected_dense<'a>(
    wire: &'a WireBlock<'static>,
    group: &WireGroup<'a>,
    dense_fields: DenseSelection,
    select: &impl Fn(crate::ElementKind, i64) -> Selection,
    visit: &mut impl FnMut(Element<'a>, bool),
) -> Result<bool> {
    use super::elements::WayRefIter;
    use crate::ElementKind::Node;

    let Some(bytes) = group.dense()? else {
        return Ok(false);
    };
    let mut dense = WireDenseNodes::parse(bytes)?;
    let count = validate_dense_coordinates(&dense)?;
    if let DenseSelection::Scoped { select_nodes } = dense_fields
        && (!select_nodes || count == 0)
    {
        packed_varint_count(dense.keys_vals_data)?;
        return Ok(count != 0);
    }
    if count == 0 {
        // With no IDs every nonempty tag run or metadata array is extraneous.
        validate_dense_keys_vals(dense.keys_vals_data, count, wire.stringtable.len())?;
        validate_dense_info(&dense, count)?;
        return Ok(false);
    }
    // A stripped dependent can precede a node that keeps its tags. Once the
    // caller rules that out, the first retained node settles the group's tag
    // projection. The tag column still gets its framing check, and replay
    // still selects every node.
    let seek_tagged_match = !dense.keys_vals_data.is_empty()
        && !matches!(
            dense_fields,
            DenseSelection::WholeTags {
                may_keep_dense_tags: false
            }
        );
    let mut selection = Selection::Discard;
    for id in WayRefIter::delta_decoded(dense.id_data) {
        match select(Node, id) {
            Selection::Discard => continue,
            Selection::StripTags => {
                selection = Selection::StripTags;
                if !seek_tagged_match {
                    break;
                }
            }
            Selection::KeepTags => {
                selection = Selection::KeepTags;
                break;
            }
        }
    }
    let retained_through = if !matches!(dense_fields, DenseSelection::WholeTags { .. })
        && selection == Selection::KeepTags
    {
        validate_retained_dense_tags(&dense, count, wire.stringtable.len(), select)?
    } else {
        project_dense_tags(
            &mut dense,
            selection == Selection::KeepTags,
            count,
            wire.stringtable.len(),
        )?;
        count
    };
    if selection != Selection::Discard {
        validate_dense_info(&dense, count)?;
        // Discarded rows are read without metadata; a retained row's
        // `DenseInfo` is folded forward over the rows before it, column by
        // column, without building them.
        let mut info = super::dense::DenseInfoFold::new(wire, dense);
        for (slot, node) in DenseNodeIter::new_skip_metadata(wire, dense)
            .take(retained_through)
            .enumerate()
        {
            let selection = select(Node, node.id());
            if selection != Selection::Discard {
                let node = node.with_info(info.at(slot));
                visit(Element::DenseNode(node), selection == Selection::KeepTags);
            }
        }
    }
    Ok(true)
}

/// Where a validated array lies in a blob's bytes, recorded by a hook and
/// read back by [`Span::in_blob`] once the blob is accepted.
#[derive(Clone, Copy)]
pub(crate) struct Span {
    at: usize,
    len: usize,
}

impl Span {
    /// The position of `data`, a validated array of the blob being scanned.
    pub(crate) fn of(data: &[u8]) -> Self {
        Span {
            at: data.as_ptr() as usize,
            len: data.len(),
        }
    }

    /// The recorded array, rebased on `bytes`, the accepted blob it was
    /// recorded in. An empty array is empty wherever it was recorded: the
    /// wire parsers give an absent packed field a static empty slice, which
    /// lies in no blob (a dense message without an `id` field, a relation
    /// without members). A non-empty span outside `bytes` is a pbfhogg bug
    /// (a span read against another blob), reported as an internal error.
    pub(crate) fn in_blob(self, bytes: &[u8]) -> crate::error::Result<&[u8]> {
        if self.len == 0 {
            return Ok(&[]);
        }
        self.at
            .checked_sub(bytes.as_ptr() as usize)
            .and_then(|start| bytes.get(start..start.checked_add(self.len)?))
            .ok_or_else(|| {
                crate::error::Error::internal("block projection: a span lies outside its blob")
            })
    }
}

/// A block a projection accepted, still holding its bytes, the
/// scratch that scan filled and what it found: everything
/// [`into_block`](Self::into_block) needs to build the `PrimitiveBlock`
/// construction would have built, without validating twice, when `FULL`
/// is true. Dropped instead, it returns its bytes to their pool.
pub(crate) struct ValidatedBlock<'w, const FULL: bool = true> {
    /// Emptied (no capacity) once taken by `into_block`.
    buffer: Vec<u8>,
    pool: Option<&'w std::sync::Arc<crate::blob::DecompressPool>>,
    st: &'w [(u32, u32)],
    groups: &'w [(u32, u32)],
    scan: BlockScan,
}

impl ValidatedBlock<'_> {
    /// What the validation found.
    pub(crate) fn scan(&self) -> &BlockScan {
        &self.scan
    }

    /// The validated bytes, unchanged since validation.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.buffer
    }

    /// Take ownership of the validated payload without appending tables.
    /// The caller owns the allocation and any subsequent reuse of it.
    pub(crate) fn into_payload(mut self) -> Vec<u8> {
        std::mem::take(&mut self.buffer)
    }

    /// How many entries the accepted block's string table holds.
    pub(crate) fn string_count(&self) -> usize {
        self.st.len()
    }

    /// The block: its offset tables appended to the bytes, from the scan
    /// that validated them.
    pub(crate) fn into_block(self) -> PrimitiveBlock {
        self.into_block_with_capacity().0
    }

    fn into_block_with_capacity(mut self) -> (PrimitiveBlock, usize) {
        let mut buffer = std::mem::take(&mut self.buffer);
        let meta = WireBlock::inline_tables(&mut buffer, self.st, self.groups, self.scan.fields);
        let capacity = buffer.capacity();
        let block = PrimitiveBlock::assemble(
            crate::blob::pool_wrap(buffer, self.pool),
            &meta,
            self.scan.kinds,
            self.scan.element_count,
        );
        (block, capacity)
    }
}

impl ValidatedBlock<'_, false> {
    /// Element kinds found by the structural scan.
    #[cfg(feature = "geocode-builder")]
    pub(crate) fn kinds(&self) -> crate::element_kind::ElementKindSet {
        self.scan.kinds
    }

    /// Read a span recorded from a field handed to the projection. The
    /// projection cannot borrow the full payload or turn it into a block.
    pub(crate) fn span(&self, span: Span) -> Result<&[u8]> {
        span.in_blob(&self.buffer)
    }
}

/// Backing for verbose text details over a payload accepted by
/// `validate_diff_content`. Its iterator never exposes unchecked Info.
pub(crate) struct DiffContentBlock(BlockData);

impl DiffContentBlock {
    pub(crate) fn new(
        payload: &[u8],
        strings: &[(u32, u32)],
        groups: &[(u32, u32)],
        fields: super::wire::BlockFields,
    ) -> Self {
        let mut bytes = payload.to_vec();
        let meta = WireBlock::inline_tables(&mut bytes, strings, groups, fields);
        Self(BlockData::new(Bytes::from(bytes), &meta))
    }

    /// Elements at rows the caller walked to, without metadata: plain
    /// records lose their `Info` and dense nodes have none.
    pub(crate) fn row_elements(&self) -> RowElements<'_> {
        RowElements::new(&self.0.wire, false)
    }
}

/// Builds the elements of rows a caller located by walking a block's wire
/// records itself, so a caller that emits a few rows of a long block need
/// not replay every row before them through a [`BlockElementsIter`]. Each
/// element is the one that iterator yields at that row: dense rows carry
/// the caller's delta sums and tag run, plain records their parsed message,
/// and dense metadata is folded forward from the group start by a
/// [`DenseInfoCursor`](super::dense::DenseInfoCursor), so within a dense
/// group requested slots must ascend.
///
/// With metadata, the block must have passed full validation (a
/// [`PrimitiveBlock`]); without it ([`DiffContentBlock`], whose metadata
/// is checked only where a version is printed), plain records lose their
/// `Info` and dense nodes have none.
pub(crate) struct RowElements<'a> {
    block: &'a WireBlock<'static>,
    metadata: bool,
    dense_info: super::dense::DenseInfoCursor<'a>,
}

impl<'a> RowElements<'a> {
    fn new(block: &'a WireBlock<'static>, metadata: bool) -> Self {
        Self {
            block,
            metadata,
            dense_info: super::dense::DenseInfoCursor::new(),
        }
    }

    /// The dense node at `slot` of group `group`, whose `DenseNodes` message
    /// is `dense`, with the cumulative `id`, `lat` and `lon` and the tag run
    /// the caller decoded for that slot.
    pub(crate) fn dense(
        &mut self,
        (group, slot, dense): (usize, usize, &'a [u8]),
        sums: (i64, i64, i64),
        tag_bytes: &'a [u8],
    ) -> Element<'a> {
        let info = if self.metadata {
            self.dense_info.at(self.block, group, dense, slot)
        } else {
            None
        };
        Element::DenseNode(super::dense::DenseNode::located(
            self.block, sums, tag_bytes, info,
        ))
    }

    fn info(&self, info: Option<&'a [u8]>) -> Option<&'a [u8]> {
        if self.metadata { info } else { None }
    }

    pub(crate) fn node(&self, mut node: WireNode<'a>) -> Element<'a> {
        node.info_data = self.info(node.info_data);
        Element::Node(Node::new(self.block, node))
    }

    pub(crate) fn way(&self, mut way: WireWay<'a>) -> Element<'a> {
        way.info_data = self.info(way.info_data);
        Element::Way(Way::new(self.block, way))
    }

    pub(crate) fn relation(&self, mut relation: WireRelation<'a>) -> Element<'a> {
        relation.info_data = self.info(relation.info_data);
        Element::Relation(Relation::new(self.block, relation))
    }
}

/// A row of an accepted block named by where its bytes lie, held apart from
/// the block's borrow by [`PrimitiveBlock::detach`] and rebuilt by
/// [`PrimitiveBlock::attach`] on the same block.
#[derive(Clone, Copy)]
pub(crate) enum DetachedRow {
    Dense { sums: (i64, i64, i64), tags: Span },
    Node(Span),
    Way(Span),
    Relation(Span),
}

/// Check DenseInfo before reading a version, including column lengths
/// against the IDs so a short column cannot look like an absent version.
pub(crate) fn diff_dense_info(data: &[u8]) -> Result<Option<WireDenseInfo<'_>>> {
    let dense = WireDenseNodes::parse(data)?;
    match dense.info_data {
        Some(info) => validate_dense_info_arrays(info, packed_varint_count(dense.id_data)?),
        None => Ok(None),
    }
}

/// Find the last version field as `WireInfo` does, decoding only versions
/// and checking field framing throughout the message.
pub(crate) fn diff_info_version(info: &[u8]) -> Result<Option<i32>> {
    use super::wire::{Cursor, WIRE_VARINT};

    let mut cursor = Cursor::new(info);
    let mut version = None;
    while let Some((field, wire_type)) = cursor.read_tag()? {
        if (field, wire_type) == (1, WIRE_VARINT) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
            let value = cursor.read_varint()? as i32;
            version = Some(value);
        } else {
            cursor.skip_field(wire_type)?;
        }
    }
    Ok(version)
}

impl<const FULL: bool> ValidatedBlock<'_, FULL> {
    /// String table entry `index` of the accepted block, exactly what
    /// [`str_from_stringtable`] gives for it in the built block (the entry
    /// as stored, index 0 included: nothing here assumes it is empty), or
    /// `None` past the table.
    pub(crate) fn string(&self, index: usize) -> Option<&str> {
        let &(offset, len) = self.st.get(index)?;
        let bytes = &self.buffer[offset as usize..offset as usize + len as usize];
        // SAFETY: `validate_block` checked every entry of `st` as UTF-8
        // (`validate_stringtable_utf8`) before either projection returned
        // this value, and neither `buffer` nor `st` can change while it
        // lives: both are private and nothing here hands out mutable access.
        Some(unsafe { std::str::from_utf8_unchecked(bytes) })
    }
}

impl<const FULL: bool> Drop for ValidatedBlock<'_, FULL> {
    fn drop(&mut self) {
        let buffer = std::mem::take(&mut self.buffer);
        if buffer.capacity() > 0 {
            drop(crate::blob::pool_wrap(buffer, self.pool));
        }
    }
}

/// Hooks for projections that ride the block validator.
/// With [`BlockBuffer::project`] all fields have their full
/// validation. [`BlockBuffer::project_tags`] clears the unused tag and
/// metadata fields and retains the structural checks on the rest.
///
/// Element hooks see data that passed its own checks. A later piece of
/// the group may still fail, and the string table's UTF-8 is checked after
/// all groups. Projections keep what they gather provisional, discard it
/// when the scan fails, and read string-table entries by index and length.
///
/// Within a group the hooks fire in validation order (plain nodes, ways,
/// relations, then the dense message), not element iteration order (dense
/// nodes first). A projection can join the parts at [`Self::group_end`]
/// or opt in to visiting dense IDs before ordinary element hooks.
pub(crate) trait GroupProjection {
    fn group_begin(&mut self) {}
    fn dense_ids_first(&self) -> bool {
        false
    }
    /// Whether a scoped scan gives a dense message with no ID the write
    /// pass's full checks on its tag run and metadata (they hold nothing a
    /// retained element reads, so the scoped scan skips them otherwise).
    fn check_empty_dense(&self) -> bool {
        false
    }
    /// Validate and count the dense ID array for early delivery.
    fn read_dense_ids(&mut self, data: &[u8]) -> Result<usize> {
        packed_varint_count(data)
    }
    /// A plain node and its parsed `Info`, if it carries one.
    fn node(&mut self, _node: &WireNode<'_>, _info: Option<&super::wire::WireInfo>) {}
    /// A way, its parsed `Info`, and its `refs` count as the validator
    /// counted it (equal to its coordinate counts when it carries any).
    fn way(
        &mut self,
        _way: &WireWay<'_>,
        _info: Option<&super::wire::WireInfo>,
        _ref_count: usize,
    ) {
    }
    fn relation(&mut self, _relation: &WireRelation<'_>, _info: Option<&super::wire::WireInfo>) {}
    /// A dense message that passed the scan's checks, holding `ids` nodes, and
    /// its `denseinfo` when that carries any column (each present one at
    /// full length, any subset; `None` when absent or empty).
    fn dense(
        &mut self,
        _dense: &WireDenseNodes<'_>,
        _ids: usize,
        _info: Option<&super::wire::WireDenseInfo<'_>>,
    ) {
    }
    /// The group passed every check. `kinds` are the kinds of the elements
    /// it holds as the validator counts them (a plain node, a dense message
    /// with at least one ID, a way, a relation), whatever the projection
    /// selects: an empty group, an empty dense message and a changeset group
    /// add none. Fires for every group the validator completes, empty ones
    /// included, in group order.
    fn group_end(&mut self, _kinds: crate::element_kind::ElementKindSet) {}
}

/// The projection of block construction: nothing beyond the kinds and the
/// count [`validate_groups`] returns.
pub(crate) struct NoProjection;

impl GroupProjection for NoProjection {}

/// The projection of [`SelectionBlock::classify_observing`]: the way and
/// relation ID extents, from the IDs the validator has already parsed, and
/// the full checks on dense messages that hold no ID
/// ([`GroupProjection::check_empty_dense`]).
#[derive(Default)]
struct ObservingLaterKinds(crate::scan::classify::LaterKinds);

impl GroupProjection for ObservingLaterKinds {
    fn check_empty_dense(&self) -> bool {
        true
    }
    fn way(&mut self, way: &WireWay<'_>, _info: Option<&super::wire::WireInfo>, _: usize) {
        crate::scan::classify::widen(&mut self.0.ways, way.id);
    }
    fn relation(&mut self, relation: &WireRelation<'_>, _info: Option<&super::wire::WireInfo>) {
        crate::scan::classify::widen(&mut self.0.relations, relation.id);
    }
}

/// A per-way hook that runs inside block construction, for
/// [`PrimitiveBlock::from_vec_projecting`] and
/// [`Blob::to_primitiveblock_projecting`](crate::Blob::to_primitiveblock_projecting).
///
/// Construction validates each way's arrays and then calls [`way`](Self::way)
/// with a [`ValidatedWay`] view, so a consumer can count, judge or decode a
/// way in the pass that validates it rather than walking the built block a
/// second time. The calls come one per way message, zero-reference ways and
/// repeated IDs included, in the order
/// `block.groups().flat_map(|g| g.ways())` yields them.
///
/// Calls are provisional. Each one follows that way's own checks, but a
/// later element, group or the string table can still refuse the block, so
/// the hook may run on a prefix of a block that construction then refuses.
/// The projection is handed back only with an accepted block; on a refusal
/// it is dropped. What it publishes outside itself before that (a borrowed
/// sink, a channel, its `Drop`) is the caller's to treat as provisional.
pub trait WayProjection {
    /// One validated way. The view borrows the block's bytes for this call
    /// only.
    fn way(&mut self, way: &ValidatedWay<'_>);
}

/// A way as block construction has validated it, handed to a
/// [`WayProjection`].
///
/// The accessors read the same bytes, with the same framing, as the
/// accepted block's [`Way`] for the same message.
#[derive(Clone, Copy, Debug)]
pub struct ValidatedWay<'a> {
    id: i64,
    ref_count: usize,
    refs_data: &'a [u8],
    lat_data: &'a [u8],
    lon_data: &'a [u8],
    pins_data: Option<&'a [u8]>,
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

impl<'a> ValidatedWay<'a> {
    /// The way ID.
    #[inline]
    pub fn id(&self) -> i64 {
        self.id
    }

    /// The number of node references, as validation counted them: what
    /// `refs().count()` returns, without decoding them. When the way carries
    /// inline locations, their count is the same.
    #[inline]
    pub fn ref_count(&self) -> usize {
        self.ref_count
    }

    /// The node references, as [`Way::refs`](crate::Way::refs).
    pub fn refs(&self) -> super::elements::WayRefIter<'a> {
        super::elements::WayRefIter::delta_decoded(self.refs_data)
    }

    /// Whether the way stores inline `LocationsOnWays` coordinates: one per
    /// reference when true, none when false.
    #[inline]
    pub fn has_node_locations(&self) -> bool {
        !self.lat_data.is_empty()
    }

    /// The inline node locations, as
    /// [`Way::node_locations`](crate::Way::node_locations).
    pub fn node_locations(&self) -> super::elements::WayNodeLocationsIter<'a> {
        super::elements::WayNodeLocationsIter::framed(
            self.lat_data,
            self.lon_data,
            self.granularity,
            self.lat_offset,
            self.lon_offset,
        )
    }

    /// The raw field-20 shared-node pin bitmap, as
    /// [`Way::shared_node_pins`](crate::Way::shared_node_pins).
    /// Construction does not check it: whether the bytes mean anything, and
    /// whether their length is `ref_count().div_ceil(8)`, is for a reader of
    /// a file whose header declares `pbfhogg.SharedNodePins-v1` to judge.
    #[inline]
    pub fn shared_node_pins(&self) -> Option<&'a [u8]> {
        self.pins_data
    }
}

/// The internal projection carrying a public [`WayProjection`], with the
/// block's coordinate framing.
struct WayProjectionAdapter<P> {
    inner: P,
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

impl<P: WayProjection> GroupProjection for WayProjectionAdapter<P> {
    fn way(&mut self, way: &WireWay<'_>, _info: Option<&super::wire::WireInfo>, ref_count: usize) {
        self.inner.way(&ValidatedWay {
            id: way.id,
            ref_count,
            refs_data: way.refs_data,
            lat_data: way.lat_data,
            lon_data: way.lon_data,
            pins_data: way.pins_data,
            granularity: self.granularity,
            lat_offset: self.lat_offset,
            lon_offset: self.lon_offset,
        });
    }
}

/// Two projections riding on one validation pass, each handed every piece in
/// validation order, the first before the second.
impl<A: GroupProjection, B: GroupProjection> GroupProjection for (A, B) {
    fn group_begin(&mut self) {
        self.0.group_begin();
        self.1.group_begin();
    }
    fn check_empty_dense(&self) -> bool {
        self.0.check_empty_dense() || self.1.check_empty_dense()
    }
    fn dense_ids_first(&self) -> bool {
        self.0.dense_ids_first() || self.1.dense_ids_first()
    }
    /// Only a member that asked for early delivery reads the IDs; the other
    /// still gets its `dense` hook with the count. Two that asked read the
    /// same bytes under the same decoding, so their counts agree.
    fn read_dense_ids(&mut self, data: &[u8]) -> Result<usize> {
        match (self.0.dense_ids_first(), self.1.dense_ids_first()) {
            (true, true) => {
                let count = self.0.read_dense_ids(data)?;
                if self.1.read_dense_ids(data)? != count {
                    return Err(crate::error::Error::internal(
                        "two projections counted one dense ID array differently",
                    ));
                }
                Ok(count)
            }
            (true, false) => self.0.read_dense_ids(data),
            (false, true) => self.1.read_dense_ids(data),
            (false, false) => packed_varint_count(data),
        }
    }
    fn node(&mut self, node: &WireNode<'_>, info: Option<&super::wire::WireInfo>) {
        self.0.node(node, info);
        self.1.node(node, info);
    }
    fn way(&mut self, way: &WireWay<'_>, info: Option<&super::wire::WireInfo>, ref_count: usize) {
        self.0.way(way, info, ref_count);
        self.1.way(way, info, ref_count);
    }
    fn relation(&mut self, relation: &WireRelation<'_>, info: Option<&super::wire::WireInfo>) {
        self.0.relation(relation, info);
        self.1.relation(relation, info);
    }
    fn dense(
        &mut self,
        dense: &WireDenseNodes<'_>,
        ids: usize,
        info: Option<&super::wire::WireDenseInfo<'_>>,
    ) {
        self.0.dense(dense, ids, info);
        self.1.dense(dense, ids, info);
    }
    fn group_end(&mut self, kinds: crate::element_kind::ElementKindSet) {
        self.0.group_end(kinds);
        self.1.group_end(kinds);
    }
}

/// A projection the caller may leave out: `None` records nothing.
impl<P: GroupProjection> GroupProjection for Option<P> {
    fn group_begin(&mut self) {
        if let Some(p) = self {
            p.group_begin();
        }
    }
    fn check_empty_dense(&self) -> bool {
        self.as_ref()
            .is_some_and(GroupProjection::check_empty_dense)
    }
    fn dense_ids_first(&self) -> bool {
        self.as_ref().is_some_and(GroupProjection::dense_ids_first)
    }
    fn read_dense_ids(&mut self, data: &[u8]) -> Result<usize> {
        match self {
            Some(p) if p.dense_ids_first() => p.read_dense_ids(data),
            _ => packed_varint_count(data),
        }
    }
    fn node(&mut self, node: &WireNode<'_>, info: Option<&super::wire::WireInfo>) {
        if let Some(p) = self {
            p.node(node, info);
        }
    }
    fn way(&mut self, way: &WireWay<'_>, info: Option<&super::wire::WireInfo>, ref_count: usize) {
        if let Some(p) = self {
            p.way(way, info, ref_count);
        }
    }
    fn relation(&mut self, relation: &WireRelation<'_>, info: Option<&super::wire::WireInfo>) {
        if let Some(p) = self {
            p.relation(relation, info);
        }
    }
    fn dense(
        &mut self,
        dense: &WireDenseNodes<'_>,
        ids: usize,
        info: Option<&super::wire::WireDenseInfo<'_>>,
    ) {
        if let Some(p) = self {
            p.dense(dense, ids, info);
        }
    }
    fn group_end(&mut self, kinds: crate::element_kind::ElementKindSet) {
        if let Some(p) = self {
            p.group_end(kinds);
        }
    }
}

#[derive(Clone, Copy)]
enum TagScope<'a> {
    Check(Option<&'a [bool]>),
    Ignore,
}

impl From<bool> for TagScope<'_> {
    fn from(keep: bool) -> Self {
        if keep {
            Self::Check(None)
        } else {
            Self::Ignore
        }
    }
}

#[cfg(feature = "geocode-builder")]
impl<'a> TagScope<'a> {
    fn for_kind(kind: crate::ElementKind, matches: &'a [bool]) -> [Self; 3] {
        let mut scopes = [Self::Ignore; 3];
        scopes[usize::from(kind.ordinal())] = Self::Check(Some(matches));
        scopes
    }
}

#[cfg(feature = "geocode-builder")]
fn fill_tag_matches<'a>(
    matches: &mut Vec<bool>,
    strings: impl Iterator<Item = &'a [u8]>,
    predicate: fn(&[u8]) -> bool,
) {
    matches.clear();
    matches.extend(strings.map(predicate));
}

/// IDs are delivered as they are checked. The group observer receives each
/// completed group's kinds, even for kinds the sink skips.
struct StreamingIds<'a, F, G> {
    kinds: crate::element_kind::ElementKindSet,
    sink: F,
    groups: &'a mut G,
}

impl<F, G> GroupProjection for StreamingIds<'_, F, G>
where
    F: FnMut(crate::ElementKind, i64),
    G: GroupProjection,
{
    fn dense_ids_first(&self) -> bool {
        self.kinds.has(crate::ElementKind::Node)
    }

    fn read_dense_ids(&mut self, data: &[u8]) -> Result<usize> {
        let mut cursor = super::wire::Cursor::new(data);
        let mut id = 0_i64;
        let mut count = 0;
        while !cursor.is_empty() {
            let delta = cursor.read_sint64().map_err(dense_id_varint_err)?;
            id = id.wrapping_add(delta);
            count += 1;
            (self.sink)(crate::ElementKind::Node, id);
        }
        Ok(count)
    }

    fn node(&mut self, node: &WireNode<'_>, _info: Option<&super::wire::WireInfo>) {
        if self.kinds.has(crate::ElementKind::Node) {
            (self.sink)(crate::ElementKind::Node, node.id);
        }
    }

    fn way(&mut self, way: &WireWay<'_>, _info: Option<&super::wire::WireInfo>, _: usize) {
        if self.kinds.has(crate::ElementKind::Way) {
            (self.sink)(crate::ElementKind::Way, way.id);
        }
    }

    fn relation(&mut self, relation: &WireRelation<'_>, _info: Option<&super::wire::WireInfo>) {
        if self.kinds.has(crate::ElementKind::Relation) {
            (self.sink)(crate::ElementKind::Relation, relation.id);
        }
    }

    fn group_end(&mut self, kinds: crate::element_kind::ElementKindSet) {
        self.groups.group_end(kinds);
    }
}

#[cold]
fn dense_id_varint_err(err: protohoggr::WireError) -> crate::error::Error {
    match err {
        protohoggr::WireError::TruncatedVarint => truncated_packed_varint_err(),
        protohoggr::WireError::VarintOverflow => overlong_varint_err(),
        _ => crate::error::Error::internal("unexpected error reading a dense ID varint"),
    }
}

/// Validate every group of a block (`group(i)` for `i` in `0..group_count`)
/// and hand each validated piece to `projection`. Returns the kinds the
/// block holds and its element count. The group part of [`validate_block`],
/// whose doc says what is checked and why; reached only through it.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn validate_groups<'a, const FULL: bool, P: GroupProjection>(
    group_count: usize,
    group: impl Fn(usize) -> &'a [u8],
    strings: usize,
    [node_tags, way_tags, relation_tags]: [TagScope<'_>; 3],
    projection: &mut P,
) -> Result<(crate::element_kind::ElementKindSet, u64)> {
    use crate::ElementKind;

    let mut kinds = crate::element_kind::ElementKindSet::default();
    let mut count: u64 = 0;
    for index in 0..group_count {
        let data = group(index);
        // This group's kinds, handed to the projection when it ends and
        // joined into the block's.
        let mut group_kinds = crate::element_kind::ElementKindSet::default();

        // 1. The group's own field framing. Everything below walks this same
        //    byte range through iterators that cannot report an error.
        validate_group_framing(data)?;

        let group = WireGroup::new(data);
        projection.group_begin();

        // Deliver dense IDs before plain nodes, but resolve any dense
        // error at the usual step so ordinary element errors still win.
        let early_dense = projection
            .dense_ids_first()
            .then(|| prepare_dense(&group, |data| projection.read_dense_ids(data)));

        // 2. Every element sub-message, its optional Info sub-message, and
        //    every packed array it carries - both well-formedness and the
        //    parallel-array invariants the zipping iterators depend on.
        for element in group.nodes() {
            group_kinds.add(ElementKind::Node);
            count += 1;
            let mut node = WireNode::parse(element)?;
            let info = project_info::<FULL>(&mut node.info_data)?;
            project_tag_scope::<FULL>(
                &mut node.keys_data,
                &mut node.vals_data,
                node_tags,
                strings,
                "node has mismatched keys/vals tag array lengths",
            )?;
            projection.node(&node, info.as_ref());
        }
        for element in group.ways() {
            group_kinds.add(ElementKind::Way);
            count += 1;
            let mut way = WireWay::parse(element)?;
            let info = project_info::<FULL>(&mut way.info_data)?;
            project_tag_scope::<FULL>(
                &mut way.keys_data,
                &mut way.vals_data,
                way_tags,
                strings,
                "way has mismatched keys/vals tag array lengths",
            )?;
            let ref_count = validate_way_geometry_arrays(&way)?;
            projection.way(&way, info.as_ref(), ref_count);
        }
        for element in group.relations() {
            group_kinds.add(ElementKind::Relation);
            count += 1;
            let mut relation = WireRelation::parse(element)?;
            let info = project_info::<FULL>(&mut relation.info_data)?;
            project_tag_scope::<FULL>(
                &mut relation.keys_data,
                &mut relation.vals_data,
                relation_tags,
                strings,
                "relation has mismatched keys/vals tag array lengths",
            )?;
            validate_relation_member_arrays(&relation)?;
            projection.relation(&relation, info.as_ref());
        }

        // 3. The dense group, and the parallel-array invariant every dense
        //    consumer indexes on.
        let dense = early_dense.unwrap_or_else(|| prepare_dense(&group, packed_varint_count))?;
        if let Some((mut dense, ids)) = dense {
            validate_dense_coordinate_counts(&dense, ids)?;
            // A dense message with no ID has no element to retain, so every
            // nonempty tag run or metadata array in it is extraneous; a
            // projection that stands in for the write pass's checks asks
            // for them here, before the scoped pass clears those fields.
            if !FULL && ids == 0 && projection.check_empty_dense() {
                validate_dense_keys_vals(dense.keys_vals_data, 0, strings)?;
                validate_dense_info(&dense, 0)?;
            }
            project_dense_tag_scope::<FULL>(&mut dense, node_tags, ids, strings)?;
            let info = if FULL {
                validate_dense_info(&dense, ids)?
            } else {
                dense.info_data = None;
                None
            };
            if ids > 0 {
                group_kinds.add(ElementKind::Node);
            }
            count += ids as u64;
            projection.dense(&dense, ids, info.as_ref());
        }
        projection.group_end(group_kinds);
        kinds = kinds.union(group_kinds);
    }

    Ok((kinds, count))
}

fn validate_group_framing(data: &[u8]) -> Result<()> {
    let mut cursor = super::wire::Cursor::new(data);
    while let Some((_, wire_type)) = cursor.read_tag()? {
        cursor.skip_field(wire_type)?;
    }
    Ok(())
}

fn prepare_dense<'a>(
    group: &WireGroup<'a>,
    count_ids: impl FnOnce(&[u8]) -> Result<usize>,
) -> Result<Option<(WireDenseNodes<'a>, usize)>> {
    let Some(data) = group.dense()? else {
        return Ok(None);
    };
    let dense = WireDenseNodes::parse(data)?;
    let ids = count_ids(dense.id_data)?;
    Ok(Some((dense, ids)))
}

fn validate_dense_coordinates(dense: &WireDenseNodes<'_>) -> Result<usize> {
    let ids = packed_varint_count(dense.id_data)?;
    validate_dense_coordinate_counts(dense, ids)?;
    Ok(ids)
}

fn validate_dense_coordinate_counts(dense: &WireDenseNodes<'_>, ids: usize) -> Result<()> {
    let lats = packed_varint_count(dense.lat_data)?;
    let lons = packed_varint_count(dense.lon_data)?;
    if ids != lats || ids != lons {
        return Err(new_wire_error(
            "dense group has mismatched id/lat/lon array lengths",
        ));
    }
    Ok(())
}

#[inline]
fn project_info<const FULL: bool>(
    info: &mut Option<&[u8]>,
) -> Result<Option<super::wire::WireInfo>> {
    if FULL {
        validate_info(*info)
    } else {
        *info = None;
        Ok(None)
    }
}

#[inline]
fn project_tag_scope<const FULL: bool>(
    keys: &mut &[u8],
    vals: &mut &[u8],
    scope: TagScope<'_>,
    strings: usize,
    mismatch: &'static str,
) -> Result<()> {
    if !FULL && let TagScope::Check(Some(matches)) = scope {
        return validate_selected_tag_arrays(keys, vals, matches, mismatch);
    }
    project_tags(
        keys,
        vals,
        FULL || matches!(scope, TagScope::Check(_)),
        strings,
        mismatch,
    )
}

fn project_dense_tag_scope<const FULL: bool>(
    dense: &mut WireDenseNodes<'_>,
    scope: TagScope<'_>,
    ids: usize,
    strings: usize,
) -> Result<()> {
    if !FULL && let TagScope::Check(Some(matches)) = scope {
        return validate_dense_tag_runs(dense.keys_vals_data, ids, strings, || true, Some(matches));
    }
    project_dense_tags(
        dense,
        FULL || matches!(scope, TagScope::Check(_)),
        ids,
        strings,
    )
}

/// Walk the arrays in pairs. Every key is checked because its value can
/// only be skipped after the key resolves. Even skipped values must have
/// complete varint framing, and the arrays must have the same length.
fn validate_selected_tag_arrays(
    keys: &[u8],
    vals: &[u8],
    matches: &[bool],
    mismatch: &'static str,
) -> Result<()> {
    use super::wire::Cursor;

    let mut key_cursor = Cursor::new(keys);
    let mut val_cursor = Cursor::new(vals);
    let mut walk = || -> Result<()> {
        while !key_cursor.is_empty() && !val_cursor.is_empty() {
            let key = ordinary_tag_index(key_cursor.read_varint()?, matches.len())?;
            if matches[key] {
                let start = val_cursor.position();
                match val_cursor.read_varint() {
                    Ok(value) => {
                        ordinary_tag_index(value, matches.len())?;
                    }
                    Err(_) => return packed_uint32_count(&vals[start..], matches.len()).map(drop),
                }
            } else {
                let start = val_cursor.position();
                if skip_tag_varint(&mut val_cursor).is_err() {
                    return packed_varint_count(&vals[start..]).map(drop);
                }
            }
        }
        if key_cursor.is_empty() && val_cursor.is_empty() {
            Ok(())
        } else {
            packed_varint_count(&vals[val_cursor.position()..])?;
            Err(new_wire_error(mismatch))
        }
    };
    walk().or_else(|e| {
        // The full validator checks all keys before any of the values.
        packed_uint32_count(keys, matches.len())?;
        Err(e)
    })
}

#[inline]
fn ordinary_tag_index(index: u64, count: usize) -> Result<usize> {
    if index >= count as u64 {
        if index > u64::from(u32::MAX) {
            return Err(new_wire_error("tag string index exceeds uint32"));
        }
        return Err(sid_past_the_table(index));
    }
    // A PBF block's size limit bounds its string table below u32::MAX entries.
    #[allow(clippy::cast_possible_truncation)]
    Ok(index as usize)
}

/// The cursor's skip alone accepts overlong varints. Keep the wire refusal
/// without decoding valid values.
#[inline]
fn skip_tag_varint(cursor: &mut super::wire::Cursor<'_>) -> Result<()> {
    use super::wire::{Cursor, WIRE_VARINT};

    let raw = cursor.read_raw_field(WIRE_VARINT)?;
    if raw.len() > 10 || (raw.len() == 10 && raw[9] > 1) {
        Cursor::new(raw).read_varint()?;
    }
    Ok(())
}

/// Unread plain tags need only varint framing and a cardinality check. Clear
/// their spans so the projection cannot interpret an unchecked string index.
#[inline]
fn project_tags(
    keys: &mut &[u8],
    vals: &mut &[u8],
    keep: bool,
    strings: usize,
    mismatch: &'static str,
) -> Result<()> {
    if keep {
        return validate_tag_arrays(keys, vals, strings, mismatch);
    }
    if packed_varint_count(keys)? != packed_varint_count(vals)? {
        return Err(new_wire_error(mismatch));
    }
    *keys = &[];
    *vals = &[];
    Ok(())
}

fn project_dense_tags(
    dense: &mut WireDenseNodes<'_>,
    keep: bool,
    ids: usize,
    strings: usize,
) -> Result<()> {
    if keep {
        validate_dense_keys_vals(dense.keys_vals_data, ids, strings)?;
    } else {
        // Run counts require interpreting keys. Still check that the packed
        // bytes hold complete varints before discarding the column.
        packed_varint_count(dense.keys_vals_data)?;
        dense.keys_vals_data = &[];
    }
    Ok(())
}

fn validate_dense_info<'a>(
    dense: &WireDenseNodes<'a>,
    ids: usize,
) -> Result<Option<WireDenseInfo<'a>>> {
    match dense.info_data {
        Some(data) => validate_dense_info_arrays(data, ids),
        None => Ok(None),
    }
}

/// The string table's UTF-8 check, after every group, as block construction
/// makes it: the first entry that is not UTF-8 is refused, by index.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn validate_stringtable_utf8<'a>(entries: impl Iterator<Item = &'a [u8]>) -> Result<()> {
    for (index, raw) in entries.enumerate() {
        std::str::from_utf8(raw).map_err(|err| new_stringtable_utf8(err, index))?;
    }
    Ok(())
}

/// Validate an element's packed `keys` / `vals` tag arrays.
///
/// `TagIter` and `RawTagIter` zip the two arrays and stop at the shorter one,
/// so a `vals` array one entry short drops the final tag and reports success.
/// The two arrays are parallel by definition - a tag is a (key, val) pair -
/// so any disagreement is corruption, never a shorter-but-valid encoding.
///
/// `mismatch` names the element kind in the error text; `ErrorKind::WireFormat`
/// carries a `&'static str`, so the caller supplies the message rather than
/// this function formatting one.
#[inline]
fn validate_tag_arrays(
    keys_data: &[u8],
    vals_data: &[u8],
    strings: usize,
    mismatch: &'static str,
) -> Result<()> {
    let keys = packed_uint32_count(keys_data, strings)?;
    let vals = packed_uint32_count(vals_data, strings)?;
    if keys != vals {
        return Err(new_wire_error(mismatch));
    }
    Ok(())
}

/// Validate that `keys_vals` describes exactly `node_count` per-node tag runs.
///
/// `keys_vals` is one flat array holding the tags of every node in the dense
/// group as `(key, val)` varint pairs, each node's run terminated by a single
/// `0` varint. Nothing in the encoding records how many nodes it covers, so a
/// short array cannot be caught by comparing lengths the way the `id` / `lat` /
/// `lon` triple is: it has to be walked. `DenseNodeIter` walks it lazily and
/// cannot report an error, so a short array silently gives the trailing nodes
/// no tags and a long one silently discards the tail - both of which this
/// rejects.
///
/// Two encodings of the same content are accepted, because both occur in the
/// wild:
///
/// * an empty array, which means "no node in this group has tags"; and
/// * a final run that ends at the end of the array without its `0` terminator,
///   which is what a writer that omits the trailing delimiter produces. It is
///   counted as a complete run, matching what `DenseNodeIter` now yields.
///
/// A run whose final key varint has no matching value varint is corruption and
/// is rejected: `DenseTagIter` would drop that tag with no signal.
///
/// Every nonzero key and every value (value index 0 included: only a key of
/// 0 is the run separator) must also lie in the string table of `strings`
/// entries, as for the plain arrays ([`packed_uint32_count`]).
fn validate_dense_keys_vals(
    keys_vals_data: &[u8],
    node_count: usize,
    strings: usize,
) -> Result<()> {
    validate_dense_tag_runs(keys_vals_data, node_count, strings, || true, None)
}

/// Check tag runs and find the last node the writer will read, so dense
/// iteration only decodes metadata deltas through that node.
fn validate_retained_dense_tags(
    dense: &WireDenseNodes<'_>,
    count: usize,
    strings: usize,
    select: &impl Fn(crate::ElementKind, i64) -> Selection,
) -> Result<usize> {
    let mut ids = super::elements::WayRefIter::delta_decoded(dense.id_data).enumerate();
    let mut retained_through = 0;
    let mut keep_next = || {
        let Some((position, id)) = ids.next() else {
            return false;
        };
        let selection = select(crate::ElementKind::Node, id);
        if selection != Selection::Discard {
            retained_through = position + 1;
        }
        selection == Selection::KeepTags
    };
    if dense.keys_vals_data.is_empty() {
        for _ in 0..count {
            keep_next();
        }
    } else {
        validate_dense_tag_runs(dense.keys_vals_data, count, strings, keep_next, None)?;
    }
    Ok(retained_through)
}

/// Check run boundaries for the decoder, and indices for runs it will write.
fn validate_dense_tag_runs(
    keys_vals_data: &[u8],
    node_count: usize,
    strings: usize,
    mut keep_next: impl FnMut() -> bool,
    value_matches: Option<&[bool]>,
) -> Result<()> {
    use super::wire::{Cursor, WIRE_VARINT};

    if keys_vals_data.is_empty() {
        return Ok(());
    }

    let mut cursor = Cursor::new(keys_vals_data);
    let mut runs = 0usize;
    let mut in_run = false;
    let mut keep = keep_next();
    while !cursor.is_empty() {
        let key = cursor.read_varint()?;
        if key == 0 {
            runs += 1;
            in_run = false;
            keep = keep_next();
            continue;
        }
        if keep {
            validate_dense_tag_sid(key, strings)?;
        }
        if cursor.is_empty() {
            return Err(new_wire_error(
                "dense keys_vals ends with a key that has no value",
            ));
        }
        // Key width and table bound were checked above when keep is true.
        #[allow(clippy::cast_possible_truncation)]
        let keep_value = keep && value_matches.is_none_or(|matches| matches[key as usize]);
        if keep_value {
            validate_dense_tag_sid(cursor.read_varint()?, strings)?;
        } else if value_matches.is_some() {
            skip_tag_varint(&mut cursor)?;
        } else {
            cursor.skip_field(WIRE_VARINT)?;
        }
        in_run = true;
    }
    // A trailing run with no terminating 0 still describes one node.
    if in_run {
        runs += 1;
    }

    if runs != node_count {
        return Err(new_wire_error(
            "dense keys_vals describes a different number of nodes than the id array",
        ));
    }
    Ok(())
}

#[inline]
fn validate_dense_tag_sid(sid: u64, strings: usize) -> Result<()> {
    // Dense tag iterators narrow to i32. Check the width before lookup.
    if sid > 0x7fff_ffff {
        return Err(new_wire_error("dense tag string index exceeds int32"));
    }
    if sid >= strings as u64 {
        return Err(sid_past_the_table(sid));
    }
    Ok(())
}

/// libosmium's undefined location, `i32::MAX` decimicrodegrees on each axis:
/// what libosmium holds for a deleted node record (its PBF decoder sets a
/// location only on a visible node) and what its PBF writer stores for one.
/// Extract classifies a deleted record at it, outside every region.
pub(crate) const UNDEFINED_LOCATION: i32 = i32::MAX;

/// Call `invisible` with the position of every node a dense group's
/// DenseInfo (`info_data`, `rows` IDs) marks deleted. Only the `visible`
/// column is read: absent means every node is visible, as every reader
/// takes it; a present column must hold one value per ID, the length rule
/// [`validate_dense_info_arrays`] applies, refused otherwise.
pub(crate) fn for_each_invisible_row(
    info_data: Option<&[u8]>,
    rows: usize,
    mut invisible: impl FnMut(usize),
) -> Result<()> {
    let Some(info) = info_data else {
        return Ok(());
    };
    let visible = WireDenseInfo::visible_column(info)?;
    let count = packed_varint_count(visible)?;
    if count == 0 {
        return Ok(());
    }
    if count != rows {
        return Err(new_wire_error(
            "dense denseinfo visible array length does not match the id array",
        ));
    }
    for (row, shown) in super::wire::PackedBoolIter::new(visible).enumerate() {
        if !shown {
            invisible(row);
        }
    }
    Ok(())
}

/// Validate the six parallel arrays of a dense group's `denseinfo`.
///
/// `DenseNodeInfoIter` zips them and stops at the shortest, so one short array
/// makes metadata vanish for every node from that point on while iteration
/// reports success. Each array must therefore be either absent (length 0) or
/// exactly `node_count` long.
///
/// Any subset of the six columns may be present, as libosmium writes and
/// reads them (`add_metadata=version+timestamp` writes two columns; a history
/// file written without metadata carries `visible` alone). The dense iterator
/// takes column presence once per group (`DenseColumns`) and reads an absent
/// column as 0. A present column shorter than the id array is still refused:
/// libosmium tests each column for emptiness per node, so it would silently
/// read the tail as absent.
///
/// Values are not width-checked, deliberately: `version` (int32) and the
/// `uid` / `user_sid` deltas (sint32) narrow as protobuf specifies, a cast and
/// a truncation to 32 bits before the zigzag step, so only a malformed writer
/// can make one alias another; a per-byte width scan on these per-node arrays
/// was tried and rejected, since it adds per-byte work to every well-formed
/// dense block to refuse only malformed input.
/// Truncation is also what
/// reads back the ten-byte sign-extended sint32 deltas that `BlockBuilder`
/// wrote through protohoggr before 0.5.0, which files already on disk still
/// carry. See
/// `reference/truncation-handling.md`, "Which varints count as complete".
///
/// Returns the parsed `denseinfo` when it carries any column, `None` when it
/// carries none.
fn validate_dense_info_arrays<'a>(
    info_data: &'a [u8],
    node_count: usize,
) -> Result<Option<WireDenseInfo<'a>>> {
    let info = WireDenseInfo::parse(info_data)?;
    let core = [
        info.version_data,
        info.timestamp_data,
        info.changeset_data,
        info.uid_data,
        info.user_sid_data,
    ];

    let mut present = 0usize;
    for data in core {
        let count = packed_varint_count(data)?;
        if count == 0 {
            continue;
        }
        if count != node_count {
            return Err(new_wire_error(
                "dense denseinfo array length does not match the id array",
            ));
        }
        present += 1;
    }

    let visible = packed_varint_count(info.visible_data)?;
    if visible != 0 && visible != node_count {
        return Err(new_wire_error(
            "dense denseinfo visible array length does not match the id array",
        ));
    }

    Ok((present != 0 || visible != 0).then_some(info))
}

/// Validate a way's packed `refs` array and its optional `LocationsOnWays`
/// coordinate arrays.
///
/// `WayRefIter` walks `refs` alone, so a `refs` array ending mid-varint simply
/// yields one node fewer. `WayNodeLocationsIter` zips `lat` against `lon` and
/// stops at the shorter, so a truncated `lon` silently shortens the geometry -
/// which for a closed way turns a ring into an open line and changes what
/// point-in-polygon answers.
///
/// The coordinate arrays are optional as a pair, whatever the header says of
/// `LocationsOnWays`: a file may carry them undeclared. When either is present
/// both must be, and both must run parallel to `refs` - libosmium and this
/// crate's own writer emit one coordinate per node reference in a single loop,
/// so a partial coordinate run is not a shape any writer produces.
/// libosmium's reader instead stops at the shortest array; DEVIATIONS.md
/// "PBF decoding: parallel element arrays of unequal length are refused"
/// records the difference.
///
/// Returns the `refs` count, which projections receive with the way.
#[inline]
fn validate_way_geometry_arrays(way: &WireWay<'_>) -> Result<usize> {
    let refs = packed_varint_count(way.refs_data)?;
    let lats = packed_varint_count(way.lat_data)?;
    let lons = packed_varint_count(way.lon_data)?;

    if lats == 0 && lons == 0 {
        // No LocationsOnWays payload: refs alone, already length-checked.
        return Ok(refs);
    }
    if lats != lons {
        return Err(new_wire_error(
            "way has mismatched lat/lon node-location array lengths",
        ));
    }
    if lats != refs {
        return Err(new_wire_error(
            "way has a node-location count that disagrees with its node-reference count",
        ));
    }
    Ok(refs)
}

/// Validate a relation's three parallel member arrays.
///
/// `RelMemberIter` zips `roles_sid`, `memids` and `types` and ends as soon as
/// any one runs out, so a short `types` array drops trailing members from a
/// multipolygon without any error - the ring assembler then sees an incomplete
/// relation and produces a wrong geometry rather than a failure.
///
/// `roles_sid` and `types` (int32) are counted, not width-checked: a value
/// outside `i32` narrows with a cast, as protobuf specifies. The role then
/// resolves through the checked string lookup and an unknown type is
/// represented as `MemberType::Unknown`. apply-changes' raw copy checks a
/// role narrowed the same way, and renumber's raw rewriter dispatches on the
/// same truncated type. See `reference/truncation-handling.md`.
#[inline]
fn validate_relation_member_arrays(relation: &WireRelation<'_>) -> Result<()> {
    let roles = packed_varint_count(relation.roles_sid_data)?;
    let memids = packed_varint_count(relation.memids_data)?;
    let types = packed_varint_count(relation.types_data)?;
    if roles != memids || roles != types {
        return Err(new_wire_error(
            "relation has mismatched roles_sid/memids/types member array lengths",
        ));
    }
    Ok(())
}

/// Validate an element's optional `Info` sub-message.
///
/// `Node::info`, `Way::info` and `Relation::info` (`validated_info` in
/// `elements.rs`) re-parse this same slice per call and treat a parse failure
/// as a broken invariant, panicking: this check is what makes that failure
/// unreachable. It covers the element's only metadata, because the element
/// parsers refuse a second data-bearing `Info` (`take_message` in `wire.rs`).
/// It is a parse check only; the user string index is not resolved.
#[inline]
fn validate_info(info_data: Option<&[u8]>) -> Result<Option<super::wire::WireInfo>> {
    info_data.map(super::wire::WireInfo::parse).transpose()
}

/// Unwrap a re-parse of bytes that block construction already validated.
///
/// Block iterators and element accessors re-parse slices of a block's
/// bytes because the block stores no parsed layout. Every re-parse runs a
/// parser that already succeeded on the same immutable bytes, during
/// [`validate_block`] for a full block or [`SelectionBlock::visit`] for the
/// fields yielded by a selective walk. A failure here is
/// therefore a pbfhogg bug (a slice that never went through validation, or a
/// validator that drifted from the parser the iterator runs), not a property
/// of the input, and it panics naming `what` failed.
///
/// It must not fall back instead. Every available fallback is a silent wrong
/// answer: a dense group that reads as no nodes, a dense group whose metadata
/// reads as absent, a dense node whose tags end early, an element skipped, an
/// `Info` that reads as version 0 / timestamp 0. Corrupt input is refused at construction, where an error can
/// be returned; this is the consumption side of that contract.
///
/// The success path is a match; the failure path is a cold, never-inlined
/// call.
///
/// Provenance - that a slice handed to an iterator constructor came from the
/// validated block it is paired with - is enforced by encapsulation rather
/// than by a type: the constructors that pair a slice with its block are
/// private to `crates/lib/src/read`, and each derives the slice from that block. A
/// validated-block wrapper type alone would not prove more, because these
/// constructors take sub-slices alongside the block. Provenance-carrying
/// views (a private pairing type assembled only where the slice is derived)
/// are possible without runtime cost, but would restate the boundary this
/// module already keeps, not replace the invariant or this check.
///
/// Cost: measured on planet against the tree before this check, the
/// per-element parse refusals and the re-encode `Result`s in `owned.rs`
/// together cost nothing visible on `brokkr read` or `repack`
/// (reference/performance/read-pipeline.md, "Element parse and re-encode refusals checked
/// in release"). Re-measure only after a change to these sites.
#[inline]
#[track_caller]
pub(super) fn validated<T, E: std::fmt::Display>(
    result: std::result::Result<T, E>,
    what: &'static str,
) -> T {
    match result {
        Ok(value) => value,
        Err(err) => construction_invariant_broken(what, &err),
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn construction_invariant_broken(what: &'static str, err: &dyn std::fmt::Display) -> ! {
    panic!(
        "{what} failed to parse after PrimitiveBlock construction validated it \
         (validate_block in block.rs): construction invariant broken: {err}"
    )
}

/// The end of an iterator that walks parallel arrays of one element in
/// lockstep: `all_ended` is whether every array ended on the same step.
///
/// Block construction (`validate_block`) refuses parallel arrays of
/// different lengths (tag keys and values, way refs' lats and lons, relation
/// roles, ids and types, dense ids, lats and lons) before any iterator can be
/// built over them, so on a constructed block they always end together. A
/// mismatch is therefore a broken construction invariant, not a property of
/// the input, and it panics naming `what`, as [`validated`] does. Ending
/// quietly instead would silently drop the longer array's trailing entries
/// (a way's last locations, an element's last tags).
///
/// The success path is one branch; the failure path is a cold, never-inlined
/// call with a static message, so the inlined `next`s carry no formatting.
#[inline]
#[track_caller]
pub(super) fn arrays_end_together(all_ended: bool, what: &'static str) {
    if !all_ended {
        parallel_arrays_differ(what);
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn parallel_arrays_differ(what: &'static str) -> ! {
    panic!(
        "{what} arrays differ in length after PrimitiveBlock construction validated them \
         (validate_block in block.rs): construction invariant broken"
    )
}

/// The dense group of a group in a validated block, if it has one.
///
/// Both [`WireGroup::dense`] and [`WireDenseNodes::parse`] ran successfully on
/// these bytes in [`validate_block`]; see [`validated`].
#[inline]
#[track_caller]
fn validated_dense<'a>(group: &WireGroup<'a>) -> Option<WireDenseNodes<'a>> {
    validated(group.dense(), "PrimitiveGroup.dense")
        .map(|data| validated(WireDenseNodes::parse(data), "DenseNodes"))
}

/// A `PrimitiveGroup` contains a sequence of elements of one type.
pub struct PrimitiveGroup<'a> {
    block: &'a WireBlock<'static>,
    group: WireGroup<'a>,
}

impl<'a> PrimitiveGroup<'a> {
    fn new(block: &'a WireBlock<'static>, data: &'a [u8]) -> PrimitiveGroup<'a> {
        PrimitiveGroup {
            block,
            group: WireGroup::new(data),
        }
    }

    /// Returns an iterator over the nodes in this group.
    pub fn nodes(&self) -> GroupNodeIter<'a> {
        GroupNodeIter {
            block: self.block,
            iter: self.group.nodes(),
        }
    }

    /// Returns an iterator over the dense nodes in this group.
    ///
    /// # Panics
    ///
    /// Only on a broken internal invariant: a dense group or its `DenseInfo`
    /// that fails to parse although block construction validated it. That is
    /// a pbfhogg bug, not a property of the input; corrupt input is refused
    /// when the block is constructed.
    pub fn dense_nodes(&self) -> DenseNodeIter<'a> {
        match validated_dense(&self.group) {
            Some(dense) => DenseNodeIter::new(self.block, dense),
            None => DenseNodeIter::empty(self.block),
        }
    }

    /// Returns an iterator over the ways in this group.
    pub fn ways(&self) -> GroupWayIter<'a> {
        GroupWayIter {
            block: self.block,
            iter: self.group.ways(),
        }
    }

    /// Returns an iterator over the relations in this group.
    pub fn relations(&self) -> GroupRelationIter<'a> {
        GroupRelationIter {
            block: self.block,
            iter: self.group.relations(),
        }
    }

    /// This group's elements in [`BlockElementsIter`] order, with metadata,
    /// for a caller that reaches rows by position.
    pub(crate) fn elements(&self) -> GroupElements<'a> {
        self.window(GroupStage::Dense, GroupStage::Relation)
    }

    /// This group's elements of one kind, in [`BlockElementsIter`] order:
    /// dense then plain nodes, or ways, or relations. The other kinds'
    /// fields are passed by framing and never built; a way or relation
    /// cursor never parses the dense message.
    pub(crate) fn kind_elements(&self, kind: crate::ElementKind) -> GroupElements<'a> {
        match kind {
            crate::ElementKind::Node => self.window(GroupStage::Dense, GroupStage::Node),
            crate::ElementKind::Way => self.window(GroupStage::Way, GroupStage::Way),
            crate::ElementKind::Relation => self.window(GroupStage::Relation, GroupStage::Relation),
        }
    }

    /// How many elements of `kind` this group holds, from framing alone:
    /// the dense ID column's varint count plus the plain records.
    pub(crate) fn kind_count(&self, kind: crate::ElementKind) -> Result<usize> {
        Ok(match kind {
            crate::ElementKind::Node => {
                let dense = match validated_dense(&self.group) {
                    Some(dense) => packed_varint_count(dense.id_data)?,
                    None => 0,
                };
                dense + self.group.nodes().count()
            }
            crate::ElementKind::Way => self.group.ways().count(),
            crate::ElementKind::Relation => self.group.relations().count(),
        })
    }

    fn window(&self, first: GroupStage, last: GroupStage) -> GroupElements<'a> {
        let dense = if matches!(first, GroupStage::Dense) {
            self.dense_nodes()
        } else {
            DenseNodeIter::empty(self.block)
        };
        GroupElements {
            block: self.block,
            stage: first,
            last,
            dense,
            nodes: self.group.nodes(),
            ways: self.group.ways(),
            relations: self.group.relations(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupStage {
    Dense,
    Node,
    Way,
    Relation,
    Done,
}

/// One group's elements, dense nodes then plain nodes, ways and
/// relations. [`nth`](Iterator::nth) passes over the rows before its target
/// without building them: dense rows column by column
/// ([`DenseNodeIter::advance_rows`]) and plain records by their framing
/// alone, which block construction already parsed.
pub(crate) struct GroupElements<'a> {
    block: &'a WireBlock<'static>,
    stage: GroupStage,
    /// The window's final stage; past it the cursor is done.
    last: GroupStage,
    dense: DenseNodeIter<'a>,
    nodes: WireMessageIter<'a>,
    ways: WireMessageIter<'a>,
    relations: WireMessageIter<'a>,
}

impl GroupElements<'_> {
    fn advance_stage(&mut self) {
        self.stage = if self.stage == self.last {
            GroupStage::Done
        } else {
            match self.stage {
                GroupStage::Dense => GroupStage::Node,
                GroupStage::Node => GroupStage::Way,
                GroupStage::Way => GroupStage::Relation,
                GroupStage::Relation | GroupStage::Done => GroupStage::Done,
            }
        };
    }

    /// Passes over up to `n` rows without building them and returns how
    /// many it passed; fewer than `n` means the window is exhausted.
    pub(crate) fn skip_rows(&mut self, n: usize) -> usize {
        let mut done = 0;
        while done < n {
            let want = n - done;
            let skipped = match self.stage {
                GroupStage::Dense => self.dense.advance_rows(want),
                GroupStage::Node => self.nodes.by_ref().take(want).count(),
                GroupStage::Way => self.ways.by_ref().take(want).count(),
                GroupStage::Relation => self.relations.by_ref().take(want).count(),
                GroupStage::Done => return done,
            };
            done += skipped;
            if skipped < want {
                self.advance_stage();
            }
        }
        done
    }
}

impl<'a> Iterator for GroupElements<'a> {
    type Item = Element<'a>;

    /// # Panics
    ///
    /// Only on a broken internal invariant; see [`PrimitiveGroup::dense_nodes`].
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let block = self.block;
            let element = match self.stage {
                GroupStage::Dense => self.dense.next().map(Element::DenseNode),
                GroupStage::Node => self.nodes.next().map(|data| {
                    Element::Node(Node::new(block, validated(WireNode::parse(data), "Node")))
                }),
                GroupStage::Way => self.ways.next().map(|data| {
                    Element::Way(Way::new(block, validated(WireWay::parse(data), "Way")))
                }),
                GroupStage::Relation => self.relations.next().map(|data| {
                    Element::Relation(Relation::new(
                        block,
                        validated(WireRelation::parse(data), "Relation"),
                    ))
                }),
                GroupStage::Done => return None,
            };
            if element.is_some() {
                return element;
            }
            self.advance_stage();
        }
    }

    /// Passes over the rows before its target without building them: dense
    /// rows column by column and plain records by framing.
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if self.skip_rows(n) < n {
            return None;
        }
        self.next()
    }
}

/// One kind's elements across a block's groups, in [`BlockElementsIter`]
/// order. [`nth`](Iterator::nth) passes over rows the way
/// [`GroupElements`] does, and other kinds are never built.
pub(crate) struct KindElements<'a> {
    groups: GroupIter<'a>,
    kind: crate::ElementKind,
    current: Option<GroupElements<'a>>,
}

impl<'a> KindElements<'a> {
    fn group(&mut self) -> Option<&mut GroupElements<'a>> {
        if self.current.is_none() {
            let kind = self.kind;
            self.current = Some(self.groups.next()?.kind_elements(kind));
        }
        self.current.as_mut()
    }

    /// Passes over up to `n` rows and returns how many it passed.
    pub(crate) fn skip_rows(&mut self, n: usize) -> usize {
        let mut done = 0;
        while done < n {
            let Some(group) = self.group() else {
                return done;
            };
            let want = n - done;
            let skipped = group.skip_rows(want);
            done += skipped;
            if skipped < want {
                self.current = None;
            }
        }
        done
    }
}

impl<'a> Iterator for KindElements<'a> {
    type Item = Element<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(element) = self.group()?.next() {
                return Some(element);
            }
            self.current = None;
        }
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if self.skip_rows(n) < n {
            return None;
        }
        self.next()
    }
}

/// An iterator over the elements in a [`PrimitiveGroup`].
pub struct BlockElementsIter<'a> {
    block: &'a WireBlock<'static>,
    state: ElementsIterState,
    group_index: usize,
    group_count: usize,
    dense_nodes: DenseNodeIter<'a>,
    nodes: WireMessageIter<'a>,
    ways: WireMessageIter<'a>,
    relations: WireMessageIter<'a>,
    /// Whether dense nodes decode their `DenseInfo`; plain records always
    /// keep their `Info` bytes, which are parsed only on demand.
    dense_metadata: bool,
    /// The message of the plain record last stepped to, for
    /// [`next_with_record`](Self::next_with_record).
    record: &'a [u8],
}

#[derive(Copy, Clone, Debug)]
enum ElementsIterState {
    Group,
    DenseNode,
    Node,
    Way,
    Relation,
}

impl<'a> BlockElementsIter<'a> {
    fn new(block: &'a WireBlock<'static>) -> BlockElementsIter<'a> {
        Self::with_metadata(block, true)
    }

    fn new_skip_metadata(block: &'a WireBlock<'static>) -> BlockElementsIter<'a> {
        Self::with_metadata(block, false)
    }

    fn with_metadata(block: &'a WireBlock<'static>, dense_metadata: bool) -> Self {
        BlockElementsIter {
            block,
            state: ElementsIterState::Group,
            group_index: 0,
            group_count: block.group_count(),
            dense_nodes: DenseNodeIter::empty(block),
            nodes: WireMessageIter::empty(),
            ways: WireMessageIter::empty(),
            relations: WireMessageIter::empty(),
            dense_metadata,
            record: &[],
        }
    }

    /// The next element with, for a plain record, the message it was
    /// parsed from, for [`PrimitiveBlock::detach`]; empty for a dense node.
    #[inline]
    pub(crate) fn next_with_record(&mut self) -> Option<(Element<'a>, &'a [u8])> {
        let element = self.next()?;
        let record = match element {
            Element::DenseNode(_) => &[][..],
            _ => self.record,
        };
        Some((element, record))
    }

    /// Performs an internal iteration step. Returns [`None`] until there is a value for the iterator to
    /// return. Returns [`Some(None)`] to end the iteration.
    #[inline]
    #[allow(clippy::option_option)]
    fn step(&mut self) -> Option<Option<Element<'a>>> {
        match self.state {
            ElementsIterState::Group => {
                if self.group_index >= self.group_count {
                    return Some(None);
                }
                let group_data = self.block.group(self.group_index);
                self.group_index += 1;
                self.state = ElementsIterState::DenseNode;
                let group = WireGroup::new(group_data);
                self.dense_nodes = match validated_dense(&group) {
                    Some(dense) if self.dense_metadata => DenseNodeIter::new(self.block, dense),
                    Some(dense) => DenseNodeIter::new_skip_metadata(self.block, dense),
                    None => DenseNodeIter::empty(self.block),
                };
                self.nodes = group.nodes();
                self.ways = group.ways();
                self.relations = group.relations();
                None
            }
            ElementsIterState::DenseNode => match self.dense_nodes.next() {
                Some(dense_node) => Some(Some(Element::DenseNode(dense_node))),
                None => {
                    self.state = ElementsIterState::Node;
                    None
                }
            },
            ElementsIterState::Node => match self.nodes.next() {
                Some(data) => {
                    self.record = data;
                    let wire_node = validated(WireNode::parse(data), "Node");
                    Some(Some(Element::Node(Node::new(self.block, wire_node))))
                }
                None => {
                    self.state = ElementsIterState::Way;
                    None
                }
            },
            ElementsIterState::Way => match self.ways.next() {
                Some(data) => {
                    self.record = data;
                    let wire_way = validated(WireWay::parse(data), "Way");
                    Some(Some(Element::Way(Way::new(self.block, wire_way))))
                }
                None => {
                    self.state = ElementsIterState::Relation;
                    None
                }
            },
            ElementsIterState::Relation => match self.relations.next() {
                Some(data) => {
                    self.record = data;
                    let wire_rel = validated(WireRelation::parse(data), "Relation");
                    Some(Some(Element::Relation(Relation::new(self.block, wire_rel))))
                }
                None => {
                    self.state = ElementsIterState::Group;
                    None
                }
            },
        }
    }
}

impl<'a> Iterator for BlockElementsIter<'a> {
    type Item = Element<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(element) = self.step() {
                return element;
            }
        }
    }
}

/// An iterator over the groups in a [`PrimitiveBlock`].
pub struct GroupIter<'a> {
    block: &'a WireBlock<'static>,
    index: usize,
    count: usize,
}

impl<'a> GroupIter<'a> {
    fn new(block: &'a WireBlock<'static>) -> GroupIter<'a> {
        GroupIter {
            block,
            index: 0,
            count: block.group_count(),
        }
    }
}

impl<'a> Iterator for GroupIter<'a> {
    type Item = PrimitiveGroup<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let data = self.block.group(self.index);
        self.index += 1;
        Some(PrimitiveGroup::new(self.block, data))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.count - self.index;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for GroupIter<'_> {}

/// An iterator over the nodes in a [`PrimitiveGroup`].
pub struct GroupNodeIter<'a> {
    block: &'a WireBlock<'static>,
    iter: WireMessageIter<'a>,
}

impl<'a> Iterator for GroupNodeIter<'a> {
    type Item = Node<'a>;

    /// # Panics
    ///
    /// Only on a broken internal invariant; see [`PrimitiveGroup::dense_nodes`].
    fn next(&mut self) -> Option<Self::Item> {
        let data = self.iter.next()?;
        Some(Node::new(
            self.block,
            validated(WireNode::parse(data), "Node"),
        ))
    }
}

/// An iterator over the ways in a [`PrimitiveGroup`].
pub struct GroupWayIter<'a> {
    block: &'a WireBlock<'static>,
    iter: WireMessageIter<'a>,
}

impl<'a> Iterator for GroupWayIter<'a> {
    type Item = Way<'a>;

    /// # Panics
    ///
    /// Only on a broken internal invariant; see [`PrimitiveGroup::dense_nodes`].
    fn next(&mut self) -> Option<Self::Item> {
        let data = self.iter.next()?;
        Some(Way::new(self.block, validated(WireWay::parse(data), "Way")))
    }
}

/// An iterator over the relations in a [`PrimitiveGroup`].
pub struct GroupRelationIter<'a> {
    block: &'a WireBlock<'static>,
    iter: WireMessageIter<'a>,
}

impl<'a> Iterator for GroupRelationIter<'a> {
    type Item = Relation<'a>;

    /// # Panics
    ///
    /// Only on a broken internal invariant; see [`PrimitiveGroup::dense_nodes`].
    fn next(&mut self) -> Option<Self::Item> {
        let data = self.iter.next()?;
        Some(Relation::new(
            self.block,
            validated(WireRelation::parse(data), "Relation"),
        ))
    }
}

/// Look up a stringtable entry by index, returning it as a `&str`.
///
/// Uses `from_utf8_unchecked` after every string-table entry has been
/// validated, in `validate_block` or before a `SelectionBlock` yields an
/// element.
pub(crate) fn str_from_stringtable<'a>(block: &'a WireBlock<'_>, index: usize) -> Result<&'a str> {
    if let Some(bytes) = block.stringtable.get(index) {
        // SAFETY: Both walks validate the entries as UTF-8 before exposing
        // strings. They use the same bounded scan to produce the inline
        // tables, and the underlying bytes stay immutable.
        Ok(unsafe { std::str::from_utf8_unchecked(bytes) })
    } else {
        Err(new_stringtable_index_out_of_bounds(index))
    }
}

/// The key and value strings of a tag on an accepted block.
///
/// Both readers check tag indices with `packed_uint32_count` or
/// `validate_dense_keys_vals` before exposing a tag iterator, so both
/// lookups resolve. A miss is a broken invariant and panics in release
/// as in debug.
#[inline]
#[track_caller]
pub(crate) fn resolved_tag<'a>(
    block: &'a WireBlock<'_>,
    key_index: usize,
    value_index: usize,
) -> (&'a str, &'a str) {
    match (
        str_from_stringtable(block, key_index),
        str_from_stringtable(block, value_index),
    ) {
        (Ok(k), Ok(v)) => (k, v),
        _ => tag_index_unresolved(),
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn tag_index_unresolved() -> ! {
    panic!(
        "a tag string index lies past the string table after PrimitiveBlock construction \
         resolved it (validate_block in block.rs): construction invariant broken"
    )
}

#[cfg(all(test, feature = "geocode-builder"))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod selected_tag_tests {
    use super::{BlockBuffer, Result};
    use crate::ElementKind::{self, Node, Relation, Way};
    use crate::read::wire_fixtures::{
        Group, block, dense, field_bytes, field_varint, packed, plain_node, zigzag,
    };

    const STRINGS: &[&str] = &["", "used", "unused", "value"];

    fn check(
        bytes: Vec<u8>,
        kind: ElementKind,
        claim: Option<ElementKind>,
        full: bool,
    ) -> Result<()> {
        let (mut strings, mut groups, mut matches) = (Vec::new(), Vec::new(), Vec::new());
        let buffer = BlockBuffer::new(bytes, None, &mut strings, &mut groups, claim);
        if full {
            return buffer.block().map(drop);
        }
        buffer
            .for_selection()?
            .select_tag_values(kind, |key| key == b"used", &mut matches)
            .map(drop)
    }

    fn assert_refusal(bytes: Vec<u8>, kind: ElementKind, claim: Option<ElementKind>) {
        let expected = check(bytes.clone(), kind, claim, true).expect_err("full refusal");
        let observed = check(bytes, kind, claim, false).expect_err("scoped refusal");
        assert_eq!(observed.report(), expected.report());
    }

    fn ordinary(kind: ElementKind, data: Vec<u8>) -> Vec<u8> {
        let mut group = Group::default();
        match kind {
            Node => group.nodes.push(data),
            Way => group.ways.push(data),
            Relation => group.relations.push(data),
        }
        block(STRINGS, &[group])
    }

    /// The fields an ordinary element of `kind` cannot be read without.
    fn required_fields(kind: ElementKind) -> Vec<u8> {
        let mut data = Vec::new();
        field_varint(&mut data, 1, zigzag(1));
        if kind == Node {
            field_varint(&mut data, 8, 0);
            field_varint(&mut data, 9, 0);
        }
        data
    }

    #[test]
    fn selected_plain_tags_keep_key_value_and_count_refusals() {
        for kind in [Node, Way, Relation] {
            for bad in [99, 1 << 32, u64::MAX] {
                for (key, val) in [(bad, 3), (1, bad)] {
                    let mut data = required_fields(kind);
                    field_bytes(&mut data, 2, &packed([key]));
                    field_bytes(&mut data, 3, &packed([val]));
                    assert_refusal(ordinary(kind, data), kind, None);
                }
            }
            for bad in [&[][..], &[0x80][..], &[3, 3][..]] {
                let mut data = required_fields(kind);
                field_bytes(&mut data, 2, &packed([1]));
                field_bytes(&mut data, 3, bad);
                assert_refusal(ordinary(kind, data), kind, None);
            }
        }
    }

    #[test]
    fn selected_dense_tags_keep_key_value_and_run_refusals() {
        for kv in [
            vec![99, 3, 0],
            vec![1, 99, 0],
            vec![1 << 31, 3, 0],
            vec![1, 1 << 31, 0],
            vec![1],
            vec![0, 0],
        ] {
            assert_refusal(
                block(
                    STRINGS,
                    &[Group {
                        dense: Some(dense(&[(7, 1, 2)], &kv)),
                        ..Group::default()
                    }],
                ),
                Node,
                None,
            );
        }
        // This value belongs to an unused key, but its framing still fails.
        let mut malformed_value = vec![2];
        malformed_value.extend([0x80; 10]);
        malformed_value.push(0);
        let mut data = dense(&[(7, 1, 2)], &[]);
        field_bytes(&mut data, 10, &malformed_value);
        assert_refusal(
            block(
                STRINGS,
                &[Group {
                    dense: Some(data),
                    ..Group::default()
                }],
            ),
            Node,
            None,
        );
    }

    #[test]
    fn selected_tags_keep_structure_ids_geometry_members_utf8_and_claim_checks() {
        for kind in [Node, Way, Relation] {
            assert_refusal(ordinary(kind, vec![0x08, 0x80]), kind, None);
        }
        for field in [8, 9] {
            let mut node = vec![0x08, 0x02];
            field_varint(&mut node, field, 0);
            node.extend([u8::try_from(field << 3).expect("test field"), 0x80]);
            assert_refusal(ordinary(Node, node), Node, None);
        }
        for field in [1, 8, 9] {
            let mut cols = Vec::new();
            for column in [1, 8, 9] {
                let packed = if column == field {
                    &[0x80][..]
                } else {
                    &[0][..]
                };
                field_bytes(&mut cols, column, packed);
            }
            assert_refusal(
                block(
                    STRINGS,
                    &[Group {
                        dense: Some(cols),
                        ..Group::default()
                    }],
                ),
                Node,
                None,
            );
        }
        let mut bad_refs = vec![0x08, 0x01];
        field_bytes(&mut bad_refs, 8, &[0x80]);
        assert_refusal(ordinary(Way, bad_refs), Way, None);
        let mut bad_locations = vec![0x08, 0x01];
        field_bytes(&mut bad_locations, 9, &[0]);
        assert_refusal(ordinary(Way, bad_locations), Way, None);
        for field in [8, 9, 10] {
            for bad in [&[0x80][..], &[0, 0][..]] {
                let mut member = vec![0x08, 0x01];
                for column in [8, 9, 10] {
                    field_bytes(
                        &mut member,
                        column,
                        if column == field { bad } else { &[0] },
                    );
                }
                assert_refusal(ordinary(Relation, member), Relation, None);
            }
        }
        let node = ordinary(Node, plain_node(7, 1, 2, &[], None));
        assert_refusal(node.clone(), Node, Some(Way));
        let mut utf8 = node.clone();
        let value = utf8
            .windows(5)
            .position(|bytes| bytes == b"value")
            .expect("fixture string");
        utf8[value] = 0xff;
        assert_refusal(utf8, Node, None);
        let mut framing = node;
        framing.pop();
        assert_refusal(framing, Node, None);
    }

    #[test]
    fn skipped_metadata_and_values_never_reach_the_node_consumer() {
        let mut dense = dense(&[(7, 100, -50), (2, -30, 60)], &[2, u64::MAX, 1, 3, 0, 0]);
        field_bytes(&mut dense, 5, &[0xff]);
        let mut node = plain_node(4, 9, 3, &[(2, u64::MAX), (1, 3)], None);
        field_bytes(&mut node, 4, &[0xff]);
        let bytes = block(
            STRINGS,
            &[Group {
                dense: Some(dense),
                nodes: vec![node],
                ..Group::default()
            }],
        );
        // Each record has two faults, and either may be the one reported.
        crate::test_support::assert_err_kind!(
            check(bytes.clone(), Node, None, true),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
                    | "tag string index exceeds uint32"
                    | "dense tag string index exceeds int32",
            },
        );

        let (mut strings, mut groups, mut matches) = (Vec::new(), Vec::new(), Vec::new());
        let view = BlockBuffer::new(bytes, None, &mut strings, &mut groups, None)
            .for_selection()
            .expect("block framing");
        let scoped = view
            .select_tag_values(Node, |key| key == b"used", &mut matches)
            .expect("scoped block");
        let mut seen = Vec::new();
        scoped
            .visit_nodes(|id, coords, tags| {
                seen.push((id, coords, tags.to_vec()));
                Ok(())
            })
            .expect("node replay");
        assert_eq!(
            seen,
            [
                (7, (10_000, -5_000), vec![("used", "value")]),
                (2, (-3_000, 6_000), Vec::new()),
                (4, (900, 300), vec![("used", "value")]),
            ],
        );

        // Test each relaxation in isolation, so a skipped field cannot
        // mask a defect in a retained field in the preceding replay.
        for kind in [Node, Way, Relation] {
            let mut metadata = required_fields(kind);
            field_bytes(&mut metadata, 4, &[0xff]);
            let tags = {
                let mut data = required_fields(kind);
                field_bytes(&mut data, 2, &packed([2, 1]));
                field_bytes(&mut data, 3, &packed([u64::MAX, 3]));
                data
            };
            for (data, expected) in [
                (metadata, "truncated varint"),
                (tags, "tag string index exceeds uint32"),
            ] {
                let bytes = ordinary(kind, data);
                crate::test_support::assert_err_kind!(
                    check(bytes.clone(), kind, None, true),
                    crate::ErrorKind::WireFormat { msg } if *msg == expected,
                    "full validation of {kind:?}",
                );
                check(bytes, kind, None, false).expect("only unused data is malformed");
            }
        }
    }
}

// Tests use `unwrap()`/`expect()` because panicking is the correct failure mode
// for unit tests; see the note in `blob_wire.rs`'s test module for the
// crate-wide `unwrap_used = "deny"` exemption.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod strict_validation_tests {
    use super::{BlockBuffer, PrimitiveBlock, Selection};
    use crate::read::elements::Element;

    #[test]
    fn streaming_ids_match_scoped_replay() {
        use super::NoProjection;
        use crate::ElementKind;
        use crate::element_kind::ElementKindSet;
        use crate::read::project_ids::{IdScratch, KindIds};
        use crate::read::wire_fixtures::{
            Group, block, dense, mutations, plain_node, projection_fixtures,
        };

        let wrapping = block(
            &[""],
            &[Group {
                nodes: vec![plain_node(-2, 0, 0, &[], None)],
                dense: Some(dense(&[(i64::MAX, 0, 0), (i64::MIN, 0, 0)], &[])),
                ..Group::default()
            }],
        );
        let mut bad_dense_and_plain = len_field(2, &len_field(1, &[2, 0x80]));
        bad_dense_and_plain.extend(len_field(1, &[0x12, 0x05]));
        let fixtures = projection_fixtures().into_iter().chain([
            ("wrapping IDs", wrapping),
            (
                "two malformed fields",
                block_with_groups(&[bad_dense_and_plain]),
            ),
        ]);
        let mut kinds = ElementKindSet::default();
        for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
            kinds.add(kind);
        }
        for (name, bytes) in fixtures {
            let (mut st, mut groups) = (Vec::new(), Vec::new());
            let mut scratch = IdScratch::default();
            let cases = mutations(&bytes)
                .into_iter()
                .chain([(String::new(), bytes)]);
            for (change, input) in cases {
                for claim in [None, Some(ElementKind::Node)] {
                    let buffer = BlockBuffer::new(input.clone(), None, &mut st, &mut groups, claim);
                    let replay = match buffer
                        .project_ids_and_refs(|_, _| KindIds::new(kinds, &mut scratch))
                    {
                        Ok((KindIds { .. }, accepted)) => {
                            let mut ids = [vec![], vec![], vec![]];
                            scratch
                                .each(&accepted, |kind, id| {
                                    ids[usize::from(kind.ordinal())].push(id);
                                    Ok(())
                                })
                                .map(|()| ids)
                        }
                        Err(err) => Err(err),
                    };
                    let mut ids = [vec![], vec![], vec![]];
                    let streamed =
                        BlockBuffer::new(input.clone(), None, &mut st, &mut groups, claim)
                            .project_ids(
                                kinds,
                                |kind, id| ids[usize::from(kind.ordinal())].push(id),
                                &mut NoProjection,
                            );
                    match (replay, streamed) {
                        (Ok(expected), Ok(())) => {
                            assert_eq!(expected, ids, "{name}, {change}, {claim:?}");
                        }
                        (Err(expected), Err(actual)) => {
                            assert_eq!(
                                expected.to_string(),
                                actual.to_string(),
                                "{name}, {change}, {claim:?}"
                            );
                        }
                        (expected, actual) => panic!(
                            "{name}, {change}, {claim:?}: replay {expected:?}, streamed {actual:?}"
                        ),
                    }
                }
            }
        }
    }

    /// The fields that the element of group field `field` (1 a plain node,
    /// 3 a way, 4 a relation) cannot be read without: an ID, and for a node
    /// the coordinates.
    fn required_fields(field: u8) -> Vec<u8> {
        let mut element = vec![0x08, 0x02];
        if field == 1 {
            element.extend_from_slice(&[0x40, 0x02, 0x48, 0x02]);
        }
        element
    }

    /// Wrap `body` as protobuf field `field`, wire type 2 (length-delimited).
    /// Every fixture here is small enough for a single-byte length varint,
    /// which keeps the hand-encoding readable.
    fn len_field(field: u8, body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 128, "fixture bodies stay single-byte-length");
        #[allow(clippy::cast_possible_truncation)]
        let mut out = vec![(field << 3) | 2, body.len() as u8];
        out.extend_from_slice(body);
        out
    }

    /// A block of exactly `total` bytes: a one-entry StringTable holding
    /// `"a"`, then an unknown length-delimited field of `0xff` padding (a
    /// four-byte length varint, so `total` must lie in `2^21 + 10 ..
    /// 2^28 + 10`).
    fn padded_block(total: usize) -> Vec<u8> {
        let mut out = vec![0x0a, 0x03, 0x0a, 0x01, b'a', (15 << 3) | 2];
        let pad = total - out.len() - 4;
        varint(pad as u64, &mut out);
        assert_eq!(out.len(), 10, "padding length took four varint bytes");
        out.resize(total, 0xff);
        out
    }

    /// The offset tables address a payload only up to the representation
    /// bound: one byte past it is refused before any position is recorded,
    /// so no appended table position can wrap into unvalidated bytes, and a
    /// payload exactly at it (8x the format cap, room a repair rewrite may
    /// need) still builds and reads its string back.
    #[test]
    fn from_vec_refuses_a_payload_its_offset_tables_cannot_address() {
        let max = crate::read::wire::MAX_BLOCK_BYTES;
        let err = PrimitiveBlock::from_vec(padded_block(max + 1)).unwrap_err();
        assert!(
            matches!(err.kind(), crate::ErrorKind::WireFormat { msg } if msg.contains("exceeds the decoder's 256 MiB representation limit")),
            "{err}"
        );
        let block = PrimitiveBlock::from_vec(padded_block(max)).unwrap();
        assert_eq!(block.string_table_entry(0), Some("a"));
        assert_eq!(block.string_table_len(), 1);
        assert_eq!(block.decompressed_size(), max);
    }

    /// A `PrimitiveBlock` carrying a one-entry (empty string) StringTable and
    /// the given PrimitiveGroup bodies.
    /// A block of `groups` whose string table holds 63 empty strings (the
    /// most a single-byte-length table holds), so any fixture tag index
    /// below 63 resolves (construction refuses one past the table).
    fn block_with_groups(groups: &[Vec<u8>]) -> Vec<u8> {
        block_with_table(63, groups)
    }

    /// A block of `groups` whose string table holds `strings` empty strings.
    fn block_with_table(strings: usize, groups: &[Vec<u8>]) -> Vec<u8> {
        let table: Vec<u8> = (0..strings).flat_map(|_| len_field(1, &[])).collect();
        let mut out = len_field(1, &table);
        for group in groups {
            out.extend_from_slice(&len_field(2, group));
        }
        out
    }

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            #[allow(clippy::cast_possible_truncation)]
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        #[allow(clippy::cast_possible_truncation)]
        out.push(v as u8);
    }

    /// A block holding one dense node with the given raw lat (lon 0) under
    /// the given granularity and lat_offset.
    fn scaled_dense_block(granularity: i32, lat_offset: i64, raw_lat: i64) -> Vec<u8> {
        let zz = |v: i64| ((v << 1) ^ (v >> 63)).cast_unsigned();
        let mut lat = Vec::new();
        varint(zz(raw_lat), &mut lat);
        let mut dense = len_field(1, &[0x02]);
        dense.extend_from_slice(&len_field(8, &lat));
        dense.extend_from_slice(&len_field(9, &[0x00]));
        let mut buffer = block_with_groups(&[len_field(2, &dense)]);
        varint(17 << 3, &mut buffer);
        varint(i64::from(granularity).cast_unsigned(), &mut buffer);
        varint(19 << 3, &mut buffer);
        varint(lat_offset.cast_unsigned(), &mut buffer);
        buffer
    }

    /// The checked readers - the columnar decode (extract smart, complete,
    /// multi-extract), the element accessors (every re-encoder and the other
    /// extract routes) and the node scanner (extract simple,
    /// altw, apply-changes -l) - accept and refuse the same coordinates and
    /// give the same values, the columnar decode by wrapping arithmetic it
    /// proves sound. That holds on
    /// the cancelling encoding, whose product overflows `i64` while the
    /// offset brings it back to 100 nanodegrees. On a block whose true
    /// nanodegree value is past `i64` all three refuse.
    #[test]
    fn columnar_accessors_and_scanner_agree_on_coordinates() {
        let cases: [(i32, i64, i64); 6] = [
            (100, 0, 550_000_000),
            (100, -9_223_372_036_854_775_800, 92_233_720_368_547_759),
            (100, 9_223_372_036_854_775_799, -92_233_720_368_547_759),
            (1000, 500, -35),
            // True value 100 * (i64::MAX / 50) is past i64.
            (100, 0, i64::MAX / 50),
            // Fits i64, not i32: 429.4967296 degrees, wraps to 0 when narrowed.
            (100, 429_496_729_600, 0),
        ];
        for (granularity, lat_offset, raw_lat) in cases {
            let case = format!("case {granularity} {lat_offset} {raw_lat}");
            let (mut st, mut groups) = (Vec::new(), Vec::new());
            let block = BlockBuffer::new(
                scaled_dense_block(granularity, lat_offset, raw_lat),
                None,
                &mut st,
                &mut groups,
                None,
            )
            .for_selection()
            .unwrap();
            let block = block.classify().unwrap();
            let mut columns = crate::read::columnar::DenseNodeColumns::new();
            let columnar = block
                .decode_dense_columns(&mut columns)
                .ok()
                .map(|_| columns.lats);
            let full =
                PrimitiveBlock::from_vec(scaled_dense_block(granularity, lat_offset, raw_lat))
                    .unwrap();
            let checked: Option<Vec<i32>> = full
                .elements()
                .filter_map(|e| match e {
                    Element::DenseNode(n) => Some(n.decimicro_lat().ok()),
                    _ => None,
                })
                .collect();
            let scanned =
                crate::scan::node::scale_to_decimicro(lat_offset, i64::from(granularity), raw_lat)
                    .map(|v| vec![v]);
            assert_eq!(columnar, scanned, "columnar, {case}");
            assert_eq!(checked, scanned, "checked accessor, {case}");
        }
        // The cancelling encodings scan, at 1 and -1 decimicrodegrees.
        assert_eq!(
            crate::scan::node::scale_to_decimicro(
                -9_223_372_036_854_775_800,
                100,
                92_233_720_368_547_759
            ),
            Some(1)
        );
        assert_eq!(
            crate::scan::node::scale_to_decimicro(
                9_223_372_036_854_775_799,
                100,
                -92_233_720_368_547_759
            ),
            Some(-1)
        );
    }

    /// A DenseNodes group whose packed id/lat/lon arrays hold the given counts
    /// of one-byte varints.
    fn dense_group(ids: usize, lats: usize, lons: usize) -> Vec<u8> {
        let mut dense = len_field(1, &vec![0x02u8; ids]);
        dense.extend_from_slice(&len_field(8, &vec![0x02u8; lats]));
        dense.extend_from_slice(&len_field(9, &vec![0x02u8; lons]));
        len_field(2, &dense)
    }

    /// A dense group whose `lat` array is shorter than its `id` array is a
    /// hard error at construction, not a silently truncated node run.
    ///
    /// The equal-length case is asserted first and must succeed - without it
    /// this test would pass just as well against a `from_vec` that rejects
    /// every block.
    #[test]
    fn dense_group_with_mismatched_array_lengths_is_rejected() {
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group(4, 4, 4)]))
            .expect("a dense group with equal-length arrays is valid");

        let err = PrimitiveBlock::from_vec(block_with_groups(&[dense_group(4, 2, 4)]))
            .expect_err("a short lat array must be rejected");
        assert!(
            // "mismatched" alone also appears in the way and relation array
            // messages, so name the dense guard specifically.
            format!("{err}").contains("dense group has mismatched id/lat/lon"),
            "expected the dense id/lat/lon mismatch error, got: {err}"
        );

        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(block_with_groups(&[dense_group(4, 4, 3)])),
            crate::ErrorKind::WireFormat {
                msg: "dense group has mismatched id/lat/lon array lengths"
            },
            "a short lon array must be rejected"
        );
    }

    /// A packed array whose last varint is cut mid-value is rejected rather
    /// than silently yielding one value fewer.
    ///
    /// The fixture is built so that only the mid-varint check can reject it.
    /// The `id` array's trailing continuation byte contributes no value to the
    /// count, so `id` counts 2 - and `lat`/`lon` carry 2 complete varints each
    /// to match. With equal counts the array-length equality check is satisfied
    /// and cannot fire, which is the whole point: an earlier version of this
    /// fixture gave `lat`/`lon` three values each, so disabling the mid-varint
    /// check still failed the block on the length mismatch and the test passed
    /// while testing nothing.
    #[test]
    fn dense_packed_array_ending_mid_varint_is_rejected() {
        // Two complete ids plus a dangling continuation byte; lat/lon carry
        // exactly two complete varints, so all three counts are 2.
        let mut dense = len_field(1, &[0x02, 0x02, 0x82]);
        dense.extend_from_slice(&len_field(8, &[0x02, 0x02]));
        dense.extend_from_slice(&len_field(9, &[0x02, 0x02]));
        let err = PrimitiveBlock::from_vec(block_with_groups(&[len_field(2, &dense)]))
            .expect_err("a packed array ending mid-varint must be rejected");
        assert!(
            format!("{err}").contains("mid-varint"),
            "the mid-varint check must be what rejects this, not the length \
             equality check; got: {err}"
        );

        // The same fixture with the dangling byte completed is valid, so the
        // rejection above is attributable to the truncation and not to the
        // fixture being malformed in some other way.
        let mut good = len_field(1, &[0x02, 0x02]);
        good.extend_from_slice(&len_field(8, &[0x02, 0x02]));
        good.extend_from_slice(&len_field(9, &[0x02, 0x02]));
        PrimitiveBlock::from_vec(block_with_groups(&[len_field(2, &good)]))
            .expect("the untruncated fixture must parse");
    }

    /// A ten-byte varint whose last byte carries payload past bit 63 counts as
    /// one terminal byte but decodes as nothing, so a count-only check accepted
    /// it and the dense iterator then yielded one node fewer than the id count.
    /// Every count here is 1, so only the width check can reject it.
    #[test]
    fn dense_packed_array_with_overlong_varint_is_rejected() {
        let mut overflow = vec![0x80u8; 9];
        overflow.push(0x02);
        let mut dense = len_field(1, &overflow);
        dense.extend_from_slice(&len_field(8, &[0x00]));
        dense.extend_from_slice(&len_field(9, &[0x00]));
        let err = PrimitiveBlock::from_vec(block_with_groups(&[len_field(2, &dense)]))
            .expect_err("a varint wider than 64 bits must be rejected");
        assert!(
            format!("{err}").contains("wider than 64 bits"),
            "expected the varint width check, got: {err}"
        );

        // The widest legal ten-byte varint is the passing counterpart.
        let mut widest = vec![0xffu8; 9];
        widest.push(0x01);
        let mut good = len_field(1, &widest);
        good.extend_from_slice(&len_field(8, &[0x00]));
        good.extend_from_slice(&len_field(9, &[0x00]));
        let block = PrimitiveBlock::from_vec(block_with_groups(&[len_field(2, &good)]))
            .expect("a legal ten-byte varint must parse");
        assert_eq!(block.elements().count(), 1);
    }

    /// The packed-array validators accept exactly the arrays the decoder
    /// consumes in full. Every packed iterator turns a `read_varint` error into
    /// an end of iteration, so any input the validator accepts and the decoder
    /// does not is a silently short array behind a passed parallel-length
    /// check. The oracle is the decoder itself, stopping at its first error;
    /// for the `uint32` validator it also requires every value to fit `u32`.
    #[test]
    fn packed_varint_count_matches_read_varint() {
        use crate::read::wire::Cursor;

        fn oracle(data: &[u8], max: u64) -> Option<usize> {
            let mut cursor = Cursor::new(data);
            let mut count = 0;
            while !cursor.is_empty() {
                let value = cursor.read_varint().ok()?;
                if value > max {
                    return None;
                }
                count += 1;
            }
            Some(count)
        }

        fn check(data: &[u8]) {
            assert_eq!(
                super::packed_varint_count(data).ok(),
                oracle(data, u64::MAX),
                "packed_varint_count disagrees with read_varint on {data:02x?}"
            );
            assert_eq!(
                super::packed_uint32_count(data, usize::MAX).ok(),
                oracle(data, u64::from(u32::MAX)),
                "packed_uint32_count disagrees with read_varint on {data:02x?}"
            );
        }

        // Exhaustive short strings over bytes that sit on every boundary the
        // validators care about: terminal versus continuation, payload above
        // the u32 limit in byte 4, and the tenth-byte limit of 1.
        let alphabet = [0x00u8, 0x01, 0x02, 0x0f, 0x10, 0x7f, 0x80, 0x81, 0x8f, 0xff];
        let mut buf = Vec::new();
        for len in 0..=5u32 {
            for mut index in 0..alphabet.len().pow(len) {
                buf.clear();
                for _ in 0..len {
                    buf.push(alphabet[index % alphabet.len()]);
                    index /= alphabet.len();
                }
                check(&buf);
            }
        }

        // Random strings almost never reach a tenth byte, so build that case
        // directly: every continuation run up to eleven bytes, then every
        // possible next byte, with and without a valid value before it and
        // with a terminal, a continuation, or nothing after it. The prefixes
        // put the run at every offset modulo eight, so the word-at-a-time
        // scan sees it inside a word, across a word boundary and in the
        // trailing bytes; the last prefix ends mid-varint and joins its
        // continuation bytes onto the run.
        let prefixes: [&[u8]; 10] = [
            &[],
            &[0x02],
            &[0x02; 2],
            &[0x02; 3],
            &[0x02; 4],
            &[0x02; 5],
            &[0x02; 6],
            &[0x02; 7],
            &[0x02; 8],
            &[0x02, 0x80, 0x80, 0x80, 0x80, 0x80],
        ];
        for fill in [0x80u8, 0x8f, 0xff] {
            for run in 0..=11 {
                for last in 0..=255u8 {
                    for prefix in prefixes {
                        for suffix in [&[][..], &[0x02], &[0x80], &[0x02; 9]] {
                            buf.clear();
                            buf.extend_from_slice(prefix);
                            buf.extend(std::iter::repeat_n(fill, run));
                            buf.push(last);
                            buf.extend_from_slice(suffix);
                            check(&buf);
                        }
                    }
                }
            }
        }

        // Two maximal legal runs back to back, at every offset: the carried
        // run must reset at each terminal byte.
        for offset in 0..8 {
            buf.clear();
            buf.extend(std::iter::repeat_n(0x02, offset));
            for _ in 0..2 {
                buf.extend(std::iter::repeat_n(0x80, 8));
                buf.push(0x00);
            }
            assert_eq!(super::packed_varint_count(&buf).ok(), Some(offset + 2));
            check(&buf);
        }

        // Longer pseudo-random strings, biased toward continuation bytes so
        // multi-byte and overlong varints are common.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            buf.clear();
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            #[allow(clippy::cast_possible_truncation)]
            let len = (state % 40) as usize;
            for _ in 0..len {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                #[allow(clippy::cast_possible_truncation)]
                let byte = state as u8;
                buf.push(if state & 0x300 == 0 {
                    byte & 0x7f
                } else {
                    byte | 0x80
                });
            }
            check(&buf);
        }
    }

    /// A malformed element sub-message is a hard error, not a skipped element.
    ///
    /// Each fixture pairs one valid element with one whose `keys` field
    /// declares more bytes than the sub-message contains. Before strict
    /// validation the block constructed cleanly and iteration simply yielded
    /// the valid element, so `pbfhogg cat corrupt.pbf` exited 0 having written
    /// fewer elements than it read.
    #[test]
    fn malformed_element_submessage_is_rejected() {
        // field 2 (keys), length-delimited, declares 5 bytes and supplies none.
        let truncated = [0x12u8, 0x05];

        for field in [1u8, 3, 4] {
            let mut group = len_field(field, &required_fields(field));
            PrimitiveBlock::from_vec(block_with_groups(&[group.clone()]))
                .unwrap_or_else(|e| panic!("field {field}: valid element must parse: {e}"));

            group.extend_from_slice(&len_field(field, &truncated));
            crate::test_support::assert_err_kind!(
                PrimitiveBlock::from_vec(block_with_groups(&[group])),
                crate::ErrorKind::WireFormat {
                    msg: "length-delimited field extends past end"
                },
                "field {field}: a malformed element sub-message must be rejected"
            );
        }
    }

    /// A block view over `buffer` that skipped `validate_block` - what
    /// `ValidatedBlock::into_block` builds, minus the validation. No
    /// production path can produce one; it exists so the tests below can
    /// reach the consumption side of the construction contract.
    fn unvalidated_block(mut buffer: Vec<u8>) -> PrimitiveBlock {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let fields = crate::read::wire::scan_block_fields(&buffer, &mut st, &mut gr).unwrap();
        let meta = super::WireBlock::inline_tables(&mut buffer, &st, &gr, fields);
        PrimitiveBlock::assemble(
            bytes::Bytes::from(buffer),
            &meta,
            crate::element_kind::ElementKindSet::default(),
            0,
        )
    }

    fn selected_validation(buffer: Vec<u8>) -> crate::Result<()> {
        let (mut st, mut groups) = (Vec::new(), Vec::new());
        BlockBuffer::new(buffer, None, &mut st, &mut groups, None)
            .for_selection()?
            .visit(true, |_, _| Selection::KeepTags, |_, _| Ok(()))
    }

    fn assert_extract_refusal<T>(result: crate::Result<T>, full: &crate::Error) {
        let actual = result.map(drop).unwrap_err();
        assert_eq!(
            std::mem::discriminant(actual.kind()),
            std::mem::discriminant(full.kind())
        );
        assert_eq!(actual.to_string(), full.to_string());
    }

    #[test]
    fn extract_projection_checks_the_smart_tag_lookup_on_demand() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, packed, relation};

        let fixture = |values| {
            let mut record = relation(10, &[(0, 1, 0)]);
            field_bytes(&mut record, 2, &packed([1, 2, 2]));
            field_bytes(&mut record, 3, &packed(values));
            block(
                &["", "name", "type", "boundary"],
                &[Group {
                    relations: vec![record],
                    ..Group::default()
                }],
            )
        };
        for (values, expected) in [([4, 3, 4], Some("boundary")), ([3, 4, 3], None)] {
            let bytes = fixture(values);
            let full = crate::test_support::assert_err_kind!(
                PrimitiveBlock::from_vec(bytes.clone()),
                crate::ErrorKind::StringtableIndexOutOfBounds { index: 4 },
            );
            let (mut st, mut groups) = (Vec::new(), Vec::new());
            let block = BlockBuffer::new(bytes, None, &mut st, &mut groups, None)
                .for_selection()
                .unwrap();
            let classified = block.classify().unwrap();
            let relation = classified.relations().next().unwrap();
            assert!(matches!(
                relation.members().next(),
                Some(crate::MemberId::Node(1))
            ));
            match expected {
                Some(value) => assert_eq!(relation.tag_value("type").unwrap(), Some(value)),
                None => assert_extract_refusal(relation.tag_value("type"), &full),
            }
            assert_extract_refusal(block.visit_retained(|_, _| true, |_| Ok(())), &full);
            block.visit_retained(|_, _| false, |_| Ok(())).unwrap();
            assert_extract_refusal(block.validate_passthrough(), &full);
        }
    }

    #[test]
    fn extract_validates_dense_metadata_when_a_retained_node_needs_it() {
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, packed};

        let mut nodes = dense(&[(1, 0, 0), (2, 1, 1)], &[0, 0]);
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([3]));
        field_bytes(&mut nodes, 5, &info);
        let bytes = block(
            &[""],
            &[Group {
                dense: Some(nodes),
                ..Group::default()
            }],
        );
        let full = crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(bytes.clone()),
            crate::ErrorKind::WireFormat {
                msg: "dense denseinfo array length does not match the id array"
            },
        );
        let (mut st, mut groups) = (Vec::new(), Vec::new());
        let block = BlockBuffer::new(bytes, None, &mut st, &mut groups, None)
            .for_selection()
            .unwrap();
        let mut columns = crate::read::columnar::DenseNodeColumns::new();
        assert_eq!(
            block
                .classify()
                .unwrap()
                .decode_dense_columns(&mut columns)
                .unwrap(),
            2
        );
        block.visit_retained(|_, _| false, |_| Ok(())).unwrap();
        assert_extract_refusal(block.visit_retained(|_, id| id == 2, |_| Ok(())), &full);
    }

    /// A deleted record classifies at the undefined location, dense (packed
    /// and unpacked `visible`, in a second group so the row offset counts)
    /// and plain, while its row and ID stay; the other DenseInfo columns
    /// are not what decides it.
    #[test]
    fn classification_places_deleted_records_at_the_undefined_location() {
        use crate::read::wire_fixtures::{
            Group, block, dense, field_bytes, field_varint, packed, plain_node, zigzag,
        };

        let mut first = dense(&[(1, 10, 20), (2, 30, 40)], &[]);
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([1, 1]));
        field_bytes(&mut info, 6, &packed([1, 0]));
        field_bytes(&mut first, 5, &info);
        let mut second = dense(&[(3, 50, 60)], &[]);
        let mut info = Vec::new();
        field_varint(&mut info, 6, 0);
        field_bytes(&mut second, 5, &info);
        let mut deleted_plain = Vec::new();
        field_varint(&mut deleted_plain, 1, zigzag(4));
        let mut info = Vec::new();
        field_varint(&mut info, 1, 2);
        field_varint(&mut info, 6, 0);
        field_bytes(&mut deleted_plain, 4, &info);
        field_varint(&mut deleted_plain, 8, zigzag(70));
        field_varint(&mut deleted_plain, 9, zigzag(80));
        let bytes = block(
            &[""],
            &[
                Group {
                    dense: Some(first),
                    ..Group::default()
                },
                Group {
                    dense: Some(second),
                    ..Group::default()
                },
                Group {
                    nodes: vec![deleted_plain, plain_node(5, 90, 100, &[], None)],
                    ..Group::default()
                },
            ],
        );
        let (mut st, mut groups) = (Vec::new(), Vec::new());
        let block = BlockBuffer::new(bytes, None, &mut st, &mut groups, None)
            .for_selection()
            .unwrap();
        let classified = block.classify().unwrap();
        let mut columns = crate::read::columnar::DenseNodeColumns::new();
        assert_eq!(classified.decode_dense_columns(&mut columns).unwrap(), 3);
        let undefined = super::UNDEFINED_LOCATION;
        assert_eq!(columns.ids, [1, 2, 3]);
        assert_eq!(columns.lats, [10, undefined, undefined]);
        assert_eq!(columns.lons, [20, undefined, undefined]);
        let plain: Vec<_> = classified
            .plain_locations()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(plain, [(4, undefined, undefined), (5, 90, 100)]);
    }

    /// Classification reads a plain node's `visible`, so an `Info` it
    /// cannot frame is refused there.
    #[test]
    fn classification_refuses_a_truncated_plain_info() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, plain_node};

        let mut node = plain_node(7, 1, 1, &[], None);
        field_bytes(&mut node, 4, &[0x08]);
        let bytes = block(
            &[""],
            &[Group {
                nodes: vec![node],
                ..Group::default()
            }],
        );
        let (mut st, mut groups) = (Vec::new(), Vec::new());
        let block = BlockBuffer::new(bytes, None, &mut st, &mut groups, None)
            .for_selection()
            .unwrap();
        let classified = block.classify().unwrap();
        let err = classified
            .plain_locations()
            .find_map(std::result::Result::err)
            .expect("a truncated Info must be refused");
        assert!(
            matches!(
                err.kind(),
                crate::ErrorKind::WireFormat {
                    msg: "truncated varint"
                }
            ),
            "got: {err}"
        );
    }

    /// A present `visible` column shorter than the IDs is refused by
    /// classification, which now reads it.
    #[test]
    fn classification_refuses_a_short_visible_column() {
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, packed};

        let mut nodes = dense(&[(1, 0, 0), (2, 1, 1)], &[]);
        let mut info = Vec::new();
        field_bytes(&mut info, 6, &packed([0]));
        field_bytes(&mut nodes, 5, &info);
        let bytes = block(
            &[""],
            &[Group {
                dense: Some(nodes),
                ..Group::default()
            }],
        );
        let (mut st, mut groups) = (Vec::new(), Vec::new());
        let block = BlockBuffer::new(bytes, None, &mut st, &mut groups, None)
            .for_selection()
            .unwrap();
        let mut columns = crate::read::columnar::DenseNodeColumns::new();
        let err = block
            .classify()
            .unwrap()
            .decode_dense_columns(&mut columns)
            .unwrap_err();
        assert!(
            err.to_string().contains("visible array length"),
            "got: {err}"
        );
    }

    fn assert_extract_structural_refusal(bytes: Vec<u8>, claim: Option<crate::ElementKind>) {
        let (mut st, mut groups) = (Vec::new(), Vec::new());
        let full = BlockBuffer::new(bytes.clone(), None, &mut st, &mut groups, claim)
            .block()
            .unwrap_err();
        let block = BlockBuffer::new(bytes, None, &mut st, &mut groups, claim)
            .for_selection()
            .unwrap();
        assert_extract_refusal(block.classify(), &full);
        assert_extract_refusal(block.visit_retained(|_, _| false, |_| Ok(())), &full);
    }

    #[test]
    fn extract_projection_retains_structure_and_kind_checks() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, packed, relation, way};

        let mut broken_way = way(10, &[1], (0, 0));
        field_bytes(&mut broken_way, 9, &packed([0]));
        let broken_members = {
            let mut rel = required_fields(4);
            field_bytes(&mut rel, 8, &packed([0]));
            rel
        };
        let malformed = [
            (
                Group {
                    ways: vec![broken_way],
                    ..Group::default()
                },
                None,
            ),
            (
                Group {
                    relations: vec![broken_members],
                    ..Group::default()
                },
                None,
            ),
            (
                Group {
                    relations: vec![relation(10, &[])],
                    ..Group::default()
                },
                Some(crate::ElementKind::Way),
            ),
        ];
        for (group, claim) in malformed {
            assert_extract_structural_refusal(block(&[""], &[group]), claim);
        }
        let bad_strings = len_field(1, &len_field(1, &[0xff]));
        assert_extract_structural_refusal(bad_strings, None);
    }

    #[test]
    fn selecting_every_record_matches_full_validation_on_mutated_blocks() {
        use crate::read::wire_fixtures::{mutations, projection_fixtures};

        for (fixture, bytes) in projection_fixtures() {
            for (mutation, input) in
                std::iter::once(("as built".to_owned(), bytes.clone())).chain(mutations(&bytes))
            {
                let full = PrimitiveBlock::from_vec(input.clone()).map(drop);
                let selected = selected_validation(input);
                assert_eq!(
                    selected.as_ref().map_err(ToString::to_string),
                    full.as_ref().map_err(ToString::to_string),
                    "{fixture}: {mutation}"
                );
            }
        }
    }

    /// Each fixture has one fault, and both the full construction and a
    /// selection that keeps the element name that one. Comparing the two alone
    /// would also pass where both met some other fault of the fixture first.
    #[test]
    fn selected_fields_name_the_fault_of_malformed_tags_and_metadata() {
        use crate::test_support::BlockFault::{self, StringIndex, Wire};

        let out_of_bounds = 63;
        let not_in_table = StringIndex(63);
        // An empty run, then one whose key is too wide.
        let mut oversized = vec![0];
        varint(1 << 31, &mut oversized);
        oversized.extend_from_slice(&[1, 0]);
        let runs = Wire("dense keys_vals describes a different number of nodes than the id array");
        let no_value = Wire("dense keys_vals ends with a key that has no value");
        let dense_tags = [
            (vec![1, 1, 0], runs), // Too few.
            (vec![0, 0, 0], runs), // Too many.
            (vec![0, 1], no_value),
            (vec![0, 0x80], Wire("truncated varint")), // Incomplete key.
            (vec![0, 1, 0x80], Wire("truncated varint")), // Incomplete value.
            (vec![0, out_of_bounds, 1, 0], not_in_table),
            (vec![0, 1, out_of_bounds, 0], not_in_table),
            (oversized, Wire("dense tag string index exceeds int32")),
        ];
        let mut malformed = dense_tags
            .iter()
            .map(|(tags, fault)| (dense_group_with(2, tags, None), *fault))
            .collect::<Vec<_>>();
        malformed.push((
            dense_group_with(2, &[], Some(&[0x0a, 0x05, 0x02])),
            Wire("length-delimited field extends past end"),
        ));
        for field in 1..=6 {
            malformed.push((
                dense_group_with(2, &[], Some(&packed(field, 1))),
                Wire(if field == 6 {
                    "dense denseinfo visible array length does not match the id array"
                } else {
                    "dense denseinfo array length does not match the id array"
                }),
            ));
            malformed.push((
                dense_group_with(2, &[], Some(&len_field(field, &[0x80]))),
                Wire("packed varint array ends mid-varint"),
            ));
        }
        for field in [1, 3, 4] {
            let mut oversized = Vec::new();
            varint(1 << 32, &mut oversized);
            for (rest, fault) in [
                (len_field(4, &[0x08]), Wire("truncated varint")),
                (
                    [len_field(2, &[out_of_bounds]), packed(3, 1)].concat(),
                    not_in_table,
                ),
                (
                    [packed(2, 1), len_field(3, &oversized)].concat(),
                    Wire("tag string index exceeds uint32"),
                ),
            ] {
                malformed.push((
                    len_field(field, &[required_fields(field), rest].concat()),
                    fault,
                ));
            }
        }
        for (group, fault) in malformed {
            let input = block_with_groups(&[group]);
            let full = PrimitiveBlock::from_vec(input.clone()).unwrap_err();
            let selected = selected_validation(input).unwrap_err();
            for err in [full, selected] {
                assert_eq!(BlockFault::of(&err), fault, "{err}");
            }
        }
    }

    /// A block built through `BlockBuffer`, with one scratch pair and one
    /// pool shared across every case, is the block its bytes describe on
    /// their own (the unvalidated assembly of the same bytes: string table,
    /// groups, scalar fields, size, and the kinds and element count its
    /// elements show), however the cases before it ended; and every path
    /// (refused, projected and dropped, built and dropped) hands the bytes
    /// back to the pool.
    #[test]
    fn a_block_buffer_builds_what_its_bytes_describe_and_recycles_on_every_path() {
        use super::{BlockBuffer, NoProjection};
        use crate::read::wire_fixtures::{mutations, projection_fixtures};

        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let pool = crate::blob::DecompressPool::new(&host.invocation);
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let returned = |what: &str| {
            assert!(
                pool.get().capacity() > 0,
                "{what}: the bytes went back to the pool"
            );
        };
        for (what, bytes) in projection_fixtures() {
            let cases =
                std::iter::once(("as built".to_owned(), bytes.clone())).chain(mutations(&bytes));
            for (how, input) in cases {
                let what = format!("{what}, {how}");
                let owned = || {
                    let mut buf = Vec::with_capacity(input.len() + 16);
                    buf.extend_from_slice(&input);
                    buf
                };

                let built = BlockBuffer::new(owned(), Some(&pool), &mut st, &mut gr, None).block();
                if let Ok(block) = built {
                    let raw = unvalidated_block(input.clone());
                    assert_eq!(block.decompressed_size(), input.len(), "{what}");
                    assert_eq!(block.coord_framing(), raw.coord_framing(), "{what}");
                    assert_eq!(block.date_granularity(), raw.date_granularity(), "{what}");
                    assert_eq!(block.string_table_len(), raw.string_table_len(), "{what}");
                    for i in 0..raw.string_table_len() {
                        assert_eq!(
                            block.data.wire.stringtable.get(i),
                            raw.data.wire.stringtable.get(i),
                            "{what}, string {i}"
                        );
                    }
                    assert_eq!(
                        block.data.wire.group_count(),
                        raw.data.wire.group_count(),
                        "{what}"
                    );
                    for i in 0..raw.data.wire.group_count() {
                        assert_eq!(
                            block.data.wire.group(i),
                            raw.data.wire.group(i),
                            "{what}, group {i}"
                        );
                    }
                    let mut kinds = crate::element_kind::ElementKindSet::default();
                    let mut count = 0_u64;
                    for element in raw.elements() {
                        count += 1;
                        kinds.add(match element {
                            Element::DenseNode(_) | Element::Node(_) => crate::ElementKind::Node,
                            Element::Way(_) => crate::ElementKind::Way,
                            Element::Relation(_) => crate::ElementKind::Relation,
                        });
                    }
                    assert_eq!(block.element_count(), count, "{what}");
                    assert_eq!(block.kinds, kinds, "{what}");
                    drop(block);
                }
                returned(&what);

                let projected = BlockBuffer::new(owned(), Some(&pool), &mut st, &mut gr, None)
                    .project(|_, _| NoProjection)
                    .map(drop);
                let constructed = PrimitiveBlock::from_vec(input.clone()).map(drop);
                assert_eq!(projected.is_ok(), constructed.is_ok(), "{what}");
                returned(&what);

                // The borrowed entry refuses what construction refuses,
                // with the same error, and leaves the bytes as they were.
                let borrowed = input.clone();
                let in_place =
                    super::validate_in_place(&borrowed, &mut st, &mut gr, None, |_, _| {
                        NoProjection
                    })
                    .map(drop);
                assert_eq!(
                    in_place.as_ref().map_err(ToString::to_string),
                    constructed.as_ref().map_err(ToString::to_string),
                    "{what}"
                );
                assert_eq!(borrowed, input, "{what}: validated in place, untouched");
            }
        }
    }

    /// Run `consume` and return its panic message, failing if it does not
    /// panic.
    fn panic_message(consume: impl FnOnce()) -> String {
        let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(consume))
            .expect_err("consumption must panic");
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default()
    }

    /// Construction refuses `buffer` with the wire-format error `cause`, the
    /// public contract the consumer panics below stand behind.
    fn refused_at_construction(buffer: &[u8], cause: &str) {
        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(buffer.to_vec()),
            crate::ErrorKind::WireFormat { msg } if *msg == cause,
            "construction must refuse the fixture for its fault: {cause}"
        );
    }

    /// Bytes that block construction refuses are refused there, and a
    /// consumer handed them anyway (a block view that bypassed
    /// `validate_block`) panics naming the broken invariant instead
    /// of reading a corrupt dense group as no nodes, dropping dense metadata,
    /// or skipping an element.
    ///
    /// Each case is checked on both sides: `from_vec` returns `Err` (the
    /// public contract), and every consumer that re-parses those bytes
    /// panics with a message naming what failed (the internal invariant).
    /// The three dense failures are distinct parsers: `WireGroup::dense`
    /// (a repeated `dense` field), `WireDenseNodes::parse` (a truncated
    /// field inside `DenseNodes`) and `WireDenseInfo::parse` (a truncated
    /// field inside `denseinfo`).
    #[test]
    #[allow(clippy::too_many_lines)]
    fn consumers_panic_on_bytes_construction_would_refuse() {
        // A length-delimited field 1 declaring 5 bytes and supplying 1.
        let truncated_field = [0x0au8, 0x05, 0x02];

        let mut repeated_dense = len_field(2, &[]);
        repeated_dense.extend_from_slice(&len_field(2, &[]));
        let bad_dense_nodes = len_field(2, &truncated_field);
        let bad_dense_info = dense_group_with(1, &[], Some(&truncated_field));

        let truncated = "length-delimited field extends past end";
        let dense_cases = [
            (
                repeated_dense,
                "PrimitiveGroup.dense",
                crate::read::wire::DUP_GROUP_DENSE,
            ),
            (bad_dense_nodes, "DenseNodes", truncated),
            (bad_dense_info.clone(), "DenseInfo", truncated),
        ];
        for (group, what, cause) in dense_cases {
            let buffer = block_with_groups(&[group]);
            refused_at_construction(&buffer, cause);
            let expected = format!("{what} failed to parse after PrimitiveBlock construction");

            let block = unvalidated_block(buffer.clone());
            let msg = panic_message(|| {
                block.groups().for_each(|g| g.dense_nodes().for_each(drop));
            });
            assert!(msg.contains(&expected), "dense_nodes, {what}: {msg}");

            let block = unvalidated_block(buffer.clone());
            let msg = panic_message(|| block.elements().for_each(drop));
            assert!(msg.contains(&expected), "elements, {what}: {msg}");

            let block = unvalidated_block(buffer.clone());
            let msg = panic_message(|| block.for_each_element(|_| {}));
            assert!(msg.contains(&expected), "for_each_element, {what}: {msg}");

            if what != "DenseInfo" {
                // The metadata-skipping iterator and the columnar decode never
                // parse `denseinfo`, so only the group-level failures reach
                // them.
                let block = unvalidated_block(buffer.clone());
                let msg = panic_message(|| block.elements_skip_metadata().for_each(drop));
                assert!(
                    msg.contains(&expected),
                    "elements_skip_metadata, {what}: {msg}"
                );

                let block = unvalidated_block(buffer);
                let msg = panic_message(|| {
                    let block = super::ClassificationBlock {
                        wire: &block.data.wire,
                        kinds: Default::default(),
                    };
                    let mut columns = crate::read::columnar::DenseNodeColumns::new();
                    let _decoded = block.decode_dense_columns(&mut columns);
                });
                assert!(
                    msg.contains(&expected),
                    "decode_dense_columns, {what}: {msg}"
                );
            }
        }

        // The metadata-skipping iterator still reads the nodes of a group
        // whose only defect is its denseinfo: it never looks at it.
        let block = unvalidated_block(block_with_groups(&[bad_dense_info]));
        assert_eq!(block.elements_skip_metadata().count(), 1);

        // `keys_vals` that `validate_dense_keys_vals` refuses: a key varint
        // cut short, a value varint cut short, and a final key with no value.
        // `DenseNodeIter` walks the same varints per node; it used to end the
        // node's tags early.
        let keys_vals_cases: [(&[u8], usize, &str, &str); 3] = [
            (&[0x81], 1, "DenseNodes keys_vals key", "truncated varint"),
            (
                &[0x01, 0x81],
                1,
                "DenseNodes keys_vals value",
                "truncated varint",
            ),
            (
                &[0x01, 0x01, 0x00, 0x02],
                2,
                "DenseNodes keys_vals value",
                "dense keys_vals ends with a key that has no value",
            ),
        ];
        for (keys_vals, nodes, what, cause) in keys_vals_cases {
            let buffer = block_with_groups(&[dense_group_with(nodes, keys_vals, None)]);
            refused_at_construction(&buffer, cause);
            let expected = format!("{what} failed to parse after PrimitiveBlock construction");
            for skip_metadata in [false, true] {
                let block = unvalidated_block(buffer.clone());
                let msg = panic_message(|| {
                    if skip_metadata {
                        block.elements_skip_metadata().for_each(drop);
                    } else {
                        block.elements().for_each(drop);
                    }
                });
                assert!(
                    msg.contains(&expected),
                    "{what}, skip {skip_metadata}: {msg}"
                );
            }
        }

        // A valid element followed by one whose `keys` field declares more
        // bytes than it holds, on each element kind: used to be skipped.
        let truncated_element = [0x12u8, 0x05];
        for (field, what) in [(1u8, "Node"), (3, "Way"), (4, "Relation")] {
            let mut group = len_field(field, &required_fields(field));
            group.extend_from_slice(&len_field(field, &truncated_element));
            let buffer = block_with_groups(&[group]);
            refused_at_construction(&buffer, truncated);
            let expected = format!("{what} failed to parse after PrimitiveBlock construction");

            let block = unvalidated_block(buffer.clone());
            let msg = panic_message(|| block.elements().for_each(drop));
            assert!(msg.contains(&expected), "elements, {what}: {msg}");

            let block = unvalidated_block(buffer.clone());
            let msg = panic_message(|| block.elements_skip_metadata().for_each(drop));
            assert!(
                msg.contains(&expected),
                "elements_skip_metadata, {what}: {msg}"
            );

            let block = unvalidated_block(buffer);
            let msg = panic_message(|| block.for_each_element(|_| {}));
            assert!(msg.contains(&expected), "group iterator, {what}: {msg}");
        }
    }

    /// A packed varint array holding `count` one-byte values.
    fn packed(field: u8, count: usize) -> Vec<u8> {
        len_field(field, &vec![0x02u8; count])
    }

    /// Mismatched `keys`/`vals` tag arrays are a hard error on every element
    /// kind, not a silently dropped final tag.
    ///
    /// `TagIter` and `RawTagIter` zip the two arrays and stop at the shorter,
    /// so before this check a way whose `vals` array lost its last entry kept
    /// every other tag and reported success - `pbfhogg tags-filter` would then
    /// silently fail to match on the dropped tag.
    ///
    /// The matched-length case is asserted first for each kind and must
    /// succeed, so the test cannot pass against a validator that rejects
    /// everything.
    #[test]
    fn mismatched_keys_vals_arrays_are_rejected_on_every_element_kind() {
        // Group field 1 = Node, 3 = Way, 4 = Relation.
        for field in [1u8, 3, 4] {
            let mut ok = required_fields(field);
            ok.extend_from_slice(&packed(2, 3));
            ok.extend_from_slice(&packed(3, 3));
            PrimitiveBlock::from_vec(block_with_groups(&[len_field(field, &ok)]))
                .unwrap_or_else(|e| panic!("field {field}: equal keys/vals must parse: {e}"));

            let mut short = required_fields(field);
            short.extend_from_slice(&packed(2, 3));
            short.extend_from_slice(&packed(3, 2));
            let err = PrimitiveBlock::from_vec(block_with_groups(&[len_field(field, &short)]))
                .expect_err("a short vals array must be rejected");
            assert!(
                format!("{err}").contains("keys/vals"),
                "field {field}: expected a keys/vals error, got: {err}"
            );
        }
    }

    /// `TagIter` on a tag index past the string table: its `size_hint` lower
    /// bound must not promise the remaining tags (iteration ends there), and
    /// the end is final - the tags after the bad one never resume. The
    /// zipped `RawTagIter` hint stays exact on the same arrays.
    #[test]
    fn tag_string_indices_past_the_table_are_refused_at_construction() {
        // The fixture string table has one entry, index 0. A tag index past
        // it is refused whatever the element kind, key or value position,
        // and wherever in the list it sits; an overlong encoding of index 0
        // resolves, as a decoder reads it.
        let element = |keys: &[u8], vals: &[u8]| {
            let mut e = vec![0x08u8, 0x01];
            e.extend_from_slice(&len_field(2, keys));
            e.extend_from_slice(&len_field(3, vals));
            e
        };
        for field in [3u8, 4] {
            for (keys, vals) in [
                (&[0x00, 0x01, 0x00][..], &[0x00, 0x00, 0x00][..]),
                (&[0x00, 0x00][..], &[0x00, 0x01][..]),
                (&[0x81, 0x80, 0x80, 0x80, 0x00][..], &[0x00][..]),
            ] {
                let err = PrimitiveBlock::from_vec(block_with_table(
                    1,
                    &[len_field(field, &element(keys, vals))],
                ))
                .expect_err("a tag index past the table must be refused");
                assert!(
                    matches!(
                        err.kind(),
                        crate::error::ErrorKind::StringtableIndexOutOfBounds { index: 1 }
                    ),
                    "field {field}, keys {keys:02x?}, vals {vals:02x?}: {err}"
                );
            }
            let block = PrimitiveBlock::from_vec(block_with_table(
                1,
                &[len_field(field, &element(&[0x80, 0x80, 0x00], &[0x00]))],
            ))
            .expect("an overlong index 0 resolves");
            let tags: Vec<_> = match block.elements().next() {
                Some(Element::Way(w)) => w.tags().collect(),
                Some(Element::Relation(r)) => r.tags().collect(),
                other => panic!("unexpected element {other:?}"),
            };
            assert_eq!(tags, [("", "")]);
        }
        // Dense: a nonzero key is a string index (0 is the run separator);
        // the value position is covered with a larger table in
        // `blob_meta/scan.rs`.
        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(block_with_table(
                1,
                &[dense_group_with(1, &[0x01, 0x00], None)],
            )),
            crate::ErrorKind::StringtableIndexOutOfBounds { .. },
            "a dense key past the table must be refused"
        );
    }

    /// A packed array on a regular element that ends mid-varint is rejected
    /// rather than silently yielding one value fewer.
    ///
    /// The dense equivalent is covered above; this is the regular-element path,
    /// which reaches a different validator.
    #[test]
    fn regular_element_packed_array_ending_mid_varint_is_rejected() {
        // A way whose refs array's final varint sets the continuation bit and
        // has no successor byte.
        let mut way = vec![0x08u8, 0x01];
        way.extend_from_slice(&len_field(8, &[0x02, 0x02, 0x82]));
        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(block_with_groups(&[len_field(3, &way)])),
            crate::ErrorKind::WireFormat {
                msg: "packed varint array ends mid-varint"
            },
            "a refs array ending mid-varint must be rejected"
        );

        // The same way with a complete final varint is valid.
        let mut good = vec![0x08u8, 0x01];
        good.extend_from_slice(&len_field(8, &[0x02, 0x02, 0x02]));
        PrimitiveBlock::from_vec(block_with_groups(&[len_field(3, &good)]))
            .expect("a complete refs array must parse");
    }

    /// A way's `LocationsOnWays` coordinate arrays must run parallel to each
    /// other and to `refs`.
    ///
    /// `WayNodeLocationsIter` zips `lat` against `lon` and stops at the
    /// shorter, so a truncated `lon` silently shortens the geometry - for a
    /// closed way that turns a ring into an open line and changes what
    /// point-in-polygon answers, with no error anywhere.
    ///
    /// A way with no coordinate arrays at all is the common case (no
    /// `LocationsOnWays` feature) and must stay valid; it is asserted first.
    #[test]
    fn way_node_location_arrays_must_match_refs() {
        let with_refs_only = {
            let mut way = vec![0x08u8, 0x01];
            way.extend_from_slice(&packed(8, 3));
            way
        };
        PrimitiveBlock::from_vec(block_with_groups(&[len_field(3, &with_refs_only)]))
            .expect("a way without node locations must stay valid");

        let build = |refs: usize, lats: usize, lons: usize| {
            let mut way = vec![0x08u8, 0x01];
            way.extend_from_slice(&packed(8, refs));
            way.extend_from_slice(&packed(9, lats));
            way.extend_from_slice(&packed(10, lons));
            block_with_groups(&[len_field(3, &way)])
        };

        PrimitiveBlock::from_vec(build(3, 3, 3))
            .expect("parallel refs/lat/lon arrays must be valid");

        let err = PrimitiveBlock::from_vec(build(3, 3, 2))
            .expect_err("a short lon array must be rejected");
        assert!(
            format!("{err}").contains("lat/lon"),
            "expected a lat/lon mismatch error, got: {err}"
        );

        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(build(3, 2, 2)),
            crate::ErrorKind::WireFormat {
                msg: "way has a node-location count that disagrees with its node-reference count"
            },
            "coordinates that do not cover every node ref must be rejected"
        );
    }

    /// A relation's three parallel member arrays must agree in length.
    ///
    /// `RelMemberIter` zips `roles_sid`, `memids` and `types` and ends as soon
    /// as any one runs out, so a short `types` array drops trailing members
    /// from a multipolygon - the ring assembler then builds a wrong geometry
    /// from an incomplete member list rather than failing.
    #[test]
    fn mismatched_relation_member_arrays_are_rejected() {
        let build = |roles: usize, memids: usize, types: usize| {
            let mut rel = vec![0x08u8, 0x01];
            rel.extend_from_slice(&packed(8, roles));
            rel.extend_from_slice(&packed(9, memids));
            rel.extend_from_slice(&packed(10, types));
            block_with_groups(&[len_field(4, &rel)])
        };

        PrimitiveBlock::from_vec(build(3, 3, 3)).expect("parallel member arrays must be valid");

        let err = PrimitiveBlock::from_vec(build(3, 3, 2))
            .expect_err("a short types array must be rejected");
        assert!(
            format!("{err}").contains("member array"),
            "expected a member-array mismatch error, got: {err}"
        );

        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(build(3, 2, 3)),
            crate::ErrorKind::WireFormat {
                msg: "relation has mismatched roles_sid/memids/types member array lengths"
            },
            "a short memids array must be rejected"
        );
    }

    /// A corrupt `Info` sub-message is a hard error rather than silently
    /// becoming default metadata (version 0, timestamp 0), which is
    /// indistinguishable from genuinely absent metadata.
    #[test]
    fn malformed_element_info_is_rejected() {
        // Node with field 4 (info) whose body is a varint field with no value.
        let bad_info = len_field(4, &[0x08]);
        let mut node = required_fields(1);
        node.extend_from_slice(&bad_info);
        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(block_with_groups(&[len_field(1, &node)])),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            },
            "a truncated Info sub-message must be rejected"
        );

        // Same node with a well-formed info (version = 1) still parses.
        let mut good = required_fields(1);
        good.extend_from_slice(&len_field(4, &[0x08, 0x01]));
        PrimitiveBlock::from_vec(block_with_groups(&[len_field(1, &good)]))
            .expect("a well-formed Info sub-message must parse");

        // A malformed Info followed by a valid one: the element parser used to
        // keep only the last, so validation saw the valid one and the
        // malformed one went unchecked. Two data-bearing Infos are refused, so
        // this node has two faults, and either may be the one that is named.
        let mut shadowed = required_fields(1);
        shadowed.extend_from_slice(&bad_info);
        shadowed.extend_from_slice(&len_field(4, &[0x08, 0x01]));
        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(block_with_groups(&[len_field(1, &shadowed)])),
            crate::ErrorKind::WireFormat { msg }
                if *msg == "truncated varint" || msg.contains("Node.info appears twice"),
            "a malformed Info shadowed by a later valid one must be rejected"
        );
        let mut twice = good;
        twice.extend_from_slice(&len_field(4, &[0x08, 0x01]));
        crate::test_support::assert_err_kind!(
            PrimitiveBlock::from_vec(block_with_groups(&[len_field(1, &twice)])),
            crate::ErrorKind::WireFormat { msg } if msg.contains("Node.info appears twice"),
            "two valid Infos must be rejected"
        );
    }

    /// `info()` reads present metadata through the validated slice and
    /// absent metadata as `None` (checked on `version`), on all three element
    /// kinds.
    #[test]
    fn element_info_reads_present_and_absent_metadata() {
        for group_field in [1, 3, 4] {
            let without_info = required_fields(group_field);
            let mut with_info = without_info.clone();
            with_info.extend_from_slice(&len_field(4, &[0x08, 0x07])); // version = 7
            let block = PrimitiveBlock::from_vec(block_with_groups(&[
                len_field(group_field, &with_info),
                len_field(group_field, &without_info),
            ]))
            .expect("valid elements");
            let versions: Vec<Option<i32>> = block
                .elements()
                .map(|element| match element {
                    Element::Node(n) => n.info().version(),
                    Element::Way(w) => w.info().version(),
                    Element::Relation(r) => r.info().version(),
                    other => panic!("unexpected element {other:?}"),
                })
                .collect();
            assert_eq!(versions, vec![Some(7), None], "group field {group_field}");
        }
    }

    /// A dense group with `n` one-byte ids/lats/lons plus a raw `keys_vals`
    /// body and an optional raw `denseinfo` body.
    fn dense_group_with(n: usize, keys_vals: &[u8], denseinfo: Option<&[u8]>) -> Vec<u8> {
        let mut dense = len_field(1, &vec![0x02u8; n]);
        if let Some(info) = denseinfo {
            dense.extend_from_slice(&len_field(5, info));
        }
        dense.extend_from_slice(&len_field(8, &vec![0x02u8; n]));
        dense.extend_from_slice(&len_field(9, &vec![0x02u8; n]));
        dense.extend_from_slice(&len_field(10, keys_vals));
        len_field(2, &dense)
    }

    /// `keys_vals` must describe exactly as many per-node tag runs as there
    /// are ids.
    ///
    /// Nothing in the encoding states the node count, so a short array used to
    /// leave the trailing nodes silently untagged and a long one silently
    /// discarded its tail - `DenseNodeIter` walks it lazily and cannot report
    /// either. Every assertion below is on the run-count message specifically,
    /// which only `validate_dense_keys_vals` produces: the id/lat/lon length
    /// equality and the mid-varint scan both hold for these fixtures, so
    /// neither can be what fires.
    #[test]
    fn dense_keys_vals_run_count_must_match_the_id_array() {
        // Two nodes, two terminated runs.
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[0x01, 0x01, 0x00, 0x02, 0x02, 0x00],
            None,
        )]))
        .expect("two runs for two nodes must parse");

        // An absent keys_vals means "no node here has tags" and stays legal.
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(2, &[], None)]))
            .expect("an empty keys_vals must parse");

        let short = PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[0x01, 0x01, 0x00],
            None,
        )]))
        .expect_err("one run for two nodes must be rejected");
        assert!(
            format!("{short}").contains("keys_vals describes a different number of nodes"),
            "the run-count check must be what rejects this, got: {short}"
        );

        let long = PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[0x01, 0x01, 0x00, 0x02, 0x02, 0x00, 0x03, 0x03, 0x00],
            None,
        )]))
        .expect_err("three runs for two nodes must be rejected");
        assert!(
            format!("{long}").contains("keys_vals describes a different number of nodes"),
            "the run-count check must be what rejects this, got: {long}"
        );

        // A final run that ends without its 0 terminator still describes one
        // node - some writers omit the trailing delimiter, and rejecting that
        // would reject conforming-enough real files.
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[0x01, 0x01, 0x00, 0x02, 0x02],
            None,
        )]))
        .expect("a final run without a trailing delimiter must parse");

        // A key with no value is corruption: DenseTagIter would drop the tag.
        let dangling = PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[0x01, 0x01, 0x00, 0x02],
            None,
        )]))
        .expect_err("a key with no value must be rejected");
        assert!(
            format!("{dangling}").contains("keys_vals ends with a key that has no value"),
            "the dangling-key check must be what rejects this, got: {dangling}"
        );
    }

    /// Every `denseinfo` array must be either absent or exactly as long as the
    /// id array.
    ///
    /// `DenseNodeInfoIter` zips the six arrays and stops at the shortest, so a
    /// short one made metadata vanish for every node from that point on while
    /// iteration reported success. The fixtures keep id/lat/lon equal and every
    /// packed array complete, so only the denseinfo check can fire.
    #[test]
    fn dense_denseinfo_arrays_must_match_the_id_array() {
        // version, timestamp, changeset, uid, user_sid - fields 1..=5.
        let full: Vec<u8> = (1u8..=5).flat_map(|f| packed(f, 2)).collect();
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(2, &[], Some(&full))]))
            .expect("five full-length info arrays must parse");

        // Absent denseinfo entirely is legal - metadata is optional.
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(2, &[], None)]))
            .expect("an absent denseinfo must parse");

        let mut short: Vec<u8> = packed(1, 1);
        short.extend((2u8..=5).flat_map(|f| packed(f, 2)));
        let err =
            PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(2, &[], Some(&short))]))
                .expect_err("a short version array must be rejected");
        assert!(
            format!("{err}").contains("denseinfo array length does not match"),
            "the denseinfo length check must be what rejects this, got: {err}"
        );

        // Some but not all of the columns, as libosmium writes under
        // `add_metadata`: legal, but each present one must still be full.
        let partial: Vec<u8> = (1u8..=2).flat_map(|f| packed(f, 2)).collect();
        let block = PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[],
            Some(&partial),
        )]))
        .expect("a partial-column denseinfo must parse");
        // Every node keeps its metadata: version 2 (int32 varint 2) and the
        // timestamps 1 then 2 (sint64 deltas, zigzag 2 = +1).
        let read: Vec<_> = block
            .elements()
            .map(|e| match e {
                crate::Element::DenseNode(n) => {
                    let info = n.info().expect("partial-column node keeps its info");
                    let columns = info.columns();
                    assert!(columns.version() && columns.timestamp());
                    assert!(!columns.changeset() && !columns.uid() && !columns.user());
                    (info.version(), info.milli_timestamp(), info.uid())
                }
                other => panic!("dense only, got {other:?}"),
            })
            .collect();
        assert_eq!(read, [(2, 1000, 0), (2, 2000, 0)]);
        let mut partial_short = packed(1, 2);
        partial_short.extend(packed(2, 1));
        let err = PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[],
            Some(&partial_short),
        )]))
        .expect_err("a short column in a partial denseinfo must be rejected");
        assert!(
            format!("{err}").contains("denseinfo array length does not match"),
            "the denseinfo length check must be what rejects this, got: {err}"
        );
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[],
            Some(&packed(6, 2)),
        )]))
        .expect("a visible-only denseinfo must parse");

        // `visible` (field 6) is optional but must be full length when present.
        let mut with_visible = full.clone();
        with_visible.extend(packed(6, 2));
        PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[],
            Some(&with_visible),
        )]))
        .expect("a full-length visible array must parse");

        let mut short_visible = full.clone();
        short_visible.extend(packed(6, 1));
        let err = PrimitiveBlock::from_vec(block_with_groups(&[dense_group_with(
            2,
            &[],
            Some(&short_visible),
        )]))
        .expect_err("a short visible array must be rejected");
        assert!(
            format!("{err}").contains("visible array length"),
            "the visible-length check must be what rejects this, got: {err}"
        );
    }

    /// The last tag of a node whose `keys_vals` run ends without a trailing
    /// `0` delimiter must survive.
    ///
    /// `DenseNodeIter` used to derive the end of the tag run by subtracting one
    /// byte from the cursor position, on the assumption that the run always
    /// ended at a delimiter. When it ended at the end of the array instead, that
    /// chopped the last byte off the final value varint - so the fixture below
    /// uses a two-byte value varint (index 130), where the truncation is the
    /// difference between one decoded tag and none. A single-byte value index
    /// would leave a complete varint behind and the test would pass either way.
    #[test]
    fn final_tag_run_without_a_trailing_delimiter_keeps_its_last_tag() {
        // A stringtable big enough that index 130 exists, so the block is a
        // legal one rather than one that happens to survive validation.
        let mut entries = Vec::new();
        for _ in 0..200 {
            entries.extend_from_slice(&len_field(1, &[]));
        }
        #[allow(clippy::cast_possible_truncation)]
        let st_len = [(entries.len() as u8) | 0x80, (entries.len() >> 7) as u8];
        let mut block = vec![0x0a];
        block.extend_from_slice(&st_len);
        block.extend_from_slice(&entries);

        // One node, one tag: key index 1, value index 130 (0x82 0x01), and no
        // trailing 0 delimiter.
        block.extend_from_slice(&len_field(
            2,
            &dense_group_with(1, &[0x01, 0x82, 0x01], None),
        ));

        let parsed = PrimitiveBlock::from_vec(block).expect("fixture block must parse");
        let node = match parsed.elements().next().expect("one element") {
            super::Element::DenseNode(node) => node,
            other => panic!("expected a dense node, got {other:?}"),
        };
        let tags: Vec<(i32, i32)> = node.raw_tags().collect();
        assert_eq!(
            tags,
            vec![(1, 130)],
            "the final tag must survive a run that ends without a delimiter"
        );
    }

    #[test]
    fn dense_tag_indices_must_fit_signed_int32() {
        use super::validate_dense_keys_vals;

        // Largest nonnegative int32, first overflowing value, and a value
        // whose low 32 bits alias string index 1.
        let max = [0xff, 0xff, 0xff, 0xff, 0x07];
        for sid in [
            &[0x80, 0x80, 0x80, 0x80, 0x08][..],
            &[0x81, 0x80, 0x80, 0x80, 0x10],
        ] {
            for as_key in [false, true] {
                let mut tags = Vec::new();
                tags.extend_from_slice(if as_key { sid } else { &[1] });
                tags.extend_from_slice(if as_key { &[1] } else { sid });
                tags.push(0);
                // An unbounded table, so the width check alone can refuse.
                let err = validate_dense_keys_vals(&tags, 1, usize::MAX)
                    .expect_err("oversized dense string index must fail construction");
                assert!(err.to_string().contains("exceeds int32"));
            }
        }
        let mut tags = max.to_vec();
        tags.extend_from_slice(&max);
        tags.push(0);
        validate_dense_keys_vals(&tags, 1, usize::MAX).expect("int32 maximum fits");
        validate_dense_keys_vals(&[0x81, 0x80, 0, 1, 0], 1, usize::MAX)
            .expect("overlong encoding of a small index fits");
    }

    #[test]
    fn coordinate_scaling_overflow_is_refused_at_the_accessor() {
        // Each encoding carries raw latitude 1. With default granularity 100
        // and lat_offset i64::MAX the scaled value runs past i64; the block
        // still constructs (values are not validated there, by policy), the
        // checked accessors of all three coordinate carriers refuse, and the
        // exact form answers without panicking.
        let mut dense = len_field(1, &[2]);
        dense.extend(len_field(8, &[2]));
        dense.extend(len_field(9, &[0]));
        let mut way = vec![0x08, 1];
        way.extend(len_field(8, &[2]));
        way.extend(len_field(9, &[2]));
        way.extend(len_field(10, &[0]));
        for group in [
            len_field(1, &[0x08, 2, 0x40, 2, 0x48, 0]),
            len_field(2, &dense),
            len_field(3, &way),
        ] {
            PrimitiveBlock::from_vec(block_with_groups(std::slice::from_ref(&group)))
                .expect("ordinary coordinate must parse");
            let mut block = block_with_groups(&[group]);
            // PrimitiveBlock field 19 (lat_offset), signed int64 MAX.
            block.extend_from_slice(&[0x98, 0x01]);
            block.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f]);
            let block = PrimitiveBlock::from_vec(block)
                .expect("coordinate values are not validated at construction");
            // The refusal is that the value does not fit `unit`, not any error.
            fn refused<T>(result: &crate::Result<T>, unit: &str) -> bool {
                matches!(result, Err(e) if matches!(
                    e.kind(),
                    crate::ErrorKind::WireFormat { msg }
                        if msg.contains(&format!("does not fit in an {unit}"))
                ))
            }
            let nano = "i64 nanodegree";
            let e7 = "i32 decimicrodegree";
            let mut seen = 0;
            let exact = i128::from(i64::MAX) + 100;
            for element in block.elements() {
                let (past_nano, past_e7, exact_lat) = match element {
                    super::Element::Node(node) => (
                        refused(&node.nano_lat(), nano),
                        refused(&node.decimicro_lat(), e7),
                        node.nano_lat_exact(),
                    ),
                    super::Element::DenseNode(node) => (
                        refused(&node.nano_lat(), nano),
                        refused(&node.decimicro_lat(), e7),
                        node.nano_lat_exact(),
                    ),
                    super::Element::Way(way) => {
                        let loc = way.node_locations().next().expect("one way location");
                        (
                            refused(&loc.nano_lat(), nano),
                            refused(&loc.decimicro_lat(), e7),
                            loc.nano_lat_exact(),
                        )
                    }
                    super::Element::Relation(_) => continue,
                };
                assert!(past_nano && past_e7, "the checked accessors refuse");
                assert_eq!(exact_lat, exact);
                seen += 1;
            }
            assert_eq!(seen, 1);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod positional_row_tests {
    use super::PrimitiveBlock;
    use crate::read::elements::Element;
    use crate::read::wire_fixtures::projection_fixtures;

    /// The selecting walk shows every node and builds what the element walk
    /// yields for the selected ones, in its order, with and without metadata.
    #[test]
    fn selecting_walk_matches_the_element_walk() {
        fn row(element: &Element<'_>) -> Option<(i64, bool)> {
            match element {
                Element::DenseNode(n) => Some((n.id(), n.tags().next().is_some())),
                Element::Node(n) => Some((n.id(), n.tags().next().is_some())),
                Element::Way(_) | Element::Relation(_) => None,
            }
        }
        for (name, bytes) in projection_fixtures() {
            let block = PrimitiveBlock::from_vec(bytes).unwrap();
            for metadata in [true, false] {
                let walk: Vec<Element<'_>> = if metadata {
                    block.elements().collect()
                } else {
                    block.elements_skip_metadata().collect()
                };
                for tagged_only in [false, true] {
                    let (mut seen, mut built) = (Vec::new(), Vec::new());
                    let done = block.visit_elements(
                        metadata,
                        |node| {
                            seen.push((node.id, node.tagged));
                            Ok::<_, ()>(!tagged_only || node.tagged)
                        },
                        |element| {
                            built.push(format!("{element:?}"));
                            Ok(())
                        },
                    );
                    assert_eq!(done, Ok(()));
                    let nodes: Vec<_> = walk.iter().filter_map(row).collect();
                    assert_eq!(seen, nodes, "{name}");
                    let expected: Vec<String> = walk
                        .iter()
                        .filter(|e| !tagged_only || row(e).is_none_or(|(_, tagged)| tagged))
                        .map(|e| format!("{e:?}"))
                        .collect();
                    assert_eq!(built, expected, "{name}, metadata {metadata}");
                }
            }
        }
    }

    /// Every stride through every group of every fixture, plain and dense
    /// nodes sharing a group and partial metadata columns among them,
    /// lands on the row the group's own iterators yield there, metadata
    /// included, and a skip past the end leaves the cursor exhausted.
    #[test]
    fn group_nth_lands_where_the_element_walk_does() {
        for (name, bytes) in projection_fixtures() {
            let block = PrimitiveBlock::from_vec(bytes).unwrap();
            for group in block.groups() {
                let walk: Vec<String> = group
                    .dense_nodes()
                    .map(Element::DenseNode)
                    .chain(group.nodes().map(Element::Node))
                    .chain(group.ways().map(Element::Way))
                    .chain(group.relations().map(Element::Relation))
                    .map(|e| format!("{e:?}"))
                    .collect();
                for stride in 1..=walk.len() + 1 {
                    let mut cursor = group.elements();
                    let landed: Vec<String> =
                        std::iter::from_fn(|| cursor.nth(stride - 1).map(|e| format!("{e:?}")))
                            .collect();
                    let expected: Vec<String> = walk
                        .iter()
                        .skip(stride - 1)
                        .step_by(stride)
                        .cloned()
                        .collect();
                    assert_eq!(landed, expected, "{name}: stride {stride}");
                    assert!(cursor.next().is_none(), "{name}: stride {stride}");
                }
                let mut cursor = group.elements();
                assert!(cursor.nth(usize::MAX).is_none(), "{name}");
                assert!(cursor.next().is_none(), "{name}");
                let mut dense = group.dense_nodes();
                assert!(dense.nth(usize::MAX).is_none(), "{name}");
                assert!(dense.next().is_none(), "{name}");
            }
        }
    }

    /// A kind cursor resumed at every position of its kind yields what
    /// filtering the whole-block walk by kind yields from there, metadata
    /// included, across groups, and the framing counts match the walk.
    #[test]
    fn kind_cursor_resumes_where_the_filtered_walk_does() {
        use crate::ElementKind;
        fn kind_of(element: &Element<'_>) -> ElementKind {
            match element {
                Element::DenseNode(_) | Element::Node(_) => ElementKind::Node,
                Element::Way(_) => ElementKind::Way,
                Element::Relation(_) => ElementKind::Relation,
            }
        }
        for (name, bytes) in projection_fixtures() {
            let block = PrimitiveBlock::from_vec(bytes).unwrap();
            let counts = block.kind_counts().unwrap();
            for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
                let walk: Vec<String> = block
                    .elements()
                    .filter(|e| kind_of(e) == kind)
                    .map(|e| format!("{e:?}"))
                    .collect();
                assert_eq!(counts[usize::from(kind.ordinal())], walk.len(), "{name}");
                for start in 0..=walk.len() + 1 {
                    let resumed: Vec<String> = block
                        .kind_elements(kind)
                        .skip(start)
                        .map(|e| format!("{e:?}"))
                        .collect();
                    let expected: Vec<String> = walk.iter().skip(start).cloned().collect();
                    assert_eq!(resumed, expected, "{name}: {kind:?} from {start}");
                }
            }
        }
    }

    /// The payload a detached row rebuilds to: what verbose diff details
    /// read, without metadata.
    fn payload(element: &Element<'_>) -> String {
        match element {
            Element::DenseNode(n) => format!(
                "d {} {} {} {:?}",
                n.id(),
                n.nano_lat_exact(),
                n.nano_lon_exact(),
                n.raw_tags().collect::<Vec<_>>()
            ),
            Element::Node(n) => format!(
                "n {} {} {} {:?}",
                n.id(),
                n.nano_lat_exact(),
                n.nano_lon_exact(),
                n.raw_tags().collect::<Vec<_>>()
            ),
            Element::Way(w) => format!(
                "w {} {:?} {:?} {:?}",
                w.id(),
                w.refs().collect::<Vec<_>>(),
                w.raw_tags().collect::<Vec<_>>(),
                w.shared_node_pins()
            ),
            Element::Relation(r) => format!(
                "r {} {:?} {:?}",
                r.id(),
                r.members().map(|m| format!("{m:?}")).collect::<Vec<_>>(),
                r.raw_tags().collect::<Vec<_>>()
            ),
        }
    }

    #[test]
    fn a_detached_row_rebuilds_its_payload_without_metadata() {
        for (name, bytes) in projection_fixtures() {
            let block = PrimitiveBlock::from_vec(bytes).unwrap();
            let mut rows = block.elements();
            let mut detached = Vec::new();
            while let Some((element, record)) = rows.next_with_record() {
                detached.push((payload(&element), block.detach(&element, record)));
            }
            for (expected, row) in detached {
                let element = block.attach(row).unwrap();
                assert_eq!(payload(&element), expected, "{name}");
                let metadata = match &element {
                    Element::DenseNode(n) => n.info().is_some(),
                    Element::Node(n) => n.info().version().is_some(),
                    Element::Way(w) => w.info().version().is_some(),
                    Element::Relation(r) => r.info().version().is_some(),
                };
                assert!(!metadata, "{name}: {expected}");
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod header_wire_type_tests {
    use super::WireHeaderBlock;

    #[test]
    fn known_header_fields_with_another_wire_type_are_unknown_fields() {
        // Field 32 (replication timestamp) length-delimited and empty
        // (82 02 00): skipped, not read as a timestamp.
        let h = WireHeaderBlock::parse(&[0x82, 0x02, 0x00]).unwrap();
        assert_eq!(h.osmosis_replication_timestamp, None);

        // Correctly typed it still reads.
        let h = WireHeaderBlock::parse(&[0x80, 0x02, 0x07]).unwrap();
        assert_eq!(h.osmosis_replication_timestamp, Some(7));

        // Field 32 with invalid wire type 7 (87 02 00) is refused, not 0.
        crate::test_support::assert_err_kind!(
            WireHeaderBlock::parse(&[0x87, 0x02, 0x00]),
            crate::ErrorKind::WireFormat {
                msg: "unknown wire type"
            }
        );

        // A varint on a string field (writingprogram, 16) and on the bbox
        // (1) contributes nothing.
        let h = WireHeaderBlock::parse(&[0x80, 0x01, 0x05, 0x08, 0x01]).unwrap();
        assert_eq!(h.writingprogram, None);
        assert!(h.bbox.is_none());

        // A varint on required_features (4) names no feature.
        let h = WireHeaderBlock::parse(&[0x20, 0x01]).unwrap();
        assert!(h.required_features.is_empty());
    }

    /// A HeaderBlock carrying each of `features` as a required feature.
    fn with_required(features: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for f in features {
            out.push(0x22);
            out.push(u8::try_from(f.len()).unwrap());
            out.extend_from_slice(f.as_bytes());
        }
        out
    }

    #[test]
    fn supported_required_features_are_admitted() {
        let h =
            WireHeaderBlock::parse(&with_required(&super::SUPPORTED_REQUIRED_FEATURES)).unwrap();
        assert_eq!(h.required_features, super::SUPPORTED_REQUIRED_FEATURES);
    }

    #[test]
    fn an_unsupported_required_feature_is_refused_and_named() {
        // libosmium's prefix comparison would admit "Dense" and ""; the
        // exact match refuses them.
        for bad in ["UnsupportedExtension", "Dense", "", "DenseNodes\0x"] {
            let err = WireHeaderBlock::parse(&with_required(&["OsmSchema-V0.6", bad])).unwrap_err();
            match err.kind() {
                crate::ErrorKind::UnsupportedRequiredFeature(f) => assert_eq!(f, bad),
                other => panic!("{bad:?}: wrong kind {other:?}"),
            }
            assert!(err.to_string().contains(&format!("{bad:?}")));
        }
    }

    /// A bbox occurrence (field 1) whose body is `body`.
    fn bbox_field(body: &[u8]) -> Vec<u8> {
        let mut out = vec![0x0a, u8::try_from(body.len()).unwrap()];
        out.extend_from_slice(body);
        out
    }

    /// left 1, right 2, top 3, bottom 4 (zigzag 2, 4, 6, 8).
    const COMPLETE: [u8; 8] = [0x08, 0x02, 0x10, 0x04, 0x18, 0x06, 0x20, 0x08];

    #[test]
    fn a_complete_bbox_reads_as_written() {
        let b = WireHeaderBlock::parse(&bbox_field(&COMPLETE))
            .unwrap()
            .bbox
            .unwrap();
        assert_eq!((b.left, b.right, b.top, b.bottom), (1, 2, 3, 4));
        // A correctly typed zero counts as present.
        let zeros = [0x08, 0x00, 0x10, 0x00, 0x18, 0x00, 0x20, 0x00];
        let b = WireHeaderBlock::parse(&bbox_field(&zeros))
            .unwrap()
            .bbox
            .unwrap();
        assert_eq!((b.left, b.right, b.top, b.bottom), (0, 0, 0, 0));
        // A coordinate repeated inside the one message keeps its last value.
        let mut repeated = COMPLETE.to_vec();
        repeated.extend_from_slice(&[0x08, 0x0a]);
        let b = WireHeaderBlock::parse(&bbox_field(&repeated))
            .unwrap()
            .bbox
            .unwrap();
        assert_eq!(b.left, 5);
        // A varint on field 1 beside it is an unknown field, not a repeat.
        let mut h = bbox_field(&COMPLETE);
        h.extend_from_slice(&[0x08, 0x01]);
        assert!(WireHeaderBlock::parse(&h).unwrap().bbox.is_some());
    }

    #[test]
    fn an_incomplete_bbox_is_refused() {
        // Empty, three coordinates, and bottom as a fixed64 (unknown field).
        let wrong_wire = [
            0x08, 0x02, 0x10, 0x04, 0x18, 0x06, 0x21, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        for body in [&[][..], &COMPLETE[..6], &wrong_wire[..]] {
            let err = WireHeaderBlock::parse(&bbox_field(body)).unwrap_err();
            assert!(
                err.to_string().contains("missing a required coordinate"),
                "{err}"
            );
        }
    }

    #[test]
    fn a_repeated_bbox_is_refused() {
        // Complete then empty, and complete twice: the repeat is refused.
        for second in [&[][..], &COMPLETE[..]] {
            let h = [bbox_field(&COMPLETE), bbox_field(second)].concat();
            let err = WireHeaderBlock::parse(&h).unwrap_err();
            assert!(err.to_string().contains("appears twice"), "{err}");
        }
        // Coordinates split across two occurrences: the first is already
        // incomplete.
        let h = [bbox_field(&COMPLETE[..4]), bbox_field(&COMPLETE[4..])].concat();
        crate::test_support::assert_err_kind!(
            WireHeaderBlock::parse(&h),
            crate::ErrorKind::WireFormat { msg } if msg.contains("missing a required coordinate"),
        );
    }

    #[test]
    fn an_unsupported_optional_feature_is_admitted() {
        // optional_features, field 5.
        let h = WireHeaderBlock::parse(&[0x2a, 0x03, b'a', b'b', b'c']).unwrap();
        assert_eq!(h.optional_features, ["abc"]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod observing_classify_tests {
    use super::BlockBuffer;
    use crate::read::wire_fixtures::{Group, block, field_bytes, packed, way};

    /// A block holding way 10 and, in another group, a dense message with no
    /// ID whose DenseInfo carries a version column one long (field 5, its
    /// version column field 1): well framed, and wrong only for a message
    /// that holds no node.
    fn empty_dense_with_metadata() -> Vec<u8> {
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([1]));
        let mut dense = Vec::new();
        field_bytes(&mut dense, 5, &info);
        block(
            &[""],
            &[
                Group {
                    ways: vec![way(10, &[1], (0, 0))],
                    ..Group::default()
                },
                Group {
                    dense: Some(dense),
                    ..Group::default()
                },
            ],
        )
    }

    #[test]
    fn the_observing_classify_checks_an_empty_dense_message_the_scoped_one_skips() {
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let bytes = empty_dense_with_metadata();
        let selection = BlockBuffer::new(bytes.clone(), None, &mut strings, &mut groups, None)
            .for_selection()
            .unwrap();
        // The scoped classify reads no metadata, so the message holds nothing
        // it checks.
        assert!(
            selection
                .classify()
                .unwrap()
                .has_kind(crate::ElementKind::Way)
        );
        // The observing one stands in for the write pass's checks.
        let refused = selection.classify_observing().map(drop).unwrap_err();
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let full = BlockBuffer::new(bytes, None, &mut strings, &mut groups, None)
            .block()
            .map(drop)
            .unwrap_err();
        assert_eq!(refused.report(), full.report());
    }

    #[test]
    fn the_observing_classify_reports_the_later_kinds_extents() {
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let bytes = block(
            &[""],
            &[Group {
                ways: vec![way(-3, &[1], (0, 0)), way(9, &[1], (0, 0))],
                ..Group::default()
            }],
        );
        let selection = BlockBuffer::new(bytes, None, &mut strings, &mut groups, None)
            .for_selection()
            .unwrap();
        let (_, later) = selection.classify_observing().unwrap();
        assert_eq!(later.ways, Some((-3, 9)));
        assert_eq!(later.relations, None);
    }
}
