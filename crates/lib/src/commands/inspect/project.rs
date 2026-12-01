//! The inspect scan of one data blob: its statistics gathered as the block
//! validator (`read::block::validate_block`) passes each piece, with no
//! `PrimitiveBlock` built, no offset tables appended to the payload and no
//! per-element `Element` values.
//!
//! The projection shares block construction's validator, so a blob is
//! refused here exactly when building its block would refuse it. Each
//! statistic is a function of one validated column or
//! one validated element, decoded with the readers' own decoders and
//! arithmetic (wrapping delta sums, `offset + granularity * raw` wrapping,
//! the packed iterators' narrowing), so it is the value the element walk
//! gives. Extended reports and their get keys do one additional check: each
//! reconstructed timestamp is scaled by `date_granularity` exactly
//! (`read::claims::scale_milli_timestamp`), and a scaling that overflows
//! refuses the blob after its validation succeeds, as every other output
//! that judges a claimed timestamp refuses it. A wrapped product would
//! drop the timestamp from the coverage (a wrap to 0) or put an arbitrary
//! date into the range. Element order matters only to
//! the ID ranges, and the validator hands a group's plain nodes over before
//! its dense message, so each group keeps the two apart and joins them dense
//! first, as the element iterator yields them.

use crate::read::block::{BlockScan, GroupProjection};
use crate::read::claims::scale_milli_timestamp;
use crate::read::pipeline::Decoder;
use crate::read::wire::{
    BlockFields, PackedInt32Iter, PackedSint32Iter, PackedSint64Iter, PackedUint32Iter,
    WireDenseInfo, WireDenseNodes, WireInfo, WireNode, WireRelation, WireWay,
};
use crate::{ElementKind, Result};

use super::keys::InspectGetNeed;
use super::keys::InspectGetNeed::{
    Bounds, Changesets, Extended, Header, NegativeIds, OrderedIds, Scan, TimestampCoverage,
    Timestamps, Uids, Users, Versions,
};
use super::types::{BlockKind, ScanState, TypeIdRange, UserNames, classify_block, count_metadata};

/// Validate one data blob and collect the statistics named by the flags.
pub(super) fn scan_blob(
    decode: Decoder<'_>,
    show_id_ranges: bool,
    show_locations: bool,
    need: InspectGetNeed,
) -> Result<(ScanState, BlockKind, u64, usize)> {
    let (projection, scan, raw_size) = decode.project(|fields, st| {
        InspectProjection::new(*fields, st, show_id_ranges, show_locations, need)
    })?;
    let (state, kind, elements) = projection.finish(scan)?;
    Ok((state, kind, elements, raw_size))
}

struct InspectProjection {
    state: ScanState,
    need: InspectGetNeed,
    fields: BlockFields,
    st_len: usize,
    /// Built only when the requested statistic counts user names.
    users: Option<UserNames>,
    /// The current group's dense and plain node IDs, joined dense first.
    dense_ids: TypeIdRange,
    plain_ids: TypeIdRange,
    /// The first census timestamp whose millisecond scaling overflowed;
    /// the projection hooks cannot fail, so the scan returns it after
    /// validation.
    timestamp_error: Option<crate::Error>,
}

impl InspectProjection {
    fn new(
        fields: BlockFields,
        st: &[(u32, u32)],
        show_id_ranges: bool,
        show_locations: bool,
        need: InspectGetNeed,
    ) -> Self {
        let users = matches!(need, Extended | Users)
            .then(|| UserNames::from_lengths(st.iter().map(|&(_, len)| len as usize)));
        Self {
            state: ScanState::for_need(show_id_ranges, show_locations, need),
            need,
            fields,
            st_len: st.len(),
            users,
            dense_ids: TypeIdRange::new(),
            plain_ids: TypeIdRange::new(),
            timestamp_error: None,
        }
    }

    fn finish(self, scan: BlockScan) -> Result<(ScanState, BlockKind, u64)> {
        // Construction's refusals come first; the census's own refusal after.
        if let Some(e) = self.timestamp_error {
            return Err(e);
        }
        let kind = classify_block(
            scan.kinds.has(ElementKind::Node),
            scan.kinds.has(ElementKind::Way),
            scan.kinds.has(ElementKind::Relation),
        );
        Ok((self.state, kind, scan.element_count))
    }

