//! Byte-level adversarial fixture primitives.
//!
//! Helpers for individual tests to inject malformed bytes into known-good
//! PBF files: reversed/overshooting indexdata ranges, truncated varints in
//! relation memids, DenseNodes with adversarial granularity. Without these
//! primitives every test would hand-roll wire-format manipulation.
//!
//! Tests construct a known-good PBF via the existing fixture writers
//! (`write_test_pbf`, `write_multi_block_test_pbf`), then call one of:
//!
//! - [`mutate_blob_header_indexdata`] - alter the BlobHeader.indexdata bytes
//! - [`mutate_blob_payload`] - alter the OSMData PrimitiveBlock bytes
//! - [`truncate_to`] - chop the file at a byte boundary
//!   (drives `cli_truncation_sweep.rs`)
//!
//! Internally we walk the wire format with a tiny varint reader. We never
//! import pbfhogg internals - these helpers stay viable across rewrites.
//! This is the shared independent framing oracle, so writer and reader bugs
//! cannot agree accidentally through the production wire decoder.
//!
//! ## PBF layout (reference)
//!
//! ```text
//! Stream = Frame*
//! Frame  = [u32 BE length L] [L bytes BlobHeader] [datasize bytes Blob]
//!
//! BlobHeader (protobuf)
//!   field 1, string  type           e.g. "OSMHeader" or "OSMData"
//!   field 2, bytes   indexdata      pbfhogg-specific, optional
//!   field 3, int32   datasize       length of the Blob bytes that follow
//!
//! Blob (protobuf)
//!   field 2, int32   raw_size       decompressed size, only when compressed
//!   oneof data
//!     field 1, bytes raw            uncompressed
//!     field 3, bytes zlib_data      zlib-compressed
//!     field 7, bytes zstd_data      zstd-compressed
//! ```
//!
//! When a payload mutation lands we re-emit the Blob as raw (uncompressed)
//! and rebuild the BlobHeader so the frame stays self-consistent.

use std::io::Read;

use flate2::read::ZlibDecoder;

/// Byte ranges of one frame in a PBF file.
///
/// Returned by [`locate_blobs`]. All offsets are absolute into the input
/// buffer, never overlapping ranges across frames.
#[derive(Debug, Clone, Copy)]
pub struct BlobLocation {
    /// First byte of the 4-byte big-endian length prefix.
    pub frame_start: usize,
    /// First byte of the BlobHeader protobuf (after the length prefix).
    pub header_start: usize,
    /// One past the last byte of the BlobHeader.
    pub header_end: usize,
    /// First byte of the Blob protobuf (== `header_end`).
    pub blob_start: usize,
    /// One past the last byte of the Blob.
    pub blob_end: usize,
}

/// Walk the PBF byte stream and return every frame's range.
///
/// Stops at the first malformed frame instead of panicking - tests that
/// truncate the file rely on this. The returned vector contains only
/// frames that were fully readable.
pub fn locate_blobs(pbf: &[u8]) -> Vec<BlobLocation> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < pbf.len() {
        if pbf.len() - pos < 4 {
            break;
        }
        let header_len =
            u32::from_be_bytes([pbf[pos], pbf[pos + 1], pbf[pos + 2], pbf[pos + 3]]) as usize;
        let header_start = pos + 4;
        let Some(header_end) = header_start.checked_add(header_len) else {
            break;
        };
        if header_end > pbf.len() {
            break;
        }
        let datasize = match parse_datasize(&pbf[header_start..header_end]) {
            Some(d) => d as usize,
            None => break,
        };
        let blob_start = header_end;
        let Some(blob_end) = blob_start.checked_add(datasize) else {
            break;
        };
        if blob_end > pbf.len() {
            break;
        }
        out.push(BlobLocation {
            frame_start: pos,
            header_start,
            header_end,
            blob_start,
            blob_end,
        });
        pos = blob_end;
    }
    out
}

/// Fully framed stream, including its consumed extent and each frame's type.
pub struct StrictFrames {
    pub extent: usize,
    pub frames: Vec<(BlobLocation, Vec<u8>)>,
}

