//! Hand-encoded data blocks laid out group by group, for inputs
//! `BlockBuilder` never writes: several groups to a block, kinds in any
//! order across them, several kinds in one group, empty groups and empty
//! dense messages. Elements carry an ID and the least the validator asks of
//! their kind (a node at 0,0, a way referencing node 1, a relation without
//! members) unless a field gives them coordinates, refs or members, no tags
//! and, except in [`versioned_block`], no metadata, so the string table is
//! the one empty entry.

use std::path::Path;

use super::adversarial::write_varint;

/// One element field of a group, in wire order.
#[derive(Clone, Copy)]
pub enum Field<'a> {
    /// Plain `Node` messages (group field 1), one per ID.
    Nodes(&'a [i64]),
    /// One `DenseNodes` message (group field 2); empty IDs give an empty message.
    Dense(&'a [i64]),
    /// `Way` messages (group field 3), one per ID.
    Ways(&'a [i64]),
    /// `Relation` messages (group field 4), one per ID.
    Relations(&'a [i64]),
    /// Plain `Node` messages at raw `(id, lat, lon)`: decimicrodegrees under
    /// the default granularity.
    NodesAt(&'a [(i64, i64, i64)]),
    /// `Way` messages, each its ID and its absolute node refs.
    WaysWithRefs(&'a [(i64, &'a [i64])]),
    /// `Relation` messages, each its ID and its members as kind (`'n'`,
    /// `'w'` or `'r'`) and ID, every role the empty string.
    RelationsWithMembers(&'a [(i64, &'a [(char, i64)])]),
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)).cast_unsigned()
}

fn tag(out: &mut Vec<u8>, field: u32, wire_type: u8) {
    write_varint(out, u64::from((field << 3) | u32::from(wire_type)));
}

fn varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    tag(out, field, 0);
    write_varint(out, value);
}

fn bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    tag(out, field, 2);
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// A packed `sint64` field of `values`, delta-coded when `delta`.
fn packed_sint(out: &mut Vec<u8>, field: u32, values: &[i64], delta: bool) {
    let mut packed = Vec::new();
    let mut prev = 0i64;
    for &value in values {
        write_varint(
            &mut packed,
            zigzag(if delta { value - prev } else { value }),
        );
        prev = value;
    }
    bytes_field(out, field, &packed);
}

fn encode_field(group: &mut Vec<u8>, field: Field<'_>) {
    match field {
        Field::Nodes(ids) => {
            for &id in ids {
                let mut node = Vec::new();
                varint_field(&mut node, 1, zigzag(id));
                varint_field(&mut node, 8, 0);
                varint_field(&mut node, 9, 0);
                bytes_field(group, 1, &node);
            }
        }
        Field::Dense(ids) => {
            let mut dense = Vec::new();
            if !ids.is_empty() {
                let zeros = vec![0i64; ids.len()];
                packed_sint(&mut dense, 1, ids, true);
                packed_sint(&mut dense, 8, &zeros, true);
                packed_sint(&mut dense, 9, &zeros, true);
            }
            bytes_field(group, 2, &dense);
        }
        Field::Ways(ids) => {
            for &id in ids {
                let mut way = Vec::new();
                varint_field(&mut way, 1, id.cast_unsigned());
                packed_sint(&mut way, 8, &[1], true);
                bytes_field(group, 3, &way);
            }
        }
        Field::Relations(ids) => {
            for &id in ids {
                let mut relation = Vec::new();
                varint_field(&mut relation, 1, id.cast_unsigned());
                bytes_field(group, 4, &relation);
            }
        }
        Field::NodesAt(nodes) => {
            for &(id, lat, lon) in nodes {
                let mut node = Vec::new();
                varint_field(&mut node, 1, zigzag(id));
                varint_field(&mut node, 8, zigzag(lat));
                varint_field(&mut node, 9, zigzag(lon));
                bytes_field(group, 1, &node);
            }
        }
        Field::WaysWithRefs(ways) => {
            for &(id, refs) in ways {
                let mut way = Vec::new();
                varint_field(&mut way, 1, id.cast_unsigned());
                packed_sint(&mut way, 8, refs, true);
                bytes_field(group, 3, &way);
            }
        }
        Field::RelationsWithMembers(relations) => {
            for &(id, members) in relations {
                let mut relation = Vec::new();
                varint_field(&mut relation, 1, id.cast_unsigned());
                if !members.is_empty() {
                    let mut roles = Vec::new();
                    let mut types = Vec::new();
                    for &(kind, _) in members {
                        write_varint(&mut roles, 0);
                        write_varint(
                            &mut types,
                            match kind {
                                'n' => 0,
                                'w' => 1,
                                'r' => 2,
                                other => panic!("groups: unknown member kind {other:?}"),
                            },
                        );
                    }
                    let ids: Vec<i64> = members.iter().map(|&(_, id)| id).collect();
                    bytes_field(&mut relation, 8, &roles);
                    packed_sint(&mut relation, 9, &ids, true);
                    bytes_field(&mut relation, 10, &types);
                }
                bytes_field(group, 4, &relation);
            }
        }
    }
}

