# Renumber

## Pass 1 worker framing on the streamed pool (bygg, 2026-12-01, against `0c629b3f`)

```sh
brokkr fstrim                                 # once, at the head of the suite
python3 scripts/evict_page_cache.py <input>   # before each cell
brokkr bench --iterations 1 --commit HEAD id-remap --dataset planet
brokkr bench --iterations 1 id-remap --dataset planet
```

A is `0c629b3f`: pass 1 streams beside the schedule walk and hands
uncompressed node blocks to the writer's framing jobs, so each of the
window's finished results holds a whole raw block until the consumer
takes it. B frames each block within the sure bound on the pass-1 worker
that rewrote it (`frame_owned_block_pipelined`, no tagdata), carrying the
framing result inside the task's result so the cross-blob order check
still outranks a framing failure; larger blocks still cross whole for the
consumer's cut. Default output (buffered, renumber's default
compression). Planet, interleaved:

| Order | Arm | Run | Wall | Pass-1 segment | Cores there | Segment peak | Command peak |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | A | `575b8e71` | 58.36 s | 34.9 s | 26.9 | 4.37 GB | 4.71 GB |
| 2 | B | `bf3ef3f3` | 60.29 s | 36.4 s | 21.9 | 2.66 GB | 3.88 GB |
| 3 | A | `0d46fcd1` | 61.72 s | 36.5 s | 25.2 | 3.79 GB | 4.36 GB |
| 4 | B | `de62c09e` | 67.33 s | 41.4 s | 18.0 | 2.65 GB | 3.81 GB |
| 5 | A | `60c9aeff` | 60.59 s | 35.7 s | 25.8 | 3.95 GB | 4.48 GB |
| 6 | B | `ac99c46f` | 67.74 s | 42.3 s | 17.6 | 2.59 GB | 3.86 GB |

The pass-1 segment is the `RENUMBER_EXT_SCHEDULE_START` row of
`brokkr sidecar --compare`, which runs to the walk's end; peaks are peak
anonymous memory. B was slower in every pair (+3.3, +9.1, +11.8%), the
whole loss in that segment; every later phase was within noise. B cut the
command peak by 0.55 to 0.83 GB and the pass-1 peak by 1.1 to 1.7 GB.
Not landed: a 3 to 12% planet wall regression does not buy the memory.
Pass 1 ending with the walk did not hide the codec work. Busy cores in
the segment fell by about a quarter: compression on a worker still holds
back that worker's next read, and the walk stretched with pass 1. This
closes inline worker framing on the streamed pass 1; framing on the
writer's pool before ordered delivery is a different mechanism and
remains unmeasured.

## Pass 1 on the schedule walk's stream (bygg, 2026-12-01, against `50758125`)

```sh
python3 scripts/evict_page_cache.py <input>   # cold cells only, before each
brokkr bench --iterations 1 --commit HEAD id-remap --dataset germany
brokkr bench --iterations 1 id-remap --dataset germany
brokkr fstrim                                 # once, at the head of the planet suite
brokkr bench --iterations 1 --commit HEAD id-remap --dataset planet
brokkr bench --iterations 1 id-remap --dataset planet
```

A is `50758125`, whose schedule walk completes before pass 1 starts. B
runs the walk on its own thread and hands each node blob, with its base
new ID, to pass 1 as the walk finds it (pass 1 on the dispatching
streamed pool); the node range check and framing refusals still cover the
whole file and outrank pass 1's errors. B sizes the node and way sets from
the file size alone. B used the streamed pool's default window (240 tasks
at width 30); B′ is B with that window cut to width plus the result
channel depth (62), the landed form. Default buffered output.

Germany, input evicted before each cell:

| Order | Arm | Run | Wall | Walk | Pass 1 end |
|---|---|---|---:|---:|---:|
| 1 | A | `bbd443d0` | 4.107 s | - | - |
| 2 | B | `1097ef34` | 3.696 s | - | - |
| 3 | B | `3fbd2059` | 3.676 s | 1906 ms | 1909 ms |
| 4 | A | `9b16ba01` | 4.093 s | 1239 ms | 2322 ms |
| 9 | B′ | `1fa51d97` | 3.747 s | - | - |
| 10 | A | `97e5710e` | 4.084 s | - | - |

Germany, warm:

| Order | Arm | Run | Wall |
|---|---|---|---:|
| 5 | B | `9d036856` | 2.680 s |
| 6 | A | `a190ba8e` | 2.701 s |
| 7 | B | `29838e75` | 2.717 s |
| 8 | A | `cba461fe` | 2.726 s |
| 11 | B′ | `69f94cf6` | 2.771 s |

Cold, B is 10% faster and B′ 8%. Warm is within noise (B′ about 2% over
the A cells, one cell, not chased). Under the overlap the walk stretches
from 1.24 s to 1.9 s, since pass 1's payload reads now share the drive
with it, and pass 1 ends with the walk: the walk is the cold critical
path. Stage 2d needs the complete way schedule, so ending pass 1 before
the walk's tail would not shorten it. Peak anonymous memory was the same
in both arms (2.6 GB).

Planet, one `brokkr fstrim` at the head of the suite, input evicted
before each cell except the first (the eviction command named the wrong
file; only Germany cells ran before it, and planet is far larger than
the page cache):

| Order | Arm | Run | Wall | Walk | Pass 1 end | Peak anon |
|---|---|---|---:|---:|---:|---:|
| 1 | A | `69b241cf` | 63.07 s | - | - | - |
| 2 | B | `b835f9c7` | 59.07 s | - | - | - |
| 3 | B | `e667b3dc` | 61.54 s | 36.2 s | 36.2 s | 6.15 GB |
| 4 | A | `453f4f2d` | 64.82 s | 6.6 s | 39.3 s | 4.41 GB |
| 5 | B′ | `416e57f1` | 59.30 s | - | - | 4.74 GB |
| 6 | A | `9ce284a3` | 79.62 s | - | - | 4.34 GB |
| 7 | B′ | `2c3c74b5` | 90.49 s | - | - | 4.93 GB |

