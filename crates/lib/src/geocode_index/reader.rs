//! Memory-mapped reader for the reverse geocoding index. Needs the
//! `geocode-reader` feature.
//!
//! Opens an index directory, memory-maps its files, and provides two query
//! levels: raw [`Candidates`] and ranked [`ReverseResult`]. Open an index once
//! and use the [`Reader`] for all queries. The `builder` module makes an index.
//!
//! # Example
//!
//! The latitude comes first, in degrees. The address, the street and the
//! interpolated house number are each `None` if the index has none near enough.
//!
//! ```rust,no_run
//! use std::path::Path;
//!
//! use pbfhogg::geocode_index::reader::Reader;
//!
//! # fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let reader = Reader::open(Path::new("geocode-index"))?;
//! let found = reader.query(55.6761, 12.5683)?;
//! if let Some(address) = found.address {
//!     let street = address.street.or(address.place).unwrap_or_default();
//!     println!("{street} {}, {:.0} m away", address.house_number, address.distance_m);
//! }
//! # Ok(())
//! # }
//! ```

use std::marker::PhantomData;
use std::path::Path;
use std::{error::Error, fmt};

use memmap2::Mmap;
use rayon::prelude::*;
use rustc_hash::FxHashSet;
use s2::cell::Cell;
use s2::cellid::CellID;
use s2::latlng::LatLng;

use super::format::{
    self, ADMIN_LEVEL_SLOTS, AddrEntry, AddrPoint, AdminCell, AdminEntry, AdminPolygon, GeoCell,
    HEADER_SIZE, Header, InterpPrefix, InterpWay, InterpolationType, NodeCoord, ParentKind, Record,
    Records, RunError, SegmentRef, StreetWay, Table,
};
use crate::coord_fmt::e7_to_deg;
use crate::geo;
use crate::tunables::{
    GEOCODE_CELL_BOUND_SLACK_RAD, GEOCODE_CELL_PREFIX_BITS, GEOCODE_PRESENCE_CELL_RADII,
    GEOCODE_WALK_INLINE_CELLS,
};

// ---------------------------------------------------------------------------
// Public result types
// ---------------------------------------------------------------------------

/// Ranked result from [`Reader::query`].
#[derive(Debug)]
pub struct ReverseResult<'a> {
    pub address: Option<AddressMatch<'a>>,
    pub street: Option<StreetMatch<'a>>,
    pub interpolation: Option<InterpolationMatch<'a>>,
    /// One entry per administrative level (2-10) plus postal boundaries (11),
    /// smallest-area polygon at each level.
    pub admin: Vec<AdminMatch<'a>>,
}

#[derive(Debug)]
pub struct AddressMatch<'a> {
    pub lat_e7: i32,
    pub lon_e7: i32,
    pub house_number: &'a str,
    /// The address's `addr:street`, when it has one.
    pub street: Option<&'a str>,
    /// The address's `addr:place`, when it has one. Every address names a
    /// street, a place, or both.
    pub place: Option<&'a str>,
    pub postcode: Option<&'a str>,
    pub distance_m: f64,
}

#[derive(Debug)]
pub struct StreetMatch<'a> {
    pub name: &'a str,
    pub snap_lat_e7: i32,
    pub snap_lon_e7: i32,
    pub distance_m: f64,
}

#[derive(Debug)]
pub struct InterpolationMatch<'a> {
    /// The street the range numbers along; `None` when it numbers along a
    /// place instead. Exactly one of `street` and `place` is set.
    pub street: Option<&'a str>,
    /// The `addr:place` the range numbers along, for addresses that name a
    /// place and no street.
    pub place: Option<&'a str>,
    pub house_number: u32,
    pub distance_m: f64,
}

#[derive(Debug)]
pub struct AdminMatch<'a> {
    pub admin_level: u8,
    pub name: &'a str,
    /// ISO 3166-1 alpha2, only populated for admin_level=2.
    pub country_code: Option<&'a str>,
    /// The outer ring's planar area in square decimicrodegrees (degrees
    /// times 1e7, squared; holes not subtracted), from the polygon record;
    /// a ring across the antimeridian is measured unwrapped unless it winds
    /// a pole. The smallest per level is the ranked answer.
    pub area: f32,
}

/// Raw unranked candidates from [`Reader::candidates`].
///
/// Every candidate is bound to the reader that produced it: it borrows that
/// reader, carries the index-local key [`Candidates::into_result`] ranks it
/// by, and cannot be built outside this module, so a hit from one index can
/// never be ranked by, or compute a house number from, another index's
/// records. The vectors are public so a caller can filter them.
#[derive(Debug)]
pub struct Candidates<'a> {
    pub addresses: Vec<AddressCandidate<'a>>,
    pub streets: Vec<StreetCandidate<'a>>,
    pub interpolations: Vec<InterpolationCandidate<'a>>,
    /// All admin polygons containing the query point (not collapsed per level).
    pub admin: Vec<AdminCandidate<'a>>,
}

/// A raw address hit: the match and the key it ranks by.
#[derive(Debug)]
pub struct AddressCandidate<'a> {
    hit: AddressMatch<'a>,
    key: DistanceKey<u32>,
}

/// A raw street hit: the match and the key it ranks by.
#[derive(Debug)]
pub struct StreetCandidate<'a> {
    hit: StreetMatch<'a>,
    key: DistanceKey<(u32, u16)>,
}

/// A raw admin hit: the match and the polygon record it came from, the
/// tie-break between equal areas.
#[derive(Debug)]
pub struct AdminCandidate<'a> {
    hit: AdminMatch<'a>,
    polygon_index: u32,
}

macro_rules! raw_candidate {
    ($raw:ident, $hit:ident) => {
        impl<'a> $raw<'a> {
            /// The match this candidate reports.
            pub fn hit(&self) -> &$hit<'a> {
                &self.hit
            }

            /// The match, without its ranking key.
            pub fn into_hit(self) -> $hit<'a> {
                self.hit
            }
        }

        impl<'a> std::ops::Deref for $raw<'a> {
            type Target = $hit<'a>;
            fn deref(&self) -> &$hit<'a> {
                &self.hit
            }
        }
    };
}
raw_candidate!(AddressCandidate, AddressMatch);
raw_candidate!(StreetCandidate, StreetMatch);
raw_candidate!(AdminCandidate, AdminMatch);

/// A raw interpolation hit, its house number not yet computed. It borrows
/// the reader that found it and computes against that reader only.
pub struct InterpolationCandidate<'a> {
    reader: &'a Reader,
    street: Option<&'a str>,
    place: Option<&'a str>,
    way: InterpWay,
    key: DistanceKey<(u32, u16)>,
    snap_lat_e7: i32,
    snap_lon_e7: i32,
    /// The snap's unrounded parameter along its segment, which numbering
    /// measures by.
    t: f64,
    /// The way length the search admitted the hit with.
    total_len: f64,
}

impl<'a> InterpolationCandidate<'a> {
    /// As [`InterpolationMatch::street`].
    pub fn street(&self) -> Option<&'a str> {
        self.street
    }

    /// As [`InterpolationMatch::place`].
    pub fn place(&self) -> Option<&'a str> {
        self.place
    }

    /// Index of the interpolation record in `interp_ways.bin`. A record is
    /// one section of an OSM way between two of its address nodes, so this
    /// is not an OSM way identity: one way can own several records.
    pub fn way_index(&self) -> u32 {
        self.key.id.0
    }

    pub fn segment_index(&self) -> u16 {
        self.key.id.1
    }

    pub fn snap_lat_e7(&self) -> i32 {
        self.snap_lat_e7
    }

    pub fn snap_lon_e7(&self) -> i32 {
        self.snap_lon_e7
    }

    pub fn distance_m(&self) -> f64 {
        radians_sq_to_meters(self.key.dist_sq)
    }

    /// The interpolated house number at the nearest point on the segment,
    /// measured to that point itself rather than to the snap rounded to
    /// decimicrodegrees, computed from the record this candidate was found
    /// in.
    pub fn house_number(&self) -> Option<u32> {
        self.reader.interpolated_number_at_length(
            self.way,
            self.segment_index(),
            self.t,
            self.total_len,
        )
    }
}

impl fmt::Debug for InterpolationCandidate<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InterpolationCandidate")
            .field("street", &self.street)
            .field("place", &self.place)
            .field("way_index", &self.way_index())
            .field("segment_index", &self.segment_index())
            .field("snap_lat_e7", &self.snap_lat_e7)
            .field("snap_lon_e7", &self.snap_lon_e7)
            .field("distance_m", &self.distance_m())
            .finish()
    }
}

/// The rank of a distance hit: nearer first, and on an exactly equal
/// distance the lower record identity (an address index, or a way and
/// segment index). A total order, shared by [`Reader::query`] and
/// [`Candidates::into_result`], so neither answer depends on the order the
/// search met the hits in, and the two agree.
#[derive(Debug, Clone, Copy)]
struct DistanceKey<I> {
    dist_sq: f64,
    id: I,
}

impl<I: Ord> DistanceKey<I> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.dist_sq
            .total_cmp(&other.dist_sq)
            .then_with(|| self.id.cmp(&other.id))
    }

    /// Whether `self` ranks ahead of `best`, or `best` is empty.
    fn beats(&self, best: Option<&Self>) -> bool {
        best.is_none_or(|best| self.cmp(best).is_lt())
    }
}

/// Why [`Reader::query`] or [`Reader::candidates`] failed: an invalid query
/// coordinate, or a corrupt index entry the lookup reached.
///
/// Open certifies list framing but not every entry's reference (walking every
/// entry would make each open read every entry file), so a dangling entry is
/// refused when a lookup reads it, rather than skipped: skipping it would
/// answer with fewer or farther results as if they were the whole answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QueryError {
    NonFiniteLatitude(f64),
    NonFiniteLongitude(f64),
    LatitudeOutOfRange(f64),
    LongitudeOutOfRange(f64),
    /// A cell entry names record `index` of a file holding `count` records.
    DanglingReference {
        reference: IndexReference,
        index: u32,
        count: u32,
    },
    /// A segment entry names segment `segment_index` of way `way_index`,
    /// which has no second endpoint among the way's `node_count` nodes.
    DanglingSegment {
        reference: IndexReference,
        way_index: u32,
        segment_index: u16,
        node_count: u16,
    },
}

/// The record file a corrupt cell entry refers into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexReference {
    AddressPoint,
    StreetWay,
    InterpolationWay,
    AdminPolygon,
}

impl IndexReference {
    fn file(self) -> &'static str {
        match self {
            Self::AddressPoint => format::FILE_ADDR_POINTS,
            Self::StreetWay => format::FILE_STREET_WAYS,
            Self::InterpolationWay => format::FILE_INTERP_WAYS,
            Self::AdminPolygon => format::FILE_ADMIN_POLYGONS,
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteLatitude(value) => write!(f, "query latitude ({value}) must be finite"),
            Self::NonFiniteLongitude(value) => {
                write!(f, "query longitude ({value}) must be finite")
            }
            Self::LatitudeOutOfRange(value) => write!(
                f,
                "query latitude ({value}) must be within -90 and 90 degrees"
            ),
            Self::LongitudeOutOfRange(value) => write!(
                f,
                "query longitude ({value}) must be within -180 and 180 degrees"
            ),
            Self::DanglingReference {
                reference,
                index,
                count,
            } => write!(
                f,
                "corrupt geocode index: an entry names record {index} of {}, which holds \
                 {count}",
                reference.file()
            ),
            Self::DanglingSegment {
                reference,
                way_index,
                segment_index,
                node_count,
            } => write!(
                f,
                "corrupt geocode index: an entry names segment {segment_index} of {} record \
                 {way_index}, which has no second endpoint among its {node_count} nodes",
                reference.file()
            ),
        }
    }
}

impl Error for QueryError {}

impl<'a> Candidates<'a> {
    /// Apply the ranking [`Reader::query`] applies: the nearest of each
    /// class and the smallest admin polygon per level, each by the same total
    /// order the query ranks with. Untouched candidates from one successful
    /// lookup on an index whose cell lists are complete give the query's
    /// answer at the same point.
    pub fn into_result(self) -> ReverseResult<'a> {
        let address = self
            .addresses
            .into_iter()
            .min_by(|a, b| a.key.cmp(&b.key))
            .map(AddressCandidate::into_hit);

        let street = self
            .streets
            .into_iter()
            .min_by(|a, b| a.key.cmp(&b.key))
            .map(StreetCandidate::into_hit);

        let interpolation = self
            .interpolations
            .iter()
            .min_by(|a, b| a.key.cmp(&b.key))
            .and_then(|c| {
                Some(InterpolationMatch {
                    street: c.street,
                    place: c.place,
                    house_number: c.house_number()?,
                    distance_m: c.distance_m(),
                })
            });

        let mut best_by_level: [Option<AdminCandidate<'a>>; ADMIN_LEVEL_SLOTS] = Default::default();
        for m in self.admin {
            let level = usize::from(m.hit.admin_level);
            let Some(slot) = best_by_level.get_mut(level) else {
                continue;
            };
            let best = slot.as_ref();
            if admin_ranks_before(
                m.hit.area,
                m.polygon_index,
                best.map_or(f32::MAX, |b| b.hit.area),
                best.map(|b| b.polygon_index),
            ) {
                *slot = Some(m);
            }
        }
        let admin: Vec<_> = best_by_level
            .into_iter()
            .flatten()
            .map(AdminCandidate::into_hit)
            .collect();

        ReverseResult {
            address,
            street,
            interpolation,
            admin,
        }
    }
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

/// A memory-mapped reverse geocoding index reader.
///
/// `Send + Sync` - the mappings and lookup tables are immutable after open.
pub struct Reader {
    /// Admin point-in-polygon tests run by this reader since it was opened
    /// or last reset. Per reader, so a test observes only its own queries.
    #[cfg(pbfhogg_test_hooks)]
    admin_pip_calls: std::sync::atomic::AtomicUsize,

    header: Header,
    fine_max_dist_sq: f64,
    coarse_max_dist_sq: f64,
    /// Level of the cells [`Reader::possibly_within`] proves a region empty
    /// with: wide enough that the 3x3 block around a query usually reaches
    /// past the coarse radius.
    presence_level: u8,
    /// IDs, ascending, of the coarse cells that list interpolation segments.
    /// Interpolation ways are rare, so this is small, and it lets a query far
    /// from any skip the coarse search for them.
    coarse_interp_cells: Vec<u64>,

    geo_cells: GeoCells,
    street_entries: Lists<SegmentRef>,
    addr_entries: Lists<AddrEntry>,
    interp_entries: Lists<SegmentRef>,
    coarse_geo_cells: GeoCells,
    coarse_street_entries: Lists<SegmentRef>,
    coarse_addr_entries: Lists<AddrEntry>,
    coarse_interp_entries: Lists<SegmentRef>,
    street_ways: Records<StreetWay>,
    street_nodes: Records<NodeCoord>,
    addr_points: Records<AddrPoint>,
    interp_ways: Records<InterpWay>,
    interp_nodes: Records<NodeCoord>,
    interp_prefixes: Records<InterpPrefix>,
    admin_cells: Records<AdminCell>,
    admin_entries: Lists<AdminEntry>,
    admin_polygons: Records<AdminPolygon>,
    admin_vertices: Records<NodeCoord>,
    strings: Mmap,
}

struct GeoCells {
    records: Records<GeoCell>,
    prefix_shift: u32,
    first_prefix: usize,
    /// The first record at or after each prefix, plus a terminal offset.
    prefix_starts: Vec<usize>,
}

impl GeoCells {
    fn new(records: Records<GeoCell>) -> Self {
        Self {
            records,
            prefix_shift: 0,
            first_prefix: 0,
            prefix_starts: Vec::new(),
        }
    }

