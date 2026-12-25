//! Arena-packed binary layout for OSC elements, plus the zero-copy iterator
//! and accessor types that read them back out. Tag keys and relation member
//! roles are stored as u32 intern IDs into the `StringTable` of the
//! enclosing [`super::parse::CompactDiffOverlay`]'s interner, or of the
//! `super::sorted::SortedDiff` a finished parse becomes.

use crate::ElementKind;
use crate::read::elements::MemberType;

use super::ParseResult;
use super::interner::{StringTable, arena_invariant_broken};

// ---------------------------------------------------------------------------
// LE byte-reading helpers
// ---------------------------------------------------------------------------

#[inline]
#[expect(
    clippy::expect_used,
    reason = "the subslice is exactly the array's width, so the conversion cannot fail"
)]
fn read_i64_le(data: &[u8], offset: usize) -> i64 {
    let bytes: [u8; 8] = data[offset..offset + 8].try_into().expect("slice length");
    i64::from_le_bytes(bytes)
}

#[inline]
#[expect(
    clippy::expect_used,
    reason = "the subslice is exactly the array's width, so the conversion cannot fail"
)]
fn read_i32_le(data: &[u8], offset: usize) -> i32 {
    let bytes: [u8; 4] = data[offset..offset + 4].try_into().expect("slice length");
    i32::from_le_bytes(bytes)
}

#[inline]
#[expect(
    clippy::expect_used,
    reason = "the subslice is exactly the array's width, so the conversion cannot fail"
)]
fn read_u32_le(data: &[u8], offset: usize) -> u32 {
    let bytes: [u8; 4] = data[offset..offset + 4].try_into().expect("slice length");
    u32::from_le_bytes(bytes)
}

// ---------------------------------------------------------------------------
// MemberType <-> byte conversion
// ---------------------------------------------------------------------------

/// Encode a relation member type as the single arena byte.
///
/// The arena's member record has exactly one byte for the type, and the
/// values 0/1/2 are already spoken for by node/way/relation. There is no
/// encoding left for `MemberType::Unknown`: `Unknown(1)` would read back
/// as a **way**, and `Unknown(257)` would truncate to `Unknown(1)` and
/// read back as a way as well. Both are silent referential-integrity
/// corruption, so this errors instead of inventing an encoding - the same
/// treatment `BlockBuilder` gives an unknown member type on the PBF side.
pub(super) fn member_type_to_byte(mt: MemberType) -> ParseResult<u8> {
    match mt {
        MemberType::Node => Ok(0),
        MemberType::Way => Ok(1),
        MemberType::Relation => Ok(2),
        MemberType::Unknown(v) => Err(crate::Error::invalid_data(format!(
            "relation member has unknown type value {v} (expected node, way or relation); \
             refusing to store it, because the compact OSC overlay has no faithful \
             encoding for it and any substitute would silently change what the member \
             points at"
        ))),
    }
}

/// Decode the arena's member type byte. Panics on any byte other than the
/// three [`member_type_to_byte`] writes: it refuses everything else, so
/// another value means the arena was misread (a pbfhogg bug), and decoding
/// it as `MemberType::Unknown` would push the failure downstream as an
/// error blaming the input.
fn byte_to_member_type(b: u8) -> MemberType {
    match b {
        0 => MemberType::Node,
        1 => MemberType::Way,
        2 => MemberType::Relation,
        _ => arena_invariant_broken("member type byte is not one member_type_to_byte writes"),
    }
}

// ---------------------------------------------------------------------------
// Element metadata block
// ---------------------------------------------------------------------------