    /// Whether a tag pair's two string indices both fall inside the table:
    /// what makes `tags().next()` yield. Bounds only, the table's UTF-8 is
    /// checked later.
    fn resolves(&self, key: u64, val: u64) -> bool {
        usize::try_from(key).is_ok_and(|k| k < self.st_len)
            && usize::try_from(val).is_ok_and(|v| v < self.st_len)
    }

    /// A plain element's tags: does its first pair resolve?
    fn first_tag_resolves(&self, keys: &[u8], vals: &[u8]) -> bool {
        match (
            PackedUint32Iter::new(keys).next(),
            PackedUint32Iter::new(vals).next(),
        ) {
            (Some(k), Some(v)) => self.resolves(u64::from(k), u64::from(v)),
            _ => false,
        }
    }

    fn nano(&self, offset: i64, raw: i64) -> i64 {
        offset.wrapping_add(i64::from(self.fields.granularity).wrapping_mul(raw))
    }

    /// One plain element's metadata census, as `Info` reads it.
    fn census_info(&mut self, info: Option<&WireInfo>) {
        let Some(ext) = self.state.extended.as_mut() else {
            return;
        };
        ext.metadata.total += u64::from(self.need.collects_metadata());
        let Some(i) = info else {
            return;
        };
        let date_granularity = i64::from(self.fields.date_granularity);
        let millis = match i
            .timestamp
            .map(|ts| scale_milli_timestamp(ts, date_granularity))
        {
            None => 0,
            Some(Ok(ms)) => ms,
            Some(Err(e)) => {
                self.timestamp_error.get_or_insert(e);
                0
            }
        };
        let named_user = || {
            self.users
                .as_ref()
                .is_some_and(|users| i.user_sid.is_some_and(|sid| users.names(sid)))
        };
        match self.need {
            Extended => count_metadata(
                ext,
                i.version.unwrap_or(0),
                millis,
                i.changeset.unwrap_or(0),
                i.uid.unwrap_or(0),
                named_user(),
            ),
            Timestamps => ext.record_timestamp(millis),
            TimestampCoverage => ext.metadata.has_timestamp += u64::from(millis != 0),
            Versions => ext.metadata.has_version += u64::from(i.version.unwrap_or(0) >= 1),
            Changesets => ext.metadata.has_changeset += u64::from(i.changeset.unwrap_or(0) > 0),
            Uids => ext.metadata.has_uid += u64::from(i.uid.unwrap_or(0) > 0),
            Users => ext.metadata.has_user += u64::from(named_user()),
            _ => {}
        }
    }

    /// The dense nodes' tagged count: a node is tagged when the first pair
    /// of its `keys_vals` run resolves. The array is validated: complete
    /// pairs, one run per node, a final run possibly unterminated.
    fn tagged_dense(&self, keys_vals: &[u8]) -> u64 {
        let mut cursor = crate::read::wire::Cursor::new(keys_vals);
        let mut tagged = 0u64;
        while !cursor.is_empty() {
            let Ok(key) = cursor.read_varint() else { break };
            if key == 0 {
                continue;
            }
            let Ok(val) = cursor.read_varint() else { break };
            tagged += u64::from(self.resolves(key, val));
            // Skip the rest of this run, through its terminator.
            while !cursor.is_empty() {
                let Ok(k) = cursor.read_varint() else { break };
                if k == 0 {
                    break;
                }
                if cursor.read_varint().is_err() {
                    break;
                }
            }
        }
        tagged
    }