    /// Called after validation has established strictly increasing cell IDs.
    /// Every prefix is one contiguous range in that order. Skipped prefixes
    /// share the next populated prefix's start and give an empty range.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the shifted prefix uses at most GEOCODE_CELL_PREFIX_BITS (19) bits"
    )]
    fn index_prefixes(&mut self) {
        let cells = self.records.table();
        let bits = cells.len().max(2).ilog2().min(GEOCODE_CELL_PREFIX_BITS);
        self.prefix_shift = u64::BITS - bits;
        self.first_prefix = cells
            .get(0)
            .map_or(0, |cell| (cell.cell_id >> self.prefix_shift) as usize);
        for (index, cell) in cells.iter().enumerate() {
            let prefix = (cell.cell_id >> self.prefix_shift) as usize - self.first_prefix;
            if prefix >= self.prefix_starts.len() {
                self.prefix_starts.resize(prefix + 1, index);
            }
        }
        self.prefix_starts.push(cells.len());
    }

    #[inline]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the shifted prefix uses at most GEOCODE_CELL_PREFIX_BITS (19) bits after open"
    )]
    fn find(&self, id: u64) -> Option<GeoCell> {
        let prefix = ((id >> self.prefix_shift) as usize).checked_sub(self.first_prefix)?;
        let &[start, end] = self.prefix_starts.get(prefix..)?.first_chunk()?;
        self.records
            .table()
            .subtable(start..end)?
            .find_by_key(id, |cell| cell.cell_id)
    }
}

/// A mapped file of length-prefixed lists of `T`, one per cell. (Files that
/// share a record type - the street and interpolation entry files - are bound
/// to their roles only by the field they are opened into.)
struct Lists<T> {
    map: Mmap,
    record: PhantomData<fn() -> T>,
}

impl<T: Record> Lists<T> {
    #[cfg(test)]
    fn map(path: &Path) -> Result<Self> {
        Ok(Self {
            map: format::mmap_or_empty(path)?,
            record: PhantomData,
        })
    }

    fn map_file(file: &std::fs::File, path: &Path) -> Result<Self> {
        Ok(Self {
            map: format::mmap_file_or_empty(file, path)?,
            record: PhantomData,
        })
    }

    #[inline]
    fn list(&self, offset: u64) -> std::result::Result<Table<'_, T>, RunError> {
        Table::list(&self.map, offset)
    }

    /// The list at `offset` for a query. Open validated every list a cell
    /// names, so a malformed one is unreachable here; it reads as empty
    /// rather than failing the query.
    #[inline]
    fn entries(&self, offset: u64) -> Table<'_, T> {
        self.list(offset).unwrap_or_default()
    }
}

type Result<T> = crate::Result<T>;

/// A malformed index file: the index content is bad, not the request.
fn corrupt(msg: impl Into<std::borrow::Cow<'static, str>>) -> crate::Error {
    crate::Error::invalid_data(msg)
}

/// A validation failure while checking record `index` of `file`.
#[cold]
fn in_record(err: crate::Error, file: &str, index: usize) -> crate::Error {
    err.context(format!("{file} record {index}"))
}

/// The index directory an open reads every file from: on Unix a handle every
/// file is opened relative to, elsewhere its path. `name` names it in errors
/// (empty for a caller's handle, so errors name the bare file) and is never
/// resolved on Unix.
struct IndexDir<'a> {
    #[cfg(unix)]
    handle: std::os::fd::BorrowedFd<'a>,
    name: &'a Path,
}

impl IndexDir<'_> {
    fn label(&self, file: &str) -> std::path::PathBuf {
        self.name.join(file)
    }

    #[cfg(unix)]
    fn open(&self, file: &str) -> Result<std::fs::File> {
        crate::read::input::open_at(self.handle, file, &self.label(file))
    }

    #[cfg(not(unix))]
    fn open(&self, file: &str) -> Result<std::fs::File> {
        crate::read::input::open(&self.label(file))
    }

    fn read(&self, file: &str) -> Result<Vec<u8>> {
        use std::io::Read;
        let mut bytes = Vec::new();
        self.open(file)?.read_to_end(&mut bytes).map_err(|e| {
            crate::Error::from(e).context(format!("failed to read {}", self.label(file).display()))
        })?;
        Ok(bytes)
    }

    fn mmap(&self, file: &str) -> Result<Mmap> {
        format::mmap_file_or_empty(&self.open(file)?, &self.label(file))
    }

    fn records<T: Record>(&self, file: &str) -> Result<Records<T>> {
        Records::map_file(&self.open(file)?, &self.label(file))
    }

    fn lists<T: Record>(&self, file: &str) -> Result<Lists<T>> {
        Lists::map_file(&self.open(file)?, &self.label(file))
    }
}

