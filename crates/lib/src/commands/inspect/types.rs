//! What the scans of the report accumulate: the plan of a scan
//! ([`Collect`]), the state it fills, and what the walk over indexdata adds up.

use std::collections::BTreeMap;

use super::summary::{
    BlobOrder, BlobRun, BlobRunKind, IdRange, IdSummary, MetadataSummary, NodeBounds,
    TimestampRange,
};
#[cfg(test)]
use crate::Element;
use crate::ElementKind;

// ---------------------------------------------------------------------------
// The plan of a decoding scan
// ---------------------------------------------------------------------------

/// What a decoding scan collects besides the counts of elements and blobs, which
/// it always has.
///
/// A [`ScanState`] has a place for all of it, and holds nothing useful where the
/// flag was off. So whoever reads one must have the plan it was made with: a
/// complete answer comes from `SummarizeOptions::finish`, and a single value from
/// the key that made the plan.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Collect {
    /// Tagged nodes.
    pub(super) tagged: bool,
    /// ID ranges, and the order of the kinds.
    pub(super) ids: bool,
    /// How many locations ways carry.
    pub(super) way_locations: bool,
    /// The box around the nodes. Refuses a coordinate that does not fit.
    pub(super) bounds: bool,
    /// Scale every timestamp and refuse one that does not fit. The flags below
    /// need this one.
    pub(super) check_timestamps: bool,
    /// Range and number of the timestamps.
    pub(super) timestamps: bool,
    /// Elements with a version.
    pub(super) versions: bool,
    /// Elements with a changeset.
    pub(super) changesets: bool,
    /// Elements with a user ID.
    pub(super) uids: bool,
    /// Elements with a user name.
    pub(super) users: bool,
}

impl Collect {
    /// The same plan, with all the metadata or none.
    pub(super) fn with_all_metadata(self, on: bool) -> Self {
        Self {
            check_timestamps: on,
            timestamps: on,
            versions: on,
            changesets: on,
            uids: on,
            users: on,
            ..self
        }
    }
}

// ---------------------------------------------------------------------------
// The order of the blobs, in bounded memory
// ---------------------------------------------------------------------------

/// Builds a [`BlobOrder`] from the blobs in file order, in bounded memory however
/// many runs the file has. The last listed run keeps growing while it is the
/// current one.
#[derive(Default)]
pub(super) struct OrderBuilder {
    order: BlobOrder,
    current: Option<BlobRunKind>,
}

impl OrderBuilder {
    /// Add blob `number`, which holds elements.
    pub(super) fn observe(&mut self, kind: BlobRunKind, number: u64) {
        let order = &mut self.order;
        if self.current == Some(kind) {
            if order.run_count <= BlobOrder::MAX_RUNS_LISTED as u64
                && let Some(last) = order.first_runs.last_mut()
            {
                last.last_blob = number;
            }
            return;
        }
        self.current = Some(kind);
        order.run_count += 1;
        if order.first_runs.len() < BlobOrder::MAX_RUNS_LISTED {
            order.first_runs.push(BlobRun {
                kind,
                first_blob: number,
                last_blob: number,
            });
        }
    }

    pub(super) fn finish(self) -> BlobOrder {
        self.order
    }
}

// ---------------------------------------------------------------------------
// IDs
// ---------------------------------------------------------------------------

/// The IDs that the blobs of one kind claim, folded blob by blob.
///
/// The claims prove numeric descent when a blob's minimum does not exceed the
/// previous blob's maximum (both are elements, in that order), or when a blob
/// claims more elements than its range holds IDs (one repeats). They prove ascent
/// only when every blob claims a single element: one that claims more can hold its
/// IDs in any order under the same claims. So any other blob leaves the answer
/// undecided unless descent is proven.
pub(super) struct ClaimedIds {
    range: Option<(i64, i64)>,
    descends: bool,
    undecided: bool,
    /// The maximum of the last blob whose claims place its elements.
    last: Option<i64>,
}

impl ClaimedIds {
    pub(super) fn new() -> Self {
        Self {
            range: None,
            descends: false,
            undecided: false,
            last: None,
        }
    }

    pub(super) fn add_blob(&mut self, min: i64, max: i64, count: u64) {
        if count == 0 {
            // No element, so no position: the previous blob's maximum stays
            // the boundary.
            return;
        }
        self.range = Some(
            self.range
                .map_or((min, max), |(lo, hi)| (lo.min(min), hi.max(max))),
        );
        let span = i128::from(max) - i128::from(min) + 1;
        if span <= 0 || (count == 1 && min != max) {
            // No payload has these claims, so they place no element: the
            // verdict is undecided and the boundary stays where it was.
            self.undecided = true;
            return;
        }
        if i128::from(count) > span {
            self.descends = true;
        } else if count > 1 {
            self.undecided = true;
        }
        if self.last.is_some_and(|last| min <= last) {
            self.descends = true;
        }
        self.last = Some(max);
    }