Cells 1 to 5 are matched: B and B′ are 4 to 9% faster than A. Cells 6
and 7 drifted on unchanged code (A ran 15 s slower than its earlier
cells, B′ 31 s) after five back-to-back planet runs, and decide nothing
about wall time; their peaks still count. B's peak was 1.7 GB above A's
from the start of pass 1: with the default window every finished node
block waits in its own task channel, 240 of them, where the counted pool
keeps about its 32-slot result channel plus one per worker. B′ cuts the
window to that run-ahead, leaving 0.3 to 0.6 GB above A.

## R1 beside stage 2d (bygg, 2026-11-30, against `1d28186c`)

```sh
brokkr bench --iterations 1 --commit HEAD id-remap --dataset germany
brokkr bench --iterations 1 id-remap --dataset germany
python3 scripts/evict_page_cache.py <input>   # cold cells only, before each
brokkr bench --iterations 1 --commit HEAD id-remap --dataset planet
brokkr bench --iterations 1 id-remap --dataset planet
```

A is `1d28186c`. B runs the unchanged serial R1 scan on its own thread
from the start of stage 2d and admits its result where R1 used to start,
after the way count check. B's `RENUMBER_EXT_R1_SCAN` pair marks the scan;
`RENUMBER_EXT_R1` keeps marking the main-thread span (way rank, admission,
relation rank). Default buffered output.

Germany, warm (first A cell `1543bb60`, 4.354 s, ran cold and is not
paired):

| Order | Arm | Run | Wall | Stage 2d | R1 scan | R1 | R2d |
|---|---|---|---:|---:|---:|---:|---:|
| 2 | B | `22289211` | 2.699 s | - | - | - | - |
| 3 | A | `d9796252` | 2.949 s | - | - | - | - |
| 4 | B | `a72c357a` | 2.709 s | - | - | - | - |
| 5 | A | `5ee3506c` | 2.977 s | 1299 ms | - | 260 ms | 181 ms |
| 6 | B | `780bd48c` | 2.718 s | 1304 ms | 520 ms | 8 ms | 178 ms |

Germany, input evicted before each cell:

| Order | Arm | Run | Wall | Stage 2d | R1 scan | R1 | R2d |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | A | `64a8ce92` | 4.346 s | - | - | - | - |
| 2 | B | `94010f25` | 4.062 s | - | - | - | - |
| 3 | B | `c0465790` | 4.093 s | 1453 ms | 666 ms | 7 ms | 180 ms |
| 4 | A | `037e2187` | 4.389 s | 1439 ms | - | 273 ms | 174 ms |

Planet, one `brokkr fstrim` at the head of the suite, input evicted
before each cell:

| Order | Arm | Run | Wall | Pass 1 | Stage 2d | R1 scan | R1 | R2d |
|---|---|---|---:|---:|---:|---:|---:|---:|
| 1 | A | `afd5ba50` | 74.76 s | 36.73 s | 24.94 s | - | 4.36 s | 1.37 s |
| 2 | B | `183e5bfb` | 63.64 s | 32.66 s | 22.48 s | 8.81 s | 10 ms | 1.58 s |
| 3 | B | `6b402ceb` | 62.28 s | 32.32 s | 21.76 s | 7.94 s | 12 ms | 1.49 s |
| 4 | A | `209748bd` | 65.61 s | 32.36 s | 22.00 s | - | 2.66 s | 1.34 s |

Stage 2d did not lengthen in any cell: the scan, slowed to two to three
times its serial span by sharing the stage's cores and reads, finished
well inside it. Germany saved 250-270 ms warm and about 280 ms cold,
the whole serial R1 span. On planet, A1 ran first after the trim and lost
time in pass 1 and stage 2d as well. Against A2, B saved 2.0-3.3 s
(3.0-5.1%). R2d took 0.15-0.23 s longer, because the relation section
was read about 14 s before R2d rereads it rather than just before it.
Landed. The parallel R1 decode trial below would have left about 60 ms
of serial tail and needed owned payloads across threads; overlapping
removes the span and keeps the scan's borrowed payloads on one thread.

## Batched lookups and interleaved ranks re-judgment (bygg, 2026-11-29, against `39b35a2b`)

The earlier planet trial combined the two changes in its interleaved arm.
Here A is HEAD `39b35a2b`. The batching arm decodes, ranks and encodes
way references and relation members in groups of 32. The interleaving
arm pairs membership bits with rank in frozen chunks.
The timing arms use the existing stage counters without the prototype's
sampled lookup timers.

```sh
brokkr bench --iterations 1 --commit HEAD id-remap --dataset germany --variant indexed
brokkr bench --iterations 1 id-remap --dataset germany --variant indexed
```

The 4,748,739,680-byte input was read sequentially before each cell.
`fincore` confirmed full residency. Wall is the CLI child time. Stage
2d uses the matching START and END markers. Rewrite worker time sums
the inclusive `stage2d_reframe_ns` timer over way blobs. Flush is
`writer_flush_ns`.

### Batching

| Pair | A run | B run | Wall A / B (ms) | Stage 2d A / B (ms) | Way rewrite A / B (worker-s) | Flush A / B (ms) |
|---|---|---|---:|---:|---:|---:|
| 1 | `aca130df` | `2af70b89` | 3399.931 / 3467.522 | 1293.1 / 1348.3 | 26.074 / 27.994 | 479.7 / 477.7 |
| 2 | `dbc9d96e` | `5edd8e04` | 3432.747 / 3451.085 | 1290.9 / 1342.0 | 26.122 / 28.165 | 501.7 / 468.2 |
| 3 | `7ca5b0a7` | `f8810856` | 3400.057 / 3467.380 | 1289.2 / 1358.6 | 25.974 / 28.079 | 468.2 / 461.5 |
| 4 | `a01d0ab6` | `59a8b944` | 3377.572 / 3392.447 | 1287.1 / 1352.5 | 26.241 / 28.252 | 458.7 / 399.4 |

Batching lost all four pairs, with a median paired loss of 42.8 ms
(1.26%). Stage 2d took 51 to 69 ms longer and its workers spent 1.92
to 2.11 more seconds rewriting. Relation rewrite took 0.75 to 0.81
worker-s across both arms. Flush was shorter with batching in every
pair. All sampled process disk reads, at most 132 KiB per cell, occurred
after R2d. Peak anonymous memory ranged from 2,551 to 2,574 MiB across
both arms.

