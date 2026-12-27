# pbfhogg-verify: cross-validation contract

`pbfhogg-verify` (`crates/verify`) cross-validates the pbfhogg CLI against
osmium, the one reference tool. It replaces pbfhogg's part of
`brokkr verify`, with the complete suite available here.

```sh
brokkr run verify sort --dataset denmark
brokkr run --with-commit REF verify all --dataset germany
```

`verify` is the `[program.verify]` entry in `brokkr.toml`, which always
builds pbfhogg as the peer (except for `clean-references`, which needs
none and must then be the first argument). Use
`--with-features pbfhogg/linux-direct-io` before `verify`
when requesting `--direct-io`. The verifier reports a missing
`linux-direct-io` build feature as a verifier error before running checks.
The verifier never calls brokkr and links no pbfhogg, so no
verdict rests on pbfhogg code compiled into the verifier; verifier-owned
readers and models over the inputs and reference-tool output are the
independent evidence. Nor does a verdict rest
on the pbfhogg CLI judging its own output, except at the residues listed in
"Where pbfhogg is still a comparator" below.

## How outputs are judged

- **Element equality** is the verifier's merge of osmium's decodings
  (`opl_compare`): `osmium cat -f opl[,add_metadata=false][,locations_on_ways=true]`
  normally writes PBF decodings to the run's store (`RUN/decodings/`, below). A
  comparison reads those decodings or the expected streams projected from
  them, then performs a streaming merge
  keyed by kind and ID in osmium's object order (kind node, way, relation;
  then ID zero, negative IDs by magnitude, positive IDs by magnitude) that
  requires each side strictly ascending, so it also certifies, as osmium
  decodes them, that neither side repeats or misorders an object, and
  compares every record line byte for byte, unless stored decoding
  summaries decide it ("Decoding summaries" under Reference cache). Repack
  and degrade use the same
  merge walk without the order requirement (`compare_sequence`, as osmium
  diff walks its inputs): no unmatched or differing record then means the
  two record sequences are equal element by element, in any order; that is
  their claim, not identity under a sort. Differing identities are
  classified first-only, second-only or differing and written to a listing
  beside the outputs, both sides' records included. When the merge fails,
  or a side's decode fails, each decoding already made is kept in the
  store, never evicted or removed, so the path an error names survives in
  the kept run directory.

  **Decoding reuse.** Within one run a file-backed decoding is made once
  per source and policy and reused by every later comparison, order scan and model read,
  across checks: the source is the file's identity stamp (device, inode,
  size, mtime, the same stamp input identity uses) plus its name from the
  first dot, since osmium chooses its reader from the name. Cache-placed
  reference artifacts, hard links of one inode, meet across checks;
  byte-identical files at distinct inodes do not. This keeps named
  encoding fixtures distinct when their osmium responses depend on the
  filename. A reuse is still an observation: the file is watched, every
  input revalidated and the
  lifecycle checkpointed. Order and counts are recorded per source once a
  decoding was read whole for its keys (an order scan, a completed strict
  merge, a judged walk's drain), under any policy, since every policy
  writes the kind and ID alike. The store keeps the record bytes of each
  policy separately. A call pins its retained operands before it makes any
  missing one. The field-policies merge can project a missing reduced
  decoding from a successful retained FULL file for the same source.
  It projects only when every missing operand qualifies, then watches
  and rechecks those operands like a literal group. A different record
  layout sends the whole group through the literal path. That path
  makes missing decodings together as one launch group (see Processes),
  one decode per distinct source and policy, with a pin per operand.
  Literal decodings supply the persistent summary keys. Repack and degrade
  can stream a single-use output into a whole-sequence summary. Drop and
  unsort can stream the output into the sequence merge. A strict
  comparison with one summary stored can stream a last-use side into its
  summary ("Decoding summaries" under Reference cache). A completed or deciding streamed
  comparison retains order and counts for the source.
  Idle decodings are evicted least recently used down to
  `DECODING_BUDGET` (`crates/verify/src/tunables.rs`) after each use, one
  larger than the budget first, and before each group of new decodes down
  to the budget less the sum of their estimates; a germany-scale estimate alone exceeds the
  budget and sheds them all. The budget bounds retained idle bytes, not the
  filesystem's headroom for the decode in flight. At the run's end the
  store is removed, kept run or not, except decodings kept as evidence.

  This is equality of osmium-decoded records under a field
  policy, not of wire fields: absent metadata becomes libosmium's defaults on
  both sides, timestamps are whole seconds, coordinates are at 1e-7 degrees
  and a string is cut at an embedded NUL. OPL escapes its separators, so tag
  boundaries are compared (osmium diff's checksum feeds tags without
  lengths, so `a=bc` and `ab=c` collide there; no check judges with osmium
  diff). Metadata is compared everywhere except the `diff --format osc`
  roundtrips; inline way coordinates are compared when both files declare
  `LocationsOnWays`, except in apply-changes, which never reads them (its
  declaration and `check --locations` verdicts judge them). Where
  coordinates are the command's promise (add-locations-to-ways), the check
  requires both declarations. Where pbfhogg keeps the input's declaration
  (cat, sort, getid in every mode, getparents, tags-filter, extract), the
  osmium reference PBF, when needed, is written with
  `-f pbf,locations_on_ways=true` when the input declares it, and every
  osmium output or sorted copy written with that option must declare it (a
  verifier error otherwise), so a kept declaration is compared coordinate
  by coordinate. Multi-extract's reference is pbfhogg's own sequential
  extract, so its coordinates are held to the engine parity; the
  standalone extract comparison is what holds them to osmium. The option
  follows the declaration, not the payload, in every one of these checks
  and `cat --dedupe` on purpose. Lat/lon arrays
  an input carries without declaring them are not content these commands
  promise: a blob copied whole keeps them as bytes, a re-encoded way drops
  them (cat's rebuild of an unclassifiable blob keeps them), since the
  commands that keep coordinates on a rewrite do so only under the
  declaration. pbfhogg never
  declares them on such an input, so `Policy::between` reads no coordinates
  whatever option the reference got, and no false failure is possible.
  `cat --dedupe` still holds every passthrough blob byte for byte to the
  operand it was fed, arrays included. Asking osmium for the arrays by
  payload instead would be wrong there: a derived operand then declares
  `LocationsOnWays`, a merge of two such operands correctly keeps it, and
  the judge, which holds the merge to the undeclared input, would fail a
  correct output.
- **The field policies are held to real data** by `field-policies`, the
  first check of the suite, which runs no pbfhogg. On a slice of the input
  built by osmium (the first IDs of each kind's first data blob, `getid -r`
  for nodes and ways, plain `getid` for relations, one `osmium sort` of
  both, since getid keeps the input's stored order, and
  `add-locations-to-ways` over the sorted slice), osmium's OPL decoding with metadata and coordinates is edited
  one record and one field class at a time: version, timestamp, changeset,
  uid, user, a tag value, a tag boundary, a node coordinate, a way ref, an
  inline way-node coordinate, a member type, ref and role. Each edit is
  written back by osmium and compared with the unedited copy under FULL,
  NO_LOCATIONS, CONTENT and `Policy::between`: a policy that claims the
  class must report exactly that identity as differing, one that does not
  must report identical. Which field changed is read back from osmium's own
  decoding over the whole record, not from the comparator under test, and
  every other record must be unchanged. `between` is held to all four
  declaration combinations and to a pair differing only in inline
  coordinates: every identity is unique, the undeclared copy keeps no
  inline coordinate, the expected set is the ways the declared decoding
  locates, and when that set is not empty FULL must report exactly one difference for each affected
  way identity and nothing one-sided, and the ignoring policies must
  report no difference by count or by identity. Visibility is not controlled: libosmium writes it only to
  history files. A class with no candidate record is named in the PASS
  line; any control that fails or cannot be built is a verifier error
  (`ERROR`, exit 2), which stops a suite, since every later element verdict
  rests on the comparator. Which policy each check passes is not
  established by it; the generated protocols in `crates/verify/tests`
  establish it for some checks, their fake osmium decoding by the
  requested OPL options: a version-only change of pbfhogg's output fails
  extract, multi-extract, cat, tags-filter, repack, degrade and
  apply-changes (both modes) and passes the derive-changes roundtrip; an
  inline-coordinate-only change fails repack and degrade and passes
  apply-changes in both modes. In the text diff, a version change
  pbfhogg's header omits fails, and a version-only or
  inline-coordinate-only change passes as common (the listing judges
  content, which excludes coordinates, so reading them would not change
  the verdict); a version-only change of one relation fails renumber.
  On add-locations-to-ways, a version-only or inline-coordinate-only
  change of the external engine's output alone fails exactly its
  comparison with osmium and the engine parity, each by name, which
  witnesses the both-declared branch of `Policy::between` there. On an
  input declaring `LocationsOnWays` whose first data blob is indexed, an
  inline-coordinate-only change of pbfhogg's outputs fails cat's way arm
  and sort's element comparison, by name, which witnesses
  that branch on cat and sort. On getid-removeid, over an input with one
  indexed node blob and one indexed way blob, the same change fails
  exactly the comparisons whose outputs hold the way: plain getid,
  `getid --invert` without way IDs and both `--add-referenced` modes. cat `--dedupe` is driven on four indexed
  node blobs whose way exists only in the fake decoding, so every merge of
  declaring operands keeps the declaration and the same change fails its
  element comparison, while the two merges with the operand derived
  without it compare no coordinates and pass it; a suppressed loss
  warning fails exactly those two by name. No real way blob is in that
  fixture. Its fake writes the
  layout the verifier's own plan predicts, so each merge's plan is also
  held to a hand-written segment trace, and a blob after the last segment
  and a wrong summary count each fail their arm in every merge. Each of these field-policy witnesses names the comparisons a fault fails, in
  order, and the error it raises instead where a check reports one
  (apply-changes' element diff, encoding's index and refusal paths).
- **The `LocationsOnWays` declaration** of each output of sort, cat,
  tags-filter, getid (plain, `--invert` and `--add-referenced`),
  getparents, extract, multi-extract, renumber and apply-changes is judged
  against the command's row in the output-header table of
  `docs/cli/commands.md`, on the file pbfhogg wrote, so that a lost
  declaration cannot switch the element comparison to one without
  coordinates and pass. An output never declares it when the input does
  not. On an input that declares it: `cat --type` on an input whose first
  data blob carries indexdata, getid in every mode, getparents,
  tags-filter, extract, multi-extract, `apply-changes --locations-on-ways`,
  renumber, sort and `cat --dedupe` (whose operands all carry the input's
  header) must keep it, the filters, sort and `cat --dedupe` because a
  rewritten way is re-encoded with its coordinates, renumber because its
  splice copies them beside the renumbered refs. osmium renumber's output never declares it, so the
  renumber check judges the declaration only, never a coordinate value;
  the CLI suite holds the values. The kept declaration is what makes the element comparison read
  every coordinate. The judgement reads every PBF operand of the run: the
  output declares it exactly when every operand does and the command keeps
  it, and carries the loss warning exactly when some operand declares it
  and the output does not, so a spurious warning fails as a missing one
  does. `cat --dedupe` drives a merge of operands that disagree (the
  input with its selection derived without the declaration, in both
  orders), held to the dropped declaration with the warning and to the
  input's elements without coordinates; whether its rewritten ways keep
  their arrays is not judged, since an undeclared output may carry them. The sort
  check holds its input to its domain of one object per kind and ID before
  judging anything pbfhogg did. A `HistoricalInformation` header is
  refused. pbfhogg sort gets `--force` on a wholly unindexed input, so a
  raw variant exercises its supported fallback rather than its refusal; an
  input mixing indexed and unindexed blobs is a verifier error. If the
  input decoding does not establish strict order, the
  reference sort runs first and its output is scanned. A repeated object
  anywhere in the input (across blobs included) is a verifier error. A
  snapshot header can accompany `visible=false` records, which also keep
  the reference sort so its visibility normalization is observed. The
  remaining commands must drop the declaration with the loss warning as
  documented. The warning is read from pbfhogg's stderr as the
  CLI renders
  `header.way_metadata_loss` (`Warning: the input declares ..., which the
  output does not declare`, `LocationsOnWays` a member of the list).
- **Order and counts** of an output come from its osmium OPL decoding: a
  file is in strict order when its objects ascend by kind and then ID with
  none repeated. Where the output is a side of a strict element comparison
  and nothing that can fail comes between, the verdict is read from that
  comparison's own decodings (`opl_compare::compare_judged`): sort's output,
  derive-changes' pbfhogg roundtrip, pbfhogg's side of the
  input-order family's comparison (cat, tags-filter, getid, getparents,
  add-locations-to-ways), both sides of each extract strategy, and each
  multi-extract region on input that repeats no ID. At the first step-down the merge stops pairing,
  reads each side to its end for its order and counts, records the order
  verdicts (a reference side's disorder is the verifier error that it
  cannot be compared by ID), then raises the error the strict merge raises at that
  cursor; the listing is then a prefix and both OPL files are kept. A read
  or parse error before any step-down is raised with no order verdict.
  Elsewhere (the reference side of the input-order family, apply-changes'
  output, multi-extract's sequential sorted copies) a separate decode
  scan judges it first, since a later failure would otherwise lose the
  verdict. A new decoding for that scan reads metadata and reads inline
  coordinates when the reference header declares them, so the element
  merge can reuse it under the same policy. In the input-order family that
  policy comes from the reference header before any pbfhogg output is read.
  `osmium fileinfo -e` does not serve here: it is a second whole-file read
  beside the decoding the comparison makes anyway, and it judges order on
  its own decoding, not the one compared. It reads whole inputs for the
  extract route test, check-ids, getparents, tags-filter, repack and
  degrade, through its human-readable report (`verify_fileinfo`): the `-j`
  writer reads the corners of the decoded node bounding box
  unconditionally and refuses (exit 1, "Invalid location") any file
  holding no node with a valid location, such as a way-only or
  relation-only file, while the text writer prints that box as undefined
  and the same counts, ID ranges and order flags. apply-changes and
  derive-changes do not run it: their strict comparisons already judge
  order and count.
- **Header claims** (`Sort.Type_then_ID` and `LocationsOnWays` among the
  optional features) are read by the verifier's own `OSMHeader` reader
  (`pbf_frames::header`). Degrade and repack retain the header, frame
  claims, indexdata audit, and the first two indexed blobs' identities per
  kind from one verifier frame walk. The cap, order, layout, and unsort
  placement judges reuse those observations. A successful audit is held
  for the run by device, inode, size, and nanosecond mtime.
- **The frame reader's acceptance** (`pbf_frames`): where pbfhogg and
  libosmium disagree on what it reads, it refuses. Optional fields are
  recognised by number and wire type as both readers recognise them, so a
  known number with another wire type, and a group's changesets, are
  skipped; the framing fields `type` and `datasize` refuse another wire
  type, as pbfhogg does. Payloads are raw or zlib only: pbfhogg reads zstd
  and refuses lz4, libosmium refuses zstd. On a zlib blob it refuses what
  libosmium refuses: no `raw_size`, or any occurrence that is zero,
  negative or above 32 MiB. It refuses what pbfhogg refuses, so an output
  pbfhogg cannot reopen never passes on it: a required feature other than
  `OsmSchema-V0.6`, `DenseNodes` and `HistoricalInformation` (exactly),
  invalid UTF-8 in a blob type, the feature lists, `writingprogram`,
  `source` or the replication base URL, a header bbox that is repeated or
  lacks one of its four coordinates, two `DenseNodes` in a group, and
  `DenseNodes` IDs in an occurrence after a non-empty one. It is stricter
  than both on a repeated or absent scalar ID, a skipped varint past 64
  bits, and indexdata with an undeclared length or two non-empty fields,
  which pbfhogg reads as an unindexed blob. The header bbox's values are
  not read.
  It never reads a value differently from them.
- **Sorted copies** are written by `osmium sort`, with
  `-f pbf,locations_on_ways=true` when the source declares
  `LocationsOnWays`, so inline coordinates survive into the comparison; a
  copy that then does not declare it is a verifier error.
  Copies fed to pbfhogg use osmium's default `simple` strategy, the only one
  that writes the `Sort.Type_then_ID` claim pbfhogg branches on. The `sort`
  check reads the input itself when an independent OPL scan proves strict
  order and the plain PBF roundtrip preserves the compared fields. It uses
  `-s multipass` otherwise. `simple` holds the whole input in memory
  (osmium documents roughly ten times the PBF size), which the kernel OOM
  killer ended on germany. Multipass holds one object type at a time. Its
  observed peak on germany is in the evidence below. A sorted copy of an
  unsorted germany-sized input still takes the simple strategy and its
  memory.

## Inputs

- `--dataset` (default `denmark`), `--variant` (default `indexed`),
  `--snapshot KEY` resolve through `pbfhogg-devkit` from the composed
  `brokkr.toml`, pins checked.
- Real-data verification runs on denmark, germany and fiji only. Every
  dataset-backed input is refused for any other dataset; planet and the
  continents are bench-only. The policy is keyed on the dataset name, never
  inferred from file size. Germany is the scale upper bound: on it the
  osmium sort reference was OOM-killed, OPL decodings filled scratch and
  renumber met far more orphans than on denmark. Fiji is admitted because
  its data reaches the antimeridian, so `geocode` judges real seam data
  there, and selecting it (any variant or snapshot) requires at least one
  judgment across the antimeridian (see the `geocode` row). A region is admitted for what its data exercises that the others
  do not: a new one is a one-line change to `ELIGIBLE_DATASETS` in
  `crates/verify/src/main.rs`, plus `SEAM_DATASETS` when it is admitted
  for the antimeridian. Eligibility admits the name; a host runs
  the region only once it has registered the dataset.
- `--input PATH` names a fixture PBF instead (relative to the project root).
  It exempts only that PBF, never a dataset-resolved OSC or base.

The `all` command also accepts `--osc-seq SEQ`, `--osc PATH` and
`--bbox=WEST,SOUTH,EAST,NORTH`. `--osc` and `--osc-seq` conflict. An explicit
fixture OSC exempts only itself from dataset eligibility. Bboxes require
four finite coordinates and preserve their original spelling. Only `all`,
`extract` and `multi-extract` accept `--bbox`; change-only selection never
implies geographic filtering.

The suite reports every entry in order, including explicit `SKIPPED`
lines counted separately from passes. The shared-fixture sequence is
`check-ids`, `repack`, `degrade`, `apply-changes`, `diff`, then
`diff --format osc`. Text diff can build a missing strip alongside its
indexed diffs. The three locations entries follow this sequence. `extract`
and `multi-extract` are adjacent earlier in the suite. Extract skips without
either a bbox or polygons. Multi-extract skips when neither is configured;
with only polygons it runs a polygon-only config. The six
OSC-consuming entries skip only when no OSC is configured; `time-filter` runs
without one, on less, and says so. The three locations
entries, `degrade -l`, `digest -l` and `apply-changes -l`, also skip for a
fixture PBF or an absent selected-generation `altw-keep-untagged` base; the
first two need no OSC. Configured invalid inputs fail resolution, even
when another missing prerequisite would have skipped the check. Snapshot
fallback never substitutes the primary keep-untagged base.

An input whose header requires `HistoricalInformation` runs the
history-only suite: `extract` and `multi-extract`, the two checks with a
route for input repeating IDs, and every other entry `SKIPPED` as excluded
from it, whether or not it would judge such input. Several refuse a
history header or a repeated ID, and the ground the suite starts from is
not built for it: field-policies' slice takes every record of its first
IDs and its strict walk refuses a repeat, and the order gates other checks
share cannot tell an input's repeat from a reference that misorders. A
history suite therefore claims what the two checks claim run alone.
Without a bbox or polygon it is refused before any check, since both would
skip and a suite that ran nothing would pass. A verifier error in either
still stops it, as in any suite (extract refuses history input osmium
reads out of order, which multi-extract compares when its header claims no
sort). Input that
repeats IDs without declaring history runs the ordinary suite, and stops
at the first check that refuses the repeat.

Selection distinguishes absent configuration from invalid configuration. A named snapshot with no OSC entries uses the
primary OSC table, narrated on stderr; a configured invalid entry or a
missing requested sequence in a nonempty snapshot table fails instead.
Omitting a sequence requires exactly one configured OSC; an empty table is
absent. Inclusive ranges require every sequence. Dataset polygons and the
selected generation's `altw-keep-untagged` PBF have their file digests and
configured pins checked. A fixture PBF skips the suite's keep-untagged base.

## The executable under test

`--pbfhogg PATH`, else `BROKKR_WITH_ARTIFACT`, the raw CLI snapshot brokkr
hands its peer. The run copies it into its own directory, hashes the copy
(printed on stderr) and runs only the copy, so a rebuild during the run
cannot mix executables and the printed digest identifies the CLI build. When
direct I/O is requested for a PBF check, the verifier probes the build before
dispatch with `cat --direct-io`, omitting the required file arguments. Exit
code 64 together with the diagnostic that `--direct-io` requires the
`linux-direct-io` feature is a verifier error. This is the only CLI flag
probe. Otherwise, an executable that refuses an argument fails the check
that passed it.

The verifier never runs brokkr's `BROKKR_WITH_EXE` launcher. That launcher
replays the peer's cargo-recorded environment and cannot remove a variable
only that record holds, so the private environment below would no longer be
exhaustive; and a copied launcher identifies no build.

Each pbfhogg launch writing an output gets a private `--staging-dir`; a
launch whose invocation shape writes run scratch gets a private `--tmp-dir`.
`--overwrite` is never passed: every output lands in a fresh directory.

## Run directory

`SCRATCH/tools/verify/RUNID/` (SCRATCH is the host's `scratch`, default
`data/scratch`, also for a host without a table of its own). RUNID is time, process ID and random bits, created
exclusively, never reused. Each check writes under `checks/NAME/`; each launch
gets its own private directory there. A run in which every executed check passed is
removed unless `--keep`; any other run is kept and its path printed.

## Processes

One verifier thread owns every child it starts. The verifier is a child
subreaper. Stop signals (SIGTERM, SIGINT, SIGHUP) arrive on a signalfd
polled beside each child. Launches run in groups, every member started and
waited for on that thread. A lone launch is a group of one. Grouped launches are an
OPL comparison's missing decodes, uncached reference runs, and the
independent pbfhogg runs of diff, diff --format osc, cat --dedupe and
geocode's two `build-geocode-index` builds, each exit judged at settlement (at
most `PBFHOGG_GROUP` per group, each group judged before the next starts;
in diff --format osc the missing strips run together, then the indexed and
unindexed derives together, or the indexed derive alone when a strip
failed; the indexed exit is judged at settlement, while the strips' exits
and the unindexed derive's exit and fallback note are judged at the parity
verdict, after the roundtrip verdicts; a group abort is raised at the group
boundary). A group settles before the verifier uses its outputs or starts
another group. Settlement collects every leader's status, then kills and
reaps surviving descendants until none remains. Inputs are revalidated at
each member's exit and again after the group settles.

The verifier ordinarily opens outputs only after settlement. One uncached
OPL decode at a time may drain its stdout pipe in a scoped worker while
its group of one runs. The worker computes a provisional summary and may
write a staged listing. The supervisor collects the exit, settles
descendants and joins the worker, then the verifier checks the exit,
revalidates the inputs and checkpoints before placing the listing or
publishing the summary. The supervisor still polls signals and drains
stderr. An early consumer error discards the remaining stdout so the
writer can finish and its exit can be judged. A group abort discards the
provisional result and wakes the worker even if a writer still holds the
pipe.

For a group that requests shared fixtures, memo misses launch alongside
unshared members. Repeated keys within the group reserve one launch. The
results, including hits, are handed back in caller order after all launched
members settle and the input and lifecycle checks pass. With all hits the
verifier revalidates and checkpoints without launching a group. A group
abort publishes no producer record from its launches.

- A descendant that outlived its leader makes the check ENVIRONMENT: its
  outputs may be partial. With several members alive it cannot be
  attributed to one, so it taints the whole group; while siblings run, the
  wait looks for one at a bounded interval and aborts the group as soon as
  it is seen, and a descendant seen only as a reaped exit counts too.
- Any abort of a group (stop signal, stderr overflow, adoption, moved
  input, failed start) kills every member and settles the group before the
  error is raised; an unreapable tree wins over an interrupt, and an
  interrupt over the abort's own error.
- A tree that cannot be reaped stops the run (exit 2, directory kept).
- A stop signal kills the running tree at once and exits 130. Every child
  carries a parent-death SIGKILL; a descendant forked by a launcher does not
  inherit it and may survive a verifier killed by SIGKILL. Nothing is
  promised after SIGKILL.

Stderr capture is bounded to 1 MiB. Exceeding the bound is a verifier error;
the launch is killed and settled immediately, even if it keeps writing.

Children start from an empty environment. Reference tools get a fixed `PATH`
(`/usr/bin:/bin`), a C UTF-8 locale, UTC and a launch-private `HOME` and
`TMPDIR`; osmium is found at startup on the caller's `PATH` (absolute
entries only).

