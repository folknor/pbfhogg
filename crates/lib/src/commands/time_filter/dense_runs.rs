//! Packed snapshot encoding for one homogeneous dense group in default framing.

use std::ops::Range;

use protohoggr::{encode_bytes_field, encode_varint, zigzag_decode_64, zigzag_encode_64};

use super::project::Records;
use super::{OrderKey, TimeFilterStats, select_snapshot_record};
use crate::blob_meta::{BlobBbox, BlobIndex};
use crate::block_builder::{BlockBuilder, DEFAULT_ELEMENT_CAP};
use crate::read::wire::{Cursor, WIRE_LEN, WireDenseInfo, WireDenseNodes, WireGroup};
use crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY;
use crate::{DenseColumns, ElementKind, PrimitiveBlock, Result};

#[derive(Default)]
pub(super) struct Scratch {
    runs: Vec<Range<usize>>,
    column: Vec<u8>,
    info: Vec<u8>,
    body: Vec<u8>,
    tags: Vec<u8>,
    users: Vec<u8>,
    strings: Vec<OutputSid>,
}

/// A mapping built in the same first-use order as the semantic builder
/// (keys and values, then user, for each retained element).
#[derive(Clone, Copy)]
struct OutputSid {
    sid: u32,
    key: bool,
}

type Selection = (TimeFilterStats, Option<(OrderKey, OrderKey)>);

struct Prepared {
    selection: Selection,
    index: Option<BlobIndex>,
}

impl Scratch {
    pub(super) fn encode(
        &mut self,
        records: &Records,
        block: &PrimitiveBlock,
        cutoff: i64,
        builder: &mut BlockBuilder,
    ) -> Result<Option<Selection>> {
        if !records.single_dense_group()
            || block.coord_framing() != (100, 0, 0)
            || block.date_granularity() != 1000
        {
            return Ok(None);
        }
        let result = self.prepare(records, block, cutoff, builder);
        let result = match result {
            Some(prepared) => {
                if let Some(index) = prepared.index {
                    builder.stage_packed_dense(index, &self.body)?;
                }
                Some(prepared.selection)
            }
            None => {
                // Packing is provisional. Let the ordinary path return the
                // first refusal in element order or write the uncommon shape.
                builder.abandon_block();
                None
            }
        };
        self.release_outliers();
        Ok(result)
    }

    fn prepare(
        &mut self,
        records: &Records,
        block: &PrimitiveBlock,
        cutoff: i64,
        builder: &mut BlockBuilder,
    ) -> Option<Prepared> {
        let mut stats = TimeFilterStats::default();
        let mut bounds = None;
        self.runs.clear();
        let mut start = None;
        for (position, record) in records.records.iter().enumerate() {
            if select_snapshot_record(
                record,
                records.date_granularity,
                cutoff,
                &mut stats,
                &mut bounds,
            )
            .ok()?
            {
                start.get_or_insert(position);
                stats.elements_written += 1;
            } else if let Some(first) = start.take() {
                self.runs.push(first..position);
            }
        }
        if let Some(first) = start {
            self.runs.push(first..records.records.len());
        }
        if self.runs.is_empty() {
            return Some(Prepared {
                selection: (stats, bounds),
                index: None,
            });
        }
        if stats.elements_written > DEFAULT_ELEMENT_CAP.get() as u64 {
            return None;
        }

        let dense = dense_wire(block)?;
        let info = WireDenseInfo::parse(dense.info_data?).ok()?;
        let columns = DenseColumns::of(&info).for_reencode();
        // The gate accepted a timestamp for every slot, so this group
        // necessarily has a timestamp column.
        self.body.clear();
        self.info.clear();
        self.column.clear();
        let (mut min_id, mut max_id) = (i64::MAX, i64::MIN);
        write_deltas::<false>(dense.id_data, &self.runs, &mut self.column, |id| {
            min_id = min_id.min(id);
            max_id = max_id.max(id);
            true
        })?;
        encode_bytes_field(&mut self.body, 1, &self.column);

        self.column.clear();
        write_versions(info.version_data, &self.runs, &mut self.column)?;
        encode_bytes_field(&mut self.info, 1, &self.column);
        for (field, source) in [(2, info.timestamp_data), (3, info.changeset_data)] {
            if !source.is_empty() {
                self.column.clear();
                write_deltas::<false>(source, &self.runs, &mut self.column, |value| {
                    field != 3 || value != -1
                })?;
                encode_bytes_field(&mut self.info, field, &self.column);
            }
        }
        if columns.uid() {
            self.column.clear();
            write_deltas::<true>(info.uid_data, &self.runs, &mut self.column, |_| true)?;
            encode_bytes_field(&mut self.info, 4, &self.column);
        }
        self.remap_strings(block, builder, dense.keys_vals_data, info.user_sid_data)?;
        encode_bytes_field(&mut self.info, 5, &self.users);
        if columns.visible() {
            // Every retained record passed the visibility gate.
            self.column.clear();
            self.column
                .resize(usize::try_from(stats.elements_written).ok()?, 1);
            encode_bytes_field(&mut self.info, 6, &self.column);
        }
        encode_bytes_field(&mut self.body, 5, &self.info);

        let (min_lat, max_lat) = write_coordinates(dense.lat_data, &self.runs, &mut self.column)?;
        encode_bytes_field(&mut self.body, 8, &self.column);
        let (min_lon, max_lon) = write_coordinates(dense.lon_data, &self.runs, &mut self.column)?;
        encode_bytes_field(&mut self.body, 9, &self.column);
        encode_bytes_field(&mut self.body, 10, &self.tags);

        let index = BlobIndex {
            kind: ElementKind::Node,
            count: stats.elements_written,
            min_id,
            max_id,
            bbox: Some(BlobBbox::new(min_lat, max_lat, min_lon, max_lon)),
        };
        Some(Prepared {
            selection: (stats, bounds),
            index: Some(index),
        })
    }

