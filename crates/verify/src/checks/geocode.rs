//! Check address, street, interpolation and admin answers from
//! `pbfhogg geocode-query` against a model built from osmium's decoding
//! of the input used to build the geocode index.
//!
//! Both osmium decodings use a sorted copy when the input header lacks
//! `Sort.Type_then_ID`. Each runs `osmium tags-filter` followed by
//! `osmium add-locations-to-ways -f opl`. The first filters for
//! `nw/addr:housenumber w/highway w/addr:interpolation`. The second
//! filters for `r/boundary=administrative,postal_code` and keeps the
//! untagged node records needed to model boundaries.
//!
//! The first decoding supplies the following candidates under the
//! build-geocode-index rules in docs/cli/commands.md.
//!
//! - an address point: a node, or a way with `building`, carrying
//!   `addr:housenumber` and a non-empty `addr:street` or `addr:place`; a way
//!   is placed at the integer mean (sum over count, truncated) of all its
//!   node coordinates, a repeated closing node counted again. An empty
//!   postcode is no postcode.
//! - a street: a way with `highway` (not one of the excluded classes) and a
//!   `name` key, empty value included, of at least two nodes, each straight
//!   segment between consecutive nodes a candidate.
//!
//! Where a key repeats, the last value counts, as the builder's decoded tags
//! read. For each query the expected answer of a class is its nearest
//! candidate by the reader's flat metric (latitude and longitude in radians,
//! longitude scaled by the cosine of the query's latitude, a segment's
//! nearest point found in that frame), answered when nearer than the larger
//! search radius: the fine radius answers everything within it and the
//! coarse one is searched for a class with nothing there, so together they
//! answer the nearest closer than either. The model finds candidates through
//! a plain latitude/longitude grid, its columns periodic, that lists each
//! segment under every cell its framed bounding box touches, with no S2 and
//! no code of pbfhogg's, so a
//! record lost from the index's cells, a wrong coordinate or name, wrong
//! pruning or a wrong fallback shows as a difference.
//!
//! A query is not judged for a class whose nearest candidate lies within
//! the distance tolerance (`GEOCODE_DISTANCE_TOLERANCE_M`, 0.1 mm) of the
//! coarse radius, where the two float paths may round to opposite sides.
//! Candidates within that tolerance of the nearest tie, and the answer must
//! be one of them: every text field and an address's coordinates exactly,
//! its distance within the tolerance of that candidate's, a street's
//! nearest point within two decimicrodegrees (a truncated parameter two
//! float paths compute a rounding apart). Every key of the answer must be
//! present; a missing one is never read as `null`.
//!
//! Interpolation answers are a third nearest-candidate class, judged the
//! same way over the ranges `interp` resolves. On an input with no answering
//! range only absence is judged, and the run says so. Admin answers are
//! modelled by `admin` from the boundary decoding and are
//! judged on two builds: at `--admin-tolerance 0`, and at a non-zero
//! tolerance outside its band. Address, street and interpolation are judged
//! on the non-zero build alone; the admin tolerance does not reach them.
//!
//! Both builds read the input itself. osmium locates a way's refs as it
//! passes the way, so on input whose header does not claim
//! `Sort.Type_then_ID` both decodings read the osmium-sorted copy
//! (`InputOrder`), where every node precedes the ways; the check trusts a
//! claim that is present, so a file falsely claiming its order can still
//! leave a way unlocated (a verifier error, or an interpolation way the model
//! silently refuses), and a pass does not validate the claim.
//!
//! Comparison domain, refused as a verifier error rather than judged: an
//! object repeated in a decoding (the builder keeps the last occurrence in
//! file order, osmium's sort orders repeats by version), an
//! address or street way with a node osmium could not locate (the model
//! would have to guess how the builder shortens it). libosmium cuts a string
//! at a NUL byte where pbfhogg answers it whole, so a tag value or a
//! member role holding one
//! is outside what this comparison can see; a FAIL naming such a value is
//! that limit, not a pbfhogg defect. So is a way whose refs are split
//! across packed fields with an empty one last: libosmium keeps only the
//! last segment, so the decoding shows a way pbfhogg reads with nodes as
//! one with none, and a boundary listing it is withheld by the model only.
//!
//! Longitude is periodic, as the documented rules read it (`lon`): a
//! difference is taken the shorter way round, every image of the query a
//! turn apart that can be nearest is measured, each a candidate with its
//! own snap, a segment of exactly half a turn is both half-world paths, a
//! snap is folded with the antimeridian spelled +180, and a building is
//! placed by the shorter-arc mean. No coordinate is outside the domain:
//! `geocode-seam` judges the antimeridian and the high latitudes on a
//! fixture, since no configured dataset reaches them.
//!
//! Queries are drawn from a fixed seed: uniform points over the extent of
//! the modelled data, and witness points placed near modelled records,
//! aiming at a quota per class and distance category (within the fine
//! radius, between the radii, beyond both) until the draw's attempts run
//! out. The model alone decides what a point is before any pbfhogg answer
//! is read. The quota is a target; the enforced floor is one judged query
//! per class and category, and a category with none is a verifier error,
//! never a PASS that did not look.

mod admin;
mod interp;
mod lon;
pub(crate) mod seam;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use serde_json::Value;

use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict};
use crate::reference::{Origin, ToolRun};
use crate::tunables::{
    GEOCODE_ADMIN_EXACT_BAND_M, GEOCODE_ADMIN_TOLERANCE_M, GEOCODE_ADMIN_WITNESS_REACH_M,
    GEOCODE_ADMIN_WITNESSES, GEOCODE_COARSE_RADIUS_M, GEOCODE_DISTANCE_TOLERANCE_M as TOL,
    GEOCODE_FINE_RADIUS_M, GEOCODE_GRID_E7, GEOCODE_SEAM_ATTEMPTS, GEOCODE_SEAM_SEED,
    GEOCODE_SEAM_WITNESSES, GEOCODE_SEED, GEOCODE_UNIFORM_QUERIES, GEOCODE_WITNESS_ATTEMPTS,
    GEOCODE_WITNESS_QUOTA, GEOCODE_WITNESS_REACH_M,
};
use crate::verify_diff_opl::{decode, parse_decimicro};
use crate::verify_input_order::InputOrder;

/// The mean Earth radius the reader converts radians to meters with.
const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// Highway values that make no street.
const EXCLUDED_HIGHWAYS: [&str; 9] = [
    "footway",
    "path",
    "track",
    "steps",
    "cycleway",
    "service",
    "pedestrian",
    "bridleway",
    "construction",
];

/// Mismatches shown per class before only counting.
const SHOWN_MISMATCHES: usize = 10;

#[derive(Debug, Clone, PartialEq)]
struct Address {
    lat: i32,
    lon: i32,
    house_number: String,
    street: Option<String>,
    place: Option<String>,
    postcode: Option<String>,
}

/// One path of a street segment: from `a`, `dlon` decimicrodegrees of
/// longitude the shorter way round to `b`. A segment spanning exactly half a
/// turn is both half-world paths, each its own candidate.
#[derive(Debug, Clone, Copy)]
struct Segment {
    name: u32,
    a: (i32, i32),
    b_lat: i32,
    dlon: i64,
    /// The raw endpoints lie more than half a turn apart: the path crosses
    /// the antimeridian (or joins its two spellings).
    crosses: bool,
}

/// Whether two raw longitudes lie more than half a turn apart, so the
/// shorter way between them crosses the antimeridian. `-180` against `+180`
/// is a full turn apart and counts.
fn across(a: i64, b: i64) -> bool {
    (b - a).abs() > lon::HALF_E7
}

/// Cell keys: a latitude row and a longitude column, columns periodic.
type Cells = HashMap<(i64, i64), Vec<u32>>;

/// The extent of the modelled coordinates in both longitude frames: raw, and
/// with negative longitudes lifted by a turn. Queries are drawn over the
/// narrower; that is a sampling choice, not a coverage claim.
#[derive(Debug, Clone, Copy)]
struct Extent {
    lat: (i32, i32),
    raw: (i64, i64),
    lifted: (i64, i64),
}

#[derive(Default)]
struct Model {
    addresses: Vec<Address>,
    names: Vec<String>,
    segments: Vec<Segment>,
    address_cells: Cells,
    segment_cells: Cells,
    extent: Option<Extent>,
    interp_ways: Vec<interp::RawWay>,
    interp: interp::Resolved,
    /// The segments of admitted sections, the only interpolation
    /// candidates and draw anchors.
    interp_segments: Vec<interp::InterpSegment>,
    interp_cells: Cells,
    /// The segments of sections whose admission the model cannot decide:
    /// consulted only to leave a query they could answer unjudged.
    undecided_segments: Vec<interp::InterpSegment>,
    undecided_cells: Cells,
}

/// A street candidate's answer: its name and nearest point.
#[derive(Debug, Clone)]
struct StreetAnswer {
    name: String,
    snap_lat: i64,
    snap_lon: i64,
}

/// What the model expects of one class at one query.
#[derive(Debug)]
enum Expect<T> {
    /// Nothing nearer than the coarse radius.
    None,
    /// The nearest is within the fine radius (`true`) or between the radii,
    /// and the answer must be one of these tied candidates.
    Some(bool, Vec<(f64, T)>),
    /// The nearest sits on the coarse radius: not judged.
    Unjudged,
}

impl<T> Expect<T> {
    /// The distance category, 0 fine, 1 between the radii, 2 none.
    fn category(&self) -> Option<usize> {
        match self {
            Self::Some(true, _) => Some(0),
            Self::Some(false, _) => Some(1),
            Self::None => Some(2),
            Self::Unjudged => None,
        }
    }
}

/// Grid columns per turn of longitude.
const GRID_COLUMNS: i64 = lon::TURN_E7 / GEOCODE_GRID_E7 as i64;

fn cell(lat: i32, lon: i64) -> (i64, i64) {
    let g = i64::from(GEOCODE_GRID_E7);
    (
        i64::from(lat).div_euclid(g),
        lon.div_euclid(g).rem_euclid(GRID_COLUMNS),
    )
}

/// Every cell a path from `a`, `dlon` the shorter way round, to latitude
/// `b_lat` passes through: its framed bounding box, columns periodic.
/// A path whose box covers more cells than this is listed under
/// [`EVERYWHERE`] instead, so one long segment cannot fill the grid.
const LONG_PATH_CELLS: i64 = 4096;

/// The key every query's search reads: long paths.
const EVERYWHERE: (i64, i64) = (i64::MIN, 0);

