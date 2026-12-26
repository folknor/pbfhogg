//! Iterate over the dense nodes in a `PrimitiveGroup`

use super::block::{resolved_tag, str_from_stringtable, validated};
use super::elements::zip_hint;
use super::wire::{
    Cursor, PackedBoolIter, PackedInt32Iter, PackedSint32Iter, PackedSint64Iter, WireBlock,
    WireDenseInfo, WireDenseNodes,
};
use crate::error::Result;
use crate::read::claims::MetaClaims;

/// The timestamp claim of one dense slot, in milliseconds: `None` when the
/// group has no timestamp column (`raw` is `None`), or when the slot claims
/// no version (`version` below 1, the raw column value) and its scaled
/// timestamp is exactly 0, the padding a writer stores for a node without
/// metadata. The scaling is exact, so an overflow is an `Err` claim, never
/// padding. `raw` is the cumulative timestamp column sum at the slot.
///
/// The one rule for every reader of a dense timestamp claim:
/// [`DenseNodeInfo::claimed_milli_timestamp`] and the column cursors that
/// judge slots without building a node.
#[inline]
pub(crate) fn dense_milli_claim(
    raw: Option<i64>,
    version: i32,
    date_granularity: i64,
) -> Option<Result<i64>> {
    match crate::read::claims::scale_milli_timestamp(raw?, date_granularity) {
        Ok(0) if version < 1 => None,
        scaled => Some(scaled),
    }
}

/// An OpenStreetMap node element from a compressed array of dense nodes.
#[derive(Clone, Debug)]
pub struct DenseNode<'a> {
    block: &'a WireBlock<'static>,

    /// The node id.
    pub(crate) id: i64,
    lat: i64,
    lon: i64,
    /// Raw packed varint bytes for this node's tags (key/value pairs, no delimiter).
    tag_bytes: &'a [u8],
    info: Option<DenseNodeInfo<'a>>,
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

impl<'a> DenseNode<'a> {
    /// A dense node a caller located by walking the group's ID, coordinate
    /// and `keys_vals` columns itself: `id`, `lat` and `lon` are the
    /// cumulative wrapping delta sums [`DenseNodeIter`] would hold at this
    /// slot, and `tag_bytes` is the slot's complete key and value pairs
    /// without the delimiter. `block` must be the validated block the
    /// columns came from, or a copy of it with the same string table.
    pub(super) fn located(
        block: &'a WireBlock<'static>,
        (id, lat, lon): (i64, i64, i64),
        tag_bytes: &'a [u8],
        info: Option<DenseNodeInfo<'a>>,
    ) -> Self {
        DenseNode {
            block,
            id,
            lat,
            lon,
            tag_bytes,
            info,
            granularity: i64::from(block.granularity),
            lat_offset: block.lat_offset,
            lon_offset: block.lon_offset,
        }
    }

    /// The cumulative raw `id`, `lat` and `lon` sums and the tag run that
    /// [`located`](Self::located) takes back.
    pub(super) fn located_parts(&self) -> ((i64, i64, i64), &'a [u8]) {
        ((self.id, self.lat, self.lon), self.tag_bytes)
    }

    /// This node, read without metadata, with the metadata its slot holds.
    pub(super) fn with_info(self, info: Option<DenseNodeInfo<'a>>) -> Self {
        Self { info, ..self }
    }

    /// Returns the node id.
    #[inline]
    pub fn id(&self) -> i64 {
        self.id
    }

    /// return optional metadata about the node
    #[inline]
    pub fn info(&self) -> Option<&DenseNodeInfo<'a>> {
        self.info.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn set_test_user_sid(&mut self, user_sid: i32) {
        self.info.as_mut().expect("dense node metadata").user_sid = user_sid;
    }

    // The cumulative `lat`/`lon` are the same wrapping delta sums every
    // reader takes; the generated accessors scale them exactly.
    #[inline]
    fn lat_parts(&self) -> (i64, i64, i64) {
        (self.lat_offset, self.granularity, self.lat)
    }

    #[inline]
    fn lon_parts(&self) -> (i64, i64, i64) {
        (self.lon_offset, self.granularity, self.lon)
    }

    crate::impl_coordinate_conversions!(
        crate::scan::node::unrepresentable_coordinate_err,
        crate::scan::node::unrepresentable_nano_err
    );

    /// Returns an iterator over the tags of this node.
    pub fn tags(&self) -> DenseTagIter<'a> {
        DenseTagIter {
            block: self.block,
            cursor: Cursor::new(self.tag_bytes),
        }
    }

    /// Returns an iterator over the tags of this node as raw index pairs.
    pub fn raw_tags(&self) -> DenseRawTagIter<'a> {
        DenseRawTagIter {
            cursor: Cursor::new(self.tag_bytes),
        }
    }
}

/// An iterator over dense nodes. It decodes the delta encoded values.
pub struct DenseNodeIter<'a> {
    block: &'a WireBlock<'static>,
    dids: PackedSint64Iter<'a>,
    cid: i64,
    dlats: PackedSint64Iter<'a>,
    clat: i64,
    dlons: PackedSint64Iter<'a>,
    clon: i64,
    tag_runs: TagRuns<'a>,
    info_iter: Option<DenseNodeInfoIter<'a>>,
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

impl<'a> DenseNodeIter<'a> {
    /// `dense` must come from a group of `block`, which block construction
    /// validated (`validate_block` ran `WireDenseInfo::parse` on this
    /// `denseinfo`). A `DenseInfo` parse failure is therefore a broken
    /// invariant and panics through `validated` rather than reading every
    /// node's metadata as absent.
    pub(super) fn new(
        block: &'a WireBlock<'static>,
        dense: WireDenseNodes<'a>,
    ) -> DenseNodeIter<'a> {
        let info_iter = dense
            .info_data
            .map(|data| validated(WireDenseInfo::parse(data), "DenseInfo"))
            .and_then(|info| {
                let columns = DenseColumns::of(&info);
                (!columns.is_empty()).then(|| DenseNodeInfoIter::new(block, info, columns))
            });
        DenseNodeIter {
            block,
            dids: PackedSint64Iter::new(dense.id_data),
            cid: 0,
            dlats: PackedSint64Iter::new(dense.lat_data),
            clat: 0,
            dlons: PackedSint64Iter::new(dense.lon_data),
            clon: 0,
            tag_runs: TagRuns::new(dense.keys_vals_data),
            info_iter,
            granularity: i64::from(block.granularity),
            lat_offset: block.lat_offset,
            lon_offset: block.lon_offset,
        }
    }

    pub(super) fn new_skip_metadata(
        block: &'a WireBlock<'static>,
        dense: WireDenseNodes<'a>,
    ) -> DenseNodeIter<'a> {
        DenseNodeIter {
            block,
            dids: PackedSint64Iter::new(dense.id_data),
            cid: 0,
            dlats: PackedSint64Iter::new(dense.lat_data),
            clat: 0,
            dlons: PackedSint64Iter::new(dense.lon_data),
            clon: 0,
            tag_runs: TagRuns::new(dense.keys_vals_data),
            info_iter: None,
            granularity: i64::from(block.granularity),
            lat_offset: block.lat_offset,
            lon_offset: block.lon_offset,
        }
    }

    pub(super) fn empty(block: &'a WireBlock<'static>) -> DenseNodeIter<'a> {
        DenseNodeIter {
            block,
            dids: PackedSint64Iter::empty(),
            cid: 0,
            dlats: PackedSint64Iter::empty(),
            clat: 0,
            dlons: PackedSint64Iter::empty(),
            clon: 0,
            tag_runs: TagRuns::new(&[]),
            info_iter: None,
            granularity: i64::from(block.granularity),
            lat_offset: block.lat_offset,
            lon_offset: block.lon_offset,
        }
    }
}

