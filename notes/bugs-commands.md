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

The same question elsewhere, read from source. `sort`, `merge` and others let a
claimed count stop at the maximum, where add-locations-to-ways and `inspect`
refuse. Both are documented; whether one
rule should hold for all is open. Counted numbers of elements and bytes are
added without a check in the decode of `inspect`; overflowing them would take
2^64 elements.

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
- The refusals of cat and renumber, now reached through
  `pbfhogg::transform`, name commands that are nowhere in that API: "cat holds
  a file descriptor per distinct input" and "cat fewer files per call"
  (`commands/cat/mod.rs`), "a deduplicating cat holds" and "Cat dedupe requires
  sorted inputs" (`commands/cat/dedupe.rs`), "renumber:" and "renumber
  requires" (`commands/renumber/`). `docs/cli/commands.md` says the library's
  text names no command or flag. Command line tests may match the texts; that
  was not looked up.
- The diagnostics of `add_locations_to_ways` say "index type sparse", and its
  refusals and stage errors say "force" or "even when forced"
  (`commands/altw/external/mod.rs`), which are command line terms.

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
- Likewise left alone on purpose: `altw_blobs_passthrough` and
  `altw_blobs_decoded` for the counts now called copied and rewritten blobs;
  the `TAGSCOUNT_*` markers and `tags_count_*` counters; `VERIFYIDS_*`,
  `CHECKREFS_*`, `CHECKPAIR_*`, `checkloc_partitions` and
  `checkloc_blob_decodes`; and the module names `verify_ids`, `refs`, `index`
  and `locations`, `tests/tags_count.rs` and several test names.
- Likewise the markers `NODESTATS_START` and `NODESTATS_END` and the module
  `node_stats`, so that stored runs stay comparable.
- In the paired check, `CHECKPAIR_SCAN_END` is written on more of the paths on
  which the ID check fails than before, but still not on all.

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
- `reference/indexdata-trust.md`, on `cat`'s own refusals, says plain `cat`
  refuses under a declared `WayMembers-v1` a way in an unindexed block that no
  single index describes. It also refuses a single-kind way blob without
  indexdata there, when it comes to add the indexdata (`commands/cat/mod.rs`).
- ADR-0007 says a command declares the two `pbfhogg.*` prepass features only
  where every way blob is copied whole. `Ways::PayloadsCopied`
  (`commands/output_header.rs`) also keeps `SharedNodePins-v1` where payloads
  are copied and blob headers rebuilt, as `docs/cli/commands.md` "Output
  header" says.
- Two doc comments are stacked on `reserve_pass0_sets`
  (`way_locations/mod.rs`): the first sizes the sets from the node blobs'
  claimed highest ID, the second says from the file length alone, which is what
  the function takes.
- `way_locations/reframe.rs` still speaks of a "dense" pass 2 and of errors
  "returned as `String`" to `process_slot_batch`. The dense index is gone and
  the function returns `crate::Result`.
- Unverified: the doc of `enforce_missing_locations_policy`
  (`way_locations/mod.rs`) links `add_locations_to_ways`, which that module
  does not import and which a build with `geojson` alone does not compile. The
  private docs of that build were not rendered.
- "Direct sparse ALTW sink" in `reference/performance/export.md` says the
  staged output publishes the GeoJSON only if join and export succeed. That is
  the command's doing now, not the library's. It is a dated record.
- The table of claims in `reference/indexdata-trust.md` lists `tags-count` and
  `inspect tags` as if they were two operations.

## CMD-146 - Which missing references check describes can differ between runs

Reported by: the implementer of the `inspect` checks (2026-12-26); read from
source, not run. A documented limit, not fixed.

The missing references that `check --refs --show-ids` prints and that
`check_references` describes are in no fixed order, and under a limit the set
described can differ from run to run: `Tally::merge_ways`, `merge_relations`
and `resolve_deferred` (`commands/check/refs.rs`) take them as blobs finish.
Missing members that are relations come last, so a limit can leave all of them
out. The other checks choose the same ones every time. Matching them needs the
blob's number through three merge paths, the judgements an unindexed file makes
again, and the relation members kept apart by blob.

## CMD-147 - Docs say re-encoding rounds coordinates, and it truncates them

Reported by: the spar on the `transform` entry points (2026-12-25); read from
source. It takes input finer than 10^-7 degree or a second.

