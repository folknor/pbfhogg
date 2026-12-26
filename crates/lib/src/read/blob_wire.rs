//! Blob-level protobuf wire-format parsers: `BlobHeader` and `Blob` message
//! envelopes plus the typed classification of the blob payload. The rest of
//! blob handling (decompression, iterators, high-level APIs) lives in the
//! sibling `blob` and `decompress` modules.

use std::io::{self, Read};

use bytes::Bytes;
use protohoggr::{WIRE_32BIT, WIRE_64BIT, WireError};

use super::wire::{Cursor, WIRE_LEN, WIRE_VARINT, read_int32};
use super::wire_schema::{blob, blob_header};

use crate::blob_meta::{BlobIndex, INDEX_SIZE, INDEX_SIZE_V1, TagIndex, WireIndexdata};
use crate::error::{BlobError, Error, Result, new_blob_error, new_wire_error};

/// Blob type parsed from BlobHeader, avoiding per-blob String allocation.
///
/// OSM PBF files use exactly two blob types: `"OSMHeader"` and `"OSMData"`.
/// Unknown types are preserved as `String` for forward compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BlobKind {
    OsmHeader,
    OsmData,
    Unknown(String),
}

/// A declared `BlobHeader.datasize` that frames a body: present, positive
/// and below [`MAX_BLOB_DATASIZE`]. Only [`WireBlobHeader::parse`] builds
/// one, so every frame a reader walks has a body of at least one byte.
///
/// `datasize` is a required field and a serialized `Blob` always carries a
/// payload field, so an absent or zero size is never a real frame: it is a
/// header-only frame that every consumer skipping unknown types, every raw
/// walk and every header walk would accept as an empty body, while a full
/// decode refuses it as an empty blob. libosmium (`decode_blob_header`)
/// refuses both, for every blob type; so does pbfhogg, extension blobs
/// included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DataSize(std::num::NonZeroU32);

impl DataSize {
    /// Validate a decoded int32 datasize, or `None` when the field was absent.
    fn validate(size: Option<i32>) -> Result<Self> {
        let Some(size) = size else {
            return Err(new_wire_error("BlobHeader has no datasize field"));
        };
        let positive = match u32::try_from(size).map(std::num::NonZeroU32::new) {
            Ok(Some(positive)) => positive,
            Ok(None) | Err(_) => return Err(new_blob_error(BlobError::InvalidDataSize { size })),
        };
        // Reject an oversized declared datasize before any caller allocates,
        // reads or skips the payload. `MAX_BLOB_MESSAGE_SIZE` caps the
        // decompressed block only after the compressed body is in memory, so
        // without this a hostile datasize drives an outsized allocation.
        if u64::from(positive.get()) >= MAX_BLOB_DATASIZE {
            return Err(new_blob_error(BlobError::DataSizeTooBig {
                size: u64::from(positive.get()),
            }));
        }
        Ok(Self(positive))
    }

    /// The size in bytes. Fits `i32` and `usize` (below the 32 MiB cap).
    pub(crate) fn get(self) -> u32 {
        self.0.get()
    }

    /// The size as a buffer length.
    pub(crate) fn len(self) -> usize {
        self.0.get() as usize
    }

    #[cfg(test)]
    pub(crate) fn for_tests(size: u32) -> Self {
        let size = i32::try_from(size).unwrap_or_else(|e| panic!("{e}"));
        Self::validate(Some(size)).unwrap_or_else(|e| panic!("{e}"))
    }
}

/// Parsed BlobHeader from protobuf wire format.
///
/// Fields: type (string, field 1), indexdata (bytes, field 2), datasize
/// (int32, field 3), tagdata (bytes, field 4), and waymembers (bytes, field 5).
#[derive(Clone, Debug)]
pub(crate) struct WireBlobHeader {
    pub blob_type: BlobKind,
    pub datasize: DataSize,
    pub unrecognised_indexdata_len: Option<usize>,
    /// Blob-level index in the fixed-size reader carrier: a 42-byte v2/v3
    /// field, or a 26-byte v1 field zero-padded. Built only by
    /// [`crate::blob_meta::classify_wire_indexdata`], which refuses a field
    /// whose length disagrees with its version byte, so the padding can never
    /// be read as data. `None` also when the field occurred twice with data.
    pub indexdata: Option<[u8; INDEX_SIZE]>,
    /// Whether field 2 was present and non-empty on the wire, *regardless* of
    /// whether its length was one this crate recognises.
    ///
    /// Every read path collapses an unrecognised-length indexdata to
    /// `indexdata: None` and treats the blob as unindexed, which is the safe
    /// direction for a reader but erases the distinction a *verifier* needs:
    /// "this blob makes no claim" and "this blob makes a claim I cannot read"
    /// are different facts about the file, and `check --index` must be able to
    /// tell them apart. Only `parse_indexdata` parses can set this; a parse
    /// that skips field 2 leaves it `false`.
    pub indexdata_present: bool,
    /// Per-blob tag key index (BlobHeader field 4). Variable-length.
    pub tagdata: Option<Box<[u8]>>,
    /// Whether field 4 was present and non-empty on the wire, even when a
    /// duplicate occurrence left `tagdata` as `None`. The tagdata twin of
    /// `indexdata_present`, for the same verifier-versus-reader reason:
    /// passthrough consumers copy `tagdata` into the headers they write, so
    /// a duplicate must reach them as `None` rather than placeholder bytes,
    /// while `check --index` must still see the malformed claim. Only
    /// `parse_tagdata` parses can set this.
    pub tagdata_present: bool,
    /// Per-blob way-member payload (BlobHeader field 5), as it is on the
    /// wire: its last occurrence, which can be empty or malformed.
    pub waymembers: Option<Box<[u8]>>,
}

impl WireBlobHeader {
    pub(crate) fn index(&self) -> Option<BlobIndex> {
        self.indexdata
            .as_ref()
            .and_then(|data| BlobIndex::deserialize(data))
    }

    pub(crate) fn tag_index(&self) -> Option<TagIndex> {
        self.tagdata
            .as_ref()
            .and_then(|data| TagIndex::deserialize(data))
    }