/// The tag runs of a dense group's rows, one per row, from its validated
/// `keys_vals` column.
struct TagRuns<'a> {
    /// The raw packed int32 bytes of the column, and how far they are read.
    kv_data: &'a [u8],
    kv_pos: usize,
}

impl<'a> TagRuns<'a> {
    fn new(kv_data: &'a [u8]) -> Self {
        Self { kv_data, kv_pos: 0 }
    }

    /// The next row's tag run, stepping `kv_pos` past it and its delimiter.
    #[inline(always)]
    fn next_run(&mut self) -> &'a [u8] {
        // Scan through packed int32 varints to find the 0 delimiter
        // that separates this node's tags from the next node's.
        //
        // PBF dense node tag encoding:
        //   The `keys_vals` array stores tags for ALL dense nodes in a block
        //   as a flat interleaved sequence of varints:
        //     [k1, v1, k2, v2, ..., 0, k1, v1, 0, 0, ...]
        //   Each node's tags are a run of (key_index, val_index) pairs,
        //   terminated by a single 0 varint delimiter.
        let tag_start = self.kv_pos;
        // `tag_end` trails `kv_pos`: it advances only over complete
        // (key, val) pairs, so it never includes the 0 delimiter.
        // Deriving it by
        // subtracting one byte from `kv_pos` instead - on the
        // assumption that the run always ended at a delimiter - chopped
        // the last byte of the final value varint whenever `keys_vals`
        // ran out without a trailing delimiter.
        let mut tag_end = self.kv_pos;
        let mut cursor = Cursor::new(&self.kv_data[self.kv_pos..]);

        // Scan forward, decoding varints until we hit a 0 key.
        // `validate_dense_keys_vals` walked these same varints at block
        // construction and refused a malformed one and a key with no
        // value, so neither read can fail here; a failure is a broken
        // invariant and panics (see `validated`) rather than ending
        // the node's tags early.
        while !cursor.is_empty() {
            let before = cursor.remaining();
            let key = validated(cursor.read_varint(), "DenseNodes keys_vals key");
            if key == 0 {
                // 0 delimiter found. Step kv_pos past the delimiter;
                // tag_end stays before it.
                self.kv_pos += before - cursor.remaining();
                break;
            }
            // Skip the corresponding value varint.
            validated(cursor.read_varint(), "DenseNodes keys_vals value");
            self.kv_pos += before - cursor.remaining();
            tag_end = self.kv_pos;
        }

        &self.kv_data[tag_start..tag_end]
    }
}

impl<'a> DenseNodeIter<'a> {
    /// Pass over up to `n` rows without building them, column by column,
    /// and return how many there were: the state afterwards is what that
    /// many calls to `next` leave. IDs bound the walk; the coordinate
    /// columns, tag runs and present `DenseInfo` columns follow for the
    /// rows the IDs held, under the same end-together checks as `next`.
    pub(crate) fn advance_rows(&mut self, n: usize) -> usize {
        let mut skipped = 0;
        while skipped < n {
            let Some(did) = self.dids.next() else { break };
            self.cid = self.cid.wrapping_add(did);
            skipped += 1;
        }
        for _ in 0..skipped {
            match (self.dlats.next(), self.dlons.next()) {
                (Some(dlat), Some(dlon)) => {
                    self.clat = self.clat.wrapping_add(dlat);
                    self.clon = self.clon.wrapping_add(dlon);
                }
                _ => super::block::arrays_end_together(false, "dense id/lat/lon"),
            }
            self.tag_runs.next_run();
        }
        if skipped < n {
            super::block::arrays_end_together(
                self.dlats.next().is_none() && self.dlons.next().is_none(),
                "dense id/lat/lon",
            );
        }
        if let Some(info) = self.info_iter.as_mut() {
            info.advance_exact(skipped);
        }
        skipped
    }
}

impl<'a> Iterator for DenseNodeIter<'a> {
    type Item = DenseNode<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match (
            self.dids.next(),
            self.dlats.next(),
            self.dlons.next(),
            self.info_iter.as_mut().and_then(Iterator::next),
        ) {
            (Some(did), Some(dlat), Some(dlon), info) => {
                // Dense PBF deltas are modular; wrapping matches their signed
                // wire arithmetic in debug and release builds.
                self.cid = self.cid.wrapping_add(did);
                self.clat = self.clat.wrapping_add(dlat);
                self.clon = self.clon.wrapping_add(dlon);

                let tag_bytes = self.tag_runs.next_run();

                Some(DenseNode {
                    block: self.block,
                    id: self.cid,
                    lat: self.clat,
                    lon: self.clon,
                    tag_bytes,
                    info,
                    granularity: self.granularity,
                    lat_offset: self.lat_offset,
                    lon_offset: self.lon_offset,
                })
            }
            (did, dlat, dlon, _) => {
                // Construction rejects id, lat and lon arrays of different
                // lengths (`validate_block` in `block.rs`), so all
                // three end together.
                super::block::arrays_end_together(
                    did.is_none() && dlat.is_none() && dlon.is_none(),
                    "dense id/lat/lon",
                );
                None
            }
        }
    }

    /// Passes over the rows before the target without building them,
    /// column by column.
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if self.advance_rows(n) < n {
            return None;
        }
        self.next()
    }

    /// `info_iter` is left out: it is optional, has no hint of its own, and
    /// never limits iteration (a node without info still yields). The id
    /// array bounds it: a group whose only column is `visible` would yield
    /// past its end if driven alone, and here it never is.
    fn size_hint(&self) -> (usize, Option<usize>) {
        zip_hint(&[
            self.dids.size_hint(),
            self.dlats.size_hint(),
            self.dlons.size_hint(),
        ])
    }
}

