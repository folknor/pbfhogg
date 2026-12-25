# ADR-0012: Document library entry points and keep CLI plumbing hidden

Date: 2026-08-20 (revised 2026-12-25)
Status: Accepted

## Decision

Document each [feature group's](0031-group-library-features-by-consumer-job.md)
main entry points when the group ships, with options, results, errors and
examples. Signatures may change before 1.0. Keep the plumbing that
`pbfhogg-cli` needs in the library as `#[doc(hidden)] pub`. The attribute
hides it from generated documentation. Rust visibility is unchanged, so
any downstream crate can call it and a signature change can break callers.

## Alternatives considered

- **Wait for the 1.0 API freeze.** A consumer enabling `subset` needs to
  find the extract API as soon as the feature ships.
- **Move commands into a separate published crate.** Feature groups
  already let consumers omit the command layer, and a crate boundary
  would force shared implementation details into a cross-crate API.
- **Document the whole CLI bridge.** Library users would have to sort
  through CLI plumbing to find the operations their feature provides.
