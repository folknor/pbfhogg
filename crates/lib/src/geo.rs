//! Shared geometry primitives for spatial operations.
//!
//! Extracted from `commands/extract.rs` and extended with distance functions,
//! polygon simplification, and ring assembly for the geocode index builder.

use std::f64::consts::PI;

#[cfg(any(feature = "subset", feature = "geojson"))]
use crate::coord_fmt::deg_to_e7;
use crate::coord_fmt::e7_to_deg;

/// A geographic bounding box in WGS84 degrees.
///
/// It parses from text of the form `min_lon,min_lat,max_lon,max_lat`:
///
/// ```rust
/// use pbfhogg::geo::Bbox;
///
/// let copenhagen: Bbox = "12.4,55.6,12.7,55.8".parse()?;
/// assert_eq!(copenhagen, Bbox::try_new(12.4, 55.6, 12.7, 55.8)?);
/// # Ok::<(), pbfhogg::Error>(())
/// ```
///
/// Each value must parse as an `f64` that [`try_new`](Self::try_new)
/// accepts, spaces around it ignored. Each edge is then rounded on its own,
/// from its decimal digits, to the nearest 10^-7 degree, the unit
/// coordinates commonly have in a PBF; a tie goes away from zero. So two
/// edges less than that apart can become equal, which `try_new` refuses.
/// Other text is an
/// [`InvalidArgument`](crate::ErrorKind::InvalidArgument).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bbox {
    /// The western edge.
    pub min_lon: f64,
    /// The southern edge.
    pub min_lat: f64,
    /// The eastern edge.
    pub max_lon: f64,
    /// The northern edge.
    pub max_lat: f64,
}

impl std::str::FromStr for Bbox {
    type Err = crate::Error;

    // The messages show the bad input value, which is more useful to users
    // than the underlying ParseFloatError ("invalid float literal").
    fn from_str(text: &str) -> crate::Result<Self> {
        use crate::error::Error;
        let parts: Vec<&str> = text.split(',').collect();
        let &[min_lon, min_lat, max_lon, max_lat] = parts.as_slice() else {
            return Err(Error::invalid_argument(format!(
                "bbox must have 4 comma-separated values, got {}",
                parts.len()
            )));
        };
        let number = |name: &str, token: &str| {
            token
                .trim()
                .parse::<f64>()
                .map_err(|_| Error::invalid_argument(format!("invalid {name}: {token}")))
        };
        Self::try_new(
            number("min_lon", min_lon)?,
            number("min_lat", min_lat)?,
            number("max_lon", max_lon)?,
            number("max_lat", max_lat)?,
        )?
        .quantized_from_tokens([min_lon, min_lat, max_lon, max_lat])
        .ok_or_else(|| Error::invalid_argument(format!("bbox is not four decimal numbers: {text}")))
    }
}

impl Bbox {
    /// Construct a finite, ordered bounding box within the WGS84 domain.
    ///
    /// # Errors
    ///
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) for a value
    /// that is not finite or lies outside the world, and for a minimum that
    /// is not below its maximum.
    pub fn try_new(min_lon: f64, min_lat: f64, max_lon: f64, max_lat: f64) -> crate::Result<Self> {
        use crate::error::Error;
        // Domain checks precede ordering: ordered values outside WGS84 are still
        // invalid, even when an integer conversion could clamp them into range.
        // The caller supplied these numbers, so a bad one is an invalid argument.
        for (name, value) in [("min_lat", min_lat), ("max_lat", max_lat)] {
            crate::coord_pack::validate_lat(name, value).map_err(Error::invalid_argument_from)?;
        }
        for (name, value) in [("min_lon", min_lon), ("max_lon", max_lon)] {
            crate::coord_pack::validate_lon(name, value).map_err(Error::invalid_argument_from)?;
        }
        if min_lon >= max_lon {
            return Err(Error::invalid_argument(format!(
                "min_lon ({min_lon}) must be less than max_lon ({max_lon})"
            )));
        }
        if min_lat >= max_lat {
            return Err(Error::invalid_argument(format!(
                "min_lat ({min_lat}) must be less than max_lat ({max_lat})"
            )));
        }
        Ok(Self {
            min_lon,
            min_lat,
            max_lon,
            max_lat,
        })
    }

    /// Check a box whose fields were set one by one. The operations that take a
    /// box do this before they open their input.
    ///
    /// Equal edges are fine, unlike in [`try_new`](Self::try_new): the edges of
    /// a box read from text can become equal when they are rounded.
    ///
    /// # Errors
    ///
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) for an edge that
    /// is not finite or lies outside the world, and for a minimum above its
    /// maximum.
    pub fn validate(&self) -> crate::Result<()> {
        use crate::error::Error;
        for (name, value) in [("min_lat", self.min_lat), ("max_lat", self.max_lat)] {
            crate::coord_pack::validate_lat(name, value).map_err(Error::invalid_argument_from)?;
        }
        for (name, value) in [("min_lon", self.min_lon), ("max_lon", self.max_lon)] {
            crate::coord_pack::validate_lon(name, value).map_err(Error::invalid_argument_from)?;
        }
        if self.min_lon > self.max_lon || self.min_lat > self.max_lat {
            return Err(Error::invalid_argument(format!(
                "bbox edges are inverted: lon {}..{}, lat {}..{}",
                self.min_lon, self.max_lon, self.min_lat, self.max_lat
            )));
        }
        Ok(())
    }

    /// Returns `true` if the point (lat, lon) in degrees falls within this bbox.
    ///
    /// Membership is decided in decimicrodegrees, the unit PBF stores: the
    /// point and every edge are each quantized by [`quantize_f64`] and the
    /// integer box is inclusive on all four sides, so this agrees point for
    /// point with [`BboxInt::inside_bbox`]. A nonfinite or unrepresentable
    /// point is outside.
    #[cfg(any(feature = "geojson", all(feature = "subset", test)))]
    pub(crate) fn contains(&self, lat: f64, lon: f64) -> bool {
        match (quantize_f64(lat), quantize_f64(lon)) {
            (Some(lat), Some(lon)) => BboxInt::inside_bbox(self).contains(lat, lon),
            _ => false,
        }
    }

    /// This box with each edge replaced by the decimal its text token
    /// quantizes to (see [`quantize_decimal_text`]), stored as that
    /// decimicrodegree over `1e7`. `None` when a token is not a decimal
    /// number.
    ///
    /// For a box parsed from text, call after [`Self::try_new`] has validated
    /// the f64 values the same tokens parse to, so a refusal names what the
    /// user typed. The result is built directly rather than through
    /// `try_new`: two distinct edges may quantize to the same column, which is
    /// a valid one-column box. The stored f64 is `q / 1e7`, whose exact value
    /// lies far inside the half-unit band, so [`quantize_f64`] maps it back
    /// to `q` and every consumer derives the same integer box.
    pub(crate) fn quantized_from_tokens(&self, tokens: [&str; 4]) -> Option<Self> {
        let [min_lon, min_lat, max_lon, max_lat] = tokens.map(quantize_decimal_text);
        Some(Self {
            min_lon: crate::coord_fmt::from_decimicro(min_lon?),
            min_lat: crate::coord_fmt::from_decimicro(min_lat?),
            max_lon: crate::coord_fmt::from_decimicro(max_lon?),
            max_lat: crate::coord_fmt::from_decimicro(max_lat?),
        })
    }
}

/// Width of the band around a half-unit in which [`quantize_f64`] stops
/// trusting the scaled product and decides from the exact binary value.
///
/// For any f64 coordinate in the WGS84 domain, `v * 1e7` computed in f64
/// differs from the exact product by under 1.2e-7 units (half an ulp at
/// 1.8e9), so outside this band the product rounds the way the exact value
/// does. A numeric proof constant, not a tunable.
#[cfg(any(feature = "subset", feature = "geojson"))]
const HALF_STEP_BAND: f64 = 1e-6;

/// The decimicrodegree an f64 coordinate quantizes to: the exact binary value
/// of `v`, times `1e7`, rounded half away from zero. `None` when `v` is
/// nonfinite or the result does not fit an `i32`.
///
/// This is the one f64-to-decimicrodegree conversion spatial membership uses,
/// for box edges and for f64 points alike. An f64 derived from a stored
/// decimicrodegree (by either `e7 * 1e-7` or `e7 / 1e7`) quantizes back to
/// that integer, so a PBF point keeps its own column. Half away from zero is
/// the rule libosmium applies to decimal text, so a decimal edge typed with at
/// most seven decimals selects the same column under both tools.
#[cfg(any(feature = "subset", feature = "geojson"))]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(crate) fn quantize_f64(v: f64) -> Option<i32> {
    if !v.is_finite() {
        return None;
    }
    let magnitude = deg_to_e7(v).abs();
    if magnitude > f64::from(i32::MAX) + 1.0 {
        return None;
    }
    let floor = magnitude.floor();
    let frac = magnitude - floor;
    let k = floor as i64;
    let rounded = if (frac - 0.5).abs() > HALF_STEP_BAND {
        if frac > 0.5 { k + 1 } else { k }
    } else if exact_at_least_half(v.abs(), k as u64) {
        k + 1
    } else {
        k
    };
    let signed = if v < 0.0 { -rounded } else { rounded };
    i32::try_from(signed).ok()
}

/// Whether the exact binary value `a` (nonnegative, finite) times `1e7` is at
/// least `k + 0.5`, decided without rounding: with `a = m * 2^e`, compare
/// `m * 2e7` against `(2k + 1) * 2^-e`.
///
/// Only reached inside [`HALF_STEP_BAND`], where `a * 1e7 >= ~0.5`, so
/// `a >= ~5e-8` and `-e <= 78`: both sides fit a `u128`. A shift that would
/// not fit means `a` is far below any half-unit.
#[cfg(any(feature = "subset", feature = "geojson"))]
#[allow(clippy::cast_possible_truncation)]
fn exact_at_least_half(a: f64, k: u64) -> bool {
    let bits = a.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    let (m, e) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1_u64 << 52), exponent - 1075)
    };
    let half = u128::from(2 * k + 1);
    let lhs = u128::from(m) * 20_000_000;
    if e >= 0 {
        // An integral value, so the product is an integer and never inside
        // the band; answered for completeness. Every coordinate-sized
        // integral f64 has `e <= 0`, so the shift is small.
        return (lhs << e.unsigned_abs().min(32)) >= half;
    }
    let shift = e.unsigned_abs();
    if shift > 94 {
        return false;
    }
    lhs >= half << shift
}