/// Unlike the prefix-tolerant `locate_blobs`, reject incomplete framing and
/// malformed headers anywhere in the stream, including after readable frames.
pub fn locate_blobs_strict(pbf: &[u8]) -> Result<StrictFrames, &'static str> {
    let blobs = locate_blobs(pbf);
    let extent = blobs.last().map_or(0, |blob| blob.blob_end);
    if extent != pbf.len() {
        return Err("incomplete or malformed PBF frame");
    }
    let mut frames = Vec::with_capacity(blobs.len());
    for blob in blobs {
        let header = &pbf[blob.header_start..blob.header_end];
        let mut pos = 0;
        while pos < header.len() {
            let (tag, n) = read_varint(&header[pos..]).ok_or("invalid header tag")?;
            if tag >> 3 == 0 {
                return Err("invalid header field number");
            }
            pos += n;
            skip_field(header, &mut pos, tag & 7).ok_or("invalid header field")?;
        }
        let kind = read_bytes_field(header, 1).ok_or("missing frame type")?;
        frames.push((blob, kind));
    }
    Ok(StrictFrames { extent, frames })
}

/// Raw indexdata bytes for fixture contract assertions.
pub fn blob_indexdata(header: &[u8]) -> Option<&[u8]> {
    let (start, end) = locate_indexdata(header)?;
    header.get(start..end)
}

/// Mutate the BlobHeader.indexdata bytes of frame `blob_idx`.
///
/// The closure receives the raw indexdata bytes (an empty `Vec` if the
/// blob has no indexdata field) and may rewrite them freely. Use this
/// to inject reversed `min_id`/`max_id` ranges or overshooting lengths.
///
/// Returns a new PBF buffer with the change applied. The frame length
/// prefix is recomputed; the Blob payload and BlobHeader.datasize are
/// preserved verbatim. If the closure produces an empty vector and the
/// original had no indexdata field, the field stays absent; otherwise an
/// indexdata field of the new length is emitted.
/// The rebuilt header drops all fields beyond type, indexdata, datasize
/// and tagdata, including the way-member bitmap (field 5).
pub fn mutate_blob_header_indexdata(
    pbf: &[u8],
    blob_idx: usize,
    f: impl FnOnce(&mut Vec<u8>),
) -> Vec<u8> {
    let blobs = locate_blobs(pbf);
    let target = *blobs.get(blob_idx).expect("blob_idx out of range");

    let header = &pbf[target.header_start..target.header_end];
    let blob_type = read_bytes_field(header, 1).expect("BlobHeader.type missing");
    let datasize = parse_datasize(header).expect("BlobHeader.datasize missing");
    let original_indexdata = locate_indexdata(header).map(|(s, e)| header[s..e].to_vec());
    let mut indexdata = original_indexdata.clone().unwrap_or_default();
    f(&mut indexdata);
    let indexdata_for_emit = if indexdata.is_empty() && original_indexdata.is_none() {
        None
    } else {
        Some(indexdata.as_slice())
    };
    let tagdata = read_bytes_field(header, 4);
    let new_header =
        build_blob_header(&blob_type, indexdata_for_emit, datasize, tagdata.as_deref());

    splice_frame(
        pbf,
        target,
        &new_header,
        &pbf[target.blob_start..target.blob_end],
    )
}

/// A copy of `pbf` whose frame `blob_idx` carries `tagdata` as its
/// BlobHeader field 4 (one occurrence), type, indexdata, datasize and payload
/// unchanged. For forging stored tag indexes the writer never produces.
/// The rebuilt header drops all fields beyond type, indexdata, datasize
/// and tagdata, including the way-member bitmap (field 5).
pub fn replace_blob_header_tagdata(pbf: &[u8], blob_idx: usize, tagdata: &[u8]) -> Vec<u8> {
    let blobs = locate_blobs(pbf);
    let target = *blobs.get(blob_idx).expect("blob_idx out of range");
    let header = &pbf[target.header_start..target.header_end];
    let blob_type = read_bytes_field(header, 1).expect("BlobHeader.type missing");
    let datasize = parse_datasize(header).expect("BlobHeader.datasize missing");
    let indexdata = locate_indexdata(header).map(|(s, e)| header[s..e].to_vec());
    let new_header = build_blob_header(&blob_type, indexdata.as_deref(), datasize, Some(tagdata));
    splice_frame(
        pbf,
        target,
        &new_header,
        &pbf[target.blob_start..target.blob_end],
    )
}