pub(super) fn path_cells(a: (i32, i32), b_lat: i32, dlon: i64) -> Vec<(i64, i64)> {
    let g = i64::from(GEOCODE_GRID_E7);
    let (lon_a, lon_b) = (i64::from(a.1), i64::from(a.1) + dlon);
    let rows = i64::from(a.0.min(b_lat)).div_euclid(g)..=i64::from(a.0.max(b_lat)).div_euclid(g);
    let width =
        (lon_a.max(lon_b).div_euclid(g) - lon_a.min(lon_b).div_euclid(g) + 1).min(GRID_COLUMNS);
    if (rows.end() - rows.start() + 1) * width > LONG_PATH_CELLS {
        return vec![EVERYWHERE];
    }
    let cols = lon::columns(
        lon_a.min(lon_b).div_euclid(g),
        lon_a.max(lon_b).div_euclid(g),
        GRID_COLUMNS,
    );
    rows.flat_map(|r| cols.iter().map(move |&c| (r, c)))
        .collect()
}

/// The paths of the segment `a`-`b` the reader measures: the shorter way
/// round in longitude, both half-world paths at exactly half a turn.
pub(super) fn paths(a: (i32, i32), b: (i32, i32)) -> Vec<i64> {
    let d = lon::wrap_e7(i64::from(b.1) - i64::from(a.1));
    if d == -lon::HALF_E7 {
        vec![-lon::HALF_E7, lon::HALF_E7]
    } else {
        vec![d]
    }
}

fn rad(e7: i64) -> f64 {
    (e7 as f64 * 1e-7).to_radians()
}

impl Model {
    fn widen(&mut self, lat: i32, lon: i32) {
        let raw = i64::from(lon);
        let lifted = if raw < 0 { raw + lon::TURN_E7 } else { raw };
        let e = self.extent.get_or_insert(Extent {
            lat: (lat, lat),
            raw: (raw, raw),
            lifted: (lifted, lifted),
        });
        e.lat = (e.lat.0.min(lat), e.lat.1.max(lat));
        e.raw = (e.raw.0.min(raw), e.raw.1.max(raw));
        e.lifted = (e.lifted.0.min(lifted), e.lifted.1.max(lifted));
    }

    fn add_address(&mut self, address: Address) -> Result<(), String> {
        self.widen(address.lat, address.lon);
        let index = u32::try_from(self.addresses.len()).map_err(|_| "too many addresses")?;
        self.address_cells
            .entry(cell(address.lat, i64::from(address.lon)))
            .or_default()
            .push(index);
        self.addresses.push(address);
        Ok(())
    }

    fn add_street(&mut self, name: String, coords: &[(i32, i32)]) -> Result<(), String> {
        if coords.len() < 2 {
            return Ok(());
        }
        let name_index = u32::try_from(self.names.len()).map_err(|_| "too many streets")?;
        self.names.push(name);
        for &(lat, lon) in coords {
            self.widen(lat, lon);
        }
        for pair in coords.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            for dlon in paths(a, b) {
                let index = u32::try_from(self.segments.len()).map_err(|_| "too many segments")?;
                for key in path_cells(a, b.0, dlon) {
                    self.segment_cells.entry(key).or_default().push(index);
                }
                self.segments.push(Segment {
                    name: name_index,
                    a,
                    b_lat: b.0,
                    dlon,
                    crosses: across(i64::from(a.1), i64::from(b.1)),
                });
            }
        }
        Ok(())
    }

    /// The grid cells that hold every candidate nearer than the coarse
    /// radius to `(lat, lon)`, with one cell of margin.
    fn cells_near(lat: f64, lon: f64) -> Vec<(i64, i64)> {
        // The annulus where a candidate is unjudged reaches past the radius.
        let reach_rad = (GEOCODE_COARSE_RADIUS_M + TOL) / EARTH_RADIUS_M;
        let dlat_deg = reach_rad.to_degrees();
        let cos = lat.to_radians().cos();
        let g = f64::from(GEOCODE_GRID_E7);
        #[allow(clippy::cast_possible_truncation)]
        let index = |deg: f64| (deg * 1e7 / g).floor() as i64;
        let rows = index(lat - dlat_deg) - 1..=index(lat + dlat_deg) + 1;
        // The longitude window widens with the query's cosine and is capped
        // at a turn, every column then visited once.
        let dlon_deg = if cos > 0.0 {
            dlat_deg / cos
        } else {
            f64::INFINITY
        };
        let cols = if dlon_deg >= 180.0 {
            (0..GRID_COLUMNS).collect()
        } else {
            lon::columns(
                index(lon - dlon_deg) - 1,
                index(lon + dlon_deg) + 1,
                GRID_COLUMNS,
            )
        };
        let mut keys: Vec<(i64, i64)> = rows
            .flat_map(|r| cols.iter().map(move |&c| (r, c)))
            .collect();
        keys.push(EVERYWHERE);
        keys
    }

    /// The address expectation, and whether every tied candidate was
    /// measured over a wrapped longitude delta.
    fn expect_address(&self, lat: f64, lon: f64) -> (Expect<Address>, bool) {
        let (qlat, qlon, cos) = (lat.to_radians(), lon.to_radians(), lat.to_radians().cos());
        #[allow(clippy::cast_possible_truncation)]
        let qlon_e7 = (lon * 1e7).round() as i64;
        let mut found: Vec<(f64, usize)> = Vec::new();
        for key in Self::cells_near(lat, lon) {
            for &i in self.address_cells.get(&key).into_iter().flatten() {
                let a = &self.addresses[i as usize];
                let dlat = rad(i64::from(a.lat)) - qlat;
                let dlon = lon::wrap_rad(rad(i64::from(a.lon)) - qlon) * cos;
                let d = (dlat * dlat + dlon * dlon).sqrt() * EARTH_RADIUS_M;
                found.push((d, i as usize));
            }
        }
        expectation(
            &found,
            |i| self.addresses[i].clone(),
            |i| across(qlon_e7, i64::from(self.addresses[i].lon)),
        )
    }

    /// The street expectation, and whether every tied candidate came from a
    /// crossing segment or a query image a turn away.
    fn expect_street(&self, lat: f64, lon: f64) -> (Expect<StreetAnswer>, bool) {
        let (qlat, qlon, cos) = (lat.to_radians(), lon.to_radians(), lat.to_radians().cos());
        let mut seen = std::collections::HashSet::new();
        let mut found: Vec<(f64, StreetAnswer, bool)> = Vec::new();
        for key in Self::cells_near(lat, lon) {
            for &i in self.segment_cells.get(&key).into_iter().flatten() {
                if !seen.insert(i) {
                    continue;
                }
                let s = self.segments[i as usize];
                // Every image of the query is a candidate with its own snap.
                for (t, distance_m, turned) in projections(qlat, qlon, cos, s.a, s.b_lat, s.dlon) {
                    let (snap_lat, snap_lon) = snap(s.a, s.b_lat, s.dlon, t);
                    found.push((
                        distance_m,
                        StreetAnswer {
                            name: self.names[s.name as usize].clone(),
                            snap_lat,
                            snap_lon,
                        },
                        s.crosses || turned,
                    ));
                }
            }
        }
        let indexed: Vec<(f64, usize)> = found.iter().enumerate().map(|(i, f)| (f.0, i)).collect();
        expectation(&indexed, |i| found[i].1.clone(), |i| found[i].2)
    }

    /// Resolve the interpolation ways once every address point is known.
    fn finish(&mut self) -> Result<(), String> {
        self.interp = interp::resolve(&self.interp_ways, &self.addresses);
        let (segments, cells) = interp::grid(&self.interp.sections, interp::Admission::Admitted)?;
        self.interp_segments = segments;
        self.interp_cells = cells;
        let (segments, cells) = interp::grid(&self.interp.sections, interp::Admission::Undecided)?;
        self.undecided_segments = segments;
        self.undecided_cells = cells;
        Ok(())
    }

    /// The interpolation expectation, and whether every tied candidate came
    /// from a crossing segment or a query image a turn away. Numbering that
    /// depends on an earlier crossing segment or an anchor joined across the
    /// two spellings of the antimeridian is not counted. A section whose
    /// admission is undecided, with a candidate inside the coarse radius
    /// and no farther than the tie distance behind the nearest admitted
    /// one, leaves the query unjudged: admitted or not, it decides the
    /// answer. Farther, it changes neither the nearest nor the tie set.
    fn expect_interp(&self, lat: f64, lon: f64) -> (Expect<interp::InterpAnswer>, bool) {
        let (qlat, qlon, cos) = (lat.to_radians(), lon.to_radians(), lat.to_radians().cos());
        let mut undecided = f64::INFINITY;
        let mut seen = std::collections::HashSet::new();
        for key in Self::cells_near(lat, lon) {
            for &i in self.undecided_cells.get(&key).into_iter().flatten() {
                if !seen.insert(i) {
                    continue;
                }
                let s = self.undecided_segments[i as usize];
                let section = &self.interp.sections[s.section as usize];
                let index = usize::from(s.index);
                let (a, b) = (section.nodes[index], section.nodes[index + 1]);
                for p in framed_projections(qlat, qlon, cos, a, b.0, s.dlon) {
                    undecided = undecided.min(p.distance_m);
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut found: Vec<(f64, interp::InterpAnswer, bool)> = Vec::new();
        for key in Self::cells_near(lat, lon) {
            for &i in self.interp_cells.get(&key).into_iter().flatten() {
                if !seen.insert(i) {
                    continue;
                }
                let s = self.interp_segments[i as usize];
                let section = &self.interp.sections[s.section as usize];
                let index = usize::from(s.index);
                let (a, b) = (section.nodes[index], section.nodes[index + 1]);
                let crosses = across(i64::from(a.1), i64::from(b.1));
                for p in framed_projections(qlat, qlon, cos, a, b.0, s.dlon) {
                    found.push((p.distance_m, section.answer(index, &p), crosses || p.turned));
                }
            }
        }
        let nearest = found.iter().map(|f| f.0).fold(f64::INFINITY, f64::min);
        if undecided < GEOCODE_COARSE_RADIUS_M + TOL && undecided <= nearest + TOL {
            return (Expect::Unjudged, false);
        }
        let indexed: Vec<(f64, usize)> = found.iter().enumerate().map(|(i, f)| (f.0, i)).collect();
        expectation(&indexed, |i| found[i].1.clone(), |i| found[i].2)
    }
}

/// The nearest point of one path (from `a`, `dlon` the shorter way round, to
/// latitude `b_lat`) to each image of the query a turn apart that can be the
/// nearest: its parameter and distance in meters. The frame has x the
/// longitude scaled by the query's cosine and y the latitude, both radians;
/// the query's longitude is periodic, so its image nearest `a` and the two a
/// turn either side are all measured, and each is a candidate of its own.
/// The third value is whether that image lies a whole turn from the raw
/// query, taken as an integer turn index so rounding cannot flag the
/// unshifted image.
fn projections(
    qlat: f64,
    qlon: f64,
    cos: f64,
    a: (i32, i32),
    b_lat: i32,
    dlon: i64,
) -> [(f64, f64, bool); 3] {
    framed_projections(qlat, qlon, cos, a, b_lat, dlon).map(|p| (p.t, p.distance_m, p.turned))
}

/// One image's projection onto a path, in the frame of [`projections`].
pub(super) struct Projection {
    pub(super) t: f64,
    pub(super) distance_m: f64,
    pub(super) turned: bool,
    /// The query image's distance from the path's start, frame radians.
    pub(super) from_start: f64,
    /// The path's length, frame radians.
    pub(super) length: f64,
}

/// [`projections`] with the frame lengths an interpolation position's
/// rounding bound needs.
fn framed_projections(
    qlat: f64,
    qlon: f64,
    cos: f64,
    a: (i32, i32),
    b_lat: i32,
    dlon: i64,
) -> [Projection; 3] {
    use std::f64::consts::TAU;
    let ax = rad(i64::from(a.1));
    let near = ax + lon::wrap_rad(qlon - ax);
    #[allow(clippy::cast_possible_truncation)]
    let turn = ((near - qlon) / TAU).round() as i64;
    let dx = rad(dlon) * cos;
    let dy = rad(i64::from(b_lat)) - rad(i64::from(a.0));
    let len_sq = dx * dx + dy * dy;
    let ay = rad(i64::from(a.0)) - qlat;
    [(near, turn), (near + TAU, turn + 1), (near - TAU, turn - 1)].map(|(px, turn)| {
        let ax = (ax - px) * cos;
        let t = if len_sq == 0.0 {
            0.0
        } else {
            (-(ax * dx + ay * dy) / len_sq).clamp(0.0, 1.0)
        };
        let (x, y) = (ax + t * dx, ay + t * dy);
        Projection {
            t,
            distance_m: (x * x + y * y).sqrt() * EARTH_RADIUS_M,
            turned: turn != 0,
            from_start: (ax * ax + ay * ay).sqrt(),
            length: len_sq.sqrt(),
        }
    })
}

/// The point at parameter `t` along a path, as the reader reports it: the
/// latitude truncated, the longitude truncated in the path's frame and folded
/// into `(-180, 180]`.
pub(super) fn snap(a: (i32, i32), b_lat: i32, dlon: i64, t: f64) -> (i64, i64) {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let (lat, lon) = (
        (f64::from(a.0) + t * f64::from(b_lat - a.0)) as i64,
        (f64::from(a.1) + t * dlon as f64) as i64,
    );
    (lat, lon::fold_e7(lon))
}

/// The expectation of one class from every candidate's distance, and
/// whether every tied candidate is `seam` (false unless some answer is
/// expected). The flag is the model's, fixed before any answer is read, so
/// the tool under test cannot choose whether a judgment counts.
fn expectation<T>(
    found: &[(f64, usize)],
    get: impl Fn(usize) -> T,
    seam: impl Fn(usize) -> bool,
) -> (Expect<T>, bool) {
    let nearest = found.iter().map(|f| f.0).fold(f64::INFINITY, f64::min);
    if nearest >= GEOCODE_COARSE_RADIUS_M + TOL {
        return (Expect::None, false);
    }
    if nearest > GEOCODE_COARSE_RADIUS_M - TOL {
        return (Expect::Unjudged, false);
    }
    let tied: Vec<usize> = found
        .iter()
        .filter(|f| f.0 <= nearest + TOL)
        .map(|&(_, i)| i)
        .collect();
    let all_seam = tied.iter().all(|&i| seam(i));
    let tied = found
        .iter()
        .filter(|f| f.0 <= nearest + TOL)
        .map(|&(d, i)| (d, get(i)))
        .collect();
    (
        Expect::Some(nearest < GEOCODE_FINE_RADIUS_M, tied),
        all_seam,
    )
}

/// The value of tag `key` in a decoded tag list, the last occurrence winning.
fn tag<'t>(tags: &'t [(Cow<'_, str>, Cow<'_, str>)], key: &str) -> Option<&'t str> {
    tags.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_ref())
}