## Input identity

`brokkr run` holds the machine lock for the verifier's whole life, which
keeps every cooperating writer (the dataset tool, benches, another
verifier) away. Each input's identity (device, inode, size, mtime; not
ctime, which cache placement and eviction move on a shared inode) is
recorded when resolved; every pass compares every watched input with that
first stamp, after every reference run (and at the cache's own points inside
one) and every check, and a change makes the check ENVIRONMENT. These are
sequential metadata observations, not a guarantee that no input moved
between them. That detects ordinary external
replacement; a same-size rewrite that leaves mtime equal is not detected,
the local single-user tool's accepted gap; concurrent namespace manipulation by a process outside the lock
is unsupported.

## Producer reuse

The run memoizes selected pbfhogg invocations that produce one read-only file
or stdout report. A key contains the private executable's XXH3-128 digest,
the I/O mode (buffered or direct), and the ordered argv with literal
arguments intact. Each declared input operand is replaced by its identity
stamp and filename suffix, as in Decoding reuse. Each output operand is
replaced by its filename suffix. The key includes whether the invocation
uses scratch. The launch's private staging and scratch paths, the output
destination, and the stdout sink do not enter the key. Byte-identical files
at distinct inodes have distinct input keys. Every reuse revalidates the
watched inputs and checkpoints the lifecycle.

The record holds the producer's artifact path, the identity of any regular
file it wrote there, its settled exit status, its exact stderr bytes, and the
check that launched it. A hit checks that identity and hard-links the file
to the consumer's path. Every consumer treats it as read-only. If the
producer left no regular file, the hit supplies no file. The consumer
receives the recorded exit and stderr, including any nonzero exit, and
interprets those and the output under its own check rules. A failed exit or
a successful exit missing a required file can fail each dependent check
independently. The memo is in memory for one verifier run. A kept run
directory retains its files for diagnosis, and later runs always launch
their own producers.

The shared producers are the initial `apply-changes` in apply-changes and
the text diff check, `degrade --strip-indexdata` of the base in check-ids,
repack and both diff checks, and the simple polygon extract in extract and multi-extract's
sequential baseline. The buffered baselines and the judged direct runs
use distinct entries. The `--locations-on-ways` apply has distinct argv.
Check-ids' fixed indexed fixture for `append_empty_claim` is produced
privately so its mutation touches only that file. Its two unsort
fixtures use the same source and both request `--force`. One uses the
explicit block cap and retains indexdata to witness a step down across
blobs. The other strips indexdata and witnesses a step down within a
blob. The strip-only prerequisite can still be shared.

Apply without locations, apply with locations, merge and OSC tags-filter
each run their CLI on the selected change file. Each check observes that
command's input handling, arguments and resulting output. Producer reuse
applies when the complete invocation is shared, as it is for the initial
plain apply.

Repack and degrade also share their input observations at the same resolved
path and identity: osmium fileinfo, the header, framing, and the verifier's
index audit and collected claims. For indexed input both checks judge
`pbfhogg check --index --json` from its memoized stdout report and recorded
exit and stderr. Each runs its output checks separately.

## Reference cache

Completed reference executions are stored at
`SCRATCH/tools/verify-reference/` (format 2). That cache holds reference
executions and decoding summaries. Every comparison is decided again. The
element comparison's OPL decodings stay within a run: each is as large as
its input, and publishing them filled a germany run's scratch. Within a run
they are reused under a budget ("Decoding reuse" above). What is kept
across runs is a summary of each decoding ("Decoding summaries" below). A
hit is shown as
`osmium sort cached 1.2s` in the check's steps, timed like a run (probes,
digests, validation and placement); `--verbose` also shows the hit in detail.

The key includes the declared run ID, literal arguments, input content and
filename suffixes, output artifact names, controlled environment, executable
bytes and version, and the shared-library closure resolved by `ldd`.
Identity probes use the same lifecycle and private environment as tool runs.
The `--version` and `ldd` probes run once per run. Their answers are bound
to the executable's digest and, for each library path `ldd` printed, its
canonical target and that target's digest; every key observation checks
that binding and probes again when any part of it moved. A library newly
placed earlier on the search path, or an `/etc/ld.so.preload`, moves no
file the probe named and is not detected: the verifier is a local
single-user tool and does not defend against it. File digests of inputs, the executable and
its libraries are taken once per run and reused while the file's stamp
(device, inode, size, mtime) is unchanged; a first digest reads
through one handle whose stamp must hold before and after, and a file seen
changing meanwhile is ENVIRONMENT.
When identity cannot be established, the reference runs uncached. Utilities
started by launcher scripts and libraries loaded outside the `ldd` closure
are outside that identity.