    /// Parse a BlobHeader from raw protobuf bytes.
    ///
    /// When `parse_tagdata` is `false`, field 4 (tagdata) is skipped instead of
    /// allocated. Most read paths don't need tagdata - only tag-filtered reads
    /// and merge/sort passthrough use it.
    ///
    /// When `parse_indexdata` is `false`, field 2 (indexdata) is skipped instead
    /// of copied. Hot read paths that never call `Blob::index()` (e.g.
    /// `par_map_reduce`, unfiltered pipeline) can skip the 42-byte per-blob copy,
    /// unless the walk is armed against a partially indexed input, which
    /// passes `true` here for its own observation and drops the result.
    ///
    /// The retention flags decide copy versus skip and nothing else: a
    /// field with the wrong wire type is handled the same way whether or
    /// not it is retained, so one header is accepted or refused the same way
    /// by every caller. A wrong-typed `type` or `datasize` is refused; a
    /// wrong-typed indexdata, tagdata or waymembers is skipped as an unknown
    /// field (see the check in the loop for why).
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn parse(
        data: &[u8],
        parse_tagdata: bool,
        parse_indexdata: bool,
        parse_waymembers: bool,
    ) -> Result<Self> {
        use super::wire::Cursor;
        let mut cursor = Cursor::new(data);
        let mut blob_type = BlobKind::Unknown(String::new());
        let mut datasize: Option<i32> = None;
        let mut indexdata: Option<[u8; INDEX_SIZE]> = None;
        let mut indexdata_present = false;
        let mut unrecognised_indexdata_len = None;
        let mut tagdata: Option<Box<[u8]>> = None;
        let mut tagdata_present = false;
        let mut waymembers: Option<Box<[u8]>> = None;

        while let Some((field, wire_type)) = cursor.read_tag()? {
            // The schema table is shared with the verbatim header strippers
            // (`write/framing.rs`), so a strip removes exactly the
            // occurrences this parser reads as the field.
            if blob_header::wire_type(field).is_some_and(|w| w != wire_type) {
                // Deliberate asymmetry, ruled 2026-10-26. `type` and
                // `datasize` are what frame the blob; without them the next
                // frame boundary is unknowable, so a wrong wire type there
                // is refused. The optional fields (indexdata, tagdata,
                // waymembers) are skipped as unknown fields instead:
                // - protobuf says a field whose wire type does not match
                //   the schema is treated as an unknown field;
                // - libosmium's decode_blob_header skips them the same way,
                //   so refusing would reject files osmium reads;
                // - tagdata (4) and waymembers (5) are pbfhogg extensions,
                //   so another producer may legitimately reuse those
                //   numbers with another type;
                // - a skipped indexdata leaves the blob unindexed
                //   (`indexdata_present` stays false), the safe direction
                //   for a reader.
                // The rule lives here, in the one parser, so every read path
                // and the header walk agree whatever fields they retain.
                if matches!(field, blob_header::TYPE | blob_header::DATASIZE) {
                    return Err(new_wire_error(
                        "BlobHeader type is length-delimited and datasize is a varint; \
                         the blob cannot be framed otherwise",
                    ));
                }
                cursor.skip_field(wire_type)?;
                continue;
            }
            match field {
                blob_header::TYPE => {
                    // type: string (len-delimited)
                    let bytes = cursor.read_len_delimited()?;
                    blob_type = match bytes {
                        b"OSMHeader" => BlobKind::OsmHeader,
                        b"OSMData" => BlobKind::OsmData,
                        _ => BlobKind::Unknown(
                            String::from_utf8(bytes.to_vec())
                                .map_err(|_| new_wire_error("invalid UTF-8 in BlobHeader type"))?,
                        ),
                    };
                }
                blob_header::INDEXDATA if parse_indexdata => {
                    // indexdata: bytes (len-delimited). The length and version
                    // checks live in `blob_meta`, next to the format.
                    //
                    // An empty occurrence contributes nothing. A second
                    // non-empty occurrence is two claims about one blob;
                    // protobuf would keep the last, a reader stopping early
                    // the first, and no choice is safe for both, so the blob
                    // gets none - sticky, so a third occurrence cannot
                    // restore one. `indexdata_present` stays set, which is
                    // how `check --index` sees the malformed claim.
                    let bytes = cursor.read_len_delimited()?;
                    if !bytes.is_empty() {
                        if indexdata_present {
                            indexdata = None;
                        } else {
                            match crate::blob_meta::classify_wire_indexdata(bytes) {
                                WireIndexdata::Carrier(carrier) => indexdata = Some(carrier),
                                WireIndexdata::UnrecognisedLength(len) => {
                                    unrecognised_indexdata_len = Some(len);
                                }
                                // A 26-byte field claiming the 42-byte layout
                                // (or the reverse): zero padding would read as
                                // a real bbox. Not an index; not a length
                                // problem either, so no length warning.
                                WireIndexdata::VersionLengthMismatch => {}
                            }
                        }
                        indexdata_present = true;
                    }
                }
                blob_header::DATASIZE => {
                    // Validate before narrowing: otherwise 2^32 + N aliases
                    // to N and moves the next frame boundary. Sign-extended
                    // negative int32 values remain intact for the size guard.
                    // The range checks run after the loop, on the value
                    // protobuf keeps (the last occurrence).
                    datasize = Some(super::wire::read_int32(
                        &mut cursor,
                        "BlobHeader.datasize exceeds int32",
                    )?);
                }
                blob_header::TAGDATA if parse_tagdata => {
                    // tagdata: per-blob tag key index (len-delimited). Same
                    // duplicate rule as indexdata: a second non-empty
                    // occurrence leaves the blob with no tag index, sticky.
                    //
                    // `tagdata_present` stays set, which is how `check --index`
                    // sees the malformed claim; passthrough users still receive
                    // None, never malformed placeholder bytes.
                    let bytes = cursor.read_len_delimited()?;
                    if !bytes.is_empty() {
                        tagdata = if tagdata_present {
                            None
                        } else {
                            Some(bytes.into())
                        };
                        tagdata_present = true;
                    }
                }
                blob_header::WAYMEMBERS if parse_waymembers => {
                    // waymembers: WayMembers-v1 bitmap incl. preamble
                    // (len-delimited). Protobuf's singular `bytes`: the last
                    // occurrence is the payload, an empty one included
                    // (ADR-0007), as for Way field 20. Not the rule of the
                    // two indexes above, which a reader can do without: under
                    // the declaration "no payload" is no neutral answer. An
                    // empty one is malformed, which `Blob::way_members_checked`
                    // refuses and the public accessors read as no bitmap.
                    waymembers = Some(cursor.read_len_delimited()?.into());
                }
                _ => cursor.skip_field(wire_type)?,
            }
        }

        // `type` is a required field. A header that omits it (or carries an
        // empty string) is not a valid frame descriptor, but it parses to
        // `Unknown("")`, which every consumer skips as an unrecognised blob
        // type - so garbage would read as clean success. Checked before the
        // datasize, so a header missing both reports the type.
        // Rejecting here covers every frame decoder at one site.
        if matches!(&blob_type, BlobKind::Unknown(s) if s.is_empty()) {
            return Err(new_wire_error("BlobHeader has no type field"));
        }
        // The size guards run here, before the frame walk's header-position
        // rule: a header with both faults reports its size.
        let datasize = DataSize::validate(datasize)?;

        Ok(WireBlobHeader {
            blob_type,
            datasize,
            indexdata,
            indexdata_present,
            unrecognised_indexdata_len,
            tagdata,
            tagdata_present,
            waymembers,
        })
    }
}

