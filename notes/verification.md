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

## VER-176 - No pinned-input fault cell drives forced complete-ways or smart extract

Reported by: the scouts of the forced unindexed complete-ways and smart
routing item (2026-12-08); read from source.

`crates/lib/tests/fault_extract_input.rs` has one route without indexdata,
`Route::raw_simple`, and `Route::opens` and `Route::transports` branch on
`!indexed && sorted` whatever the strategy, so a forced complete-ways or
smart route added there would be held to simple's expected opens and
transports. Those routes now observe every blob in node classify and cut
the later phases and the write by the observation, covered by the parity
tests in `crates/lib/tests/non_indexed_parity.rs` and `node_frames.rs` and
by `verify extract` and `verify multi-extract` on `--variant raw`, but by no
pinned-input or cancellation cell. Make the expected lists strategy-aware
and declare forced complete-ways and smart routes, single and multi.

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

## VER-178 - verify all on input that repeats IDs without declaring history stops at the first refusal

Reported by: the implementer of the repeated-ID route test, with its spar
partner (2026-12-01); read from source, not run.

`verify all` runs a history-only suite (extract and multi-extract) on input
whose header declares `HistoricalInformation`, and the ordinary suite on
everything else. Input that repeats IDs without the declaration, such as
Denmark's `sort-wide-overlap` snapshot, therefore meets every check, and the
first that refuses a repeat stops the suite as a verifier error:
field-policies when its slice of the first IDs holds one, else `sort`.
extract and multi-extract both judge such input individually (multi-extract
by record sequence, extract refusing it only where osmium reads it out of
order), but the suite never reaches them. The header-only gate cannot see
these repeats; extending the history-only suite to them needs a whole-input
repeat reading before the first check (osmium fileinfo, plus a sorted copy
on unordered input), at one more full read per suite run.

Kind: tooling gap.

## VER-180 - Options of the subset and transform operations no test runs through the library

Reported by: the scouts, implementers and spar partners of the `subset` and
`transform` entry points (2026-12-25); from test names, best effort.

- No test shows that a fixed `parallelism` caps the workers of tags-filter's
  reference route. They are scoped threads, which `built_pool_spawn_fail_at`
  does not see. The single pass has a test.
- No test runs the `subset` operations with each named output backend.
  `output_backend.rs` covers apply-changes and add-locations-to-ways.
- No test was seen for an empty expression slice together with `invert` and
  the indexdata admission.
- The command line does not offer `Uring` for `concatenate` with cleaning, a
  type filter or repair, nor for `reindex` and `renumber`, and the library
  accepts it. No test was seen that runs them.

Kind: coverage gap.

## VER-181 - verify has no time-filter check

Reported by: the implementer of the `subset` filter entry points (2026-12-25);
read from source.

`brokkr run verify` has no check for time-filter, so nothing compares it with
osmium on real data. Not measured whether the denmark files would allow one:
they have no history.

Kind: coverage gap.

## VER-182 - fixed-resources-executor proves nothing on a dataset without nodes or ways

Reported by: the implementer of the `transform` entry points (2026-12-25); not
checked.

The library scenario `fixed-resources-executor` now filters nodes and ways, so
on a raw dataset that has neither it proves nothing, as its module comment
says. Whether it should build its own input instead was not considered.

Kind: coverage gap.

## VER-184 - repack, degrade and add-locations-to-ways promises no library test holds

Reported by: the implementer of the last `transform` entry points (2026-12-25);
from test names, best effort.

- No library test runs `repack` or `degrade` with a named output backend.
- None shows that `add_locations_to_ways` drops, or warns of, prepass fields
  that the input has and the run does not renew, which its docs promise.

Kind: coverage gap.

## VER-185 - verify compares neither forced add-locations-to-ways nor digest

Reported by: the implementers of the last `transform` entry points and of the
`inspect` digest (2026-12-25 and 2026-12-26); read from source.

`crates/verify` passes `--force` on unindexed input for other commands but not
for add-locations-to-ways, so that route is never compared with osmium on real
data. `digest` has no check of its own; only the add-locations-to-ways check
uses its full form.

Kind: coverage gap.

## VER-186 - Behaviour of the inspect operations that no test pins

Reported by: the implementer of the `inspect` entry points (2026-12-26); not
checked beyond test names.

- That a malformed tag expression is refused before an ineffective `--force` in
  `inspect tags`. The library test for a malformed expression is gone, since the
  library now takes parsed expressions; a command line test remains.