/// The decimicrodegree a decimal text token quantizes to, rounding the exact
/// decimal value half away from zero. `None` when the token is not a decimal
/// number (Rust's float grammar without `inf` and `nan`: optional sign,
/// digits with an optional point, optional exponent) or the result does not
/// fit an `i32`.
///
/// For a plain decimal this is what libosmium's coordinate parser computes.
/// It differs only for an exponent spelling whose mantissa carries digits past
/// the eighth decimal: libosmium truncates the mantissa there before applying
/// the exponent, this rounds the exact value.
pub(crate) fn quantize_decimal_text(token: &str) -> Option<i32> {
    let s = token.trim();
    let (negative, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let cap = i64::try_from(s.len()).ok()?.saturating_add(20);
    let (mantissa, exponent) = match s.find(['e', 'E']) {
        Some(at) => (&s[..at], parse_exponent(&s[at + 1..], cap)?),
        None => (s, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part
        .bytes()
        .chain(frac_part.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    // value = digits * 10^(exponent - frac_len); scaled by 1e7.
    let digits: Vec<u8> = int_part
        .bytes()
        .chain(frac_part.bytes())
        .map(|b| b - b'0')
        .skip_while(|&d| d == 0)
        .collect();
    let frac_len = i64::try_from(frac_part.len()).ok()?;
    let scale = exponent - frac_len + 7;
    let len = i64::try_from(digits.len()).ok()?;
    let magnitude: u64 = if digits.is_empty() {
        0
    } else if scale >= 0 {
        if len + scale > 10 {
            return None;
        }
        let mut q = digits_value(&digits);
        for _ in 0..scale {
            q *= 10;
        }
        q
    } else {
        let keep = len + scale;
        if keep < 0 {
            0
        } else {
            let keep = usize::try_from(keep).ok()?;
            if keep > 10 {
                return None;
            }
            let round_up = digits.get(keep).is_some_and(|&d| d >= 5);
            digits_value(&digits[..keep]) + u64::from(round_up)
        }
    };
    let magnitude = i64::try_from(magnitude).ok()?;
    i32::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// Decimal value of at most ten digits.
fn digits_value(digits: &[u8]) -> u64 {
    digits.iter().fold(0_u64, |acc, &d| acc * 10 + u64::from(d))
}

/// A decimal exponent, saturated at `cap` in magnitude so an absurd exponent
/// still means "zero" or "out of range" rather than "not a number".
///
/// The caller derives `cap` from the token's length: a mantissa of `n`
/// characters shifts the scale by at most `n`, so an exponent saturated past
/// `n + 20` can never be cancelled back into the ten-digit window, and the
/// saturated value decides exactly as the true one would. A fixed cap does
/// not: `1` followed by more zeros than the cap, then `e-` that many, is
/// exactly `1` but would read as `10`.
fn parse_exponent(s: &str, cap: i64) -> Option<i64> {
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = digits
        .bytes()
        .fold(0_i64, |acc, b| (acc * 10 + i64::from(b - b'0')).min(cap));
    Some(if negative { -value } else { value })
}

/// Integer bounding box in decimicrodegrees.
#[cfg(any(feature = "subset", feature = "geojson"))]
pub(crate) struct BboxInt {
    pub(crate) min_lon: i32,
    pub(crate) min_lat: i32,
    pub(crate) max_lon: i32,
    pub(crate) max_lat: i32,
}

#[cfg(any(feature = "subset", feature = "geojson"))]
impl BboxInt {
    /// Conservative integer bounds: a strict superset of [`Self::inside_bbox`],
    /// widened by one decimicrodegree on each side. Use for blob-level
    /// candidate selection and as a polygon prefilter, where a false positive
    /// costs work and a false negative loses data. Never for bbox point
    /// membership.
    #[cfg_attr(not(feature = "commands"), allow(dead_code))]
    pub(crate) fn from_bbox(bbox: &Bbox) -> Self {
        let inside = Self::inside_bbox(bbox);
        Self {
            min_lon: inside.min_lon.saturating_sub(1),
            min_lat: inside.min_lat.saturating_sub(1),
            max_lon: inside.max_lon.saturating_add(1),
            max_lat: inside.max_lat.saturating_add(1),
        }
    }

    /// Exact integer bounds: each edge quantized by [`quantize_f64`], so an
    /// edge typed as a decimal selects the column that decimal names, and the
    /// box is inclusive on all four sides, as osmium's is. `contains` on this
    /// box agrees point for point with [`Bbox::contains`]. Use for point
    /// membership, columnar classification, and for proving that a raw blob
    /// can be passed through untouched.
    ///
    /// An edge that cannot be quantized (only reachable through a `Bbox`
    /// built field by field, since [`Bbox::try_new`] refuses nonfinite and
    /// out-of-domain values) yields an empty box.
    pub(crate) fn inside_bbox(bbox: &Bbox) -> Self {
        match (
            quantize_f64(bbox.min_lon),
            quantize_f64(bbox.min_lat),
            quantize_f64(bbox.max_lon),
            quantize_f64(bbox.max_lat),
        ) {
            (Some(min_lon), Some(min_lat), Some(max_lon), Some(max_lat)) => Self {
                min_lon,
                min_lat,
                max_lon,
                max_lat,
            },
            _ => Self {
                min_lon: i32::MAX,
                min_lat: i32::MAX,
                max_lon: i32::MIN,
                max_lat: i32::MIN,
            },
        }
    }

    /// Return whether a decimicrodegree point is inside the box.
    pub(crate) fn contains(&self, lat: i32, lon: i32) -> bool {
        lat >= self.min_lat && lat <= self.max_lat && lon >= self.min_lon && lon <= self.max_lon
    }
}

/// Mean Earth radius in meters (WGS84 volumetric mean).
pub const EARTH_RADIUS_M: f64 = 6_371_008.8;

// ---------------------------------------------------------------------------
// Point-in-polygon (ray casting)
// ---------------------------------------------------------------------------

/// Ray-casting point-in-polygon test.
///
/// Coordinates are `(x, y)` = `(longitude, latitude)` in degrees.
/// Each crossing toggles membership, so accepted self-intersecting rings use
/// the even-odd interpretation; this function does not decide whether a ring
/// is geometrically simple. An f64 test with no vertex or edge rule, for the
/// geocode index's admin rings. `extract` does not use it: its polygon
/// regions follow osmium's integer rule (`subset::Polygon`).
/// Returns `false` for rings with fewer than 3 vertices.
pub fn point_in_ring(px: f64, py: f64, ring: &[(f64, f64)]) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        inside ^= ray_crosses_ring_edge(px, py, ring[i], ring[j]);
        j = i;
    }
    inside
}

/// One crossing of the ray cast by [`point_in_ring`]. The edge ends at
/// `current`, which anchors the interpolation in the crossing expression.
///
/// The anchor follows the ring's direction, so two rings sharing an edge
/// but running it opposite ways (two holes splitting one area) round its
/// intercept differently, and a point within that rounding of the shared
/// edge can fall in neither. Anchoring at the lower-latitude end would make
/// the two intercepts identical, but this expression, rounding included, is
/// the predicate a geocode index's admin cover is stated over (ADR-0029), so
/// changing it is a format change; the difference stays inside the
/// rounding every edge's intercept already has.
#[inline]
pub(crate) fn ray_crosses_ring_edge(
    px: f64,
    py: f64,
    (xi, yi): (f64, f64),
    (xj, yj): (f64, f64),
) -> bool {
    ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi)
}

/// Point-in-ring that handles rings crossing the antimeridian (±180° longitude).
///
/// The ring is tested in the frame `pip_ring_frame` returns: as given when
/// no edge spans more than 180 degrees of longitude, otherwise with its
/// longitudes unwrapped, and then at `px`, `px + 360` and `px - 360`. The
/// planar edges of that frame (with [`point_in_ring`]'s implicit closing edge
/// from the last vertex to the first) are the boundary this predicate has,
/// together with the antimeridian itself for an unwrapped ring: the three
/// retries are not periodic, so the answer can change across +/-180 where no
/// edge runs. The geocode builder covers exactly that boundary.
///
/// For a ring winding round a pole the unwrapped ring does not close, and
/// the closing edge runs one turn of longitude per winding at the first
/// vertex's latitude, so the answer depends on which vertex the ring starts
/// at; a ring whose unwrapped longitudes span a full turn or more can depend
/// on it too, and so can an unwrapped ring with an edge of exactly half a
/// turn. The geocode builder stores none of these, nor any ring with a
/// half-turn edge.
///
/// Coordinates are expected to be finite degrees in the WGS84 domain. Outside
/// it the answer is unspecified, but the call always returns; the same holds
/// for [`point_in_polygon`] and [`simplify_ring`].
pub fn point_in_ring_with_antimeridian(px: f64, py: f64, ring: &[(f64, f64)]) -> bool {
    match pip_ring_frame(ring) {
        std::borrow::Cow::Borrowed(raw) => point_in_ring(px, py, raw),
        std::borrow::Cow::Owned(unwrapped) => {
            point_in_ring(px, py, &unwrapped)
                || point_in_ring(px + 360.0, py, &unwrapped)
                || point_in_ring(px - 360.0, py, &unwrapped)
        }
    }
}

/// The ring as [`point_in_ring_with_antimeridian`] tests it: borrowed and
/// unchanged when [`ring_crosses_antimeridian`] is false, otherwise an owned
/// copy with continuous longitudes. An owned frame means the predicate also
/// retries the point at +/-360 degrees.
pub(crate) fn pip_ring_frame(ring: &[(f64, f64)]) -> std::borrow::Cow<'_, [(f64, f64)]> {
    if ring_crosses_antimeridian(ring) {
        std::borrow::Cow::Owned(unwrap_ring_longitudes(ring))
    } else {
        std::borrow::Cow::Borrowed(ring)
    }
}

/// Test if a point is inside a polygon with holes.
///
/// `exterior` is the outer ring (must contain the point).
/// `holes` are inner rings (must NOT contain the point).
/// Coordinates are `(longitude, latitude)` in degrees, finite and in the
/// WGS84 domain; outside it the answer is unspecified but the call returns.
pub fn point_in_polygon(
    px: f64,
    py: f64,
    exterior: &[(f64, f64)],
    holes: &[&[(f64, f64)]],
) -> bool {
    point_in_polygon_rings(px, py, exterior, holes.iter().copied())
}

/// The one implementation behind [`point_in_polygon`], taking holes as any
/// iterator of borrowed slices so callers holding `Vec<Vec<_>>` holes need
/// no temporary `Vec<&[_]>`. Crate-private so the public surface keeps one
/// name for the operation.
pub(crate) fn point_in_polygon_rings<'a>(
    px: f64,
    py: f64,
    exterior: &[(f64, f64)],
    holes: impl IntoIterator<Item = &'a [(f64, f64)]>,
) -> bool {
    if !point_in_ring_with_antimeridian(px, py, exterior) {
        return false;
    }
    !holes
        .into_iter()
        .any(|hole| point_in_ring_with_antimeridian(px, py, hole))
}