/// A copy of `pbf` whose frame `blob_idx` has `fields`, encoded protobuf
/// fields, appended to its BlobHeader; everything else is unchanged.
pub fn append_to_blob_header(pbf: &[u8], blob_idx: usize, fields: &[u8]) -> Vec<u8> {
    let blobs = locate_blobs(pbf);
    let target = *blobs.get(blob_idx).expect("blob_idx out of range");
    let mut header = pbf[target.header_start..target.header_end].to_vec();
    header.extend_from_slice(fields);
    splice_frame(
        pbf,
        target,
        &header,
        &pbf[target.blob_start..target.blob_end],
    )
}

/// A copy of `pbf` whose frame `blob_idx` has no BlobHeader field of the numbers
/// in `fields`; everything else is unchanged.
pub fn strip_blob_header_fields(pbf: &[u8], blob_idx: usize, fields: &[u64]) -> Vec<u8> {
    let blobs = locate_blobs(pbf);
    let target = *blobs.get(blob_idx).expect("blob_idx out of range");
    let header = without_fields(&pbf[target.header_start..target.header_end], fields);
    splice_frame(
        pbf,
        target,
        &header,
        &pbf[target.blob_start..target.blob_end],
    )
}

/// The BlobHeader field 4 (tagdata) bytes of frame `blob_idx`; `None` when
/// the frame does not exist or carries no tagdata.
pub fn blob_header_tagdata(pbf: &[u8], blob_idx: usize) -> Option<Vec<u8>> {
    let target = *locate_blobs(pbf).get(blob_idx)?;
    read_bytes_field(&pbf[target.header_start..target.header_end], 4)
}

/// A copy of `pbf` whose frame `blob_idx` claims the ID range
/// `min_id..=max_id` (and, with `count`, that element count) in its
/// indexdata, everything else in the claim and the frame unchanged. For
/// forging a well-formed false range on an honestly indexed blob.
pub fn forge_indexdata_range(
    pbf: &[u8],
    blob_idx: usize,
    min_id: i64,
    max_id: i64,
    count: Option<u64>,
) -> Vec<u8> {
    mutate_blob_header_indexdata(pbf, blob_idx, |ix| {
        assert!(ix.len() >= 26, "frame {blob_idx} carries no indexdata");
        ix[2..10].copy_from_slice(&min_id.to_le_bytes());
        ix[10..18].copy_from_slice(&max_id.to_le_bytes());
        if let Some(count) = count {
            ix[18..26].copy_from_slice(&count.to_le_bytes());
        }
    })
}

/// Mutate the decompressed OSMData/OSMHeader payload of frame `blob_idx`.
///
/// The closure receives the raw protobuf bytes of the inner message
/// (PrimitiveBlock for OSMData blobs, HeaderBlock for OSMHeader blobs)
/// and may rewrite them freely. Use this to truncate varints inside a
/// relation's memids field or splice in adversarial DenseNodes
/// granularity values.
///
/// Returns a new PBF buffer with the change applied. The frame is
/// re-emitted with the payload as a raw (uncompressed) Blob, and the
/// BlobHeader.datasize and frame length prefix are recomputed. The
/// indexdata and tagdata fields are preserved verbatim - tests that need
/// to mutate indexdata use [`mutate_blob_header_indexdata`].
///
/// Preserving them verbatim across a payload rewrite is the point, not an
/// oversight: it is how a fixture ends up with sidecar metadata that no
/// longer describes its own payload, which is exactly the file
/// `check --index` exists to catch.
///
/// **Scope.** This helper is byte-level: the inner protobuf encoding
/// produced by the original `BlockBuilder` is preserved unchanged.
/// pbfhogg's parser accepts one unpacked value for a repeated scalar
/// field and refuses several (see `CORRECTNESS.md` "Repeated scalar
/// fields: one non-empty wire occurrence"), but `mutate_blob_payload`
/// cannot exercise that edge case
/// on its own: the closure receives bytes that are already
/// packed-encoded by the fixture writer, so chopping or splicing them
/// keeps them packed. A future test that needs to inject non-packed
/// entries needs a separate primitive (or hand-rolled protobuf
/// emission) that re-encodes the inner fields.
pub fn mutate_blob_payload(pbf: &[u8], blob_idx: usize, f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let blobs = locate_blobs(pbf);
    let target = *blobs.get(blob_idx).expect("blob_idx out of range");

    let blob = &pbf[target.blob_start..target.blob_end];
    let mut payload = decompress_blob(blob).expect("decompress fixture blob");
    f(&mut payload);
    let new_blob = emit_blob_raw(&payload);

    let header = &pbf[target.header_start..target.header_end];
    let blob_type = read_bytes_field(header, 1).expect("BlobHeader.type missing");
    let indexdata = locate_indexdata(header).map(|(s, e)| header[s..e].to_vec());
    let tagdata = read_bytes_field(header, 4);
    let new_size = u32::try_from(new_blob.len()).expect("blob fits in u32 datasize");
    let new_header = build_blob_header(
        &blob_type,
        indexdata.as_deref(),
        new_size,
        tagdata.as_deref(),
    );

    splice_frame(pbf, target, &new_header, &new_blob)
}

