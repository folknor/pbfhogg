# pbfhogg-verify

## Cross-dataset reference cache retention (bygg, 2026-11-28, `2c5dfc74`)

Ran these commands sequentially against the existing cache at the default
20 GiB budget. The order was Denmark seed, Denmark warm, Germany, and
two Denmark returns. Germany has multiple OSCs, so its command names the
successor to the indexed base.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- all --dataset denmark --variant indexed
brokkr run --with pbfhogg pbfhogg-verify -- all --dataset germany --variant indexed --osc-seq 4705
```

All five runs passed all 25 checks. Wall is the verifier's suite time.
Hits and misses count cached artifact placements and publications, not
uncached OPL decodes or decoding summary lookups. Each suite touched
110 distinct artifact keys.

| Run | Run ID | Wall | Hits / misses | Logical GB touched | Logical GB retained |
|---|---|---:|---:|---:|---:|
| Denmark seed | `1795896987-217-228249769d4171e2` | 3m57s | 112 / 5 | 6.74 | 21.13 |
| Denmark warm | `1795897231-94-5f2e8fcd5088fa99` | 3m30s | 117 / 0 | 6.74 | 21.13 |
| Germany | `1795897446-92-0d879d8cf0eedd7a` | 66m20s | 67 / 50 | 68.30 | 21.47 |
| Denmark return 1 | `1795901435-93-183dc78dc493b9c0` | 4m29s | 100 / 17 | 6.74 | 21.11 |
| Denmark return 2 | `1795901712-94-56b0d37ab0f059c6` | 3m25s | 117 / 0 | 6.74 | 21.11 |

The observer read the manifests and watched cache staging, publication,
`used` writes and eviction with inotify. The per-key intervals below run
from staging creation through publication on a miss and through staging
removal on a hit. They include identity and publication/placement work,
and agree with the verifier's rounded per-tool step totals. Artifact
sizes are the summed manifest sizes.

Germany evicted 26 keys and 53.57 GB in total, including 17 keys and 6.61 GB
from the warm Denmark suite. The first return published exactly those 17
keys again in 65.18 s, versus 54 ms for their corresponding warm hits and
59 s of extra suite wall. All were hits on the second return. Two Germany
artifacts totaling 6.98 GB were evicted when the first return finished.

| Evicted Denmark artifact | Key prefix | Logical bytes | Warm hit (ms) | Recompute (s) |
|---|---|---:|---:|---:|
| renumber | `565738fa4a` | 461802860 | 0.37 | 7.62 |
| add-locations-to-ways | `42995af5d0` | 504419643 | 0.13 | 7.57 |
| apply-changes -l | `8af239d54e` | 760410518 | 0.55 | 5.73 |
| tags-filter | `07692e4799` | 483040756 | 0.15 | 5.68 |
| cat-dedupe complement | `b6ec6ca434` | 476087854 | 0.08 | 4.60 |
| derive osmium roundtrip | `bc3ddcef62` | 483176812 | 1.08 | 4.58 |
| apply-changes | `6f356d68e0` | 483176812 | 0.54 | 4.49 |
| derive cross-roundtrip | `f4db0f8e28` | 483176773 | 0.52 | 4.47 |
| removeid | `75479ab417` | 483129902 | 0.32 | 4.43 |
| removeid | `e4a4ef577e` | 483129066 | 0.32 | 4.36 |
| geocode tags-filter | `d2e3530462` | 139578193 | 0.29 | 3.01 |
| extract | `ab6bfdf1bb` | 30354550 | 0.18 | 2.05 |
| extract | `b7ecf2ff36` | 29489833 | 0.26 | 1.73 |
| extract | `96da8f6be3` | 21703599 | 0.17 | 1.70 |
| geocode add-locations-to-ways | `21eaa743f1` | 1236560848 | 48.62 | 1.26 |
| extract | `6038767110` | 29268977 | 0.34 | 0.99 |
| extract | `68d6050a19` | 21396922 | 0.24 | 0.92 |

Geocode went from 5.8 s to 9.9 s and back to 5.8 s. Two of its four
references missed, costing 4.27 s. The crossover does not explain the
historical multi-minute spread. Germany's sort and cat spent 2m32s
decoding OPL, and its repack and degrade also spent minutes decoding or
walking OPL. Artifact retention affects none of those reads. The 20 GiB
budget is applied after the references are used, so changing the ranking
would not address Germany's in-run peak.

### Policy replay

Replayed the observed accesses and logical sizes from the initial
manifests. The recency replay reproduced all five measured retention sets.
Counterfactuals used the same requests and end-of-suite budget. They
ranked by duration per byte, learning the duration when a miss with an
observed price occurred. Entries with unknown costs received zero cost
credit and recency broke ties. Unpriced misses are shown separately.
Reported costs are the sum of priced miss durations less observed hit
durations, not measured suite walls.

| Replay policy | Germany additional misses vs recency | Denmark return 1 priced cost | Denmark return 1 unpriced misses | Denmark return 2 misses |
|---|---:|---:|---:|---:|
| Recency | 0 | 65.18 s | 0 | 0 |
| GreedyDual-Size, evict lowest credit to fit | 23 unpriced | 52.96 s | 92 | 93 |
| Cost density with access decay, half-life 128 accesses | 0 | 33.77 s | 0 | 0 |
| Cost density with wall decay, half-life 5 min | 0 | 54.62 s | 1 | 0 |
| Cost density with wall decay, half-life 15 min | 0 | 54.62 s | 1 | 1 |
| Cost density with wall decay, half-life 30 min | 0 | 49.95 s | 2 | 1 |
| Cost density with wall decay, half-life 60 min | 0 | 33.77 s | 0 | 0 |

Access decay kept the current newest-first fill rule with score replacing
recency as the primary order. Half-lives of 64, 128 and 256 accesses gave
the same first-return estimate. Giving GreedyDual-Size the later Denmark
miss prices in advance saved 35.9 s of known first-return cost, but still
lost Germany hits when bootstrapping from the existing cache. Changing the
fallback price changed which warm Denmark hits it lost.

A synthetic next Germany and Denmark cycle reused the recorded requests.
The 128-access policy had 365.6 s and 26.4 s of priced misses versus
425.2 s and 65.2 s for LRU. It also had one unpriced miss on each run.
The 60 min wall-clock policy agreed on Germany's priced cost, but the
next Denmark replay had 11 unpriced misses. The synthetic repeats reuse
the original run's request times and omit costs for keys never rebuilt
in the measurement. They do not establish a repeatable wall-time gain.

**Deferred.** The crossover demonstrates an expensive eviction and the
access-aged replay supplies a candidate. The verifier currently persists
mtime, with neither recompute cost nor an access sequence. Choose a
migration and price the displaced warm keys on repeated cross-dataset
traces before replacing recency. Wall-clock decay alone was sensitive to
the half-life and to the duration of checks unrelated to retention.

## Field-policies comparison reuse (bygg, 2026-11-28, against `fe9a7199`)

**Declined.** Warm wall time stayed within noise, so the code is shelved in
`stashed-perf-082-field-policies-reuse.patch`.

Two `field-policies --dataset denmark --variant indexed` runs on HEAD
`fe9a7199`, followed by two on the working tree with scoped base decode
retention and one merge per ordered pair and policy. Both getid derivations,
sort and add-locations-to-ways were reference-cache hits in every run.

| Tree | Run ID | PASS wall | `osmium cat` | `opl merge` | Cached `osmium getid` |
|---|---|---:|---:|---:|---:|
| HEAD | `1795883564-90-a58d954999d2162e` | 248 ms | 174 ms (77) | 12 ms (60) | 29 ms (2) |
| HEAD | `1795883570-90-4d9b68aded543270` | 245 ms | 175 ms (77) | 13 ms (60) | 25 ms (2) |
| Working tree | `1795883684-129-d0734416103ab4a6` | 241 ms | 175 ms (77) | 11 ms (45) | 24 ms (2) |
| Working tree | `1795883686-90-3b2405cce9aa389b` | 240 ms | 175 ms (77) | 11 ms (45) | 24 ms (2) |

The 15 saved merges are one repeated FULL walk for each of the 13
one-field edits and one repeated NO_LOCATIONS walk in each declaration
direction. The existing idle store already held the slice's decodings on
this workload, so explicit retention saved zero launches. The 77 launches
include the fixture writes and independent literal decodes. The warm wall
difference was about 2.4 %. The warm check takes about 0.25 s. On a cold
reference cache, slice acquisition requires two whole-input `osmium getid`
runs whose results are cached across invocations.

## Ordered sort, shared cat views and selection checks (bygg, working tree on `5973bfc4`)

- Sort uses the verifier's decoding of the input as the expected sequence
  after proving strict kind and ID order and that the plain PBF roundtrip
  preserves the compared fields. Disorder, repeated IDs, `visible=false`
  records and dense regroupings that could overflow an ID delta go through
  osmium multipass sort. Osmium's plain PBF writer omits `visible=false`
  records.
- Cat derives the node, way and relation views from one scan and still uses
  an osmium-written PBF to check the header. Reencode already partitioned
  the kinds in one scan. The change there strengthens the test.
- Getid counts invert results during the comparison pass and derives the
  `-t` expectation from one osmium closure. Check-refs takes the ways-only
  count from the `-r` report when usable and runs the ways-only reference
  otherwise. Inspect-tags counts both scopes in one XML scan. Check-ids
  shares one ID projection per case between plain and `--full`. The stripped
  case reuses the base projection when header features and payload bytes
  match.
- Getparents retains separate requests because the node request depends on
  the selected way and each request has its own add-self semantics.
  Tags-filter retains separate scans because a shared scan would have to
  preserve membership, dependency closure and pruning for each expression.

Denmark `verify all`:

| Check | Cold derivations on `5973bfc4` working tree (bygg, run `1795791061`) | Warm on `5973bfc4` working tree (bygg, run `1795791304`) |
|---|---|---|
| Suite | 3m54s, 25 of 25 PASS | 3m39s, 25 of 25 PASS |
| `cat` | 4.1 s | 0.2 s |
| `inspect-tags` | 4.7 s | 0.2 s |
| `sort` | 6.8 s | 0.2 s |

Warm verdict: neutral. The previous warm run on the `5a8af88b` working tree
(bygg, run `1795788522`) also took 3m39s. The cold path avoids the osmium
multipass sort and kind-filtered cats on this input, and skips the fifth
getid decode. The cold wall-time saving against the old code is unmeasured.

## Shared producers and extract comparison reuse (bygg, `5a8af88b` working trees)

The run-local single-flight memo keys shared pbfhogg producers by executable
digest, canonical argv with input identities, and I/O mode. The harness
replays the read-only artifact, exit status and exact stderr. Buffered and
direct I/O runs have separate keys, and check-ids builds the fixture it
mutates privately. The suite groups check-ids, repack, degrade, apply-changes,
diff and diff --format osc so they can reuse shared prerequisites.

One ordered walk over pbfhogg simple, osmium simple and osmium complete-ways
settles simple relations and collects present members. This removes the
`osmium removeid` and relation-only `osmium cat` runs. Multi-extract reuses its
sequential decodings across the order check and config comparisons.

Denmark `verify all` on bygg, with a warm reference cache and one run per arm.
The previous tree was `5a8af88b` plus the round-six experiments. The new arm
was the working tree on `5a8af88b` with both verifier changes.

| Check | Previous tree on `5a8af88b` (bygg, run `1795782681`) | New tree on `5a8af88b` (bygg, run `1795788522`) |
|---|---|---|
| Suite | 4m06s, 25 of 25 PASS | 3m39s, 25 of 25 PASS |
| `getid-removeid` | 10.2 s | 0.8 s |
| `diff --format osc` | 21.5 s | 11.7 s |
| `extract` | 2.4 s | 2.1 s |
| `sort` | 8.1 s | 0.4 s |

The previous run had an uncached osmium sort. Reference cache reuse accounts
for the sort difference. The suite walls include that cache effect and the
pair does not isolate the effect of either verifier change.

## Frame audit reuse and cold equality scans (bygg, 2026-11-26, `876d9dd7` against `6808a7c1`)

Frame audits are reused per file identity within a run, and a cold
whole-stream equality case decides from the decoding summary, merging
only on mismatch. Denmark, the same pbfhogg binary on both arms; cold
arms pass `--fresh-reference` (verifier cache bypassed, page cache left
alone):

| Check | `876d9dd7` | `6808a7c1` |
|---|---|---|
| `degrade` cold | 1m12s (osmium cat 27.8 s, merge 15.5 s) | 1m11s (merge 12.5 s, summary scan 1.5 s) |
| `repack` cold | 54.8 s (merge 12.4 s) | 48.4 s (summary scan 6.1 s, no merge) |
| `degrade` warm | 41.5 s | 41.6 s |

Repack cold about 12 % faster; degrade's drop and unsort cases still
merge, so its cold wall barely moves. Cold runs are now dominated by
osmium `cat` itself (27.8 s of degrade's 71 s). Warm is unchanged, as
expected: warm runs were already decided from stored summaries.

## Shared expected file and the pooled frame reader (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Degrade and repack share one expected file per run and reuse input
claims, warm drop cases inflate once, and the frame reader uses one open
file with pooled inflation. Denmark, warm cache, the same pbfhogg binary
on both arms (`brokkr run --commit 1361533e` builds only the verifier):

| Check | `1361533e` | `da1f1a55` |
|---|---|---|
| `degrade` | 56.4 s | 40.4 s, 41.9 s |
| `repack` | 32.5 s | 22.2 s, 22.2 s |

About 27 % and 32 % faster. A full denmark `verify all` on `da1f1a55`
ran 6m24s, 25 of 25 PASS; its step walls put osmium `cat` and the OPL
merge as the largest costs of the slowest checks (cold degrade: osmium
cat 18.4 s, merge 16.3 s of 59.5 s).

Wall time of the real-data cross-validation checks (`brokkr run --with
pbfhogg pbfhogg-verify -- CHECK --dataset denmark`), read from each check's
PASS line: the check wall and its step walls. All cells below are denmark on
plantasjen, one run per cell, interleaved, the tree switched only while no
brokkr command was queued.

## Current baselines

### apply-changes: expected stream projected, never written

A = cb4fd54d, B = the change that stopped writing `expected.opl`, decides
the comparison from the output's stored decoding summary, decodes a cold
order check under the comparison's policy and drops the informational
`osmium fileinfo`. Warm summaries (one B warm-up, 12.9 s, not counted),
order B, A, A, B:

- Check wall B 12.8 / A 25.1 / A 24.7 / B 12.8 s, about -49 % in both pairs.
- B: `opl expected projection` 5.8-5.9 s, `osmium cat` 5.8-5.9 s (2 runs,
  the OSC and osmium's output), no merge. A: `osmium cat` 11.5-11.8 s
  (3 runs, pbfhogg's output decoded too), `opl merge` 5.5-5.7 s, the
  untimed `expected.opl` write in the remainder, `osmium fileinfo` cached
  0.4 s.
- Verdict: pays. A changed or cold output still decodes and merges, against
  a second pass over the pinned osmium decoding.
- B under `--fresh-reference` (no summaries, every reference run made, one
  cell, not paired): PASS 42.6 s, `osmium cat` 12.0 s (3 runs: the order
  check's decode of pbfhogg's output under the comparison's policy is the
  one the merge reuses), `opl merge` 12.5 s, `opl expected projection`
  5.9 s, `opl order scan` 2.9 s, `osmium apply-changes` 7.1 s. The merge
  reads the projection through a reader that re-splits its records, which
  likely accounts for the merge being slower than A's file merge; the cold
  path was not A/B-measured.

### diff --format osc: both derives in one launch group

A = cefb81c6, B = cefb81c6 plus the change that strips both inputs as one
group, then runs the indexed and unindexed `diff --format osc` together,
holding the strips' and the unindexed derive's outcome to the parity
verdict, and drops the informational `osmium fileinfo`. Warm summaries
(one B warm-up, 17.6 s, not counted), order B, A, A, B:

- Check wall B 17.5 / A 18.3 / A 18.3 / B 17.3 s, -4.4 and -5.5 %.
- `pbfhogg diff` (2 runs) 15.3-15.5 s against 16.2-16.3 s: the unindexed
  derive is most of it, so the overlap hides only the indexed derive's
  second or two. The earlier estimate of "up to about 8 s" assumed the
  two derives took about equal time; they do not.
- A first shape, grouping the strips with the indexed derive and the
  unindexed derive with pbfhogg's roundtrip apply (under 1 s), measured
  B 18.2 / A 19.4 / A 18.3 s against the same A: within noise, not landed.
- Verdict: pays, modestly.

### degrade: drop and unsort cases decided from predicted streams

A = bdf10df4, B = bdf10df4 plus the change that holds a warm drop or
unsort output's stored summary to a predicted stream (the expected file
with the documented swap, or less the records the output's blobs do not
hold), on plantasjen, denmark, warm summaries, order B, A, B (B measured
uncommitted):

- Check wall B 1m17s / A 1m55s / B 1m13s, about -35 %.
- A: `opl merge` 33.0 s (4 runs), `osmium cat` 29.9 s (5 runs). B: no
  merge, `osmium cat` 6.3 / 5.8 s (the input only). `pbfhogg degrade`
  19.7-22.2 s on both arms is now most of the check.
- `verify repack` on B (its cases take the unchanged prediction): 46.8 s,
  in line with the 43-45 s recorded when its summaries landed.
- Verdict: pays. A cold run still decodes and merges every case.

### renumber: paired walk decided from canonical readings

A = 8cf241db, B = 8cf241db plus the change that stores each output's
canonical reading after a passing walk and decides a later run from two
of them, on plantasjen, denmark, warm plain summaries, B measured
uncommitted:

- Where the time went before: with the attribution closure replaced by
  a no-op, A's `opl merge` was 10.3 s against 8.7 s with it, so the
  record-by-record proof costs nothing measurable; the merge is the pair
  loop over two OPL decodings of about 59 million records each.
- Cold readings (removed before each B cell), order B, A, A, B: check
  wall 27.0 / 22.0 / 22.4 / 27.0 s; `opl merge` 18.5 / 13.6 / 13.8 /
  18.4 s. Building both readings costs about 4.8 s, paid whenever a
  reading is missing: an output's bytes changed, or the reading was
  never stored or was evicted.
- Warm readings: B 1.5 / 1.7 s, against A's 22.0-22.4 s: no decode, no
  merge; `pbfhogg renumber` (1.2-1.3 s) is the check. pbfhogg's denmark
  output is byte-stable across runs, so its keys repeat.
- The stored readings counted 441 node, 32943 way and 706 relation
  orphans, the walk's own figures.
- Verdict: pays.

### add-locations-to-ways: reference order read under the comparison's policy

A = 6ced6dd4, B = 6ced6dd4 plus the change that decodes the reference
for its order verdict under the policy its comparison reads (inline
coordinates when the reference declares them), on bygg, denmark, B
measured uncommitted, one cell per arm:

- Stored summaries removed before each cell, ordinary run: A 9.3 s
  (`osmium cat` 2.4 s, 3 runs; `opl merge` 1.1 s), B 8.4 s (`osmium cat`
  2.2 s, 2 runs; no merge: the reference summary the order scan publishes
  lets each engine comparison decide from one scanned side).
- `--fresh-reference` (summaries off): 20.4 s on both arms. One decode
  fewer, but the sparse decode no longer shares a launch group with the
  reference's, so the wall does not move.
- Warm summaries: 5.0-5.1 s on both, no decode.
- Verdict: pays on the cold-summary path; neutral elsewhere. Engine
  parity by transitivity was not built: with summaries live the parity
  is already decided from the engines' summaries.

### geocode: one launch group for both builds, borrowed model parse

A = 6ced6dd4 with step labels added, B = A plus the build group and the
borrowed-line OPL parse, on bygg, denmark, warm reference cache, B
measured uncommitted:

- A 5.2 s: `geocode model` 2.7 s (parse and finish of a 1.24 GB OPL),
  `pbfhogg build-geocode-index` 1.6 s (2 runs), `geocode-query` 0.29 s,
  `admin model` 0.27 s, `query draw` 0.086 s, `admin judge` 0.086 s
  (both bands).
- B 4.3-4.4 s: `geocode model` 2.4 s (2.1 s parse and 0.33 s
  interpolation resolve, timed apart in one cell), builds 1.0 s; the rest
  unchanged; the same 1727 queries.
- Cold reference (`--fresh-reference`, A): 11.3 s, adding `osmium
  tags-filter` 4.6 s and `osmium add-locations-to-ways` 1.1 s.
- Verdict: pays. The witness loop and admin polygon scan cost under a
  tenth of a second each and were left alone.

## History

### Launch groups (2026-11-21)

Concurrent child launches, built in two steps.

Step 1, barrier-settled launch groups and concurrent OPL decodes in one
comparison (16e70d27). A = 4f484d00, B = 16e70d27:

- `sort`, order BA, AB, BA: B 13.1 / A 18.1, A 18.1 / B 13.0,
  B 13.0 / A 17.9 s, -27 to -28 % in every pair. `osmium cat` (2 runs)
  7.0-7.1 s against 11.7-11.9 s; `opl merge`, `pbfhogg sort` and the cached
  `osmium sort` unchanged.
- `cat-dedupe`, order A, B, A, B: totals 2m55 / 2m50 / 2m50 / 2m44, with
  `osmium cat` (11 runs) 45.1-45.4 s against 40.7-40.8 s. Its one two-miss
  comparison is a small share of its decodes, so this is a mixed workload,
  not evidence either way; the third cell's arm was inferred, not proven.

Step 2, pbfhogg runs as launch groups (cb4fd54d), at most
`tunables::PBFHOGG_GROUP` members. A = e6207da8, B = cb4fd54d uncommitted,
warm summaries, order B, A, A, B:

- `diff`: B 32.9 / A 47.5 / A 47.5 / B 32.8 s, about -31 %. `pbfhogg diff`
  (4 runs) 19.1 s against 33.4-33.5 s.
- `cat --dedupe`: B 41.3 / A 1m21 / A 1m21 / B 41.5 s, about -49 %.
  `pbfhogg cat` (6 runs) 23.5 s against 1m3s.

Refused, no saving to win:

- Grouping cached reference runs: each cached run takes under 0.6 s
  (denmark `verify all` at 0e07dcd6), so overlapping them saves nothing
  measurable.
- A per-launch subreaper shim, so that one launch's result can be consumed
  while an unrelated sibling still runs: only geocode's chains need that,
  and its whole check is short (the denmark cells under Current baselines,
  "geocode: one launch group for both builds", run 4.3-5.2 s warm and
  11.3 s with a cold reference).
- pbfhogg groups in getparents, check-ids, extract, tags-filter,
  inspect-tags and check-refs: each run takes a second or two at most.