/// Optional metadata with non-geographic information about a dense node.
///
/// **Osmosis sentinel values:** Osmosis writes -1 for version and changeset
/// when metadata is absent. These fields use plain `i32`/`i64` (not `Option`)
/// because they are decoded from packed arrays in the dense node hot path -
/// changing to `Option` would add overhead to the tightest loop in the library.
/// The -1 sentinel is instead read at the boundaries that print or rewrite
/// metadata (the crate's `claims`, and `dense_node_metadata`,
/// `dense_node_raw_metadata` and `read_dense_node`, which write a version of
/// -1 as 0). Non-dense elements normalize -1 to None directly in
/// `WireInfo::parse`. See CORRECTNESS.md.
///
/// A version of 0 is not a claim either: it is how pbfhogg's `BlockBuilder`
/// and libosmium spell "no version", including the padding slot of a node
/// without metadata in a block whose other nodes carry it. Outputs that
/// print metadata go through [`claimed_version`](Self::claimed_version) and
/// the crate's `claims`, which read 0 and -1 accordingly.
///
/// **Partial columns:** a `DenseInfo` may carry any subset of its six
/// columns (libosmium's `add_metadata=version+timestamp` writes two).
/// [`columns`](Self::columns) says which this node's group carries; a getter
/// of an absent column returns 0, as libosmium reads it, except
/// [`visible`](Self::visible), which returns `true`, and
/// [`user`](Self::user), which returns the empty name.
#[derive(Clone, Debug)]
pub struct DenseNodeInfo<'a> {
    block: &'a WireBlock<'static>,
    version: i32,
    timestamp: i64,
    changeset: i64,
    uid: i32,
    user_sid: i32,
    visible: bool,
    columns: DenseColumns,
    date_granularity: i64,
}

/// Which columns a dense group's `DenseInfo` carries, fixed for the group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DenseColumns(u8);

impl DenseColumns {
    const VERSION: u8 = 1;
    const TIMESTAMP: u8 = 1 << 1;
    const CHANGESET: u8 = 1 << 2;
    const UID: u8 = 1 << 3;
    const USER: u8 = 1 << 4;
    const VISIBLE: u8 = 1 << 5;
    const CORE: u8 = Self::VERSION | Self::TIMESTAMP | Self::CHANGESET | Self::UID | Self::USER;

    /// Every column, `visible` included: what `BlockBuilder` writes for a
    /// node added with complete metadata.
    pub const ALL: Self = Self(Self::CORE | Self::VISIBLE);

    /// The columns a parsed `DenseInfo` carries: those with any bytes.
    /// Validation made every non-empty column exactly as long as the id
    /// array, so non-empty is present.
    pub(crate) fn of(info: &WireDenseInfo<'_>) -> Self {
        let mut bits = 0;
        for (data, bit) in [
            (info.version_data, Self::VERSION),
            (info.timestamp_data, Self::TIMESTAMP),
            (info.changeset_data, Self::CHANGESET),
            (info.uid_data, Self::UID),
            (info.user_sid_data, Self::USER),
            (info.visible_data, Self::VISIBLE),
        ] {
            if !data.is_empty() {
                bits |= bit;
            }
        }
        Self(bits)
    }

    /// The columns a re-encode writes for a slot read with these columns:
    /// all six when the five core columns are present (the builder's
    /// complete-metadata shape, with absent `visible` written as the
    /// `true` it reads as), otherwise exactly these.
    #[must_use]
    pub(crate) fn for_reencode(self) -> Self {
        if self.0 & Self::CORE == Self::CORE {
            Self::ALL
        } else {
            self
        }
    }

    /// The columns of a node whose metadata carries exactly these fields, in
    /// `DenseInfo` field order: version, timestamp, changeset, uid, user,
    /// visible.
    #[must_use]
    pub(crate) fn from_presence(fields: [bool; 6]) -> Self {
        let bits = [
            Self::VERSION,
            Self::TIMESTAMP,
            Self::CHANGESET,
            Self::UID,
            Self::USER,
            Self::VISIBLE,
        ];
        Self(
            fields
                .iter()
                .zip(bits)
                .filter(|(present, _)| **present)
                .fold(0, |acc, (_, bit)| acc | bit),
        )
    }

    /// No column at all.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The timestamp column alone.
    pub(crate) const TIMESTAMP_ONLY: Self = Self(Self::TIMESTAMP);

    /// Timestamp, changeset, uid and user of these columns, less those
    /// flagged: the columns whose value a versioned slot claims as decoded
    /// and that stay after cleaning (`DenseMetadata::explicit`).
    #[must_use]
    pub(crate) fn kept_value_columns(self, cleaned: [bool; 4]) -> Self {
        let mut bits = self.0 & (Self::TIMESTAMP | Self::CHANGESET | Self::UID | Self::USER);
        for (gone, bit) in
            cleaned
                .into_iter()
                .zip([Self::TIMESTAMP, Self::CHANGESET, Self::UID, Self::USER])
        {
            if gone {
                bits &= !bit;
            }
        }
        Self(bits)
    }

    /// Without the timestamp column.
    #[must_use]
    pub(crate) fn without_timestamp(self) -> Self {
        Self(self.0 & !Self::TIMESTAMP)
    }

    /// Without the user name column.
    #[must_use]
    pub(crate) fn without_user(self) -> Self {
        Self(self.0 & !Self::USER)
    }

    /// All five of version, timestamp, changeset, uid and user.
    #[must_use]
    pub fn has_core(self) -> bool {
        self.0 & Self::CORE == Self::CORE
    }

    /// The version column is present.
    #[must_use]
    pub fn version(self) -> bool {
        self.0 & Self::VERSION != 0
    }

    /// The timestamp column is present.
    #[must_use]
    pub fn timestamp(self) -> bool {
        self.0 & Self::TIMESTAMP != 0
    }

    /// The changeset column is present.
    #[must_use]
    pub fn changeset(self) -> bool {
        self.0 & Self::CHANGESET != 0
    }

    /// The uid column is present.
    #[must_use]
    pub fn uid(self) -> bool {
        self.0 & Self::UID != 0
    }

    /// The user name column is present.
    #[must_use]
    pub fn user(self) -> bool {
        self.0 & Self::USER != 0
    }

    /// The visible column is present.
    #[must_use]
    pub fn visible(self) -> bool {
        self.0 & Self::VISIBLE != 0
    }
}

impl<'a> DenseNodeInfo<'a> {
    /// Returns the version of this element.
    #[inline]
    pub fn version(&self) -> i32 {
        self.version
    }

    /// The `DenseInfo` columns this node's group carries.
    #[inline]
    pub fn columns(&self) -> DenseColumns {
        self.columns
    }

    /// Returns the changeset id.
    #[inline]
    pub fn changeset(&self) -> i64 {
        self.changeset
    }

    /// Returns the user id.
    #[inline]
    pub fn uid(&self) -> i32 {
        self.uid
    }

    /// Returns the raw string table index for the user name.
    #[inline]
    pub fn raw_user_sid(&self) -> i32 {
        self.user_sid
    }