/// Set the continuation bit on the last byte of relation
/// `relation_idx`'s memids field (PrimitiveBlock -> PrimitiveGroup ->
/// Relation -> field 9). After mutation, a strict varint walk over
/// memids hits a hanging-continuation `read_varint` past the field's
/// length-delimited boundary and fails.
///
/// Pins `wire_rewrite::count_varints_strict`: a heuristic count of
/// continuation-bit-clear bytes silently undercounts here (the
/// terminator we just flipped no longer registers), letting the
/// downstream decode loop run with a wrong member count. The strict
/// walk catches it at the boundary.
///
/// Plain truncation (chopping bytes off memids) is not enough for
/// fixtures whose memids deltas all encode in a single byte: chopping
/// drops a complete varint cleanly, and the rewriter's downstream
/// count-vs-types mismatch check fires first instead. A continuation
/// flip is the minimal mutation that singles out
/// `count_varints_strict` regardless of varint sizes in the fixture.
///
/// Panics if `blob_idx` is out of range, the target relation has no
/// memids field, or memids is empty.
pub fn set_relation_memids_terminator_continuation(
    pbf: &[u8],
    blob_idx: usize,
    relation_idx: usize,
) -> Vec<u8> {
    mutate_blob_payload(pbf, blob_idx, |payload| {
        let off = find_relation_memids_last_byte_offset(payload, relation_idx)
            .expect("relation_idx out of range, target relation missing memids, or memids empty");
        debug_assert_eq!(
            payload[off] & 0x80,
            0,
            "memids last byte already has continuation bit set; fixture is malformed",
        );
        payload[off] |= 0x80;
    })
}

/// Chop the PBF at a byte offset.
///
/// Returns `pbf[..len.min(pbf.len())]` as an owned vector. Used by
/// `cli_truncation_sweep.rs` to drive every command against every
/// truncation boundary of a known-good fixture.
pub fn truncate_to(pbf: &[u8], len: usize) -> Vec<u8> {
    pbf[..len.min(pbf.len())].to_vec()
}

/// One raw frame: length prefix, a `BlobHeader` naming `blob_type` and
/// declaring the body's size, then `body` verbatim. A `blob_type` other than
/// `OSMHeader` and `OSMData` makes the extension frame a newer producer
/// could write; a `body` that is not a `Blob` message makes it opaque.
pub fn raw_frame(blob_type: &str, body: &[u8]) -> Vec<u8> {
    fn varint(out: &mut Vec<u8>, mut value: usize) {
        while value >= 0x80 {
            out.push(u8::try_from(value & 0x7f).expect("seven bits") | 0x80);
            value >>= 7;
        }
        out.push(u8::try_from(value).expect("seven bits"));
    }
    let mut header = vec![0x0a];
    varint(&mut header, blob_type.len());
    header.extend_from_slice(blob_type.as_bytes());
    header.push(0x18);
    varint(&mut header, body.len());
    let mut frame = u32::try_from(header.len())
        .expect("len")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&header);
    frame.extend_from_slice(body);
    frame
}

