# Inspect

## The report as two operations, and a checked box (bygg, 2026-12-26, against `49de1ebd`)

```sh
brokkr bench --rounds 6 --commit 49de1ebd --commit VARIANT file-info --dataset germany --mode extended --cache warm
brokkr bench --rounds 6 --commit 49de1ebd --commit VARIANT file-info --dataset germany --mode metadata --cache warm
```

`VARIANT` is the commit that added this section, measured before the section was
written. The decode takes the box around the nodes from the lowest and highest raw
coordinate of each blob, where it scaled every coordinate, and refuses one that does
not fit. It collects by a set of flags in place of one need. The index-only walk
checks the sum of the claimed counts and always keeps the ID ranges. Medians of the
measured calls:

| Mode | `49de1ebd` | Variant | Faster | Paired difference | Invocation |
|---|---:|---:|---|---:|---|
| `extended` | 1429.4 ms | 1403.2 ms | 6 of 6 | -21.8 ms | `bc707b5592aa44a29c149c1f50b527df` |
| `metadata` (index-only) | 47.3 ms | 48.7 ms | 2 of 6 | +0.04 ms | `657c91e2b75d45d3a5c973bc80ac96cb` |

The first is a small gain, the second no difference. `--locations` and the keys of
`--get` were not measured. `--get data.has_negative_ids` now reads all IDs of a blob
where it stopped at the first negative one.

## inspect --nodes refuses a coordinate that does not fit (bygg, 2026-12-26, against `828b0174`)

```sh
brokkr bench --rounds 6 --commit 828b0174 --commit VARIANT file-info --dataset germany --mode nodes --cache warm
```

`VARIANT` is the commit that added this section, measured before the section was
written. Each worker now tracks the lowest and highest raw `i64` value of each
axis in a blob, to refuse a coordinate that does not fit an `i32`, and takes the
reported range from the 128-value blocks instead of tracking it for each node.
Child walls, warm:

| Arm | Round 1 to 6 | Median |
|---|---|---:|
| `828b0174` | 550, 567, 557, 565, 564, 562 ms | 563.6 ms |
| Variant | 537, 548, 554, 553, 547, 547 ms | 548.1 ms |

Faster in 6 of 6, by 13.9 ms in the median pair (invocation
`cf79043c460e4c22b88ad765f4c146e1`). Germany holds packed nodes. Input with plain
nodes was not measured: their raw coordinates take 16 bytes of scratch each where
the scaled ones took 8.

On Denmark the node count and the four ends of the ranges equal those of
`osmium fileinfo -e`.

## Index-only inspect probes beside its helpers (bygg, 2026-12-07, against `087cadf9`)

Index-only `inspect` with no dense windows or advice in its header walk, and
helpers reading ahead. Matched `--rounds 4`, cold: Germany 429 ms to 294 ms
(invocation `236b68cd`), Europe 3,222 ms to 1,861 ms (`3b2ee230`), both faster
in 4 of 4. Fully cached Germany is level, at 55.8 ms against 54.7 ms
(`1c99c1db`). The
full record and the device reads are in `read-pipeline.md`, "Header windows
off beside the helpers".

## inspect --show finds a node without building the others (bygg, 2026-12-04, worktree on `2bf138c7`)

On an unindexed file the lookup decodes every block and built every element, metadata
included, until one matched. It now walks the node columns and builds only the match,
and for ways and relations it walks only the requested kind.

```sh
brokkr run pbfhogg -- inspect --show n999999999999 data/germany-20260224-seq4704.osm.pbf
```

A miss over the whole file took 29.7 and 29.8 s before and 22.1 s after, single warm
runs. A way miss took 19.7 s after and was not timed before.

## Shard lock deferral and partition owners (bygg, 2026-11-30, against `fec263ac`)

```sh
brokkr bench --iterations 1 [--commit HEAD] file-info --dataset germany --mode tags --expr '*=*' --warm-inputs yes
brokkr bench --iterations 1 [--commit HEAD] file-info --dataset germany --mode tags --warm-inputs yes
```