impl Reader {
    /// Open an index directory. Memory-maps all files.
    ///
    /// Opening performs a structural validation pass, so its work grows with
    /// the number of fine and coarse cells, admin cells, street and
    /// interpolation ways, address points, and admin polygons. It checks
    /// header-counted record-file lengths, every cell's entry-list span, each
    /// geometry span, and every string offset referenced by a way, address
    /// point, or polygon.
    /// The string checks read each referenced string's length prefix and
    /// bytes.
    /// This touches file-backed mmap pages and can fault them into memory.
    /// It also checks that cell IDs are strictly ascending, that the string
    /// pool begins with its empty-string sentinel, and each admin polygon's
    /// area and level.
    /// Coordinate payloads and individual cell-entry references are not
    /// scanned; a query that reads an entry naming a record past its file
    /// fails with [`QueryError::DanglingReference`] or
    /// [`QueryError::DanglingSegment`] rather than skipping it. The
    /// builder's smoke test runs the same structural checks in parallel,
    /// so this validation is also part of build time. There is no unvalidated open: a caller that
    /// reopens an index it has just built or checksummed pays this pass again
    /// (a content checksum would not avoid it, since verifying one reads every
    /// byte). Open builds in-memory prefix directories over the fine and
    /// coarse cell IDs to narrow exact cell lookups. It also keeps the IDs of
    /// the coarse cells that list interpolation segments, eight bytes each,
    /// so a query can tell where there are none near it.
    ///
    /// # One build per open
    ///
    /// On Unix the directory is opened once and every file in it is opened
    /// relative to that handle (`openat`), so a later rename of the path
    /// cannot redirect part of the open to another directory: when indexes
    /// are published by replacing the whole directory (as
    /// `build-geocode-index` does) and no file inside a published directory
    /// is replaced or modified, a successful open reads one build. A
    /// concurrent removal of the opened build can make the open fail, never
    /// read another build.
    /// An index file that is a symlink is refused, so no file of the index
    /// resolves outside its directory; a symlink naming the directory itself
    /// is followed. On other platforms each file is looked up by its path.
    ///
    /// # Errors
    /// A file is missing, unreadable or malformed; the error names the
    /// index directory, and the file (and record) where one is at fault.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::map_located(dir)
            .and_then(Self::finish_open)
            .map_err(|e| e.locate(crate::error::Location::in_file(dir)))
    }

    #[cfg(unix)]
    fn map_located(dir: &Path) -> Result<Self> {
        use std::os::fd::AsFd;
        let handle = crate::read::input::open_directory(dir)?;
        Self::map_in(&IndexDir {
            handle: handle.as_fd(),
            name: dir,
        })
    }

    #[cfg(not(unix))]
    fn map_located(dir: &Path) -> Result<Self> {
        Self::map_in(&IndexDir { name: dir })
    }

    /// Validate a just-written index through the same mappings and checks
    /// as a public open. The smoke check only needs two cell lookups, so it
    /// does not populate the query-time interpolation lookup table.
    #[cfg(feature = "geocode-builder")]
    pub(super) fn check_written_index(
        dir: &Path,
        executor: &crate::host::Executor,
        address_cells: impl FnOnce() -> Option<(u64, u64)>,
    ) -> Result<Option<(bool, bool)>> {
        let check = || {
            let reader = Self::map_located(dir)?;
            executor.install(|| reader.validate_structure(true))?;
            Ok(address_cells().map(|(fine, coarse)| reader.address_listed_in(0, fine, coarse)))
        };
        check().map_err(|e: crate::Error| e.locate(crate::error::Location::in_file(dir)))
    }

    /// Open the index directory `dir`, an open handle to it (a `File`,
    /// `OwnedFd` or `BorrowedFd` opened on the directory). Every file is
    /// opened relative to the handle, so the open reads the directory it
    /// names whatever its path names now; see [`Self::open`] for the one-build
    /// guarantee, the symlink refusal and the validation pass. The handle is
    /// only borrowed for the call: the returned reader holds its own mappings.
    ///
    /// # Errors
    /// As [`Self::open`]; a handle that is not a directory fails. With no
    /// path to name, errors name the file within the directory.
    #[cfg(unix)]
    pub fn open_dir(dir: impl std::os::fd::AsFd) -> Result<Self> {
        Self::map_in(&IndexDir {
            handle: dir.as_fd(),
            name: Path::new(""),
        })
        .and_then(Self::finish_open)
    }

    fn map_in(dir: &IndexDir<'_>) -> Result<Self> {
        let header_path = dir.label(format::FILE_HEADER);
        let header_bytes = dir.read(format::FILE_HEADER)?;
        let in_header = |e: crate::Error| e.locate(crate::error::Location::in_file(&header_path));
        if header_bytes.len() < HEADER_SIZE {
            return Err(in_header(corrupt(format!(
                "geocode header too short: {} bytes, expected {HEADER_SIZE}",
                header_bytes.len()
            ))));
        }
        let header = Header::from_bytes(
            header_bytes[..HEADER_SIZE]
                .try_into()
                .map_err(|_| in_header(corrupt("header size mismatch")))?,
        )
        .map_err(|e| in_header(crate::Error::invalid_data_from(e)))?;

        let fine_radius_m = header.fine_search_radius_m as f64;
        let coarse_radius_m = header.coarse_search_radius_m as f64;

        let presence_level = (0..=header.coarse_cell_level)
            .rev()
            .find(|&level| {
                format::min_cell_width_m(level) >= GEOCODE_PRESENCE_CELL_RADII * coarse_radius_m
            })
            .unwrap_or(0);
        Ok(Self {
            #[cfg(pbfhogg_test_hooks)]
            admin_pip_calls: std::sync::atomic::AtomicUsize::new(0),
            fine_max_dist_sq: geo::meters_to_radians_sq(fine_radius_m),
            coarse_max_dist_sq: geo::meters_to_radians_sq(coarse_radius_m),
            presence_level,
            coarse_interp_cells: Vec::new(),
            header,
            geo_cells: GeoCells::new(dir.records(format::FILE_GEO_CELLS)?),
            street_entries: dir.lists(format::FILE_STREET_ENTRIES)?,
            addr_entries: dir.lists(format::FILE_ADDR_ENTRIES)?,
            interp_entries: dir.lists(format::FILE_INTERP_ENTRIES)?,
            coarse_geo_cells: GeoCells::new(dir.records(format::FILE_COARSE_GEO_CELLS)?),
            coarse_street_entries: dir.lists(format::FILE_COARSE_STREET_ENTRIES)?,
            coarse_addr_entries: dir.lists(format::FILE_COARSE_ADDR_ENTRIES)?,
            coarse_interp_entries: dir.lists(format::FILE_COARSE_INTERP_ENTRIES)?,
            street_ways: dir.records(format::FILE_STREET_WAYS)?,
            street_nodes: dir.records(format::FILE_STREET_NODES)?,
            addr_points: dir.records(format::FILE_ADDR_POINTS)?,
            interp_ways: dir.records(format::FILE_INTERP_WAYS)?,
            interp_nodes: dir.records(format::FILE_INTERP_NODES)?,
            interp_prefixes: dir.records(format::FILE_INTERP_PREFIXES)?,
            admin_cells: dir.records(format::FILE_ADMIN_CELLS)?,
            admin_entries: dir.lists(format::FILE_ADMIN_ENTRIES)?,
            admin_polygons: dir.records(format::FILE_ADMIN_POLYGONS)?,
            admin_vertices: dir.records(format::FILE_ADMIN_VERTICES)?,
            strings: dir.mmap(format::FILE_STRINGS)?,
        })
    }

    fn finish_open(mut self) -> Result<Self> {
        self.validate_structure(false)?;
        self.geo_cells.index_prefixes();
        self.coarse_geo_cells.index_prefixes();
        self.coarse_interp_cells = self
            .coarse_geo_cells
            .records
            .table()
            .iter()
            .filter(|cell| cell.interp_offset != format::NO_DATA_U64)
            .map(|cell| cell.cell_id)
            .collect();
        Ok(self)
    }

    // Deliberately no per-entry reference sweep here (way_index against
    // street_way_count, segment_index + 1 against the way's node_count,
    // address and admin indices against their counts). Fine and coarse trees
    // repeat segment references across cells, so the sweep is a walk over
    // every entry file plus a scattered way-table read per segment entry, on
    // every open and again in the builder smoke test. Open is already
    // O(index size); growing it further belongs after a trusted-open path
    // exists, not before. The builder derives every entry from an in-range
    // index and fails the build on missing producer data, and a query
    // refuses (QueryError) any entry it reads that names a record past its
    // file - the segment checked against the owning way's node_count, not
    // the shared node file length, so an entry can never borrow the next
    // way's nodes. Refusing at the read, not skipping, is what keeps a
    // dangling entry from shortening an answer without the sweep; it costs
    // nothing on a valid index, since the bound was checked anyway. Per-record
    // fields that open already walks (admin cell order, polygon area and
    // level, the string sentinel) are checked here instead.
    // To revisit: Reader::open wall and majflt on a cold planet index, with
    // and without the sweep.
    fn validate_structure(&self, parallel: bool) -> Result<()> {
        fn exact(name: &str, actual: usize, count: u32, size: usize) -> Result<()> {
            let expected = usize::try_from(count)
                .ok()
                .and_then(|n| n.checked_mul(size))
                .ok_or_else(|| {
                    corrupt(format!("{name} size from header overflows this platform"))
                })?;
            if actual != expected {
                return Err(corrupt(format!(
                    "invalid geocode index: {name} is {actual} bytes, expected {expected}"
                )));
            }
            Ok(())
        }
        exact(
            format::FILE_GEO_CELLS,
            self.geo_cells.records.byte_len(),
            self.header.geo_cell_count,
            GeoCell::SIZE,
        )?;
        exact(
            format::FILE_COARSE_GEO_CELLS,
            self.coarse_geo_cells.records.byte_len(),
            self.header.coarse_cell_count,
            GeoCell::SIZE,
        )?;
        exact(
            format::FILE_ADMIN_CELLS,
            self.admin_cells.byte_len(),
            self.header.admin_cell_count,
            AdminCell::SIZE,
        )?;
        exact(
            format::FILE_STREET_WAYS,
            self.street_ways.byte_len(),
            self.header.street_way_count,
            StreetWay::SIZE,
        )?;
        exact(
            format::FILE_ADDR_POINTS,
            self.addr_points.byte_len(),
            self.header.addr_point_count,
            AddrPoint::SIZE,
        )?;
        exact(
            format::FILE_INTERP_WAYS,
            self.interp_ways.byte_len(),
            self.header.interp_way_count,
            InterpWay::SIZE,
        )?;
        exact(
            format::FILE_ADMIN_POLYGONS,
            self.admin_polygons.byte_len(),
            self.header.admin_polygon_count,
            AdminPolygon::SIZE,
        )?;

        // Every walk below runs after the exact-length checks above, so each
        // record file's table holds exactly its header count of records.
        Self::validate_geo_tree(
            format::FILE_GEO_CELLS,
            &self.geo_cells.records,
            &self.street_entries,
            &self.addr_entries,
            &self.interp_entries,
            &self.header,
            parallel,
        )?;
        Self::validate_geo_tree(
            format::FILE_COARSE_GEO_CELLS,
            &self.coarse_geo_cells.records,
            &self.coarse_street_entries,
            &self.coarse_addr_entries,
            &self.coarse_interp_entries,
            &self.header,
            parallel,
        )?;
        self.validate_admin_tree(parallel)?;
        // Offset 0 is the empty string of every absent optional field, so the
        // pool must begin with the length-zero sentinel entry, checked even
        // when no record names a string at all. Decoding alone is not enough:
        // a pool beginning with a well-framed nonempty entry would turn every
        // absent name into that string.
        if format::read_pool_string(&self.strings, 0) != Some("") {
            return Err(corrupt(
                "invalid geocode index: the pool does not begin with its empty-string \
                 sentinel",
            )
            .context(format::FILE_STRINGS));
        }
        self.validate_way_geometry(parallel)?;
        Ok(())
    }

    /// Admin cells point into `admin_entries.bin` exactly the way geo cells
    /// point into the three geo entry files. Validating two of the three list
    /// kinds and leaving the third is how a truncated or hostile
    /// `admin_entries.bin` opens successfully and then silently returns
    /// incomplete admin results: a query reads a malformed list as empty, so
    /// the caller cannot tell a broken list from a genuinely empty one.
    ///
    /// Both admin searches binary-search the cells, as the geo searches do,
    /// so cells out of order or repeated would read as missing ones: the
    /// same strict ascending check as [`Self::validate_geo_tree`].
    fn validate_admin_tree(&self, parallel: bool) -> Result<()> {
        validate_records(
            self.admin_cells.table(),
            format::FILE_ADMIN_CELLS,
            parallel,
            |previous, cell| {
                if previous.is_some_and(|p| p.cell_id >= cell.cell_id) {
                    return Err(corrupt("cell IDs are not strictly ascending"));
                }
                validate_list(&self.admin_entries, cell.entries_offset, "admin entry")?;
                no_targets(
                    &self.admin_entries,
                    cell.entries_offset,
                    self.header.admin_polygon_count,
                    "admin entry",
                )
            },
        )
    }

    /// The remaining offset-into-a-file relationships in the format, all of
    /// which are `offset + count * record_size` rather than a length-prefixed
    /// list:
    ///
    /// - `StreetWay.node_offset` + `node_count` into `street_nodes.bin`
    /// - `InterpWay.node_offset` + `node_count` into `interp_nodes.bin`
    /// - `InterpWay.prefix_offset` + `node_count - 1` into `interp_prefixes.bin`
    /// - `AdminPolygon.vertex_offset` + `vertex_count` into
    ///   `admin_vertices.bin`
    ///
    /// Each was previously unchecked at open time. The read paths that follow
    /// them are individually bounds-safe - a span that does not fit reads as
    /// no geometry - but "safe" is not "correct": a truncated nodes file
    /// turns a street into a missing street and a polygon into no polygon,
    /// silently, and the reader answers queries without it.
    ///
    /// String-pool offsets (`name_offset`, `housenumber_offset`,
    /// `street_offset`, `place_offset`, `postcode_offset`, `parent_offset`,
    /// `country_code_offset`) are validated
    /// here as well: each must frame a whole length-prefixed UTF-8 entry
    /// inside `strings.bin` (`format::read_pool_string`). That proves the
    /// offset decodes, not that it is the start of an entry the builder
    /// wrote; an offset pointing at another valid entry is undetectable
    /// either way.
    /// One interpolation record's checks, for [`Self::validate_way_geometry`].
    fn validate_interp_way(&self, way: &InterpWay) -> Result<()> {
        InterpolationType::try_from(way.interpolation_type)
            .map_err(crate::Error::invalid_data_from)?;
        ParentKind::try_from(way.parent_kind).map_err(crate::Error::invalid_data_from)?;
        validate_span(
            &self.interp_nodes,
            way.node_offset,
            u64::from(way.node_count),
            "interpolation way node",
        )?;
        validate_span(
            &self.interp_prefixes,
            way.prefix_offset,
            u64::from(way.node_count.saturating_sub(1)),
            "interpolation segment prefix",
        )?;
        if !way.total_len.is_finite() || way.total_len < 0.0 {
            return Err(corrupt(
                "invalid geocode index: invalid interpolation total length",
            ));
        }
        validate_string_offset(way.parent_offset, &self.strings, "interpolation way parent")?;
        // Builder-produced sections always name what they number along.
        let resolved = way.start_number != 0 && way.end_number != 0;
        if resolved && self.pool_name(way.parent_offset).is_none() {
            return Err(corrupt(
                "invalid geocode index: a resolved interpolation record names no street or \
                 place"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    fn validate_way_geometry(&self, parallel: bool) -> Result<()> {
        validate_records(
            self.street_ways.table(),
            format::FILE_STREET_WAYS,
            parallel,
            |_, way| {
                validate_span(
                    &self.street_nodes,
                    way.node_offset,
                    u64::from(way.node_count),
                    "street way node",
                )?;
                validate_string_offset(way.name_offset, &self.strings, "street way name")
            },
        )?;
        validate_records(
            self.interp_ways.table(),
            format::FILE_INTERP_WAYS,
            parallel,
            |_, way| self.validate_interp_way(&way),
        )?;
        validate_records(
            self.admin_polygons.table(),
            format::FILE_ADMIN_POLYGONS,
            parallel,
            |_, poly| {
                // Producer rings repeat their first vertex: assemble_rings
                // keeps only closed rings and simplify_ring preserves both
                // endpoints. Do not scan every vertex here solely to
                // recertify closure; that would add coordinate-page reads to
                // metadata validation at open.
                validate_span(
                    &self.admin_vertices,
                    poly.vertex_offset,
                    u64::from(poly.vertex_count),
                    "admin polygon vertex",
                )?;
                // Ranking compares areas and indexes a slot by level, so a
                // value outside what the builder writes would silently drop
                // or misrank the polygon: an area is the absolute value of a
                // finite sum (never NaN, infinite or -0.0), a level one of
                // the format's.
                if !(poly.area.is_finite() && poly.area.is_sign_positive()) {
                    return Err(corrupt(format!(
                        "invalid geocode index: admin polygon area {} is not a finite \
                         nonnegative number",
                        poly.area
                    )));
                }
                if !format::is_admin_polygon_level(poly.admin_level) {
                    return Err(corrupt(format!(
                        "invalid geocode index: admin polygon level {} is not an \
                         administrative level or the postal level",
                        poly.admin_level
                    )));
                }
                validate_string_offset(poly.name_offset, &self.strings, "admin polygon name")?;
                validate_string_offset(
                    poly.country_code_offset,
                    &self.strings,
                    "admin polygon country code",
                )
            },
        )?;
        validate_records(
            self.addr_points.table(),
            format::FILE_ADDR_POINTS,
            parallel,
            |_, pt| {
                validate_string_offset(
                    pt.housenumber_offset,
                    &self.strings,
                    "address housenumber",
                )?;
                validate_string_offset(pt.street_offset, &self.strings, "address street")?;
                validate_string_offset(pt.place_offset, &self.strings, "address place")?;
                validate_string_offset(pt.postcode_offset, &self.strings, "address postcode")?;
                // Judged on the decoded strings: another pool entry can be
                // empty as well as offset 0.
                if self.pool_name(pt.street_offset).is_none()
                    && self.pool_name(pt.place_offset).is_none()
                {
                    return Err(corrupt(
                        "invalid geocode index: an address point names neither a street \
                         nor a place"
                            .to_owned(),
                    ));
                }
                Ok(())
            },
        )
    }

    // Fine and coarse trees have the same shape and different files. Keep
    // the pairing visible at the two call sites: the street and
    // interpolation entry files share a type, so the types alone cannot
    // certify which is which.
    fn validate_geo_tree(
        cells_file: &'static str,
        cells: &Records<GeoCell>,
        streets: &Lists<SegmentRef>,
        addrs: &Lists<AddrEntry>,
        interps: &Lists<SegmentRef>,
        header: &Header,
        parallel: bool,
    ) -> Result<()> {
        // Queries binary-search the cells and test ID ranges against them,
        // so out-of-order cells would read as missing ones.
        validate_records(cells.table(), cells_file, parallel, |previous, cell| {
            if previous.is_some_and(|p| p.cell_id >= cell.cell_id) {
                return Err(corrupt("cell IDs are not strictly ascending"));
            }
            validate_list(addrs, cell.addr_offset, "address entry")?;
            validate_list(streets, cell.street_offset, "street entry")?;
            validate_list(interps, cell.interp_offset, "interpolation entry")?;
            no_targets(
                addrs,
                cell.addr_offset,
                header.addr_point_count,
                "address entry",
            )?;
            no_targets(
                streets,
                cell.street_offset,
                header.street_way_count,
                "street entry",
            )?;
            no_targets(
                interps,
                cell.interp_offset,
                header.interp_way_count,
                "interpolation entry",
            )
        })
    }

    // -- Public query API ----------------------------------------------------

    /// High-level query: the nearest address, street and interpolation closer
    /// than the index's fine search radius, each class independently; a class
    /// with none there gets the nearest closer than the coarse radius, or
    /// nothing. The answer is the nearest wherever in the radius it lies, not
    /// only in cells next to the query's. Internally iterates mmap'd entry
    /// lists without materializing Vecs.
    ///
    /// Profiled under `hotpath` with `search_level`, `search_admin_ranked`
    /// and `resolve_interpolation`: each runs at most twice per query, so
    /// the probe count is independent of how many cells a search visits.
    /// `search_cell` is left unscoped for that reason.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn query(&self, lat: f64, lon: f64) -> std::result::Result<ReverseResult<'_>, QueryError> {
        let ctx = QueryContext::new(lat, lon)?;
        let mut best = BestTracker::new();
        let present = self.present_kinds();

        // Fine-level search. A class it finds nothing of near the query is
        // left to the coarse search when that searches at least as far: the
        // nearest within the coarse radius is then also the nearest within
        // the fine one, when there is one there.
        self.search_level(
            &ctx,
            &self.geo_cells,
            &self.street_entries,
            &self.addr_entries,
            &self.interp_entries,
            self.header.street_cell_level,
            self.fine_max_dist_sq,
            present,
            self.coarse_max_dist_sq >= self.fine_max_dist_sq,
            false,
            &mut best,
        )?;

        // Coarse fallback
        let missing = self.coarse_missing(
            &ctx,
            SearchKinds {
                addr: present.addr && best.addr.is_none(),
                street: present.street && best.street.is_none(),
                interp: present.interp && best.interp.is_none(),
            },
        );
        if missing.any() {
            self.search_level(
                &ctx,
                &self.coarse_geo_cells,
                &self.coarse_street_entries,
                &self.coarse_addr_entries,
                &self.coarse_interp_entries,
                self.header.coarse_cell_level,
                self.coarse_max_dist_sq,
                missing,
                false,
                true,
                &mut best,
            )?;
        }

        // Admin lookup (collapsed to one per level)
        let admin = self.search_admin_ranked(&ctx)?;

        // Assemble
        let address = best.addr.map(|(pt, key)| AddressMatch {
            lat_e7: pt.lat_e7,
            lon_e7: pt.lon_e7,
            house_number: self.read_string(pt.housenumber_offset),
            street: self.pool_name(pt.street_offset),
            place: self.pool_name(pt.place_offset),
            postcode: nonzero_string(self, pt.postcode_offset),
            distance_m: radians_sq_to_meters(key.dist_sq),
        });

        let street = best
            .street
            .map(|(way, snap_lat, snap_lon, key)| StreetMatch {
                name: self.read_string(way.name_offset),
                snap_lat_e7: snap_lat,
                snap_lon_e7: snap_lon,
                distance_m: radians_sq_to_meters(key.dist_sq),
            });

        let interpolation = best.interp.and_then(|(way, t, key, total_len)| {
            self.resolve_interpolation(way, key.id.1, t, key.dist_sq, total_len)
        });

        Ok(ReverseResult {
            address,
            street,
            interpolation,
            admin,
        })
    }

    /// Low-level query: every candidate closer than the fine search radius,
    /// unranked; for a class with none there, every one closer than the
    /// coarse radius. A segment listed under several cells can appear more
    /// than once.
    pub fn candidates(
        &self,
        lat: f64,
        lon: f64,
    ) -> std::result::Result<Candidates<'_>, QueryError> {
        let ctx = QueryContext::new(lat, lon)?;
        let mut cands = CandidateCollector::new();
        let present = self.present_kinds();

        self.search_level(
            &ctx,
            &self.geo_cells,
            &self.street_entries,
            &self.addr_entries,
            &self.interp_entries,
            self.header.street_cell_level,
            self.fine_max_dist_sq,
            present,
            false,
            false,
            &mut cands,
        )?;

        let missing = self.coarse_missing(
            &ctx,
            SearchKinds {
                addr: present.addr && cands.addresses.is_empty(),
                street: present.street && cands.streets.is_empty(),
                interp: present.interp && cands.interpolations.is_empty(),
            },
        );
        if missing.any() {
            self.search_level(
                &ctx,
                &self.coarse_geo_cells,
                &self.coarse_street_entries,
                &self.coarse_addr_entries,
                &self.coarse_interp_entries,
                self.header.coarse_cell_level,
                self.coarse_max_dist_sq,
                missing,
                false,
                true,
                &mut cands,
            )?;
        }

        // Admin: return ALL containing polygons, not collapsed
        let admin = self.search_admin_all(&ctx)?;

        Ok(Candidates {
            addresses: cands.addresses,
            streets: cands.streets,
            interpolations: cands.interpolations,
            admin,
        })
    }

    /// Return the total length for a way that has a usable house-number range.
    ///
    /// Search sinks check range and length before admitting a hit so an
    /// unusable fine segment cannot suppress a usable coarse fallback.
    fn interpolation_total_length(&self, iw: InterpWay) -> Option<f64> {
        let mode = InterpolationType::try_from(iw.interpolation_type).ok()?;
        if !mode.answers(iw.start_number, iw.end_number) {
            return None;
        }
        (iw.total_len >= crate::tunables::INTERP_MIN_TOTAL_LEN).then_some(iw.total_len)
    }

    fn interpolated_number_at_length(
        &self,
        iw: InterpWay,
        segment_index: u16,
        t: f64,
        total_len: f64,
    ) -> Option<u32> {
        // The search resolved this segment's endpoints before admitting the
        // hit, and a raw candidate cannot be built or altered by a caller;
        // the bound stays here as defense in depth at the calculation.
        if u32::from(segment_index) + 1 >= u32::from(iw.node_count) {
            return None;
        }
        if total_len < crate::tunables::INTERP_MIN_TOTAL_LEN {
            return None;
        }
        let acc_len = self.accumulated_length_radians(&iw, segment_index, t)?;
        // number_at refuses a range its mode does not answer, the zero
        // sentinel included, and a non-finite fraction.
        InterpolationType::try_from(iw.interpolation_type)
            .ok()?
            .number_at(iw.start_number, iw.end_number, acc_len / total_len)
    }

    // -- Header accessors ----------------------------------------------------

    /// The input PBF header's `osmosis_replication_sequence_number`, exactly
    /// as the header held it: `None` when it had none, otherwise the signed
    /// value (zero is a value, not an absence). Descriptive only, no proof
    /// of origin; [`Self::input_xxh3_128`] is.
    pub fn replication_sequence(&self) -> Option<i64> {
        self.header.replication_sequence
    }

    /// The input PBF header's `osmosis_replication_timestamp` in seconds
    /// since the UNIX epoch, exactly as the header held it: `None` when
    /// absent, otherwise the signed value, negative included.
    pub fn replication_timestamp(&self) -> Option<i64> {
        self.header.replication_timestamp
    }

    /// XXH3-128 (seed zero) of every byte of the input PBF this index was
    /// built from. `format!("{:032x}", ..)` gives the same 32-digit hex as
    /// any whole-file XXH3-128 of that file (brokkr's dataset pins,
    /// elivagar's `input.xxh3_128`), so a consumer that hashed its PBF can
    /// tell whether this index was built from those bytes. It identifies
    /// the input, under the builder's contract that the input is not
    /// changed while it is built; it says nothing about whether the index
    /// files are intact.
    pub fn input_xxh3_128(&self) -> u128 {
        self.header.input_xxh3_128
    }

    /// The size in bytes of the input PBF this index was built from.
    pub fn input_bytes(&self) -> u64 {
        self.header.input_bytes
    }

    pub fn street_cell_level(&self) -> u8 {
        self.header.street_cell_level
    }

    pub fn coarse_cell_level(&self) -> u8 {
        self.header.coarse_cell_level
    }

    pub fn admin_cell_level(&self) -> u8 {
        self.header.admin_cell_level
    }

    /// Zero this reader's admin point-in-polygon call count.
    #[cfg(pbfhogg_test_hooks)]
    #[doc(hidden)]
    pub fn reset_admin_pip_calls(&self) {
        self.admin_pip_calls
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Admin point-in-polygon tests this reader has run since it was opened
    /// or last reset. Other readers do not contribute; concurrent queries on
    /// this same reader do.
    #[cfg(pbfhogg_test_hooks)]
    #[doc(hidden)]
    pub fn admin_pip_calls(&self) -> usize {
        self.admin_pip_calls
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

struct QueryContext {
    lat: f64,
    lon: f64,
    lat_rad: f64,
    lon_rad: f64,
    cos_lat: f64,
    /// The query as an s2 sphere point, `[x, y, z]`.
    point: [f64; 3],
    /// The query's leaf cell; its ancestors are its cells at every level.
    leaf: CellID,
}

impl QueryContext {
    fn new(lat: f64, lon: f64) -> std::result::Result<Self, QueryError> {
        if !lat.is_finite() {
            return Err(QueryError::NonFiniteLatitude(lat));
        }
        if !lon.is_finite() {
            return Err(QueryError::NonFiniteLongitude(lon));
        }
        if !(-90.0..=90.0).contains(&lat) {
            return Err(QueryError::LatitudeOutOfRange(lat));
        }
        if !(-180.0..=180.0).contains(&lon) {
            return Err(QueryError::LongitudeOutOfRange(lon));
        }
        let lat_rad = lat.to_radians();
        let point = s2::point::Point::from(LatLng::from_degrees(lat, lon));
        Ok(Self {
            lat,
            lon,
            lat_rad,
            lon_rad: lon.to_radians(),
            cos_lat: lat_rad.cos(),
            point: [point.0.x, point.0.y, point.0.z],
            leaf: CellID::from(point),
        })
    }

    /// The query's cell at `level`, as `CellID::from(LatLng)` gives it.
    fn cell(&self, level: u8) -> CellID {
        self.leaf.parent(u64::from(level))
    }
}

/// The nearest hit of each class so far for `query()` (allocation-free),
/// by [`DistanceKey`]. Each keeps the record the search resolved, so
/// assembling the answer reads nothing that could be missing.
struct BestTracker {
    addr: Option<(AddrPoint, DistanceKey<u32>)>,
    // (way, snap_lat, snap_lon, key)
    street: Option<(StreetWay, i32, i32, SegmentKey)>,
    // (way, projection parameter, key, total way length)
    interp: Option<(InterpWay, f64, SegmentKey, f64)>,
}

/// The rank of a segment hit: its distance, then its way and segment index.
type SegmentKey = DistanceKey<(u32, u16)>;

impl BestTracker {
    fn new() -> Self {
        Self {
            addr: None,
            street: None,
            interp: None,
        }
    }
}

struct CandidateCollector<'a> {
    addresses: Vec<AddressCandidate<'a>>,
    streets: Vec<StreetCandidate<'a>>,
    interpolations: Vec<InterpolationCandidate<'a>>,
}

#[derive(Clone, Copy)]
struct SearchKinds {
    addr: bool,
    street: bool,
    interp: bool,
}

impl SearchKinds {
    fn any(self) -> bool {
        self.addr || self.street || self.interp
    }
}

/// The distance (radians squared) of each class's current winner in a
/// sink, `None` where it has none.
#[derive(Clone, Copy)]
struct Winners {
    addr: Option<f64>,
    street: Option<f64>,
    interp: Option<f64>,
}

trait SearchSink<'a> {
    /// The winner of each class so far: a nearest-of sink's admitted best,
    /// none for one that keeps every candidate. A hit at a winner's exact
    /// distance can still change a nearest-of sink, by its identity.
    fn winners(&self) -> Winners;
    /// The classes this sink holds a candidate of.
    fn found(&self) -> SearchKinds;
    // Each hit arrives with the record its entry names, already resolved by
    // the search: a sink never re-reads, so it has no missing record to
    // handle.
    fn address(&mut self, reader: &'a Reader, index: u32, point: AddrPoint, dist_sq: f64);
    fn street(&mut self, reader: &'a Reader, way: StreetWay, segment: SegmentRef, hit: SegmentHit);
    fn interpolation(
        &mut self,
        reader: &'a Reader,
        way: InterpWay,
        segment: SegmentRef,
        hit: SegmentHit,
    );
}

fn segment_key(segment: SegmentRef, dist_sq: f64) -> DistanceKey<(u32, u16)> {
    DistanceKey {
        dist_sq,
        id: (segment.way_index, segment.segment_index),
    }
}

// Both sinks apply the SAME admission test before recording anything: a
// candidate the assembly step could not turn into a result must not be
// recorded, because `query()` and `candidates()` gate the coarse fallback on
// emptiness. Recording an unusable candidate produces no result AND suppresses
// the fallback that would have produced one.
impl SearchSink<'_> for BestTracker {
    fn winners(&self) -> Winners {
        Winners {
            addr: self.addr.map(|best| best.1.dist_sq),
            street: self.street.map(|best| best.3.dist_sq),
            interp: self.interp.map(|best| best.2.dist_sq),
        }
    }

    fn found(&self) -> SearchKinds {
        SearchKinds {
            addr: self.addr.is_some(),
            street: self.street.is_some(),
            interp: self.interp.is_some(),
        }
    }

    fn address(&mut self, _reader: &Reader, index: u32, point: AddrPoint, dist_sq: f64) {
        let key = DistanceKey { dist_sq, id: index };
        if key.beats(self.addr.as_ref().map(|best| &best.1)) {
            self.addr = Some((point, key));
        }
    }

    fn street(&mut self, _reader: &Reader, way: StreetWay, segment: SegmentRef, hit: SegmentHit) {
        let key = segment_key(segment, hit.dist_sq);
        if key.beats(self.street.as_ref().map(|best| &best.3)) {
            self.street = Some((way, hit.snap_lat, hit.snap_lon, key));
        }
    }

    fn interpolation(
        &mut self,
        reader: &Reader,
        way: InterpWay,
        segment: SegmentRef,
        hit: SegmentHit,
    ) {
        let key = segment_key(segment, hit.dist_sq);
        if key.beats(self.interp.as_ref().map(|best| &best.2)) {
            let Some(total_len) = reader.interpolation_total_length(way) else {
                return;
            };
            self.interp = Some((way, hit.t, key, total_len));
        }
    }
}

impl<'a> SearchSink<'a> for CandidateCollector<'a> {
    fn winners(&self) -> Winners {
        Winners {
            addr: None,
            street: None,
            interp: None,
        }
    }

    fn found(&self) -> SearchKinds {
        SearchKinds {
            addr: !self.addresses.is_empty(),
            street: !self.streets.is_empty(),
            interp: !self.interpolations.is_empty(),
        }
    }

    fn address(&mut self, reader: &'a Reader, index: u32, point: AddrPoint, dist_sq: f64) {
        self.addresses.push(AddressCandidate {
            hit: AddressMatch {
                lat_e7: point.lat_e7,
                lon_e7: point.lon_e7,
                house_number: reader.read_string(point.housenumber_offset),
                street: reader.pool_name(point.street_offset),
                place: reader.pool_name(point.place_offset),
                postcode: nonzero_string(reader, point.postcode_offset),
                distance_m: radians_sq_to_meters(dist_sq),
            },
            key: DistanceKey { dist_sq, id: index },
        });
    }

    fn street(&mut self, reader: &'a Reader, way: StreetWay, segment: SegmentRef, hit: SegmentHit) {
        self.streets.push(StreetCandidate {
            hit: StreetMatch {
                name: reader.read_string(way.name_offset),
                snap_lat_e7: hit.snap_lat,
                snap_lon_e7: hit.snap_lon,
                distance_m: radians_sq_to_meters(hit.dist_sq),
            },
            key: segment_key(segment, hit.dist_sq),
        });
    }

    fn interpolation(
        &mut self,
        reader: &'a Reader,
        way: InterpWay,
        segment: SegmentRef,
        hit: SegmentHit,
    ) {
        // This API returns every viable segment hit, so validate each one
        // before it can make the fine-level candidate list nonempty.
        let Some(total_len) = reader.interpolation_total_length(way) else {
            return;
        };
        let (street, place) = reader.interp_parent(way);
        self.interpolations.push(InterpolationCandidate {
            reader,
            street,
            place,
            way,
            key: segment_key(segment, hit.dist_sq),
            snap_lat_e7: hit.snap_lat,
            snap_lon_e7: hit.snap_lon,
            t: hit.t,
            total_len,
        });
    }
}

impl<'a> CandidateCollector<'a> {
    fn new() -> Self {
        Self {
            addresses: Vec::new(),
            streets: Vec::new(),
            interpolations: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// S2 cell helpers (fixed-size array, no allocation)
// ---------------------------------------------------------------------------

/// Maximum cells in a neighborhood: 1 center + up to 8 neighbors.
const MAX_NEIGHBORHOOD: usize = 9;

/// Returns `cell` and its edge and corner neighbours at its `level` as a
/// fixed-size array: the 3x3 block around it.
///
/// A cell has at most 8 edge and corner neighbours, so the
/// `min(MAX_NEIGHBORHOOD - 1)` and `take(...)` below are defensive clamps,
/// not truncation. Next to a cube-face vertex only three cells meet at the
/// corner and s2 may return the same neighbour twice; a repeated cell only
/// repeats work.
fn cell_neighborhood(cell: CellID, level: u8) -> ([u64; MAX_NEIGHBORHOOD], usize) {
    let neighbors = cell.all_neighbors(u64::from(level));
    let mut cells = [0u64; MAX_NEIGHBORHOOD];
    cells[0] = cell.0;
    let count = 1 + neighbors.len().min(MAX_NEIGHBORHOOD - 1);
    for (i, n) in neighbors.iter().enumerate().take(MAX_NEIGHBORHOOD - 1) {
        cells[i + 1] = n.0;
    }
    (cells, count)
}

/// A cell the street-level or coarse search has reached, with its
/// [`cell_lower_bound_sq`], and whether its entries were already read.
#[derive(Clone, Copy, Default)]
struct WalkCell {
    id: u64,
    lower_bound: f64,
    searched: bool,
}

/// The cells one level's search has reached, in the order reached. The list
/// is also the search's FIFO queue: entries before the cursor have been
/// visited. The first `GEOCODE_WALK_INLINE_CELLS` live inline, so a search at
/// a radius of a few cell widths allocates nothing; past that the walk spills
/// to the heap, with a set for membership.
struct CellWalk {
    inline: [WalkCell; GEOCODE_WALK_INLINE_CELLS],
    inline_len: usize,
    spill: Vec<WalkCell>,
    spill_ids: FxHashSet<u64>,
}

impl CellWalk {
    fn new() -> Self {
        Self {
            inline: [WalkCell::default(); GEOCODE_WALK_INLINE_CELLS],
            inline_len: 0,
            spill: Vec::new(),
            spill_ids: FxHashSet::default(),
        }
    }

    fn get(&self, index: usize) -> Option<WalkCell> {
        if index < self.inline_len {
            Some(self.inline[index])
        } else {
            self.spill.get(index - self.inline_len).copied()
        }
    }

    fn contains(&self, id: u64) -> bool {
        self.inline[..self.inline_len].iter().any(|c| c.id == id)
            || (!self.spill.is_empty() && self.spill_ids.contains(&id))
    }

    fn push(&mut self, cell: WalkCell) {
        if self.inline_len < GEOCODE_WALK_INLINE_CELLS {
            self.inline[self.inline_len] = cell;
            self.inline_len += 1;
        } else {
            self.spill_ids.insert(cell.id);
            self.spill.push(cell);
        }
    }
}

/// A lower bound on the reader's distance (`geo::approx_distance_sq`, in
/// radians squared) from the query to any point of `cell`.
///
/// s2's `rect_bound` holds the latitude and longitude of every point of the
/// cell (padded for its own rounding, full longitude when the cell holds a
/// pole). A point of the cell is therefore at least the latitude gap from the
/// query in latitude, and at least the circular longitude gap in longitude,
/// so its distance is at least `lat_gap^2 + (cos(query lat) * lon_gap)^2`.
fn cell_lower_bound_sq(ctx: &QueryContext, cell: CellID) -> f64 {
    let rect = Cell::from(cell).rect_bound();
    let lat_gap = if ctx.lat_rad < rect.lat.lo {
        rect.lat.lo - ctx.lat_rad
    } else if ctx.lat_rad > rect.lat.hi {
        ctx.lat_rad - rect.lat.hi
    } else {
        0.0
    };
    let lon_gap = if rect.lng.contains(ctx.lon_rad) {
        0.0
    } else {
        geo::wrapped_longitude_delta(rect.lng.lo - ctx.lon_rad)
            .abs()
            .min(geo::wrapped_longitude_delta(ctx.lon_rad - rect.lng.hi).abs())
    };
    let lat_gap = (lat_gap - GEOCODE_CELL_BOUND_SLACK_RAD).max(0.0);
    let lon_gap = (lon_gap - GEOCODE_CELL_BOUND_SLACK_RAD).max(0.0) * ctx.cos_lat;
    lat_gap * lat_gap + lon_gap * lon_gap
}

/// The coordinates `(w, u, v)` of the sphere point `p` in S2 face `face`'s
/// frame: s2's `face_uv_to_xyz` inverted up to scale, so that `u / w` and
/// `v / w` are the point's (u, v) on the face and `w` is its component along
/// the face's axis. Each is one coordinate of `p` with a sign, so lengths and
/// angles carry over unchanged.
fn face_wuv(face: u8, p: [f64; 3]) -> (f64, f64, f64) {
    let [x, y, z] = p;
    match face {
        0 => (x, y, z),
        1 => (y, -x, z),
        2 => (z, -x, -y),
        3 => (-x, -z, -y),
        4 => (-y, -z, x),
        _ => (-z, y, x),
    }
}

/// A lower bound on the reader's distance (radians squared) from the query
/// to any point outside the 3x3 block of cells around its own cell `start`
/// at `level`; 0 when the block crosses a face edge.
///
/// Inside one face the block is the square `[u_lo, u_hi] x [v_lo, v_hi]` in
/// (u, v), and on the sphere the region where `u_lo * w <= u <= u_hi * w`
/// and likewise for `v`: four half-spaces through the centre, whose boundary
/// lies on the four great circles `u = c * w`, `v = c * w`. A path from the
/// query out of the block crosses one, so a point outside is at least
/// `g`, the angle from the query to the nearest of them, away on the
/// sphere; its sine is `|u - c * w| / sqrt(1 + c^2)`. The cells' (u, v)
/// bounds are s2's own, so a point inside the square lies in one of the nine
/// cells (up to the slack taken off for rounding).
///
/// To the reader's distance `m` (with `c` the cosine of the query's
/// latitude): by the haversine formula and `hav x <= x^2 / 4`,
/// `hav(gc) <= dlat^2 / 4 + c * cos(lat') * dlon^2 / 4`, and
/// `cos(lat') <= c + |dlat|`, so for a point with `m < r`,
/// `hav(gc) <= (m^2 / 4) * (1 + r / c)`. Hence `gc < 2 asin(r / 2 * sqrt(1 +
/// r / c))`, which is at most `g` for `r = 2 sin(g / 2) / sqrt(1 + g / c)`:
/// every point within `r` of the query in the reader's distance is inside
/// the block. Toward a pole `r` shrinks to 0 and the walk does the work.
fn block_reach_sq(ctx: &QueryContext, start: CellID, level: u8) -> f64 {
    // Leaf (i, j) coordinates run over 0..2^30 on a face, and a cell at
    // `level` spans 2^(30 - level) of them (header levels are at most 30).
    const FACE_SIDE: i64 = 1 << 30;
    let size = FACE_SIDE >> u32::from(level.min(30));
    let (face, i, j, _) = start.face_ij_orientation();
    let (i0, j0) = (i64::from(i) & -size, i64::from(j) & -size);
    // The block's low corner leaf and the leaf of its high corner cell.
    let corners = (
        i32::try_from(i0 - size),
        i32::try_from(j0 - size),
        i32::try_from(i0 + size),
        i32::try_from(j0 + size),
    );
    let (Ok(lo_i), Ok(lo_j), Ok(hi_i), Ok(hi_j)) = corners else {
        return 0.0;
    };
    if i0 - size < 0 || i0 + 2 * size > FACE_SIDE || j0 - size < 0 || j0 + 2 * size > FACE_SIDE {
        return 0.0;
    }
    let level = u64::from(level);
    let low = s2::cellid::ij_level_to_bound_uv(lo_i, lo_j, level);
    let high = s2::cellid::ij_level_to_bound_uv(hi_i, hi_j, level);
    let (w, u, v) = face_wuv(face, ctx.point);
    let sine_to = |coord: f64, c: f64| (coord - c * w).abs() / c.mul_add(c, 1.0).sqrt();
    let sine = sine_to(u, low.x.lo)
        .min(sine_to(u, high.x.hi))
        .min(sine_to(v, low.y.lo))
        .min(sine_to(v, high.y.hi));
    let g = (sine.min(1.0).asin() - GEOCODE_CELL_BOUND_SLACK_RAD).max(0.0);
    if ctx.cos_lat <= 0.0 {
        return 0.0;
    }
    let r = 2.0 * (g / 2.0).sin() / (1.0 + g / ctx.cos_lat).sqrt();
    r * r
}

/// How far one class of one level's search still looks (radians squared).
#[derive(Clone, Copy)]
enum Bound {
    /// The search does not want the class.
    Off,
    /// No winner yet: a hit counts only strictly inside the radius.
    Open(f64),
    /// A winner at this distance: a hit at exactly this distance can still
    /// win on its identity ([`DistanceKey`]), so the bound is inclusive.
    Closed(f64),
}

impl Bound {
    /// Whether a hit at distance `lower_bound` or more can still matter.
    /// Every geometric test of the search goes through this predicate, so
    /// an open and a closed bound are never confused.
    fn admits(self, lower_bound: f64) -> bool {
        match self {
            Self::Off => false,
            Self::Open(radius) => lower_bound < radius,
            Self::Closed(winner) => lower_bound <= winner,
        }
    }
}

/// The per-class [`Bound`]s of one level's search.
#[derive(Clone, Copy)]
struct ClassBounds {
    addr: Bound,
    street: Bound,
    interp: Bound,
}

impl ClassBounds {
    /// The bounds of a search wanting `kinds` within `radius`, given the
    /// sink's winners so far. An admitted winner lies strictly inside the
    /// radius, so a winner's bound is the tighter one.
    fn of(kinds: SearchKinds, radius: f64, winners: Winners) -> Self {
        let bound = |wanted: bool, winner: Option<f64>| match (wanted, winner) {
            (false, _) => Bound::Off,
            (true, None) => Bound::Open(radius),
            (true, Some(w)) => Bound::Closed(w.min(radius)),
        };
        Self {
            addr: bound(kinds.addr, winners.addr),
            street: bound(kinds.street, winners.street),
            interp: bound(kinds.interp, winners.interp),
        }
    }

    /// The classes for which a hit at `lower_bound` or more can matter.
    fn admitting(self, lower_bound: f64) -> SearchKinds {
        SearchKinds {
            addr: self.addr.admits(lower_bound),
            street: self.street.admits(lower_bound),
            interp: self.interp.admits(lower_bound),
        }
    }

    fn any_admits(self, lower_bound: f64) -> bool {
        self.admitting(lower_bound).any()
    }
}

// ---------------------------------------------------------------------------
// Search implementations
// ---------------------------------------------------------------------------

impl Reader {
    /// Whether address record `index` appears in the address list of the
    /// fine cell `fine_cell` and of the coarse cell `coarse_cell`, judged per
    /// level. This is the builder's post-write membership check: the cell
    /// keys come from the same formula Pass 3 filed the record under, so no
    /// radius, distance or ranking takes part, and neither the radius nor a
    /// colocated address can change the answer. It proves placement in the
    /// written lists, not public query behaviour, which tests own.
    #[cfg(feature = "geocode-builder")]
    pub(crate) fn address_listed_in(
        &self,
        index: u32,
        fine_cell: u64,
        coarse_cell: u64,
    ) -> (bool, bool) {
        let listed = |cells: &Records<GeoCell>, entries: &Lists<AddrEntry>, cell_id: u64| {
            cells
                .table()
                .find_by_key(cell_id, |cell| cell.cell_id)
                .is_some_and(|gc| {
                    entries
                        .entries(gc.addr_offset)
                        .iter()
                        .any(|entry| entry.addr_index == index)
                })
        };
        (
            listed(&self.geo_cells.records, &self.addr_entries, fine_cell),
            listed(
                &self.coarse_geo_cells.records,
                &self.coarse_addr_entries,
                coarse_cell,
            ),
        )
    }

    /// Classes the index holds records of: a class with none is never
    /// searched, at either level.
    fn present_kinds(&self) -> SearchKinds {
        SearchKinds {
            addr: self.header.addr_point_count > 0,
            street: self.header.street_way_count > 0,
            interp: self.header.interp_way_count > 0,
        }
    }

    /// The classes the coarse search still has to look for, of those the fine
    /// search left empty: interpolation is dropped where no coarse cell near
    /// the query lists any, which is almost everywhere, so a query that found
    /// everything else needs no coarse search at all.
    fn coarse_missing(&self, ctx: &QueryContext, missing: SearchKinds) -> SearchKinds {
        let radius = Bound::Open(self.coarse_max_dist_sq);
        let bounds = ClassBounds {
            addr: radius,
            street: radius,
            interp: radius,
        };
        self.possibly_within(ctx, missing, bounds, false)
    }

    /// `kinds` without the classes certain to have no record within their
    /// bound of the query, judged from the coarse cells under the 3x3 block
    /// of `presence_level` cells around it. A record within a bound no
    /// further than the block's reach ([`block_reach_sq`]) has a point inside
    /// one of those cells, and the coarse cell holding that point lists it,
    /// so it is a descendant of one: when no coarse cell of the class lies in
    /// any of their ID ranges, there is none. Interpolation is tested against
    /// the coarse cells that list interpolation segments, the other classes
    /// (with `all_classes`) against all coarse cells.
    fn possibly_within(
        &self,
        ctx: &QueryContext,
        kinds: SearchKinds,
        bounds: ClassBounds,
        all_classes: bool,
    ) -> SearchKinds {
        if !kinds.interp && !(all_classes && (kinds.addr || kinds.street)) {
            return kinds;
        }
        let level = self.presence_level;
        let start = ctx.cell(level);
        let reach_sq = block_reach_sq(ctx, start, level);
        let (block, len) = cell_neighborhood(start, level);
        let ranges = || {
            block[..len].iter().map(|&id| {
                let cell = CellID(id);
                (cell.range_min().0, cell.range_max().0)
            })
        };
        let interp_present = || {
            ranges().any(|(lo, hi)| {
                let first = self.coarse_interp_cells.partition_point(|&id| id < lo);
                self.coarse_interp_cells
                    .get(first)
                    .is_some_and(|&id| id <= hi)
            })
        };
        let any_present = || {
            let cells = self.coarse_geo_cells.records.table();
            ranges().any(|(lo, hi)| cells.any_key_between(lo, hi, |cell| cell.cell_id))
        };
        // Absence from the block proves a class empty only when every hit
        // its bound admits lies strictly inside the block, that is when the
        // bound admits nothing at the block's reach. A filter of `kinds`
        // in every branch: a class the caller turned off stays off.
        let beyond = bounds.admitting(reach_sq);
        let interp = kinds.interp && (beyond.interp || interp_present());
        let addr_testable = all_classes && kinds.addr && !beyond.addr;
        let street_testable = all_classes && kinds.street && !beyond.street;
        let absent = (addr_testable || street_testable) && !any_present();
        SearchKinds {
            addr: kinds.addr && !(addr_testable && absent),
            street: kinds.street && !(street_testable && absent),
            interp,
        }
    }

    /// One level's search: every candidate of each wanted class nearer than
    /// both `max_dist_sq` and the sink's bound for it, from every cell at
    /// `level` that can hold one (ADR-0023). The sink decides whether hits are ranked or
    /// materialized; `kinds` lets coarse fallback fill only missing classes.
    /// With `hand_off`, a class with no candidate in the query's 3x3 block is
    /// not searched past it: the caller hands it to a later search that is
    /// complete over a radius at least `max_dist_sq`.
    ///
    /// The 3x3 block around the query's own cell is read first. Past it no
    /// point is nearer than [`block_reach_sq`], so a class whose [`Bound`]
    /// admits nothing at that distance is complete, which is the common case.
    /// Otherwise the search walks outward from the block over edge
    /// neighbours, visiting a cell only while some wanted class's bound
    /// admits its lower bound ([`cell_lower_bound_sq`]): strictly below the
    /// radius while the class has no winner, at or below the winner's
    /// distance once it has one, since a hit at exactly that distance can
    /// still win on its identity. That reaches every cell that can hold a
    /// candidate:
    ///
    /// - A candidate at distance `d` has a point on its geometry at `d` from
    ///   the query (an address point; for a segment, the closest point of the
    ///   path or paths `segment_distance` projects onto). The builder
    ///   lists the record under every cell that point lies in (a segment
    ///   under every cell its path meets; indexes built before the exact
    ///   cover can lack a cell a path clips near its corner), and that cell's
    ///   lower bound is at most `d`.
    /// - The points a bound admits (nearer than it, or no farther for a
    ///   closed one) form a connected set in latitude and periodic
    ///   longitude. Cells are closed, so the
    ///   cells meeting it are linked through cells meeting it by shared
    ///   points, and where two of them share only a corner, that corner is in
    ///   the set with every cell around it, which link up by edges. At a
    ///   pole, whose cells' bounds span all longitudes, every cell at the
    ///   pole is reached once the set reaches the pole, and they too link by
    ///   edges. So the walk, which starts from every block cell (the query's
    ///   own among them) and follows edges out of every cell the bound admits,
    ///   reaches each such cell.
    /// - Bounds only shrink as candidates arrive, so a cell skipped for its
    ///   bound earlier would be skipped now too.
    ///
    /// The walk needs no stored cell: it steps through cells that hold
    /// nothing exactly as through cells that do.
    #[allow(clippy::too_many_arguments)]
    // The fine/coarse call sites pair already-open mmaps with their levels
    // and radii. A file-name descriptor alone cannot enforce that relationship.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn search_level<'a, S: SearchSink<'a>>(
        &'a self,
        ctx: &QueryContext,
        geo_cells: &GeoCells,
        street_entries: &Lists<SegmentRef>,
        addr_entries: &Lists<AddrEntry>,
        interp_entries: &Lists<SegmentRef>,
        level: u8,
        max_dist_sq: f64,
        kinds: SearchKinds,
        hand_off: bool,
        presence: bool,
        sink: &mut S,
    ) -> std::result::Result<(), QueryError> {
        let start = ctx.cell(level);
        let (block, block_len) = cell_neighborhood(start, level);

        // An entry naming a record that does not exist is refused when it is
        // read (search_cell): open certifies list spans but not entry
        // contents (see validate_structure for why), so only a lookup can
        // meet one, and skipping it would answer as if the rest were whole.
        for &id in &block[..block_len] {
            if let Some(gc) = geo_cells.find(id) {
                self.search_cell(
                    ctx,
                    &gc,
                    street_entries,
                    addr_entries,
                    interp_entries,
                    max_dist_sq,
                    kinds,
                    sink,
                )?;
            }
        }

        // Past the block, only classes whose bound reaches beyond it.
        let reach_sq = block_reach_sq(ctx, start, level);
        let kinds = if hand_off {
            let found = sink.found();
            SearchKinds {
                addr: kinds.addr && found.addr,
                street: kinds.street && found.street,
                interp: kinds.interp && found.interp,
            }
        } else {
            kinds
        };
        // Every point past the block is at least `reach_sq` away, so the
        // walk is needed only while some class admits a hit there.
        let bounds_for =
            |kinds: SearchKinds, sink: &S| ClassBounds::of(kinds, max_dist_sq, sink.winners());
        if !bounds_for(kinds, sink).any_admits(reach_sq) {
            return Ok(());
        }
        let kinds = if presence {
            self.possibly_within(ctx, kinds, bounds_for(kinds, sink), true)
        } else {
            kinds
        };
        let bounds = |sink: &S| bounds_for(kinds, sink);
        if !bounds(sink).any_admits(reach_sq) {
            return Ok(());
        }

        let mut walk = CellWalk::new();
        for &id in &block[..block_len] {
            if !walk.contains(id) {
                walk.push(WalkCell {
                    id,
                    lower_bound: 0.0,
                    searched: true,
                });
            }
        }
        let mut cursor = 0;
        while let Some(cell) = walk.get(cursor) {
            cursor += 1;
            let wanted = bounds(sink).admitting(cell.lower_bound);
            if !wanted.any() {
                continue;
            }
            if !cell.searched
                && let Some(gc) = geo_cells.find(cell.id)
            {
                self.search_cell(
                    ctx,
                    &gc,
                    street_entries,
                    addr_entries,
                    interp_entries,
                    max_dist_sq,
                    wanted,
                    sink,
                )?;
            }
            if !bounds(sink).any_admits(cell.lower_bound) {
                continue;
            }
            for neighbour in CellID(cell.id).edge_neighbors() {
                if !walk.contains(neighbour.0) {
                    walk.push(WalkCell {
                        id: neighbour.0,
                        lower_bound: cell_lower_bound_sq(ctx, neighbour),
                        searched: false,
                    });
                }
            }
        }
        Ok(())
    }

    /// The candidates of one cell, for the classes `kinds` names.
    #[allow(clippy::too_many_arguments)]
    // Warm Germany on bygg at 29ff24a1 spent 56.6 ms on repeated street
    // projections across 400,000 queries, before any dedupe lookups.
    // Keep raw occurrence order. Reprice a layout change on cold lookups.
    fn search_cell<'a, S: SearchSink<'a>>(
        &'a self,
        ctx: &QueryContext,
        gc: &GeoCell,
        street_entries: &Lists<SegmentRef>,
        addr_entries: &Lists<AddrEntry>,
        interp_entries: &Lists<SegmentRef>,
        max_dist_sq: f64,
        kinds: SearchKinds,
        sink: &mut S,
    ) -> std::result::Result<(), QueryError> {
        if kinds.addr {
            for entry in addr_entries.entries(gc.addr_offset).iter() {
                let pt = self.addr_point_entry(entry.addr_index)?;
                let dist_sq = geo::approx_distance_sq(
                    ctx.lat_rad,
                    ctx.lon_rad,
                    geo::e7_to_rad(pt.lat_e7),
                    geo::e7_to_rad(pt.lon_e7),
                    ctx.cos_lat,
                );
                if dist_sq < max_dist_sq {
                    sink.address(self, entry.addr_index, pt, dist_sq);
                }
            }
        }
        if kinds.street {
            for seg_ref in street_entries.entries(gc.street_offset).iter() {
                let way = self.street_way_entry(seg_ref.way_index)?;
                let ends = segment_endpoints(
                    &self.street_nodes,
                    IndexReference::StreetWay,
                    seg_ref,
                    way.node_offset,
                    way.node_count,
                )?;
                let hit = segment_distance(ctx, ends);
                if hit.dist_sq < max_dist_sq {
                    sink.street(self, way, seg_ref, hit);
                }
            }
        }
        if kinds.interp {
            for seg_ref in interp_entries.entries(gc.interp_offset).iter() {
                let way = self.interp_way_entry(seg_ref.way_index)?;
                let ends = segment_endpoints(
                    &self.interp_nodes,
                    IndexReference::InterpolationWay,
                    seg_ref,
                    way.node_offset,
                    way.node_count,
                )?;
                let hit = segment_distance(ctx, ends);
                if hit.dist_sq < max_dist_sq {
                    sink.interpolation(self, way, seg_ref, hit);
                }
            }
        }
        Ok(())
    }

    // -- Admin search --------------------------------------------------------

    /// The entries of the query's own admin cell, empty where the cell lists
    /// none. Under the format's cover contract ([`format::AdminEntry`]) this
    /// one list names every polygon that can contain the query, so neither
    /// search reads the neighbour cells, and each polygon is met at most
    /// once, so neither keeps an attempted-polygon set.
    fn own_admin_entries(&self, ctx: &QueryContext) -> Table<'_, format::AdminEntry> {
        let level = self.header.admin_cell_level;
        let cell_id = ctx.cell(level).0;
        self.admin_cells
            .table()
            .find_by_key(cell_id, |cell| cell.cell_id)
            .map(|ac| self.admin_entries.entries(ac.entries_offset))
            .unwrap_or_default()
    }

    /// Whether `poly` contains the query: an interior-flagged entry does by
    /// the format's contract, anything else is tested.
    fn admin_entry_contains(
        &self,
        ctx: &QueryContext,
        entry: format::AdminEntry,
        poly: &AdminPolygon,
    ) -> bool {
        entry.interior() || self.admin_polygon_contains(ctx, poly)
    }

    /// Ranked admin: one per level, smallest area, ties to the lower polygon
    /// index ([`admin_ranks_before`]), over the query's own admin cell.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn search_admin_ranked<'a>(
        &'a self,
        ctx: &QueryContext,
    ) -> std::result::Result<Vec<AdminMatch<'a>>, QueryError> {
        // The winner per level keeps its polygon, so assembly re-reads
        // nothing, and its index, the tie-break on an equal area.
        let mut best_by_level: [(Option<(u32, AdminPolygon)>, f32); ADMIN_LEVEL_SLOTS] =
            [(None, f32::MAX); ADMIN_LEVEL_SLOTS];

        for entry in self.own_admin_entries(ctx).iter() {
            let poly_idx = entry.polygon_index();
            let poly = self.admin_polygon_entry(poly_idx)?;
            // Open refused a level outside the format's domain, so every
            // polygon has a slot.
            let level = usize::from(poly.admin_level);
            let (best, best_area) = best_by_level[level];
            if !admin_ranks_before(poly.area, poly_idx, best_area, best.map(|(i, _)| i)) {
                continue;
            }
            if self.admin_entry_contains(ctx, entry, &poly) {
                best_by_level[level] = (Some((poly_idx, poly)), poly.area);
            }
        }

        Ok(best_by_level
            .iter()
            .filter_map(|&(best, _)| best)
            .map(|(_, poly)| AdminMatch {
                admin_level: poly.admin_level,
                name: self.read_string(poly.name_offset),
                country_code: nonzero_string(self, poly.country_code_offset),
                area: poly.area,
            })
            .collect())
    }

    /// All admin polygons containing the point (for candidates API), in the
    /// order the query's own admin cell lists them.
    fn search_admin_all<'a>(
        &'a self,
        ctx: &QueryContext,
    ) -> std::result::Result<Vec<AdminCandidate<'a>>, QueryError> {
        let mut result = Vec::new();
        for entry in self.own_admin_entries(ctx).iter() {
            let polygon_index = entry.polygon_index();
            let poly = self.admin_polygon_entry(polygon_index)?;
            if self.admin_entry_contains(ctx, entry, &poly) {
                result.push(AdminCandidate {
                    hit: AdminMatch {
                        admin_level: poly.admin_level,
                        name: self.read_string(poly.name_offset),
                        country_code: nonzero_string(self, poly.country_code_offset),
                        area: poly.area,
                    },
                    polygon_index,
                });
            }
        }
        Ok(result)
    }

    fn admin_polygon_contains(&self, ctx: &QueryContext, poly: &AdminPolygon) -> bool {
        #[cfg(pbfhogg_test_hooks)]
        self.admin_pip_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if poly.vertex_count < 3 {
            return false;
        }
        // Open validated this span; re-deriving it here is the local bound.
        let Ok(vertices) = self
            .admin_vertices
            .span(poly.vertex_offset, u64::from(poly.vertex_count))
        else {
            return false;
        };

        admin_rings_contain(ctx.lon, ctx.lat, vertices)
    }

    // -- Entry dereference ---------------------------------------------------
    //
    // The one place each kind of cell entry is resolved to its record. Open
    // does not certify entry contents, so a reference past its file is
    // refused here, the first time a lookup reads it; everything downstream
    // receives the resolved record and cannot meet a missing one.

    fn addr_point_entry(&self, index: u32) -> std::result::Result<AddrPoint, QueryError> {
        self.read_addr_point(index)
            .ok_or(QueryError::DanglingReference {
                reference: IndexReference::AddressPoint,
                index,
                count: self.header.addr_point_count,
            })
    }

    fn street_way_entry(&self, index: u32) -> std::result::Result<StreetWay, QueryError> {
        self.read_street_way(index)
            .ok_or(QueryError::DanglingReference {
                reference: IndexReference::StreetWay,
                index,
                count: self.header.street_way_count,
            })
    }

    fn interp_way_entry(&self, index: u32) -> std::result::Result<InterpWay, QueryError> {
        self.read_interp_way(index)
            .ok_or(QueryError::DanglingReference {
                reference: IndexReference::InterpolationWay,
                index,
                count: self.header.interp_way_count,
            })
    }

    fn admin_polygon_entry(&self, index: u32) -> std::result::Result<AdminPolygon, QueryError> {
        self.read_admin_polygon(index)
            .ok_or(QueryError::DanglingReference {
                reference: IndexReference::AdminPolygon,
                index,
                count: self.header.admin_polygon_count,
            })
    }

    // -- Record readers ------------------------------------------------------

    #[inline]
    fn read_addr_point(&self, index: u32) -> Option<AddrPoint> {
        self.addr_points.table().get(index as usize)
    }

    #[inline]
    fn read_street_way(&self, index: u32) -> Option<StreetWay> {
        self.street_ways.table().get(index as usize)
    }

    #[inline]
    fn read_interp_way(&self, index: u32) -> Option<InterpWay> {
        self.interp_ways.table().get(index as usize)
    }

    #[inline]
    fn read_admin_polygon(&self, index: u32) -> Option<AdminPolygon> {
        self.admin_polygons.table().get(index as usize)
    }

    #[expect(
        clippy::expect_used,
        reason = "Reader::open validated every string offset a query can reach"
    )]
    fn read_string(&self, offset: u32) -> &str {
        // Open validates all referenced strings. The builder publishes separate
        // inodes, so refreshes preserve this invariant for existing mappings.
        // Rechecking here cannot make arbitrary in-place edits safe: truncation
        // can SIGBUS while reading the mmap, before an error can be returned.
        // External writers must likewise replace files instead of mutating them.
        format::read_pool_string(&self.strings, offset)
            .expect("Reader::open validated every referenced string")
    }

    /// A pool string as an optional name: `None` when it is empty, which
    /// is how the builder stores an absent name. For an offset open has not
    /// validated, `None` as well.
    fn pool_name(&self, offset: u32) -> Option<&str> {
        format::read_pool_string(&self.strings, offset).filter(|s| !s.is_empty())
    }

    /// An interpolation record's street or place, by its parent kind.
    fn interp_parent(&self, iw: InterpWay) -> (Option<&str>, Option<&str>) {
        let name = self.pool_name(iw.parent_offset);
        match ParentKind::try_from(iw.parent_kind) {
            Ok(ParentKind::Street) => (name, None),
            Ok(ParentKind::Place) => (None, name),
            Err(_) => (None, None),
        }
    }

    // -- Interpolation helpers -----------------------------------------------

    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn resolve_interpolation(
        &self,
        iw: InterpWay,
        seg_idx: u16,
        t: f64,
        dist_sq: f64,
        total_len: f64,
    ) -> Option<InterpolationMatch<'_>> {
        let house_number = self.interpolated_number_at_length(iw, seg_idx, t, total_len)?;
        let (street, place) = self.interp_parent(iw);
        Some(InterpolationMatch {
            street,
            place,
            house_number,
            distance_m: radians_sq_to_meters(dist_sq),
        })
    }

    /// Length along the section from its first node to the point at
    /// parameter `t` along segment `seg_idx`: the segment's prefix plus `t`
    /// times its length. The segment metric is linear along the segment, so
    /// this is the length to that point, and `t = 1` reproduces the next
    /// prefix the builder summed with the same function, bit for bit.
    fn accumulated_length_radians(&self, iw: &InterpWay, seg_idx: u16, t: f64) -> Option<f64> {
        let index = usize::from(seg_idx);
        let nodes = self
            .interp_nodes
            .span(iw.node_offset, u64::from(iw.node_count))
            .ok()?;
        let start = nodes.get(index)?;
        let end = nodes.get(index + 1)?;
        let prefix = self
            .interp_prefixes
            .span(iw.prefix_offset, u64::from(iw.node_count.saturating_sub(1)))
            .ok()?
            .get(index)?;
        Some(prefix.length + t * segment_length_radians(&start, &end))
    }
}