/// Overwrite the last member type of relation `relation_idx` (PrimitiveBlock
/// -> PrimitiveGroup -> Relation -> packed field 10) with `raw_type`, in
/// place. The writers refuse to encode a type outside `Relation.MemberType`
/// (node, way, relation), so this is how a fixture gets the unknown member
/// type a newer or broken producer could write. Both values are one-byte
/// varints, so the field length is unchanged.
///
/// Panics if `blob_idx` is out of range, the relation is missing or has no
/// members, or either type is not a one-byte varint.
pub fn set_relation_last_member_type(
    pbf: &[u8],
    blob_idx: usize,
    relation_idx: usize,
    raw_type: u8,
) -> Vec<u8> {
    assert!(raw_type < 0x80, "raw_type must be a one-byte varint");
    mutate_blob_payload(pbf, blob_idx, |payload| {
        let off = find_relation_field_last_byte_offset(payload, relation_idx, 10)
            .expect("relation_idx out of range or target relation has no member types");
        assert!(
            payload[off] < 0x80 && (off == 0 || payload[off - 1] < 0x80),
            "the last member type is not a one-byte varint; fixture is not as expected",
        );
        payload[off] = raw_type;
    })
}

// ---------------------------------------------------------------------------
// Internal helpers (varint, protobuf scan, blob (de)compression).
// ---------------------------------------------------------------------------

/// Walk PrimitiveBlock -> PrimitiveGroup -> Relation[idx] -> memids
/// (field 9) and return the absolute offset of the last byte of memids
/// content within `payload`. Returns None on any structural mismatch
/// (target not found, missing memids, or empty memids).
fn find_relation_memids_last_byte_offset(payload: &[u8], target_rel_idx: usize) -> Option<usize> {
    find_relation_field_last_byte_offset(payload, target_rel_idx, 9)
}

/// Offset of the last byte of length-delimited `field` in relation
/// `target_rel_idx`.
fn find_relation_field_last_byte_offset(
    payload: &[u8],
    target_rel_idx: usize,
    field: u64,
) -> Option<usize> {
    let mut rel_count = 0_usize;
    let mut pos = 0;
    while pos < payload.len() {
        let (tag, np) = read_varint(&payload[pos..])?;
        let (block_field, wire) = (tag >> 3, tag & 7);
        pos += np;
        if block_field == 2 && wire == 2 {
            // PrimitiveGroup
            let (group_len_u64, gn) = read_varint(&payload[pos..])?;
            let group_start = pos + gn;
            let group_end = group_start.checked_add(usize::try_from(group_len_u64).ok()?)?;
            if group_end > payload.len() {
                return None;
            }
            if let Some(off) = scan_group_for_relation_field(
                payload,
                group_start,
                group_end,
                &mut rel_count,
                target_rel_idx,
                field,
            ) {
                return Some(off);
            }
            pos = group_end;
        } else {
            skip_field(payload, &mut pos, wire)?;
        }
    }
    None
}

fn scan_group_for_relation_field(
    payload: &[u8],
    group_start: usize,
    group_end: usize,
    rel_count: &mut usize,
    target_rel_idx: usize,
    field: u64,
) -> Option<usize> {
    let mut gpos = group_start;
    while gpos < group_end {
        let (gtag, gn) = read_varint(&payload[gpos..])?;
        let (gfield, gwire) = (gtag >> 3, gtag & 7);
        gpos += gn;
        if gfield == 4 && gwire == 2 {
            // Relation
            let (rel_len_u64, rn) = read_varint(&payload[gpos..])?;
            let rel_start = gpos + rn;
            let rel_end = rel_start.checked_add(usize::try_from(rel_len_u64).ok()?)?;
            if rel_end > group_end {
                return None;
            }
            if *rel_count == target_rel_idx {
                return scan_relation_for_field(payload, rel_start, rel_end, field);
            }
            *rel_count += 1;
            gpos = rel_end;
        } else {
            skip_field(payload, &mut gpos, gwire)?;
        }
    }
    None
}

