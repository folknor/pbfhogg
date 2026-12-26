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
- The module comment of `crates/lib/tests/common/pinned_cell.rs` has a
  stranded half sentence, "The command's", before the paragraph about caller
  pins.
- `docs/cli/commands.md`, "Output header" and "time-filter", says the output's
  replication timestamp is the earlier of the input's and the cutoff. For an
  input without one, the output has none, and no sequence number. The library
  docs say it right.
- `docs/cli/commands.md`, "time-filter", says no indexdata is read and in the
  same sentence that a partially indexed file is refused, which takes a look at
  whether it is there.
- ADR-0012: "a type that several groups share is at the crate root" does not hold
  for `host::Host`, `geo::Bbox`, `InputSource` and `RunScratch`; "one shape"
  leaves out `check_ids_and_references` with its two options structs; "its type
  then has no `Default` of its own" cannot hold for a `bool` or an `Option`.
- `reference/testing.md`, "Test binaries", calls `cancel` the inventory of every
  command. It counts modules, and source policy holds the list.
- The header of `crates/lib/src/commands/mod.rs` says every declaration names
  the features that use the module. `input_front` has none, since all groups do.
- Fixtures of `crates/source-policy/src/rules/test_imports.rs` and
  `lifecycle.rs` spell paths that never existed or are gone, such as
  `pbfhogg::cat::run`. They test the reading of tokens, so nothing is wrong
  with them.
- `reference/pipeline.md` says `into_blocks_pipelined` returns an iterator
  where it returns a `Result` around one (`AGENTS.md`, "Architecture", words it
  the same way, and leaves out `PbfWriter::to_path_parallel`). The same file
  says every fallible library function returns `pbfhogg::Result`, which
  `QueryError` and `CompressionError` do not. Its "Compression Summary" and
  "Author's Production Pipeline" were not read again as a whole and may hold
  other stale mechanics.
- `reference/datasets.md`, `reference/verify.md`,
  `reference/performance/read-pipeline.md`, a comment in
  `geocode_index/reader.rs` and a devkit fixture
  (`crates/devkit/fixtures/brokkr-host/data-paths.toml`) still name the
  maintainer's other projects, which were taken out of `reference/pipeline.md`.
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

## CMD-161 - Public items of the library that belong to no documented job

Reported by: the implementer of making `commands` private and the
documentation pass, with their spar partner (2026-12-26). Read from the source
by hand and with a script over the text, not from rustdoc's output. Open
questions about the public surface, meant to be worked as one item.

- Public, neither hidden nor documented as part of a job, and made for the
  start or end of our own binaries' runs: `read::emit_read_counters`,
  `write::emit_writer_counters`, `write::report_writer_degradations`,
  `Host::report_io_degradations`, `scratch::find_stale`,
  `find_stale_in_index`, `report_stale` and `is_within` (used only inside the
  library), `osc::output_is_gzip`, `Overwrite::from_flag`,
  `Parallelism::from_jobs`. `docs/guide/advanced.md` describes `find_stale`
  and `report_stale`. Which of them a library user is meant to call, and
  whether the rest should be hidden (ADR-0012), is not decided.
- The module `read` has no module docs, those of `write` speak of private
  types and an ADR to someone looking for how to write a PBF, and
  `Diagnostics::summary_writer` has no docs.
- A reader type has up to three paths (`pbfhogg::Blob`, `pbfhogg::blob::Blob`,
  `pbfhogg::read::blob::Blob`, and so for `block`, `dense`, `elements` and
  `reader`); `writer` and `block_builder` have two. The types the operation
  groups share have one documented path. Not decided.
- `write::uring_writer` is a public module without a public type.
  `write::direct_writer::DirectWriter` has a public constructor; whether it is
  an API of its own is open. `FileWriter` and `FileReader` are named by public
  signatures and have to stay.
