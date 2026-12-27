//! On-disk format definitions for the reverse geocoding index.
//!
//! All records use little-endian byte order and manual serialization (no
//! `#[repr(C)]` transmutation) to avoid alignment padding issues.
//!
//! This module is the authoritative on-disk format definition: the record
//! layouts below (magic bytes, header, and the per-file records) are the
//! format. It also owns how records are found: a whole record file, a
//! fixed-count span of records at a byte offset, and the length-prefixed
//! entry lists, all read through [`Table`], whose list framing is
//! [`ListCount`] and [`list_byte_len`]. The reader and the builder both reach
//! mapped record files through the crate-internal `Records`, and the
//! builder's pass 3 scratch record is defined here too, outside the index.

use crate::coord_fmt::e7_to_deg;

/// Magic bytes for the index header: `GIDX`.
pub const HEADER_MAGIC: [u8; 4] = *b"GIDX";

/// Current format version. Version 3 widens `AdminCell.entries_offset` and
/// `AdminPolygon.vertex_offset` from u32 to u64; version 4 stores
/// `strings.bin` entries length-prefixed instead of NUL-terminated (see
/// [`read_pool_string`]); version 5 adds `AddrPoint.place_offset`
/// (`addr:place`), `InterpWay.parent_kind`, and the numeric-step
/// `interpolation_type` values; version 6 replaces the header's u16 admin
/// vertex budget with the f32 `admin_tolerance_m` in bytes 12..16; version 7
/// records the input PBF's whole-file XXH3-128 and size in header bytes
/// 64..88, so every index a reader accepts carries its input's identity (a
/// version 6 index's zero bytes there would be indistinguishable from a
/// recorded digest); version 8 stores the input header's replication
/// sequence and timestamp verbatim as signed i64 values with a presence flag
/// each (header bytes 88..112), where version 7 kept a u32 sequence and a u64
/// timestamp at bytes 24..36 that could not say "absent" and wrapped a
/// negative timestamp; version 9 makes the admin cell lists a binding cover
/// (see [`AdminEntry`]): the reader consults only the query's own admin cell
/// and accepts an interior-flagged entry without a point-in-polygon test,
/// where version 8 and earlier only carried the flag as a hint; version 10
/// stores interpolation section totals and segment prefixes and omits
/// unresolved ways. Readers deliberately reject other versions: existing
/// indexes must be rebuilt.
pub const FORMAT_VERSION: u32 = 10;

/// S2's on-disk cell level limit, independent of build sampling budgets.
pub const S2_MAX_LEVEL: u8 = 30;

/// Version 3 reserves level 11 for postal boundaries. Real administrative
/// levels above 10 are deliberately unsupported: widening acceptance requires
/// a distinct boundary kind and a format migration, not reuse of this slot.
pub const POSTAL_BOUNDARY_LEVEL: u8 = 11;
pub const MAX_ADMIN_LEVEL: u8 = 10;
/// Lowest administrative level the format records.
pub const MIN_ADMIN_LEVEL: u8 = 2;
pub const ADMIN_LEVEL_SLOTS: usize = POSTAL_BOUNDARY_LEVEL as usize + 1;
const _: () = assert!(MIN_ADMIN_LEVEL <= MAX_ADMIN_LEVEL);
const _: () = assert!(MAX_ADMIN_LEVEL < POSTAL_BOUNDARY_LEVEL);

/// Whether `level` is an administrative level (`boundary=administrative`)
/// the format records. The postal slot is not one.
pub const fn is_administrative_level(level: u8) -> bool {
    MIN_ADMIN_LEVEL <= level && level <= MAX_ADMIN_LEVEL
}

/// Whether `level` is a value [`AdminPolygon::admin_level`] may hold: an
/// administrative level or [`POSTAL_BOUNDARY_LEVEL`].
pub const fn is_admin_polygon_level(level: u8) -> bool {
    is_administrative_level(level) || level == POSTAL_BOUNDARY_LEVEL
}

/// A numeric `addr:interpolation` step from 2 to 9; the step 1 is
/// [`InterpolationType::All`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterpolationStep(u8);

impl InterpolationStep {
    /// The step `n`, or `None` outside 2..=9.
    pub fn new(n: u8) -> Option<Self> {
        (2..=9).contains(&n).then_some(Self(n))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

/// How an interpolation way numbers the houses between its anchors, as
/// `addr:interpolation` tags it: `all` steps by one, `even` and `odd` by
/// two with the declared parity, and a digit `2` to `9` by that step from
/// the lower anchor with no parity (as Nominatim reads it).
///
/// This type owns the numbering rule: which anchor pairs a section may run
/// between (`Self::answers`) and which number a point along it gets
/// (`Self::number_at`). The builder and the reader both use it, so the
/// sections the builder writes are exactly the ones the reader answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpolationType {
    All,
    Even,
    Odd,
    Every(InterpolationStep),
}

impl InterpolationType {
    /// The mode an `addr:interpolation` value names, or `None` for one the
    /// index does not step (`alphabetic`, anything else).
    pub(crate) fn from_tag(value: &str) -> Option<Self> {
        match value {
            "all" | "1" => Some(Self::All),
            "even" => Some(Self::Even),
            "odd" => Some(Self::Odd),
            _ => {
                let &[digit] = value.as_bytes() else {
                    return None;
                };
                let n = digit.checked_sub(b'0')?;
                InterpolationStep::new(n).map(Self::Every)
            }
        }
    }

    /// The `interpolation_type` byte: 0 `all`, 1 `even`, 2 `odd` (the
    /// version 3 values), 3 to 10 the steps 2 to 9.
    pub fn to_wire(self) -> u8 {
        match self {
            Self::All => 0,
            Self::Even => 1,
            Self::Odd => 2,
            Self::Every(step) => step.get() + 1,
        }
    }

    /// The distance between consecutive numbers.
    pub fn step(self) -> u32 {
        match self {
            Self::All => 1,
            Self::Even | Self::Odd => 2,
            Self::Every(step) => u32::from(step.get()),
        }
    }

    /// Whether `a` and `b` can be two anchors of one way in this mode:
    /// positive, different, and of the declared parity for `even` and
    /// `odd`. A pair that fails refuses the whole way; the anchors of a
    /// numeric step need not lie on one grid (Nominatim does not ask it).
    pub(crate) fn anchors_agree(self, a: u32, b: u32) -> bool {
        if a == 0 || b == 0 || a == b {
            return false;
        }
        match self {
            Self::All | Self::Every(_) => true,
            Self::Even => a.is_multiple_of(2) && b.is_multiple_of(2),
            Self::Odd => !a.is_multiple_of(2) && !b.is_multiple_of(2),
        }
    }

    /// Whether a section between anchors `a` and `b` answers queries: the
    /// anchors agree and at least one number lies strictly between them
    /// (`even` 10 to 12, `all` 10 to 11 hold none, and the builder writes no
    /// such section). Zero at either end is the unresolved sentinel.
    pub(crate) fn answers(self, a: u32, b: u32) -> bool {
        self.anchors_agree(a, b) && a.abs_diff(b) > self.step()
    }

    /// The number at fraction `t` of the way from anchor `start` to anchor
    /// `end`, for a section that [answers](Self::answers). The candidates
    /// are the grid `lo, lo + step, ...` up to `hi` plus `hi` itself, where
    /// `lo` and `hi` are the lower and higher anchor; the answer is the one
    /// nearest the position, a tie going to the lower number. Measured from
    /// the lower anchor, so reversing a way's geometry changes no answer.
    /// `None` for a non-finite `t`; `t` outside 0..=1 is clamped.
    pub(crate) fn number_at(self, start: u32, end: u32, t: f64) -> Option<u32> {
        if !t.is_finite() || !self.answers(start, end) {
            return None;
        }
        let t = t.clamp(0.0, 1.0);
        let (lo, hi, u) = if start <= end {
            (start, end, t)
        } else {
            (end, start, 1.0 - t)
        };
        let diff = hi - lo;
        let step = self.step();
        let k_max = diff / step;
        let offset = u * f64::from(diff);
        // Ties to the lower grid number: ceil(v - 0.5) rounds half down.
        let v = offset / f64::from(step);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let k = ((v - 0.5).ceil().max(0.0) as u32).min(k_max);
        let grid = lo + k * step;
        if grid == hi {
            return Some(grid);
        }
        let to_grid = (offset - f64::from(grid - lo)).abs();
        let to_hi = f64::from(diff) - offset;
        Some(if to_hi < to_grid { hi } else { grid })
    }
}

impl TryFrom<u8> for InterpolationType {
    type Error = FormatError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::All),
            1 => Ok(Self::Even),
            2 => Ok(Self::Odd),
            _ => value
                .checked_sub(1)
                .and_then(InterpolationStep::new)
                .map(Self::Every)
                .ok_or_else(|| {
                    FormatError::InvalidMetadata(format!("unknown interpolation type {value}"))
                }),
        }
    }
}

/// Which address name an interpolation record numbers along: an
/// `addr:street`, or an `addr:place` for addresses that name no street.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentKind {
    Street,
    Place,
}

impl ParentKind {
    pub fn to_wire(self) -> u8 {
        match self {
            Self::Street => 0,
            Self::Place => 1,
        }
    }
}

impl TryFrom<u8> for ParentKind {
    type Error = FormatError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Street),
            1 => Ok(Self::Place),
            _ => Err(FormatError::InvalidMetadata(format!(
                "unknown interpolation parent kind {value}"
            ))),
        }
    }
}

/// Sentinel value for "no data" in u64 offset fields.
///
/// Every optional offset in format v3 is u64. Admin offsets are mandatory, so
/// they never use this sentinel.
pub const NO_DATA_U64: u64 = u64::MAX;

/// Interior cell flag (high bit on a u32 polygon index); see [`AdminEntry`].
pub const INTERIOR_FLAG: u32 = 0x8000_0000;

/// Mask to extract the polygon index from an interior-flagged entry.
pub const INDEX_MASK: u32 = 0x7FFF_FFFF;

/// Header size on disk (128 bytes). Byte 11, bytes 24..36, 89..96 and
/// 112..128 are reserved: written zero and not read.
pub const HEADER_SIZE: usize = 128;

/// Header byte 88 bit: the replication sequence is present.
const REPLICATION_SEQUENCE_PRESENT: u8 = 0b01;
/// Header byte 88 bit: the replication timestamp is present.
const REPLICATION_TIMESTAMP_PRESENT: u8 = 0b10;
const REPLICATION_FLAGS_AT: usize = 88;
const REPLICATION_SEQUENCE_AT: usize = 96;
const REPLICATION_TIMESTAMP_AT: usize = 104;

// ---------------------------------------------------------------------------
// Header (128 bytes)
// ---------------------------------------------------------------------------