/// Compressed data variant in a Blob.
#[derive(Clone, Debug)]
pub(crate) enum BlobData {
    Raw(Bytes),
    Zlib(Bytes),
    Zstd(Bytes),
}

/// A `Blob` carrying more than one of `raw` / `zlib_data` / `zstd_data`.
///
/// The three payload fields are mutually exclusive by construction: they are
/// three encodings of one payload, not three payloads. A blob carrying two of
/// them has no defined content, and the crate's two Blob parsers used to
/// disagree about which one won - `WireBlob::parse` was last-field-wins, while
/// `decompress_blob_raw_into` returned on the first `raw` field it saw, so one
/// adversarial blob decoded to two different blocks depending on which read
/// path reached it. Picking a winner would enshrine that ambiguity; rejecting
/// removes it, and costs a conforming writer nothing.
///
/// Repeating a non-repeated protobuf scalar is legal wire encoding with
/// last-one-wins semantics, so such a blob is unusual rather than provably
/// corrupt, and a file carrying one used to read successfully here. No known
/// writer produces one: libosmium's PBF output builder emits exactly one
/// payload field per blob, chosen by a switch on the compression mode. The
/// reference *reader* does tolerate the shape, and with a third policy again -
/// it returns immediately on `raw` and otherwise keeps the last compressed
/// field - which is the argument for rejecting rather than for copying it. The
/// message names the offending fields because a user hitting this has to know
/// what to look for in a file they did not write.
pub(crate) fn multiple_payload_fields() -> crate::error::Error {
    new_wire_error(
        "Blob carries more than one of the mutually exclusive payload fields \
         raw, zlib_data, lzma_data, OBSOLETE_bzip2_data, lz4_data and \
         zstd_data. They are alternative encodings of \
         one payload, so a blob with two of them has no defined content and is \
         rejected rather than guessed at. Re-fetch or re-encode the file with a \
         conforming writer, and report the bug to whatever produced it.",
    )
}

/// Cross-check a `Blob.raw_size` against the payload length actually produced.
///
/// An absent declaration is legal. Both writers omit `raw_size` on raw blobs.
/// If declared, the size must match for raw, zlib and zstd payloads.
///
/// libosmium returns a raw payload without comparing its length to
/// `raw_size`. For zlib it sizes the output buffer to `raw_size` before
/// calling `uncompress`. An undersized declaration fails with
/// `Z_BUF_ERROR`, while an oversized one can yield a buffer padded with
/// trailing zeros. This check rejects both mismatches.
pub(crate) fn check_raw_size(declared: Option<i32>, actual: usize) -> Result<()> {
    match declared {
        Some(d) if i64::from(d) != i64::try_from(actual).unwrap_or(i64::MAX) => {
            Err(new_wire_error(
                "Blob raw_size disagrees with the payload that came out of it. \
                 raw_size declares the decompressed length, so a mismatch means \
                 the payload is truncated, padded, or not what the writer \
                 intended, and the block is rejected rather than decoded from a \
                 length nothing agrees on. Re-fetch or re-encode the file.",
            ))
        }
        _ => Ok(()),
    }
}

/// The decodable payload encodings of a `Blob`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PayloadKind {
    Raw,
    Zlib,
    Zstd,
}

/// A `Blob` envelope, borrowed: the payload's encoding and bytes, and the
/// declared `raw_size`. The one parser of the `Blob` message, shared by the
/// owned [`WireBlob`], direct decompression and blob payload comparison, so
/// an envelope that does not parse is refused by every route. What follows
/// the parse differs: the decoding routes also decompress and cross-check
/// `raw_size`, the comparison does neither.
pub(crate) struct BlobEnvelope<P> {
    pub payload: Option<(PayloadKind, P)>,
    pub raw_size: Option<i32>,
}

impl<'a> BlobEnvelope<&'a [u8]> {
    /// Parse a serialized `Blob`.
    ///
    /// Fields are recognised by number and wire type together. An
    /// occurrence of a known number with another supported wire type is an
    /// unknown field and is skipped, as protobuf specifies and as
    /// libosmium's `decode_blob` does: a varint on field 1 is not a raw
    /// payload, and a length-delimited field 2 is not a `raw_size`. Reading
    /// it in the schema's form instead would reinterpret bytes across real
    /// field boundaries. An invalid wire type (6, 7) or a group (3, 4) is
    /// refused by `skip_field`.
    ///
    /// All six payload fields of the schema's oneof count as payloads,
    /// empty or not, so two of them are refused as
    /// [`multiple_payload_fields`] whatever their order. A lone lzma, bzip2
    /// or lz4 payload is refused as unsupported once the walk is complete,
    /// so a duplicate gets the duplicate verdict first.
    pub fn parse(input: &'a [u8]) -> Result<Self> {
        parse_envelope(&mut Cursor::new(input))
    }
}

const RAW_SIZE_OVERFLOW: &str = "Blob.raw_size exceeds int32";

/// The same envelope walk either borrows payload bytes or advances over them.
trait BlobFields {
    type Payload;
    type Error: From<Error>;

    fn tag(&mut self) -> std::result::Result<Option<(u32, u32)>, Self::Error>;
    fn payload(&mut self) -> std::result::Result<Self::Payload, Self::Error>;
    fn raw_size(&mut self) -> std::result::Result<i32, Self::Error>;
    fn skip_field(&mut self, wire_type: u32) -> std::result::Result<(), Self::Error>;
}

impl<'a> BlobFields for Cursor<'a> {
    type Payload = &'a [u8];
    type Error = Error;

    fn tag(&mut self) -> Result<Option<(u32, u32)>> {
        Ok(self.read_tag()?)
    }

    fn payload(&mut self) -> Result<Self::Payload> {
        Ok(self.read_len_delimited()?)
    }

    fn raw_size(&mut self) -> Result<i32> {
        read_int32(self, RAW_SIZE_OVERFLOW)
    }

    fn skip_field(&mut self, wire_type: u32) -> Result<()> {
        Ok(Cursor::skip_field(self, wire_type)?)
    }
}

