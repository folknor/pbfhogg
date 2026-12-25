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
- The refusals of cat and renumber, now reached through
  `pbfhogg::transform`, name commands that are nowhere in that API: "cat holds
  a file descriptor per distinct input" and "cat fewer files per call"
  (`commands/cat/mod.rs`), "a deduplicating cat holds" and "Cat dedupe requires
  sorted inputs" (`commands/cat/dedupe.rs`), "renumber:" and "renumber
  requires" (`commands/renumber/`). `docs/cli/commands.md` says the library's
  text names no command or flag. Command line tests may match the texts; that
  was not looked up.

## CMD-129 - Some extract routes report a bad header without the file name

Reported by: the scout and the implementer of the `subset` extract entry points
(2026-12-25); read from source, not reproduced.

In `commands/extract/`, `complete.rs`, `smart.rs` and two places in
`simple.rs` call `to_headerblock()?` with no `locate_error`, where
`multi::probe_header` and the unsorted simple route add the location.
`Blob::to_headerblock` passes none to the decoder, so a leading header that
does not decode inside a sound frame should give a library caller, and the
command line, an error that does not name the file.

Unverified, the same shape in cat: `write_type_passthrough`
(`commands/cat/mod.rs`) locates decoding and size errors of a blob without
indexdata, but not those of `process_block` and `flush_local`, so an error in
metadata or coordinates there may name neither file nor blob.

## CMD-130 - apply_changes compares paths where the base is pinned

Reported by: the spar on the extract entry points (2026-12-25); read from
source, not run.

`commands/apply_changes/rewrite.rs` refuses an output that is its base by
`path_guard::same_file` on the path of the `InputSource`. For a base the caller
pinned earlier, that path may by now name another file: the check then refuses
a harmless output, or passes one that replaces the pinned file under its new
name. An unlinked name passes, and a name that cannot be resolved fails the
call with `Io` although the pin works.

## CMD-131 - A huge worker count panics or starts that many threads

Reported by: the spar on the `subset` filter entry points (2026-12-25); read
from source, not run.

`ElementReader::decode_threads(n)` only raises 0 to 1, and `par_map_reduce`
(`read/reader.rs`) then does `Vec::with_capacity(worker_count)`, so
`usize::MAX` panics with a capacity overflow and a count such as 100,000 tries
to start that many threads. No upper limit exists. By reading only, the same
reservation may be reachable in the geocode builder (`pass1_5.rs`,
`decode_threads`) and the parallel gzip writer (`write/parallel_gzip.rs`).
The same reservation was removed from `JoinedPool::build`.

## CMD-132 - The extract config ignores keys it does not know

Reported by: the scouts of the extract entry points (2026-12-25); read from
source, not run.

`parse_extract_config` (`commands/extract/mod.rs`) looks up `output`, `bbox`,
`polygon`, `polygon_file` and `directory`, and nothing refuses other keys.
`osmium extract` takes a per-extract `output_header` object, so a config moved
over from osmium that sets one, or one with a mistyped key, would run and
silently write other headers than asked for. Neither DEVIATIONS.md nor the
parity pages record the gap. `extract_many` likewise applies one set of options
to every region. Open: refuse unknown keys, or support `output_header`.

## CMD-133 - A polygon ring of a few decimicrodegrees has no orientation

Reported by: the spar on the extract entry points (2026-12-25); read from
source, not run.

`orient` in `commands/extract/polygon.rs` works out which way round a ring goes
with osmium's untranslated shoelace sum. For a ring a few units of 10^-7 degree
across and far from the origin, such as a square from (100.0000000,
50.0000000) to (100.0000005, 50.0000005), the products cancel to zero in
`f64`. Both spellings of the ring are then taken as clockwise and end up in
opposite directions, and nodes on its edges can be decided differently.
`require_area` measures from the first vertex and accepts the ring. The
arithmetic is osmium's on purpose, and the docs of `Polygon` mention the case.
Open: whether to keep the parity.

## CMD-134 - Which node coordinate spatial selection uses is not documented

Reported by: the implementer of the extract entry points (2026-12-25);
unverified.

`Element::lat` and `lon` convert the nanodegree value to degrees, while
`decimicro_lat` and `decimicro_lon` scale to 10^-7 degree, truncating. For a
PBF finer than 10^-7 degree the two can name different places. Extract uses the
second. `Region::contains_decimicro` says which to feed it, but no reference
document says which one spatial selection uses.

## CMD-135 - tags-filter says pass 2 skipped blobs by tag index

Reported by: the scout of the `subset` filter entry points (2026-12-25); read
from source.

`commands/tags_filter/pbf.rs` emits "pass 2: N blobs skipped by type/tag
index". Pass 2 picks blobs by kind alone. Users see the text on stderr, so it
was left for a change that means to alter output.

## CMD-136 - Extract summaries and counters keep names that no longer fit

Reported by: the implementers of the `subset` entry points (2026-12-25); read
from source.

- The extract summary says "in bbox" for a polygon region too; the statistic is
  now `nodes_in_region`. It belongs with "CLI output contract" in
  `notes/todo.md`.
- The sidecar counters `extract_nodes_in_bbox` likewise.
- `multi_extract_nodes_written` holds only the nodes in the regions, not all
  nodes written. Benches may read it.
- Other counters and markers follow the old operation names
  (`timefilter_dropped_deleted`, `GETID_SCAN_START`, the `TAGSFILTER_` set).
  They serve the benches and were left alone on purpose.

