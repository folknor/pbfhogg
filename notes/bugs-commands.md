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
- Refusals of `inspect::digest` name the commands `digest` and `diff`
  (`commands/digest.rs`: the sort claim, a block of mixed kinds, and others).
  The texts of the library have not been swept for more of the same.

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
  `altw/join.rs` name `tags_filter::collect_way_node_dependencies`,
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
- Two doc comments are stacked on `reserve_pass0_sets`
  (`way_locations/mod.rs`): the first sizes the sets from the node blobs'
  claimed highest ID, the second says from the file length alone, which is what
  the function takes.
- `altw/reframe.rs` still speaks of a "dense" pass 2 and of errors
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
- A comment in `write/parallel_gzip.rs` says the memory envelope of the gzip
  assembly scales with host threads and not with `-j`. Its one caller
  (`commands/diff/derive.rs`) caps the workers at a fixed `-j`.
- `docs/cli/commands.md`, on `extract --config`, says simple opens every output
  before it reads the input. The input's header is read first.
- `reference/performance/export.md` and `add-locations-to-ways.md` name
  `df98b8d1`, an amended commit that cannot be looked up elsewhere. The landed
  commit with the same code is `8b4f9e50`.
- `DEVIATIONS.md` disagrees with itself on the indexed text diff. "diff PBF:
  full validation for decoded indexed text blocks" says every decoded block is
  fully validated; "diff text: indexed metadata is checked when a version is
  printed" describes a narrower check, which is the later change.
- The `wontfix(fd-per-call)` comment of `pread_execute`
  (`commands/extract/common.rs`) says simple extract calls it three times. The
  number of calls depends on the route and the kinds read. The reasoning about
  the cost of an open does not.
- `notes/todo.md`, "`--direct-io` at planet", lists merge-changes as not
  measured. That command has no `--direct-io`.
- `docs/cli/commands.md`, "digest", does not list among the refusals of the
  full form a claimed timestamp whose milliseconds do not fit 64 bits. The
  library docs do.
- The text of `OversizePart::HeaderWayMembers` (`error.rs`) and the docs of the
  variant say the `WayMembers-v1` bitmap cannot be dropped without misreporting
  way-member nodes. A way blob without a payload, in a file that declares the
  feature, is refused by the readers that check, so the fault of dropping it
  would be an output that does not hold what its header declares.
- The module doc of `commands/input_front.rs` has a line far over the usual
  width (the one with `InputSource::open_random_access`), which `brokkr fmt`
  does not wrap. Cosmetic.
- The test helper `mixed_kind_block` in `commands/check/index.rs` says that
  every scanner stops at the first element field, the comment on the one in
  `cli_check_index.rs` says that the scanner cannot see the relation, and a test
  in `blob_meta/tag_index.rs` says that `scan_group_tag_keys` stops after the
  ways. The walk in `blob_meta/scan.rs` reads every field and records that the
  group mixes kinds. Their blocks also have tag keys without values, which the
  decoder refuses.
- The module comment of `crates/cli/tests/cli_defensive_input.rs` speaks of two
  tests and of byte mutation helpers that are still to come. The file has more
  tests and uses `mutate_blob_header_indexdata` and `mutate_blob_payload`.
  ADR-0004 sends pending coverage to this comment.
- A test comment in `commands/altw/reframe.rs`, on
  `packed_and_unpacked_spellings_produce_identical_output_bytes`, says twice
  that `add-locations-to-ways` output is compared byte-wise with osmium in
  `brokkr run verify`. That check compares decoded elements, as the comment on
  the production code above now says.
- `CHANGELOG.md` does not say that `cat` now refuses a blob whose header has no
  room for indexdata beside a field pbfhogg does not know, where plain `cat`
  dropped the field before. It takes a blob header close to 64 KiB;
  `docs/cli/commands.md` says it. Not checked: whether the changelog also covers
  what `cat` now does with a file without indexdata that declares way members
  and has a blob of several kinds with ways.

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

## CMD-156 - One feature with many long tags can fill the memory of an export

Reported by: the spar partner of the `geojson` entry points and of the located
export (2026-12-26); read from source, not run.

A feature is formatted whole before any of it is written. Its tags name strings
of the block's table, so many keys can share one long value: 100,000 different
keys with one value of 8 MiB fit an ordinary blob and make a feature of hundreds
of GB. The cap on a worker's text does not help, since the block then goes to the
consumer, which formats it without one (`FeatureConsumer::format_and_write` in
`commands/export/mod.rs`). Only a hand-made file does this. A fix would hand
the text of the tags on in pieces on that path, once everything that can still
refuse the feature has been asked.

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

## CMD-161 - The public surface was never compared with rustdoc's own output