// ---------------------------------------------------------------------------
// Free functions
// ---------------------------------------------------------------------------

/// The two endpoints of the segment `seg_ref` names in its way, whose nodes
/// are the `node_count` records at `node_offset` in `nodes`. Both are read
/// from the way's own span: a node that is in the file but past this way's
/// count belongs to the next way, so a segment index without a second
/// endpoint in the span is a corrupt entry, refused.
fn segment_endpoints(
    nodes: &Records<NodeCoord>,
    reference: IndexReference,
    seg_ref: SegmentRef,
    node_offset: u64,
    node_count: u16,
) -> std::result::Result<[NodeCoord; 2], QueryError> {
    let segment = seg_ref.segment_index;
    // Widened before the +1, and fails for node_count 0 and 1.
    if u32::from(segment) + 1 >= u32::from(node_count) {
        return Err(QueryError::DanglingSegment {
            reference,
            way_index: seg_ref.way_index,
            segment_index: segment,
            node_count,
        });
    }
    Ok(segment_endpoints_in_span(
        nodes,
        node_offset,
        node_count,
        segment,
    ))
}

/// The endpoints of `segment`, which the caller has checked has a second
/// endpoint among the way's `node_count` nodes.
#[expect(
    clippy::expect_used,
    reason = "Reader::open validated every way's node span, and the caller's segment \
              check puts both endpoints inside it"
)]
fn segment_endpoints_in_span(
    nodes: &Records<NodeCoord>,
    node_offset: u64,
    node_count: u16,
    segment: u16,
) -> [NodeCoord; 2] {
    let way_nodes = nodes
        .span(node_offset, u64::from(node_count))
        .expect("Reader::open validated the way's node span");
    let first = usize::from(segment);
    let pair = way_nodes
        .get(first)
        .zip(way_nodes.get(first + 1))
        .expect("both endpoints lie inside the way's span");
    [pair.0, pair.1]
}