/// Fixed-width element metadata stored in every arena record, directly after
/// the fixed header fields and before the variable-length sections.
///
/// Layout (29 bytes):
/// `[flags:u8][version:i32 LE][timestamp:i64 LE][changeset:i64 LE][uid:i32 LE][user_intern_id:u32 LE]`
///
/// `timestamp` is Unix epoch seconds (OSC carries second resolution).
/// User names go through the overlay's `StringInterner` like tag keys and
/// member roles. A zeroed block (flags = 0) means "no metadata on this
/// element" - the record accessors' `metadata()` returns `None` in that case,
/// and apply-changes writes the element without metadata, matching the
/// pre-metadata behavior for producers that omit the attributes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ArenaMeta {
    pub(super) flags: u8,
    pub(super) version: i32,
    pub(super) timestamp: i64,
    pub(super) changeset: i64,
    pub(super) uid: i32,
    pub(super) user_id: u32,
}

impl ArenaMeta {
    /// The version this element claims, or `None` when it carried no
    /// `version` attribute at all. Distinct from `version == 0`.
    pub(super) fn version_claim(&self) -> Option<i32> {
        if self.flags & META_FLAG_HAS_VERSION == 0 {
            None
        } else {
            Some(self.version)
        }
    }
}

/// Width in bytes of each field of the metadata block, in write order.
const W_FLAGS: usize = 1;
const W_VERSION: usize = size_of::<i32>();
const W_TIMESTAMP: usize = size_of::<i64>();
const W_CHANGESET: usize = size_of::<i64>();
const W_UID: usize = size_of::<i32>();
const W_USER_ID: usize = size_of::<u32>();

/// Field offsets inside the metadata block, derived from the widths above.
const M_VERSION: usize = W_FLAGS;
const M_TIMESTAMP: usize = M_VERSION + W_VERSION;
const M_CHANGESET: usize = M_TIMESTAMP + W_TIMESTAMP;
const M_UID: usize = M_CHANGESET + W_CHANGESET;
const M_USER_ID: usize = M_UID + W_UID;

/// Metadata block size in bytes.
pub(super) const META_LEN: usize = M_USER_ID + W_USER_ID;
const _: () = assert!(META_LEN == 29);
/// Set when the source element carried at least one metadata attribute.
pub(super) const META_FLAG_PRESENT: u8 = 1;
/// Set when the source element carried `visible="false"`.
pub(super) const META_FLAG_HIDDEN: u8 = 2;
/// Set when the source element carried a `user` attribute (distinguishes
/// intern id 0 from "no user").
pub(super) const META_FLAG_HAS_USER: u8 = 4;
/// Set when the source element carried a `version` attribute. Needed
/// because `version` is a plain `i32` in the record and `version="0"` is
/// representable, so the value alone cannot distinguish "no version
/// claimed" from "version zero" - and the version-regression gate in
/// `CompactDiffOverlay` must not treat the former as a claim.
pub(super) const META_FLAG_HAS_VERSION: u8 = 8;

/// Presence of the remaining optional source fields; the arena stays 29 bytes.
pub(super) const META_FLAG_HAS_TIMESTAMP: u8 = 16;
pub(super) const META_FLAG_HAS_CHANGESET: u8 = 32;
pub(super) const META_FLAG_HAS_UID: u8 = 64;
pub(super) const META_FLAG_HAS_VISIBLE: u8 = 128;

/// Byte offset of the metadata block inside a node record.
/// Header: `id:i64, lat:i32, lon:i32, tag_count:u32`.
pub(super) const NODE_META_OFF: usize = 8 + 4 + 4 + 4;
/// Byte offset of the metadata block inside a way record.
/// Header: `id:i64, ref_count:u32, tag_count:u32`.
pub(super) const WAY_META_OFF: usize = 8 + 4 + 4;
/// Byte offset of the metadata block inside a relation record.
/// Header: `id:i64, member_count:u32, tag_count:u32`.
pub(super) const RELATION_META_OFF: usize = 8 + 4 + 4;

/// Byte offset of the metadata block inside a record of `kind`.
#[inline]
#[cfg(feature = "changes")]
pub(super) fn meta_off(kind: crate::ElementKind) -> usize {
    match kind {
        crate::ElementKind::Node => NODE_META_OFF,
        crate::ElementKind::Way => WAY_META_OFF,
        crate::ElementKind::Relation => RELATION_META_OFF,
    }
}