fn parse_envelope<C: BlobFields>(
    cursor: &mut C,
) -> std::result::Result<BlobEnvelope<C::Payload>, C::Error> {
    let mut payload = None;
    let mut raw_size = None;
    while let Some((field, wire_type)) = cursor.tag()? {
        match (field, wire_type) {
            (
                blob::RAW
                | blob::ZLIB_DATA
                | blob::LZMA_DATA
                | blob::OBSOLETE_BZIP2_DATA
                | blob::LZ4_DATA
                | blob::ZSTD_DATA,
                WIRE_LEN,
            ) => {
                let bytes = cursor.payload()?;
                if payload.is_some() {
                    return Err(multiple_payload_fields().into());
                }
                payload = Some((field, bytes));
            }
            (blob::RAW_SIZE, WIRE_VARINT) => raw_size = Some(cursor.raw_size()?),
            _ => cursor.skip_field(wire_type)?,
        }
    }

    let payload = match payload {
        None => None,
        Some((blob::RAW, bytes)) => Some((PayloadKind::Raw, bytes)),
        Some((blob::ZLIB_DATA, bytes)) => Some((PayloadKind::Zlib, bytes)),
        Some((blob::ZSTD_DATA, bytes)) => Some((PayloadKind::Zstd, bytes)),
        Some((field, _)) => return Err(unsupported_compression(field).into()),
    };
    Ok(BlobEnvelope { payload, raw_size })
}

pub(crate) type BodySkip<R> = fn(&mut R, u64) -> io::Result<bool>;

enum BodyError {
    Wire(Error),
    Io(io::Error),
}

impl From<Error> for BodyError {
    fn from(error: Error) -> Self {
        Self::Wire(error)
    }
}

/// A streaming envelope parser bounded to the declared frame body.
/// Seekable inputs read the wire fields and skip the values they can ignore.
/// Other inputs read into the pipeline's reused scratch, bounded to this body.
pub(crate) struct BlobBody<'a, R> {
    source: &'a mut R,
    skip: Option<BodySkip<R>>,
    scratch: &'a mut [u8],
    buffered: std::ops::Range<usize>,
    unread: usize,
}

impl<'a, R: Read> BlobBody<'a, R> {
    pub(crate) fn new(
        source: &'a mut R,
        size: usize,
        skip: Option<BodySkip<R>>,
        scratch: &'a mut [u8],
    ) -> Self {
        Self {
            source,
            skip,
            scratch,
            buffered: 0..0,
            unread: size,
        }
    }

    /// Finish the whole body even when parsing finds an invalid field. The
    /// original body read reported I/O errors before envelope errors.
    pub(crate) fn validate(mut self) -> io::Result<Result<()>> {
        match parse_envelope(&mut self) {
            Ok(_) => Ok(Ok(())),
            Err(BodyError::Io(error)) => Err(error),
            Err(BodyError::Wire(error)) => {
                self.discard(self.remaining())?;
                Ok(Err(error))
            }
        }
    }

    fn remaining(&self) -> usize {
        self.unread + self.buffered.len()
    }

    fn refill(&mut self, limit: usize) -> io::Result<()> {
        let n = limit.min(self.scratch.len());
        assert!(n > 0 && n <= self.unread && self.buffered.is_empty());
        self.source.read_exact(&mut self.scratch[..n])?;
        self.unread -= n;
        self.buffered = 0..n;
        Ok(())
    }

    fn discard(&mut self, mut len: usize) -> io::Result<()> {
        assert!(len <= self.remaining());
        if len == 0 {
            return Ok(());
        }
        if let Some(skip) = self.skip {
            if !skip(self.source, len as u64)? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.unread -= len;
            return Ok(());
        }
        while len != 0 {
            if self.buffered.is_empty() {
                self.refill(len)?;
            }
            let n = len.min(self.buffered.len());
            self.buffered.start += n;
            len -= n;
        }
        Ok(())
    }

    fn byte(&mut self) -> std::result::Result<u8, BodyError> {
        if self.remaining() == 0 {
            return Err(Error::from(WireError::TruncatedVarint).into());
        }
        if self.skip.is_some() {
            let mut byte = [0];
            self.source.read_exact(&mut byte).map_err(BodyError::Io)?;
            self.unread -= 1;
            return Ok(byte[0]);
        }
        if self.buffered.is_empty() {
            self.refill(self.unread).map_err(BodyError::Io)?;
        }
        let byte = self.scratch[self.buffered.start];
        self.buffered.start += 1;
        Ok(byte)
    }

    /// Read one encoded varint (ten bytes maximum), then let the slice cursor
    /// apply the same overflow and type checks it applies to a retained body.
    fn decode_varint<T>(
        &mut self,
        decode: impl FnOnce(&mut Cursor<'_>) -> Result<T>,
    ) -> std::result::Result<T, BodyError> {
        let mut bytes = [0; 10];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = self.byte()?;
            if *byte < 0x80 {
                return Ok(decode(&mut Cursor::new(&bytes[..=i]))?);
            }
        }
        Ok(decode(&mut Cursor::new(&bytes))?)
    }

    fn discard_field(&mut self, len: u64, error: WireError) -> std::result::Result<(), BodyError> {
        let len = usize::try_from(len)
            .ok() // ok-deliberate: past usize is the same refusal as past the body
            .filter(|&len| len <= self.remaining())
            .ok_or_else(|| Error::from(error))?;
        self.discard(len).map_err(BodyError::Io)
    }
}

impl<R: Read> BlobFields for BlobBody<'_, R> {
    type Payload = ();
    type Error = BodyError;

    fn tag(&mut self) -> std::result::Result<Option<(u32, u32)>, BodyError> {
        if self.remaining() == 0 {
            return Ok(None);
        }
        self.decode_varint(|cursor| Ok(cursor.read_tag()?))
    }

    fn payload(&mut self) -> std::result::Result<(), BodyError> {
        let len = self.decode_varint(|cursor| Ok(cursor.read_varint()?))?;
        self.discard_field(len, WireError::LengthPastEnd)
    }

    fn raw_size(&mut self) -> std::result::Result<i32, BodyError> {
        self.decode_varint(|cursor| read_int32(cursor, RAW_SIZE_OVERFLOW))
    }

    fn skip_field(&mut self, wire_type: u32) -> std::result::Result<(), BodyError> {
        match wire_type {
            WIRE_VARINT => {
                // Like Cursor::skip_varint, only look for a terminator.
                while self.byte()? >= 0x80 {}
                Ok(())
            }
            WIRE_64BIT => self.discard_field(8, WireError::TruncatedFixed64),
            WIRE_LEN => self.payload(),
            WIRE_32BIT => self.discard_field(4, WireError::TruncatedFixed32),
            _ => Err(Error::from(WireError::UnknownWireType).into()),
        }
    }
}

