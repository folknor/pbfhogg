# Repack Degrade

## Planet degrade --unsort baseline (bygg, 2026-12-08, at `d17a98e0`)

The first planet `--unsort` cell to complete. `perturb-pbf --dataset planet
--unsort yes`, indexed base, `--iterations 1`: 24m08s (`145a6174`), peak
anon 7.55 GB in the node phase, output 98.4 GB, all three
`degrade_unsort_fired_*` counters 1.

| Phase | Wall | Avg cores |
|---|---|---|
| `DEGRADE_NODES` | 1161.3 s | 4.3 |
| `DEGRADE_WAYS` | 279.5 s | 7.8 |
| `DEGRADE_RELATIONS` | 7.7 s | 6.8 |

The earlier planet attempt (`1498adb2`, plantasjen, at `3ce0176a`, before
the encoder batches) was stopped in its node phase after 751 s and gives no
completion time to compare with. Against Germany indexed `--unsort yes`
(27.6 s, "Cross-blob unsort encoder batches" below) the planet node phase
is far out of proportion to the way phase.

### Attribution: the consumer drops the owned batch (bygg, 2026-12-08)

The planet input packs about 318,000 nodes per blob, so each decoder
result is one vector of about 318,000 `OwnedNode`s, each with its own
user and tag strings. Germany's 8,000-node blobs do not show this regime.
A hotpath cell stopped at the node phase end (`9b93e060`, at `a84347cf`
plus hotpath annotations on `cross_blob::Batch`, 1173.5 s): `Batch::push`
1172.5 s, the whole phase, on the single ordered consumer;
`Batch::flush` 984.3 s over 15,499 calls, of which `Batch::encode` is
72.4 s. The remaining ~912 s is the serial drop of each flushed batch's
records, and push outside flush (~188 s) is `Vec::append` copying each
decoder vector into the batch. `worker_decode_kind` sums to 1675.7 s
over all workers, so the decoders have headroom. The `job_lock` stall
(about 27 workers parked through the node phase) is the workers waiting
on that consumer. A Denmark 320k-blob control (`73133f11`, dirty tree,
4.2 s) holds the whole node stream in the pool window and does not
reach the steady state.

### Rejected: free the batch on the encoding threads (bygg, 2026-12-08, `9caebcbe` against `0b7fe9ba`)

The batch kept decoder vectors unappended, cut the stream into cap-sized
partitions by a cursor that could span vectors, and each encoding thread
freed the heap parts of the records it encoded. Germany indexed
`--unsort yes`, `--rounds 4` (invocation `43eca984`): base 28.0, 28.2,
28.0, 28.4 s; variant 16.4, 16.5, 16.3, 16.2 s. Planet (`4dcc89df`,
interrupted by the session at 2698 s): still in the node phase, at 23.4
cores of which 19.8 were kernel, 205 M minor faults, 8.3 GB peak anon.
Thirty threads freeing the decoders' small allocations at once turned
into kernel work (heap trimming and refaults), against 0.5 kernel cores
for the serial drop. Reverted. A fix needs records that carry no
per-record heap allocations (for example one string arena per decoder
result), so a drop frees a handful of buffers. Spreading the same frees
across threads does not work.

## Forced degrade routes unindexed blobs by kind (bygg, 2026-12-07, `d53dfc4c` against `e532f89a`)