A is HEAD at `fec263ac`, built clean through `--commit HEAD`; it has no
wait counter. Every other arm ran from the working tree and was interleaved
one cell at a time with A. Cold cells evicted the indexed Germany input
with `scripts/evict_page_cache.py` before each cell. Walls are child walls.
`tags_count_shard_lock_wait_ns` sums the time workers spent blocked on a
shard lock a peer held, timed only after a failed `try_lock`. The owner
arms report `tags_count_owner_send_wait_ns` instead, the time workers spent
blocked on a full owner queue.

| Arm | What changed | Warm `*=*` child walls | Wait |
|---|---|---|---|
| A | HEAD | 1,409, 1,419, 1,421, 1,423, 1,431, 1,439, 1,449 ms, then 1,433, 1,434, 1,437, 1,434 ms | not counted |
| Counter only | HEAD plus the shard lock wait counter | 1,434 ms, one cell | shard lock 3.10 s |
| Retry rounds | Pass over held shards and retry them in rounds; block only when a round merges nothing | 1,378, 1,383, 1,397, 1,400, 1,418, 1,421 ms | shard lock 1.34 s (one cell) |
| Retry rounds, 1024 shards | As above with `TAGS_COUNT_SHARD_BITS = 10` | 1,411 ms, one cell | shard lock 0.41 s |
| Owners, 8 | 8 owner threads hold the shards; 32 workers copy rows into 4,096-row batches, queue depth 4 | 1,404 ms, one cell | owner queue 1.57 s |
| Owners, 16 | As above with 16 owners | 1,376, 1,385, 1,389, 1,389 ms | owner queue 0.96 s (one cell) |
| Owners, 16, `--jobs 24` | 24 workers | 1,442 ms, one cell | owner queue 0.44 s |
| Owners, 16, `--jobs 16` | 16 workers | about 2.0 s, one cell | - |
| Kept | Pass over held shards, then one blocking pass; wait summed per blob outside the locks | 1,388, 1,391, 1,394, 1,389 ms, paired with A's last four | shard lock 1.31-1.43 s |

Runs: A `8e04fc3d`, `cdf4f941`, `9d973c72`, `ad6308c3`, `2aaa1084` (the
working tree held only the unused owner file), `204e8299`, `1dee59df`,
`d15adf29`, `48fe4f9b`, `a177204d`, `594c252e`. Counter only `a19e192b`.
Retry rounds `f4cc9f44`, `a54c073c`, `a7b9a12c`, `881320e4`, `a386a18f`,
`48f60f2c`; wait from `d501494f`. 1024 shards `3b301599`. Owners, 8
`5d6048f9`; 16 `a14bc7dc`, `d99e7358`, `9c88ee30`, `f10c6691`; `--jobs 24`
`601fac00`; `--jobs 16` `eaa77c4f`. Kept `de4850db`, `648f3d8b`,
`e259abc4`, `e9671eac`.

Keep the pass-over with one blocking pass. As shipped, it ran 3.0-3.1%
faster than A in each of four matched warm pairs. Rows stay borrowed from
the validated block. It adds no threads; its only new scratch is the list
of passed-over runs, at most one per shard. The cold and key-counting cells
tested the retry-round variant, not the shipped shape. Cold `*=*` against A
gave 1,659/1,657 and 1,665/1,649 ms (`da00b5b0`, `982e8a41`, `b1843801`,
`4f3028ca`). Key counting with no expression gave 1,042/1,039 and
1,033/1,047 ms (`95063b54`, `43066ace`, `2d052573`, `89acad9c`), no clear
difference, with 1-27 ms of shard wait.

Two observations, not a causal estimate. The shipped merge waited 54-58%
less than the counter-only cell and its wall fell about 3%. The one
1024-shard cell waited 87% less than the counter-only cell and showed no
wall gain over the retry-round cells.

Partition owners are declined as built. With 16 owners the wall measured
within about 1% of the pass-over arms. That took a copy of every row, 16
more threads and about 60 MB more peak anonymous memory. The pool's
descriptor-receiver lock wait rose from about 0.15 to 2.93 thread-seconds
in that cell, with 48 threads on 32 cores. With 8 owners, workers blocked
on full owner queues. Giving fewer decode workers to the 16 owners
increased wall.

This closes the copied-batch handoff on warm Germany `*=*`, not ownership
as a mechanism. A bounded per-worker cache of recurring rows, flushed in
shard batches, could remove shared-table updates for hot rows. The
owners' result says nothing about its ceiling. Its first question is how
often rows recur within a bounded per-worker window.

