# Command defects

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

Defects from the 2026-11-17 defect hunt in the library commands
(`crates/lib/src/commands/`) and the OSC module. Every finding was made by one
codex hunter per scope reading source at `63d4ec1d`. None was built, run or
reproduced. "Reported by" names the scope or scopes, and the bracketed
priority is the hunter's own label. Entries are in no order of importance.

## CMD-074 - renumber could keep SharedNodePins-v1 it already carries

Reported by: the renumber LocationsOnWays item (2026-11-24), spar
session 01a20ea3-2302-7893-b81b-e3d577f46209.

Renumber now keeps `LocationsOnWays` (`Ways::ReencodedWithLocations`) but
drops and warns `pbfhogg.SharedNodePins-v1`, although its way splice
copies field 20 byte for byte and the bitmap's meaning survives: live IDs
map by rank onto one interval and orphans bijectively onto its
complement (`IdSpace` in `renumber/wire_rewrite.rs`), so two ref
positions name one node after renumbering exactly when they did before,
and no node is dropped. `WayMembers-v1` must still go (field 5 is not
written). Keeping pins needs an amendment to ADR-0007's producer rule
(prepass features only on whole-blob copies from one input) and a header
test that tracks pins through the way-ID mapping and expects pins and
members separately. The reasoning for today's behaviour is now commented in
`renumber/mod.rs` (`59784554`: field 20 rides along undeclared because
ADR-0007 declares prepass features only on whole-blob copies). Maintainer
decision, still open: is a renumbered prepass file worth declaring pins on?

## CMD-050 - Cut workloads peak at twice the control, and the doubling is unattributed

Reported by: the CMD-049 implementer (2026-11-19); narrowed by spars
(2026-11-24, 2026-11-25); narrowed by measurement (2026-12-08, bygg).