Only accepted exits with every declared output present can be published.
The same probe settles the run for its check: a fresh run that exits with
an accepted status but leaves a declared output or its stdout missing, or
not a regular file, is a verifier error naming each such artifact (see
Results for how an unaccepted exit is judged). A run that did not complete
places nothing at the check's paths.
Inputs and tool identity are checked again after execution; input movement
is ENVIRONMENT. After all children settle, cancellation, input identity and
the tool binding (without a new probe) are checked immediately before the completed staging tree is renamed into
place. Staging paths include RUNID; sweeps exclude the current run's staging
and removals never follow symlinks. Published artifacts and manifests are
immutable. A lookup accepts an artifact whose stamp (device, inode, size,
mtime; not ctime, which placement moves) equals the one its manifest
recorded, without reading it, and hashes it in full only when the stamp
moved; a rewrite in place with mtime set back is not detected. Publication fsyncs artifacts, manifest and
directories. Checks receive
their own hard links of the read-only cache inode (copies across
filesystems), so eviction cannot remove a live check's files. A reference
artifact that becomes an input is watched on that shared inode without a
copy. Checks must never modify reference artifacts in place; a write moves
the stamp, so the watching check is ENVIRONMENT and the entry's next lookup
rehashes and drops it.

`--fresh-reference` bypasses hits and replaces completed entries.
`--reference-budget BYTES` sets the maximum retained logical artifact bytes
(default 20 GiB); the newest used entries that fit are retained after a
normally concluded run. Zero retains none. A separate `used` file records
recency. Cache storage or eviction failures are reported; eviction failures
do not change the verification verdict.

### Decoding summaries

A summary is osmium's reading of one exact input under one OPL policy, as
the verifier observed it while reading that decoding whole without a read
or parse error: whether its objects strictly ascend in object order, its
object count per kind, and the XXH3-128 of the whole OPL byte stream. It is
stored in `SCRATCH/tools/verify-reference/summaries/`, one small file per
key, for every input decoded, pbfhogg outputs included: it describes bytes
osmium decoded, keyed by those bytes, and says nothing about the command
that wrote them. The key is the decode's reference-cache key (tool identity
with its `ldd` closure, controlled environment, literal arguments with the
`-f` policy, input content digest and filename suffix) under a summary
format version, and a lookup compares the full key text. A decode's key is
planned before its launch and must be observed again, unchanged and without
a new probe, once its launch group settled; a decoding whose key did not
hold publishes no summary. Publication revalidates every watched input
first. A malformed or mismatched summary file is a miss and is removed.
Field-policies reruns the comparison controls on every invocation to
observe the current merge reading each claimed field. It also compares
FULL projected to NO_LOCATIONS and CONTENT with independently specified
literal osmium writes, byte for byte. The witnesses cover a real located
slice, escaped text, absent fields, repeated and disordered records,
and a defined inline coordinate that FULL refuses while the reduced
writers succeed. Reference cache hits can supply its expensive slice
acquisition artifacts.

A strict comparison (`compare`, `compare_judged`; the harness's element
equality and judged order walks, diff's comparison and the element-diff
comparisons of `verify_element_diff`) is decided from summaries when both sides' summaries, looked
up under one tool binding, are strictly ordered with equal counts and
equal digests: neither side is decoded or merged, the listing is written
empty and the result counts every object as the same. With one side's
summary stored, only the other side is decoded and scanned; its summary
must carry the key looked up. Each caller declares, per side, whether a
later reader in the run still needs that operand's records. A side
declared last-use, with nothing retained for its source and policy and
not held for a later multi-extract pass, against a stored summary that
counts at least one object, decodes with `osmium cat -o -` and is
summarized from the pipe. Only a complete, nonempty stream that is strictly
ordered and equal to the stored side, with its key observed again
unchanged after settlement, decides; it is then published and recorded.
Any other streamed outcome is forgotten, and that side is decoded to a
file and scanned as above, so its scan, summary and evidence are the
file-backed ones. A refused streamed decode is raised as the file-backed
decode raises it. Callers that normally pass with differences
(`verify_element_diff`, diff) and operands a later comparison or
projection reads (osmium's output, the suite input, add-locations
outputs before engine parity, derive roundtrip operands, multi-extract's
sequential side and its first pass on unsorted input) stay file-backed.
Any other outcome (a miss, a difference, a disorder, a read or parse
error) falls back to the full merge, which alone reports differences and
errors. Equality decided this way is equality of
two 128-bit fingerprints, not a byte comparison: a collision between two
streams with the same keys could pass. That is accepted under the same
assumption the reference cache already makes when an input digest selects
a stored osmium output, for a local single-user tool with no adversary.
An order scan (`order`) answers from a stored summary under any policy.
The sort check also stores whether its input is eligible for the direct
comparison. Cat stores the counts, order and digest of each kind view
under the base decoding's key. A warm comparison can use a view's digest
and the output's stored summary under one tool binding. A mismatch or miss
materializes the views for the usual strict merge.
Repack's and degrade's sequence walk against their verifier-written
expected file (`compare_sequence_with_opl`) is decided without decoding
the output when the input decoding the file was projected from carries a
summary key, that key is observed again with the output's in one tool
binding, and the output's stored summary has the counts and XXH3-128 the
verifier computed for the expected file as it wrote it: byte-identical
streams pair every record equal in any order, so the listing is written
empty. If the stored summary misses or differs for a whole-stream equality
case, the verifier scans osmium's fresh OPL decoding for its order, counts
and XXH3-128. It uses a retained decoding if available. For a nonempty
expected sequence, a new single-use output decodes with `osmium cat -o -`
under the same OPL policy. The empty case uses the file-backed artifact
check so a silent exit is distinguishable from a valid empty OPL.
A match after settlement gives the same empty listing and counts as the
merge. Where the verifier planned a persistent summary key, its binding
must still hold before the streamed summary is used or published.
`--fresh-reference` bypasses persistent summaries as on the file-backed
path. Check detail identifies the streamed summary decision. On a
mismatch, a read or parse error, or an ordinary decode refusal, the
file-backed path decodes again and owns the verdict, diagnostics, listing
and kept OPL evidence. Where the
output differs from the expected sequence by design, the stored summary is held
instead to a predicted stream the verifier derives by walking the expected
file once (whose own bytes are re-digested and held to the file's recorded
counts and digest in the same walk): for `--unsort-intra` each firing
kind's first two records swapped, for `--unsort` its records `cap` and
`cap + 1` swapped, and for a drop the expected sequence less every record
whose identity the output's blobs, read by the verifier's own frame
decoder, do not hold next. The indexdata check resumes that decoder and
uses the observations already made by the candidate. The walk writes, to
a staged file renamed into place only after a match, the listing the merge
would write for that
stream (`-` for a removed record; `-a` then `+a` for a swapped `a < q`),
and its counts. The frame decoder only picks a drop's candidate; the
verdict is still the equality with osmium's stored summary, so a wrong
candidate can only fall back to the merge. Check detail reports when the
predicted stream differs from the stored output summary and the verifier
falls back to decoding. Cold or changed drop and unsort outputs can feed
osmium's stdout into the same sequence merge used for files, with the
expected file on the first side. The merge produces the same counts
and listing for the removal, swap and layout judges. Empty, unreadable
or malformed output and ordinary decode refusals go through the file-backed
path for its artifact check and diagnostics. If a drop or swap judge
fails, the verifier keeps the raw output OPL, acquiring it through a
settled file-backed decode when necessary. Both the equality scan and the
merge can publish the observed output summary under the decoding's sealed
key. Degrade's comparison of the two drop seeds is decided from their
removal listings when both passed their removals: each output is the expected sequence,
whose identities are unique, less the records its listing names in walk
order, so the outputs are equal exactly when the listings are
byte-equal; otherwise the two outputs are merged. Apply-changes' strict
comparison against its expected stream (`compare_with_projection_each`)
is decided the same way, by the stream's counts and XXH3-128 against the
output's stored summary, which must also be ordered, re-observing the key
of the osmium decoding the stream is projected from: the stream strictly
ascends by construction, so byte equality is the strict merge's pass. The
stream's digest is never stored as a summary. Renumber's paired walk is
decided from a reading of its own, stored beside each output's plain
summary under a key derived from it (the renumber paragraph below).
The other sequence walks, the derive model and field-policies, whose
subject is the merge itself, always merge.

Persistent summaries are neither read nor written under
`--fresh-reference`, which also bypasses reference-run hits. The
whole-stream equality scan still runs on the fresh decoding. The fixture
tests choose per fixture: those whose fake osmium answers every decode from the operand's bytes
(apply, change, dedupe, extract, geocode, getid, getparents, inspect-tags, read, refs) run with the cache and
summaries live. The summary fixture uses separate verifier runs with one
cache and an oracle that reads the operand's bytes. It asserts sort's
two-hit and one-hit decisions and mismatch fallback, renumber's canonical
decisions from one or two hits and its mismatch fallback, repack's
streamed equality decisions, and the warm repack and degrade predictions.
It also checks cold removal and swap listings, the raw OPL kept when an
unsort judge fails, and the merge diagnostic when the stored output
summary disagrees with the predicted sequence.
The separate encoding fixture runs fresh because its fake decodes by file
name and a fault side file. It checks the listing and kept raw OPL on a
stream mismatch, the file-backed diagnostics for empty and truncated
streams, and the rejection of a streamed merge when osmium's exit reports
allocation failure. The diff fixture runs fresh because its cached reference
runs (derive-changes round trip, renumber) would replay one case's output
into another. A summary
hit alone does not skip a merge: a difference still falls through to it.
Retention keeps the most recently used `SUMMARY_RETAIN`
summaries (`crates/verify/src/tunables.rs`) after a normally concluded run;
a zero budget, and `clean-references`, keep none.

Real-data runs on the eligible regions above exercise each check's
comparisons on those inputs. A fixture test that drives a check's run
with fake tools is owed only where the check has failed silently before,
or where its judging is subtle enough to hide a wrong verdict on real
data. Some checks deliberately have no such fixture; their `run` says so.
Where no configured dataset reaches what a check must judge, the check
writes its own input as OPL in the run and converts it with real osmium and
pbfhogg (check-ids' fixed fixtures; `geocode-seam`, which judges the
antimeridian and latitudes past 85 degrees; `hidden-changes`; the fixtures
of `inspect`, `digest` and `time-filter`), and those runs prove it.

`brokkr run verify clean-references` removes completed entries and
old staging/trash without needing a pbfhogg executable, dataset or reference
tool. It uses the same config and scratch selection as verification; a host
without a table of its own gets the default scratch, as brokkr resolves it,
and the run names the scratch it prunes.

## Results

