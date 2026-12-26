//! The inspect scan of one data blob: its statistics gathered as the block
//! validator (`read::block::validate_block`) passes each piece, with no
//! `PrimitiveBlock` built, no offset tables appended to the payload and no
//! per-element `Element` values.
//!
//! The projection shares block construction's validator, so a blob is
//! refused here exactly when building its block would refuse it. Each
//! statistic is a function of one validated column or
//! one validated element, decoded with the readers' own decoders and
//! arithmetic (wrapping delta sums, the packed iterators' narrowing), so it is
//! the value the element walk gives. Two statistics can refuse a blob that
//! validation accepts, after it has:
//!
//! - Where metadata is read, each reconstructed timestamp is scaled by
//!   `date_granularity` exactly (`read::claims::scale_milli_timestamp`), and one
//!   whose scaling overflows refuses, as every other output that judges a claimed
//!   timestamp refuses it. A wrapped product would drop the timestamp from the
//!   coverage (a wrap to 0) or put an arbitrary date into the range.
//! - Where the box around the nodes is asked for, a coordinate that does not fit
//!   refuses, as the checked accessors refuse it. The lowest and highest raw value
//!   of each axis decide that for the whole blob (`read::dense_coords`), and give
//!   the box, so no node is scaled or tested on its own.
//!
//! Element order matters only to
//! the ID ranges, and the validator hands a group's plain nodes over before
//! its dense message, so each group keeps the two apart and joins them dense
//! first, as the element iterator yields them.

use super::summary::NodeBounds;
use super::types::{Collect, ScanState, TypeIdRange, UserNames};
use crate::Result;
use crate::element_kind::ElementKindSet;
use crate::read::block::GroupProjection;
use crate::read::claims::scale_milli_timestamp;
use crate::read::dense_coords::RawSpan;
use crate::read::pipeline::Decoder;
use crate::read::wire::{
    BlockFields, PackedInt32Iter, PackedSint32Iter, PackedSint64Iter, PackedUint32Iter,
    WireDenseInfo, WireDenseNodes, WireInfo, WireNode, WireRelation, WireWay,
};

/// Validate one data blob and collect what the plan says. Returns the state, the
/// kinds of the blob's elements, their number, and the blob's decompressed size.
pub(super) fn scan_blob(
    decode: Decoder<'_>,
    collect: Collect,
) -> Result<(ScanState, ElementKindSet, u64, usize)> {
    let (projection, scan, raw_size) =
        decode.project(|fields, st| InspectProjection::new(*fields, st, collect))?;
    let state = projection.finish()?;
    Ok((state, scan.kinds, scan.element_count, raw_size))
}

struct InspectProjection {
    state: ScanState,
    collect: Collect,
    fields: BlockFields,
    st_len: usize,
    /// Built only when user names are counted.
    users: Option<UserNames>,
    /// The current group's dense and plain node IDs, joined dense first.
    dense_ids: TypeIdRange,
    plain_ids: TypeIdRange,
    /// The raw coordinates of the blob's nodes, dense and plain. All groups of a
    /// block have its scalar fields, so one span for each axis judges and scales
    /// them all.
    lats: RawSpan,
    lons: RawSpan,
    /// The first census timestamp whose millisecond scaling overflowed;
    /// the projection hooks cannot fail, so the scan returns it after
    /// validation.
    timestamp_error: Option<crate::Error>,
}

impl InspectProjection {
    fn new(fields: BlockFields, st: &[(u32, u32)], collect: Collect) -> Self {
        let users = collect
            .users
            .then(|| UserNames::from_lengths(st.iter().map(|&(_, len)| len as usize)));
        Self {
            state: ScanState::new(),
            collect,
            fields,
            st_len: st.len(),
            users,
            dense_ids: TypeIdRange::new(),
            plain_ids: TypeIdRange::new(),
            lats: RawSpan::EMPTY,
            lons: RawSpan::EMPTY,
            timestamp_error: None,
        }
    }

