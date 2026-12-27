# Check

## The checks as library operations (bygg, 2026-12-26, `828b0174` against `d1960a28`)

`828b0174` gave the checks their reports, and the default routes a little more work
for each blob: its place in the file is kept for the messages, and the walk asks a
policy whether to believe its claims. Germany, 6 rounds, medians of the measured
calls:

| Bench | `d1960a28` | `828b0174` | Faster | Paired difference | Invocation |
|---|---:|---:|---|---:|---|
| `default-integrity` (`check`) | 1106.1 ms | 1104.8 ms | 3 of 6 | -2.0 ms | `87b2777c370b423da8d0ca53517f7d60` |
| `index-integrity` (`check --index`) | 949.2 ms | 953.3 ms | 3 of 6 | -0.4 ms | `5dcfe0bc6bde4f8998b838a2a7c7a377` |

No difference.

## Streamed passes advise their bodies (bygg, 2026-12-10, `65e8ffa8` against `821615c2`)

The fix for the section below: `read::body_advice`, one optional adviser
per streamed pass, advising only the bodies the walk publishes and charging
each until its read ends. Matched interleaved rounds, one trim at the head
of the planet suite, base `65e8ffa8` (streamed, no advice) against the
variant `821615c2`. These tables, the Germany rows included, measure that
pre-review variant, not the adviser as it now stands:

| Command, planet | Base | Variant | Faster | Invocation |
|---|---:|---:|---|---|
| `check --ids` | 20.0 s | 16.2 s | 4 of 4 | `2dccfb1f` |
| `check --refs` | 21.5 s | 19.0 s | 4 of 4 | `06b6ebb7` |
| `check` (ids and refs) | 22.4 s | 19.7 s | 2 of 2 | `d36b505a` |
| time-filter snapshot | 121.5 s | 117 s | 2 of 2 | `81d34bda` |
| `cat --clean version` | 142.5 s | 136 s | 2 of 2 | `7c8b7fc1` |
| `inspect --nodes` | 15.15 s | 11.95 s | 2 of 2 | `19f73f3e` |
| tag counts | 23.3 s | 19.3 s | 2 of 2 | `0802dde7` |
| `tags-filter`, two-pass | 34.85 s | 33.8 s | 2 of 2 | `27c42b86` |
| `repack` | 138.5 s | 134 s | 2 of 2 | `0fbca67b` |
| `degrade --strip-locations` | 142 s | 137.5 s | 2 of 2 | `a4ee1086` |

Germany cold (`--cache cold`, measured call), 4 rounds: `check --ids` 1.3
to 1.0 s (`ea7f7201`), `check --refs` 1.3 to 1.2 s (`06dbe66a`), both 4 of
4.

A matched re-run after the first review round, invocation `1ae983f8` at
`a5d01994` on bygg, measured `check --ids` 20.0 to 16.55 s, faster 4 of
4. Cells of the final build will supersede it.

Final build (after both l4 rounds), matched against `65e8ffa8` on bygg,
one trim at the head of the suite; these supersede `1ae983f8`:

| Command, planet | Base | Final | Faster | Invocation |
|---|---:|---:|---|---|
| `check --ids` | 20.0 s | 16.4 s | 4 of 4 | `3706cca8` |
| `check --refs` | 21.35 s | 19.4 s | 4 of 4 | `af20b344` |
| time-filter snapshot | 121.5 s | 117 s | 2 of 2 | `e917fba6` |
| `cat --clean version` | 141.5 s | 136 s | 2 of 2 | `3aff035a` |

Final-build counters, `check --ids` cell `2d0d21e3`: 50,033 bodies
advised (a call issued), 85.7 GB submitted, 553 whose read had started
first, 229 offers dropped, 0 left unread at the end.