fn unsupported_compression(field: u32) -> crate::error::Error {
    new_wire_error(match field {
        blob::LZMA_DATA => {
            "Blob payload is lzma_data, an unsupported compression; only raw, \
             zlib_data and zstd_data payloads decode"
        }
        blob::OBSOLETE_BZIP2_DATA => {
            "Blob payload is OBSOLETE_bzip2_data, an unsupported compression; \
             only raw, zlib_data and zstd_data payloads decode"
        }
        _ => {
            "Blob payload is lz4_data, an unsupported compression; only raw, \
             zlib_data and zstd_data payloads decode"
        }
    })
}

/// Parsed Blob envelope from protobuf wire format.
///
/// Fields: raw (bytes, field 1), raw_size (int32, field 2),
/// zlib_data (bytes, field 3), zstd_data (bytes, field 7). Parsed by
/// [`BlobEnvelope::parse`].
#[derive(Clone, Debug)]
pub(crate) struct WireBlob {
    pub data: Option<BlobData>,
    pub raw_size: Option<i32>,
}

impl WireBlob {
    /// Parse a Blob from `Bytes`, preserving zero-copy slices for compressed data.
    ///
    /// The returned `BlobData` variants hold `Bytes` slices of the input, so
    /// decompressors get zero-copy access to the compressed payload.
    pub fn parse(input: &Bytes) -> Result<Self> {
        let envelope = BlobEnvelope::parse(input)?;
        // `slice_ref` shares the input's buffer; an empty payload stays
        // `Some`, so a present empty payload is still distinct from none.
        let data = envelope.payload.map(|(kind, slice)| {
            let payload = input.slice_ref(slice);
            match kind {
                PayloadKind::Raw => BlobData::Raw(payload),
                PayloadKind::Zlib => BlobData::Zlib(payload),
                PayloadKind::Zstd => BlobData::Zstd(payload),
            }
        });
        Ok(WireBlob {
            data,
            raw_size: envelope.raw_size,
        })
    }

    /// Parse a Blob from `&[u8]`, copying the input internally.
    /// Test-only: production code decoding from a borrowed slice goes
    /// through `decompress_blob_raw_into`, which parses the same envelope without
    /// the copy; callers already holding `Bytes` use `parse`.
    #[cfg(test)]
    pub fn parse_slice(data: &[u8]) -> Result<Self> {
        let bytes = Bytes::copy_from_slice(data);
        Self::parse(&bytes)
    }

    /// Returns the declared `raw_size` as a `usize` capacity hint for buffer
    /// pre-allocation, or 0 if absent or negative.
    ///
    /// Clamped to [`MAX_BLOB_MESSAGE_SIZE`]. `raw_size` is a producer-declared
    /// `int32` from the wire, so a corrupt or hostile blob can declare
    /// up to 2 GiB and drive the pre-decompression `Vec::reserve` into an
    /// outsized allocation ahead of every guard that runs during inflation. No
    /// legitimate blob decompresses past the cap, so a larger hint is a lie and
    /// clamping costs a truthful writer nothing.
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    pub fn estimated_capacity(&self) -> usize {
        (self.raw_size.unwrap_or(0).max(0) as usize).min(MAX_BLOB_MESSAGE_SIZE as usize)
    }
}

/// Maximum allowed `BlobHeader` size in bytes.
/// Compile-time constant per the PBF spec. Uses `const` (not `static`) so the value
/// is inlined at each use site with no memory address or indirection overhead.
pub const MAX_BLOB_HEADER_SIZE: u64 = 64 * 1024;

/// Where a blob header was read, for diagnostics that name it. Either part
/// may be unknown: a bare `Read` has no path, a non-seekable stream no offset.
#[derive(Clone, Copy, Default)]
pub(crate) struct BlobSite<'a> {
    pub(crate) source: Option<&'a std::path::Path>,
    /// Byte offset of the frame's length prefix in the input.
    pub(crate) offset: Option<u64>,
}

impl std::fmt::Display for BlobSite<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(source) = self.source {
            write!(f, " in {}", source.display())?;
        }
        if let Some(offset) = self.offset {
            write!(f, " at byte offset {offset}")?;
        }
        Ok(())
    }
}

/// Report, once per invocation, a `BlobHeader.indexdata` whose length this
/// crate does not recognise. The wire lengths are not version numbers: v1 is
/// [`INDEX_SIZE_V1`] bytes while v2 and v3 are both [`INDEX_SIZE`]. A new
/// version need not add a length; the version/length consistency check lives
/// in blob_meta.
pub(crate) fn warn_unrecognised_indexdata(
    diagnostics: &crate::host::Diagnostics,
    invocation: &crate::host::Invocation,
    len: usize,
    site: BlobSite<'_>,
) {
    // Cold, and a nested entry under whatever admits the walk, so never
    // refused there; a sealed invocation reports nothing.
    let Ok(call) = invocation.call() else {
        return;
    };
    crate::host::diag_once!(
        diagnostics,
        &call,
        Warning,
        "indexdata.unrecognised_length",
        "BlobHeader.indexdata has an unrecognised length ({len} bytes; \
         expected {INDEX_SIZE_V1} or {INDEX_SIZE}){site} - blob index ignored, reads fall back \
         to full decode. Further occurrences are not reported."
    );
}

/// Maximum allowed uncompressed `Blob` content size in bytes.
/// Compile-time constant per the PBF spec. Uses `const` (not `static`) so the value
/// is inlined at each use site with no memory address or indirection overhead.
pub const MAX_BLOB_MESSAGE_SIZE: u64 = 32 * 1024 * 1024;

/// Maximum accepted declared `BlobHeader.datasize` in bytes: 32 MiB, equal to
/// [`MAX_BLOB_MESSAGE_SIZE`].
///
/// `datasize` is the on-wire length of the serialized (usually compressed)
/// `Blob` message that follows the header - the byte count a reader
/// preallocates and reads *before* any decompression happens.
/// `MAX_BLOB_MESSAGE_SIZE` caps the *decompressed* block content, but that
/// guard only fires after the compressed body has already been read into
/// memory, so a hostile or corrupt `datasize` can drive an arbitrarily large
/// pre-decompression allocation ahead of it. This cap rejects the declared
/// size before that allocation.
///
/// This value is not a written format limit. The OSM PBF spec caps the
/// *uncompressed* block at 32 MiB and the `BlobHeader` message at 64 KiB, but
/// defines no ceiling on the serialized-`Blob` `datasize`. The bound here is
/// the *de facto interoperability limit*: the reference reader (OSM-binary,
/// `FileBlockHead`) applies a single 32 MiB `MAX_BODY_SIZE` directly to
/// `BlobHeader.datasize` and rejects anything at or above it. We mirror that
/// reader exactly, so pbfhogg accepts no declared size above what the
/// reference reader accepts. A consequence worth stating: a blob carrying its content
/// uncompressed in the `raw` field at exactly the 32 MiB content cap serializes
/// to a few bytes over 32 MiB (protobuf field tags, the length prefix, and the
/// `raw_size` hint), so it too is rejected by the reference reader -
/// interoperable files cannot carry such a blob.
///
/// The two constants denote different things - a decompressed-content cap and a
/// declared-datasize cap - but coincide at 32 MiB because the reference reader
/// enforces one number on both fields. Defined as an alias of
/// `MAX_BLOB_MESSAGE_SIZE` rather than a bare literal to keep that relationship
/// explicit.
pub const MAX_BLOB_DATASIZE: u64 = MAX_BLOB_MESSAGE_SIZE;

