//! Resolved replies within a single destination bucket. All fields are
//! little-endian. A singleton is a legacy slot word and eight coordinate
//! bytes. A tagged slot word starts a frame: first coordinates, a u16
//! count of following entries, then one positive byte delta and eight
//! coordinate bytes per entry. No frame can outgrow its fixed records.

use super::{COORD_SLOT_SIZE, RESOLVED_ENTRY_SIZE, ShardFormat, slot_bucket_bounds};
use crate::{Error, error::Result};

const FRAME_TAG: u32 = 1 << 31;
const FRAME_HEADER_BYTES: usize = RESOLVED_ENTRY_SIZE + size_of::<u16>();
const DELTA_ENTRY_BYTES: usize = 1 + COORD_SLOT_SIZE;
const MAX_DELTAS: u16 = 1023;
const _: () = assert!(FRAME_HEADER_BYTES + DELTA_ENTRY_BYTES <= 2 * RESOLVED_ENTRY_SIZE);
const _: () = assert!(DELTA_ENTRY_BYTES < RESOLVED_ENTRY_SIZE);
const _: () = assert!(
    FRAME_HEADER_BYTES + MAX_DELTAS as usize * DELTA_ENTRY_BYTES
        <= crate::tunables::ALTW_STAGE3_SLOT_READ_BYTES
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Fixed,
    Delta,
}

impl Format {
    pub(super) fn for_layout(requests: ShardFormat, total_slots: u64, buckets: usize) -> Self {
        let (start, end) = slot_bucket_bounds(total_slots, buckets, buckets - 1);
        if matches!(requests, ShardFormat::Framed) && end - start <= u64::from(FRAME_TAG) {
            Self::Delta
        } else {
            Self::Fixed
        }
    }

    /// Visit complete records and frames, leaving any incomplete suffix for
    /// the next read. The caller checks for a suffix at the committed EOF.
    pub(super) fn visit_prefix(
        self,
        mut bytes: &[u8],
        mut visit: impl FnMut(u32, &[u8; COORD_SLOT_SIZE]) -> Result<()>,
    ) -> Result<&[u8]> {
        if self == Self::Fixed {
            let (records, tail) = bytes.as_chunks::<RESOLVED_ENTRY_SIZE>();
            for record in records {
                let (slot, coords) = fixed_record(record);
                visit(slot, coords)?;
            }
            return Ok(tail);
        }
        while let Some((first, rest)) = bytes.split_first_chunk::<RESOLVED_ENTRY_SIZE>() {
            let (slot, coords) = fixed_record(first);
            if slot & FRAME_TAG == 0 {
                visit(slot, coords)?;
                bytes = rest;
                continue;
            }
            let Some((count, rest)) = rest.split_first_chunk::<2>() else {
                break;
            };
            let count = u16::from_le_bytes(*count);
            if count == 0 || count > MAX_DELTAS {
                return Err(Error::internal(
                    "slot reply frame has an invalid entry count",
                ));
            }
            let Some((deltas, tail)) =
                rest.split_at_checked(usize::from(count) * DELTA_ENTRY_BYTES)
            else {
                break;
            };
            let mut slot = slot & !FRAME_TAG;
            visit(slot, coords)?;
            let (entries, _) = deltas.as_chunks::<DELTA_ENTRY_BYTES>();
            for entry in entries {
                let [delta, coords @ ..] = entry;
                if *delta == 0 {
                    return Err(Error::internal(
                        "slot reply frame has a zero destination delta",
                    ));
                }
                // The tagged base and maximum frame length leave room in u32.
                slot += u32::from(*delta);
                visit(slot, coords)?;
            }
            bytes = tail;
        }
        Ok(bytes)
    }
}

#[inline]
fn fixed_record(record: &[u8; RESOLVED_ENTRY_SIZE]) -> (u32, &[u8; COORD_SLOT_SIZE]) {
    let [a, b, c, d, coords @ ..] = record;
    (u32::from_le_bytes([*a, *b, *c, *d]), coords)
}

/// One append buffer per destination bucket. The last fixed record becomes
/// a frame only when a second reply fits. A drain always seals the frame.
#[derive(Default)]
pub(super) struct Buffer {
    pub(super) bytes: Vec<u8>,
    pub(super) entries: u64,
    first: usize,
    last_slot: u32,
    deltas: u16,
}

impl Buffer {
    #[inline]
    pub(super) fn push(&mut self, format: Format, slot: u32, lat: i32, lon: i32) {
        let coords = [lat.to_le_bytes(), lon.to_le_bytes()];
        self.entries += 1;
        if format == Format::Delta {
            assert!(slot < FRAME_TAG, "slot exceeds the framed reply range");
            let delta = slot.wrapping_sub(self.last_slot);
            if !self.bytes.is_empty() && (1..=255).contains(&delta) && self.deltas < MAX_DELTAS {
                if self.deltas == 0 {
                    self.bytes[self.first + 3] |= 0x80;
                    self.bytes.extend_from_slice(&[0; 2]); // Count filled at seal.
                }
                self.deltas += 1;
                #[allow(clippy::cast_possible_truncation)]
                self.bytes.push(delta as u8);
                self.bytes.extend_from_slice(coords.as_flattened());
                self.last_slot = slot;
                return;
            }
            self.seal();
            self.first = self.bytes.len();
            self.last_slot = slot;
        }
        let record = [slot.to_le_bytes(), coords[0], coords[1]];
        self.bytes.extend_from_slice(record.as_flattened());
    }

    pub(super) fn seal(&mut self) {
        if self.deltas != 0 {
            let count = self.first + RESOLVED_ENTRY_SIZE;
            self.bytes[count..count + 2].copy_from_slice(&self.deltas.to_le_bytes());
            self.deltas = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_slot_or_request_layout_keeps_full_width_fixed_records() {
        let limit = u64::from(FRAME_TAG);
        assert_eq!(
            Format::for_layout(ShardFormat::Framed, 2 * limit, 2),
            Format::Delta
        );
        assert_eq!(
            Format::for_layout(ShardFormat::Framed, 2 * limit + 1, 2),
            Format::Fixed
        );
        let wide = Format::for_layout(ShardFormat::Wide(super::super::WideCodec), 1, 1);
        assert_eq!(wide, Format::Fixed);

        let mut buf = Buffer::default();
        buf.push(wide, u32::MAX, 0, 0);
        let tail = wide
            .visit_prefix(&buf.bytes, |slot, coords| {
                assert_eq!(slot, u32::MAX);
                assert_eq!(*coords, [0; COORD_SLOT_SIZE]);
                Ok(())
            })
            .expect("fixed reply");
        assert!(tail.is_empty());
    }

    #[test]
    fn reply_frames_cut_when_the_gap_or_order_cannot_fit() {
        let mut buf = Buffer::default();
        let slots = [10, 265, 521, 8];
        for slot in slots {
            buf.push(Format::Delta, slot, -1, 2);
        }
        buf.seal();
        assert_eq!(
            buf.bytes.len(),
            FRAME_HEADER_BYTES + DELTA_ENTRY_BYTES + 2 * RESOLVED_ENTRY_SIZE,
        );
        let mut decoded = Vec::new();
        let tail = Format::Delta
            .visit_prefix(&buf.bytes, |slot, coords| {
                assert_eq!(
                    coords,
                    [(-1i32).to_le_bytes(), 2i32.to_le_bytes()].as_flattened()
                );
                decoded.push(slot);
                Ok(())
            })
            .expect("mixed replies");
        assert!(tail.is_empty());
        assert_eq!(decoded, slots);
    }
}