/// Detect whether any ring segment crosses the antimeridian.
pub fn ring_crosses_antimeridian(ring: &[(f64, f64)]) -> bool {
    if ring.len() < 2 {
        return false;
    }
    ring.windows(2)
        .any(|segment| (segment[1].0 - segment[0].0).abs() > 180.0)
        || (ring[ring.len() - 1].0 - ring[0].0).abs() > 180.0
}

/// Largest absolute longitude, in degrees, for which a ring is unwrapped by
/// the shift-by-a-turn loops. It covers every longitude an `i32`
/// decimicrodegree value can spell (about 214.75 degrees), so every ring a
/// geocode index stores is eligible for them; each ring the builder
/// publishes keeps the exact frame its cover was computed in (ADR-0022),
/// as `unwrap_ring_longitudes` explains.
const UNWRAP_LOOP_LON_LIMIT_DEG: f64 = 215.0;

/// Unwrap longitudes into a continuous sequence to avoid the ±180° discontinuity.
///
/// Two paths. When every longitude of the ring is within
/// [`UNWRAP_LOOP_LON_LIMIT_DEG`], and while the previous unwrapped longitude
/// is within `tunables::ADMIN_FRAME_MAX_ABS_LONGITUDE_DEG`, the loops below
/// shift each vertex a turn at a time, re-testing the rounded difference
/// after every shift. That exact rounding sequence is the frame stored
/// indexes were built against, and a closed form does not reproduce it (a
/// difference that rounds to exactly -540 takes one closed-form turn but two
/// loop turns), so it is kept verbatim. Every ring the geocode builder
/// publishes stays inside that frame bound (it fails the build otherwise),
/// so by induction from the first vertex each such ring takes the loops at
/// every vertex and keeps its exact frame. The bound also caps the loops at
/// a few hundred shifts per vertex, so a ring winding round a pole many
/// times costs time linear in its length, not in its winding.
///
/// Past the bound, and for any ring with a non-finite or far out-of-range
/// longitude (reachable only through the public `geo` functions, whose
/// results are unspecified there), each vertex takes a closed-form turn
/// count instead. The loops would never finish on such a ring: subtracting
/// 360 leaves infinity, or `1e308`, unchanged.
fn unwrap_ring_longitudes(ring: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(ring.len());
    if ring.is_empty() {
        return out;
    }
    let looped = ring
        .iter()
        .all(|&(lon, _)| lon.abs() <= UNWRAP_LOOP_LON_LIMIT_DEG);

    let (first_lon, first_lat) = ring[0];
    out.push((first_lon, first_lat));
    let mut prev_unwrapped_lon = first_lon;

    for &(lon, lat) in &ring[1..] {
        let adjusted = if looped
            && prev_unwrapped_lon.abs() <= crate::tunables::ADMIN_FRAME_MAX_ABS_LONGITUDE_DEG
        {
            let mut adjusted = lon;
            while adjusted - prev_unwrapped_lon > 180.0 {
                adjusted -= 360.0;
            }
            while adjusted - prev_unwrapped_lon < -180.0 {
                adjusted += 360.0;
            }
            adjusted
        } else {
            // Bounded arithmetic; NaN differences fail both tests and keep
            // the raw longitude, as the loops' comparisons did.
            let d = lon - prev_unwrapped_lon;
            if d > 180.0 {
                lon - 360.0 * ((d - 180.0) / 360.0).ceil()
            } else if d < -180.0 {
                lon + 360.0 * ((-180.0 - d) / 360.0).ceil()
            } else {
                lon
            }
        };
        out.push((adjusted, lat));
        prev_unwrapped_lon = adjusted;
    }

    out
}

// ---------------------------------------------------------------------------
// Distance calculations (cos projection approximation)
// ---------------------------------------------------------------------------

/// Approximate squared distance between two points using the cos projection formula.
///
/// Input coordinates are in radians. `cos_lat` is `cos(query_latitude)`,
/// precomputed once per query. Returns radians². Multiply by `EARTH_RADIUS_M²`
/// for meters².
#[inline]
pub fn approx_distance_sq(
    lat1_rad: f64,
    lon1_rad: f64,
    lat2_rad: f64,
    lon2_rad: f64,
    cos_lat: f64,
) -> f64 {
    let dlat = lat2_rad - lat1_rad;
    let dlon = wrapped_longitude_delta(lon2_rad - lon1_rad);
    dlat * dlat + dlon * dlon * cos_lat * cos_lat
}

/// Normalize a longitude delta in radians to the shortest path across the
/// antimeridian. Inputs produced from legal longitudes are at most 2 PI apart,
/// but `rem_euclid` also keeps this total for larger finite inputs.
#[inline]
pub(crate) fn wrapped_longitude_delta(delta: f64) -> f64 {
    (delta + PI).rem_euclid(2.0 * PI) - PI
}

/// One full turn of longitude in decimicrodegrees (10⁻⁷ degrees).
pub const LON_FULL_TURN_E7: i64 = 3_600_000_000;

/// Shortest-path longitude delta in decimicrodegrees.
///
/// The radian twin of this is [`point_to_segment_distance_sq`]'s internal
/// unwrapping. Any caller that interpolates along a segment in the E7 domain
/// must unwrap with this first, otherwise a segment spanning ±180° is
/// interpolated the long way around the globe. The two agree except at an
/// exact half turn, where this one is always west and the radian one
/// follows rounding; a caller needing both to agree frames the segment from
/// this delta and calls [`point_to_framed_segment_distance_sq`].
///
/// Total over `i64`, in `[-180°, +180°)`: the delta is reduced modulo a
/// turn before any half turn is subtracted, so no step can overflow.
#[inline]
pub fn wrapped_longitude_delta_e7(delta_e7: i64) -> i64 {
    let r = delta_e7.rem_euclid(LON_FULL_TURN_E7);
    if r >= LON_FULL_TURN_E7 / 2 {
        r - LON_FULL_TURN_E7
    } else {
        r
    }
}

/// Fold an unwrapped longitude in decimicrodegrees back into (-180°, +180°].
///
/// Exactly ±180° is reported as +180° (`1_800_000_000`), matching the
/// convention that the antimeridian is the eastern edge of the domain.
#[inline]
pub fn normalize_longitude_e7(lon_e7: i64) -> i64 {
    let folded = wrapped_longitude_delta_e7(lon_e7);
    if folded == -LON_FULL_TURN_E7 / 2 {
        LON_FULL_TURN_E7 / 2
    } else {
        folded
    }
}

/// Convert a distance in meters to radians² for comparison with [`approx_distance_sq`].
#[inline]
pub fn meters_to_radians_sq(meters: f64) -> f64 {
    let r = meters / EARTH_RADIUS_M;
    r * r
}

/// Convert decimicrodegrees (i32, 10⁻⁷ degrees) to radians.
#[inline]
pub fn e7_to_rad(e7: i32) -> f64 {
    e7_to_deg(e7 as f64) * PI / 180.0
}

/// Closest point on a line segment to a query point (cos projection).
///
/// All coordinates are in radians. `cos_lat` is precomputed.
/// Returns `(t, distance_sq)` where `t ∈ [0, 1]` is the parameter along the
/// segment and `distance_sq` is in radians²: the smallest
/// [`approx_distance_sq`] from the query to any point of the segment, which
/// is the path from A to B in A's longitude frame (B taken the shorter way
/// around). The geocode index lists a segment under every cell this path
/// meets, and the reader's search relies on the distance being to a point on
/// it.
#[inline]
pub fn point_to_segment_distance_sq(
    px: f64,
    py: f64,
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
    cos_lat: f64,
) -> (f64, f64) {
    // Work in a longitude frame unwrapped around A. Without this, a short
    // segment crossing +/-180 degrees is treated as almost a full world wide.
    // At exactly half a turn the rounding of the two radian ends decides the
    // direction; a caller that has to know it frames B itself and calls
    // [`point_to_framed_segment_distance_sq`].
    let bx = ax + wrapped_longitude_delta(bx - ax);
    point_to_framed_segment_distance_sq(px, py, ax, ay, bx, by, cos_lat)
}

/// [`point_to_segment_distance_sq`] for a segment whose far end is already
/// in A's longitude frame: `bx` is A's longitude plus the segment's signed
/// longitude extent, at most half a turn either way, so the caller decides
/// which way the segment runs (both directions at an exact half turn are
/// legal and give different paths). Only the query is unwrapped here.
#[inline]
pub fn point_to_framed_segment_distance_sq(
    px: f64,
    py: f64,
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
    cos_lat: f64,
) -> (f64, f64) {
    let px = ax + wrapped_longitude_delta(px - ax);
    let near = project_on_segment(px, py, ax, ay, bx, by, cos_lat);

    // The query's longitude is periodic, so the distance is the smallest over
    // its images a full turn apart. The segment spans at most half a turn
    // east or west of A and the image above lies within half a turn of A, so
    // the only other image that can be nearer is the one a turn away on B's
    // side, beyond B (the one on the far side of A is at least half a turn
    // from every point of the segment, no nearer than the image above). Near
    // a pole, where longitude costs little, it can win: a query at longitude
    // -170 is 20 degrees from a segment ending at 170, not 170 degrees from
    // its start at 0.
    let other = if bx >= ax && px < ax {
        px + 2.0 * PI
    } else if bx < ax && px > ax {
        px - 2.0 * PI
    } else {
        return near;
    };
    // That image is beyond B, so its longitude gap to B bounds its gap to
    // every point of the segment.
    let gap = (other - bx).abs() * cos_lat;
    if gap * gap >= near.1 {
        return near;
    }
    let far = project_on_segment(other, py, ax, ay, bx, by, cos_lat);
    if far.1 < near.1 { far } else { near }
}