    fn dense_census(&mut self, info: &WireDenseInfo<'_>, ids: usize) {
        self.dense_timestamp_claims(info, ids);
        let Some(ext) = self.state.extended.as_mut() else {
            return;
        };
        let m = &mut ext.metadata;
        if matches!(self.need, Extended | Versions) {
            m.has_version += PackedInt32Iter::new(info.version_data)
                .take(ids)
                .filter(|&v| v >= 1)
                .count() as u64;
        }
        if matches!(self.need, Extended | Changesets) {
            let mut changeset: i64 = 0;
            for delta in PackedSint64Iter::new(info.changeset_data).take(ids) {
                changeset = changeset.wrapping_add(delta);
                m.has_changeset += u64::from(changeset > 0);
            }
        }
        if matches!(self.need, Extended | Uids) {
            let mut uid: i32 = 0;
            for delta in PackedSint32Iter::new(info.uid_data).take(ids) {
                uid = uid.wrapping_add(delta);
                m.has_uid += u64::from(uid > 0);
            }
        }
        if let Some(users) = &self.users {
            let mut sid: i32 = 0;
            for delta in PackedSint32Iter::new(info.user_sid_data).take(ids) {
                sid = sid.wrapping_add(delta);
                m.has_user += u64::from(users.names(sid));
            }
        }
    }

    fn dense_timestamp_claims(&mut self, info: &WireDenseInfo<'_>, ids: usize) {
        let Some(ext) = self.state.extended.as_mut() else {
            return;
        };
        let date_granularity = i64::from(self.fields.date_granularity);
        let mut timestamp: i64 = 0;
        // The delta sum wraps, as every reader reconstructs it (the writer
        // encodes with `wrapping_sub`); only the scaling of each
        // reconstructed value is checked.
        for delta in PackedSint64Iter::new(info.timestamp_data).take(ids) {
            timestamp = timestamp.wrapping_add(delta);
            let Some(millis) = timestamp.checked_mul(date_granularity) else {
                if self.timestamp_error.is_none() {
                    self.timestamp_error = scale_milli_timestamp(timestamp, date_granularity).err();
                }
                continue;
            };
            match self.need {
                Extended | Timestamps => ext.record_timestamp(millis),
                TimestampCoverage => ext.metadata.has_timestamp += u64::from(millis != 0),
                _ => {}
            }
        }
    }

    fn dense_bounds(&mut self, dense: &WireDenseNodes<'_>, ids: usize) {
        // Each coordinate is scaled before its extremum: raw extrema do not
        // survive wrapping or a negative granularity.
        let (lat_offset, lon_offset) = (self.fields.lat_offset, self.fields.lon_offset);
        let mut lat_range = (i64::MAX, i64::MIN);
        let mut raw: i64 = 0;
        for delta in PackedSint64Iter::new(dense.lat_data).take(ids) {
            raw = raw.wrapping_add(delta);
            let nano = self.nano(lat_offset, raw);
            lat_range = (lat_range.0.min(nano), lat_range.1.max(nano));
        }
        let mut lon_range = (i64::MAX, i64::MIN);
        raw = 0;
        for delta in PackedSint64Iter::new(dense.lon_data).take(ids) {
            raw = raw.wrapping_add(delta);
            let nano = self.nano(lon_offset, raw);
            lon_range = (lon_range.0.min(nano), lon_range.1.max(nano));
        }
        if ids > 0
            && let Some(ext) = self.state.extended.as_mut()
        {
            let bb = &mut ext.data_bbox;
            bb.min_lat = bb.min_lat.min(lat_range.0);
            bb.max_lat = bb.max_lat.max(lat_range.1);
            bb.min_lon = bb.min_lon.min(lon_range.0);
            bb.max_lon = bb.max_lon.max(lon_range.1);
        }
    }

    fn observe_negative_id(&mut self, id: i64) {
        if self.need == NegativeIds
            && let Some(ext) = self.state.extended.as_mut()
        {
            ext.has_negative_ids |= id < 0;
        }
    }

    fn dense_negative_ids(&mut self, id_data: &[u8], ids: usize) {
        if self.need == NegativeIds
            && let Some(ext) = self.state.extended.as_mut()
            && !ext.has_negative_ids
        {
            let mut id: i64 = 0;
            ext.has_negative_ids = PackedSint64Iter::new(id_data).take(ids).any(|delta| {
                id = id.wrapping_add(delta);
                id < 0
            });
        }
    }
}

impl GroupProjection for InspectProjection {
    fn group_begin(&mut self) {
        self.dense_ids = TypeIdRange::new();
        self.plain_ids = TypeIdRange::new();
    }

