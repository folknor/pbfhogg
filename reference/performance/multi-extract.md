# Multi Extract

## Multi-extract

Simple strategy on sorted input: one run over the PBF for all N regions,
each kind read once when its blobs carry indexdata ID ranges the fused
planner admits (overlapping blobs read together as one component task) and
classified then rewritten otherwise; each
region's blocks are compressed and framed in the pool's tasks and the frames
written to N sync-mode PbfWriters (publication syncs each output after the
final flush, between `PUBLISH_START` and `PUBLISH_END`; the
`writer_sync_all_ns` and `writer_sync_all_calls` counters attribute that
cost). Kinds run nodes, then ways, then relations, each after the previous
kind's membership is frozen. Older rows below predate the per-output sync,
the 256 KiB per-output buffer, the shared region membership (they used one
`IdSet` per region and kind) and the fused pass. 5 disjoint longitude strips
per configured bench.

### Ways kept between classification and the write pass (bygg, 2026-12-04, against `3653c03c`)

Question (pbfhogg#110): the write pass read and inflated way blobs that the way phase
had already read. What does encoding the matched ways in that phase save? Five
regions, the strips of the dataset's configured box, indexed input, matched rounds
(`--rounds 4`), Linux 7.3.7 (xanmod). The variant is commit `bb16fa8d`, an earlier state
of the landing commit with a weaker metadata check. The landed code took 34.5 s on planet
complete-ways (brokkr run `4194151d`, best of two):

| Workload | Before | After | Invocation |
|---|---:|---:|---|
| planet, complete-ways | 43.3 s | 34.4 s | `e79ea273` |
| planet, smart | 47.7 s | 39.6 s | `ecf95925` |
| Germany, complete-ways | 3.48 s | 2.83 s | `7268b32d` |

Medians, faster in 4 of 4 each. Of planet's 17,529 way blobs, complete-ways wrote
17,081 from memory and smart 15,254 (single cells `7e683baf`, `1fdf2853`). Sampled
peak resident memory, one cell each: planet complete-ways 0.90 to 0.99 GB, Germany
0.56 to 0.63.

A first version classified a blob and then walked it again to encode. Planet
complete-ways took 37.5 s in a prototype (`5c6b0669`) and 35.0 s with one walk
(`7d9b1869`), single cells. A plan whose regions select most of a file was not measured:
past the byte budget the remaining blobs are read again as before.

### Exact range tests and per-region node blob admission (bygg, 2026-12-01, variant uncommitted against `1fd53389`)

The dependency engine's `Membership` range test went from 4,096-ID page
occupancy to exact (edge pages looked into, whole chunks summarised at
freeze), and each indexed node write slot carries the regions whose own
selected nodes its claimed range holds. Germany indexed, 5 strips, smart,
interleaved `--iterations 1`; baseline through `--commit HEAD`.

| Arm | Cells (ms) | Write / extra-way sweep / reused frame blobs |
|---|---|---|
| HEAD `1fd53389` | `3e72a203` 3,178, `9dcd3b6b` 3,206 | 57,842 / 1,794 / 32,150 |
| Variant | `43dab72e` 3,224, `0a8a370d` 3,252, `ede6e914` 3,215 | 57,566 / 1,735 / 32,516 |

Medians 3,192 against 3,224 ms, +1.0%, every variant cell above both
baseline cells: inside the noise band, landed for the parity fix. The
phase split of the last pair (`brokkr sidecar --compare`) moves no phase
by more than 17 ms. The first baseline cell `c6ce1abb` (3,709 ms) ran
cold and is excluded. The exact test drops 276 write-pass blobs and 59 extra-way sweep
blobs no single extract reads, and the exact completion veto keeps 366
more node frames. No planet cell: the query cost is a few page probes per
blob and the change only removes reads.

### Node frame reuse for polygon, mixed and unindexed plans (bygg, 2026-11-30, against `07b987e3`)

Speculation was widened from fully indexed all-bbox plans to any plan of
at most 64 regions: polygons and mixed plans, and unindexed sorted input
(node-only blobs eligible, every blob's observed node extent in the
isolation check). Baseline cells ran HEAD `07b987e3` through
`--commit HEAD`; variant cells ran the working tree. Interleaved warm
`--iterations 1` cells, complete-ways unless noted, page cache warm
after the first cell of each block.

| Workload | HEAD (ms) | Variant (ms) | Delta | Framed / reused / node blobs |
|---|---|---|---|---|
| Denmark indexed, 1 strip + 3 municipal polygons | `87800fc3` 513, `0ae67a28` 499 | `63816a11` 505, `67f28873` 510 | neutral | 4,103 / 2,331 / 6,562 |
| Germany indexed, 5 strips + `berlin-concave` | `550d46fc` 3,530, `d244f579` 3,501, `30000d13` 3,479 | `4971f10e` 3,163, `00cf987e` 3,198 | -9.3% | 37,194 / 26,773 / 53,654 |
| Germany raw forced, 5 strips | `df760e33` 4,911, `9e0390cb` 4,889, `ec2671ab` 4,877 | `1a80f755` 4,392, `7770b7da` 4,435 | -9.7% | 47,131 / 36,939 / 62,461 |
| Germany raw forced, 5 strips, smart | `0e645aec` 5,216, `5815162c` 5,240 | `6e7d9e65` 4,749, `6b7f03a6` 4,764 | -9.0% | - |

The first variant cell of the Germany blocks (`0f4eb787` 4,442 ms indexed,
`f8e94d89` 5,602 ms raw) ran on a cold cache and is excluded. On Denmark
the node classify span grew 62 ms (`67f28873`: 158 ms against 96 ms in
`0ae67a28`) and the write span shrank 54 ms (228 against 282 ms): with
43% of encoded frames vetoed by isolation or completion, framing cost
equals the reread it saves at that size. On Germany the reused share is
72-78% and the write saving dominates. No io_uring arm: the dependency
multi engine writes every output through a buffered sync writer whatever
the configured backend. No cold pair was run. Plans over 64 regions stay
off until a fan-out measurement prices wider per-ID masks and per-worker
builders.

### Destination queues and tail packing (bygg, 2026-11-29, against `1d2bed18`)

The port preserved the retained node frames in the dependency writer.
Queueing alone kept output sizes and gave no consistent write-phase
improvement in four warm Germany pairs. Packing without queues cut
Germany output 35.5% for simple and 17.2% for complete-ways, with a
large serial rebuild cost. With four shared output workers, simple's
drain and complete-ways' wait for byte credit still made their warm
runs 9.8% and 21.2% slower. The Denmark verifier confirmed strict order
and element parity across the changed rebuilt boundaries.

On cold planet, the complete-ways write span shrank 123-196 ms in two
pairs and packing cut 21.0% of output. Simple cut 34.5% of output and
the two wall deltas changed sign. Keep the synchronous consumer and
per-blob framing. The small cold complete-ways gain comes with a second
scheduler, a second encode pass and the warm regressions above.

[Cell IDs, cache state, phase splits and byte counts](extract.md#multi-extract-output-re-judgment-bygg-2026-11-29-against-1d2bed18).

### Node frame reuse in five indexed bbox extracts (bygg, 2026-11-28, against `a7296cf0`)

Run `3459d47f` at HEAD `a7296cf0` and shadow run `4eebe4b4` on its working
tree executed the five longitude strips of the Germany dataset bbox.

```sh
brokkr bench --iterations 1 --hotpath region-extract --dataset germany --variant indexed --mode multi --regions 5 --strategy complete
```

The baseline was 4.495 s. Its header schedule took 1.266 s and read
2.23 million KiB from disk. Node classify was 481 ms, way classify 761 ms,
and the 1.885 s write pass ran at 30 cores with zero disk reads. The
shadow instrument's 3.304 s wall reflects a warm 36 ms header walk. Its
write pass took 1.924 s at 29.9 cores. Both runs produced the same
per-region counts and output byte sizes.

The shadow recorded actual node extents in classification and used
claims for skipped blobs, following the single-region isolation sweep.
At each second-pass inflate it timed decompression and measured every
destination's framed bytes. A destination qualified if the blob had
local spatial hits under the single-region hit cap, an isolated extent,
no completion ID for that region in the extent, and a single frame within
the reservation and framing limits. It collected exact completion IDs
from the frozen masks for this check. A whole-blob candidate also needed
every output destination to qualify and its extent clear of completion
IDs for every region. The shadow changed neither admission nor output.

| Measure | Shadow result |
|---|---:|
| Node blobs inflated at write, all classified earlier | 48,691 |
| Node blob bodies read a second time | 2,432,265,166 B |
| Inflated node payloads | 5,708,980,822 B |
| Second inflation time, summed across workers | 6.711 s |
| Node blob/destination pairs with output | 119,457 |
| Reusable blob/destination pairs | 103,087 |
| Framed node bytes, all destinations | 115,772,384 B |
| Reusable framed bytes, summed across destinations | 85,193,518 B |
| Whole-blob candidates with exact completion proof | 37,216 |
| Whole-blob candidates with the existing completion-page proof | 36,939 |
| Whole-blob candidates with one destination | 10,560 |
| Inflation time within exact whole-blob candidates | 5.060 worker-s |
| Total write-task time within exact whole-blob candidates | 27.583 worker-s |

| Reusable destinations per node blob | 0 | 1 | 2 | 3 | 4 | 5 |
|---|---:|---:|---:|---:|---:|---:|
| Blobs | 1,732 | 14,054 | 16,136 | 11,206 | 4,672 | 891 |

At baseline write concurrency, whole-blob reuse could remove about
170 ms of inflation on the warm workload before paying for speculative
framing, discarded candidates or publication. About 72 % of wholly
reusable blobs have multiple destinations, so the trial frames all of a
blob's spatial output in one walk. The existing completion-page proof
already covers over 99 % of exact whole-blob candidates. The shadow
nominated 115,785 destinations before completion and frame-size checks,
charging 7.64 million work units under the single-region accounting
rule. The earlier classifying walk can share its scan charge across a
blob's destinations. Framing and writing are still required for those
destinations, so the whole write-task time is only a ceiling.

The hotpath reports come from `brokkr results 3459d47f` and `brokkr
results 4eebe4b4`. The phase readings use `brokkr sidecar --human` and
`brokkr sidecar --durations --human` on both. See `brokkr sidecar
4eebe4b4 --counters --grep probe_node` for the node measurements.

The trial speculates for fully indexed complete-ways and smart plans with
at most 64 bbox destinations. It charges a shared work budget for one
walk and all region hits, and reserves bytes for every destination frame.
An intersecting extent, a possible completion in any region, or a frame
that exceeds its cap sends the whole blob through the ordinary write
pass. The writer emits retained frames in schedule order.

A is `--commit HEAD` (`a7296cf0`) and B is the working tree on that
revision. The first pair had a cold header walk on A (1.148 s and
2.17 million KiB from disk) and a warm walk on B (33 ms). It is recorded
below and excluded from the wall verdict. Two interleaved warm pairs
then used the same cached builds and input.

```sh
brokkr bench --iterations 1 --commit HEAD region-extract --dataset germany --variant indexed --mode multi --regions 5 --strategy complete
brokkr bench --iterations 1 region-extract --dataset germany --variant indexed --mode multi --regions 5 --strategy complete
```

| Arm | Run | Wall | Header walk | Node classify | Write | Peak anon |
|---|---|---:|---:|---:|---:|---:|
| A, cold | `39412427` | 4.408 s | 1.148 s | 485 ms | 1.896 s | 457 MiB |
| B, warm | `a36013ea` | 2.852 s | 33 ms | 942 ms | 1.022 s | 590 MiB |
| A, warm | `d1407a6f` | 3.243 s | 33 ms | 479 ms | 1.894 s | 409 MiB |
| B, warm | `d5a83ff8` | 2.831 s | 34 ms | 943 ms | 1.005 s | 583 MiB |
| A, warm | `a282341c` | 3.309 s | 34 ms | 479 ms | 1.959 s | 439 MiB |
| B, warm | `fa3db55a` | 2.843 s | 34 ms | 948 ms | 1.003 s | 576 MiB |

Keep whole-blob reuse. Wall fell 12.7 % and 14.1 % in the warm pairs.
Node classification took 464 to 469 ms longer. Write time fell 889 to
956 ms. Peak anonymous memory rose by 137 to 173 MiB. Every B cell framed
47,131 source blobs and reused 36,939, avoiding about 76 % of the node
rereads. Per-region counts and output sizes matched in all cells. Use
`brokkr results`, `brokkr sidecar --durations --human`, and `brokkr
sidecar --compare A B --human` for the cells. The reuse counters are in
`brokkr sidecar --counters --grep multi_extract_node_frames_` on B.

`brokkr check` passed. A fixture checks byte parity against single
extracts and proves that a possible completion for one destination
disqualifies the entire blob. `brokkr run --with pbfhogg pbfhogg-verify
-- multi-extract --dataset denmark --variant indexed --regions 5` passed
for all three strategies, with both strip-only and mixed polygon plans.

### Dependency engine reads only blobs that may hold a needed ID (bygg, 2026-11-26, variant uncommitted against `4edb8193`)

The smart extra-way sweep and the write pass cut by blob span as the
single-region engines are (extract.md, "Complete-ways and smart read only
blobs that may hold a needed ID"). Planet, default 5 strips of the dataset
(Berlin) bbox, smart, `--iterations 1`: baseline 81.9 s (`9832ab8f`),
variant 70.95 s (`7acfa7eb`), output bytes identical per region.
`MULTI_DEP_EXTRA_WAY_SWEEP` 9.88 to 1.14 s, write 43.1 to 41.2 s; the
classify phases within 2 %.

### Overlap components in the fused pass (bygg, 2026-11-26, against `61e55c62`)

The whole-kind disjointness gate replaced by overlap component tasks (a
component's `(id, region)` union, each blob emitting only to regions it is
read for). Default 5 strips, `--iterations 1`, interleaved, baseline first,
after one fstrim at the head of the suite (shared with the extract.md
cells).

| Form | planet baseline | planet variant | europe baseline | europe variant |
|------|-----------------|----------------|-----------------|----------------|
| admission checked per occurrence in emission | 49.19 s (`f46d422f`), 49.46 s (`bbacd277`), 50.01 s (`2399c7f2`) | 51.00 s (`c04fad88`), 50.94 s (`b3cea44f`), 51.44 s (`d1a2f12d`) | | |
| admission applied once per blob to the component table (landed) | | | 73.13 s (`1bc567c0`), 73.37 s (`3ad18301`) | 73.14 s (`698561c3`), 73.06 s (`62ab00cb`) |

The first form was about 3 % slower on planet, sign consistent in three
pairs, all in the node phase (`MULTI_NODE_FUSED` 28.9 s against 30.1 s,
27.4 cores both), which points at the per-occurrence region call. The
landed form keeps that call as it was and is neutral on Europe, node phase
36.31 s against 36.16 s. It was not rerun on planet: the item had used its
planet cell budget. These cells cover normal input.

### Denmark history version cuts (bygg, 2026-11-29, `8623a96d`)

The indexed Denmark `history-cuts` snapshot exercises two two-blob
components each in nodes and ways, plus one nine-blob component in
relations. The five strips' union admits 46,137 node blobs, including
both pairs. The eight-blob cap fuses the node and way kinds and refuses
the relation kind. Lowering the cap to one sends all three kinds to
classify and write.
[Fixture and single-region timings](extract.md#denmark-history-version-cuts-bygg-2026-11-29-8623a96d).

```sh
brokkr bench --dry-run region-extract --dataset denmark --snapshot history-cuts \
  --variant indexed --mode multi --regions 5 --strategy simple --bbox=10,54.9,12.8,56.9
brokkr bench --iterations 1 --commit HEAD region-extract --dataset denmark \
  --snapshot history-cuts --variant indexed --mode multi --regions 5 \
  --strategy simple --bbox=10,54.9,12.8,56.9
```

The dry run passed. The interleaved cap-1 control used the working tree
without `--commit HEAD`. Child times in run order follow, with classify
and write spans summed for kinds that used both passes.

| Cap | Wall (ms) | Nodes (ms) | Ways (ms) | Relations (ms) | Run |
|---|---:|---:|---:|---:|---|
| 8 | 964.0 | 560 | 218 | 33 | `ebf1ed29523b4891af8d45f0735e5c08` |
| 1 | 1010.4 | 615 | 235 | 20 | `e6c057aaf44e4440a3df364cfb502ad9` |
| 8 | 965.5 | 565 | 217 | 19 | `e5e59025c2894663aafa2c4ff8e3beee` |
| 1 | 1049.8 | 629 | 234 | 20 | `b5625f388b834b34a24647a8b8578787` |

The existing cap saved 4.6% and 8.0% wall. The node span accounted for
55-64 ms and the way span for 17 ms. The relation classify/write markers
appeared in all four runs. Peak sampled anonymous RSS was 297-298 MiB
at cap 8 and 277-279 MiB at cap 1. Running the same five-strip config
through `brokkr run pbfhogg -- extract --simple --config` on both builds
produced five byte-identical PBF pairs. Restored the eight-blob cap
after measurement.

### Per-region raw copy of node blobs (bygg, 2026-11-25, against `5e1e8843`)

A node blob is nominated and verified for a raw copy per region, as each
single extract decides it, instead of only when it lies inside every
region; this is for output parity, not speed. `brokkr bench --iterations
1 region-extract --mode multi --strategy simple --dataset planet` (5
strips), interleaved, baseline `--commit HEAD` at `5e1e8843`, variant
uncommitted on it:

| Arm | Wall | UUID |
|---|---:|---|
| base | 52.0 s | `50b51ec1` |
| variant | 51.6 s | `fdb15e70` |
| base | 51.5 s | `31a58623` |
| variant | 51.2 s | `e9c29ae8` |

Neutral: the phase split of the second pair is within 1 % per phase
(node fused 28.9 s against 28.7 s). No planet node blob lies inside any
strip, so the only added work is one bbox test per region per node blob.

### Per-region node blob admission (bygg, 2026-11-25, against `6a8edb6f`)

Each node blob carries the regions its bbox meets, and its occurrences
are classified for and written to those alone (simple fused and
two-phase, complete and smart node classify). `brokkr bench --iterations 1
region-extract --mode multi --dataset planet` (5 strips), interleaved,
baseline `--commit HEAD` at `6a8edb6f`, variant uncommitted on it:

| Strategy | Arm | Wall | UUID |
|---|---|---:|---|
| simple | base | 51.8 s | `8b6a457b` |
| simple | variant | 51.6 s | `d0224a32` |
| simple | variant | 51.8 s | `4b50e8af` |
| simple | base | 51.2 s | `7fc09b8c` |
| complete | variant | 74.0 s | `94d0e635` |
| complete | base | 71.7 s | `32c6baa5` |
| complete | base | 73.4 s | `bf3c1db5` |
| complete | variant | 71.8 s | `4933de4b` |

Neutral on both: the complete pairs disagree in sign, and the first
pair's 2.3 s gap sits in the header-only schedule scan (4.5 s against
6.2 s), I/O the change does not touch.

### Fused simple kind pass (bygg, 2026-11-25, against `a74c2464`)

`brokkr bench --iterations 1 region-extract --mode multi --strategy simple
--dataset planet` (5 strips), interleaved, baseline `--commit HEAD` at
`a74c2464`, variant uncommitted on top of it (the commit that lands
`extract/multi_fused.rs`):

| cell | wall | nodes | ways | relations |
|--|--|--|--|--|
| baseline `615b969f` | 68 s | | | |
| variant `2bd16e7d` | 51.5 s | | | |
| baseline `90f575e0` | 68 s | 15.48 + 23.02 s | 12.78 + 9.82 s | 0.35 + 0.22 s |
| variant `6f12427a` | 51.6 s | 28.86 s | 15.76 s | 0.39 s |

About -24 %, same sign in both pairs. Unlike single extract (about -9 %),
where the fused selection walk cost most of the removed scanner classify,
the multi selection walk keeps the columnar bbox test of the old node
classify and the way walk keeps its membership lookups; what goes is the
second pread, decompression, validation and block build per blob, and the
write pass's per-element membership lookup. The sidecar's per-phase memory
column reads about 0.90 GB in the fused node phase against 0.79 GB in the
old node write phase; schedule scan unchanged (6.5 s).

### Shared complete-ways and smart pass (bygg, 2026-11-25, against `b20ab376`)

Complete and smart multi-extract on sorted input share one
classify and write pass (`extract/multi_dep.rs`), replacing one
`extract_to` per region; cleaned simple joins simple's single pass.
Planet `planet-20260223-reindexed`, `brokkr bench --iterations 1
region-extract --mode multi`, 5 strips, interleaved. Baseline is
`--commit HEAD` at `b20ab376`; the variant is the uncommitted tree on it.

| Strategy | Arm | Wall | Peak anon | UUID |
|---|---|---:|---:|---|
| simple | base | 67.6 s | | `4b50d25e` |
| simple | variant | 68.2 s | | `d3162e42` |
| simple | variant | 67.8 s | | `f0a0f58c` |
| simple | base | 68.0 s | | `e1c35e96` |
| smart | variant | 86.1 s | 0.81 GB | `7539d5e4` |
| smart | base | 395.2 s | 1.38 GB | `d421b98c` |
| complete | base | 334.3 s | | `3e9fdf31` |
| complete | variant | 72.8 s | 0.80 GB | `5f38873a` |

Simple (uncleaned): neutral, medians 67.8 s against 68.0 s, so link 1's
clean branch and the factored-out helpers cost nothing. Smart -78 %
(4.6x), complete -78 % (4.6x), with lower peak anon. Smart variant
phases (`7539d5e4`): schedule scan 6.3 s, node classify 15.2 s, way
classify 13.0 s, relation classify 0.4 s, parents 0.02 s, extra-way
sweep 9.7 s, write 41.4 s. One pair per dependency strategy: a 4.6x
gap needs no more cells.

### Negative IDs as region members (bygg, 2026-11-18, against `c79e6cfd`)

Membership keys pages by the ID's two's-complement bits, so negatives land
in the ordered overflow map and positive input takes the same path minus a
sign check. Japan, 5 strips, simple, `--iterations 1` interleaved: baseline
1964 ms and 1966 ms against variant 1937, 1930 and 1915 ms, neutral. UUIDs
and the matching smart cell are in
[extract.md](extract.md#negative-ids-selected-exactly-bygg-2026-11-18-against-c79e6cfd).

### Shared region membership (bygg, baseline `4109d1c4`, 2026-11-08)

One `extract/membership.rs` `Membership` per kind (pages of 4096 IDs, a
union of members with a palette of region masks, a per-region mutable form
for revisited pages) replaced N `IdSet`s per kind. Before it, the five node
sets were 406 dense 4 MiB chunks each (8.5 GB, essentially the whole peak):
OSM IDs are chronological, so every region's nodes spread over the whole
ID history, and even 1M members over 400 chunks passes the 1024-member
sparse cap. Counted with temporary counters at baseline, item config: node
members per region 0.38e9 / 0.90e9 / 1.11e9 / 0.67e9 / 0.36e9 over 13.6e9
ID positions; way sets 5 x 45 chunks for 0.42e9 members.

Planet `planet-20260223-reindexed`, `--simple`, `--bench 1` cells,
interleaved. A is clean `4109d1c4` (stored); B is the uncommitted variant
on the same base (`--force`, numbers from `brokkr sidecar dirty`).

| Config | Arm | Wall | Peak anon | Node classify | Way classify | UUID |
|---|---|---:|---:|---:|---:|---|
| `--bbox=-10,35,32,72` | B1 | 118.8 s | 3.93 GB | 20.1 s | 17.4 s | (forced) |
| `--bbox=-10,35,32,72` | A1 | 121.5 s | 9.80 GB | 18.3 s | 20.9 s | `a89f3c1e` |
| `--bbox=-10,35,32,72` | B2 | 119.6 s | 3.94 GB | 20.2 s | 17.6 s | (forced) |
| default (dataset bbox) | B | 68.4 s | 0.79 GB | 16.8 s | 13.2 s | (forced) |
| default (dataset bbox) | A | 88.3 s | 2.01 GB | 17.2 s | 25.0 s | `21d32a8f` |

Item config: peak anon -60 %, wall -2 % (noise). Node classify pays
about 1.8 s for worker-side page encoding; way classify gains about 3 s
from one lookup per ref in place of up to N. Default config: -61 % peak
anon and -23 % wall: way classify halves and node write drops 29.4 s ->
23.3 s, the N small-but-dense sets having been cache-hostile lookups.
An earlier variant re-encoded every Incidence page at freeze (5.5 s
single-core at the end of node classify); freeze now re-chooses only
pages changed after their last encoding (52 ms).

| Dataset | 5-region wall | Commit | UUID | Mode |
|---------|--------------:|--------|------|------|
| Japan   | **7.7 s**  | `b7cd0e4` | `08fefe51` | `--bench 3` |
| Europe  | **799.9 s** | `b7cd0e4` | `c1ff6ec9` | `--bench 1` |
| Planet  | 965 s   | `7e9c2e9` | `1cd62e90` | `--bench` (pre-instrumentation) |

### Europe phase breakdown (commit `b7cd0e4`, UUID `c1ff6ec9`, plantasjen, `--bench 1`)

| Phase | Wall | % of total |
|---|---:|---:|
| MULTI_SCHEDULE_SCAN (header walk, 3 schedules + `NodeBlobInfo`) | 26.0 s | 3.3 % |
| MULTI_NODE_CLASSIFY | 15.8 s | 2.0 % |
| **MULTI_NODE_WRITE** | **413.4 s** | **51.7 %** |
| MULTI_WAY_CLASSIFY | 13.7 s | 1.7 % |
| **MULTI_WAY_WRITE** | **317.5 s** | **39.7 %** |
| MULTI_REL_CLASSIFY | 0.9 s | 0.1 % |
| MULTI_REL_WRITE | 12.1 s | 1.5 % |
| **MULTI_EXTRACT total** | **799.4 s** | 100 % |

Write phases dominate Europe: `NODE_WRITE` (52 %) + `WAY_WRITE` (40 %) =
92 % of wall. These are the real optimization targets.

### Compression inside the pool's tasks (bygg, 2026-10-31)

The write phases above were serial compression: every region's blocks were
compressed on the one consumer thread by its sync writer, so they ran at
2-3 user cores while the decode workers parked on result send (stored cell
`831424c0`, commit `179f1b7e`: `ordered_pool_result_send` 17,260
thread-seconds, `writer_compress_ns` 608 s against 613.6 s of write phases).
The workers now compress and frame each region's blocks in the task and the
consumer only copies frames into the writers. Output bytes are unchanged.

Planet, 5 strips `--bbox=-10.0,35.0,32.0,72.0`, simple, `--bench 1`,
interleaved baseline / variant / variant / baseline, baseline `d653c2b7`
(`--commit`), variant the same tree plus the change, measured uncommitted
with `--force`:

| Cell | Wall | NODE_WRITE | WAY_WRITE | REL_WRITE | Peak anon |
|---|---:|---:|---:|---:|---:|
| baseline `2185e803` | 675.2 s | 362.3 s | 257.3 s | 9.2 s | 9.86 GB |
| variant (forced) | 128.0 s | 52.2 s | 28.9 s | 0.9 s | 9.93 GB |
| variant (forced) | 128.7 s | | | | |
| baseline `ab191862` | 675.4 s | | | | |

The second pair's phase split was not re-read; its walls agree with the
first pair's to under 1 %.

Classify phases are unchanged (node 20.9 s, way 17.7 s). In the variant
`ordered_pool_result_send` is 0 and the consumer waits on the workers
instead (`ordered_pool_result_recv` 70.7 s): the write phases are now
decode, classify and compress bound across the pool.

Counters emitted (UUID `c1ff6ec9` values):
- `multi_extract_region_count=5`
- `multi_extract_node_blobs`, `multi_extract_way_blobs`,
  `multi_extract_relation_blobs` (schedule sizes)
- `multi_extract_nodes_written`, `multi_extract_ways_written`,
  `multi_extract_relations_written` (cross-region totals)

Runs stored before 0.8.0 have older names for some counters, with the same
meaning: `multi_extract_nodes_written` is now `multi_extract_nodes_in_region` (it
never counted the nodes that ways or relations bring), `multi_extract_ways_written`
is `multi_extract_ways_matched`, and in the single extract `extract_nodes_in_bbox`
is `extract_nodes_in_region` and `extract_ways_written` is `extract_ways_matched`.

## History

### Multi-extract

#### Partial per-region node-blob passthrough disproved (commit `57b01f9`, 2026-04-20, plantasjen)

A shadow counter classified every node blob by whole-blob containment in
each region's bbox without copying anything raw. Planet 5-region
`extract --config --simple` (bbox -25,34,45,72), UUID `dad573cb`: 0 of
32,835 node blobs would have qualified for partial passthrough; all landed
in the none-contained bucket, and the all-regions-contained fast path also
fired 0 times. Verdict: dropped, shadow reverted. The pin comment in
`crates/lib/src/commands/extract/multi.rs` carries the reasoning.

#### Way-classify scratch reuse (commit `b7cd0e4`, 2026-04-17)

The way-classify phase used `|| ()` as its per-worker init and
allocated `vec![Vec::<i64>::new(); n]` fresh inside the classify
closure on every blob, letting each inner `Vec<i64>` grow through
repeated doublings on each block rather than amortizing capacity
across the ~N blobs each decode worker processes. Fix swapped to the
same pattern the node classify phase already uses (per-worker scratch
cleared-not-dropped between blocks, drained into the return value).

| Scope | WAY_CLASSIFY pre-fix | WAY_CLASSIFY post-fix | Δ |
|---|---:|---:|---:|
| Japan 5-region | 892 ms (`8bc1773f`) | 848 ms (`08fefe51`) | **-44 ms / -5 %** |
| Europe 5-region | (no paired pre-fix bench) | 13,675 ms (`c1ff6ec9`) | - |

Japan phase delta is within the 5-10 % range expected from the
mechanism (fewer growth reallocations per inner `Vec<i64>`). Europe
was not paired-benched because the targeted phase is only 1.7 % of
wall - a near-perfect phase speedup would still be within single-shot
noise on total. No regression on either scale. The fix is of interest
at planet scale only if multi-extract becomes a recurring workload.

---

