# Diff

## Claimed counts kept apart from counted ones (bygg, 2026-12-26, against `74559d4d`)

Each unit now lists the blob pairs it skips, and the action for such a pair says
where the blob is. The arm is the landing commit's library code ("Keep claimed
element counts apart from counted ones"), measured before its last amend. Matched
rounds of single iterations of `diff-pair`:

| Params | Medians, `74559d4d` against the change | Change slower in | Paired difference | Invocation |
|---|---|---:|---:|---|
| `--dataset denmark --from base --to 20261210 --cache warm` | 957 against 940 ms | 3 of 10 | -14 ms | `3d52f68a` |
| `--dataset germany --from base --to 20260420 --cache cold` | 4,816 against 4,961 ms | 8 of 8 | +94 ms | `0e82b3f2` |
| the same again | 4,988 against 5,010 ms | 7 of 16 | -12 ms | `996b1853` |

Verdict: no cost found. The first Germany set was slower in every round and was
repeated for that; twice as many rounds came out level. In the one pair of it
whose sidecars were compared, 114 of the 158 ms lay after the scan, where the
output is synced. A warm Germany set (`b2986cb4`) measured nothing: the host could
not hold both inputs in the page cache that day.

## Merge join moved beside diff, one element ID and kind (bygg, 2026-12-25, `577ad3b9` against `ca4f10cf`)

The merge join became a module of diff, and the separate element ID and kind
functions of diff, digest, apply-changes and other commands became methods of
`Element`. Matched rounds of single iterations, medians:

| Bench | `ca4f10cf` | `577ad3b9` | `577ad3b9` slower in | Invocation |
|---|---:|---:|---:|---|
| `diff-pair --dataset denmark --from base --to 20261210 --cache warm` | 909.1 ms | 919.1 ms | 8 of 10 | `607b13b7` |
| `diff-pair --dataset germany --from base --to 20260420 --cache warm` | 4635.2 ms | 4625.9 ms | 5 of 12 | `ecd728a5` |
| `canonical-digest --dataset denmark --form content` | 348.7 ms | 347.1 ms | 4 of 10 | `37111ece` |
| `apply-diff --dataset denmark --cache warm` | 219.5 ms | 219.4 ms | 6 of 10 | `27813426` |

Verdict: no cost. Denmark's diff leaned slower by about 1 %, so Germany, with
about five times the wall, was run to settle it: a cost per element would show
there, and it does not.

## Output held back by the walk past the last selected kind (bygg, 2026-12-03, `ffe9644a`)