Reported by: the implementer of making `commands` private and the
documentation pass, with their spar partner (2026-12-26); narrowed 2026-12-26.

The source-policy rule `public_surface` walks the library's public items from
the source, and holds each to one path. What it does not see is named in its
module docs: items a macro makes (records of `geocode_index::format`), methods,
items no path reaches, and whether every type in a public signature can be
named. Rustdoc's list of all items would show the first two, and has not been
looked at: brokkr runs rustdoc as a check and keeps no pages. Nothing is known to
be wrong.

Kind: not verified.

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

## CMD-172 - The ID sets of the sparse location join have no bound

Reported by: the implementer of the located export (2026-12-26); read from
source, not run.

The sets that pass 0 fills for `add_locations_to_ways` and
`locate_and_export_ways` have no bound taken from the host's memory. A
hand-made file whose ways refer to few, widely scattered IDs makes a chunk of
the bitmap for each: about 1,000 blocks of 1,000 such IDs come to about 4 GiB
with a location table of 8 MB (worked out from the source, not measured). The
set of positive IDs is also not charged when the table is judged
(`way_locations/mod.rs` charges the negative ones). A fix charges
`IdSet::footprint_bytes` while the sets grow.

## CMD-176 - DEVIATIONS.md says more than osmium does about duplicate node IDs

Reported by: the scout and the implementer of the located export (2026-12-26);
read from the vendored libosmium source, not run.

"add-locations-to-ways and apply-changes: a node at two coordinates is refused"
says osmium's sparse index returns whichever record an unstable sort leaves
first. `flex_mem` sorts only if IDs descend. On ordered input it returns the
first record, and after a switch to its dense form the last.

## CMD-179 - Limits in how a defect or a panic reaches the caller

Reported by: the implementer of the errors-and-limits work, with its spar
partner (2026-12-26); read from source, not run.

- By design, ADR-0019: a defect that never reaches the consumer of a streamed
  pass can still be lost, since an unordered pool keeps its first error and an
  ordered one drops speculative results. In the check pair, a defect of the
  reference check after its first ordinary failure is not kept either.
- Open: a panic of a worker started with `threads::scope` goes on in the calling
  thread, while one in the pipelined decode pool becomes `Panicked`. The shared
  error lists document it. Making all of them errors was turned down: a release
  panic on the calling thread (ADR-0021) would still be one, and a caller's own
  callback can be the source.
- Checked and left as it is: "A set member was published on its own"
  (`output.rs`) stays an internal error, since the public API gives no owned
  member.

## CMD-180 - A huge thread count is cut to 1024 without a word

Reported by: the implementer of the errors-and-limits work (2026-12-26);
unverified beyond the source.

- `-j` accepts any number up to the width of `usize` and is cut to
  `MAX_WORKER_THREADS` in silence. Whether it should say so was not discussed.
- The ceiling is chosen, not measured, and does not bound memory:
  `ParallelGzipWriter` documents about 9 MiB for each worker. Which commands
  panicked on a huge `-j` before the ceiling, and which started that many
  threads, was read and not run, `par_map_reduce` excepted.

## CMD-181 - The located export refuses over things it does not write

Reported by: the implementer of the located export (2026-12-26); read from
source, not run. Limits, documented or chosen.

- A node that no exported way has still refuses the file if its coordinate does
  not fit 32-bit integers of 10^-7 degrees (block offset and granularity), since
  all nodes of a blob are read alike. So does a relation blob that cannot be
  inflated or framed, since its kind has to be seen. Both are documented.
- A chosen way with one single reference, or outside the box, refuses the run if
  its node is missing, though it could never be written. Otherwise the count of
  missing locations would depend on the box and the geometry. A second count, of
  the zeros that are really in the output, was thought of and not made.
- The hints for a file that declares locations on its ways go by the header. A
  way without any can be in such a file, and a plain export then skips it as
  invalid. The hint says so; nothing looks at the ways.

## CMD-187 - A required field is not looked for in what is not decoded

Reported by: the implementer of refusing elements without a required field
(2026-12-26); read from source, not run. A chosen limit (ADR-0013;
`DEVIATIONS.md` says "wherever it is decoded"). Takes a hand-made or damaged
file.

- Whether `add-locations-to-ways` refuses a plain node without a coordinate
  depends on the engine. Sparse reads every node blob. External copies a kept
  node blob raw if no way refers to a node in its ID bucket, so with
  `--keep-untagged-nodes` the bad node can be in the output. The same goes for a
  relation without an ID if neither option that scans relations is set. No wrong
  place or ID is made up.
- `export --resolve-way-locations` holds a relation blob to its kind with
  `scan_kinds` (`scan/kinds.rs`), which only frames the relations. A relation
  without an ID passes there. The export writes no relations.

