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

Every `ToolRun` input now names who wrote it, and an unaccepted reference
exit that read no pbfhogg output is a verifier error (exit 2), so a dataset
in a compression libosmium refuses no longer fails `verify sort` and its
kin. A run that read any pbfhogg output still fails its check on any
unaccepted exit, because osmium names no file in its refusal. Two cases
remain misjudged. First, a mixed run can be the first osmium read of the
dataset: `verify diff --format osc` on sorted input builds `new.osm.pbf`
with pbfhogg apply-changes (which passes the base's blobs through), and its
first osmium launch is `osmium derive-changes BASE NEW`, so a zstd base
fails it as pbfhogg's. A full osmium decode of the base before that launch,
as a run reading no pbfhogg output, would settle the prerequisite. Second,
an osmium exit independent of every input (an output write error, a crash)
on a run with a pbfhogg operand still reads as pbfhogg's; telling those
apart needs evidence the exit alone does not carry.

## TOOL-052 - verify merge blames pbfhogg when osmium disagrees with the model

Reported by: lateral of the reference-provenance change (2026-11-24); read
from source, not reproduced.

In `judge` in `crates/verify/src/checks/merge_changes.rs`, an `osmium
merge-changes -s` output that keeps other changes than the verifier's own
model of it predicts returns `Error::Failed` (exit 1), with the message
that the reading of the inputs cannot be trusted. Neither side of that
comparison is pbfhogg's: it is the reference against the verifier's model
over the dataset OSCs and verifier-written fixtures, so the outcome is a
verifier error (`Error::Tool`), not a pbfhogg verdict.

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

## TOOL-007 - verify sort never exercises the unindexed fallback

Reported by: verify (flagged as a coverage limitation).

`checks/sort.rs` never passes `--force`, so selecting an unindexed raw input
exercises the CLI's indexdata refusal rather than sort's supported fallback.

## TOOL-018 - Planet acquisition prints instructions that register the wrong sequence

Reported by: datasets-devkit [P2].

The post-download note (`download.rs`) tells every source to read
`header.replication.sequence` and copy it into the registered PBF entries.
The planet contract in `reference/datasets.md` says that header sequence is
minutely, while this tool downloads daily diffs. Following the instructions
configures the wrong sequence namespace, which `base_seq` then trusts. The
documentation and refusal policy are correct. The operational guidance is
what is wrong.

## TOOL-019 - replace_file promises a rollback it cannot give after the rename

Reported by: datasets-devkit [P3].

The public contract of `replace_file` (`registry.rs`) says a failure leaves
the destination unchanged. But the rename succeeds before the directory
open/fsync, either of which can fail, and the function then returns `Err`
with the new registry already installed. The hunter says the documentation is
what is wrong. The result contract should distinguish failure before
replacement from a replacement whose durability could not be confirmed. The
same hunter's structural note: give publication one complete registry
ownership inventory and one shared acquisition and recovery protocol, because
parsing pins, sequence keys, aliases and ownership separately in each path is
already producing contradictory answers.

## TOOL-028 - diff-text accepts raw inputs that bypass its advertised engine

Reported by: bench.

The registry (`brokkr.d/benches.toml`) and the script describe an
indexed-input benchmark that runs through block-pair work units, but both
variant selectors accept raw inputs, and `benches/diff/diff-text.lua` does no
indexdata probe. Raw variants complete successfully through the sequential
fallback (`diff/mod.rs`), so the measurement does not exercise the documented
workload. The benchmark should establish its indexed-input precondition, as
diff-unindexed establishes the opposite one.

## TOOL-029 - verify derive roundtrips assume osmium apply precedence matches

Reported by: verify (2026-11-17 hunt), narrowed 2026-11-20.

The apply-changes check now judges pbfhogg against its own change model.
The derive roundtrips (`crates/verify/src/checks/derive_changes.rs`) still
apply derived OSCs with osmium and compare with `new` under `CONTENT`. A
derived upsert whose version equals the base's with an earlier valid
timestamp, or a claimless one, would be dropped by osmium's apply
precedence and surface as a content difference blamed on pbfhogg. Traced
from source only; derive emits new's versions, so whether real derives
reach it is unchecked.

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

## TOOL-061 - verify merge-changes argv takes an unused directory

Reported by: the spar accounting of the verify fixture chain, from a scout
lateral (2026-11-25).

`argv` in `crates/verify/src/checks/merge_changes.rs` takes a `_dir: &Path`
it never reads; every caller passes a directory for nothing. Drop the
parameter.

## TOOL-062 - Two bench scripts say snapshot promotion awaits a closed ticket

Reported by: the spar accounting of the sort LocationsOnWays witness item,
from a scout lateral (2026-11-26); read from source.

The headers of `benches/degrade/perturb-pbf.lua` and
`benches/repack/reencode-pbf.lua`, and their version-1 changelog notes in
`brokkr.d/benches.toml`, say snapshot promotion is omitted because it needs
an output-promotion API brokkr has not shipped. That ticket is closed and
the path exists: `brokkr run pbfhogg -- ...` then `pbfhogg-datasets
promote`. Benches deliberately do not promote, so the omission stands;
the reason given is stale. `perturb-pbf` also exposes only `--unsort` of
degrade's perturbations, not `--unsort-intra` or `--drop-ids`.

## TOOL-063 - The Denmark chained and twin snapshots carry no pin

Reported by: the spar accounting of the sort LocationsOnWays witness item,
from a scout lateral (2026-11-26); seen in `brokkr env` output.

`brokkr.d/hosts/bygg.toml` registers `denmark.snapshot.chained` and
`denmark.snapshot.twin` with a file and no `xxhash`, so `brokkr env`
reports "no hash configured" and the sort benches recorded on them
(reference/performance/sort.md) ran on unpinned inputs. Add the hashes
`brokkr env` computes.

## TOOL-064 - Two Denmark snapshots pin the same bytes under different dates

Reported by: the spar accounting of the intra-blob sort witness item,
from a scout lateral (2026-11-26); read from config and `ls -la data`.

`brokkr.d/hosts/bygg.toml` registers `denmark.snapshot.test-unsorted`
(`download_date = "2026-04-28"`) and `denmark.snapshot.unsorted`
(`2026-07-11`) with the same `xxhash` (`bc689783...`), and both files are
495,905,915 bytes. The July commit that split degrade's cross-blob and
intra-blob modes says it regenerated the unsorted snapshot, so
`test-unsorted` now holds the regenerated bytes under the April date and
duplicates the other snapshot. Either retire `test-unsorted` or say in a
config comment that it is a copy, with its real date.

## TOOL-065 - Host config keeps adding expect tables nothing reads

Reported by: the spar accounting of the field-policies slice order item,
from a scout lateral (2026-11-26); read from config and brokkr#192.

The `check-ids = "violations"` tables on the `unsorted`, `test-unsorted`
and `unsorted-intra` indexed variants in `brokkr.d/hosts/bygg.toml` are
read by nothing: `pbfhogg-verify` derives check-ids' expectation from
`osmium fileinfo -e`, and brokkr only parses the tables for
compatibility (brokkr#192). The 2026-11-26 `unsorted-intra` snapshot still
added one, so the tables look like a live verify setting. Remove them, or
say in a config comment that they are inert.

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

## TOOL-066 - verify apply-changes --direct-io cannot run as invoked

Reported by: lateral of the apply-changes selective node routing work
(2026-11-30, commit `79284838`); observed when run, not investigated.

`brokkr run --with pbfhogg pbfhogg-verify -- apply-changes --direct-io`
exits 64: the pbfhogg binary the verifier is handed is built without the
`linux-direct-io` feature, so the direct-I/O arm of the check never runs.
The same holds for every verifier's `--direct-io` (cat, repack and
add-locations-to-ways hit it too). Workaround: pass
`--with-features pbfhogg/linux-direct-io,pbfhogg/linux-io-uring` to
`brokkr run`. Either the launcher builds the handed binary with the feature
when the check asks for direct I/O, or the verifier refuses the flag up front
as a verifier error naming the missing feature.

## TOOL-067 - diff-pair cannot measure direct-I/O diff

Reported by: lateral of the direct read-ahead work (2026-11-30, against
`826fc69b`).

`benches/diff/diff-pair.lua` takes no `--direct-io` parameter, while
`crates/cli/src/io_reach.rs` documents diff as reading every PBF input
direct under the flag. Every recorded indexed diff cell is buffered, so a
direct diff, the route still on one synchronous 256 KiB read at a time,
cannot be measured through the registered bench. Add a `--direct-io
yes|no` parameter forwarded to `pbfhogg diff`.

## TOOL-068 - embed-locations offers an io_uring arm the command refuses

Reported by: lateral of the stage 4 worker framing trial (2026-11-30,
against `5d4e90ef`).

`benches/altw/embed-locations.lua` declares `--io-uring yes|no` ("use
io_uring output") and forwards it. `add-locations-to-ways` has no
io_uring output: `crates/cli/src/io_reach.rs` gives it no uring reach,
and the CLI refuses the flag with exit 64 ("unexpected argument
'--io-uring'"; run `936c2b8f` at `84e0160a`). The param can never
succeed, and a reader planning an io_uring arm for ALTW finds out only by
running it. Drop the param, or keep it and have `validate()` refuse it
with the reason, until the command gains an io_uring output.

## TOOL-069 - No verifier arm runs forced unindexed complete-ways or smart

Reported by: lateral of the multi-extract node-frame widening (2026-11-30,
against `07b987e3`).

`crates/verify/src/checks/extract.rs`, `checks/multi_extract.rs` and
`extract_config.rs` never pass `--force`, so selecting a raw variant
exercises the CLI's indexdata refusal. Single-region and multi-region
complete-ways and smart both reuse speculative node frames on unindexed
input under their own eligibility rule (node-only blobs, with every
blob's observed extent in the isolation check); only library fixtures pin
that route's output. Add a forced arm on the raw variant to both checks,
comparing multi output to sequential forced single extracts as the
indexed arm does.

## TOOL-070 - region-extract cannot express a polygon-only multi plan

Reported by: lateral of the multi-extract node-frame widening (2026-11-30,
against `07b987e3`).

`benches/extract/region-extract.lua` requires a bbox in multi mode and
always emits at least one `--regions` strip, so every polygon multi cell
is strips plus polygons. The verifier's polygon config is likewise strips
plus polygons. A plan of municipal polygons alone, the common real-world
shape, cannot be measured or verified through the registered tools. Allow
a multi plan without strips when at least one `--polygon` or
`--region-bbox` is given.