Each check prints one line on stdout: `NAME: PASS (time; steps)`, optionally
with the claim a PASS establishes, or `FAIL`, `ENVIRONMENT`, `INTERRUPTED`.
The steps are wall times summed per label, slowest first: each pbfhogg and
reference launch (a reference's time includes the cache's handling of its
artifacts, and a cached reference is listed with its own time; a launch
group's wall is counted once per label, with every launch in its run
count, so concurrent decodes and pbfhogg runs show their wall, not their
sum; in diff, the strips share the indexed diffs' group, so `pbfhogg
degrade` shows that group's wall; in diff --format osc the strips are a
group of their own and, when both succeed, the indexed and unindexed
derives share the next), and the verifier's own reading of the OPL decodings: `opl merge`
for file-backed comparison walks (including the check's per-record work
and the listing writes it does inside the walk), `opl derive shared walk`
for the exact four-file roundtrip equality attempt, `opl order scan` for a
standalone order check, `opl derive model` for the derive-changes model,
and `opl expected projection` for apply-changes' validating pass over
osmium's decoding. A stdout fold,
including a merge with a streamed operand and a strict comparison's
streamed one-hit summary, is timed with its launch under
`osmium cat streamed`.

`osc listing` includes the strict XML scan, its positional join with the OPL,
and writing the change listing. Merge-changes also reports `osc concatenate`
for joining the input listings, `osc merge model` for the per-case model,
`osc listing compare` for the production listing comparisons, `osc byte
parity` for comparing the decompressed default outputs, and `osc opl compare`
for comparing osmium's simplify output with the prediction.

Detail is replayed only for a check that did not pass, or streamed with
`--verbose`. A comparison failure recorded during a check is its verdict even
if a later step ends it with an environment error, but not when a later step
ends it with a verifier error: the check prints `ERROR` with the recorded
failures listed, and the run exits 2. A reference tool disagreeing with the
verifier's model of that tool (osmium's merge-changes `-s` in merge-changes,
osmium's apply-changes precedence in apply-changes) is such a verifier
error, not a FAIL: neither side is pbfhogg's, and the disagreement impeaches
the reading of the inputs the pbfhogg judgment is built from. `all` runs every check in
suite order, continues past comparison failures
and environment outcomes, and stops on an interrupt or verifier error. Its
banner counts passed, failed, environment and skipped entries separately.
A verifier error prints `ERROR`, retains the directory and exits 2. Malformed
reports or contradictory comparison accounting are explicit check failures;
configuration, unsupported comparison domains and infrastructure errors are
verifier errors. An unsettled tree also stops with exit 2.

| Exit | Meaning |
|---|---|
| 0 | every check passed |
| 1 | at least one check failed: pbfhogg disagreed or failed a run |
| 75 | no failure, but at least one check could not be completed (ENVIRONMENT) |
| 130 | interrupted |
| 2 | the verifier could not do its own work (configuration, missing tool, unsettled launch) |

A reference tool killed by SIGKILL, which the verifier never sends while it
waits, is ENVIRONMENT, and so is an osmium exit whose stderr carries
osmium's own `std::bad_alloc` line (`Out of memory. Read the MEMORY USAGE
section of the osmium(1) manpage.`): an allocation failure in the reference
whose cause the verifier cannot tell, which says nothing about pbfhogg. A
recorded failure still outranks it. Any other non-accepted reference exit
is judged by who wrote what the run read: every reference input is declared
with its producer, as the frame reader below is told. A run that read no
pbfhogg output (only the dataset input, osmium outputs or verifier-made
files) is a verifier error, whatever osmium printed: libosmium refusing a
dataset with zstd blobs is the comparison's limit, not a pbfhogg verdict.
A run that read a pbfhogg output fails the check, as in brokkr. That is a
presumption, not a proof: osmium names no file in its refusal, and an
exit independent of every input still reads as pbfhogg's. Where a run
reads the dataset beside a pbfhogg output (osmium applying pbfhogg's OSC
to the base in diff --format osc), osmium has already read that dataset
in an earlier run of the same check that read no pbfhogg output, so a
dataset osmium refuses is a verifier error there first. An accepted exit that
leaves a declared output missing is a verifier error whatever the run read,
since nothing inspects the output's contents there.

The verifier's own frame reader (`pbf_frames`) is told who wrote each file
it opens. A file a pbfhogg run wrote that it refuses, or cannot open, fails
the check. Any other file it refuses - the dataset input, a reference
output, an osmium-sorted copy, a fixture the verifier changed - is an
unsupported comparison domain, a verifier error. A file with two producers
is read as each: pbfhogg's before the verifier's change, the verifier's
after.

Deliberate legacy exit difference: brokkr reports runtime configuration refusals and
its catch-all check errors as exit 1. This verifier reserves exit 1 for an
explicit comparison failure and exits 2 when it cannot do its own work.
For example, `all --dataset germany` refuses before checking anything when
several OSCs are configured and none is selected: exit 2 here, exit 1 in
brokkr. Select the same `--osc-seq` on both tools to compare their suite
verdicts. Missing tools, infrastructure errors and unsupported comparison
domains follow the same exit-2 rule; malformed comparison reports remain
FAIL. This distinction prevents a configuration problem from being reported
as a pbfhogg defect. Unlike the legacy catch-all, a verifier error stops the
suite because a later comparison cannot make that run complete.


## Checks

| Check | Compared against | Established by |
|---|---|---|
| `field-policies` | osmium decodings of one-field edits of an osmium-built slice of the input | each policy reads exactly the field classes it claims, with every edit isolated by an independent decoding; `between` by declaration (see How outputs are judged) |
| `sort` | osmium's decoding of an independently proven ordered input, or `osmium sort -s multipass` | element equality, and the output's strict order from its OPL decoding, never the header claim; an input holding an object more than once (a history header, or a repeat the reference sort's order scan finds) is `ERROR` |
| `cat` | per-kind views of one osmium decoding, with an osmium-written PBF for header checks and filtered PBFs for fallback arms | node, way and relation outputs: element equality, strict order and one-way sort-feature comparison |
| `cat --dedupe` (command `cat-dedupe`) | the input itself, osmium OPL decodings | self-merge, merge with an osmium-derived subset, the disjoint union of that subset and its complement in both orders, merges with a window of the input's own blobs in both orders, and on a `LocationsOnWays` input merges with the subset derived without the declaration in both orders: element equality with the input, blob layout and summary counts against the plan predicted from both framings, sort claim and `LocationsOnWays` header rule; Unsorted refusal on claimless input |
| `tags-filter` | `osmium tags-filter -R`; `osmium tags-filter`, `-t` and `-i` | three expressions with omitted references, then default mode on `highway=primary`, `r/type=route_master` (nested relation closure), `--remove-tags w/highway=primary` and `--invert-match highway=primary`, same content/order checks as cat; default arms refuse inputs where osmium's sign folding could differ (below) |
| `getparents` | `osmium getparents` | separate node, way, relation and mixed requests, with and without add-self; selection, content and tags by ID, with absent witnesses named |
| `add-locations-to-ways` | `osmium add-locations-to-ways --keep-member-nodes` | explicit sparse/external engines; element equality with inline coordinates on both routes, sort declaration, own inline-location agreement, and engine parity (element equality and full-record digest) under mode all |
| `add-locations-to-ways --force` (command `add-locations-to-ways-forced`) | `osmium add-locations-to-ways --keep-member-nodes` | on an unindexed copy of the input: refusal without `--force` by both engines, then the forced output's element equality with inline coordinates and its own inline-location agreement; on indexed claimless input also its records in the order the indexed route writes |
| `inspect` | one osmium decoding of the file, and the verifier's reading of its claims | the default report's counts and ID ranges against the claims, or the decoding on an unindexed copy; `--extended`'s counts, ID ranges, box, timestamps, order and metadata coverage; `--nodes`' count and ranges; `--show` of selected objects and of absent ones; on the input and on fixtures |
| `digest` | the equality its forms promise, on files osmium writes | equal under a re-encoding by osmium and without indexdata, osmium's counts, and which hashes one edit at a time moves under each form (`--locations-on-ways`, suite `digest -l`: the real-input arms on a located base) |
| `time-filter` | a verifier-owned model over osmium's decoding, with `osmium time-filter` held to it | element equality of the output with the model, no inline way coordinate left, sort and history features and replication state; on the input, on a history osmium generates from it and the OSC, and on fixtures |
| `hidden-changes` | the change model of `apply-changes` and `osmium tags-filter -R`, on fixed fixtures (no dataset) | creates and modifies with `visible="false"` delete under `apply-changes`, the OSC tags-filter keeps them, and applying the filtered file gives what the model says of the changes the filter had to keep |
| `inspect-tags` | one osmium XML decoding projected to both `tags-count` reports, or `osmium tags-count` when the decoding cannot be used | every kind and `-t way`: count and key rows in order, quoted keys decoded |
| `getid-removeid` (alias `getid`) | `osmium getid`, `removeid`, and `getid -r` with its `-t` tag projection | endpoint selection by kind, invert element equality with and without way IDs (inline coordinates on a `LocationsOnWays` input, in every mode) and count complement, recursive referenced content and tag removal, with absent witnesses named |
| `extract` | `osmium extract`; on input repeating IDs, `osmium extract -H -s complete_ways` and a verifier-owned smart model materialized by `osmium getid -H` | strict order, element content and per-strategy membership on the bbox and every configured polygon; simple relations follow the any-direct-node-or-way rule judged against complete_ways. On input repeating IDs: complete-ways and smart record for record on those regions and a derived probe box that exercises the every-record rule; simple not run |
| `multi-extract` | sequential pbfhogg extracts | each config run reports its strategy's single-pass banner; for each strategy, config output per region has strict order and element equality with its sequential extract of the same strategy (single-pass/sequential parity), or on input repeating IDs the same record sequence, for strips alone and, when configured, strips plus polygons |
| `geocode` | a verifier-owned model of the documented query rules over `osmium tags-filter` and `osmium add-locations-to-ways` OPL (one decoding of address, highway and interpolation objects, one of boundary relations), both read from the osmium-sorted copy when the input does not claim `Sort.Type_then_ID` (osmium locates a way only from nodes stored before it), the input itself otherwise; a present claim is trusted, so a pass does not validate it | `geocode-query` over two `build-geocode-index` builds of the input, at `--admin-tolerance 20` and `0`, on seeded uniform and witness queries aiming at a quota per class within the fine radius, between the radii and beyond both (at least one each is enforced for every class the model holds), plus witnesses near boundary vertices: every judged address, street and interpolation answer is one of the nearest candidates (tied within 0.1 mm) with equal text and address coordinates, distance within 0.1 mm, a street's nearest point within two decimicrodegrees and an interpolation number one the documented range rules give at the nearest point's unrounded projection, within a bound on the floating-point drift between two independent computations of that position (micrometres on an ordinary segment, larger for a query far from a very short one; a section whose total length lies within rounding of the minimum length, so that the two computations may disagree on admitting it, leaves interpolation unjudged at every query it could answer, which is conservative: rounding grows with segments that add almost no length, so it can mask queries the reader answers as modelled), or none beyond the coarse radius, every answer key present; an input with no answering range judges interpolation absence only and says so. Every judged admin level is a containing area of least stored area (the area within a float error bound of the exact outer-ring shoelace, and no larger than any other containing area's bound), or none; a relation the builder withholds (an outer or inner member way absent from the input, without nodes or referring to an absent node, one way in both roles, or topology the builder refuses: a block of the node-id member graph that is neither a bridge nor a simple cycle, a ring revisiting a coordinate outside one run or lying on one line, or two rings of one graph where one has no edge midpoint, of an edge with neither node on the other ring, strictly outside the other) is judged as contributing no area, the rings being assembled by an independent oracle of the builder node-id rules (bridges dropped, lobes split at shared nodes, a way listed twice in one role counted once), and a ref osmium left unlocated is joined against its node record; a level is not judged within 1 mm (tolerance 0) or 21.2 m (tolerance 20) of a boundary of that level, inside the box of a relation the model leaves unmodelled (two rings of one member graph whose eligible edge midpoints disagree on whether one lies outside the other, where the builder decides by the first midpoint strictly inside or outside in coordinate order and refuses a pair whose first midpoints in that order, one more than its cap, all lie on the other ring, unless another definite refusal withholds the relation), anywhere at the level of a relation with a member node whose record carries no location, or inside the box of a hole nearer than a decimicrodegree to an outer it may belong to (the relation is otherwise modelled, since that ownership decides answers only inside the hole); witness anchors are drawn class first, uniformly over the classes the model holds, then within the class; at least one containing answer per build is enforced. After the class and admin witnesses come witnesses near sites where two areas of one level may overlap (proper edge crossings, vertices strictly inside the other ring, points of the intersection of their boxes inside both, over every whole-turn alignment), each kept only where the model finds two containing areas of a level with one certified larger; the run reports the pairs and sites searched and the judged answers with a competitor certified larger, and does not claim that no overlap is missed. Longitude is periodic throughout, as the documented rules read it: distances and bands take the shorter way round over every image of the query a turn apart, a segment of exactly half a turn is both half-world paths, a snap is folded with the antimeridian spelled +180, interpolation nodes meet addresses with +180 and -180 as one meridian, a building is placed by the shorter-arc mean, and a ring is judged in its containment frame (unwrapped when an edge spans more than half a turn, a query tried a turn either way); a relation with a ring winding round a pole, spanning a full turn unwrapped or with an edge of exactly half a turn is withheld, and a disjointness verdict that depends on which spelling of the antimeridian a midpoint takes (the builder sorts by the +180 spelling and tests both spellings against a ring that does not wrap) leaves its rings' boxes unjudged. No latitude or longitude is outside the domain. After the overlap witnesses and before any named query come seam witnesses, from their own seeded stream (an input with nothing near the antimeridian draws none, and its query set is unchanged): from address points, street segment endpoints and interpolation nodes within the coarse radius of the meridian along their parallel (one on the meridian proposes both sides), a query at the anchor's latitude on the far side, no farther beyond the meridian than the radius left over and never past a quarter turn, kept only where the model reaches every candidate it permits in some class across the antimeridian; OSM data is split at the meridian by convention, so the earlier stages rarely land such a query. The run reports how many passing judgments the model reached across the antimeridian for every candidate it permitted (decided from the model before any answer is read): addresses at a wrapped longitude delta (raw spellings more than half a turn apart, so -180 against +180 counts), streets and interpolation on a crossing segment or a query image a turn away, admin containing answers where every area an answer could pass as holds the query only at an image a turn away, and empty levels whose excluding holes all did so, per admin build. The counts observe what the model used, not that a seam-blind tool would have answered otherwise; interpolation numbering through an earlier crossing segment or an anchor joined across the two spellings, and building placement, are not counted. The reported counts carry no floor. Separately, on a dataset admitted for its antimeridian data (fiji, `SEAM_DATASETS` in `crates/verify/src/main.rs`; never an `--input` fixture) and on `geocode-seam`'s fixture, the model's expectations must certify at least one judgment across the antimeridian, in any class or either admin build and from any stage of the draw, before pbfhogg is queried; a query set with none is a coverage error saying the search found none, which does not establish that none exists, and a wrong answer on a certified query is an ordinary failure. Queries within 0.1 mm of the coarse radius are not judged; an object repeated in a decoding (adjacent repeats only; this does not certify the input's uniqueness) or a modelled way with an unlocated node is a verifier error; a tag value or member role holding a NUL is outside the comparison (libosmium cuts it), and so is a way whose refs end in an empty packed field (libosmium keeps only the last segment) |
| `geocode-seam` | the `geocode` model, over a fixed OPL fixture the check writes, converted by `osmium cat` and rewritten by `pbfhogg cat` (no dataset; `--direct-io` only) | everything `geocode` establishes, on data straddling the antimeridian and past 85 degrees of latitude, plus named queries whose model expectation is held to what the fixture is drawn to show before they are judged: an address stored at -180 answering a query at +180, an interpolation range resolved through both spellings and one numbered across it, a snap on the antimeridian spelled +180 (every judged snap longitude must lie in (-180, 180]), a street answering across it, a street past 85 degrees answering, a hole across it removing a country that contains its far side, both spellings at a ring touching it left on that ring's band, and an overlap across it with a certified smaller winner at both tolerances; and half-turn path cases, on streets spanning exactly half a turn from a node at longitude 0, queried on that meridian where the two half-world paths tie exactly in the reader by mirror symmetry, the far end spelled +180, spelled -180 and listed first, each answer required to take the path east of the lesser endpoint, plus a control just west of the meridian where the strictly nearer west path is required (the general `geocode` judgement accepts either path within 0.1 mm and cannot tell an exact tie from a near one, so the path is judged only here, as its own verdict); a named case the model does not expect as drawn is a verifier error |
| `check-refs` | `osmium check-refs -r`, including its ways-only count | missing counts per class in ways-only and relation modes, each pbfhogg exit and the osmium relation-mode exit held to its complete report |
| `check-ids` | `osmium fileinfo -e` and independent framing reader | plain/full verdict, exit, counts and indexed status on input, derived disorder and five fixed fixtures |
| `repack` | osmium OPL decodings, walked in file order | element sequence including metadata and way coordinates, header features, true indexdata, caps and documented blob layout |
| `degrade` | osmium OPL decodings, walked in file order | retained elements, removals and swaps, header features, true indexdata, caps, layout predictions and swap positions; way coordinates stripped on an input whose ways carry them, declared or not (`--locations-on-ways`, suite `degrade -l`) |
| `apply-changes` | verifier-owned change model over the OSC scan, `osmium cat` of the OSC and `osmium getid -H` base records; `osmium apply-changes` | predicted version-regression refusals; every identity the OSC touches holds its last change in file order or nothing after a final delete; untouched identities equal to osmium; osmium held to its own precedence model (a departure is a verifier error, as in merge-changes, and outranks pbfhogg's differences, which it counts); strict output order; optional inline-location consistency |
| `merge-changes` | independent positional model and `osmium merge-changes -s` | concatenation, positional simplify, first version regression refusal, delete bodies and serial parity |
| `tags-filter --input-kind osc` | `osmium tags-filter -R` on input OPL | selected creates/modifies, every deletion, input order, action/metadata/body records and serial parity |
| `diff` | osmium OPL decodings of both inputs, merged | every text record and detail, four summaries/exits, indexed/unindexed and plain/verbose parity, each run's sequential-fallback note as its inputs predict |
| `diff --format osc` | osmium derive-changes and apply-changes | content-only element equality of roundtrips, pbfhogg's OSC applied by both tools, indexed/unindexed decompressed OSC parity, each derive's sequential-fallback note as its inputs predict |
| `renumber` | osmium renumber | every object paired at its renumbered ID; every difference is an orphan reference named outside the live range on both sides, one to one |

Apply-changes accepts `--osc-seq` or a fixture `--osc`, and
`--locations-on-ways`. A configured OSC is required. A base without the
optional sort feature is held to exit 2 with the exact Unsorted advice and
no published output; references do not run. In locations mode that base
must still declare LocationsOnWays, so the refusal has only one cause.
On sorted input the check first builds its own model of the change set.
The verifier's OSC scanner gives each occurrence's action and version
claim (present or absent), osmium's OPL decoding of the same OSC gives its
record, joined occurrence by occurrence with keys and count checked, and
`osmium getid -H -I` gives the base records of the touched identities (kind
and signed ID; history mode keeps both signs of a magnitude). The model
predicts pbfhogg's version gates: an explicit claim below an earlier claim
for the object, or a highest explicit claim (deletes included) below the
base element's version of 1 or more, is a refusal, and pbfhogg is then held
to exit 2 with the `--allow-version-regression` advice and no published
output, with no reference run. Otherwise pbfhogg must succeed, and its
output must be strictly ordered and equal, under the no-inline-coordinates
OPL projection, to an expected stream: for each touched identity its last
OSC occurrence in file order, or nothing when that is a delete; for every
other identity osmium's output, which copies the base. The stream is
never written: one pass over osmium's decoding holds its untouched records
to strict order, collects its touched records and digests the stream
(`opl expected projection` in the steps), and the comparison is decided
from the output's stored summary or else merged against a second pass over
the same decoding, pinned throughout. A failed comparison leaves the listing
(both sides of every difference) and, on a decode or merge error, the
decodings it held; the expected stream is rebuilt from osmium's decoding
and the model, not kept as a file. osmium resolves a
touched identity by its own rules (highest version, then later valid
timestamp, then later occurrence; the base wins only by strictly beating
that candidate; written only if visible), so it is held to that model
instead: no record where it predicts none, exactly one equal record where
it predicts one. Where the two models disagree (an equal version with a
later base timestamp, a claimless change against a versioned base) the
count is printed as information. In locations mode osmium's answer for a
touched identity whose base record does not strictly lose depends on its
merge cursor, so it is not judged there. A create or modify with
`visible="false"` is a delete whose version still claims, as in pbfhogg; a
dataset's diff need not hold one, so `hidden-changes` judges them. The check refuses
to judge, as an unsupported domain, a create or modify with a `visible` other
than `true` or `false` (libosmium refuses the file), an explicit version outside
`0..=i32::MAX`, a base holding a
touched identity twice, and an object whose occurrences at one version mix
an invalid timestamp with two distinct valid ones (osmium's sort then has
no defined result). The comparison is osmium's decoding on both sides: a
coordinate both tools accept but round differently fails it. Both round a
plain decimal exactly; only an exponent spelling can differ (DEVIATIONS.md),
and replication diffs carry none.
In locations mode pbfhogg's output must pass `check --locations`;
osmium's location report is informational, with its stale count shown even
on PASS. The element comparison does not read inline coordinates in that
mode, since osmium's are known stale.
The suite runs the locations arm separately on the selected generation's
`altw-keep-untagged` base, when both it and an OSC are configured, and
skips it for a fixture PBF. Configured invalid files fail resolution.

Cat --dedupe has no reference tool: osmium merge keeps the later timestamp
among copies of one type, ID and version where pbfhogg keeps the earliest
input's, and refuses repeats inside one input (DEVIATIONS.md). The check
works where the survivor cannot matter: every merged operand is the input
or an osmium `tags-filter -R` selection of it (`nwr/amenity`, and its
`--invert-match` complement), so equal keys decode to equal records and the
answer is the input. On input claiming the sort order, which must also be
strictly ordered as osmium decodes it (else a verifier error), each of
`dedupe(A, A)`, `dedupe(A, S)`, `dedupe(S, C)` and `dedupe(C, S)` must equal
the input under `Policy::between`, claim the sort order, and keep or drop
`LocationsOnWays` as documented. A window operand W, `osmium getid` of
every second ID of the tail half of one interior node blob of A and the
head half of the next, and of one interior way and relation blob, adds
`dedupe(A, W)` and `dedupe(W, A)`. On an input declaring
`LocationsOnWays`, U, the selection derived without the declaration (held
to lack it, else a verifier error), adds `dedupe(A, U)` and `dedupe(U, A)`.
The derived operands carry no indexdata,
so their runs pass `--force`; each must be strictly ordered and hold an
object, else a verifier error.

Every merge is also held to the blob layout the documented plan
(docs/cli/commands.md, cat `--dedupe`) predicts from both inputs' framing as
`pbf_frames` decodes it (`checks/dedupe_plan.rs`): each passthrough blob's
payload bytes in place, each run's re-encoded blobs wholly within its ID
span and ascending, nothing after the last segment; the summary's blob
counts equal the prediction (pbfhogg's own account, beside the layout); and
`LocationsOnWays` is kept when both operands declare it, a way blob in a
run included, and dropped with the loss warning when only one does. The
prediction's domain is every blob nonempty, single-kind, one element field
per group, strictly ascending non-negative IDs, and indexdata, where
present, equal to the decode; else a verifier error. The window must yield
one run flanked by same-kind passthroughs per windowed kind, the node run
joining two A blobs, else a verifier error. Byte equality witnesses the
preserved payload, not that nothing decoded it. The survivor rule among
differing copies is not established; only `crates/cli/tests/cli_cat.rs`
fixtures cover it. Claimless input is held to the Unsorted refusal of `dedupe(A, A)`,
with `--force` on unindexed input.

No other tool runs beside osmium. osmosis, which deletes regardless of
version, is not run: deletion is enforced from the input OSC's final
deletes above, and its output only ever fed a printed element-count line,
which proves no element identity. Nothing is downloaded or provisioned.
osmconvert is not a reference: its PBF reader refuses BlobHeaders that carry
indexdata, so it cannot read the indexed input the check runs on (some of
those refusals exit 0 with an empty output).

Cat, tags-filter and getparents use the input's optional sort feature to
route comparisons. Without it, osmium reads a sorted copy, pbfhogg outputs
must carry no sort claim and are compared through sorted copies whose
strict order excludes repeated IDs. With it, outputs must be strictly
ordered and a reference sort claim requires pbfhogg's claim. Getparents
refuses negative IDs and negative references osmium could fold.

For each getparents request, osmium runs add-self on the reference input
and then runs the same plain request on that result. Plain parents form
a subset of the add-self result because each object qualifies by its own
refs or members. The way add-self result supplies the first way ref for
the node request. Each plain and add-self pbfhogg output is produced from
the original input and held to its own reference, order, and header
checks. [Getparents measurements](performance/verifier.md#getparents-parent-subsets-bygg-2026-11-29-15de0883).

The sort check's strict input scan proves every kind and ID key is unique
and already in osmium order, so no version or timestamp tiebreaker can
move a record. The old reference's PBF reader has already reduced
metadata and coordinates to libosmium's in-memory types. Its writer and
the OPL writer use the same NUL-terminated strings. The PBF writer uses
the same fixed-point units for node and requested way coordinates,
including undefined coordinates. When the input does not declare
`LocationsOnWays`, both comparisons already omit inline coordinates.
Plain PBF output does omit visibility, so an invisible record requires the
real roundtrip. A possible overflow in the delta between adjacent nodes
also keeps the PBF path. These same conditions apply to cat's per-kind
views.

For cat, a single-input `osmium cat` copies its input header before
reading objects. `-t` only changes the reader's kind mask. The header
checks use a PBF written with `-t changeset` and the same location options
as the filtered references. Libosmium's PBF reader emits no changeset
objects. One scan of the reference input's OPL produces a stable view per
kind and judges its order without needing way nodes. When the output omits the way
coordinate declaration, the comparison uses the way view whose `N`
references contain just IDs. An ineligible or disordered view goes through
the filtered osmium PBF path, which retains its roundtrip and order
diagnostics.

Tags-filter's default-mode arms (no `-R`) are compared only where osmium's
selection by absolute value cannot differ from pbfhogg's by signed ID:
before pbfhogg runs, each arm's osmium output is read, and an object with a
negative ID or a negative way ref or relation member in it is a verifier
error (the fold only adds records, and every fold leaves one of these in
what osmium wrote). The `-R` arms run first and on any input. A
`HistoricalInformation` header is refused before the first default arm,
and a pbfhogg refusal of repeated IDs whose records disagree is a verifier
error when osmium fileinfo finds an ID repeated in the full reference input,
a FAIL otherwise. On unindexed input the arms pbfhogg would refuse get
`--force`; `--invert-match` and the `-R` arms naming every element type
never read indexdata and take no `--force`.
Each expression runs its own literal osmium command and gets a separate
output comparison. The way-only `-R` case reads the earlier untyped `-R`
output, which contains every matching way. The way-only `-t` case reads the
earlier untyped default output, which contains every matching way and its
node dependencies with their tags intact. Osmium computes the way closure
and prunes dependency tags in the `-t` case. Every pbfhogg run reads the
original input.

Check-refs reads pbfhogg's original input and osmium's sorted copy when
needed. Both pbfhogg reports are judged against osmium's `-r` report. The
ways-only count is its node-in-way count, which both osmium modes accumulate
in the same way handler. A failed relation reference leaves the ways-only
comparison to its own osmium run. The verifier accepts osmium exit 1 only with the
complete final summary and requires empty stdout. It does not accept
`--direct-io`. Osmium counts
missing node refs in ways and relation-to-relation members per referencing
occurrence and node and way members once per ID, so each class compares
osmium's count with pbfhogg's count of the same quantity: the parenthesized
occurrence count where pbfhogg prints one, else its bare count. pbfhogg's
unique counts must sum to its FAILED total.

Inspect-tags runs `pbfhogg inspect tags` on the input over every kind and
over ways alone. One pass over `osmium cat -f osm,add_metadata=false` counts
every key occurrence for both scopes. XML attribute escapes are decoded to
the original key bytes, including tabs and newlines. Counts wrap at 32 bits
as in `osmium tags-count`, and rows sort by descending count then ascending
key bytes. A stored projection can serve both scopes on later runs. If the
decoding cannot be used, the verifier reads the original `osmium tags-count`
reports, with doubled quotes decoded. The pbfhogg reports are parsed whole
into rows of decimal count, tab, one JSON-quoted key and newline. Each row
list must equal its reference in order, which DEVIATIONS.md promises. A
pbfhogg key holding a NUL makes the check an error, since libosmium cannot
count such a key faithfully.

Add-locations-to-ways accepts `--mode sparse|external|all` (default all).
On input without indexdata nothing runs, and the PASS line says so: both
engines refuse it for that, whether or not it has the sort feature, and
`add-locations-to-ways-forced` judges it.
On input without the optional sort feature, external must refuse with exit
2, one Unsorted advice naming the input, and no published output. External
alone runs no osmium comparison there. Sparse follows the unsorted content
comparison route; all names both routes and omits engine parity there.
Every selected engine runs before output checks, and a failed engine is
recorded while the other still runs. osmium's output and each engine's
must declare `LocationsOnWays`, so each engine's output is held to it by element
equality with every inline way coordinate at 1e-7 degrees, a dropped node's
included: on sorted input the output itself, on unsorted input its
osmium-sorted copy, which keeps the coordinates. Agreement
(`check --locations --agreement`) checks kept node records and repeated
references. Parity holds the engines to each other by element equality and
by `digest --form full`, which also covers what osmium's records do not
represent, ignoring the header digest. `--inject-prepass` is refused before any check launches: enriched output is
osmium-incompatible.

Add-locations-to-ways-forced runs the route that decodes every blob, which
neither engine takes on indexed input. Its input is an unindexed copy from
`degrade --strip-indexdata`, shown by the verifier's frame reader to have no
indexdata and the input's own payload bytes, or the input itself where it has
none. Without `--force` both engines must refuse it with exit 2, naming the
missing indexdata, and publish nothing. With it, sparse's output is held to
osmium's as an engine's is above. No digest is compared, since this route
encodes anew what the indexed one can copy.

Inspect takes its facts from osmium's decoding with metadata.
The default report prints what the indexdata claims, so on indexed input it is
held to the claims as the verifier reads them, by the rule
docs/cli/commands.md states for `--id-ranges`; on an unindexed copy, where it
decodes, and for `--extended` everywhere, it is held to the facts. `--nodes`
and `--show` believe the claims, so they are compared only where the verifier
finds these true; elsewhere the PASS line names the gap. `--show` is asked for
the first and last object of each kind in the file, the first tagged way, the
first relation with members and an ID of each kind that the file does not have.
An object with several versions is judged by its first, which is what `--show`
prints. A sampled
object with refs or members is asked for with `--distrust-metadata` too. Two fixtures osmium writes add disorder, negative IDs,
text that needs every kind of quoting, coordinates at the ends of the axes, and
history with deleted nodes. Not compared: a metadata field that is absent
against one that is zero, which osmium prints alike; block sizes, anomalies
and the bit widths of `--nodes`, which have no other tool; the box and ranges
of a file with a node osmium gives no location. `--show` prints a coordinate
exactly and osmium cuts it at 1e-7 degrees, so it is compared once cut the same
way, and what is finer is not compared. osmium keeps a coordinate in 32 bits, so
a sample that `--show` prints outside them is a verifier error, not a verdict,
unless the record differs elsewhere.

Digest has no other tool that computes its hashes, so the check holds the
equality they stand for. On input the command must accept (the sort feature
claimed and true, one kind to a block, true indexdata, each established by the
verifier first; anything else is a named gap) osmium's re-encoding with plain
nodes, no metadata and no compression must digest alike under `content`, and
under `content-locations` where the input declares `LocationsOnWays`; elsewhere
that form must refuse with exit 2. The PASS line says where the re-encoding has
the input's own payload bytes and so shows nothing, and where osmium decodes a
way ref without a location: it writes one, which `content-locations` rightly
tells from none, so that form is not compared. Text holding a NUL and
coordinates finer than 1e-7 degrees are cut by osmium, and of a packed field
that occurs twice it keeps the last occurrence, even an empty one after the
refs. That the input has none of these is a precondition: a mismatch on one that does is no defect. The counts
are osmium's under every form. An unindexed copy with the same payload
bytes must digest alike under every form, the header aside, which the first
line of `full` covers. On a fixture, one edit at a time (version,
timestamp, changeset, uid and user, a tag, tag order, IDs, positions, refs, members, roles, an inline coordinate, the
header's writing program) must move exactly the kinds each form says it covers,
and the first line with them. `pbfhogg diff` must find a difference between the
fixture and an edit of its objects exactly
where the content forms move, since they promise its equality; it is held to
the edit table too and is no expectation. The table is written from the forms'
definitions at `content` 1, `content-locations` 4 and `full` 5, and another
version number fails. OPL cannot spell a coordinate below 1e-7 degrees or a
metadata field that is absent rather than zero, so neither is an edit, nor is
visibility; the command line tests hold those.

Time-filter's model takes, per object, the last record at or before the
cutoff, and nothing where that record is deleted. osmium's rule compares each
record with the next one's timestamp instead and picks the same records while
an object's timestamps do not descend, so there an osmium departure is a
verifier error; where they do descend (DEVIATIONS.md, "time-filter") osmium is
not run. Every way must come back without a coordinate, judged on a decoding
that asks for them whatever the output declares, and the output must declare
the sort feature, no `HistoricalInformation`, and the replication state
docs/cli/commands.md states. The selected input is filtered midway through its
timestamps. A snapshot input with an OSC also gives a history, by `osmium
apply-changes --with-history`, filtered midway through the OSC's. None is
generated from a snapshot that is itself not filtered, which osmium's merge
could misread, or from an OSC with a change that has no timestamp, which can
leave osmium's sort of the changes without a defined order. A pass says
how many of its objects have several versions, and claims nothing of real
history files. The fixtures hold deletion at the cutoff and re-creation, records
of one second, an object newer than the cutoff, a located way whose node moves
later, versions of one node across a blob boundary, descending timestamps, and
a replication state before, at and after the cutoff, or with only a sequence
number; each must leave as many records as it was drawn to. Input without the
sort feature is held to the Unsorted refusal. An input that lacks a timestamp,
is out of object order, repeats an object without declaring history or has
versions that do not ascend is named as not filtered. Timestamps outside
`1..u32::MAX` seconds are cut by libosmium before any record is seen: that they
are inside is a precondition which no pass establishes, here and in `inspect`.

Getid-removeid requires a non-history snapshot with true indexdata claims
and unique records by kind and ID. An input claiming a negative ID is
refused before any run, since osmium removeid and getid -r match an ID by
its absolute value. Include/invert requests take the lowest and highest
claimed IDs per kind. Each selected count must match its request, and
selected plus inverted counts must match the input. The inverted counts
come from its element comparison with osmium removeid of the same IDs,
using the sorted copy's counts on the unsorted route. A second invert request
takes only the node and relation endpoints, so its output must keep a
`LocationsOnWays` declaration; its PASS names it absent when the input
claims ways but no node or relation. The referenced request separately
chooses a relation, highest way and node. Both pbfhogg modes are judged
against one osmium `getid -r` closure. The `-t` expectation clears tags of
indirectly reached objects in that closure's decoding and keeps every other
field. Both modes have the same missing-object count and header claims.
Its PASS names missing recursion, member and tag witnesses. Negative references that osmium could
fold are refused. Without the optional sort feature, comparisons use the
same sorted-copy route as cat.

Extract accepts `--bbox` (otherwise the dataset's bbox), and runs simple,
complete_ways and smart on that box and every dataset polygon in name order.
At least one region is required. pbfhogg gets the bbox as typed; osmium
gets each edge restated as a plain decimal (exponent applied exactly to
the digits, no `+` or whitespace, leading integer zeros dropped, the
fraction truncated after eight digits), which libosmium's coordinate
parser reads to the column pbfhogg reads from the typed text: libosmium
would otherwise truncate an exponent spelling's mantissa before scaling
and refuse `+` and whitespace. An edge with more than ten integer digits
is refused before any run as a verifier error, and so is a box pbfhogg
extract refuses by contract: an edge outside WGS84 (longitude -180..180,
latitude -90..90, inclusive) or a minimum not strictly below its maximum,
judged on each edge's floating-point value as pbfhogg judges it. osmium
reorders a swapped pair, accepts an equal one and drops an out-of-range
corner, so such a box names no region both tools select. `all` applies
both refusals, and the multi-extract strip refusal below, before its first
check launches a tool. Smart uses osmium's
`-S types=multipolygon,boundary`. Complete and smart require identical
membership; simple requires identical nodes and ways, and relations holding
any direct node or way member in those sets. Relations present only in
pbfhogg simple must have their first node or way member outside the sets,
which explains osmium simple's omission. Shared element content must agree.
Once the simple node and way sets agree, one ordered walk compares
pbfhogg simple with osmium complete_ways and collects the node and way IDs
from osmium simple. It reads each complete_ways relation's members during
that walk and judges them against those IDs. The count of relation records
must agree with the earlier complete_ways OPL comparison. The present-member
listing contains the deletion lines for requested node and way members
present in osmium simple, rendered without inline way coordinates as in
the former removeid comparison. The verifier writes it directly from the
osmium simple decoding under the no-locations policy.
A polygon with multiple features, an open ring or an edge spanning more
than 180 degrees is refused before launching either tool, since their
interpretations differ. osmium extract matches IDs, way refs and members
by absolute value in every strategy, so an input osmium reads with a
negative ID is refused before any run, and an osmium output holding a
negative way ref or relation member is refused before that strategy's
verdicts; both are verifier errors. osmium complete_ways and smart record
a matched way's outside refs signed into an unsigned set, so a negative
one makes the run die "Out of memory". complete_ways never gets there: it
matches ways as simple does, and simple, which runs first, writes such a
way with its refs and is refused. A smart run can still die so on a way it
adds through a multipolygon or boundary relation; that is osmium's
allocation-failure exit, ENVIRONMENT. On input without the optional
sort feature, osmium extracts a sorted copy; pbfhogg output must have no sort claim and
is compared through a strictly ordered sorted copy. PASS names the regions
and membership differences, including the simple relation deviation.

Before any run the check reads the input once with `osmium fileinfo -e`,
whatever its header claims (`extract_history::probe`, shared with
multi-extract). A header claiming the sort feature over content osmium reads
out of order is a verifier error: pbfhogg branches on the claim, and
osmium's extract stops at its own order check. This is an exception to the
input-order rule that such a header takes the ordinary path. osmium judges
repeats only on an ordered file, so on input it reads out of order that
declares no history, one osmium-sorted copy is made and read instead (an
input repeat is adjacent there); the standard route then extracts from that
same copy.

Input that repeats an ID - a header requiring `HistoricalInformation`, or an
input osmium fileinfo reads an ID repeated in (in the input itself, or in
its sorted copy as above), whatever its sort claim - takes the history route
instead, since osmium's non-history strategies refuse it. The input itself
must be ordered as osmium fileinfo reads it (osmium's history complete_ways
unions a way's records only over a run of adjacent records, and a sorted
copy is no stand-in: osmium's sort orders one ID's records by version and
timestamp, not as pbfhogg writes them), else the check is a verifier error,
as is a negative ID, way ref or relation member in it. Simple is not run: osmium has no history simple. Complete-ways
is compared with `osmium extract -H -s complete_ways` record for record
(metadata included, an unordered sequence comparison, so versions,
visibility and their order count). Smart, which osmium refuses on history, is
compared record for record with a verifier-owned model of smart's
documented membership (a way ID matches if any record references a node in
the region, every record's refs are selected, relations match on any
record's node or matched-way member and pull in their parents, and a
directly matched record whose first `type` tag is multipolygon or boundary
pulls in its node and way members, every record of each such way
contributing its refs), materialized by `osmium getid -H` over the input.
The model reads osmium's decoding of the input's ways and relations, and
its region test is osmium's own: the node IDs `osmium extract -H -s
complete_ways` writes from a nodes-only copy of the input. Its complete-ways
selection must equal osmium's output (the same ways and relations, and the
same nodes but for selected IDs the input lacks) before smart is judged; a
disagreement is a verifier error. Each pbfhogg output must keep the input's
`HistoricalInformation`. Besides the dataset's regions, the check derives a
probe box one decimicrodegree either side of a node that one record of a
repeated way references and another does not, trying the first 32 such ways
in file order and keeping the first whose box makes the every-record rule
select, for smart as well as complete-ways, a node the per-record rule did
not (else the first that does so for complete-ways). PASS states, per
region, how many such nodes osmium wrote, and says when no region and no
probe exercised the rule.

Multi-extract accepts `--regions` (default five) for adjacent longitude
strips across the bbox. Use `--regions 0` for a config of dataset polygons
alone. Each check uses `--force` for complete-ways and smart when its
selected input is unindexed, including when selecting `--variant raw`.
Multi-extract passes it to both config and sequential runs. The bbox and every strip must be a box
pbfhogg extract takes, as for extract; a strip that rounding closes is
refused as a verifier error before any run. It runs every strategy
(simple, complete-ways, smart): per strategy, one sequential extract per
region with that strategy, then the config runs with it, each region
compared with its own strategy's sequential extract. For complete-ways and
smart the config route is the shared dependency engine and the sequential
reference is the single-region ID-set engine. Its sequential extracts run
buffered; `--direct-io` reaches config runs only. With polygons it also
runs a mixed strip/polygon config per strategy. The run retains sequential
decodings needed across the order scan or the two config comparisons.
A successful final comparison removes a retained sequential decoding
after all registered aliases have had their last use, subject to pins
and failure evidence. The strategy releases any remaining registrations
when it ends. Retained decodings can exceed the idle decoding budget.
Adjacent strips share an inclusive edge, so a node on
it belongs to both. This does not establish osmium membership. A run of
one extract per region would equal the sequential reference by
construction, so each config run's stderr must carry the
`[multi-extract] single-pass: N regions, S strategy` banner, with S the
run's strategy (`simple`, `complete_ways`, `smart`), on sorted and
unsorted input alike; its absence fails. Which single-pass route and
classifier ran is not confirmed. Without the optional sort feature neither
output may claim sorted, each multi output must hold the same bytes as its
sequential extract (the only check of its file order), and comparisons
also use sorted copies with strict order checks.

A header claiming the sort feature over content osmium reads out of order
is refused before any run, as by extract; the comparisons above take the
claim as true.

On input that repeats IDs, chosen as extract's history route chooses it
(a declared `HistoricalInformation`, or `osmium fileinfo` reading repeated
IDs in the input or, on input it reads out of order, in its osmium-sorted
copy), every record of a selected ID is written, so no output is held to
strict order and no output's sorted copy is made. Input in any order
without a false sort claim is compared this way: both sides are pbfhogg's
and keep the input's order. Per region
the multi output is compared with its sequential extract as written,
record for record and in sequence, metadata included
(`opl_compare::compare_sequence_paired`); that comparison judges file
order, so bytes are not compared. On sort-claiming input the multi
output's kind then ID must never descend, judged over the records the
sequence walk paired: a pass establishes it, a paired descent fails it,
and a differing sequence with no paired descent leaves it unreported.
Without the sort claim neither output may claim it. On declared history
both outputs must keep declaring `HistoricalInformation`. Config outputs receive private staging;
config and polygon paths are declared reads, and selected polygon files
are watched like PBF inputs.

`check-ids` runs `pbfhogg check --ids` and `check --ids --full`, both
`--json` with the report written to the check's directory. osmium has no ID
check, so the expectation comes from two readings of each file: `osmium
fileinfo -e --no-crc` (`verify_fileinfo`, its human-readable report), whose
objects-ordered and multiple-versions lines say whether the decoded objects strictly ascend by kind
and then ID in canonical order (libosmium's `id_order` is pbfhogg's), and
the verifier's header-only reading of the framing (`pbf_frames::framing`), since on
an indexed file pbfhogg judges type order from the kind every data blob
claims, an empty blob's included. A file passes when osmium reads it in
strict order and, if indexed, its claims never step back a kind. An ordered
report without a yes or no multiple-versions line, an unordered one without
osmium's "unknown" there, and a field missing or repeated after the last
`Data:` line are errors, never read as false. The two
modes share this independent reading, and each mode must exit as its report
says (0 with a pass and no violation, 1 with a
failure and at least one), answer as expected, count each kind as osmium
does (what catches a reader that skips objects), and report `indexed`
exactly when the framing carries indexdata. The violations themselves and
`--full`'s duplicate detail are not compared, and the PASS line says so. The
cases: the input; when osmium reads it in strict order, three copies the
check derives, the input stripped of indexdata (when it has any), `degrade
--unsort --elements-per-blob 8000` (a step down across blobs, indexed) and
`degrade --unsort-intra --strip-indexdata` (one inside a blob, unindexed),
each required to keep the input's counts, its framing, and to be out of
order exactly when its degradation fires on those counts (a kind above the
cap, a kind with two objects), else the check is an error. The stripped case
reuses the input's fileinfo projection only when the header features and
the bytes of every data payload in order match. Its framing is always read
independently. The remaining cases are five fixed
fixtures, written as OPL and converted by `osmium cat`, then rewritten by
`pbfhogg cat` for an indexed form: a way before its nodes and an adjacent
repeated ID in both forms, and an ordered file with an empty blob claiming
nodes appended after its way blob, which osmium reads as ordered and pbfhogg
must fail. Each fixture must show the property it exists for, read from
osmium and the framing. The PASS line names each kind of case, indexed or
not and in order or not, that neither the input nor a copy derived from it
gave (an input osmium reads out of order derives nothing, and neither does
one with no object); the fixtures do not count toward it. An input whose
framing mixes blobs with and without indexdata is refused. Negative IDs are
in the domain: both sides order them canonically. An input whose dense
delta arithmetic overflows a signed 64-bit add (such as a node `-1`
followed by `i64::MAX`, or a derived unsorted copy introducing that step)
is not a portable oracle, since libosmium adds deltas as signed C++
integers; pbfhogg's own tests cover such inputs. Kind claims must be true: a blob whose
decoded kind contradicts its claim stops pbfhogg's check without an answer,
an error here.

`repack` and `degrade` hold pbfhogg's two re-encoders to
osmium's reading of the input and to their documented block layout
(`verify_reencode`, shared). Elements: osmium decodes the input and the
output to OPL with metadata and way coordinates
(`opl,locations_on_ways=true`), and the verifier walks the two record
streams in file order as osmium diff walks its inputs, advancing the side
whose key is lower and pairing equal keys, but comparing whole lines byte
for byte where osmium diff compares a checksum that feeds tags without
lengths (`opl_compare::compare_sequence`). No unmatched or differing
record means the two sequences are identical element by element, whatever
their order, a shifted tag boundary (`a=bc` against `ab=c`) included; only
reference-side records means the output is a subsequence of the reference.
A moved or removed object is listed with its line. The reference side uses
osmium's decoding of the input under the same policy
(`opl_compare::compare_sequence_with_opl`). One scan prepares a stable
partition by kind from that base decoding and projects way-node coordinates
to undefined (`n<id>xy`) where the command must drop them. Grouped
decodings that need no projection are used directly. Checks with the same input and coordinate
policy share the result for the life of the run. Libosmium's PBF writer
chooses its own blocks and can exceed the 32 MiB limit on input pbfhogg re-encodes,
and its plain writer drops `visible` without a history header. Whether the
input's ways carry coordinates is counted from that decoding, never read
from the header: libosmium decodes lat/lon arrays whether or not
`LocationsOnWays` is declared, and so does pbfhogg. Layout:
each output's indexdata must be on every blob and true: kind, count and
exact ID range by the verifier's own decode of every blob
(`pbf_frames::index_truth`, raw or zlib; any other compression is an error),
and bounding box and tag index by `pbfhogg check --index`. The frame decoder
reads payloads through one open file, using a small worker pool and folding
results in file order. Run-local audit reuse follows file identity. Each
distinct audited file supplies its own framing and indexdata checks.
[Cross-file payload reuse measurements](performance/verifier.md#cross-file-frame-payload-reuse-in-cold-degrade-bygg-2026-11-29-60315294).
The predictions reuse the input claims collected by
the verifier's indexdata check and walk each output's blob headers in order.
An indexed input must pass both indexdata checks before its claims can feed
a prediction. Every output must also claim
`Sort.Type_then_ID` and `LocationsOnWays` as its command documents, hold no
blob over the cap or empty, and keep kinds in order. Both arms read the input
with `osmium fileinfo -e` and refuse a header requiring
`HistoricalInformation` (one object per kind and signed ID is the domain).
Negative IDs are in the domain, but degrade's `--drop-ids` and unsort cases,
whose checks read claimed ID ranges as ascending numerically, do not run on
an input holding one, a conservative coverage limit the PASS line names;
`--force` is passed only on an unindexed input, which also gets no layout
prediction from claims (the PASS line says so). A run pbfhogg refuses as too large for the format
(exit 2 with its CLI's `; lower --elements-per-blob` advice, nothing
published) is named in the PASS line as refused, its representability and
correctness not established; an arm all of whose runs refuse is an error.

`repack` runs the default cap (no `--elements-per-blob`, held to the
documented 8000), 3000 (a cap that does not divide 8000-element blobs) and
64000 (one that grows them), each of which must leave the element sequence
identical, metadata included and way coordinates kept on an input declaring
`LocationsOnWays` and dropped on one that does not (repack's header gate
drops undeclared arrays), and claim both header features as the input does;
on an indexed input the layout must be repack's
rule exactly: per kind, a blob of at least the cap flushes the builder and is
written as full blocks of the cap and its remainder alone, a smaller one goes
element by element into the builder, which flushes at the cap. A fourth case
repacks the input stripped of indexdata (`degrade --strip-indexdata`,
required to be unindexed and to hold the input's data payloads byte for byte,
else an error) with `--force` at the default cap, its layout predicted from
the original's claims. The PASS line names a shape no cap met: a shrink
blob's remainder followed by a smaller blob of its kind (the remainder must
not take it), or a blob smaller than the cap coalescing into a nonempty
builder.

`degrade` runs the decode path at the default cap. `--strip-locations`
must leave the sequence identical and, on an indexed input, re-encode each
input blob alone (full blocks, then the remainder). On an input osmium reads
in strict order with at least four objects and no negative element ID, three
more run, else the PASS line says they did not. `--drop-ids N:SEED`, N the smaller of 10000 and a quarter
of the objects, must remove exactly N objects and change nothing else (each a
`-` line alone), its layout predicted from each input blob's survivors (the
removed IDs counted into the blob whose claimed range holds them); it runs
twice with one seed and once with another, held to the same checks. The two
same-seed runs must both write or both be refused as too large. Written,
byte-identical outputs carry the first's verdicts over; otherwise they must
decode to the same OPL sequence, the second is held to the header,
indexdata, cap and kind-order checks on its own, and on an indexed input with
the same sequence also to the layout predicted from the first's removals; the
byte difference is named on the PASS line, never a verdict (byte determinism
is not documented). A refusal of one drop skips only that run's checks; when
the first same-seed run is refused, a written second is judged in its place. Which objects go is not compared with pbfhogg's selection,
which is not documented, and whether the second seed chose another set is
named, never a verdict. `--unsort` and `--unsort-intra` must move exactly one
object per kind with more objects than the cap (two or more for intra), its
two lines identical, and change nothing else. For `--unsort` each kind must
be packed continuously (full blocks, then the rest), exactly the kind's first
two blobs may overlap, and the verifier decodes three IDs itself
(`pbf_frames::blob_ids`, raw or zlib, its count and kinds held to the claim):
the moved object must open the kind's second blob and fall between the last
two IDs of its first, which holds the cap's worth. With the rest of the
sequence unchanged and ascending, that places the input's objects at the cap
and one past it swapped, and nothing else. For `--unsort-intra` the moved
object must be the kind's lowest ID by osmium and decode second in the kind's
first blob, and no blob ranges may overlap. The unsort modes must not claim
`Sort.Type_then_ID`; the other cases claim it as the input does; none claims
`LocationsOnWays`.

Which input each arm strips coordinates on: the decode path drops inline way
coordinates on every case, whatever the flags, so every case strips them
when the input carries them and none does otherwise. The suite's `degrade`
entry runs on the suite input (by default `indexed`, whose ways carry no
coordinates; the PASS line names the gap). The suite's `degrade -l`
entry runs the whole check on the selected generation's
`altw-keep-untagged` base, and standalone `degrade --locations-on-ways`
does the same on the selected input. The ordinary and locations entries use
`checks/degrade/` and `checks/degrade-l/`, respectively. The witness is the
count, while the expected file is written, of input ways osmium decodes with
at least one defined coordinate; it counts the input, so a refused
`--strip-locations` beside drops that removed every such way still counts.
In the locations entry an input with no such way fails, whatever its header
declares; elsewhere it is a PASS-line gap. That a retained coordinate would
be caught rests on osmium's OPL writing way node coordinates under
`locations_on_ways=true`; undefined and absent coordinates print alike
(`n<id>xy`), so an output carrying arrays of undefined locations reads as
stripped: the comparison sees decoded coordinates, not the wire arrays. A
defined coordinate osmium's OPL writer cannot format fails the input
decoding, an error. The generated fixtures fake osmium and exercise only the
wiring.


Change-only checks resolve no PBF. Merge-changes takes `--osc-seq`, repeated
fixture `--osc PATH` in argument order, or inclusive `--osc-range LO..HI`
with every sequence present. OSC tags-filter takes `--osc-seq` or one
fixture `--osc`. Both use the snapshot fallback above and watch every
resolved OSC. They refuse `--direct-io`; use `--osc`, never `--input`, for
fixtures. The suite runs both on its single selected OSC.

Every change listing joins osmium OPL with a strict XML scan by position,
requiring equal kind, ID, version and length. A disagreement of the two
readings, and the scanner's refusal of the file, fail the check for a
pbfhogg output and are a verifier error for a dataset OSC or a verifier
fixture, as the frame reader decides by origin; an OPL record the verifier
cannot parse is a verifier error either way. The scanner reuses scratch for
tag text and borrows attribute values that need no XML normalization. The
join formats from the current OPL line into a reusable record buffer.
The same scanner supplies apply-changes' change model. It refuses any
element closed out of order, known or not, and
ends comments, processing instructions, CDATA and DOCTYPE where XML does, so
on its own it guarantees element nesting and an account of every literal
entry; full XML well-formedness is osmium's reading of the same document,
which every caller requires to succeed. Comparisons hold action labels,
metadata attributes (an empty expected `visible` must be omitted, every
other empty expected attribute kept), tags,
coordinates, references and members record for record; deletes retain their
bodies and an unlocated deleted node remains unlocated. Section boundaries
are not compared. Automatic `.osc.gz` output must have the same decompressed
content as `--jobs 1` plain `.osc` output.

Merge-changes default output equals its concatenated inputs, with exact
decompressed parity between automatic and `--jobs 1` output. Simplify keeps
the last change per object by input position, grouped create, modify, delete,
then kind and the ID in canonical order (`0`, the negative IDs by magnitude,
the positives). An external sort models histories with bounded
memory. Automatic and `--jobs 1` simplify output can use different section
boundaries. Each accepted output is compared to the model. A lower claimed
version than an earlier version is a regression. Unversioned changes
neither raise nor reset that floor. Both simplify runs
must refuse the first regression by position with exit 2, the object and
both versions in stderr, and no publication. Allow-version-regression must
instead match positional survivors. The model separately predicts osmium's
highest-version, latest-timestamp, latest-position survivors, and checks
osmium against that prediction. This cross-check is omitted, and named in
the claim, for input objects mixing present and absent timestamps. Neither
side of the cross-check is pbfhogg's (osmium reads only the inputs and the
verifier's fixtures), so a disagreement is a verifier error, not a FAIL. The
inputs, their replay and fixed precedence/regression/delete-body fixtures
run through the production check; each fixture must demonstrate its intended
property, a timestamp on every change included, before judging, and one
that does not is a verifier error. Scratch is declared only for multiple-input,
non-simplifying runs with jobs other than 1.

OSC tags-filter runs four cases: `highway=primary`, `amenity=restaurant`,
`w/highway=primary`, and `n/amenity r/type=route`. Osmium filters the full
input OPL with `-R` for each case. Its expected listing consumes matches
in lockstep, keeping matching creates/modifies, every delete and every
create or modify with `visible="false"`, which uses up its line where osmium
keeps it too. The
selected changes stay in input order, each under its input action. PASS
counts selected changes, hidden ones and bodied deletes, without claiming
section-boundary identity. An input without a hidden change does not test that
those are kept; PASS says how many there were.

Hidden-changes runs on two small fixtures of its own, since nothing guarantees
that a dataset's diff holds a hidden create or modify. The first has creates of
nodes and modifies of every kind, matching the
filter and not, before and after a visible change, and on an object the base
lacks. `apply-changes` of the file, the filter's output and `apply-changes` of
that output are judged as those checks judge them, the filter without its
`--jobs 1` parity, the last against the model
of the changes the filter had to keep, never of the file it wrote. No object the
whole file deletes may come back. The second is one whose filtering drops the
change that raised an object above its base version, so that applying the
filtered file must be refused as a version regression.


Diff accepts `--format text|osc` (default text), `--osc-seq` or one fixture
`--osc`. Text diff builds the second PBF with buffered pbfhogg
apply-changes; OSC diff builds it with `osmium apply-changes
--output-header sorting=Type_then_ID` and indexes it with buffered pbfhogg
`cat` for its derives (see below); the selected OSC uses the snapshot fallback and is watched. Direct IO
reaches only the diff under test. Without the optional sort feature, both
formats must refuse the input as OLD and as NEW against an osmium-sorted
copy: exit 2, advice naming the input and no publication or text listing.
No content comparison runs on that route.

Both formats compare the original pair and the pair stripped of indexdata,
and the outputs match whichever engine ran, so parity cannot show the
route. Every diff under test passes `--jobs 2`: pbfhogg prints its
fallback note only above one worker, and an automatic count is one on a
one-core host, while the engine is chosen by indexdata alone. Each
stripped run's stderr must carry the whole line `Note: Using sequential
comparison: missing indexdata` and each indexed run's must not. This
confirms the indexdata predicate that selects the engine, not entry into
the engine; PASS says so. A reworded note fails the stripped runs.

Text diff runs plain and verbose on the original pair and the pair stripped
of indexdata. Osmium decodes both inputs to OPL with metadata and the
verifier merges them strictly in object order (`opl_compare::compare`,
negative IDs included), listing every one-sided object and every pair whose
line differs; an identity not listed is byte-identical on both sides, so
every identity is judged, untouched ones included. Listing consumption is
reconciled with the merge's counts. Content excludes metadata and inline
way coordinates.
The verbose listing must name exactly the content differences, with the
correct class, ID, versions and complete coordinate, tag, reference and
member detail. Edit scripts must be faithful and shortest within the
1000-edit cap; replacements must name the trimmed ranges. A replacement
within that cap can be accepted on pbfhogg's search budget, which is not
judged. Version zero in OPL admits missing or present version spellings.
PASS names these qualifications and detail shapes not exercised. The
stripped verbose listing must match byte for byte, plain listings must
match its headers, and all summaries and exits must match independent
content counts. The common elements are those a summary counts and those it
takes from the indexdata of skipped blobs, together; a stripped run may have
none of the second. Which equally short edit script is chosen is not judged.

OSC diff refuses an unindexed base as a verifier error (its indexed
derive and pbfhogg's roundtrip apply need indexdata). Its new is osmium's
application of the OSC to the base, a run reading no pbfhogg output, held
to its sort declaration and to strict order (either missing is a verifier
error) before pbfhogg reads it. Every new record is then one osmium's own
precedence chose over the base, so an upsert carrying it is never dropped
when osmium applies a derived OSC; built by pbfhogg's apply, new could hold
an equal-version, earlier-timestamp or claimless change osmium's roundtrip
drops, a failure that read as pbfhogg's. The replay argument assumes an
OSC on which osmium's comparator is a strict weak order (no object mixing
an invalid timestamp with two distinct valid ones at one version) and a
base holding each object once: osmium collapses a repeated base ID while
building new, and pbfhogg's derive must then refuse the pair. The base's
order is not proven on every run: only when the indexed derive exits 2
with no OSC published does the verifier decode the base, and a base not in
strict object order makes that a verifier error carrying the derive's own
diagnostic, without claiming the order caused it. Any other exit, a signal,
or an OSC published on a refusal stays pbfhogg's failure. pbfhogg derives from an indexed `cat`
copy of new; every comparison and osmium run reads osmium's new.
OSC diff derives with both tools and applies each result with its
producing tool; osmium also applies pbfhogg's OSC, so what that OSC means
is decided by a tool other than pbfhogg. All three roundtrips are compared
with new, and the two own-tool roundtrips with each other, by content-only
element equality (no metadata, visibility or inline coordinates: pbfhogg's
OSC is decided by content plus visibility, and the domain is a non-history
snapshot of visible objects, where visibility never changes).
Osmium's derive writes no delete for an old-only object when the next new
object in object order has its ID under a later kind (DEVIATIONS.md
"derive-changes"). It also writes nothing for a content change whose record
ties old's (same version, timestamps equal or not both valid), which an OSC
change tying the base puts into new, since osmium's apply gives a tie to the
change. When osmium's roundtrip differs from new, the verifier models both
from the OPL of old and new, deciding each paired identity by its version
and timestamp (from decodings with metadata) and writing records from the
content decodings: if the model retains any old record, osmium's roundtrip
must instead equal new with exactly those old records, unchanged, and the
two comparisons judging osmium's roundtrip are recorded under labels saying
they are held to the model; the roundtrips' comparison then passes only when
that holds and pbfhogg's equals new. A paired identity where old is above
new (a lower version, or an earlier valid timestamp at one version) cannot
come from osmium's own apply, which keeps a base that strictly beats a
change, and is a verifier error. The residue is reported as consistent with
the model (the snapshots cannot tell an omitted delete from an ignored
one). Every other difference still fails.
The four ordinary PBF pairs can use decoding summaries for strict
equality. With no stored summary hit, the verifier tries one shared pass
if the distinct pinned CONTENT decodings fit the 16 GiB decoding budget
by actual file size. A first-pair estimate over the budget goes straight
to the pair walks. The verifier acquires the decodings in the ordinary
groups and reads after they settle and the input and lifecycle checks pass.
It compares the four streams byte for byte through EOF, parsing the common
records once in strict object order. Exact equality makes the counts and
order judgment valid for every pair. It then reports each pair in the
usual order and writes the same empty listings. A mismatch, disorder,
read fault or over-budget set uses the original pair walks and listings.
A later acquisition error is reported at its pair boundary after earlier
settled pairs are judged. Interruption or an unsettled group stops the
check immediately.

When the osmium roundtrip differs from new and the model retains old
records, its verifier-written expected OPL is checked by an independent
merge. pbfhogg's roundtrip must be strictly ordered. The unindexed
pair must produce the indexed OSC's exact decompressed bytes, including
metadata.

Renumber accepts `--start-id`, forwarded to both tools. Direct IO reaches
only pbfhogg renumber. An input without the optional sort feature must
refuse with the exact advice and no output; osmium does not run there.
Otherwise the two outputs are compared by element equality, metadata
included, with no tolerance. Every object must pair by kind and ID, and each
kind's IDs must run `start, start + 1, ...` on both sides (`start,
start - 1, ...` from a negative start; a start of 0 is read as 1, as both
tools do), which fixes the live range. No node may differ. A way or relation
may differ only in the ref IDs of its node or member list (same fields,
list length, member types, encoded roles and coordinate suffixes). Every
reference in every record, alike or not, must be the same live ID on both
sides or lie outside its kind's live range on both, and those orphan
names must correspond one to one per kind across the file. That proves the
outputs the same reference graph up to orphan naming, the documented
deviation; it does not check pbfhogg's orphan mapping against the input.

A passing walk also stores, for each output's decoding sealed under a
key (never under `--fresh-reference`) whose reading is eligible, a
canonical reading: per kind its count and first and last ID, the number of distinct
orphans per referenced kind, and the XXH3-128 of the stream with every
list reference rewritten as its live ID or, outside the kind's own
consecutive range, the orphan's first-occurrence ordinal in that kind
(relation members naming relations replayed in a counted trailer once the
relation range is final). Equal readings under one tool binding pass when
their first and last IDs are the renumbered start and end of each
nonempty kind. With both readings stored, neither output needs a decode.
With one stored, the verifier decodes only the missing output and scans
its OPL in strict order. The decode must seal under the planned key. On
a match it publishes the fresh reading. Both decisions use the same
fingerprint assumption as any summary and skip the merge, so they report
neither raw difference counts nor a `--verbose` preview. Two misses, an
ineligible or unreadable fresh reading, or a mismatch leave the result
and diagnostic listing to the paired walk.

Starts at the ends of the ID range are no osmium oracle (osmium refuses
`i64::MIN` and `i64::MAX` as IDs and overflows near them); pbfhogg's own
tests cover them.

## Where pbfhogg is still a comparator

Every verdict above is reached by osmium or the verifier's own readers,
except these, each kept because nothing independent covers it:

- `check --locations` (apply-changes locations mode, and `--agreement` in
  add-locations-to-ways): no osmium command holds inline coordinates to kept
  node records. In add-locations-to-ways the element equality with osmium
  already holds every coordinate, so it is additional evidence there; in
  apply-changes locations mode, where osmium's own coordinates are stale, it
  is the only coordinate evidence.
- `check --index` for bounding boxes and tag indexes, which the verifier's
  blob decode does not read (it holds kind, count and ID range itself).
- `digest --form full` engine parity, kept beside element equality for the
  fields osmium's records do not represent. The digest itself is held by the
  `digest` check, except for those fields.
- Multi-extract's reference is pbfhogg's own sequential extract: the
  comparison is independent, the expectation is not, so it is
  single-pass/sequential parity; `extract` holds extraction to osmium.
- Inputs pbfhogg builds rather than judges: `degrade --strip-indexdata`
  copies (diff, diff --format osc, check-ids, repack, inspect, digest,
  add-locations-to-ways-forced), `apply-changes`
  building the text diff's second PBF, `cat` indexing osmium's second PBF
  for diff --format osc, and `cat`/`degrade` deriving check-ids fixtures. A defect there changes what is compared, never how.
- Informational lines, which carry no verdict.

## Migration evidence and ownership

The verifier owns pbfhogg cross-validation; elivagar and nidhogg verification
remain in brokkr. Retirement is tracked by brokkr#183. Legacy `merge` is
`apply-changes`, `tags-filter-osc` is `tags-filter --input-kind osc`, and
`derive-changes` is `diff --format osc`. There is no verification in a bench.
Devkit supplies selection primitives; the verifier alone owns snapshot OSC
fallback and suite skip policy, which script benches must not inherit.

On 2026-11-13, host bygg, at commit `5aca6b1c` with the uncommitted migration
and CLI xxh3-128 `629ff3c2f5aba05bcd35ee0e953c50db`, the complete new and
legacy suites were compared sequentially, verdict for verdict, on indexed
Denmark and Germany. Denmark: 19 PASS each, exit 0, no skips. Germany with
`--osc-seq 4705`: 18 PASS and sort ENVIRONMENT each, exit 75, no skips.
There were no per-check verdict differences. Both fresh Germany sort
references were killed by SIGKILL, which neither verifier sent; the
2026-11-15 sort evidence below identifies the kernel OOM killer. Bare
Germany refused ambiguous selection among eight OSCs before checking
anything, with the deliberate configuration-exit difference described above.

On 2026-11-15, host bygg, on the uncommitted change that moved every
pbfhogg-judged comparison to osmium decodings and the verifier's readers
(parent `c757c984`): Denmark 20 PASS, exit 0. Germany with `--osc-seq
4705`: 18 PASS and sort ENVIRONMENT (osmium sort SIGKILLed again), diff
failing only on scratch exhausted by cached OPL decodings; with decodings
uncached and removed once merged, diff then passed alone.

On 2026-11-15, host bygg (30.5 GiB RAM, 31 GiB swap), at `95232102`:
`sort --dataset germany --fresh-reference` with the simple strategy was
SIGKILLed after osmium sort ran 4m11s, then passed on a rerun with osmium
sort at 9m54s, swap-bound. The kernel's `/proc/vmstat` `oom_kill` count
since boot equalled the number of germany osmium-sort SIGKILLs recorded
since boot, so the killer is the OOM killer. On the uncommitted change to
`-s multipass`, three fresh runs passed with osmium sort at 2m14s, 2m12s
and 1m46s; the last, sampled, peaked at a resident set (VmHWM) of 26.2 GiB. That
peak sits at the edge of the project's 26 GB free-memory host assumption:
germany sort fits bygg, not every conceivable standard host.

On 2026-11-16, host bygg, parent `a4a6974a` with the uncommitted change that
added `cat-dedupe` (CLI xxh3-128 `a9b2163354aa448a02f23aebab86ed8e`): Denmark
indexed, raw and `altw-keep-untagged` PASS (1m48s to 1m53s), the `unsorted`
snapshot PASS as a refusal, and Germany indexed PASS in 17m21s.

On 2026-11-16, host bygg, parent `fbfe8a26` with the uncommitted change that
added the blob-layout prediction and the window operand to `cat-dedupe`
(CLI xxh3-128 `465714c58738dbf9b612854fb37b1e48`): Denmark indexed, raw
and `altw-keep-untagged` PASS (2m22s to 2m34s; on indexed the window merges
predicted and matched 7392 passthrough and 7 rewritten blobs, three runs
between passthroughs), and Germany indexed PASS in 23m28s.

On 2026-11-16, host bygg, parent `ac310e17` with the uncommitted change that
wrote the cat and removeid references with inline coordinates and decided
the sort and `getid --invert` declarations exactly (CLI xxh3-128
`465714c58738dbf9b612854fb37b1e48`): on Denmark `altw-keep-untagged`, cat
(each type kept), sort (kept, required by disjoint claims on sorted input)
and getid-removeid (invert with way IDs dropped with the warning, invert
without way IDs kept, 59152278 records equal to osmium removeid with
coordinates) PASS; getid-removeid and sort on the `unsorted` snapshot PASS.
No configured input both declares `LocationsOnWays` and has overlapping
way ranges.

On 2026-11-16, host bygg, parent `20ad8323` with the uncommitted change that
predicts sort's blob planner for the declaration (CLI xxh3-128
`ce49884cb647ef14e40a20a66db25abc`): sort on Denmark `altw-keep-untagged`
PASS in 28.5s (kept, every blob believed from its claim). No configured
input makes sort rewrite a way blob of a `LocationsOnWays` input. That
prediction is retired: sort now keeps the declaration through a rewrite.

On 2026-11-24, host bygg, parent `042871e6` with the uncommitted change that
keeps declared coordinates through the shared sweep (CLI xxh3-128
`b6deea6606a172071170044a674692bc`): on Denmark `altw-keep-untagged`, sort
PASS (every blob copied) and `cat --dedupe` PASS. The dedupe self-merge
rewrites every real way blob, so its element comparison, which read
coordinates because both files declare them, is the real-data witness of
the sweep re-encoding ways with their coordinates. sort's own rewrite
branches share that sweep; the CLI tests in `crates/cli/tests/cli_sort.rs`
cover only overlapping way blobs under a `Sort.Type_then_ID` claim
(coordinates kept, a way without them refused).

On 2026-11-26, host bygg, at `4d16e7eb` (CLI xxh3-128
`23bc6a7755fd75b292cb5dc67d73e025`): sort on the Denmark `unsorted`
snapshot's `altw-keep-untagged` variant PASS, the real-data witness of sort
rewriting a way blob of a declaring input. The variant is
`add-locations-to-ways --index-type sparse --keep-untagged-nodes` of the
snapshot's indexed file (a `degrade --unsort` output): it declares
`LocationsOnWays` and no sort claim, is indexed, every way carries inline
coordinates, and way IDs are not monotonic, so the `degrade --unsort`
cross-blob overlap survives in every kind. pbfhogg sort on it scans every
blob and rewrites 6 blobs in overlap runs, the way pair among them; the
element comparison read coordinates against `osmium sort -f
pbf,locations_on_ways=true`. The intra-blob case is the next entry.

On 2026-11-26, host bygg, at `eca4a67e` plus the uncommitted change that
registered it (CLI xxh3-128 `23bc6a7755fd75b292cb5dc67d73e025`): sort on
the Denmark `unsorted-intra` snapshot's `altw-keep-untagged` variant PASS
(`--variant altw-keep-untagged`; the default `indexed` variant is the
undeclaring `degrade --unsort-intra` file), the real-data witness of sort
rewriting an internally unsorted way blob of a declaring input through
sorted views. The variant is sparse `add-locations-to-ways
--keep-untagged-nodes` of the snapshot's indexed file; sparse keeps the
inversion, so pbfhogg sort reports 3 blobs internally unsorted, one per
kind, and rewrites only those, keeping both `Sort.Type_then_ID` and
`LocationsOnWays`; the element comparison read coordinates against
`osmium sort -f pbf,locations_on_ways=true`. Each rewritten blob is a run
of its own, far under the sweep's pinned budget, so no real input reaches
demotion with coordinates; `merge_pbf.rs` holds that path with a fixture
whose every cursor is a sorted-view way cursor.

On 2026-11-26, host bygg, at `b8eec311` plus the uncommitted change that
sorts field-policies' slice before locating it (CLI xxh3-128
`23bc6a7755fd75b292cb5dc67d73e025`): `all` on the Denmark `unsorted-intra`
snapshot 24 of 24 PASS. Before that change the suite stopped at
field-policies: `osmium getid` writes in the input's stored order, and the
intra-blob swap sits among the first IDs the slice takes, so the slice was
out of strict order (the cross-blob `unsorted` snapshot passed only because
its swap lies past those IDs).

On 2026-11-15, host bygg, on the uncommitted change that added the
locations degrade entry (parent `d5aacbff`): `degrade --locations-on-ways
--variant altw-keep-untagged` on Denmark PASS (every case stripping real
inline coordinates), and plain `degrade` on Denmark indexed PASS with the
no-`LocationsOnWays` gap named.

On 2026-11-15, host bygg, parent `9e9d2e84` with the uncommitted change that
replaced renumber's 10% relation tolerance with the record-by-record orphan
proof (CLI xxh3-128 `5e68c73ce9e09358c32355d6f3552cb1`): indexed Denmark
PASS with 306 differing records, all relations, every one an orphan name
only (distinct orphans referenced: 441 nodes, 32943 ways, 706 relations),
also PASS under `--start-id 1000,2000,3000`; indexed Germany PASS with 6792
differing records, all relations, every one an orphan name only (30849
nodes, 430276 ways, 34731 relations).

On 2026-11-18, host bygg, parent `b974262f` with the uncommitted change that
made renumber accept negative IDs and starts and name orphans by bijection
(CLI xxh3-128 `9d78a1f16148a0aa424c429237cbcd95`): indexed Denmark PASS,
and PASS under `--start-id -1000,0,7` (nodes counting down, ways from 1).

The matching locations checks reported informational osmium stale inline
references: Denmark 563 refs (538 nodes), Germany 7986 refs (5346 nodes).
pbfhogg's own locations checks passed. Neither dataset had a configured
polygon on this host, so extract coverage was bbox only. Text diff named
unexercised detail shapes. These are correctness observations, not timing
measurements or stronger claims than the checks specify.

On 2026-11-16, host bygg, parent `adef2fc1` with the uncommitted change
that added `field-policies`: Denmark indexed PASS (769-record slice, all
thirteen controls with a candidate, 64 ways in the `between` coordinate
witness) and Germany indexed PASS. Two mutations of `Policy`'s OPL options
were each caught as `ERROR`, exit 2: CONTENT keeping metadata (five
controls under content) and FULL dropping metadata (ten controls under
full and between).

Every child, including probes, uses `Lifecycle::run_group` (`Lifecycle::run`
is a group of one).
Child setup clears the signal mask, installs parent-death SIGKILL and checks
the parent race. Cancellation checkpoints precede launches, verdicts, run
cleanup and exit, and reference publication. Input stamps
are rechecked on error paths too. Cache safety uses the machine lock,
run-unique staging and publication after settlement, never a cache flock.
Dataset eligibility is a constant name allowlist in `main.rs`; widening it
requires the maintainer's decision, not a new dataset config key.