/// An OPL field unescaped, borrowed from the line when it holds no escape.
fn unescape(text: &str) -> Result<Cow<'_, str>, String> {
    if text.contains('%') {
        decode(text).map(Cow::Owned)
    } else {
        Ok(Cow::Borrowed(text))
    }
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value.filter(|v| !v.is_empty()).map(str::to_owned)
}

/// One OPL record, as far as the model reads it, borrowing its line where
/// no escape had to be decoded.
struct Record<'a> {
    kind: u8,
    tags: Vec<(Cow<'a, str>, Cow<'a, str>)>,
    location: Option<(i32, i32)>,
    /// A way's node locations, `None` where osmium had none.
    nodes: Vec<Option<(i32, i32)>>,
    /// A way's node ids, signed, one per entry of `nodes`.
    refs: Vec<i64>,
    /// A relation's members: type letter, id and role.
    members: Vec<(u8, i64, Cow<'a, str>)>,
    id: Cow<'a, str>,
}

impl Record<'_> {
    /// The record detached from its line, for one kept past it.
    fn into_owned(self) -> Record<'static> {
        let own = |c: Cow<'_, str>| Cow::Owned(c.into_owned());
        Record {
            kind: self.kind,
            tags: self
                .tags
                .into_iter()
                .map(|(k, v)| (own(k), own(v)))
                .collect(),
            location: self.location,
            nodes: self.nodes,
            refs: self.refs,
            members: self
                .members
                .into_iter()
                .map(|(kind, id, role)| (kind, id, own(role)))
                .collect(),
            id: own(self.id),
        }
    }
}

