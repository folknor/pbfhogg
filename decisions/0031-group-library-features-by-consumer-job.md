# ADR-0031: Group library features by consumer job

Date: 2026-12-25
Status: Accepted. Supersedes [0011](0011-commands-feature-stays-partial.md).

## Decision

A library feature names a job a consumer comes to do. With no features the
library reads and writes PBF and needs no optional crates. The default,
`commands`, is only the sum of `osc`, `changes`, `subset`, `transform`,
`inspect`, `geojson`, `geocode-reader` and `geocode-builder`. Only
`changes` needs `osc` and only `geocode-builder` needs `geocode-reader`
among these groups. Compile shared helpers for each group that uses them.
I/O and profiling switches stay independent.

## Alternatives considered

- **Gate only optional dependencies.** A PBF reader would still compile
  unrelated commands even with defaults off.
- **Give each command a feature.** Commands share most of their machinery,
  including the merge engine in `cat` and `sort`, so finer gates save little.
- **Split `derive_changes` off from the rest of `changes`.** One output format
  of the command `diff` would depend on a second feature.
- **Expose internal dependencies as feature dependencies.** Resolving way
  locations for GeoJSON would enable all of `transform` just to share one
  implementation.
- **Start with empty defaults.** That would break existing default users
  as well as those who opted out. Revisit before 1.0 because one dependency
  keeping defaults enables every group for the application.