/// Index header. Fixed-size, read once at `Reader::open`.
#[derive(Debug, Clone)]
pub struct Header {
    pub street_cell_level: u8,
    pub coarse_cell_level: u8,
    pub admin_cell_level: u8,
    /// Metres the builder's admin boundary simplification was allowed to move
    /// a boundary (0: unsimplified). Descriptive: a query farther than this
    /// from a polygon's source boundary got the source answer. Readers need
    /// only each polygon's actual vertex_count.
    pub admin_tolerance_m: f32,
    pub fine_search_radius_m: f32,
    pub coarse_search_radius_m: f32,
    /// The input PBF header's `osmosis_replication_sequence_number`, verbatim:
    /// `None` when the header has none, any `i64` otherwise (zero included).
    /// Stored at bytes 96..104 under presence bit 0 of byte 88.
    pub replication_sequence: Option<i64>,
    /// The input PBF header's `osmosis_replication_timestamp` (seconds since
    /// the UNIX epoch), verbatim: `None` when absent, any `i64` otherwise,
    /// negative values included. Stored at bytes 104..112 under presence
    /// bit 1 of byte 88.
    pub replication_timestamp: Option<i64>,
    pub addr_point_count: u32,
    pub street_way_count: u32,
    pub interp_way_count: u32,
    pub admin_polygon_count: u32,
    pub geo_cell_count: u32,
    pub coarse_cell_count: u32,
    pub admin_cell_count: u32,
    /// XXH3-128 (seed zero) of every byte of the input PBF the index was
    /// built from, as `xxhash_rust`'s `digest128` returns it: formatted
    /// `{:032x}` it is the same 32-digit hex as any whole-file XXH3-128 of
    /// that file. Stored big-endian in bytes 64..80 (the one big-endian
    /// field), so the bytes read in file order are that hex. Zero is a
    /// digest like any other, never an absence.
    pub input_xxh3_128: u128,
    /// The input PBF's size in bytes, bytes 80..88.
    pub input_bytes: u64,
}

/// The `N` header bytes at `at`; `at + N` is within the header at every call.
fn field<const N: usize>(buf: &[u8; HEADER_SIZE], at: usize) -> [u8; N] {
    let mut out = [0u8; N];
    out.copy_from_slice(&buf[at..at + N]);
    out
}

/// One replication field: its i64 at `at` when `bit` is set in `flags`.
/// An absent field's payload must be zero, so `None` has one encoding and a
/// value written without its presence bit is refused rather than read as
/// absent.
fn replication_field(
    buf: &[u8; HEADER_SIZE],
    flags: u8,
    bit: u8,
    at: usize,
    name: &str,
) -> Result<Option<i64>, FormatError> {
    let value = i64::from_le_bytes(field(buf, at));
    if flags & bit != 0 {
        Ok(Some(value))
    } else if value == 0 {
        Ok(None)
    } else {
        Err(FormatError::InvalidMetadata(format!(
            "replication {name} is marked absent but its payload is {value}"
        )))
    }
}

impl Header {
    pub fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let mut buf = [0u8; HEADER_SIZE];
        buf[0..4].copy_from_slice(&HEADER_MAGIC);
        buf[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        buf[8] = self.street_cell_level;
        buf[9] = self.coarse_cell_level;
        buf[10] = self.admin_cell_level;
        // buf[11] reserved
        buf[12..16].copy_from_slice(&self.admin_tolerance_m.to_le_bytes());
        buf[16..20].copy_from_slice(&self.fine_search_radius_m.to_le_bytes());
        buf[20..24].copy_from_slice(&self.coarse_search_radius_m.to_le_bytes());
        // buf[24..36] reserved
        buf[36..40].copy_from_slice(&self.addr_point_count.to_le_bytes());
        buf[40..44].copy_from_slice(&self.street_way_count.to_le_bytes());
        buf[44..48].copy_from_slice(&self.interp_way_count.to_le_bytes());
        buf[48..52].copy_from_slice(&self.admin_polygon_count.to_le_bytes());
        buf[52..56].copy_from_slice(&self.geo_cell_count.to_le_bytes());
        buf[56..60].copy_from_slice(&self.coarse_cell_count.to_le_bytes());
        buf[60..64].copy_from_slice(&self.admin_cell_count.to_le_bytes());
        buf[64..80].copy_from_slice(&self.input_xxh3_128.to_be_bytes());
        buf[80..88].copy_from_slice(&self.input_bytes.to_le_bytes());
        let mut flags = 0u8;
        if let Some(seq) = self.replication_sequence {
            flags |= REPLICATION_SEQUENCE_PRESENT;
            buf[REPLICATION_SEQUENCE_AT..REPLICATION_SEQUENCE_AT + 8]
                .copy_from_slice(&seq.to_le_bytes());
        }
        if let Some(ts) = self.replication_timestamp {
            flags |= REPLICATION_TIMESTAMP_PRESENT;
            buf[REPLICATION_TIMESTAMP_AT..REPLICATION_TIMESTAMP_AT + 8]
                .copy_from_slice(&ts.to_le_bytes());
        }
        buf[REPLICATION_FLAGS_AT] = flags;
        // buf[89..96] and buf[112..128] reserved (already zero)
        buf
    }

    pub fn from_bytes(buf: &[u8; HEADER_SIZE]) -> Result<Self, FormatError> {
        if buf[0..4] != HEADER_MAGIC {
            return Err(FormatError::BadMagic);
        }
        let version = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if version != FORMAT_VERSION {
            return Err(FormatError::UnsupportedVersion(version));
        }
        let street = buf[8];
        let coarse = buf[9];
        let admin = buf[10];
        // 30 is the S2 format limit, deliberately looser than the builder's
        // own `MAX_BUILD_S2_LEVEL`. The builder's cap comes from its segment
        // cover budget - a cost of *writing* an index, not a property of
        // one - so an index written at a higher level by some other producer
        // stays readable. Reading does no cell covering.
        if street > S2_MAX_LEVEL || coarse > S2_MAX_LEVEL || admin > S2_MAX_LEVEL {
            return Err(FormatError::InvalidMetadata(format!(
                "S2 cell levels must be in 0..={S2_MAX_LEVEL}, got street={street}, coarse={coarse}, admin={admin}"
            )));
        }
        if coarse >= street {
            return Err(FormatError::InvalidMetadata(format!(
                "coarse S2 level ({coarse}) must be less than street S2 level ({street})"
            )));
        }
        let fine_search_radius_m = f32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let coarse_search_radius_m = f32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        validate_radius("search radius", fine_search_radius_m, street)
            .map_err(|e| FormatError::InvalidMetadata(e.to_string()))?;
        validate_radius("coarse search radius", coarse_search_radius_m, coarse)
            .map_err(|e| FormatError::InvalidMetadata(e.to_string()))?;
        let admin_tolerance_m = f32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        validate_admin_tolerance(admin_tolerance_m)
            .map_err(|e| FormatError::InvalidMetadata(e.to_string()))?;
        let flags = buf[REPLICATION_FLAGS_AT];
        if flags & !(REPLICATION_SEQUENCE_PRESENT | REPLICATION_TIMESTAMP_PRESENT) != 0 {
            return Err(FormatError::InvalidMetadata(format!(
                "unknown replication presence flags {flags:#04x}"
            )));
        }
        let replication_sequence = replication_field(
            buf,
            flags,
            REPLICATION_SEQUENCE_PRESENT,
            REPLICATION_SEQUENCE_AT,
            "sequence",
        )?;
        let replication_timestamp = replication_field(
            buf,
            flags,
            REPLICATION_TIMESTAMP_PRESENT,
            REPLICATION_TIMESTAMP_AT,
            "timestamp",
        )?;
        Ok(Self {
            street_cell_level: street,
            coarse_cell_level: coarse,
            admin_cell_level: admin,
            admin_tolerance_m,
            fine_search_radius_m,
            coarse_search_radius_m,
            replication_sequence,
            replication_timestamp,
            addr_point_count: u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]),
            street_way_count: u32::from_le_bytes([buf[40], buf[41], buf[42], buf[43]]),
            interp_way_count: u32::from_le_bytes([buf[44], buf[45], buf[46], buf[47]]),
            admin_polygon_count: u32::from_le_bytes([buf[48], buf[49], buf[50], buf[51]]),
            geo_cell_count: u32::from_le_bytes([buf[52], buf[53], buf[54], buf[55]]),
            coarse_cell_count: u32::from_le_bytes([buf[56], buf[57], buf[58], buf[59]]),
            admin_cell_count: u32::from_le_bytes([buf[60], buf[61], buf[62], buf[63]]),
            input_xxh3_128: u128::from_be_bytes(field(buf, 64)),
            input_bytes: u64::from_le_bytes(field(buf, 80)),
        })
    }
}

// ---------------------------------------------------------------------------
// Fixed-size records
// ---------------------------------------------------------------------------

/// A fixed-size little-endian record of one of the index files.
///
/// Every record type is defined below, and only there: the trait is sealed.
/// That includes the builder's scratch record (`BucketRecord`), which is not
/// part of the index.
/// `SIZE` is nonzero, and `read` succeeds for every byte slice of exactly
/// `SIZE` bytes - validating field *values* (an interpolation type, an
/// offset into another file) is the reader's job, not the codec's.
pub trait Record: Copy + sealed::Sealed {
    /// Bytes per record on disk.
    const SIZE: usize;

    /// Decode one record; `None` exactly when `bytes.len() != SIZE`.
    fn read(bytes: &[u8]) -> Option<Self>;
}

mod sealed {
    pub trait Sealed {}
}

/// A little-endian primitive a record field is stored as. Its width is the
/// whole of a field's layout: a record's field offsets and `SIZE` are sums of
/// these widths, in field order.
trait WireField: Copy {
    const WIDTH: usize;
    fn get(buf: &[u8], at: usize) -> Self;
    fn put(self, buf: &mut [u8], at: usize);
}

macro_rules! wire_field {
    ($($ty:ty),*) => {$(
        impl WireField for $ty {
            const WIDTH: usize = std::mem::size_of::<$ty>();

            #[inline(always)]
            fn get(buf: &[u8], at: usize) -> Self {
                let mut bytes = [0u8; std::mem::size_of::<$ty>()];
                bytes.copy_from_slice(&buf[at..at + Self::WIDTH]);
                <$ty>::from_le_bytes(bytes)
            }

            #[inline(always)]
            fn put(self, buf: &mut [u8], at: usize) {
                buf[at..at + Self::WIDTH].copy_from_slice(&self.to_le_bytes());
            }
        }
    )*};
}

wire_field!(u8, u16, u32, u64, i32, f32, f64);

/// Define a record from its field list, which is its on-disk layout: fields
/// are stored in the order listed, each at the width of its type, followed by
/// `reserved` zero bytes that writers emit and readers ignore. `SIZE`, every
/// field offset, `to_bytes` and `from_bytes` all derive from that one list.
macro_rules! record {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $( $(#[$field_meta:meta])* pub $field:ident : $ty:ty, )+
        }
        $( reserved = $reserved:literal; )?
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $( $(#[$field_meta])* pub $field: $ty, )+
        }

        impl $name {
            /// Bytes per record on disk.
            pub const SIZE: usize = 0 $( + <$ty as WireField>::WIDTH )+ $( + $reserved )?;

            #[inline]
            #[allow(unused_assignments)]
            pub fn to_bytes(self) -> [u8; Self::SIZE] {
                let mut buf = [0u8; Self::SIZE];
                let mut at = 0;
                $(
                    WireField::put(self.$field, &mut buf, at);
                    at += <$ty as WireField>::WIDTH;
                )+
                buf
            }

            #[inline]
            #[allow(unused_assignments)]
            pub fn from_bytes(buf: &[u8; Self::SIZE]) -> Self {
                let mut at = 0;
                $(
                    let $field = <$ty as WireField>::get(buf, at);
                    at += <$ty as WireField>::WIDTH;
                )+
                Self { $( $field, )+ }
            }
        }

        impl sealed::Sealed for $name {}

        impl Record for $name {
            const SIZE: usize = $name::SIZE;

            #[inline]
            fn read(bytes: &[u8]) -> Option<Self> {
                bytes.try_into().ok().map(Self::from_bytes)
            }
        }
    };
}

record! {
    /// Merged street-level cell index entry (`geo_cells.bin`,
    /// `coarse_geo_cells.bin`), sorted by `cell_id`.
    #[derive(Debug, Clone, Copy)]
    pub struct GeoCell {
        pub cell_id: u64,
        /// Byte offset of this cell's list in street_entries.bin.
        pub street_offset: u64,
        /// Byte offset of this cell's list in addr_entries.bin.
        pub addr_offset: u64,
        /// Byte offset of this cell's list in interp_entries.bin.
        pub interp_offset: u64,
    }
}

record! {
    /// A reference to a specific segment within a way: the item of
    /// street_entries.bin and interp_entries.bin lists.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SegmentRef {
        pub way_index: u32,
        pub segment_index: u16,
    }
}

