# Verification findings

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

Findings are as reported by the hunters and have not been verified. Hunters read
source; costs are derived from the code unless an entry says measured. "Reported
by" records which scopes raised a finding and is a fact about the reports, not a
verdict on the code. Entries are in no order of importance.

## VER-165 - No pinned-input fault cell drives sorted simple extract's classify-then-write route

Reported by: the spar accounting of the extract overlap-component item, from a
scout lateral (2026-11-26); read from source.

`crates/lib/tests/fault_extract_input.rs` pins literal open counts
(`Strategy::opens`, simple sorted 6) and transports (`Route::transports`) on
fixtures whose every kind the fused planner admits. Its module doc says a kind
the planner refuses "takes a classify and a write descriptor", but no cell
drives that route on sorted input: neither a wholly unindexed sorted file nor
an indexed one with an overlap that skips a blob or a component over
`EXTRACT_FUSED_COMPONENT_MAX`. That route has CLI and library parity tests
(`classify_then_write` in `crates/cli/tests/cli_extract.rs`,
`non_indexed_parity.rs`) but no pinned-input or cancellation cell, and real-data
verify cannot tell which route ran (reference/verify.md). Add a declared route
for it in the `pinned_cell::check` driver, single and multi.

Kind: coverage gap.

## VER-166 - No cancellation cell runs merge-changes --simplify

Reported by: the spar accounting of the merge-changes simplify item, from a
scout lateral (2026-11-26); read from source.

The `merge_changes` scenario in `crates/lib/tests/cancel.rs` runs
`MergeMode::Stream` only; `MergeMode::Simplify` appears in
`osc_parser_parity.rs`, the `merge_changes/mod.rs` unit tests and the CLI tests,
none of which trips cancellation. Simplify has its own stages (render jobs,
the dedupe sort and scan, per-action emit, the serial drain) and its own
`cancel.check()` points, and `docs/cli/commands.md` states its in-memory dedupe
has no cancellation point inside it. Add a simplify scenario so a cancel during
render or emit is held to the same no-publication outcome as the stream path.

Kind: coverage gap.

## VER-167 - No test pins that an input failure outranks a version regression in simplify

Reported by: the spar accounting of the merge-changes simplify item, from a
scout lateral (2026-11-26); read from source and tests.

`simplify.rs` documents that every input is read to its end before dedupe, so
an input failure always outranks a version regression. No test feeds simplify
an input that both regresses a version and is malformed or truncated later
(in the same or a later input): the truncation and refusal tests in
`cli_merge_changes.rs` and `osc_parser_parity.rs` carry no regression, and
`rendered_simplify_reports_the_owned_regression` and the verifier's
`expect_regression` pin only which regression is reported among several. Any
redesign that reduces before every input is read could invert the precedence
silently. Add a cell with a regression in input 1 and a malformed element in
input 2, expecting the input error.

Kind: coverage gap.

## VER-168 - No test pins degrade's truncation-over-missing-indexdata precedence

Reported by: the spar accounting of the io_uring range-read item, from a
scout lateral (2026-11-30); read from source, tests and the stashed patch.

`degrade_passthrough` (`crates/lib/src/commands/degrade/mod.rs`) refuses a
blob whose header lacks indexdata only after `next_raw` has read the whole
frame, so a truncated body is reported ahead of the missing indexdata.
That order holds structurally and nothing tests it. The regression that
pinned it, `degrade_reports_truncated_payload_before_missing_index_to_corrupt`,
exists only in `notes/stashed-perf-003-degrade-read-into-frame.patch`,
although the trial's record in `reference/performance/repack-degrade.md`
mentions a CLI regression for exactly this case passing.
`crates/cli/tests/cli_truncation_sweep.rs` does not cover degrade. Any
rework of the passthrough walk (a header-first read, a header-plus-range
sink) could invert the precedence silently. Land the CLI cell: a data
frame truncated mid-body whose header also lacks indexdata, expecting
"frame truncated: its BlobHeader declares" and no output.

Kind: coverage gap.

## VER-170 - No test drives single-region node-frame reuse with a polygon region

Reported by: the spar accounting of the multi-extract node-frame widening,
from a scout lateral (2026-11-30); read from source by the filer.

Single-region complete-ways and smart extract speculate node frames for
polygon regions too: `node_hits` in
`crates/lib/src/commands/extract/node_frames.rs` takes its non-bbox branch
and tests each dense column point with `Region::contains_decimicro`. Every
single-region frame test in that module builds a `Region::Bbox`; only the
multi test (`multi_extract_reuses_all_destinations_only_without_completion`)
uses a polygon, through the multi classifier, not `node_hits`. No record
reports frame counters for a single-region polygon run either. Add a
byte-parity cell against the frames-disabled run for a polygon region on
indexed and unindexed input, with a node on the polygon boundary and a
completion ID inside a hit blob.

Kind: coverage gap.

## VER-171 - No CLI cell pins multi-extract's refusal of partially indexed input

Reported by: the spar accounting of the multi-extract node-frame widening,
from a scout lateral (2026-11-30); read from source by the filer.

The partial-index table in `crates/cli/tests/cli_input_contract.rs` has
rows for single-region `extract` (complete, `--simple`, `--smart`) as
refusing partial input, but none for `extract --config`, although
`extract_config` is a defined row builder used elsewhere in the file. No
library test drives a partially indexed file into the multi dependency
engine either. Since multi node-frame eligibility became per blob, the
engine has no input-wide indexdata gate, and the ruling that removed it
rests on the shared frame walk refusing partial input before
classification. Nothing pins that refusal on the multi route. Add `extract --config` rows (complete-ways and smart, with and
without `--force`) expecting the partial-index refusal.

Kind: coverage gap.

## VER-169 - No test drives the oversize cut on ALTW's decode-all fallback

Reported by: the spar accounting of the worker-framing item, from a scout
lateral (2026-11-30); read from source and tests.

`docs/cli/commands.md` promises that add-locations-to-ways cuts a way blob
grown past the payload limit "under every index strategy and the `--force`
fallback alike". The decode-all fallback (`write_output_decode_all` in
`crates/lib/src/commands/altw/mod.rs`) runs `fit_output` inside the read
pipeline's fused transform, a different site from sparse and external.
`a_way_blob_grown_past_the_limit_is_cut_with_its_member_bits`
(`crates/cli/tests/cli_inject_prepass.rs`) covers the indexed backends;
no test by name runs the fallback on an input without indexdata whose
blob grows past the limit, and `crates/lib/tests/oversize_location.rs`
covers tags-filter only. The only decode-all test,
`sparse_decode_all_reads_only_the_pinned_input`, pins transport. Add a cell
with `--force` on an unindexed fixture whose located way blob must be cut,
checking the cut output and a single uncuttable way's refusal.

Kind: coverage gap.