    /// `None` if no blob claimed an element.
    pub(super) fn finish(self) -> Option<super::blob_indexes::ClaimedIdRange> {
        let (min, max) = self.range?;
        let strictly_ascending = match (self.descends, self.undecided) {
            (true, _) => Some(false),
            (false, true) => None,
            (false, false) => Some(true),
        };
        Some(super::blob_indexes::ClaimedIdRange {
            min,
            max,
            strictly_ascending,
        })
    }
}

/// One kind's IDs: numeric extrema, and two ascent verdicts over the IDs in
/// element order. `numeric` is strict signed ascent; `canonical` is strict ascent
/// in canonical OSM order (`osm_id`). Neither stands in for the other once
/// an ID is negative: `-1, -2` ascends canonically only, `-2, -1`
/// numerically only.
pub(super) struct TypeIdRange {
    min_id: i64,
    max_id: i64,
    numeric: bool,
    canonical: bool,
    /// The first ID seen (meaningful once `count > 0`).
    first_id: i64,
    /// The last ID seen.
    prev_id: i64,
    count: u64,
}

impl TypeIdRange {
    pub(super) fn new() -> Self {
        Self {
            min_id: i64::MAX,
            max_id: i64::MIN,
            numeric: true,
            canonical: true,
            first_id: i64::MIN,
            prev_id: i64::MIN,
            count: 0,
        }
    }

    #[inline]
    pub(super) fn update(&mut self, id: i64) {
        if id < self.min_id {
            self.min_id = id;
        }
        if id > self.max_id {
            self.max_id = id;
        }
        if self.count > 0 {
            self.numeric &= id > self.prev_id;
            self.canonical &= !crate::osm_id::osm_id_le(id, self.prev_id);
        } else {
            self.first_id = id;
        }
        self.prev_id = id;
        self.count += 1;
    }

    /// Whether the IDs strictly ascend in canonical OSM order.
    pub(super) fn canonical(&self) -> bool {
        self.canonical
    }

    /// `None` if there was no ID.
    pub(super) fn range(&self) -> Option<IdRange> {
        (self.count > 0).then_some(IdRange {
            min: self.min_id,
            max: self.max_id,
            strictly_ascending: self.numeric,
        })
    }

    /// The first and last IDs seen, the boundaries `append` joins on.
    #[cfg(test)]
    pub(super) fn bounds(&self) -> (i64, i64) {
        (self.first_id, self.prev_id)
    }

    /// Append `part`, the range of the IDs that follow every ID seen so far
    /// (the next data blob's, in file order). Exactly what feeding `part`'s
    /// IDs one by one through [`Self::update`] gives: an empty `part` leaves
    /// the boundary where it was, and a `part` whose first ID does not
    /// exceed the last ID so far breaks each ascent it does not follow.
    pub(super) fn append(&mut self, part: &TypeIdRange) {
        if part.count == 0 {
            return;
        }
        if self.count > 0 {
            self.numeric &= part.first_id > self.prev_id;
            self.canonical &= !crate::osm_id::osm_id_le(part.first_id, self.prev_id);
        } else {
            // An empty range takes the part's first ID, so a range built by
            // appending can itself be appended (a group's parts into a
            // blob's).
            self.first_id = part.first_id;
        }
        self.numeric &= part.numeric;
        self.canonical &= part.canonical;
        self.min_id = self.min_id.min(part.min_id);
        self.max_id = self.max_id.max(part.max_id);
        self.prev_id = part.prev_id;
        self.count += part.count;
    }
}

/// Whether the decoded element stream's kinds never step back (nodes, then
/// ways, then relations), judged group by group. The element readers yield
/// a group's dense nodes, plain nodes, ways, then relations, so a group is
/// kind-ordered on its own and its first and last kinds are its lowest and
/// highest present ones; an empty group is neutral. This is the element
/// order `IdSummary::in_canonical_order` reads, not the block layout
/// [`BlobOrder`] gives: a block holding a node group then a way
/// group is in order here and a mixed run there.
#[derive(Clone, Copy)]
pub(super) struct KindOrder {
    first: Option<ElementKind>,
    last: Option<ElementKind>,
    ordered: bool,
}

impl KindOrder {
    pub(super) fn new() -> Self {
        Self {
            first: None,
            last: None,
            ordered: true,
        }
    }

    /// One validated group, by the kinds of the elements it holds.
    pub(super) fn group(&mut self, kinds: crate::element_kind::ElementKindSet) {
        let mut present = kinds.iter();
        let Some(low) = present.next() else {
            return;
        };
        let high = present.last().unwrap_or(low);
        self.append(&Self {
            first: Some(low),
            last: Some(high),
            ordered: true,
        });
    }

    /// Append `part`, the kinds of the elements that follow.
    pub(super) fn append(&mut self, part: &KindOrder) {
        let Some(part_first) = part.first else {
            return;
        };
        if let Some(last) = self.last {
            self.ordered &= last <= part_first;
        } else {
            self.first = Some(part_first);
        }
        self.ordered &= part.ordered;
        self.last = part.last;
    }