## CMD-188 - renumber and the readers differ on malformed node fields

Reported by: the implementer of refusing elements without a required field
(2026-12-26); read from source, not run. Takes a hand-made file.

- `renumber` checks that a plain node has a varint for each coordinate, not
  that the varint fits 64 bits: `Cursor::read_raw_field` takes one of ten bytes
  whose value overflows. The output then has a node that every reader refuses,
  as the input had. The same holds for other fields that the splice copies
  unread (keys, values, metadata), as its module doc says.
- A `Node.id` that is not a varint is `InvalidData` ("Node.id is not a varint")
  in `renumber`, also beside a valid one. The readers skip such a field, so they
  take the second and refuse the first as `WireFormat` ("Node.id is missing").
- `renumber` refuses a `DenseNodes` without any `id` field ("no packed ID field
  in DenseNodes") and takes one with an empty field. The decoder reads both as
  no nodes, if the other columns are empty.

## CMD-189 - Elements that are lost or refused with no way back

Reported by: the implementer of refusing elements without a required field
(2026-12-26).

- A limit of old files, read from the tags v0.6.0 and v0.7.1: pbfhogg up to 0.6
  did not write a way or relation at all if its ID was 0 and it had no tags,
  references, members or metadata, while the indexdata still counted it.
  `check --index` reports such a blob. Nothing can bring the element back. IDs
  of 0 do not occur in OpenStreetMap's own data.
- An idea, turned down: accept a deleted plain node without coordinates, as
  libosmium does. It needs a way to say "no location" in all readers, the
  location stores included, which do not read whether a node is deleted. No
  writer is known that leaves the coordinates out. If one turns up, start here.

## CMD-190 - Limits in how the result of a published run reaches the caller

Reported by: the implementer of keeping the result of an unsynced publication
(2026-12-26). Limits, chosen or not defects as far as read.

- `Error::published_result::<T>()` is typed by the caller. A wrong `T` gives
  `None`, like an error without a result. A `PublishError<T>` for each
  operation was turned down: it still needs the untyped form to become a
  `pbfhogg::Error`, and `?` into a `Box<dyn Error>` would hide that error from
  callers who look for it.
- The result can only be borrowed from the error. A caller of `select_by_id`
  who wants to keep `found` has to clone it.
- `OutputError::RollbackIncomplete` can also leave a new output in place (a
  lone file replaced without a backup), and it holds no result. In production
  nothing was found that fails after that rename and before the directory
  syncs; only the test fault `AfterInstalled` gets there. A step added between
  them would lose the summary.
- The `merge-workload` instrument (`crates/bench/src/merge.rs`) prints its
  numbers only if the output was synced too. Left so on purpose: a run that
  failed is no measurement.

## CMD-191 - Two errors of add-locations-to-ways say less than they could

Reported by: the implementer of keeping the result of an unsynced publication
(2026-12-26); read from source, not run.

- A failure in stage 4 of the external join names the file and the offset, not
  the number of the blob: its work items do not have it, though the header walk
  that made them did. `reference/pipeline.md`, "Provenance", says so.
- Unverified: in the node pass of sparse (`node_task`,
  `commands/altw/passthrough.rs`) a failed read has the context "node pass
  pread". Whether a user should see that phrase was not looked at.

## CMD-195 - Ideas and theoretical edges of claimed counts

Reported by: the implementer of taking impossible indexdata for none
(2026-12-26) and the spar partner.

- Idea: say in results and summaries how many blobs, or pairs of blobs, were
  taken on their indexdata, as `blob_pairs_skipped` in `DiffStats` does for one
  case. A claimed number of 0 says that no unverified count is in a result, not
  that the answer was independent of indexdata: a claimed kind or range can
  have decided which blobs were read. A caller who wants a verified answer
  cannot see that he has one.
- Theoretical: most operations add up counted elements with plain `+=`, which
  would wrap in a release build. It takes 2^64 decoded elements. By the letter
  of ADR-0021 such an internal limit would be checked or argued in one place.
- Not a fault as far as known: `PrimitiveBlock::from_vec` takes a block of up
  to 256 MiB, while a blob in a file may decompress to 32 MiB, and the bound on
  a claimed count goes by the second. It is right for every blob that can be in
  a file, but somebody who reads only `from_vec` could think it too low.

## CMD-198 - cat can write a way without locations under a LocationsOnWays header

Reported by: the spar partner of the advice and blob header item (2026-12-26).
A defect, read from source, not run.

Plain `cat` and `cat --repair` encode a blob anew where no indexdata can
describe it, and keep the inline locations its ways have
(`reencode_unclassifiable` in `commands/cat/mod.rs`). A way there with
references and no locations is written without any, while the output goes on
declaring `LocationsOnWays`. `sort` and the filters refuse such a way when they
encode it. It takes a file that declares locations falsely for that way, in a
blob without indexdata of several kinds. A refusal in `cat` would leave the user
without a repair, since `sort` refuses too.

## CMD-199 - Ideas for cat and the commands that copy way blobs

Reported by: the implementer of the advice and blob header item and its spar
partner (2026-12-26). Ideas, none tried.

- `cat --type` for one or two kinds encodes every wanted element of a blob
  without indexdata anew, which loses way locations and the prepass features,
  and refuses such a blob with ways behind an indexed first blob. It could scan
  the blob as plain `cat` does, copy or skip it by the kind found, and encode
  only what no index describes. The first-blob probe for its header and the
  refusal would go, and it would be faster. Put off: it changes what `--force`
  and the library's `allow_unindexed` are documented to cost. Plain `cat` first
  is the way out of the refusal. Related: pbfhogg#164 items 1 and 4.
- No command that copies way blobs checks the prepass fields its output
  declares; only `digest --form full` looks at their form. If that is wanted it
  is one decision for `cat`, `cat --reindex`, `sort`, `cat --dedupe`,
  `getid --invert` and `degrade`. Turned down for plain `cat` alone.
- A file with a blob of several kinds, ways with pins or declared way members,
  and repeated metadata that needs `--repair` is taken only by
  `cat --repair --clean <ATTR>`, which costs an attribute and all way locations.
  An option of `--repair` that accepts the loss of the two features would do.
  Takes a hand-made file.

## CMD-200 - Commands printed as advice may not work as pasted

Reported by: the scout of the advice item (2026-12-26). Unverified, read from
source.

- `shell_word` (`crates/cli/src/exit_code.rs`) leaves a file name that starts
  with `-` as it is, which the command line would take for a flag. `./` before
  the name would settle it.
- The same function shows a name that is not UTF-8 changed.
- `repair_advice` names `sort --distrust-metadata` without saying that `sort`
  reads its input more than once, so that input from a pipe has to be saved
  first. The advice for a blob no indexdata can describe says it.

## CMD-201 - What apply-changes and the external join do with indexdata and blob headers

Reported by: the implementer of the advice item (2026-12-26); read from source,
not run.

- Unverified wording: `add-locations-to-ways` with the external index says of a
  blob out of order that it is "holding id N"
  (`commands/altw/external/blob_meta.rs`), where N can come from the indexdata
  of a blob that was not decoded. `diff` and `apply-changes` no longer word it
  so.
- Known limit, accepted by ADR-0013: a false range that does not make the output
  go backwards is not seen by `apply-changes` for a blob it copies undecoded. A
  change to a node that the blob holds outside its claimed range is written
  beside the old node. `check --index` finds the false range.
- Observation: `apply-changes --force` gives a blob without indexdata a new
  header and drops every other field of the old one (`reframe_raw_with_index`
  in `write/framing.rs`), where `cat`, `cat --reindex`, `cat --dedupe` and
  `sort` keep unknown fields. It declares neither prepass feature, so nothing
  the output says is wrong.

## CMD-202 - Two cases where a user is refused twice or for more than needed

Reported by: the implementers of the verify checks and of the advice item
(2026-12-26). Limits and ideas, not defects.

- `add-locations-to-ways` with the external index, on input without indexdata
  that is also unsorted, names the missing indexdata and not the order. Which of
  two faults is named is not promised. A user who adds indexdata is then refused
  a second time.
- The way around an export too large for the memory, `add-locations-to-ways`
  first, looks up the nodes of all ways. It can fail for a way the export would
  leave out: one with a missing node, or one whose node has several locations in
  a file with history. The advice and the docs say so. An option that locates
  only the ways that expressions choose would help.

## CMD-203 - Two limits around cancellation that only a careless or huge caller meets

Reported by: the implementer of the cancellation and host method tests
(2026-12-26). Ideas, not defects as read; neither is measured.

- `PbfWriter::flush` succeeds after a write was refused because the invocation
  was cancelled, so a pipelined writer from `PbfWriter::to_path_with` ends a
  valid PBF that lacks the refused blocks. Only the refused write said so, and
  an output of a session is still refused at publication. It takes a caller that
  ignores the error of a write and trusts `flush`. Kept as it is by ruling:
  `flush` does not repeat a refusal already reported. The idea is to remember
  that a write failed and refuse the flush.
- The dedupe of `simplify_changes`, which sorts all changes in memory, has no
  checkpoint (ADR-0019), so a cancellation during it waits for the sort. Only a
  very large set of changes makes that felt.
