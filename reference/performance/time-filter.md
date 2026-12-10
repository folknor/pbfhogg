# time-filter

## Snapshot path without the per-element projection (bygg, 2026-12-10, `a604b376` against `d6af1420`)

```sh
brokkr fstrim
brokkr bench --rounds 4 --commit a604b376 --commit d6af1420 time-snapshot --dataset planet
brokkr bench --rounds 4 --commit a604b376 --commit d6af1420 time-snapshot --dataset germany
```

`d6af1420` is the landing change's code (the landing commit adds only
this record and notes). The snapshot worker builds the block and judges
each element from it; it builds no `Records`. The packed dense path
reads its selection from the dense columns and gives a block up at the
first refusal or at survivor 8,001, where it used to walk the whole
record vector before testing the cap.

The holder of the peak the bisect below left open is the `Records`
vector itself: 40 bytes per element, and planet blocks of this input
hold about 229,000 elements (11,627,453,260 versions over 50,816 blobs,
every block above 8,192), so each of about 30 workers held 9 to 20 MB
(largest capacity seen 524,288 records). Exploratory single cells at
`a604b376` plus temporary probes (glibc `mallinfo2` every 256 blobs):

| Arm | Run | Peak anon | Wall |
|---|---|---:|---:|
| HEAD | `07769107` | 1,257 MiB | 116.0 s |
| `M_MMAP_THRESHOLD` pinned at 128 KiB, diagnostic only | `f650ecd4` | 870 MiB | 120.2 s |
| no `Records`, element walk, no packed path | `0478fff9` | 652 MiB | 112.7 s |
| `Records` built and kept, element walk | `388b2591` | 1,281 MiB | 116.3 s |
| `Records` vector reused per worker | `3fcdb205` | 1,243 MiB | 116.0 s |
| HEAD with result-window and capacity probes | `d787c3a7`, `f0e15ed0` | 1,232, 1,239 MiB | 115.6, 115.7 s |
| this change, dirty tree | `3245e2af` | 647 MiB | 114.9 s |

The probes put the extra memory in live heap (in-use plus mmapped about
450 MB without `Records`, 680 MB to 1.06 GB with it, in every phase),
not in arena retention, and not in results waiting for the merge (2 to
9 most of the run). Reuse cannot help: the vectors exceed
`MAX_RETAINED_SCRATCH_CAPACITY` and are dropped each block, and keeping
them would hold about 600 MB for the run.

Matched rounds, after one trim:

| Dataset | Invocation | `a604b376` median | `d6af1420` median | Paired |
|---|---|---:|---:|---|
| planet | `4a9fb852` | 118.2 s | 116.1 s | faster 4 of 4, median -2.2 s |
| germany | `bd511509` | 4,663 ms | 4,717 ms | slower 3 of 4, median +56 ms |

Planet peak anon, `a604b376` (`21a63590`, `af41628f`, `51c5c904`,
`404baea2`): 1,249, 1,213, 1,180, 1,255 MiB; `d6af1420` (`0483d35c`,
`a4fa2611`, `b510ba5f`, `ccd7d959`): 674, 657, 657, 657 MiB. Back at
the pre-`da1f1a55` level (698 MiB at `1361533e`, below). Germany, whose
8,000-element blocks take the packed path, is about 1 % slower, under
the line the benchmarking rules ignore for a change with other gains.

Output is byte-identical to `a604b376` on Denmark and on
`denmark-320k-with-indexdata` (320,000-element blocks, which exercise
the fallback past the cap). The history path keeps `Records`; its
memory on large blocks is unmeasured.

## Planet snapshot wall and peak, bisected (bygg, 2026-12-09)

```sh
brokkr bench --rounds 2 --commit 99b31fdb~1 --commit 99b31fdb time-snapshot --dataset planet
brokkr bench --iterations 1 --commit REV time-snapshot --dataset planet
brokkr bench --alloc --iterations 1 --commit REV time-snapshot --dataset germany
```

Prompted by the 2026-12-09 README campaign: 120 to 126 s and peak anon
688 MiB to 1.23 GiB against November. Two causes, in different commits.