    pub(super) fn is_ordered(&self) -> bool {
        self.ordered
    }
}

// ---------------------------------------------------------------------------
// Metadata census
// ---------------------------------------------------------------------------

/// The metadata of the elements seen so far.
pub(super) struct Census {
    min_timestamp: i64, // milliseconds since epoch
    max_timestamp: i64,
    pub(super) with_timestamp: u64,
    pub(super) with_version: u64,
    pub(super) with_changeset: u64,
    pub(super) with_uid: u64,
    pub(super) with_user: u64,
}

impl Census {
    pub(super) fn new() -> Self {
        Self {
            min_timestamp: i64::MAX,
            max_timestamp: i64::MIN,
            with_timestamp: 0,
            with_version: 0,
            with_changeset: 0,
            with_uid: 0,
            with_user: 0,
        }
    }

    /// Count a timestamp and fold it into the range; zero is no timestamp.
    #[inline]
    pub(super) fn record_timestamp(&mut self, millis: i64) {
        if millis != 0 {
            self.with_timestamp += 1;
            self.min_timestamp = self.min_timestamp.min(millis);
            self.max_timestamp = self.max_timestamp.max(millis);
        }
    }

    /// The range of the timestamps. Decided by the count, not by an extremum, so a
    /// sole timestamp of `i64::MAX` is still a range.
    pub(super) fn timestamps(&self) -> Option<TimestampRange> {
        (self.with_timestamp > 0).then_some(TimestampRange {
            min: self.min_timestamp,
            max: self.max_timestamp,
        })
    }

    pub(super) fn summary(&self) -> MetadataSummary {
        MetadataSummary {
            timestamps: self.timestamps(),
            with_version: self.with_version,
            with_timestamp: self.with_timestamp,
            with_changeset: self.with_changeset,
            with_uid: self.with_uid,
            with_user: self.with_user,
        }
    }

    fn append(&mut self, part: &Self) {
        self.min_timestamp = self.min_timestamp.min(part.min_timestamp);
        self.max_timestamp = self.max_timestamp.max(part.max_timestamp);
        self.with_timestamp += part.with_timestamp;
        self.with_version += part.with_version;
        self.with_changeset += part.with_changeset;
        self.with_uid += part.with_uid;
        self.with_user += part.with_user;
    }
}

// ---------------------------------------------------------------------------
// The state of a decoding scan
// ---------------------------------------------------------------------------

/// What a decoding scan has found, of one blob or of all blobs up to one. Only
/// what its [`Collect`] asks for means something, besides the counts.
pub(super) struct ScanState {
    pub(super) nodes: u64,
    pub(super) tagged_nodes: u64,
    pub(super) ways: u64,
    pub(super) relations: u64,
    pub(super) node_ids: TypeIdRange,
    pub(super) way_ids: TypeIdRange,
    pub(super) relation_ids: TypeIdRange,
    /// The decoded element stream's kind order.
    pub(super) kind_order: KindOrder,
    pub(super) census: Census,
    pub(super) bounds: Option<NodeBounds>,
    /// Ways without locations, apart from the map since most files have no others.
    pub(super) ways_without_locations: u64,
    /// Ways with locations, by how many they carry.
    pub(super) ways_with_locations: BTreeMap<u32, u64>,
}

impl ScanState {
    pub(super) fn new() -> Self {
        Self {
            nodes: 0,
            tagged_nodes: 0,
            ways: 0,
            relations: 0,
            node_ids: TypeIdRange::new(),
            way_ids: TypeIdRange::new(),
            relation_ids: TypeIdRange::new(),
            kind_order: KindOrder::new(),
            census: Census::new(),
            bounds: None,
            ways_without_locations: 0,
            ways_with_locations: BTreeMap::new(),
        }
    }

    /// Count one way that carries `count` locations.
    pub(super) fn add_way_locations(&mut self, count: usize) {
        // The size limit of a block keeps the count far below 2^32.
        #[allow(clippy::cast_possible_truncation)]
        let count = count as u32;
        if count > 0 {
            *self.ways_with_locations.entry(count).or_default() += 1;
        } else {
            self.ways_without_locations += 1;
        }
    }

    pub(super) fn widen_bounds(&mut self, part: Option<NodeBounds>) {
        if let Some(part) = part {
            self.bounds = Some(self.bounds.map_or(part, |own| own.union(part)));
        }
    }

    /// Append `part`, the state of one later data blob scanned on its own
    /// under the same plan, so the result is what
    /// one serial scan over both would have given. Called in file order.
    pub(super) fn append(&mut self, part: ScanState) {
        self.nodes += part.nodes;
        self.tagged_nodes += part.tagged_nodes;
        self.ways += part.ways;
        self.relations += part.relations;
        self.kind_order.append(&part.kind_order);
        self.node_ids.append(&part.node_ids);
        self.way_ids.append(&part.way_ids);
        self.relation_ids.append(&part.relation_ids);
        self.census.append(&part.census);
        self.widen_bounds(part.bounds);
        self.ways_without_locations += part.ways_without_locations;
        for (count, frequency) in part.ways_with_locations {
            *self.ways_with_locations.entry(count).or_default() += frequency;
        }
    }