// Tests use `unwrap()` throughout because panicking is the correct failure mode
// for unit tests. See the note in `blob.rs`'s test module for the rationale and
// the crate-wide `unwrap_used = "deny"` exemption.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
mod tests {
    use super::{BlobKind, MAX_BLOB_DATASIZE, WireBlobHeader};
    use crate::error::{BlobError, ErrorKind};

    /// `header_bytes` framed and read by the frame walk the header walks and
    /// raw passthrough use (tagdata and indexdata kept), with no known path:
    /// the header parse plus every guard the walk applies to it.
    #[allow(clippy::type_complexity)]
    fn parse_blob_header_with_index(
        header_bytes: &[u8],
        diagnostics: &crate::host::Diagnostics,
    ) -> crate::error::Result<(
        BlobKind,
        usize,
        Option<[u8; crate::blob_meta::INDEX_SIZE]>,
        bool,
        Option<Box<[u8]>>,
        bool,
    )> {
        use crate::frame::{Frames, HeaderFields};
        let mut frame = (header_bytes.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(header_bytes);
        let mut frames = Frames::new(std::io::Cursor::new(frame), Some(0), HeaderFields::INDEXES);
        frames.set_diagnostics(diagnostics.clone());
        let header = frames
            .next_header()?
            .ok_or_else(|| crate::error::Error::internal("a framed header read as EOF"))?;
        let h = header.header;
        Ok((
            h.blob_type,
            header.data_size,
            h.indexdata,
            h.indexdata_present,
            h.tagdata,
            h.tagdata_present,
        ))
    }

    /// Hand-encode a minimal BlobHeader protobuf (`OSMData` type + a chosen
    /// datasize) so a test can drive `parse_blob_header_with_index` with a
    /// declared datasize that no legitimate writer would produce. The payload
    /// itself is never written - the funnel guard rejects the declared size
    /// before any payload read, which is exactly the property under test.
    fn header_with_datasize(datasize: u64) -> Vec<u8> {
        let mut h = Vec::new();
        // Field 1 (type): tag 0x0A, len 7, "OSMData".
        h.push(0x0A);
        h.push(7);
        h.extend_from_slice(b"OSMData");
        // Field 3 (datasize): tag 0x18, LEB128 varint.
        h.push(0x18);
        let mut v = datasize;
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            h.push(byte);
            if v == 0 {
                break;
            }
        }
        h
    }

    /// The largest legal declared datasize (one below the cap) parses cleanly
    /// and reports its size; the cap value itself is rejected with the typed
    /// `DataSizeTooBig` error before any allocation. The guard is strict
    /// (`>=`), matching the sibling `MAX_BLOB_HEADER_SIZE` / `HeaderTooBig`
    /// contract.
    #[test]
    fn datasize_at_or_over_cap_is_rejected() {
        // One below the cap: accepted, size flows through unchanged.
        let max_legal = MAX_BLOB_DATASIZE - 1;
        let (_, data_size, _, _, _, _) = parse_blob_header_with_index(
            &header_with_datasize(max_legal),
            &crate::host::Diagnostics::discard(),
        )
        .unwrap();
        assert_eq!(data_size as u64, max_legal);

        // Exactly at the cap: rejected.
        let err = parse_blob_header_with_index(
            &header_with_datasize(MAX_BLOB_DATASIZE),
            &crate::host::Diagnostics::discard(),
        )
        .unwrap_err();
        match err.kind() {
            ErrorKind::Blob(BlobError::DataSizeTooBig { size }) => {
                assert_eq!(*size, MAX_BLOB_DATASIZE);
            }
            other => panic!("expected DataSizeTooBig, got {other:?}"),
        }

        // Comfortably over the cap: also rejected, and the surfaced size is the
        // declared value verbatim (the guard is `>=`, not `==`).
        let over = MAX_BLOB_DATASIZE + 4096;
        let err = parse_blob_header_with_index(
            &header_with_datasize(over),
            &crate::host::Diagnostics::discard(),
        )
        .unwrap_err();
        match err.kind() {
            ErrorKind::Blob(BlobError::DataSizeTooBig { size }) => {
                assert_eq!(*size, over);
            }
            other => panic!("expected DataSizeTooBig, got {other:?}"),
        }
    }