**Wall: the streamed schedule had no read-ahead (since fixed).** `99b31fdb`
against its parent `5592cd50`, matched rounds (invocation `3bf3ad45`):
118.7 and 118.2 s against 124.8 and 125.7 s, slower 2 of 2. The parent
spends about 21 s in `fadvise_willneed_wait_ns` (`821712cd`); the
streamed arm has no WILLNEED counter (`f49519de`). The planet cells of
"Streaming snapshot schedule" below were not run at the time. The same
gap costs `check --ids` and `check --refs` (see check.md); the fix is
shared. Fixed by the streamed body adviser: 121.5 to 117 s matched
(check.md, "Streamed passes advise their bodies").

**Peak anon: per-block allocation churn from `da1f1a55`.** Single
cells, `--stat anon` max, wall about 117 to 121 s throughout:

| Commit | Run | Peak anon |
|---|---|---:|
| `53360af4` | `ce1643bb` | 707 MiB |
| `7e220758` | `374dadc5` | 697 MiB |
| `e5f80213` | `d20444f9` | 698 MiB |
| `4edb8193` | `fbb6c371` | 696 MiB |
| `1361533e` | `d6886f9a` | 698 MiB |
| `da1f1a55` | `1de1cb2e` | 1,274 MiB |
| `31d469b5` | `64733290` | 1,244 MiB |
| `37b8a8d1` | `d035b6ab` | 1,269 MiB |
| `41f3d624` | `fb3b79df` | 1,233 MiB |
| `7bc83bbd` | `a53dcc23` | 1,255 MiB |

The first high commit is `da1f1a55`, the projected selection (below,
measured then on the history path only). Allocation profile, Germany:
`1361533e` (`655dc9da`) allocates 4.3 GB in total, about 165 MB per
worker thread; `da1f1a55` (`e2bd5949`) 42.5 GB, 1.6 to 1.8 GB per
worker, freed on the same thread and outside every instrumented
function. 38 GB over 62,461 blocks is about 608 KB per block, matching
the per-block `Records` vector growing from empty by doubling to about
8,000 records of 40 bytes, Germany's block size; planet blocks are far
larger (see the section above). The anon curve is a flat plateau for the
whole run, not a queue. The command's end-of-run `mallinfo2` counters
show where it sits: arena 1,290 MB with 1,290 MB of it free at
`da1f1a55` (`1de1cb2e`) against 394 MB with 393 MB free at `1361533e`
(`d6886f9a`); in-use bytes (0.67 MB) and mmapped blocks (1.8 MB) are
the same in both. The extra resident memory is freed memory the
per-thread arenas keep. That the `Records` churn is what fills them is
the allocation profile's attribution; the commit also changed the
writer side, and no cell isolates `Records`. Resolved in the section
above: the projection's per-element vector was the holder.

Split on 2026-12-10, planet single cells. The prototype keeps the
`Records` vector in a thread-local spare across blocks; each arm is a
commit outside any branch:

| Tree | Run | Peak anon | End arena | Wall |
|---|---|---:|---:|---:|
| `da1f1a55`, `time_filter/` from `1361533e` (`59062f78`) | `19255965` | 683 MiB | 388 MB | 115.4 s |
| `da1f1a55` + prototype (`51bba630`) | `32045a7c` | 1,165 MiB | 558 MB | 115.2 s |
| `65e8ffa8` + prototype (dirty tree) | `f4822333` | 1,114 MiB | 477 MB | 117.2 s |

The whole rise is in time-filter's own code: the shared changes of
`da1f1a55` (writer groups, block builder) are level with the parent.
Reusing the record vector removes the churn (Germany `--alloc`
`df1e4f90`: 4.3 GB allocated, the parent's figure) and most of the
retained arena, but only about 140 MiB of the peak. That reading
assumed 8,000-record vectors; at planet block sizes the vector held per
worker is itself most of the rise (section above). It is not the record
vector sliding glibc's mmap threshold
on its first doublings: the same prototype with 65,536 records reserved
once per thread, so no mmapped chunk of it is ever freed, peaks at
1,104 MiB (`6ff49bb6`, 117.3 s). Nor is it the per-block
`group_lengths` vector (both vectors reused, `d4a270db`: 1,141 MiB,
`31c2f0fc`) or the encoder's iteration (the same, encoding from
`block.elements()` as the parent did, `be9974b6`: 1,146 MiB,
`1983b0ec`). The writer's counters of the low and high arms
(`19255965`, `1983b0ec`) match, reorder high water included, so the
extra memory is not output in flight. What remains different is the
`Records` projection riding on validation. Germany does not show the
gap (`91aef601` 240 MB, `9981b8b4` 221 MB peak anon), so it needs
planet cells.