    fn remap_strings(
        &mut self,
        block: &PrimitiveBlock,
        builder: &mut BlockBuilder,
        tags: &[u8],
        users: &[u8],
    ) -> Option<()> {
        self.tags.clear();
        self.users.clear();
        self.strings.clear();
        self.strings.resize(
            block.string_table_len(),
            OutputSid {
                sid: u32::MAX,
                key: false,
            },
        );
        let mut tags = Cursor::new(tags);
        let mut users = Cursor::new(users);
        let mut source_user = 0i32;
        let mut output_user = 0i32;
        let mut position = 0;
        let mut tagged = false;
        for run in &self.runs {
            for _ in position..run.start {
                while !tags.is_empty() && tags.read_varint().ok()? != 0 {
                    tags.read_varint().ok()?;
                }
                if !users.is_empty() {
                    source_user = source_user.wrapping_add(users.read_sint32().ok()?);
                }
            }
            for _ in run.clone() {
                while !tags.is_empty() {
                    let key = tags.read_varint().ok()?;
                    if key == 0 {
                        break;
                    }
                    let key = map_sid(
                        block,
                        builder,
                        &mut self.strings,
                        usize::try_from(key).ok()?,
                        true,
                    )?;
                    if key == 0 {
                        return None;
                    }
                    let val = usize::try_from(tags.read_varint().ok()?).ok()?;
                    let val = map_sid(block, builder, &mut self.strings, val, false)?;
                    tagged = true;
                    encode_varint(&mut self.tags, u64::from(key));
                    encode_varint(&mut self.tags, u64::from(val));
                }
                self.tags.push(0);
                if !users.is_empty() {
                    source_user = source_user.wrapping_add(users.read_sint32().ok()?);
                    let mapped = map_sid(
                        block,
                        builder,
                        &mut self.strings,
                        usize::try_from(source_user).ok()?,
                        false,
                    )?
                    .cast_signed();
                    let delta = mapped.wrapping_sub(output_user);
                    encode_varint(
                        &mut self.users,
                        u64::from(protohoggr::zigzag_encode_32(delta)),
                    );
                    output_user = mapped;
                }
            }
            position = run.end;
        }
        if !tagged {
            self.tags.clear();
        }
        Some(())
    }

    fn release_outliers(&mut self) {
        fn release<T>(buffer: &mut Vec<T>) {
            if buffer.capacity().saturating_mul(size_of::<T>()) > MAX_RETAINED_SCRATCH_CAPACITY {
                drop(std::mem::take(buffer));
            }
        }
        release(&mut self.runs);
        release(&mut self.column);
        release(&mut self.info);
        release(&mut self.body);
        release(&mut self.tags);
        release(&mut self.users);
        release(&mut self.strings);
    }
}