    /// The answer about IDs. The element stream strictly ascends by kind, then
    /// canonical ID, exactly if the kinds never step back and each kind's IDs
    /// ascend canonically, an equal ID within a kind included as a violation.
    pub(super) fn id_summary(&self) -> IdSummary {
        let kinds = [&self.node_ids, &self.way_ids, &self.relation_ids];
        IdSummary {
            nodes: self.node_ids.range(),
            ways: self.way_ids.range(),
            relations: self.relation_ids.range(),
            in_canonical_order: self.kind_order.is_ordered()
                && kinds.into_iter().all(TypeIdRange::canonical),
        }
    }

    /// The ways by how many locations they carry, 0 included. Takes them out.
    pub(super) fn take_locations_per_way(&mut self) -> BTreeMap<u32, u64> {
        let mut all = std::mem::take(&mut self.ways_with_locations);
        if self.ways_without_locations > 0 {
            all.insert(0, self.ways_without_locations);
        }
        all
    }

    /// Process one element: update counts, ID ranges, and location stats.
    /// The element walk's, kept as the test oracle of the projection scan.
    #[cfg(test)]
    pub(super) fn process_element(&mut self, element: &Element<'_>, collect: Collect) {
        let tagged = |has: bool| u64::from(collect.tagged && has);
        match *element {
            Element::DenseNode(ref dn) => {
                self.nodes += 1;
                self.tagged_nodes += tagged(dn.tags().next().is_some());
                if collect.ids {
                    self.node_ids.update(dn.id());
                }
            }
            Element::Node(ref n) => {
                self.nodes += 1;
                self.tagged_nodes += tagged(n.tags().next().is_some());
                if collect.ids {
                    self.node_ids.update(n.id());
                }
            }
            Element::Way(ref w) => {
                self.ways += 1;
                if collect.ids {
                    self.way_ids.update(w.id());
                }
                if collect.way_locations {
                    self.add_way_locations(w.node_locations().count());
                }
            }
            Element::Relation(ref r) => {
                self.relations += 1;
                if collect.ids {
                    self.relation_ids.update(r.id());
                }
            }
        }
    }
}

// The census counts the objects whose field carries an available value -
// osmium fileinfo's coverage, the value tests of libosmium's
// `detect_available_metadata` - not field presence and not the claims model
// that governs printing. Each field is judged on its own value, for plain
// `Info` and every dense slot alike, whatever the version: version >= 1,
// timestamp non-zero in milliseconds (scaled exactly: an overflowing scaling
// refuses the blob, see `project.rs`), changeset and uid positive, a user name
// that resolves to a non-empty string. Padding (all zeros) and the Osmosis -1
// sentinel fail every test by value, so neither needs a branch of its own; a
// -1 slot's real timestamp, uid or user still counts, as in libosmium. A user
// index that does not resolve counts as no user: the census reports only what
// it established. CORRECTNESS.md "Metadata coverage in inspect --extended"
// states the rule and its boundaries against fileinfo.

/// Which user string indices of one block name a user. Built once per block
/// from the string table, so the per-element test is a bounds check and a
/// scan of the (almost always empty) list of empty entries other than index 0,
/// with no string-table load per element (resolving each name instead was a
/// measured slowdown of planet `inspect --extended`; see
/// reference/performance/inspect.md).
pub(super) struct UserNames {
    len: usize,
    /// Indices whose string is empty. Index 0 is held separately because it
    /// is the empty string in nearly every table (the format reserves it), so
    /// that the list is almost always empty.
    zero_empty: bool,
    other_empty: Vec<usize>,
}

impl UserNames {
    #[cfg(test)]
    pub(super) fn of(block: &crate::block::PrimitiveBlock) -> Self {
        Self::from_lengths(
            (0..block.string_table_len()).map(|i| block.string_table_entry(i).map_or(1, str::len)),
        )
    }

    /// From the byte length of every string table entry, in order: an entry
    /// names a user exactly when it is not empty. Lengths alone, so it is
    /// built before the table's UTF-8 is checked.
    pub(super) fn from_lengths(lengths: impl ExactSizeIterator<Item = usize>) -> Self {
        let len = lengths.len();
        let mut zero_empty = false;
        let mut other_empty = Vec::new();
        for (i, entry_len) in lengths.enumerate() {
            if entry_len == 0 {
                if i == 0 {
                    zero_empty = true;
                } else {
                    other_empty.push(i);
                }
            }
        }
        Self {
            len,
            zero_empty,
            other_empty,
        }
    }

    /// Whether `sid` resolves to a non-empty name in this block.
    pub(super) fn names(&self, sid: i32) -> bool {
        let Ok(sid) = usize::try_from(sid) else {
            return false;
        };
        if sid >= self.len {
            return false;
        }
        if sid == 0 {
            return !self.zero_empty;
        }
        !self.other_empty.contains(&sid)
    }
}