/// Read the version an arena record claims, or `None` when the source
/// element carried no `version` attribute.
pub(super) fn version_at(data: &[u8], record_offset: usize, meta_off: usize) -> Option<i32> {
    let flags = data[record_offset + meta_off];
    if flags & META_FLAG_HAS_VERSION == 0 {
        return None;
    }
    Some(read_i32_le(data, record_offset + meta_off + M_VERSION))
}

fn arena_append_meta(arena: &mut Vec<u8>, meta: &ArenaMeta) {
    arena.push(meta.flags);
    arena.extend_from_slice(&meta.version.to_le_bytes());
    arena.extend_from_slice(&meta.timestamp.to_le_bytes());
    arena.extend_from_slice(&meta.changeset.to_le_bytes());
    arena.extend_from_slice(&meta.uid.to_le_bytes());
    arena.extend_from_slice(&meta.user_id.to_le_bytes());
}

/// Decode the metadata block at `offset` into a borrowed [`Metadata`].
/// Returns `None` when the block's present flag is clear.
fn read_meta<'a>(
    data: &'a [u8],
    offset: usize,
    strings: &'a StringTable,
) -> Option<crate::write::block_builder::PartialMetadata<'a>> {
    let flags = data[offset];
    if flags & META_FLAG_PRESENT == 0 {
        return None;
    }
    Some(crate::write::block_builder::PartialMetadata {
        version: (flags & META_FLAG_HAS_VERSION != 0)
            .then(|| read_i32_le(data, offset + M_VERSION)),
        timestamp: (flags & META_FLAG_HAS_TIMESTAMP != 0)
            .then(|| read_i64_le(data, offset + M_TIMESTAMP)),
        changeset: (flags & META_FLAG_HAS_CHANGESET != 0)
            .then(|| read_i64_le(data, offset + M_CHANGESET)),
        uid: (flags & META_FLAG_HAS_UID != 0).then(|| read_i32_le(data, offset + M_UID)),
        user: if flags & META_FLAG_HAS_USER != 0 {
            Some(strings.resolve(read_u32_le(data, offset + M_USER_ID)))
        } else {
            None
        },
        visible: (flags & META_FLAG_HAS_VISIBLE != 0).then_some(flags & META_FLAG_HIDDEN == 0),
    })
}

// ---------------------------------------------------------------------------
// Arena append functions
// ---------------------------------------------------------------------------

/// Append a node to the arena in packed binary layout.
///
/// Layout: `[id:i64 LE][lat:i32 LE][lon:i32 LE][tag_count:u32 LE][meta:29B]`
/// then per tag: `[key_intern_id:u32 LE][value_len:u32 LE][value_bytes]`
///
/// Returns the byte offset where this node starts in the arena.
pub(super) fn arena_append_node(
    arena: &mut Vec<u8>,
    id: i64,
    lat: i32,
    lon: i32,
    tags: &[(u32, &str)],
    meta: &ArenaMeta,
) -> ParseResult<usize> {
    let offset = arena.len();
    arena.extend_from_slice(&id.to_le_bytes());
    arena.extend_from_slice(&lat.to_le_bytes());
    arena.extend_from_slice(&lon.to_le_bytes());
    arena.extend_from_slice(&count_u32(tags.len(), "tags", ElementKind::Node, id)?.to_le_bytes());
    arena_append_meta(arena, meta);
    append_tags(arena, tags, ElementKind::Node, id)?;
    Ok(offset)
}

/// Narrow a collection length to the `u32` the arena layout stores, or
/// error naming what overflowed. These counts are `u32` in the on-disk
/// record shape; a silent `as u32` here would make the reader walk the
/// wrong number of items and read a neighbouring record's bytes.
fn count_u32(len: usize, what: &str, kind: ElementKind, id: i64) -> ParseResult<u32> {
    u32::try_from(len).map_err(|_| {
        crate::Error::invalid_data(format!("OSC {kind} {id} has {len} {what}, which exceeds the {} the compact overlay can address", u32::MAX))
    })
}

