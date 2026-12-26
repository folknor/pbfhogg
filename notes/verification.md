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
fixtures whose every kind the fused planner admits, and pins simple on wholly
unindexed input, sorted or not. Its module doc says a kind the planner refuses
"takes a classify and a write descriptor", but no cell drives that route on
sorted indexed input: an overlap that skips a blob or a component over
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

## VER-166 - Whether the simplify cancellation scenario reaches render and emit

Reported by: the spar accounting of the merge-changes simplify item
(2026-11-26); narrowed 2026-12-26.

`simplify_changes` has a scenario in `crates/lib/tests/cancel.rs`. It has not
been looked at whether the sampled checkpoints reach its render and emit
stages, so that a cancel there is held to no publication.

Kind: not verified.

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

## VER-182 - fixed-resources-executor proves nothing on a dataset without nodes or ways

Reported by: the implementer of the `transform` entry points (2026-12-25); not
checked.

The library scenario `fixed-resources-executor` now filters nodes and ways, so
on a raw dataset that has neither it proves nothing, as its module comment
says. Whether it should build its own input instead was not considered.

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

## VER-192 - Failures of headers and workers that no test drives through an operation

Reported by: the implementer of the errors-and-limits work (2026-12-26); read
from source.

- The test of an unreadable leading header
  (`subset_operations_locate_an_unreadable_leading_header` in
  `corrupt_input.rs`) covers `extract` and both routes of `filter_by_tags`, not
  `extract_many`, whose routes read the header the same way.
- No test drives a real defect of a worker through a whole command beside a
  partially indexed file. The arbitration (`stream_discovery`), the predicate
  and `PhaseRun::take_defect` are tested on their own, and the early return in
  `renumber_external_to` by nothing. A fault hook that makes a worker return an
  internal error would serve all of them.

Kind: coverage gap.

## VER-193 - What the cancellation sweeps and their source rules do not hold

Reported by: the implementer of one public path per item (2026-12-26); read
from source.

- Methods that take a host are in no inventory: `ElementIds::from_pbf`,
  `RunScratch::create`, `PinnedInput::pin`, `ElementReader::open_with`,
  `PbfWriter::to_path_with` and others. The first reaches the same work as the
  swept hidden `subset::read_ids_from_pbf`.
- The modes of an operation are described in words in `sweeps!` and held by
  nothing. Two such texts were wrong when the registry was rebuilt. The rule
  also cannot tell that a call in a branch is reached.
- By those texts, `concatenate` with repair or with unindexed input, serial runs
  of the change operations, and polygons in extracts have no scenario.
- An operation is known by `&Host` in its signature, so an alias of `Host`
  imported from another file escapes the rule. None exists.

Kind: coverage gap.

## VER-194 - The synchronous direct writer was never run at size

Reported by: the implementer of one public path per item (2026-12-26).

`PbfWriter::to_path_direct_sync` is tested for a round trip, a second flush and
a refused write, with no run at size and no measurement. No operation uses it.
It also moves none of the counters `writer_direct_write_calls` and
`writer_direct_write_bytes`, which count `FileWriter`, as the comment there
says.

Kind: coverage gap.

## VER-195 - No test looks for the unverified-counts note of add-locations-to-ways

Reported by: the implementer of keeping claimed counts apart (2026-12-26);
searched by name.

The CLI tests check the pointer to `check --index` that follows a summary with
claimed counts for `diff` and `apply-changes`. For `add-locations-to-ways`,
`cli_add_locations_to_ways.rs` pins the summary line of the claims and no test
was found that looks for the `cli.unverified_indexdata` note.

Kind: coverage gap.

## VER-196 - No test runs an operation where the file system refuses O_DIRECT

Reported by: the implementer of refusing direct reads at the open (2026-12-26).
Not verified.

No test runs a whole operation on an input that refuses `O_DIRECT`, so that the
front read is what fails it and the error is `PlatformUnsupported`. The order of
the opens and the refusal of one open are each tested. The hosts the tests run
on accept `O_DIRECT` where the tests write, so it would take a fault hook in
`PinnedInput::hooked` that refuses an open.

Kind: coverage gap.

## VER-197 - The independent decoder may repeat faults of the code

Reported by: the implementer of the error-kind decisions (2026-12-26). A
suspicion, not verified.

The decoder in `crates/lib/tests/common/model.rs` took user string index 0 as
"no user" for a packed node without a version, as the production code did, so
no comparison between them could show the fault. Both are corrected. Its other
rules may also have been written from the code and not from the format, and
could hide a fault in the same way. Nobody has compared them with the format.

Kind: not verified.

## VER-198 - A test of malformed input can pass for another fault than its own

Reported by: the implementer of refusing elements without a required field
(2026-12-26).

- The test helper `scan_block_tags` (`blob_meta/mod.rs`) returns an `Option`
  and drops the error, so a test asserting "no tag index for a group of mixed
  kinds" also passes for a block refused as malformed. The fixtures that did so
  now have valid elements; a helper that fails on an error would hold them to
  it. Others may do the same; not swept.
- Since a required field is refused, malformed-input tests whose fixtures lacked
  one met that fault first. They were found by making the refusal panic and
  reading which tests of the fast tier failed. `tier2`, `tier3` and `serial`
  were not looked through this way.
- An idea, not worked out: no sweep looks for a test refused for another reason
  than the one it names. Comparing only the discriminant of the error kind, as
  `selected_fields_preserve_error_kinds_for_malformed_tags_and_metadata` does
  (`read/block.rs`), cannot show it.

Kind: weak tests.

## VER-199 - Reports after a publication and second reads that no test drives

Reported by: the implementer of keeping the result of an unsynced publication
(2026-12-26).

- `crates/lib/tests/reread_errors.rs` cuts a file short from an instrument
  marker to make one later read fail. No other pass that reads a blob again has
  such a test (`apply-changes`, `cat --dedupe`, `sort`, `renumber`, the
  external join). The spar partner read them and found they locate their
  errors; nothing was run. An idea.
- `a_published_but_unsynced_run_reports_what_it_wrote`
  (`cli_output_contract.rs`) leaves the index builder's wall time line out of
  its comparison, and no row makes `renumber` print its warnings after the
  summary.

Kind: coverage gap.

## VER-200 - Two refusals around claimed counts that no test reaches

Reported by: the implementer of taking impossible indexdata for none
(2026-12-26).

- A sum of claims that does not fit 64 bits takes 2^39 blobs since one claim is
  bounded by 2^25, so it cannot be tested end to end. `add_claimed`
  (`blob_meta/mod.rs`) has a unit test; that each operation puts the error at
  its input is read from source only.
- `degrade --corrupt-indexdata` lowers the claimed count where raising it would
  pass what a reader takes for a claim (`corrupted_index` in
  `commands/degrade/mod.rs`). No test reaches that branch: the honest indexdata
  would have to claim more than about 32.5 million elements in one blob.

Kind: coverage gap.