## CMD-137 - getid's relation closure may not look for cancellation

Reported by: the scouts of the `subset` filter entry points (2026-12-25);
unverified, no latency measured.

`close_relations` in `commands/getid/mod.rs` sorts the edges and walks the
closure without a cancellation checkpoint in the walk, where the walk of
tags-filter looks every so many steps.

## CMD-138 - A second writing session on one output is reported as Internal

Reported by: the scouts of the `subset` filter entry points (2026-12-25);
unverified, not run.

`output.rs` gives `Internal` when a `BoundOutput` that already had a writing
session gets a second one. It is a mistake of the caller in the order of
calls, which `InvalidArgument` is documented for. Which kind is meant is not
established.

## CMD-139 - What diff answers for a type filter of nothing

Reported by: the implementer of the `transform` entry points (2026-12-25);
unverified, read from source.

`CompareOptions::type_filter` (public through `pbfhogg::changes`) is an
`Option<TypeFilter>`. With `Some(TypeFilter::none())` nothing is compared, so
two files that differ would count as equal. The command line cannot ask for
it. It may deserve a sentence in the docs or a refusal. Also open:
`ConcatenateOptions::type_filter` is a plain `TypeFilter` with every kind as
its default, and here `None` and every kind mean the same; the two should
agree.

## CMD-140 - time-filter takes one timestamp, osmium up to two

Reported by: the scouts of the `subset` filter entry points (2026-12-25); read
from source.

`osmium time-filter` takes no timestamp (now), one, or two (a range). pbfhogg
takes exactly one. Neither DEVIATIONS.md nor the parity pages say so.

## CMD-141 - Renumber's dropped replication state has no deviation entry

Reported by: the scout of the `transform` entry points (2026-12-25);
unverified, osmium was read and not run.

osmium renumber copies the input header (`command_renumber.cpp`) and libosmium
reads and writes the replication fields, so it keeps the replication state.
pbfhogg drops it. DEVIATIONS.md has no entry for the difference.

## CMD-142 - repack and the range merge create scratch late

Reported by: the scout of the `transform` entry points (2026-12-25); read from
source.

ADR-0018 turns down scratch that an operation creates by itself, late. `sort`
and `merge` do that inside the range merge
(`commands/blob_merge/sweep/ranges.rs`), and repack does it on its first
non-node frame without indexdata (`commands/repack/`, under the staging
parent), which can need room for the encoded ways and relations beside the
staging file. The command reference names all three. The ADR should name them as
exceptions.

## CMD-143 - notes/altw.md calls sparse the default index type

Reported by: the scouts of the `transform` entry points (2026-12-25); read
from source.

The default is `auto`. The note also links the old `src/commands/altw` paths.

## CMD-144 - degrade's corruption flags are described inexactly

Reported by: the scouts of the `transform` entry points (2026-12-25); read
from source.

- A comment in `commands/degrade/mod.rs` calls the emitted index v2; the
  encoder writes a later version.
- `docs/cli/commands.md` says `--corrupt-indexdata` inflates `count` and
  `max_id` by 1,000,000. Both saturate, so an ID at the maximum does not
  widen.
- The "Proceeding without indexdata" row for header-only degrade does not say
  that the indexdata corruptions refuse a blob without a readable index.
- Unverified edge case: the text and code assume the key written by
  `--corrupt-tagdata` never appears in the input. An input that uses it would
  have a blob whose tag index is not contradicted.

## CMD-145 - Comments and pages that no longer match the code

Reported by: the scouts and implementers of the `subset` and `transform` entry
points (2026-12-25); read from source.

- The opening comment of `crates/cli/tests/cli_direct_reach.rs` calls
  `getid -I` a second direct reader; that read is buffered.
- The I/O matrix (`io_reach.rs` and `docs/cli/commands.md`) says `getid
  --add-referenced` reads buffered. With only nodes named nothing is followed
  and the plain scan reads directly.
- `tags_filter/mod.rs` is named for code that lives in `tags_filter/pbf.rs`:
  `extract/multi.rs`, `reference/pipeline.md`,
  `reference/pipelined-reader-paths.md` and
  `reference/performance/tags-filter.md`. Comments in `scan/classify.rs` and
  `way_locations/mod.rs` name `tags_filter::collect_way_node_dependencies`,
  which is in `tags_filter::pbf`.
- The comment above `sweeps!` in `crates/lib/tests/cancel.rs` counts three
  tests per module; the macro makes four.
- `reference/osmium-parity.md` and `docs/cli/osmium-parity.md`, under "Flags
  pbfhogg doesn't have", say there is no history file support, though
  time-filter reads history, and no per-command verbosity, though `getid -v`
  exists. The second page also still spells `--verbose-ids`.
- `docs/guide/advanced.md` says that without `--type`, `cat` adds indexdata
  without compressing blobs again. That leaves out `--clean`, `--repair` and
  blobs that mix kinds.
- A comment in `commands/cat/dedupe.rs` says the run asks for one descriptor
  per argument. The grant must also cover `CAT_EXTRA_FDS`.
- `reference/indexdata-trust.md` does not say what the doc of `extract_many`
  does: with wrong indexdata, adding a region can change whether another
  region's extract fails.
- The "Orphan references" part of the module doc of `commands/renumber/mod.rs`
  speaks of every relation member whose target is absent. A member of an
  unknown type is passed through and not counted (`wire_rewrite.rs`).
