# Dev tooling defects

```
1. An entry is removed entirely when completely resolved. No historical record
   stays here.
2. Stable IDs never change and are never reused; removal leaves a gap.
3. An entry adjudicated against, verified incorrect, or whose outcome is that no
   action is taken owes comments at the code sites it names - and, where the
   claim touches a documented contract, the relevant `reference/` or `docs/`
   page - before the entry is removed, so the finding is not hunted again.
4. Once all findings are resolved, the file gets deleted.
5. Finding IDs are never written into the code or other documents. They are
   stable only until this document is drained; the next hunt writes new ones,
   and they are never deduplicated through git history. Carry the context
   inline instead.
```

Defects from the 2026-11-17 defect hunt in the dev-only crates:
`pbfhogg-verify`, `pbfhogg-datasets` with `pbfhogg-devkit`, `pbfhogg-library`
with `pbfhogg-harness`, and `pbfhogg-bench` with its Lua scripts. Every
finding was made by one codex hunter per scope reading source at `63d4ec1d`.
None was built, run or reproduced, and the bracketed priority is the hunter's
own label.
Entries are in no order of importance.

## TOOL-047 - A reference run over a pbfhogg output fails by presumption

Reported by: the spar on the verifier's error classification (2026-11-24);
narrowed by the spar that gave every reference input its producer.

An unaccepted reference exit on a run that read any pbfhogg output fails
its check, because osmium names no file in its refusal. The one mixed run
left (`derive-changes-cross.1`, osmium applying pbfhogg's OSC to the base in
`verify diff --format osc`) runs after osmium has read the base in runs
reading no pbfhogg output, so a base osmium refuses is a verifier error
first. What remains: an osmium exit independent of every input (an output
write error, a crash) on a run with a pbfhogg operand still reads as
pbfhogg's; telling those apart needs evidence the exit alone does not
carry. `reference/verify.md` "Results" records it as a presumption.

## TOOL-053 - A grouped OPL decode raises the first failure in plan order

Reported by: the spar on the reference-provenance change (2026-11-24); read
from source, not reproduced.

`acquire_missing` in `crates/verify/src/opl_compare.rs` settles a launch
group of osmium decodes, then propagates the first per-run error in plan
order. When both operands of a comparison fail to decode, one as a verifier
error (it read no pbfhogg output) and one as a check failure (a pbfhogg
output), operand order decides whether the suite stops with exit 2 or
records a FAIL. The contract gives a recorded failure precedence over
ENVIRONMENT only, so either outcome is defensible, but it should be chosen
explicitly and both diagnostics kept.

## TOOL-115 - The shared test helper gate ban lists consumer features by hand

Reported by: the scouts and the implementer of the per-feature sweeps
(2026-12-25), lateral; read from source.

The textlint `no-library-feature-gates-in-tests-common` in
`brokkr.d/lints.toml` names the library's consumer features in its pattern.
The `features` rule in `crates/source-policy` also holds that list, and
refuses a feature it does not know, but nothing ties the textlint to it. A
new consumer feature that is added to the rule and not to the pattern can
then gate something in `crates/lib/tests/common`, which `pbfhogg-cli` shares
and where the feature does not exist, so CLI tests drop out of every sweep
with nothing failing. Either the source-policy rule takes over the ban, or it
checks that the pattern names every consumer feature.

## TOOL-116 - The disallowed_methods comment in Cargo.toml names too few files

Reported by: the scout of the `transform` entry points (2026-12-25); read from
source.

The comment beside `disallowed_methods = "allow"` in the root `Cargo.toml`
says the lint is denied at module level in `crates/lib/src/commands/mod.rs`
and `crates/cli/src/lib.rs`. `crates/lib/src/lib.rs` denies it for the whole
library outside tests.

## TOOL-117 - The OSC key rule is written twice with nothing holding it together

Reported by: the review of the stray edits (2026-12-25); idea.