/// The census of one element, through the exact claims layer: a claim
/// whose scaling overflows refuses, one not claimed (absent, or a
/// versionless dense zero) counts as 0, which the census never counts.
#[cfg(test)]
pub(super) fn census_element(
    census: &mut Census,
    element: &Element<'_>,
    users: &UserNames,
) -> crate::Result<()> {
    if let Element::DenseNode(ref dn) = *element {
        let Some(info) = dn.info() else {
            return Ok(());
        };
        let millis = info.claimed_milli_timestamp().transpose()?.unwrap_or(0);
        census.record_timestamp(millis);
        census.with_version += u64::from(info.version() >= 1);
        census.with_changeset += u64::from(info.changeset() > 0);
        census.with_uid += u64::from(info.uid() > 0);
        census.with_user += u64::from(info.columns().user() && users.names(info.raw_user_sid()));
        return Ok(());
    }
    let info = match *element {
        Element::Node(ref n) => n.info(),
        Element::Way(ref w) => w.info(),
        Element::Relation(ref r) => r.info(),
        Element::DenseNode(_) => unreachable!("handled above"),
    };
    let millis = info.claimed_milli_timestamp().transpose()?.unwrap_or(0);
    census.record_timestamp(millis);
    census.with_version += u64::from(info.version().unwrap_or(0) >= 1);
    census.with_changeset += u64::from(info.changeset().unwrap_or(0) > 0);
    census.with_uid += u64::from(info.uid().unwrap_or(0) > 0);
    census.with_user += u64::from(info.raw_user_sid().is_some_and(|sid| users.names(sid)));
    Ok(())
}

