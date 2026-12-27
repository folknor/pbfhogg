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

## CMD-144 - Should degrade guarantee a false tag index?

Reported by: the scouts of the `transform` entry points (2026-12-25).

`--corrupt-tagdata` writes a fixed singleton key set without inspecting the
payload. A blob whose only key is `pbfhogg:degrade:no-such-key` still has an
accurate index. Decide whether the flag should guarantee a mismatch.

## CMD-145 - Comments and pages that no longer match the code

Reported by: the scouts and implementers of the `subset` and `transform` entry
points (2026-12-25); read from source.

- ADR-0012: "a type that several groups share is at the crate root" does not hold
  for `host::Host`, `geo::Bbox`, `InputSource` and `RunScratch`; "one shape"
  leaves out `check_ids_and_references` with its two options structs; "its type
  then has no `Default` of its own" cannot hold for a `bool` or an `Option`.
- Fixtures of `crates/source-policy/src/rules/test_imports.rs` and
  `lifecycle.rs` spell paths that never existed or are gone, such as
  `pbfhogg::cat::run`. They test the reading of tokens, so nothing is wrong
  with them.
- `reference/datasets.md`, `reference/verify.md`,
  `reference/performance/read-pipeline.md`, a comment in
  `geocode_index/reader.rs` and a devkit fixture
  (`crates/devkit/fixtures/brokkr-host/data-paths.toml`) still name the
  maintainer's other projects, which were taken out of `reference/pipeline.md`.
- Unverified: the doc of `enforce_missing_locations_policy`
  (`way_locations/mod.rs`) links `add_locations_to_ways`, which that module
  does not import and which a build with `geojson` alone does not compile. The
  private docs of that build were not rendered.
- "Direct sparse ALTW sink" in `reference/performance/export.md` says the
  staged output publishes the GeoJSON only if join and export succeed. That is
  the command's doing now, not the library's. It is a dated record.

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
- Decide whether `inspect --indexed --json` should carry a schema version.
  The probe currently returns only the `indexed` boolean.
- A library caller who sets the hidden `direct_reads` of
  `summarize_blob_indexes` gets the diagnostic `inspect.direct_io_ignored`,
  which speaks of a fallback to a decode that the library operation does not
  have. The text would have to come from the command line.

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

## CMD-165 - README claim about bounded memory

Reported by: a newcomer's review of the 0.8.0 documents (2026-12-26); each
point checked against the sources.

- "Every command, bounded memory, no compromises" stands against the README's
  own goal for 1.0 further down.

## CMD-166 - Guide and library pages that say false or unbacked things

Reported by: a newcomer's review of the 0.8.0 documents and its scout
(2026-12-26). Checked against the sources unless said.

- `docs/index.md` gives Denmark timings with no commit or host.
- Unverified: "O_DIRECT requires a real filesystem (not tmpfs)", in
  `advanced.md`, `install.md`, `configuration.md`, `writing.md` and
  `docs/cli/commands.md`. No reason is given and it was not tried.
- `LIBRARY.md` and `docs/guide/writing.md` state "compatible with all tools",
  "better ratio" and convergence to a serialization floor as general truths,
  and `for_each_pipelined` as the fastest ordered read, without a measurement
  that supports them for any input.
- `crates/cli/README.md` has performance figures that differ from the main
  README's, with no commit or host.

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

## CMD-201 - What apply-changes does with indexdata and blob headers

Reported by: the implementer of the advice item (2026-12-26); read from source,
not run.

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

## CMD-204 - The auto index note says sorted where only the header declares it

Reported by: the spar partner of refusing ways without declared locations
(2026-12-27); read from source. A wording fault in a message.

The `altw.auto_select` note of `add-locations-to-ways`
(`commands/altw/mod.rs`) says "sorted=true, indexed=true" also where it goes on
to say that admission of the external index was refused because the blobs are
not in order. It means that the header declares the order. "header declares
sorted" would be right.

## CMD-205 - Limits of the commands and file names that messages print

Reported by: the implementer of the advice item and its spar partner
(2026-12-27). Limits, read from source and not run unless said.

- The advice about false indexdata and about blobs that no indexdata can
  describe (`repair_advice`, `undescribable_advice` and part of
  `not_indexable_advice` in `crates/cli/src/exit_code.rs`) puts commands in
  backticks inside prose. A file name with a backtick breaks how that reads,
  though the word is quoted right. Commands on lines of their own, as in the
  advice for an unsorted file, would settle it.
- By design: a name that is not UTF-8 or has control characters is printed as
  `$'...'`, which bash, zsh and ksh read and dash and older shells do not. A
  command substitution with a sentinel would work in all, but not as one word.
- The commands in advice write to fixed names such as `sorted.osm.pbf`. If the
  input has that name the command is refused for writing onto its input, and if
  the file is there, for want of `--overwrite`.
- Error messages show a file name with `Path::display()` (the location text in
  `crates/lib/src/error.rs`), so newlines and terminal control characters reach
  the terminal as they are, and a name that is not UTF-8 is shown changed. Only
  the commands in advice spell it out. It takes a hostile or odd file name.

## CMD-206 - A way without its declared locations still passes some commands

Reported by: the implementer of refusing such ways in cat and repack
(2026-12-27). Accepted behaviour and one open question; it takes a base that
declares `LocationsOnWays` falsely.

- `apply-changes` keeps such a way of the base as it is, also in a blob it
  encodes anew, with and without `--locations-on-ways`, and without a warning.
  That is documented. Whether it should refuse, like every other command that
  encodes a way anew under the declaration, is open.
- `renumber` copies the location fields of a way without reading them
  (`commands/renumber/wire_rewrite.rs`). It was not looked at for this.
- `sort`, `cat --dedupe` and plain `cat` copy a blob without looking at its
  ways. Accepted by ruling; `check --locations` finds the way.

## CMD-207 - Two statements about LocationsOnWays that are wider than the code

Reported by: the scout of refusing ways without declared locations
(2026-12-27); read from source. Documentation faults.

- `DEVIATIONS.md`, on the header of a `cat` over several inputs, says the output
  declares `LocationsOnWays` when every input does and that this holds for every
  cat path. `cat --clean`, and `--type` for one or two kinds where the first
  blob of an input has no indexdata, encode ways without locations and do not
  declare it (`Ways::Reencoded`).
- The comment on the way validator in `read/block.rs` says a way written without
  the `LocationsOnWays` feature carries neither coordinate array. A file may
  carry the arrays undeclared (`docs/cli/commands.md`, "Output header"), and the
  validator checks them whatever the header says.