    /// Returns the user name; the empty name when the group has no user
    /// column, without a string-table lookup.
    ///
    /// A string index past the block's string table is
    /// `StringtableIndexOutOfBounds`; a negative one is a wire-format error,
    /// as for `RelMember::role`.
    #[allow(clippy::cast_sign_loss)]
    pub fn user(&self) -> Result<&'a str> {
        if !self.columns.user() {
            return Ok("");
        }
        if self.user_sid < 0 {
            return Err(crate::error::new_wire_error(
                "dense node info has negative user string index",
            ));
        }
        str_from_stringtable(self.block, self.user_sid as usize)
    }

    /// Returns the time stamp in milliseconds since the epoch.
    ///
    /// Scaling by `date_granularity` wraps on `i64` overflow, matching the
    /// modular delta reconstruction before it: a timestamp that far out is
    /// garbage in, garbage out, not a panic in debug and a wrap in release.
    #[inline]
    pub fn milli_timestamp(&self) -> i64 {
        self.timestamp.wrapping_mul(self.date_granularity)
    }

    /// The time stamp in milliseconds, its scaling computed exactly in
    /// `i128`. The decoded value is the same modular delta sum every reader
    /// takes (writers produce such sums on purpose); only the scaling is
    /// exact. Agrees with [`milli_timestamp`](Self::milli_timestamp)
    /// whenever it fits `i64`.
    #[inline]
    pub fn milli_timestamp_exact(&self) -> i128 {
        i128::from(self.timestamp) * i128::from(self.date_granularity)
    }

    /// The timestamp as a re-encoded output block stores it; see
    /// `owned::output_timestamp_seconds`.
    ///
    /// Also returns whether rounding turned a non-zero millisecond value
    /// this slot's present column holds into 0 (the timestamp in the
    /// builder's `DenseMetadata::explicit`): a slot written without a version then
    /// reads that 0 as padding, so the builder writes such a node plain.
    /// Only a non-default `date_granularity` can round (at the default the
    /// raw value is copied, and the flag is false without a test), and
    /// granularity 0 scales every value to 0, which is no claim to lose.
    #[inline]
    pub(crate) fn output_timestamp(&self) -> Result<(i64, bool)> {
        if self.date_granularity == crate::owned::OUTPUT_DATE_GRANULARITY {
            return Ok((self.timestamp, false));
        }
        let seconds =
            crate::owned::output_timestamp_seconds(self.timestamp, self.date_granularity)?;
        let rounded_away = seconds == 0
            && self.timestamp != 0
            && self.date_granularity != 0
            && self.columns.timestamp();
        Ok((seconds, rounded_away))
    }

    /// Returns the visibility status of an element.
    // wontfix(name-is-has-bool): inherited from osmpbf public API
    #[inline]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Returns true if the element was deleted.
    // wontfix(name-is-has-bool): inherited from osmpbf public API
    #[inline]
    pub fn deleted(&self) -> bool {
        !self.visible
    }

    /// Returns the version this node claims, or `None` when it claims none.
    ///
    /// OSM versions start at 1. A `DenseInfo` column cannot mark one slot
    /// absent, so writers spell "no version" in the value: 0 is what
    /// pbfhogg's `BlockBuilder` and libosmium write for a node without a
    /// version - including a node added without metadata to a block whose
    /// other nodes carry it - and -1 is the Osmosis sentinel. Neither is a
    /// claim. [`version`](Self::version) still returns the raw value.
    #[inline]
    pub fn claimed_version(&self) -> Option<i32> {
        (self.version >= 1).then_some(self.version)
    }

    /// The timestamp in milliseconds this slot claims, or `None` when it
    /// claims none: its group lacks the timestamp column, or the slot claims
    /// no version and its timestamp is 0, which on the wire is the padding a
    /// writer stores for a node without metadata. A versioned slot claims a
    /// present column's value, 0 included. The rule [`claims`](Self::claims)
    /// applies to the timestamp, without its other fields' cost; the zero
    /// test is on milliseconds, so a sub-second timestamp is a claim.
    ///
    /// The scaling is exact: one that overflows `i64` is an `Err` claim
    /// (`read::claims::scale_milli_timestamp`), never padding, since only a
    /// value that is exactly 0 is.
    #[inline]
    pub(crate) fn claimed_milli_timestamp(&self) -> Option<Result<i64>> {
        dense_milli_claim(
            self.columns.timestamp().then_some(self.timestamp),
            self.version,
            self.date_granularity,
        )
    }

    /// The metadata fields this slot claims, for outputs that print them.
    /// A slot that claims nothing is a [`MetaClaims`] with every field `None`.
    /// No version value drops the slot whole, a negative one included:
    /// libosmium reads the Osmosis -1 as "no version" and keeps the other
    /// fields.
    ///
    /// A field whose column the group lacks is never claimed, except
    /// `visible` on a versioned slot (below). A present column decodes a
    /// value for every slot, so presence has to be read from the values:
    ///
    /// - version >= 1: every present field is claimed as decoded, zeros
    ///   included, except that a changeset of -1, the Osmosis sentinel, is
    ///   claimed as 0, as libosmium reads it. `visible` is claimed as
    ///   decoded, `true` when its column is absent.
    /// - version below 1 (0, the Osmosis -1, or any other negative value):
    ///   no version claim, and a zero in any other column is
    ///   indistinguishable from the padding a writer stores for a node
    ///   without metadata (pbfhogg's `BlockBuilder` and libosmium store all
    ///   zeros there). So each other field is claimed only by a value no
    ///   padding holds: timestamp non-zero, changeset and uid positive, a
    ///   user name other than the empty string, `visible` only when false.
    ///   The user name is judged by what it resolves to, not by its index
    ///   (`versionless_user`), so the claim does not depend on where a writer
    ///   put the empty string in its table.
    ///   The timestamp, changeset, uid and user tests are the value tests of
    ///   libosmium's `detect_available_metadata` (`visible` is not among
    ///   them). A real
    ///   versionless node with a zero field (an anonymous `uid` 0, say)
    ///   loses that field on output; on the wire it cannot be told apart.
    ///   Non-zero fields survive, which is what an apply-changes element
    ///   with a timestamp but no version, or `osmium cat --clean version`
    ///   output, carries.
    ///   An absent column decodes as 0 (`visible` as true), which no value
    ///   test claims, so the column rule needs no extra check here.
    ///
    /// The re-encoding conversions (`dense_node_metadata` and its kin) write
    /// what this reads back the same, apart from the sub-second part of a
    /// timestamp under a non-default `date_granularity`, which they round
    /// down to whole seconds (`owned::output_timestamp_seconds`).
    ///
    /// Computed only where an output reads metadata; the dense iterator
    /// and the re-encoding conversions do not call it.
    pub(crate) fn claims(&self) -> MetaClaims<'a> {
        if self.version >= 1 {
            let columns = self.columns;
            return MetaClaims {
                // An absent version column reads 0, so this one is present.
                version: Some(self.version),
                milli_timestamp: self.claimed_milli_timestamp(),
                // libosmium reads the Osmosis -1 as 0, and the re-encoding
                // conversions write it so.
                changeset: columns.changeset().then_some(if self.changeset == -1 {
                    0
                } else {
                    self.changeset
                }),
                uid: columns.uid().then_some(self.uid),
                user: columns.user().then(|| self.user()),
                visible: Some(self.visible),
            };
        }
        MetaClaims {
            version: None,
            milli_timestamp: self.claimed_milli_timestamp(),
            changeset: (self.changeset > 0).then_some(self.changeset),
            uid: (self.uid > 0).then_some(self.uid),
            user: self.versionless_user(),
            visible: (!self.visible).then_some(false),
        }
    }

    /// The user name a slot without a version claims: the name its index
    /// resolves to, unless that is empty, which is padding, or the group has
    /// no user column. Every index is looked up, 0 included: the format
    /// reserves string 0 as the delimiter of `keys_vals`, which decides
    /// nothing about a table whose writer put a name there.
    pub(crate) fn versionless_user(&self) -> Option<Result<&'a str>> {
        match self.user() {
            Ok("") => None,
            resolved => Some(resolved),
        }
    }
}

