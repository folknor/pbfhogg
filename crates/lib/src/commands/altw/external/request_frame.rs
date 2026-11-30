//! Compact table-join requests. Each frame belongs to one way blob and
//! stays in one bucket extent. It has a 12-byte header (blob ordinal, first
//! slot, payload length), followed by occurrences in increasing slot order.
//! A literal is a u32 local key and u16 offset from the first slot. A repeat
//! stores the offset and the index of a recent literal in one u32.
//! All fields are little-endian.

use super::{IdRecord, LOCAL_ID_MASK, Result, ShardCodec};
use crate::Error;

pub(super) const HEADER_BYTES: usize = 12;
pub(super) const LITERAL_BYTES: usize = 6;
const REPEAT: u32 = 1 << 31;
const CACHE_LEN: usize = 64;
const EMPTY_KEY: u32 = u32::MAX;

#[inline]
fn cache_index(local: u32) -> usize {
    local as usize % CACHE_LEN
}

/// An open frame at the tail of a bucket's write buffer. An offset that cannot
/// fit or a full buffer starts a fresh frame, even within the same way blob.
#[derive(Clone)]
pub(super) struct Frame {
    payload_start: usize,
    blob: u32,
    first_slot: u32,
    keys: [u32; CACHE_LEN],
}

impl Frame {
    pub(super) const EMPTY: Self = Self {
        payload_start: 0,
        blob: 0,
        first_slot: 0,
        keys: [EMPTY_KEY; CACHE_LEN],
    };

    #[inline]
    pub(super) fn continues(&self, record: IdRecord) -> bool {
        self.payload_start != 0
            && self.blob == record.blob_idx
            && record.blob_local_slot >= self.first_slot
            && record.blob_local_slot - self.first_slot <= u32::from(u16::MAX)
    }

    pub(super) fn start(&mut self, buffer: &mut [u8], len: usize, record: IdRecord) -> usize {
        self.blob = record.blob_idx;
        self.first_slot = record.blob_local_slot;
        self.keys.fill(EMPTY_KEY);
        self.payload_start = len + HEADER_BYTES;
        buffer[len..len + 4].copy_from_slice(&self.blob.to_le_bytes());
        buffer[len + 4..len + 8].copy_from_slice(&self.first_slot.to_le_bytes());
        self.payload_start
    }

    pub(super) fn finish(&mut self, buffer: &mut [u8], len: usize) {
        if self.payload_start != 0 {
            // A frame is smaller than a single extent.
            #[allow(clippy::cast_possible_truncation)]
            let bytes = (len - self.payload_start) as u32;
            buffer[self.payload_start - 4..self.payload_start]
                .copy_from_slice(&bytes.to_le_bytes());
            self.payload_start = 0;
        }
    }

    /// The caller has admitted the largest occurrence and the offset fits.
    #[inline]
    pub(super) fn push(&mut self, dst: &mut [u8], record: IdRecord) -> usize {
        #[allow(clippy::cast_possible_truncation)]
        let offset = (record.blob_local_slot - self.first_slot) as u16;
        let local = record.local_node_id;
        let index = cache_index(local);
        if self.keys[index] == local {
            #[allow(clippy::cast_possible_truncation)]
            let token = REPEAT | ((index as u32) << 16) | u32::from(offset);
            dst[..4].copy_from_slice(&token.to_le_bytes());
            4
        } else {
            self.keys[index] = local;
            dst[..4].copy_from_slice(&local.to_le_bytes());
            dst[4..LITERAL_BYTES].copy_from_slice(&offset.to_le_bytes());
            LITERAL_BYTES
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameCodec;

impl ShardCodec for FrameCodec {
    type Record = IdRecord;
    const WIDE: bool = false;

    fn visit_records(
        self,
        mut bytes: &[u8],
        mut visit: impl FnMut(IdRecord) -> Result<()>,
    ) -> Result<()> {
        while !bytes.is_empty() {
            let (header, rest) = bytes
                .split_first_chunk::<HEADER_BYTES>()
                .ok_or_else(short_frame)?;
            let (words, _) = header.as_chunks::<4>();
            let (blob, slot, len) = (
                u32::from_le_bytes(words[0]),
                u32::from_le_bytes(words[1]),
                u32::from_le_bytes(words[2]),
            );
            let (payload, tail) = rest
                .split_at_checked(len as usize)
                .ok_or_else(short_frame)?;
            if payload.is_empty() {
                return Err(Error::internal("empty ID request frame"));
            }
            visit_payload(blob, slot, payload, &mut visit)?;
            bytes = tail;
        }
        Ok(())
    }
}

#[inline]
fn visit_payload(
    blob: u32,
    first_slot: u32,
    mut bytes: &[u8],
    visit: &mut impl FnMut(IdRecord) -> Result<()>,
) -> Result<()> {
    let mut keys = [EMPTY_KEY; CACHE_LEN];
    while !bytes.is_empty() {
        let (token, rest) = bytes.split_first_chunk::<4>().ok_or_else(short_frame)?;
        let token = u32::from_le_bytes(*token);
        let (local, offset) = if token & REPEAT == 0 {
            let (offset, rest) = rest.split_first_chunk::<2>().ok_or_else(short_frame)?;
            bytes = rest;
            keys[cache_index(token)] = token;
            (token, u16::from_le_bytes(*offset))
        } else {
            let index = ((token & LOCAL_ID_MASK) >> 16) as usize;
            let local = keys
                .get(index)
                .copied()
                .filter(|&key| key != EMPTY_KEY)
                .ok_or_else(|| Error::internal("ID request frame repeats an absent key"))?;
            bytes = rest;
            #[allow(clippy::cast_possible_truncation)]
            (local, token as u16)
        };
        let slot = first_slot
            .checked_add(u32::from(offset))
            .ok_or_else(|| Error::internal("ID request frame slot overflow"))?;
        visit(IdRecord {
            local_node_id: local,
            blob_idx: blob,
            blob_local_slot: slot,
        })?;
    }
    Ok(())
}

fn short_frame() -> Error {
    Error::internal("ID request extent ends inside a frame")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_err_kind;

    #[test]
    fn request_frame_refuses_truncation_and_uninitialized_repeats() {
        let mut bytes = [0; HEADER_BYTES + 4];
        bytes[8..12].copy_from_slice(&6u32.to_le_bytes());
        assert_err_kind!(
            FrameCodec.visit_records(&bytes, |_| panic!("partial frame reached visitor")),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("inside a frame"),
        );
        bytes[8..12].copy_from_slice(&4u32.to_le_bytes());
        bytes[HEADER_BYTES..].copy_from_slice(&REPEAT.to_le_bytes());
        assert_err_kind!(
            FrameCodec.visit_records(&bytes, |_| panic!("absent key reached visitor")),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("absent key"),
        );
    }
}