fn scan_relation_for_field(
    payload: &[u8],
    rel_start: usize,
    rel_end: usize,
    field: u64,
) -> Option<usize> {
    let mut rpos = rel_start;
    while rpos < rel_end {
        let (rtag, rn) = read_varint(&payload[rpos..])?;
        let (rfield, rwire) = (rtag >> 3, rtag & 7);
        rpos += rn;
        if rfield == field && rwire == 2 {
            let (field_len_u64, mn) = read_varint(&payload[rpos..])?;
            let field_start = rpos + mn;
            let field_end = field_start.checked_add(usize::try_from(field_len_u64).ok()?)?;
            if field_end > rel_end || field_end == field_start {
                return None;
            }
            return Some(field_end - 1);
        }
        skip_field(payload, &mut rpos, rwire)?;
    }
    None
}

fn splice_frame(pbf: &[u8], target: BlobLocation, new_header: &[u8], new_blob: &[u8]) -> Vec<u8> {
    let header_len_be = u32::try_from(new_header.len())
        .expect("BlobHeader fits in u32")
        .to_be_bytes();
    let mut out = Vec::with_capacity(
        pbf.len() + new_header.len() + new_blob.len() - (target.blob_end - target.frame_start),
    );
    out.extend_from_slice(&pbf[..target.frame_start]);
    out.extend_from_slice(&header_len_be);
    out.extend_from_slice(new_header);
    out.extend_from_slice(new_blob);
    out.extend_from_slice(&pbf[target.blob_end..]);
    out
}

/// Validate the entire header and detect the tagdata bytes field.
pub fn header_has_tagdata(header: &[u8]) -> Option<bool> {
    let mut pos = 0;
    let mut found = false;
    while pos < header.len() {
        let (tag, n) = read_varint(&header[pos..])?;
        pos += n;
        if tag >> 3 == 0 {
            return None;
        }
        found |= tag >> 3 == 4 && tag & 7 == 2;
        skip_field(header, &mut pos, tag & 7)?;
    }
    Some(found)
}

pub(crate) fn read_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for (i, &b) in buf.iter().enumerate() {
        if i >= 10 || (i == 9 && b > 1) {
            return None;
        }
        value |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Some((value, i + 1));
        }
        shift += 7;
    }
    None
}

pub(crate) fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        let byte = u8::try_from(value & 0x7F).expect("masked to 7 bits") | 0x80;
        out.push(byte);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final byte fits in u8"));
}

/// Scan a protobuf message and return the next field's tag bytes consumed
/// alongside any wire-typed body. Returns `(field_number, wire_type, body_end_pos)`
/// for field, advancing `pos` past the body.
fn skip_field(buf: &[u8], pos: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => {
            let (_, n) = read_varint(&buf[*pos..])?;
            *pos += n;
        }
        1 => *pos = pos.checked_add(8)?,
        2 => {
            let (len, n) = read_varint(&buf[*pos..])?;
            *pos += n;
            let len_us = usize::try_from(len).ok()?;
            *pos = pos.checked_add(len_us)?;
        }
        5 => *pos = pos.checked_add(4)?,
        _ => return None,
    }
    if *pos > buf.len() {
        return None;
    }
    Some(())
}

fn parse_datasize(header: &[u8]) -> Option<u32> {
    let mut pos = 0;
    while pos < header.len() {
        let (tag, np) = read_varint(&header[pos..])?;
        let field = tag >> 3;
        let wire = tag & 7;
        pos += np;
        if field == 3 && wire == 0 {
            let (val, _) = read_varint(&header[pos..])?;
            return u32::try_from(val).ok();
        }
        skip_field(header, &mut pos, wire)?;
    }
    None
}

/// True for an `OSMData` blob header with no indexdata field (field 2).
pub fn is_unindexed_data_blob(header: &[u8]) -> bool {
    read_bytes_field(header, 1).as_deref() == Some(b"OSMData".as_slice())
        && locate_indexdata(header).is_none()
}

fn locate_indexdata(header: &[u8]) -> Option<(usize, usize)> {
    let mut pos = 0;
    while pos < header.len() {
        let (tag, np) = read_varint(&header[pos..])?;
        let field = tag >> 3;
        let wire = tag & 7;
        pos += np;
        if field == 2 && wire == 2 {
            let (len, n) = read_varint(&header[pos..])?;
            let start = pos + n;
            let len_us = usize::try_from(len).ok()?;
            let end = start.checked_add(len_us)?;
            return Some((start, end));
        }
        skip_field(header, &mut pos, wire)?;
    }
    None
}