/// An iterator over dense nodes info. It decodes the delta encoded values.
///
/// `next` returns `None` as soon as any present core column runs out, which
/// on a short array would silently blank the metadata of every remaining
/// node in the group rather than reporting corruption. `Iterator::next` cannot
/// report anything, so the invariant is enforced one layer up instead:
/// `validate_dense_info_arrays` in `block.rs` runs at every `PrimitiveBlock`
/// constructor and rejects a `denseinfo` whose arrays are neither absent nor
/// exactly as long as the id array.
///
/// Column presence is chosen once per group ([`DenseColumns`]). A column
/// read keeps the single `None` test of a complete group; only on `None` does
/// the cold `absent` step tell the end of a present column (stop) from a
/// column the group lacks (read 0). So a complete-column group does no more
/// work per node than before partial columns were read.
pub struct DenseNodeInfoIter<'a> {
    block: &'a WireBlock<'static>,
    versions: PackedInt32Iter<'a>,
    dtimestamps: PackedSint64Iter<'a>,
    ctimestamp: i64,
    dchangesets: PackedSint64Iter<'a>,
    cchangeset: i64,
    duids: PackedSint32Iter<'a>,
    cuid: i32,
    duser_sids: PackedSint32Iter<'a>,
    cuser_sid: i32,
    visible: PackedBoolIter<'a>,
    columns: DenseColumns,
    date_granularity: i64,
}

/// The value of a column read that returned `None`: the end of iteration
/// (`None`) when the group carries `column`, else the 0 an absent column
/// reads as. Cold: on a complete group it runs once, at the end.
#[cold]
#[inline(never)]
fn absent<T: Default>(columns: DenseColumns, column: fn(DenseColumns) -> bool) -> Option<T> {
    if column(columns) {
        None
    } else {
        Some(T::default())
    }
}

impl<'a> DenseNodeInfoIter<'a> {
    fn new(
        block: &'a WireBlock<'static>,
        info: WireDenseInfo<'a>,
        columns: DenseColumns,
    ) -> DenseNodeInfoIter<'a> {
        DenseNodeInfoIter {
            columns,
            block,
            versions: PackedInt32Iter::new(info.version_data),
            dtimestamps: PackedSint64Iter::new(info.timestamp_data),
            ctimestamp: 0,
            dchangesets: PackedSint64Iter::new(info.changeset_data),
            cchangeset: 0,
            duids: PackedSint32Iter::new(info.uid_data),
            cuid: 0,
            duser_sids: PackedSint32Iter::new(info.user_sid_data),
            cuser_sid: 0,
            visible: PackedBoolIter::new(info.visible_data),
            date_granularity: i64::from(block.date_granularity),
        }
    }
}

impl DenseNodeInfoIter<'_> {
    /// Pass over `n` rows without building them, column by column: the
    /// state afterwards is what `n` calls to `next` leave. The caller
    /// guarantees `n` rows remain before the group's ID count, which
    /// validation made every present column's length, so the columns cannot
    /// fall out of step. Past that bound `next` keeps yielding defaults for
    /// a group whose present columns are all absent-tolerant (a
    /// visibility-only group), which is why the bound is the caller's.
    ///
    /// Version and visibility are absolute, so their skipped values are
    /// only read to find their boundaries; the four delta columns are
    /// summed with the same wrapping arithmetic as `next`. An absent
    /// column holds no bytes and is left alone.
    fn advance_exact(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        let columns = self.columns;
        skip_present(&mut self.versions, n, columns.version());
        self.ctimestamp = sum_present(
            &mut self.dtimestamps,
            n,
            columns.timestamp(),
            self.ctimestamp,
            i64::wrapping_add,
        );
        self.cchangeset = sum_present(
            &mut self.dchangesets,
            n,
            columns.changeset(),
            self.cchangeset,
            i64::wrapping_add,
        );
        self.cuid = sum_present(
            &mut self.duids,
            n,
            columns.uid(),
            self.cuid,
            i32::wrapping_add,
        );
        self.cuser_sid = sum_present(
            &mut self.duser_sids,
            n,
            columns.user(),
            self.cuser_sid,
            i32::wrapping_add,
        );
        skip_present(&mut self.visible, n, columns.visible());
    }
}

/// Consume `n` values of a column, which must hold them when `present`.
#[inline]
fn skip_present<I: Iterator>(column: &mut I, n: usize, present: bool) {
    if present {
        super::block::arrays_end_together(column.nth(n - 1).is_some(), "dense info column");
    }
}

/// Fold `n` deltas of a column into `acc`, which must hold them when
/// `present`.
#[inline]
fn sum_present<T: Copy, I: Iterator<Item = T>>(
    column: &mut I,
    n: usize,
    present: bool,
    mut acc: T,
    add: fn(T, T) -> T,
) -> T {
    if !present {
        return acc;
    }
    for _ in 0..n {
        match column.next() {
            Some(delta) => acc = add(acc, delta),
            None => super::block::arrays_end_together(false, "dense info column"),
        }
    }
    acc
}

/// The metadata of one dense group's rows, for a caller that walks the rows
/// itself and needs metadata for only some of them: a row's `DenseInfo` is
/// a set of delta sums, so reaching a slot means folding every earlier slot
/// of the group. Rows passed over are folded column by column without being
/// built. Slots must ascend.
///
/// The group's `DenseInfo` must have passed validation, as for
/// [`DenseNodeIter::new`].
pub(crate) struct DenseInfoFold<'a> {
    info: Option<DenseNodeInfoIter<'a>>,
    next: usize,
}

impl<'a> DenseInfoFold<'a> {
    pub(super) fn new(block: &'a WireBlock<'static>, dense: WireDenseNodes<'a>) -> Self {
        Self {
            info: DenseNodeIter::new(block, dense).info_iter,
            next: 0,
        }
    }

    /// The metadata of row `slot`, which must be below the group's ID
    /// count. `None` when the group carries no `DenseInfo` or one with no
    /// column, as [`DenseNodeIter`] yields it.
    pub(super) fn at(&mut self, slot: usize) -> Option<DenseNodeInfo<'a>> {
        let info = self.info.as_mut()?;
        let Some(gap) = slot.checked_sub(self.next) else {
            panic!("dense metadata fold moved backwards");
        };
        info.advance_exact(gap);
        self.next = slot + 1;
        let row = info.next();
        super::block::arrays_end_together(row.is_some(), "dense info column");
        row
    }
}

/// A node as a selection sees it, before anything is built from it. The
/// coordinates are the stored ones, unscaled.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NodeRow {
    pub(crate) id: i64,
    pub(crate) raw_lat: i64,
    pub(crate) raw_lon: i64,
    pub(crate) tagged: bool,
}