## Streamed snapshot window (bygg, 2026-12-01, against `5fb8ac7f`)

```sh
brokkr bench --iterations 1 --commit HEAD time-snapshot --dataset planet
brokkr bench --iterations 1 time-snapshot --dataset planet
```

A is `5fb8ac7f`, whose snapshot pass issued `default_window` (240 tasks
at width 30) on the streamed pool. B issues `single_terminal_window`
(workers plus 32, 62). Planet, after the degrade suite in
`repack-degrade.md` ("Streamed node phase window") that followed one trim:

| Order | Arm | Run | Wall | Peak anon |
|---|---|---|---:|---:|
| 1 | B | `cf0df7f2` | 121.3 s | 1,225 MB |
| 2 | A | `6449ed66` | 122.5 s | 1,223 MB |
| 3 | A | `7bf353bb` | 120.2 s | 1,218 MB |
| 4 | B | `d84fee36` | 121.5 s | 1,215 MB |

Neutral on both. A snapshot task's result is its already-compressed
frames, so a full window of them is small beside the pass's working set.

## Winner positions reached without building skipped rows (bygg, 2026-12-01, against `b8f628a6`)

```sh
brokkr bench --iterations 1 --commit HEAD time-snapshot --dataset germany
brokkr bench --iterations 1 time-snapshot --dataset germany
```

The encoder that the semantic snapshot path and the history path share
used to reach each winner with `nth` on a chain of the group's
iterators, building every row before it. It now folds the dense rows
between winners column by column and passes plain records by their
framing. On the snapshot path every way and relation block took that
encoder until 2026-12-10, when the snapshot path returned to walking
the block's elements (top of this file):

| Pair | `b8f628a6` | Variant |
|---|---:|---:|
| 1 | `74a7abf6` 4,583 ms | `1a5bdbcf` 4,694 ms |
| 2 | `9353f753` 4,569 ms | `838a7421` 4,548 ms |

Neutral within the cells' spread. The history path, where every winner
reaches this encoder, was not measured: its bench is the planet
`history2` snapshot.

## Streaming snapshot schedule (bygg, 2026-11-29, against `5592cd50`)

```sh
brokkr bench --iterations 1 --commit HEAD time-snapshot --dataset germany --variant indexed
brokkr bench --iterations 1 time-snapshot --dataset germany --variant indexed
```

A is HEAD at `5592cd50` and B is the streaming working tree on that
commit. Before **each** cold cell, Python opened the exact indexed input
read-only, called `os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)` to
advise away that file's cached pages, then closed it. Before each warm cell,
`cat` read the same file sequentially into `/dev/null`. The fixed cutoff
was 2024-01-01.

| Order | Cache | Arm | Child wall | `SCHEDULE_SCAN_LOOP` | `TIMEFILTER_SNAPSHOT` | Run |
|---|---|---|---:|---:|---:|---|
| 1 | Cold | A | 6.339 s | 1.275 s | 5.791 s | `675650d1` |
| 2 | Cold | B | 5.199 s | 4.449 s | 4.642 s | `09a9ed84` |
| 3 | Cold | A | 6.323 s | 1.244 s | 5.750 s | `ddc252d6` |
| 4 | Cold | B | 5.226 s | 4.492 s | 4.674 s | `e1527abf` |
| 5 | Warm | A | 5.402 s | 33 ms | 4.535 s | `738d2657` |
| 6 | Warm | B | 5.093 s | 4.295 s | 4.484 s | `325e979d` |