    fn node(&mut self, node: &WireNode<'_>, info: Option<&WireInfo>) {
        self.state.node_count += 1;
        self.observe_negative_id(node.id);
        if matches!(self.need, Header | Scan | Extended)
            && self.first_tag_resolves(node.keys_data, node.vals_data)
        {
            self.state.tagged_node_count += 1;
        }
        if self.state.node_ids.is_some() {
            self.plain_ids.update(node.id);
        }
        if matches!(self.need, Extended | Bounds) {
            let lat = self.nano(self.fields.lat_offset, node.lat);
            let lon = self.nano(self.fields.lon_offset, node.lon);
            if let Some(ext) = self.state.extended.as_mut() {
                ext.data_bbox.update(lat, lon);
            }
        }
        self.census_info(info);
    }

    fn way(&mut self, way: &WireWay<'_>, info: Option<&WireInfo>, _: usize) {
        self.state.way_count += 1;
        self.observe_negative_id(way.id);
        if let Some(ids) = self.state.way_ids.as_mut() {
            ids.update(way.id);
        }
        if let Some(stats) = self.state.loc_stats.as_mut() {
            // `node_locations()` zips the lat and lon arrays, which
            // validation made equal (or both empty).
            #[allow(clippy::cast_possible_truncation)]
            let count = PackedSint64Iter::new(way.lat_data).count() as u32;
            if count > 0 {
                stats.with_locations += 1;
                *stats.coord_counts.entry(count).or_default() += 1;
            } else {
                stats.without_locations += 1;
            }
        }
        self.census_info(info);
    }

    fn relation(&mut self, relation: &WireRelation<'_>, info: Option<&WireInfo>) {
        self.state.relation_count += 1;
        self.observe_negative_id(relation.id);
        if let Some(ids) = self.state.relation_ids.as_mut() {
            ids.update(relation.id);
        }
        self.census_info(info);
    }

    fn dense(&mut self, dense: &WireDenseNodes<'_>, ids: usize, info: Option<&WireDenseInfo<'_>>) {
        self.state.node_count += ids as u64;
        self.dense_negative_ids(dense.id_data, ids);
        if matches!(self.need, Header | Scan | Extended) {
            self.state.tagged_node_count += self.tagged_dense(dense.keys_vals_data);
        }
        if self.state.node_ids.is_some() {
            let mut id: i64 = 0;
            for delta in PackedSint64Iter::new(dense.id_data).take(ids) {
                id = id.wrapping_add(delta);
                self.dense_ids.update(id);
            }
        }
        if matches!(self.need, Extended | Bounds) {
            self.dense_bounds(dense, ids);
        }
        if self.need.collects_metadata()
            && let Some(ext) = self.state.extended.as_mut()
        {
            ext.metadata.total += ids as u64;
        }
        if self.need.validates_timestamps()
            && let Some(info) = info
        {
            self.dense_census(info, ids);
        }
    }

    fn group_end(&mut self, kinds: crate::element_kind::ElementKindSet) {
        if matches!(self.need, Header | Scan | Extended | OrderedIds) {
            self.state.kind_order.group(kinds);
        }
        if let Some(ids) = self.state.node_ids.as_mut() {
            ids.append(&self.dense_ids);
            ids.append(&self.plain_ids);
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::type_complexity
)]
mod tests {
    use crate::block_builder::{BlockBuilder, MemberData, Metadata};
    use crate::commands::inspect::scan::scan_block;
    use crate::commands::inspect::types::{BlockKind, ScanState, TypeIdRange};
    use crate::{MemberId, PrimitiveBlock};

    fn scan_block_buffer(
        buffer: crate::read::block::BlockBuffer<'_>,
        ids: bool,
        locs: bool,
        need: super::InspectGetNeed,
    ) -> crate::Result<(ScanState, BlockKind, u64)> {
        let (projection, accepted) = buffer
            .project(|fields, st| super::InspectProjection::new(*fields, st, ids, locs, need))?;
        projection.finish(*accepted.scan())
    }

    /// The projection scan of `bytes` as the decode workers run it, on a
    /// claimless buffer.
    fn scan_block_bytes(
        bytes: &[u8],
        st: &mut Vec<(u32, u32)>,
        gr: &mut Vec<(u32, u32)>,
        ids: bool,
        locs: bool,
        ext: bool,
    ) -> crate::Result<((ScanState, BlockKind, u64), ())> {
        let buffer = crate::read::block::BlockBuffer::new(bytes.to_vec(), None, st, gr, None);
        let need = if ext { super::Extended } else { super::Scan };
        scan_block_buffer(buffer, ids, locs, need).map(|scan| (scan, ()))
    }