pub fn read_bytes_field(msg: &[u8], target_field: u64) -> Option<Vec<u8>> {
    let mut pos = 0;
    while pos < msg.len() {
        let (tag, np) = read_varint(&msg[pos..])?;
        let field = tag >> 3;
        let wire = tag & 7;
        pos += np;
        if field == target_field && wire == 2 {
            let (len, n) = read_varint(&msg[pos..])?;
            let start = pos + n;
            let len_us = usize::try_from(len).ok()?;
            let end = start.checked_add(len_us)?;
            return Some(msg[start..end].to_vec());
        }
        skip_field(msg, &mut pos, wire)?;
    }
    None
}

/// `msg` with every occurrence of the fields in `drop` removed, the other
/// fields' bytes kept as they are, in order.
pub fn without_fields(msg: &[u8], drop: &[u64]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < msg.len() {
        let start = pos;
        let (tag, n) = read_varint(&msg[pos..]).expect("field tag");
        pos += n;
        skip_field(msg, &mut pos, tag & 7).expect("field body");
        if !drop.contains(&(tag >> 3)) {
            out.extend_from_slice(&msg[start..pos]);
        }
    }
    out
}

/// The decompressed payload of a Blob message (raw, zlib or zstd).
pub fn decompress_blob(blob: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0;
    let mut data: Option<(u64, Vec<u8>)> = None;
    while pos < blob.len() {
        let (tag, np) = read_varint(&blob[pos..]).ok_or("bad blob tag")?;
        let field = tag >> 3;
        let wire = tag & 7;
        pos += np;
        match (field, wire) {
            (1, 2) | (3, 2) | (7, 2) => {
                let (len, n) = read_varint(&blob[pos..]).ok_or("bad blob data length")?;
                pos += n;
                let len_us = usize::try_from(len).map_err(|e| e.to_string())?;
                let end = pos.checked_add(len_us).ok_or("blob data overflow")?;
                if end > blob.len() {
                    return Err("blob data range exceeds blob".into());
                }
                data = Some((field, blob[pos..end].to_vec()));
                pos = end;
            }
            _ => {
                skip_field(blob, &mut pos, wire).ok_or("malformed blob")?;
            }
        }
    }
    let (field, bytes) = data.ok_or("blob has no data field")?;
    match field {
        1 => Ok(bytes),
        3 => {
            let mut out = Vec::new();
            ZlibDecoder::new(&bytes[..])
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
            Ok(out)
        }
        7 => zstd::stream::decode_all(&bytes[..]).map_err(|e| e.to_string()),
        other => Err(format!("unsupported Blob data field {other}")),
    }
}

fn emit_blob_raw(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x0A);
    write_varint(
        &mut out,
        u64::try_from(payload.len()).expect("payload len fits in u64"),
    );
    out.extend_from_slice(payload);
    out
}

/// Emit a BlobHeader carrying type (field 1), optional indexdata (field 2),
/// datasize (field 3) and optional tagdata (field 4).
///
/// tagdata is emitted because the mutators are used to build fixtures for
/// `check --index`, whose whole subject is the relationship between a blob's
/// payload and the sidecar metadata in its header. A helper that dropped field
/// 4 on every rewrite could only ever produce files with no tag index, so the
/// tagdata half of the verifier would have been untestable end to end.
fn build_blob_header(
    blob_type: &[u8],
    indexdata: Option<&[u8]>,
    datasize: u32,
    tagdata: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x0A);
    write_varint(
        &mut out,
        u64::try_from(blob_type.len()).expect("type len fits in u64"),
    );
    out.extend_from_slice(blob_type);
    if let Some(ix) = indexdata {
        out.push(0x12);
        write_varint(
            &mut out,
            u64::try_from(ix.len()).expect("indexdata len fits in u64"),
        );
        out.extend_from_slice(ix);
    }
    out.push(0x18);
    write_varint(&mut out, u64::from(datasize));
    if let Some(td) = tagdata {
        out.push(0x22);
        write_varint(
            &mut out,
            u64::try_from(td.len()).expect("tagdata len fits in u64"),
        );
        out.extend_from_slice(td);
    }
    out
}