Sparse add-locations-to-ways on synthetic input that cuts every way block
peaks at about twice the RSS of a control that cuts none (5.6 to 6.1 GB
against 2.6 to 2.9 GB) and runs about 70 % longer, for under 1 % more
rebuilt bytes (`reference/performance/cross-command.md`, "Oversize cut
peak memory"; inputs from `crates/lib/examples/oversize_ways.rs`). Open:
which part is the whole block alive beside its pieces (`split::fit_scanned`
via `altw::fit_output`), the repeated string table, or the writer's
backlog; that needs piece bytes and queue occupancy, not another RSS
pair. Also unmeasured: the worker-framed routes (`FramedBlocks::cutting`
in cat, extract and time-filter; `frame_fitted` in getid and getparents),
whose tasks hold frames rather than owned pieces.

Ruled, not open: no byte threshold in `can_add_*` or the
`ensure_*_capacity_local` funnel; repack and degrade refuse an over-limit
block by design; a repaired payload `cat --repair` frames under its input
header is not cut (comment in `cat/repair.rs`); `flush_or_overflow` stays
strict on an opted-in sink; the cut's search is sized by a monotone upper
bound and may miss a partition, ending in the same typed refusal.

## CMD-110 - Planet degrade --unsort drops ten billion owned records on one thread

Reported by: the planet unsort baseline (2026-12-08, bygg, `145a6174`);
attributed 2026-12-08.

The planet node phase (1161 s at 4.3 cores) is bound by the ordered
consumer in `degrade/cross_blob.rs`: of its 1172 s in `Batch::push`,
about 912 s is the serial drop of each flushed batch's `OwnedNode`
records, each with its own user and tag strings, and about 188 s is
`Vec::append` into the batch. Encode is 72 s (hotpath `9b93e060`;
`reference/performance/repack-degrade.md`, "Attribution"). Freeing those
records on the 30 encoding threads won Germany by 42 % but ran planet
past 2698 s at 19.8 kernel cores (`4dcc89df`; reverted), so the frees
cannot just be spread across threads. Still open: give the decoder result a
representation without per-record heap allocations (one string arena or
borrowed decoded block per worker result, encoded by the batch), then
a matched planet cell. The way phase (280 s at 7.8 cores) likely has the
same shape and was not attributed.

## CMD-122 - The inspect JSON module doc still says it is gated on commands

Reported by: the accounting of the command-group feature gates (2026-12-25);
read from source.

The module doc of `commands/inspect/json.rs` says it is "Gated on the
`commands` feature to avoid pulling in `serde_json` for library-only
consumers". `cc2f5044` removed the gate: the module is built wherever
`inspect` is, and the `inspect` feature itself brings `serde_json`. Drop the
sentence.

## CMD-123 - commands/spatial.rs says commands share it, and only extract does

Reported by: the scouts and the implementer of the command-group feature
gates (2026-12-25), lateral; read from source.

The module doc of `commands/spatial.rs` reads "Spatial primitives shared by
commands". Its one user is `commands/extract`, and `commands/mod.rs` now
declares it under the `subset` feature alone. The module holds only a
re-export of `geo::BboxInt` and a test of it, so either reword the doc or
fold both into extract.

## CMD-124 - apply-changes adds up claimed element counts without a check

Reported by: the spar on the `changes` entry points (2026-12-25); read from
source, not run.

`commands/apply_changes/drain.rs` adds the count from a passed-through blob's
indexdata to `base_nodes`, `base_ways` or `base_relations`, and
`ApplyChangesStats::total_elements` in `stats.rs` adds the three again, both
unchecked. `BlobIndex` decoding does not bound the count. A base with two node
blobs claiming `u64::MAX` and 1, untouched by the changes, wraps the total in a
release build and panics with overflow checks. Only the statistics are wrong,
not the output, and it takes a damaged or crafted file.
`way_locations::Stats::merge` refuses the same overflow with `InvalidData`,
which `reference/indexdata-trust.md` states for add-locations-to-ways.

## CMD-125 - Filtering a change file by tags can drop a deletion

Reported by: the spar on the `changes` entry points (2026-12-25); confirmed by
reading the code.

apply-changes treats a `<create>` or `<modify>` record with `visible="false"`
as the object's deletion, and `diff --format osc` writes one for an object
hidden between two snapshots. `filter_batch` in `commands/tags_filter/osc.rs`
keeps every record of a `<delete>` section, but such a record only if its tags
match, and a hidden object usually has none. `tags-filter` on the change file
followed by apply-changes then leaves the object alive, although the filter
promises to keep all deletes. The docs of `filter_changes` now say what it
does. Open: whether it should keep such a record as it keeps a delete.

## CMD-126 - apply-changes comments tie the owned route to --direct-io

Reported by: the implementer of the shared output options (2026-12-25); checked
by grep.

Comments in `commands/apply_changes/` (`descriptor.rs`, `drain.rs`,
`scanner.rs`, `streaming.rs`) and two in `commands/blob_merge.rs` call the
owned route "under `--direct-io`". The route is decided by whether the output
backend takes byte ranges (`OutputBackend::supports_copy_range`): with
`--direct-io --io-uring`, or in the library with direct reads and any backend
but `Direct`, the splice route runs.

## CMD-127 - A refused O_DIRECT open fails runs that barely read directly

Reported by: the implementer of the shared output options (2026-12-25); read
from source, not reproduced.

On indexed input, sparse add-locations-to-ways reads all node and way bodies
through the page cache under `--direct-io`, and so do the external join's
stages, yet a file system that refuses `O_DIRECT` fails the run at the small
front read. The same seems to hold for repack, extract and multi-extract, by a
first reading only. `notes/todo.md` "Direct reads for the remaining buffered
worker pools" covers moving the reads to the direct path, not that the refusal
today comes from a read that hardly matters.

## CMD-128 - Library error messages and docs name commands or the wrong stream

Reported by: the scouts of the feature gates and of the shared output options
(2026-12-25); read from source. Whether any of these was meant to stay is not
established.

- Errors from `commands/apply_changes/rewrite.rs`, part of the documented
  `changes` group, start with "apply-changes" or say "Run add-locations-to-ways
  first" and "time-filter at the point the changes start from".
- The internal errors of `commands/tags_count/` (`table.rs`, `tally.rs`) say
  "inspect tags:", though `tags_count` is its own public operation.
- The doc of `Stats::write_summary` in `commands/way_locations/mod.rs` says it
  prints to stderr; it writes to the writer it is given.