fn map_sid(
    block: &PrimitiveBlock,
    builder: &mut BlockBuilder,
    mapping: &mut [OutputSid],
    source: usize,
    key: bool,
) -> Option<u32> {
    let entry = mapping.get_mut(source)?;
    if entry.sid == u32::MAX {
        entry.sid = builder.intern_packed_node_string(block.string_table_entry(source)?);
    }
    if key && !entry.key {
        builder.track_packed_node_key(entry.sid);
        entry.key = true;
    }
    Some(entry.sid)
}

fn dense_wire(block: &PrimitiveBlock) -> Option<WireDenseNodes<'_>> {
    let mut fields = Cursor::new(block.payload());
    while let Some((field, wire_type)) = fields.read_tag().ok()? {
        if (field, wire_type) == (2, WIRE_LEN) {
            let group = WireGroup::new(fields.read_len_delimited().ok()?);
            return WireDenseNodes::parse(group.dense().ok()??).ok();
        }
        fields.skip_field(wire_type).ok()?;
    }
    None
}

fn write_versions(source: &[u8], runs: &[Range<usize>], output: &mut Vec<u8>) -> Option<()> {
    if source.is_empty() {
        return Some(());
    }
    let mut cursor = Cursor::new(source);
    let mut position = 0;
    for run in runs {
        for _ in position..run.start {
            cursor.read_varint().ok()?;
        }
        let start = cursor.position();
        for _ in run.clone() {
            // Negative versions use the ordinary path, which normalizes -1.
            canonical_varint(source, &mut cursor, i32::MAX.cast_unsigned().into())?;
        }
        output.extend_from_slice(&source[start..cursor.position()]);
        position = run.end;
    }
    Some(())
}

fn write_coordinates(
    source: &[u8],
    runs: &[Range<usize>],
    output: &mut Vec<u8>,
) -> Option<(i32, i32)> {
    let mut min = i64::MAX;
    let mut max = i64::MIN;
    output.clear();
    write_deltas::<false>(source, runs, output, |coordinate| {
        min = min.min(coordinate);
        max = max.max(coordinate);
        true
    })?;
    // At the default framing checked decimicrodegree conversion is exactly
    // this range test. Only survivors need the coordinate check.
    Some((i32::try_from(min).ok()?, i32::try_from(max).ok()?))
}

fn canonical_varint(source: &[u8], cursor: &mut Cursor<'_>, max: u64) -> Option<u64> {
    let start = cursor.position();
    let value = cursor.read_varint().ok()?;
    // A varint terminating with a zero high group is longer than the one
    // the semantic encoder would emit. Fall back rather than copy it.
    (value <= max && (cursor.position() == start + 1 || source[cursor.position() - 1] != 0))
        .then_some(value)
}