/// Distance from the query to the segment `a` -> `b`, with the snap point.
///
/// The distance and the snap share one longitude frame: the integer delta
/// from `a` to `b` decides which way the segment runs, the projection is made
/// on that path, and the snap is interpolated along the same delta. At an
/// exact half turn both half-world paths are the segment (the builder covers
/// both), so both are projected onto and the nearer wins. Both are projected
/// from the lesser endpoint by `(longitude, latitude)`, -180 ordered as +180,
/// so the arithmetic, and with it the answer, is the same whichever order the
/// way's nodes run and whichever spelling an antimeridian endpoint carries;
/// on an exact tie of the squared distances the path running east from that
/// endpoint wins.
///
/// Also returns the snap's projection parameter along the segment as stored,
/// from `a` (0) to `b` (1), before the snap is truncated to whole
/// decimicrodegrees: interpolation measures its position with it.
fn segment_distance(ctx: &QueryContext, [a, b]: [NodeCoord; 2]) -> SegmentHit {
    const HALF_TURN_E7: i64 = geo::LON_FULL_TURN_E7 / 2;
    let dlon = geo::wrapped_longitude_delta_e7(i64::from(b.lon_e7) - i64::from(a.lon_e7));
    let swapped = dlon == -HALF_TURN_E7 && {
        // A half-turn pair has distinct folded longitudes, so latitude only
        // completes the key; the far end's longitude is spent on `dlon`.
        let key = |c: &NodeCoord| (geo::normalize_longitude_e7(i64::from(c.lon_e7)), c.lat_e7);
        key(&b) < key(&a)
    };
    let (a, b) = if swapped { (b, a) } else { (a, b) };
    let project = |dlon: i64| {
        let ax = geo::e7_to_rad(a.lon_e7);
        #[allow(clippy::cast_precision_loss)]
        let bx = ax + crate::coord_fmt::e7_to_deg(dlon as f64) * std::f64::consts::PI / 180.0;
        geo::point_to_framed_segment_distance_sq(
            ctx.lon_rad,
            ctx.lat_rad,
            ax,
            geo::e7_to_rad(a.lat_e7),
            bx,
            geo::e7_to_rad(b.lat_e7),
            ctx.cos_lat,
        )
    };
    let (dlon, (t, dist_sq)) = if dlon == -HALF_TURN_E7 {
        let west = project(-HALF_TURN_E7);
        let east = project(HALF_TURN_E7);
        if east.1 <= west.1 {
            (HALF_TURN_E7, east)
        } else {
            (-HALF_TURN_E7, west)
        }
    } else {
        (dlon, project(dlon))
    };
    let (snap_lat, snap_lon) = interpolate_coord(&a, &b, dlon, t);
    SegmentHit {
        snap_lat,
        snap_lon,
        dist_sq,
        // Reversing the projected path reverses its parameter.
        t: if swapped { 1.0 - t } else { t },
    }
}