/// Append the shared `[key_intern_id:u32][value_len:u32][value_bytes]`
/// tag section used identically by all three record kinds.
fn append_tags(
    arena: &mut Vec<u8>,
    tags: &[(u32, &str)],
    kind: ElementKind,
    id: i64,
) -> ParseResult<()> {
    for &(key_id, value) in tags {
        arena.extend_from_slice(&key_id.to_le_bytes());
        arena
            .extend_from_slice(&count_u32(value.len(), "tag value bytes", kind, id)?.to_le_bytes());
        arena.extend_from_slice(value.as_bytes());
    }
    Ok(())
}

/// Append a way to the arena in packed binary layout.
///
/// Layout: `[id:i64 LE][ref_count:u32 LE][tag_count:u32 LE][meta:29B]`
/// then `ref_count` x `[ref_id:i64 LE]`, then tags (same format as nodes).
///
/// Returns the byte offset where this way starts in the arena.
pub(super) fn arena_append_way(
    arena: &mut Vec<u8>,
    id: i64,
    refs: &[i64],
    tags: &[(u32, &str)],
    meta: &ArenaMeta,
) -> ParseResult<usize> {
    let ref_count = count_u32(refs.len(), "node refs", ElementKind::Way, id)?;
    let tag_count = count_u32(tags.len(), "tags", ElementKind::Way, id)?;
    let offset = arena.len();
    arena.extend_from_slice(&id.to_le_bytes());
    arena.extend_from_slice(&ref_count.to_le_bytes());
    arena.extend_from_slice(&tag_count.to_le_bytes());
    arena_append_meta(arena, meta);
    for &r in refs {
        arena.extend_from_slice(&r.to_le_bytes());
    }
    append_tags(arena, tags, ElementKind::Way, id)?;
    Ok(offset)
}

/// Append a relation to the arena in packed binary layout.
///
/// Layout: `[id:i64 LE][member_count:u32 LE][tag_count:u32 LE][meta:29B]`
/// then per member: `[ref_id:i64 LE][type:u8][role_intern_id:u32 LE]` (13 bytes each),
/// then tags (same format as nodes).
///
/// Returns the byte offset where this relation starts in the arena.
pub(super) fn arena_append_relation(
    arena: &mut Vec<u8>,
    id: i64,
    members: &[(i64, u8, u32)],
    tags: &[(u32, &str)],
    meta: &ArenaMeta,
) -> ParseResult<usize> {
    let member_count = count_u32(members.len(), "members", ElementKind::Relation, id)?;
    let tag_count = count_u32(tags.len(), "tags", ElementKind::Relation, id)?;
    let offset = arena.len();
    arena.extend_from_slice(&id.to_le_bytes());
    arena.extend_from_slice(&member_count.to_le_bytes());
    arena.extend_from_slice(&tag_count.to_le_bytes());
    arena_append_meta(arena, meta);
    for &(ref_id, type_byte, role_id) in members {
        arena.extend_from_slice(&ref_id.to_le_bytes());
        arena.push(type_byte);
        arena.extend_from_slice(&role_id.to_le_bytes());
    }
    append_tags(arena, tags, ElementKind::Relation, id)?;
    Ok(offset)
}

// ---------------------------------------------------------------------------
// Iterator types
// ---------------------------------------------------------------------------

/// Iterator over tags in arena-packed binary layout.
///
/// Each tag is stored as `[key_intern_id:u32 LE][value_len:u32 LE][value_bytes]`.
/// Yields `(&str, &str)` pairs of (key, value).
pub struct CompactTagIter<'a> {
    data: &'a [u8],
    offset: usize,
    remaining: usize,
    strings: &'a StringTable,
}