/// [`point_to_segment_distance_sq`] for one image of the query, every
/// longitude already in one frame.
#[inline]
fn project_on_segment(
    px: f64,
    py: f64,
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
    cos_lat: f64,
) -> (f64, f64) {
    let dx = (bx - ax) * cos_lat;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;

    // Only a segment of no length in this metric (both ends at one point, or
    // for a query at a pole, where longitude costs nothing, at one latitude)
    // has nothing to project onto. However short a
    // segment is otherwise, the quotient below is finite, and one that
    // overflows clamps to an end: replacing a short segment by its ends would
    // put a query on its middle at a positive distance.
    if len_sq == 0.0 {
        let to_a = approx_distance_sq(py, px, ay, ax, cos_lat);
        let to_b = approx_distance_sq(py, px, by, bx, cos_lat);
        return if to_b < to_a {
            (1.0, to_b)
        } else {
            (0.0, to_a)
        };
    }
    let dot = ((px - ax) * cos_lat) * dx + (py - ay) * dy;
    let t = (dot / len_sq).clamp(0.0, 1.0);

    let closest_x = ax + t * (bx - ax);
    let closest_y = ay + t * (by - ay);
    let dist_sq = approx_distance_sq(py, px, closest_y, closest_x, cos_lat);
    (t, dist_sq)
}

// ---------------------------------------------------------------------------
// Douglas-Peucker simplification
// ---------------------------------------------------------------------------

/// Douglas-Peucker ring simplification with a positional tolerance in metres.
///
/// Returns the subset of `ring`'s own vertices (bit-identical, in order) that
/// Douglas-Peucker keeps when every removed vertex must lie within
/// `tolerance_m` of the edge that replaces it. `tolerance_m <= 0` (or NaN)
/// returns the ring unchanged. Coordinates are `(x, y)` (longitude, latitude)
/// in degrees, finite and in the WGS84 domain; outside it the result is
/// unspecified but the call returns.
///
/// **No ring vanishes.** A ring that fits inside the tolerance as a whole
/// would come back as a point or a line, which answers nothing. When the
/// result has fewer than three distinct vertices, or no signed area where the
/// original has some, the ring is simplified again at the smaller tolerance
/// its own width allows (`ring_width_floor_m`), which keeps at least half its
/// signed area; a ring that still fails, or has no area to keep, is returned
/// unchanged. Either way the tolerance used is at most `tolerance_m`, so the
/// contract below holds as stated. This protects a ring's signed area, not
/// its even-odd interior: a ring that the reader already reads as empty (one
/// traversed twice) is not detected.
///
/// **Contract.** For any point farther than `tolerance_m` from the original
/// ring, [`point_in_ring_with_antimeridian`] gives the same answer against the
/// result as against `ring`, whether or not the result is simple. The result
/// may cross itself, or cross another ring simplified beside it, but only
/// within that distance of the original boundary, where the answer was
/// already allowed to move.
///
/// Why it holds, so that changes here keep it holding:
///
/// - Each kept edge AB replaces an original subchain S whose every vertex is
///   within the tolerance of the segment AB (clamped, not the infinite line),
///   measured in an affine metric fixed per span (below). The tolerance band
///   round a segment is convex, so S and the closed loop S + BA lie in it.
///   For a point p whose even-odd parity against that loop is odd, a ray from
///   p perpendicular to AB and away from it must cross S before leaving the
///   band, so p is within the tolerance of S. Parity is additive over the
///   loops, so the ring's answer can change only at such points.
/// - The affine metric for a span is `R * sqrt(dlat^2 + (c * dlon)^2)` in
///   radians, `c` the largest `cos(lat)` over the span's whole latitude
///   interval (1 when it straddles the equator). Along any straight lon/lat
///   path inside that interval, true spherical length is at most this, so a
///   bound in the affine metric is a bound in metres on the sphere.
/// - Spans are measured in the frame the reader tests the ring in
///   (`pip_ring_frame`). Both endpoints of every raw edge spanning more than
///   180 degrees of longitude (a seam crossing) are always kept, so those
///   edges survive verbatim and the reader picks the same frame; and no kept
///   edge spans more than `ADMIN_SIMPLIFY_MAX_CHORD_LON_DEG` of longitude in
///   that frame (a longer chord is split even when every vertex under it is
///   on it, unless it is an original edge with nothing to split). So the
///   reader's unwrap of the result reproduces exactly the kept subsequence of
///   the original frame, closing vertex included.
pub fn simplify_ring(ring: &[(f64, f64)], tolerance_m: f64) -> Vec<(f64, f64)> {
    // NaN fails `> 0.0` too, so it also means "keep everything".
    let simplifies = tolerance_m > 0.0;
    if !simplifies || ring.len() <= 3 {
        return ring.to_vec();
    }
    let frame = pip_ring_frame(ring);
    let keep = dp_keep(ring, &frame, tolerance_m);
    let keep = if ring_collapsed(&keep, &frame) {
        // The ring as a whole fits inside the tolerance. Retry at a
        // tolerance the ring's own width bounds, which provably keeps at
        // least half its signed area; with no such tolerance, or should
        // rounding beat the bound, keep the input whole.
        match ring_width_floor_m(&frame) {
            Some(floor_m) => {
                let retried = dp_keep(ring, &frame, tolerance_m.min(floor_m));
                if ring_collapsed(&retried, &frame) {
                    return ring.to_vec();
                }
                retried
            }
            None => return ring.to_vec(),
        }
    } else {
        keep
    };
    ring.iter()
        .zip(keep.iter())
        .filter(|(_, k)| **k)
        .map(|(&pt, _)| pt)
        .collect()
}

/// Whether the vertices `keep` marks lost the ring `frame` (reader frame):
/// fewer than three distinct vertices, or no signed area while the original
/// has some. A ring of no signed area to begin with (a cancelling figure
/// eight) is never counted as collapsed, so it is simplified as any other.
fn ring_collapsed(keep: &[bool], frame: &[(f64, f64)]) -> bool {
    let kept: Vec<(f64, f64)> = frame
        .iter()
        .zip(keep.iter())
        .filter(|(_, k)| **k)
        .map(|(&pt, _)| pt)
        .collect();
    if kept.len() == frame.len() {
        return false;
    }
    kept.len() < 4
        || (planar_signed_area(&kept, 1.0) == 0.0 && planar_signed_area(frame, 1.0) != 0.0)
}

/// Shoelace signed area of a closed `(lon, lat)` ring with longitude scaled
/// by `c`, relative to the first vertex so small rings keep their digits.
fn planar_signed_area(ring: &[(f64, f64)], c: f64) -> f64 {
    let Some(&(x0, y0)) = ring.first() else {
        return 0.0;
    };
    let mut twice = 0.0;
    for w in ring.windows(2) {
        let (ax, ay) = ((w[0].0 - x0) * c, w[0].1 - y0);
        let (bx, by) = ((w[1].0 - x0) * c, w[1].1 - y0);
        twice += ax * by - bx * ay;
    }
    twice / 2.0
}

/// A tolerance in metres at which Douglas-Peucker cannot collapse `frame`:
/// `w / 4` with `w = 2|A| / P`, area and perimeter measured in metres in
/// the frame whose east-west scale is the smallest `cos(lat)` over the ring.
///
/// Why it holds. Every span's metric (see [`simplify_ring`]) uses a cosine
/// at least that small, so a vertex within `t` of its chord there is within
/// `t` here too. Rotate one replaced subchain so its chord lies on `y = 0`:
/// the subchain lies in `|y| <= t`, so replacing it changes the signed area
/// by `|integral y dx| <= t * length`. Summed over the disjoint replaced
/// subchains, `|A - A_out| <= t * P`, and `t <= |A| / (2P)` leaves
/// `|A_out| >= |A| / 2 > 0`. The bound is on signed area, so it holds for
/// self-crossing rings too. `None` when the ring has no area or perimeter in
/// that frame (a ring of no signed area, or one at a pole).
fn ring_width_floor_m(frame: &[(f64, f64)]) -> Option<f64> {
    let max_abs_lat = frame.iter().fold(0.0_f64, |m, &(_, lat)| m.max(lat.abs()));
    let c = max_abs_lat.to_radians().cos();
    let to_m = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
    let area_m2 = planar_signed_area(frame, c).abs() * to_m * to_m;
    let perimeter_m: f64 = frame
        .windows(2)
        .map(|w| ((w[1].0 - w[0].0) * c).hypot(w[1].1 - w[0].1) * to_m)
        .sum();
    let floor = area_m2 / (2.0 * perimeter_m);
    (floor.is_finite() && floor > 0.0).then_some(floor)
}

/// One Douglas-Peucker pass over `ring` (reader frame `frame`) at
/// `tolerance_m`, marking the vertices it keeps; [`simplify_ring`] states
/// the contract.
fn dp_keep(ring: &[(f64, f64)], frame: &[(f64, f64)], tolerance_m: f64) -> Vec<bool> {
    let last = ring.len() - 1;
    let mut keep = vec![false; ring.len()];
    keep[0] = true;
    keep[last] = true;
    for i in 0..last {
        if (ring[i + 1].0 - ring[i].0).abs() > 180.0 {
            keep[i] = true;
            keep[i + 1] = true;
        }
    }

    // The forced vertices partition the ring; each span between two of them
    // is simplified on its own, so no kept edge skips a forced vertex.
    let tolerance_rad = tolerance_m / EARTH_RADIUS_M;
    let tolerance_sq = tolerance_rad * tolerance_rad;
    let mut stack = Vec::new();
    let mut span_start = 0;
    for span_end in 1..=last {
        if !keep[span_end] {
            continue;
        }
        stack.push((span_start, span_end));
        while let Some((start, end)) = stack.pop() {
            if let Some(split) = dp_split(frame, start, end, tolerance_sq) {
                keep[split] = true;
                stack.push((start, split));
                stack.push((split, end));
            }
        }
        span_start = span_end;
    }
    keep
}

