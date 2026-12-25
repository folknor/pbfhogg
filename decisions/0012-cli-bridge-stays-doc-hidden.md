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

A group's operations are functions in one public module named after its
feature: `changes` brings `pbfhogg::changes`. Its docs open with what the
group is for, a table of its operations and the errors they share. The
modules that implement the commands are no path to them. Every operation has
one shape:

- the inputs, the output, what else the call cannot do without (a scratch
  directory, tag expressions), `&XOptions`, `&Host`;
- whatever has a sensible default is in the options, which implement
  `Default`, and the default options are a valid request;
- the result is a typed value that fits the job.

Operations have plain verbs for names, not the command's spelling; the table
gives the command. A type that several groups share is at the crate root.

## Alternatives considered

- **Show the command modules at the crate root.** Some twenty modules would
  stand beside the reader's with nothing to say which feature brings which.
- **A builder for each operation.** The library already passes options as
  plain structs, and every option would need a method and a field.
- **Wait for the 1.0 API freeze.** A consumer enabling `subset` needs to
  find the extract API as soon as the feature ships.
- **Move commands into a separate published crate.** Feature groups
  already let consumers omit the command layer, and a crate boundary
  would force shared implementation details into a cross-crate API.
- **Document the whole CLI bridge.** Library users would have to sort
  through CLI plumbing to find the operations their feature provides.
