# Indexdata trust model

What pbfhogg believes about a PBF without decoding it, what it checks along
the way, what verifies the rest, and what a false claim costs. The decision
and its rationale are [ADR-0013](../decisions/0013-blob-metadata-is-trusted-by-default-and-verified-on-demand.md);
this page is the current operational statement of it, and every command that
acts on these claims cites it.

## Scope

- **Sidecar claims**: `BlobHeader.indexdata` (field 2: element kind, `min_id`,
  `max_id`, `count`, and for node blobs a spatial bbox) and
  `BlobHeader.tagdata` (field 4: the blob's set of tag keys).
- **Order claims**: the header's `Sort.Type_then_ID`, which promises type
  order across blobs and IDs within each kind in canonical OSM order (`0`,
  then the negative IDs by ascending absolute value, then the positives),
  inside every blob as well as across blobs.
- **Indexing classification**: how a command decides whether a file is
  indexed at all. This is an inference, not a claim (below).

Out of scope: the header's feature declarations (`LocationsOnWays`,
`pbfhogg.WayMembers-v1`, `pbfhogg.SharedNodePins-v1`). The "Output header"
section of the [CLI reference](../docs/cli/commands.md#output-header) defines
these declarations. [`check --locations`](../docs/cli/commands.md#inline-location-verification)
verifies the `LocationsOnWays` claim within its documented limits.
`digest --form full` checks only the shape of the two prepass payloads a
header declares (one well-formed payload per way blob, one bit per ref) and
refuses a malformed one, since it hashes them.

## The ruling

Every claim in scope is **believed, not verified**, by the commands that act
on it; verification is the job of the explicit verifiers (`check --index`,
`check --ids`). A file whose claims are false is outside the contract: a
command given one may produce wrong output and report success. pbfhogg's
writer derives every sidecar it computes from the payload (`cat` included,
for the blobs it indexes, and `apply-changes --force`, for the unindexed
blobs it would otherwise copy); a raw copy keeps the input's own, and `renumber`
carries each node blob's bbox into the index it rebuilds (below). pbfhogg's
sorted producers produce honestly sorted output. For a file of unknown
provenance, the verifiers are the admission test, within the coverage gaps
this page lists.

Verifying on every read would cost the per-blob decode that the splice and
passthrough fast paths exist to avoid, so verification is opt-in. That cost
holds only for blobs a run skips or copies on the claim; a blob the run
decodes anyway can be compared with its claim for free, and where that
comparison catches a lie that would otherwise publish a wrong answer it is
made (the "Checked in passing" column below). No consuming command adds a
decode pass only to check a claim.

## Kind claims refused at decode

Every decode builds its block through one validation pass that already
visits every element, and that pass records which element kinds the block
holds (a plain node, a dense group with at least one ID, a way, a relation;
empty groups, an empty dense message and changeset groups add nothing). A
phase that scheduled a blob on its claimed kind can therefore refuse the
blob, after decoding it, when it holds an element of another kind: the phase
would drop that element, and the phase that needs it never reads the blob.
The refusal is `ErrorKind::IndexdataMismatch` carrying a
`KindContradiction { claimed, found }`, located at the blob; the CLI's
advice names `check --index` and the two repairs ("The repair for a false
claim", below). It costs one compare per
decoded blob and decodes nothing the phase would not.

It is a foreign-kind test, deliberately weaker than `check --index`: an
empty blob under any claim passes it, and it says nothing of count, range or
bbox. It sees only the blobs a phase decodes; a blob skipped or copied on its
claim is not seen.

A phase adopts it where it builds its schedule: the classify schedule
builders and `ScheduledBlob::from_meta` / `at_frame` take
`KindClaims::Refuse` or `KindClaims::Unchecked` (an `Unchecked` is a phase
that believes its claims unchecked), and the pipelined reader takes
`ElementReader::refusing_kind_claims`. The block-building pools and the
pipelined decode step make the check. The raw-bytes pool
(`parallel_scan_blobs_raw`) builds no block, so it hands each walker a
`KindGate` carrying the entry's enforced claim, and the walker can only
succeed by returning the token the gate issues once it has admitted the kind
set its scanner recorded; walkers admit right after the scan, before any
tally or shared write. `check --locations` runs that pool over `Unchecked`
entries, where the gate admits every set, and judges kinds in its own
scanner.

In `check --refs`, `check --ids` and (through its own raw scanner)
`check --locations` a contradiction stops the check rather than refuses the
file: the check fails it, exit 1 ([CLI reference](../docs/cli/commands.md#check), `check`). Everywhere
else it is a refusal, exit 2, with nothing published. Adopted by:

- repack, and degrade's decode path and `--drop-ids` selection;
- the sort and `cat --dedupe` sweep, for blobs it decodes in an overlap run
  on a believed claim (an unsorted-header sort indexes blobs from their
  payloads and so has no claim to refuse);
- diff and derive (`diff --format osc`), at the one block decode both use;
- the geocode builder, every pass (Pass 1 through the pipelined reader,
  Pass 1.5 through its raw way scan, Passes 2a and 2b through the pools), so
  every kind lie in its input is refused;
- extract in every strategy and multi-extract, including their raw node and
  way scans and the raw-copy candidate scan;
- tags-filter (two-pass and `-R`), tags-count (so `inspect tags --type`),
  `inspect --nodes`, getid (include, `removeid`, `--add-referenced`,
  `--id-osm-file`) and getparents;
- `find_element` (`inspect --show`), for every blob it decodes: it passes over
  a blob claiming another kind than the element's, so one it searches claims
  that kind. Partially indexed input stays accepted, a blob without a claim
  being searched like the rest, and the range and count of a searched blob are
  not compared, since the search ends at the element;
- `digest`, for every blob. It relies on no claim, and refuses a file with a
  false one because `diff` relies on them;
- ordinary export, for every blob it decodes: it skips a blob claiming relations,
  and under `--type` one claiming the other kind, so a node or way inside a
  blob claiming another kind it decodes is refused even where export would have
  emitted nothing for it;
- `apply-changes`, for every blob a worker decodes (below), including the
  way blobs `--locations-on-ways` searches without a parse;
- `add-locations-to-ways`, both index types, at every decode: the raw way
  and node scans (sparse pass 0 and pass 1, external stages 1 and 2, from
  the kinds the `crates/lib/src/scan` walkers record), both relation member scans, and
  the decode of a node blob for re-encoding (sparse pass 2, external stage
  4). A way inside a blob claiming nodes or relations is refused the same
  way by both, where external used to refuse it with an untyped error and
  sparse wrote it without locations.

`time-filter` builds no per-kind schedule and reads no indexdata, so it has
no kind claim to refuse (its order checks are below).
`tags-filter --distrust-metadata`, `sort --distrust-metadata`,
`inspect --show --distrust-metadata` and the
library's `count_tags`, `find_element`, `measure_node_coordinates`,
`check_ids`, `check_references` and `export` with
`distrust_blob_indexes` believe no
claim and are never refused for one, though most still refuse a partially indexed file. A blob a phase skips or copies on its claim without decoding
it is still believed, which is the residual the table below records; in
getid's single-pass scan, which handles every decoded element by
its real kind, the refusal makes a lie visible rather than changes an
answer.

A blob that carries no `indexdata` or no `tagdata` makes no claim. Readers
also treat sidecar bytes they cannot parse (unrecognised length, version or
kind byte, an inverted range, a repeated field, tagdata whose keys are not
strictly ascending or that runs past its last key) as absent and decode the
blob; a verifier must not, and `check --index` reports them (ADR-0013,
consequence 3). Tagdata has one accepted encoding because the skip test
binary-searches its key list: a list naming the right keys out of order
would make a present key look absent.

Indexdata that parses but that no blob can be true to makes no claim to a
reader either (`BlobIndex::deserialize`): it claims no element, one element
with two IDs, or more elements than a decompressed blob may have bytes
(`MAX_BLOB_MESSAGE_SIZE`). There is nothing in it to believe, and to copy or
skip a blob that claims 0 elements would hide that a claim was used: the run
would report no unverified number. So a file with such indexdata on some
blobs is partially indexed, and one with it on every blob is not indexed.
The bound catches what cannot be, not what is unlikely. `check --index` takes
the record for what it says all the same and reports the fields that are
false, or, on a blob that no index can describe, that there is one at all. pbfhogg 0.5 could write such indexdata (Way, count 0, IDs 0..0) from
`add-locations-to-ways` for a blob that did not hold what it claimed.

## Range, count and order claims refused at decode

The engines that place, count or copy a blob by its claim and decode some
blobs anyway check the claim on the element loop they already run: an
increment and a branchless min and max per element (`blob_meta::IdTally`,
walked by `blob_meta::ClaimWalk`), and where the run depends on order one
key compare with the previous element. At the end of the
blob's complete walk the claim must be exact, `count`, `min_id` and `max_id`
equal to what the walk saw (the `check --index` rule for those fields), or the
run fails with `ErrorKind::IndexdataMismatch` (no `KindContradiction`),
located at the blob. In most engines that is before anything the blob
produced leaves the worker; the `sort` / `cat --dedupe` streaming sweep
(below) checks at cursor exhaustion instead, after part of the blob may be
staged, and relies on publishing its output only on success.
A decoded blob with a claim and no element is refused too: no index describes
one. Overstated ranges are refused, not only understated ones: an overstated
range hands a neighbour's upsert to the blob as well.

- **`apply-changes`**, every blob a worker decodes: each precise-check
  candidate (a miss walks every element; a hit, a forced rewrite and a
  refresh-only rewrite go through the rewrite loop, which does) and every way
  blob `--locations-on-ways` searches without a parse (a clean search has
  walked every way). An ID below its predecessor in canonical OSM order
  contradicts the header's `Sort.Type_then_ID` and is `ErrorKind::Unsorted`
  (the CLI advises `sort --distrust-metadata`, below), unless an ID the walk has met already lies
  outside the claimed range, which makes it the false claim. Each decoded
  blob's first element travels to the drain, which places the blob by it:
  the inline upserts the blob writes start there, the gap creates before it
  stop there, and the output order guard compares it with what was written
  before. A mixed-sign range cannot name its first element, and the range's
  stand-ins disagreed: blobs `[-1]` and `[-2, 1]` both wrote an upsert of
  -1, and a blob `[-5, 1]` whose first element is -1 passed the guard after
  one ending at -3. Both were wrong answers on honest-range input; the
  first is fixed and the second refused. A blob a worker reads without
  decoding (`--direct-io` passthrough) and the scanner's splice are placed
  by the range alone, as before.
- **`sort` and `cat --dedupe`**, every entry of an overlap run whose claim
  is believed (an indexed blob under a header claiming sorted). Runs and
  the merge frontier are planned on the claims, so a false claim on such an
  entry can stage elements in the wrong order; the kind, count, range and
  ID-order checks below fail the run (no bbox is compared), and the command
  publishes its output only on success. The streaming sweep reads an entry
  through a cursor (an isolated repeated frame under `cat --dedupe` may
  instead be copied after a wire proof of the same kind, count, range and
  order): an element of a foreign kind is
  refused when the block is opened, an entry read lazily whose IDs descend
  is refused as `Unsorted` when the descent is read (the merge emits a lazy
  entry in the order it reads it, so a descent is not repaired), and the
  count and exact range are checked when the cursor is exhausted, including
  exhaustion by demotion, which every cursor reaches before its run ends.
  The parallel key-range path walks every entry of a component, with the
  same checks, before that component merges. Only an entry pass 1 flagged
  internally unsorted, or restructured, has its intra-entry ID disorder
  repaired by sorting before the merge. An entry indexed from its payload
  (an unsorted-header sort, a blob without indexdata, a restructured block)
  makes no claim. A header-only entry the plan leaves as a passthrough,
  because its claimed range overlaps nothing, is copied undecoded and stays
  believed.
- **`add-locations-to-ways`**, both index types, every blob they decode in
  full: way blobs in sparse pass 2 and external stages 1 and 4 (the
  reframes already count their ways and their extremes, so the check there
  is one compare, and a way-claimed blob holding no way can no longer be
  written back as Way, count 0, IDs 0..0), node blobs in sparse pass 1
  (every node blob) and in external stage 2 and stage 4 (those its ID
  buckets reach, and those it re-encodes) and external's metadata scan
  (the node blob whose range reaches below and above zero), relation blobs in either
  relation member scan. A passed-through blob's statistics and header come
  from its claim, and external places node blobs in its ID buckets by their
  ranges, so an understated range lost present locations there. External
  also checks order on every blob it decodes, inside the blob and against
  the blob before it by its decoded first element (a mixed-sign range
  cannot name it): a descent is `Unsorted`. Sparse does not depend on order
  and does not check it.
- **`export --resolve-way-locations`**, every node blob, whose locations it
  stores. Of a way blob or relation blob it checks the kind alone, since it uses
  nothing else of the claim: a way hidden under a false kind would be missing from the
  output without an error, and a wrong count or range changes nothing in it.
- **`extract --simple`**, single region, sorted header: a kind whose blobs
  all carry ID ranges decodes each blob once. Blobs whose closed ranges
  overlap form a component (`extract/fused.rs` `components`), read as one
  task, and the ID-selection rule (one selected occurrence writes every
  occurrence of the ID) is decided over the component's union, which is
  sound only if no ID occurs in two components: exactly what disjoint
  component ranges claim. Every blob of such a kind, a raw-copy candidate
  included, is tallied over its elements of the kind and its claim must be
  exact before its component's output leaves the worker. Order is not
  required: an equal or descending step inside a one-blob component
  switches it to a blob-local ID set. On a file without indexdata there is
  no claim: the node classify, which decodes every blob, observes each
  blob's ID extent of every kind over every occurrence, and the way and
  relation kinds are planned by those observations, which need no check
  (nothing is believed). A component that is not a contiguous run of the
  schedule, or of more than `EXTRACT_FUSED_COMPONENT_MAX` blobs, reads no
  range and is classified, then written.
- **`extract --simple --config`** (multi-extract), sorted header: the same
  plan, per kind, over the shared schedule (`extract/multi_fused.rs`). The
  rule is decided per region inside the component, over a table built only
  from each blob's admitted hits, and a blob emits an ID to a region only
  where that blob is itself read for the region; each blob's claim must be
  exact before any region's output of its component leaves the worker. A raw-copy
  candidate is copied to each region it is nominated for (the region's
  inside box holds the claimed bbox, as in that region's single extract)
  whose hits, counted over each node occurrence before the blob-local
  union, include every occurrence; the blob is rebuilt for the other
  regions that read it. The classify-then-write form applies the same
  per-region rule. A repeated or
  descending ID switches a one-blob component to a blob-local `(ID,
  region)` table. The plan is judged over the shared schedule, the node
  blobs any region reads, not over each region's own: a region whose single
  extract would fuse, and so refuse an inexact node ID range or count, can
  run classify-then-write here because another region's blob makes the
  shared plan refuse (an overlap that skips a blob, or too long a run), and
  its inexact claim then passes unchecked. Accepted: exact
  claims select the same occurrences either way, and tallying every blob a
  region would fuse costs per-element work on normal input.
- **`diff`** and `diff --format osc`, on the indexed route, every block a
  work unit decodes (both sides of an overlapping pair, every one-sided
  run, every drain and every re-decode of a carried blob), before the
  block is clipped to its unit's window. The IDs come from the validator's
  projection (dense IDs decoded from their column alone), and the claim
  must be exact with the block in canonical order; order is required
  because the merge pairs elements by it. The engine rests every placement
  on an exact claim: the planner carries a blob into the next unit only
  while its claimed last reaches it, so elements past an understated claim
  belonged to no unit; a claim-disjoint blob is emitted whole as one-sided,
  so an element past its claim was reported created and deleted at once;
  and the merge decides the elements below a claimed last single-sided, on
  the strength of the peer's next blob starting at or past it, which an
  overstated last broke. A blob whose range spans negative and positive
  IDs has its decoded first element checked against the claimed last of
  the blob before it in its file (the header guard can only weigh its
  `min_id`): a descent is `Unsorted`. A byte-identical pair skipped
  undecoded stays believed, and a false range on such a pair can move how
  its neighbours pair and what derive's repeat check sees. Its count goes into
  `DiffStats::common_claimed`, apart from what was counted.
- **`digest`**, every blob, over the elements it serializes. Nothing in its
  answer rests on the claim: in the two content forms, the check is what makes
  equal digests and a `diff` without differences the same statement.
- **`time-filter`** reads no indexdata, but it believes the header's
  `Sort.Type_then_ID`, which its history path groups versions by: an
  element whose (kind, ID) sorts below the one before is `Unsorted`, one
  compare per element on both paths (the snapshot path checks every input
  element before its timestamp gate, and block boundaries in its ordered
  drain). Within one object a history input's versions must strictly
  ascend, and a non-history input must hold each object once; either broken
  is `InvalidData`. `sort --distrust-metadata` puts descending versions in
  order, but `sort` keeps every record, so a repeated version or a repeated
  object survives it and is refused again.

What stays believed: every blob none of these decodes, which the table
below records (the splice and passthrough fast paths, the sorted fast path's
non-overlapping blobs, and their copied headers).

### The repair for a false claim

Every `IndexdataMismatch` refusal's advice names two commands, since the error
cannot say which of them takes the file: a decoded element of another kind can
be all that a mislabelled blob holds, or one of several kinds. `cat --reindex`
copies the data as it is and refuses a blob that no index describes (mixed
kinds, or no element). `sort --distrust-metadata` encodes the first anew,
leaves out the second, and puts the file in order. It refuses the first
if a way in it has refs and no locations although the header declares them
(`ErrorKind::UnlocatedWay`, which has advice of its own). Where that means encoding a
blob with ways anew, the two prepass features are no longer declared for the
whole output (`header.way_metadata_loss`), and the advice says so. Where the command itself has `--distrust-metadata` for
the part that met the false claim (`inspect --show`, `tags-filter`, `sort`), the
advice names that too. The advice for a partially indexed file is plain `cat`,
and `sort --distrust-metadata` for a file that plain `cat` refuses as
`ErrorKind::NotIndexable`, for a blob that no index describes. `cat --reindex`
refuses for the same reason, so the advice of each of these refusals is that one command.

### The remedy for `Unsorted`

Every `Unsorted` refusal's advice is `sort --distrust-metadata`. Plain `sort`
on a file whose header claims `Sort.Type_then_ID` believes the claim and each
blob's indexdata, and copies a blob that overlaps no neighbour unchanged, so
for a blob out of order inside, or a false range hiding a cross-blob
disorder, it reproduces the file the refusal named. `--distrust-metadata`
scans every blob's payload as for a header without the claim (order, kind,
range, count, bbox), and its tag keys too: an internally unsorted blob is
rewritten, as is one whose versions of one ID descend, a blob whose indexdata or tagdata (compared as a key set) its
payload contradicts is reframed under the scanned ones, keeping every other
`BlobHeader` field, and an honest blob that overlaps no other is copied byte for byte. It believes no
indexdata, so it needs none and accepts a partially indexed file. On a
header without the claim it adds to plain `sort` only the scan of the tag
keys of indexed blobs.

## Claims: who believes, what checks, what a lie costs

| Claim | Believed by, and what a lie costs | Checked in passing by | Verified by |
|-------|-----------------------------------|-----------------------|-------------|
| kind | Every per-kind schedule: a blob labelled with the wrong kind is invisible to the phase that needs its elements; the phase that does read it refuses it where the decode-time refusal is adopted ("Kind claims refused at decode") and drops elements of the unclaimed kind silently where it is not. That covers `repack`, `degrade`'s decode path, `tags-filter`, `getparents`, ordinary `export` (a blob claiming relations, or under `--type` the other kind, is skipped undecoded, so a node or way inside it vanishes from the output and the summary, as does a damaged payload, which goes unseen), `inspect tags` / `--nodes` / `--show`, the `extract` schedules, `add-locations-to-ways` (every scan), `export --resolve-way-locations` (every blob is held to its kind) and the geocode builder. `cat --type` copies a matching blob raw, so a mislabelled blob leaks off-kind elements or vanishes. `cat --clean` keeps every decoded element of a selected kind whatever its blob claims, so with every kind selected the kind claim decides nothing; with `--type` a blob labelled with an unselected kind is skipped whole. `apply-changes` with `--locations-on-ways` extracts coordinates only from blobs claimed as nodes, and searches for surviving ways with stale inline coordinates only in blobs claimed as ways, so a way blob labelled with another kind can be passed through with its stale coordinates. `check --locations` reads a blob claiming ways only in its way passes; every other blob it decodes once and routes on what it holds. `check --ids` / `--refs` judge each blob as its claimed kind (`--refs` in that kind's phase, `--ids` with or without `--full` in one pass over the header walk's stream, `--full`'s duplicate reread in that kind's phase) and judge type order from the claims; a blob claiming relations is read by `--refs` only under `--check-relations`, and `--ids -t` reads only the selected kinds' blobs, so a lie in a blob no phase reads passes them. | `renumber` (its wire rewrite refuses an element of another kind in a blob scheduled for one kind); `check --ids`, `check --refs` and `check --locations` (a blob claiming ways) stop and fail the file on a decoded element of another kind; every other adopting command refuses it ("Kind claims refused at decode") | `check --index` |
| `min_id` / `max_id` | `apply-changes` routes a blob whose range misses the diff to the splice fast path and copies it unchanged; under `--locations-on-ways` a node blob additionally goes to a worker for coordinates only when its range holds a node a changed way needs from the base, so a range that understates can hide that node's record (refused as missing at the barrier unless another copy resolves it or `--ignore-missing-nodes` is given) or one of two conflicting records of it, unless another request or an edit opens the blob anyway. `getid` skips a blob whose range holds no requested ID; `getid --add-referenced` reads in each phase only the blobs whose range holds an ID that phase needs (requested or pulled in), except its first relation read, which reads every relation blob; `getid --invert` copies it raw. `getparents --add-self` reads a node blob only when its range holds a queried node, and, when no node is queried, a way blob only when its range holds a queried way, so a range that understates hides the queried element; way blobs with a node queried, and relation blobs, are read whatever their range. `diff` cuts its work units from ranges, decides from them which blob pairs overlap, and can skip decoding a pair with `-c`, `-q` or `--format osc` when both blobs are fresh and wholly inside the work unit, their claimed range (which cannot span negative and positive IDs) and count match, and their compression, declared `raw_size` and compressed bytes match. `sort` (declared-sorted fast path) and `cat --dedupe` analyse overlap from ranges and copy non-overlapping blobs raw. `add-locations-to-ways --index-type external` partitions node blobs by range, so a node blob no ID bucket with references reaches is never decoded (`check --locations` partitions them by the range it decoded, not the claimed one). `inspect --show` skips on range. `extract` complete-ways and `--smart`, on sorted and unsorted input alike, single region or through `--config`, write only the node blobs whose claimed range may hold a node they selected (in the region, from a matched way, or, under smart, from a completed relation), so a range that understates drops selected nodes, in the region or not. Through `--config` the range test is exact per region, as each single extract makes it: a node blob is read only when its claimed range holds a node some region selected, and every element in it (whatever its kind) is written only to the regions whose own selected nodes the range holds, so a range that understates reaches each region as it reaches that region's single extract. The claim decides even for an indexed node blob node classify decoded and saw contradict it: the write cut takes no observed node extent for an indexed blob, keeping one for that was measured (`WriteSpan`, `extract/common.rs`) to cost more than the check is worth, and the observed extent node classify does tally (for retained frames) only bars the blob's speculative frame. (On a file without indexdata there is no claim, and every strategy cuts its writes by the extents node classify observed of every kind each blob holds.) Their way and relation blobs are cut by the ID extents the classify phases observed in every such blob, not by the claim. | `apply-changes` (every blob a worker decodes) and the `sort` / `cat --dedupe` sweep (every believed overlap-run entry) refuse a range that is not exact ("Range, count and order claims refused at decode"); `diff` refuses ranges that break canonical order, and a range that is not exact on every blob it decodes (a byte-identical pair it skips is believed); `add-locations-to-ways` (both index types) refuses a range that is not exact on every blob it decodes, and `--index-type external` refuses reversed and out-of-order ranges, including an overstated `max_id` overlapping the next blob, and decodes the one node blob whose range reaches both below and above zero to place it (its key families' ranges and its first element); `getid --add-referenced` refuses a range or count that is not exact on every relation blob its first relation read decodes, since its later relation reads select relation blobs by range; the geocode builder's Pass 2a refuses any decoded node above the largest claimed node `max_id` (a global bound, not each blob's range) | `check --index` |
| `count` | `apply-changes`, `sort`, `getid --invert` and `cat --dedupe` report the `count` of a blob passed through undecoded separately, as claimed. `inspect` reports counts from indexdata if every data blob has some and no flag or key needs a decode (`--distrust-metadata`, `--extended`, `--locations`, `--get data.*` and `metadata.*` do), and refuses counts whose sum does not fit 64 bits (as every operation does: below). In the library, `summarize_blob_indexes` reports the claims, and `summarize` takes no count from them. `renumber` assigns node and way ID blocks from it; a relation blob's count takes no part in numbering or output (relations are numbered by observed rank and indexed by their decoded count). `add-locations-to-ways` reports the count of a passed-through blob, and with `--index-type external` that of a node blob it drops whole, without decoding it for the output, separately, as claimed, unless the route holds every such claim exact (the node blobs the sparse index stores, and the relations wherever their members are scanned). `diff -c` and `diff_stats` report the count of a byte-identical pair they skip separately, as claimed (`diff -q` prints none). | `renumber` (refuses a node or way blob whose decoded count disagrees); `apply-changes`, `add-locations-to-ways`, `diff` and the `sort` / `cat --dedupe` sweep, on the blobs they decode, as for the range, so a passed-through blob `apply-changes` decoded is credited a verified count | `check --index` |
| bbox | `extract` and the public `BlobFilter::with_node_bbox` skip a blob claimed as nodes whose bbox misses the region, without decoding it; the bbox is consulted only when the claimed kind is node, so a mislabelled blob skipped this way loses everything in it, on the unsorted `extract --simple` path too. A v4 box covers the blob's visible records only (see "Verification"), so a skipped blob's deleted records go with it. Multi-extract reads a node blob whose bbox meets any region and selects and writes its nodes for only the regions its bbox meets, so selection for each region trusts the same claim as a single extract. With wrong indexdata, adding a region can force a shared read of a bad blob and abort an extract that would succeed alone. `extract` also nominates a node blob whose bbox lies inside the region for a raw copy. | `extract` decodes a nominated blob and copies it raw only when its payload is DenseNodes alone and every node lies in the region, counting the nodes it decoded. That is selection and structural verification, not verification of the copied header. | `check --index` (containment) |
| tagdata | `tags-filter` and `inspect tags` skip a blob whose key set lacks every required key (an exact key, a key under a required prefix, or a key containing a required non-empty substring such as `*:name`; a `*` key or empty substring disables the skip): a key set omitting a key its elements carry drops matches. One exception: a filter requiring the empty key (a key list such as `,highway`) or an empty prefix never rejects a blob through tagdata, because pbfhogg 0.5.0 and earlier dropped an explicit empty key from the tagdata they wrote and raw copies carry that tagdata forward. `add-locations-to-ways --index-type external`, removing untagged nodes, drops a whole node blob whose key set is empty and whose claimed range holds no retained relation member, so a false empty key set deletes tagged nodes and a false range hides members; this includes a legacy node blob whose only tag key is the empty string, which the empty-key exception cannot cover since its zero-key set is indistinguishable from an untagged blob's. | - | `check --index` (missing and surplus keys, and tagdata on a blob no index can describe) |
| `Sort.Type_then_ID` | Every command that requires sorted input reads the flag alone. `sort` takes its header-only fast path exactly when the header claims sorted and the blob has readable indexdata, and copies non-overlapping blobs raw, so an internally unsorted blob under the claim passes through under the sorted stamp ([CORRECTNESS.md](../CORRECTNESS.md), "`sort`: intra-blob disorder"); `sort` also takes such a blob's versions of one ID to ascend, which the claim's name does not state. `diff` trusts order inside a blob pair it skips as byte-identical. | `renumber` and `digest` check order while reading; `sort` and `cat --dedupe` (one shared pass 1) check intra-blob ID order on every blob outside the header-only fast path, and `sort` also the version order of a repeated ID there; `apply-changes` refuses disorder inside every blob a worker decodes, and a decoded blob whose first element sorts before what it has written (its output order guard checks claimed ranges for the rest); `add-locations-to-ways --index-type external` refuses disorder inside every blob it decodes and across way and relation blobs, and node blobs whose range reaches both below and above zero, by their decoded first elements (it merge-walks node tuples against ID-sorted records, where disorder lost present locations); `time-filter` refuses an element below its predecessor on both paths; indexed `diff` refuses disorder inside every blob it decodes, and a decoded blob whose range spans negative and positive IDs starting before the blob preceding it ends | `check --ids`, partly (below) |

The worst of these, stated plainly:

- `apply-changes` splicing a blob whose range is understated: the blob is
  copied unchanged past a modify or delete aimed at one of its elements,
  and a create whose ID falls in the blob's real span can be written out of
  order under the sorted stamp. The splice is decided on the claim alone;
  a blob whose claimed range meets the diff is decoded and its claim
  refused when false.
- `add-locations-to-ways` copying an undecoded blob on its claim: a relation
  blob is never decoded under `--keep-untagged-nodes` without
  `--inject-prepass`, so a way labelled relation goes out without locations
  under the enrichment declaration; and `--index-type external` never decodes
  a node blob whose claimed range no referenced ID bucket reaches, so a
  range moved wholly off its nodes turns them into missing locations (zeros
  under `--ignore-missing-nodes`). Both backends share the first; sparse,
  which decodes every node blob, refuses the second.
- The geocode builder's node phase (Pass 2a) never seeing a node in a blob
  labelled way or relation, so its coordinates are missing from the index.
- `cat --type` leaking or losing a mislabelled blob's elements.

Believed and unchecked, with no wrong answer worth a refusal:

- A `count` that a blob could have by its size but does not have is believed,
  and nothing sizes an allocation from it unclamped. No result or summary adds
  a claimed count to a counted one: claims that no route has held exact have
  numbers of their own. Such a number of 0 means that no unverified count went
  into the result, not that no claim was relied on: a kind or a range can have
  decided which blobs were read. A sum of claims that does not fit 64 bits,
  which takes tens of terabytes of small blobs with false claims, is refused as
  invalid data. The error names the input, if the claims are all of one, and no
  blob, since the sum does not show whose claim is false. No output is published
  (a text diff may have
  written lines to its caller by then). An estimate that only sizes or
  schedules work, or a sidecar counter, stops
  at the largest number instead. An ID range of either sign is valid for every
  kind
  ([ADR-0028](../decisions/0028-negative-ids-are-handled-like-any-other-id.md)).
  An index whose bytes do not parse at all counts as absent (above).
- `degrade --corrupt-indexdata` and `--corrupt-indexdata-kind` refuse a
  blob without indexdata that a reader takes, since there is nothing to corrupt.

## Raw copies carry claims forward

A blob copied raw keeps its `BlobHeader`, claims included: the `apply-changes`
splice, `sort` and `cat --dedupe` passthrough, `cat --type`, `getid --invert`,
the `extract` raw copy (verified for region membership, not for its header),
and plain `cat`, which passes an already indexed blob through as-is and
indexes only blobs that carry no indexdata, or some that a reader takes for
none. A false claim in the input
therefore reaches the output, where the next pbfhogg run believes it again;
plain `cat` cannot repair it. `cat --reindex` can: it replaces every data
blob's indexdata and tagdata with ones scanned from its payload, copies
every data payload and every other blob-header field byte for byte and the
file's `HeaderBlock` unchanged (its frame is written afresh), and refuses a
block no single index describes. A rebuilt index can carry one too: `renumber`
rewrites every node blob but takes the new index's bbox from the input's
claim, so a false bbox survives into a fully renumbered output and a later
`extract` can skip nodes on it. Apply-changes recomputes the node bbox on
rewritten frames, including when it preserves packed coordinate deltas.
The scan checks the decoded coordinates and derives the exact new extent.

A false `Sort.Type_then_ID` claim is carried the same way. A command whose
output header takes `Order::AsInput` (`OutputFacts::carry`: sparse
`add-locations-to-ways`, `extract`, `tags-filter`, `getid`, `getparents`,
`repack`, plain `cat`, and `degrade` when it re-encodes without `--unsort`)
does not depend on order, so it neither checks nor repairs it, and a single
sorted-claiming input whose elements are out of order yields an output
header that repeats the claim. Sparse `add-locations-to-ways` keeps this by
decision rather than by omission: it cannot see most disorder (way IDs are
never compared, relation blobs may never be decoded, its header is written
before pass 2), so dropping the claim on what it does see would only change
which false claims survive. Only the commands that depend on order check it
on the elements they decode (`apply-changes`, external
`add-locations-to-ways`, `time-filter`, `renumber`), with
`sort --distrust-metadata` as the remedy. Simple `extract` believes the
stamp without checking it: it picks its pipeline from it, the same on the
original input as on a carried copy. `inspect --show` does not use the stamp
at all: each blob's range can rule out only that blob, so a lookup stops at
the element or at the end of the file, and blobs out of order under a false
stamp cannot turn a present element into a miss.

`block_type()` is not a kind test: it names each group by its
first field, so it returns `Mixed` for a changeset or unknown group as well as
for mixed kinds, and a single label can hide other kinds. No caller treats it
as evidence of a kind; every kind decision reads
`PrimitiveBlock::element_kinds()`, the exact set block validation records.

## Allocation from claims

Anything sized from a claim must survive the claim being wrong (ADR-0013,
consequence 2). `check --refs` and `check --ids --full` (for a kind its
order pass found out of order with blobs that may share an ID, judged by
the decoded IDs' canonical intervals, never by claimed ranges; a kind in
strict order, or whose disorder is only strict blobs with disjoint
intervals, is proven duplicate-free and gets no set), and the default
pair, reserve their ID bitsets from the input file's size alone, eight
IDs per byte capped at the ID set's lazily reserved direct range and
floored at the live-OSM ID range (`id_alloc_bound` in
`crates/lib/src/commands/check/mod.rs`), and insert any decoded ID the
reservation does not cover (above it, or negative, which no
pre-allocation covers) after the parallel phase. No claim sizes them, so
they are reserved before the header walk ends, and a wrong claim changes
neither the run's memory nor its answer. A reservation is vacant
directory cells until a decoded ID lands in a chunk, so per set the
bitmaps stay within the larger of the floor's range and the input's size
plus a chunk of rounding.
Two-pass tags-filter reserves its way-reference sets from the input
size alone too (`TAGS_FILTER_PREALLOC_IDS_PER_BYTE`, capped at the same
direct range), indexed or not: a dangling ref above the file's highest
node now lands in a dense chunk instead of spilling.
Sparse `add-locations-to-ways` pass 0 reserves its way-reference sets
from the input size alone the same way (`IdSet::lazy_file_bound`), an
unindexed input included, since its workers start on the walk's stream.
The plain path covers eight IDs per input byte in one set.
`--inject-prepass` covers six per input byte in each of its two sets,
for a combined atomic bitmap cap of 1.5 times the input size plus chunk
rounding. Refs outside the reservation go to the signed-chunk spill
owners. [Reservation measurements](performance/add-locations-to-ways.md#sparse-injected-pass-0-reservation-bygg-2026-11-29-63e614d9).
`repack` bounds its `BlockBuilder` pre-allocation the same way. `renumber`
pre-allocates its node and way sets from the file-size bound alone, capped at
the ID set's lazily reserved direct range (`IdSet::lazy_file_bound`), before
any `max_id` is claimed, and inserts any ID above it afterwards, so no claim
sizes them and a false one costs neither memory nor a refusal. The geocode
builder caps its node-set pre-allocation by the same file-size bound, but an
understated claimed node `max_id` is a refusal at Pass 2a (above). The other
ID-bitset callers take the bound from `IdSet::file_bounded_max_id`.

## Verification coverage

- **`check --index`** decompresses every OSMData blob and compares kind,
  `count`, `min_id` and `max_id` exactly and the bbox by containment;
  a tag key set missing a key the blob carries and one listing a key it
  lacks are both reported, as distinct violations. It also reports unreadable sidecars, tagdata on a blob no index
  can describe, and a file indexed on some blobs and not others. It never
  routes on what it verifies, and a record that no blob can be true to is
  held to the payload like any other. It does not check order: the intra-blob
  sortedness its scanner computes is discarded. The field-by-field contract
  is in the [CLI reference](../docs/cli/commands.md#index-verification).
- **`check --ids`** checks ID order within each blob and across blobs, per
  kind, and type order over every kind whatever `-t` selects. It tests the
  order requirement, not the header's claim: an honestly unsorted file fails
  it too. On indexed input type order is judged across blobs from the
  claimed kinds, so an empty blob counts as the kind it claims. Kinds that
  `-t` leaves out are judged without decoding their blobs, where an empty blob
  looks like any other, and the verdict on type order must not depend on `-t`.
  pbfhogg's block builder writes no empty block, and `check --index` reports
  one that has indexdata. On unindexed
  input from the decoded elements, in the order the element walk reads them:
  blobs and their groups in turn, each group's nodes, then its ways, then its
  relations, whatever the group's field order (a group holding several kinds
  breaks the format and is read anyway; libosmium reads such a group in field
  order). On a file whose indexdata is true the two agree. Its per-kind
  schedules come from the indexdata kind; a scheduled blob holding another
  kind stops it and fails the file, but a lie in a blob no selected phase
  reads (under `-t`) is not seen, which `check --index` covers. Combine the
  two selectors to run both; flag order implies no sequencing. The library's
  `check_ids` and `check_references` can be told to believe no claim
  (`distrust_blob_indexes`): they then take the unindexed route
  (`KindClaims::Ignored`), so they see such a blob, and an empty blob counts
  as no kind.
- **`diff` needs both.** `check --ids` judges the elements, and `diff` orders
  blobs by the ranges they claim, so a file with a false range (on an empty
  blob, say) can pass `check --ids` and be refused by `diff` as unsorted.
  `check --index` is what reports such a blob. On a fully indexed file that passes
  `check --index` and `check --ids` over every kind (without `-t`), the claimed
  ranges of blobs cannot establish an order violation in `diff`. The header
  must declare `Sort.Type_then_ID` besides, which neither check asks for.
  `diff --format osc` orders blobs by the same guard. `apply-changes` places the
  blobs it copies undecoded by their claimed ranges too, and refuses such a file
  as unsorted when the output would go backwards; a blob it decodes is held to
  its claim, and refused as false indexdata. Each says that the indexdata can be
  what is wrong, and publishes nothing.

How `check --index` is built, so its verdict means what it says:

- It re-derives the sidecars with `scan_index_claims`, one walk of the
  scanner the writer's passthrough path uses, which also yields the key set
  where a blob carries tagdata and the extents its bbox is judged against
  where it carries a bbox. On a re-framed blob it
  therefore cannot catch a bug inside those scanners, only a sidecar that has
  diverged from its payload; against `BlockBuilder`, which derives its index
  incrementally and never rescans what it emitted, it is independent. The
  scanners parse every element through the decoder's `wire.rs` parsers and
  never return a partial index.
- It reads a field's presence separately from its parsed value, because a
  reader's collapse of an unparseable field to "absent" would pass the most
  obviously broken input there is. Absence itself is not reported, except for
  indexdata missing from a blob of a file whose other blobs carry it: a blob
  without a sidecar claims nothing, and a v1 (26-byte) index has no bbox.
- The bbox is containment, not equality: the scan rounds outward, so a
  wider stored box is sound. What a box claims to contain is the exact
  coordinate, `offset + granularity * raw` nanodegrees, computed without
  intermediate overflow; outward rounding also covers the truncating
  decimicrodegree accessors `extract` selects with. A node coordinate
  outside the `i32` decimicrodegree range has no scanned box and lies
  outside every stored one, so any stored box that must contain it (by
  the coverage below) is reported. The
  merge engine behind `sort` and `cat --dedupe` keeps indexdata by the same
  rule.
- Which coordinates a box claims depends on its version. A v2 or v3 box
  claims every node record's stored coordinates. A v4 box claims only those
  of the records not marked deleted (`visible` false), since a deleted
  record has no location (libosmium stores its undefined location, 214.7
  degrees on both axes, and `extract` places it in no region). pbfhogg's
  writers, the scanner, `BlockBuilder` and the apply-changes wire rewrite
  alike, write the v3 box unless a deleted record lies outside the visible
  records' box, and then write that box as v4; a blob whose records are all
  deleted keeps the v3 box. So a file without deleted records is indexed
  exactly as before. Each version is checked against its own extent, and a
  v4 box over a blob whose records are all deleted holds whatever it is. A
  scan that cannot read a record's visibility counts the record visible,
  which only widens the box. Both coverages contain every visible record, so
  the readers below treat them alike, and a deleted record is read only if
  its blob's stored box admits the blob. A release that predates v4 cannot
  read such a blob's index: it treats a file mixing v3 and v4 blobs as
  partially indexed, and one of v4 blobs only as unindexed. For the key set, a missing key is the unsound
  case (a skipped blob holding matches); a listed key the blob lacks only
  costs a decode, and is reported as a separate violation.
- `degrade --corrupt-indexdata`, `--corrupt-indexdata-kind` and
  `--corrupt-tagdata` write well-formed sidecars through the honest
  encoders, so tests built on them exercise a consumer's belief rather than
  the reader's rejection of malformed bytes. The last writes one fixed key
  without looking at the payload: the claim is true of an indexable blob whose
  only key is that one, `pbfhogg:degrade:no-such-key`, and false of any other.

Gaps no verifier covers:

- The header feature declarations (out of scope above).
- Decode-time arithmetic on metadata (timestamp deltas and the like) in a
  blob copied raw.

## Missing and partial indexdata

Whether a file is indexed is not a claim the file makes; commands infer it.

- **The gate reads the first data blob only** (`require_indexdata`, and for a
  caller of the library `probe_blob_indexes`). An
  all-blob preflight was a measured regression across header-walking
  commands ([performance/README.md](performance/README.md), "TAINTED
  window"), so the probe stays first-blob-only. A header-only file counts as
  indexed: no blob lacks indexdata.
- **A partially indexed file lies about nothing, and every command but the
  exempt ones below refuses it** (ruled 2026-10-26). Indexdata on some data blobs and not others, in
  either order, is refused with the typed missing-indexdata error
  (`ErrorKind::MissingIndexdata` with `partial`), located at the first data
  blob without readable indexdata, and the CLI points at `pbfhogg cat`,
  which indexes every blob. `--force` and `--allow-unindexed` do not lift
  it. This is the command input contract, not a judgement of whether a path
  could cope: many paths decode a blob that lacks indexdata and would give
  the wholly indexed file's output (`time-filter`, `tags-filter
  --invert-match` and `--distrust-metadata` consult no indexdata at all;
  ordinary `export` consults only kind claims and decodes every blob that has none),
  and they refuse all the same, so that a command never accepts the file on
  one path, option or input size and refuses it on another. The earlier
  rule, that a refusal was owed only where a path could not do without the
  missing indexdata, is retired.
- **The refusal is judged in the one frame walk every reader shares**
  (`read::frame::Frames::refuse_partial_index`). Every command-input read is
  armed by default: `Frames::of_input`, hence every `HeaderWalker` and every
  classify schedule walk, and `BlobReader::open_in`, hence every
  `ElementReader::open_in` and the pipelined reader on every iteration
  method. A frame is judged once complete, so a payload truncated on the
  frame that shows the mixture is the truncation error, and the
  observation precedes any blob filter (a blob a kind, tag or bbox filter
  skips still counts). An armed walk parses indexdata to observe it even
  where its caller does not keep it. Indexdata present but unreadable, or that
  no blob can be true to,
  counts as absent, here and in `ErrorKind::MissingIndexdata`. `check --index`
  is the one that tells them apart: it reports the first as malformed and the
  second by what is false in it, and
  neither as missing its indexdata as well. A move of the walk (`reposition`) restarts the
  observation; each input of a multi-input command is judged alone. The
  public library constructors (`BlobReader::new`, `new_named`,
  `from_path`, `open`, `ElementReader::new`, `from_path`, and the like) are
  not armed: pbfhogg as a library reads any file, and the library
  harness's `decode-*` and `encode-*` scenarios read through them on
  purpose.
- **Exempt, each at its call site with its reason**: `cat` in every mode,
  the remedy (plain `cat` indexes every blob that lacks indexdata, `--type`
  decodes such a blob and filters its actual elements, `--dedupe`'s first
  pass scans its IDs and tag keys, `--clean` schedules and decodes every
  blob whatever its indexdata, `--reindex` rescans every blob); `sort
  --distrust-metadata`, the other remedy, whose first pass scans every blob
  whatever it carries; `check --index`, the verifier, which
  reports the file as a violation (exit 1); and `inspect`'s descriptions
  (the default index-only scan, which falls back to a full decode at the
  first unindexed blob, `--extended` and `--show`; in the library,
  `summarize_blob_indexes` gives no summary of such a file and `summarize`
  decodes it). `check --ids`,
  `--refs` and `--locations` are not exempt: their walks stay armed and
  compute nothing over the mixture, but `check` answers "is this file
  right?", so the refusal becomes the check's stopped outcome (exit 1, the
  other selected checks still run and print, `--index` included, and a
  `Note:` names `pbfhogg cat`) rather than ending the run (exit 2). This is
  a policy verdict, not a proof of a false claim: a blob no index can
  describe (empty, or mixed kinds) carrying no indexdata among indexed ones
  stops them, and `check --index` reports it too. `inspect --nodes` and
  `inspect tags` are not descriptions of the file but analyses of its
  elements, and refuse. Probes that look at the front of a file only are
  not reads of it and are not armed: the first-blob gate, whose command's
  read then judges the whole file.
- **Which refusal comes first depends on the order.** With the first data
  blob indexed, the first-blob gate passes and the partial refusal stops
  the run at the first unindexed blob. With it unindexed, a command with a
  first-blob gate refuses the file as unindexed (the CLI advises `cat` and
  `--force`); under `--force` the run goes on and the partial refusal stops
  it at the first indexed blob, located at the first data blob. `renumber`,
  `add-locations-to-ways --index-type external` and `diff`'s indexed
  block-pair paths refuse any unindexed blob with their own reason, which
  comes first when the first data blob is unindexed; behind an indexed one
  the partial refusal comes first. Each way, the run fails and the advice
  is `pbfhogg cat` first. `crates/cli/tests/cli_input_contract.rs` pins both orders.
- **`cat`'s own refusals** are about way enrichments the header already
  declared and a re-encode would break. `--type` refuses an unindexed blob
  that yields ways behind an indexed first blob, as a partially indexed file,
  for which plain `cat` is the remedy. Plain `cat` indexes a blob that one
  index describes under its own header, every field but indexdata and tagdata
  kept, so it drops no way enrichment there. It refuses, as `NotIndexable`, a way in an unindexed block no single
  index describes under a declared `WayMembers-v1`, or one carrying pins under
  a declared `SharedNodePins-v1`. `--dedupe` declares its output from what it
  writes, so it refuses neither. Both refuse, as `UnlocatedWay`, a way they have
  to encode anew that has refs and no locations, if every input declares
  `LocationsOnWays`. The first-blob probes of `cat` decide only
  whether `--type` or `--dedupe` needs `--force` and, for `--type` under a
  declared way enrichment, which way declaration the output header makes.
- **What a command does with a wholly unindexed file** - refuse and offer
  `--force`, refuse with no escape, fall back, or verify - is per command.
  The user-facing statement is the "Proceeding without indexdata" section
  of the [CLI reference](../docs/cli/commands.md#proceeding-without-indexdata);
  the outcome of every command
  line on an unindexed file, and on a partially indexed one in either
  order, is pinned by the tables in `crates/cli/tests/cli_input_contract.rs`. A
  change to any outcome moves a row there. `renumber` has no `--force` and
  `add-locations-to-ways --index-type external` refuses it at parse time:
  both are deliberate, since neither has an unindexed fallback.
- **Plain `cat`, `cat --dedupe`, `sort` and `apply-changes --force` write
  no partially indexed file**, which every other pbfhogg command would
  refuse. All index every blob they write from an unindexed input: an
  untouched blob keeps its compressed payload under a header carrying
  indexdata scanned from it (and, from `cat` in every mode and `sort`, its
  scanned tag keys), a blob no single index describes is re-encoded into
  single-kind blocks, and one holding no element is dropped. `apply-changes`
  refuses, as `NotIndexable`, a blob whose elements span more than one kind, since
  it puts changes in type order between blobs of one kind; plain `cat` splits it in element order (input order,
  except that a group carrying several element fields is read dense nodes,
  plain nodes, ways, relations, whatever its field order), and the merge
  engine behind `cat --dedupe` and `sort` merges each kind's share of it
  into type order.
- **`sort` does not copy indexdata it has found false.** Under a header
  that does not claim `Sort.Type_then_ID` it scans every blob, indexed ones
  included, to check their order. A blob whose indexdata disagrees with the
  scan by the `check --index` rule (kind, count or ID range unequal, or a
  bbox not containing the scanned one, or any bbox over a node coordinate
  outside the decimicrodegree range) is copied under indexdata and tag
  keys scanned from its payload, with a `Note:`. Under the sorted claim an
  indexed blob is not scanned, so its indexdata is believed and copied, as
  everywhere else on this page. Tag keys are the exception under the
  unsorted header too: its scan reads them only for a blob with no
  indexdata, so a blob whose indexdata holds is copied under its carried
  tagdata unverified (a per-element cost the scan does not otherwise pay).
  `--distrust-metadata` compares the key set and reframes a blob it
  contradicts.

Current behaviour recorded as such, not as a contract to preserve:

- The walks see headers only, so they cannot tell a blob no index can
  describe (empty, or mixed kinds), which carries no indexdata legitimately,
  from an unindexed one; such a blob among indexed ones is refused (and
  stops `check`'s walking checks). `check --index` can, but reports it all the
  same, as a violation of the file's coverage. Since `cat` (and `sort`, and `cat --dedupe`)
  re-encode such blocks into indexable ones, only a hand-made file has one.
- `inspect --indexed` reports the first-blob probe, so it says yes for a
  partially indexed file whose first data blob is indexed, and no for one
  whose first data blob is not. The report's `Indexed:` line and
  `--get indexed` answer across every data blob, and `--indexed` refuses
  every report flag, so the two answers are never printed together.
- Only `tags-filter`, `inspect` and `sort` have `--distrust-metadata`
  (it does not reach `inspect --nodes` and `tags`, and `check --ids`
  and `check --refs` have none, though the
  library's `measure_node_coordinates`, `count_tags`,
  `check_ids` and `check_references` can be told to
  decode every blob); every
  other command believes the claims with no way to decline them.