/// The interior vertex at which to split `pts[start..=end]`, or `None` when
/// the chord may stand: every interior vertex is within `tolerance_sq`
/// (squared radians in the span's affine metric) of the chord, and the chord
/// is no longer than `ADMIN_SIMPLIFY_MAX_CHORD_LON_DEG` of longitude.
/// [`simplify_ring`] states the metric and why each part is needed.
fn dp_split(pts: &[(f64, f64)], start: usize, end: usize, tolerance_sq: f64) -> Option<usize> {
    use crate::tunables::{ADMIN_SIMPLIFY_MAX_CHORD_LON_DEG, DEGENERATE_SEGMENT_EPSILON};
    if end <= start + 1 {
        return None;
    }
    let span = &pts[start..=end];
    let mut min_lat = f64::INFINITY;
    let mut max_lat = f64::NEG_INFINITY;
    for &(_, lat) in span {
        min_lat = min_lat.min(lat);
        max_lat = max_lat.max(lat);
    }
    let nearest_equator = if min_lat <= 0.0 && max_lat >= 0.0 {
        0.0
    } else {
        min_lat.abs().min(max_lat.abs())
    };
    let c = nearest_equator.to_radians().cos();
    let to_metric = |(lon, lat): (f64, f64)| (lon.to_radians() * c, lat.to_radians());

    let (ax, ay) = to_metric(pts[start]);
    let (bx, by) = to_metric(pts[end]);
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;

    let mut max_dist = 0.0_f64;
    let mut max_idx = start + 1;
    for (i, &pt) in pts.iter().enumerate().take(end).skip(start + 1) {
        let (px, py) = to_metric(pt);
        let rx = px - ax;
        let ry = py - ay;
        let dist = if len_sq < DEGENERATE_SEGMENT_EPSILON {
            rx * rx + ry * ry
        } else {
            let t = ((rx * dx + ry * dy) / len_sq).clamp(0.0, 1.0);
            let proj_x = t * dx - rx;
            let proj_y = t * dy - ry;
            proj_x * proj_x + proj_y * proj_y
        };
        if dist > max_dist {
            max_dist = dist;
            max_idx = i;
        }
    }
    if max_dist > tolerance_sq {
        return Some(max_idx);
    }
    if (pts[end].0 - pts[start].0).abs() > ADMIN_SIMPLIFY_MAX_CHORD_LON_DEG {
        // Every vertex is on the chord (or within tolerance of it), so the
        // deviation names no split point; halve the span instead.
        return Some(start + (end - start) / 2);
    }
    None
}

// ---------------------------------------------------------------------------
// Ring assembly from way segments
// ---------------------------------------------------------------------------

mod rings;
#[cfg(feature = "geocode-builder")]
pub(crate) use rings::{
    OuterFrame, frame_is_start_invariant, lifted_doubled_area, ring_is_collinear,
};
pub use rings::{Ring, RingMember, RingRefusal, assemble_rings};