    /// The state of the accepted blob. Construction's refusals come first, then a
    /// timestamp that does not fit, then a coordinate.
    fn finish(mut self) -> Result<ScanState> {
        if let Some(e) = self.timestamp_error {
            return Err(e);
        }
        let granularity = i64::from(self.fields.granularity);
        let lat = self.lats.nano_range(self.fields.lat_offset, granularity)?;
        let lon = self.lons.nano_range(self.fields.lon_offset, granularity)?;
        // Both or neither: every node has both.
        if let (Some((min_lat_nano, max_lat_nano)), Some((min_lon_nano, max_lon_nano))) = (lat, lon)
        {
            self.state.widen_bounds(Some(NodeBounds {
                min_lat_nano,
                max_lat_nano,
                min_lon_nano,
                max_lon_nano,
            }));
        }
        Ok(self.state)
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

    /// One plain element's metadata census, as `Info` reads it.
    fn census_info(&mut self, info: Option<&WireInfo>) {
        let collect = self.collect;
        if !collect.check_timestamps {
            return;
        }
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
        let census = &mut self.state.census;
        if collect.timestamps {
            census.record_timestamp(millis);
        }
        census.with_version += u64::from(collect.versions && i.version.unwrap_or(0) >= 1);
        census.with_changeset += u64::from(collect.changesets && i.changeset.unwrap_or(0) > 0);
        census.with_uid += u64::from(collect.uids && i.uid.unwrap_or(0) > 0);
        if let Some(users) = &self.users {
            census.with_user += u64::from(i.user_sid.is_some_and(|sid| users.names(sid)));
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
        let collect = self.collect;
        let census = &mut self.state.census;
        if collect.versions {
            census.with_version += PackedInt32Iter::new(info.version_data)
                .take(ids)
                .filter(|&v| v >= 1)
                .count() as u64;
        }
        if collect.changesets {
            let mut changeset: i64 = 0;
            for delta in PackedSint64Iter::new(info.changeset_data).take(ids) {
                changeset = changeset.wrapping_add(delta);
                census.with_changeset += u64::from(changeset > 0);
            }
        }
        if collect.uids {
            let mut uid: i32 = 0;
            for delta in PackedSint32Iter::new(info.uid_data).take(ids) {
                uid = uid.wrapping_add(delta);
                census.with_uid += u64::from(uid > 0);
            }
        }
        if let Some(users) = &self.users {
            let mut sid: i32 = 0;
            for delta in PackedSint32Iter::new(info.user_sid_data).take(ids) {
                sid = sid.wrapping_add(delta);
                census.with_user += u64::from(users.names(sid));
            }
        }
    }

    fn dense_timestamp_claims(&mut self, info: &WireDenseInfo<'_>, ids: usize) {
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
            if self.collect.timestamps {
                self.state.census.record_timestamp(millis);
            }
        }
    }
}

/// Widen `span` by a dense group's coordinates of one axis.
fn widen_dense(span: &mut RawSpan, deltas: &[u8], ids: usize) {
    let mut raw: i64 = 0;
    for delta in PackedSint64Iter::new(deltas).take(ids) {
        raw = raw.wrapping_add(delta);
        span.widen(raw);
    }
}

impl GroupProjection for InspectProjection {
    fn group_begin(&mut self) {
        self.dense_ids = TypeIdRange::new();
        self.plain_ids = TypeIdRange::new();
    }

    fn node(&mut self, node: &WireNode<'_>, info: Option<&WireInfo>) {
        self.state.nodes += 1;
        if self.collect.tagged && self.first_tag_resolves(node.keys_data, node.vals_data) {
            self.state.tagged_nodes += 1;
        }
        if self.collect.ids {
            self.plain_ids.update(node.id);
        }
        if self.collect.bounds {
            self.lats.widen(node.lat);
            self.lons.widen(node.lon);
        }
        self.census_info(info);
    }

    fn way(&mut self, way: &WireWay<'_>, info: Option<&WireInfo>, refs: usize) {
        self.state.ways += 1;
        if self.collect.ids {
            self.state.way_ids.update(way.id);
        }
        if self.collect.way_locations {
            // Validation made sure that a way has as many as references, or none.
            let count = if way.lat_data.is_empty() { 0 } else { refs };
            self.state.add_way_locations(count);
        }
        self.census_info(info);
    }

    fn relation(&mut self, relation: &WireRelation<'_>, info: Option<&WireInfo>) {
        self.state.relations += 1;
        if self.collect.ids {
            self.state.relation_ids.update(relation.id);
        }
        self.census_info(info);
    }