/// A query's nearest point on one segment ([`segment_distance`]).
#[derive(Clone, Copy, Debug)]
struct SegmentHit {
    /// The nearest point, truncated to whole decimicrodegrees.
    snap_lat: i32,
    snap_lon: i32,
    /// Squared distance in radians.
    dist_sq: f64,
    /// The nearest point's parameter along the segment as stored, unrounded.
    t: f64,
}

/// Interpolate a point at parameter `t` along the segment `a` -> `b`, whose
/// longitude extent is `dlon` decimicrodegrees in `a`'s frame.
///
/// The projection computes `t` in a longitude frame unwrapped around `a`, so
/// the interpolation has to happen in that same frame: a segment from 179.9
/// to -179.9 with `t = 0.5` is at ±180, not at 0. The result is folded back
/// into the legal longitude domain afterwards.
#[allow(clippy::cast_possible_truncation)]
fn interpolate_coord(a: &NodeCoord, b: &NodeCoord, dlon: i64, t: f64) -> (i32, i32) {
    let dlat = i64::from(b.lat_e7) - i64::from(a.lat_e7);
    let snap_lat = (f64::from(a.lat_e7) + t * dlat as f64) as i64;

    let unwrapped = (f64::from(a.lon_e7) + t * dlon as f64) as i64;
    let snap_lon = geo::normalize_longitude_e7(unwrapped);

    (snap_lat as i32, snap_lon as i32)
}