/// The box around one node, through the checked accessors.
#[cfg(test)]
pub(super) fn bounds_of(element: &Element<'_>) -> crate::Result<Option<NodeBounds>> {
    let (lat, lon) = match *element {
        Element::DenseNode(ref dn) => {
            dn.decimicro_lat()?;
            dn.decimicro_lon()?;
            (dn.nano_lat()?, dn.nano_lon()?)
        }
        Element::Node(ref n) => {
            n.decimicro_lat()?;
            n.decimicro_lon()?;
            (n.nano_lat()?, n.nano_lon()?)
        }
        Element::Way(_) | Element::Relation(_) => return Ok(None),
    };
    Ok(Some(NodeBounds {
        min_lat_nano: lat,
        max_lat_nano: lat,
        min_lon_nano: lon,
        max_lon_nano: lon,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod census_tests {
    use super::{Census, UserNames, census_element};
    use crate::block_builder::{BlockBuilder, Metadata};
    use crate::{Element, PrimitiveBlock};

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

    fn block_of(build: impl FnOnce(&mut BlockBuilder)) -> PrimitiveBlock {
        let mut builder = BlockBuilder::new();
        build(&mut builder);
        let bytes = builder.take().expect("encode").expect("bytes").to_vec();
        PrimitiveBlock::from_vec(bytes).expect("parse")
    }

    /// (version, timestamp, changeset, uid, user)
    fn counts(c: &Census) -> (u64, u64, u64, u64, u64) {
        (
            c.with_version,
            c.with_timestamp,
            c.with_changeset,
            c.with_uid,
            c.with_user,
        )
    }

    /// The earliest and latest timestamp.
    fn timestamps(c: &Census) -> Option<(i64, i64)> {
        c.timestamps().map(|range| (range.min, range.max))
    }

    /// Plain `Info` counts values, not field presence: a present zero
    /// changeset or uid and an explicit empty user name are not available
    /// metadata, and a version below 1 is not a version.
    #[test]
    fn plain_info_counts_values_not_presence() {
        let block = block_of(|b| {
            b.add_way(1, [], &[1, 2], Some(&meta(1, 0, 0, 0, "")));
            b.add_way(2, [], &[1, 2], Some(&meta(0, 5, 7, 9, "alice")));
        });
        let mut ext = Census::new();
        let users = UserNames::of(&block);
        for element in block.elements() {
            if let Element::Way(ref w) = element {
                let info = w.info();
                if w.id() == 1 {
                    assert_eq!(info.changeset(), Some(0), "fixture keeps a present zero");
                    assert_eq!(info.uid(), Some(0), "fixture keeps a present zero");
                    assert!(
                        info.raw_user_sid().is_some_and(|s| s > 0),
                        "empty name at a nonzero index"
                    );
                    assert_eq!(info.user().expect("user").expect("resolves"), "");
                }
            }
            census_element(&mut ext, &element, &users).unwrap();
        }
        assert_eq!(counts(&ext), (1, 1, 1, 1, 1));
        assert_eq!(timestamps(&ext), Some((5000, 5000)));
    }

    /// Every dense slot is judged by value whatever its version: an empty
    /// name at a nonzero index is no user, a metadata-less node counts
    /// nothing, and an
    /// Osmosis -1 slot keeps its real timestamp, changeset, uid and user.
    #[test]
    fn dense_slots_count_values_whatever_the_version() {
        let block = block_of(|b| {
            b.add_node(1, 0, 0, [], Some(&meta(3, 0, 0, 0, "")));
            b.add_node(2, 0, 0, [], None);
            b.add_node(3, 0, 0, [], Some(&meta(-1, 11, 13, 17, "bob")));
        });
        let mut ext = Census::new();
        let users = UserNames::of(&block);
        for element in block.elements() {
            let Element::DenseNode(ref dn) = element else {
                panic!("expected dense nodes");
            };
            // BlockBuilder gives the metadata-less node a dense group of its
            // own without DenseInfo, so it has no slot at all.
            let Some(info) = dn.info() else {
                assert_eq!(dn.id(), 2, "only node 2 lacks metadata");
                census_element(&mut ext, &element, &users).unwrap();
                continue;
            };
            match dn.id() {
                1 => {
                    assert!(info.raw_user_sid() > 0, "empty name at a nonzero index");
                    assert_eq!(info.user().expect("resolves"), "");
                }
                3 => {
                    assert_eq!(info.version(), -1, "fixture keeps the sentinel");
                    assert_eq!((info.changeset(), info.uid()), (13, 17));
                }
                _ => {}
            }
            census_element(&mut ext, &element, &users).unwrap();
        }
        assert_eq!(counts(&ext), (1, 1, 1, 1, 1));
        assert_eq!(timestamps(&ext), Some((11_000, 11_000)));
    }

    /// A user index past the string table is not an established name: it
    /// counts as no user.
    #[test]
    fn unresolvable_user_is_not_counted() {
        let block = block_of(|b| {
            b.add_node(1, 0, 0, [], Some(&meta(1, 1, 1, 1, "carol")));
            b.add_node(2, 0, 0, [], Some(&meta(1, 1, 1, 1, "dave")));
        });
        let mut ext = Census::new();
        let users = UserNames::of(&block);
        for element in block.elements() {
            let Element::DenseNode(mut dn) = element else {
                panic!("expected dense nodes");
            };
            if dn.id() == 2 {
                dn.set_test_user_sid(i32::MAX);
            }
            census_element(&mut ext, &Element::DenseNode(dn), &users).unwrap();
        }
        // One of the two has a user, and both have a user ID.
        assert_eq!((ext.with_user, ext.with_uid), (1, 2));
    }
}

#[cfg(test)]
mod tests {
    use super::{BlobRunKind, Census, ClaimedIds, KindOrder, OrderBuilder, ScanState, TypeIdRange};
    use crate::commands::inspect::summary::{BlobOrder, NodeBounds};

    /// Presence is not read off an extremum: a sole `i64::MAX` timestamp
    /// is an observation, and folding in an empty blob leaves it so. Zero is no
    /// timestamp.
    #[test]
    fn extreme_observations_are_present() {
        let mut census = Census::new();
        assert!(census.timestamps().is_none());
        census.record_timestamp(0);
        assert!(census.timestamps().is_none());
        census.record_timestamp(i64::MAX);
        census.append(&Census::new());
        let mut joined = Census::new();
        joined.append(&census);
        let range = joined.timestamps().expect("a timestamp was seen");
        assert_eq!((range.min, range.max), (i64::MAX, i64::MAX));
    }

    /// A blob without nodes leaves the box as it is, on either side.
    #[test]
    fn bounds_join_and_skip_blobs_without_nodes() {
        let at = |lat, lon| {
            let mut state = ScanState::new();
            state.widen_bounds(Some(NodeBounds {
                min_lat_nano: lat,
                max_lat_nano: lat,
                min_lon_nano: lon,
                max_lon_nano: lon,
            }));
            state
        };
        let mut all = ScanState::new();
        all.append(ScanState::new());
        assert_eq!(all.bounds, None);
        for part in [at(5, -7), ScanState::new(), at(-1, 9)] {
            all.append(part);
        }
        assert_eq!(
            all.bounds,
            Some(NodeBounds {
                min_lat_nano: -1,
                max_lat_nano: 5,
                min_lon_nano: -7,
                max_lon_nano: 9,
            })
        );
    }

    fn fields(r: &TypeIdRange) -> (i64, i64, bool, bool, i64, u64) {
        (
            r.min_id,
            r.max_id,
            r.numeric,
            r.canonical(),
            r.prev_id,
            r.count,
        )
    }

    /// The two decoded verdicts part ways exactly where negative IDs make
    /// numeric and canonical order differ; an equal ID fails both.
    #[test]
    fn numeric_and_canonical_ascent_are_judged_apart() {
        let verdict = |ids: &[i64]| {
            let mut r = TypeIdRange::new();
            for &id in ids {
                r.update(id);
            }
            (r.numeric, r.canonical())
        };
        assert_eq!(verdict(&[0, -1, -2, 1]), (false, true));
        assert_eq!(verdict(&[-2, -1]), (true, false));
        assert_eq!(verdict(&[-1, -1]), (false, false));
        assert_eq!(verdict(&[1, 2, 3]), (true, true));
        assert_eq!(verdict(&[3, 2]), (false, false));
    }

    /// The index-only verdict says only what the claims prove: descent from
    /// overlapping ranges or a count no range can hold, ascent only when
    /// every blob claims one element, unknown otherwise.
    #[test]
    fn claimed_ranges_decide_only_what_they_prove() {
        let verdict = |blobs: &[(i64, i64, u64)]| {
            let mut ids = ClaimedIds::new();
            for &(min, max, count) in blobs {
                ids.add_blob(min, max, count);
            }
            ids.finish().expect("elements claimed").strictly_ascending
        };
        assert_eq!(verdict(&[(1, 1, 1), (3, 3, 1)]), Some(true));
        assert_eq!(verdict(&[(-1, 1, 3), (7, 11, 3)]), None);
        assert_eq!(verdict(&[(1, 5, 3), (5, 9, 3)]), Some(false));
        assert_eq!(verdict(&[(7, 7, 2)]), Some(false));
        assert_eq!(verdict(&[(9, 9, 1), (0, 0, 0), (7, 7, 1)]), Some(false));
        // A claim no payload has proves nothing and places no element.
        assert_eq!(verdict(&[(1, 1, 1), (2, 9, 1), (3, 3, 1)]), None);
        assert_eq!(
            verdict(&[(i64::MIN, i64::MIN, 1), (i64::MIN, i64::MIN, 1)]),
            Some(false)
        );
        assert_eq!(verdict(&[(i64::MIN, i64::MAX, 3)]), None);
    }

    /// Kind order is judged over groups: a group's kinds are in order, an
    /// empty group is neutral, and appending blob summaries equals one
    /// serial pass over their groups.
    #[test]
    fn kind_order_follows_groups_and_appends_serially() {
        use crate::ElementKind::{Node, Relation, Way};
        use crate::element_kind::ElementKindSet;
        let set = |kinds: &[crate::ElementKind]| {
            let mut s = ElementKindSet::default();
            for &k in kinds {
                s.add(k);
            }
            s
        };
        let groups: [&[&[crate::ElementKind]]; 5] = [
            &[&[Node], &[Way], &[Relation]],
            &[&[Node, Way], &[], &[Way, Relation]],
            &[&[Way], &[Node]],
            &[&[Node, Relation], &[Way]],
            &[&[], &[Relation], &[Relation]],
        ];
        for seq in groups {
            let mut serial = KindOrder::new();
            for g in seq {
                serial.group(set(g));
            }
            for split in 0..=seq.len() {
                let mut acc = KindOrder::new();
                for part_groups in [&seq[..split], &seq[split..]] {
                    let mut part = KindOrder::new();
                    for g in part_groups {
                        part.group(set(g));
                    }
                    acc.append(&part);
                }
                assert_eq!(
                    acc.is_ordered(),
                    serial.is_ordered(),
                    "{seq:?} split {split}"
                );
            }
        }
        let ordered = |seq: &[&[crate::ElementKind]]| {
            let mut k = KindOrder::new();
            for g in seq {
                k.group(set(g));
            }
            k.is_ordered()
        };
        assert!(ordered(&[&[Node], &[Way], &[Relation]]));
        assert!(ordered(&[&[Node, Way], &[], &[Way, Relation]]));
        assert!(!ordered(&[&[Way], &[Node]]));
        assert!(!ordered(&[&[Node, Relation], &[Way]]));
    }

    /// Appending per-blob ranges in order equals one serial pass over the
    /// same IDs, for every split of each sequence into three blobs (empty
    /// blobs included): repeated IDs across a boundary, a type absent from a
    /// middle blob, and descents inside and between blobs.
    #[test]
    fn appended_ranges_match_one_serial_pass() {
        let seqs: [&[i64]; 6] = [
            &[1, 2, 3, 4, 5],
            &[1, 2, 2, 3],
            &[5, 4, 3],
            &[1, 3, 2, 4],
            &[-3, -1, 0, 7],
            &[7],
        ];
        for ids in seqs {
            let mut serial = TypeIdRange::new();
            for &id in ids {
                serial.update(id);
            }
            for a in 0..=ids.len() {
                for b in a..=ids.len() {
                    let mut acc = TypeIdRange::new();
                    for part_ids in [&ids[..a], &ids[a..b], &ids[b..]] {
                        let mut part = TypeIdRange::new();
                        for &id in part_ids {
                            part.update(id);
                        }
                        acc.append(&part);
                    }
                    assert_eq!(fields(&acc), fields(&serial), "{ids:?} split {a}/{b}");
                }
            }
        }
    }

    const KINDS: [BlobRunKind; 4] = [
        BlobRunKind::Nodes,
        BlobRunKind::Ways,
        BlobRunKind::Relations,
        BlobRunKind::Mixed,
    ];

    /// The whole segment list, built the way the scan built it before the
    /// summary: one entry per run, with its block range.
    fn reference_segments(blobs: &[BlobRunKind]) -> Vec<(BlobRunKind, u64, u64)> {
        let mut segs: Vec<(BlobRunKind, u64, u64)> = Vec::new();
        for (i, &kind) in blobs.iter().enumerate() {
            let block = i as u64 + 1;
            match segs.last_mut() {
                Some(last) if last.0 == kind => last.2 = block,
                _ => segs.push((kind, block, block)),
            }
        }
        segs
    }

    fn reference_standard(segs: &[(BlobRunKind, u64, u64)]) -> bool {
        let mut prev = 0u8;
        for s in segs {
            let rank = match s.0 {
                BlobRunKind::Nodes => 1,
                BlobRunKind::Ways => 2,
                BlobRunKind::Relations => 3,
                BlobRunKind::Mixed => return false,
            };
            if rank <= prev {
                return false;
            }
            prev = rank;
        }
        true
    }

    fn summarise(blobs: &[BlobRunKind]) -> BlobOrder {
        let mut summary = OrderBuilder::default();
        for (i, &kind) in blobs.iter().enumerate() {
            summary.observe(kind, i as u64 + 1);
        }
        summary.finish()
    }

    fn assert_matches_reference(blobs: &[BlobRunKind]) {
        let segs = reference_segments(blobs);
        let summary = summarise(blobs);
        assert_eq!(summary.run_count, segs.len() as u64, "{blobs:?}");
        assert_eq!(
            summary.is_standard(),
            reference_standard(&segs),
            "{blobs:?}"
        );
        let keep = segs.len().min(BlobOrder::MAX_RUNS_LISTED);
        let head: Vec<(BlobRunKind, u64, u64)> = summary
            .first_runs
            .iter()
            .map(|s| (s.kind, s.first_blob, s.last_blob))
            .collect();
        assert_eq!(head, segs[..keep], "{blobs:?}");
    }

    /// Every blob sequence of up to six blobs over all four kinds agrees
    /// with the full-list reference on count, verdict and ranges.
    #[test]
    fn short_sequences_match_the_full_list() {
        for len in 0..=6u32 {
            for code in 0..4usize.pow(len) {
                let mut c = code;
                let blobs: Vec<BlobRunKind> = (0..len)
                    .map(|_| {
                        let k = KINDS[c % 4];
                        c /= 4;
                        k
                    })
                    .collect();
                assert_matches_reference(&blobs);
            }
        }
    }

    /// Head boundaries: exactly N segments, N + 1, a long last retained
    /// run, and a long run past the head.
    #[test]
    fn head_boundaries_match_the_full_list() {
        let n = BlobOrder::MAX_RUNS_LISTED;
        let alternating = |segments: usize, last_run: usize| -> Vec<BlobRunKind> {
            let mut blobs = Vec::new();
            for i in 0..segments {
                let kind = if i % 2 == 0 {
                    BlobRunKind::Nodes
                } else {
                    BlobRunKind::Ways
                };
                let run = if i + 1 == segments { last_run } else { 1 };
                blobs.extend(std::iter::repeat_n(kind, run));
            }
            blobs
        };
        assert_matches_reference(&alternating(n, 1));
        assert_matches_reference(&alternating(n, 1000));
        assert_matches_reference(&alternating(n + 1, 1));
        assert_matches_reference(&alternating(n + 1, 1000));
        assert_matches_reference(&alternating(3 * n, 7));

        // The head's last segment keeps growing while it is the current run.
        let summary = summarise(&alternating(n, 1000));
        let last = summary.first_runs.last().expect("head");
        assert_eq!(last.last_blob - last.first_blob, 999);
    }

    /// A blob without elements is not observed, so it neither ends a run nor hides
    /// a step back.
    #[test]
    fn numbers_can_skip_within_a_run() {
        let mut order = OrderBuilder::default();
        for (kind, number) in [(BlobRunKind::Ways, 1), (BlobRunKind::Ways, 3)] {
            order.observe(kind, number);
        }
        let run = order.order.first_runs[0];
        assert_eq!((run.first_blob, run.last_blob), (1, 3));
        order.observe(BlobRunKind::Nodes, 5);
        let order = order.finish();
        assert_eq!(order.run_count, 2);
        assert!(!order.is_standard());
    }

    /// A Mixed blob, including a first one, makes the order non-standard;
    /// a header-only file is standard.
    #[test]
    fn mixed_is_never_standard() {
        assert!(!summarise(&[BlobRunKind::Mixed]).is_standard());
        assert!(!summarise(&[BlobRunKind::Nodes, BlobRunKind::Mixed]).is_standard());
        assert!(summarise(&[]).is_standard());
        assert!(
            summarise(&[
                BlobRunKind::Nodes,
                BlobRunKind::Ways,
                BlobRunKind::Relations
            ])
            .is_standard()
        );
    }
}
