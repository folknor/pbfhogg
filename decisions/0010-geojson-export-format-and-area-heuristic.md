# ADR-0010: Fix GeoJSON export framing and area semantics

Date: 2026-07-13
Status: Accepted
Amended: 2026-12-08 - the reserved names are a fixed namespace, not the
names a feature happens to emit (the code always worked this way)

## Decision

`pbfhogg export` defaults to newline-delimited GeoJSON Feature objects with
no record-separator byte, while `--format geojson` emits a wrapped
FeatureCollection. Every feature carries numeric `@id` and string `@type`
properties. OSM tags named exactly `@id` or `@type` are always suppressed,
and under `--metadata` so are tags named exactly `@version`, `@timestamp`,
`@changeset`, `@uid`, `@user` or `@visible`, on every feature, whether or
not the element carries that metadata field. No other key is reserved
(`@`-prefixed ones included; the ordinary tag filters still apply). Of a
duplicate source tag the first occurrence becomes the property; the area rule
below and the tag expressions look at every one.

A closed way is a Polygon only when it has at least four references, is not
tagged `area=no`, and is tagged either `area=yes` or with one of these keys:
`building`, `landuse`, `natural`, `leisure`, `amenity`, `boundary`, or
`waterway`. Polygon geometry must contain a closed exterior ring of at least
four positions and is emitted counterclockwise. Every emitted position lies
within longitude -180 to 180 and latitude -90 to 90. Invalid node or way
geometry is skipped and counted. These rules intentionally do not claim osmium parity,
as recorded in `DEVIATIONS.md`.

## Alternatives considered

- RFC 8142 record separators were rejected because the primary consumers are
  line-oriented Unix tools, for which a separator byte is noise. osmium's
  `geojsonseq` output has them by default.
- Osmium's configurable area rule set was rejected for the first version in
  favor of a small, stable rule that can later become configurable.
- Omitting identity properties was rejected because stable feature identity
  is needed for joining and round-tripping exported data.
- Preserving colliding source tags was rejected because duplicate JSON object
  names have ambiguous consumer behavior.
- Reserving only the names a feature actually emits was rejected: whether a
  key such as `@user` came from the source tags or from the metadata would
  then change from feature to feature, and a source tag could pass for
  metadata on an element that carries none.
- Emitting malformed or clockwise polygon rings was rejected because RFC 7946
  gives downstream consumers clear validity and winding expectations.
