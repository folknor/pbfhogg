//! The scaling of a dense group's coordinates, for the readers that take
//! them from the wire arrays of a validated block.

use super::wire::PackedSint64Iter;

/// A coordinate in decimicrodegrees from its absolute wire value (a dense
/// group's cumulative delta sum, or a plain node's `lat` / `lon`):
/// nanodegrees = offset + granularity * value modulo 2^64, then / 100
/// truncating toward zero and narrowed by `as i32`.
///
/// It is the element accessors' value only where that is representable. A
/// caller proves that for all its values at once with [`representable`], and
/// must drop what it computed where the proof fails.
#[inline]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn decimicro(offset: i64, granularity: i64, value: i64) -> i32 {
    (offset.wrapping_add(granularity.wrapping_mul(value)) / 100) as i32
}

/// Refuse an axis unless the lowest and the highest of its raw values scale to
/// an `i32` decimicrodegree. That decides every value between them under the
/// same offset and granularity: `offset + granularity * raw` is monotone in
/// `raw` (falling for a negative granularity, constant for 0), so if both
/// ends are representable every value is, its exact nanodegrees then fit
/// `i64`, and [`decimicro`] computed them, cancelling intermediates included.
/// If an end is not representable, that value is not. So a reader tracks two
/// extremes instead of testing each node.
#[inline]
pub(crate) fn representable(
    offset: i64,
    granularity: i64,
    min: i64,
    max: i64,
) -> crate::error::Result<()> {
    use crate::scan::node::{scale_to_decimicro, unrepresentable_coordinate_err};
    if scale_to_decimicro(offset, granularity, min).is_some()
        && scale_to_decimicro(offset, granularity, max).is_some()
    {
        Ok(())
    } else {
        Err(unrepresentable_coordinate_err())
    }
}

/// The lowest and highest raw value of one axis in a blob, for
/// [`representable`]. All groups of a block have its scalar fields, so one span
/// does for dense and plain nodes together. Empty while `min > max`, which no
/// recorded value leaves so.
pub(crate) struct RawSpan {
    min: i64,
    max: i64,
}

impl RawSpan {
    pub(crate) const EMPTY: Self = Self {
        min: i64::MAX,
        max: i64::MIN,
    };

    #[inline]
    pub(crate) fn widen(&mut self, raw: i64) {
        self.min = self.min.min(raw);
        self.max = self.max.max(raw);
    }

    /// Refuse the axis unless every value in the span is representable. An axis
    /// without values is not judged: its offset alone says nothing.
    pub(crate) fn check(&self, offset: i64, granularity: i64) -> crate::error::Result<()> {
        if self.min > self.max {
            return Ok(());
        }
        representable(offset, granularity, self.min, self.max)
    }

    /// The lowest and the highest value in nanodegrees, exact, or `None` for an
    /// axis without values. Refuses what [`check`](Self::check) refuses.
    pub(crate) fn nano_range(
        &self,
        offset: i64,
        granularity: i64,
    ) -> crate::error::Result<Option<(i64, i64)>> {
        use crate::scan::node::{scale_to_nano, unrepresentable_nano_err};
        if self.min > self.max {
            return Ok(None);
        }
        self.check(offset, granularity)?;
        // What fits an `i32` of 10^-7 degrees fits an `i64` of 10^-9.
        let nano =
            |raw| scale_to_nano(offset, granularity, raw).ok_or_else(unrepresentable_nano_err);
        let (a, b) = (nano(self.min)?, nano(self.max)?);
        // A negative granularity turns the two around.
        Ok(Some((a.min(b), a.max(b))))
    }
}

/// A dense group's absolute raw `(lat, lon)` values, in node order: the sums
/// of its deltas modulo 2^64, as `DenseNodeColumns::decode_append` and the
/// dense element iterator take them. The validator holds the two arrays to
/// one length; the zip would stop at the shorter otherwise.
pub(crate) fn dense_raw_coords<'a>(
    lat_data: &'a [u8],
    lon_data: &'a [u8],
) -> impl Iterator<Item = (i64, i64)> + 'a {
    let (mut lat, mut lon) = (0_i64, 0_i64);
    PackedSint64Iter::new(lat_data)
        .zip(PackedSint64Iter::new(lon_data))
        .map(move |(dlat, dlon)| {
            lat = lat.wrapping_add(dlat);
            lon = lon.wrapping_add(dlon);
            (lat, lon)
        })
}