record! {
    /// The item of addr_entries.bin lists: an index into addr_points.bin.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AddrEntry {
        pub addr_index: u32,
    }
}

record! {
    /// `street_ways.bin`.
    #[derive(Debug, Clone, Copy)]
    pub struct StreetWay {
        /// Byte offset into street_nodes.bin (u64, file exceeds 4 GB at planet).
        pub node_offset: u64,
        /// String offset into strings.bin.
        pub name_offset: u32,
        pub node_count: u16,
    }
}

record! {
    /// `addr_points.bin`. An address names a non-empty `addr:street`, a
    /// non-empty `addr:place`, or both; offset 0 is an absent name.
    #[derive(Debug, Clone, Copy)]
    pub struct AddrPoint {
        pub lat_e7: i32,
        pub lon_e7: i32,
        pub housenumber_offset: u32,
        pub street_offset: u32,
        pub postcode_offset: u32,
        pub place_offset: u32,
    }
}

record! {
    /// `interp_ways.bin`. One record per section of an interpolation way
    /// between two of its address nodes. The node spans share split nodes and may
    /// overlap in `interp_nodes.bin`.
    #[derive(Debug, Clone, Copy)]
    pub struct InterpWay {
        /// Byte offset into interp_nodes.bin (u64 for consistency).
        pub node_offset: u64,
        /// The street or place the section numbers along (see
        /// `parent_kind`).
        pub parent_offset: u32,
        pub start_number: u32,
        pub end_number: u32,
        pub node_count: u16,
        /// Serialized InterpolationType; checked when opening the index.
        pub interpolation_type: u8,
        /// Serialized ParentKind; checked when opening the index.
        pub parent_kind: u8,
        /// Byte offset of this section's node_count - 1 segment prefixes.
        pub prefix_offset: u64,
        /// Total section length in radians.
        pub total_len: f64,
    }
}

record! {
    /// `interp_prefixes.bin`. Length in radians from the section's start
    /// to the start of one segment, accumulated in node order.
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct InterpPrefix {
        pub length: f64,
    }
}

record! {
    /// `admin_cells.bin`, sorted by `cell_id`.
    #[derive(Debug, Clone, Copy)]
    pub struct AdminCell {
        pub cell_id: u64,
        /// Byte offset of this cell's list in admin_entries.bin.
        pub entries_offset: u64,
    }
}

record! {
    /// `admin_polygons.bin`. The trailing reserved byte is for future flags.
    #[derive(Debug, Clone, Copy)]
    pub struct AdminPolygon {
        /// The outer ring's planar area in square decimicrodegrees, holes not
        /// subtracted (for smallest-polygon selection), taken in the
        /// containment frame (`geo::pip_ring_frame`): a ring across the
        /// antimeridian is measured unwrapped. Every format-10 index a
        /// pbfhogg builder wrote was built after it stopped publishing rings
        /// that wind round a pole, so no such ring has a stored area. Older
        /// builders summed the shoelace in floating point, so rotations of
        /// one ring could store areas a few units apart; the current builder
        /// sums it exactly and rounds once.
        pub area: f32,
        /// Byte offset into admin_vertices.bin.
        /// Builder-produced exterior and hole rings repeat their first vertex at
        /// the end; RING_SENTINEL separates rings. The closing edge is therefore
        /// included in adjacent vertex pairs. Generic ring parsing also accepts
        /// implicit closure, but does not certify this producer invariant.
        pub vertex_offset: u64,
        pub vertex_count: u32,
        pub name_offset: u32,
        /// String offset for ISO 3166-1 alpha2 country code (0 = none).
        /// Only populated for admin_level=2 boundaries. The builder interns
        /// the 2-char code (e.g., "DK") into the string pool.
        pub country_code_offset: u32,
        /// Administrative level 2-10, or POSTAL_BOUNDARY_LEVEL for postal boundaries.
        pub admin_level: u8,
    }
    reserved = 1;
}

record! {
    /// A coordinate pair: the record of street_nodes.bin, interp_nodes.bin
    /// and admin_vertices.bin.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct NodeCoord {
        pub lat_e7: i32,
        pub lon_e7: i32,
    }
}

/// Sentinel value for ring separator in admin_vertices.bin.
pub const RING_SENTINEL: NodeCoord = NodeCoord {
    lat_e7: i32::MIN,
    lon_e7: i32::MIN,
};

/// The item of admin_entries.bin lists: a polygon index with the interior
/// flag packed into its high bit ([`INTERIOR_FLAG`]). Hand-written rather
/// than a `record!` because its two values share one u32.
///
/// The admin lists are a cover the reader relies on, stated over the cell
/// the reader assigns a query to (S2's point-to-cell mapping of the query's
/// coordinates at `admin_cell_level`), not over a cell's geometric
/// footprint, since rounding can assign a point just outside a footprint to
/// it. A producer guarantees, for every valid query:
///
/// - every admin polygon whose point-in-polygon test (as
///   `geo::point_in_polygon` decides it over the stored rings) holds for the
///   query is listed under the query's assigned cell;
/// - a polygon index occurs at most once in one cell's list;
/// - a set interior flag means the test holds for every valid query
///   assigned to that cell, including every accepted longitude spelling at
///   the antimeridian and the poles. A clear flag only says "test it".
///
/// Extra, unflagged entries are allowed: the cover may be conservative. The
/// reader reads only the query's own cell, accepts a flagged entry without a
/// test and tests the rest, so an index breaking these rules answers wrongly
/// rather than refusing. Open cannot certify them without recomputing the
/// cover, and does not: like the vertex coordinates themselves, they are the
/// producer's to get right. pbfhogg's builder meets them with the padded
/// edge cover and flood fill of `builder::pass3` (ADR-0022, ADR-0029).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminEntry {
    raw: u32,
}

impl AdminEntry {
    /// Bytes per record on disk.
    pub const SIZE: usize = <u32 as WireField>::WIDTH;

    /// `None` when `polygon_index` reaches into the flag bit: masking it
    /// would silently name a different polygon.
    pub fn new(polygon_index: u32, interior: bool) -> Option<Self> {
        if polygon_index & INTERIOR_FLAG != 0 {
            return None;
        }
        let flag = if interior { INTERIOR_FLAG } else { 0 };
        Some(Self {
            raw: polygon_index | flag,
        })
    }

    #[inline]
    pub fn polygon_index(self) -> u32 {
        self.raw & INDEX_MASK
    }

    /// Whether the polygon contains every query assigned to this entry's
    /// cell, so the reader skips its point-in-polygon test.
    #[inline]
    pub fn interior(self) -> bool {
        self.raw & INTERIOR_FLAG != 0
    }

    #[inline]
    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        self.raw.to_le_bytes()
    }

    #[inline]
    pub fn from_bytes(buf: &[u8; Self::SIZE]) -> Self {
        Self {
            raw: u32::from_le_bytes(*buf),
        }
    }
}

impl sealed::Sealed for AdminEntry {}

impl Record for AdminEntry {
    const SIZE: usize = AdminEntry::SIZE;

    #[inline]
    fn read(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(Self::from_bytes)
    }
}

// ---------------------------------------------------------------------------
// Builder scratch records
// ---------------------------------------------------------------------------

#[cfg(feature = "geocode-builder")]
record! {
    /// One cell assignment in the builder's pass 3 bucket files, the external
    /// partition between Stage A (cover) and Stage B (group and write). Not
    /// part of the index: the files live in run scratch and are deleted once
    /// read, so this layout can change without a `FORMAT_VERSION` bump.
    ///
    /// In memory the fields reorder to a 16-byte struct, one byte over the 15
    /// on disk. Stage B admits buckets under the working-set byte budget in
    /// `tunables.rs` and processes an oversized bucket on its own.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct BucketRecord {
        pub cell_id: u64,
        /// Which entry list the record belongs to: one of the
        /// `BUCKET_ENTRY_*` values.
        pub entry_type: u8,
        /// Street way, address point or interpolation way index.
        pub index: u32,
        /// Segment within the way; 0 for address points.
        pub segment: u16,
    }
}

#[cfg(feature = "geocode-builder")]
pub(crate) const BUCKET_ENTRY_STREET: u8 = 0;
#[cfg(feature = "geocode-builder")]
pub(crate) const BUCKET_ENTRY_ADDR: u8 = 1;
#[cfg(feature = "geocode-builder")]
pub(crate) const BUCKET_ENTRY_INTERP: u8 = 2;

// ---------------------------------------------------------------------------
// Record runs: whole files, fixed-count spans and length-prefixed lists
// ---------------------------------------------------------------------------

/// The count prefix of every entry list (the per-cell lists in the street,
/// address, interpolation and admin entry files). A list is this count,
/// little-endian, followed by that many records. Widening it is a format
/// version bump.
pub type ListCount = u16;

/// Bytes of a list's count prefix.
pub const LIST_COUNT_SIZE: usize = std::mem::size_of::<ListCount>();

/// Bytes a list of `count` `T` records occupies, prefix included.
pub fn list_byte_len<T: Record>(count: ListCount) -> u64 {
    // At most u16::MAX * 32 + 2: no overflow is possible.
    (LIST_COUNT_SIZE + usize::from(count) * T::SIZE) as u64
}

/// Why a span or list does not fit the file it points into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunError {
    /// The byte offset does not fit this platform's `usize`.
    OffsetUnaddressable,
    /// A list's count prefix is not inside the file.
    CountOutOfBounds,
    /// The run's end offset overflows.
    SizeOverflow,
    /// The run extends past the end of the file.
    PastEnd,
}

/// A run of `T` records over borrowed bytes: a whole record file, a
/// fixed-count span, or a list's items. Records are read where they lie; no
/// alignment is assumed.
pub struct Table<'a, T> {
    bytes: &'a [u8],
    record: std::marker::PhantomData<fn() -> T>,
}

impl<T> Clone for Table<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Table<'_, T> {}

impl<T> Default for Table<'_, T> {
    fn default() -> Self {
        Self {
            bytes: &[],
            record: std::marker::PhantomData,
        }
    }
}

impl<'a, T: Record> Table<'a, T> {
    const NONZERO_SIZE: () = assert!(T::SIZE > 0);

    /// A whole record file. A trailing partial record is not reachable
    /// through the table; the reader's open-time length check is what
    /// rejects a file that has one.
    #[inline]
    pub fn new(bytes: &'a [u8]) -> Self {
        let () = Self::NONZERO_SIZE;
        Self {
            bytes,
            record: std::marker::PhantomData,
        }
    }