## Streaming kind-pruned node statistics and tag counts (bygg, 2026-11-30, against `79284838`)

```sh
brokkr bench --iterations 1 --commit HEAD file-info --dataset germany --mode nodes
brokkr bench --iterations 1 file-info --dataset germany --mode nodes
brokkr bench --iterations 1 [--commit HEAD] file-info --dataset germany --mode tags --type way
brokkr bench --iterations 1 [--commit HEAD] file-info --dataset germany --mode tags --type relation
```

A is HEAD at `79284838`, which built a completed kind-pruned schedule for
indexed node statistics and for tag counts with a kind or tag blob filter.
B streams the same selection from the header walk into the accumulate
pool. Before each cold cell `scripts/evict_page_cache.py` applied
file-scoped `POSIX_FADV_DONTNEED` to the indexed Germany input; the warm
pair used `--warm-inputs yes`. Walls are child walls.

| Workload | Cache | A | B | Change | Runs (A, B) |
|---|---|---:|---:|---:|---|
| nodes | Cold | 1.730 s | 1.293 s | -25.3% | `6cb2d3bd`, `1fcb077d` |
| nodes | Cold | 1.727 s | 1.292 s | -25.2% | `493f1a57`, `31704588` |
| nodes | Warm | 1.468 s | 0.660 s | -55.0% | `69803534`, `7f9f6cfe` |
| tags, ways | Cold | 1.888 s | 1.459 s | -22.7% | `e78ab668`, `45998f22` |
| tags, relations | Cold | 1.277 s | 1.275 s | -0.2% | `fc14fc89`, `445f9e03` |

Keep. Node statistics start on the first node blob instead of after the
whole walk. Way tag counts gain as much, since the way blobs sit before
the relation tail the walk still has to cross. Relation counts can start
only at the end of the file, so the walk is the same either way and the
loss of the completed route's payload `WILLNEED` advice did not show. The
warm node delta was not investigated further; it does not regress. The
Denmark `inspect-tags` verifier passed for every kind and for ways alone.

## Streaming unfiltered tag counts (bygg, 2026-11-29, against `60b8230c`)

```sh
brokkr bench --iterations 1 --commit HEAD file-info --dataset germany --variant indexed --mode tags
brokkr bench --iterations 1 file-info --dataset germany --variant indexed --mode tags
```

A is local HEAD at `60b8230c`. B feeds the same accumulate pool from the
header walker when the plan has no blob filter. Before each cold cell
Python opened the exact Germany input read-only and applied file-scoped
`POSIX_FADV_DONTNEED`. The warm pair added `--warm-inputs yes` to both
commands, so Brokkr checked full residency under the lock before each
child. The table reports child walls.

| Cache | Arm | Child wall | `SCHEDULE_SCAN_LOOP` | `TAGSCOUNT` | Run |
|---|---|---:|---:|---:|---|
| Cold 1 | A | 2.303 s | 1.261 s | 2.300 s | `ef118ae3` |
| Cold 1 | B | 1.514 s | 1.470 s | 1.512 s | `e4bfa6bc` |
| Cold 2 | A | 2.278 s | 1.241 s | 2.275 s | `93adff47` |
| Cold 2 | B | 1.507 s | 1.464 s | 1.505 s | `5b717250` |
| Warm | A | 1.065 s | 30 ms | 1.064 s | `9d0deacc` |
| Warm | B | 1.048 s | 962 ms | 1.046 s | `5cb1aad1` |

Keep streaming. Cold wall fell 34.3% and 33.8%. B's scan span includes
descriptor queue waits while workers decode and merge tag counts into
the sharded table. The first cold walk averaged 0.2 busy cores in A and
20.6 in B, with 1.038 s versus 40 ms in the pool after discovery. The
four cold cells each recorded 308 header cache misses and 77 prefetch
episodes. Both warm cells had zero misses and differed by 1.6% wall.
All cells scheduled 62,461 blobs and counted 31,387 key rows, retaining
zero under the bench's `--min-count 999999999`.

The per-worker scratch and the 16-descriptor dispatch queue remain in
use. Runs with kind or tag blob filters keep their completed schedule
and skip diagnostics. The regression exercises a late partial index
overriding an earlier payload error after workers have started.