Streaming reduced cold wall by 18.0% and 17.3% in the two pairs. In B the
scan span includes waiting for descriptor queue space. About 29 cores were
busy during that span and the writer accepted about 3.4 GB before discovery
ended. A's serial scan used about 0.2 cores and wrote zero bytes. All cold
cells opened 77 prefetch episodes and sampled about 4 GiB of input reads
across the snapshot span. Both warm cells recorded zero header cache
misses and zero device reads in the snapshot span. The warm wall was 5.7%
shorter, with 275 ms of the difference after `TIMEFILTER_SNAPSHOT_END` and
only 51 ms in the snapshot span itself. The warm pair establishes that the
streaming path kept up with the resident input.

Each cell scheduled 62,461 blobs, scanned 499,677,776 versions and
wrote 416,112,308 elements in 56,499 frames. The complete output size was
3,611,810,270 bytes in all six cells. The failed launch-probe attempt
`7a74766e` ran no workload and has no timing.

The late-partial-index test forces a payload result before the walker can
reach the mixed tail and checks that the framing refusal wins at its
original offset. `brokkr check` passed. There is no `time-filter`
subcommand in `pbfhogg-verify`, so the indexed Denmark check used
`brokkr run pbfhogg -- time-filter` at the same cutoff on both arms. The
393,891,415-byte outputs were identical. The candidate passed `check
--ids --index`, and a SHA-256 comparison of the full OPL streams matched
`osmium time-filter` over all 50,643,382 elements.