pub(super) fn segment_length_radians(a: &NodeCoord, b: &NodeCoord) -> f64 {
    geo::approx_distance_sq(
        geo::e7_to_rad(a.lat_e7),
        geo::e7_to_rad(a.lon_e7),
        geo::e7_to_rad(b.lat_e7),
        geo::e7_to_rad(b.lon_e7),
        geo::e7_to_rad(a.lat_e7).cos(),
    )
    .sqrt()
}

/// Serial and parallel opens share the record checks. Run each file in the
/// original order and select its lowest failing record, regardless of when
/// workers finish. A cell can compare itself to the preceding cell even
/// when they land in different worker ranges.
fn validate_records<T: Record>(
    table: Table<'_, T>,
    file: &str,
    parallel: bool,
    check: impl Fn(Option<T>, T) -> Result<()> + Sync,
) -> Result<()> {
    if parallel {
        let error = (0..table.len()).into_par_iter().find_map_first(|index| {
            let previous = index.checked_sub(1).and_then(|i| table.get(i));
            #[expect(
                clippy::expect_used,
                reason = "the range is bounded by the record count"
            )]
            let record = table.get(index).expect("record in table's index range");
            check(previous, record)
                .err()
                .map(|e| in_record(e, file, index))
        });
        return error.map_or(Ok(()), Err);
    }
    let mut previous = None;
    for (index, record) in table.iter().enumerate() {
        check(previous, record).map_err(|e| in_record(e, file, index))?;
        previous = Some(record);
    }
    Ok(())
}

/// Validate the list a cell names at `offset`. The framing is
/// [`Table::list`]'s; this only words its refusal.
fn validate_list<T: Record>(lists: &Lists<T>, offset: u64, kind: &str) -> Result<()> {
    lists.list(offset).map(drop).map_err(|err| {
        corrupt(match err {
            RunError::OffsetUnaddressable => {
                format!("invalid geocode index: {kind} offset {offset} does not fit this platform")
            }
            RunError::CountOutOfBounds => {
                format!("invalid geocode index: {kind} offset {offset} is out of bounds")
            }
            RunError::SizeOverflow => {
                format!("invalid geocode index: {kind} offset {offset}: list size overflows")
            }
            RunError::PastEnd => {
                format!("invalid geocode index: {kind} list at {offset} extends past end of file")
            }
        })
    })
}

/// Refuse a nonempty list whose entries name a file of zero records: every
/// entry in it dangles, and a query would never see it, since a class with no
/// records is not searched at all. The list itself was validated first.
fn no_targets<T: Record>(lists: &Lists<T>, offset: u64, targets: u32, kind: &str) -> Result<()> {
    if targets == 0 && !lists.entries(offset).is_empty() {
        return Err(corrupt(format!(
            "invalid geocode index: {kind} list at {offset} names records of a file that \
             holds none"
        )));
    }
    Ok(())
}

/// Validate a fixed-count run of records at `offset`. Unlike
/// [`validate_list`] the count comes from the referring record rather than
/// from a length prefix in the target file.
fn validate_span<T: Record>(
    records: &Records<T>,
    offset: u64,
    count: u64,
    kind: &str,
) -> Result<()> {
    records.span(offset, count).map(drop).map_err(|err| {
        corrupt(match err {
            RunError::OffsetUnaddressable => {
                format!("invalid geocode index: {kind} offset {offset} does not fit this platform")
            }
            RunError::SizeOverflow | RunError::CountOutOfBounds => {
                format!("invalid geocode index: {kind} span at {offset} overflows")
            }
            RunError::PastEnd => format!(
                "invalid geocode index: {kind} span at {offset} covering {count} records extends \
                 past end of file ({} bytes)",
                records.byte_len()
            ),
        })
    })
}

/// Validate a string-pool offset: it frames a whole UTF-8 entry. Offset 0,
/// the "no string" sentinel, passes like any other offset; open checks
/// separately that it holds the empty string.
fn validate_string_offset(offset: u32, strings: &[u8], kind: &str) -> Result<()> {
    format::read_pool_string(strings, offset)
        .map(|_| ())
        .ok_or_else(|| {
            corrupt(format!(
                "invalid geocode index: {kind} string at offset {offset} is out of bounds, \
                 badly framed, or invalid UTF-8"
            ))
        })
}

fn radians_sq_to_meters(rad_sq: f64) -> f64 {
    rad_sq.sqrt() * geo::EARTH_RADIUS_M
}

fn nonzero_string(reader: &Reader, offset: u32) -> Option<&str> {
    if offset == 0 {
        None
    } else {
        Some(reader.read_string(offset))
    }
}

/// Test the stored rings directly. The first ring with at least three
/// vertices is the exterior, as in `parse_rings`. Each later ring is a hole.
fn admin_rings_contain(lon: f64, lat: f64, vertices: Table<'_, NodeCoord>) -> bool {
    let degrees = |v: NodeCoord| {
        (
            e7_to_deg(f64::from(v.lon_e7)),
            e7_to_deg(f64::from(v.lat_e7)),
        )
    };
    let mut coords = vertices.iter();
    let mut has_exterior = false;
    while let Some(first) = coords.find(|v| *v != format::RING_SENTINEL) {
        let first = degrees(first);
        let mut previous = first;
        let mut inside = false;
        let mut count = 1;
        for v in coords.by_ref().take_while(|v| *v != format::RING_SENTINEL) {
            let current = degrees(v);
            if (current.0 - previous.0).abs() > 180.0 {
                return admin_rings_contain_across_antimeridian(lon, lat, vertices);
            }
            inside ^= geo::ray_crosses_ring_edge(lon, lat, current, previous);
            previous = current;
            count += 1;
        }
        if count < 3 {
            continue;
        }
        // Use the same implicit closing edge as the owned ring predicate.
        if (first.0 - previous.0).abs() > 180.0 {
            return admin_rings_contain_across_antimeridian(lon, lat, vertices);
        }
        inside ^= geo::ray_crosses_ring_edge(lon, lat, first, previous);
        if !has_exterior {
            if !inside {
                return false;
            }
            has_exterior = true;
        } else if inside {
            return false;
        }
    }
    has_exterior
}

fn admin_rings_contain_across_antimeridian(
    lon: f64,
    lat: f64,
    vertices: Table<'_, NodeCoord>,
) -> bool {
    // Keep the format's existing float unwrapping and query retries,
    // including when the crossing is on the implicit closing edge.
    let rings = format::parse_rings(vertices.iter());
    rings.split_first().is_some_and(|(exterior, holes)| {
        geo::point_in_polygon_rings(lon, lat, exterior, holes.iter().map(Vec::as_slice))
    })
}