fn write_deltas<const NARROW: bool>(
    source: &[u8],
    runs: &[Range<usize>],
    output: &mut Vec<u8>,
    mut observe: impl FnMut(i64) -> bool,
) -> Option<()> {
    let wrap = |value: i64| {
        if NARROW {
            // UID is a modular sint32 column.
            #[allow(clippy::cast_possible_truncation)]
            let value = value as i32;
            i64::from(value)
        } else {
            value
        }
    };
    let max = if NARROW {
        u64::from(u32::MAX)
    } else {
        u64::MAX
    };
    let mut cursor = Cursor::new(source);
    let mut position = 0;
    let mut absolute = 0i64;
    let mut last_written = 0i64;
    for run in runs {
        for _ in position..run.start {
            let delta = if NARROW {
                i64::from(cursor.read_sint32().ok()?)
            } else {
                cursor.read_sint64().ok()?
            };
            absolute = wrap(absolute.wrapping_add(delta));
        }
        absolute = wrap(absolute.wrapping_add(zigzag_decode_64(canonical_varint(
            source,
            &mut cursor,
            max,
        )?)));
        if !observe(absolute) {
            return None;
        }
        encode_varint(
            output,
            zigzag_encode_64(wrap(absolute.wrapping_sub(last_written))),
        );
        let start = cursor.position();
        for _ in run.start + 1..run.end {
            absolute = wrap(absolute.wrapping_add(zigzag_decode_64(canonical_varint(
                source,
                &mut cursor,
                max,
            )?)));
            if !observe(absolute) {
                return None;
            }
        }
        output.extend_from_slice(&source[start..cursor.position()]);
        position = run.end;
        last_written = absolute;
    }
    Some(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::read::block::BlockBuffer;
    use crate::read::wire_fixtures::{Group, block, deltas, dense, field_bytes, packed};

    fn fixture(user_delta: i64, late_timestamp: i64) -> Vec<u8> {
        let mut info = Vec::new();
        field_bytes(&mut info, 1, &packed([1, 2, 130, 2, 3, 1, 5]));
        field_bytes(
            &mut info,
            2,
            &deltas(&[20, 25, 300, late_timestamp, 20, 23, 28]),
        );
        field_bytes(&mut info, 3, &deltas(&[8, 42, 21, 7, 9, 88, 91]));
        let uid_deltas =
            [0i32, i32::MIN, 1, -1, 2, 34, i32::MAX]
                .into_iter()
                .scan(0, |previous, uid| {
                    let delta = uid.wrapping_sub(*previous);
                    *previous = uid;
                    Some(u64::from(protohoggr::zigzag_encode_32(delta)))
                });
        field_bytes(&mut info, 4, &packed(uid_deltas));
        field_bytes(&mut info, 5, &deltas(&[user_delta, 2, 0, 2, 6, 2, 4]));
        field_bytes(&mut info, 6, &packed([1, 1, 1, 0, 1, 1, 1]));
        let mut nodes = dense(
            &[
                (0, 1, 2),
                (-1, 20, 43),
                (-2, -500, 12),
                (-3, 8, 4),
                (-4, 42, -34),
                (5, 45, 60),
                (6, 40, 70),
            ],
            &[0, 2, 4, 0, 0, 2, 3, 0, 5, 4, 0, 0, 5, 0, 0],
        );
        field_bytes(&mut nodes, 5, &info);
        block(
            &["", "a user", "key", "unused", "val", "key", "val"],
            &[Group {
                dense: Some(nodes),
                ..Group::default()
            }],
        )
    }

    #[test]
    fn snapshot_packed_runs_match_semantic_bytes_and_indexes() {
        let mut strings = Vec::new();
        let mut groups = Vec::new();
        let (records, validated) = super::super::project_records(BlockBuffer::new(
            fixture(1, 21),
            None,
            &mut strings,
            &mut groups,
            None,
        ))
        .unwrap();
        let input = validated.into_block();
        let mut packed = BlockBuilder::new();
        let (stats, bounds) = Scratch::default()
            .encode(&records, &input, 30, &mut packed)
            .unwrap()
            .unwrap();
        let packed = packed.take_owned().unwrap().unwrap();

        let mut semantic = BlockBuilder::new();
        let mut out = Vec::new();
        let mut semantic_bounds = None;
        let expected = super::super::filter_block_snapshot(
            &records,
            &input,
            30,
            &mut semantic,
            &mut out,
            &mut semantic_bounds,
        )
        .unwrap();
        let semantic = semantic.take_owned().unwrap().unwrap();
        assert_eq!(stats.elements_written, 5);
        assert_eq!(stats.elements_written, expected.elements_written);
        assert_eq!(stats.dropped_deleted, 1);
        assert_eq!(stats.dropped_no_snapshot_version, 1);
        assert_eq!(bounds, semantic_bounds);
        assert_eq!(packed.bytes, semantic.bytes);
        assert_eq!(packed.index, semantic.index);
        assert_eq!(packed.tagdata, semantic.tagdata);
    }

    #[test]
    fn snapshot_packed_runs_leave_refusal_order_to_the_semantic_path() {
        let mut strings = Vec::new();
        let mut groups = Vec::new();
        // The selected first slot has an invalid user. A later slot's
        // timestamp overflows scaling. The user error must reach the caller.
        let (records, validated) = super::super::project_records(BlockBuffer::new(
            fixture(80, i64::MAX),
            None,
            &mut strings,
            &mut groups,
            None,
        ))
        .unwrap();
        let input = validated.into_block();
        let mut builder = BlockBuilder::new();
        assert!(
            Scratch::default()
                .encode(&records, &input, 30, &mut builder)
                .unwrap()
                .is_none()
        );
        let err = super::super::filter_block_snapshot(
            &records,
            &input,
            30,
            &mut builder,
            &mut Vec::new(),
            &mut None,
        )
        .err()
        .unwrap();
        assert!(
            err.to_string()
                .contains("node 0: user name string index 80"),
            "{err}"
        );
    }
}