    fn range(r: Option<&TypeIdRange>) -> String {
        r.map_or_else(String::new, |r| {
            format!(
                "{} {} {:?} {} {} {} {:?}",
                r.min_id,
                r.max_id,
                r.monotonic(),
                r.canonical(),
                r.count,
                r.has_data(),
                r.bounds()
            )
        })
    }

    /// Every statistic a scan produces, as one comparable string.
    fn fingerprint(state: &ScanState, kind: BlockKind, elements: u64) -> String {
        let mut s = format!(
            "{kind:?} {elements} n{} t{} w{} r{} ids[{}|{}|{}]",
            state.node_count,
            state.tagged_node_count,
            state.way_count,
            state.relation_count,
            range(state.node_ids.as_ref()),
            range(state.way_ids.as_ref()),
            range(state.relation_ids.as_ref()),
        );
        if let Some(l) = &state.loc_stats {
            s += &format!(
                " loc {} {} {:?}",
                l.with_locations, l.without_locations, l.coord_counts
            );
        }
        if let Some(e) = &state.extended {
            let m = &e.metadata;
            let b = &e.data_bbox;
            s += &format!(
                " ext ts {} {} bbox {} {} {} {} meta {} {} {} {} {} {}",
                e.min_timestamp,
                e.max_timestamp,
                b.min_lat,
                b.max_lat,
                b.min_lon,
                b.max_lon,
                m.total,
                m.has_version,
                m.has_timestamp,
                m.has_changeset,
                m.has_uid,
                m.has_user
            );
        }
        s
    }

    /// The projection scan's answer for `bytes` against building the block
    /// and walking its elements (whose census refuses an overflowing
    /// timestamp scaling, under `--extended` only): the same refusal
    /// message, or the same statistics in every mode.
    fn assert_same(bytes: &[u8], what: &str) {
        let block = PrimitiveBlock::from_vec(bytes.to_vec());
        for (ids, locs, ext) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let (mut st, mut gr) = (Vec::new(), Vec::new());
            let scanned = scan_block_bytes(bytes, &mut st, &mut gr, ids, locs, ext);
            let mut expected = ScanState::new(ids, locs, ext);
            // Construction's refusal, else the walk's census refusal.
            let oracle: Result<(BlockKind, u64), String> = match &block {
                Ok(b) => match scan_block(b, &mut expected) {
                    Ok(walked) => Ok(walked),
                    Err(e) => Err(e.to_string()),
                },
                Err(e) => Err(e.to_string()),
            };
            match (oracle, scanned) {
                (Err(a), Err(b)) => assert_eq!(a, b.to_string(), "{what}"),
                (Ok((ekind, eelements)), Ok(((state, kind, elements), _))) => {
                    assert_eq!(
                        fingerprint(&state, kind, elements),
                        fingerprint(&expected, ekind, eelements),
                        "{what}, modes {ids} {locs} {ext}"
                    );
                }
                (Ok(_), Err(e)) => panic!("{what}: the scan refused a valid block: {e}"),
                (Err(e), Ok(_)) => {
                    panic!("{what}: the scan accepted a block construction refuses: {e}")
                }
            }
        }
    }