/// Compute the signed area of a ring in decimicrodegree² units.
///
/// Tuples are `(lat_e7, lon_e7)`, matching [`assemble_rings`]. Positive means
/// counter-clockwise on the map (exterior), negative means clockwise (hole).
/// The shoelace sum is exact (integer), so the area is the same whatever
/// vertex the ring starts at, rounded once to `f64`.
pub fn signed_area(ring: &[(i32, i32)]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let n = ring.len();
    let doubled: i128 = (0..n)
        .map(|i| {
            let (yi, xi) = ring[i];
            let (yj, xj) = ring[(i + 1) % n];
            i128::from(xi) * i128::from(yj) - i128::from(xj) * i128::from(yi)
        })
        .sum();
    #[allow(clippy::cast_precision_loss)]
    let doubled = doubled as f64;
    doubled / 2.0
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- point_in_ring -------------------------------------------------------

    #[test]
    fn point_in_square() {
        let square = vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)];
        assert!(point_in_ring(0.5, 0.5, &square));
        assert!(!point_in_ring(2.0, 0.5, &square));
        assert!(!point_in_ring(0.5, 2.0, &square));
        assert!(!point_in_ring(-0.5, 0.5, &square));
    }

    #[test]
    fn point_in_triangle() {
        let triangle = vec![(0.0, 0.0), (4.0, 0.0), (2.0, 3.0), (0.0, 0.0)];
        assert!(point_in_ring(2.0, 1.0, &triangle));
        assert!(!point_in_ring(0.0, 3.0, &triangle));
        assert!(!point_in_ring(5.0, 1.0, &triangle));
    }

    #[test]
    fn point_in_concave() {
        let l_shape = vec![
            (0.0, 0.0),
            (2.0, 0.0),
            (2.0, 1.0),
            (1.0, 1.0),
            (1.0, 2.0),
            (0.0, 2.0),
            (0.0, 0.0),
        ];
        assert!(point_in_ring(1.5, 0.5, &l_shape));
        assert!(point_in_ring(0.5, 1.5, &l_shape));
        assert!(!point_in_ring(1.5, 1.5, &l_shape));
        assert!(!point_in_ring(3.0, 1.0, &l_shape));
    }

    #[test]
    fn point_in_ring_degenerate() {
        assert!(!point_in_ring(0.0, 0.0, &[]));
        assert!(!point_in_ring(0.0, 0.0, &[(0.0, 0.0), (1.0, 1.0)]));
    }

    #[test]
    fn point_in_ring_antimeridian() {
        let ring = vec![
            (179.0, 10.0),
            (-179.0, 10.0),
            (-179.0, 12.0),
            (179.0, 12.0),
            (179.0, 10.0),
        ];
        assert!(point_in_ring_with_antimeridian(179.5, 11.0, &ring));
        assert!(point_in_ring_with_antimeridian(-179.5, 11.0, &ring));
        assert!(!point_in_ring_with_antimeridian(0.0, 11.0, &ring));
    }

    /// The guard added for the implicit closing edge needs a fixture where
    /// only that edge crosses. The original fixture stepped -179 -> -170 ->
    /// 179, whose SECOND window is already a 349-degree jump, so the
    /// pre-existing `windows(2)` scan answered true and the new clause was
    /// never reached: it passed identically with the fix reverted.
    ///
    /// Here every explicit step walks through 0 and stays under 180. Only
    /// the closing segment, from 179 back to -179, crosses.
    #[test]
    fn unclosed_ring_checks_implicit_closing_segment_for_antimeridian() {
        let ring = vec![
            (-179.0, 0.0),
            (-90.0, 1.0),
            (0.0, 2.0),
            (90.0, 3.0),
            (179.0, 4.0),
        ];
        assert!(
            ring.windows(2)
                .all(|s: &[(f64, f64)]| (s[1].0 - s[0].0).abs() <= 180.0),
            "fixture is only meaningful while no explicit segment crosses"
        );
        assert!(ring_crosses_antimeridian(&ring));
    }

    /// A ring that crosses nothing must stay false, closing edge included -
    /// the clause must not be a blanket "first and last differ".
    #[test]
    fn ring_without_any_crossing_stays_false_including_the_closing_edge() {
        let ring = vec![(10.0, 0.0), (20.0, 1.0), (30.0, 2.0), (15.0, 3.0)];
        assert!(!ring_crosses_antimeridian(&ring));
    }

    // -- point_in_polygon (with holes) ---------------------------------------

    #[test]
    fn polygon_with_hole() {
        // Outer square (0,0)-(10,10), hole (3,3)-(7,7)
        let exterior = vec![
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
            (0.0, 0.0),
        ];
        let hole = vec![(3.0, 3.0), (7.0, 3.0), (7.0, 7.0), (3.0, 7.0), (3.0, 3.0)];
        // Inside exterior, outside hole
        assert!(point_in_polygon(1.0, 1.0, &exterior, &[&hole]));
        // Inside hole
        assert!(!point_in_polygon(5.0, 5.0, &exterior, &[&hole]));
        // Outside exterior
        assert!(!point_in_polygon(11.0, 5.0, &exterior, &[&hole]));
    }

    // -- distance calculations -----------------------------------------------

    #[test]
    fn distance_same_point() {
        let d = approx_distance_sq(1.0, 2.0, 1.0, 2.0, 1.0_f64.cos());
        assert!(d < 1e-20);
    }

    #[test]
    fn distance_uses_short_antimeridian_delta() {
        let lat = 10.0_f64.to_radians();
        let west = 179.9_f64.to_radians();
        let east = (-179.9_f64).to_radians();
        let actual = approx_distance_sq(lat, west, lat, east, lat.cos()).sqrt();
        let expected = 0.2_f64.to_radians() * lat.cos();
        assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
    }

    /// The E7 helpers are the domain twin of the radian unwrapping above.
    /// They exist because `point_to_segment_distance_sq` returns a `t` in an
    /// unwrapped frame, and any caller interpolating raw E7 coordinates with
    /// that `t` silently takes the long way around the globe.
    /// Out-of-domain longitudes have unspecified answers, but the calls
    /// return: shifting by a turn never moves infinity or `1e308`, so the
    /// unwrap must not loop on them.
    #[test]
    fn non_finite_and_huge_longitudes_terminate() {
        for bad in [
            f64::INFINITY,
            f64::NEG_INFINITY,
            1e308,
            -1e308,
            1e12,
            f64::NAN,
        ] {
            let ring = [(0.0, 0.0), (bad, 0.0), (0.0, 1.0)];
            let _ = point_in_ring_with_antimeridian(0.1, 0.1, &ring);
            let _ = point_in_polygon(0.1, 0.1, &ring, &[&ring]);
            let first = [(bad, 0.0), (10.0, 0.0), (190.0, 1.0), (0.0, 1.0)];
            let _ = point_in_ring_with_antimeridian(0.1, 0.1, &first);
            let wide = [
                (0.0, 0.0),
                (bad, 0.0),
                (1.0, 1.0),
                (179.0, 2.0),
                (-179.0, 3.0),
            ];
            let _ = simplify_ring(&wide, 1.0);
        }
        // Huge but finite with a small first difference.
        let a = 2f64.powi(63);
        let ring = [(a, 0.0), (a + 2048.0, 0.0), (a, 1.0), (a, 0.0)];
        let _ = point_in_ring_with_antimeridian(0.0, 0.5, &ring);
    }

    /// A ring winding round a pole many times costs time linear in its
    /// length: past the frame bound the unwrap stops shifting a turn at a
    /// time. Below the bound it keeps the turn-at-a-time frame exactly.
    #[test]
    #[allow(clippy::float_cmp)]
    fn unwrapping_a_winding_ring_is_linear_in_its_length() {
        let turns = 200_000;
        let ring: Vec<(f64, f64)> = (0..turns)
            .flat_map(|_| [(120.0, 80.0), (-120.0, 80.0), (0.0, 80.0)])
            .collect();
        let unwrapped = unwrap_ring_longitudes(&ring);
        assert_eq!(unwrapped.len(), ring.len());
        let bound = crate::tunables::ADMIN_FRAME_MAX_ABS_LONGITUDE_DEG;
        // Up to the bound every step is the turn-at-a-time step: 120 east.
        let within = unwrapped
            .windows(2)
            .take_while(|w| w[0].0.abs() <= bound)
            .count();
        assert!(within > 100);
        assert!(
            unwrapped[..=within]
                .windows(2)
                .all(|w| w[1].0 - w[0].0 == 120.0)
        );
        // Past it the closed form keeps the same 120-degree steps.
        let last = unwrapped[unwrapped.len() - 1].0;
        assert!(last > 120.0 * f64::from(turns) * 2.0, "{last}");
    }

    #[test]
    fn e7_longitude_helpers_take_the_short_arc() {
        // 179.9E to 179.9W is 0.2 degrees east, not 359.8 west.
        assert_eq!(
            wrapped_longitude_delta_e7(-1_799_000_000 - 1_799_000_000),
            2_000_000
        );
        // And the reverse.
        assert_eq!(
            wrapped_longitude_delta_e7(1_799_000_000 - -1_799_000_000),
            -2_000_000
        );
        // A delta entirely inside the domain is untouched.
        assert_eq!(wrapped_longitude_delta_e7(5_000_000), 5_000_000);

        // Midpoint of that segment, computed in the unwrapped frame, is the
        // antimeridian itself - the value the old code produced as 0.
        let midpoint = 1_799_000_000 + 1_000_000;
        assert_eq!(normalize_longitude_e7(midpoint), 1_800_000_000);
        // Past the antimeridian folds to the western side.
        assert_eq!(normalize_longitude_e7(1_801_000_000), -1_799_000_000);
        // Legal longitudes are fixed points.
        assert_eq!(normalize_longitude_e7(125_000_000), 125_000_000);
        assert_eq!(normalize_longitude_e7(-1_799_000_000), -1_799_000_000);

        // Total over i64: reduced before the half turn, so nothing overflows.
        // i64::MAX is 54_775_807 past a whole number of turns.
        assert_eq!(wrapped_longitude_delta_e7(i64::MAX), 54_775_807);
        assert_eq!(wrapped_longitude_delta_e7(i64::MIN), -54_775_808);
        assert_eq!(
            wrapped_longitude_delta_e7(i64::MAX - 54_775_807 - LON_FULL_TURN_E7 + 1_800_000_000),
            -1_800_000_000
        );
        assert_eq!(wrapped_longitude_delta_e7(1_800_000_000), -1_800_000_000);
        assert_eq!(normalize_longitude_e7(i64::MAX), 54_775_807);
    }

    #[test]
    fn segment_distance_crosses_antimeridian_on_short_arc() {
        let lat = 10.0_f64.to_radians();
        let (t, distance) = point_to_segment_distance_sq(
            PI,
            lat,
            179.9_f64.to_radians(),
            lat,
            (-179.9_f64).to_radians(),
            lat,
            lat.cos(),
        );
        assert!((t - 0.5).abs() < 1e-12, "t={t}");
        assert!(distance < 1e-24, "distance={distance}");
    }

    /// Near a pole longitude costs little, so the query image a full turn
    /// away can be the nearer one: at 89.99 N a query at -170 is 20 degrees
    /// of longitude from the end at 170 of a segment from 0 to 170, not 170
    /// degrees from its start.
    #[test]
    fn segment_distance_takes_the_nearest_longitude_image() {
        let lat = 89.99_f64.to_radians();
        let cos_lat = lat.cos();
        for (q, a, b) in [(-170.0, 0.0, 170.0), (170.0, 0.0, -170.0)] {
            let (t, distance) = point_to_segment_distance_sq(
                f64::to_radians(q),
                lat,
                f64::to_radians(a),
                lat,
                f64::to_radians(b),
                lat,
                cos_lat,
            );
            let to_b =
                approx_distance_sq(lat, f64::to_radians(q), lat, f64::to_radians(b), cos_lat);
            assert!((t - 1.0).abs() < 1e-12, "query {q}: t={t}");
            assert!(
                (distance - to_b).abs() <= to_b * 1e-12,
                "query {q}: {distance} != {to_b}"
            );
        }
    }

    /// A segment far shorter than the old degenerate threshold is still
    /// projected onto: next to a pole, a query on either end or on its middle
    /// is at distance zero, not at the distance to an end.
    #[test]
    fn tiny_segment_is_projected_onto() {
        let lat = 89.999_999_9_f64.to_radians();
        let cos_lat = lat.cos();
        let step = 0.000_000_1_f64.to_radians();
        for (query, t_expected) in [(0.0, 0.0), (step, 0.5), (2.0 * step, 1.0)] {
            let (t, distance) =
                point_to_segment_distance_sq(query, lat, 0.0, lat, 2.0 * step, lat, cos_lat);
            assert!((t - t_expected).abs() < 1e-9, "query {query}: t={t}");
            assert!(distance < 1e-40, "query {query}: distance={distance}");
        }
        // No length at all: the segment is its one point.
        let (t, distance) = point_to_segment_distance_sq(step, lat, step, lat, step, lat, cos_lat);
        assert_eq!((t, distance), (0.0, 0.0));
    }

    #[test]
    fn e7_conversion() {
        let rad = e7_to_rad(556_761_000); // ~55.6761 degrees
        let deg = rad * 180.0 / PI;
        assert!((deg - 55.6761).abs() < 1e-6);
    }

    #[test]
    fn segment_distance_perpendicular() {
        // Segment from (0, 0) to (1, 0) in radians, query at (0.5, 0.1)
        let cos_lat = 1.0; // At equator
        let (t, _dist_sq) = point_to_segment_distance_sq(0.5, 0.1, 0.0, 0.0, 1.0, 0.0, cos_lat);
        assert!((t - 0.5).abs() < 0.01); // Closest at midpoint
    }

    #[test]
    fn segment_distance_endpoint() {
        // Segment from (0, 0) to (1, 0), query at (-0.5, 0)
        let cos_lat = 1.0;
        let (t, _) = point_to_segment_distance_sq(-0.5, 0.0, 0.0, 0.0, 1.0, 0.0, cos_lat);
        assert!(t < 0.01); // Clamped to start
    }

    // -- simplify_ring -------------------------------------------------------

    /// One metre in degrees of latitude on the crate's sphere.
    fn metres_to_deg(m: f64) -> f64 {
        (m / EARTH_RADIUS_M).to_degrees()
    }

    /// Distance in metres from `p` to the nearest edge of `ring` (closing edge
    /// included), measured with the SMALLEST `cos(lat)` over the ring's
    /// latitude interval. That under-estimates the per-span metric the
    /// simplifier bounds, so "this distance exceeds the tolerance" implies the
    /// simplifier's own distance does too: a sound side of the contract.
    /// `p` is tried at its +/-360 images so the seam rings are measured on the
    /// short side.
    fn conservative_distance_m(p: (f64, f64), ring: &[(f64, f64)]) -> f64 {
        let frame = pip_ring_frame(ring);
        let (mut min_lat, mut max_lat) = (f64::INFINITY, f64::NEG_INFINITY);
        for &(_, lat) in frame.iter() {
            min_lat = min_lat.min(lat);
            max_lat = max_lat.max(lat);
        }
        let c = min_lat.abs().max(max_lat.abs()).to_radians().cos();
        let m = |(lon, lat): (f64, f64)| (lon.to_radians() * c, lat.to_radians());
        let mut best = f64::INFINITY;
        for shift in [0.0, 360.0, -360.0] {
            let (px, py) = m((p.0 + shift, p.1));
            let n = frame.len();
            for i in 0..n {
                let (ax, ay) = m(frame[i]);
                let (bx, by) = m(frame[(i + 1) % n]);
                let (dx, dy) = (bx - ax, by - ay);
                let len_sq = dx * dx + dy * dy;
                let t = if len_sq > 0.0 {
                    (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let (qx, qy) = (ax + t * dx - px, ay + t * dy - py);
                best = best.min((qx * qx + qy * qy).sqrt() * EARTH_RADIUS_M);
            }
        }
        best
    }

    /// The simplifier's contract, checked on a sample grid: every point
    /// farther than the tolerance from the original ring keeps its answer.
    /// Returns how many points were far enough to be checked, so a caller can
    /// assert the check was not vacuous.
    fn assert_far_points_keep_containment(
        ring: &[(f64, f64)],
        simplified: &[(f64, f64)],
        tolerance_m: f64,
        lon: (f64, f64),
        lat: (f64, f64),
    ) -> usize {
        let steps = 120;
        let mut checked = 0;
        for i in 0..=steps {
            for j in 0..=steps {
                let px = lon.0 + (lon.1 - lon.0) * f64::from(i) / f64::from(steps);
                let py = lat.0 + (lat.1 - lat.0) * f64::from(j) / f64::from(steps);
                if conservative_distance_m((px, py), ring) <= tolerance_m {
                    continue;
                }
                checked += 1;
                assert_eq!(
                    point_in_ring_with_antimeridian(px, py, simplified),
                    point_in_ring_with_antimeridian(px, py, ring),
                    "({px}, {py}) is beyond {tolerance_m} m of the boundary but its \
                     containment changed"
                );
            }
        }
        checked
    }

    /// A closed, deterministic, jagged ring round `(lon0, lat0)`: radius in
    /// degrees with pseudo-random wiggle, dense enough that simplification
    /// removes most vertices, and with a deep inward spike every 37 vertices.
    #[allow(clippy::cast_precision_loss)]
    fn jagged_ring(lon0: f64, lat0: f64, radius: f64, n: u32, seed: u64) -> Vec<(f64, f64)> {
        let mut state = seed;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % 10_000) as f64 / 10_000.0
        };
        let mut ring: Vec<(f64, f64)> = (0..n)
            .map(|i| {
                let a = f64::from(i) / f64::from(n) * std::f64::consts::TAU;
                let spike = if i % 37 == 0 { 0.4 } else { 1.0 };
                let r = radius * spike * (0.85 + 0.3 * next());
                (lon0 + r * a.cos(), lat0 + r * a.sin())
            })
            .collect();
        ring.push(ring[0]);
        ring
    }

    #[test]
    fn simplify_with_no_tolerance_keeps_every_vertex() {
        let ring = jagged_ring(10.0, 55.0, 0.1, 200, 7);
        assert_eq!(simplify_ring(&ring, 0.0), ring);
        assert_eq!(simplify_ring(&ring, f64::NAN), ring);
        let tiny = vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)];
        assert_eq!(simplify_ring(&tiny, 1e9), tiny);
    }

    #[test]
    fn simplified_ring_is_a_subsequence_of_the_original() {
        let ring = jagged_ring(10.0, 55.0, 0.1, 2_000, 11);
        let simplified = simplify_ring(&ring, 200.0);
        assert!(
            simplified.len() < ring.len() / 2,
            "{} kept",
            simplified.len()
        );
        assert_eq!(simplified.first(), ring.first());
        assert_eq!(simplified.last(), ring.last());
        let mut it = ring.iter();
        for v in &simplified {
            assert!(
                it.any(|o| o == v),
                "{v:?} is not an original vertex in order"
            );
        }
    }

    /// The tolerance is in metres at every latitude: a bump smaller than it
    /// goes and a larger one stays, with the ring's longitudes laid out in
    /// metres for its latitude.
    #[test]
    fn tolerance_is_measured_in_metres() {
        for lat0 in [0.0, 45.0, 70.0] {
            let c = f64::cos(f64::to_radians(lat0));
            let step = metres_to_deg(100.0) / c;
            // A straight east-west run with one 15 m bump and one 60 m bump.
            let mut ring: Vec<(f64, f64)> = (0..=20).map(|i| (f64::from(i) * step, lat0)).collect();
            ring[5].1 += metres_to_deg(15.0);
            ring[15].1 += metres_to_deg(60.0);
            ring.push((20.0 * step, lat0 + metres_to_deg(500.0)));
            ring.push((0.0, lat0 + metres_to_deg(500.0)));
            ring.push(ring[0]);
            let simplified = simplify_ring(&ring, 30.0);
            assert!(!simplified.contains(&ring[5]), "15 m bump kept at {lat0}");
            assert!(
                simplified.contains(&ring[15]),
                "60 m bump dropped at {lat0}"
            );
        }
    }

    #[test]
    fn far_points_keep_containment_on_a_jagged_ring() {
        let ring = jagged_ring(10.0, 55.0, 0.2, 1_500, 3);
        for tolerance in [50.0, 500.0, 3_000.0] {
            let simplified = simplify_ring(&ring, tolerance);
            assert!(simplified.len() < ring.len());
            let checked = assert_far_points_keep_containment(
                &ring,
                &simplified,
                tolerance,
                (9.7, 10.3),
                (54.8, 55.2),
            );
            assert!(checked > 1_000, "only {checked} points checked");
        }
    }

    /// A ring straddling the antimeridian: its seam-crossing edges must be
    /// stored verbatim, so the reader still unwraps it, and the contract holds
    /// on both sides of the seam.
    #[test]
    fn seam_crossing_edges_survive_simplification() {
        let ring: Vec<(f64, f64)> = jagged_ring(180.0, -17.0, 0.3, 1_000, 5)
            .into_iter()
            .map(|(lon, lat)| (if lon > 180.0 { lon - 360.0 } else { lon }, lat))
            .collect();
        assert!(ring_crosses_antimeridian(&ring));
        let simplified = simplify_ring(&ring, 500.0);
        assert!(simplified.len() < ring.len());
        assert!(ring_crosses_antimeridian(&simplified));
        for pair in ring.windows(2) {
            if (pair[1].0 - pair[0].0).abs() > 180.0 {
                assert!(
                    simplified.windows(2).any(|s| s == pair),
                    "seam edge {pair:?} was not kept verbatim"
                );
            }
        }
        let east = assert_far_points_keep_containment(
            &ring,
            &simplified,
            500.0,
            (179.6, 180.0),
            (-17.4, -16.6),
        );
        let west = assert_far_points_keep_containment(
            &ring,
            &simplified,
            500.0,
            (-180.0, -179.6),
            (-17.4, -16.6),
        );
        assert!(east > 500 && west > 500, "east {east}, west {west}");
    }

    /// A ring winding round the south pole, closing along latitude -90. Its
    /// long parallel runs have zero deviation, so only the chord-length guard
    /// keeps them split; without it the ring stores an edge the reader would
    /// read as a seam crossing, and every answer inside flips.
    #[test]
    fn a_ring_round_the_pole_keeps_its_frame() {
        let mut ring: Vec<(f64, f64)> = (0..=720)
            .map(|i| {
                let lon = -180.0 + f64::from(i) * 0.5;
                (lon, -70.0 + 0.5 * f64::sin(f64::from(i) * 0.37))
            })
            .collect();
        for i in 0..=720 {
            ring.push((180.0 - f64::from(i) * 0.5, -90.0));
        }
        ring.push(ring[0]);
        assert!(!ring_crosses_antimeridian(&ring));
        let simplified = simplify_ring(&ring, 2_000.0);
        assert!(simplified.len() < ring.len() / 2);
        assert!(!ring_crosses_antimeridian(&simplified));
        for pair in simplified.windows(2) {
            assert!(
                (pair[1].0 - pair[0].0).abs() <= crate::tunables::ADMIN_SIMPLIFY_MAX_CHORD_LON_DEG
                    || ring.windows(2).any(|o| o == pair),
                "chord {pair:?} is longer than the guard"
            );
        }
        assert!(point_in_ring_with_antimeridian(0.0, -80.0, &simplified));
        assert!(point_in_ring_with_antimeridian(170.0, -85.0, &simplified));
        assert!(!point_in_ring_with_antimeridian(0.0, -60.0, &simplified));
    }

    /// A ring that fits inside the tolerance is a whole mapped feature (on
    /// real data, a cadastral exclave a few metres across, or a sliver along
    /// a creek); collapsing it to a point or a line erased it from the index
    /// at every point. Each shape here collapsed under plain Douglas-Peucker
    /// at 20 m and must come back as a ring that still holds its middle.
    #[test]
    fn a_ring_inside_the_tolerance_is_not_collapsed() {
        let lat0: f64 = 51.37;
        let c = lat0.to_radians().cos();
        let m_lon = |m: f64| metres_to_deg(m) / c;
        let m_lat = metres_to_deg;
        // A 10 m square, a 15 m by 600 m sliver with a wiggle along each
        // side, and a 6 m triangle.
        let square = vec![
            (12.0, lat0),
            (12.0 + m_lon(10.0), lat0),
            (12.0 + m_lon(10.0), lat0 + m_lat(10.0)),
            (12.0, lat0 + m_lat(10.0)),
            (12.0, lat0),
        ];
        let mut sliver: Vec<(f64, f64)> = (0..=12)
            .map(|i| {
                (
                    12.0 + m_lon(50.0 * f64::from(i)),
                    lat0 + m_lat(if i % 2 == 0 { 0.0 } else { 2.0 }),
                )
            })
            .collect();
        sliver.extend((0..=12).rev().map(|i| {
            (
                12.0 + m_lon(50.0 * f64::from(i)),
                lat0 + m_lat(if i % 2 == 0 { 15.0 } else { 13.0 }),
            )
        }));
        sliver.push(sliver[0]);
        let triangle = vec![
            (12.0, lat0),
            (12.0 + m_lon(6.0), lat0),
            (12.0 + m_lon(3.0), lat0 + m_lat(5.0)),
            (12.0, lat0),
        ];
        let mut triangle4 = triangle.clone();
        triangle4.insert(1, (12.0 + m_lon(3.0), lat0));
        let cases = [
            ("square", square, (12.0 + m_lon(5.0), lat0 + m_lat(5.0))),
            ("sliver", sliver, (12.0 + m_lon(300.0), lat0 + m_lat(7.5))),
            (
                "triangle",
                triangle4,
                (12.0 + m_lon(3.0), lat0 + m_lat(2.0)),
            ),
        ];
        for (name, ring, inside) in cases {
            assert!(
                point_in_ring_with_antimeridian(inside.0, inside.1, &ring),
                "{name}"
            );
            let simplified = simplify_ring(&ring, 20.0);
            assert!(simplified.len() >= 4, "{name} collapsed to {simplified:?}");
            assert!(
                planar_signed_area(&simplified, c).abs()
                    >= planar_signed_area(&ring, c).abs() / 2.0,
                "{name} kept under half its area: {simplified:?}"
            );
            assert!(
                point_in_ring_with_antimeridian(inside.0, inside.1, &simplified),
                "{name} lost its middle: {simplified:?}"
            );
            assert_eq!(simplified.first(), ring.first());
            assert_eq!(simplified.last(), ring.last());
        }
        // A ring of no area at all (out and back along a line) has nothing
        // to keep and is returned as it is.
        let line = vec![
            (12.0, lat0),
            (12.0 + m_lon(5.0), lat0),
            (12.0 + m_lon(9.0), lat0),
            (12.0, lat0),
        ];
        assert_eq!(simplify_ring(&line, 20.0), line);
    }

    #[test]
    fn simplify_ring_handles_deep_path_without_recursion() {
        // A comb peels one vertex per split: worst case for a recursive DP.
        let tooth = metres_to_deg(10.0);
        let mut ring: Vec<_> = (0..20_000)
            .map(|i| (f64::from(i) * tooth, if i % 2 == 0 { 0.0 } else { tooth }))
            .collect();
        // Closed through a body 1 km tall, so the teeth are detail on a ring
        // wider than the tolerance, not a sliver kept whole for its own width.
        let body = metres_to_deg(1_000.0);
        ring.push((19_999.0 * tooth, body));
        ring.push((0.0, body));
        ring.push(ring[0]);
        let simplified = simplify_ring(&ring, 1.0);
        assert_eq!(simplified.len(), ring.len());
        let flattened = simplify_ring(&ring, 100.0);
        assert!(flattened.len() < 10, "{} kept", flattened.len());
        assert_eq!(flattened.first(), ring.first());
        assert_eq!(flattened.last(), ring.last());
    }

    // -- signed_area ---------------------------------------------------------

    /// Rings reach `signed_area` from `assemble_rings`, which produces
    /// `(lat_e7, lon_e7)` tuples. The shoelace therefore has to read the
    /// second component as x and the first as y; reading them positionally
    /// as `(x, y)` inverts the sign for every real caller.
    ///
    /// This fixture is clockwise ON THE MAP: as `(lon, lat)` it walks
    /// (0,0) -> (0,10) -> (10,10) -> (10,0), which turns right.
    #[test]
    fn signed_area_is_negative_for_a_clockwise_map_ring() {
        let clockwise_on_the_map = vec![(0, 0), (10, 0), (10, 10), (0, 10), (0, 0)];
        assert!(signed_area(&clockwise_on_the_map) < 0.0);
    }

    /// Counter-clockwise counterpart, same `(lat, lon)` reading.
    #[test]
    fn signed_area_is_positive_for_a_counter_clockwise_map_ring() {
        let ccw_on_the_map = vec![(0, 0), (0, 10), (10, 10), (10, 0), (0, 0)];
        assert!(signed_area(&ccw_on_the_map) > 0.0);
    }

    /// The canary. It was written when the convention was inverted, pinning
    /// the wrong sign so that correcting it could not land silently; it has
    /// now been flipped to pin the CORRECT sign, and it keeps that job.
    ///
    /// Nothing notices a sign error today because the only call site
    /// (`geocode_index/builder/admin.rs`) immediately takes `.abs()`. That
    /// is exactly why this test has to exist: the next caller that reads the
    /// sign must not walk into an undocumented inversion, and any future
    /// change of convention must fail here rather than pass quietly.
    #[test]
    fn signed_area_sign_matches_real_assemble_rings_output() {
        // A square that is counter-clockwise on the map, written in the
        // `(lat_e7, lon_e7)` order `assemble_rings` produces: going
        // (lon 0, lat 0) -> (10, 0) -> (10, 10) -> (0, 10).
        let ccw_on_the_map = vec![(0, 0), (0, 10), (10, 10), (10, 0), (0, 0)];
        assert!(
            signed_area(&ccw_on_the_map) > 0.0,
            "counter-clockwise map ring in (lat, lon) order must have positive area"
        );
        // And the mirror image must be the opposite sign, not merely
        // nonzero - a magnitude-only assertion would survive the inversion
        // this canary exists to catch.
        let mut reversed = ccw_on_the_map.clone();
        reversed.reverse();
        assert!(signed_area(&reversed) < 0.0);
        assert!(
            (signed_area(&reversed) + signed_area(&ccw_on_the_map)).abs() < f64::EPSILON,
            "reversing a ring must negate its area exactly"
        );
    }

    /// The local-origin subtraction must not change the answer, only the
    /// conditioning. Planet-scale coordinates are where naive shoelace
    /// cancellation loses precision, so the check runs there.
    #[test]
    fn signed_area_is_translation_invariant_at_world_scale() {
        let ring = vec![(0, 0), (0, 1000), (1000, 1000), (1000, 0), (0, 0)];
        let shifted: Vec<(i32, i32)> = ring
            .iter()
            .map(|&(lat, lon)| (lat + 500_000_000, lon + 1_700_000_000))
            .collect();
        let a = signed_area(&ring);
        let b = signed_area(&shifted);
        assert!(a > 0.0);
        assert!(
            (a - b).abs() / a < 1e-9,
            "world-scale translation changed the area: {a} vs {b}"
        );
    }

    #[test]
    fn signed_area_degenerate() {
        assert!(signed_area(&[]).abs() < f64::EPSILON);
        assert!(signed_area(&[(0, 0), (1, 1)]).abs() < f64::EPSILON);
    }

    #[test]
    fn bbox_constructor_validates_numeric_input() {
        assert!(Bbox::try_new(-180.0, -90.0, 180.0, 90.0).is_ok());
        for values in [
            (f64::NAN, 0.0, 1.0, 1.0),
            (0.0, 0.0, f64::INFINITY, 1.0),
            (-181.0, 0.0, 1.0, 1.0),
            (0.0, -91.0, 1.0, 1.0),
            (1.0, 0.0, 1.0, 1.0),
            (0.0, 1.0, 1.0, 0.0),
        ] {
            crate::test_support::assert_err_kind!(
                Bbox::try_new(values.0, values.1, values.2, values.3),
                crate::ErrorKind::InvalidArgument { .. }
            );
        }
    }

    /// Decimal text rounds its exact value half away from zero, as
    /// libosmium's coordinate parser does for plain decimals.
    #[test]
    #[cfg(any(feature = "subset", feature = "geojson"))]
    fn decimal_text_quantizes_exactly() {
        for (token, expected) in [
            ("12.4", Some(124_000_000)),
            ("55.6", Some(556_000_000)),
            ("-0.00000005", Some(-1)),
            ("0.00000005", Some(1)),
            ("0.000000049999", Some(0)),
            ("1.00000115", Some(10_000_012)),
            ("1.0000000499999999", Some(10_000_000)),
            ("179.99999994999999", Some(1_799_999_999)),
            ("180", Some(1_800_000_000)),
            ("+12.", Some(120_000_000)),
            (".5", Some(5_000_000)),
            ("0.000000001e2", Some(1)),
            ("1.24e1", Some(124_000_000)),
            ("1e-99999999999", Some(0)),
            ("00012.40", Some(124_000_000)),
            ("-0", Some(0)),
            ("", None),
            (".", None),
            ("1e", None),
            ("inf", None),
            ("nan", None),
            ("12,4", None),
            ("1e3", None),
            ("300", None),
        ] {
            assert_eq!(quantize_decimal_text(token), expected, "token {token:?}");
        }
        // A mantissa longer than any fixed exponent cap cancels the exponent
        // exactly: both tokens are exactly 1.
        for zeros in [100_001_usize, 200_000] {
            let token = format!("1{}e-{zeros}", "0".repeat(zeros));
            assert_eq!(
                quantize_decimal_text(&token),
                Some(10_000_000),
                "{zeros} zeros"
            );
            let token = format!("0.{}1e{}", "0".repeat(zeros), zeros + 1);
            assert_eq!(
                quantize_decimal_text(&token),
                Some(10_000_000),
                "{zeros} zeros"
            );
        }
        assert_eq!(quantize_decimal_text("0e1000000000000000000"), Some(0));
    }

    /// The f64 rule rounds the exact binary value, so it can disagree with
    /// the decimal a token spells only past f64 precision - and it maps every
    /// stored decimicrodegree, however converted to f64, back to itself.
    #[test]
    #[cfg(any(feature = "subset", feature = "geojson"))]
    fn f64_quantizes_its_exact_binary_value() {
        assert_eq!(quantize_f64(12.4), Some(124_000_000));
        // The f64 nearest 5e-8 is just below it, though its product with 1e7
        // is exactly 0.5: the exact value rounds down, where the decimal
        // text "0.00000005" rounds up.
        assert_eq!(quantize_f64(-0.000_000_05), Some(0));
        assert_eq!(quantize_f64(0.000_000_05), Some(0));
        assert_eq!(quantize_decimal_text("0.00000005"), Some(1));
        // Likewise 1.5e-7, whose product is exactly 1.5.
        assert_eq!(quantize_f64(0.000_000_15), Some(1));
        assert_eq!(quantize_f64(-0.000_000_15), Some(-1));
        assert_eq!(quantize_f64(f64::NAN), None);
        assert_eq!(quantize_f64(f64::INFINITY), None);
        assert_eq!(quantize_f64(1e300), None);
        // 1.00000005 is stored slightly below the decimal, and its f64
        // product lands exactly on the half-unit: only the exact comparison
        // gets this right.
        assert_eq!(deg_to_e7(1.000_000_05), 10_000_000.5);
        assert_eq!(quantize_f64(1.000_000_05), Some(10_000_000));
        for e7 in [
            -1_800_000_000_i32,
            -899_999_999,
            -1,
            0,
            1,
            556_000_000,
            124_000_000,
            1_799_999_999,
            1_800_000_000,
        ] {
            assert_eq!(quantize_f64(e7_to_deg(f64::from(e7))), Some(e7));
            assert_eq!(quantize_f64(crate::coord_fmt::from_decimicro(e7)), Some(e7));
        }
    }

    /// A box parsed from text selects the columns its tokens spell, and the
    /// point test agrees with the integer box on every edge.
    #[test]
    #[cfg(any(feature = "subset", feature = "geojson"))]
    #[allow(clippy::unwrap_used)]
    fn text_box_edges_are_inclusive_decimal_columns() {
        let raw = Bbox::try_new(12.4, 55.6, 12.7, 55.8).unwrap();
        let bbox = raw
            .quantized_from_tokens(["12.4", "55.6", "12.7", "55.8"])
            .unwrap();
        let inside = BboxInt::inside_bbox(&bbox);
        assert_eq!(
            (
                inside.min_lon,
                inside.min_lat,
                inside.max_lon,
                inside.max_lat
            ),
            (124_000_000, 556_000_000, 127_000_000, 558_000_000)
        );
        for (lat, lon, expected) in [
            (556_000_000, 125_000_000, true),
            (555_999_999, 125_000_000, false),
            (558_000_000, 127_000_000, true),
            (558_000_001, 125_000_000, false),
            (557_000_000, 124_000_000, true),
            (557_000_000, 123_999_999, false),
        ] {
            assert_eq!(inside.contains(lat, lon), expected, "({lat}, {lon})");
            assert_eq!(
                bbox.contains(e7_to_deg(f64::from(lat)), e7_to_deg(f64::from(lon))),
                expected,
                "f64 point ({lat}, {lon})"
            );
        }
        assert!(!bbox.contains(f64::NAN, 12.5));
        // Two distinct edges can name one column: a valid one-column box.
        let narrow = Bbox::try_new(12.4, 55.6, 12.400_000_04, 55.8)
            .unwrap()
            .quantized_from_tokens(["12.4", "55.6", "12.40000004", "55.8"])
            .unwrap();
        let narrow = BboxInt::inside_bbox(&narrow);
        assert_eq!(narrow.min_lon, narrow.max_lon);
        assert!(narrow.contains(557_000_000, 124_000_000));
    }
}