    #[test]
    fn datasize_overflow_cannot_alias_a_small_frame_length() {
        for value in [1_u64 << 31, (1_u64 << 32) + 100, 0xffff_fffe_ffff_ffff] {
            let bytes = header_with_datasize(value);
            // Both the bare parser and the frame walk must refuse the
            // original value before reading a body.
            let err = WireBlobHeader::parse(&bytes, false, false, false).unwrap_err();
            assert!(
                err.to_string()
                    .contains("BlobHeader.datasize exceeds int32")
            );
            let err = parse_blob_header_with_index(&bytes, &crate::host::Diagnostics::discard())
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("BlobHeader.datasize exceeds int32")
            );
        }
    }

    /// A wrong-typed `type` or `datasize` is refused under every combination
    /// of retention flags, so a header walk and a `BlobReader` agree on the
    /// frame. A wrong-typed indexdata, tagdata or waymembers is skipped as an
    /// unknown field under every combination, leaving the blob unindexed.
    #[test]
    fn wrong_wire_type_framing_fields_refused_optional_fields_skipped() {
        let valid = header_with_datasize(10);
        // (field 2, varint), (field 4, varint), (field 5, varint).
        let skipped_fields: [&[u8]; 3] = [&[0x10, 0x01], &[0x20, 0x01], &[0x28, 0x01]];
        for skipped in skipped_fields {
            let mut bytes = valid.clone();
            bytes.extend_from_slice(skipped);
            for flags in 0..8u8 {
                let (tagdata, indexdata, waymembers) =
                    (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                let parsed = WireBlobHeader::parse(&bytes, tagdata, indexdata, waymembers)
                    .unwrap_or_else(|e| panic!("{skipped:02x?} flags {flags:03b}: {e}"));
                assert!(!parsed.indexdata_present);
                assert!(parsed.indexdata.is_none());
                assert!(!parsed.tagdata_present);
                assert!(parsed.tagdata.is_none());
                assert!(parsed.waymembers.is_none());
            }
            assert!(
                parse_blob_header_with_index(&bytes, &crate::host::Diagnostics::discard()).is_ok(),
                "{skipped:02x?} must be skipped by the header walk's parser"
            );
        }
        // (field 1, varint) and (field 3, length-delimited).
        let bad_fields: [&[u8]; 2] = [&[0x08, 0x01], &[0x1A, 0x01, 0x05]];
        for bad in bad_fields {
            let mut bytes = valid.clone();
            bytes.extend_from_slice(bad);
            for flags in 0..8u8 {
                let (tagdata, indexdata, waymembers) =
                    (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                crate::test_support::assert_err_kind!(
                    WireBlobHeader::parse(&bytes, tagdata, indexdata, waymembers),
                    crate::ErrorKind::WireFormat { msg } if msg.contains("type is length-delimited and datasize is a varint"),
                    "{bad:02x?} with flags {flags:03b} must be refused"
                );
            }
            crate::test_support::assert_err_kind!(
                parse_blob_header_with_index(&bytes, &crate::host::Diagnostics::discard()),
                crate::ErrorKind::WireFormat { msg } if msg.contains("type is length-delimited and datasize is a varint"),
                "{bad:02x?} must be refused by the header walk's parser"
            );
        }
        // An unknown field keeps its old treatment: skipped whatever its type.
        let mut unknown = valid;
        unknown.extend_from_slice(&[0x30, 0x01, 0x3A, 0x01, 0x00]);
        assert!(WireBlobHeader::parse(&unknown, true, true, true).is_ok());
        assert!(WireBlobHeader::parse(&unknown, false, false, false).is_ok());
    }

    #[test]
    fn sign_extended_negative_datasize_reaches_the_negative_size_guard() {
        for (wire, expected) in [(u64::MAX, -1), (0xffff_ffff_8000_0000, i32::MIN)] {
            let bytes = header_with_datasize(wire);
            let err = WireBlobHeader::parse(&bytes, false, false, false).unwrap_err();
            assert!(matches!(
                err.kind(),
                ErrorKind::Blob(BlobError::InvalidDataSize { size }) if *size == expected
            ));
            let err = parse_blob_header_with_index(&bytes, &crate::host::Diagnostics::discard())
                .unwrap_err();
            assert!(matches!(
                err.kind(),
                ErrorKind::Blob(BlobError::InvalidDataSize { size }) if *size == expected
            ));
        }
    }

    /// `datasize` is required and frames a body: an absent field and an
    /// explicit zero are both refused, for a known type and an extension
    /// type alike (libosmium refuses both too). The last occurrence wins, as
    /// protobuf says, so a later valid size supersedes an earlier zero.
    #[test]
    fn absent_or_zero_datasize_is_refused() {
        for kind in [&b"OSMData"[..], b"OSMHeader", b"x-extension"] {
            let mut absent = vec![0x0A, kind.len() as u8];
            absent.extend_from_slice(kind);
            let err = WireBlobHeader::parse(&absent, true, true, true).unwrap_err();
            assert!(err.to_string().contains("no datasize"), "{err}");

            let mut zero = absent.clone();
            zero.extend_from_slice(&[0x18, 0x00]);
            let err = WireBlobHeader::parse(&zero, true, true, true).unwrap_err();
            assert!(
                matches!(
                    err.kind(),
                    ErrorKind::Blob(BlobError::InvalidDataSize { size: 0 })
                ),
                "{err}"
            );

            let mut superseded = zero;
            superseded.extend_from_slice(&[0x18, 0x05]);
            let parsed = WireBlobHeader::parse(&superseded, true, true, true).unwrap();
            assert_eq!(parsed.datasize.get(), 5);
        }
    }

    /// A tiny, ordinary datasize is unaffected - the guard only trips at the
    /// cap, so well-formed blobs parse exactly as before.
    #[test]
    fn small_datasize_parses_normally() {
        let (blob_type, data_size, _, _, _, _) = parse_blob_header_with_index(
            &header_with_datasize(1234),
            &crate::host::Diagnostics::discard(),
        )
        .unwrap();
        assert_eq!(blob_type, BlobKind::OsmData);
        assert_eq!(data_size, 1234);
    }

    /// A `BlobHeader` with no `type` field is rejected by the header parse,
    /// which the frame walk runs on every frame.
    ///
    /// `type` is required by the format, but an absent (or empty) one used to
    /// parse to `BlobKind::Unknown("")`, which every consumer skips as an
    /// unrecognised blob type - so a garbage frame read as clean success with
    /// no output.
    ///
    /// An unknown but non-empty type stays acceptable: forward compatibility
    /// with future blob types is a property of the format, and conflating
    /// "a type this build does not know" with "no type at all" would break it.
    #[test]
    fn blob_header_without_a_type_field_is_rejected() {
        // Field 3 (datasize) = 100, and nothing else. A structurally valid
        // protobuf message that is not a valid frame descriptor.
        let no_type = vec![0x18, 100];
        let err = parse_blob_header_with_index(&no_type, &crate::host::Diagnostics::discard())
            .unwrap_err();
        assert!(
            matches!(
                err.kind(),
                ErrorKind::WireFormat {
                    msg: "BlobHeader has no type field"
                }
            ),
            "a typeless BlobHeader must be a wire-format error"
        );

        // An empty type string is the same defect spelled differently.
        let empty_type = vec![0x0A, 0x00, 0x18, 100];
        crate::test_support::assert_err_kind!(
            parse_blob_header_with_index(&empty_type, &crate::host::Diagnostics::discard()),
            crate::ErrorKind::WireFormat {
                msg: "BlobHeader has no type field"
            },
            "an empty type string must be rejected too"
        );

        // A completely empty header - what a zero-length frame decodes to.
        crate::test_support::assert_err_kind!(
            parse_blob_header_with_index(&[], &crate::host::Diagnostics::discard()),
            crate::ErrorKind::Blob(crate::BlobError::InvalidHeaderSize),
            "an empty header must be rejected"
        );

        // An unrecognised but non-empty type still parses, so the check has not
        // cost the format its forward compatibility.
        let future_type = vec![0x0A, 0x06, b'O', b'S', b'M', b'F', b'o', b'o', 0x18, 100];
        let (blob_type, data_size, _, _, _, _) =
            parse_blob_header_with_index(&future_type, &crate::host::Diagnostics::discard())
                .expect("an unknown but named blob type must still parse");
        assert_eq!(blob_type, BlobKind::Unknown("OSMFoo".to_string()));
        assert_eq!(data_size, 100);
    }

    /// `OSMData` header carrying the given field-2 and field-4 occurrences.
    fn header_with_fields(indexdata: &[Vec<u8>], tagdata: &[Vec<u8>]) -> Vec<u8> {
        let mut h = vec![0x0A, 7];
        h.extend_from_slice(b"OSMData");
        for field in indexdata {
            h.push(0x12);
            h.push(field.len() as u8);
            h.extend_from_slice(field);
        }
        for field in tagdata {
            h.push(0x22);
            h.push(field.len() as u8);
            h.extend_from_slice(field);
        }
        h.extend_from_slice(&[0x18, 100]);
        h
    }

    /// A node index of the given version in a field of `len` bytes, with an
    /// honest ID range; bytes past 26 are zero.
    fn node_index_field(version: u8, len: usize) -> Vec<u8> {
        let mut f = vec![0u8; len];
        f[0] = version;
        f[1] = 0; // node
        f[2..10].copy_from_slice(&1i64.to_le_bytes());
        f[10..18].copy_from_slice(&5i64.to_le_bytes());
        f[18..26].copy_from_slice(&5u64.to_le_bytes());
        f
    }

    fn parse(h: &[u8]) -> WireBlobHeader {
        WireBlobHeader::parse(h, true, true, false).unwrap()
    }

    /// Field 5 is protobuf's singular `bytes`: the last length-delimited
    /// occurrence is the payload, an empty one included, and an occurrence of
    /// another wire type is another field.
    #[test]
    fn the_last_waymembers_occurrence_is_the_payload() {
        const VALID: &[u8] = &[0x2A, 3, 0x01, 1, 0x01];
        const OTHER: &[u8] = &[0x2A, 3, 0x01, 1, 0x00];
        const EMPTY: &[u8] = &[0x2A, 0];
        const VARINT: &[u8] = &[0x28, 1];
        for (fields, want) in [
            (&[][..], None),
            (&[VALID], Some(&VALID[2..])),
            (&[EMPTY], Some(&[][..])),
            (&[VALID, EMPTY], Some(&[])),
            (&[EMPTY, VALID], Some(&VALID[2..])),
            (&[OTHER, VALID], Some(&VALID[2..])),
            (&[VALID, VARINT], Some(&VALID[2..])),
        ] {
            let mut bytes = header_with_datasize(10);
            for field in fields {
                bytes.extend_from_slice(field);
            }
            let parsed = WireBlobHeader::parse(&bytes, false, false, true).unwrap();
            assert_eq!(parsed.waymembers.as_deref(), want, "{fields:02x?}");
        }
    }

    /// A 26-byte field whose version byte says v3 used to be padded
    /// to 42 bytes and read back with the bbox `(0, 0, 0, 0)` - under v3 a
    /// real box at Null Island, so a spatial filter skipped the blob for any
    /// region away from (0, 0).
    #[test]
    fn a_short_field_claiming_the_long_layout_is_not_an_index() {
        for version in [0x02u8, 0x03] {
            let h = parse(&header_with_fields(&[node_index_field(version, 26)], &[]));
            assert!(
                h.indexdata.is_none(),
                "v{version} in 26 bytes must not be read"
            );
            assert!(
                h.indexdata_present,
                "but it is a claim check --index must see"
            );
            assert!(
                h.unrecognised_indexdata_len.is_none(),
                "26 is a known length"
            );
        }
        // The reverse mismatch: a v1 index padded out to 42 bytes on the wire.
        let h = parse(&header_with_fields(&[node_index_field(0x01, 42)], &[]));
        assert!(h.indexdata.is_none());
        assert!(h.indexdata_present);
    }

    /// Passing counterpart: honest v1 and v3 fields still read, and the v1
    /// carrier's zero padding is never taken as a bbox.
    #[test]
    fn honest_v1_and_v3_fields_still_read() {
        let h = parse(&header_with_fields(&[node_index_field(0x01, 26)], &[]));
        let index = crate::blob_meta::BlobIndex::deserialize(&h.indexdata.unwrap()).unwrap();
        assert_eq!((index.min_id, index.max_id, index.count), (1, 5, 5));
        assert!(
            index.bbox.is_none(),
            "v1 has no bbox; the padding is not one"
        );

        let v3 = crate::blob_meta::BlobIndex::deserialize(&node_index_field(0x03, 42))
            .unwrap()
            .serialize();
        let h = parse(&header_with_fields(&[v3.to_vec()], &[]));
        assert!(h.indexdata.is_some());
    }

    /// Two non-empty indexdata occurrences are two claims; the blob gets
    /// neither, and a third occurrence does not bring one back.
    #[test]
    fn duplicate_indexdata_is_no_index() {
        let a = node_index_field(0x01, 26);
        let h = parse(&header_with_fields(&[a.clone(), a.clone()], &[]));
        assert!(h.indexdata.is_none());
        assert!(h.indexdata_present);
        let h = parse(&header_with_fields(&[a.clone(), a.clone(), a.clone()], &[]));
        assert!(h.indexdata.is_none());

        // An empty occurrence contributes nothing, in either position.
        let h = parse(&header_with_fields(&[Vec::new(), a, Vec::new()], &[]));
        assert!(h.indexdata.is_some());
    }

    #[test]
    fn tagdata_presence_survives_duplicates_but_not_empty_occurrences() {
        let t = vec![1, 0, 0];
        for (fields, present, usable) in [
            (vec![], false, false),
            (vec![vec![]], false, false),
            (vec![vec![], t.clone(), vec![]], true, true),
            (vec![t.clone(), t.clone()], true, false),
            (vec![t.clone(), t.clone(), t.clone()], true, false),
        ] {
            let bytes = header_with_fields(&[], &fields);
            let (_, _, _, _, tagdata, seen) =
                parse_blob_header_with_index(&bytes, &crate::host::Diagnostics::discard()).unwrap();
            assert_eq!(seen, present);
            assert_eq!(tagdata.is_some(), usable);
            let skipped = WireBlobHeader::parse(&bytes, false, true, false).unwrap();
            assert!(!skipped.tagdata_present);
            assert!(skipped.tagdata.is_none());
        }
    }

    #[test]
    fn duplicate_tagdata_is_no_tagdata() {
        let t = vec![0x01u8, 0x00, 0x00];
        let h = parse(&header_with_fields(&[], &[t.clone(), t.clone(), t.clone()]));
        assert!(h.tagdata.is_none());
        let h = parse(&header_with_fields(&[], &[Vec::new(), t.clone()]));
        assert_eq!(h.tagdata.as_deref(), Some(t.as_slice()));
    }
}