    /// `count` records starting at byte `offset` of `bytes`. A zero count is
    /// an empty run whatever the offset, as the format writes for empty
    /// geometry.
    #[inline]
    pub fn span(bytes: &'a [u8], offset: u64, count: u64) -> Result<Self, RunError> {
        if count == 0 {
            return Ok(Self::default());
        }
        let start = usize::try_from(offset).map_err(|_| RunError::OffsetUnaddressable)?;
        let end = usize::try_from(count)
            .ok()
            .and_then(|n| n.checked_mul(T::SIZE))
            .and_then(|len| start.checked_add(len))
            .ok_or(RunError::SizeOverflow)?;
        bytes
            .get(start..end)
            .map(Self::new)
            .ok_or(RunError::PastEnd)
    }

    /// The items of the list at byte `offset` of `bytes`.
    /// [`NO_DATA_U64`] is an empty list.
    #[inline]
    pub fn list(bytes: &'a [u8], offset: u64) -> Result<Self, RunError> {
        if offset == NO_DATA_U64 {
            return Ok(Self::default());
        }
        let start = usize::try_from(offset).map_err(|_| RunError::OffsetUnaddressable)?;
        let items = start
            .checked_add(LIST_COUNT_SIZE)
            .ok_or(RunError::SizeOverflow)?;
        let prefix = bytes.get(start..items).ok_or(RunError::CountOutOfBounds)?;
        let mut count = [0u8; LIST_COUNT_SIZE];
        count.copy_from_slice(prefix);
        let count = usize::from(ListCount::from_le_bytes(count));
        let end = count
            .checked_mul(T::SIZE)
            .and_then(|len| items.checked_add(len))
            .ok_or(RunError::SizeOverflow)?;
        bytes
            .get(items..end)
            .map(Self::new)
            .ok_or(RunError::PastEnd)
    }

    /// `count` records starting at byte `offset` of this run's bytes:
    /// [`Table::span`] over the same bytes, so a byte offset that is not a
    /// whole number of records in is legal, as the geometry offsets are.
    #[inline]
    pub fn span_at(&self, offset: u64, count: u64) -> Result<Self, RunError> {
        Self::span(self.bytes, offset, count)
    }

    /// Whole records in the run.
    #[inline]
    pub fn len(&self) -> usize {
        self.bytes.len() / T::SIZE
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A range of whole records within this table.
    #[inline]
    pub(crate) fn subtable(&self, range: std::ops::Range<usize>) -> Option<Self> {
        let start = range.start.checked_mul(T::SIZE)?;
        let end = range.end.checked_mul(T::SIZE)?;
        self.bytes.get(start..end).map(Self::new)
    }

    /// Record `index`, or `None` past the end.
    #[inline]
    pub fn get(&self, index: usize) -> Option<T> {
        let start = index.checked_mul(T::SIZE)?;
        let end = start.checked_add(T::SIZE)?;
        T::read(self.bytes.get(start..end)?)
    }

    #[inline]
    #[expect(
        clippy::expect_used,
        reason = "chunks_exact yields SIZE bytes, and Record::read is None only for any other length"
    )]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = T> + 'a {
        self.bytes
            .chunks_exact(T::SIZE)
            .map(|chunk| T::read(chunk).expect("chunks_exact yields exactly Record::SIZE bytes"))
    }

    /// Binary search a run sorted by `key_of`. With duplicate keys, which
    /// one is found is unspecified (the index writes none).
    #[inline]
    pub fn find_by_key<F: Fn(&T) -> u64>(&self, key: u64, key_of: F) -> Option<T> {
        let mut lo = 0usize;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let record = self.get(mid)?;
            match key_of(&record).cmp(&key) {
                std::cmp::Ordering::Equal => return Some(record),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    /// Whether a run sorted by `key_of` holds a record whose key lies in
    /// `lo..=hi`.
    #[inline]
    pub fn any_key_between<F: Fn(&T) -> u64>(&self, lo: u64, hi: u64, key_of: F) -> bool {
        let (mut first, mut end) = (0usize, self.len());
        while first < end {
            let mid = first + (end - first) / 2;
            match self.get(mid) {
                Some(record) if key_of(&record) < lo => first = mid + 1,
                _ => end = mid,
            }
        }
        self.get(first).is_some_and(|record| key_of(&record) <= hi)
    }
}

// ---------------------------------------------------------------------------
// Ring parsing
// ---------------------------------------------------------------------------

/// Parse a sequence of [`NodeCoord`] values into rings of `(lon, lat)` f64 pairs,
/// split by [`RING_SENTINEL`]. Rings with fewer than 3 vertices are dropped.
///
/// Returns all rings (exterior first, then holes) as a flat `Vec<Vec<(f64, f64)>>`.
pub fn parse_rings(coords: impl Iterator<Item = NodeCoord>) -> Vec<Vec<(f64, f64)>> {
    let mut rings: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    for nc in coords {
        if nc == RING_SENTINEL {
            if current.len() >= 3 {
                rings.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        } else {
            current.push((e7_to_deg(nc.lon_e7 as f64), e7_to_deg(nc.lat_e7 as f64)));
        }
    }
    if current.len() >= 3 {
        rings.push(current);
    }
    rings
}

/// Parse rings and split into exterior + hole rings.
///
/// Convenience wrapper around [`parse_rings`] that returns the first ring as the
/// exterior and the rest as holes.
#[allow(clippy::type_complexity)]
pub fn parse_polygon_rings(
    coords: impl Iterator<Item = NodeCoord>,
) -> (Vec<(f64, f64)>, Vec<Vec<(f64, f64)>>) {
    let mut rings = parse_rings(coords);
    if rings.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let exterior = rings.remove(0);
    (exterior, rings)
}

// ---------------------------------------------------------------------------
// String pool (`strings.bin`)
// ---------------------------------------------------------------------------
//
// Every entry is a canonical unsigned LEB128 byte length followed by that many
// bytes of UTF-8, with no terminator, so any tag value round-trips: PBF
// strings are length-delimited and may hold a NUL, which a NUL-terminated pool
// would publish as its prefix. A record's string field is the byte offset of
// an entry's length prefix. Offset 0 always holds the single byte 0, the
// length-zero entry: the empty string every absent optional field names.

/// Bytes of the canonical LEB128 prefix for a string of `len` bytes.
#[cfg(feature = "geocode-builder")]
pub(crate) const fn pool_prefix_len(len: u32) -> usize {
    match len {
        0..0x80 => 1,
        0x80..0x4000 => 2,
        0x4000..0x20_0000 => 3,
        0x20_0000..0x1000_0000 => 4,
        _ => 5,
    }
}

/// Append one entry (canonical LEB128 length, then the bytes) to `pool`.
/// `len` is `s.len()`, which the caller has bounded to `u32`.
#[cfg(feature = "geocode-builder")]
pub(crate) fn push_pool_string(pool: &mut Vec<u8>, s: &str, len: u32) {
    let mut rest = len;
    while rest >= 0x80 {
        #[allow(clippy::cast_possible_truncation)]
        pool.push((rest as u8 & 0x7F) | 0x80);
        rest >>= 7;
    }
    #[allow(clippy::cast_possible_truncation)]
    pool.push(rest as u8);
    pool.extend_from_slice(s.as_bytes());
}

/// Read the pool entry at `offset`.
///
/// Returns `None` for an offset past the pool, a length prefix that is
/// truncated, overlong (not canonical) or above `u32`, an entry running past
/// the pool, or bytes that are not UTF-8, so corruption cannot collapse to
/// the same value as a real string. Offset 0 is not special here: it reads
/// whatever entry begins the pool, so it reads as `""` only when the pool
/// begins with its length-zero sentinel (which `Reader::open` requires).
pub fn read_pool_string(data: &[u8], offset: u32) -> Option<&str> {
    std::str::from_utf8(pool_entry_bytes(data, offset)?).ok()
}

/// The bytes of the pool entry at `offset`, framing checked as in
/// [`read_pool_string`] but not decoded as UTF-8.
pub(crate) fn pool_entry_bytes(data: &[u8], offset: u32) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    let mut len: u32 = 0;
    let mut pos = start;
    for shift in (0..35).step_by(7) {
        let byte = *data.get(pos)?;
        pos += 1;
        let bits = u32::from(byte & 0x7F);
        // The fifth byte carries only the top four bits of a u32.
        if shift == 28 && bits > 0x0F {
            return None;
        }
        len |= bits << shift;
        if byte & 0x80 == 0 {
            // A continuation that adds a zero top byte is overlong.
            if shift > 0 && byte == 0 {
                return None;
            }
            let end = pos.checked_add(usize::try_from(len).ok()?)?;
            return data.get(pos..end);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// File names
// ---------------------------------------------------------------------------

// Keep individual names: Reader::open binds each file to its typed field,
// rather than iterating an untyped registry. An ALL_FILES list would be a
// third owner requiring updates without proving any binding is correct.
pub const FILE_HEADER: &str = "geocode_header.bin";
pub const FILE_GEO_CELLS: &str = "geo_cells.bin";
pub const FILE_STREET_ENTRIES: &str = "street_entries.bin";
pub const FILE_ADDR_ENTRIES: &str = "addr_entries.bin";
pub const FILE_INTERP_ENTRIES: &str = "interp_entries.bin";
pub const FILE_COARSE_GEO_CELLS: &str = "coarse_geo_cells.bin";
pub const FILE_COARSE_STREET_ENTRIES: &str = "coarse_street_entries.bin";
pub const FILE_COARSE_ADDR_ENTRIES: &str = "coarse_addr_entries.bin";
pub const FILE_COARSE_INTERP_ENTRIES: &str = "coarse_interp_entries.bin";
pub const FILE_STREET_WAYS: &str = "street_ways.bin";
pub const FILE_STREET_NODES: &str = "street_nodes.bin";
pub const FILE_ADDR_POINTS: &str = "addr_points.bin";
pub const FILE_INTERP_WAYS: &str = "interp_ways.bin";
pub const FILE_INTERP_NODES: &str = "interp_nodes.bin";
pub const FILE_INTERP_PREFIXES: &str = "interp_prefixes.bin";
pub const FILE_ADMIN_CELLS: &str = "admin_cells.bin";
pub const FILE_ADMIN_ENTRIES: &str = "admin_entries.bin";
pub const FILE_ADMIN_POLYGONS: &str = "admin_polygons.bin";
pub const FILE_ADMIN_VERTICES: &str = "admin_vertices.bin";
pub const FILE_STRINGS: &str = "strings.bin";

/// Map a read-only file, including valid empty record files.
#[cfg(feature = "geocode-reader")]
pub(crate) fn mmap_or_empty(path: &std::path::Path) -> crate::Result<memmap2::Mmap> {
    mmap_file_or_empty(&crate::read::input::open(path)?, path)
}

/// Map the already-open read-only `file`, including a valid empty one;
/// `path` names it in an error.
#[cfg(feature = "geocode-reader")]
pub(crate) fn mmap_file_or_empty(
    file: &std::fs::File,
    path: &std::path::Path,
) -> crate::Result<memmap2::Mmap> {
    use crate::error::Error;
    let len = file
        .metadata()
        .map_err(|e| Error::from(e).context(format!("failed to stat {}", path.display())))?
        .len();
    let mapped = if len == 0 {
        // memmap2 refuses zero-length files; every consumer bounds-checks
        // records, so an empty anonymous mapping reads as "no records".
        memmap2::MmapOptions::new()
            .map_anon()
            .and_then(memmap2::MmapMut::make_read_only)
            .map_err(|e| {
                Error::from(e).context(format!(
                    "failed to create empty mmap for {}",
                    path.display()
                ))
            })?
    } else {
        // SAFETY: index files must remain unchanged while mapped, in both
        // the builder's post-flush phase and the Reader's lifetime.
        unsafe { memmap2::Mmap::map(file) }
            .map_err(|e| Error::from(e).context(format!("failed to mmap {}", path.display())))?
    };
    Ok(mapped)
}

/// A mapped file of `T` records, shared by the reader and the builder's
/// passes over the files it has just written. The record type is fixed where
/// the file is opened, so a file cannot be decoded as another file's record.
/// (Files that share a record type - the three coordinate files - are still
/// bound to their roles only by the field they are opened into.)
///
/// Mapping establishes the type, not validity: a partial trailing record is
/// unreachable through [`Records::table`], and rejecting a file that has one
/// is the caller's open-time check.
#[cfg(feature = "geocode-reader")]
pub(crate) struct Records<T> {
    map: memmap2::Mmap,
    record: std::marker::PhantomData<fn() -> T>,
}

#[cfg(feature = "geocode-reader")]
impl<T: Record> Records<T> {
    pub(crate) fn map(path: &std::path::Path) -> crate::Result<Self> {
        Ok(Self {
            map: mmap_or_empty(path)?,
            record: std::marker::PhantomData,
        })
    }

    /// Map the already-open `file`; `path` names it in an error.
    pub(crate) fn map_file(file: &std::fs::File, path: &std::path::Path) -> crate::Result<Self> {
        Ok(Self {
            map: mmap_file_or_empty(file, path)?,
            record: std::marker::PhantomData,
        })
    }

    #[inline]
    pub(crate) fn table(&self) -> Table<'_, T> {
        Table::new(&self.map)
    }

    /// `count` records at byte `offset`: one way's or polygon's geometry.
    #[inline]
    pub(crate) fn span(&self, offset: u64, count: u64) -> Result<Table<'_, T>, RunError> {
        self.table().span_at(offset, count)
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.map.len()
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Format-level errors during header parsing.
#[derive(Debug)]
pub enum FormatError {
    BadMagic,
    UnsupportedVersion(u32),
    InvalidMetadata(String),
}

/// S2's minimum cell width at level 0, in radians, for the quadratic
/// projection s2 uses (`MIN_WIDTHMETRIC`'s derivative, `2 sqrt 2 / 3`); the
/// width at level `L` is this times `2^-L`. Kept here because this module
/// compiles without the `s2` dependency; a reader test pins it to s2's value.
pub const S2_MIN_WIDTH_DERIV: f64 = 2.0 * std::f64::consts::SQRT_2 / 3.0;

/// The smallest width of an S2 cell at `level`, in metres on the reader's
/// sphere (`geo::EARTH_RADIUS_M`).
pub fn min_cell_width_m(level: u8) -> f64 {
    S2_MIN_WIDTH_DERIV * (-f64::from(level)).exp2() * crate::geo::EARTH_RADIUS_M
}

/// Shared by the builder's config validation and the reader's header parse,
/// so both sides accept exactly the same radii. The caller supplies the error
/// framing: a bad build config is not bad index metadata.
///
/// A radius is searched in full: a query reads every cell at `level` that can
/// hold a point within it, about `(2 * radius / width + 1)^2` cells. A radius
/// over `GEOCODE_MAX_RADIUS_CELL_WIDTHS` smallest cell widths at its level is
/// refused, so a header cannot turn each query into a walk over millions of
/// cells; a longer reach belongs at a coarser level.
pub(crate) fn validate_radius(name: &str, radius: f32, level: u8) -> Result<(), RadiusError> {
    if !radius.is_finite() || radius < 0.0 {
        return Err(RadiusError::NotFinite {
            name: name.to_owned(),
            radius,
        });
    }
    // The reader answers the nearest record strictly closer than the
    // radius (ADR-0023), so a zero radius can never answer.
    if radius == 0.0 {
        return Err(RadiusError::Zero {
            name: name.to_owned(),
        });
    }
    let max = crate::tunables::GEOCODE_MAX_RADIUS_CELL_WIDTHS * min_cell_width_m(level);
    if f64::from(radius) > max {
        return Err(RadiusError::PastReach {
            name: name.to_owned(),
            radius,
            level,
            max,
        });
    }
    Ok(())
}

/// Check the admin simplification tolerance, in metres: finite and
/// non-negative. Shared by the builder config check and the header parse, as
/// [`validate_radius`] is.
pub(crate) fn validate_admin_tolerance(tolerance_m: f32) -> Result<(), RadiusError> {
    if !tolerance_m.is_finite() || tolerance_m < 0.0 {
        return Err(RadiusError::NotFinite {
            name: "admin tolerance".to_owned(),
            radius: tolerance_m,
        });
    }
    Ok(())
}

/// A search radius or other metre distance the index cannot carry. A neutral
/// leaf: the builder config check classifies it as an invalid argument, the
/// header parse as invalid index metadata.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RadiusError {
    /// Not a finite non-negative number.
    NotFinite { name: String, radius: f32 },
    /// A search radius of zero, within which nothing is ever closer.
    Zero { name: String },
    /// Wider than the reader searches at the radius's cell level.
    PastReach {
        name: String,
        radius: f32,
        level: u8,
        max: f64,
    },
}

impl std::fmt::Display for RadiusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFinite { name, radius } => {
                write!(
                    f,
                    "{name} must be a finite non-negative number, got {radius}"
                )
            }
            Self::Zero { name } => write!(
                f,
                "{name} must be positive: a query answers only records closer than \
                 the radius, so a zero radius never answers"
            ),
            Self::PastReach {
                name,
                radius,
                level,
                max,
            } => write!(
                f,
                "{name} {radius} m is too wide for S2 level {level}: a query searches \
                 every cell within the radius, and this level allows at most {max:.1} m \
                 ({} smallest cell widths); use a coarser level or a smaller radius",
                crate::tunables::GEOCODE_MAX_RADIUS_CELL_WIDTHS
            ),
        }
    }
}