[Ordered pipeline contract](../pipeline.md#ordered-pread-pool).

## Copying packed snapshot runs (bygg, 2026-11-29, against `41f3d624`)

```sh
brokkr bench --iterations 1 --commit HEAD time-snapshot --dataset germany --variant indexed
brokkr bench --iterations 1 time-snapshot --dataset germany --variant indexed
```

The fixed cutoff was 2024-01-01. A is HEAD at `41f3d624` and B is the
packed snapshot encoder on that commit. Scheduled work starts after header
discovery and ends before the final writer flush.

| Order | Arm | Wall | Header discovery | Scheduled work | Run |
|---|---|---:|---:|---:|---|
| 1 | A | 6.291 s | 462 ms | 5.423 s | `d3741709` |
| 2 | B | 5.027 s | 33 ms | 4.487 s | `51b45cef` |
| 3 | A | 5.920 s | 32 ms | 5.391 s | `1ea669c1` |
| 4 | B | 4.992 s | 32 ms | 4.484 s | `dbab69a8` |

The first baseline read 1.11 GB from disk during discovery and 2.42 GB
during scheduled work. Use the warm pair for the wall result. It saved
15.7% overall and 16.8% in scheduled work, with 30.1 busy cores and zero
sampled disk reads during scheduled work in both cells. Peak anonymous
memory in that phase was 246,336 KiB in A and 250,708 KiB in B.
All four cells wrote 416,112,308 elements in 56,499 data frames totaling
3,611,810,082 compressed bytes. With the file header, each output was
3,611,810,270 bytes.

The dense path copies canonical packed values within retained runs in a
single dense group at the default coordinate and timestamp framing. It
repairs the first delta of each run and maps retained tag and user SIDs
into a compact dictionary in semantic traversal order. Full block
validation precedes the cutoff and order checks. Coordinates and user
names still have their retained-value checks. Uncommon shapes and
normalization cases use the semantic path, which also determines the
first refusal if the packed attempt cannot finish. Snapshot ways and
relations copy canonical ref and member ID/type columns while resolving
their metadata and strings. The usual frame limits and index generation
apply.

The focused unit tests checked byte equality and refusal order, and
`brokkr check` passed. The installed `pbfhogg-verify` has no
`time-filter` check. On indexed Denmark at the same cutoff, the
`brokkr run pbfhogg -- time-filter` output was byte-identical to the
`--commit HEAD` output (393,891,415 bytes). Its entire OPL decoding
matched `osmium time-filter -f opl` for 50,643,382 elements, and
`brokkr run pbfhogg -- check --ids --index` passed on the candidate.

## Snapshot retained runs and encoding (bygg, 2026-11-29, `ec55aa9f`)

```sh
brokkr bench --iterations 1 --hotpath time-snapshot --dataset germany --variant indexed
```

Clean run `9ba6d1a5` took 5.989 s. Framing took 79.5 summed
worker-seconds and the combined selection and encoding loop took
46.68 worker-seconds before the final block flush. The scheduled
phase averaged 30.1 busy cores.

Temporary probe `3f91273a` (5.979 s) counted runs, then
`8c3c549c` (6.031 s) separated selection from encoding by collecting
and replaying the selected positions within each block. Both wrote
the same 3.612 GB as the clean run. There were 416,112,308 survivors
out of 499,677,776 versions (83.3%), in 15,279,734 same-kind runs
within source groups. The mean was 27.2 survivors per run. Of
those runs, 3,780,817 held one record and the longest held 8,000.

The replay, including reconstruction of borrowed elements and the final
builder flush, took 51.1 worker-seconds after subtracting framing.
The instrumented order and cutoff scan, including collecting positions
and counting runs, took 3.9 worker-seconds. Block timing avoids the
per-record clock overhead in the first probe. The replay budget is about
1.7 s at the clean worker rate if all of it could be removed. The 56,499
output blocks used 428.65 MB of uncompressed string-table fields,
versus 699.97 MB projected with each block's full source table.

The encoder above uses the measured run shape while preserving the
validation and rebuilding a compact dictionary.

## Snapshot schedule with warm and cold headers (bygg, 2026-11-29, `655663ea`)

```sh
brokkr bench --iterations 1 --hotpath time-snapshot --dataset germany --variant indexed
```

The benchmark used the registered 2024-01-01 cutoff. Before the second
cell, `POSIX_FADV_DONTNEED` advised away the indexed input's cached pages.
Both cells visited 62,461 data blobs, scanned 499,677,776 versions and
wrote 416,112,308 elements.

| Run | Wall | Header discovery | Scheduled work after discovery | Busy cores during scheduled work |
|---|---:|---:|---:|---:|
| Warm `f3c8c450` | 6.104 s | 26 ms | 5.421 s | 29.9 |
| Cold `1c0c2bc8` | 7.237 s | 1.257 s | 5.404 s | 30.2 |

The warm walk recorded no cache misses. The cold walk sampled about
2.25 GB of device reads and opened 77 prefetch episodes. Framing and
compression took 79.2 and 79.6 thread-seconds. Selection and encoding
took 47.9 and 46.9 thread-seconds, and inflation about 15.2 in each.
The writer's final flush follows the scheduled phase.

The snapshot makes one all-data schedule. With warm headers, removing
it entirely could save only about 0.4% of wall. The cold first traversal
accounts for 17.4% in this cell. Hiding it needs bounded discovery and
payload work to overlap while preserving input order and framing
refusals.

### Discovery split at `29ff24a1` (bygg, 2026-11-29)

The same indexed Germany benchmark ran cold after advising this file
`POSIX_FADV_DONTNEED`, then warm with no intervening eviction. Both runs
used the same built artifact as the clean `29ff24a1` apply profile. The
results store marks them dirty due to a notes patch.

| Run | Wall | `SCHEDULE_SCAN_LOOP` | Work after discovery inside `TIMEFILTER_SNAPSHOT` |
|---|---:|---:|---:|
| Cold `9d8c455e` | 6.314 s | 1.268 s | 4.495 s |
| Warm `bce0be27` | 5.131 s | 33 ms | 4.495 s |

Cold discovery sampled 2,228,992 KiB of device reads and opened 77
prefetch episodes. Warm discovery reported zero misses and episodes.
Both scheduled 62,461 data blobs in one walk. A persistent catalog
has at most 33 ms of warm discovery to replace on this workload before
paying its own validation and lookup costs. The cold discovery bound is
still real. The reader and writer compete for device time during overlap,
so the 1.268 s was a ceiling on the expected saving.

## Projected selection with winner positions (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Selection reads only ID, version, timestamp and visibility from a
projection, and the history encoder gets winner positions directly.
Planet `time-snapshot --snapshot history2 --variant raw`, `--iterations
1` interleaved: `1361533e` 2m41s `f750c3c1`, 2m46s `f6d3e5b7`;
`da1f1a55` 2m30s `d5a86eac`, 2m35s `0112d9c6`. About 6 % faster.
The snapshot path was not measured then; it took the peak from about
700 MiB to about 1.24 GiB (see "Planet snapshot wall and peak,
bisected").

Current baselines first; History after. The snapshot path's older planet
cells (claim checks, exact timestamps) are in
[cross-command](cross-command.md), and its memory cells in
[memory](memory.md).

## History path: the alternative ending forks the builder (bygg, 2026-11-25, against `095422c7`)

A blob's last group, when its candidate is visible, needs two endings: the
open block without and with the candidate. The worker used to build the
second by re-encoding the open block's winners from an empty builder and
then appending the candidate. Input blobs hold about 8000 elements, so the
open block is usually every winner the blob has, and most blobs were
encoded twice (the hotpath cell `d419e758` at `095422c7` shows 2.64 M
`take_owned` calls for 1.47 M input blobs and 1.21 M written blocks). The
worker now clones the builder just before the candidate and appends it to
the clone, so the prefix is encoded once.

Same input and command as the first history-path cells in the History
section; baseline clean `095422c7` via `--commit`,
variant the change uncommitted:

| Order | Arm | Wall | Run |
|---|---|---|---|
| 1 | baseline | 3m07s | `0222ff0d` |
| 2 | variant | 2m39s | `699780a4` |
| 3 | baseline | 3m12s | `1d34555c` |
| 4 | variant | 2m38s | `a8acf7da` |

About 16 % faster, both pairs agreeing; same summary on every arm. The
history phase (`TIMEFILTER_HISTORY` span, pair 2) went from 191.5 s at
26.2 cores to 158.3 s at 27.2 cores with the same 91.9 GB read; peak anon
rose from 460 MB to 585 MB, the clones. The path is CPU-bound, not
read-bound: in `d419e758` the worker's `select_blob` (selection plus
encoding) took about 3170 thread-seconds and blob compression
(`frame_blob_into`) about 2390, against 387 for decompression. The
snapshot path does not use the fork and was not re-measured.

## Snapshot path after the shared encoder (bygg, 2026-11-25, against `6e6b6b5c`)

The history-path rewrite in the History section moved the snapshot path's
per-element encoding into a helper both paths share, with no change in what
it does. `time-snapshot --dataset planet`, `--iterations 1`, interleaved:

| Order | Arm | Wall | Run |
|---|---|---|---|
| 5 | baseline | 2m04s | `9e5b3736` |
| 6 | variant | 2m03s | `5b92ebd3` |
| 7 | baseline | 2m04s | `24e5270d` |
| 8 | variant | 2m03s | `7df85917` |

Within noise: no cost.

## History

### History path: workers select and encode, the stitcher joins seams (bygg, 2026-11-25, against `6e6b6b5c`)

The history path used to decode in parallel and then, on the calling
thread, check order, clone every version at or before the cutoff into an
owned element and re-encode the winners. It now selects and encodes on the
decode workers (`for_each_fused_blob`), and the ordered consumer only joins
objects across blob seams and writes pre-encoded blocks.

Input: bygg's `planet` snapshot `history2`, a two-version history file
(`osmium merge` of the 2026-02-23 and 2026-04-11 planets, `.osh.pbf`,
uncompressed, 96.6 GB, no indexdata). `time-snapshot --dataset planet
--snapshot history2 --variant raw`, `--iterations 1`, interleaved baseline
(clean `6e6b6b5c` via `--commit HEAD`) and variant (the change,
uncommitted):

| Order | Arm | Wall | Run |
|---|---|---|---|
| 1 | baseline | 20m11s | `b5a09d40` |
| 2 | variant | 3m05s | `80f9c208` |
| 3 | baseline | 20m07s | `8a4c7f46` |
| 4 | variant | 3m09s | `1730eace` |

About 6.5 times faster, both pairs agreeing. Both arms print the same
summary (11,769,154,930 versions scanned, 9,306,266,603 written,
2,430,664,867 without a version at the cutoff). The baseline ran on about
3 cores, its consumer thread the bound; the variant ran on about 27 cores
(this document once called it read-bound; the profile above says CPU). The file
is mostly one version per object (the two snapshots share most objects
unchanged), so it measures the serial consumer, not version fan-out;
a deeper history file would favour the variant further, since the old path
cloned every eligible version.

### Before

No history-path cell was recorded before the `history2`
snapshot existed (every earlier time-filter cell ran a non-history input,
`timefilter_is_history_path` 0).