impl<'a> Iterator for CompactTagIter<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let key_id = read_u32_le(self.data, self.offset);
        self.offset += 4;
        let value_len = read_u32_le(self.data, self.offset) as usize;
        self.offset += 4;
        let value_bytes = &self.data[self.offset..self.offset + value_len];
        self.offset += value_len;
        let key = self.strings.resolve(key_id);
        // The value bytes were copied from a `&str` by `append_tags`, so
        // they decode unless this walk misread the record. Still checked,
        // not `from_utf8_unchecked`: a misread is then a panic, not UB.
        let Ok(value) = std::str::from_utf8(value_bytes) else {
            arena_invariant_broken("tag value bytes are not the UTF-8 append_tags wrote")
        };
        Some((key, value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for CompactTagIter<'_> {}

/// Iterator over way node references in arena-packed binary layout.
///
/// Each ref is stored as `[ref_id:i64 LE]`. Yields `i64` values.
pub struct CompactRefIter<'a> {
    data: &'a [u8],
    offset: usize,
    remaining: usize,
}

impl Iterator for CompactRefIter<'_> {
    type Item = i64;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let val = read_i64_le(self.data, self.offset);
        self.offset += 8;
        Some(val)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for CompactRefIter<'_> {}

/// Iterator over relation members in arena-packed binary layout.
///
/// Each member is `[ref_id:i64 LE][type:u8][role_intern_id:u32 LE]` (13 bytes).
/// Yields `(MemberType, i64, &str)` tuples of (type, ref_id, role).
pub struct CompactMemberIter<'a> {
    data: &'a [u8],
    offset: usize,
    remaining: usize,
    strings: &'a StringTable,
}

impl<'a> Iterator for CompactMemberIter<'a> {
    type Item = (MemberType, i64, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let ref_id = read_i64_le(self.data, self.offset);
        self.offset += 8;
        let type_byte = self.data[self.offset];
        self.offset += 1;
        let role_id = read_u32_le(self.data, self.offset);
        self.offset += 4;
        let member_type = byte_to_member_type(type_byte);
        let role = self.strings.resolve(role_id);
        Some((member_type, ref_id, role))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for CompactMemberIter<'_> {}

// ---------------------------------------------------------------------------
// Accessor types
// ---------------------------------------------------------------------------

/// Zero-copy accessor for a node stored in the arena.
///
/// Layout: `[id:i64][lat:i32][lon:i32][tag_count:u32][meta:29B]` then tags.
pub struct CompactNodeRef<'a> {
    pub(super) data: &'a [u8],
    pub(super) strings: &'a StringTable,
}

impl<'a> CompactNodeRef<'a> {
    /// Header size: 8 (id) + 4 (lat) + 4 (lon) + 4 (tag_count) + 29 (meta) = 49 bytes.
    const HEADER_LEN: usize = NODE_META_OFF + META_LEN;
    /// Byte offset of the metadata block within the record.
    const META_OFF: usize = NODE_META_OFF;

    /// Returns the node ID.
    pub fn id(&self) -> i64 {
        read_i64_le(self.data, 0)
    }

    /// Returns the latitude in decimicrodegrees (10^-7 degrees).
    pub fn decimicro_lat(&self) -> i32 {
        read_i32_le(self.data, 8)
    }

    /// Returns the longitude in decimicrodegrees (10^-7 degrees).
    pub fn decimicro_lon(&self) -> i32 {
        read_i32_le(self.data, 12)
    }

    /// Returns the number of tags.
    pub fn tag_count(&self) -> usize {
        read_u32_le(self.data, 16) as usize
    }

    /// Returns the element metadata carried by the source OSC, or `None`
    /// when the OSC element had no metadata attributes.
    pub fn metadata(&self) -> Option<crate::write::block_builder::PartialMetadata<'a>> {
        read_meta(self.data, Self::META_OFF, self.strings)
    }

    /// Returns an iterator over the tags as `(&str, &str)` pairs.
    pub fn tags(&self) -> CompactTagIter<'a> {
        CompactTagIter {
            data: self.data,
            offset: Self::HEADER_LEN,
            remaining: self.tag_count(),
            strings: self.strings,
        }
    }
}

/// Zero-copy accessor for a way stored in the arena.
///
/// Layout: `[id:i64][ref_count:u32][tag_count:u32][meta:29B]` then refs, then tags.
pub struct CompactWayRef<'a> {
    pub(super) data: &'a [u8],
    pub(super) strings: &'a StringTable,
}