    fn meta(i: i64) -> Metadata<'static> {
        const USERS: [&str; 3] = ["", "alice", "bob"];
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Metadata {
            version: (i % 4) as i32 - 1,
            timestamp: (i * 37) % 5,
            changeset: (i % 3) - 1,
            uid: (i % 5) as i32 - 2,
            user: USERS[i.rem_euclid(3) as usize],
            visible: true,
        }
    }

    fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
        let encode = |build: &dyn Fn(&mut BlockBuilder)| {
            let mut b = BlockBuilder::new();
            build(&mut b);
            b.take().expect("encode").expect("bytes").to_vec()
        };
        vec![
            (
                "dense, metadata and tags, ids out of order",
                encode(&|b| {
                    for i in [5_i64, 3, 9, 9, 12, -4, 20] {
                        let tags: &[(&str, &str)] = if i % 2 == 0 { &[("k", "v")] } else { &[] };
                        b.add_node(
                            i,
                            (i * 1_000) as i32,
                            (-i * 777) as i32,
                            tags.iter().copied(),
                            Some(&meta(i)),
                        );
                    }
                }),
            ),
            (
                "dense without metadata",
                encode(&|b| {
                    for i in 1..40 {
                        b.add_node(i, (i * 13) as i32, (i * 17) as i32, [("a", "b")], None);
                    }
                }),
            ),
            (
                "ways with locations and metadata",
                encode(&|b| {
                    for i in 1..12_i64 {
                        if i % 3 == 0 {
                            b.add_way(i * 10, [("highway", "x")], &[1, 2, i], Some(&meta(i)));
                        } else {
                            #[allow(clippy::cast_possible_truncation)]
                            let at = (i * 100) as i32;
                            b.add_way_with_locations(
                                i * 10,
                                [("highway", "x")],
                                &[1, 2, i],
                                &[(at, -at), (at + 1, 3), (-at, at)],
                                Some(&meta(i)),
                            );
                        }
                    }
                }),
            ),
            (
                "relations",
                encode(&|b| {
                    for i in 1..8_i64 {
                        let members = [MemberData {
                            id: MemberId::Way(i),
                            role: "outer",
                        }];
                        b.add_relation(i, [("type", "multipolygon")], &members, Some(&meta(i)));
                    }
                }),
            ),
        ]
    }

    // Hand-encoded protobuf, for the shapes `BlockBuilder` never writes:
    // plain nodes, a group holding plain and dense nodes, several groups.
    use crate::read::wire_fixtures::{Group, dense, plain_node};

    /// A block of `strings` and `groups`, each group's plain nodes and
    /// dense message.
    fn block(strings: &[&str], groups: &[(Vec<Vec<u8>>, Option<Vec<u8>>)]) -> Vec<u8> {
        let groups: Vec<Group> = groups
            .iter()
            .map(|(nodes, dense)| Group {
                nodes: nodes.clone(),
                dense: dense.clone(),
                ..Group::default()
            })
            .collect();
        crate::read::wire_fixtures::block(strings, &groups)
    }

    fn wire_fixtures() -> Vec<(&'static str, Vec<u8>)> {
        let strings = ["", "k", "v", "alice", ""];
        vec![
            (
                // Validation order (plain, then dense) and element order
                // (dense first) differ: the IDs make that visible.
                "plain and dense nodes in one group",
                block(
                    &strings,
                    &[(
                        vec![
                            plain_node(5, 100, -100, &[(1, 2)], Some([2, 7, 9, 3, 3])),
                            plain_node(2, -50, 70, &[], None),
                        ],
                        Some(dense(&[(10, 1, 1), (3, 2, -2)], &[1, 2, 0, 0])),
                    )],
                ),
            ),
            (
                "several groups, boundaries across them",
                block(
                    &strings,
                    &[
                        (
                            vec![plain_node(7, 0, 0, &[(4, 2)], Some([1, 0, 0, 0, 4]))],
                            None,
                        ),
                        (vec![], Some(dense(&[(7, 5, 5), (8, 6, 6)], &[]))),
                        (
                            vec![plain_node(1, 9, 9, &[(1, 4)], None)],
                            Some(dense(&[], &[])),
                        ),
                        (vec![], None),
                    ],
                ),
            ),
            (
                // A node with several pairs counts once; an empty run is
                // untagged; an unterminated final run still counts.
                "dense tag runs",
                block(
                    &strings,
                    &[(
                        vec![],
                        Some(dense(
                            &[(1, 0, 0), (2, 0, 0), (3, 0, 0)],
                            &[4, 2, 1, 2, 0, 0, 1, 2],
                        )),
                    )],
                ),
            ),
        ]
    }

    /// Valid blocks: identical statistics in every mode.
    #[test]
    fn statistics_match_the_element_walk() {
        for (what, bytes) in fixtures().into_iter().chain(wire_fixtures()) {
            assert!(
                PrimitiveBlock::from_vec(bytes.clone()).is_ok(),
                "{what}: fixture must be valid"
            );
            assert_same(&bytes, what);
        }
    }

    /// A block holding a node group then a way group is a mixed block, yet
    /// its element stream is in kind order; the groups the other way round
    /// are not. The block is one encoded block followed by the other's
    /// `primitivegroup` records only (neither carries tags or metadata, so
    /// the first's string table serves both).
    #[test]
    fn kind_order_reads_groups_not_the_block_layout() {
        fn varint(bytes: &[u8], at: &mut usize) -> u64 {
            let mut value = 0u64;
            for shift in (0..64).step_by(7) {
                let b = bytes[*at];
                *at += 1;
                value |= u64::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    break;
                }
            }
            value
        }
        // The top-level field 2 (`primitivegroup`) records of a block.
        let groups_of = |block: &[u8]| {
            let mut out = Vec::new();
            let mut at = 0;
            while at < block.len() {
                let start = at;
                let tag = varint(block, &mut at);
                match tag & 7 {
                    0 => {
                        varint(block, &mut at);
                    }
                    2 => {
                        let len = varint(block, &mut at) as usize;
                        at += len;
                    }
                    other => panic!("unexpected wire type {other}"),
                }
                if tag >> 3 == 2 {
                    out.extend_from_slice(&block[start..at]);
                }
            }
            out
        };
        let encode = |build: &dyn Fn(&mut BlockBuilder)| {
            let mut b = BlockBuilder::new();
            build(&mut b);
            b.take().expect("encode").expect("bytes").to_vec()
        };
        let nodes = encode(&|b| {
            b.add_node(1, 10, 20, [], None);
            b.add_node(2, 11, 21, [], None);
        });
        let ways = encode(&|b| b.add_way(1, [], &[1, 2], None));
        for (first, second, ordered) in [(&nodes, &ways, true), (&ways, &nodes, false)] {
            let bytes = [first.as_slice(), groups_of(second).as_slice()].concat();
            let (mut st, mut gr) = (Vec::new(), Vec::new());
            let ((state, kind, elements), ()) =
                scan_block_bytes(&bytes, &mut st, &mut gr, false, false, true).unwrap();
            assert_eq!((kind, elements), (BlockKind::Mixed, 3));
            assert_eq!(state.kind_order.is_ordered(), ordered);
        }
    }

    fn project_need(bytes: &[u8], need: super::InspectGetNeed) -> crate::Result<ScanState> {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let buffer =
            crate::read::block::BlockBuffer::new(bytes.to_vec(), None, &mut st, &mut gr, None);
        scan_block_buffer(buffer, false, false, need).map(|(state, _, _)| state)
    }

    #[test]
    fn timestamp_projection_skips_other_collectors() {
        for (label, bytes) in fixtures().into_iter().chain(wire_fixtures()) {
            let expected = project_need(&bytes, super::Extended)
                .unwrap()
                .extended
                .unwrap();
            let timestamps = project_need(&bytes, super::Timestamps).unwrap();
            assert!(timestamps.node_ids.is_none(), "{label}");
            assert_eq!(timestamps.tagged_node_count, 0, "{label}");
            let actual = timestamps.extended.unwrap();
            assert!(!actual.data_bbox.has_data(), "{label}");
            assert_eq!(actual.min_timestamp, expected.min_timestamp, "{label}");
            assert_eq!(actual.max_timestamp, expected.max_timestamp, "{label}");
            assert_eq!(
                actual.has_timestamps(),
                expected.has_timestamps(),
                "{label}"
            );
            assert_eq!(actual.metadata.has_version, 0, "{label}");
            assert_eq!(actual.metadata.has_user, 0, "{label}");
        }
    }

    /// The extended census scan of `bytes`: its refusal message, or its
    /// timestamp coverage and range.
    fn census(bytes: &[u8]) -> Result<(u64, i64, i64), String> {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        match scan_block_bytes(bytes, &mut st, &mut gr, false, false, true) {
            Ok(((state, _, _), ())) => {
                let e = state.extended.unwrap();
                Ok((e.metadata.has_timestamp, e.min_timestamp, e.max_timestamp))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// A timestamp whose millisecond scaling overflows refuses the census,
    /// plain or dense, including a versionless dense slot whose wrapped
    /// product is exactly 0 (raw 2^61 at granularity 1000), which the
    /// wrapping census silently left out of the coverage. Without
    /// `--extended` nothing reads the timestamp and the blob is accepted.
    #[test]
    fn overflowing_timestamp_scaling_refuses_the_census() {
        let plain = block(
            &["", "alice"],
            &[(
                vec![plain_node(
                    1,
                    0,
                    0,
                    &[],
                    Some([1, i64::MAX / 1000 + 1, 1, 1, 1]),
                )],
                None,
            )],
        );
        let mut builder = BlockBuilder::new();
        for (id, version, timestamp) in [(1_i64, 0, 1_i64 << 61), (2, 1, 5)] {
            let meta = Metadata {
                version,
                timestamp,
                changeset: 1,
                uid: 1,
                user: "alice",
                visible: true,
            };
            builder.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), Some(&meta));
        }
        let dense = builder.take().unwrap().unwrap().to_vec();
        for (what, bytes) in [("plain", plain), ("dense versionless wrap to 0", dense)] {
            let refusal = census(&bytes).expect_err(what);
            for need in [super::Timestamps, super::Bounds, super::Versions] {
                match project_need(&bytes, need) {
                    Err(e) => assert_eq!(e.to_string(), refusal, "{what} {need:?}"),
                    Ok(_) => panic!("{what} {need:?} accepted an overflowing timestamp"),
                }
            }
            assert!(
                refusal.contains("overflows i64 milliseconds"),
                "{what}: {refusal}"
            );
            let (mut st, mut gr) = (Vec::new(), Vec::new());
            assert!(scan_block_bytes(&bytes, &mut st, &mut gr, true, true, false).is_ok());
            assert_same(&bytes, what);
        }
    }

    /// The largest representable product is a timestamp like any other:
    /// raw `i64::MAX` at `date_granularity` 1 is counted and is the range.
    #[test]
    fn largest_exact_timestamp_is_counted() {
        let mut bytes = block(
            &["", "alice"],
            &[(
                vec![plain_node(1, 0, 0, &[], Some([1, i64::MAX, 1, 1, 1]))],
                None,
            )],
        );
        crate::read::wire_fixtures::field_varint(&mut bytes, 18, 1);
        assert_eq!(census(&bytes), Ok((1, i64::MAX, i64::MAX)));
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let ((state, _, _), ()) =
            scan_block_bytes(&bytes, &mut st, &mut gr, false, false, true).unwrap();
        assert!(
            state.extended.unwrap().has_timestamps(),
            "the report keeps the range"
        );
        assert_same(&bytes, "i64::MAX at granularity 1");
    }

    /// Successive blobs joined by `ScanState::append` give one serial
    /// scan's ID ranges, the projection's boundaries included.
    #[test]
    fn appended_blob_states_keep_their_boundaries() {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let mut joined = ScanState::new(true, false, false);
        let mut serial = ScanState::new(true, false, false);
        for (_, bytes) in wire_fixtures() {
            let ((part, _, _), _) =
                scan_block_bytes(&bytes, &mut st, &mut gr, true, false, false).unwrap();
            joined.append(part);
            scan_block(&PrimitiveBlock::from_vec(bytes).unwrap(), &mut serial).unwrap();
        }
        assert_eq!(
            fingerprint(&joined, BlockKind::Nodes, 0),
            fingerprint(&serial, BlockKind::Nodes, 0)
        );
    }

    /// Every single-byte change and every truncation of each fixture: the
    /// scan refuses exactly what construction refuses, with the same
    /// message, and agrees on everything it accepts.
    #[test]
    fn refusals_and_statistics_match_under_mutation() {
        for (what, bytes) in fixtures().into_iter().chain(wire_fixtures()) {
            for len in 0..bytes.len() {
                assert_same(&bytes[..len], &format!("{what}, truncated to {len}"));
            }
            for pos in 0..bytes.len() {
                for value in [0x00_u8, 0x01, 0x7f, 0x80, 0xff, bytes[pos] ^ 0x08] {
                    let mut mutated = bytes.clone();
                    mutated[pos] = value;
                    assert_same(&mutated, &format!("{what}, byte {pos} = {value:#x}"));
                }
            }
        }
    }
}