Keep scalar reference lookup. The batch loops need separate ID and rank
buffers and must defer a way's decode error until earlier refs have been
resolved. That preserves error precedence at the cost of additional
state and three passes over each batch.

### Interleaved ranks

| Pair | A run | B run | Wall A / B (ms) | Stage 2d A / B (ms) | Way rewrite A / B (worker-s) | Node rank build A / B (ms) | Flush A / B (ms) |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | `80491da4` | `528555ff` | 3378.967 / 3774.803 | 1294.6 / 1228.3 | 25.883 / 22.407 | 71 / 488 | 440.7 / 437.3 |
| 2 | `00f4de1d` | `55746ed1` | 3397.836 / 3779.533 | 1284.9 / 1231.8 | 26.271 / 23.078 | 72 / 489 | 480.5 / 442.7 |
| 3 | `75f71fc1` | `30626660` | 3378.828 / 3773.573 | 1295.4 / 1223.3 | 26.134 / 23.192 | 70 / 487 | 442.8 / 444.9 |
| 4 | `588a637c` | `94122ad9` | 3412.713 / 3788.070 | 1295.8 / 1217.6 | 25.785 / 22.905 | 69 / 487 | 475.9 / 467.5 |

Interleaving cut 2.88 to 3.48 worker-s from the way rewrite and 53 to
78 ms from stage 2d in every Germany pair. R2d shrank 16 to 24 ms.
Building the node rank index cost an extra 417 to 418 ms and the way
rank build an extra 43 to 46 ms. The whole command took 375 to 396 ms
longer. Peak sampled anonymous memory rose from 2.47-2.51 GiB to
4.82-4.88 GiB. The only sampled disk read was 16 KiB during the first
interleaved cell's flush. Every Germany timing cell wrote 5,389,348,706
bytes and reported 499,677,776 elements and 1,268,068 orphan references.

All timing cells started with zero sampled host writeback. Dirty memory
at the timed start was 586.5 MiB in batching B3 and 166.5 and 364.7 MiB
in rank A1 and A2. The remaining Germany timing cells started below
30 MiB. The way rewrite differences have the same sign in the pairs
with low dirty memory on both sides. Stage 2d averaged 31.1 to 31.6
busy cores and recorded no sampled major faults or process disk reads.

### Germany hotpath

The same commands with `--hotpath` before `id-remap` profiled
`stage2d_parallel_way_assembly`. All three profiles recorded zero
sampled process disk reads.

| Arm | Run | Wall (ms) | Stage 2d (ms) | Way rewrite (worker-s) |
|---|---|---:|---:|---:|
| HEAD | `7a9a49b8` | 3413.688 | 1294.0 | 26.791 |
| Batching | `9d231590` | 3502.670 | 1359.2 | 28.197 |
| Interleaving | `8fa89a99` | 3739.566 | 1205.2 | 22.810 |

### Cold-cache planet interleaving

Planet has 16.8 times as many ways as Germany to amortize the rank
build. The rank-only arm ran in A1, B1, B2, A2 order using the same
commands with `--dataset planet`. Before each cell, `dd iflag=nocache
count=0` evicted the input and `fincore` confirmed zero resident pages.
Host writeback was zero at every timed start. Initial dirty memory
was 567.3 MiB in A1 and 1.8 to 13.1 MiB in the following cells. All
cells read 85.92 to 86.14 GiB in sampled process reads, wrote
109,442,890,878 bytes and reported 11,627,453,260 elements.

| Pair | A run | B run | Wall A / B (s) | Pass 1 A / B (s) | Stage 2d A / B (s) | Way rewrite A / B (worker-s) | Flush A / B (s) | Peak anon A / B (GiB) |
|---|---|---|---:|---:|---:|---:|---:|---:|
| 1 | `00a34222` | `5faebb75` | 75.633 / 82.990 | 37.337 / 48.547 | 25.296 / 21.653 | 271.319 / 259.006 | 0.269 / 0.212 | 4.34 / 6.94 |
| 2 | `83b757ae` | `376cf5d4` | 73.553 / 72.855 | 39.616 / 38.605 | 23.027 / 22.385 | 300.619 / 256.289 | 0.240 / 0.805 | 4.61 / 6.13 |

In the first pair, B took 7.357 s longer overall and 11.210 s longer
in pass 1. Mean device write wait during pass 1 rose from 11.01 to
35.38 ms. In the reverse pair, B saved 0.698 s overall and 1.011 s in
pass 1, where write wait fell from 23.05 to 19.06 ms. The new rank
layout is built after pass 1. Adding node and way rank build time cost
462 ms in the first pair and 440 ms in the second. The way stage
shrunk in both pairs, but its device write wait also fell from 18.28 to
8.42 ms and from 10.24 to 8.93 ms. The warm Germany cells isolate the
rewrite saving. The cold planet pairs leave the wall gain unresolved.

Keep separate rank prefixes. Interleaving speeds up the rewrite
itself, and on Germany the extra serial build costs more than the
rewrite saves. The implementation adds a frozen variant to the mutable
chunk enum, with special cases for query, iteration, allocation and
mutation. That cost in shared code and the Germany loss settle this
port without more planet cells. The existing stage counters and the
hotpath profiles supplied the attribution, so the lookup probes were
removed from the port.

### Validation

`brokkr check` on the combined port passed with 18,423 test executions.
The prototype's parity tests covered batch boundaries, wire-error order
and rank queries across both signs and bitmap chunk layouts.
Indexed Denmark renumber passed against osmium in run
`1795972667-80-1a2537e4eb20c7b7`. The default verifier launcher lost
its plan, so the retry supplied the Brokkr-built combined artifact
`7dfc5fccbf531fe57dd4c481801e0577` with `--pbfhogg`.

## Local rewrite and relation tail budget (bygg, 2026-11-29, `d1ea5de8`)

```sh
brokkr bench --iterations 1 --hotpath id-remap --dataset germany --variant indexed
brokkr results 382318a6 --top 18
brokkr sidecar 382318a6 --durations --human
brokkr sidecar 382318a6 --human
brokkr sidecar 382318a6 --counters --human
brokkr sidecar 26bfcf75 --durations --human
```