impl<'a> CompactWayRef<'a> {
    /// Header size: 8 (id) + 4 (ref_count) + 4 (tag_count) + 29 (meta) = 45 bytes.
    const HEADER_LEN: usize = WAY_META_OFF + META_LEN;
    /// Byte offset of the metadata block within the record.
    const META_OFF: usize = WAY_META_OFF;

    /// Returns the way ID.
    pub fn id(&self) -> i64 {
        read_i64_le(self.data, 0)
    }

    /// Returns the number of node references.
    pub fn ref_count(&self) -> usize {
        read_u32_le(self.data, 8) as usize
    }

    /// Returns the number of tags.
    pub fn tag_count(&self) -> usize {
        read_u32_le(self.data, 12) as usize
    }

    /// Returns the element metadata carried by the source OSC, or `None`
    /// when the OSC element had no metadata attributes.
    pub fn metadata(&self) -> Option<crate::write::block_builder::PartialMetadata<'a>> {
        read_meta(self.data, Self::META_OFF, self.strings)
    }

    /// Returns an iterator over the node references.
    pub fn refs(&self) -> CompactRefIter<'a> {
        CompactRefIter {
            data: self.data,
            offset: Self::HEADER_LEN,
            remaining: self.ref_count(),
        }
    }

    /// Returns an iterator over the tags as `(&str, &str)` pairs.
    pub fn tags(&self) -> CompactTagIter<'a> {
        let tag_offset = Self::HEADER_LEN + self.ref_count() * 8;
        CompactTagIter {
            data: self.data,
            offset: tag_offset,
            remaining: self.tag_count(),
            strings: self.strings,
        }
    }
}

/// Zero-copy accessor for a relation stored in the arena.
///
/// Layout: `[id:i64][member_count:u32][tag_count:u32][meta:29B]` then members, then tags.
pub struct CompactRelationRef<'a> {
    pub(super) data: &'a [u8],
    pub(super) strings: &'a StringTable,
}

impl<'a> CompactRelationRef<'a> {
    /// Header size: 8 (id) + 4 (member_count) + 4 (tag_count) + 29 (meta) = 45 bytes.
    const HEADER_LEN: usize = RELATION_META_OFF + META_LEN;
    /// Byte offset of the metadata block within the record.
    const META_OFF: usize = RELATION_META_OFF;

    /// Per-member size: 8 (ref_id) + 1 (type) + 4 (role_intern_id) = 13 bytes.
    const MEMBER_SIZE: usize = 13;

    /// Returns the relation ID.
    pub fn id(&self) -> i64 {
        read_i64_le(self.data, 0)
    }

    /// Returns the number of members.
    pub fn member_count(&self) -> usize {
        read_u32_le(self.data, 8) as usize
    }

    /// Returns the number of tags.
    pub fn tag_count(&self) -> usize {
        read_u32_le(self.data, 12) as usize
    }

    /// Returns the element metadata carried by the source OSC, or `None`
    /// when the OSC element had no metadata attributes.
    pub fn metadata(&self) -> Option<crate::write::block_builder::PartialMetadata<'a>> {
        read_meta(self.data, Self::META_OFF, self.strings)
    }

    /// Returns an iterator over the members as `(MemberType, i64, &str)` tuples.
    pub fn members(&self) -> CompactMemberIter<'a> {
        CompactMemberIter {
            data: self.data,
            offset: Self::HEADER_LEN,
            remaining: self.member_count(),
            strings: self.strings,
        }
    }

    /// Returns an iterator over the tags as `(&str, &str)` pairs.
    pub fn tags(&self) -> CompactTagIter<'a> {
        let tag_offset = Self::HEADER_LEN + self.member_count() * Self::MEMBER_SIZE;
        CompactTagIter {
            data: self.data,
            offset: tag_offset,
            remaining: self.tag_count(),
            strings: self.strings,
        }
    }
}
