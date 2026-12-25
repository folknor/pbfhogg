//! The scaling of a dense group's coordinates, for the readers that take
//! them from the wire arrays of a validated block.

use super::wire::PackedSint64Iter;

/// A coordinate in decimicrodegrees from its absolute wire value (a dense
/// group's cumulative delta sum, or a plain node's `lat` / `lon`): the
/// element accessors' arithmetic step for step (`nano_lat` then
/// `decimicro_lat`), nanodegrees = offset + granularity * value modulo
/// 2^64, then / 100 truncating toward zero and narrowed by `as i32`.
#[inline]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn decimicro(offset: i64, granularity: i64, value: i64) -> i32 {
    (offset.wrapping_add(granularity.wrapping_mul(value)) / 100) as i32
}

/// A dense group's coordinates in decimicrodegrees, in node order, decoded
/// from its validated `lat` and `lon` arrays as `DenseNodeColumns::decode_append`
/// and the dense element iterator decode them. The validator holds the two
/// arrays to one length; the zip would stop at the shorter otherwise.
pub(crate) fn dense_decimicro_coords<'a>(
    lat_data: &'a [u8],
    lon_data: &'a [u8],
    granularity: i32,
    lat_offset: i64,
    lon_offset: i64,
) -> impl Iterator<Item = (i32, i32)> + 'a {
    let gran = i64::from(granularity);
    let (mut lat, mut lon) = (0_i64, 0_i64);
    PackedSint64Iter::new(lat_data)
        .zip(PackedSint64Iter::new(lon_data))
        .map(move |(dlat, dlon)| {
            lat = lat.wrapping_add(dlat);
            lon = lon.wrapping_add(dlon);
            (
                decimicro(lat_offset, gran, lat),
                decimicro(lon_offset, gran, lon),
            )
        })
}