`brokkr check` passed with 18,449 tests on rerun. The first pass stopped
when the musl gzip writer test surfaced its injected `ENOSPC` in
`write_all` before reaching `flush`. The indexed Denmark report was
byte-identical to HEAD and to B on raw Denmark, including the count
summary. It contained 5,318 key rows in 111,319 bytes. The Denmark
`inspect-tags` verifier matched osmium for the all-kind and way-only
reports in `1795990892-709-422327b3c19ea1c1`.
[Pipeline contract](../pipeline.md#unordered-pread-accumulation).

## Streaming forced node statistics (bygg, 2026-11-29, against `4f23e216`)

```sh
brokkr bench --iterations 1 --commit HEAD file-info --dataset germany --variant raw --mode nodes --force-nodes yes
brokkr bench --iterations 1 file-info --dataset germany --variant raw --mode nodes --force-nodes yes
```

A is local HEAD at `4f23e216`. B feeds the existing unordered accumulate
pool from the streaming schedule. Before each cold cell Python opened
the exact raw file read-only and applied file-scoped
`POSIX_FADV_DONTNEED`. Before each warm cell a sequential read to
`/dev/null` filled the cache and `fincore` confirmed full residency.

| Order | Cache | Arm | Child wall | `SCHEDULE_SCAN_LOOP` | `NODESTATS` | Run |
|---|---|---|---:|---:|---:|---|
| 1 | Cold | A | 2.334 s | 1.254 s | 2.331 s | `e2e53453` |
| 2 | Cold | B | 1.545 s | 1.507 s | 1.543 s | `3f93b970` |
| 3 | Cold | A | 2.289 s | 1.232 s | 2.285 s | `53e5dbef` |
| 4 | Cold | B | 1.529 s | 1.491 s | 1.527 s | `b0aec3b8` |
| 5 | Warm | A | 1.074 s | 30 ms | 1.072 s | `61c3a702` |
| 6 | Warm | B | 1.017 s | 948 ms | 1.015 s | `ab94b2e5` |

Keep the streaming route. Cold wall fell 33.8% and 33.2%. The B scan
span includes descriptor queue waits while workers read and project
payloads. The first cold walk averaged 0.2 busy cores in A and 19.7 in
B. After discovery the first cold A still spent 1.076 s in the pool,
compared with 35 ms in B. All six cells scheduled 62,461 data blobs.
The cold walks opened 76 prefetch episodes each. The warm walks had
zero header cache misses, and warm wall fell 5.3%.

The 16-descriptor dispatch queue still feeds one accumulator and scratch
state per worker. The partial-index test puts an indexed tail beyond the
queues and an invalid payload near the front, then checks that the late
framing refusal wins and names the first unindexed frame. `brokkr check`
passed with 18,437 tests.

The 966-byte raw Denmark report was byte-identical to HEAD and to the
report from the indexed route. `osmium fileinfo -e -j --no-crc` agreed
on all four coordinate bounds and the count of 52,489,653 nodes. The
Denmark `inspect-tags` verifier also passed on the shared accumulate
pool in `1795988721-209-c6cae14f0d030a45`.
[Pipeline contract](../pipeline.md#unordered-pread-accumulation).

## Cold discovery for dense tag and node scans (bygg, 2026-11-29, `99b31fdb`)

Indexed Germany `file-info --mode tags` without type or expression filters
spent 1.257 s in `SCHEDULE_SCAN_LOOP` (`4468448f`). A temporary bench
running `inspect --nodes --force` on raw Germany spent 1.262 s there
(`dc01747f`). Both inputs were evicted with file-scoped
`POSIX_FADV_DONTNEED` and both runs stopped at `SCHEDULE_SCAN_LOOP_END`.
These routes schedule every data blob. Tags share a sharded count table
and node stats merge per-worker summaries. Both use the unordered
accumulate pool. [Dense consumer comparison](read-pipeline.md#cold-header-walks-by-dense-consumer-bygg-2026-11-29-99b31fdb).

### inspect full-decode scan on the decode pipeline (bygg, 2026-10-30)

`inspect --extended` (and every other full-decode inspect mode) used to
decode, validate and fold every element on the calling thread. It now runs
on the ordered read pipeline: each data blob is summarized on a decode
worker into a per-blob scan state, folded in file order on the consumer.
Planet (`planet-20260223-with-indexdata`), `--bench 1`:

| cell | commit | wall | peak anon | avg cores |
|---|---|---:|---:|---:|
| baseline `9b49e8fb` | `627883d7` | 13m22s | 26 MB | 1.0 |
| parallel scan (unstored `--force` cell) | landing commit, tree at `13ec0927` + change | **41.4 s** | 571 MB | 29.3 |

The run is worker bound: the dispatcher spends 96 % of wall waiting for
an admission permit (`pipeline_decode_admit`), the decoded-channel send
wait is 0.5 %. The memory is the 30 workers' transient decode storage
(decompress buffers, offset tables, allocator retention), not retained
summaries: the permit window holds summaries, which are small (tens of KB at
most, under `--locations`).

### inspect --extended metadata census by value (bygg, 2026-10-30)

The census judges each user name by what it resolves to. Resolving the name
per element (a string-table load for every object) cost about 5 % on planet
`--extended`; precomputing, once per block, which string indices are empty
removes the per-element load. Matched interleaved `--bench 1` cells,
baselines stored at `9a2c0275` via `--commit HEAD`, variants unstored
`--force` cells on that tree plus the change:

| cell | wall |
|---|---:|
| baseline `ae2927ba` | 41.76 s |
| per-element resolve | 43.82 s |
| baseline `dd1d937c` | 42.07 s |
| per-element resolve | 43.97 s |
| per-block empty-index table | 42.31 s |
| baseline `ee5cc078` | 42.36 s |
| per-block empty-index table | 42.59 s |

The per-block table is within noise (+0.6 % against the adjacent baseline in
both pairs); phase split identical (29.3 avg cores, same disk read). It
landed; the per-element resolve did not.

## Inspect --extended: validator-projection scan (bygg, 2026-10-31)

`4dbc2d47` scans each blob inside the block validator instead of
building a `PrimitiveBlock` and walking its elements. Planet,
interleaved `--bench 1`:

| UUID | Commit | Wall | Peak anon |
|---|---|---:|---:|
| `970ff659` | `4dbc2d47` | 27.1 s | |
| `3970b8a1` | `587bfc12` | 39.5 s | |
| `c1a2a0e6` | `4dbc2d47` | 26.4 s | 303 MB |
| `102cf3b2` | `587bfc12` | 39.7 s | 379 MB |

-33 % wall. Every decoding inspect mode runs the same scan.

## Inspect --extended: exact timestamp scaling in the census (plantasjen, 2026-11-21, against `53f2888d`)

The census scales each timestamp with `checked_mul` instead of
`wrapping_mul` and refuses an overflow. Planet `brokkr bench --iterations 1
file-info --mode extended`, interleaved; baselines `--commit HEAD` at
`53f2888d`, variants dirty-tree cells of that tree plus the change:

| UUID | Cell | Wall |
|---|---|---:|
| `3b139a3b` | variant, first after build | 54.0 s |
| `d04891db` | baseline, first after worktree build | 49.0 s |
| `8b9c9925` | variant | 48.8 s |
| `8551c212` | baseline | 49.1 s |
| `d2b12f80` | variant | 48.6 s |
| `6c9c0c05` | baseline | 49.1 s |

Within noise (-0.5 % to -1 % over the two settled pairs; the first variant
cell ran cold after its build). Phase split identical (22.3 vs 22.4 avg
cores, same peak anon). It landed. The walls are plantasjen's and not
comparable with the bygg cells above.

## Inspect --extended: canonical ascent and group kind order (bygg, 2026-11-23, against `a7a48bb6`)

`data.objects_ordered` gained a second per-ID verdict (strict canonical
ascent, beside the numeric one) and a per-group kind-order fold. Planet
`brokkr bench --iterations 1 file-info --mode extended`, interleaved;
baselines `--commit HEAD` at `a7a48bb6`, variants dirty-tree cells of that
tree plus the change:

| UUID | Cell | Wall |
|---|---|---:|
| `5cd8ede1` | baseline, first after worktree build | 29.0 s |
| `405b164f` | variant, first after build | 28.9 s |
| `7d79605d` | baseline | 28.9 s |
| `6e6591f7` | variant | 27.8 s |

Within noise (both pairs at or below the baseline; the -4 % second pair is
not claimed as a win). Phase split alike (22.2 vs 23.9 avg cores, peak anon
within 3 %). It landed.

## Inspect --extended: millisecond formatter and count-decided presence (bygg, 2026-11-23, `69b7e77e` against `05db9183`)

`69b7e77e` moved inspect onto the shared millisecond timestamp formatter
and decides timestamp and bbox presence by count and min/max instead of
sentinels; per-element census work was claimed unchanged. Both arms
`--commit` worktrees, `brokkr bench --iterations 1 file-info --mode
extended`, interleaved, after `sudo fstrim -av` and four planet
`copy-pbf` cells:

| UUID | Dataset | Arm | Wall |
|---|---|---|---:|
| `a226e523` | planet | `05db9183` | 27.8 s |
| `3225aa7f` | planet | `69b7e77e` | 29.0 s |
| `d4ff3700` | planet | `69b7e77e` | 29.0 s |
| `7ee5d05b` | planet | `05db9183` | 29.0 s |
| `02dad109` | planet | `05db9183` | 29.0 s |
| `94272e80` | planet | `69b7e77e` | 29.0 s |
| `4dc8b363` | germany, warm-up | `05db9183` | 1.468 s |
| `95303af0` | germany, warm-up | `69b7e77e` | 1.486 s |
| `3201dd3f` | germany | `69b7e77e` | 1.468 s |
| `f260b113` | germany | `05db9183` | 1.401 s |
| `2f2c7800` | germany | `05db9183` | 1.412 s |
| `db669eef` | germany | `69b7e77e` | 1.436 s |
| `eeb90492` | germany | `69b7e77e` | 1.472 s |
| `38a320a9` | germany | `05db9183` | 1.414 s |
| `eb3aa117` | germany | `05db9183` | 1.410 s |
| `a494f5c6` | germany | `69b7e77e` | 1.418 s |

Planet medians 29.0 s each; every cell after the first sits at the
drive's read ceiling (about 3 GB/s, 22-24 avg cores), so planet cannot
show a CPU cost here. The first cell's 27.8 s is the same fast first-cell
effect as `6e6591f7` above, not the arm. Germany is page-cache warm and
CPU-bound: medians 1.411 s against 1.452 s (+2.9 %), commit arm slower in
all four pairs (+0.6 to +4.8 %). The phase split does not attribute it to
more work: `38a320a9` against `eeb90492` is 35.8 against 35.5
core-seconds (25.4 vs 24.2 avg cores), and a hotpath pair
(`a8f785aa` 1.466 s, `57620cbf` 1.508 s) has `scan_block_buffer` at
294.6 against 291.3 us per blob and `decompress_pooled` 230.5 against
226.5 us, the commit arm marginally lower on both. Verdict: within noise
on planet; at the 2-3 % edge on warm germany with no per-blob or
core-second cost behind it, so not a regression. `export --metadata`,
the commit's other path, has no registered bench and was not measured.

## inspect --nodes closes FOR windows per blob (bygg, 2026-11-24, against `ebb34e4b`)

FOR windows close at every blob boundary, one extra partial-window flush
per node blob, and the size estimate sums a per-window packed byte count.
Planet, default `-j`, `brokkr bench --iterations 1 file-info --mode
nodes`, baseline via `--commit ebb34e4b`, change as the uncommitted tree:

| Pair | Baseline | Change |
|---|---:|---:|
| 1 (baseline first, cold) | 18.9 s (`14093c72`) | 12.7 s (`229aaada`) |
| 2 (change first) | 12.0 s (`b37547d6`) | 12.0 s (`4f62a524`) |

The 18.9 s cell is the first read after a build and a cold page cache;
the warm pair is identical. No cost.

## inspect --nodes reads through a projection (bygg, 2026-11-02, against `5ec5eefc`)

`inspect --nodes` reads each node blob through a projection on the block
validator (`NodeCoords`, on the accumulate pool's projection twin)
instead of building a `PrimitiveBlock` and walking every node: a dense
group's validated `lat` and `lon` arrays are decoded once the blob is
accepted, where the element walk stepped `id`, `lat`, `lon` and
`keys_vals` per node. Planet `planet-20260223-with-indexdata`, default
`-j`, interleaved `--bench 1`, both arms built in the main tree (HEAD
cells stored, change cells unstored `--force`), arm order alternated:

| Pair | HEAD | Change |
|---|---:|---:|
| 1 (change first) | 26.03 s (`2dcddb68`) | 22.46 s |
| 2 (HEAD first) | 25.98 s (`c4ad8414`) | 22.36 s |

-14 % wall. The scan phase (after the 6.6-6.8 s schedule walk both arms
share) went from 19.25 and 19.23 s at 25.3 cores to 15.60 and 15.71 s
at 21.7 cores, reading about 3.8 GB/s; peak anon 308 to 296 MB.

The same session measured the way passes that read only IDs and refs,
moved onto `read::project_spans::WaySpans` and kept as block walks, since
none moves its command past the noise floor (same arm protocol):

| Command | HEAD | Projection probe | Phase, HEAD to probe |
|---|---:|---:|---|
| tags-filter `w/highway=primary` | 75.72, 75.77 s (`2612d0fa`, `d7b43157`) | 73.81, 74.22 s | way-dependency walk after its schedule loop 10.27, 10.24 to 8.68, 8.74 s |
| extract `--smart`, Europe bbox | 132.05, 131.81 s (`abc90310`, `2b604dda`) | 131.94, 130.99 s | `PASS1_WAY_CLASSIFY` 16.78, 16.63 to 16.88, 16.85 s; `SMART_PASS2_CLASSIFY` 10.08, 10.06 to 8.64, 8.70 s |

A pass that tests a few way IDs against a set gains about 1.5 s, the
way-message re-parse a projection removes (2.3 % of tags-filter, under
1 % of smart). A pass that scans every way's refs against a node set
(smart and complete pass 1, multi-extract's way classify by the same
shape) gains nothing measurable: the ref lookups are its cost.

## inspect tags counts into a sharded table (bygg, 2026-11-02, against `a77eb163`)

Before the change, `inspect tags` built a `PrimitiveBlock` per blob, walked
every element resolving each tag's strings, and sent a per-blob
`HashMap<String, HashMap<String, u64>>` to the calling thread, which merged
it into the global map. At planet that single merging thread was the whole
wall: in the stored HEAD cell `4e2830c4` (default `-j`, 30 workers)
`classify_unordered_result_send_wait_ns` summed 1,856 s over an 88 s scan,
the workers parked about 70 % of the time, while the consumer's
`result_recv_wait_ns` was 0.3 s; an 18 s single-core tail followed
(reserving the result, walking and freeing about 10^8 strings). The element
walk itself was off the critical path.

The change reads each blob through a projection on the block validator,
counts (kind, key index, value index) per blob, resolves and hashes each
distinct pair once, and has every worker merge its blob into one table of
256 shards, a mutex each, shard by pair hash. A shard stores strings in
fixed 256 KiB chunks with keys interned per shard. Planet
`planet-20260223-with-indexdata`, default `-j`, interleaved `--bench 1`,
both arms built in the main tree (both unstored `--force`; the HEAD arm
by checking out the changed paths), arm order alternated:

| Pair | HEAD | Change |
|---|---:|---:|
| 1 (change first) | 98.91 s, peak anon 17.59 GB | 36.13 s, 10.82 GB |
| 2 (HEAD first) | 98.70 s, 17.59 GB | 36.25 s, 10.83 GB |

-63 % wall, -6.8 GB peak anon. After the 6.1 s schedule walk both arms
share, HEAD's scan and tail (no marker between them) took 92.67 and
92.46 s at 8.8 cores; the change's scan took 29.41 and 29.56 s at 23.4
cores, now CPU-bound, and its drain (`TAGSCOUNT_DRAIN`, which keeps no
rows under brokkr's `--min-count 999999999`) 0.67 and 0.59 s. The stored HEAD cell `4e2830c4`
earlier the same day ran 113.6 s because the host swapped (up to 4 GB,
1.3 M major faults) at its 16-17 GB peak; the change does not reach that
peak.

Table counters at the end of the scan: 187.4 M distinct pairs, 1.64 M
interned keys (107,879 distinct keys over 256 shards), 3.69 GB of strings
in 3.73 GB of chunks, 6.75 GB of hash tables. The first version stored the
key's bytes with every pair in one doubling vector per shard: 14.0 GB peak,
of which 1.86 GB was repeated key bytes and 2.7 GB the vectors' unfilled
reserve, at the same wall.

The figures above are a bare run counting every key=value pair, which is
what a bare `inspect tags` did until the change below; that workload is now
`inspect tags '*=*'`.

## Shard contention in inspect tags pair counting (bygg, 2026-11-28, `c504a940`)

```sh
brokkr bench --iterations 1 --hotpath file-info --dataset germany --variant indexed --mode tags --expr '*=*'
brokkr bench --iterations 1 file-info --dataset germany --variant indexed --mode tags --expr '*=*'
```

| Cell | Run | Wall | Scan | Drain | Scan average cores | Peak anon |
|---|---|---:|---:|---:|---:|---:|
| Hotpath | `ab54cb2f` | 1.459 s | 1.371 s | 38 ms | 27.9 | 836 MiB |
| Clean | `edad8709` | 1.481 s | 1.395 s | 40 ms | 27.5 | 762 MiB |
| Hotpath with temporary probes | `eae86b35` | 1.474 s | 1.386 s | 38 ms | 27.6 | 808 MiB |

All three counted 9,702,798 pairs and retained zero rows under the bench's
count threshold. The clean count table reported 256 MiB of string arena
capacity and 413 MiB for tables and slot vectors. Decompression and block
projection took 14.1 and 9.75 summed worker-seconds, respectively, in the
diagnostic. Blob-local counting took 6.05 s and row preparation 1.76 s.

The diagnostic also measured 6.00 s of actual thread CPU in the shard
merge, including table updates and lock operations, and 9.09 s of summed
elapsed merge time. Timing the blocking path after a failed `try_lock`
found 430,211 contended acquisitions out of 12,729,054 (3.4%), with 3.25
thread-seconds of wait. That is about 2.2 workers parked over the run.
The most affected worker accumulated 116 ms of wait (about 8% of the
scan), and the shard with the highest total accounted for 29 ms of wait.
Among the 256 shards, the min/median/max output pair counts were
37,397/37,900/38,511. The corresponding incoming update counts were
126,134/188,156/318,073 out of 49.0 million updates: update skew is larger
than final table skew.

Verdict: defer partition owners. Lock wait is a measurable cost. The
direct merge borrows strings from the validated block. An owner stage
would need to buffer copied strings or lease their source bytes, and
owner threads would still perform the table updates. The probe left the
wall within 1% of the original profile and was removed. Owners were later
built and measured. See "Shard lock deferral and partition owners", which
also found the measured wait does not price the wall.

## inspect tags counts keys as osmium does (bygg, 2026-11-03, against `719ccf92`)

A bare `inspect tags` and an expression without `=` now count keys, one row
per key, as `osmium tags-count` does; an expression with `=` counts pairs.
brokkr's `inspect --tags` cells pass no expression, so the same brokkr
argv measures pair counting on cells up to `719ccf92` and key counting after
it. Planet `planet-20260223-with-indexdata`, default `-j`, both arms built in
the main tree.

Bare run (brokkr `inspect --tags --bench 1`, `--min-count 999999999`):

| Arm | Wall | Peak anon | Distinct rows |
|---|---:|---:|---:|
| HEAD, pairs (stored `97bd775a`) | 41.35 s | 10.26 GB | 187.4 M pairs |
| Change, keys (`--force`, unstored) | 29.97 s | 0.40 GB | 107,879 keys |

The key run tallies each blob per (kind, key index) instead of per (kind,
key index, value index) and holds 3.3 MB of table: its scan took 23.0 s at
21.7 cores against HEAD's 33.6 s at 22.3. The HEAD cell's scan read part of
the planet from disk (326 K major faults), so its wall is above the 36 s the
same code measured on 2026-11-02; the pair figures below are the matched
comparison.

Pair counting (HEAD bare against the change's `'*=*'`, the same 187.4 M
pairs; `brokkr run --release`, wall from `brokkr history`, order change,
HEAD, HEAD, change): HEAD 36.5 s and 36.5 s, change 36.9 s and 37.7 s. The
2 % median difference is inside the noise band; the change adds one
expression test per distinct pair per blob (`*=*`) and a wider pending
entry.

A bare run with the default `--min-count 1` now builds about 108 K rows at
planet instead of 187 M, so the row build and serial sort that were never
measured for the pair default are no longer a bare run's concern; `'*=*'`
with the default thresholds still builds every pair as a row.