impl std::error::Error for RadiusError {}
impl crate::error::Leaf for RadiusError {}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadMagic => write!(f, "invalid geocode index header (expected GIDX magic)"),
            Self::UnsupportedVersion(v) => {
                write!(
                    f,
                    "unsupported geocode index version {v} (this build reads \
                     version {FORMAT_VERSION}): rebuild the index from \
                     its PBF with this version of pbfhogg (`build_geocode_index`)"
                )
            }
            Self::InvalidMetadata(message) => {
                write!(f, "invalid geocode index metadata: {message}")
            }
        }
    }
}

impl std::error::Error for FormatError {}
impl crate::error::Leaf for FormatError {}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The two leaf errors here have no cause, as their `Leaf` impls promise.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn leaf_errors_have_no_source() {
        use std::error::Error as _;
        assert!(
            validate_radius("r", -1.0, 17)
                .unwrap_err()
                .source()
                .is_none()
        );
        assert!(
            validate_radius("r", 1e9, 17)
                .unwrap_err()
                .source()
                .is_none()
        );
        assert!(
            InterpolationType::try_from(11)
                .unwrap_err()
                .source()
                .is_none()
        );
    }

    fn valid_header_bytes() -> [u8; HEADER_SIZE] {
        Header {
            street_cell_level: 17,
            coarse_cell_level: 14,
            admin_cell_level: 10,
            admin_tolerance_m: 20.0,
            fine_search_radius_m: 75.0,
            coarse_search_radius_m: 1000.0,
            replication_sequence: None,
            replication_timestamp: None,
            addr_point_count: 0,
            street_way_count: 0,
            interp_way_count: 0,
            admin_polygon_count: 0,
            geo_cell_count: 0,
            coarse_cell_count: 0,
            admin_cell_count: 0,
            input_xxh3_128: 0,
            input_bytes: 0,
        }
        .to_bytes()
    }

    /// The digest is stored big-endian, so its bytes in file order are its
    /// `{:032x}` hex; the size follows it little-endian, and the rest of the
    /// header stays zero.
    #[test]
    fn header_input_identity_is_at_its_format_offsets() {
        let mut header = Header::from_bytes(&valid_header_bytes()).expect("valid header");
        header.input_xxh3_128 = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff;
        header.input_bytes = 0x0102_0304_0506_0708;
        let bytes = header.to_bytes();
        let hex: String = bytes[64..80].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, format!("{:032x}", header.input_xxh3_128));
        assert_eq!(bytes[80..88], 0x0102_0304_0506_0708_u64.to_le_bytes());
        assert!(bytes[88..].iter().all(|&b| b == 0));
        let parsed = Header::from_bytes(&bytes).expect("valid header");
        assert_eq!(parsed.input_xxh3_128, header.input_xxh3_128);
        assert_eq!(parsed.input_bytes, header.input_bytes);
    }

    /// The replication fields sit at their offsets under their own presence
    /// bits: a sequence beyond u32 and a negative timestamp with distinct
    /// bytes, so a decoder that swapped fields, byte order or bits fails.
    #[test]
    fn header_replication_is_at_its_format_offsets() {
        let mut header = Header::from_bytes(&valid_header_bytes()).expect("valid header");
        let seq = 0x0102_0304_0506_0708_i64;
        let ts = -0x0011_2233_4455_6677_i64;
        header.replication_sequence = Some(seq);
        header.replication_timestamp = Some(ts);
        let bytes = header.to_bytes();
        assert_eq!(bytes[88], 0b11);
        assert_eq!(bytes[96..104], seq.to_le_bytes());
        assert_eq!(bytes[104..112], ts.to_le_bytes());
        assert!(bytes[24..36].iter().all(|&b| b == 0));
        assert!(bytes[89..96].iter().all(|&b| b == 0));
        assert!(bytes[112..].iter().all(|&b| b == 0));
        let parsed = Header::from_bytes(&bytes).expect("valid header");
        assert_eq!(parsed.replication_sequence, Some(seq));
        assert_eq!(parsed.replication_timestamp, Some(ts));
    }

    /// Absent and present zero are distinct, and each field's presence is
    /// its own: every combination of the two round-trips.
    #[test]
    fn header_replication_presence_is_per_field() {
        let cases = [
            (None, None, 0b00),
            (Some(0), None, 0b01),
            (None, Some(0), 0b10),
            (Some(0), Some(-1), 0b11),
            (None, Some(-1), 0b10),
        ];
        for (seq, ts, flags) in cases {
            let mut header = Header::from_bytes(&valid_header_bytes()).expect("valid header");
            header.replication_sequence = seq;
            header.replication_timestamp = ts;
            let bytes = header.to_bytes();
            assert_eq!(bytes[88], flags, "{seq:?} {ts:?}");
            let parsed = Header::from_bytes(&bytes).expect("valid header");
            assert_eq!(parsed.replication_sequence, seq);
            assert_eq!(parsed.replication_timestamp, ts);
        }
    }

    /// A payload under a clear presence bit is refused, each field checked
    /// on its own with the other present and valid, and so are unknown bits.
    #[test]
    fn header_rejects_inconsistent_replication_presence() {
        let mut header = Header::from_bytes(&valid_header_bytes()).expect("valid header");
        header.replication_timestamp = Some(5);
        let mut bytes = header.to_bytes();
        bytes[96..104].copy_from_slice(&7i64.to_le_bytes());
        assert!(matches!(
            Header::from_bytes(&bytes),
            Err(FormatError::InvalidMetadata(m)) if m.contains("sequence")
        ));

        let mut header = Header::from_bytes(&valid_header_bytes()).expect("valid header");
        header.replication_sequence = Some(5);
        let mut bytes = header.to_bytes();
        bytes[104..112].copy_from_slice(&(-1i64).to_le_bytes());
        assert!(matches!(
            Header::from_bytes(&bytes),
            Err(FormatError::InvalidMetadata(m)) if m.contains("timestamp")
        ));

        let mut bytes = valid_header_bytes();
        bytes[88] = 0b100;
        assert!(matches!(
            Header::from_bytes(&bytes),
            Err(FormatError::InvalidMetadata(m)) if m.contains("flags")
        ));
    }

    /// Every level field, not just the street level. A test that pokes one of
    /// three byte positions cannot tell a check on all three from a check on
    /// the one it happens to poke.
    #[test]
    fn header_rejects_out_of_range_s2_levels_in_every_field() {
        assert!(
            Header::from_bytes(&valid_header_bytes()).is_ok(),
            "the baseline header must parse, or every case below is vacuous"
        );
        for (name, byte) in [("street", 8usize), ("coarse", 9), ("admin", 10)] {
            let mut header = valid_header_bytes();
            header[byte] = 31;
            let err = Header::from_bytes(&header)
                .expect_err("an out-of-range S2 level must be rejected while reading");
            assert!(
                err.to_string().contains("S2 cell levels must be in 0..=30"),
                "{name}: unexpected error: {err}"
            );
        }
    }

    /// The ordering rule is a separate rule from the range rule and needs its
    /// own case: a header with coarse >= street is in range on every field,
    /// so the range check above cannot catch it. Without this the ordering
    /// check could be deleted outright and nothing would fail.
    #[test]
    fn header_rejects_coarse_level_not_finer_than_street_level() {
        for coarse in [17u8, 18, 30] {
            let mut header = valid_header_bytes();
            header[9] = coarse;
            let err = Header::from_bytes(&header)
                .expect_err("coarse level at or above street level must be rejected");
            assert!(
                err.to_string()
                    .contains("must be less than street S2 level"),
                "coarse={coarse}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn header_rejects_invalid_search_radii() {
        assert!(
            Header::from_bytes(&valid_header_bytes()).is_ok(),
            "the baseline header must parse, or every case below is vacuous"
        );
        for byte in [16usize, 20] {
            for zero in [0.0f32, -0.0] {
                let mut header = valid_header_bytes();
                header[byte..byte + 4].copy_from_slice(&zero.to_le_bytes());
                let err = Header::from_bytes(&header)
                    .expect_err("a zero search radius can never answer and must be rejected");
                assert!(
                    err.to_string().contains("must be positive"),
                    "radius {zero} at {byte}: unexpected error: {err}"
                );
            }
        }
        for (name, byte) in [("fine", 16usize), ("coarse", 20)] {
            for radius in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
                let mut header = valid_header_bytes();
                header[byte..byte + 4].copy_from_slice(&radius.to_le_bytes());
                let err = Header::from_bytes(&header)
                    .expect_err("a non-finite or negative search radius must be rejected");
                assert!(
                    err.to_string()
                        .contains("must be a finite non-negative number"),
                    "{name} radius {radius}: unexpected error: {err}"
                );
            }
        }
    }

    /// Each radius is bounded by the cell width at its own level: the fine
    /// radius by the street level, the coarse radius by the coarse level.
    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn header_rejects_radii_past_the_searched_reach_of_their_level() {
        let cap = crate::tunables::GEOCODE_MAX_RADIUS_CELL_WIDTHS;
        for (name, byte, level) in [("fine", 16usize, 17u8), ("coarse", 20, 14)] {
            let max = cap * min_cell_width_m(level);
            let at = (max as f32).next_down();
            let mut header = valid_header_bytes();
            header[byte..byte + 4].copy_from_slice(&at.to_le_bytes());
            assert!(
                Header::from_bytes(&header).is_ok(),
                "{name}: a radius within the cap must parse"
            );
            let past = (max as f32).next_up().next_up();
            header[byte..byte + 4].copy_from_slice(&past.to_le_bytes());
            let err =
                Header::from_bytes(&header).expect_err("a radius past the cap must be refused");
            assert!(
                err.to_string()
                    .contains(&format!("is too wide for S2 level {level}")),
                "{name}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn header_roundtrip() {
        let header = Header {
            street_cell_level: 17,
            coarse_cell_level: 14,
            admin_cell_level: 10,
            admin_tolerance_m: 20.0,
            fine_search_radius_m: 75.0,
            coarse_search_radius_m: 1000.0,
            replication_sequence: Some(4704),
            replication_timestamp: Some(1_700_000_000),
            addr_point_count: 3_000_000,
            street_way_count: 1_800_000,
            interp_way_count: 100_000,
            admin_polygon_count: 5_000,
            geo_cell_count: 1_500_000,
            coarse_cell_count: 200_000,
            admin_cell_count: 50_000,
            input_xxh3_128: 0x903d_7f6c_0000_0000_0000_0000_0000_0001,
            input_bytes: 88_000_000_000,
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), HEADER_SIZE);
        let parsed = Header::from_bytes(&bytes).expect("valid header");
        assert_eq!(bytes[4..8], FORMAT_VERSION.to_le_bytes());
        assert_eq!(parsed.street_cell_level, 17);
        assert_eq!(parsed.coarse_cell_level, 14);
        assert_eq!(parsed.admin_cell_level, 10);
        assert_eq!(parsed.admin_tolerance_m.to_bits(), 20.0_f32.to_bits());
        assert!((parsed.fine_search_radius_m - 75.0).abs() < f32::EPSILON);
        assert!((parsed.coarse_search_radius_m - 1000.0).abs() < f32::EPSILON);
        assert_eq!(parsed.replication_sequence, Some(4704));
        assert_eq!(parsed.replication_timestamp, Some(1_700_000_000));
        assert_eq!(parsed.addr_point_count, 3_000_000);
        assert_eq!(parsed.street_way_count, 1_800_000);
        assert_eq!(parsed.interp_way_count, 100_000);
        assert_eq!(parsed.admin_polygon_count, 5_000);
        assert_eq!(parsed.geo_cell_count, 1_500_000);
        assert_eq!(parsed.coarse_cell_count, 200_000);
        assert_eq!(parsed.admin_cell_count, 50_000);
        assert_eq!(parsed.input_xxh3_128, header.input_xxh3_128);
        assert_eq!(parsed.input_bytes, 88_000_000_000);
    }

    #[test]
    fn interpolation_wire_values_are_closed() {
        for value in 0..=u8::MAX {
            let parsed = InterpolationType::try_from(value);
            assert_eq!(parsed.is_ok(), value <= 10, "wire value {value}");
            if let Ok(mode) = parsed {
                assert_eq!(mode.to_wire(), value);
            }
            assert_eq!(ParentKind::try_from(value).is_ok(), value <= 1);
        }
        assert_eq!(InterpolationType::All.to_wire(), 0);
        assert_eq!(InterpolationType::Even.to_wire(), 1);
        assert_eq!(InterpolationType::Odd.to_wire(), 2);
    }

    #[test]
    fn interpolation_tags_name_the_modes_nominatim_steps() {
        assert_eq!(
            InterpolationType::from_tag("all"),
            Some(InterpolationType::All)
        );
        assert_eq!(
            InterpolationType::from_tag("1"),
            Some(InterpolationType::All)
        );
        assert_eq!(
            InterpolationType::from_tag("even"),
            Some(InterpolationType::Even)
        );
        assert_eq!(
            InterpolationType::from_tag("odd"),
            Some(InterpolationType::Odd)
        );
        for n in 2..=9u8 {
            let tag = n.to_string();
            let mode = InterpolationType::from_tag(&tag).expect("a digit step");
            assert_eq!(mode.step(), u32::from(n));
        }
        for tag in ["alphabetic", "0", "10", "", "2 ", "x"] {
            assert_eq!(InterpolationType::from_tag(tag), None, "{tag:?}");
        }
    }

    fn every(n: u8) -> InterpolationType {
        InterpolationType::Every(InterpolationStep::new(n).expect("a step in 2..=9"))
    }

    #[test]
    fn a_section_answers_only_with_a_number_between_its_anchors() {
        assert!(!InterpolationType::Even.answers(10, 12));
        assert!(InterpolationType::Even.answers(10, 14));
        assert!(!InterpolationType::Even.answers(10, 13));
        assert!(!InterpolationType::Odd.answers(10, 20));
        assert!(!InterpolationType::All.answers(10, 11));
        assert!(!InterpolationType::All.answers(0, 11));
        assert!(!InterpolationType::All.answers(5, 5));
        assert!(!every(4).answers(10, 14));
        assert!(every(4).answers(10, 15));
        assert!(every(4).answers(21, 10));
    }

    #[test]
    fn stepped_numbers_run_from_the_lower_anchor_whichever_way_the_way_runs() {
        // 10..21 by 4: 10, 14, 18 and the anchor 21; 18 and 21 meet at 19.5.
        let mode = every(4);
        let at = |t: f64| mode.number_at(10, 21, t).expect("answers");
        let reversed = |t: f64| mode.number_at(21, 10, 1.0 - t).expect("answers");
        for (t, expected) in [
            (0.0, 10),
            (0.1, 10),
            (0.5, 14),
            (0.75, 18),
            (9.0 / 11.0, 18),
            (9.6 / 11.0, 21),
            (1.0, 21),
        ] {
            assert_eq!(at(t), expected, "t {t}");
            assert_eq!(reversed(t), expected, "reversed t {t}");
        }
        // A tie goes to the lower number in both directions.
        assert_eq!(InterpolationType::All.number_at(10, 12, 0.25), Some(10));
        assert_eq!(InterpolationType::All.number_at(12, 10, 0.75), Some(10));
        assert_eq!(InterpolationType::Even.number_at(10, 20, 0.5), Some(14));
        assert_eq!(InterpolationType::Even.number_at(20, 10, 0.5), Some(14));
        assert_eq!(InterpolationType::Even.number_at(10, 20, 0.6), Some(16));
        assert_eq!(InterpolationType::All.number_at(10, 20, f64::NAN), None);
        assert_eq!(InterpolationType::All.number_at(10, 20, 7.0), Some(20));
        assert_eq!(InterpolationType::All.number_at(10, 11, 0.5), None);
    }

    #[test]
    fn header_bad_magic() {
        let mut bytes = [0u8; HEADER_SIZE];
        bytes[0..4].copy_from_slice(b"XXXX");
        assert!(matches!(
            Header::from_bytes(&bytes),
            Err(FormatError::BadMagic)
        ));
    }

    #[test]
    fn header_bad_version() {
        let mut bytes = [0u8; HEADER_SIZE];
        bytes[0..4].copy_from_slice(&HEADER_MAGIC);
        bytes[4..8].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(
            Header::from_bytes(&bytes),
            Err(FormatError::UnsupportedVersion(99))
        ));
    }

    #[test]
    fn version_nine_requires_rebuild() {
        let mut bytes = valid_header_bytes();
        bytes[4..8].copy_from_slice(&9u32.to_le_bytes());
        assert!(matches!(
            Header::from_bytes(&bytes),
            Err(FormatError::UnsupportedVersion(9))
        ));
    }

    #[test]
    fn version_two_requires_rebuild() {
        let mut bytes = valid_header_bytes();
        bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
        let err = Header::from_bytes(&bytes).expect_err("version 2 must be rejected");
        assert!(matches!(err, FormatError::UnsupportedVersion(2)));
        // The message is the entire user-facing surface for this - there is no
        // CLI query command - so it must name the remedy, not just the number.
        let message = err.to_string();
        assert!(
            message.contains("rebuild"),
            "v2 rejection must tell the user to rebuild, got: {message}"
        );
        assert!(
            message.contains("`build_geocode_index`"),
            "v2 rejection must name the operation that rebuilds, got: {message}"
        );
    }

    #[test]
    fn geo_cell_roundtrip() {
        let cell = GeoCell {
            cell_id: 0x1234_5678_9ABC_DEF0,
            street_offset: 0xAAAA_BBBB_CCCC_DDDD,
            addr_offset: 0x1111_2222_3333_4444,
            interp_offset: NO_DATA_U64,
        };
        let bytes = cell.to_bytes();
        let parsed = GeoCell::from_bytes(&bytes);
        assert_eq!(parsed.cell_id, cell.cell_id);
        assert_eq!(parsed.street_offset, cell.street_offset);
        assert_eq!(parsed.addr_offset, cell.addr_offset);
        assert_eq!(parsed.interp_offset, NO_DATA_U64);
    }

    #[test]
    fn segment_ref_roundtrip() {
        let sr = SegmentRef {
            way_index: 42_000,
            segment_index: 17,
        };
        let bytes = sr.to_bytes();
        let parsed = SegmentRef::from_bytes(&bytes);
        assert_eq!(parsed, sr);
    }

    #[test]
    fn street_way_roundtrip() {
        let way = StreetWay {
            node_offset: 24_000_000_000, // >4 GB
            name_offset: 12345,
            node_count: 50,
        };
        let bytes = way.to_bytes();
        let parsed = StreetWay::from_bytes(&bytes);
        assert_eq!(parsed.node_offset, 24_000_000_000);
        assert_eq!(parsed.name_offset, 12345);
        assert_eq!(parsed.node_count, 50);
    }

    #[test]
    fn addr_point_roundtrip() {
        let pt = AddrPoint {
            lat_e7: 556_761_000,
            lon_e7: 125_683_000,
            housenumber_offset: 100,
            street_offset: 200,
            postcode_offset: 0, // no postcode
            place_offset: 300,
        };
        let bytes = pt.to_bytes();
        let parsed = AddrPoint::from_bytes(&bytes);
        assert_eq!(parsed.lat_e7, 556_761_000);
        assert_eq!(parsed.lon_e7, 125_683_000);
        assert_eq!(parsed.housenumber_offset, 100);
        assert_eq!(parsed.street_offset, 200);
        assert_eq!(parsed.postcode_offset, 0);
        assert_eq!(parsed.place_offset, 300);
    }

    #[test]
    fn interp_way_roundtrip() {
        let iw = InterpWay {
            node_offset: 50000,
            parent_offset: 300,
            start_number: 2,
            end_number: 50,
            node_count: 5,
            interpolation_type: 1, // even
            parent_kind: 1,
            prefix_offset: 16,
            total_len: 0.25,
        };
        let bytes = iw.to_bytes();
        let parsed = InterpWay::from_bytes(&bytes);
        assert_eq!(parsed.node_offset, 50000);
        assert_eq!(parsed.parent_offset, 300);
        assert_eq!(parsed.start_number, 2);
        assert_eq!(parsed.end_number, 50);
        assert_eq!(parsed.node_count, 5);
        assert_eq!(parsed.interpolation_type, 1);
        assert_eq!(parsed.parent_kind, 1);
        assert_eq!(parsed.prefix_offset, 16);
        assert_eq!(parsed.total_len.to_bits(), 0.25f64.to_bits());
    }

    #[test]
    fn admin_polygon_roundtrip() {
        let poly = AdminPolygon {
            area: 123.456,
            vertex_offset: u64::from(u32::MAX) + 8000,
            vertex_count: 500,
            name_offset: 400,
            country_code_offset: 42, // string pool offset for "DK"
            admin_level: 2,
        };
        let bytes = poly.to_bytes();
        assert_eq!(bytes.len(), 26);
        assert_eq!(bytes[25], 0, "the reserved byte is written as zero");
        assert_eq!(
            u64::from_le_bytes(bytes[4..12].try_into().expect("8-byte vertex offset")),
            poly.vertex_offset,
            "independent byte decoder must see the full producer offset"
        );
        let parsed = AdminPolygon::from_bytes(&bytes);
        assert!((parsed.area - 123.456).abs() < 0.001);
        assert_eq!(parsed.vertex_offset, u64::from(u32::MAX) + 8000);
        assert_eq!(parsed.vertex_count, 500);
        assert_eq!(parsed.name_offset, 400);
        assert_eq!(parsed.country_code_offset, 42);
        assert_eq!(parsed.admin_level, 2);
    }

    #[test]
    fn admin_cell_roundtrip_preserves_offset_past_four_gibibytes() {
        let cell = AdminCell {
            cell_id: 0x1234_5678_9abc_def0,
            entries_offset: u64::from(u32::MAX) + 123,
        };
        let bytes = cell.to_bytes();
        assert_eq!(
            u64::from_le_bytes(bytes[8..16].try_into().expect("8-byte entries offset")),
            cell.entries_offset,
            "independent byte decoder must see the full producer offset"
        );
        let parsed = AdminCell::from_bytes(&bytes);
        assert_eq!(parsed.cell_id, cell.cell_id);
        assert_eq!(parsed.entries_offset, cell.entries_offset);
    }

    #[test]
    fn pool_string_distinguishes_empty_from_corruption() {
        let pool = b"\x00\x05valid\x03b\xffd\x0atruncated";
        assert_eq!(read_pool_string(pool, 0), Some(""));
        assert_eq!(read_pool_string(pool, 1), Some("valid"));
        assert_eq!(read_pool_string(pool, 7), None, "invalid UTF-8");
        assert_eq!(read_pool_string(pool, 11), None, "entry past the pool");
        assert_eq!(read_pool_string(pool, 99), None, "out-of-bounds offset");
        assert_eq!(
            read_pool_string(b"not-empty", 0),
            None,
            "offset zero needs the length-zero sentinel"
        );
        assert_eq!(read_pool_string(b"\x80\x00", 0), None, "overlong prefix");
        assert_eq!(read_pool_string(b"\x80", 0), None, "truncated prefix");
        assert_eq!(
            read_pool_string(b"\xff\xff\xff\xff\x1f", 0),
            None,
            "prefix above u32"
        );
    }

    /// The pool is length-delimited, so a value holding a NUL reads back
    /// whole rather than as the prefix before it.
    #[cfg(feature = "geocode-builder")]
    #[test]
    fn pool_string_round_trips_every_value() {
        let long_a = "a".repeat(0x7F);
        let long_b = "b".repeat(0x80);
        let long_c = "c".repeat(0x4000);
        let values = ["10\0a", "\0", "Main Street", &long_a, &long_b, &long_c];
        let mut pool = vec![0u8];
        let mut offsets = Vec::new();
        for value in values {
            let len = u32::try_from(value.len()).expect("test length");
            let before = pool.len();
            offsets.push(u32::try_from(before).expect("test offset"));
            push_pool_string(&mut pool, value, len);
            assert_eq!(
                pool.len() - before,
                pool_prefix_len(len) + value.len(),
                "prefix width for {} bytes",
                value.len()
            );
        }
        for (value, offset) in values.iter().zip(offsets) {
            assert_eq!(read_pool_string(&pool, offset), Some(*value));
        }
        for (len, width) in [
            (0, 1),
            (0x7F, 1),
            (0x80, 2),
            (0x3FFF, 2),
            (0x4000, 3),
            (0x1F_FFFF, 3),
            (0x20_0000, 4),
            (0x0FFF_FFFF, 4),
            (0x1000_0000, 5),
            (u32::MAX, 5),
        ] {
            assert_eq!(pool_prefix_len(len), width, "{len:#x}");
            let mut prefix = Vec::new();
            push_pool_string(&mut prefix, "", len);
            assert_eq!(prefix.len(), width, "encoded width of {len:#x}");
        }
    }

    #[test]
    fn node_coord_roundtrip() {
        let nc = NodeCoord {
            lat_e7: -556_761_000,
            lon_e7: 125_683_000,
        };
        let bytes = nc.to_bytes();
        let parsed = NodeCoord::from_bytes(&bytes);
        assert_eq!(parsed, nc);
    }

    #[test]
    fn ring_sentinel() {
        let bytes = RING_SENTINEL.to_bytes();
        let parsed = NodeCoord::from_bytes(&bytes);
        assert_eq!(parsed, RING_SENTINEL);
    }

    // -----------------------------------------------------------------------
    // parse_polygon_rings tests
    // -----------------------------------------------------------------------

    fn nc(lat: i32, lon: i32) -> NodeCoord {
        NodeCoord {
            lat_e7: lat,
            lon_e7: lon,
        }
    }

    #[test]
    fn parse_polygon_rings_single_ring() {
        // Three vertices, no sentinel → exterior only, no holes
        let coords = vec![nc(10, 20), nc(30, 40), nc(50, 60)];
        let (exterior, holes) = parse_polygon_rings(coords.into_iter());
        assert_eq!(exterior.len(), 3);
        assert!(holes.is_empty());
    }

    #[test]
    fn parse_polygon_rings_exterior_plus_hole() {
        // Exterior ring, then RING_SENTINEL, then hole ring
        let coords = vec![
            nc(10, 20),
            nc(30, 40),
            nc(50, 60),
            RING_SENTINEL,
            nc(15, 25),
            nc(35, 45),
            nc(55, 65),
        ];
        let (exterior, holes) = parse_polygon_rings(coords.into_iter());
        assert_eq!(exterior.len(), 3);
        assert_eq!(holes.len(), 1);
        assert_eq!(holes[0].len(), 3);
    }

    #[test]
    fn parse_polygon_rings_short_ring_dropped() {
        // A ring with fewer than 3 vertices gets dropped
        let coords = vec![
            nc(10, 20),
            nc(30, 40), // 2 vertices - too short
        ];
        let (exterior, holes) = parse_polygon_rings(coords.into_iter());
        assert!(exterior.is_empty());
        assert!(holes.is_empty());
    }

    #[test]
    fn parse_polygon_rings_empty_input() {
        let coords: Vec<NodeCoord> = vec![];
        let (exterior, holes) = parse_polygon_rings(coords.into_iter());
        assert!(exterior.is_empty());
        assert!(holes.is_empty());
    }

    #[test]
    fn parse_polygon_rings_consecutive_sentinels_no_empty_rings() {
        // Multiple sentinels in a row should not produce empty rings
        let coords = vec![
            nc(10, 20),
            nc(30, 40),
            nc(50, 60),
            RING_SENTINEL,
            RING_SENTINEL,
            RING_SENTINEL,
            nc(15, 25),
            nc(35, 45),
            nc(55, 65),
        ];
        let (exterior, holes) = parse_polygon_rings(coords.into_iter());
        assert_eq!(exterior.len(), 3);
        assert_eq!(
            holes.len(),
            1,
            "consecutive sentinels should not create empty rings"
        );
        assert_eq!(holes[0].len(), 3);
    }

    #[test]
    fn ring_sentinel_values() {
        // Verify RING_SENTINEL uses i32::MIN, not (0, 0)
        assert_eq!(RING_SENTINEL.lat_e7, i32::MIN);
        assert_eq!(RING_SENTINEL.lon_e7, i32::MIN);
    }

    // -----------------------------------------------------------------------
    // Wire layout, checked independently of the record codec
    // -----------------------------------------------------------------------

    /// The format's record sizes, written out rather than derived: `SIZE` is
    /// computed from each field list, so a field added or retyped by mistake
    /// changes it silently unless something states the expected value.
    #[test]
    fn record_sizes_are_the_format_sizes() {
        assert_eq!(GeoCell::SIZE, 32);
        assert_eq!(SegmentRef::SIZE, 6);
        assert_eq!(AddrEntry::SIZE, 4);
        assert_eq!(StreetWay::SIZE, 14);
        assert_eq!(AddrPoint::SIZE, 24);
        assert_eq!(InterpWay::SIZE, 40);
        assert_eq!(AdminCell::SIZE, 16);
        assert_eq!(AdminPolygon::SIZE, 26);
        assert_eq!(NodeCoord::SIZE, 8);
        assert_eq!(AdminEntry::SIZE, 4);
        assert_eq!(LIST_COUNT_SIZE, 2);
    }

    /// Byte positions written out by hand. A round trip through the same
    /// codec cannot catch a layout error both directions share.
    #[test]
    fn records_encode_fields_at_their_format_offsets() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        expected.extend_from_slice(&0x1112_1314u32.to_le_bytes());
        expected.extend_from_slice(&0x2122u16.to_le_bytes());
        let way = StreetWay {
            node_offset: 0x0102_0304_0506_0708,
            name_offset: 0x1112_1314,
            node_count: 0x2122,
        };
        assert_eq!(way.to_bytes().as_slice(), expected.as_slice());

        let iw = InterpWay {
            node_offset: 7,
            parent_offset: 8,
            start_number: 9,
            end_number: 10,
            node_count: 11,
            interpolation_type: 2,
            parent_kind: 1,
            prefix_offset: 16,
            total_len: 0.25,
        };
        let bytes = iw.to_bytes();
        assert_eq!(&bytes[0..8], &7u64.to_le_bytes());
        assert_eq!(&bytes[8..12], &8u32.to_le_bytes());
        assert_eq!(&bytes[12..16], &9u32.to_le_bytes());
        assert_eq!(&bytes[16..20], &10u32.to_le_bytes());
        assert_eq!(&bytes[20..22], &11u16.to_le_bytes());
        assert_eq!(bytes[22], 2);
        assert_eq!(bytes[23], 1);
        assert_eq!(&bytes[24..32], &16u64.to_le_bytes());
        assert_eq!(&bytes[32..40], &0.25f64.to_le_bytes());

        let pt = AddrPoint {
            lat_e7: -1,
            lon_e7: 2,
            housenumber_offset: 3,
            street_offset: 4,
            postcode_offset: 5,
            place_offset: 6,
        };
        let bytes = pt.to_bytes();
        assert_eq!(&bytes[0..4], &(-1i32).to_le_bytes());
        assert_eq!(&bytes[4..8], &2i32.to_le_bytes());
        assert_eq!(&bytes[8..12], &3u32.to_le_bytes());
        assert_eq!(&bytes[12..16], &4u32.to_le_bytes());
        assert_eq!(&bytes[16..20], &5u32.to_le_bytes());
        assert_eq!(&bytes[20..24], &6u32.to_le_bytes());

        let sr = SegmentRef {
            way_index: 0xAABB_CCDD,
            segment_index: 0xEEFF,
        };
        assert_eq!(sr.to_bytes(), [0xDD, 0xCC, 0xBB, 0xAA, 0xFF, 0xEE]);

        let gc = GeoCell {
            cell_id: 1,
            street_offset: 2,
            addr_offset: 3,
            interp_offset: 4,
        };
        let bytes = gc.to_bytes();
        assert_eq!(&bytes[16..24], &3u64.to_le_bytes(), "addr_offset");
        assert_eq!(&bytes[24..32], &4u64.to_le_bytes(), "interp_offset");

        let nc = NodeCoord {
            lat_e7: 0x0102_0304,
            lon_e7: -2,
        };
        assert_eq!(&nc.to_bytes()[0..4], &0x0102_0304i32.to_le_bytes());
        assert_eq!(
            AddrEntry {
                addr_index: 0x0A0B_0C0D
            }
            .to_bytes(),
            [0x0D, 0x0C, 0x0B, 0x0A]
        );
    }

    /// The scratch record's on-disk layout, and its in-memory size: Stage B
    /// holds windows of decoded records at the build's peak, so growing the
    /// struct past 16 bytes is a memory change, not a refactor.
    #[cfg(feature = "geocode-builder")]
    #[test]
    fn bucket_record_layout() {
        let record = BucketRecord {
            cell_id: 0x0102_0304_0506_0708,
            entry_type: BUCKET_ENTRY_INTERP,
            index: 0x1112_1314,
            segment: 0x2122,
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        expected.push(2);
        expected.extend_from_slice(&0x1112_1314u32.to_le_bytes());
        expected.extend_from_slice(&0x2122u16.to_le_bytes());
        assert_eq!(BucketRecord::SIZE, 15);
        assert_eq!(record.to_bytes().as_slice(), expected.as_slice());
        assert_eq!(BucketRecord::from_bytes(&record.to_bytes()), record);
        assert_eq!(std::mem::size_of::<BucketRecord>(), 16);
    }

    #[test]
    fn admin_polygon_ignores_its_reserved_byte_on_read() {
        let poly = AdminPolygon {
            area: f32::from_bits(0x7FC0_0001),
            vertex_offset: 1,
            vertex_count: 2,
            name_offset: 3,
            country_code_offset: 4,
            admin_level: 5,
        };
        let mut bytes = poly.to_bytes();
        bytes[25] = 0xFF;
        let parsed = AdminPolygon::from_bytes(&bytes);
        assert_eq!(parsed.admin_level, 5);
        assert_eq!(
            parsed.area.to_bits(),
            0x7FC0_0001,
            "float bits survive, NaN payload included"
        );
        assert_eq!(parsed.to_bytes()[25], 0);
    }

    #[test]
    fn admin_entry_packs_the_interior_flag_into_the_high_bit() {
        let plain = AdminEntry::new(7, false).expect("small index");
        let interior = AdminEntry::new(7, true).expect("small index");
        assert_eq!(plain.to_bytes(), 7u32.to_le_bytes());
        assert_eq!(interior.to_bytes(), (7u32 | 0x8000_0000).to_le_bytes());
        let parsed = AdminEntry::from_bytes(&interior.to_bytes());
        assert_eq!(parsed.polygon_index(), 7);
        assert!(parsed.interior());
        assert!(!plain.interior());
        assert_eq!(
            AdminEntry::new(INDEX_MASK, false).map(AdminEntry::polygon_index),
            Some(INDEX_MASK)
        );
        assert!(
            AdminEntry::new(INDEX_MASK + 1, false).is_none(),
            "an index reaching the flag bit must be refused, not masked"
        );
    }

    // -----------------------------------------------------------------------
    // Table, span and list framing
    // -----------------------------------------------------------------------

    fn coords(n: i32) -> Vec<u8> {
        (0..n).flat_map(|i| nc(i, -i).to_bytes()).collect()
    }

    #[test]
    fn table_reads_whole_records_only() {
        let mut bytes = coords(3);
        bytes.push(0xAA);
        let table = Table::<NodeCoord>::new(&bytes);
        assert_eq!(table.len(), 3);
        assert_eq!(table.get(2), Some(nc(2, -2)));
        assert_eq!(table.get(3), None, "the trailing partial record");
        assert_eq!(table.get(usize::MAX), None);
        assert_eq!(table.iter().count(), 3);
        assert!(Table::<NodeCoord>::new(&[]).get(0).is_none());
    }

    #[test]
    fn span_at_reads_the_tables_own_bytes() {
        let mut bytes = vec![0u8; 3];
        bytes.extend_from_slice(&coords(4));
        // A partial tail stays reachable as span bytes, as over the raw file.
        let table = Table::<NodeCoord>::new(&bytes);
        assert_eq!(table.len(), 4, "3 + 32 bytes holds four whole records");
        let span = table.span_at(3 + 16, 2).expect("in bounds");
        assert_eq!(span.iter().collect::<Vec<_>>(), vec![nc(2, -2), nc(3, -3)]);
        assert_eq!(table.span_at(3 + 16, 3).err(), Some(RunError::PastEnd));
        assert!(table.span_at(u64::MAX, 0).expect("zero count").is_empty());
    }

    #[test]
    fn span_is_byte_addressed_and_bounded() {
        let mut bytes = vec![0u8; 3];
        bytes.extend_from_slice(&coords(4));
        // An unaligned byte offset is legal: spans are not record-indexed.
        let span = Table::<NodeCoord>::span(&bytes, 3 + 8, 2).expect("in bounds");
        assert_eq!(span.iter().collect::<Vec<_>>(), vec![nc(1, -1), nc(2, -2)]);
        assert_eq!(span.get(2), None, "a span ends at its count, not the file");
        assert_eq!(
            Table::<NodeCoord>::span(&bytes, 3 + 8, 4).err(),
            Some(RunError::PastEnd)
        );
        assert_eq!(
            Table::<NodeCoord>::span(&bytes, u64::MAX - 1, 1).err(),
            Some(if usize::BITS >= 64 {
                RunError::SizeOverflow
            } else {
                RunError::OffsetUnaddressable
            })
        );
        assert_eq!(
            Table::<NodeCoord>::span(&bytes, 0, u64::MAX).err(),
            Some(RunError::SizeOverflow)
        );
        for offset in [0, 999, u64::MAX] {
            let empty = Table::<NodeCoord>::span(&bytes, offset, 0)
                .expect("a zero count is empty wherever it points");
            assert!(empty.is_empty());
        }
    }

    #[test]
    fn list_reads_its_count_prefix() {
        let mut bytes = vec![0xEEu8];
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&AddrEntry { addr_index: 5 }.to_bytes());
        bytes.extend_from_slice(&AddrEntry { addr_index: 6 }.to_bytes());
        let list = Table::<AddrEntry>::list(&bytes, 1).expect("well-formed list");
        assert_eq!(
            list.iter().map(|e| e.addr_index).collect::<Vec<_>>(),
            vec![5, 6]
        );
        assert_eq!(list_byte_len::<AddrEntry>(2), 10);
        assert!(
            Table::<AddrEntry>::list(&bytes, NO_DATA_U64)
                .expect("the no-data sentinel")
                .is_empty()
        );
        assert_eq!(
            Table::<AddrEntry>::list(&bytes[..bytes.len() - 1], 1).err(),
            Some(RunError::PastEnd),
            "a count that overruns the file rejects the whole list"
        );
        assert_eq!(
            Table::<AddrEntry>::list(&bytes, 10).err(),
            Some(RunError::CountOutOfBounds)
        );
        assert_eq!(
            Table::<AddrEntry>::list(&bytes, 0).err(),
            Some(RunError::PastEnd),
            "0xEE 0x02 reads as a count far past the end"
        );
    }

    #[test]
    fn find_by_key_finds_present_keys_only() {
        let cells: Vec<u8> = [10u64, 20, 30]
            .iter()
            .flat_map(|&cell_id| {
                AdminCell {
                    cell_id,
                    entries_offset: cell_id + 1,
                }
                .to_bytes()
            })
            .collect();
        let table = Table::<AdminCell>::new(&cells);
        for key in [10, 20, 30] {
            let found = table.find_by_key(key, |c| c.cell_id).expect("present key");
            assert_eq!(found.entries_offset, key + 1);
        }
        for key in [0, 15, 31, u64::MAX] {
            assert!(table.find_by_key(key, |c| c.cell_id).is_none());
        }
        assert!(
            Table::<AdminCell>::default()
                .find_by_key(10, |c| c.cell_id)
                .is_none()
        );
    }
}