- `has_indexdata`, `has_indexdata_in` and `has_tagdata` are hidden, need no
  feature, and the changelog used to recommend them. Whether they become
  documented API is open (pbfhogg#158 covers only their parameters).
- A library user has no single documented call for the header of a file and
  its size, which the hidden `inspect_header` gives from one open. Idea.
- In the hook build (`pbfhogg_test_hooks`), `Reader::admin_pip_calls` and
  `reset_admin_pip_calls` are visible in the docs, where other test-only
  methods are hidden.
- Not checked: the surface against rustdoc's own output.

## CMD-162 - Claimed numbers are added into counted ones in two library results

Reported by: the implementer of the count-overflow fix, with its spar partner
(2026-12-26); read from source, not reproduced. A defect a library caller and
a command line user can see, on input with false indexdata.

- `ApplyChangesStats::base_nodes`, `base_ways` and `base_relations` hold the
  elements a worker counted and the claims of blobs copied undecoded as one
  number. The rustdoc says so, but other operations keep claimed numbers in
  fields of their own (`nodes_copied_claimed` and the like). A one-node blob
  claiming 20 million nodes makes these fields and the command line's
  "elements written" wrong by that much, without a word. The items of both
  routes carry `observed_first`, set where a worker verified the claim; the
  drain does not look at it for the counts. A fix changes the public struct,
  the summary and what reads it.
- `DiffStats::common` is the same: with `suppress_common`, and in
  `diff_stats`, pairs of equal blobs are counted by their claim. The docs of
  `diff_stats` say so, the field does not. Inside one unit of work the two are
  apart (`DiffState::common_claimed`), and `DiffState::finish` adds them up, so
  a field of its own needs them apart in `DiffStats::add` too.

The removed BUG-005 recorded an agreement to leave the mixing; that was before
the ruling that claimed numbers are never added to counted ones.

## CMD-163 - diff says "Files are identical" when it compared only part

Reported by: the spar partner of the count-overflow fix (2026-12-26); read from
source. A defect in user-visible output.

`DiffStats::write_summary` prints "Files are identical (N common elements)"
whenever no difference was found. With `diff --type way` the nodes may differ
all the same, and without a filter metadata and way locations are still not
compared. "No differences among the compared elements" would be true. The
verifier (`crates/verify/src/diff_summary.rs`, `checks/diff.rs`) with its
fixture test, `cli_diff.rs` and `cli_merge_join_trust.rs` read the old text.

## CMD-164 - The digest docs promise an equivalence with diff that does not hold

Reported by: the spar partner of the count-overflow fix (2026-12-26); read from
source. A defect in user documentation.

`docs/cli/commands.md`, "digest", says two files get the same `content` digest
exactly when `diff --suppress-common` reports them identical, and the same for
`content-locations`. That holds only where the comparison succeeds and the
indexdata is true: `diff -c` skips equal blobs by their claims, and refuses
claims that do not fit in 64 bits.

## CMD-165 - README statements that are false

Reported by: a newcomer's review of the 0.8.0 documents (2026-12-26); each
point checked against the sources.

- The planet table names `extract --complete` (no such flag),
  `multi-extract ... -c` (no such command; the flag is now `--config`) and
  `tags-filter -i` (now `--invert-match`). These are old measurements under
  old spellings. `docs/cli/commands.md` also still lists `multi-extract` among
  the commands.
- "Every command, bounded memory, no compromises" stands against the README's
  own goal for 1.0 further down.
- "All write commands accept `--compression`": `merge-changes`, `export`,
  `build-geocode-index` and `diff --format osc` have none.
- "Pass `--force` for the slower fallback": `renumber` has no `--force`, and
  for `build-geocode-index` it also grants overwrite, where
  `--allow-unindexed` is the flag meant.
- `--simplify` is said to refuse an out-of-order list of diffs. It refuses only
  where an object's version goes backwards.
- `inspect --indexed` is described as checking whether a PBF has indexdata. It
  looks at the first data blob, so a partially indexed file passes.
- `digest` with `--form content` stands beside a description that covers header
  and elements. That form leaves the header out.

## CMD-166 - Guide and library pages that say false or unbacked things

Reported by: a newcomer's review of the 0.8.0 documents and its scout
(2026-12-26). Checked against the sources unless said.

- `README.md`, `LIBRARY.md` ("BlobHeader extensions" too),
  `docs/guide/index.md`, `docs/guide/advanced.md` and `crates/cli/README.md`
  say every blob gets type, ID range, bounding box and tag keys. Only node
  blobs get a box, empty and mixed blobs get no index, and oversized tag data
  is dropped.
- `docs/index.md` and `docs/guide/index.md` advertise "25+ CLI commands" (there
  are far fewer), the second lists `merge`, which is no command, and says all
  commands are cross-validated against osmium, which `degrade`, `digest` and
  the geocode commands are not.
- `docs/index.md` gives Denmark timings with no commit or host.
- `docs/guide/advanced.md`: every memlock shortfall gives exit 3 (kernels before
  5.12 and a second writer can give 2; `configuration.md` has it right);
  `sparse` works on any PBF (an unindexed input needs `--force`); every region
  of an extract config has a name (none is read); the default of `tags-filter`
  gives complete output (references the input lacks stay missing); the
  `build-geocode-index` example on a download needs `--allow-unindexed`.
  `PageCachePolicy::Keep` "leaves the page cache alone" is worded more broadly
  than the paragraph further down, which says scratch is still evicted.
- `docs/guide/advanced.md` names `Frames` and `map_frames_ordered`, which a
  consumer cannot reach, and writes `Parallelism::Fixed(1)`, which takes a
  `NonZeroUsize`.
- Unverified: "O_DIRECT requires a real filesystem (not tmpfs)", in
  `advanced.md`, `install.md`, `configuration.md`, `writing.md` and
  `docs/cli/commands.md`. No reason is given and it was not tried.
- `LIBRARY.md` and `docs/guide/writing.md` state "compatible with all tools",
  "better ratio" and convergence to a serialization floor as general truths,
  and `for_each_pipelined` as the fastest ordered read, without a measurement
  that supports them for any input.
- `docs/guide/index.md` extracts from and updates `denmark.osm.pbf` without
  saying it must be indexed; a plain download is refused.
- `crates/cli/README.md` has performance figures that differ from the main
  README's, with no commit or host.

## CMD-167 - Library docs that leave out what a caller trips over

Reported by: a newcomer's review of the 0.8.0 documents (2026-12-26); checked
against the sources.

- The example on `subset::extract` uses `Smart`, and the one on `extract_many`
  the default complete ways, both without `allow_unindexed`, so both are
  refused on an ordinary download. The module's example sets it.
- `inspect.rs`: the table row for reference checks suggests ways and relations,
  and relations are off by default. "Calling an operation" leaves out the
  `ElementId` of `find_element` and the two options structs of
  `check_ids_and_references`.
- `changes.rs`, "keep only the changes with certain tags": every delete is kept.
- `geojson.rs`: the table does not say that `locate_and_export_ways` needs a
  sorted, indexed input.
- The examples of the crate root read `tests/test.osm.pbf`, which an
  application using the library does not have.

## CMD-168 - Refusals of a sum that does not fit say little

Reported by: the implementer of the count-overflow fix, with its spar partner
(2026-12-26); read from source.

- `apply_changes`, `remove_by_id` and `diff` name neither the file nor the
  place of the blob, where `sort` and `merge` name both. `check --index` finds
  the false claims.
- `JoinStats::merge` (`commands/way_locations/mod.rs`) adds missing locations
  and blob counts through the same checked additions as claimed counts, and
  would say "indexdata count claims too large" for them. They cannot overflow
  in practice.
- `diff` checks the whole count of a unit after handing its text over, so a
  caller's writer can hold the text of a unit whose counts are then refused.
  The docs of `diff` allow for text before a failure.

## CMD-169 - Diagnostics of a time given as text

Reported by: the implementer of making `commands` private (2026-12-26); read
from source.

- `--output-header osmosis_replication_timestamp=2026-13-01T00:00:00Z` is
  refused as "expected UNIX seconds or ...", without saying the month is wrong,
  where `time-filter` says so. Both use one parser; `header_overrides.rs` drops
  its message.
- A number of seconds beyond 64 bits is refused by `time-filter` as neither
  spelling, though it is one: `parse_seconds_or_rfc3339`
  (`crates/lib/src/timestamp.rs`) drops the integer parser's error.

## CMD-170 - Small risks found in passing, none reproduced

Reported by: the scout and spar partner of the count-overflow fix (2026-12-26).

- Unverified: `percentiles_u32` (`apply_changes/stats.rs`) indexes by
  `len * 95 / 100` and `len * 99 / 100`, and the inspect report by
  `(n - 1) * 99 / 100`. On a 32-bit target these multiplications overflow past
  some tens of millions of entries.
- Unverified, test builds only: `PbfWriter::drop` has a `debug_assert!` under
  `cfg(test)` that the writer was flushed. `apply_changes`, `sort` and `merge`
  return a refusal raised while they write without flushing or giving up the
  writer (`finish_passthrough` does give it up), so a unit test of the library
  should panic instead of getting the error.
- Unverified: a directory output is judged by all its rules before the staged
  tree is synced, not again before the rename, since that walks the tree. A
  symlink that appears at the destination during the sync is moved aside as the
  previous output; a mount point there may fail the rename. ADR-0017 records
  the gap.
