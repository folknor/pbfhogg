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

## TOOL-074 - A Geofabrik download without --osc-seq leaves seq to be copied by hand

Reported by: spar implementer for bz pbfhogg#75 [P3].

`brokkr run datasets download australia-oceania/fiji` registered the raw
and indexed entries without `seq` and printed the NOTE asking for
`header.replication.sequence` to be added by hand (`download.rs`, the
`osc.learned.is_none()` branch). For a Geofabrik source the header
sequence is in the namespace of the region's own `-updates` feed, and the
tool has just run `pbfhogg cat` over the file, so it could read and
register the sequence itself; the entries were completed by hand (4917).
Planet differs (TOOL-018): its header sequence is minutely, so the same
automation must not apply there.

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
the reason given is stale.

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

## TOOL-071 - The check, tags-filter and ALTW benches cannot prepare a cold cache

Reported by: the scout of the discovery-overlap residue (2026-12-01),
confirmed while measuring its ports.

brokkr's `binary_with` cache preparation (`cold`/`warm`) is offered by the
dedupe, diff, sort-cold and vs-osmium benches, but not by `ref-integrity`,
`default-integrity`, `id-order`, `tag-select`, `embed-locations` or
`perturb-pbf`. Every cold cell recorded for the streamed-walk ports in
`reference/performance/check.md`, `tags-filter.md`,
`add-locations-to-ways.md` and `repack-degrade.md` ran
`python3 scripts/evict_page_cache.py <input>` by hand before the cell, so
the cache state is not part of the stored run and a cell run without the
step reads as cold-labelled warm. Give these benches the cold option and
record it as a bound param.

## TOOL-073 - reference/verify.md says the verifier does not probe flags

Reported by: the spar on bz 82 and 89 (2026-12-01).

"The executable under test" says the verifier "does not probe flags", but
the boundary now probes the handed CLI with `cat --direct-io` to report a
build missing `linux-direct-io` before any check runs, as the usage section
of the same document says. Reword the probe rule to name that one probe.

## TOOL-075 - A legacy [program] host's registered files go unprotected

Reported by: the spar on bz 90 and 91 (2026-12-02).

Devkit reserves the top-level `program` key outright (a deliberate
divergence in `reference/datasets.md` Host selection), so `hosts::names`
never lists a legacy top-level `[program]` section (an explicit
`[host.program]` is inventoried). brokkr reads a `[program]` table that loads as a host config
as a legacy host, so a brokkr-valid `[program]` host can register a file such
as `.brokkr.toml.registry.lock`, and the registry writer, working on another
host, would create its lock there without seeing the registration
(`Registry::refuse_protected` in `crates/devkit/src/lock.rs` only walks the
inventoried hosts). The selection refusal fires only when host `program` is
asked for. Cheap mitigation: have the registry also scan
`program.datasets.*` for string `file` registrations under `program`'s data
root and protect those paths, without judging whether the table is a host.
pbfhogg's own `[program.datasets]` program entry holds no such registrations,
so this protects nothing extra in practice. Refusing registry writes when
`program.datasets` exists is wrong: it would refuse pbfhogg's own config.