The public docs of `sort` (`commands/sort/mod.rs`) and of deduplication
(`commands/cat/dedupe.rs`) say that encoding an element anew "rounds
coordinates to 10^-7 degree and times to the second". Coordinates are truncated
toward zero (`decimicro` in `scan/node.rs`) and times rounded down
(`output_timestamp_seconds` in `read/owned.rs`), so a negative coordinate and a
negative time go different ways. The docs of `repack` and
`add_locations_to_ways` already say "cut" and "rounded down". Other operations
may say the same in other words.

## CMD-149 - Open questions about which error an inspect operation gives

Reported by: the implementer of the `inspect` digest and checks, with its spar
partner (2026-12-26). Questions, not established defects.

- A blob whose kind contradicts its indexdata is `IndexdataMismatch` in most
  operations and `InvalidData` in `digest`, where it is one of four compared
  claims. One kind for all four may be better. Documented as it is.
- `ContentLocations` refuses a file that does not declare `LocationsOnWays` as
  `InvalidArgument`, as `diff` does, and `check_way_locations` refuses a file
  with history the same way. Both depend on the file, so `InvalidData` could be
  argued by the rule that values built in code are arguments and faults read
  from input are data.
- In a file where one blob has indexdata that cannot be read and others have
  indexdata that can, `check --ids`, `--refs` and `--locations` stop because
  the file is partially indexed, while `check --index` reports that blob as
  malformed and says nothing of the coverage (`verify_blob` in
  `commands/check/index.rs` asks whether indexdata is there, the walk whether
  it can be read). Both are documented. Whether they should use the same words
  is not settled.
- `find_element` does not check a decoded blob against the kind it claims,
  where most operations refuse as `IndexdataMismatch`. Kept so that a suspect
  file can be looked at; a file with false claims can then answer with no sign
  of it. Documented.
- When one blob has a kind that contradicts its claim and a coordinate that
  does not fit, the kind is reported. Which of several damaged blobs
  `measure_node_coordinates` reports is not fixed, since the workers race. The
  docs promise neither.
- An unknown key of `inspect --get` is refused in `run_inspect`, before the
  input is opened but after the checks all commands share. A parser of the
  argument, as for `--show`, would give clap's message instead.

## CMD-150 - A defect in pbfhogg may not arrive as the documented error

Reported by: the implementer of the `inspect` entry points and its spar partner
(2026-12-26); read from source, not tried. Both need a defect in pbfhogg to
happen at all.

- `stream_discovery` (`scan/classify.rs`) lets a refusal by the header walk
  outrank whatever the workers found, on every streamed route. A partial index
  late in a file therefore hides an internal error a worker met earlier, and a
  check then says "stopped" where there was also a defect.
- A panicking decode worker gives `ErrorKind::Panicked` in the pipeline `digest`
  uses, while the pool `count_tags` uses appears to let the panic through to
  the caller. The shared error list of `pbfhogg::inspect` names `Panicked` as a
  kind an operation can return, not that every panic becomes one.

## CMD-151 - An empty blob claiming ways can fail check --ids on an ordered file

Reported by: the implementer of the `inspect` checks (2026-12-26). Documented
and tested behaviour; whether it is right is open.

A blob without elements counts, for the order of the kinds, as the kind its
indexdata claims. An empty blob claiming ways before a node blob makes
`check --ids` fail a file in which no element is out of order, and
`distrust_blob_indexes` avoids it. By `reference/indexdata-trust.md` only a
hand-made file has such a blob; that was not checked.

## CMD-152 - Two export hints send the user the wrong way

Reported by: the implementer of the `geojson` entry points (2026-12-26); read
from source, not run.

- `export` of a file without way locations hints only "use --type node to
  export nodes only" (`export_error` in `crates/cli/src/lib.rs`), also to
  someone who asked for `--type way`. The other way out, `--type way
  --resolve-way-locations -o FILE` on a sorted input with indexdata, is not
  named.
- Harmful: when `export --resolve-way-locations` misses nodes, the hint is to
  pass `--ignore-missing-nodes` (`crates/cli/src/exit_code.rs`). For a file
  that already has locations on its ways and has lost its untagged nodes, that
  replaces good locations by (0, 0). The right advice there is to leave out
  `--resolve-way-locations`. `docs/cli/commands.md` warns of it, the hint does
  not.

## CMD-153 - export says too little when it fails late or on metadata

Reported by: the implementer of the `geojson` entry points (2026-12-26); read
from source, not run.

- If the output of `export` is in place but its directory could not be synced
  (`OutputError::Unsynced`), `run_export` returns before printing the summary,
  and so without the number of missing locations that the published file holds
  as (0, 0). With `--resolve-way-locations` this is older; plain `export`
  printed its summary before publication until `f17442fe`.