On a forced unindexed file the decode path read every blob in each of its
three kind phases. Now the first phase that reads every blob (the node phase,
or the `--drop-ids` selection) records the kinds each holds, and the later
phases read only the blobs holding theirs (under `--drop-ids` an element-free
blob stays in the node phase, to be validated whole). Germany
`--variant raw --force yes --unsort yes`, matched `--rounds 4`, faster in every
round: 32.2 s to 28.95 s (invocation `ea97046f`). The indexed run took 28.4 s
in one cell at the base (`0924e43b`). A spool of the later kinds (forced
repack's shape) would save the remaining second inflation of a way or relation
blob; not built.

The indexed `--drop-ids` route still reads each selected blob in the
selection and again in its rewrite: a fixture-making workload, recorded at
the code.

## Drop selection checks only what it reads (bygg, 2026-12-04, `a6c043d4` against `1ebe0091`)

`degrade --drop-ids` validated every field of every block to hash its IDs, then read
every block again to write the output. The selection now checks the IDs and the
structure around them, and takes the IDs as the check passes them. The output pass
still validates every block whole.

```sh
brokkr bench --rounds 4 --commit 1ebe0091 --commit a6c043d4 perturb-pbf --dataset germany --drop-ids 1000:7
```

The median went from 8,518 to 8,377 ms, faster in 4 of 4 rounds with a median paired
difference of -150 ms (invocation `2c1be0bc`). The first base cell took 9.6 s, about a
second more than the other base cells. `a6c043d4` is an earlier state of the commit that
landed, with the same selection code.

On a corrupt file, an over-large N is now refused as an invalid argument where the run
could have ended in a data error before.

## Streamed node phase window (bygg, 2026-12-01, against `5fb8ac7f`)

```sh
brokkr fstrim                                 # once, at the head of the suite
brokkr bench --iterations 1 --commit HEAD perturb-pbf --dataset planet --strip-locations yes
brokkr bench --iterations 1 perturb-pbf --dataset planet --strip-locations yes
```

A is `5fb8ac7f`, whose streamed node phase (`run_stream_ordered` with no
caller window) issued `default_window`, 240 tasks at width 30. B gives
that phase `single_terminal_window`, workers plus the 32-deep result
channel (62). Each task ends in one classified node blob and a finished
worker never blocks on the streamed pool, so the window is also how many
results can wait for the merge. Peaks are from the child sidecar
(`--stat anon`, whole run and `--phase DEGRADE_NODES`). Planet, one trim
at the head of this suite and the time-filter suite after it:

| Order | Arm | Run | Wall | Node phase peak anon | p95 | Run peak anon |
|---|---|---|---:|---:|---:|---:|
| 1 | A | `c991d7fe` | 141.3 s | 852 MB | 552 MB | 852 MB |
| 2 | B | `f22292b1` | 140.7 s | 556 MB | 547 MB | 721 MB |
| 3 | B | `86a2eeb5` | 142.9 s | 561 MB | 555 MB | 752 MB |
| 4 | A | `074f7b9a` | 141.5 s | 850 MB | 546 MB | 850 MB |

Wall is noise. The node phase's peak falls by about 290 MB while its p95
holds, so the deep window showed up as a transient pile-up behind the
writer, not steady occupancy. The command's peak moves to the way phase
and falls by 100 to 130 MB.

## Streaming degrade's node phase (bygg, 2026-12-01, against `1ae77265`)

```sh
brokkr bench --iterations 1 --commit HEAD perturb-pbf --dataset germany --strip-locations yes
brokkr bench --iterations 1 perturb-pbf --dataset germany --strip-locations yes
```

A is `1ae77265`, which finished the split header walk before the node
phase. B runs the node phase on the walk's stream, with the output opened
inside it, and the way and relation phases on the descriptors the walk
kept. `--strip-locations` takes the decode path without `--drop-ids`, the
route that streams. Before each cold cell `scripts/evict_page_cache.py`
applied file-scoped `POSIX_FADV_DONTNEED` to the indexed Germany input;
the warm pair followed with no eviction. A/B alternated in table order.

| Cache | Arm | Wall | Run |
|---|---|---:|---|
| Cold | A | 7,996 ms | `1f2d5ecd` |
| Cold | B | 7,459 ms | `e29f3d7e` |
| Cold | A | 7,957 ms | `7101f905` |
| Cold | B | 7,428 ms | `29e41052` |
| Warm | A | 6,772 ms | `e521097a` |
| Warm | B | 6,718 ms | `ad333681` |

Keep. Cold wall fell 6.7% and 6.6%, warm 0.8%. In the second cold pair A
spent 1,235 ms in `SCHEDULE_SCAN_LOOP` at 0.1 cores, then 3,424 ms of node
phase; B's walk span, node work included, took 4,116 ms at 25 cores. Way
(3.13 s and 3.12 s) and relation phases are unchanged. No io_uring arm:
io_uring is disabled on bygg by its memlock limit, and the change does not
touch output staging. The Denmark `degrade` verifier passed against
osmium.

## Slice cursor that passes the prefix without building it (bygg, 2026-12-01, against `3ba9b049`)

Grow slices used to reach their start with `elements().filter(kind).skip(start)`,
building every skipped row in full and, on a mixed-kind source, every row of
the other kinds. They now go through a per-kind cursor that passes the
prefix column by column (dense) or by framing (plain records) and never
builds other kinds; mixed-block kind counts come from framing too. Output
bytes are unchanged.

Denmark `--snapshot 1k`, default zlib, warm, `--iterations 1` cells
alternated, baseline built with `--commit HEAD`:

| Cap | Pair | HEAD | Cursor | Delta |
|---|---|---:|---:|---:|
| 1500 | 1 | 1,089.9 (`9298b780`) | 1,064.1 (`e88e79db`) | -2.4% |
| 1500 | 2 | 1,091.4 (`02a2b201`) | 1,070.6 (`65d6dc3a`) | -1.9% |
| 1500 | 3 | 1,087.6 (`00b56935`) | 1,086.3 (`6315cefd`) | -0.1% |

Cap-1500 cells ran in the order of the table, each cursor cell between two
HEAD cells, ending with HEAD `b91ff2fc` (1,118.1 ms). Paired with the HEAD
cell after it instead, each cursor cell is -2.5%, -1.6% and -2.8%.
| 8000 (default) | 1 | 1,013.5 (`94e10ea0`) | 1,005.1 (`fb7c6908`) | -0.8% |
| 8000 (default) | 2 | 1,011.6 (`cea069ca`) | 985.4 (`530dccef`) | -2.6% |

The first cap-1500 pair after each build (`86e58215` 1,149.8, `a97e502b`
1,146.3 ms) is excluded as cold. Cap 1500 on 1,000-element sources splits
every other source, so about a quarter of the elements were once built
twice; the gain is about 2% because compression dominates. A cap that
splits no source still runs no slower. Forced unindexed Germany, the workload
first proposed for pricing, pays nothing either way: its osmium-written
input is single-kind 8,000-element blocks, so at the default cap every blob
takes the shrink path from position zero. Real mixed-kind input was not
found among the configured datasets; the fixture byte tests cover it.

## Source-keyed string translation in grow (bygg, 2026-11-30, against `015c9201`)

Question: does translating source strings to output slots through a
per-source, per-output-dictionary cache, instead of content-interning
every tag, user and role, pay on repack grow at current code?

Workload: `brokkr bench --iterations 1 reencode-pbf --dataset denmark
--snapshot 1k`, pure grow (1,000-element input blobs, default 8,000 cap,
default zlib output), interleaved single-iteration cells against clean
`015c9201` built with `--commit HEAD`. Output 59,152,282 elements, 7,396
blobs.

| Arm | Cells (ms) |
|---|---|
| `015c9201` | 992.7 `e0cf283e`, 1,003.0 `99f31941`, 1,016.4 `a65b359e`, 1,009.5 `49e5a6de`, 1,000.3 `4999d847` (and 1,002.5 best of 3, `d1cc1f98`) |
| P1, unverified cache | 975.1 `6f27ed0f`, 969.2 `7078433c`, 990.4 `ff66e0dc` |
| P2, verified cache | 987.2 `023ee45a`, 992.8 `67bc84e7`, 992.4 `fca93d63` |

Both prototypes keyed a cache by the source string's address inside the
source block's string-table region, stamped with a generation that moved
on every output-table clear and every source binding. P1 returned the
cached output slot on a stamp and length match. That removes the hash,
the probe and the arena compare, so a hit is one load. P2 also compared
the cached slot's arena bytes with the source text. Medians: HEAD
1,003.0 ms, P1 975.1 ms (-2.8%), P2 992.4 ms (-1.1%). Sidecar core-seconds
for the P1 pair `a65b359e` and `ff66e0dc`: node phase 13.1 to 12.6, way phase
7.15 to 6.92. The node phase ran at about 21 of 32 cores, and compression
dominates the command.

Verdict: decline. P1 measures what bypassing destination content lookup
saves: about 3% wall on the most favourable input. That is inside the band
the project does not chase. A landing shape cannot key on addresses. That
map scales with table bytes, not entries: one huge unused entry inflates
it. A binding kept in the builder also escapes through `Clone` or
`mem::take`, and once the source buffer is reused it returns a slot for
other bytes. The safe shape carries source SIDs. Private generic
counterparts of the metadata and member routing would carry them through
every dense, plain, way and relation encoder, behind a source-bound
view that checks each element's block. It would also change the flush
boundary so a sink cannot rebind mid-view. P2's 1% does not justify a
branch and side structure in the interner every writer shares. The
prototypes were removed.

P1 is not a hard ceiling for SID translation. These remain unpriced, with
smaller expected gains:
- resolving source text only on a miss (the 2026-11-28 probe put source
  lookup near the timer floor);
- reusing the mapped user across consecutive dense nodes with a zero user
  delta, after each node's tags so first use stays in order;
- a dense-column transcode that skips per-element reconstruction.

## Streaming the indexed node phase (bygg, 2026-11-30, against `79284838`)

```sh
brokkr bench --iterations 1 --commit HEAD reencode-pbf --dataset germany
brokkr bench --iterations 1 reencode-pbf --dataset germany
```

A is HEAD at `79284838`, which finished the split header walk before the
node phase. B runs the node phase on the walk's stream and the way and
relation phases on the descriptors the walk kept. Before each cold cell
`scripts/evict_page_cache.py` applied file-scoped `POSIX_FADV_DONTNEED` to
the indexed Germany input. The warm pair followed the cold cells with no
eviction. Walls are child walls.

| Order | Cache | Arm | Wall | Run |
|---|---|---|---:|---|
| 1 | Cold | A | 7.861 s | `ad18e7e4` |
| 2 | Cold | B | 7.340 s | `001fd726` |
| 3 | Cold | A | 7.855 s | `ad421401` |
| 4 | Cold | B | 7.329 s | `d6b79c29` |
| 5 | Warm | A | 6.639 s | `ff84d824` |
| 6 | Warm | B | 6.556 s | `145fea47` |

Keep. Cold wall fell 6.6% and 6.7%; warm fell 1.2%. The way and relation
phases are unchanged (3.05 s and 0.16 s in both arms of the first,
mismatched pair `07094431`/`334053d2`, whose A ran header-warm and is not
in the table). The gain is the node share of the cold walk now overlapped
with node encoding. No io_uring arm: io_uring is disabled on bygg by its
memlock limit, and the change does not touch output staging. The Denmark
`repack` verifier passed against osmium.

## Cold discovery for unindexed repack (bygg, 2026-11-29, `99b31fdb`)

`reencode-pbf --dataset germany --variant raw --force-repack yes`
spent 1.244 s in `SCHEDULE_SCAN_LOOP` (`8c95886e`). The input was
evicted with file-scoped `POSIX_FADV_DONTNEED` and the run stopped at
`SCHEDULE_SCAN_LOOP_END`. The unindexed arm schedules every data blob
and feeds an ordered planner with a retained-source budget and a spool
for later kinds. [Dense consumer comparison](read-pipeline.md#cold-header-walks-by-dense-consumer-bygg-2026-11-29-99b31fdb).

## Streaming forced raw repack (bygg, 2026-11-29, against `e241a1dd`)

```sh
brokkr bench --iterations 1 --commit HEAD reencode-pbf --dataset germany --variant raw --force-repack yes
brokkr bench --iterations 1 reencode-pbf --dataset germany --variant raw --force-repack yes
```

A is local HEAD at `e241a1dd`. B feeds the ordered repack planner from
the streaming header walk. The cells ran A/B/A/B cold, followed by A/B
warm. Before each cold cell the raw input received file-scoped
`POSIX_FADV_DONTNEED`. All four cold cells recorded 304 header cache
misses and 76 prefetch episodes. A sequential read and `fincore` confirmed
full input residency before each warm cell, and both walks recorded zero
misses. Every cell wrote 499,677,776 elements in 62,461 blobs and
4,932,225,365 output bytes.

| Cache | Arm | Child wall | `SCHEDULE_SCAN_LOOP` | Time to spool replay | `REPACK_FLUSH` | Run |
|---|---|---:|---:|---:|---:|---|
| Cold 1 | A | 8.703 s | 1.250 s | 7.885 s | 533 ms | `17403977` |
| Cold 1 | B | 7.759 s | 6.473 s | 6.919 s | 555 ms | `d7842446` |
| Cold 2 | A | 8.661 s | 1.225 s | 7.854 s | 527 ms | `ba045e5f` |
| Cold 2 | B | 7.770 s | 6.499 s | 6.947 s | 533 ms | `c70dc69c` |
| Warm | A | 7.799 s | 30 ms | 6.670 s | 595 ms | `a78a0dd8` |
| Warm | B | 7.587 s | 6.289 s | 6.742 s | 543 ms | `e0069f59` |

Keep streaming. Cold wall fell 10.8% and 10.3%, with 966 ms and 907 ms
already saved by `REPACK_WAYS_START`. The first cold scan span averaged
0.2 busy cores in A and 29.1 in B. B's span includes time feeding the
decode pool and waiting for queue space as the planner writes nodes and
spools later kinds. The warm pair was within 3% wall.

Forced raw repack keeps its 64-blob decode window, retained-source budget,
and type-ordered spool replay. The regression covers a late partial index
taking precedence over an early payload refusal after workers have started,
with the output left unpublished.

Raw Denmark output was byte-identical to A (495,850,755 bytes). The
Denmark `repack` verifier passed the indexed cap cases and the forced
case with indexdata stripped in `1795991857-209-8d969607944fb741`.
`brokkr check` passed with 18,453 tests.
[Pipeline contract](../pipeline.md#ordered-pread-pool).

## Header-only degrade direct fill (bygg, 2026-11-29, against `e7499cb7`)

The shelved trial applied cleanly to current HEAD. It writes the edited
wire header first and reads each unchanged payload into the output frame.
The frame reader still checks for truncation and partial indexdata before
reporting a header rewrite error. The helper rewrites the header, and the
loop handles the payload and writer handoff.

```sh
brokkr bench --iterations 1 --commit HEAD perturb-pbf --dataset germany --variant indexed --strip-indexdata yes
brokkr bench --iterations 1 perturb-pbf --dataset germany --variant indexed --strip-indexdata yes
```

A is HEAD `e7499cb7`. B is the working tree with the trial applied. The
cells ran in A/B order. Before each cell a sequential read to `/dev/null`
warmed the indexed Germany input, and `fincore` confirmed full residency.
Host writeback was zero at the start of each cell. A1 had 48 KiB of
sampled process disk reads and the other cells had zero. Every cell
wrote 62,461 data blobs and 4,746,990,772 output bytes.

Times are in ms. Submission sums the writer send, permit and delivery
window timers. Outside submission is the passthrough span less that sum.
Passthrough and flush use their START and END markers.

| Pair | A run | B run | Wall A / B | Passthrough A / B | Submission A / B | Outside submission A / B | Flush A / B |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | `9244c701` | `53f02fde` | 1314.737 / 1347.895 | 552 / 652 | 87 / 30 | 465 / 622 | 758 / 691 |
| 2 | `e88663d7` | `6095f889` | 1358.285 / 1522.897 | 596 / 510 | 69 / 183 | 527 / 327 | 753 / 1006 |
| 3 | `7f4579d6` | `5078d8fd` | 1388.554 / 1348.152 | 730 / 635 | 27 / 84 | 703 / 552 | 648 / 703 |
| 4 | `23414ca6` | `894c6ed9` | 1753.947 / 1223.731 | 680 / 498 | 52 / 187 | 629 / 311 | 1064 / 717 |
| 5 | `6510374f` | `1974b877` | 1282.962 / 1341.384 | 510 / 654 | 117 / 29 | 393 / 625 | 766 / 679 |
| 6 | `dac4e597` | `fa843524` | 1763.737 / 1241.174 | 717 / 548 | 28 / 166 | 689 / 382 | 1035 / 685 |
| 7 | `066e8619` | `8046b974` | 1306.149 / 1269.671 | 545 / 538 | 92 / 167 | 453 / 371 | 753 / 727 |
| 8 | `d8933032` | `d40a48ae` | 1301.312 / 1287.051 | 552 / 493 | 85 / 186 | 467 / 307 | 741 / 787 |
| 9 | `02bb117c` | `1fbb2ebe` | 1275.769 / 1607.902 | 503 / 559 | 118 / 112 | 385 / 447 | 764 / 1041 |
| 10 | `121452e0` | `294023a2` | 1257.151 / 1912.433 | 547 / 530 | 84 / 213 | 463 / 317 | 706 / 1367 |
| 11 | `6047fdac` | `1af7b8ad` | 1284.565 / 1220.927 | 560 / 501 | 86 / 193 | 474 / 308 | 717 / 714 |
| 12 | `79fec3fc` | `955ccda9` | 1308.486 / 1300.379 | 507 / 595 | 139 / 101 | 368 / 493 | 792 / 699 |

The trial reduced passthrough outside writer submission in eight pairs.
Its median fell from 466 to 377 ms while median submission rose from
86 to 166 ms. Near-exit sampled process CPU fell from a median of
1.080 to 0.985 s and minor faults fell in eleven pairs. This is evidence
that the direct fill saves producer work on warm input.

Wall improved in seven pairs, with a median paired saving of 11 ms.
The per-arm medians went from a 22 ms saving after eight pairs to a
14 ms increase after twelve, from 1.307 to 1.321 s. Slow HEAD flushes
account for 346 and 350 ms of the two largest B wins. B2, B9 and B10
also had flushes at least 250 ms longer than their paired A runs. In
B10, flush took 661 ms longer and device write wait averaged 18.70 ms
per request, up from 5.62 ms in A10. The wall results remain sensitive
to output I/O despite the producer savings.

`brokkr check` passed with 18,379 tests, including the added regression
for truncation taking precedence over a header rewrite error. The
indexed Denmark degrade verifier passed in
`1795960092-78-a5fc6f40a816e5e8` with `--pbfhogg` pointing to Brokkr's
release artifact after the copied peer launcher lost its launch plan.

Verdict is to keep the original path. The direct fill is readable and
reuses the frame reader's checks. The measured producer savings did
not establish a repeatable wall gain on the buffered strip-indexdata
workload.

## Header-only degrade frame assembly (bygg, 2026-11-28, against `e3646ded`)

`brokkr bench --iterations 1 --hotpath perturb-pbf --dataset germany
--variant indexed --strip-indexdata yes` took 1.404 s at `e3646ded`
(`fc3cfdaa`). Passthrough occupied 650 ms and the final writer flush
744 ms. The same command with temporary timers (`cfab7515`, 1.412 s)
recorded 335 ms in serial body reads and 292 ms in reframing. The reframe
holds the new allocations, header edits and second copy of each body.
The diagnostic run reported no sampled device reads. Its 674 ms final
flush included about 3.32 GB of device writes. Both profiles produced
62,461 data blobs and 4,746,990,772 output bytes.

The local trial edited the wire header before reading its body and filled
the final frame directly. It still read the body through the framing
walk, which checks its length and decides the partial-index verdict
before a header rewrite error can be reported. The diagnostic timers
were removed for both arms.

```sh
brokkr bench --iterations 1 --commit HEAD perturb-pbf --dataset germany --variant indexed --strip-indexdata yes
brokkr bench --iterations 1 perturb-pbf --dataset germany --variant indexed --strip-indexdata yes
```

A is HEAD `e3646ded`. B is the working tree at that revision.

| Run | Wall | Passthrough | Writer flush | Writer send wait |
|---|---:|---:|---:|---:|
| A1 `1f7b78e9` | 1.285 s | 536 ms | 737 ms | 126 ms |
| B1 `ca95de88` | 1.278 s | 533 ms | 739 ms | 181 ms |
| A2 `f0197e6e` | 1.426 s | 766 ms | 652 ms | 32 ms |
| B2 `80cf1078` | 1.273 s | 521 ms | 747 ms | 177 ms |

All four runs reported 4,746,990,772 output bytes and no sampled input
device reads. A2's passthrough took 230 ms longer than A1's, and its
writer spent 136 ms waiting for input versus 11 ms in A1. B spent at
least 55 ms more blocked on writer submission in each pair. The final
flush in both B cells spent about 0.74 s draining the writer, with
3.32-3.33 GB in sampled device writes over that span.

`brokkr check` passed with 18,212 tests, including a CLI regression for
a truncated data body whose header also lacks indexdata to corrupt.
`brokkr run --with pbfhogg pbfhogg-verify -- degrade --dataset denmark
--variant indexed` passed on B, run `1795906033-175-d8470c5a61ea9028`.

The original verdict shelved the local direct-fill change under the
3% wall threshold. The two pairs saved 0.5% and 10.8%, and the writer
absorbed part of the reduction in producer work.

## Parallel grow partitions and single-decode forced repack (bygg)

Grow uses actual element counts to plan ordered partitions of retained
decoded source slices. Workers encode and compress the partitions and the
ordered writer receives finished frames. Forced repack inflates each
unindexed blob once and dispatches the kinds it contains. Way and relation
frames are staged in a spool beside the output. Degrade unsort continues
to use its existing path.

`reencode-pbf` on bygg, interleaved `--iterations 1` cells within each
workload. A is HEAD `31d469b5` and B is the working tree on `31d469b5`.
Denmark `--snapshot 1k` grows to the default cap. Germany uses
`--variant raw --force-repack yes`.

| Workload | Arm | Wall | Run |
|---|---|---|---|
| Denmark grow | A | 7.6 s | `ff8e3a52` |
| Denmark grow | B | 1.4 s | `5dfeee77` |
| Denmark grow | A | 7.6 s | `c445b12d` |
| Denmark grow | B | 1.4 s | `1c8265b1` |
| Germany forced | A | 12.1 s | `dac64199` |
| Germany forced | B | 7.8 s | `b6b73d87` |
| Germany forced | A | 10.9 s | `685fb61d` |
| Germany forced | B | 7.7 s | `91ed3b2e` |

Verdict: kept. Denmark grow was 5.4x as fast. Germany forced repack cut
wall time by about 32 % and peak RSS fell from 514 MB (A) to 426 MB (B).
Denmark `verify repack` and `verify degrade` passed on B.

## Cross-blob unsort encoder batches (bygg, 2026-11-28, against `c9ff3a2d`)

`brokkr bench --iterations 1 --hotpath perturb-pbf --dataset germany
--variant indexed --unsort yes` took 68.70 s (`5f6d2ce4`). The node
phase took 40.13 s at 3.7 cores, ways 25.31 s at 4.5 cores, and relations
1.64 s at 5.8 cores. Worker decode and ownership conversion accounted
for 91.99 summed seconds, decompression 20.20 s, and framing 86.46 s.
Taking the encoded blocks on the consumer accounted for 5.55 s and
excludes the consumer's preceding per-element builder work.

The single ordered consumer waited 0.134 s for decoded results.
Decode workers accumulated 1,858 thread-seconds blocked on result
sends, averaging 27 parked threads over the run. The writer receiver
waited 66.29 s for work, while producer waits for writer credits and
sends totaled under 0.08 s. The central builder and its owned-record
handoff bound the stream even with parallel decode and compression.

Once the existing adjacent-ID splice is settled, the consumer groups
full cap-sized blocks for worker encoding. It carries an unfinished block
in its builder across batches. Batch admission uses 64 output blocks or
128 MiB of charged owned records, with a single oversized decoder result
admitted on its own. The writer frames the encoded blocks in order.

Germany indexed `--unsort yes`, two interleaved pairs. A is `--commit
HEAD` at `c9ff3a2d`. B is the working tree on that commit.

```sh
brokkr bench --iterations 1 --commit HEAD perturb-pbf --dataset germany --variant indexed --unsort yes
brokkr bench --iterations 1 perturb-pbf --dataset germany --variant indexed --unsort yes
```

| Run | Wall | Nodes | Ways | Relations | Peak anon |
|---|---:|---:|---:|---:|---:|
| A1 `ea4bc73f` | 67.351 s | 39.20 s | 25.15 s | 1.67 s | 2.11 GiB |
| B1 `e5ede397` | 27.643 s | 12.73 s | 13.69 s | 0.85 s | 2.35 GiB |
| A2 `e20db025` | 67.322 s | 39.69 s | 25.54 s | 1.64 s | 2.09 GiB |
| B2 `04800d60` | 27.853 s | 12.69 s | 13.75 s | 0.83 s | 2.34 GiB |

Verdict: keep. Wall fell about 59% in both pairs. The first baseline
spent 1.26 s in the schedule scan, while the other runs spent 32-36 ms.
The second pair had no sampled device reads during the main phases.
Node utilization rose from 3.8 to 14.4 cores and way utilization from
4.4-4.6 to 11.7-11.8 cores. Peak anon rose by about 0.25 GiB. B still
averaged about 23 ordered decode workers parked on result sends, and its
writer waited for work for 95-96% of wall. All four runs reported
499,677,776 elements, 62,461 blobs and 4,932,225,117 output bytes.

The tier1 `brokkr check` passed, including the new CLI test for a repeated
ID run crossing an input boundary, exact cuts across multiple worker
batches and a final partial block. `brokkr run --with pbfhogg pbfhogg-verify
-- degrade --dataset denmark --variant indexed` passed, including the
unsort swaps, layout and record sequence against osmium.

## Intra-blob unsort after the ID swap (bygg, 2026-11-29, `d40542bf`)

The new `perturb-pbf --unsort-intra yes` selector binds the ordinary
indexed Denmark base. A sequential read of the base to `/dev/null` warmed
it before each timed cell. The dry run and the bench contracts passed.

```sh
brokkr bench --dry-run perturb-pbf --dataset denmark --variant indexed --unsort-intra yes
brokkr bench --iterations 1 --hotpath perturb-pbf --dataset denmark --variant indexed --unsort-intra yes
brokkr bench --iterations 1 --hotpath perturb-pbf --dataset denmark --variant indexed --strip-locations yes
```

The unmodified intra-blob path took 7.676 s (`66ef2c09a99c496aa9393c1183ea4afc`).
All three swaps fired. It ran the node phase for 5.793 s at 3.5 busy
cores and the way phase for 1.642 s at 5.1 cores. The ordered decode
workers accumulated 205.1 worker-seconds waiting to send results and
the writer waited 7.395 s for work. The consumer's `take_owned` covered
573 ms of encoding flushes and excluded the preceding per-element
builder work.

The existing per-blob worker encoder was the control before changing any
code. `--strip-locations` on the same unlocated base took 0.850 s
(`4f3ff5173b6e4171932715f04361b359`), with a 437 ms node span and 241 ms
way span. Both controls wrote 59,152,282 elements in 7,396 blobs. This
control has the per-input boundary cuts and leaves the record order in
place. It establishes headroom for moving the settled suffix off the
consumer. Its workers also avoid building the owned records that the
intra-blob path still uses.

The trial keeps the original swap and replay on the ordered consumer.
After the first two ID runs swap or the cap rules out a swap, the
consumer marks the prefix settled. A worker can then encode the records
of its later input blob with the same cap and a final boundary flush.
Already-admitted decoded results can still reach the consumer as owned
records. It closes any pending block before writing worker blocks.
The writer still frames them in source order with the same strip flags.
There is one input blob per worker task under the existing ordered window.

```sh
brokkr bench --iterations 1 --commit HEAD perturb-pbf --dataset denmark --variant indexed --unsort-intra yes
brokkr bench --iterations 1 perturb-pbf --dataset denmark --variant indexed --unsort-intra yes
```

The pairs ran in A/B/A/B order, with A at HEAD `d40542bf` and B on the
working tree at that revision.

| Arm | Wall (s) | Nodes (s) | Ways (s) | Relations (ms) | Peak anon (MiB) | Run |
|---|---:|---:|---:|---:|---:|---|
| A1 | 7.313 | 5.444 | 1.653 | 46 | 901 | `3db20bbb1cca405284d0ebfc3d135110` |
| B1 | 1.461 | 0.753 | 0.489 | 51 | 646 | `99411c5be326495dbffdaee18acb933f` |
| A2 | 7.373 | 5.524 | 1.631 | 46 | 896 | `53a24840a70e4bb8a2207f332abe1d68` |
| B2 | 1.419 | 0.746 | 0.453 | 55 | 664 | `da6bafe1fc1f4847898bb543ec1720e4` |

Wall fell 80-81%. All four runs wrote 59,152,282 elements in 7,396 blobs
and 495,850,312 bytes, with all three swaps firing. B1 encoded 6,522 node
and 742 way input blobs on workers. B2 encoded 6,544 nodes and 760 ways
there, or 7,304 of the file's 7,396 blobs. All six relation blobs arrived
as owned tails. The repeat pair had zero
sampled disk reads and major faults. Node utilization rose from 3.5 to
31.2 busy cores and way utilization from 5.0 to 21.2 in that pair.
Result-send waits fell from 197.45 to 6.15 worker-seconds and the writer's
input wait fell from 7.12 to 1.16 s. The final flush stayed about 0.15 s.

Keep the worker encoding after the intra-blob splice. Running `degrade
--unsort-intra` on the same Denmark base through both builds with
`brokkr run` produced byte-identical files (`cmp`, SHA-256
`acddf56708eba15baa3618a0dd75bcc56de9c4fb68074034f0f849fc7854370c`).
`brokkr run pbfhogg -- check --index` passed on all 7,396 output blobs.
`brokkr check` passed (18,296 tests), including the CLI regression for
the split repeated-ID prefix and an over-cap replay. The focused test
and the Denmark degrade verifier also passed. The verifier run was
`1795936560-1495-7047e8b98f3ba518`.

```sh
brokkr test -p pbfhogg-cli degrade_unsort_intra_keeps_cuts_after_a_split_history_prefix --sweep all
brokkr run --with pbfhogg --with-features linux-direct-io,linux-io-uring \
  pbfhogg-verify -- degrade --dataset denmark --variant indexed
```

## Repack shrink way and relation fields (bygg, 2026-11-29, `d877f634`)

The Germany 4,000-element shrink went through per-input-blob workers
for all ways. It took 7.294 s in `5503ff62`. The probe `56504ac7`
measured 6.19 summed worker-seconds of ref decode and pack out of
23.45 s in way reconstruction. Even eliminating the whole ref slice
would be about 2.8% of wall at the observed worker rate. Keep the
current ref path. [Ordinary-field measurements](write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634).

## Repack grow string costs (bygg, 2026-11-28, `c9ff3a2d`)

`brokkr bench --iterations 1 --hotpath reencode-pbf --dataset denmark
--snapshot 1k --variant indexed` took 1.504 s (`c8f65d6a`). The node and
way phases occupied 864 ms and 319 ms, at 17.4 and 22.9 average cores.
Framing accounted for 11.1 summed worker-seconds. Decompression and block
projection accounted for 1.69 s and 0.90 s, respectively.

The same command on a diagnostic working tree (`5dfeb69b`, 1.421 s)
timed `add_slices` and sampled every 127th source lookup and output
intern call per thread. The node and way phases were 903 ms and 315 ms.
The faster overall wall came from the schedule scan, 27 ms versus 151 ms.
Each string probe timed 1,032,114 calls. The no-op timer floor totaled
9.69 ms, source lookup 10.23 ms, and destination interning 25.98 ms.
Subtracting the floor and scaling by 127 puts interning at about 2.1 summed
worker-seconds out of 7.53 s for `add_slices`. Source lookup is close to
the measurement floor. Compression remained at 11.1 summed seconds.

Verdict: defer SID translation. Repeated destination interning is material
within slice encoding. A SID cache has to cover metadata users as well as
tags and roles, and its own lookup still costs time. The existing repack
path passes resolved strings through dense and plain encoding APIs. A
source-keyed translation shared by those routes needs changes to how the
reader and builder hand off tags, users and relation roles, with a reset
when either source or output dictionary changes. The diagnostic probes
were removed. Superseded: priced and declined at `015c9201`, see
"Source-keyed string translation in grow".

## Tagless dense groups omit keys_vals (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Denmark `reencode-pbf`, `--iterations 1` interleaved: default `1361533e`
838 ms `b27aeb81`, `da1f1a55` 842 ms `9f5370a6`; `--force-repack yes`
`1361533e` 837 ms `60e80d99`, `da1f1a55` 840 ms `bc54016f`. Neutral.

The one-decode forced drop selection, measured once `perturb-pbf` gained
the flags: denmark raw `--drop-ids 5000:42 --force yes`, `1361533e` 1.8 s
`e584285a`, 1.7 s `c2d538ac`; `6808a7c1` 1.4 s `2b43e3c0`, 1.4 s
`b5a9878f`. About 20 % faster.

### degrade --unsort moves ID runs (plantasjen, 2026-11-21, against `9bbd64df`)

`perturb-pbf --unsort yes` on Denmark, interleaved `--iterations 1` cells,
baseline built from `9bbd64df`, variant the uncommitted run-moving unsort.
The first variant wrapped every record in `OwnedElement` before the state
machine and was sign-consistently slower: 6.2 and 6.8 s against 5.8 and
6.0 s (`fd3e3043`, `6ddbfdfe`, `f3ff9744`, `49dce99f`). With records
written unwrapped once the move is settled, the variant matched the
baseline: 5.7 and 5.5 s against 5.6 s (`2a8e98fe`, `d621df8c`,
`ef9c34b4`), noise. No planet cell was run: after the first `block_cap`
records per kind the settled path is the same per-record write as before.

### repack and degrade encode each blob on its worker (bygg, 2026-11-03, against `1f93e674`)

**Attribution** (uncommitted diagnostic on `1f93e674`, sidecar session
`4ca7a7a9`, 163.7 s, peak 1,734 MB): the repack merge thread emitted
`mallinfo2` beside the bytes held in worker results not yet consumed (frame
capacities, and a heap estimate of the owned elements with each allocation
rounded to glibc's chunk size), every 4 relation, 128 way and 256 node
results.

- Planet relation blobs hold about 31k relations each (452 blobs, 14.1 M
  relations), so at the default cap of 8000 each worker result was about
  3.4 framed full blocks plus about 3,700 relations shipped as owned
  `OwnedRelation`s. The merge thread re-encoded every one of those
  remainders, and because the ordering guard flushed its builder at every
  blob, framed each on its own, synchronously. The phase ran 3.9 s at 8.3
  to 8.8 cores against about 29 in the node and way phases.
- At the relation phase's start the live heap (`uordblks`) was 1.8 MB, with
  348 MB free in the arenas. 0.3 s later 77 results were in flight, holding
  707 MB of owned remainders and 134 MB of frames; live heap 1.42 GB, arena
  1.71 GB. Then 50 to 60 results, 250 to 500 MB of remainders and about
  1.0 GB live to the phase's end. So the relation-phase peak was live data
  queued behind the merge thread, not retention.
- The way phase is worker-bound (no send wait), about 0.6 GB live in a
  1.14 GB arena. The node phase's decode buffers are mmapped chunks
  (`hblkhd` 435 to 489 MB, arena about 216 MB); they are freed when its pools
  end, which raises glibc's mmap threshold, and the way phase's buffers then
  come from the arenas. Not changed here directly, but see the way-phase
  column below.

**The change**: a worker encodes and frames every element of a repack blob
holding at least the cap, the remainder as its own block, and ships only
frames; a blob below the cap still ships owned elements, which coalesce in
the merge thread's builder. degrade outside an unsort mode, whose boundary
flush already made every remainder its own block, encodes every blob on its
worker. The merge thread's blocks go to the pipelined writer, which frames
them on its executor in sequence order, so the synchronous batch framing
(and its `FRAME_BATCH` tunable) is gone. degrade's output is unchanged;
repack's differs only where a blob of at least the cap is followed by blobs
below it, whose elements no longer join its remainder (planet: no coalesce
in any phase, 1,453,673 blobs either way). degrade's worker outside an
unsort mode no longer walks its blob once to count it before encoding, and
repack's takes the count from the block's validated element count when the
block holds no other kind (every indexed blob), walking only an unindexed
one.

Planet (`planet-20260223-with-indexdata`), `--bench 1`, HEAD cells stored
from brokkr's worktree, change cells unstored `--force` cells of the tree on
`1f93e674` (sidecar sessions named); run order repack HEAD, change, degrade
HEAD, change, repack HEAD, change, degrade HEAD, change, with no trim
between (two short denmark cells ran before the second degrade HEAD cell):

| arm | walls (s) | peak anon (MB) | relation phase | way phase peak (MB) |
|---|---|---|---|---|
| repack `1f93e674` (`85aad3a2`, `bbb4d0b6`) | 163.2, 164.6 | 1,718, 1,712 | 3.9-4.1 s, 8.3-8.4 cores | 956, 957 |
| repack, change (`77386e44`, `736f2416`) | 161.3, 160.2 | 777, 781 | 1.4 s, 27.8 cores | 777, 781 |
| degrade `--strip-locations` `1f93e674` (`d89acb69`, `1ebee79b`) | 164.4, 164.0 | 1,728, 1,707 | 3.9 s, 8.4-8.7 cores | 962, 958 |
| degrade `--strip-locations`, change (`4a458795`, `db35770b`) | 152.3, 152.7 | 791, 789 | 1.4 s, 29.3 cores | 791, 789 |

degrade's node phase ran 92.1 and 92.7 s against 99.5 s in both HEAD cells,
the counting walk it no longer makes over 32,835 blobs of about 318k nodes;
its relation phase saves the other 2.5 s. The two repack change cells above
still made that walk; a third, after repack took the validated count
(`776bcb32`, run last, after degrade's second change cell), ran 148.3 s at
800 MB, node phase 88.7 s against 99.3 to 100.1 s in every other repack
cell, 1,453,673 blobs.

Output on denmark (`denmark-20260220-seq4704-with-indexdata`), the change's
binary against `1f93e674`'s: byte-identical for degrade `--strip-locations`,
for repack at the default cap and for repack of the 64k-per-blob snapshot at
the default cap. Repack at `--elements-per-blob 3000` differs where the
rule changed: 22,184 blocks against 22,183 (one more way block, where the
last way blob's elements no longer join the remainder before them), the
same 59,152,282 elements by `pbfhogg diff`, strict type-then-ID order.

The way phase peaks lower too, although its work is the same in both
builds (its blobs hold exact multiples of the cap, so neither has a
remainder there). In the HEAD cells the merge thread framed the node
phase's one remainder (its last blob's) through the executor, which started
its 32 threads before the way phase (65 threads at peak there, against 33
in the change cells, which start none at planet). Those idle threads held
the node workers' freed arena memory; see the next section.