    fn dense(&mut self, dense: &WireDenseNodes<'_>, ids: usize, info: Option<&WireDenseInfo<'_>>) {
        self.state.nodes += ids as u64;
        if self.collect.tagged {
            self.state.tagged_nodes += self.tagged_dense(dense.keys_vals_data);
        }
        if self.collect.ids {
            let mut id: i64 = 0;
            for delta in PackedSint64Iter::new(dense.id_data).take(ids) {
                id = id.wrapping_add(delta);
                self.dense_ids.update(id);
            }
        }
        if self.collect.bounds {
            widen_dense(&mut self.lats, dense.lat_data, ids);
            widen_dense(&mut self.lons, dense.lon_data, ids);
        }
        if self.collect.check_timestamps
            && let Some(info) = info
        {
            self.dense_census(info, ids);
        }
    }

    fn group_end(&mut self, kinds: ElementKindSet) {
        if self.collect.ids {
            self.state.kind_order.group(kinds);
            self.state.node_ids.append(&self.dense_ids);
            self.state.node_ids.append(&self.plain_ids);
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
    use crate::commands::inspect::keys::InspectGetKey;
    use crate::commands::inspect::scan::scan_block;
    use crate::commands::inspect::types::{Collect, ScanState, TypeIdRange};
    use crate::element_kind::ElementKindSet;
    use crate::{MemberId, PrimitiveBlock};

    /// The plan of a scan that collects everything.
    fn everything() -> Collect {
        Collect {
            tagged: true,
            ids: true,
            way_locations: true,
            bounds: true,
            ..Collect::default()
        }
        .with_all_metadata(true)
    }

    /// The projection scan of `bytes` as the decode workers run it, on a
    /// claimless buffer.
    fn scan(bytes: &[u8], collect: Collect) -> crate::Result<(ScanState, ElementKindSet, u64)> {
        let (mut st, mut gr) = (Vec::new(), Vec::new());
        let buffer =
            crate::read::block::BlockBuffer::new(bytes.to_vec(), None, &mut st, &mut gr, None);
        let (projection, accepted) =
            buffer.project(|fields, st| super::InspectProjection::new(*fields, st, collect))?;
        let scan = *accepted.scan();
        Ok((projection.finish()?, scan.kinds, scan.element_count))
    }

    fn range(r: &TypeIdRange) -> String {
        format!("{:?} {} {:?}", r.range(), r.canonical(), r.bounds())
    }

    /// Every statistic a scan produces, as one comparable string.
    fn fingerprint(state: &mut ScanState, kinds: ElementKindSet, elements: u64) -> String {
        let locations = state.take_locations_per_way();
        format!(
            "{kinds:?} {elements} n{} t{} w{} r{} ids[{}|{}|{}] ordered {} census {:?} \
             bounds {:?} locations {:?}",
            state.nodes,
            state.tagged_nodes,
            state.ways,
            state.relations,
            range(&state.node_ids),
            range(&state.way_ids),
            range(&state.relation_ids),
            state.kind_order.is_ordered(),
            state.census.summary(),
            state.bounds,
            locations,
        )
    }

    /// The projection scan's answer for `bytes` against building the block
    /// and walking its elements (which refuses a timestamp or a coordinate that
    /// does not fit where the plan reads them): the same refusal
    /// message, or the same statistics under every plan.
    fn assert_same(bytes: &[u8], what: &str) {
        let block = PrimitiveBlock::from_vec(bytes.to_vec());
        let none = Collect::default();
        for collect in [
            none,
            Collect {
                tagged: true,
                ids: true,
                ..none
            },
            Collect {
                bounds: true,
                ..none
            },
            Collect {
                way_locations: true,
                ..none
            },
            none.with_all_metadata(true),
            everything(),
        ] {
            let mut expected = ScanState::new();
            // Construction's refusal, else the walk's.
            let oracle = match &block {
                Ok(b) => scan_block(b, collect, &mut expected),
                Err(e) => Err(e.clone()),
            };
            match (oracle, scan(bytes, collect)) {
                (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{what}, {collect:?}"),
                (Ok((ekinds, eelements)), Ok((mut state, kinds, elements))) => {
                    assert_eq!(
                        fingerprint(&mut state, kinds, elements),
                        fingerprint(&mut expected, ekinds, eelements),
                        "{what}, {collect:?}"
                    );
                }
                (Ok(_), Err(e)) => panic!("{what}: the scan refused a valid block: {e}"),
                (Err(e), Ok(_)) => {
                    panic!("{what}: the scan accepted a block the walk refuses: {e}")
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
            let (state, kinds, elements) = scan(&bytes, everything()).unwrap();
            assert_eq!((kinds.len(), elements), (2, 3));
            assert_eq!(state.kind_order.is_ordered(), ordered);
        }
    }

    /// A plan for one key reads nothing else.
    #[test]
    fn timestamp_projection_skips_other_collectors() {
        let timestamps = InspectGetKey::DataTimestampFirst.collect();
        for (label, bytes) in fixtures().into_iter().chain(wire_fixtures()) {
            let full = scan(&bytes, everything()).unwrap().0.census.summary();
            let (state, ..) = scan(&bytes, timestamps).unwrap();
            assert!(state.node_ids.range().is_none(), "{label}");
            assert_eq!((state.tagged_nodes, state.bounds), (0, None), "{label}");
            let census = state.census.summary();
            assert_eq!(census.timestamps, full.timestamps, "{label}");
            assert_eq!(census.with_timestamp, full.with_timestamp, "{label}");
            let others = [
                census.with_version,
                census.with_changeset,
                census.with_uid,
                census.with_user,
            ];
            assert_eq!(others, [0; 4], "{label}");
        }
    }

    /// The full census of `bytes`: its refusal message, or its
    /// timestamp coverage and range.
    fn census(bytes: &[u8]) -> Result<(u64, Option<(i64, i64)>), String> {
        let census = match scan(bytes, everything()) {
            Ok((state, ..)) => state.census.summary(),
            Err(e) => return Err(e.to_string()),
        };
        Ok((
            census.with_timestamp,
            census.timestamps.map(|range| (range.min, range.max)),
        ))
    }

    /// A timestamp whose millisecond scaling overflows refuses the census,
    /// plain or dense, including a versionless dense slot whose wrapped
    /// product is exactly 0 (raw 2^61 at granularity 1000), which the
    /// wrapping census silently left out of the coverage. Without
    /// the metadata nothing reads the timestamp and the blob is accepted.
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
            for key in [
                InspectGetKey::DataTimestampFirst,
                InspectGetKey::DataBbox,
                InspectGetKey::DataCountNodes,
                InspectGetKey::MetadataAllObjectsVersion,
            ] {
                match scan(&bytes, key.collect()) {
                    Err(e) => assert_eq!(e.to_string(), refusal, "{what} {key:?}"),
                    Ok(_) => panic!("{what} {key:?} accepted an overflowing timestamp"),
                }
            }
            assert!(
                refusal.contains("overflows i64 milliseconds"),
                "{what}: {refusal}"
            );
            let without = everything().with_all_metadata(false);
            assert!(scan(&bytes, without).is_ok());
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
        assert_eq!(census(&bytes), Ok((1, Some((i64::MAX, i64::MAX)))));
        assert_same(&bytes, "i64::MAX at granularity 1");
    }

    /// A block with one packed and one plain node at raw latitudes `raws`, under a
    /// granularity and a latitude offset.
    fn positioned(raws: [i64; 2], granularity: i64, lat_offset: i64) -> Vec<u8> {
        #[allow(clippy::cast_sign_loss)]
        let wire = |v: i64| v as u64;
        let mut bytes = block(
            &[""],
            &[(
                vec![plain_node(1, raws[0], 0, &[], None)],
                Some(dense(&[(2, raws[1], 0)], &[])),
            )],
        );
        crate::read::wire_fixtures::field_varint(&mut bytes, 17, wire(granularity));
        crate::read::wire_fixtures::field_varint(&mut bytes, 19, wire(lat_offset));
        bytes
    }

    /// The box is exact below 10^-7 degrees, spans packed and plain nodes, and
    /// takes a negative granularity.
    #[test]
    fn bounds_are_exact_nanodegrees() {
        for (granularity, offset, expected) in [
            (1, 7, (-3 + 7, 250 + 7)),
            (-1, 0, (-250, 3)),
            (0, 42, (42, 42)),
        ] {
            let bytes = positioned([250, -3], granularity, offset);
            let bounds = scan(&bytes, everything()).unwrap().0.bounds.unwrap();
            assert_eq!(
                (bounds.min_lat_nano, bounds.max_lat_nano),
                expected,
                "granularity {granularity}"
            );
            assert_same(&bytes, "positioned");
        }
    }

    /// A coordinate that does not fit 32 bits of 10^-7 degrees refuses the blob
    /// where the box is asked for, on a packed or a plain node, and only there. A
    /// timestamp that does not fit is reported first.
    #[test]
    fn a_coordinate_that_does_not_fit_refuses_the_bounds() {
        let last = i64::from(i32::MAX);
        for raws in [[last + 1, 0], [0, last + 1], [0, -last - 2]] {
            let bytes = positioned(raws, 100, 0);
            let bounds = InspectGetKey::DataBbox.collect();
            let Err(err) = scan(&bytes, bounds) else {
                panic!("{raws:?} was accepted");
            };
            assert!(err.to_string().contains("node coordinate"), "{err}");
            let without = Collect {
                bounds: false,
                ..everything()
            };
            assert!(scan(&bytes, without).is_ok(), "{raws:?}");
            assert_same(&bytes, "a coordinate that does not fit");
        }
        assert!(scan(&positioned([last, -last - 1], 100, 0), everything()).is_ok());

        let both = block(
            &["", "alice"],
            &[(
                vec![plain_node(
                    1,
                    last + 1,
                    0,
                    &[],
                    Some([1, i64::MAX, 1, 1, 1]),
                )],
                None,
            )],
        );
        let Err(err) = scan(&both, everything()) else {
            panic!("both faults were accepted");
        };
        assert!(err.to_string().contains("milliseconds"), "{err}");
        assert_same(&both, "both faults");
    }

    /// A block with every fault that the scan can refuse names them in one order,
    /// that of a walk over its elements: what makes the block malformed, then the
    /// time, then the coordinate. Without the first the next is named.
    #[test]
    fn faults_of_one_block_are_named_in_the_order_of_the_walk() {
        let positioned =
            |id, lat, timestamp| plain_node(id, lat, 0, &[], Some([1, timestamp, 1, 1, 1]));
        let (far, late) = (i64::from(i32::MAX) + 1, i64::MAX / 1000 + 1);
        // A node with an ID and nothing else.
        let mut bare = Vec::new();
        crate::read::wire_fixtures::field_varint(&mut bare, 1, 8);
        let refusal = |nodes: Vec<Vec<u8>>, what| {
            let bytes = block(&["", "alice"], &[(nodes, None)]);
            assert_same(&bytes, what);
            match scan(&bytes, everything()) {
                Err(error) => error.to_string(),
                Ok(_) => panic!("{what}: accepted"),
            }
        };
        let malformed = refusal(vec![bare.clone()], "malformed");
        let time = refusal(vec![positioned(1, 0, late)], "time");
        let coordinate = refusal(vec![positioned(1, far, 5)], "coordinate");
        assert!(time.contains("milliseconds"), "{time}");
        assert!(coordinate.contains("node coordinate"), "{coordinate}");
        assert!(malformed != time && malformed != coordinate);

        // Whichever node has which, and all on one.
        let (far_node, late_node) = (positioned(1, far, 5), positioned(2, 0, late));
        for nodes in [
            vec![far_node.clone(), late_node.clone()],
            vec![late_node, far_node],
            vec![positioned(1, far, late)],
        ] {
            assert_eq!(refusal(nodes.clone(), "time and coordinate"), time);
            let mut first = nodes.clone();
            first.insert(0, bare.clone());
            let mut last = nodes;
            last.push(bare.clone());
            for nodes in [first, last] {
                assert_eq!(refusal(nodes, "all three"), malformed);
            }
        }
    }

    /// Successive blobs joined by `ScanState::append` give one serial
    /// scan's answer, the ID boundaries of the projection included.
    #[test]
    fn appended_blob_states_keep_their_boundaries() {
        let mut joined = ScanState::new();
        let mut serial = ScanState::new();
        for (_, bytes) in wire_fixtures() {
            joined.append(scan(&bytes, everything()).unwrap().0);
            let block = PrimitiveBlock::from_vec(bytes).unwrap();
            scan_block(&block, everything(), &mut serial).unwrap();
        }
        let none = ElementKindSet::default();
        assert_eq!(
            fingerprint(&mut joined, none, 0),
            fingerprint(&mut serial, none, 0)
        );
    }

    /// Several changes of every byte and every truncation of each fixture: the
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