Indexed Germany `382318a6` ran with temporary attribution counters on
`d1ea5de8` and took 3.418 s. The header schedule held 62,461 descriptors,
each 72 bytes, with 5.91 MB of allocated vector capacity. It used
positional scheduling and ranked sets throughout. Compact sorted element
records concern the sort sweep's internally disordered input branch.
[Denmark sorted-view budget](sort.md#sort-view-collection-on-intra-blob-disorder-bygg-2026-11-29-d1ea5de8).

| Work | Measured budget |
|---|---:|
| Dense-node scan and copy into `other_fields` | 0.133 worker-s |
| Dense-node assembly through element, group and final block | 1.726 worker-s across 53,654 blobs |
| Way splice and append through group and final block | about 1.69 worker-s |
| Relation splice and append through group and final block | about 27 worker-ms |
| Strict preliminary relation `memids` and `types` count | about 116 worker-ms |

The dense scan staged 5.42 GB of unaffected fields, or 21.69 GB across
the four copies including the final output. The three assembly steps
alone cost 61 ms at the observed 28.3-core rate. The scan includes
required framing checks. Estimated way assembly is about 54 ms at
31.1 cores. The probe timed 135,868 of 69,566,449 ways and 27,560 of
881,918 relations, varying the sample offset by blob. It subtracted
the empty timer and capped the short splice samples at 1 microsecond.
Relation member counting costs about 19 ms at the six-worker cap, or
27 ms at the observed reframe concurrency. The entire R2d span was
175 ms including decompression, lookups, splicing and handoff.

Close locally flattening the wire copies and replacing the strict
member pre-walk with lockstep decoding. The potential saving is a
fraction of the measured assembly and pre-walk, since the final block
write, strict varint checks, typed lookups and member output still run.
Keeping the preliminary check also reports malformed or mismatched
arrays before member mapping errors inside the same relation.

R1 took 258 ms at 1.1 busy cores, with no sampled reads from disk.
Way rank took 8 ms. Collecting relations took 250 ms, including 233 ms
inflating 111 blobs, 5 ms reading and 12 ms parsing and inserting IDs.
The older planet cell `26bfcf75` on the working tree at `e8fd4597`
spent 2.492 s in R1 in a 58.84 s build. The Germany split isolates
decompression as the candidate for parallel work inside R1. The temporary
attribution counters were removed.

### Bounded parallel R1 decode trial

```sh
brokkr test relation_order_error_precedes_a_later_blob_decode_error --sweep all
brokkr check
brokkr run --with pbfhogg pbfhogg-verify -- renumber --dataset denmark
brokkr bench --iterations 1 --commit HEAD id-remap --dataset germany --variant indexed
brokkr bench --iterations 1 id-remap --dataset germany --variant indexed
```

The last two commands ran in A/B/A/B order on bygg, with A at `d1ea5de8`
and B on its working tree. B used up to six positional read and decode
workers with a six-blob window and pooled decoded buffers. The consumer
kept the existing strict wire and ID checks in file order. The regression
test passed, including refusal of an earlier duplicate relation ID with a
later corrupt blob and no output publication. `brokkr check` passed with
18,232 test executions. Denmark renumber passed its osmium comparison in
verify run `1795922691-175-b07aad278fc9619a`. All four Germany cells
reported 499,677,776 output elements and 1,268,068 orphan references.

| Cell | Run | Child wall | R1 | Flush after R2d | Peak sampled anon |
|---|---|---:|---:|---:|---:|
| A1 | `516b2040` | 4.896 s | 271 ms | 559 ms | 2,597,456 kB |
| B1 | `cdffa70f` | 3.236 s | 62 ms | 505 ms | 2,631,344 kB |
| A2 | `0f186f00` | 3.430 s | 257 ms | 478 ms | 2,642,724 kB |
| B2 | `85c1a26e` | 3.453 s | 64 ms | 689 ms | 2,625,780 kB |

R1 is from `brokkr sidecar RUN --durations --human`. Flush is the segment
after `RENUMBER_EXT_R2D_END`, which encloses `writer.flush()`. Disk reads
and peak anonymous memory are from `brokkr sidecar RUN --human`. A1 read
3.91 GiB from the device in the reported phases, and the other three
cells had zero sampled device reads. A1 took 1.275 s before pass 1 versus
32-33 ms in the warm cells. R1 saved 193 ms in the warm pair. The flush
that followed R2d took 211 ms longer in B2 and the whole run was 0.7%
slower. The two pairs did not establish a repeatable wall gain beyond 3%,
so the serial scan was restored. The local decode saving is established.
A whole-command comparison needs matched warm inputs and writer state.
Superseded by "R1 beside stage 2d" above, which takes the scan off the
critical path instead of parallelising it; the trial patch was deleted.

## Worker framing on every rewrite stage (bygg, 2026-11-30, `5d4e90ef`)

```sh
brokkr bench --iterations 1 --commit HEAD id-remap --dataset germany
brokkr bench --iterations 1 id-remap --dataset germany
brokkr bench --iterations 1 --commit HEAD id-remap --dataset planet
brokkr bench --iterations 1 id-remap --dataset planet
```

A is `5d4e90ef`. B frames each block within the sure bound on the
rewrite worker, in pass 1, stage 2d and R2d. The framing result travels
with the item, and the consumer reports a framing failure only after
cross-blob order admits the blob. Larger blocks cross whole and are cut
on the consumer, as in A, because cutting on the worker would let every
window task hold all of a fanned-out cut's pieces. Every cell wrote the
same bytes (Germany 5,389,348,706).

The HEAD reprice `5a0207b3` took 2.989 s. It spent 1.03 s in writer
permit wait, 1.26 s in backend handoff and 824 ms with stage 2d waiting
for the ordered head. Stage 2d ran at about 30 of 32 cores.

Germany:

| Order | Arm | Run | Wall | Peak anonymous |
|---|---|---|---:|---:|
| 1 | A | `5a0207b3` | 2.989 s | - |
| 2 | B | `f2494f94` | 2.948 s | 2.44 GB |
| 3 | A | `da195b81` | 2.972 s | 2.64 GB |
| 4 | B | `836683a6` | 2.958 s | 2.44 GB |
| 5 | A | `6aafb343` | 3.039 s | 2.62 GB |

Planet, in the same suite as the external ALTW cells, after them
(reference/performance/add-locations-to-ways.md):

| Order | Arm | Run | Wall | Pass 1 | Stage 2d | R1 | R2d |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | A | `52427248` | 73.2 s | 38.4 s | 23.3 s | 3.3 s | 1.33 s |
| 2 | B | `8ce66748` | 75.1 s | 43.6 s | 25.1 s | 2.6 s | 2.19 s |
| 3 | A | `90246c69` | 77.7 s | 47.2 s | 25.3 s | 3.0 s | 1.36 s |
| 4 | B | `d19e9ada` | 105.3 s | 60.8 s | 36.2 s | 5.0 s | 2.21 s |

Germany favoured B by 1-3% on wall and 7% on peak memory. Planet did
not: R2d took 0.85 s longer in both pairs, and pass 1 and stage 2d were
longer in both. The stage 2d workers spent 166-288 summed seconds in
pread, and the consumer waited on the ordered head for about the whole
stage. With A, the writer's pool compresses while the workers wait on
reads. With B, compression joins those waits on the workers. Renumber
flushes the writer after R2d, so some of A's framing work runs past the
R2d boundary. That moves time between phases without removing it. Not
landed. The comment at `run_rewrite_stage` records it.

## Ordered rewrite and writer admission (bygg, 2026-11-29, `d9961909`)

```sh
brokkr bench --iterations 1 id-remap --dataset germany --variant indexed
```

Run `f4bd0c7b` took 3.390 s. Pass 1 took 1.033 s, including 408 ms
waiting for the ordered head and 613 ms submitting output. Stage 2d
took 1.279 s, including 814 ms waiting for the ordered head and 462 ms
submitting output. Across the run the writer waited 949 ms for framing
permits and 2.5 ms for delivery credits. Its reorder slots held up to
23.64 MB. Compression took 58.79 summed worker-seconds and backend
handoff took 1.23 s on the writer.

Defer worker framing here. Renumber's ordered consumer currently checks
cross-blob order before submitting a rewrite and handles any final
size cut. A local trial has to preserve that refusal order and budget
codec work alongside the substantial backend handoff.

### Node worker framing (bygg, 2026-11-29, against `29ff24a1`)

```sh
brokkr bench --iterations 1 --hotpath id-remap --dataset denmark --variant indexed
```

HEAD profile `e7f40107` took 589 ms in the CLI child. The 166 ms node
pass spent 88.4 ms submitting output and 74.7 ms waiting for the ordered
head. The 107 ms way pass spent 17.8 ms submitting output and 88.5 ms
waiting for the head. All stages accumulated 76.6 ms of writer permit
wait, 23.66 MB peak writer reorder capacity and 5.19 worker-seconds of
compression. The writer flush took 155.6 ms. Denmark has enough node
submission work to price this slice without Germany or planet.

The trial frames the node pass's ordinary blocks on the rewrite workers
and sends finished frames through the current ordered result window.
Cross-blob order is checked before a frame or its error is consumed.
Blocks that may need a payload-size cut still reach the ordered cut and
writer, preserving its refusal order and bounded output staging.

The interleaved timing cells used the same workload without `--hotpath`.
A used `--commit HEAD`. All four wrote 558,794,720 bytes, and both trial
cells passed exactly 6,562 pre-framed node blobs to the writer. `brokkr
check` passed 18,322 tests across seven sweeps. Indexed Denmark verifier
run `1795947515-78-fc66d9c68b00b522` passed on the trial artifact
`32be2b8190ef9815ef6275157447f9dd`.

| Arm | Run | Child wall | Node pass | Node submit | Node ordered receive | Writer flush | Peak anonymous |
|---|---|---:|---:|---:|---:|---:|---:|
| A1 | `af7564a1` | 673.6 ms | 169 ms | 89.7 ms | 77.4 ms | 225.6 ms | 1,806.5 MiB |
| B1 | `f3c3e31c` | 534.1 ms | 148 ms | 20.0 ms | 125.2 ms | 130.3 ms | 1,837.7 MiB |
| A2 | `0af2a08f` | 633.9 ms | 170 ms | 98.2 ms | 69.0 ms | 206.0 ms | 1,788.0 MiB |
| B2 | `9f62779e` | 776.5 ms | 145 ms | 18.3 ms | 123.7 ms | 376.5 ms | 1,845.8 MiB |

The node pass shortened by 21-25 ms in both pairs. Writer permit wait
fell from 96-102 ms to 49-51 ms. More of the node pass moved into ordered
receive, so the 70-80 ms submission gain greatly overstates the change
in phase duration. Writer reorder capacity rose from 21-23 MB to 25-50 MB,
and peak anonymous memory rose 31 and 58 MiB. The measured wall fell 20.7%
then rose 22.5%, largely with the final writer flush, which varied by
95 and 170 ms. The two phase comparisons attributed no sampled input
disk reads to the node scans.

Restore the existing handoff. This node-only trial did not clear the
wall or memory gate. The way-pass handoff on large workloads and its
overlap with backend writes remain separate questions.

## Paged ID sets and the single-search rank (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Reserved chunks now materialise 64 KiB pages on first write instead of a
whole 4 MiB bitmap, and `rank_if_set` reuses the found index and the
membership word. Planet `id-remap`, `--iterations 1` interleaved:
`1361533e` 66 s `94e21544`, 67 s `62701660`; `da1f1a55` 68 s `7a838d85`,
67 s `c648d2e7`. Neutral on dense input, as required; the change is for
sparse-ID inputs, which no registered dataset has (a unit test bounds a
sparse set's materialised storage).

## Renumber (external mode)

Planet-scale renumber uses O(1) lookups in ranked ID sets
(`RankedIdSet`), replacing the original 256-bucket radix partition.
Wire-format splice rewriters
for all three element types - pass 1 (dense and plain nodes), stage 2d (ways),
and R2d (relations) - patch only the ID/ref fields and copy everything
else verbatim as raw bytes. No BlockBuilder, no PrimitiveBlock
construction. Pass 1 and stage 2d run work-stealing workers sized from
the host, uncapped; both record old IDs in one shared,
pre-allocated `IdSet` per kind, one atomic OR per 64-ID word run.
R2d: parallel with inline rank() dispatch (relation_map replaced by
`relation_id_set.rank()`). All member-ref lookups via
`node_id_set.rank()` + `way_id_set.rank()` inline - no flat temp
files. Zero scratch disk usage. Single shared input fd across all
data phases (the header read and the schedule walk have their own).
Atomic index dispatch (no `Arc<Mutex<Receiver>>`). Output
defaults to zlib:1.

### Current baseline (planet, `e8fd4597` with pass 1 at host width, bygg, 2026-11-26)

`id-remap` `--iterations 1`, cells `d843fa67` and `26bfcf75`: 64.5 s and
58.8 s. Pass 1 31.9 / 31.3 s at 30 workers, stage 2d 22.0 / 22.5 s, R1
2.6 / 2.5 s, R2D 1.35 s; peak RSS about 3.9 GB. See "Pass 1 at host
width" below.

## History

### Batched lookups and interleaved ranks, neutral (bygg, baseline `b25180b3`)

The prototype rewrites references in batches of 32 and offers an opt-in
interleaved membership and rank word layout in `idset.rs`.
[Isolated re-judgment](#batched-lookups-and-interleaved-ranks-re-judgment-bygg-2026-11-29-against-39b35a2b).

On bygg, A is HEAD `b25180b3` and B is the working tree on
`b25180b3`. The planet cells ran interleaved with `--iterations 1`, with
one `fstrim` at the head of the planet suite. The workload was `id-remap --dataset planet`.

| Cell | Run | Wall | Layout |
|---|---|---|---|
| A | `fd3e7a69` | 1m05s | Existing |
| B | `21925bb3` | 1m05s | Existing |
| A | `ed2c7c2f` | 1m05s | Existing |
| B | `c9509d73` | 1m06s | Existing |
| B | `742a7121` | 1m03s | Interleaved |
| A | `0411977c` | 1m06s | Existing |
| B | `b66f0d48` | 1m05s | Interleaved |

On `c9509d73`, `stage2d_sampled_lookup_ns` totaled 196.6 ms out of
397.6 ms in `stage2d_sampled_reframe_ns` across 18 sampled blobs. The
stage 2d span was 23.6 s. Lookup accounted for about half of sampled
rewrite time. Batching was neutral and the interleaved layout's roughly
2-3 % difference was within noise. Stage 2d may be bound by work these
lookup changes do not touch.

The prototype did not land. The interleaved layout would roughly double
bitmap storage. This trial covered renumber. Separate attribution on
sparse add-locations-to-ways priced the resident rank work, whose index
competes with the mapped coordinate store. [Sparse lookup measurements](add-locations-to-ways.md#sparse-pass-2-rank-and-coordinate-loads-bygg-2026-11-29-a441cd21).
Germany `renumber` verification
passed on bygg with all three trial changes in the working tree on `b25180b3`.

### Renumber

#### Pass 1 at host width (planet, baseline `e8fd4597`, bygg, 2026-11-26)

Pass 1 was capped at 12 workers on Germany evidence (the same pass 1
span at 12 and 28, with result-send waits at 28). On planet at 12 the
shape is the opposite: the consumer waits for results almost the whole
span and the writer is starved. One matched suite after `brokkr fstrim`,
order A B B A, baseline `--commit e8fd4597` at 12, variant uncommitted
with the cap lifted, so 30 workers on this 32-thread host:

| Cell | Arm | Wall | Pass 1 span | consumer recv wait | consumer write | `pass1_decompress_ns` |
|---|---|---:|---:|---:|---:|---:|
| `ddcd8e4e` | 12 | 67.4 s | 33.9 s | 33.4 s | 0.44 s | 187 s |
| `d843fa67` | 30 | 64.5 s | 31.9 s | 11.2 s | 20.7 s | 386 s |
| `26bfcf75` | 30 | 58.8 s | 31.3 s | 8.7 s | 22.6 s | 385 s |
| `ed934415` | 12 | 65.6 s | 39.0 s | 38.5 s | 0.42 s | 183 s |

Pass 1 medians 36.4 s against 31.6 s, about -13 %, same sign in both
pairs (-2.0 s and -7.7 s). The walls carry a 0.2-7 s pre-pass-1 setup
spread unrelated to the arm, so the pass 1 span is the reading. At 30
the pass 1 cores rise from 18 to 29, per-blob worker time roughly
doubles (SMT sharing with the writer's framing pool). The pass 1
consumer spends 21-23 s writing, as measured by `pass1_consumer_write_ns`.
For cell `26bfcf75`, `ordered_pool_result_send` (84 s) and
`writer_pipeline_send` (198 s) are cumulative wait totals across the
whole run. Use counter deltas across the pass 1 markers for stage attribution.
Peak RSS about +0.3 GB. Verdict: cap removed; pass 1
takes the host width like stage 2d. No intermediate cap was measured,
and none has a basis here.

#### Current baseline before the cap was lifted (planet, commit `b17276bc` plus word-batched ID sets, bygg, 2026-11-26)

`id-remap` `--iterations 1`, cells `53b1ae16` and `d436f9a5`: 66.1 s and
65.5 s. Pass 1 34.0 / 33.8 s, stage 2d 21.9 / 22.0 s, R1 2.4 s, R2D
1.3 s; peak anon 3.6-3.7 GB. See "Word-batched ID set insertion" below.

#### Word-batched ID set insertion (planet, baseline `b17276bc`, bygg, 2026-11-26)

Pass 1 and stage 2d recorded each old ID with its own
`fetch_or(Relaxed)` on the shared set. They now go through
`AtomicWordBatch` (`crates/lib/src/idset.rs`), which ORs IDs of the
same 64-bit word into a local mask and publishes one `fetch_or` per run
of IDs in a word within a blob. One matched suite after `brokkr fstrim`,
order A B B A:

| Cell | Arm | Wall | Pass 1 span | `pass1_reframe_ns` | `stage2d_reframe_ns` |
|---|---|---:|---:|---:|---:|
| `675bcf67` | baseline | 67.1 s | 35.4 s | 80.6 s | 362 s |
| `53b1ae16` | batched | 66.1 s | 34.0 s | 45.0 s | 387 s |
| `d436f9a5` | batched | 65.5 s | 33.8 s | 44.6 s | 389 s |
| `6af731c3` | baseline | 72.1 s | 40.3 s | 78.8 s | 311 s |

Verdict: kept. Pass 1 rewrite worker time fell 44 % in both pairs; the
wall fell 1.0 s and 6.6 s, so the end-to-end size is not resolved beyond
"a few percent, same sign twice". Stage 2d's reframe counter is
unresolved (baseline spread 311-362 s; the way rewrite is dominated by
per-ref lookups, and ways are sparser per word than nodes). Peak anon
unchanged.

Considered and refused in the same work: building the maps from
worker-owned ID ranges with local pages and a checked join. The costs it
targeted are gone or negligible at planet: way shards and their serial
merge no longer exist, rank builds take 41-49 ms for nodes and 6 ms for
ways, and the per-node atomic is now per word. What it would still add
is plain stores in place of the remaining per-word atomics, not measured
and not worth ownership of ID ranges that must follow observed IDs.

### Planet (87.7 GB indexed, 11.6B elements, plantasjen)

Element counts: 10,447,738,627 nodes / 1,165,589,744 ways /
14,124,889 relations / 12,435,459,911 way refs.

### Memory

Peak anon 3.3 GB (commit `cb99106`). Pass 1 populates a shared node ID
set (now `IdSet`) using atomic writes. In that measurement, the node
bitset and rank index used ~1.5 GB, the way bitset and rank index used
~200 MB, and the relation bitset used ~20 MB.
Zero temp disk. Renumber ran with glibc capped at two arenas until
2026-11; without the cap the planet peak is 3.32 GB against 3.16 GB with
it, at the same wall (see "The CLI no longer caps malloc arenas").

### Phase breakdown (commit `cb99106`, planet, `--bench 1`, UUID `f9098cab`)

| Phase | Duration | Peak Anon | Share |
|---|---:|---:|---:|
| Schedule scan | **16.6 s** | - | 9% |
| PASS1 (4 workers, wire-format nodes) | **95.3 s** | 2.1 GB | 49% |
| STAGE2D (6 workers, fused way resolve + wire-format ways) | **76.8 s** | 3.3 GB | 40% |
| R1 (sequential wire-format relation ID scan) | **3.2 s** | - | 2% |
| R2D (parallel wire-format relations, inline rank()) | **1.9 s** | - | 1% |
| **TOTAL** | **194 s (3m14s)** | **3.3 GB** | - |

#### Host-sized rewrite stages (planet, baseline `c73f2a73`, bygg, 2026-11-26)

Pass 1 and stage 2d were fixed at 4 and 6 workers, and their worker-time
counters summed to exactly that many busy threads (`d24df488`: stage 2d
reframe + decompress + pread 283 s over a 47.3 s span = 6.0; pass 1
268.7 s over 67.2 s = 4.0): the stages were thread-starved on a
32-thread host, not bound by per-ref lookup cost. Both are now sized from
the host (width less two; pass 1 was capped at 12 here on the Germany
reading below, lifted later, see "Pass 1 at host width"), and stage 2d records way IDs in one shared, pre-allocated
`IdSet` through atomic inserts instead of one shard per worker merged in
R1, so the set's storage does not grow with the width.

Exploration, uncommitted, before the suite: Germany 7.8 s at HEAD
(`3e60f5a1`); stage 2d at 16 workers alone 4.9 s (`8d42a9fd`, stage 2d
3131 to 1349 ms); pass 1 at 12 as well 3.7 s (`30c7b862`, pass 1 2296 to
1062 ms); 28 and 28 4.0 s (`c1cb88ff`, no better: pass 1
`ordered_pool_result_send_wait_ns` 14.3 s, writer-bound). Planet with
both at 16 and per-worker shards kept: 79.8 s (`ba0d1a22`), peak anon
5.9 GB against 3.2 GB, the growth in stage 2d's shards, which is what the
shared set removes.

Matched suite after one `fstrim`, A B B A, baseline built with
`--commit c73f2a73`, variant uncommitted on it: baseline 2m06s
(`9766e8c7`) and 2m11s (`5985d34e`), variant 1m20s (`9c8055f4`) and
1m08s (`de92105d`). Phase split, baseline against variant by pair:
pass 1 68.7 / 48.2 s and 74.4 / 37.3 s, stage 2d 46.0 / 22.4 s and
47.7 / 21.8 s, R1 2.45 / 2.39 s and 2.47 / 2.39 s. Peak anon 3.25 GB
against 3.58 GB and 3.26 GB against 3.66 GB. Verdict: landed, about
-40 % wall; Germany `pbfhogg-verify renumber` passes. Per-ref lookup
CPU now matters more, since the stage runs about 28 cores busy instead
of 6; that work is unmeasured at this width.

#### Compressed-body trial, re-encoding cut and the zlib worst-case reserve (planet, baseline `62a911d7`, bygg, 2026-11-24)

The ordered consumer now compares each block with the largest payload
whose worst-case compressed body fits (about 29.8 MB under zlib) instead
of the raw limit, and the zlib encoder reserves an eighth over its input
up front (capacity only) and continues a call that stops short. Matched
`id-remap` `--iterations 1` cells, A B B A, baseline built with
`--commit 62a911d7`, variant uncommitted on it: baseline 2m04s
(`b0c42038`) and 2m14s (`1f5eef92`), variant 2m03s (`a71bfc84`) and
2m12s (`06296e15`). Each pair is within 2 s; the second pair's drift is
shared by both arms. Neutral; no planet block reaches the trial.

#### One rule for uninterpreted block and group fields (planet, baseline `0a986fbc`, bygg, 2026-11-24)

The way and relation group loops drop every non-element field (the way
arm used to copy it) and refuse a mistyped element field of their own
kind; one more arm in the per-group-field loop that runs once per way.
Matched `id-remap` `--iterations 1` cells, A B B A, baseline built with
`--commit 0a986fbc`, variant uncommitted on it: baseline 2m05s
(`e621941c`) and 1m58s (`d24df488`), variant 1m57s (`2a27acb5`) and
1m57s (`3034f3cd`). `stage2d_reframe_ns` 174.4 / 175.4 s baseline
against 166.4 / 165.0 s variant; `pass1_reframe_ns` 59.1 / 58.8 s
against 58.5 / 59.0 s. Neutral on the wall; the stage 2d CPU drop is
within layout noise and not claimed.

#### Cutting a rewritten block past the payload limit (planet, baseline `56869b08`, bygg, 2026-11-24)

The ordered consumer compares each rewritten block's length with the
writer's payload limit and cuts only a block over it, so the per-element
rewrite loops are unchanged. Matched `id-remap` `--iterations 1` cells,
A B B A, baseline built with `--commit 56869b08`, variant uncommitted on
it: baseline 2m05s (`05b60b8a`) and 2m08s (`e3f7822d`), variant 2m04s
(`ef5d6f46`) and 2m03s (`d38b538e`). Phase split (`05b60b8a` against
`d38b538e`): pass 1 66.5 s against 66.3 s, stage 2d 47.0 s against
47.0 s. Neutral; no planet block is cut.

#### Plain node groups and ways without refs (planet, baseline `19f32e61`, plantasjen, 2026-11-20)

Pass 1 classifies each node group (dense, plain, or no elements) and
rewrites plain `Node` messages by a one-range id splice; stage 2d takes a
way with no `refs` field as an empty list. Matched `id-remap`
`--iterations 1` cells, baseline built with `--commit 19f32e61`, variants
uncommitted on it, no fstrim, other projects' checks running between
cells. The walls moved with the input reads (`pass1_pread_ns` 102 to
213 s across cells of either arm, drifting upward through the session),
so the verdicts are read from the rewrite counters, which do not depend
on the drive.

- Baseline: 174.8 / 187.9 / 195.7 s (UUIDs `58a66045`, `1744d7a1`,
  `ba539b69`); `pass1_reframe_ns` 54.5 / 55.0 / 53.7 s,
  `stage2d_reframe_ns` 252.4 / 250.2 / 250.7 s.
- First form, a refusal arm for a non-packed, non-varint `refs` in the
  way splice's per-field loop: 208.4 / 180.1 s (`257410d0`, `13531e3c`),
  `stage2d_reframe_ns` 273.2 / 272.0 s, about 9 % over the baseline in
  both cells; pass 1 unchanged (54.9 / 53.5 s). The same with that
  refusal built as a cold out-of-line function and the absent case as an
  empty splice range: 182.2 s (`022a49bc`), stage 2d 275.3 s. With the
  original way splice restored (isolation build, `14bd921f`) stage 2d
  read 249.4 s, so the cost followed the way-loop change.
- The loop as before and the stray-field check moved into the
  absent-refs path: 177.3 / 212.6 s (`c10a910f`, `c1b1fb00`; the second
  cell's pass 1 read took 180 s), `pass1_reframe_ns` 54.3 / 53.7 s,
  `stage2d_reframe_ns` 250.1 / 250.3 s.
- Landed form, the same check run for every way with no refs (absent or
  one empty segment): 181.6 s (`cfdce1c1`), `pass1_reframe_ns` 52.4 s,
  `stage2d_reframe_ns` 248.9 s. Verdict: neutral.

#### Signed remap and orphan bijection (Germany, baseline `b974262f`, bygg, 2026-11-18)

Negative IDs accepted: canonical order checks, a negative start counting
down, wrapped deltas, and orphans named by a rank-index bijection instead
of the `start + count + old` shift. Matched `id-remap` `--iterations 1`
cells after `fstrim`, baseline built with `--commit b974262f`, variant
uncommitted on it.

- First variant, orphan mapping inlined into the ref lookup, A B B A:
  6409 / 6365 / 6560 / 6344 ms (UUIDs `cf3679d5`, `5ce4af3e`, `bc33a17e`,
  `cb201341`). The wall is within noise (+1.3 % by median, pairs disagree
  in sign), but stage 2d ran +6 % in both pairs (2822 to 3005 ms, 2827 to
  2999 ms): the orphan path had swelled the per-ref resolve.
- Orphan mapping moved out of line (`#[cold]`, never inlined), B A B A:
  6167 / 6183 / 6326 / 6076 ms (UUIDs `5bd189c3`, `04bb8606`, `446ba950`,
  `508e1377`). Stage 2d 2830 against 2823 ms and 2804 against 2817 ms; the
  wall spread is the `R2D_END` flush tail, which moves either way.
  Verdict: neutral. This is the landed form.

#### Signed `IdSet` (Germany, baseline `2b4e511c`, bygg, 2026-11-18)

The set became signed and renumber's live map ranks in canonical order.
Matched `id-remap` `--iterations 1` cells, A B B A, baseline built with
`--commit 2b4e511c`, variant uncommitted on it: 7.6 / 6.9 / 6.5 / 6.8 s
(UUIDs `9e86c30a`, `31419a11`, `dadf81f8`, `cebebd5a`). Verdict: neutral.

#### Optimization history

Planet 3,456 s → 194 s (-94 %) across ~30 commits from `e156e97` to
`cb99106`. Key landings: work-stealing dispatch (resolved two
intermediate OOM kills at ~26 GB anon RSS), DenseNodes + way wire-format
rewriters, `IdSetDense` rank fusion (collapsed stages 2a+2b+2c), fused
R2A/R2B/R2d relation pipeline, atomic index dispatch, shared-atomic
`IdSetDense` with concurrent `AtomicU8::fetch_or` pass 1 writes. Each
commit verified on Denmark via `brokkr run --with pbfhogg pbfhogg-verify -- renumber` (306-relation
orphan delta preserved exactly).

Element counts: 10,447,738,627 nodes / 1,165,589,744 ways /
14,124,889 relations / 12,435,459,911 way refs (stable across the
optimization arc).

The intermediate `6165394` breakdown with stages 2a/2b/2c that totaled
1,092 s / 18.2 min was preserved while the architecture matched; that
breakdown is now obsolete - `IdSetDense` rank fusion collapsed the
multi-stage 2a/2b/2c into a single rank-fused stage and the older
breakdown no longer maps onto the code.

---