Question (pbfhogg#122): a diff restricted to some kinds still reads the headers
of the kinds after them, and output that is ready can wait for that. How long?
`brokkr bench --iterations 1 diff-pair --dataset planet --from base --to 20260411
--type node --cache cold`, Linux 7.2.14 (xanmod): 53.4 s (`e951a6ba`), sampled
every 0.1 s.

The first output came within 0.4 s of the start. Near the end, output stood still
for about 0.3 s while the planner read the way and relation headers of both
inputs, and then the last units were written.

Verdict: no change. An input with few selected units has its first output held back
by the same walk. Not run: `--direct-io`, or a host that refuses the helper threads,
where the walk is slower.

## Kind-restricted diff reads ahead (bygg, 2026-12-03, against `3b0c1391`)

Question (pbfhogg#112): what does the pair cursor cost without speculative
helpers? `brokkr bench --iterations 1 diff-pair --dataset planet --from base
--to 20260411 --type KIND --cache cold`, both inputs evicted first, Linux 7.2.14
(xanmod). The baseline tree already held the getid and writer changes of the same
day, and not the diff one. The new cells are of the final code (`relation` is the
fastest of three iterations, 1.7 to 1.8 s).

| `--type` | No helpers | Helpers on both cursors |
|---|---:|---:|
| `relation` | 15.4 s (`79370e7f`) | 1.7 s (`0e1cb195`) |
| `way` | 51.5 s (`7931970b`) | 31.8 s (`7592b443`) |

Each cursor has the full set of helpers. The planner walks one input at a time,
and a set split between them was slower (relation, three iterations each: 2.1 s,
`f9a21e95`, against 1.8 s, `00b1ec2b`).

Verdict: keep. The merge workers start before the planner, so that no helper
takes a thread they need. Starting them before the first unit instead of with it
cost nothing measurable on an unrestricted diff: Germany `--from base --to
20260420`, warm, three iterations each, 4.4 s (`76888aa5`) against 4.5 s
(`04b5f0d3`). Not run: matched rounds, `--direct-io`. OSC output takes no `--type`,
compares every kind and streams both inputs.

## Direct indexed diff reads ahead (bygg, 2026-12-01, against `4a3df15d`)

`brokkr bench --iterations 1 diff-pair --dataset germany --from base --to
20260420 --direct-io yes`, interleaved A (`--commit HEAD`, `4a3df15d`) and
B (the working tree, every direct `FileReader` a copying stream that reads
ahead in whole 8 MiB extents on two threads once past its first 256 KiB).
Direct input bypasses the kernel page cache, so the cells were not
cache-prepared.

| Arm | Run | Wall (ms) | Peak RSS |
|---|---|---:|---:|
| A | `2e60f81a` | 6,569.3 | |
| B | `8fa2c454` | 4,471.7 | |
| A | `3b8d2878` | 6,619.6 | 0.87 GB |
| B | `9f72c9cc` | 4,519.9 | 1.50 GB |

-32% in both pairs. The record below was measured buffered, before the
bench had a direct-I/O parameter: with one synchronous 256 KiB read at a
time per input the planner's reads did set the wall (the node phase ran
13 cores in A against 31 in B), and with read-ahead direct diff is level
with buffered (4.28-4.32 s there). The peak rises because the planner now
fills its 512 MiB range window, as buffered diff does (1.46 GB at
`e3e36cfc`); A never filled it.

## Cold indexed diff is not read-bound (bygg, 2026-11-30, `826fc69b`)

Question: would concurrent payload readers make the cold indexed planner
faster. `brokkr bench --iterations 1 diff-pair --dataset germany --from
base --to 20260420`, buffered (the bench has no direct-I/O parameter),
cold cells prepared with `scripts/evict_page_cache.py` on both inputs:

| Cache | Run | Disk read | Wall (ms) |
|---|---|---:|---:|
| evicted (partly re-read by the runner) | `b8927e83` | 4.0 GB | 4,058.9 |
| warm | `e2c57e77` | - | 4,287.4 |
| evicted | `7fcfdaf2` | 8.5 GB | 4,315.2 |
| warm | `e3e36cfc` | - | 4,284.5 |

The runs are marked dirty only for the untracked probe example; the
library was `826fc69b`.

The fully cold run matches the warm ones. The node and way phases ran
25-32 of the host's 32 hardware threads, so comparison work, not the
planner's reads, sets the wall here. The same host's drive reads 3.9 GB/s
with one buffered read at a time, 7 GB/s with several MiB in flight (probe
in check.md), well above the 2.2 GB/s the planner draws from both inputs
over this wall. Declined for this host and pair: no reader change.
A larger pair, slower storage or a cheaper comparison could make the reads
matter again; the planner's steady refill wait is the first number to
read when that is asked.

## Indexed planner and ordered-head waits (bygg, 2026-11-29, `d272fa86`)

```sh
brokkr bench --iterations 1 --hotpath diff-pair --dataset germany --from base \
  --to 20260420 --variant indexed --to-variant indexed
brokkr bench --iterations 1 diff-text --dataset denmark --old base \
  --old_variant indexed --new 320k --new_variant indexed
```

The Germany baseline `4d2978fe` took 4.728 s with roughly 8.7 GB of
sampled device reads. It issued 311 units, with 183 node, 122 way and
six relation units. It reported 7,952,543 differences and wrote
150,641,304 bytes. The profile shows 119 worker-seconds in indexed merge,
including 52.7 in decode and validation and 65.8 in paired element merge.

The temporary probes in `units.rs` and `merge_join.rs` timed the one
planner's header and payload calls and its sends on a full plan queue.
They also timed the calling thread only when it found the plan queue
empty, splitting the first unit, the rest of the pre-spawn refill and
the refills after a unit ended. Head wait is the calling thread waiting
for the ordered unit's next item or terminal. Worker job-lock wait is
summed across idle workers queued behind a peer that holds the mutex on
the job receiver. It describes idle worker time and can overlap the
calling thread's planner or head waits.

| Run | Child wall | First unit | Rest of initial fill | Steady planner receive | Ordered head receive | Job-lock wait |
|---|---:|---:|---:|---:|---:|---:|
| Germany baseline `4d2978fe` | 4.728 s | | | | 2.211 s | 10.92 worker-s |
| Germany cold probe `8c1e8cc6` | 4.861 s | 14.0 ms | 390.0 ms | 2.320 s | 1.977 s | 12.61 worker-s |
| Germany warm probe `f479276d` | 4.398 s | 5.6 ms | 180.6 ms | 232.0 ms | 3.842 s | 4.44 worker-s |
| Denmark warm common-output probe `216a72a2` | 1.259 s | 0.5 ms | 13.3 ms | 17.5 ms | 769 ms | 3.41 worker-s |

Cold was prepared with `POSIX_FADV_DONTNEED` on both files. Warm was
preceded by reading both input files and sampled zero physical reads.
Each Germany probe pulled 9.488 GB of blob bodies. Header reads and parsing took
207 ms cold and 45 ms warm. Reading the bodies, including allocating the
per-frame storage, took 3.381 s cold and 1.250 s warm. The planner's
blocked sends into the full bounded queue took 0.702 s cold and 2.418 s
warm. The planner spent less time waiting on a full queue when storage
was slow, and the caller spent more time waiting for it. Warm time is
dominated by the ordered merge once it starts. Before the trial, the
initial full-window fill was on the startup path in both regimes.

Denmark's common-output control wrote 945.4 MB. The planner spent 155 ms
reading 957 MB of bodies and 679 ms blocked on a full queue. Its 17.5 ms
steady receive is 1.4% of wall even if eliminated in full. No worker
blocked sending results. This separates the head delay from the older
`5432aac7` trace's 17 worker-seconds of mutex wait and 2.4 s of head
wait. The temporary counters were removed.

### Start indexed workers on the first unit

```sh
brokkr test first_streamed_job_runs_while_the_source_refills --sweep all
brokkr check
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --format text
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --format osc
brokkr bench --iterations 1 --commit HEAD diff-pair --dataset germany --from base \
  --to 20260420 --variant indexed --to-variant indexed
brokkr bench --iterations 1 diff-pair --dataset germany --from base \
  --to 20260420 --variant indexed --to-variant indexed
```

The trial starts indexed diff and derive workers when the first unit is
queued, then refills the same window. It leaves the unit size, bounded
channels and planner's failure position in order. The regression test
waited for the first worker before reporting a source error during refill,
and confirmed that the first unit's error reaches the caller. `brokkr
check` passed (`1795925586647-2`). The Denmark text and OSC checks passed
in `1795925751-175-62ab6204779b3b0e` and
`1795925774-90-99b595ecf73416b9`.

The last two commands ran A/B/A/B, with A at `d272fa86` and B on its
working tree. Both inputs were advised out of cache before each cell.

| Cell | Run | Wall | `DIFF_SCAN` | Sampled reads during scan | Peak anon | Job-lock wait |
|---|---|---:|---:|---:|---:|---:|
| A1 | `5a1a0aa1` | 4.798 s | 4.689 s | 8.27 GiB | 1,448,024 KiB | 11.46 worker-s |
| B1 | `9ab6b854` | 4.502 s | 4.451 s | 8.13 GiB | 1,456,856 KiB | 18.21 worker-s |
| A2 | `ba6736d4` | 4.737 s | 4.668 s | 8.18 GiB | 1,450,204 KiB | 11.43 worker-s |
| B2 | `6f55b212` | 4.522 s | 4.428 s | 8.08 GiB | 1,442,112 KiB | 17.88 worker-s |

Kept. Wall fell 6.2% and 4.5%, with the median down 5.4%. The scan
itself saved about 239 ms in each pair. Sampled device reads differed by
less than 2% within each pair, and all four printed identical summary counts
and wrote 150,641,304 bytes. The earlier workers had more time to park
on the job mutex during refill, so the summed wait rose while wall fell.
The matched trial measures the gain for cold indexed Germany.

Close a planner-throughput change for the measured warm common-output
workload. Defer parallel body readers for cold inputs. Their comparison
needs matched device reads and bounded admission with the same header
checks and planner refusal order. Earlier worker startup addresses the
initial dependency. Steady cold body-read waits remain a separate cost.

## Reused OSC writer buffers and owned text chunks (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

OSC writers format numbers into reused buffers; the text sink fills owned
chunks instead of copying each piece out; gzip members reuse a per-thread
deflate state. Planet `diff-pair --from base --to 20260411`,
`--iterations 1` interleaved:

| Format | `1361533e` | `da1f1a55` |
|---|---|---|
| `osc` | 2m14s `efca6bad`, 2m16s `37eb3a93` | 2m17s `5ee91039`, 2m15s `6d04d7cd` |
| text | 1m47s `c436fe0d`, 1m47s `f9bfe496` | 1m50s `579eb41b`, 1m49s `6a01eace` |

Both neutral (text within 2-3 %). The gzip member reuse, measured once
`diff-pair` gained `--output-name`: `--format osc --output-name
diff.osc.gz`, `1361533e` 1m58s `26a2e747`, 1m59s `da299189`; `6808a7c1`
1m58s `6e4169d6`, 1m58s `b0a86b45`. Neutral: per-member deflate setup was
not on the critical path.

The pbfhogg CLI command is `diff` (single command). Its performance
shape depends on the inputs: two PBFs with byte-level blob overlap
(e.g. one derived from the other via `apply-changes`) trigger a
byte-equal fast-path that skips decode for unchanged blobs; two
independent snapshots (e.g. Geofabrik planets weeks apart) have no
byte-level overlap and require reading and validating both payload streams. Indexed
inputs run the streaming work-unit engine. Inputs without indexdata use
ordered decode read-ahead and can compare elements in validated key ranges.

The script benches split the two input shapes: `diff-pair` feeds two
independent PBFs, `diff-applied` applies an OSC to the base first so the
fast-path engages. Cells recorded before the script benches name the
former typed commands, `brokkr diff-snapshots` and `brokkr diff`.

## Current baselines

### Unindexed verbose rows named by the range worker (bygg, 2026-12-01, against `b8f628a6`)

```sh
brokkr bench --iterations 1 diff-text --dataset germany --old_variant raw \
  --new 20260420 --new_variant raw --common no --verbose yes
brokkr bench --iterations 1 diff-unindexed --dataset germany --new 20260420
```

Verbose text on unindexed input used to rebuild each modified pair on the
calling thread by walking the unit's ranges again with `nth`, every
skipped row built in full, all serial behind parallel range workers. The
range worker now names each modified row where it met it and the caller
rebuilds only those rows. A used `--commit HEAD`, B the working tree:

| Cell | `b8f628a6` | Variant | Delta |
|---|---:|---:|---:|
| verbose, pair 1 | `50168d0f` 29,315 ms | `dc5185c7` 11,208 ms | -62% |
| verbose, pair 2 | `5d380c0f` 29,320 ms | `7f7eb3f4` 11,240 ms | -62% |
| verbose, final code | | `f5eab566` 11,450 ms | |
| plain `-c`, pair 1 | `c61cb4b5` 7,541 ms | `9072608c` 7,717 ms | +2.3% |
| plain `-c`, pair 2 | `56fc5865` 7,530 ms | `92a10fca` 7,719 ms | +2.5% |

The verbose pairs ran on an earlier shape of the variant, the final cell
on the landed one. The non-verbose cost lands under the 2 to 3 percent
rule for its verbose benefit; the cells with the walk-free read changes
alone (`9db78df5`, 7,650 ms) place it in the read layer, not the range
merge.

Three shapes were measured and dropped on the way, each against HEAD's
7.5 to 7.6 s on the plain cell: (1) a verbose action carrying both
versions made `RangeTextAction` 32 bytes instead of 24, because a second
variant as wide as `Modified` loses the niche layout, and since the
planner charges that size per row on every text run, node units went
from 15,426 to 21,532 (`f7c34729`, 8,242 ms); a const assertion now pins
the size. (2) One located walk for every path, origins carried by every
head, cost 7.9 to 8.1 s (`5ffa457c`, `536adf13`); the plain path keeps
the original walk. (3) A second, const-generic instantiation of the
block iterator's step for the record capture cost about 0.4 s on top
(`73649e8a` 8,124 ms against `8c1539fc` 7,589 ms with that instantiation
dead); the iterator stores the plain record on its one step instead.

### Indexed OSC elements built from the emitted row (bygg, 2026-11-30, against `f48ba9a6`)

```sh
brokkr bench --iterations 1 diff-pair --dataset germany --from base --to 20260420 --variant indexed --to-variant indexed --format osc
```

Attribution first. A temporary probe at `f48ba9a6` (run `0cd3b5f9`)
split the full cursor's `nth(skip)` into its skip loop and the returned
row. Node rows skipped: 344,155,153, taking 9.99 summed worker-seconds
(about 29 ns per row). The 5,782,913 returned node rows took 0.29 s. So
the replay, not the emitted row, was the cost, on a scan that runs at 28
to 31 cores.

The change removes the separate forward walk. A created or modified
element is built from the comparison row being emitted: its decoded ID,
coordinates and tag run, or its parsed plain record. Dense metadata is
folded forward from the group start column by column, without building
the rows in between. Skipped ways, relations and plain nodes now cost
nothing beyond the comparison walk. Interleaved cells, page cache warm
after the first:

| Pair | `f48ba9a6` | Variant | Delta |
|---|---:|---:|---:|
| 1 | `1aa57bc2` 5,918 ms | `069d13df` 5,732 ms | -3.1% |
| 2 | `2c67e1b1` 5,886 ms | `75dad048` 5,689 ms | -3.3% |
| 3 | `5ec8583f` 5,841 ms | `3c3d4bef` 5,717 ms | -2.1% |

Median 5,886 to 5,717 ms, -2.9%, every pair faster. Kept.
`brokkr run --with pbfhogg pbfhogg-verify -- diff` passed on Denmark.

### Consumer-scoped validation for indexed text

Measured on bygg on 2026-11-29 against `bc183a76`. A used `--commit HEAD`;
B used the port on the working tree. Germany is an independent indexed
snapshot pair large enough to reproduce the validation effect, so the
re-judgement used it in place of the earlier planet pair.

```sh
brokkr bench --iterations 1 --commit HEAD diff-pair --dataset germany --from base --to 20260420
brokkr bench --iterations 1 diff-pair --dataset germany --from base --to 20260420
```

The measured `binary_with` call temporarily requested page-cache preparation
for both bound inputs. Brokkr checked their residency before launching the
child. The warm pilot was A `608d6464` (4.261 s), B `e2b67e50` (4.073 s),
then A `7d8dd8fb` (4.385 s). B attempts `24497bd9` and `3a744837` failed
residency checks before starting a child. The main series then ran both
arms with zero resident input bytes at launch. The benchmark edits were
temporary.

| Pair | A run | A wall | B run | B wall | Wall saved | `DIFF_SCAN` saved |
|---|---|---:|---|---:|---:|---:|
| 1 | `ed59dfe4` | 4.542 s | `9b4615a5` | 4.336 s | 206 ms | 209 ms |
| 2 | `618038e2` | 4.545 s | `265d5da9` | 4.392 s | 153 ms | 138 ms |
| 3 | `bc6f2ec8` | 4.568 s | `a8475653` | 4.388 s | 180 ms | 168 ms |
| 4 | `29dbcf96` | 4.496 s | `9f1e25b5` | 4.358 s | 138 ms | 157 ms |

The candidate won all four cold pairs. Median paired wall savings were
167 ms (3.7%). The scan shortened by 138 to 209 ms and sampled process
CPU fell by 5.90 to 7.42 CPU-seconds. Sampled device reads rose by 0.5% to
1.5%. Both warm pilot arms had zero sampled device reads, with a 188 ms
wall gain. All timed cells reported
7,952,543 differences and wrote 150,641,304 bytes, with identical summary
counts.

The same cold commands with `--hotpath` measured A `4ccb3fa8` (4.505 s)
and B `e5201c8a` (4.375 s). Both made 125,621 decode and validation calls.
Summed `validate_block` time fell from 20.03 to 16.01 worker-seconds, with
decompression essentially flat at 30.31 to 30.17 worker-seconds. Total
decode fell from 51.52 to 47.26 worker-seconds. The paired merge, which
includes deferred version reads, also fell from 64.42 to 60.08
worker-seconds.

Kept for indexed text and count-only diff. The port uses the existing
group projection and keeps kind, count, range
and order checks ahead of clipping. The metadata cursor checks the version
at its output use, and verbose text reuses the block element iterator with
metadata stripped. The shared new-side OSC block and unindexed ranges
keep their full validation boundary. The changed text refusal behavior is
documented in [DEVIATIONS.md](../../DEVIATIONS.md#diff-text-indexed-metadata-is-checked-when-a-version-is-printed).

`brokkr check` passed all seven sweeps (18,387 tests, history `85637`).
The indexed Denmark text (`1795965328-294-aa06ceba7bb4ff20`) and OSC
(`1795965357-209-6daedbd57f76bfa1`) verifiers passed with the non-profiled
candidate artifact `61e5df34652cb3dc9df6029c6d25c2e8` supplied via
`--pbfhogg`. A fixture also exercises a skipped malformed DenseInfo
message, the source location on a refused printed version, and verbose
text with an over-wide unused Info scalar.

### Validated way and relation ranges for unindexed diff and derive (bygg, 2026-11-29, against `9c85d526`)

The HEAD text sidecar (`ceab6848`, child 2) puts 20.385 s of its
24.950 s wall in the way phase. It averaged 2.2 cores with four
voluntary context switches. Paired decode was keeping the single merge fed.

The trial extends the validated ranges to ways and relations using the
existing 16 MiB per-range cap. [Diff pipeline](../pipeline.md#diff--derive-changes).

On raw Germany snapshots `base` and `20260420`, each script ran
A/B/A/B with default workers and one iteration per cell. A used
`--commit HEAD` at `9c85d526`. B used the working tree on that commit.
The text script makes both inputs cold. The OSC script leaves cache
state as found.

```sh
brokkr bench --iterations 1 diff-unindexed --dataset germany --old base \
  --old_variant raw --new 20260420 --new_variant raw
brokkr bench --iterations 1 diff-pair --dataset germany --from base \
  --to 20260420 --variant raw --to-variant raw --format osc
```

| Form | Cell | Run | Child wall | Node span | Way span | Way cores | Relation span | Peak anon |
|---|---|---|---:|---:|---:|---:|---:|---:|
| Text | A1 | `ceab6848` | 24.950 s | 3.897 s | 20.385 s | 2.2 | 0.634 s | 117,176 KiB |
| Text | B1 | `bebada26` | 7.394 s | 3.878 s | 3.369 s | 17.2 | 0.111 s | 146,300 KiB |
| Text | A2 | `77a58302` | 25.054 s | 3.923 s | 20.463 s | 2.2 | 0.633 s | 118,472 KiB |
| Text | B2 | `b66d79ce` | 7.407 s | 3.850 s | 3.382 s | 17.1 | 0.111 s | 156,016 KiB |
| Plain OSC | A1 | `4347a585` | 30.898 s | 4.974 s | 24.117 s | 2.1 | 0.985 s | 222,120 KiB |
| Plain OSC | B1 | `fb9ac90d` | 9.686 s | 5.010 s | 3.571 s | 17.3 | 0.280 s | 305,272 KiB |
| Plain OSC | A2 | `d7a281d4` | 30.277 s | 4.971 s | 23.508 s | 2.1 | 0.974 s | 224,224 KiB |
| Plain OSC | B2 | `2f508db2` | 9.672 s | 5.008 s | 3.581 s | 16.9 | 0.265 s | 327,460 KiB |

Kept. Text wall fell 70.4% in both pairs. Plain OSC wall fell 68.7%
and 68.1%, with the median down 68.4%. The way phase accounts for most
of the gain. Node wall stayed within 2% and sampled way reads differed
by less than 4% in each pair. OSC assembly stayed at about 0.68 s. The
largest working-tree anonymous memory peak, about 320 MiB, occurred
in the OSC relation phase. Each text B cell issued 5,968 way and 222
relation ranges. Each OSC B cell issued 2,731 way and 208 relation ranges.

Every cell reported 7,952,543 differences (3,918,841 creates, 3,460,983
modifies, 572,719 deletes). The text runs also agreed on 495,644,074
common elements. Every text output was 150,641,304 bytes and every plain
OSC output was 1,949,482,408 bytes.

`brokkr check` passed with 18,346 test executions across six test
sweeps. The range fixtures compare serial and parallel verbose text,
plain OSC and gzip OSC bytes, exercise filtered phases and signed
duplicate IDs across block boundaries, and check refusal precedence
and the byte-cap fallback.

Denmark indexed verification, including inputs stripped of indexdata,
passed for text in `1795952993-294-060102a3d528909c` and OSC in
`1795953060-209-42127c2b2454711e`. Both used the verifier's
`--pbfhogg` override with the Brokkr-built benchmark artifact
`5de00f358a8eb905bef74fed50283069` to preserve the executable through
the verifier's copy step.

### Validated node ranges for unindexed diff and derive (bygg, 2026-11-29, against `ec7b6018`)

The paired decode workers check canonical node ID order on accepted
payloads. The range planner uses the smaller of the last keys observed
on the open inputs, keeping any block that crosses the cut. The cut ID and all
its occurrences belong to the following unit. The ordered pool drains
text actions through the caller's writer and XML writes into the
existing three plain OSC fragments. The final assembly still determines
the gzip member boundaries. At that revision, ways and relations used
the element stream.

Each range charges retained decoded block capacity and, for text, its
worst-case action storage. There is a 16 MiB cap per unit and a 512 MiB
charged window across issued units. If a range cannot be closed inside
the budget, or lookahead encounters a warning or input fault, the
element stream continues from the last cut with the retained blocks and
the same readers. A pending repeated-ID refusal from derive closes
when the next action reaches the sink or the node phase ends.

The comparison used the raw Germany snapshots `base` and `20260420`
with default worker sizing. A was `--commit HEAD` at `ec7b6018`, and B
was its uncommitted working tree. Each command ran A/B/A/B, one
iteration per cell. The text script makes both inputs cold before the
measured child. The OSC script leaves cache state as found.

```sh
brokkr bench --iterations 1 diff-unindexed --dataset germany --old base \
  --old_variant raw --new 20260420 --new_variant raw
brokkr bench --iterations 1 diff-pair --dataset germany --from base \
  --to 20260420 --variant raw --to-variant raw --format osc
```

| Form | Cell | Run | Child wall | Node span | Node cores | Way span | Peak anon |
|---|---|---|---:|---:|---:|---:|---:|
| Text | A1 | `a81b157c` | 68.167 s | 46.630 s | 1.39 | 20.873 s | 67,340 KiB |
| Text | B1 | `6d8aaac7` | 25.384 s | 3.882 s | 27.89 | 20.830 s | 114,864 KiB |
| Text | A2 | `d691ca98` | 67.819 s | 46.317 s | 1.39 | 20.845 s | 66,560 KiB |
| Text | B2 | `6e813d7a` | 25.172 s | 3.889 s | 27.78 | 20.584 s | 112,288 KiB |
| Plain OSC | A1 | `10325e6b` | 75.242 s | 50.247 s | 1.36 | 23.022 s | 66,784 KiB |
| Plain OSC | B1 | `3e256685` | 30.916 s | 4.979 s | 23.36 | 23.945 s | 222,336 KiB |
| Plain OSC | A2 | `5466e43a` | 74.972 s | 50.037 s | 1.36 | 23.165 s | 65,080 KiB |
| Plain OSC | B2 | `f9fbb982` | 30.266 s | 4.978 s | 23.36 | 23.437 s | 217,172 KiB |

Kept. Text wall fell 62.8% and 62.9%, with the median down 62.8%.
OSC wall fell 58.9% and 59.6%, with the median down 59.3%. The node
span accounts for the gain. The way phase takes most of the remaining
wall. Sampled node reads were within 3.5% in all four pairs. The text
action reservation cut 15,426 ranges in each text B cell. Each OSC B
cell cut 3,034 ranges and spent under 0.9 s in final document assembly.
Both forms reported 7,952,543 differences. All text cells wrote
150,641,304 bytes, and all OSC cells wrote 1,949,482,408 bytes.

`brokkr check` passed. The test fixtures cover duplicates across range
edges, a range too large to cut, refusal priority across a cut and
byte parity for verbose text, plain OSC and gzip OSC. Denmark indexed
verification, including stripped inputs, passed for text in
`1795950926-209-9b76e55b2e70c230` and OSC in
`1795950950-209-d9d87540e5c16469`. Both used the verifier's
`--pbfhogg` override with the Brokkr-built CLI because copying the
default peer launcher into the verify directory loses its launch plan.

### Parallel decode for unindexed diff and derive (bygg, 2026-11-28, against `d5dd14b0`)

Both inputs decode and validate ahead of the single element merge. The
paired reader uses a shared worker pool, a byte budget per input and
ordered delivery to each cursor.

Germany, independent raw snapshots (`base` and `20260420`), interleaved
`--iterations 1`. A is HEAD `d5dd14b0`. B is the working tree on that
commit.

| Bench and arguments | A | B |
|---|---|---|
| `diff-unindexed --old base --old_variant raw --new 20260420 --new_variant raw` | 1m43s `0fa67537`, 1m43s `fcedee80` | 1m07s `366eb608`, 1m07s `ba5201a2` |
| `diff-pair --from base --to 20260420 --variant raw --to-variant raw --format osc` | 1m52s `e864d5e3` | 1m15s `eda83101` |

The text runs alternated A/B/A/B and the OSC runs A/B. Keep: text and
OSC took about 35 % less wall time. In the OSC run, peak anonymous memory
was about 71 MB on B. The node phase now hits the serial merge limit.

| OSC phase | A | B |
|---|---:|---:|
| Node | 66.0 s at 1.0 cores | 50.6 s at 1.4 cores |
| Way | 44.3 s | 23.0 s |
| Relation | 1.8 s | 1.0 s |

`brokkr check` passed. The Denmark verifier's `diff` check passed
with both `--format text` and `--format osc`.

#### Unindexed OSC node merge at HEAD (bygg, 2026-11-29, `29ff24a1`)

```sh
brokkr bench --iterations 1 --hotpath diff-pair --dataset germany --from base --to 20260420 --variant raw --to-variant raw --format osc --stop DERIVECHANGES_PHASE_NODE
```

Cell `88b2be10` stopped without publishing output. The node span took
49.930 s at 1.4 busy cores. It sampled 5,151,744 KiB in disk reads and
42,212 KiB peak anonymous memory. The profile recorded 107,732 blob
decompressions taking 12.45 worker-seconds and 2.92 worker-seconds of
block validation. The 49.930 s node span is consistent with the earlier
50.6 s pass. The shared worker counters reported dispatches, so the
profile's decompression counts identify the actual calls.

An offline frame census hash-filtered complete `OSMData` `Blob` bodies
of those exact files by length and BLAKE2b-128, with an exact byte compare
for any hit. It read 62,461 old bodies (4,705,523,683 bytes) and 62,880
new bodies (4,742,233,509 bytes) in 13.386 s. There were zero exact
matches anywhere across the two files. The census says nothing about
equal decoded elements or payloads. Close compressed-body elision on
this independent snapshot pair. The existing indexed applied-diff
shortcut has a different workload.

This probe motivated the bounded node-range trial. It uses validated
keys to keep every occurrence of an ID in one unit and leaves the
serializer's verdict and refusal position in merge order.
[Range comparison trial](#validated-node-ranges-for-unindexed-diff-and-derive-bygg-2026-11-29-against-ec7b6018).

### Borrowed comparison views for indexed diff and derive (bygg, `b4e65632`)

Indexed diff and derive compare views borrowed from validated block bytes.
Equality uses packed-field proofs and checks string-table equivalence once
per block pair, with a content-token fallback. Each side keeps its cursor
across block pairs and builds full elements only when the sink needs them.

Planet `diff-pair --from base --to 20260411` on bygg, with
`--iterations 1` interleaved and one fstrim at the head of the planet suite.
The rows are in run order.

| Format | Arm on bygg | Wall | Run |
|---|---|---:|---|
| text | A, HEAD `b4e65632` | 1m47s | `ef621ca5` |
| text | B, working tree on `b4e65632` | 1m31s | `b3838e8d` |
| text | A, HEAD `b4e65632` | 1m48s | `6fd05d60` |
| text | B, working tree on `b4e65632` | 1m31s | `54a22ab1` |
| `--format osc` | A, HEAD `b4e65632` | 2m05s | `5794661b` |
| `--format osc` | B, working tree on `b4e65632` | 2m00s | `9d4a0b76` |

On bygg, B cut text wall time by about 15 % and OSC wall time by about
4 % in its single pair, both versus A at `b4e65632`. At that revision the
first full-element read for changed OSC output copied and revalidated the
payload, then walked the prefix to restore dense metadata deltas. The
unindexed `StreamingBlocks` path decoded and merged sequentially at the time.
[Shared full-element reads](#full-element-reads-for-indexed-osc-bygg-2026-11-28-against-40b18036).

On bygg, the working tree on `b4e65632` passed `verify diff` on Denmark
and on Germany with `--osc-seq 4705`.

### Indexed OSC creates written straight into the output (bygg, 2026-11-26, against `eecbc773`)

Every member a derive unit handed over used to be appended to one of three
action fragments in scratch, a unit's spill copied into the fragment on
top, and the fragments copied into the output at the end, so the output's
whole volume crossed scratch once (twice for spilled bytes) and the copy
ran after the scan at under one core. Now the output's writing session
opens before the body scan: creates are written into it as the units
deliver them (a create spill copied straight in), and only modifies and
deletes are deferred, a modify or delete spill kept as its own file and
copied once at assembly. Output bytes are unchanged (the same framing
events in the same order; 33,536,630,828 B in every cell). Planet base
against `20260411`, plain `.osc` (the bench's output), `--iterations 1`,
interleaved after one `brokkr fstrim`; variant cells on the uncommitted tree.

| Pair | Baseline | Variant |
|---|---|---|
| 1 (baseline first) | `3fea5533` 2m15s | `7e3e07c1` 2m06s |
| 2 (baseline first) | `187167d9` 135.5 s | `1b92a984` 126.7 s |

About -6.5 %, sign-consistent. The phase split (`brokkr sidecar --compare
187167d9 1b92a984`) puts all of it in the segment after
`DERIVECHANGES_WRITE_START`, 15.5 s to 6.4 s, which now copies only the
deferred modify and delete sections; the scan is unchanged (node 78.3 s
against 79.4 s) though it now also writes the creates. Device writes for
the run fell from 79.3 GB to 59.9 GB. Before the change,
`DERIVECHANGES_WRITE` included writing the creates.

### Indexed gzip assembly (bygg, 2026-11-28, `1b3dfe61` against `eecbc773`)

Germany indexed `base` against indexed `20260420`, one cell per revision:

```sh
brokkr bench --iterations 1 --commit '1b3dfe61^' diff-pair --dataset germany --from base --to 20260420 --variant indexed --to-variant indexed --format osc --output-name diff.osc.gz
brokkr bench --iterations 1 --commit 1b3dfe61 diff-pair --dataset germany --from base --to 20260420 --variant indexed --to-variant indexed --format osc --output-name diff.osc.gz
```

| Revision | Run | Wall | `DERIVECHANGES_SCAN` | `DERIVECHANGES_WRITE` | Device writes during iteration |
|---|---|---:|---:|---:|---:|
| `eecbc773` | `23627597` | 6.401 s | 6.224 s | 157 ms | 356.3 MB |
| `1b3dfe61` | `f6f7a73f` | 6.428 s | 6.293 s | 128 ms | 269.7 MB |

`brokkr sidecar --durations` measures the old three-section assembly and the
new deferred modify/delete assembly, which also closes the create section.
Creates reach the output during the new scan. The node span alone took
3.83 to 3.86 s. The two longest scan segments used 27 to 31 cores in both
runs. Workers deflate members during the scan. The old assembly alone
accounted for 2.5% of total wall, and the new one for 2.0%. The change was
wall-neutral on Germany, with both cells reporting 7,952,543 changes and
371,009,566 output bytes. `brokkr results` reports 86.6 MB fewer device
writes within the iteration and peak host Dirty falling from 709.0 to
490.4 MB. The device count covers the sampled iteration, with buffered
writeback able to continue after it. Germany resolved the assembly span
and its small share of wall, so the measurement gap is closed there.

### Persistent merge cursors (bygg, 2026-11-25, against `31c482e2`)

The block-pair merge used to rebuild each side's element iterator every
round and pass over its consumed prefix with `skip`, which rebuilds every
skipped element (dense deltas and metadata included); a block outliving
several of the peer's blocks was walked once per round. Each side now keeps
a cursor across rounds, and a residual emitted single-sided hands that cursor
to the sink. Planet base against `20260411`, `--iterations 1`, no `fstrim`;
variant cells on the uncommitted tree.

| Cell | Baseline | Variant |
|---|---|---|
| text `-c` | `ea4082f6` 1m49s | `810cced3` 1m50s |
| osc, pair 1 (variant first) | `3d544246` 2m43s | `3fa788de` 2m29s |
| osc, pair 2 (baseline first) | `88e76d15` 2m29s | `a07b3520` 2m31s |

Text and the second OSC pair are within 2-3 %; the first OSC baseline cell
is the slow outlier these cells show between runs. Node phase stays at about
30 cores either way: on these two snapshots, blocks of similar size, the
replay was not a measurable share. On a mismatched layout, denmark base
against its `1k` snapshot (`--iterations 3`), baseline `47e899f1` 1.2 s,
variant `2d7748ee` 1.0 s. No cost on normal input; the win is on inputs
whose block boundaries differ in size.

### Unindexed `.osc.gz` assembly (bygg, 2026-11-04, at `80e0b8f0`)

The one path that still assembles through `ParallelGzipWriter`: an
`.osc.gz` from inputs without indexdata, so the comparison is the
sequential element stream and the gzip pool runs on every host thread
(32 here) after it. `diff-snapshots --dataset germany --from base --to
20260420 --variant raw --format osc --bench 1`, `217680f2`, 104.3 s:

| Span | Duration | Peak anon | Avg cores |
|---|---:|---:|---:|
| node, way, relation scan | 103.8 s | 14 MB | 1.0 |
| assembly (`DERIVECHANGES_WRITE`) | 0.36 s | 71 MB | 12.5 |

About 1.8 GB of fragment XML in, 362 MB written. The pool never waited
for a sequence permit (`writer_parallel_gzip_reorder_blocked` 0,
reorder high water 9 slots), and its 12.5 cores of 32 put the limit on
the fragment copy feeding it, so this run used little of the writer's
envelope (about 292 MiB of payload capacity at 32 workers; the bound
and what it assumes are at `ParallelGzipWriter::new`). That envelope
is reached only under backpressure (slow output, a straggling early
chunk, a pool slower than its producer) and grows with host threads.
The assembly is nonetheless this command's peak: the scan's readers
and decode pool are dropped before it, so it does not stack on the
scan's working set. 0.36 s is three 100 ms samples, so 71 MB is a
sampled peak, not the instantaneous one.

### Unindexed text diff across its three reshapes (bygg, 2026-11-09)

Script bench `diff-unindexed` (`benches/diff/diff-unindexed.lua`):
`diff -c` of germany `pbf.raw` (base, seq 4704) against germany
snapshot `20260420` `pbf.raw`, both without indexdata, so every arm
takes the sequential element stream. Inputs evicted and fincore-checked
at zero before each run (the 9.4 GB pair does not stay cached under the
bench's memory limit, so warm cannot be held). One iteration per
invocation, both arms `--commit` worktree builds, A B B A per pair;
walls are the diff child's own. Every arm of a pair wrote the same
output bytes and the same summary: type all 150641304 bytes, 7952543
differences, 495644074 common; `--type way` 31301484 bytes, 1601349
differences.

| Pair | Type | Before (s) | After (s) | Change |
|---|---|---|---|---:|
| `8881415e^` vs `8881415e` | all | 152.9, 151.5 | 156.5, 161.9 | +5 % |
| `8881415e^` vs `8881415e` | way | 153.6, 162.0 | 102.6, 103.5 | -34 % |
| `94743e65^` vs `94743e65` | all | 151.3, 151.7 | 97.4, 100.0 | -35 % |
| `126cbce2^` vs `126cbce2` | all | 98.5, 100.3 | 96.6, 96.6 | -3 % |

Uuids in run order: `fb596e36` `96fe93aa` `0eb42526` `6a9853f6`;
`214b4ee4` `f050f528` `ea2a5a3a` `2ae91082`; `5f2e009e` `e9d40917`
`72230dd3` `d8eecbd8`; `e15b137d` `4d441144` `992273d3` `af661a0e`.

- `8881415e` (per-element order check, blocks classified by their
  elements, excluded kinds dropped instead of converted and merged):
  slightly slower on the full diff, as expected; under `--type way` it
  saves a third, the node and relation drains no longer converting
  elements. The saving lies outside the `DIFF_PHASE_WAY` span, so judge
  `--type` arms on the whole wall.
- `94743e65` (borrowed elements instead of owned conversion): a third
  off the full diff, and peak anon 102 MB -> 21 MB (`5f2e009e` vs
  `e9d40917`); the two sides' block peaks coinciding costs nothing
  visible.
- `126cbce2` (one `DecompressPool` per merge): within the noise floor,
  peak anon 21 MB -> 24 MB (sampled); `5bfa37ab` later changed the
  pool's retention, so this is the change as landed, not as it is now.

Since bench version 3, `diff-unindexed` probes each input's first data
blob with `inspect --indexed` outside the measured diff and refuses an
input whose front carries indexdata, so a stored cell has taken the
sequential path. That path reads both inputs whole through armed readers,
which refuse a partially indexed file in either order
(`reference/indexdata-trust.md`), so a completed diff behind two refused
probes also shows that no later blob is indexed; no inspect count is
needed. This holds for revisions that carry the partial-index refusal
(ruled 2026-10-26); an older `--commit` gets the front check only. The cells above predate the probe; their inputs were `pbf.raw` throughout.

## History

### Full-element reads for indexed OSC (bygg, 2026-11-28, against `40b18036`)

Run `17e01769` at HEAD `40b18036` and diagnostic run `703df00d` on its
working tree profiled the same indexed Germany pair.

```sh
brokkr bench --iterations 1 --hotpath diff-pair --dataset germany --from base --to 20260420 --variant indexed --to-variant indexed --format osc
```

The baseline took 6.211 s. Its scan took 5.636 s and final assembly took
553 ms. Node and way spans were 3.019 s and 2.799 s respectively and
overlapped. The largest scan segments used 28.5 to 31.6 cores.
Across 125,621 initial decodes, inflation took 31.50 summed worker-seconds.
The profile attributed 10.14 worker-seconds to the 61,894 extra block
validations called by the full reader. Both runs emitted 7,952,543 changes
in 1,949,482,408 bytes. The 7,379,824 full reads served creates and modifies.

The probe timed the payload clone, full revalidation and reader table append
together. It also counted rows skipped by the forward full cursor.
Its skip timer covers `nth` calls with a nonzero skip, including the single
row each call returns. Each timer sums elapsed time across workers.

| Kind | Decoded blocks, both sides | Rebuilds | Bytes cloned | Rebuild time | Rows skipped | Clipped prefix rows | Time in `nth` with skips |
|---|---:|---:|---:|---:|---:|---:|---:|
| Node | 107,831 | 52,980 | 5,782,446,471 | 2.246 s | 344,155,153 | 205,615 | 10.288 s |
| Way | 17,562 | 8,800 | 4,462,229,964 | 7.870 s | 66,735,224 | 213,346 | 2.254 s |
| Relation | 228 | 114 | 204,149,595 | 0.171 s | 852,775 | 13,293 | 0.042 s |

Only 0.06 % of the skipped node rows came before a clipped window.
About 73.7 million node rows preceded the first full request in a block,
including that clipped prefix. The other 270.4 million were gaps between
requests. The forward cursor still has to restore coordinates and metadata
across those rows before serializing a changed node.

Read the profiles with `brokkr results 17e01769` and `brokkr results
703df00d`. The phase readings are from `brokkr sidecar 17e01769 --human`
and `brokkr sidecar 17e01769 --durations --human`. For the probe see
`brokkr sidecar 703df00d --durations --human` and
`brokkr sidecar 703df00d --counters --grep probe_full`.

Keep the shared new-side payload. The trial appends reader tables from the
accepted layout when indexed OSC decodes a new-side blob with rows in its
window. The comparison and full readers borrow that payload. It keeps the
forward cursor and the writer's checks. A fixture exercises a clipped dense
window and the source location of a false blob claim. `brokkr check` and
`brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant
indexed --format osc` passed. The verifier compares indexed and unindexed
OSC bytes and checks element-content roundtrips. The fixture checks emitted
dense metadata values at the cursor.

Two interleaved pairs on the same Germany input used A at `--commit HEAD`
(`40b18036`) and B on the working tree on `40b18036`.

```sh
brokkr bench --iterations 1 --commit HEAD diff-pair --dataset germany --from base --to 20260420 --variant indexed --to-variant indexed --format osc
brokkr bench --iterations 1 diff-pair --dataset germany --from base --to 20260420 --variant indexed --to-variant indexed --format osc
```

| Arm | Run | Wall | Scan | Node span | Way span | Assembly |
|---|---|---:|---:|---:|---:|---:|
| A | `e2d4b9cd` | 6.505 s | 5.915 s | 3.425 s | 2.759 s | 582 ms |
| B | `457ef7f8` | 6.219 s | 5.624 s | 3.342 s | 2.603 s | 586 ms |
| A | `db8adf9e` | 6.553 s | 5.954 s | 3.408 s | 2.876 s | 584 ms |
| B | `10c85c10` | 6.150 s | 5.565 s | 3.300 s | 2.554 s | 578 ms |

Wall fell 4.4 % and 6.2 %. A and B read about 8.2 to 8.3 GiB from disk
per scan and emitted the same change counts and output byte size. Peak
anonymous memory fell from about 1.60 to 1.55 GiB. The node and way
spans overlap. The longest segment after node completion ran at about
31 cores in all four cells and took 10-12 % less time on B. The timing
decision uses `brokkr results`, paired spans from `brokkr sidecar
--durations --human`, and phase comparisons from `brokkr sidecar
--compare A B --human`.

### Consumer-scoped validation for indexed diff and derive-changes (bygg, 2026-11-27, against `63e4e397`)

The prototype applied consumer-scoped validation to indexed diff and
derive-changes. It used selective projection for the merge cursor, validated
metadata only where it supplied a verdict or output value, located deferred
validation errors at their source blob, and replayed dense deltas for changed
output. A hotpath profile on the baseline (`09571d96`, planet text diff from
`base` to `20260411`, 1m32s) attributed 1161 core-s to
`element_merge_pair` and 968 core-s to `BlockPairSide::decode`, including
590 core-s in `decompress_blob_raw` and 352 core-s in `validate_block`.

Planet text, with interleaved cells (`--commit HEAD` on A):

```sh
brokkr bench --iterations 1 diff-pair --dataset planet --from base --to 20260411
```

| Pair | Arm | Build | Wall | Run |
|---|---|---|---:|---|
| 1 | A | HEAD `63e4e397` | 1m32s | `6d9cc7e5` |
| 1 | B | working tree on `63e4e397` | 1m30s | `1f375c18` |
| 2 | A | HEAD `63e4e397` | 1m32s | `4bd4c6e4` |
| 2 | B | working tree on `63e4e397` | 1m30s | `b6b2f3c8` |

The prototype was shelved under the earlier wall-time threshold. Before
shelving, it passed tier 1, `pbfhogg-verify all` on Denmark (25 of 25), and
diff on Germany. The [re-judgement on the current merge](#consumer-scoped-validation-for-indexed-text)
tested the indexed text path with matched cache state and a fresh profile.

### Planet, shard-based block-pair merge (2026-04, retired engine)

`from=base` is the 2026-02-23 planet (87 GB); `to=20260411` is the
April-11 snapshot (93 GB) registered under the planet dataset's snapshot
key. The engine measured here, an ID-range shard plan behind a header
walk, was replaced by streaming work units in `587bfc12` (see "Planet,
streaming work units" below).

Shard-based block-pair merge (`-j/--jobs N`, commit `06628d8`
2026-04-20, `--bench 1`; sharding was opt-in via explicit `-j N` at
measurement time, and became the default with `-j` defaulting to `0`
in 0.5.0 - see CHANGELOG.md). Both text and `--format osc` paths
parallelised over the same ID-range shard plan.

| UUID | Args | Wall | Peak anon RSS | vs sequential |
|---|---|---:|---:|---:|
| `22a5eb55` | `-j 16` (text, temp-file shape) | **227.5 s (3m48s)** | 586 MB | **9.5×** |
| `cdcaa4f1` | `-j 16 --format osc` (commit `16e3694`, 2026-04-26) | **293.8 s (4m54s)** | n/a | **7.6×** |

The "vs sequential" ratios divide the wall by the old single-threaded
streaming engine's planet wall: 2134 s for text (recorded at commit
`a9d430f2`) and 2225.6 s for `--format osc` (the same engine's recorded
planet run; its commit is not named in the tree). Dividing these by the
walls above gives 9.4 and 7.6, so the text ratio's printed 9.5 is
approximate.

Both paths streamed shard output to per-shard scratch temp files
(`BufWriter<File>`) and concatenated in shard order; peak anon was just
in-flight decoded blocks. OSC's lower speedup was the serial
`assemble_osc` gzip + concat of ~45 GB of XML fragments (32.8 s,
~10 % of wall).

Phase split (planet, both paths): NODE ~73 %, WAY ~26 %, REL rounding
error. Walker phase ~15 s (pread-only via `HeaderWalker` with
`posix_fadvise(RANDOM)`; disk read 45 GB → 2.6 GB). Shard balance on
germany within 1.03× max/min. Avg cores on planet text `-j 16`: NODE
14.7, WAY 12.9, REL 14.5 out of 16 (86-92 %).

### Common lines cut by elements (bygg, 2026-11-09, against `71976fd7`)

`pbfhogg diff OLD NEW` without `-c` on Denmark indexed against its own
`cat --dedupe` output: equal elements in different framing, so no blob
pair is byte-equal and every one of 59,152,282 elements prints a common
line. The diff child of `dedupe-self --cache warm --check yes` cells, one
run each, input warm, 16 workers:

| Cell | Build | diff child | send wait | head wait |
|---|---|---|---|---|
| `89f2ce1e` | `79d2e923`, sharded engine, text through scratch (`--commit`) | 1.29 s | - | - |
| `f6d7708e` | `4e0eaa50`, work units (`--commit`) | 8.22 s | 128.8 s | 7.86 s |
| `2e89d66e` | `71976fd7` plus every frame counted (main tree, dirty) | 0.65 s | 0 | 0.43 s |

"send wait" is `ordered_pool_result_send_wait_ns`, "head wait"
`ordered_pool_result_recv_wait_ns`. At `4e0eaa50` a 32 MiB unit made about
30 MB of common lines against a channel of four 1 MiB chunks, so every
unit behind the head parked and the run formatted on one core. The
single-sided element cut (`DIFF_UNIT_LONE_ELEMENTS`) never fired, since
every frame overlaps the other input. Counting every taken frame's
claimed elements when common lines print cuts units of about 131k
elements, whose text fits the channel. The diff source is identical
between `4e0eaa50` and `71976fd7`; the variant arm is a main-tree build
against worktree builds (brokkr#105 measured worktree builds up to 18 %
slower in one CPU-bound phase), which does not touch a 12x difference.
No standard planet cell exercises the change: brokkr's `diff` and
`diff-snapshots` text cells pass `--suppress-common`, and `--format osc`
plans as before, so their units are unchanged.

The planet `diff-snapshots` A/B of `2c12a955^` against `2c12a955` was not
run: both arms are the sharded engine `587bfc12` replaced, and no code
decision rides on it. The stored `brokkr diff` pair at those two commits
(the section "Diff of a base against its apply-changes output") is a different workload
and is not a substitute for it.

### Text units hold pieces past a full channel (bygg, 2026-11-09, against `5432aac7`)

The text diff's sink now hands output over in exact `DIFF_OUTPUT_CHUNK_BYTES`
pieces and, once a unit's channel is full, holds further pieces in memory
against `DIFF_TEXT_OVERFLOW_BYTES` instead of blocking. `diff-text` script
bench (`benches/diff/diff-text.lua`), inputs warm, one iteration per cell,
diff child's wall; base arm a `--commit HEAD` worktree, variant the dirty main
tree:

| Input | Cell | Build | diff child | send wait | overflow chunks |
|---|---|---|---|---|---|
| denmark base vs `320k` repack, no `-c` | `66c7ae25` | `5432aac7` | 2.82 s | 0 | - |
| | `edea221b` | variant | 2.81 s | 0 | 0 |
| germany base vs `20260420`, `-c -v` | `dde2ffe5` | `5432aac7` | 5.51 s | 63 ms | - |
| | `bd12c886` | variant | 5.54 s | 3.6 ms | 0 |

No cost, and no gain: neither real input outruns a unit's channel, so the
allowance is never used. The denmark pair was meant as an oversized-frame
input and is not one: a 320k-element frame on one side is carried and
clipped at the other side's cuts, so units stay at the element cut's size
(493 node units); that run is limited by the planner and head (job lock wait
17 s, head recv wait 2.4 s summed), not by send waits. Two months of
germany changes under `-v` (3.46M modified, 440 MB of text) waited 63 ms
in sends at the base; the variant's exact pieces cut that to 3.6 ms. The
shape the mechanism exists for (many modified elements with long details, or
both inputs framed past any cut) is in no dataset, so its gain is unmeasured.

### Verbose sequence work budget (bygg, 2026-11-12, at `3b0e93f8`)

`diff-verbose-budget` script bench (`benches/diff/diff-verbose-budget.lua`):
`--ways` modified ways of each of two 30,000-ref shapes, disjoint (out of
budget, one replacement line) and every 60th ref changed (1000 edits,
itemized), built untimed; result is the `diff -v -c -j 1` child's wall,
best of the iterations. Recorded on a tree whose only change was the bench
itself, so the binary is `3b0e93f8`'s.

| `--ways` | Searches | Cell | diff child |
|---|---|---|---|
| 1 | 2 | `0a8e3a23` | 6 ms |
| 8 | 16 | `6386804f` | 27 ms |
| 12 | 24 | `4abb2fde` | 37 ms |

The slope is about 1.4 ms a modified way, sequence search plus decoding the
refs and formatting, against the 1.18 ms (disjoint) and 1.43 ms (scattered)
medians the removed in-process unit timing gave on 2026-11-10. The budget
keeps a worst-case way in low milliseconds; `VERBOSE_SEQUENCE_DIFF_MAX_WORK`
stays at `1 << 20`.

### Equality relation chosen by the sink (bygg, 2026-11-15, against `a157ad55`)

Adding `diff --locations` moved the same-ID equality decision from a direct
`content_equal` call to the merge sink's relation (`MergeSink::relation`,
then `Relation::equal`), so the flag-off path gained one relation read and
match per equal pair. Matched planet A/B, `diff-pair --from base --to
20260411`, default text form (`-c`), `--iterations 1`, alternated baseline
first; baseline cells are `--commit HEAD` builds of `a157ad55`, variant
cells the uncommitted working tree (stored as dirty).

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `71a4fafa` 1m45s | `704c1c26` 1m46s |
| 2 | `1b9c5fd2` 1m46s | `9542f237` 1m47s |

The phase split of pair 2 (`sidecar --compare`) puts the node phase at
+0 % and the way phase at +1 %, cores and disk read alike: within noise, so
the default path is unchanged. The `--locations` path itself was not
measured.

### Repeated IDs held at the pair boundary (bygg, 2026-11-19, against `eb8cd7b8`)

The pair merge holds a boundary ID whose peer block ran out (one compare
and peek on a one-sided head in a decoded pair), never skips a mixed-sign
byte-identical pair, and derive passes every element it compares or
writes through a per-ID repeat guard. Matched planet A/B, `diff-pair
--from base --to 20260411`, `--iterations 1`, after `fstrim`; baseline
cells are `--commit HEAD` builds of `eb8cd7b8`, variant cells the
uncommitted working tree (stored as dirty). The OSC pairs alternate which
arm runs first.

| Form | Pair | Baseline | Variant |
|---|---|---|---|
| `--format osc` | 1 | `5743ac80` 2m25s | `4b270a33` 2m14s |
| `--format osc` | 2 | `c618edea` 2m19s | `f868967f` 2m16s |
| text (`-c`) | 1 | `1282125f` 1m46s | `4e08aa24` 1m46s |

No cost on either form. The OSC variant is faster in both pairs, the first
pair by more than noise; nothing in the change removes work, so that is
read as drift, not a win.

### Exact claims on every decoded block (bygg, 2026-11-19, against `1279349a`)

Every block an indexed diff decodes has its indexdata held exact and its
elements in canonical order before it is clipped: the validator records
the IDs (dense IDs decoded from their column alone) and one tally per
block decides the claim. Matched planet A/B, `diff-pair --from base --to
20260411`, `--iterations 1`, after `fstrim`; baseline cells are `--commit
HEAD` builds of `1279349a`, variant cells the uncommitted working tree
(stored as dirty), baseline first in every pair.

| Form | Pair | Baseline | Variant |
|---|---|---|---|
| text (`-c`) | 1 | `26677819` 1m46s | `daeb63a7` 1m47s |
| text (`-c`) | 2 | `c6a4eae2` 1m47s | `31b6f1e6` 1m47s |
| `--format osc` | 1 | `cc21318e` 2m13s | `8ee3dcbf` 2m16s |
| `--format osc` | 2 | `2efb6a1f` 2m17s | `920e1437` 2m22s |

No cost on text. The OSC variant is slower in both pairs (medians 2m15s
against 2m19s, about 3 %), but `brokkr sidecar --compare` puts the
decoding phases within about 1 % in both pairs (node phase -0 % and +1 %)
and the difference in the single-threaded write and assembly segment after
`DERIVECHANGES_WRITE_START` (15.8 s against 17.7 s, 18.8 s against
21.5 s), which the change does not touch and whose bytes are the same.
Read as noise in that segment, not a cost of the check.

### OSC values held to the reader's domain (bygg, 2026-11-19, against `211442d5`)

Each created or modified element that `--format osc` writes now goes through
three checks: exact node coordinates with a geographic range check, exact
timestamp scaling, and a calendar range check. Matched planet A/B,
`diff-pair --from base --to 20260411 --format osc`, `--iterations 1`, after
`fstrim`. The baseline cells are `--commit HEAD` builds of `211442d5` and
the variant cells are the uncommitted working tree (stored as dirty). The
baseline ran first in every pair.

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `df869bb4` 2m13s | `a79d17a6` 2m12s |
| 2 | `8d9c1918` 2m17s | `7a57d7ce` 2m19s |

The signs disagree and every delta is under 2 %, so the change has no
cost. The checks run only on elements that are printed, a small fraction of
the elements compared.

### XML 1.0 character check on written strings (bygg, 2026-11-19, against `29fd352a`)

Every tag, role and user string `--format osc` writes is scanned once for
characters XML 1.0 cannot carry, replacing the tab/LF/CR scan the escape
already did. Same protocol as above: `diff-pair --from base --to 20260411
--format osc`, `--iterations 1`, after `fstrim`, baseline `--commit HEAD`
first in each pair.

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `ad1b0707` 2m13s | `9c57083d` 2m13s |
| 2 | `e54f2cd1` 2m13s | `76a27316` 2m25s |
| 3 | `48f31ab2` 2m25s | `04b2dc4a` 2m23s |

The host stepped from 2m13s to 2m25s mid-run: baseline 3 on clean HEAD
shows it too. In pair 2 about 6.4 s of the 11.8 s delta is in the
assembly span (`DERIVECHANGES_WRITE`, 16.3 s to 22.7 s at under one core,
write wait doubled), which copies already-formatted bytes and never reaches
the check; the rest is in the scan, matching the host step baseline 3 shows. The signs disagree across
pairs, so the change has no cost.

Re-measured when ported to the line after `c7417dc6` (plantasjen,
2026-11-20, same workload, `--commit HEAD` baseline first in each pair):
baseline 4m51s, 4m41s (`2cfba709`, `a0bacafd`), variant 4m38s, 4m36s
(`f7a2f2d5`, `7903553f`). No cost. These cells ran the single exact scan;
the landed fast-path pre-scan (see merge-changes.md) only removes work.

### Visibility in derive's equality (bygg, 2026-11-23, against `7a32357d`)

`--format osc` judges a same-ID pair by content plus visibility: a pair
whose content compares equal also reads each side's `visible` (a way or
relation `Info` parse, a dense slot field). Same workload as above,
`--iterations 1`, no `fstrim` before the suite; pair 1 baseline first, pair
2 variant first. Variant cells ran on the uncommitted tree.

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `86d3ed50` 2m18s | `eda153d7` 2m21s |
| 2 | `46c48299` 2m25s | `85fddb34` 2m21s |

Signs disagree across pairs and every delta is within 2-3 %, so the change
has no cost.

### Diff of a base against its apply-changes output (bygg, 2026-10-31)

`brokkr diff`: the base against the base with one daily OSC applied, run
as `pbfhogg diff OLD NEW --suppress-common --output FILE` (so the
byte-equal skip may fire), `--keep-cache`, `--bench 1` cells interleaved,
no `fstrim` (not allowlisted). All rows exit 1 (the inputs differ).

#### Planet, default `-j` (one shard per core), OSC 4913

| UUID | Commit | Wall | DIFF_SCAN (header walk) | Node phase peak anon |
|---|---|---:|---:|---:|
| `789b28b4` | `79d2e923` | 401.8 s | 82.8 s | 937 MB |
| `07380793` | `2c12a955` | 397.2 s | 87.5 s | 692 MB |
| `7f085114` | `79d2e923` | 412.1 s | 91.0 s | 933 MB |
| `a43d9f58` | `2c12a955` | 403.6 s | 92.7 s | 690 MB |
| `e95703aa` | `f3e1c9b9` | 395.4 s | 95.1 s | 653 MB |

`2c12a955` gave the sharded default path the byte-equal skip it lacked.
On this workload it is worth -1.1 % and -2.1 % in the two pairs (medians
407.0 s against 400.4 s, below noise) and about a quarter of the peak
anon: the skip fires on 7,145 blob pairs (2.1 G elements), while 43,669
overlapping pairs (9.9 G elements) still decode, because one day of
edits touches most of planet's large blobs. The Japan figure that
motivated the skip (`diff -c` 50.0 s to 6.8 s, plantasjen, April) came
from the sequential engine on a Geofabrik-density file and does not carry
to planet. `diff -q` runs the same engine with the same skip and was not
measured separately (brokkr's `diff` never passes `-q`).

The serial header walk was a quarter of the wall: about 1.28 M `pread`s
and 10 GB read at 0.0 cores. Walking the two files on two threads was
tried (uncommitted, `f3e1c9b9` plus the change) and measured 98.8 s, no
gain, so it was not kept. The "new" input brokkr builds with
apply-changes is 174 GB, not 92 GB: the two inputs total 266 GB, so the
merge phases' 258 GB read was no over-read.

#### Planet, streaming work units (bygg, 2026-10-31)

`4dbc2d47` (the engine landed in `587bfc12`) reads both inputs once as
sequential streams cut into work units on the ordered pool; no header
walk, and the text goes to the output in order. Matched `--bench 1`
cells, same OSC 4913 setup:

| UUID | Commit | Wall | Peak anon |
|---|---|---:|---:|
| `05d47098` | `4dbc2d47` | 284.1 s | 1.81 GB |
| `ec05b5d5` | `9afb9449` (header walk, shards) | 384.1 s | |
| `b7e58fb6` | `4dbc2d47` | 284.6 s | |

-26 %. The node phase runs at 29.6 cores with 248 GB read from the
266 GB of input, each byte once. Peak anon rose from about 0.65 GB: it
is the unit window, `workers + DIFF_UNIT_WINDOW_SLACK` units of
`DIFF_UNIT_TARGET_BYTES` frames plus the planner queue and decoded
blocks. An uncommitted 16 MiB target measured 295.4 s at 1.18 GB peak
anon, about 4 % wall for a third of the memory; 32 MiB was kept.

`diff-snapshots` (base against `20260411`, two independently cut
planets) shares the engine:

| UUID | Commit | Format | Wall |
|---|---|---|---:|
| `aaf851c9` | `4dbc2d47` | text | 116.5 s |
| `ca13a5b8` | `9afb9449` | text | 129.9 s |
| `9dc54efe` | `4dbc2d47` | osc | 210.5 s |
| `11143d70` | `9afb9449` | osc | 215.7 s |

Text -10 %; osc within noise.

#### Derive units deflate and spill their own output (bygg, 2026-10-31)

`diff-snapshots --from base --to 20260411 --format osc -j 16`, matched
interleaved `--bench 1` cells, base `179f1b7e` (stored) against the
same tree plus worker-side gzip members and per-unit spill (unstored,
`--force`, landed in the commit following `179f1b7e`):

| Cell | Commit | Wall | Peak anon |
|---|---|---:|---:|
| `3660071f` | `179f1b7e` | 240.7 s | 5.00 GB |
| (unstored) | variant | 156.3 s | 1.25 GB |
| `955da7f4` | `179f1b7e` | 241.3 s | |
| (unstored) | variant | 156.6 s | |

-35 %, sign-consistent across both pairs. The base's phase split
(`c55bebc9`, same commit) had the merge at 15.6 cores for 101 s, then
37 s, 14 s and 15 s of node, way and relation tails at 1.1-1.4 user
cores and 0.1 kernel: not the calling thread's scratch writes but
head-of-line formatting. A unit the consumer was not reading could run
only `DIFF_OUTPUT_CHUNK_DEPTH` chunks ahead, and the 440 new-only node
blobs (109 M elements, about 34 MB of XML each) made each tail unit's
output hundreds of MB, so only the head unit's worker progressed. The
same blobs made each chunk a whole blob's XML, which was the 5.0 GB
spike as the tail began. In the variant those tails run at 12.2, 7.4
and 13.0 cores in 5.9 s, 4.1 s and 1.4 s, and the assembly is a 1.6 s
copy of compressed fragments instead of 8.2 s deflating 29 GB. The text
form, which shares the engine but neither change, is neutral: `c12221f5`
(`179f1b7e`) 146.3 s against 146.4 s unstored.

#### Single-sided stretches cut by claimed elements (bygg, 2026-10-31)

`diff-snapshots --from base --to 20260411 -j 16`, matched interleaved
`--bench 1` cells in A B B A order, base `c7eed182` (stored, built by
`--commit`) against the same tree plus a unit cut once its single-sided
blobs claim `DIFF_UNIT_LONE_ELEMENTS` elements (unstored, `--force`,
landed in the commit following `c7eed182`):

| Form | Cell | Arm | Wall | Peak anon | Node tail | Way tail |
|---|---|---|---:|---:|---:|---:|
| text | `258cbdc4` | base | 145.6 s | 1.57 GB | 4.55 s | 2.13 s |
| text | (unstored) | variant | 141.8 s | 1.30 GB | 0.25 s | 0.25 s |
| text | (unstored) | variant | 142.3 s | 1.30 GB | | |
| text | `ed12c024` | base | 146.5 s | | | |
| osc | `6d806707` | base | 156.8 s | | | |
| osc | (unstored) | variant | 156.0 s | | | |
| osc | (unstored) | variant | 156.2 s | 1.26 GB | | |
| osc | `4b6f07ee` | base | 157.0 s | 1.25 GB | | |

Tails are the `--durations` overlap of a kind's END past the next
kind's START. The text base's anon sat at a 1.1 GB plateau (unit frames
and decoded blocks) through the node merge, then jumped by 0.43 GB at
the moment the tail began and drained linearly over 4.5 s at about
3 user cores: each 32 MiB tail unit held about 18 new-only planet blobs
(318k nodes each) of text, about 80 MB, against a channel of four
blob-sized chunks, so every unit behind the head parked full and the
head formatted alone. One-blob tail units fit their channel whole, so
the window formats them in parallel. Text -2.8 % wall and -0.27 GB
peak, sign-consistent across both pairs; osc, whose spill already
removed the shape, is neutral.

#### Europe, `-j 1`, OSC 4715

| UUID | Commit | Wall | DIFF_SCAN | Peak anon |
|---|---|---:|---:|---:|
| `cae9f615` | `79d2e923` (streaming sequential engine) | 193.0 s | none | 14.6 MB |
| `ea3d4f41` | `2c12a955` (header walk, then one pread shard) | 270.4 s | 79.3 s | 106 MB |
| `9503a2ce` | `f3e1c9b9` | 255.3 s | 79.3 s | 96.9 MB |
| (unstored) | `f3e1c9b9` plus the `-j 1` stream, two cells | 177.1 s, 175.6 s | none | 18.0 MB |

`2c12a955` cost `-j 1` 40 %, all of it the up-front walk of both files:
the merge phases matched the streaming engine to within a second. One
shard now reads each input as one sequential stream, checking each
header as it arrives, which removes the walk and brings back
`--direct-io` and page-cache eviction at `-j 1`: -31 % against
`f3e1c9b9`. The unstored cells also carry `f3e1c9b9`'s cheaper block
construction, so they compare with `79d2e923` only approximately.

