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
(2026-12-26); narrowed by the implementer of the pinned input, claims note and
direct refusal tests (2026-12-27).

Swept for `WireFormat`: every test that expects it names the message, which the
source-policy rule `any_error` now asks for, and none was found refused for
another fault than its own. What is left was not looked at:

- `InvalidData`, `InvalidArgument` and `Internal` carry a message too, and some
  seventy tests expect one of them by the kind alone. Their messages are built at
  run time, so a test would compare a part of the text.
- The rule sees patterns. A test that binds the message and never compares it,
  or compares two errors by `std::mem::discriminant`, passes it. The three such
  comparisons there were are gone.
- The experiment that made the refusal of a missing required field panic, to see
  which tests meet it, was run over the `full` profile and found nothing wrong.
  It left out `full_registered_pool_instrument` and the tests that only other
  feature sets build.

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

## VER-201 - What the verify checks leave unjudged

Reported by: the implementer of the time-filter, inspect, digest and hidden
change checks (2026-12-26); read from source. Coverage gaps.

- An inline way coordinate is compared only as osmium decodes it, at 1e-7
  degrees, and finer digits not at all: the `digest` check's edits are spelled
  in OPL, which has no finer coordinate and no metadata field that is absent
  rather than zero, and no edit changes an object's visibility, which `full`
  covers. `cli_digest.rs` covers all three. Verifier-written PBF bytes (the
  frame reader's own tests build some) would let the check judge them on a file
  no pbfhogg code made.
- The `inspect` check leaves out what osmium has no word for: blob counts and
  sizes per kind, `--blocks`, `--anomalies`, the ordering runs, `--locations`,
  `--get`, and the bit widths and packed bytes of `--nodes`. The first few could
  be held to the verifier's own frame walk, which already reads the kind and
  size of every blob, and `--get` to the JSON of the same file.
- libosmium cuts a timestamp outside 1 to `u32::MAX - 1` seconds before the
  verifier sees a record, so neither `time-filter` nor `inspect` can tell that
  an input has one. `reference/verify.md` states it as a precondition. The
  verifier's frame reader could read the timestamps and refuse such a file.

## VER-202 - The time-filter check has never read a real history file

Reported by: the implementer of the time-filter check (2026-12-26). An idea,
not tried.

The check's history is made by `osmium apply-changes --with-history` from a
snapshot and one change file, so nearly every object has one version and none
has more than a few. No dataset is a history extract. Registering one (Fiji's
is small) would let the same check judge it as its input.

## VER-203 - No test has a delete entry that says visible="true"

Reported by: the scout and implementer of the hidden changes check
(2026-12-26). Unverified, read from the vendored source.

libosmium's XML reader (`xml_input_format.hpp`) applies the section of a change
file before the attributes, so an explicit `visible="true"` inside `<delete>`
may make the object visible again to osmium, while pbfhogg goes by the section.
The other way for the two to disagree, a create or modify with
`visible="false"`, is judged by `verify hidden-changes`. No check or test has
the delete form.

## VER-204 - What the cancellation and worker defect tests do not reach

Reported by: the implementer of the cancellation and host method tests
(2026-12-26).

- A coverage gap, read from source: a worker's defect is driven through whole
  runs of the operations in `fault_worker_defect.rs` alone. The hook
  (`FaultPlan::worker_defect_at_blob`) sits where the engines of
  `scan::classify` read a body and in renumber's node pass. Workers that read
  bodies another way (apply-changes, the external join of
  add-locations-to-ways, sort, the geocode builder, the pipelined readers) have
  no such run.
- An idea, not tried: the `cancel` sweeps trip the token at a sample of a
  scenario's checkpoints, and only the simplification of changes has a test that
  says in which stages. A test could run each scenario once, list the markers it
  emits, and trip the token at every one, allowing for markers after the last
  checkpoint and for those whose order depends on threads.
- An idea: modes in the `sweeps!` registry of `crates/lib/tests/cancel.rs` that
  emit nothing to tell them apart are held by words alone (one worker or two in
  `diff`, `diff_stats` and `derive_changes`, and most scenarios of operations
  with a single one). A counter of merge workers in the diff engines would hold
  the first.

## VER-205 - Test descriptions of which route a fixture takes are held by nothing

Reported by: the implementer of the cancellation and host method tests
(2026-12-26). A suspicion, not searched.

A cancellation scenario that claimed to run the two-pass route of a simple
multi-extract ran the fused one, because its fixture had too few blobs that
share IDs. A marker holds that scenario now. Other test files describe the route
their fixtures take in comments only.

## VER-207 - What the tests of a refused direct open do not reach

Reported by: the implementer of the direct refusal arm (2026-12-27); read from
source.

- No whole operation runs with an output backend (`OutputBackend::Direct` or
  io_uring) refused `O_DIRECT` at the staging file. `direct_io::create_for_write`
  has no such fault; `refuse_output_backend` stands in for the whole backend.
- The refusal arm of the pinned cells refuses direct opens of the input alone.
  `apply-changes` on its owned route and the entries without a pinned cell with a
  direct open have none; the splice route has one.
- No CLI test was found that shows what a user sees when the file system refuses
  `--direct-io`: exit status 3 and the text. The library error is tested. A FIFO
  will not do as an input, since it is refused earlier as not a regular file, and
  a file under `/proc` would be refused by the kernel. Not checked: whether a
  test covers the status through a hook.
- On a file system that refuses direct I/O a direct pinned cell ends at its
  reference, so the opens, error text and untouched destination of a real
  refusal are not checked there. The injected arm checks them elsewhere.
- Idea, unverified: no test looks at what `diff` wrote to the caller's writer
  when a direct open is refused. It opens both inputs before it writes, so
  nothing should be there, but the test drops the buffer on an error (`run` in
  `fault_diff_input.rs`) and no document promises an untouched writer.

Kind: coverage gap.

## VER-208 - Complete-ways and smart pinned cells do not check which phases ran

Reported by: the implementer of the direct refusal arm (2026-12-27). An idea.

The complete-ways and smart cells of `fault_extract_input.rs` check that each
output has elements of every kind, but not which phases ran. Their engines emit
markers that a cell could declare, as the simple routes do.

Kind: coverage gap.

## VER-209 - Two fixtures that can carry a second fault

Reported by: the implementers of the direct refusal arm and of the wording pass
(2026-12-27); read from source.

- `guard_cases` in `read/frame_conformance_tests.rs` has a second `OSMHeader`
  whose datasize is 0 and pins that the size is what is refused. Which of two
  faults is reported is not promised, so the case holds an order nobody promised.
- `mutate_blob_payload` (`crates/lib/tests/common/adversarial.rs`) rebuilds the
  BlobHeader with fields 1 to 4 only, and its doc does not say that the
  way-member bitmap (field 5) is dropped. On a way blob of a file that declares
  `pbfhogg.WayMembers-v1`, a test that means to change the payload would add a
  second fault. Unverified: no test was found or ruled out that does so.

Kind: weak tests.

## VER-210 - Printed commands are compared as text and never run through a shell

Reported by: the scout and implementer of the advice item (2026-12-27); read
from source.

- No test runs a `$'...'` word through a shell; it was tried once by hand in bash
  and zsh. The tests hold the printed text, and a decoder in `pbfhogg-verify`
  reads the form.
- That decoder (`advice_operands`, `verify_input_order.rs`) compares the word to
  the operand and never hands it to the command line parser, so two spellings of
  one path can be judged differently there. `printed_recipe` in
  `cli_flag_contract.rs` runs the command but splits one line on whitespace, so
  it cannot read a quoted word.

Kind: coverage gap.

## VER-211 - verify inspect compares shown coordinates only to 1e-7 degrees

Reported by: the implementer of the message wording (2026-12-27). Known limits
of the check, read from source.

- `inspect --show` prints every digit of a coordinate, and the check compares
  with osmium down to 1e-7 degrees. The digits past that, printed for a file
  with a finer granularity or an offset, are held by pbfhogg's own tests
  alone. A coordinate reader in the verifier, independent of pbfhogg, would
  close it.
- A file with a node coordinate that does not fit 32 bits of 1e-7 degrees
  cannot go through the whole inspect check: `--extended` and `--nodes` refuse
  it by contract, and osmium has no number for the coordinate. So the branch
  that calls a shown coordinate incomparable is otherwise reached only if
  `--show` prints one wrong.

Kind: known limit.

## VER-212 - extract_many and external add-locations-to-ways lack backend cells

Reported by: the implementer of the editorial choices (2026-12-27). A coverage
gap.

`crates/lib/tests/output_backend.rs` runs the other operations that take an
output backend on each one the build has. `extract_many`, which opens a writer
per region, has no cell, so nothing in that file shows that it honours the
backend named; whether another test does was not looked at. External
add-locations-to-ways has only the buffered and parallel backends there;
`process_nofile.rs` runs the direct and io_uring ones.

Kind: coverage gap.