/// Whether a candidate ranks ahead of the level's current best: smaller
/// stored area, and on an equal area the lower polygon index. A total order,
/// so the winner among containing polygons does not depend on the order the
/// query's admin cell lists them in; with area alone, two equal-area
/// polygons swapped places
/// whenever a rebuild changed the cell cover, far from either boundary.
/// `best_idx` is `None` while the level has no winner yet.
fn admin_ranks_before(
    area: f32,
    polygon_index: u32,
    best_area: f32,
    best_idx: Option<u32>,
) -> bool {
    match area.total_cmp(&best_area) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => best_idx.is_none_or(|best| polygon_index < best),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_stored_admin_ring_parity(
        rings: &[&[(i32, i32)]],
        longitudes: &[f64],
        latitudes: &[f64],
    ) {
        let mut coords = Vec::new();
        for (index, ring) in rings.iter().enumerate() {
            if index != 0 {
                coords.push(format::RING_SENTINEL);
            }
            coords.extend(ring.iter().map(|&(lon, lat)| NodeCoord {
                lat_e7: lat * 10_000_000,
                lon_e7: lon * 10_000_000,
            }));
        }
        let bytes: Vec<_> = coords.iter().flat_map(|coord| coord.to_bytes()).collect();
        let vertices = Table::new(&bytes);
        let rings = format::parse_rings(coords.into_iter());
        for &lon in longitudes {
            for &lat in latitudes {
                let expected = rings.split_first().is_some_and(|(exterior, holes)| {
                    let holes: Vec<_> = holes.iter().map(Vec::as_slice).collect();
                    geo::point_in_polygon(lon, lat, exterior, &holes)
                });
                assert_eq!(
                    admin_rings_contain(lon, lat, vertices),
                    expected,
                    "{lon}, {lat}"
                );
            }
        }
    }

    #[test]
    fn stored_admin_rings_keep_holes_and_implicit_closure() {
        let longitudes = [-1.0, 0.0, 0.5, 1.0, 1.5, 4.0, 5.0, 6.0, 7.0];
        let latitudes = [-1.0, 0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0];
        assert_stored_admin_ring_parity(
            &[
                &[],
                &[(0, 0), (6, 0)],
                &[(0, 0), (6, 0), (6, 6), (0, 6)],
                &[],
                &[(1, 1), (2, 1), (2, 2), (1, 2)],
                &[(4, 1), (5, 1), (5, 2), (4, 2)],
            ],
            &longitudes,
            &latitudes,
        );
        assert_stored_admin_ring_parity(
            &[&[(0, 0), (6, 6), (0, 6), (6, 0)]],
            &longitudes,
            &latitudes,
        );
        assert_stored_admin_ring_parity(&[&[], &[(0, 0), (6, 0)]], &longitudes, &latitudes);
    }

    #[test]
    fn stored_admin_rings_keep_antimeridian_retries() {
        let longitudes = [
            -180.0, -179.0, -178.0, -176.0, 0.0, 176.0, 178.0, 179.0, 180.0,
        ];
        let latitudes = [0.0, 0.5, 1.0, 2.0, 3.0, 3.5, 4.0];
        assert_stored_admin_ring_parity(
            &[
                &[(178, 0), (-178, 0), (-178, 4), (178, 4)],
                &[(179, 1), (-179, 1), (-179, 3), (179, 3)],
            ],
            &longitudes,
            &latitudes,
        );
        // Here the closing edge alone spans more than 180 degrees.
        assert_stored_admin_ring_parity(&[&[(179, 0), (0, 0), (-179, 4)]], &longitudes, &latitudes);
    }

    /// A segment spanning exactly half a turn is both half-world paths. A
    /// query on either path's midpoint is at distance zero with its snap on
    /// that midpoint, whichever order the ends come in.
    #[test]
    fn half_turn_segment_snaps_to_the_nearer_path() {
        let zero = NodeCoord {
            lat_e7: 0,
            lon_e7: 0,
        };
        let half = NodeCoord {
            lat_e7: 0,
            lon_e7: 1_800_000_000,
        };
        for ends in [[zero, half], [half, zero]] {
            for lon in [90.0, -90.0] {
                let ctx = QueryContext::new(0.0, lon).expect("legal query");
                let hit = segment_distance(&ctx, ends);
                assert!(hit.dist_sq < 1e-20, "query {lon}: {hit:?}");
                assert_eq!(hit.snap_lat, 0);
                #[allow(clippy::cast_possible_truncation)]
                let expected = (lon * 1e7) as i32;
                assert!((hit.snap_lon - expected).abs() <= 1, "query {lon}: {hit:?}");
            }
        }
    }

    /// A query on the lesser endpoint's meridian is equidistant from both
    /// half-world paths; the path east of that endpoint wins, with the same
    /// arithmetic whichever order the nodes run and however the far end
    /// spells the antimeridian.
    #[test]
    fn half_turn_exact_tie_takes_the_path_east_of_the_lesser_endpoint() {
        let zero = NodeCoord {
            lat_e7: 300_000_000,
            lon_e7: 0,
        };
        let far = |lon_e7| NodeCoord {
            lat_e7: 400_000_000,
            lon_e7,
        };
        let ctx = QueryContext::new(30.005, 0.0).expect("legal query");
        let answers: Vec<_> = [
            [zero, far(1_800_000_000)],
            [far(1_800_000_000), zero],
            [zero, far(-1_800_000_000)],
            [far(-1_800_000_000), zero],
        ]
        .into_iter()
        .map(|ends| segment_distance(&ctx, ends))
        .collect();
        assert!(answers[0].snap_lon > 0, "snap {:?}", answers[0]);
        assert!(answers[0].t > 0.0 && answers[0].t < 1.0, "{:?}", answers[0]);
        for (i, answer) in answers.iter().enumerate() {
            assert_eq!(answer.snap_lat, answers[0].snap_lat);
            assert_eq!(answer.snap_lon, answers[0].snap_lon);
            assert_eq!(answer.dist_sq.to_bits(), answers[0].dist_sq.to_bits());
            // The parameter runs along the segment as stored: from the far
            // end when the far end comes first.
            let along = if i % 2 == 0 {
                answers[0].t
            } else {
                1.0 - answers[0].t
            };
            assert_eq!(answer.t.to_bits(), along.to_bits(), "ends {i}");
        }
        // Just west of the meridian the west path is strictly nearer.
        let ctx = QueryContext::new(30.005, -0.000_000_1).expect("legal query");
        let hit = segment_distance(&ctx, [zero, far(1_800_000_000)]);
        assert!(hit.snap_lon < 0, "snap {hit:?}");
    }

    /// Equal-area candidates resolve to the lower polygon index whichever is
    /// presented first, so the ranked answer is independent of traversal.
    #[test]
    fn equal_area_admin_candidates_rank_by_polygon_index() {
        let pick = |order: &[(f32, u32)]| {
            let mut best = (None, f32::MAX);
            for &(area, idx) in order {
                if admin_ranks_before(area, idx, best.1, best.0) {
                    best = (Some(idx), area);
                }
            }
            best.0
        };
        assert_eq!(pick(&[(5.0, 7), (5.0, 3)]), Some(3));
        assert_eq!(pick(&[(5.0, 3), (5.0, 7)]), Some(3));
        assert_eq!(pick(&[(5.0, 3), (4.0, 9), (5.0, 1)]), Some(9));
        assert_eq!(pick(&[(f32::MAX, 2)]), Some(2));
    }

    fn admin_candidate(name: &str, area: f32, polygon_index: u32) -> AdminCandidate<'_> {
        AdminCandidate {
            hit: AdminMatch {
                admin_level: 8,
                name,
                country_code: None,
                area,
            },
            polygon_index,
        }
    }

    fn address_candidate(house_number: &str, dist_sq: f64, index: u32) -> AddressCandidate<'_> {
        AddressCandidate {
            hit: AddressMatch {
                lat_e7: 0,
                lon_e7: 0,
                house_number,
                street: None,
                place: None,
                postcode: None,
                distance_m: radians_sq_to_meters(dist_sq),
            },
            key: DistanceKey { dist_sq, id: index },
        }
    }

    fn ranked<'a>(
        addresses: Vec<AddressCandidate<'a>>,
        admin: Vec<AdminCandidate<'a>>,
    ) -> ReverseResult<'a> {
        Candidates {
            addresses,
            streets: Vec::new(),
            interpolations: Vec::new(),
            admin,
        }
        .into_result()
    }

    /// Equal-area same-level polygons listed in either order collapse to
    /// the lower polygon index, the rule `query()` ranks by.
    #[test]
    fn into_result_breaks_equal_area_ties_by_polygon_index() {
        for order in [[1, 0], [0, 1]] {
            let admin = order
                .iter()
                .map(|&i| admin_candidate(if i == 0 { "zero" } else { "one" }, 5.0, i))
                .collect();
            let result = ranked(Vec::new(), admin);
            assert_eq!(result.admin.len(), 1);
            assert_eq!(result.admin[0].name, "zero", "order {order:?}");
        }
    }

    /// Two distinct squared distances that round to the same meters rank by
    /// the squared distance, as the query does, whichever comes first; an
    /// exact tie goes to the lower record index.
    #[test]
    fn into_result_ranks_distance_by_squared_distance_then_identity() {
        let (near, far) = (9.999_999_999_999_998e-11, 9.999_999_999_999_999e-11);
        assert!(near < far);
        assert_eq!(radians_sq_to_meters(near), radians_sq_to_meters(far));
        let result = ranked(
            vec![
                address_candidate("far", far, 0),
                address_candidate("near", near, 1),
            ],
            Vec::new(),
        );
        assert_eq!(result.address.map(|a| a.house_number), Some("near"));
        let result = ranked(
            vec![
                address_candidate("seven", near, 7),
                address_candidate("three", near, 3),
            ],
            Vec::new(),
        );
        assert_eq!(result.address.map(|a| a.house_number), Some("three"));
    }

    /// An open bound excludes its radius, a closed one includes its
    /// winner's distance, and a class that is off admits nothing, not even
    /// the zero lower bound of the query's own block.
    #[test]
    fn bounds_admit_at_equality_only_when_closed() {
        assert!(!Bound::Open(4.0).admits(4.0));
        assert!(Bound::Open(4.0).admits(3.0));
        assert!(Bound::Closed(4.0).admits(4.0));
        assert!(!Bound::Closed(4.0).admits(4.5));
        assert!(!Bound::Off.admits(0.0));
        let bounds = ClassBounds::of(
            SearchKinds {
                addr: false,
                street: true,
                interp: false,
            },
            9.0,
            Winners {
                addr: Some(1.0),
                street: None,
                interp: Some(1.0),
            },
        );
        let at_zero = bounds.admitting(0.0);
        assert!(!at_zero.addr && at_zero.street && !at_zero.interp);
        assert!(!bounds.any_admits(9.0));
    }

    /// A fixed pseudo-random sequence in `[0, 1)`, so every run checks the
    /// same points.
    fn sequence(seed: u64) -> impl FnMut() -> f64 {
        let mut state = seed;
        move || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            (z >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// A query at `(lat, lon)` degrees.
    fn query(lat: f64, lon: f64) -> QueryContext {
        QueryContext::new(lat, lon).expect("valid query")
    }

    /// The point at reader distance `d` (radians) from `ctx` in direction
    /// `theta`, as `(lat, lon)` degrees, or `None` past a pole.
    fn offset(ctx: &QueryContext, d: f64, theta: f64) -> Option<(f64, f64)> {
        let lat = ctx.lat_rad + d * theta.cos();
        if lat.abs() > std::f64::consts::FRAC_PI_2 {
            return None;
        }
        let lon = geo::wrapped_longitude_delta(ctx.lon_rad + d * theta.sin() / ctx.cos_lat);
        Some((lat.to_degrees(), lon.to_degrees()))
    }

    #[test]
    fn min_width_constant_is_s2s() {
        for level in [0u8, 14, 17, 30] {
            let ours = format::min_cell_width_m(level) / geo::EARTH_RADIUS_M;
            let theirs = s2::metric::MIN_WIDTHMETRIC.value(level);
            assert!((ours - theirs).abs() <= theirs * 1e-15, "level {level}");
        }
    }

    /// `face_wuv` inverts s2's face projection: a point's (u, v) on its own
    /// face lies in the (u, v) bounds of the leaf cell s2 puts it in.
    #[test]
    fn face_frame_matches_s2s_projection() {
        let mut next = sequence(1);
        for _ in 0..20_000 {
            let lat = (next() * 2.0 - 1.0) * 90.0;
            let lon = (next() * 2.0 - 1.0) * 180.0;
            let ctx = query(lat, lon);
            let (face, i, j, _) = ctx.leaf.face_ij_orientation();
            let (w, u, v) = face_wuv(face, ctx.point);
            assert!(w > 0.0, "{lat} {lon}");
            let bound = s2::cellid::ij_level_to_bound_uv(i, j, 30);
            let slack = 1e-12;
            assert!(
                (bound.x.lo - slack..=bound.x.hi + slack).contains(&(u / w))
                    && (bound.y.lo - slack..=bound.y.hi + slack).contains(&(v / w)),
                "{lat} {lon}: ({}, {}) outside its leaf",
                u / w,
                v / w
            );
        }
    }

    /// Every point nearer the query than `block_reach_sq` lies in one of the
    /// nine cells the search reads first. Checked on points sampled in the
    /// disk of that radius at street and coarse levels across the globe,
    /// poles and face corners included; also that the bound is not vacuous.
    #[test]
    fn block_reach_is_a_lower_bound_on_leaving_the_block() {
        let mut next = sequence(2);
        for level in [10u8, 14, 17, 19] {
            let mut reached = 0usize;
            for _ in 0..4_000 {
                let lat = (next() * 2.0 - 1.0) * 90.0;
                let lon = (next() * 2.0 - 1.0) * 180.0;
                let ctx = query(lat, lon);
                let start = ctx.cell(level);
                let reach_sq = block_reach_sq(&ctx, start, level);
                if reach_sq > 0.0 {
                    reached += 1;
                }
                let (block, len) = cell_neighborhood(start, level);
                for k in 0..64 {
                    // Half on the disk's rim, where the bound is tight.
                    let fill = if k % 2 == 0 { 1.0 } else { next().sqrt() };
                    let d = reach_sq.sqrt() * fill;
                    let Some((plat, plon)) = offset(&ctx, d, std::f64::consts::TAU * next()) else {
                        continue;
                    };
                    let cell = query(plat, plon).cell(level).0;
                    assert!(
                        block[..len].contains(&cell),
                        "level {level}: query ({lat}, {lon}), point ({plat}, {plon}) at {d} \
                         rad is outside the block, reach {}",
                        reach_sq.sqrt()
                    );
                }
            }
            assert!(
                reached > 3_900,
                "level {level}: reach is 0 for too many queries"
            );
        }
    }

    /// No point of a cell is nearer the query than the cell's lower bound.
    /// Points are sampled across cells around queries at several levels,
    /// near the antimeridian and the poles as well as anywhere else.
    #[test]
    fn cell_lower_bound_holds_for_every_point_of_the_cell() {
        let mut next = sequence(3);
        for level in [6u8, 14, 17] {
            for _ in 0..3_000 {
                let lat = (next() * 2.0 - 1.0) * 90.0;
                let lon = (next() * 2.0 - 1.0) * 180.0;
                let ctx = query(lat, lon);
                // A cell a few widths away, through a nearby point.
                let width = format::min_cell_width_m(level) / geo::EARTH_RADIUS_M;
                let Some((clat, clon)) =
                    offset(&ctx, width * 4.0 * next(), std::f64::consts::TAU * next())
                else {
                    continue;
                };
                let cell = query(clat, clon).cell(level);
                let lb = cell_lower_bound_sq(&ctx, cell);
                let (face, i, j, _) = cell.face_ij_orientation();
                let bound = s2::cellid::ij_level_to_bound_uv(i, j, u64::from(level));
                for _ in 0..32 {
                    let u = bound.x.lo + (bound.x.hi - bound.x.lo) * next();
                    let v = bound.y.lo + (bound.y.hi - bound.y.lo) * next();
                    let xyz = face_uv_xyz(face, u, v);
                    let ll = LatLng::from(s2::point::Point(s2::r3::vector::Vector {
                        x: xyz[0],
                        y: xyz[1],
                        z: xyz[2],
                    }));
                    let d = geo::approx_distance_sq(
                        ctx.lat_rad,
                        ctx.lon_rad,
                        ll.lat.rad(),
                        ll.lng.rad(),
                        ctx.cos_lat,
                    );
                    assert!(
                        lb <= d,
                        "level {level}: query ({lat}, {lon}), cell point ({}, {}) at {d} below \
                         the bound {lb}",
                        ll.lat.deg(),
                        ll.lng.deg()
                    );
                }
            }
        }
    }

    /// s2's `face_uv_to_xyz`, which `face_wuv` inverts.
    fn face_uv_xyz(face: u8, u: f64, v: f64) -> [f64; 3] {
        match face {
            0 => [1.0, u, v],
            1 => [-u, 1.0, v],
            2 => [-u, -v, 1.0],
            3 => [-1.0, -v, -u],
            4 => [v, -1.0, -u],
            _ => [v, u, -1.0],
        }
    }

    #[test]
    fn prefix_lookup_matches_full_cell_table() {
        let scratch = pbfhogg_test_scratch::scratch();
        let ids = [
            1 << 61,
            (1 << 61) + 3,
            (1 << 61) + 9,
            3 << 61,
            (3 << 61) + 1,
            6 << 61,
            (6 << 61) + 1,
            (6 << 61) + 7,
        ];
        let queries = ids.into_iter().flat_map(|id| [id - 1, id, id + 1]).chain([
            0,
            2 << 61,
            4 << 61,
            u64::MAX,
        ]);
        for len in [0, 1, ids.len()] {
            let path = scratch.child(format!("cells-{len}"));
            let bytes: Vec<_> = ids[..len]
                .iter()
                .enumerate()
                .flat_map(|(index, &cell_id)| {
                    GeoCell {
                        cell_id,
                        street_offset: index as u64,
                        addr_offset: index as u64 * 2,
                        interp_offset: index as u64 * 3,
                    }
                    .to_bytes()
                })
                .collect();
            std::fs::write(&path, bytes).expect("write cell table");
            let mut cells = GeoCells::new(Records::map(&path).expect("map cell table"));
            cells.index_prefixes();
            for id in queries.clone() {
                let expected = cells.records.table().find_by_key(id, |cell| cell.cell_id);
                assert_eq!(
                    cells.find(id).map(GeoCell::to_bytes),
                    expected.map(GeoCell::to_bytes),
                    "len {len}, key {id:#x}"
                );
            }
        }
    }

    /// Only the four fixed-record methods use this fixture. Map the unrelated
    /// tables from one empty file; no builder or geometry validation is needed.
    fn fixed_record_reader(scratch: &pbfhogg_test_scratch::TestScratch) -> Reader {
        let empty = scratch.child("empty");
        std::fs::write(&empty, b"").expect("empty record file");
        Reader {
            #[cfg(pbfhogg_test_hooks)]
            admin_pip_calls: std::sync::atomic::AtomicUsize::new(0),
            header: Header {
                street_cell_level: crate::tunables::GEOCODE_DEFAULT_STREET_LEVEL,
                coarse_cell_level: crate::tunables::GEOCODE_DEFAULT_COARSE_LEVEL,
                admin_cell_level: crate::tunables::GEOCODE_DEFAULT_ADMIN_LEVEL,
                admin_tolerance_m: crate::tunables::GEOCODE_DEFAULT_ADMIN_TOLERANCE_M,
                fine_search_radius_m: crate::tunables::GEOCODE_DEFAULT_FINE_SEARCH_RADIUS_M,
                coarse_search_radius_m: crate::tunables::GEOCODE_DEFAULT_COARSE_SEARCH_RADIUS_M,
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
            },
            fine_max_dist_sq: 0.0,
            coarse_max_dist_sq: 0.0,
            presence_level: 0,
            coarse_interp_cells: Vec::new(),
            geo_cells: GeoCells::new(Records::map(&empty).expect("empty geo_cells")),
            street_entries: Lists::map(&empty).expect("empty street_entries"),
            addr_entries: Lists::map(&empty).expect("empty addr_entries"),
            interp_entries: Lists::map(&empty).expect("empty interp_entries"),
            coarse_geo_cells: GeoCells::new(Records::map(&empty).expect("empty coarse_geo_cells")),
            coarse_street_entries: Lists::map(&empty).expect("empty coarse_street_entries"),
            coarse_addr_entries: Lists::map(&empty).expect("empty coarse_addr_entries"),
            coarse_interp_entries: Lists::map(&empty).expect("empty coarse_interp_entries"),
            street_ways: Records::map(&empty).expect("empty street_ways"),
            street_nodes: Records::map(&empty).expect("empty street_nodes"),
            addr_points: Records::map(&empty).expect("empty addr_points"),
            interp_ways: Records::map(&empty).expect("empty interp_ways"),
            interp_nodes: Records::map(&empty).expect("empty interp_nodes"),
            interp_prefixes: Records::map(&empty).expect("empty interp_prefixes"),
            admin_cells: Records::map(&empty).expect("empty admin_cells"),
            admin_entries: Lists::map(&empty).expect("empty admin_entries"),
            admin_polygons: Records::map(&empty).expect("empty admin_polygons"),
            admin_vertices: Records::map(&empty).expect("empty admin_vertices"),
            strings: format::mmap_or_empty(&empty).expect("empty strings"),
        }
    }

    #[test]
    fn defensive_fixed_record_readers_expose_absence_in_their_types() {
        let scratch = pbfhogg_test_scratch::scratch();
        let mut reader = fixed_record_reader(&scratch);
        assert!(reader.read_addr_point(0).is_none());
        assert!(reader.read_street_way(0).is_none());
        assert!(reader.read_interp_way(0).is_none());
        assert!(reader.read_admin_polygon(0).is_none());

        // Distinct records catch a method that always returns record zero or
        // ignores its table. Compare every serialized field, not just presence.
        macro_rules! check_records {
            ($field:ident, $record:ident, $read:ident) => {{
                let records = [
                    $record::from_bytes(&[1; $record::SIZE]),
                    $record::from_bytes(&[2; $record::SIZE]),
                ];
                let path = scratch.child(stringify!($field));
                let bytes: Vec<u8> = records
                    .iter()
                    .flat_map(|record| record.to_bytes())
                    .collect();
                std::fs::write(&path, bytes).expect("write fixed records");
                reader.$field = Records::map(&path).expect("map fixed records");
                for (index, expected) in (0_u32..).zip(records.iter()) {
                    let actual = reader.$read(index).expect("present record");
                    assert_eq!(actual.to_bytes(), expected.to_bytes());
                }
                assert!(reader.$read(2).is_none());
                assert!(reader.$read(u32::MAX).is_none());
            }};
        }
        check_records!(addr_points, AddrPoint, read_addr_point);
        check_records!(street_ways, StreetWay, read_street_way);
        check_records!(interp_ways, InterpWay, read_interp_way);
        check_records!(admin_polygons, AdminPolygon, read_admin_polygon);
    }

    #[test]
    fn string_validation_rejects_every_corruption_class() {
        // Offset 0 is the format's genuine empty string, used by every absent
        // optional field (a missing postcode, say). `StringPool::new` always
        // writes the length-zero sentinel, so even an index carrying no names
        // at all has a one-byte pool - validation must accept it, or such an
        // index would be unopenable.
        assert!(validate_string_offset(0, b"\0", "test").is_ok());
        // A zero-length pool is a different thing: no builder emits one, so a
        // truncated strings.bin is corruption and is rejected rather than
        // silently reading as empty.
        crate::test_support::assert_err_kind!(
            validate_string_offset(0, b"", "test"),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("string at offset 0"),
        );
        for (offset, pool) in [
            (1, b"\0\x01\xff" as &[u8]),
            (1, b"\0\x09short"),
            (1, b"\0\x80\x00"),
            (99, b"\0"),
        ] {
            let error = validate_string_offset(offset, pool, "test")
                .expect_err("corrupt string must be rejected");
            assert!(error.to_string().contains("badly framed, or invalid UTF-8"));
        }
    }
}