The rule exists in `osc_sequence` (`crates/devkit/src/registry.rs`) and in
`benches/lib/osc.lua`, with different refusal texts and no test that holds
them together. The Lua side cannot call the Rust side, so a shared list of
cases is the most that is possible.

## TOOL-060 - verify inspect-tags fails a NUL key instead of erroring

Reported by: the spar accounting of the verify fixture chain, from a scout
lateral (2026-11-25); read from source, not reproduced.

reference/verify.md (inspect-tags) and the module doc of
`crates/verify/src/checks/inspect_tags.rs` both say a pbfhogg key holding a
NUL makes the check an error, not a verdict, because libosmium cannot count
such a key. The code returns `Error::Failed`, which `conclude` in
`crates/verify/src/harness.rs` reports as FAIL with exit 1, and the
inspect-tags fixture's `nul` case pins `CheckStatus::Failed`. `Error`'s own
doc puts an unsupported comparison domain under `Tool` (ERROR, exit 2). Either
the return becomes `Error::tool` and the fixture case moves with it, or the
two documents are reworded to say FAIL.

## TOOL-118 - The error construction ban misses the crate-root spelling

Reported by: the scout of the advice item (2026-12-26). A defect in a lint, read
from source.

`no-error-kind-construction` (`brokkr.d/lints.toml`) matches
`new_error(ErrorKind::` with an optional `crate::error::` before `ErrorKind`.
`new_error(crate::ErrorKind::...)` passes it. The one such call known was
removed, but the next would pass too.

## TOOL-119 - What the cancellation inventory rule does not see

Reported by: the implementer of the cancellation and host method tests
(2026-12-26). A missing check; none of these was found in the source then.

The source-policy rule that wants a cancellation test for every public method
taking a `&Host` does not see trait methods or methods a macro makes, and counts
two methods of one name on different forms of a generic type as one. Nothing
checks that none of the three appears.

## TOOL-120 - The library harness reports SparseExportOverBudget as other

Reported by: the implementer of the advice item (2026-12-26). An observation.

`crates/harness/src/outcome.rs` names nearly every error kind and lets
`SparseExportOverBudget` fall to `other`.

# From the 2026-11-21 verifier performance hunt

Defects the performance hunters found while reading the code at `e8377a78`.
The raw hunt reports are in git at `ba61b2b8` and the filed findings at
`e3782a4f`. None was reproduced.

## TOOL-046 - A moved input turns a verifier error into ENVIRONMENT

Reported by: the PERF-066 spar (codex), verified at the code.

`Harness::run_check` (`crates/verify/src/harness.rs`) keeps `Interrupted`
and `Unsettled` from the check, but for every other result computes
`validation.and(result)`: when the final input revalidation fails, its
`Environment` replaces the check's own error. A `Tool` error (for example a
stderr overflow, which reference/verify.md says is a verifier error, exit 2)
becomes ENVIRONMENT and `all` continues. Decide which wins; the contract
reads as if the verifier error should, so `Tool` probably belongs in the
pass-through arm beside `Interrupted` and `Unsettled`. Left for the user
because it changes which outcomes stop a suite.

## TOOL-114 - Verifier-written listings and osmium OPL refusals still read as FAIL

Reported by: the TOOL-111 implementer (2026-12-08), lateral; read from source.

`ListingReader::next_record` and `ListingFile::at` in
`crates/verify/src/verify_change_listing.rs` return `Error::Failed` for a
listing record they cannot parse, though every listing is a file the
verifier itself wrote; and `opl_lines` in
`crates/verify/src/checks/apply_changes.rs` returns `Error::Failed` when it
cannot open, or finds truncated, an OPL that osmium wrote from inputs only.
Neither is a fact about pbfhogg. The error.rs doc says malformed tool
reports are `Failed`, which may be the intended reading for these; decide
and either reclassify as `Error::Tool` or state the rule there.