- In `export --metadata`, an error about a user name that cannot be resolved
  does not name the element, where one about a time does (`write_properties`
  in `commands/export/properties.rs`).

## CMD-154 - Location lookup on a file with history can give a way the wrong place

Reported by: the implementer of the `geojson` entry points and its spar
partner (2026-12-26); read from source, not run. An open question.

Neither `locate_and_export_ways` (`export --resolve-way-locations`) nor
`add_locations_to_ways` matches the versions of a node by time. They fail if two
versions differ in place after cutting to 7 decimals, and otherwise give a way a
location that may be from another time or from a deleted version. The export's
docs say so; those of `add_locations_to_ways` were not seen to. Open: whether
both should refuse files with history. One answer should cover both.

## CMD-155 - The sparse-table memory check switches off at 3 GiB or less

Reported by: the implementer of the `geojson` entry points (2026-12-26); read
from source. A known oddity, its reason given at the code.

`page_cache_budget_bytes` (`commands/way_locations/mod.rs`) gives no budget
when the host reports no more than the 3 GiB a sparse run reserves for itself,
so the sparse table of the located export is not judged at all, while one byte
above that it is judged as strictly as it can be. For a library caller who
supplies the memory figure through the `Host` this is surprising. The
`add-locations-to-ways` section of `docs/cli/commands.md` states the rule for
`auto`.

## CMD-156 - Unverified risks of the export operations

Reported by: the spar partner of the `geojson` entry points (2026-12-26).
None was run or measured.

- A run on a FIFO whose writer has stalled may not end after a failed write,
  since a blocked read is not interrupted. The FIFO test covers success only.
- Memory for one very large way: the cap on a worker's text does not cover the
  positions, those kept before the first hit of the box, the cache of escaped
  strings or the PBF form of the way.
- An `io::Error` from the caller's writer that carries a `pbfhogg::Error` comes
  back as that error's own kind (the conversion from `io::Error` in
  `error.rs`), so it can look like a fault of the input. No caller that does
  this is known.

## CMD-157 - inspect --show rounds coordinates that every other output cuts

Reported by: the implementer of the `inspect` entry points (2026-12-26).
Observed, not changed.

`inspect --show` prints coordinates with `{:.7}` of the degree value
(`commands/inspect/find_element.rs`), which rounds, while other outputs cut to
7 decimals. A file with the usual granularity of 100 and no offsets shows no
difference.

## CMD-158 - The inspect report and its docs use words that do not fit

Reported by: the implementers of the `inspect` entry points and their spar
partner (2026-12-26); read from source.

- The text report calls every blob of nodes `DenseNodes`, also one with plain
  nodes, and calls the size of whole frames `compressed`, also for
  uncompressed ones. In JSON the key `compressed_bytes` means frame bytes in
  one place and body bytes in another.
- The report says "blocks" and "segments" where the library says "blobs" and
  "runs".
- `inspect --indexed --json` prints an object without `schema_version`, though
  the CLI reference speaks of the schema of `inspect --json`.
- A library caller who sets the hidden `direct_reads` of
  `summarize_blob_indexes` gets the diagnostic `inspect.direct_io_ignored`,
  which speaks of a fallback to a decode that the library operation does not
  have. The text would have to come from the command line.
- The docs of `parallelism` in `CountTagsOptions`, and perhaps in other
  options, say the result does not depend on it. Which error is returned can,
  when several blobs are damaged.
- A file whose first data blob has no indexdata and a later one has is refused
  by the probe with `partial: false`. The docs of
  `ErrorKind::MissingIndexdata` say what that means; the public docs of the
  `inspect` operations do not.

## CMD-159 - inspect --extended can be slow on a block of many empty strings

Reported by: the implementer of the `inspect` report (2026-12-26); read from
source, not run. Older than that change.

`UserNames::names` (`commands/inspect/types.rs`) finds a user's string index in
the list of empty strings of a block by a linear search, once for each element.
A block with very many empty strings would make the run slow; only a hand-made
file is known to have one. The list is sorted, so a binary search would do.

## CMD-160 - Simplifying changes before applying them can lose a version check

Reported by: the spar on the `changes` entry points (2026-12-25).

`apply-changes` refuses a change set whose highest claimed version of an object
is below the base element's, deletes included. `merge-changes --simplify` emits
final records only, so `modify v9` followed by an unversioned delete comes out
as the delete alone, and applying it to a base at v10 no longer fails.
DEVIATIONS.md, "Change stream: version precedence is enforced", records the
limit. Open: whether simplify should carry the claim, which is a change to a
command's output with osmium parity in play.