- That `ErrorKind::Panicked` ends the call for the paired ID and reference check
  even where one check has an outcome. `Internal` is tested in the rule and in
  one phase, neither in the pass over an unindexed file. A panicking worker is
  raised again by `threads.rs` and may never arrive there as an error.
- `check_ids` alone takes damaged blobs in file order, after what the header
  walk refuses, so it should name the same fault every run. Its docs do not
  promise that and no test was looked for.
- `inspect --show` prints after the run is decided, so a run cancelled at the
  last moment no longer prints and then fails. No test covers it.
- `FoundElement` has no census ticket on purpose. The test shows that the
  invocation can be sealed while one is kept, which it could with a ticket too.
- No test replaces the input between the two reads of `inspect_get` (the report
  shares the code and has one), gives a blob all of the construction, timestamp
  and coordinate faults at once, gives `summarize_blob_indexes` indexdata that
  is there and cannot be read, or checks the report text's block numbers behind
  a frame of an unknown type.

Kind: coverage gap.

## VER-187 - verify has no check for inspect beyond inspect tags

Reported by: the implementers of the `inspect` entry points (2026-12-26).

`brokkr run verify` compares none of `inspect --show`, `inspect --nodes` or the
report with another tool. The count and ranges of nodes, and the report's
counts, box, timestamps and order, could be compared with `osmium fileinfo -e
-j`, and one element with `osmium getid -f opl`; both were done by hand on the
indexed Denmark file and agreed. The histogram and the packed bytes of
`--nodes` have no other tool to compare with.

Kind: coverage gap.

## VER-188 - Failure paths of the export operations that no test drives

Reported by: the implementer of the `geojson` entry points (2026-12-26).

- No test cancels from inside the writer, at a chosen write or at the flush,
  for `export` or `locate_and_export_ways`. The cancel sweeps trip at
  checkpoints and look at files and scratch, not at what a writer has got.
- No test has a writing failure in `locate_and_export_ways` together with a
  refused element. Missing nodes against refused elements is ordered by a CLI
  test, and missing nodes against writing failures by a library test.

Kind: coverage gap.

## VER-189 - The cancellation inventory counts modules, not operations

Reported by: the implementer of making `commands` private and its spar partner
(2026-12-26); read from source.

`crates/lib/tests/cancel.rs` and the source-policy rule `command_modules` count
modules. A further operation in a module that is swept already, or one put in a
helper such as `prepared` or `relation_closure`, is noticed by nothing: the
`cat` scenario runs `concatenate` alone, so `transform::merge` and `reindex`
have no cancellation scenario. One idea, not done: an audit holding the
functions the group modules re-export, hidden `degrade` included, against the
scenarios that call them; it has to tell operations from parsers and option
types and needs a new notion in the registry.

The rule also does not prove that `sweeps!` makes a test of every name, does
not follow a command placed outside `crates/lib/src/commands/` (the geocode
builder is one), does not expand macros, takes `src/lib.rs` for the library's
root, and refuses any attribute on the `sweeps!` call, which is stricter than
needed. `geocode_builder` is taken out of the sweep list by a filter and a
`+ 1`, and is the rule's exception; naming the scenarios outside `commands`
separately was thought of and not done.

Kind: coverage gap.

## VER-190 - verify cannot judge hidden creates and modifies in a change file

Reported by: the implementer of the count-overflow fix and its spar partner
(2026-12-26).

- `crates/verify/src/checks/apply_model.rs` refuses a change file with a create
  or modify whose `visible` is not `true`, as undefined in pbfhogg. It is
  defined: `visible="false"` is a deletion. So `brokkr run verify apply-changes`
  cannot judge such a file, nor the pairing of filtering changes and then
  applying them. `reference/verify.md` states the exclusion. Spellings other
  than `true` and `false` stay out of reach, since libosmium refuses them.
- Denmark's change file holds no hidden create or modify, so
  `verify tags-filter --input-kind osc` passed with none of them; other datasets
  were not looked at. A small fixed fixture inside the check, as `merge-changes`
  has, would cover them.

Kind: coverage gap.

## VER-191 - Refusal paths no test drives

Reported by: the implementers of making `commands` private and of the
count-overflow fix (2026-12-26).

- A sum that does not fit in `apply_changes` while the scanner waits at the
  node-to-way barrier under `locations_on_ways`, with way work to come. By
  reading, the refusal takes the path of every other drain failure, which
  `fault_apply_changes.rs` tests.
- A negative number of seconds, and the date meaning the same, in
  `--output-header osmosis_replication_timestamp=`. The `time-filter` cutoff has
  such a test.

Kind: coverage gap.