fn parse_record(line: &str) -> Result<Record<'_>, String> {
    let mut fields = line.split(' ');
    let first = fields.next().unwrap_or_default();
    let kind = *first.as_bytes().first().ok_or("empty record")?;
    let (mut tags, mut x, mut y, mut nodes) = (Vec::new(), None, None, Vec::new());
    let (mut members, mut refs) = (Vec::new(), Vec::new());
    let coordinate = |text: &str| {
        parse_decimicro(text)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| format!("{first}: coordinate {text:?}"))
    };
    for field in fields {
        let (letter, value) = field.split_at(field.len().min(1));
        match letter {
            "T" if !value.is_empty() => {
                for pair in value.split(',') {
                    let (k, v) = pair
                        .split_once('=')
                        .ok_or_else(|| format!("{first}: tag {pair:?}"))?;
                    tags.push((unescape(k)?, unescape(v)?));
                }
            }
            "x" if !value.is_empty() => x = Some(coordinate(value)?),
            "y" if !value.is_empty() => y = Some(coordinate(value)?),
            "N" if !value.is_empty() => {
                for token in value.split(',') {
                    let id = token
                        .strip_prefix('n')
                        .map(|t| t.split_once('x').map_or(t, |(id, _)| id))
                        .and_then(|id| id.parse::<i64>().ok())
                        .ok_or_else(|| format!("{first}: node ref {token:?}"))?;
                    refs.push(id);
                    // A bare ref, `xy`, or a complete pair; nothing else.
                    let location = match token.split_once('x') {
                        None => None,
                        Some((_, at)) => match at.split_once('y') {
                            Some(("", "")) => None,
                            Some((lon, lat)) if !lon.is_empty() && !lat.is_empty() => {
                                Some((lat, lon))
                            }
                            _ => return Err(format!("{first}: node ref {token:?}")),
                        },
                    };
                    nodes.push(match location {
                        Some((lat, lon)) => Some((coordinate(lat)?, coordinate(lon)?)),
                        None => None,
                    });
                }
            }
            "M" if !value.is_empty() => {
                for token in value.split(',') {
                    let (member, role) = token
                        .split_once('@')
                        .ok_or_else(|| format!("{first}: member {token:?}"))?;
                    let (kind, id) = member.split_at(member.len().min(1));
                    let id: i64 = id
                        .parse()
                        .map_err(|_| format!("{first}: member {token:?}"))?;
                    members.push((
                        *kind.as_bytes().first().unwrap_or(&b'?'),
                        id,
                        unescape(role)?,
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(Record {
        kind,
        tags,
        location: x.zip(y).map(|(lon, lat)| (lat, lon)),
        nodes,
        refs,
        members,
        id: Cow::Borrowed(first),
    })
}

/// An OPL file's lines, read into one reused buffer, each with its 1-based
/// number and without its line ending, as `BufRead::lines` gives them.
struct Lines {
    reader: BufReader<std::fs::File>,
    buf: String,
    n: usize,
}

impl Lines {
    fn new(file: std::fs::File) -> Self {
        Self {
            reader: BufReader::new(file),
            buf: String::new(),
            n: 0,
        }
    }

    fn next_line(&mut self, path: &Path) -> Result<Option<(usize, &str)>, Error> {
        self.buf.clear();
        let read = self
            .reader
            .read_line(&mut self.buf)
            .map_err(|e| Error::Failed(format!("{}: {e}", path.display())))?;
        if read == 0 {
            return Ok(None);
        }
        self.n += 1;
        let mut line = self.buf.as_str();
        if let Some(rest) = line.strip_suffix('\n') {
            line = rest.strip_suffix('\r').unwrap_or(rest);
        }
        Ok(Some((self.n, line)))
    }
}

/// The model of the OPL file at `path`.
fn build_model(path: &Path) -> Result<Model, Error> {
    let file = std::fs::File::open(path)
        .map_err(|e| Error::Failed(format!("cannot open {}: {e}", path.display())))?;
    let mut model = Model::default();
    let mut previous = None;
    let mut lines = Lines::new(file);
    while let Some((n, line)) = lines.next_line(path)? {
        let at = |why: String| Error::Failed(format!("{} line {n}: {why}", path.display()));
        let record = parse_record(line).map_err(at)?;
        refuse_repeat(&mut previous, &record).map_err(Error::Tool)?;
        model_record(&mut model, &record).map_err(Error::Tool)?;
    }
    model.finish().map_err(Error::Tool)?;
    Ok(model)
}

/// Refuse a record repeating the previous one's type and ID. The decodings
/// read input in some type-then-ID order (the input under its sort claim, or
/// osmium's sorted copy), so repeats that survive selection are adjacent; the
/// builder keeps the last occurrence in file order while osmium's sort orders
/// them by version, so a repeat is outside the compared domain. This does not
/// certify the input's uniqueness: a non-adjacent repeat in a file falsely
/// claiming its sort order is not seen.
fn refuse_repeat(previous: &mut Option<(u8, String)>, r: &Record<'_>) -> Result<(), String> {
    if previous
        .as_ref()
        .is_some_and(|(kind, id)| *kind == r.kind && *id == r.id)
    {
        return Err(format!(
            "{}: the decoding repeats this object, outside the compared domain",
            r.id
        ));
    }
    match previous {
        Some((kind, id)) => {
            *kind = r.kind;
            id.clear();
            id.push_str(&r.id);
        }
        None => *previous = Some((r.kind, r.id.to_string())),
    }
    Ok(())
}

fn model_record(model: &mut Model, r: &Record<'_>) -> Result<(), String> {
    let house_number = tag(&r.tags, "addr:housenumber");
    let street = non_empty(tag(&r.tags, "addr:street"));
    let place = non_empty(tag(&r.tags, "addr:place"));
    let postcode = non_empty(tag(&r.tags, "addr:postcode"));
    let addressed = house_number.is_some() && (street.is_some() || place.is_some());
    match r.kind {
        b'n' if addressed => {
            let (lat, lon) = r
                .location
                .ok_or_else(|| format!("{}: an address node without a location", r.id))?;
            model.add_address(Address {
                lat,
                lon,
                house_number: house_number.unwrap_or_default().to_owned(),
                street,
                place,
                postcode,
            })
        }
        b'w' => {
            if house_number.is_none()
                && let Some(mode) = tag(&r.tags, "addr:interpolation")
            {
                for &(lat, lon) in r.nodes.iter().flatten() {
                    model.widen(lat, lon);
                }
                model.interp_ways.push(interp::RawWay {
                    mode: interp::Mode::from_tag(mode),
                    street: street.clone(),
                    place: place.clone(),
                    nodes: r.nodes.clone(),
                });
            }
            let highway = tag(&r.tags, "highway");
            let is_street = highway.is_some_and(|h| !EXCLUDED_HIGHWAYS.contains(&h))
                && tag(&r.tags, "name").is_some();
            let is_building = addressed && tag(&r.tags, "building").is_some();
            if !is_street && !is_building {
                return Ok(());
            }
            let coords: Vec<(i32, i32)> = r
                .nodes
                .iter()
                .copied()
                .collect::<Option<_>>()
                .ok_or_else(|| {
                    format!(
                        "{}: a node of this address or street way has no location, outside \
                         the compared domain",
                        r.id
                    )
                })?;
            if is_building && let Some((lat, lon)) = building_point(&coords)? {
                model.add_address(Address {
                    lat,
                    lon,
                    house_number: house_number.unwrap_or_default().to_owned(),
                    street: street.clone(),
                    place: place.clone(),
                    postcode: postcode.clone(),
                })?;
            }
            if is_street {
                let name = tag(&r.tags, "name").unwrap_or_default().to_owned();
                model.add_street(name, &coords)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// A building's address point under the documented rule: the mean of every
/// ref's coordinate (a repeated closing ref counted again), truncated toward
/// zero, longitude averaged on the shorter arc. Raw longitudes serve when
/// their span is under half a turn; otherwise negative ones are lifted a
/// turn, and if that span is under half a turn the mean is folded back with
/// the antimeridian spelled +180. A footprint with no such arc has no point.
fn building_point(coords: &[(i32, i32)]) -> Result<Option<(i32, i32)>, String> {
    let span = |lons: &mut dyn Iterator<Item = i64>| {
        let (lo, hi) = lons.fold((i64::MAX, i64::MIN), |(lo, hi), l| (lo.min(l), hi.max(l)));
        hi - lo
    };
    let lift = |lon: i32| {
        let lon = i64::from(lon);
        if lon < 0 { lon + lon::TURN_E7 } else { lon }
    };
    if coords.is_empty() {
        return Ok(None);
    }
    let raw = span(&mut coords.iter().map(|c| i64::from(c.1))) < lon::HALF_E7;
    if !raw && span(&mut coords.iter().map(|c| lift(c.1))) >= lon::HALF_E7 {
        return Ok(None);
    }
    let count = i64::try_from(coords.len()).map_err(|_| "way too long")?;
    let (sum_lat, sum_lon) = coords.iter().fold((0_i64, 0_i64), |s, c| {
        let lon = if raw { i64::from(c.1) } else { lift(c.1) };
        (s.0 + i64::from(c.0), s.1 + lon)
    });
    let lon = sum_lon / count;
    let lon = if raw { lon } else { lon::fold_e7(lon) };
    let point = (i32::try_from(sum_lat / count), i32::try_from(lon));
    match point {
        (Ok(lat), Ok(lon)) => Ok(Some((lat, lon))),
        _ => Err("a building mean outside the coordinate range".to_owned()),
    }
}

/// splitmix64: a fixed, documented sequence.
pub(super) struct Draw(u64);

impl Draw {
    pub(super) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub(super) fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// A query as written to the points file and read back, so the model and
/// pbfhogg query the same `f64`s.
fn point(lat: f64, lon: f64) -> (String, f64, f64) {
    let text = format!("{lat:.7} {lon:.7}");
    let (a, b) = text.split_once(' ').unwrap_or_default();
    (
        text.clone(),
        a.parse().unwrap_or(lat),
        b.parse().unwrap_or(lon),
    )
}

/// One query and the model's expectation of each class.
struct Query {
    text: String,
    lat: f64,
    lon: f64,
    address: Expect<Address>,
    street: Expect<StreetAnswer>,
    interpolation: Expect<interp::InterpAnswer>,
    /// Per class, whether every candidate the model permits used the
    /// antimeridian: a wrapped longitude delta for an address, a crossing
    /// segment or a query image a turn away for a street or interpolation.
    seam: [bool; 3],
}

fn query(model: &Model, lat: f64, lon: f64) -> Query {
    let (text, lat, lon) = point(lat, lon);
    let (address, address_seam) = model.expect_address(lat, lon);
    let (street, street_seam) = model.expect_street(lat, lon);
    let (interpolation, interp_seam) = model.expect_interp(lat, lon);
    Query {
        address,
        street,
        interpolation,
        seam: [address_seam, street_seam, interp_seam],
        text,
        lat,
        lon,
    }
}

const CLASSES: [&str; 3] = ["address", "street", "interpolation"];
/// What each class's seam count observes: the operation the model used for
/// every candidate it permitted, not a claim that a seam-blind tool would
/// have answered otherwise.
const SEAM_LABELS: [&str; 3] = [
    "every permitted candidate at a wrapped longitude delta",
    "every permitted candidate on a crossing segment or a query image a turn away",
    "every permitted candidate on a crossing segment or a query image a turn away",
];
const CATEGORIES: [&str; 3] = ["within the fine radius", "between the radii", "beyond both"];

/// A point `reach_m` meters from `(lat, lon)` (decimicrodegrees) at
/// `bearing`, on the sphere and folded, so it stays a legal query near the
/// antimeridian and the poles.
pub(super) fn offset(lat: i32, lon: i32, reach_m: f64, bearing: f64) -> (f64, f64) {
    lon::destination(
        f64::from(lat) * 1e-7,
        f64::from(lon) * 1e-7,
        reach_m / EARTH_RADIUS_M,
        bearing,
    )
}

/// The fixed query set: uniform points over the extent, then witnesses
/// until every class the model holds has its quota in each category, then
/// admin witnesses near boundary vertices, then same-level overlap
/// witnesses, then seam witnesses (their count is the third value), then
/// `named` as given.
///
/// Building every class's full expectation per attempt is deliberate and
/// cheap beside the model build; the overlap search and its witness tests
/// are most of the `query draw` step. The admin witnesses continue the same
/// draw stream, so any change
/// to where this loop stops changes the admin query set; a parallel or
/// category-only draw has nothing to win and that hazard to carry.
fn queries(
    model: &Model,
    admin: &admin::AdminModel,
    named: &[(f64, f64)],
) -> Result<(Vec<Query>, admin::OverlapAccount, usize), Error> {
    let extent = model
        .extent
        .ok_or_else(|| Error::tool("the input holds no address point and no street"))?;
    // Over the narrower longitude frame, so data across the antimeridian is
    // sampled across it rather than over the rest of the world.
    let (min_lon, max_lon) = if extent.raw.1 - extent.raw.0 <= extent.lifted.1 - extent.lifted.0 {
        extent.raw
    } else {
        extent.lifted
    };
    let (min_lat, max_lat) = extent.lat;
    let deg = |e7: i32| f64::from(e7) * 1e-7;
    #[allow(clippy::cast_precision_loss)]
    let deg64 = |e7: i64| e7 as f64 * 1e-7;
    let mut draw = Draw(GEOCODE_SEED);
    let mut out = Vec::new();
    for _ in 0..GEOCODE_UNIFORM_QUERIES {
        let lat = deg(min_lat) + draw.unit() * (deg(max_lat) - deg(min_lat));
        let lon = deg64(min_lon) + draw.unit() * (deg64(max_lon) - deg64(min_lon));
        out.push(query(model, lat, lon::fold_deg(lon)));
    }
    // A class the model holds nothing of has no witness to look for.
    let held = [true, true, !model.interp_segments.is_empty()];
    let mut filled = [[0_usize; 3]; 3];
    for q in &out {
        tally(&mut filled, q);
    }
    // Anchors are drawn class first, uniformly over every class with any,
    // then uniformly within it: a draw over the pooled anchors would almost
    // never reach a small class (a few thousand interpolation segments
    // beside tens of millions of addresses). A filled class keeps its share,
    // since its anchors still witness other classes' categories.
    let pools = [
        model.addresses.len(),
        model.segments.len(),
        model.interp_segments.len(),
    ];
    let classes: Vec<usize> = (0..3).filter(|&c| pools[c] > 0).collect();
    let full = |filled: &[[usize; 3]; 3]| {
        (0..3).all(|c| !held[c] || filled[c].iter().all(|&n| n >= GEOCODE_WITNESS_QUOTA))
    };
    for _ in 0..GEOCODE_WITNESS_ATTEMPTS {
        if classes.is_empty() || full(&filled) {
            break;
        }
        #[allow(clippy::cast_possible_truncation)]
        let class = classes[(draw.next() % classes.len() as u64) as usize];
        #[allow(clippy::cast_possible_truncation)]
        let pick = (draw.next() % pools[class] as u64) as usize;
        let (lat, lon) = match class {
            0 => (model.addresses[pick].lat, model.addresses[pick].lon),
            1 => model.segments[pick].a,
            _ => {
                let s = model.interp_segments[pick];
                model.interp.sections[s.section as usize].nodes[usize::from(s.index)]
            }
        };
        let reach = draw.unit() * GEOCODE_WITNESS_REACH_M;
        let (lat, lon) = offset(lat, lon, reach, draw.unit() * std::f64::consts::TAU);
        let q = query(model, lat, lon);
        let wanted = |class: usize, c: Option<usize>| {
            held[class] && c.is_some_and(|c| filled[class][c] < GEOCODE_WITNESS_QUOTA)
        };
        if wanted(0, q.address.category())
            || wanted(1, q.street.category())
            || wanted(2, q.interpolation.category())
        {
            tally(&mut filled, &q);
            out.push(q);
        }
    }
    for class in 0..3 {
        if !held[class] {
            continue;
        }
        for (category, n) in CATEGORIES.iter().zip(filled[class]) {
            if n == 0 {
                return Err(Error::tool(format!(
                    "no {} query {category} was found in the input; the check cannot \
                     cover that path",
                    CLASSES[class]
                )));
            }
        }
    }
    // Admin witnesses: near outer and hole vertices, where containment,
    // holes and competing polygons are decided.
    let vertices = admin.witness_vertices();
    if !vertices.is_empty() {
        for _ in 0..GEOCODE_ADMIN_WITNESSES {
            #[allow(clippy::cast_possible_truncation)]
            let (lat, lon) = vertices[(draw.next() % vertices.len() as u64) as usize];
            let reach = draw.unit() * GEOCODE_ADMIN_WITNESS_REACH_M;
            let (lat, lon) = offset(lat, lon, reach, draw.unit() * std::f64::consts::TAU);
            out.push(query(model, lat, lon));
        }
    }
    // Overlap witnesses, after every other draw of this stream so the
    // queries before them do not move: points the model alone finds inside two areas of one
    // level, one of them certified larger.
    let (points, account) = admin.overlap_witnesses(&mut draw);
    for (lat, lon) in points {
        out.push(query(model, lat, lon));
    }
    // Seam witnesses after every other draw, from their own stream: an
    // input with nothing near the antimeridian appends none, so its query
    // set is what it was without this stage. Named queries stay last, where
    // `seam` finds them by position.
    let seam = seam_witnesses(model);
    let seam_found = seam.len();
    out.extend(seam);
    for &(lat, lon) in named {
        out.push(query(model, lat, lon));
    }
    Ok((out, account, seam_found))
}

/// Queries across the antimeridian from the model's anchors near it, each
/// kept only where the model reaches every candidate it permits in some
/// class across the antimeridian (`Query::seam`), so a kept witness is
/// certified before any answer is read. An anchor is an address point, a
/// street segment's endpoint or an interpolation node whose distance to
/// the meridian, along its parallel, is under the coarse radius; the query
/// is placed on the other side, at the anchor's latitude, no farther from
/// the meridian than the radius left over (and never past a quarter turn,
/// which near a pole the radius would exceed). An anchor on the meridian
/// itself proposes both sides, since either spelling may be stored. OSM
/// data is split at the meridian by convention, so the earlier stages
/// rarely land a query whose answer lies across it.
fn seam_witnesses(model: &Model) -> Vec<Query> {
    let meters_per_e7 = EARTH_RADIUS_M * (1e-7_f64).to_radians();
    #[allow(clippy::cast_precision_loss)]
    let to_meridian = |lat: i32, lon: i64| -> f64 {
        let cos = (f64::from(lat) * 1e-7).to_radians().cos();
        (lon::HALF_E7 - lon::fold_e7(lon).abs()) as f64 * meters_per_e7 * cos
    };
    // (latitude, the anchor's longitude is positive, meters to the meridian).
    let mut anchors: Vec<(i32, bool, f64)> = Vec::new();
    let mut consider = |lat: i32, lon: i64| {
        let d = to_meridian(lat, lon);
        if d < GEOCODE_COARSE_RADIUS_M {
            let folded = lon::fold_e7(lon);
            if folded == lon::HALF_E7 {
                anchors.push((lat, true, d));
                anchors.push((lat, false, d));
            } else {
                anchors.push((lat, folded > 0, d));
            }
        }
    };
    for a in &model.addresses {
        consider(a.lat, i64::from(a.lon));
    }
    for s in &model.segments {
        consider(s.a.0, i64::from(s.a.1));
        consider(s.b_lat, i64::from(s.a.1) + s.dlon);
    }
    for section in &model.interp.sections {
        for &(lat, lon) in &section.nodes {
            consider(lat, i64::from(lon));
        }
    }
    let mut out = Vec::new();
    if anchors.is_empty() {
        return out;
    }
    let mut draw = Draw(GEOCODE_SEAM_SEED);
    for _ in 0..GEOCODE_SEAM_ATTEMPTS {
        if out.len() >= GEOCODE_SEAM_WITNESSES {
            break;
        }
        #[allow(clippy::cast_possible_truncation)]
        let (lat, positive, d) = anchors[(draw.next() % anchors.len() as u64) as usize];
        let cos = (f64::from(lat) * 1e-7).to_radians().cos();
        // Degrees of longitude the leftover radius spans on the far side,
        // at most a quarter turn so the query stays in that hemisphere (a
        // pole's cosine is zero or a rounding above it).
        let reach_deg = if cos > 0.0 {
            ((GEOCODE_COARSE_RADIUS_M - d) / (meters_per_e7 * cos) * 1e-7).min(90.0)
        } else {
            90.0
        };
        let beyond_deg = draw.unit() * reach_deg;
        // A positive anchor's far side is the one spelled from -180.
        let lon_deg = if positive {
            -180.0 + beyond_deg
        } else {
            180.0 - beyond_deg
        };
        let q = query(model, f64::from(lat) * 1e-7, lon_deg);
        if q.seam.iter().any(|&s| s) {
            out.push(q);
        }
    }
    out
}

fn tally(filled: &mut [[usize; 3]; 3], q: &Query) {
    let categories = [
        q.address.category(),
        q.street.category(),
        q.interpolation.category(),
    ];
    for (class, c) in categories.into_iter().enumerate() {
        if let Some(c) = c {
            filled[class][c] += 1;
        }
    }
}

/// osmium's `tags-filter` of `pbf` by `filters` (keeping referenced
/// objects), then `add-locations-to-ways` as OPL; `keep_nodes` keeps the
/// untagged node records too.
fn located_opl(
    harness: &mut Harness,
    pbf: &Path,
    outdir: &Path,
    stem: &str,
    filters: &[&str],
    keep_nodes: bool,
) -> Result<std::path::PathBuf, Error> {
    let filtered = outdir.join(format!("{stem}-filtered.osm.pbf"));
    let ended = harness.reference(
        &ToolRun::osmium(format!("{stem}-filter.1"))
            .arg("tags-filter")
            .input(pbf, Origin::Other)
            .args(filters)
            .arg("-o")
            .output(&filtered)
            .arg("--overwrite"),
        &outdir.join(format!("osmium-{stem}-filter.stdout")),
    )?;
    harness.require_success(&ended, "osmium tags-filter")?;
    let opl = outdir.join(format!("{stem}-located.opl"));
    let ended = harness.reference(
        &ToolRun::osmium(format!("{stem}-locations.1"))
            .args(&["add-locations-to-ways", "--ignore-missing-nodes"])
            .args(if keep_nodes {
                &["--keep-untagged-nodes"][..]
            } else {
                &[]
            })
            .input(&filtered, Origin::Other)
            .args(&["-f", "opl", "-o"])
            .output(&opl)
            .arg("--overwrite"),
        &outdir.join(format!("osmium-{stem}-locations.stdout")),
    )?;
    harness.require_success(&ended, "osmium add-locations-to-ways")?;
    Ok(opl)
}

/// The admin model of osmium's decoding of the input's boundary relations.
///
/// The decoding keeps every node record (`located_opl` with `keep_nodes`),
/// and each is recorded, so the model tells a ref the input lacks (no
/// record) from one whose record carries no location. The decoding reads
/// sorted input (see `run`), so a ref osmium left unlocated is joined
/// against its record; only a file falsely claiming its sort order can
/// still store a node after its way.
fn admin_model(path: &Path) -> Result<admin::AdminModel, Error> {
    let file = std::fs::File::open(path)
        .map_err(|e| Error::Failed(format!("cannot open {}: {e}", path.display())))?;
    let mut ways: HashMap<i64, admin::Way> = HashMap::new();
    let mut node_records: admin::NodeRecords = HashMap::new();
    let mut relations = Vec::new();
    let mut previous = None;
    let mut lines = Lines::new(file);
    while let Some((n, line)) = lines.next_line(path)? {
        let at = |why: String| Error::Failed(format!("{} line {n}: {why}", path.display()));
        let record = parse_record(line).map_err(at)?;
        refuse_repeat(&mut previous, &record).map_err(Error::Tool)?;
        match record.kind {
            b'w' => {
                let id = record.id[1..]
                    .parse()
                    .map_err(|_| at(format!("way id {}", record.id)))?;
                ways.insert(
                    id,
                    admin::Way {
                        refs: record.refs,
                        nodes: record.nodes,
                    },
                );
            }
            b'n' => {
                let id = record.id[1..]
                    .parse()
                    .map_err(|_| at(format!("node id {}", record.id)))?;
                node_records.insert(id, record.location);
            }
            b'r' => relations.push(record.into_owned()),
            _ => {}
        }
    }
    admin::AdminModel::build(&relations, &ways, &node_records).map_err(Error::Tool)
}

/// The build of an index of `pbf` at `admin_tolerance` meters into `index`.
fn build_argv(pbf: &Path, index: &Path, admin_tolerance: f64, direct_io: bool) -> PbfArgv {
    PbfArgv::new("build-geocode-index")
        .input(pbf)
        .output_flag("--output-dir", index)
        .scratch()
        .arg("--search-radius")
        .arg(GEOCODE_FINE_RADIUS_M.to_string())
        .arg("--coarse-search-radius")
        .arg(GEOCODE_COARSE_RADIUS_M.to_string())
        .arg("--admin-tolerance")
        .arg(admin_tolerance.to_string())
        .arg_if(direct_io, "--direct-io")
}

/// `geocode-query` over `index`: one parsed answer per query, each echoing
/// its query.
fn answers(
    harness: &mut Harness,
    index: &Path,
    points: &Path,
    out: &Path,
    queries: &[Query],
) -> Result<Vec<Value>, Error> {
    let ended = harness.pbfhogg(
        PbfArgv::new("geocode-query").input(index).input(points),
        out,
    )?;
    harness.require_success(&ended, "pbfhogg geocode-query")?;
    let text = std::fs::read_to_string(out)
        .map_err(|e| Error::Failed(format!("pbfhogg answers are not readable text: {e}")))?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() != queries.len() {
        return Err(Error::Failed(format!(
            "pbfhogg geocode-query printed {} answers for {} queries",
            lines.len(),
            queries.len()
        )));
    }
    queries
        .iter()
        .zip(&lines)
        .map(|(q, line)| {
            let answer: Value = serde_json::from_str(line)
                .map_err(|e| Error::Failed(format!("answer to {}: not JSON: {e}", q.text)))?;
            if answer["lat"].as_f64() != Some(q.lat) || answer["lon"].as_f64() != Some(q.lon) {
                return Err(Error::Failed(format!(
                    "answer {line} does not echo its query {}",
                    q.text
                )));
            }
            Ok(answer)
        })
        .collect()
}

/// Judge the nearest-candidate classes, recording one verdict per class;
/// returns each class's passing seam count (see [`Query::seam`]).
fn judge_classes(
    harness: &mut Harness,
    model: &Model,
    queries: &[Query],
    answered: &[Value],
) -> [usize; 3] {
    let mut judged = [[0_usize; 3]; 3];
    let mut seam = [0_usize; 3];
    let mut mismatches: [Vec<String>; 3] = Default::default();
    for (q, answer) in queries.iter().zip(answered) {
        let class = |key: &str| {
            answer
                .get(key)
                .ok_or_else(|| format!("query {}: the answer has no {key} key", q.text))
        };
        let results = [
            class("address").and_then(|v| judge(&q.address, v)),
            class("street").and_then(|v| judge(&q.street, v)),
            class("interpolation").and_then(|v| judge(&q.interpolation, v)),
        ];
        for (class, result) in results.into_iter().enumerate() {
            match result {
                Ok(Some(c)) => {
                    judged[class][c] += 1;
                    if q.seam[class] {
                        seam[class] += 1;
                    }
                }
                Ok(None) => {}
                Err(why) => mismatches[class].push(format!("query {}: {why}", q.text)),
            }
        }
    }
    let absence_only = model.interp_segments.is_empty();
    for (class, name) in CLASSES.iter().enumerate() {
        let [fine, between, none] = judged[class];
        let wrong = &mismatches[class];
        harness.msg(&format!(
            "  {name}: {} judged ({fine} within the fine radius, {between} between the radii, \
             {none} beyond both), {} wrong; {} passing with {}{}",
            fine + between + none + wrong.len(),
            wrong.len(),
            seam[class],
            SEAM_LABELS[class],
            if class == 2 && absence_only && model.undecided_segments.is_empty() {
                "; the input holds no answering range, so only absence was judged"
            } else if class == 2 && absence_only {
                "; the input holds no range the model can certify as answering, so only \
                 absence was judged, away from the undecided ones"
            } else {
                ""
            }
        ));
        for why in wrong.iter().take(SHOWN_MISMATCHES) {
            harness.msg(&format!("    {why}"));
        }
        harness.record(
            &format!("geocode {name} answers vs the osmium-derived model"),
            Verdict::from_pass(wrong.is_empty()),
        );
    }
    seam
}

/// Both builds' admin expectations, tolerance 0 first, and the seam floor.
/// Every expectation is the model's, fixed before pbfhogg is asked, so the
/// floor is a precondition: a missing witness never masks a wrong answer,
/// and a wrong answer on a witness is a product failure.
fn expect_admin(
    harness: &mut Harness,
    admin: &admin::AdminModel,
    queries: &[Query],
    require_seam: bool,
) -> Result<[Vec<admin::AdminExpect>; 2], Error> {
    let exact = admin_expects(harness, admin, queries, GEOCODE_ADMIN_EXACT_BAND_M);
    let band = admin_expects(harness, admin, queries, admin::TOLERANCE_BAND_M);
    let certified = queries.iter().any(|q| q.seam.iter().any(|&s| s))
        || exact.iter().chain(&band).any(admin::AdminExpect::seam);
    if require_seam && !certified {
        return Err(Error::tool(
            "the query search found no judgment the model certifies across the antimeridian, \
             which this dataset is verified for; the check cannot cover that path",
        ));
    }
    Ok([exact, band])
}

/// The model's admin expectation of every query at `band_m`.
fn admin_expects(
    harness: &mut Harness,
    admin: &admin::AdminModel,
    queries: &[Query],
    band_m: f64,
) -> Vec<admin::AdminExpect> {
    harness.timed("admin expect", || {
        queries
            .iter()
            .map(|q| admin.expect(q.lat, q.lon, band_m))
            .collect()
    })
}

/// Judge one build's admin answers against `expects` (one per query),
/// recording its verdict; returns the passing seam counts (containing,
/// excluded by holes).
fn judge_admin(
    harness: &mut Harness,
    admin: &admin::AdminModel,
    queries: &[Query],
    expects: &[admin::AdminExpect],
    answered: &[Value],
    label: &str,
) -> Result<[usize; 2], Error> {
    let mut tally = admin::AdminTally::default();
    let mut wrong = Vec::new();
    harness.timed("admin judge", || {
        for ((q, expect), answer) in queries.iter().zip(expects).zip(answered) {
            let result = answer
                .get("admin")
                .ok_or_else(|| "the answer has no admin key".to_owned())
                .and_then(|v| admin.judge(expect, v, &mut tally));
            if let Err(why) = result {
                wrong.push(format!("query {}: {why}", q.text));
            }
        }
    });
    harness.msg(&format!(
        "  admin {label}: {} containing answers judged ({} among several containing areas, \
         {} of them with a competitor certified larger, {} with a certified unique least; \
         {} postal, {} with a country code), {} empty levels inside a polygon's box, {} \
         levels inside an owned hole, {} levels not judged, {} queries wrong; across the \
         antimeridian, {} passing containing answers with every permitted area holding the \
         query only at an image a turn away and {} passing empty levels with every excluding \
         hole doing so",
        tally.containing,
        tally.several,
        tally.ruled_out,
        tally.unique,
        tally.postal,
        tally.country_code,
        tally.empty_boxed,
        tally.in_owned_hole,
        tally.unjudged,
        wrong.len(),
        tally.seam_containing,
        tally.seam_hole,
    ));
    for why in wrong.iter().take(SHOWN_MISMATCHES) {
        harness.msg(&format!("    {why}"));
    }
    // A withheld relation is judged as absent, so an input whose every
    // boundary is withheld covers the absence path only; one the model
    // leaves unmodelled covers nothing.
    if admin.relations > admin.withheld && tally.containing == 0 && wrong.is_empty() {
        return Err(Error::tool(format!(
            "no admin answer {label} was judged containing; the check cannot cover that path"
        )));
    }
    harness.record(
        &format!("geocode admin answers {label} vs the osmium-derived model"),
        Verdict::from_pass(wrong.is_empty()),
    );
    Ok([tally.seam_containing, tally.seam_hole])
}

/// Build the index at the non-zero admin tolerance into `index` and at
/// tolerance 0 into `exact_index`. The two builds read only the input and
/// write disjoint directories, so they run as one launch group, settled
/// before either index is queried.
fn build_indexes(
    harness: &mut Harness,
    pbf: &Path,
    index: &Path,
    exact_index: &Path,
    direct_io: bool,
) -> Result<(), Error> {
    let builds = [(index, GEOCODE_ADMIN_TOLERANCE_M), (exact_index, 0.0)];
    let ended = harness.pbfhogg_group(
        builds
            .iter()
            .map(|(dir, tolerance)| {
                (
                    build_argv(pbf, dir, *tolerance, direct_io),
                    dir.with_extension("stdout"),
                )
            })
            .collect(),
    )?;
    for (ended, (_, tolerance)) in ended.iter().zip(&builds) {
        harness.require_success(
            ended,
            &format!("pbfhogg build-geocode-index --admin-tolerance {tolerance}"),
        )?;
    }
    Ok(())
}

/// Account for the admin model's unjudged boxes: a count per cause, and
/// the coarse ones by relation.
fn report_unmodelled(harness: &mut Harness, admin: &admin::AdminModel) {
    let of = |cause: admin::Unmodelled| {
        admin
            .unmodelled_why
            .iter()
            .filter(|(_, _, why)| *why == cause)
            .count()
    };
    harness.msg(&format!(
        "  unjudged boxes by cause: {} undecided lobes, {} undecided holes, {} \
         levels with an unlocated member node",
        of(admin::Unmodelled::UndecidedLobes),
        of(admin::Unmodelled::HoleClearance),
        of(admin::Unmodelled::Unlocated),
    ));
    // Every unmodelled relation makes its level unjudged across its box, so
    // name the coarse ones: a run says which relation a gap comes from.
    for ((id, level, why), (_, b)) in admin.unmodelled_why.iter().zip(&admin.unmodelled) {
        if *level <= 4 {
            #[allow(clippy::cast_precision_loss)]
            let deg = |v: i64| v as f64 * 1e-7;
            harness.msg(&format!(
                "    unmodelled level {level} {id} ({why:?}), box {:.4},{:.4} to {:.4},{:.4}",
                deg(b.0),
                deg(b.1),
                deg(b.2),
                deg(b.3),
            ));
        }
    }
}

/// Judge `pbf`. With `require_seam` (a dataset admitted for its antimeridian
/// data, see `SEAM_DATASETS` in main.rs), a query set in which the model
/// certifies no judgment across the antimeridian is a coverage error: the
/// search found no witness, which does not establish that none exists.
pub fn run(
    harness: &mut Harness,
    pbf: &Path,
    direct_io: bool,
    require_seam: bool,
) -> Result<Option<String>, Error> {
    let outdir = harness.subdir("geocode")?;
    harness.msg("=== verify geocode (address, street, interpolation and admin answers) ===");
    let judged = judge_input(harness, pbf, &outdir, direct_io, &[], require_seam)?;
    let [address, street, interpolation] = judged.seam;
    let [[exact_in, exact_hole], [band_in, band_hole]] = judged.admin_seam;
    Ok(Some(format!(
        "{} queries: every judged address, street and interpolation answer is the nearest \
         documented candidate in the osmium decoding of the input, or none beyond the radii, \
         and every judged admin level the least containing area of the modelled boundaries; \
         passing judgments whose every permitted candidate the model reached across the \
         antimeridian ({}): {address} address, {street} street, {interpolation} \
         interpolation, admin {exact_in} containing and {exact_hole} hole exclusions at \
         tolerance 0, {band_in} and {band_hole} outside the band",
        judged.queries.len(),
        if require_seam {
            "at least one certified judgment required of this dataset"
        } else {
            "an observation, no floor"
        }
    )))
}

/// What one input's judgement leaves for a caller to hold to its own
/// floors: the queries with the model's expectations, and each band's admin
/// expectation per query, at tolerance 0 first.
struct Judged {
    queries: Vec<Query>,
    /// pbfhogg's answers at the non-zero admin tolerance, one per query.
    answered: Vec<Value>,
    admin: admin::AdminModel,
    admin_expects: [Vec<admin::AdminExpect>; 2],
    /// Passing seam judgments per class (see [`Query::seam`]).
    seam: [usize; 3],
    /// Passing admin seam judgments per band, tolerance 0 first:
    /// containing answers, then hole exclusions.
    admin_seam: [[usize; 2]; 2],
}

/// Build both indexes of `pbf`, model its decodings, draw the queries (with
/// `named` last) and judge every class, recording one verdict per class and
/// per admin build. With `require_seam`, a query set holding no judgment the
/// model certifies across the antimeridian (any class, either admin build,
/// whichever stage drew it) is a coverage error.
fn judge_input(
    harness: &mut Harness,
    pbf: &Path,
    outdir: &Path,
    direct_io: bool,
    named: &[(f64, f64)],
    require_seam: bool,
) -> Result<Judged, Error> {
    let outdir = outdir.to_path_buf();
    let index = outdir.join("index");
    let exact_index = outdir.join("index-tolerance-0");
    build_indexes(harness, pbf, &index, &exact_index, direct_io)?;

    // osmium locates a way's refs as it passes the way, so on claimless input
    // a way stored before its nodes would come out unlocated though the
    // builder resolves it; the decodings read an osmium-sorted copy there.
    let order = InputOrder::of(harness, pbf, &outdir)?;
    let reference = order.reference_input.as_path();
    let geocode_opl = located_opl(
        harness,
        reference,
        &outdir,
        "geocode",
        &["nw/addr:housenumber", "w/highway", "w/addr:interpolation"],
        false,
    )?;
    let model = harness.timed("geocode model", || build_model(&geocode_opl))?;
    let admin_opl = located_opl(
        harness,
        reference,
        &outdir,
        "geocode-admin",
        &["r/boundary=administrative,postal_code"],
        true,
    )?;
    let admin = harness.timed("admin model", || admin_model(&admin_opl))?;
    harness.msg(&model_summary(&model, &admin));
    report_unmodelled(harness, &admin);
    let (queries, overlap, seam_found) =
        harness.timed("query draw", || queries(&model, &admin, named))?;
    harness.msg(&format!(
        "  same-level overlap search: {} pairs of one level with meeting boxes, {} seed \
         sites, {} witnesses kept inside two areas with one certified larger (the search \
         finds what it finds; it does not claim every overlap)\n  seam witness search: \
         {seam_found} queries kept across the antimeridian from anchors within the coarse \
         radius of it, each certified by the model before any answer is read",
        overlap.pairs, overlap.seeds, overlap.kept
    ));
    let points = outdir.join("points.txt");
    {
        let mut file = std::io::BufWriter::new(std::fs::File::create(&points)?);
        for q in &queries {
            writeln!(file, "{}", q.text)?;
        }
        file.flush()?;
    }
    harness.run.watch(&points)?;

    let [exact_expects, band_expects] = expect_admin(harness, &admin, &queries, require_seam)?;
    let answered = answers(
        harness,
        &index,
        &points,
        &outdir.join("pbfhogg-answers.jsonl"),
        &queries,
    )?;
    let seam = judge_classes(harness, &model, &queries, &answered);
    let exact = answers(
        harness,
        &exact_index,
        &points,
        &outdir.join("pbfhogg-answers-tolerance-0.jsonl"),
        &queries,
    )?;
    let exact_seam = judge_admin(
        harness,
        &admin,
        &queries,
        &exact_expects,
        &exact,
        "at --admin-tolerance 0",
    )?;
    let band_seam = judge_admin(
        harness,
        &admin,
        &queries,
        &band_expects,
        &answered,
        "outside the band of a non-zero --admin-tolerance",
    )?;
    Ok(Judged {
        queries,
        answered,
        admin,
        admin_expects: [exact_expects, band_expects],
        seam,
        admin_seam: [exact_seam, band_seam],
    })
}

/// Whether an answer is this candidate: the same record, at the candidate's
/// distance within the tolerance.
trait Candidate: std::fmt::Debug {
    type Answer: std::fmt::Debug;
    fn read(v: &Value) -> Result<(Self::Answer, f64), String>;
    fn is(&self, got: &Self::Answer) -> bool;
}

impl Candidate for Address {
    type Answer = Self;

    fn read(v: &Value) -> Result<(Self, f64), String> {
        read_address(v)
    }

    fn is(&self, other: &Self) -> bool {
        self == other
    }
}

impl Candidate for StreetAnswer {
    type Answer = Self;

    fn read(v: &Value) -> Result<(Self, f64), String> {
        read_street(v)
    }

    /// The name exactly; the nearest point within two decimicrodegrees, the
    /// truncation of a parameter two float paths compute a rounding apart,
    /// longitude measured the shorter way round (a snap a unit either side
    /// of the antimeridian is two spellings a unit apart).
    fn is(&self, other: &Self) -> bool {
        self.name == other.name
            && self.snap_lat.abs_diff(other.snap_lat) <= 2
            && lon::wrap_e7(self.snap_lon - other.snap_lon).abs() <= 2
    }
}

/// The one-line account of what the models hold.
fn model_summary(model: &Model, admin: &admin::AdminModel) -> String {
    let undecided = model.interp.undecided();
    format!(
        "  model: {} address points, {} street segments, {} interpolation ranges from {} \
         resolved ways ({} refused; {undecided} undecided by the minimum length), {} admin \
         polygons from {} boundary relations ({} withheld as incomplete, listing a way in both \
         roles or refused as topology, {} unjudged boxes of unmodelled relations and undecided \
         holes)",
        model.addresses.len(),
        model.segments.len(),
        model.interp.sections.len(),
        model.interp.resolved_ways,
        model.interp.refused_ways,
        admin.polygons.len(),
        admin.relations,
        admin.withheld,
        admin.unmodelled.len(),
    )
}

/// An interpolation answer as printed.
#[derive(Debug)]
struct InterpGot {
    street: Option<String>,
    place: Option<String>,
    house_number: u32,
}

impl Candidate for interp::InterpAnswer {
    type Answer = InterpGot;

    fn read(v: &Value) -> Result<(InterpGot, f64), String> {
        let house_number = field(v, "house_number")?
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("house_number is not a u32 in {v}"))?;
        Ok((
            InterpGot {
                street: optional(v, "street")?,
                place: optional(v, "place")?,
                house_number,
            },
            distance(v)?,
        ))
    }

    /// The street and place exactly, the number one its position allows.
    fn is(&self, got: &InterpGot) -> bool {
        self.street == got.street && self.place == got.place && self.allows(got.house_number)
    }
}

/// One class's answer against its expectation: the judged category, `None`
/// when not judged, or why it is wrong.
fn judge<T: Candidate>(expect: &Expect<T>, answer: &Value) -> Result<Option<usize>, String> {
    let category = expect.category();
    match (expect, answer.is_null()) {
        (Expect::Unjudged, _) => Ok(None),
        (Expect::None, true) => Ok(category),
        (Expect::None, false) => Err(format!("answered {answer}, expected nothing")),
        (Expect::Some(_, tied), true) => {
            Err(format!("answered nothing, expected {:?}", tied.first()))
        }
        (Expect::Some(_, tied), false) => {
            let (got, at) = T::read(answer)?;
            if tied
                .iter()
                .any(|(d, want)| want.is(&got) && (d - at).abs() <= TOL)
            {
                Ok(category)
            } else {
                Err(format!(
                    "answered {got:?} at {at} m, expected one of {} tied: {:?}",
                    tied.len(),
                    tied.first()
                ))
            }
        }
    }
}

/// The value at `key`, which the contract says is always present: a missing
/// key is a defect, never read as `null`.
fn field<'v>(v: &'v Value, key: &str) -> Result<&'v Value, String> {
    if !v.is_object() {
        return Err(format!("{v} is not an object"));
    }
    v.get(key).ok_or_else(|| format!("no {key} key in {v}"))
}

fn string(v: &Value, key: &str) -> Result<String, String> {
    field(v, key)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} is not a string in {v}"))
}

fn optional(v: &Value, key: &str) -> Result<Option<String>, String> {
    match field(v, key)? {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        other => Err(format!("{key} is {other}, not a string or null")),
    }
}

/// A decimicrodegree coordinate, within the geographic domain.
fn integer(v: &Value, key: &str) -> Result<i64, String> {
    field(v, key)?
        .as_i64()
        .filter(|n| n.unsigned_abs() <= 1_800_000_000)
        .ok_or_else(|| format!("{key} is not a coordinate in decimicrodegrees in {v}"))
}

fn distance(v: &Value) -> Result<f64, String> {
    field(v, "distance_m")?
        .as_f64()
        .filter(|d| d.is_finite() && *d >= 0.0)
        .ok_or_else(|| format!("distance_m is not a non-negative number in {v}"))
}

fn read_address(v: &Value) -> Result<(Address, f64), String> {
    let coord =
        |key| integer(v, key).and_then(|n| i32::try_from(n).map_err(|_| format!("{key} {n}")));
    Ok((
        Address {
            lat: coord("lat_e7")?,
            lon: coord("lon_e7")?,
            house_number: string(v, "house_number")?,
            street: optional(v, "street")?,
            place: optional(v, "place")?,
            postcode: optional(v, "postcode")?,
        },
        distance(v)?,
    ))
}

fn in_range(n: i64, lo: i64, hi: i64, key: &str) -> Result<i64, String> {
    if (lo..=hi).contains(&n) {
        Ok(n)
    } else {
        Err(format!("{key} {n} is outside {lo}..={hi}"))
    }
}

fn read_street(v: &Value) -> Result<(StreetAnswer, f64), String> {
    Ok((
        StreetAnswer {
            name: string(v, "name")?,
            snap_lat: integer(v, "snap_lat_e7")
                .and_then(|n| in_range(n, -900_000_000, 900_000_000, "snap_lat_e7"))?,
            // The documented spelling: the antimeridian is +180.
            snap_lon: integer(v, "snap_lon_e7")
                .and_then(|n| in_range(n, -lon::HALF_E7 + 1, lon::HALF_E7, "snap_lon_e7"))?,
        },
        distance(v)?,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn model(lines: &[&str]) -> Model {
        let mut m = Model::default();
        for line in lines {
            model_record(&mut m, &parse_record(line).unwrap()).unwrap();
        }
        m
    }

    #[test]
    fn the_documented_rules_select_addresses_and_streets() {
        let m = model(&[
            "n1 v1 Taddr:housenumber=1,addr:street=A%20%St x12.0 y55.0",
            "n2 v1 Taddr:housenumber=2,addr:street= x12.0 y55.0",
            "n3 v1 Taddr:housenumber=3,addr:place=P,addr:postcode= x12.0 y55.0",
            "n4 v1 T x12.0000001 y55.0000001",
            "w5 v1 Tbuilding=yes,addr:housenumber=5,addr:street=B \
             Nn1x12.0y55.0,n4x12.0000001y55.0000001,n1x12.0y55.0",
            "w6 v1 Thighway=residential,name=,addr:interpolation=all \
             Nn1x12.0y55.0,n4x12.0000001y55.0000001",
            "w7 v1 Thighway=footway,name=F Nn1x12.0y55.0,n4x12.0000001y55.0000001",
            "w8 v1 Thighway=primary Nn1x12.0y55.0,n4x12.0000001y55.0000001",
        ]);
        let numbers: Vec<&str> = m
            .addresses
            .iter()
            .map(|a| a.house_number.as_str())
            .collect();
        assert_eq!(numbers, ["1", "3", "5"]);
        assert_eq!(m.addresses[0].street.as_deref(), Some("A St"));
        assert_eq!(m.addresses[1].postcode, None);
        // The mean of 550000000, 550000001 and 550000000, truncated.
        assert_eq!(
            (m.addresses[2].lat, m.addresses[2].lon),
            (550_000_000, 120_000_000)
        );
        assert_eq!(m.names, [""]);
        assert_eq!(m.segments.len(), 1);
    }

    /// A range within rounding of the minimum length leaves a query it could
    /// answer unjudged, and changes nothing elsewhere.
    #[test]
    fn an_undecided_range_leaves_only_the_queries_it_could_answer_unjudged() {
        let mut m = model(&[
            "n1 v1 Taddr:housenumber=1,addr:street=P x0.0 y89.9999",
            "n2 v1 Taddr:housenumber=9,addr:street=P x0.0000001 y89.9999",
            "w3 v1 Taddr:interpolation=all,addr:street=P Nn1x0.0y89.9999,n2x0.0000001y89.9999",
            "n4 v1 Taddr:housenumber=1,addr:street=E x10.0 y0.0",
            "n5 v1 Taddr:housenumber=9,addr:street=E x10.001 y0.0",
            "w6 v1 Taddr:interpolation=all,addr:street=E Nn4x10.0y0.0,n5x10.001y0.0",
        ]);
        m.finish().unwrap();
        assert_eq!(m.interp.sections.len(), 2);
        assert_eq!(m.interp_segments.len(), 1);
        assert_eq!(m.undecided_segments.len(), 1);
        assert!(matches!(
            m.expect_interp(89.9999, 0.0),
            (Expect::Unjudged, false)
        ));
        assert!(matches!(
            m.expect_interp(0.0, 10.0005).0,
            Expect::Some(true, _)
        ));
        assert!(matches!(m.expect_interp(-45.0, -100.0).0, Expect::None));
    }

    #[test]
    fn an_unlocated_node_of_a_modelled_way_is_outside_the_domain() {
        let mut m = Model::default();
        let r = parse_record("w1 v1 Thighway=residential,name=A Nn1x12.0y55.0,n2xy").unwrap();
        crate::test_support::refused(
            model_record(&mut m, &r),
            "has no location, outside the compared domain",
        );
        let r = parse_record("w2 v1 Thighway=path,name=A Nn1x12.0y55.0,n2").unwrap();
        assert!(model_record(&mut m, &r).is_ok());
    }

    /// A segment is taken the shorter way round, and one of exactly half a
    /// turn is both half-world paths; a query across the antimeridian finds
    /// its candidates on the other side.
    #[test]
    fn segments_and_addresses_are_measured_the_shorter_way_round() {
        let m = model(&[
            "w3 v1 Thighway=residential,name=A Nn1x-100.0y0.0,n2x100.0y0.0",
            "w4 v1 Thighway=residential,name=B Nn3x0.0y10.0,n4x180.0y10.0",
            "n5 v1 Taddr:housenumber=5,addr:street=S x-180.0 y-17.0",
        ]);
        let dlons: Vec<i64> = m.segments.iter().map(|s| s.dlon).collect();
        assert_eq!(dlons, [-1_600_000_000, -1_800_000_000, 1_800_000_000]);
        let (Expect::Some(true, tied), true) = m.expect_address(-17.0, 179.9999) else {
            panic!("an address across the antimeridian is within the fine radius, wrapped");
        };
        assert_eq!(tied[0].1.lon, -1_800_000_000);
        let (Expect::Some(true, tied), true) = m.expect_street(0.0, 179.99995) else {
            panic!("a street across the antimeridian is within the fine radius, crossing");
        };
        assert_eq!(tied[0].1.name, "A");
        // A building across the antimeridian is placed beside it.
        assert_eq!(
            building_point(&[(0, 1_799_999_000), (0, -1_799_999_000), (0, 1_799_999_000)]),
            Ok(Some((0, 1_799_999_666)))
        );
        assert_eq!(building_point(&[(0, 0), (0, 1_800_000_000)]), Ok(None));
    }

    /// The seam flag is the model's operation: a segment wholly on one side
    /// reached from the other through a query image a turn away, a crossing
    /// segment, and a wrapped address delta all count; a query beside a
    /// segment on its own side, or a tie with one local candidate, does not.
    #[test]
    fn the_seam_flag_marks_candidates_reached_across_the_antimeridian() {
        let m = model(&[
            "w1 v1 Thighway=residential,name=East Nn1x-179.9999y-17.0,n2x-179.999y-17.0",
            "w2 v1 Thighway=residential,name=Home Nn3x12.0y55.0,n4x12.01y55.0",
            "n5 v1 Taddr:housenumber=1,addr:street=S x179.9999 y-17.0",
        ]);
        assert!(matches!(
            m.expect_street(-17.0, 179.9999),
            (Expect::Some(true, _), true)
        ));
        assert!(matches!(
            m.expect_street(55.0, 12.005),
            (Expect::Some(true, _), false)
        ));
        // The address on the query's own side is not wrapped.
        assert!(matches!(
            m.expect_address(-17.0, 179.9998),
            (Expect::Some(true, _), false)
        ));
        assert!(matches!(
            m.expect_address(-17.0, -179.9999),
            (Expect::Some(true, _), true)
        ));
        let found = [(10.0, 0), (10.0, 1)];
        assert!(matches!(expectation(&found, |i| i, |i| i == 0), (_, false)));
        assert!(matches!(expectation(&found, |i| i, |_| true), (_, true)));
        assert!(matches!(
            expectation(&[(GEOCODE_COARSE_RADIUS_M + 1.0, 0)], |i| i, |_| true),
            (Expect::None, false)
        ));
        assert!(matches!(
            expectation(&[(GEOCODE_COARSE_RADIUS_M, 0)], |i| i, |_| true),
            (Expect::Unjudged, false)
        ));
    }

    /// Seam witnesses lie across the meridian from their anchor, in the
    /// longitude domain even beside a pole, and an anchor stored at -180
    /// proposes the side spelled from +180 too.
    #[test]
    fn seam_witnesses_cross_from_either_spelling_and_stay_in_the_domain() {
        let m = model(&["n1 v1 Taddr:housenumber=1,addr:street=S x-180.0 y-17.0"]);
        let found = seam_witnesses(&m);
        assert!(!found.is_empty());
        assert!(found.iter().all(|q| q.seam[0]));
        assert!(
            found.iter().any(|q| q.lon > 0.0),
            "no witness from the +180 side"
        );
        let polar = model(&[
            "w1 v1 Thighway=residential,name=P Nn1x179.9y89.99999,n2x-179.9y89.99999",
            "n3 v1 Taddr:housenumber=3,addr:street=P x179.99999 y89.99999",
        ]);
        let found = seam_witnesses(&polar);
        assert!(!found.is_empty());
        for q in &found {
            assert!(
                (-180.0..=180.0).contains(&q.lon) && q.lon.abs() >= 90.0,
                "{}",
                q.text
            );
        }
        // Nothing near the meridian: no witness, so the query set is as before.
        assert!(
            seam_witnesses(&model(&[
                "n1 v1 Taddr:housenumber=1,addr:street=S x12.0 y55.0"
            ]))
            .is_empty()
        );
    }

    #[test]
    fn a_repeated_object_is_outside_the_domain() {
        let mut previous = None;
        for line in ["n42 v1 x1.0 y1.0", "w42 v1 Nn42", "w43 v1 Nn42"] {
            assert!(refuse_repeat(&mut previous, &parse_record(line).unwrap()).is_ok());
        }
        let r = parse_record("w43 v2 Nn42").unwrap();
        crate::test_support::refused(
            refuse_repeat(&mut previous, &r),
            "the decoding repeats this object",
        );
    }

    #[test]
    fn the_nearest_candidate_within_the_larger_radius_is_expected() {
        let m = model(&["w1 v1 Thighway=residential,name=A Nn1x12.0y55.0,n2x12.01y55.0"]);
        let (Expect::Some(true, tied), _) = m.expect_street(55.0, 12.005) else {
            panic!("a street through the query is within the fine radius");
        };
        assert!(tied[0].0 < 1e-6, "{tied:?}");
        assert!((tied[0].1.snap_lon - 120_050_000).abs() <= 1, "{tied:?}");
        // About 556 m north: beyond the fine radius, within the coarse one.
        assert!(matches!(
            m.expect_street(55.005, 12.005).0,
            Expect::Some(false, _)
        ));
        assert!(matches!(m.expect_street(55.05, 12.005).0, Expect::None));
        assert!(matches!(m.expect_address(55.0, 12.005).0, Expect::None));
    }

    #[test]
    fn a_candidate_on_the_coarse_radius_is_not_judged() {
        let found = [(GEOCODE_COARSE_RADIUS_M, 0)];
        assert!(matches!(
            expectation(&found, |_| (), |_| true).0,
            Expect::Unjudged
        ));
        let found = [(10.0, 0), (10.0 + TOL / 2.0, 1), (11.0, 2)];
        let (Expect::Some(true, tied), _) = expectation(&found, |i| i, |_| false) else {
            panic!("within the fine radius");
        };
        assert_eq!(tied.iter().map(|t| t.1).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn an_answer_must_be_one_tied_candidate_in_every_field() {
        let want = StreetAnswer {
            name: "A".into(),
            snap_lat: 10,
            snap_lon: 20,
        };
        let expect = Expect::Some(true, vec![(5.0, want)]);
        let answer = |name: &str, lon: i64, d: f64| serde_json::json!({"name": name, "snap_lat_e7": 10, "snap_lon_e7": lon, "distance_m": d});
        assert_eq!(judge(&expect, &answer("A", 21, 5.0)), Ok(Some(0)));
        crate::test_support::refused(
            judge(&expect, &answer("B", 20, 5.0)),
            "answered StreetAnswer { name: \"B\"",
        );
        crate::test_support::refused(
            judge(&expect, &answer("A", 30, 5.0)),
            "snap_lon: 30 } at 5 m",
        );
        crate::test_support::refused(judge(&expect, &answer("A", 20, 5.1)), "at 5.1 m, expected");
        crate::test_support::refused(judge(&expect, &Value::Null), "answered nothing, expected");
        crate::test_support::refused(
            judge(&expect, &answer("A", 20, -0.00005)),
            "distance_m is not a non-negative number",
        );
        let partial = serde_json::json!({"name": "A", "snap_lat_e7": 10, "snap_lon_e7": 20});
        // A missing key is no answer.
        crate::test_support::refused(judge(&expect, &partial), "no distance_m key");
        crate::test_support::refused(
            judge::<StreetAnswer>(&Expect::None, &answer("A", 20, 5.0)),
            "expected nothing",
        );
        assert_eq!(
            judge::<StreetAnswer>(&Expect::None, &Value::Null),
            Ok(Some(2))
        );
    }
}