/// Show `keep` every row of a validated dense group and build the rows it
/// selects for `visit`. The rest are only summed past: building them all for
/// a filter that drops most of them cost more than the filter's own work
/// (reference/performance/add-locations-to-ways.md, "Node rebuild from raw
/// columns").
pub(super) fn visit_kept<'a, E>(
    block: &'a WireBlock<'static>,
    dense: WireDenseNodes<'a>,
    metadata: bool,
    keep: &mut impl FnMut(NodeRow) -> std::result::Result<bool, E>,
    visit: &mut impl FnMut(DenseNode<'a>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    use protohoggr::zigzag_decode_64;

    let mut ids = Cursor::new(dense.id_data);
    let mut lats = Cursor::new(dense.lat_data);
    let mut lons = Cursor::new(dense.lon_data);
    let (mut id, mut lat, mut lon) = (0_i64, 0_i64, 0_i64);
    let mut tags = TagRuns::new(dense.keys_vals_data);
    let mut info = metadata.then(|| DenseInfoFold::new(block, dense));
    let mut slot = 0;
    while !ids.is_empty() {
        let did = validated(ids.read_varint(), "DenseNodes id");
        let dlat = validated(lats.read_varint(), "DenseNodes lat");
        let dlon = validated(lons.read_varint(), "DenseNodes lon");
        // The same modular sums as `DenseNodeIter::next`.
        id = id.wrapping_add(zigzag_decode_64(did));
        lat = lat.wrapping_add(zigzag_decode_64(dlat));
        lon = lon.wrapping_add(zigzag_decode_64(dlon));
        let tag_bytes = tags.next_run();
        let row = NodeRow {
            id,
            raw_lat: lat,
            raw_lon: lon,
            tagged: !tag_bytes.is_empty(),
        };
        if keep(row)? {
            let info = info.as_mut().and_then(|info| info.at(slot));
            visit(DenseNode::located(block, (id, lat, lon), tag_bytes, info))?;
        }
        slot += 1;
    }
    super::block::arrays_end_together(lats.is_empty() && lons.is_empty(), "dense id/lat/lon");
    Ok(())
}

/// A [`DenseInfoFold`] over whichever group of one block the caller is in,
/// started again at each new group.
pub(crate) struct DenseInfoCursor<'a> {
    group: Option<usize>,
    fold: DenseInfoFold<'a>,
}

impl<'a> DenseInfoCursor<'a> {
    pub(crate) fn new() -> Self {
        Self {
            group: None,
            fold: DenseInfoFold {
                info: None,
                next: 0,
            },
        }
    }

    /// The metadata of row `slot` of group `group`, whose `DenseNodes`
    /// message bytes are `dense` and hold more than `slot` IDs, as
    /// [`DenseInfoFold::at`]. Within one group, slots must ascend.
    pub(super) fn at(
        &mut self,
        block: &'a WireBlock<'static>,
        group: usize,
        dense: &'a [u8],
        slot: usize,
    ) -> Option<DenseNodeInfo<'a>> {
        if self.group != Some(group) {
            self.group = Some(group);
            let dense = validated(WireDenseNodes::parse(dense), "dense node group");
            self.fold = DenseInfoFold::new(block, dense);
        }
        self.fold.at(slot)
    }
}

impl<'a> Iterator for DenseNodeInfoIter<'a> {
    type Item = DenseNodeInfo<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let columns = self.columns;
        let version = match self.versions.next() {
            Some(v) => v,
            None => absent(columns, DenseColumns::version)?,
        };
        let dtimestamp = match self.dtimestamps.next() {
            Some(v) => v,
            None => absent(columns, DenseColumns::timestamp)?,
        };
        let dchangeset = match self.dchangesets.next() {
            Some(v) => v,
            None => absent(columns, DenseColumns::changeset)?,
        };
        let duid = match self.duids.next() {
            Some(v) => v,
            None => absent(columns, DenseColumns::uid)?,
        };
        let duser_sid = match self.duser_sids.next() {
            Some(v) => v,
            None => absent(columns, DenseColumns::user)?,
        };
        let visible_opt = self.visible.next();

        // DenseInfo deltas are modular too, including the signed int32 arrays.
        self.ctimestamp = self.ctimestamp.wrapping_add(dtimestamp);
        self.cchangeset = self.cchangeset.wrapping_add(dchangeset);
        self.cuid = self.cuid.wrapping_add(duid);
        self.cuser_sid = self.cuser_sid.wrapping_add(duser_sid);

        Some(DenseNodeInfo {
            block: self.block,
            version,
            timestamp: self.ctimestamp,
            changeset: self.cchangeset,
            uid: self.cuid,
            user_sid: self.cuser_sid,
            visible: visible_opt.unwrap_or(true),
            columns,
            date_granularity: self.date_granularity,
        })
    }
}

/// An iterator over the tags in a dense node.
#[derive(Clone)]
pub struct DenseTagIter<'a> {
    block: &'a WireBlock<'static>,
    cursor: Cursor<'a>,
}

#[allow(clippy::cast_possible_truncation)]
impl<'a> Iterator for DenseTagIter<'a> {
    type Item = (&'a str, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor.is_empty() {
            return None;
        }
        // The cursor covers only the complete (key, val) pairs `DenseNodeIter`
        // found in `keys_vals`, which block construction validated
        // (`validate_dense_keys_vals`), widths and table bounds included, so
        // neither read nor either lookup can fail; a failure is a broken
        // invariant and panics (see `validated` and `resolved_tag`).
        let key = validated(self.cursor.read_varint(), "DenseNodes keys_vals key") as usize;
        let val = validated(self.cursor.read_varint(), "DenseNodes keys_vals value") as usize;
        Some(resolved_tag(self.block, key, val))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        // Each remaining key/value pair occupies at least two bytes.
        (0, Some(self.cursor.remaining() / 2))
    }
}

impl std::iter::FusedIterator for DenseTagIter<'_> {}

/// An iterator over the tags of a dense node as raw index pairs.
#[derive(Clone)]
pub struct DenseRawTagIter<'a> {
    cursor: Cursor<'a>,
}