/// A serialized `PrimitiveBlock` holding `groups` in order, each group its
/// fields in wire order (an empty slice is an empty group).
pub fn block(groups: &[&[Field<'_>]]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut table = Vec::new();
    bytes_field(&mut table, 1, b"");
    bytes_field(&mut out, 1, &table);
    for fields in groups {
        let mut group = Vec::new();
        for &field in *fields {
            encode_field(&mut group, field);
        }
        bytes_field(&mut out, 2, &group);
    }
    out
}

/// One element of a [`versioned_block`]: kind (`'n'`, `'w'` or `'r'`), ID,
/// version, timestamp in seconds, visible.
pub type Versioned = (char, i64, i32, i64, bool);

/// A serialized `PrimitiveBlock` holding `groups` in order, each element a
/// plain message (a node at 0,0, a way referencing node 1, a relation
/// without members, no tags) carrying an `Info` with its version,
/// timestamp, visibility and changeset 1, under the default date
/// granularity. Unlike [`block`], its elements carry what time-filter
/// requires; unlike `BlockBuilder`, one block may hold several kinds.
pub fn versioned_block(groups: &[&[Versioned]]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut table = Vec::new();
    bytes_field(&mut table, 1, b"");
    bytes_field(&mut out, 1, &table);
    for elements in groups {
        let mut group = Vec::new();
        for &(kind, id, version, timestamp, visible) in *elements {
            let mut info = Vec::new();
            varint_field(&mut info, 1, u64::from(version.cast_unsigned()));
            varint_field(&mut info, 2, timestamp.cast_unsigned());
            varint_field(&mut info, 3, 1);
            varint_field(&mut info, 6, u64::from(visible));
            let mut element = Vec::new();
            let field = match kind {
                'n' => {
                    varint_field(&mut element, 1, zigzag(id));
                    bytes_field(&mut element, 4, &info);
                    varint_field(&mut element, 8, 0);
                    varint_field(&mut element, 9, 0);
                    1
                }
                'w' => {
                    varint_field(&mut element, 1, id.cast_unsigned());
                    bytes_field(&mut element, 4, &info);
                    packed_sint(&mut element, 8, &[1], true);
                    3
                }
                'r' => {
                    varint_field(&mut element, 1, id.cast_unsigned());
                    bytes_field(&mut element, 4, &info);
                    4
                }
                other => panic!("versioned_block: unknown kind {other:?}"),
            };
            bytes_field(&mut group, field, &element);
        }
        bytes_field(&mut out, 2, &group);
    }
    out
}

/// Write `blocks` as unindexed data blobs, in order, under a header that
/// claims no sort order.
pub fn write_unindexed_blocks(path: &Path, blocks: &[Vec<u8>]) {
    super::frame_fixture_blocks(path, blocks, super::FixtureFraming::NON_INDEXED.unsorted());
}

/// A file with node 1 at (0, 0), whose metadata is stored in two parts, its
/// version and its changeset. No operation reads it but `concatenate` with
/// repair.
pub fn split_info_pbf() -> Vec<u8> {
    let mut file = Vec::new();
    let mut writer = pbfhogg::write::PbfWriter::new(&mut file, pbfhogg::Compression::None);
    let header = pbfhogg::write::HeaderBuilder::new().build();
    writer
        .write_header(&header.expect("build header"))
        .expect("write header");
    writer.flush().expect("flush");
    drop(writer);
    let mut node = Vec::new();
    varint_field(&mut node, 1, zigzag(1));
    bytes_field(&mut node, 4, &[0x08, 0x01]);
    bytes_field(&mut node, 4, &[0x18, 0x05]);
    varint_field(&mut node, 8, 0);
    varint_field(&mut node, 9, 0);
    let mut group = Vec::new();
    bytes_field(&mut group, 1, &node);
    let mut table = Vec::new();
    bytes_field(&mut table, 1, b"");
    let mut block = Vec::new();
    bytes_field(&mut block, 1, &table);
    bytes_field(&mut block, 2, &group);
    let mut blob = Vec::new();
    bytes_field(&mut blob, 1, &block);
    file.extend_from_slice(&super::adversarial::raw_frame("OSMData", &blob));
    file
}

/// Plain nodes with coordinates and tags, followed by one named street.
/// This bypasses BlockBuilder's dense-only node encoding.
pub fn plain_geocode_block() -> Vec<u8> {
    let strings = [
        "",
        "addr:housenumber",
        "10",
        "addr:street",
        "Main Street",
        "name",
        "highway",
        "residential",
    ];
    let mut table = Vec::new();
    for value in strings {
        bytes_field(&mut table, 1, value.as_bytes());
    }
    let mut group = Vec::new();
    for (id, lat, lon) in [
        (1, 557_000_000, 125_000_000),
        (2, 557_000_000, 125_010_000),
        (3, 557_000_500, 125_005_000),
    ] {
        let mut node = Vec::new();
        varint_field(&mut node, 1, zigzag(id));
        if id == 3 {
            bytes_field(&mut node, 2, &[1, 3]);
            bytes_field(&mut node, 3, &[2, 4]);
        }
        varint_field(&mut node, 8, zigzag(lat));
        varint_field(&mut node, 9, zigzag(lon));
        bytes_field(&mut group, 1, &node);
    }
    let mut way = Vec::new();
    varint_field(&mut way, 1, 10);
    bytes_field(&mut way, 2, &[5, 6]);
    bytes_field(&mut way, 3, &[4, 7]);
    packed_sint(&mut way, 8, &[1, 2], true);
    let mut ways = Vec::new();
    bytes_field(&mut ways, 3, &way);
    let mut out = Vec::new();
    bytes_field(&mut out, 1, &table);
    bytes_field(&mut out, 2, &group);
    bytes_field(&mut out, 2, &ways);
    out
}

/// One way of a [`located_ways_block`]: ID, absolute refs, inline
/// `(lat, lon)` raw values (empty for none), and the field-20 pin bytes.
pub type LocatedWay<'a> = (i64, &'a [i64], &'a [(i64, i64)], Option<&'a [u8]>);

/// A serialized `PrimitiveBlock` holding `groups` of ways, each group led by
/// a one-node dense message so ways do not open the group, under granularity
/// 1000 and lat/lon offsets 7 and -3. A way with no refs carries no field 8;
/// with no locations, neither field 9 nor 10. With `bad_utf8`, the string
/// table holds an invalid UTF-8 entry, which construction refuses only after
/// every group.
pub fn located_ways_block(groups: &[&[LocatedWay<'_>]], bad_utf8: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut table = Vec::new();
    bytes_field(&mut table, 1, b"");
    if bad_utf8 {
        bytes_field(&mut table, 1, &[0xff]);
    }
    bytes_field(&mut out, 1, &table);
    for ways in groups {
        let mut group = Vec::new();
        encode_field(&mut group, Field::Dense(&[1]));
        for &(id, refs, locations, pins) in *ways {
            let mut way = Vec::new();
            varint_field(&mut way, 1, id.cast_unsigned());
            if !refs.is_empty() {
                packed_sint(&mut way, 8, refs, true);
            }
            if !locations.is_empty() {
                let lats: Vec<i64> = locations.iter().map(|l| l.0).collect();
                let lons: Vec<i64> = locations.iter().map(|l| l.1).collect();
                packed_sint(&mut way, 9, &lats, true);
                packed_sint(&mut way, 10, &lons, true);
            }
            if let Some(pins) = pins {
                bytes_field(&mut way, 20, pins);
            }
            bytes_field(&mut group, 3, &way);
        }
        bytes_field(&mut out, 2, &group);
    }
    varint_field(&mut out, 17, 1000);
    varint_field(&mut out, 19, 7);
    varint_field(&mut out, 20, (-3i64).cast_unsigned());
    out
}

/// A block holding one node, ID `id`, as a plain `Node` message when `plain`
/// or a one-node dense group otherwise, at raw latitude `raw_lat` and raw
/// longitude 0, under the block framing `granularity` (field 17, omitted
/// when `None`, so the default 100) and `lat_offset` (field 19). For inputs
/// whose framing puts a node past the `i32` decimicrodegree range or just
/// outside the geographic domain.
pub fn framed_node_block(
    id: i64,
    plain: bool,
    raw_lat: i64,
    granularity: Option<i32>,
    lat_offset: i64,
) -> Vec<u8> {
    let mut group = Vec::new();
    if plain {
        let mut node = Vec::new();
        varint_field(&mut node, 1, zigzag(id));
        varint_field(&mut node, 8, zigzag(raw_lat));
        varint_field(&mut node, 9, 0);
        bytes_field(&mut group, 1, &node);
    } else {
        let mut dense = Vec::new();
        packed_sint(&mut dense, 1, &[id], true);
        packed_sint(&mut dense, 8, &[raw_lat], true);
        packed_sint(&mut dense, 9, &[0], true);
        bytes_field(&mut group, 2, &dense);
    }
    let mut out = Vec::new();
    let mut table = Vec::new();
    bytes_field(&mut table, 1, b"");
    bytes_field(&mut out, 1, &table);
    bytes_field(&mut out, 2, &group);
    if let Some(granularity) = granularity {
        varint_field(&mut out, 17, i64::from(granularity).cast_unsigned());
    }
    varint_field(&mut out, 19, lat_offset.cast_unsigned());
    out
}