Every streamed workload measured above is faster in every round. As
historical context only (separate invocations, 2026-12-09), the four
regressed commands also come out below the scheduled parents they
regressed from (`check --ids` 17.4 s, `check --refs` 20.35 s, time-filter
118.5 s, `cat --clean` 140.4 s). An exploratory `check --ids` cell
(`8d312186`, an earlier build of the variant whose counter counted claims)
claimed 50,330 bodies, found 187 whose read had started first, dropped 299
offers and spent 13.4 s in `WILLNEED` calls on the adviser's thread.
Those 13.4 s are that cell's (`8d312186`) elapsed syscall time on the one
adviser thread, about 80 percent of a 16 s run: the single adviser thread
is the throughput ceiling of this design. `body_advice_bodies` now counts
a body once its first call is issued.
How far advice runs ahead of the reads (from a call's start or end to the
read's start) was not measured: the walls decide whether to advise, and
no lead figure is recorded. Renumber pass 1 takes no advice and is not on
the regression list: it was measured streamed against scheduled, neither
with advice, and advice on it has never been measured (it would be
buffered-only if tried).

## Streamed check passes lost their body read-ahead on planet (bygg, 2026-12-09)

```sh
brokkr bench --rounds 4 --commit 53360af4 --commit HEAD id-order --dataset planet
brokkr bench --rounds 4 --commit 258c9dae~1 --commit 258c9dae id-order --dataset planet
brokkr bench --rounds 4 --commit ef3f605f~1 --commit ef3f605f ref-integrity --dataset planet
```

Prompted by the 2026-12-09 README campaign, where `check --ids` read
17.3 to 20.2 s and `check --refs` 19.8 to 21.4 s against the November
campaign. Matched, interleaved rounds, no trim:

| Command | A | B | A median | B median | B slower | Invocation |
|---|---|---|---:|---:|---|---|
| `--ids` | `53360af4` | `65e8ffa8` | 18.9 s | 20.0 s | 4 of 4 | `c4471d57` |
| `--ids` | `7635933d` | `258c9dae` | 17.4 s | 19.8 s | 4 of 4 | `276b3602` |
| `--refs` | `c605f280` | `ef3f605f` | 20.35 s | 21.25 s | 4 of 4 | `9a5f8414` |

The two streaming conversions below, which landed on Germany cells
alone, cost planet 2.4 s (`--ids`) and 0.9 s (`--refs`). The
November `--ids` figure was partly environment: `53360af4` measured
18.9 s on this day, and a commit between it and `7635933d` gained
about 1.5 s, which `258c9dae` more than gave back.

Cause: the streamed passes run with no body read-ahead. The scheduled
passes they replaced ran a `WillneedPrefetch` over the completed
schedule (`fadvise_willneed_wait_ns` about 15 s on the `--ids` parent
`fbe1bb30`); the streamed pool has none (counter absent at
`258c9dae` `25f71862` and at HEAD `fd8fd961`). On the `--ids` cells the
ordered pool never waits on its window or a send, its workers barely
wait for jobs (`ordered_pool_job_recv_wait_ns` 0.9 ms), and the consumer
waits on results for the whole run. The `rd`/`utime` curves: node blobs
5.8 GB/s at about 20 cores (A) against 5.0 GB/s at about 16.5 cores
(B), way blobs about 29.6 cores, CPU-bound (A) against about 23.5
(B); total user CPU slightly lower in B, bytes read equal (the whole
file, cold). Neither CPU nor the drive saturates in B: read latency.

`--refs` isolates it: `ef3f605f` streamed its node phase only. That
phase lost its WILLNEED counter and went about 10.45 to 11.6 s
(`e45749b3` against `956c1754`); the way phase, still scheduled, kept
WILLNEED and stayed level.

Not a regression of the fused pipelined reader: `check --ids` does not
run on `run_pipeline`. Fixed by a body adviser of the streamed engines'
own, not the shared byte-range adviser, which would also read the bodies
subset passes skip: see "Streamed passes advise their bodies" above.

## check --locations scoped to what it reads, not kept (bygg, 2026-12-04, worktree on `1ebe0091`)

The check validates every field of a block and then reads IDs, refs and coordinates.
Validating only those took Germany `altw-keep-untagged` from 3.4 s (`f9bce5d0`) to 3.3 s
(`56a3914a`), the best of three iterations each, not interleaved. Its contract is to
refuse any block the reader refuses, and that gain does not pay for changing it.

## check --refs, the default pair and --ids --full read on the header walk's stream (bygg, 2026-12-01, variant uncommitted against `c605f280`)

```sh
python3 scripts/evict_page_cache.py <input>   # cold cells only, before each
brokkr bench --iterations 1 --commit HEAD ref-integrity --dataset germany
brokkr bench --iterations 1 ref-integrity --dataset germany
brokkr bench --iterations 1 --commit HEAD default-integrity --dataset germany
brokkr bench --iterations 1 default-integrity --dataset germany
brokkr bench --iterations 1 --commit HEAD id-order --dataset germany --full yes
brokkr bench --iterations 1 id-order --dataset germany --full yes
```

A is `c605f280`: each of the three completes the split walk before any
worker starts, and sizes its ID sets from the walk's claimed maxima. B
reads `check --refs`' and the pair's node blobs as the walk publishes
them (`stream_node_phase` on the unordered pool), and runs `--full`'s
proof pass as plain `--ids` does, the walk recording every blob by kind
for the duplicate pass; every check set is reserved from the file's size
alone. Indexed Germany, sorted, so `--full` finds no kind out of order
and reads nothing again.

| Command | Order | Arm | Cache | Run | Wall |
|---|---|---|---|---|---:|
| `--refs` | 1 | A | cold | `4c564e53` | 2236.4 ms |
| `--refs` | 2 | B | cold | `b24a108f` | 1941.8 ms |
| `--refs` | 3 | B | cold | `8ed0ccd6` | 1979.8 ms |
| `--refs` | 4 | A | cold | `7b0cc569` | 2243.9 ms |
| `--refs` | 5 | A | warm | `a6bfdc61` | 1015.1 ms |
| `--refs` | 6 | B | warm | `6b5a7aa0` | 987.8 ms |
| `--refs` | 7 | A | warm | `fa204731` | 1008.5 ms |
| `--refs` | 8 | B | warm | `43d3aaac` | 990.3 ms |
| pair | 1 | A | cold | `e5ec0d61` | 2323.6 ms |
| pair | 2 | B | cold | `d163e49f` | 1996.5 ms |
| pair | 3 | B | cold | `98d0de74` | 1978.9 ms |
| pair | 4 | A | cold | `8af89e6e` | 2324.2 ms |
| pair | 5 | A | warm | `77afb976` | 1076.8 ms |
| pair | 6 | B | warm | `0cd8ed69` | 1066.6 ms |
| pair | 7 | A | warm | `4aa6a682` | 1081.8 ms |
| pair | 8 | B | warm | `94aa4336` | 1057.9 ms |
| `--ids --full` | 1 | A | cold | `753385a3` | 2059.0 ms |
| `--ids --full` | 2 | B | cold | `371a29af` | 1483.6 ms |
| `--ids --full` | 3 | B | cold | `52035465` | 1485.4 ms |
| `--ids --full` | 4 | A | cold | `33bbd411` | 2060.3 ms |
| `--ids --full` | 5 | A | warm | `c0137474` | 827.9 ms |
| `--ids --full` | 6 | B | warm | `b1fc4f4b` | 776.5 ms |
| `--ids --full` | 7 | A | warm | `964580cb` | 818.4 ms |
| `--ids --full` | 8 | B | warm | `313cbb66` | 776.4 ms |

Cold, B is 12% faster on `--refs`, 14% on the pair and 28% on
`--full`: the node phase (or the whole proof pass) no longer waits for
the cold walk. `--full` gains as much as plain `--ids` did, the same pass;
the reference checks less, as their way phase still follows the walk's
end. Warm, `--refs` and the pair are within 3% (B ahead), `--full` 6%
faster, one phase's pool instead of three. The `--refs` sidecars
(`fa204731`, `43d3aaac`) show the same peak memory per phase. Landed.
Planet was not run at the time; on planet `--refs` is 0.9 s slower,
since the streamed node phase then had no read-ahead (see "Streamed check
passes lost their body read-ahead on planet"). An out-of-order `--full` (duplicate pass) was not measured; its
reread is unchanged apart from the reservation.

## check --ids reads its blobs on the header walk's stream (bygg, 2026-12-01, variant uncommitted against `7635933d`)

```sh
python3 scripts/evict_page_cache.py <input>   # cold cells only, before each
brokkr bench --iterations 1 --commit HEAD id-order --dataset germany
brokkr bench --iterations 1 id-order --dataset germany
```

A is `7635933d`: the split walk completes, then one unordered phase per
kind. B judges every blob in one ordered pool fed by the walk as it runs
(`stream_project_phase_ordered_routed`), type order from the claims the
walk's route records. Default `check --ids`, indexed Germany.

| Order | Arm | Cache | Run | Wall |
|---|---|---|---|---:|
| 1 | A | cold | `e2368f70` | 2057.7 ms |
| 2 | B | cold | `7fbacdc5` | 1504.9 ms |
| 3 | B | cold | `a6ff0800` | 1500.7 ms |
| 4 | A | cold | `33827a8a` | 2052.6 ms |
| 5 | A | warm | `e86b48d9` | 798.6 ms |
| 6 | B | warm | `6b9a8100` | 772.1 ms |
| 7 | A | warm | `1b4ab0c6` | 802.7 ms |
| 8 | B | warm | `2cc7bf1c` | 777.1 ms |

Cold, B is 27% faster: the cold walk (about 1.25 s) no longer precedes
the workers. Warm, B is 3% faster, one phase's pool startup and teardown
instead of three. Landed. Planet was not run at the time; on planet
this commit is 2.4 s slower, since the streamed pool then had no read-ahead
(see "Streamed check passes lost their body read-ahead on planet").

## check --locations joins node projections instead of decoding node blobs again (bygg, 2026-12-01, against `8f4a1164`)

The up-front pass keeps each node blob's records as a projection, zigzag
varint ID deltas plus the 8-byte join word, and the store build joins
from it rather than reading, inflating and decoding the blob again for
every window its range meets. Unprojected blobs are still decoded again.
Projections and key chunks share 40 % of available memory less the
headroom while the key set grows, with key chunks charged at 4 MiB each
before their first insertion and evicting projections when they cross;
after the passes, projections are cut to what the key set, the store
budget and one window leave.

A is `8f4a1164` (`--commit 8f4a1164`), B the working tree, interleaved
`brokkr bench --iterations 1 location-integrity` cells, Germany
`altw-keep-untagged`. The first warm and cold rows ran an earlier B, without
the shared ceiling (Germany projected everything in both versions: 3.87
GB at about 9.03 bytes per record); the last two rows are the landed code.

| Cells | A wall and run | B wall and run |
|---|---|---|
| warm | 3,622 ms `12ef7bce` | 3,326 ms `89f29add` |
| warm | 3,629 ms `55ef368b` | 3,342 ms `5d602549` |
| cold, evicted with `scripts/evict_page_cache.py` | 4,473 ms `011a0e1c` | 4,188 ms `9a68e336` |
| cold, evicted | 4,497 ms `00d404ef` | 4,204 ms `03cc9ebc` |
| warm, landed | 3,637 ms `a0f0dd27` | 3,344 ms `bd406447` |
| warm, `--agreement yes`, landed | 4,969 ms `67ed262e`, 4,947 ms `1acead3e` | 4,704 ms `9f758d35`, 4,705 ms `05178934` |

Warm -8.1%, cold -6.4%, agreement -5.1%, B ahead in every pair. In
`55ef368b` against `5d602549` the seven replay windows fell from 608 to 232
ms (`CHECKLOC_REPLAY` x7) and the up-front pass grew from 850 to 915 ms;
peak RSS rose from 4.4 to 6.2 GB.

Planet `altw-keep-untagged`, one trim at the head of the suite. The first
B pair projected only 178 MB (`0a4538a1`): the reindexed planet's node
blobs hold more than the then 128 Ki records per blob the projection
allowed, so the bound was raised to 1 Mi records. Rows after that use the
raised bound; the last pair is the landed code.

| Arm | Wall | Run | Note |
|---|---:|---|---|
| A | 138.05 s | `b1ff8d17` | |
| B | 138.42 s | `f8e52804` | 178 MB projected |
| B | 138.32 s | `15106e2f` | 178 MB projected |
| A | 137.64 s | `38c37cbb` | |
| B | 135.19 s | `e93f51f6` | raised bound |
| A | 137.28 s | `19ddc6da` | |
| B | 135.09 s | `2d75c4db` | raised bound, 10.28 GB kept |
| B | 135.99 s | `493720f8` | landed: key charge 1.70 GB, 11.2 GB admitted, 9.70 GB kept |
| A | 137.41 s | `07f48cad` | |

Planet -1.0 to -1.7% with the raised bound: replay 28.4 to 25.7 s over 156
windows, up-front pass about 1.3 s longer, the four way passes unchanged,
peak RSS 18.8 to 18.9 GB, since the projections drain in the first
partition's windows before its store fills. The planet keeps only the
projections of its lowest node IDs, which serve the first of four
partitions.

## check --locations streams its walk and validates way blobs as it scans them (bygg, 2026-12-01, against `95688da8`)

Two changes, measured together. The up-front pass runs on the header walk's
stream instead of after a completed walk. The first pass to read a blob
claiming ways (the first partition, or the agreement reference pass) scans
its ways from the validator's own parse instead of validating and then
walking the block again. Node blobs keep validation then `scan_nodes`.

Pricing at `95688da8` on Germany `altw-keep-untagged`, before the change.
The walk, under temporary markers, took 1,288 ms of a 5,060 ms cold run
(`547dcad9`, file evicted with `scripts/evict_page_cache.py`) and ran ahead
of an 845 ms prepass; warm it took 30 ms. A hotpath cell (`5d3c9014`)
summed `validate_block` at 11.68 worker-s, 2.06 of them on the 53,765 node
blobs (`fb6aaa7c`, stopped at `CHECKLOC_NODES_END`) and about 9.6 on the
8,696 way blobs. Probes, warm, three iterations each, medians against
3,760 ms (`5f13e9a1`): deleting way-blob validation altogether (unsound)
3,430 ms (`07d86e45`); a second framing-and-refs `scan_ways` per designated
way blob 3,915 ms (`0181603b`), more than fusion can remove, since it also
decodes the refs that fusion still decodes once; a second whole
`scan_nodes` per prepass blob 3,803 ms (`ba0934da`), prepass 845 to 891 ms.
Fusing the node side is declined on that last figure: about 1% warm for a
whole second scan, most of which (the column decode) fusion would keep, in
a phase that keeps about half the cores busy and, cold, now overlaps the
walk.

A is `95688da8` (`--commit HEAD`), B the working tree. Germany, interleaved
`brokkr bench --iterations 1 location-integrity --dataset germany` cells:

| Cells | Order | A wall and run | B wall and run |
|---|---|---|---|
| cold | A, B | 5,088 ms `1215caf7` | 4,487 ms `ebc706fa` |
| cold | B, A | 5,061 ms `20be2cb7` | 4,467 ms `b5ac6087` |
| cold | A, B | 5,150 ms `8103d016` | 4,521 ms `6b0b078b` |
| warm | A, B | 3,760 ms `09c158e2` | 3,628 ms `4913b903` |
| warm | B, A | 3,771 ms `3b409def` | 3,636 ms `ba1dc71c` |
| warm | A, B | 3,769 ms `2bff1d24` | 3,621 ms `92e860c9` |

Cold medians 5,088 to 4,487 ms (-11.8%), warm 3,769 to 3,628 ms (-3.7%),
B ahead in every pair. In the first cold B cell the walk and the pass
together took 1,656 ms against 1,288 + 845 ms in the marked pricing cell,
and the way partition 1,966 ms against 2,082. With `--agreement yes`, warm: A 5.2 s
(`e81a127a`, `d8022f8e`), B 5.0 s (`a445ad0c`, `1658113c`).

Planet, one trim at the head of the suite, A B B A:

| Arm | Wall | Run | Walk and up-front pass |
|---|---:|---|---:|
| A | 139.45 s | `a3e73b8d` | 7.03 + 16.53 s |
| B | 138.46 s | `caa3387f` | 21.16 s |
| B | 137.39 s | `14f3ce65` | 19.62 s |
| A | 135.38 s | `aff52e50` | 3.44 + 16.57 s |

Neutral at planet: the four way passes take about 82 s in both arms and
only the first of them validates. Landed on the Germany result.

## check --locations coordinate codecs priced offline (bygg, 2026-12-01, `5743da12`)

The question was whether a denser exact payload for the `check --locations`
store could drop a planet way pass. The instrument is
`crates/lib/examples/location_codec_study.rs`. It reads the node records
of a sorted file in ID order, which is the store's rank order, and prices
each candidate layout over the store's 32,768-rank chunks. Its `--lookup`
mode encodes a country in the shipped layout and in the candidate layouts,
checks that every rank decodes exactly, and replays the file's way
references in file order, one rayon task per way blob, as the way workers do.

```sh
brokkr run location_codec_study -- data/planet-20260223-reindexed.osm.pbf
brokkr run location_codec_study -- --lookup data/germany-20260224-seq4704-with-indexdata.osm.pbf
```

The shipped layout's priced total reproduces the recorded
`checkloc_partition_store_bytes` sums exactly: Germany 2,358,253,744 bytes
(`0487cc07`) and planet 60,702,942,664 (`bd1dae0c`), 46.481 bits per key over
10,447,738,627 keys. That validates the model on input with no absent ranks.
Totals below include the stated descriptor and the shipped store's exact
mismatch-word and directory charge (1.051 bits per key). At the 16.09 GB
partition budget of `bd1dae0c`, three partitions hold at most 36.96 bits
per key.

Planet totals in bits per key. B is the block size in ranks. Every scheme
uses per-axis widths. "pfor" patches values above a chosen width as
exceptions. "bitmap" marks exception positions with a bitmap where that is
smaller than a position list:

| Layout | B=32 | 64 | 128 | 256 | Lookup decodes |
|---|---:|---:|---:|---:|---|
| offsets from block minima (shipped at 32) | 46.48 | 48.27 | 51.29 | 54.45 | one field |
| min offsets, pfor | 45.17 | 46.34 | 49.24 | 52.55 | one field plus patch |
| previous-rank zigzag deltas | 46.44 | 49.05 | 52.28 | 55.64 | up to B-1 |
| previous-rank deltas, Rice | 41.98 | 42.16 | 43.12 | 44.44 | up to B-1 |
| previous-rank deltas, pfor | 38.56 | 37.04 | 36.73 | 36.99 | up to B-1 |
| previous-rank deltas, pfor, bitmap | 38.16 | 36.57 | **36.21** | 36.41 | up to B-1 |
| the same plus an absolute pair at rank 2B/3 | 40.16 | 37.57 | **36.71** | 36.66 | up to about B/3 |
| deltas, absolute anchor every 32 ranks | 39.43 | 37.46 | 36.95 | 37.11 | up to 31 |
| binary-parent deltas (rank i from i & (i-1)), best variant | 39.91 | 38.34 | 38.00 | 38.27 | up to log2 B |

Germany: shipped 43.95, previous-rank pfor at 128 34.64. Denmark: shipped
41.82, best 36.01. Only layouts that sum differences sequentially within a
block cross the planet threshold. The checkpoint layout leaves 0.67% of
the three-partition capacity. That is about 324 MB of store, or about
180 MB less memory available before the run at the 60% budget share.
The anchored layout leaves 0.04%.

Germany lookup cost, 429.2 M keys and 583.9 M references, three alternating
rounds. The figure is wall time times the 32-thread pool size per reference,
a throughput figure. Every layout gave the same checksum.

| Layout | ns per reference |
|---|---:|
| unencoded array | 8.4-8.8 |
| shipped, minima at 32 | 16.2-16.5 |
| previous-rank pfor bitmap 128, scalar decoder | 267.5-268.5 |
| the same with the rank-85 checkpoint | 133.8-134.3 |

On planet, a removed way pass is worth about 20 s, which at 12.4e9
references and about 30 busy cores allows about 47 ns more per reference.
The checkpoint layout adds about 118 ns, about 46 s on planet. Its decoder
would have to run about 2.1 times faster to break even, and only while
bygg's available memory stays within about 180 MB of the recorded run and
the planet key set grows by less than 0.67%. On a host with k partitions,
the 21% saving removes about 0.21 k passes while the lookup cost is paid
once, so at this decoder speed the change pays only from about 11
partitions.

Declined: the store keeps its per-block-minimum layout. Reopen only with an
exact, fully priced layout that clears a representative budget by a margin
that survives planet growth, and a trace-driven lookup probe showing its
incremental cost below the replay it removes.

## Whole-extent read-ahead on the leased direct source (bygg, 2026-11-30, against `826fc69b`)

Question: what limits direct `check --index`, and which read-ahead shape
lifts it. At `826fc69b` Germany indexed direct took 1,534 ms (`a56525d2`)
against 899 ms buffered with the file in page cache (`ee9d12de`).

Read-issue probe first (`crates/lib/examples/read_issue_probe.rs`, run
with `brokkr run -F linux-io-uring read_issue_probe -- FILE cold SPEC...`,
which evicts the file before each spec). Whole-file reads of the 4.75 GB
Germany indexed file, GB/s, cold, across three runs:

| Shape | In flight | GB/s |
|---|---:|---:|
| one 256 KiB direct `pread` at a time | 256 KiB | 3.10-3.55 |
| io_uring, 1 or 2 x 256 KiB | 256-512 KiB | 3.49-3.82 |
| io_uring or 4 threads, 4 x 256 KiB | 1 MiB | 3.10-3.99 |
| one 1 MiB direct `pread` at a time | 1 MiB | 2.09 |
| one 2 / 4 / 8 MiB direct `pread` at a time | 2-8 MiB | 5.00 / 5.66 / 6.27 |
| io_uring 8 x 256 KiB, 4 x 1 MiB, 16 x 256 KiB | 2-4 MiB | 6.72-7.09 |
| threads 8 x 256 KiB, 4 x 1 MiB, 2 x 4 MiB | 2-8 MiB | 6.60-6.99 |
| buffered, one 256 KiB `pread` at a time | kernel readahead | 3.92-3.94 |

The drive doubles its rate once 2 MiB or more are in flight, whatever
issues the reads. Both lost read-ahead trials (below, and the copying
trial in read-pipeline.md) kept 1 MiB in flight. Wide reads alone do not
help: making the walk's own read fill the rest of its 8 MiB extent ran
1,521 ms (`2a38d402`), because the walk cannot dispatch frames while it
blocks.

Landed: two worker threads each fill a whole 8 MiB extent per transfer,
four extents issued, replies taken in file order; a body spanning two
extents is copied; anything irregular hands the rest of the input to the
single-read source. A is `826fc69b` (`--commit`), B the working tree.
Interleaved `brokkr bench --iterations 1 index-integrity --dataset germany
--direct-io yes` cells (direct input bypasses the page cache, so there is
no warm variant to run):

| Order | Arm | Run | Wall (ms) |
|---:|---|---|---:|
| 1 | A | `f3987b79` | 1,556.8 |
| 2 | B | `5d3e0bd0` | 864.6 |
| 3 | A | `ccc644a7` | 1,531.1 |
| 4 | B | `c31ae422` | 874.9 |
| 5 | A | `58e2a98b` | 1,391.2 |
| 6 | B | `debaa6fb` | 881.4 |

Median 1,531 to 875 ms, -43%, level with the page-cache buffered run. B
leased 4,657,776,504 body bytes and copied 88,152,412 spanning ones
(1.9%); it waited 12.3 ms in all for read-ahead replies, handed over
never, and held at most 72 MiB of extents (A: 40 MiB).

## check --ids judges IDs during validation (bygg, 2026-11-29, `12ce23ab`)

The port uses the current ID and reference validation scope. For the order
scan, including the `--full` proof pass, it counts and decodes dense IDs in
one walk and judges ordinary IDs as the validator visits them. Dense IDs
are delivered before plain nodes. Dense errors are reported at their
original validation step, preserving error precedence on mixed groups.
The judge and group spans stay local until the block passes, including its
UTF-8 and kind-claim checks. Duplicate replay updates shared sets only
after block acceptance.

```sh
brokkr bench --iterations 1 --commit HEAD id-order --dataset germany --variant indexed
brokkr bench --iterations 1 id-order --dataset germany --variant indexed
```

A is HEAD `12ce23ab`. B is the port in its working tree. Germany's 4.75 GB
input fit in page cache and resolved the effect. `fincore` showed full
residency before every cell. Sidecars recorded zero device reads and zero
major faults in the sampled scan phases.

| Pair | Order | A child wall and run | B child wall and run | B saving |
|---|---|---:|---:|---:|
| 1 | A then B | 849.0 ms `ffe88849` | 799.8 ms `2692107d` | 49.2 ms |
| 2 | A then B | 845.8 ms `5f2344c5` | 807.6 ms `e34dc1c2` | 38.2 ms |
| 3 | A then B | 838.5 ms `5e5f60e4` | 800.2 ms `db2b1fc2` | 38.3 ms |
| 4 | A then B | 835.9 ms `859fa38b` | 833.3 ms `6bcb34c2` | 2.6 ms |
| 5 | B then A | 842.0 ms `2f8b63bd` | 798.3 ms `778f0c01` | 43.7 ms |

B won all five pairs. The median paired saving was 38.3 ms (4.6%).
Arm medians were 842.0 ms and 800.2 ms (5.0%). The median node span
fell from 344 to 319 ms and the median way span from 441 to 426 ms.
In the closest pair, B averaged 27.3 busy cores in the node span
against A's 30.3, while its way span still saved 14 ms.

One resident Germany hotpath cell per arm, with the same temporary probes
on `verify_blob` and `IdScratch::each`. Times sum elapsed durations across
workers over 62,461 blobs. The verdict uses the uninstrumented walls above.

| Scope | A `ae728c22` | B `641fda0c` |
|---|---:|---:|
| Child wall | 845 ms | 815 ms |
| Decompression | 14.72 worker-s | 14.47 worker-s |
| Group validation | 5.56 worker-s | 6.75 worker-s |
| Separate ID replay | 2.06 worker-s | 0 calls |
| Whole per-blob validation and ID judgment | 8.77 worker-s | 7.93 worker-s |

Keep the port. The validation span absorbs ID judgment, and the total
per-blob cost falls by 0.84 worker-seconds. The opt-in dense ID hooks reuse
the shared structural checks and make the order and error constraints
explicit. The scoped replay parity test covers mutated wire fixtures, mixed
groups, wrapping IDs and kind claims. Tier 1 passed all seven sweeps, and
Denmark `pbfhogg-verify check-ids` passed with the brokkr-built artifact
supplied via `--pbfhogg` after copying the default launcher lost its plan.

## check --ids and --refs scope validation to IDs and references

On bygg, A is HEAD `aa824014` and B is the working tree on that commit.
Planet, one interleaved pair per workload, with `--iterations 1` in each cell.

| Workload | A wall and run | B wall and run | Wall change |
|---|---|---|---:|
| `id-order` | 24.6 s `8e7d3f5e` | 22.5 s `57e5fa16` | about -9 % |
| `ref-integrity` | 25.9 s `c1d8c37b` | 24.5 s `8e2807aa` | about -5 % |

The ID and reference checks use selective projection and replay checked
spans in standalone and combined scans. Framing, countable packed arrays,
string-table UTF-8 and kind claims still get checked. See
[DEVIATIONS.md](../../DEVIATIONS.md#id-and-reference-commands-validation-follows-the-fields-used)
for the malformed fields these scans can now accept.

Both single pairs show modest reductions in the same direction as the
[tags-filter](tags-filter.md) and [extract](extract.md) measurements.
Tier 1 passed, `pbfhogg-verify all` passed 25 of 25 checks on denmark,
and `check-refs` passed on germany.

## check --locations packs coordinates (bygg, 2026-11-27, working tree on `c0ec89ca`)

The store packs latitude and longitude deltas from per-axis minima in
32-slot blocks. It uses exact escape words for special states and blocks
without packing savings. Partitions are sized by encoded bytes.

On bygg, A is HEAD `c0ec89ca` and B is the working tree on `c0ec89ca`
with the packed store. The packed store landed in `31d469b5`, whose parent
is the intervening cat-only commit `53886266`. Cells are interleaved, each
with `--iterations 1`, with one fstrim at the head of the planet suite.

`location-integrity --dataset planet` on `altw-keep-untagged`:

| Arm | Wall | Run |
|---|---:|---|
| A | 2m45s | `24bfd0dc` |
| B | 2m17s | `730423b7` |
| A | 2m35s | `b4067987` |
| B | 2m14s | `bd1dae0c` |

Wall time fell about 15 %. The `checkloc_partitions` counter fell from 6
to 4, with about 16.1 GB of encoded store per partition on B. Germany
`verify add-locations-to-ways`, which runs `check --locations --agreement`,
passed on B.

Each partition still decompresses every way blob. A single partition on
this host needs denser exact storage within the same budget or a lookup
design that reads the way blobs once.

### Partition size and node-backed replay (bygg, 2026-11-28, `2b52b8dd`)

```sh
brokkr sidecar bd1dae0c --human
brokkr sidecar bd1dae0c --counters --grep checkloc
brokkr sidecar bd1dae0c --durations --human
brokkr bench --iterations 1 --hotpath location-integrity --dataset germany --variant altw-keep-untagged --agreement yes
brokkr results 0487cc07
brokkr sidecar 0487cc07 --human
brokkr sidecar 0487cc07 --counters --grep checkloc
brokkr bench --iterations 1 location-integrity --dataset planet --variant altw-keep-untagged --agreement yes
brokkr sidecar c1ca609f --counters --grep checkloc
brokkr sidecar c1ca609f --durations --human
brokkr results c1ca609f
brokkr sidecar c1ca609f --human
```

The Germany hotpath profile `0487cc07` at `2b52b8dd` used one 2.358 GB
partition for 429.2 million keys. It summed 40.20 worker-s in 124,817
inflates and 11.58 worker-s validating blocks. Its 7.761 s wall and phase
spans include profiling instrumentation. The seven replay spans totalled
3.083 s in the profile. On the same input with agreement enabled, the
warm bench cells at `95688da8` (`e81a127a`) and its modified working tree
(`a445ad0c`) replayed seven windows in 0.598 s and 0.612 s respectively.
The cause of the gap was not measured.

Planet `bd1dae0c`, from the working tree on `c0ec89ca` with agreement
off, took 134.384 s. Four way passes took 80.258 s. Node replay and
chunk encoding took 28.435 s and 3.169 s. The store took 60.703 GB
across the four partitions, or 46.48 bits per key. At that run's roughly
16.09 GB partition budget, dropping to three needs about 20.5% fewer
store bytes. Getting to one needs about 73.5% fewer, or 12.32 bits per
key. The 16-byte headers per 32 slots and the mismatch bitmap account
for about 10.8% together. A layout change limited to those fields cannot
remove a partition, even if it could make both fields free.

The planet diagnostic `c1ca609f` used the working tree on `2b52b8dd`
with temporary shadow counters and agreement on. It still had four
partitions and the same total store bytes. Its 16.31 GB partition budget
would need about 19.4% fewer bytes to fit three. The normal way passes
took 84.464 s at about 29 to 30 cores, the agreement reference scan
24.932 s and the shadow trace and simulation 0.635 s. Child wall was
167.833 s.

The trace used eight evenly spaced windows of 16 consecutive way blobs.
Decoded node ID ranges were ordered and disjoint, and the full agreement
check found zero missing node references. That established one owner per
reference. The model grouped each way blob's references by owning node
blob in first-touch order and replayed an LRU sized at 16 bytes per
projected row for the ID and two coordinates. The first four way blobs
warmed each independent window. The 96 measured way blobs held 68.33 M
refs and 478.61 MB of compressed bodies. Grouping left 1,052,307
lookups across 32,738 distinct node blobs. A repeat miss is a miss on a
node blob previously loaded in the same window, including its warmup.

| Projection budget | Misses | Repeat misses | Compressed node bodies | Rows on misses (billions) |
|---|---:|---:|---:|---:|
| 256 MiB | 1,052,251 | 976,990 | 2,003.02 GB | 333.21 |
| 1 GiB | 1,052,023 | 976,762 | 2,002.58 GB | 333.14 |
| 4 GiB | 1,049,820 | 974,559 | 1,998.37 GB | 332.45 |
| 12 GiB | 1,037,237 | 961,976 | 1,974.05 GB | 328.49 |

The simulated bytes are the original compressed blob-body sizes summed
over misses. Even at 12 GiB, the 96-blob sample would require as many
compressed bytes as 23 full way-body passes of 84.71 GB each. The model
does not include projection work or measure physical device reads.
Close node-backed lookup batched within each way blob. Defer denser exact
storage until a payload format can save enough bytes to drop a partition
and keep random slot lookup and agreement semantics.

## check --refs inserts word-batched (bygg, 2026-11-26, `876d9dd7` against `6808a7c1`)

Node, way and relation ID replay inserts through `AtomicWordBatch`, one
atomic OR per run of IDs sharing a word. Planet `ref-integrity`,
`--iterations 1` interleaved: `876d9dd7` 27.6 s `44b9d70f`, 27.4 s
`7f0363ce`; `6808a7c1` 26.6 s `a54f2b63`, 26.6 s `a5221b5d`. About 3 %, at
the noise floor: the replay was not what bounds the check.

## Direct index check leases bodies out of aligned extents (bygg, 2026-11-30, against `84e0160a`)

```sh
brokkr bench --iterations 1 --commit HEAD index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 index-integrity --dataset germany --variant indexed --direct-io yes
```

A is `84e0160a`. B is the uncommitted tree on it: direct `check --index`
reads through `read::direct_extents`, whose frame bodies are `Bytes`
leases over the 8 MiB aligned extents the 256 KiB `pread`s land in, so
no body is copied. Still one read in flight. Cold cells followed
`scripts/evict_page_cache.py` on the input; warm cells followed
`scripts/warm_page_cache.py` (a whole buffered read). An extra A cell
(`ac04ad29`, 1,640.0 ms) ran unwarmed after a direct B cell and is not in
the pairs.

| Order | Cache | Arm | Run | Wall |
|---:|---|---|---|---:|
| 1 | Cold | A | `0ac27a6e` | 1,663.4 ms |
| 2 | Cold | B | `aa1faae2` | 1,553.1 ms |
| 3 | Warm | A | `a39cb53a` | 1,640.3 ms |
| 4 | Warm | B | `3bc5272f` | 1,545.8 ms |
| 5 | Warm | B | `fc0c3271` | 1,540.4 ms |
| 6 | Warm | A | `48330e8a` | 1,638.3 ms |
| 7 | Cold | B | `9e18b07f` | 1,537.2 ms |
| 8 | Cold | A | `f5113fe2` | 1,640.6 ms |

Cold saved 6.6% and 6.3%, warm 5.8% and 6.0%. Warm and cold walls agree
for both arms on this run, unlike the 2026-11-29 four-reader record whose
warm baselines were faster. In pair 7-8 the `CHECK_INDEX` span went from
1,638 to 1,534 ms and busy cores from 12.9 to 13.7; sampled peak anon rose
from 37,824 to 57,824 KiB. B's counters: 4,745,928,916 body bytes leased
(the whole census above), none copied, 30,836,482 read-ahead bytes moved at
extent switches (0.65% of the input), and a high water of 40 MiB of extent
storage.

Keep it. The transfers are what remain: the walk still waits on one
synchronous read at a time.

Indexed Denmark direct and buffered JSON reports (`--max-errors 0`) were
identical: 7,396 data blobs, all indexed, no violation.

## Four outstanding reads into leased extents (bygg, 2026-11-30)

A is the single-read leased source, snapshot `d236550f` based on `84e0160a`.
B is the read-ahead trial before the final lint fixes, on that uncommitted tree at
`84e0160a` (artifact `06d78efb04754aa3fd43b5c20a4a68a6`). Four owned
threads each `pread` up to 256 KiB directly into the active extent.
The source retires reads in file order. Both arms lease bodies to the
index check workers.

Each cell ran `brokkr bench --iterations 1 index-integrity --dataset
germany --variant indexed --direct-io yes`, adding `--commit d236550f`
before the bench name for A. Preparation used
`scripts/evict_page_cache.py` or `scripts/warm_page_cache.py`.
`fincore --bytes` showed zero or full residency, respectively, before
invoking Brokkr. After Brokkr, every cell was fully resident, so the
evicted label describes preparation before the runner. The sidecar still
showed about 4.0-4.5 GiB of physical reads across cells. Each child exited 0.

| Order | Cache prep | Arm | Run | Child wall (ms) | Read retirement wait (ms) |
|---:|---|---|---|---:|---:|
| 0 | Evicted, first build | A | `d871ba39` | 1,554.033 | - |
| 1 | Evicted | A | `377d336f` | 1,400.986 | - |
| 2 | Evicted | B | `1d9de900` | 1,842.651 | 1,768.142 |
| 3 | Warm | A | `a087b0c6` | 1,553.472 | - |
| 4 | Warm | B | `117107db` | 1,785.512 | 1,704.907 |
| 5 | Warm | B | `a3a9d981` | 1,808.314 | 1,732.909 |
| 6 | Warm | A | `e3f7d2ba` | 1,551.270 | - |
| 7 | Evicted | B | `acb10fea` | 1,822.147 | 1,745.814 |
| 8 | Evicted | A | `98383558` | 1,402.597 | - |

Cell 0 built A for the first time and is outside the matched pairs.
The B wait counter measures time the source blocked on an in-order
retirement, including switch drains. A has no corresponding timer.
Both arms leased 4,745,928,916 body bytes and copied zero. A moved
30,836,482 bytes between extents and B moved 45,610,754. Extent high water
was 32-40 MiB for A and 32 MiB for B.

B was 31.5% and 29.9% slower after eviction and 14.9% and 16.6% slower
warm. The elapsed difference was in `CHECK_INDEX` in all four phase
comparisons. In the reverse evicted pair, physical reads were 4,528 vs
4,484 MiB, peak device requests in flight were 2 vs 8, and busy cores
were 14.9 vs 11.4 for A and B. Peak sampled anonymous memory was 59,972
vs 103,640 KiB. Peak sampled dirty memory was identical (808 KiB), and
neither child overlapped device writes in that pair. The reverse warm
pair likewise showed negligible device writes. The data establishes a
regression for this threaded implementation even when all bodies are
leased. It does not isolate the cause of the additional wait.

Declined: the single-read leased source stays. Threaded synchronous
read-ahead has now lost twice (here, and the copying four-reader trial at
`69cd67db`); read-ahead stays open for a different issuing mechanism,
io_uring reads being the next to try.

Later finding: the issuing mechanism was not the cause. Four 256 KiB
reads in flight, on threads or on io_uring, read the drive no faster than
one; see "Whole-extent read-ahead" above.

## Direct index check transfer size (bygg, 2026-11-29, `29ff24a1`)

```sh
brokkr bench --iterations 1 --hotpath index-integrity --dataset germany --variant indexed --direct-io yes
brokkr results 5459fc65
brokkr sidecar 5459fc65 --human
brokkr sidecar 5459fc65 --stalls --human
```

Run `5459fc65` took 1.667 s. The `CHECK_INDEX` span was 1.663 s at
13.0 busy cores. `Frames::next_raw` used 1.61 s on the reader thread.
Workers spent 28.91 summed seconds waiting for jobs or the job lock,
against 5 ms for the ordered result head. The 62,461 data blobs used
13.29 worker-seconds of inflation. The run used the artifact of the
clean `29ff24a1` profile even though the results row was dirty from a
notes patch.

A header census measured 4,745,928,916 blob body bytes and 2,810,764
prefix and header bytes across 62,462 frames including the file header.
The current direct path copies the whole 4,748,739,680-byte stream out
of aligned scratch. Earlier temporary timers on the same dataset split
synchronous read service and the copy.
[Direct read and copy measurements](read-pipeline.md#direct-frame-allocation-and-header-copy-bygg-2026-11-29-884f0680).

### 1 MiB direct index transfers declined

```sh
brokkr bench --iterations 1 --commit HEAD index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 index-integrity --dataset germany --variant indexed --direct-io yes
```

Two interleaved pairs on bygg at `29ff24a1`. A reads 256 KiB at a time.
B uses 1 MiB for index integrity in the uncommitted tree at that revision.

| Order | Arm | Run | Wall | Busy cores in `CHECK_INDEX` | Peak anon in `CHECK_INDEX` | Summed job wait plus lock wait |
|---|---|---|---:|---:|---:|---:|
| 1 | A | `e6012fce` | 1.656 s | 12.9 | 39,144 KiB | 28.671 s |
| 2 | B | `6cd7ef75` | 2.630 s | 8.2 | 80,508 KiB | 57.686 s |
| 3 | A | `a25289f6` | 1.643 s | 13.2 | 40,336 KiB | 28.375 s |
| 4 | B | `6298ed29` | 2.651 s | 8.1 | 48,032 KiB | 58.319 s |

Wall rose 58.8% and 61.4%. The whole difference falls in the index
span. Its busy core-seconds stayed near 21-22, and the ordered result
wait stayed under 6 ms. A larger synchronous transfer made the stream
slower to feed on this input. The sidecar does not identify the kernel
or device cause. This closes the larger-transfer trial while leaving
the multiple-outstanding-read and copy budgets open.

`brokkr check` passed all seven sweeps with a new split-refill and
partial-tail test. The direct and buffered Denmark JSON reports were
byte-identical and passed all 7,396 indexed blobs. The Denmark repack
verifier with `--direct-io` passed against the candidate snapshot
(`1795944618-78-1ccfa3775568aa92`). The trial was restored.

## check --index stops computing what it discards (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Intra-blob sortedness is no longer tracked and coordinate extents only
where a stored bbox is compared. Germany `index-integrity`, `--iterations
1` interleaved: `1361533e` 1.3 s `33a3c276` (cold), 974 ms `696fd9ee`;
`da1f1a55` 934 ms `ee1e53c0`, 927 ms `3049b003`. About 4 % against the warm
baseline cell.

Buffered Germany `check --index` on bygg at `ded4bf80` waited 292 ms
for ordered results in `1b5302c9`; folding itself took 1.4 ms in
`8f40c149`. The fold stays on the frame reader.
[Read and fold measurements](read-pipeline.md#frame-pool-reads-and-ordered-folds-bygg-2026-11-29-ded4bf80).

## check --ids --full rereads only blobs that may share an ID (bygg, 2026-11-26, against `99c4743c`)

The proof pass now keeps each blob's canonical ID interval and whether it
is in strict order. A kind out of order has its duplicate pass read only
the blobs in overlapping interval components and the blobs out of order
inside themselves; a strict blob whose interval meets no other is skipped.
Retained violation details are also capped at the detail limit per blob
and per kind. `brokkr bench --iterations 1 id-order`, interleaved, the
variant uncommitted (dirty rows), base by `--commit HEAD`.

`--dataset denmark --snapshot unsorted --full yes` (every kind out of
order; `degrade --unsort` overlaps one adjacent blob pair per kind):

| Arm | UUID | Wall |
|---|---|---:|
| base | `438c6c94` | 418 ms (first after build, cold) |
| variant | `59f5baef` | 111 ms |
| base | `68651343` | 238 ms |
| variant | `87c82986` | 112 ms |
| variant | `89bfb91b` | 107 ms |
| base | `fdc09a07` | 234 ms |

-53 %: the duplicate pass (`VERIFYIDS_DUPLICATES`) takes 6 ms where it
reread every blob of all three kinds.

`--dataset germany`, plain `check --ids`, sorted, the cost of the interval
bookkeeping on ordered input (final variant, the out-of-order path out of
line): base `2daf671e` 879 ms, `8ce05b85` 888 ms; variant `d73d70b6` 888
ms, `ca0696f5` 899 ms, `46f820df` 902 ms. +1.6 % on medians, noise. A first
variant with the bookkeeping inline in the element loop measured 922 to
936 ms against 883 to 892 ms (+4 %, every pair the same sign), which is
why the out-of-order path is a cold function.

## check --locations skips ways a partition does not own (bygg, 2026-11-26, against `3789a66a`)

Input: planet `altw-keep-untagged` (10,447,738,627 node records,
1,165,589,744 ways, 12,435,459,911 refs), 6 partitions on this host.
Every partition after the first decompresses every way blob; the variant
pre-scans each way's refs and skips the way whole (no coordinate decode,
no events) when none falls in the partition. The first partition still
reads every way unfiltered and makes every structural check.
`brokkr bench --iterations 1 location-integrity --dataset planet`,
interleaved, variants uncommitted (dirty rows):

| Arm | UUID | Wall | Partitions total |
|---|---|---:|---:|
| base | `fc544bcf` | 175.0 s | 151.2 s |
| blob masks | `caf54bff` | 175.9 s | - |
| per-way skip | `8bb3d5b5` | 162.6 s | - |
| base | `95bbb36c` | 175.4 s | - |
| per-way skip | `291166a7` | 163.8 s | 140.5 s |

Per-way skip: 163.2 s against 175.2 s, -6.8 %, both pairs the same sign;
the node pass (16.6 s, 16.7 s) is unchanged. Landed.

Blob masks (the first partition records which partitions each way blob's
refs touch, later partitions read only the blobs touching them): 171,300
blob decodes against 171,301, one blob skipped planet-wide, because at
blob granularity every way blob touches every partition. Refused.

Routing way-reference observations into node-ID buckets on scratch,
decoding each way blob once, was refused on arithmetic, not measured:
12.4 billion refs at 16 to 24 bytes is 200 to 300 GB written and read
back, at a few GB/s as much time as the whole current run, on a check whose
contract uses no scratch. What remains of the rereads (each later
partition still decompresses every way blob and scans every ref) needs
fewer partitions: a lossless compressed coordinate store, or a node-side
lookup that leaves the way blobs read once.

## Reserved ID-set chunks materialise on first write (bygg, 2026-11-25, against `186acde8`)

`IdSet::pre_allocate` now reserves its direct chunks and an atomic setter
allocates each 4 MiB bit array on first write, instead of allocating the
whole floor range (about 2 GB for the node, way and relation floors) up
front. Planet, where every chunk is written, has to come out neutral:
`brokkr bench --iterations 1 ref-integrity --dataset planet`, interleaved,
base `--commit 186acde8` against the uncommitted variant (dirty rows):

| Arm | UUID | Wall |
|---|---|---:|
| base | `568c35ed` | 24.7 s (first after the build, cold) |
| variant | `6d868df2` | 20.6 s |
| base | `ec0fc3f3` | 19.9 s |
| variant | `04a8a61b` | 20.3 s |
| variant | `7b3d6bf0` | 20.3 s |
| base | `b5cd1500` | 20.0 s |

Warm cells: 20.3 s against 20.0 s, under 2 %, neutral. The win is on
small inputs: twelve concurrent pair-attribution test bodies in one
process went from 7.4 s to 0.19 s.

## A bare check reads an unindexed file once (bygg, 2026-11-25, against `0dccb796`)

Before: on an unindexed file `check::pair` ran the ID check's engine and
then the reference check's, each walking the header chain and reading every
blob (the pair's own walk discarded). After: one walk and one
`parallel_project_phase` over every blob, one projection for both checks;
the reference check's re-reads of dropped judgements and the `--full`
duplicate pass follow as before.

`brokkr bench --iterations 1 default-integrity --dataset planet --variant raw`
(`planet-20260223.osm.pbf`), interleaved, variant measured uncommitted on
`0dccb796` (stored as dirty rows):

| Arm | UUID | Wall |
|---|---|---:|
| base `0dccb796` | `555d1e7d` | 41.5 s |
| fused | `e4fa4059` | 21.1 s |
| base `0dccb796` | `1d50bb2d` | 36.8 s |
| fused | `85686a66` | 21.1 s |

Sidecar `85686a66`: `CHECKPAIR_UNINDEXED` 21,045 ms; the way re-read
phase and deferred resolve under 1 ms each (no blob re-read).

The node replay now skips IDs of other kinds (the pass's ID scratch may
hold relation IDs), a branch the indexed node phases also take. Indexed
default pair, same commit, interleaved: base `0e379bb2` 28.1 s (first
after the unindexed cells) and `4670a74b` 21.0 s; variant `4c3d3db7`
21.9 s and `6a27f41f` 21.2 s. Neutral.

## A bare check reads an indexed file once (bygg, 2026-11-24, against `3c729629`)

`check` with no selector (`--ids` with `--refs`) used to be two library
calls, each walking the header chain and reading every node and way blob.
It is now one call (`check::pair`) that walks once and reads each kind's
blobs once for both checks. Planet indexed, `default-integrity --dataset
planet`, interleaved `--iterations 1`, base `3c729629` (`--commit`)
against the working tree on it (dirty, stored as such):

| Arm | Wall | UUID |
|---|---:|---|
| base | 44.1 s | `f06ab0cd` |
| pair | 21.1 s | `d2ad34b3` |
| base | 37.0 s | `a8f2a0c5` |
| pair | 21.2 s | `9a25b81d` |

About -45 %. The phase split (`a8f2a0c5` against `9a25b81d`): the base
ran `VERIFYIDS_NODES` 9.1 s, `VERIFYIDS_WAYS` 7.7 s, `CHECKREFS_NODES`
9.3 s and `CHECKREFS_WAYS` 10.5 s; the pair ran `CHECKPAIR_NODES` 10.2 s
and `CHECKPAIR_WAYS` 10.7 s, each at about 30 cores, about 57 GB and 24 GB
read once instead of twice. Peak anon about 2.16 GB in both, the reference
check's node set. The standalone `check --refs`, whose code was only
refactored, is unchanged: `ref-integrity` 19.9 s base (`12461e5e`), 20.1 s
working tree (`058daf33`).

### check --refs: missing references in ID sets (bygg, 2026-10-27)

`23c53a0b` counts missing references into one `IdSet` per category
instead of one `i64` per missing occurrence sorted at the end. Valid
input, `check-refs --dataset planet --bench 1`, interleaved against the
parent `d353ef87`: 42.0 s (`739861b7`) and 41.9 s (`b3d8343d`) before,
41.5 s (`692de673`) and 41.6 s (`1b6bad0d`) after - neutral, as expected
with near-zero missing refs.

The case the change is for, a ways-only file where every way ref is
missing (`--snapshot ways-only`, a `cat --type way` output). These runs
exit 1, the check rightly failing; brokkr stores them since brokkr#45,
with `meta.exit_code=1`:

| Input | Commit | Wall | Peak RSS | UUID |
|---|---|---:|---:|---|
| europe ways-only | `d353ef87` (parent) | **300.9 s** | **25.2 GB** | `7cf2fa34` |
| europe ways-only | `79c14c13` | **15.9 s** | **2.0 GB** | `c8047161` |

The parent filled its vector in 25 s and then sorted it out of swap for
about 4.5 minutes on a 30.5 GiB host; the current code's peak is the node
bitset, the missing-node set over the same range and the decode buffers.
Its 15.9 s includes a cold 5.6 s schedule walk; an earlier unstored
warm-cache pair read 12.0 s against 5m28s. Denmark ways-only runs finish
in under a second, too short for the sampler to catch each phase's peak,
so they are not tabled.

## check reads an unindexed file once (bygg, 2026-11-01)

The header walk no longer puts an unindexed blob in every per-kind
schedule (`KindSchedules::Unindexed`). check `--ids` reads such a file in
one phase, judging each blob's IDs of every kind from one validation pass.
check `--refs` reads it in one combined phase that inserts each blob's
node IDs and judges its ways (and, under `--check-relations`, relations)
against the sets as they stand, reading again in the way or relation phase
only a blob whose judgement missed a reference.

Planet, interleaved `--bench 1`, base `2b1c6ba1` (stored, `--commit`)
against the working tree on it (`--force`, not stored). `pbf.raw` is
`planet-20260223.osm.pbf`, the indexed variant
`planet-20260223-with-indexdata.osm.pbf`.

| Command | Input | Base wall | Working tree wall |
|---|---|---:|---:|
| check `--refs` | unindexed | 51.25, 50.18 s (`1f1ac148`, `456dd944`) | 28.89, 28.84, 28.87 s |
| check `--ids` | unindexed | 69.58 s (`017965d8`) | 26.78 s |
| check `--ids --full` | unindexed | 70.32 s (`25c3d60b`) | 27.11 s |
| check `--refs` | indexed | 31.75, 31.53 s (`917d217e`, `d2648b33`) | 31.70, 30.64 s |
| check `--ids` | indexed | 29.53 s (`02167562`) | 29.68 s |
| check `--ids --full` | indexed | 30.42 s (`d81221ae`) | 30.26 s |

Unindexed check `--refs` -44 %, check `--ids` -61 %; the indexed cells
are unchanged within noise. The base's unindexed check `--refs` read the
file twice (`CHECKREFS_NODES` 22.5 s then `CHECKREFS_WAYS` 24.1 s, 86.8 GB
each at 22.5 cores); the working tree's `CHECKREFS_UNINDEXED` took 25.4 s
and the way phase re-read no blob (`checkrefs_way_blobs` 0 of 50,816):
on this sorted file no way's reference raced the node blob holding its
target. That one pass costs what the indexed file's two phases cost
together (13.5 + 11.6 s); the unindexed file's lower wall is its schedule
walk, 3.4 s against 5.7-6.1 s with indexdata to parse. Peak anon 2.13 GB
base, 2.00 GB working tree.

`--check-relations`, measured once brokkr's `check-refs` cell could pass
it: unindexed planet, interleaved `--bench 1`, base `2b1c6ba1` against
`ece03638` (both stored; `ece03638` carries the single-pass path above):

| Command | Input | `2b1c6ba1` wall | `ece03638` wall |
|---|---|---:|---:|
| check `--refs --check-relations` | unindexed | 72.62, 71.51 s (`09fe2081`, `75913388`) | 28.85, 29.15 s (`22a6c583`, `44119112`) |

-60 %. The base read the file three times (`CHECKREFS_NODES` 22.4 s,
`CHECKREFS_WAYS` 24.0 s, `CHECKREFS_RELATIONS` 21.5 s, about 86 GB each at
21.5-22.6 cores); `ece03638` read it once (`CHECKREFS_UNINDEXED` 25.3 s,
87.8 GB, 23.5 cores), and the relation phase re-read 2 of 50,816 blobs in
16 ms (`checkrefs_relation_blobs` 2, `checkrefs_way_blobs` 0): relations
then cost nothing over the plain check, 28.9 s. Peak anon 2.33 GB base,
2.24 GB `ece03638`.

## check --ids judges type order on unindexed input (bygg, 2026-11-01)

The unindexed pass of check `--ids` takes each blob's per-group kinds from
the validator (`GroupProjection::group_end` now carries the group's
`KindSet`, accumulated group-locally in place of the block-wide set it
joins) and reduces them to each kind's first and last `(blob, group)`
position. That touches every decode through the validator, by one set
union and one call per group. Planet, interleaved `--bench 1`, base
`ece03638` (stored, `--commit`) against the working tree on it
(`--force`, not stored):

| Command | Input | Base wall | Working tree wall |
|---|---|---:|---:|
| check `--ids` | unindexed | 26.86, 26.23 s (`e51fade9`, `7125af76`) | 26.42, 26.48 s |
| check `--ids` | indexed | 30.03, 29.71 s (`39471fc0`, `56b3604b`) | 29.58, 29.61 s |

Both within noise: no cost.

## check --ids --full proves an ordered kind duplicate-free (bygg, 2026-11-08, against `cbdb79f0`)

`--full` now runs the plain order scan first (which, until the 2026-11-18
section "check handles negative IDs exactly", recorded negative IDs as `IdOutOfRange`); a kind in strict `osm_id_cmp` order cannot hold
a duplicate and is final, and only a kind found out of order is read again
with its pre-allocated `IdSet`. Planet `planet-20260223-reindexed.osm.pbf`
(indexed, ordered), interleaved `--bench 1`, base `cbdb79f0` (stored,
`--commit`) against the working tree on it (`--force`, not stored):

| Arm | Walls | Peak anon (ways phase) |
|---|---:|---:|
| base | 26.87, 26.65 s (`bf61b8f6`, `d32e145d`) | 2,283 MB |
| working tree | 25.98, 25.95 s | 446 MB |

The wall difference (about 3 %, same sign in both pairs) sits at the noise
line; the nodes phase loses the set's 1.9 GB of page faults (minflt 393k to
28k). The memory drop is the result. Not measured: an unsorted file, where
each out-of-order kind costs one extra read at the old peak.

## check handles negative IDs exactly (bygg, 2026-11-18, against `f1fc6f76`)

The ID check's per-element judge gains one sign test (`has_negative_ids`)
and `--full` drops its out-of-range report: a negative now spills to the
duplicate pass's side set as an ID above the allocation does. `--refs` and
`--locations` lose refusal branches only. The cell is the one the change
reaches on positive input: `id-order --full yes`, denmark `--snapshot
unsorted` (every kind out of order, so the duplicate pass runs),
interleaved `--iterations 1` A B B A, base `f1fc6f76` (`--commit`) against
the uncommitted working tree:

| Arm | Walls |
|---|---:|
| base | 369 ms (`629e2a61`, first after the build, cold), 244 ms (`6e7ec2c0`) |
| working tree | 241 ms (`f3dc6755`), 239 ms (`cd2d04a7`) |

Against the warm base cell the working tree is within noise (-1 to -2 %):
no cost. No dataset holds a negative ID, so no cell measures one.

## Payloads validated where they lie (bygg, 2026-11-02, against `7feb4370`)

`check --locations` validated every blob by copying the worker's
decompressed payload into a fresh `Vec` and building a block from it
(memcpy, allocation, the table append's regrowth, a free), only for the
verdict. It now runs the validator on the borrowed bytes
(`read::block::validate_in_place`). Planet
`planet-20260223-altw-keep-untagged`, `brokkr check-locations --variant
altw-keep-untagged --bench 1`, both arms built in the main tree (HEAD
cells stored, change cells unstored `--force`), arm order alternated:

| Pair | HEAD | Change |
|---|---:|---:|
| 1 (HEAD first) | 208.1 s (`586c7a63`) | 200.5 s |
| 2 (change first) | 207.4 s (`13ddbf33`) | 201.9 s |
| 3 (HEAD first) | 206.7 s (`c17025ee`) | 206.6 s |

Neutral within noise: the medians differ by 2.6 %, pair 3 by nothing,
and in pair 3 the node pass (the phase every blob is validated in) is
19.9 s at 22.4 to 22.6 cores in both arms. Peak anon about 18.2 GB in
both, set by the partition store. The work removed is one payload
memcpy and allocation per blob, a few core-seconds against roughly
4,500 core-seconds per run, so no visible wall delta was expected. The
change landed as a simplification, not as a speedup: payload copies of
this kind (a borrowed decompressed payload copied into a block that is
built only to be validated or read once) are not worth hunting for wall
time, here or at the other sites.
Partition 1 is the run's noisiest phase: in some cells of either arm it
takes 3 million major faults and about 15 s longer, with every phase
after it unchanged.

multi-extract's bbox-only node classify now runs one projection pool
over every node blob (a passthrough candidate's validated bytes read
for its dense-only check before the block is built) instead of a block
pool for the rest and a raw pool that copied each candidate. Planet
default 5-region simple config, main-tree builds: HEAD 88.5 s (control
cell, not stored), change 88.2 s and 87.9 s; node classify 19.4 s in
the HEAD cell and 18.9 s in the second change cell. That config nominates no candidate (no planet node blob's bbox
lies inside a region), so this measures the restructured pass, not the
removed copy; extract `--simple`'s candidate validation likewise never
runs on the planet bbox and was not measured.

## History

### Check commands

#### check --ids fused validation and ID judging (bygg, baseline `5caa1101`)

The prototype judged IDs during block validation through a fallible sink
for indexed and unindexed input, including the `--full` proof pass.
Duplicate replay still used `KindIds`. The sink preserved dense-first
order and wrapping deltas, and unused packed columns used count-only
checks. Findings stayed provisional through validation and kind-claim
checks, with malformed-block errors taking precedence over sink errors.

Planet `id-order`, interleaved with `--iterations 1` on bygg. A was HEAD
`5caa1101` and B was the working tree on `5caa1101`.

| Arm | Wall | Run |
|---|---:|---|
| A | 23.1 s | `d6e809b1` |
| B | 22.3 s | `17ee6bb8` |
| A | 22.1 s | `96a7bf62` |
| B | 21.8 s | `37651a5e` |

The median wall time fell about 2 %, within noise. The second ID walk did
not bound planet `check --ids`. Decompression is the likely bottleneck.
Tier 1 and `pbfhogg-verify check-ids` on denmark and germany passed on B.
The measured effect did not justify changing the shared validator, so the
prototype did not land.

The [ported trial on Germany](#check---ids-judges-ids-during-validation-bygg-2026-11-29-12ce23ab)
later resolved a repeatable gain with the scoped validator.

#### check --refs (commits `8f0ccbb`, `053def6`, `fbf591c`, 2026-04-17)

Sequential main-thread consumer pegged at 100 % CPU on `RoaringTreemap::insert`
pre-swap. Step #1 swapped to `IdSetDense` (O(1) insert/contains, purpose-built
for dense-monotonic OSM IDs). Step #2 parallelized via `build_classify_schedules_split`
(one header walk, per-kind schedules) + three `parallel_classify_phase` phases.
The `roaring` crate dependency was dropped entirely from pbfhogg after
these landed.

| Dataset | Pre-swap | Post-swap (seq) | Post-parallel | Cumulative |
|---------|---------:|----------------:|--------------:|-----------:|
| Japan   | 56.7 s `09484939` | 33.1 s `1fd77d78` | **2.1 s** `4a347e3b` | 27× |
| Europe  | 426.2 s `fb042f27` | - | **33.6 s** `70ff6c5d` | 12.7× |
| Planet  | 1225 s (`7e9c2e9` baseline) | - | **72.5 s** `862547e4` | **16.9×** |

Europe phase breakdown post-parallel (UUID `70ff6c5d`):

| Phase | Wall |
|---|---:|
| SCHEDULE_SCAN_LOOP (one header walk, all kinds) | 14.8 s |
| CHECKREFS_NODES (parallel scan) | 11.2 s |
| CHECKREFS_WAYS (parallel scan) | 7.4 s |
| **Total** | **33.6 s** |

Planet phase breakdown post-parallel (UUID `862547e4`):

| Phase | Wall |
|---|---:|
| SCHEDULE_SCAN_LOOP (one header walk, 92 GB file) | 16.8 s |
| CHECKREFS_NODES (parallel scan) | 35.4 s |
| CHECKREFS_WAYS (parallel scan) | 20.2 s |
| CHECKREFS_DEFERRED_RESOLVE | 0 ms |
| **Total** | **72.4 s** |

Planet memory: peak 2.17 GB, p95 2.13 GB, p50 1.13 GB, 0 major page faults.
Pre-allocated `IdSetDense` for 14 B node IDs (1.6 GB resident for the
duration of phases 1+2) is the dominant contributor.

Plan target was 6-10 min at planet (post-step-#2 projection). Measured
1 min 12 s, ~5-8× under the plan floor. Step #3 (selective wire-format
parser) was not needed at these numbers.

#### check --ids --full (commits `855b3b2`, `0d71b3b`, 2026-04-17)

Only remaining `roaring` consumer before the swap. Streaming mode (default
`check --ids`) was constant-memory and unchanged; `--full` mode allocated
per-type `RoaringTreemap`s for duplicate detection. Swap mirrors
check-refs step #1 (adds `IdSetDense::set_if_new` / `set_atomic_if_new`
methods). Parallel rewrite mirrors check-refs step #2; uses the widened
`parallel_classify_phase` merge signature (`FnMut(usize, R)`) for
seq-ordered cross-blob monotonicity checks.

Post-fix planet re-bench (commit `ef6ce09`, 2026-04-18, UUID `c498fff0`,
`--bench 1`): 69.5 s / 1m10s, carrying both the `ca6711e` short-circuit
fix and the `aa3147c` `BlobReaderSource` seek-raw fix.

Planet phase breakdown:

| Phase | Wall |
|---|---:|
| pre-schedule setup (`ElementReader::open` + 3× `IdSetDense::pre_allocate` ~1.86 GB) | 22.2 s |
| SCHEDULE_SCAN_LOOP (one-pass header walk, 92 GB file) | 16.8 s |
| VERIFYIDS_NODES parallel scan | 36.6 s |
| VERIFYIDS_WAYS parallel scan | 17.0 s |
| VERIFYIDS_RELATIONS parallel scan | 0.5 s |
| **Total** | **93.1 s** |

Planet memory:

| Metric | Value |
|---|---:|
| Peak RSS | 2.22 GB |
| p95 RSS | 2.15 GB |
| p50 RSS | 644 MB |
| Major page faults | 0 (never touched swap) |
| Host available | ~27 GB |

`IdSetDense::pre_allocate` is ID-space bounded (14 B nodes + 1.5 B ways +
25 M relations ≈ 1.86 GB), not population-bounded, so planet peak RSS is
~the same as Europe.

---