impl Iterator for DenseRawTagIter<'_> {
    type Item = (i32, i32);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor.is_empty() {
            return None;
        }
        // Neither read can fail, for the reason given in `DenseTagIter::next`;
        // the narrowing is lossless because construction refused any index
        // above `i32::MAX`.
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        let key = validated(self.cursor.read_varint(), "DenseNodes keys_vals key") as i32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        let val = validated(self.cursor.read_varint(), "DenseNodes keys_vals value") as i32;
        Some((key, val))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        // Each remaining key/value pair occupies at least two bytes.
        (0, Some(self.cursor.remaining() / 2))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Element;
    use crate::PrimitiveBlock;
    use crate::write::block_builder::{BlockBuilder, Metadata};

    /// The slot rule: no column is no claim; a versionless slot whose
    /// scaled value is exactly 0 is padding, a zero granularity included;
    /// a versioned zero is the epoch; an overflow is an error claim.
    #[test]
    fn the_dense_slot_claim_rule() {
        assert!(dense_milli_claim(None, 1, 1000).is_none());
        assert!(dense_milli_claim(Some(0), 0, 1000).is_none());
        assert!(dense_milli_claim(Some(0), -1, 1000).is_none());
        assert!(dense_milli_claim(Some(5), 0, 0).is_none());
        assert_eq!(dense_milli_claim(Some(0), 1, 1000).unwrap().unwrap(), 0);
        assert_eq!(dense_milli_claim(Some(7), 0, 1000).unwrap().unwrap(), 7000);
        assert_eq!(dense_milli_claim(Some(7), 0, 1).unwrap().unwrap(), 7);
        crate::test_support::assert_err_kind!(
            dense_milli_claim(Some(i64::MAX), 0, 1000).unwrap(),
            crate::ErrorKind::WireFormat { msg } if msg.contains("overflows i64 milliseconds")
        );
    }

    #[test]
    fn dense_tag_size_hint() {
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 0, 0, [], None);
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        let Element::DenseNode(node) = block.elements().next().unwrap() else {
            panic!("fixture contains a dense node");
        };
        // A two-byte varint makes the byte bound larger than the pair count.
        let data = [0x80, 0, 0x80, 0, 0, 0];
        let mut tags = DenseTagIter {
            block: node.block,
            cursor: Cursor::new(&data),
        };
        let mut raw = DenseRawTagIter {
            cursor: Cursor::new(&data),
        };
        for upper in [3, 1, 0] {
            assert_eq!(tags.size_hint(), (0, Some(upper)));
            assert_eq!(raw.size_hint(), (0, Some(upper)));
            if upper > 0 {
                assert!(tags.next().is_some());
                assert!(raw.next().is_some());
            }
        }
        assert!(tags.next().is_none());
        assert!(raw.next().is_none());
    }

    fn meta(version: i32, timestamp: i64, changeset: i64, uid: i32, user: &str) -> Metadata<'_> {
        Metadata {
            version,
            timestamp,
            changeset,
            uid,
            user,
            visible: true,
        }
    }

    fn dense_infos(block: &PrimitiveBlock) -> Vec<(i64, Option<DenseNodeInfo<'_>>)> {
        block
            .elements()
            .map(|element| match element {
                Element::DenseNode(node) => (node.id(), node.info().cloned()),
                _ => panic!("the fixture contains dense nodes only"),
            })
            .collect()
    }

    const VERSION_TIMESTAMP: DenseColumns =
        DenseColumns(DenseColumns::VERSION | DenseColumns::TIMESTAMP);

    /// libosmium's `add_metadata=version+timestamp` shape: a group carrying
    /// two columns reads both, reads the others as absent (0, visible true,
    /// empty user without a lookup), claims only what it carries, and
    /// re-encodes dense with the same two columns, not with invented ones.
    #[test]
    fn partial_columns_read_claim_and_reencode_without_inventing_columns() {
        use crate::block_builder::DenseMetadata;
        let mut builder = BlockBuilder::new();
        for (id, version, ts) in [(1, 3, 100), (2, 4, 200)] {
            builder.add_node_dense(
                id,
                0,
                0,
                [],
                Some(&DenseMetadata {
                    meta: Metadata {
                        visible: false,
                        ..meta(version, ts, 9, 7, "u")
                    },
                    columns: VERSION_TIMESTAMP,
                    explicit: DenseColumns::default(),
                }),
            );
        }
        // A complete node after them goes into a group of its own.
        builder.add_node(3, 0, 0, [], Some(&meta(5, 300, 11, 13, "v")));
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();

        let infos = dense_infos(&block);
        assert_eq!(infos.len(), 3);
        for ((id, info), (want_version, want_ts)) in infos[..2].iter().zip([(3, 100), (4, 200)]) {
            let info = info
                .as_ref()
                .unwrap_or_else(|| panic!("node {id} has info"));
            assert_eq!(info.columns(), VERSION_TIMESTAMP);
            assert_eq!(info.version(), want_version);
            assert_eq!(info.milli_timestamp(), want_ts * 1000);
            assert_eq!((info.changeset(), info.uid()), (0, 0));
            assert_eq!(info.user().unwrap(), "");
            assert!(info.visible(), "absent visible reads true");
            let claims = info.claims();
            assert_eq!(claims.version, Some(want_version));
            assert_eq!(claims.milli_timestamp.unwrap().unwrap(), want_ts * 1000);
            assert_eq!((claims.changeset, claims.uid), (None, None));
            assert!(claims.user.is_none());
            assert_eq!(claims.visible, Some(true));
        }
        let complete = infos[2].1.as_ref().unwrap();
        assert_eq!(complete.columns(), DenseColumns::ALL);
        assert_eq!((complete.version(), complete.uid()), (5, 13));

        // Re-encode every node through the conversion the commands use.
        let mut out = BlockBuilder::new();
        for element in block.elements() {
            let Element::DenseNode(node) = element else {
                panic!("dense only");
            };
            let meta = crate::owned::dense_node_metadata(&node).unwrap();
            out.add_node_dense(node.id(), 0, 0, [], meta.as_ref());
        }
        let bytes = out.take().unwrap().unwrap().to_vec();
        let back = PrimitiveBlock::from_vec(bytes).unwrap();
        let back = dense_infos(&back);
        let columns: Vec<_> = back
            .iter()
            .map(|(_, i)| i.as_ref().unwrap().columns())
            .collect();
        assert_eq!(
            columns,
            [VERSION_TIMESTAMP, VERSION_TIMESTAMP, DenseColumns::ALL]
        );
        let values: Vec<_> = back
            .iter()
            .map(|(id, i)| {
                let i = i.as_ref().unwrap();
                (*id, i.version(), i.milli_timestamp())
            })
            .collect();
        assert_eq!(values, [(1, 3, 100_000), (2, 4, 200_000), (3, 5, 300_000)]);
    }

    /// A history file written without metadata carries `visible` alone.
    #[test]
    fn a_visible_only_group_reads_and_claims_only_visibility() {
        use crate::block_builder::DenseMetadata;
        let mut builder = BlockBuilder::new();
        for (id, visible) in [(1, false), (2, true)] {
            builder.add_node_dense(
                id,
                0,
                0,
                [],
                Some(&DenseMetadata {
                    meta: Metadata {
                        visible,
                        ..meta(0, 0, 0, 0, "")
                    },
                    columns: DenseColumns(DenseColumns::VISIBLE),
                    explicit: DenseColumns::default(),
                }),
            );
        }
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        let infos = dense_infos(&block);
        assert_eq!(infos.len(), 2, "the id array bounds a visible-only group");
        let first = infos[0].1.as_ref().unwrap();
        assert!(!first.visible());
        let claims = first.claims();
        assert_eq!(claims.version, None);
        assert_eq!(claims.visible, Some(false));
        assert!(infos[1].1.as_ref().unwrap().visible());
    }

    /// A timestamp whose scaling overflows `i64` milliseconds is an `Err`
    /// claim, versioned or not; the wrapping value (0 for 2^61 seconds at
    /// granularity 1000) would read as padding on the versionless slot.
    #[test]
    fn an_overflowing_timestamp_scaling_is_an_err_claim_never_padding() {
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 0, 0, [], Some(&meta(0, 1 << 61, 0, 0, "")));
        builder.add_node(2, 0, 0, [], Some(&meta(3, 1 << 61, 0, 0, "")));
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        for (id, info) in dense_infos(&block) {
            let info = info.unwrap();
            assert_eq!(
                info.milli_timestamp(),
                0,
                "node {id}: the wrapping accessor wraps"
            );
            assert!(
                matches!(info.claimed_milli_timestamp(), Some(Err(_))),
                "node {id}"
            );
            assert!(matches!(info.claims().milli_timestamp, Some(Err(_))));
        }
    }

    /// At the output granularity the re-encode copies the stored timestamp
    /// verbatim, across the signed delta boundary and through values whose
    /// millisecond scaling overflows, so the output claims what the input
    /// claimed.
    #[test]
    fn reencode_keeps_raw_timestamps_at_the_default_granularity() {
        let raws = [i64::MAX, i64::MIN, 1 << 61, -1, 0, (1 << 61) + 1];
        let mut builder = BlockBuilder::new();
        for (id, &ts) in (1..).zip(&raws) {
            builder.add_node(id, 0, 0, [], Some(&meta(1, ts, 1, 1, "u")));
        }
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        let mut out = BlockBuilder::new();
        for element in block.elements() {
            let Element::DenseNode(node) = element else {
                panic!("dense only");
            };
            let meta = crate::owned::dense_node_metadata(&node).unwrap();
            out.add_node_dense(node.id(), 0, 0, [], meta.as_ref());
        }
        let back = PrimitiveBlock::from_vec(out.take().unwrap().unwrap().to_vec()).unwrap();
        let got: Vec<i64> = dense_infos(&back)
            .iter()
            .map(|(_, i)| i.as_ref().unwrap().output_timestamp().unwrap().0)
            .collect();
        assert_eq!(got, raws);
    }

    /// The Osmosis -1 version no longer blanks the slot: printing claims its
    /// real fields by value, and the re-encode keeps them with version 0 and
    /// the -1 changeset as 0.
    #[test]
    fn a_minus_one_version_keeps_its_other_fields() {
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 0, 0, [], Some(&meta(-1, 5, -1, 9, "bob")));
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        let Some(Element::DenseNode(node)) = block.elements().next() else {
            panic!("dense node");
        };
        let claims = node.info().unwrap().claims();
        assert_eq!(claims.version, None);
        assert_eq!(claims.milli_timestamp.unwrap().unwrap(), 5000);
        assert_eq!((claims.changeset, claims.uid), (None, Some(9)));
        assert_eq!(claims.user.unwrap().unwrap(), "bob");

        let converted = crate::owned::dense_node_metadata(&node).unwrap().unwrap();
        assert_eq!(converted.meta, meta(0, 5, 0, 9, "bob"));
        assert_eq!(converted.columns, DenseColumns::ALL);
    }

    /// A versionless slot claims the name its index resolves to. "Alice" at
    /// string 0 is a claim where the group has a user column, and none where
    /// it has not, though the slot then reads index 0; an index resolving to
    /// nothing is an `Err` claim, 0 over an empty table included.
    #[test]
    fn a_versionless_slot_claims_the_name_its_index_resolves_to() {
        let source = |strings: &[&str], user_column: &[u8]| {
            let mut table = Vec::new();
            for s in strings {
                table.extend_from_slice(&[0x0a, u8::try_from(s.len()).unwrap()]);
                table.extend_from_slice(s.as_bytes());
            }
            // One node, ID 1 at 0, 0; `DenseInfo` with changeset 21.
            let mut info = vec![0x1a, 1, 42];
            info.extend_from_slice(user_column);
            let mut dense = vec![0x0a, 1, 2, 0x2a, u8::try_from(info.len()).unwrap()];
            dense.extend_from_slice(&info);
            dense.extend_from_slice(&[0x42, 1, 0, 0x4a, 1, 0]);
            let mut group = vec![0x12, u8::try_from(dense.len()).unwrap()];
            group.extend_from_slice(&dense);
            let mut block = vec![0x0a, u8::try_from(table.len()).unwrap()];
            block.extend_from_slice(&table);
            block.extend_from_slice(&[0x12, u8::try_from(group.len()).unwrap()]);
            block.extend_from_slice(&group);
            PrimitiveBlock::from_vec(block).unwrap()
        };
        // The user column is one zigzag delta: 0, 1 as 2, -1 as 1.
        for (strings, column, want) in [
            (&["Alice"][..], &[][..], Some(None)),
            (&["Alice"], &[0x2a, 1, 0], Some(Some("Alice"))),
            (&["Alice", ""], &[0x2a, 1, 2], Some(None)),
            (&["", "Alice"], &[0x2a, 1, 0], Some(None)),
            (&["", "Alice"], &[0x2a, 1, 2], Some(Some("Alice"))),
            (&[], &[], Some(None)),
            (&[], &[0x2a, 1, 0], None),
            (&["Alice"], &[0x2a, 1, 1], None),
        ] {
            let block = source(strings, column);
            let infos = dense_infos(&block);
            let claims = infos[0].1.as_ref().unwrap().claims();
            assert_eq!(claims.changeset, Some(21));
            assert_eq!(
                claims.user.transpose().ok(), // ok-deliberate: the table's None is an error
                want,
                "{strings:?}, column {column:?}"
            );
        }
    }

    /// A versioned slot's -1 changeset claims 0, which is what re-encoding
    /// writes, so the output claims what the input did.
    #[test]
    fn a_versioned_minus_one_changeset_claims_zero() {
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 0, 0, [], Some(&meta(2, 5, -1, 9, "bob")));
        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        let Some(Element::DenseNode(node)) = block.elements().next() else {
            panic!("dense node");
        };
        assert_eq!(node.info().unwrap().claims().changeset, Some(0));
        let converted = crate::owned::dense_node_metadata(&node).unwrap().unwrap();
        assert_eq!(converted.meta.changeset, 0);
    }

    // MIN then MAX makes every second delta -1, so each running sum (ID,
    // timestamp, changeset, uid) has to wrap from MIN back to MAX.
    #[test]
    fn dense_node_deltas_decode_at_signed_boundaries() {
        let mut builder = BlockBuilder::new();
        let first = Metadata {
            version: 1,
            timestamp: i64::MIN,
            changeset: i64::MIN,
            uid: i32::MIN,
            user: "first",
            visible: true,
        };
        let next = Metadata {
            version: 1,
            timestamp: i64::MAX,
            changeset: i64::MAX,
            uid: i32::MAX,
            user: "next",
            visible: true,
        };
        builder.add_node(i64::MIN, 0, 0, [], Some(&first));
        builder.add_node(i64::MAX, 0, 0, [], Some(&next));

        let bytes = builder.take().unwrap().unwrap().to_vec();
        let block = PrimitiveBlock::from_vec(bytes).unwrap();
        let nodes: Vec<(i64, i64, i64, i32)> = block
            .elements()
            .map(|element| match element {
                Element::DenseNode(node) => {
                    let info = node.info().unwrap();
                    (node.id(), info.timestamp, info.changeset, info.uid())
                }
                _ => panic!("the fixture contains dense nodes only"),
            })
            .collect();

        assert_eq!(
            nodes,
            [
                (i64::MIN, i64::MIN, i64::MIN, i32::MIN),
                (i64::MAX, i64::MAX, i64::MAX, i32::MAX),
            ],
        );
    }
}
