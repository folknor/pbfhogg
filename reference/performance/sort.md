# Sort

## Read-ahead inside the passthrough copy (bygg, 2026-12-07, against `046547d3`)

Pass 2's passthrough copy reads ahead of itself (`write::copy_range::CopyAhead`):
the buffered writer asks `copy_file_range` for 8 MiB per call and advises
`WILLNEED` over each chunk and 64 MiB past it first, and the io_uring writer
advises its range reads from a `StreamAhead` thread paced by its admission.
The pass 1 walk lost its read-ahead grant (the section below) in the same
change. Matched `sort-cold --variant indexed --rounds 4`, kernel
7.3.7-x64v3-xanmod1, against `046547d3` (the grant). Each row names the code
it measured, all of them amends no ref holds; `a5da65b2` is the final code,
which the landing commit ("Every buffered range reader shares one read-ahead
adviser") carries unchanged, adding only comments and documents.

| Output, input | Base | Variant | Paired | Code | Invocation |
|---|---:|---:|---|---|---|
| buffered, Germany | 3,028 ms | 2,241 ms | -784 ms, faster 4 of 4 | `a0d7c7f7` | `4de34bae` |
| buffered, planet, after one trim | 61,180 ms | 45,802 ms | -14,570 ms, faster 4 of 4 | `a0d7c7f7` | `37a16d63` |
| buffered, Germany | 3,274 ms | 2,259 ms | -1,026 ms, faster 4 of 4 | `a5da65b2` | `5647c309` |
| io_uring, Germany, no advice on the ring | 1,832 ms | 1,923 ms | +87 ms, slower 4 of 4 | `67528886` | `66c9d298` |
| io_uring, Germany, advice on the ring thread | 1,854 ms | 1,842 ms | -12 ms, faster 3 of 4 | `46a1ab3f` | `b83d6895` |
| io_uring, Germany | 1,848 ms | 1,817 ms | -32 ms, faster 4 of 4 | `a5da65b2` | `a4140a58` |

`a0d7c7f7`, `67528886` and `46a1ab3f` are earlier states of the change;
`a5da65b2` adds the review fixes (span and filesystem checks, the
pool's divided lead, one advice-time emission per run) and the io_uring
adviser. The buffered planet cell was not re-run on it; the buffered copy path
it measured changed only by those checks.

The grant never helped planet: its frames (about 1.8 MB) are above the window
density gate. The buffered planet gain is pass 2's copy alone, which read at
the kernel's default readahead depth before.

io_uring planet sort could not be judged: its walls swing from 31 to 68 s with
the drive's write state (a 31 s cell came after a nine-minute rest, a 68 s one
straight after another 88 GB write). Advice issued on the ring's own thread
took about 7.3 s of a 63 s run (`fadvise_willneed_wait_ns`, `501b0da9`), which
is why the ring advises long ranges from a thread of its own; on the cells
that fit the page cache that thread measured against advice on the ring thread
at Germany -93 ms (`27fb3cc9`) and Denmark `dedupe-pair` -4 ms (`9ab6339c`),
both faster in 3 of 4.

Exploratory cells on the prototype, same host, before the design, best of three
each in separate cells: Germany 3.2 s at HEAD (`a9418eec`), 2.2 s with chunking
and advice (`311d1e85`), and 3.7 s with the same 8 MiB chunking and no advice
(`4d10e7ab`). The last two ran from one tree with a constant toggled between
them, both with the grant off (the tree is not stored with the cells). They
suggest chunking alone does not account for the gain. Advising past the chunk
in hand was not measured apart from advising the chunk itself, and only the
64 MiB lead was tried.

## Pass 1 keeps its read-ahead (bygg, 2026-12-07, against `087cadf9`)

Superseded the same day by "Read-ahead inside the passthrough copy" above: the
grant described here is gone.

With no dense windows or advice in its pass 1 header walk, cold Germany sort
was slower: `sort-cold --variant indexed --rounds 4`, 3,421 ms to 3,661 ms,
slower in 4 of 4 (invocation `053f1d78`). Pass 1 got faster and pass 2's copy
slower, since pass 2 gives no advice of its own and had been copying bodies
the walk warmed. The pass 1 walk is granted the old policy, which brings it
back to 3,350 ms against 3,298 ms, paired -10 ms (`029e5ecb`). See
`read-pipeline.md`, "Header windows off beside the helpers".

## Pass-1 decode share on cold unsorted Germany (bygg, 2026-11-30, `318efea5`)

```sh
brokkr run pbfhogg -- degrade --unsort data/germany-20260224-seq4704-with-indexdata.osm.pbf -o data/germany-unsorted.osm.pbf
brokkr run --with pbfhogg pbfhogg-datasets -- promote germany data/germany-unsorted.osm.pbf --producer degrade --as-snapshot unsorted
python3 scripts/evict_page_cache.py <the promoted germany/unsorted file>
brokkr bench --iterations 1 sort-pbf --dataset germany --snapshot unsorted
```

The input is 4.93 GB in 62,461 blobs with no sorted claim, so pass 1
inflates and scans every payload. Pass 2 rewrote 6 frames in 3 overlap
runs and copied the other 62,455 in 3 coalesced ranges, with no reframed
passthrough.

| State | Wall (ms) | Pass 1 (ms) | Pass 2 (ms) | Write loop (ms) | Writer drain (ms) | Run |
|---|---:|---:|---:|---:|---:|---|
| cold | 3,168.9 | 1,784 | 1,379 | 121 | 1,257 | `418cf928` |
| cold | 3,103.6 | 1,784 | 1,310 | 118 | 1,192 | `49a0d681` |
| warm | 2,264.7 | 923 | 1,335 | 119 | 1,215 | `5ecbd0fc` |

Verdict: building sort's final range representation during pass 1 is not
funded. The bar was duplicated work above about 10% of wall. A fused
path removes only the second read, inflate and parse of rewritten frames.
Here all six fall inside the write loop, which is under 4% of cold wall
even if the whole loop is charged to them. The writer drain is the
passthrough copy, which every design pays. It read from the page cache
that pass 1 warmed, and the write loop sampled no disk reads. For
rewrite-heavy input, the retention trial below saved 27-32 ms of warm
preparation for 3,205 of 6,560 inflates on `sort-wide-overlap`. Scaled
linearly to every rewritten frame, that is about 55-65 ms of a 1.33 s
wall, or 4-5%. This is an extrapolation, not a ceiling: the retained
frames were chosen by lookahead, and the elapsed span cannot price CPU
time that preparation hid.

## Asynchronous io_uring range reads (bygg, 2026-11-30, against `e0ed11f5`)

```sh
python3 scripts/evict_page_cache.py data/germany-20260224-seq4704-with-indexdata.osm.pbf
brokkr bench --iterations 1 [--commit HEAD] sort-pbf --dataset germany --io-uring yes [--direct-io yes]
```

Sorted indexed Germany makes pass 2 a copy of the whole input through
the io_uring writer's range path. A is clean `e0ed11f5`, which reads each
range synchronously on the writer thread. B reads ranges asynchronously on
its ring, up to 32 at once, and a direct input through at most 16 staging
buffers. Cells are interleaved, each after evicting the base.

| Input | Arm | Wall (ms) | Run |
|---|---|---:|---|
| buffered | A | 3,132.1 | `4d1cf6f9` |
| buffered | B | 2,460.8 | `6f0f2833` |
| buffered | A | 2,908.8 | `9316d788` |
| buffered | B | 2,499.4 | `678b8793` |
| `--direct-io` | A | 3,734.6 | `69c4c180` |
| `--direct-io` | B | 3,180.2 | `5ba8fd5c` |
| `--direct-io` | A | 3,743.1 | `537be7ca` |
| `--direct-io` | B | 3,863.5 | `aa7f2b48` |
| `--direct-io` | A | 4,401.1 | `6f8eda56` |
| `--direct-io` | B | 3,277.4 | `b61ac6d7` |

Verdict: landed with the apply-changes change it serves
([apply-changes.md](apply-changes.md#asynchronous-io_uring-range-reads-bygg-2026-11-30-against-e0ed11f5)).
Buffered input is 21% and 14% faster. Direct input's medians are
3,743 to 3,277 ms (-12%), with one pair reversed (+3.2%). The two B
cells that disagree read and submitted the same work: 18,116 reads, 4 MiB
peak in flight, about 1.05 s of admission waits each. They differ only in
device completion wait (`writer_uring_submit_and_wait_ns` 1.39 s against
2.08 s), with the drive reading and writing 4.3 GB at once. Output is
byte-identical to the parallel writer's on Denmark.

## Bounded pass-1 decoded-block reuse trial (bygg, 2026-11-29, against `5bd0c9e4`)

The trial looked ahead up to 16,384 buffered header jobs on indexed input
without the sorted claim. The carried ranges nominated overlap candidates.
Pass 1 still checked each payload and the final plan used the scanned ranges.
Candidates with matching ranges, internally disordered blocks and mixed-kind
blocks could retain their validated decoded block. The 512 MiB budget charged
allocation capacity including inline tables before admitting a block to the
ordered fold. Both the serial sweep and range preparation could borrow the
retained bytes. A miss followed the existing frame read. Failed speculative
validation deferred to the original pass-2 read, and passthrough dropped its
retained block. Declared-sorted indexed input still took the header-only walk
and raw copy.

`brokkr bench --iterations 1 [--commit HEAD] sort-pbf --dataset DATASET`
used `--snapshot KEY --variant indexed` on Denmark and
`--variant raw --force-sort yes` on Germany. A was `5bd0c9e4` through
`--commit HEAD` and B was the uncommitted trial on that commit. Each row ran
A then B. Walls are the sort child's time from the sidecar, rounded to ms.

| Dataset and input | Pair | A wall (ms), run | B wall (ms), run | A / B index build (ms) | B reused entries |
|---|---:|---|---|---:|---:|
| Denmark `sort-wide-overlap` | 1 | 1445 `880271f7` | 1323 `540f374f` | 215 / 125 | 3205 |
| Denmark `sort-wide-overlap` | 2 | 1335 `6b12498f` | 1333 `d0584276` | 104 / 123 | 3205 |
| Denmark `sort-wide-overlap` | 3 | 1327 `d2d46dc9` | 1318 `0a58cd74` | 107 / 122 | 3205 |
| Denmark `unsorted` | 1 | 426 `c419eeaa` | 326 `020983c4` | 222 / 110 | 6 |
| Denmark `unsorted` | 2 | 324 `9b7eac99` | 327 `fda8a2bc` | 106 / 111 | 6 |
| Denmark `unsorted-intra` | 1 | 395 `8f66314e` | 320 `fda51dfc` | 199 / 108 | 3 |
| Denmark `unsorted-intra` | 2 | 313 `ad302ab2` | 325 `acc5a78e` | 103 / 107 | 3 |
| Germany raw | 1 | 3175 `c2e89d2a` | 2253 `17d1f649` | 1876 / 1007 | 0 |
| Germany raw | 2 | 2663 `e3781fec` | 2683 `58f775e1` | 1011 / 1008 | 0 |

The first A cells had longer index builds on cold input. The three
Denmark builds sampled 224-239 MB of device reads and Germany sampled
4.29 GB. The first B builds sampled zero. In the warm `unsorted` and
`unsorted-intra` pairs the index build took 4-5 ms longer with lookahead.
The extra 8 ms of pass 2 on
`unsorted-intra` coincided with a 12 ms longer writer flush. Germany raw
passed through all 62,461 frames with new headers and retained no bodies.

The wide fixture reused 3,205 of 6,560 rewritten frames, saving that many
of 13,958 data-frame inflates (23%, derived from the frame and reuse
counters). The cache charged 511.9 MiB. The third pair sampled 147 MiB
peak anonymous RSS for A and 661 MiB for B. Both arms spilled exactly
2,090,116,081 bytes on every wide-overlap cell. Warm range preparation fell
from 427 to 400 ms and from 425 to 393 ms. Pass 1 took 19 and 15 ms longer,
respectively. The warm child walls moved by 2.5 and 8.6 ms (0.2% and 0.7%).
The first B attempt, `765fe618`, ended in the artifact probe before timing
the sort.

`brokkr check` passed 18,433 tests on the trial. The indexed Denmark base,
`unsorted`, and `unsorted-intra` passed the sort verifier in runs
`1795984079-210-e9100aa353e9f792`, `1795984084-210-b3fbbee3e0f04d3c`, and
`1795984085-481-5577ea085d3733f4`. The verifier needed `--pbfhogg` pointed at
brokkr's CLI artifact because its copy of the default peer launcher lost
the companion plan file.

The wide-overlap trial and HEAD wrote byte-identical 491,606,381-byte PBFs
(`cmp`, SHA-256 `8369028e5501a96b0cd632642de298e131fdfc8ce3d2773b41fda5b42cb202d0`).
The trial's complete OPL stream also matched the independent osmium sort
oracle, including repeated IDs (SHA-256
`e01f529146954ce38a02c40ff8c2f00ac4e7e5f9c295477adb346f5a4d332d9a`).

Set aside this bounded speculative retention path. The duplicate
inflate savings are measurable in range preparation. On warm input the
extra pass-1 work consumes most of that time and the remaining wall delta
is within run variation, with about half a GiB of extra anonymous memory.

## Sort view collection on intra-blob disorder (bygg, 2026-11-29, `d1ea5de8`)

```sh
brokkr bench --iterations 1 --hotpath sort-pbf --dataset denmark --snapshot unsorted-intra --variant indexed
brokkr sidecar 747670df --counters --human
brokkr sidecar 747670df --durations --human
```

Denmark `747670df` ran with temporary timers on `d1ea5de8` and took
413 ms. Three internally disordered cursors each retained 8,000 views
of 160 bytes, or 1.28 MB of view capacity per cursor. Collection took
1.186 summed worker-ms and sorting 0.070 worker-ms. The largest charge
for a sweep was 2.55 MB including the decoded payload.

Close switching to compact keys for this local fixture. Even if all
collection and sorting time were removable and serial, it would account
for 0.3% of wall. A compact representation still needs to reconstruct
views with the same dense column state and source occurrence ties. More
widely disordered inputs are covered by the large-component proposal.
The temporary timers were removed.

## Reframed passthrough handoff (bygg, 2026-11-29, `8c5100a1`)

`brokkr bench --iterations 1 --hotpath sort-pbf --dataset germany
--variant raw --force-sort yes` ran twice with temporary timers at
the ordered merge writer, the reframe and the borrowed-payload copy.
This workload reframed all 62,461 passthrough frames and rewrote zero.
The borrowed handoff copied 4,878,750,399 bytes per run.

| Run | Wall | Index build | Write loop | Header and frame construction | Extra handoff copy | Writer input wait | Writer flush |
|---|---:|---:|---:|---:|---:|---:|---:|
| `84fae05a`, cold input | 3.160 s | 1.863 s | 530 ms | 85.18 ms | 77.22 ms | 9.69 ms | 754 ms |
| `9231b983`, warm input | 2.273 s | 1.002 s | 527 ms | 84.73 ms | 76.25 ms | 10.67 ms | 731 ms |

The cold index build read 4.34 GB from the device. The warm run served
the input from cache. Both write loops reported zero sampled device
reads. The timed handoff copy includes allocating the writer's buffer.
It accounted for 2.4% of cold wall and 3.4% of warm wall, during which
the buffered writer was already taking frames. The writer spent
514-518 ms in backend handoff and at most 11 ms waiting for input
over either write loop. In the warm run the producer spent 188 ms
in channel submission including the 76 ms copy. Holding writer
service time fixed, earlier delivery can recover at most the observed
input wait, under 0.5% of wall.

Verdict: close the standalone ownership change. The extra copy is
measurable on the producer, and the writer stays fed on this workload.
Indexed self-dedupe exercises the separate overlap sweep and reached
zero reframed passthroughs. The diagnostic timers were removed.
[Self-dedupe measurements](cat.md#indexed-self-dedupe-reframe-coverage-bygg-2026-11-29-8c5100a1).

## Sort across the blob-merge engine move on unsorted Denmark (bygg, 2026-11-08)

`brokkr sort --dataset denmark --snapshot KEY --bench 1 --commit REF`,
arms `dd312160` (before the move), `79d2e923` (the move: sort and
`cat --dedupe` on one engine, overlap runs streamed from worker threads)
and HEAD `d044980e`, all three `--commit` worktree builds, kernel 7.2.14,
buffered, no fstrim. Three rounds per input with the arm order rotated
(old, move, HEAD; move, HEAD, old; HEAD, old, move). Walls in round order:

| input | blobs, overlap runs (old / move / HEAD) | `dd312160` | `79d2e923` | HEAD | peak anon old / move / HEAD |
|---|---|---|---|---|---|
| `unsorted` | 7396; 3 runs over 6 blobs | 2.55, 2.08, 2.03 s | 2.54, 2.02, 2.08 s | 2.21, 2.03, 1.98 s | - |
| `twin` | 14792; 3 / 7396 / 7396 | 30.6, 29.6, 29.2 s | 6.03, 6.08, 6.01 s | 4.94, 4.96, 4.95 s | 2354 / 791 / 200 MB |
| `chained` | 12487; 3 / 3 / 3 | 31.0, 30.2, 30.3 s | 37.7, 37.6, 37.5 s | 27.3, 27.8, 27.3 s | 2376 / 124 / 46 MB |

UUIDs, in table order. `unsorted`: `1d43e776` `a54557c7` `37ff193a`,
`d30735cf` `92c587ab` `b64a2d8e`, `84a25a94` `fe4316a5` `6e597f1d`.
`twin`: `9ed3f88d` `4e61665b` `33f33c3e`, `74cc5d63` `3357c694` `a2d87928`,
`97141886` `f15dda22` `637079d4`. `chained`: `1230eb36` `73ac97ab`
`d3b85feb`, `720206af` `e9be4e44` `8db6623d`, `d261fa4a` `6ce0b853`
`5ceb86fb`. Peak anon from `brokkr sidecar --stat anon` on `a2d87928`,
`74cc5d63`, `3357c694` (twin) and `8db6623d`, `720206af`, `e9be4e44`
(chained).

The inputs, all with every blob indexed and no sorted claim:

- `unsorted` is `degrade --unsort` of Denmark: one adjacent element pair
  swapped per kind, so at most three two-blob overlap components on this
  otherwise sorted source. It measures pass 1's decode of every payload
  (an unclaimed header) and passthrough; the overlap work is tens of
  milliseconds. Flat across all three arms; the first round's two cells
  ran before the input was warm.
- `twin` is `pbfhogg cat` of the Denmark indexed file with itself: every
  blob overlaps its twin. The old engine grouped adjacent rewrite blobs of
  one kind into a run, so it swept three kind-wide runs and collected
  their output before writing; the move sweeps one run per component (7396)
  and streams. The table measures that whole change, partition included,
  not scheduler overhead on equal jobs.
- `chained` is `pbfhogg cat` of two grow repacks of Denmark at
  `--elements-per-blob 9001` and `10007` (registered as snapshots
  `grow-9001` and `grow-10007`): with no shared interior blob boundary,
  each kind is one connected component, three runs on every arm. Pass 1
  is equal (`SORT_INDEX_BUILD` about 3.65 s); `SORT_PASS2` is 26.5 s old,
  33.9 s move, 24.1 s HEAD (`8db6623d`, `720206af`, `e9be4e44`). The move
  regressed this shape by about 28 % of pass 2 and HEAD is about 9 %
  faster than the old engine. The cause of the regression and of the
  recovery is not isolated (scheduling, buffering, positional reads and
  write overlap changed together at the move; the borrowed-cursor sweep of
  `13ec0927` is a plausible contributor to the recovery, not an
  attribution), and with HEAD ahead of both arms no bisect is warranted.

Every arm keeps both copies of a duplicated element (HEAD's twin output:
104,979,306 nodes, 13,233,052 ways, 92,206 relations, twice Denmark);
output bytes differ legitimately across the move, which flushes a block
at each component boundary. Element contents were not compared across
arms here; `brokkr run --with pbfhogg pbfhogg-verify -- sort` is the correctness check.

Pass 2 runs one sweep per component, so parallelism on unsorted input is
bounded by the component count: on `chained` three sweeps cover the whole
file and the node component dominates.

## sort --force on unindexed Europe (bygg, 2026-11-08)

`060c2f74` made sort's pass 1 scan each unindexed blob's tag keys along
with its IDs and hold the serialized key set to pass 2, so a reframed
passthrough carries tagdata as plain `cat` writes it. Measured
`060c2f74^` (`9744a9fc`) against `060c2f74` with the `sort-cold` script
bench (`benches/sort/sort-cold.lua`, `--force yes`), both arms `--commit`
worktrees, alternated A B B A, one iteration per invocation, input
evicted and checked 0 B resident by fincore. Input: europe `pbf.raw`
(`europe-20260301-seq4714.osm.pbf`, 31.6 GB, 522,168 blobs, header
claims `Sort.Type_then_ID`, no indexdata). Every arm: all 522,168 blobs
passthrough, none overlapping, rewritten or restructured.

| Arm | Run | SORT_INDEX_BUILD | Pass 2 | Child wall | Peak anon | Output bytes |
|---|---|---|---|---|---|---|
| `9744a9fc` | `7eeed226` | 164.66 s | 14.97 s | 179.6 s | 59.7 MB | 33,981,195,365 |
| `060c2f74` | `35892bd8` | 167.63 s | 19.24 s | 186.9 s | 954.6 MB | 34,858,236,257 |
| `060c2f74` | `224bd93a` | 165.12 s | 15.27 s | 180.5 s | 956.1 MB | 34,858,236,257 |
| `9744a9fc` | `ec335d61` | 161.57 s | 15.03 s | 176.6 s | 58.8 MB | 33,981,195,365 |
| `fc076a09` (HEAD) | `13828c41` | 170.64 s | 15.30 s | 186.0 s | 954.6 MB | - |

- Index build: median 163.1 s against 166.4 s, +2.0 %, the noise floor.
  Pass 1 runs at 0.8 cores in both arms: the payload scan was already
  serial before `060c2f74`, which added the tag-key marking and
  serialization to it, not the serial read. The HEAD cell is one sample
  and sits inside the band.
- Peak anon: +~895 MB, matching the 877 MB of tagdata the output gained
  (about 1.7 KB per blob). The key sets live from pass 1 until the plan is
  dropped after pass 2; `plan`'s four per-frame flag vectors are planning
  scratch (about 2 MB here) and are gone before pass 2.
- Verdict: no wall cost; a memory cost equal to the output's tagdata,
  with no fixed bound (it scales with reframed passthrough content, so the
  Europe ratio of 2.6 % of input is an observation, not an envelope).
  Accepted on this path; the rationale and the spill remedy are at
  `Reindex` in `crates/lib/src/commands/blob_merge.rs`. Planet `pbf.raw` (50,816
  blobs) was not measured.

### Pass 1 scans on a worker pool (bygg, 2026-11-09, against `252ad27a`)

Pass 1's payload scans (pread, decompress, ID and tag-key scan, the
reframing decision) moved to an ordered worker pool; the header walk and
the in-order fold stay on the calling thread, and believed blobs travel
in batches with no payload read. Same `sort-cold` bench and input as
above; baseline `--commit 252ad27a` worktree, variant the uncommitted
working tree (`--force` runs, numbers from the run output and sidecar).

| Arm | Run | SORT_INDEX_BUILD | Pass 2 | Child wall | Peak anon | Output bytes |
|---|---|---|---|---|---|---|
| variant | `663943f9` | 14.62 s | 21.68 s | 36.3 s | - | 34,858,236,257 |
| `252ad27a` | `19a8bdfa` | 164.75 s | 15.10 s | 179.9 s | 949 MB | - |
| variant | `e3e28886` | 13.56 s | 11.93 s | 25.5 s | 1,073 MB | 34,858,236,257 |

- Index build: 164.7 s to about 14 s (11x); the sort's wall 180 s to
  26-36 s. Pass 2 is untouched; its spread across the variant cells is
  page-cache carry-over from pass 1, not code.
- Peak anon: about +125 MB, the workers' read and decompression scratch.
- The believed path (indexed europe, `brokkr sort --bench 1`, header-only
  walk), alternated variant / base / variant / base: SORT_INDEX_BUILD
  14.0 / 7.0 / 8.6 / 10.3 s (`cc4fd3d7`, `a5dabcf8`, `8d2bb173`,
  `c5fd3184`). The signs disagree across the pairs, so no cost is shown;
  that walk is I/O bound and swings with cache state in both arms.

## io_uring output after per-slot write ownership (bygg, 2026-11-18)

`ecab12d4` made the ring writer track each buffer slot from SQE push and
retain a pool teardown cannot prove idle. `sort-pbf --dataset planet
--io-uring yes`, `--iterations 1` cells alternated, baseline the parent
`1cddf081` through `--commit`, memlock raised so the full pool registers.

| Pair | `1cddf081` | `ecab12d4` |
|---|---|---|
| 1 | 63.0 s (`339c1d19`) | 42.4 s (`0e3149ee`) |
| 2 | 53.1 s (`2fe586ae`) | 53.2 s (`622d38a6`) |
| 3 | 50.9 s (`f5fc137f`) | 52.0 s (`e440d139`) |

- Verdict: no cost. Pairs 2 and 3 differ by 0.1 s and 1.1 s with opposite
  sign to pair 1; medians 53.1 s and 52.0 s.
- Pair 1's 20 s gap is run history, not code: its baseline cell was the
  first after a worktree build and ran cold.

## Version order of repeated IDs in pass 1 (plantasjen, 2026-11-21)

Pass 1's ID walk now also marks a blob whose IDs repeat, and only then
reads its versions. `sort-pbf --dataset denmark --snapshot unsorted`
(unclaimed header, every payload scanned, no repeated ID), `--iterations 1`
cells alternated, baseline `5e8003d3` through `--commit`, variant the
uncommitted change on that base.

| Pair | `5e8003d3` | variant |
|---|---|---|
| 1 | 741 ms (`44fa8bac`, first after a worktree build) | 587 ms (`c4b08f27`) |
| 2 | 584 ms (`e712720f`) | 576 ms (`de379c9e`) |
| 3 | 571 ms (`ca14292d`) | 580 ms (`8e1f2e2c`) |

- Verdict: no cost. Pairs 2 and 3 differ by under 2 % with opposite
  signs; SORT_INDEX_BUILD is 196 ms in both arms of pair 3.
- No planet cell: the planet input claims `Sort.Type_then_ID` and is
  indexed, so pass 1 takes the header-only path and never runs the walk.

## Oversize cut before the sweep frames (bygg, 2026-11-24)

The overlap sweep now checks each finished output block against the blob
limits before framing it (one length comparison; the shared wire cut in
`commands/split.rs` runs only for a block over the limit, which no real
dataset produces). `dedupe-self --dataset denmark --cache warm`,
`--iterations 1` cells alternated, baseline `9308a7fe` through `--commit`,
variant the uncommitted change on that base.

| Pair | `9308a7fe` | variant |
|---|---|---|
| 1 | 1.2 s (`5f3ed16c`, first after a worktree build) | 1.2 s (`05a06474`) |
| 2 | 1.2 s (`b0ca02ad`) | 1.2 s (`63ebbe0b`) |

- Verdict: no cost. No planet cell: the change adds no per-element work,
  only one comparison per output block, and Denmark's dedupe-self sweeps
  every blob.

## Sweep keeps declared way locations (bygg, 2026-11-24)

The overlap sweep re-encodes ways with their inline coordinates when every
input declares `LocationsOnWays`; on any other input the added work is one
branch per swept way. `dedupe-self --dataset denmark --cache warm`
(Denmark's indexed primary, which does not declare the feature and sweeps
every blob), `--iterations 1` cells alternated, baseline `042871e6` through
`--commit`, variant the uncommitted change on that base.

| Pair | `042871e6` | variant |
|---|---|---|
| 1 | 1.2 s (`d9912d51`, first after a worktree build) | 1.2 s (`b1376a0e`) |
| 2 | 1.2 s (`ab82ef46`) | 1.2 s (`2eaae53f`) |

- Verdict: no cost on normal input. No planet cell: the planet sort input is
  sorted and indexed, so it sweeps nothing. A declaring input pays for
  decoding its coordinates only where it is rewritten, which is the work the
  change exists to do.

## History

### Parallel key ranges for large sort overlap components (stashed)

The experimental sort path decodes each large overlap component once, spills
packed records to scratch and merges disjoint key ranges in parallel. It
requires a component above `SORT_RANGE_MIN_RECORDS` (1 million records in the
patch against `5a8af88b`, tested on bygg).

`sort-pbf` cells on bygg. A is `5a8af88b`; B is the experimental working tree
on `5a8af88b`.

| Dataset and input | Arm on `5a8af88b` (bygg) | Wall | Result |
|---|---|---|---|
| Denmark `unsorted` (blob shuffle) | A | 442 ms (cold) | `56d4485a` |
| Denmark `unsorted` | B | 317 ms | `93c0561a` |
| Denmark `unsorted` | A | 314 ms | `ca04cdb8` |
| Denmark `unsorted` | B | 299 ms | `75263747` |
| Denmark `unsorted-intra` | B | 410 ms | `33b9167a` |
| Planet `history2` raw, `--force-sort` | B | 1m27s | `c21dae4c` |

No cell showed a `SORT_RANGE_PREPARE` or `SORT_RANGE_MERGE` span. No tested
component crossed the threshold, so the parallel path was unmeasurable on
bygg. The change was not landed.

The later Denmark wide-overlap fixture below crosses the range threshold.
The earlier cells only describe workloads that stayed on the serial sweep.

### Pass 1 decode on chained Denmark (bygg, 2026-11-29, `7476cd59`)

```sh
brokkr bench --iterations 1 --hotpath sort-pbf --dataset denmark --snapshot chained --variant indexed
brokkr results a10663f4
brokkr sidecar a10663f4 --durations --human
brokkr sidecar a10663f4 --counters --human
```

Run `a10663f4` took 3.106 s. This file concatenates the two indexed
grow repacks from the [dedupe pair](cat.md#connected-overlap-between-two-indexed-inputs-bygg-2026-11-29-7476cd59).
The concatenation has no sorted claim, so pass 1 inflated and scanned
all 12,487 frames in 392 ms. The profile saw 24,974 inflates across both
passes, confirming a second inflate per frame. Pass 2 took 2.701 s. Its
two range preparation spans took 1.086 s combined and its two range
merge spans took 1.204 s combined. The node component alone spilled
4,181,726,588 bytes, the way component another 769,840,416 bytes, and
the smaller relation component used the serial sweep.

The 392 ms pass-1 wall is the upper bound on eliminating that entire
phase while leaving pass 2 alone. Reuse also changes pass 2, because
range preparation can accept already decoded data. It must decide which
decoded bodies to retain before the plan identifies the overlap
components, however. Price the staging and fast-path cost before
making every pass-1 decode produce a spill.

### Wide node overlap on Denmark (bygg, 2026-11-29, against `5a554654`)

The fixture adds 11,623 traffic-signal node occurrences to the indexed
Denmark base. Repacking those nodes into two sparse frames makes their ID
ranges bridge short base ranges across the country. The source data stays
at one Denmark extract plus those 11,623 occurrences.

```sh
base=data/denmark-20260220-seq4704-with-indexdata.osm.pbf
work=data/bench-tmp/perf-015
mkdir -p "$work"
brokkr run pbfhogg -- tags-filter "$base" 'n/highway=traffic_signals' \
  --omit-referenced -o "$work/selected.osm.pbf"
brokkr run pbfhogg -- repack "$work/selected.osm.pbf" --elements-per-blob 8000 \
  -o "$work/wide-node-frames.osm.pbf"
brokkr run pbfhogg -- cat "$base" "$work/wide-node-frames.osm.pbf" \
  -o "$work/sort-wide-overlap.osm.pbf"
brokkr run pbfhogg -- check --index "$work/sort-wide-overlap.osm.pbf"
brokkr run --with pbfhogg pbfhogg-datasets -- promote denmark \
  "$work/sort-wide-overlap.osm.pbf" --producer cat --as-snapshot sort-wide-overlap
osmium sort --strategy multipass "$work/sort-wide-overlap.osm.pbf" \
  -o data/denmark-sort-wide-overlap-osmium-sorted.osm.pbf
```

`check --index` verified all 7,398 blob claims. In sorted indexdata range
order, the two new node intervals (115,733 through 9,989,436,023 and
9,989,436,024 through 13,564,906,982) connect one component of 6,560 blobs
and 52,475,623 records. The other 838 blobs pass through. The input
omits `Sort.Type_then_ID`, so both arms scan bodies in pass 1.

Osmium's canonical sort has 52,501,276 nodes, 6,616,526 ways and 46,103
relations in order. The serial pbfhogg output matched its complete OPL
stream by SHA-256
(`e01f529146954ce38a02c40ff8c2f00ac4e7e5f9c295477adb346f5a4d332d9a`).
The independently sorted PBF is kept as the oracle. This comparison
includes repeated IDs. The standard sort verifier requires unique IDs.

```sh
brokkr bench --dry-run sort-pbf --dataset denmark --snapshot sort-wide-overlap --variant indexed
brokkr bench --iterations 1 --commit HEAD sort-pbf \
  --dataset denmark --snapshot sort-wide-overlap --variant indexed
```

Both B cells used the ported working tree without `--commit HEAD` and
emitted both required spans. Rows are in run order.

| Arm | Child wall (s) | Pass 1 (s) | Range prepare / merge (s) | Peak anon (MiB) | Run |
|---|---:|---:|---:|---:|---|
| Serial | 10.302 | 0.113 | - | 44.5 | `1b2c14d2124b4aafb4eb43a822d20c9a` |
| Ranges | 1.324 | 0.101 | 0.427 / 0.539 | 180.0 | `f81f59d9a66a48fab11aa4bedc521ccf` |
| Serial | 10.277 | 0.103 | - | 44.2 | `8036893f48714a79964032fe5d13f177` |
| Ranges | 1.327 | 0.103 | 0.425 / 0.540 | 181.7 | `95c43cf5e4d942f4bb58d68e56c392a8` |

The range path reduced wall by about 87% in both pairs. The serial
write loop took 10.0 s at one busy core. The range preparation averaged
23.6 cores and the merge averaged 22.1-22.2 cores. Both ranged cells
spilled 2,090,116,081 bytes, mapped that spill during the merge, and
emitted 319 ranges. Peak sampled RSS was about 2.0 GiB including mapped
pages. The direct spill-size counter measures allocated work more
consistently than device write samples on this page-cache-resident input.

Keep the sort-only range path. The working set is one component's
spill, bounded queues of prepared frames and range output, and
file-backed pages. The 16-byte per-record key index, encoded record
bodies and per-frame strings determine the spill size. The ordinary
sweep still handles smaller components and the compatibility fallback.
The ranged file was 491,606,381 bytes against 491,326,902 bytes in the
serial arm, with extra block boundaries at the range cuts.

The ranged output matched the serial and osmium OPL SHA-256 above.
For this check, `brokkr run --features linux-direct-io,linux-io-uring pbfhogg -- sort`
sorted the promoted fixture to a temporary file before `osmium cat -f opl`
decoded it. `brokkr check` passed the range tests for metadata, signed IDs,
history ties, inline locations, exact index claims and legacy refusal order.
`brokkr run --with pbfhogg pbfhogg-verify -- sort --dataset denmark --snapshot unsorted --variant indexed`
passed the standard unique-ID comparison in run `1795932914-175-204e2803f79b5cce`.

### Sort

`pbfhogg sort` repairs unsorted PBFs into `Sort.Type_then_ID` order via a
two-pass blob-level permutation sort: pass 1 walks blob headers and builds
an index of `(element_type, min_id, max_id)`; pass 2 raw-passthroughs
non-overlapping blobs and decode-merges overlapping ones through a binary
heap. **Production reality: Geofabrik / planet input already ships
sorted**, so overlap count is ~zero and pass 2 is pure blob-level
`copy_file_range` passthrough - the command runs as a verify-and-reframe
step, not a sort. The genuinely-unsorted path (osmosis output, hand-edited
fixtures) is the only scenario exercising the decode-merge path. Its
benchmark inputs and the overlap shapes they exercise are described with
the individual measurements in this file.

Optimization arc drafted 2026-04-23 in a sort plan note (retired 2026-07-13;
this is its durable record). All measurements plantasjen, NVMe->NVMe on one
ext4 partition (`/dev/nvme1n1p1`; the `target=hdd` label in `brokkr env` is
the cargo `target/` dir, not the sort scratch path).

#### Landed opportunities

- **#1 `copy_file_range` coalescing (commit `244c6ec`).** Transplanted the
  apply-changes drain coalescer: track an in-flight `(start, end)` range,
  extend on contiguous-in-input blobs, flush as one `write_raw_copy` on
  break. On already-sorted input the whole file collapses to a single CFR
  call. Europe (`740ed14f`): producer syscalls 522,168 -> 1,
  `sort_copy_range_coalesced` 522,167, `writer_pipeline_send_wait_ns` 35 s
  -> 2.65 us. **Wall did not move** (53.0 -> 56.3 s, single-sample) because
  the writer was already drain-limited by ext4 in-kernel CFR bandwidth -
  the coalescer shifts time from `SORT_WRITE_LOOP` to `SORT_FLUSH` without
  shortening either thread's real work. Useful for any future change that
  unpins the writer.

- **#4 `HeaderWalker` pass 1 (commit `1f97fae`).** Migrated pass 1 from
  `FileReader` (BufReader + `fadvise(SEQUENTIAL)`) to `HeaderWalker` (pread
  + `fadvise(RANDOM)`). Splits hard on blob density:

  | scale | pass-1 disk read | pass-1 wall | total wall | verdict |
  |---|---|---|---|---|
  | europe (522k blobs) | ~34 GB -> 2.86 GB (-91%) | 16-18 s -> 27.4 s (+49%) | 56.3 -> 68.0 s (+21%) | regression |
  | planet (50k blobs) | 32 GB -> 674 MB (-98%) | 18.94 -> 6.73 s (-65%) | 135.1 -> 123.3 s (-9%) | win |

  Europe regresses because 522k serial QD=1 preads (~50 us NVMe
  random-read latency each) lose to BufReader's overlapped readahead;
  planet wins because at 50k blobs the walk is cheap AND the pass-2
  page-cache-thrashing shutdown cost (`SORT_PASS2_END`: 32,788 majflt /
  2.56 s, process pages evicted by the write loop) vanishes. **Production =
  planet, so the walker is a net win in the scenario that matters.** The
  cleanup-vanish is probabilistic (cache-state dependent): later planet
  runs on `68e1ba0` saw `SORT_PASS2_END` return at ~2 s / ~31k majflt.

- **#3 parallel overlap-rewrite in pass 2 (2026-04-24).** Overlap runs
  (kind-bounded, self-contained) parallelise cleanly via
  `overlap_runs.par_iter()` producing `Vec<OwnedBlock>` buffered before the
  serial write loop; zero-cost on already-sorted input
  (`overlap_runs.is_empty()` short-circuits). Predicted 1.5-3x on overlap
  work, unverified at the time (no unsorted input was configured then) and
  never measured against the serial sweep before it. Memory: buffered overlap
  output is uncapped; pathological unsorted input could approach input size
  (fix if it bites: bounded rayon pipeline + reorder buffer).
  **Superseded 2026-10-25** (measured afterwards, 2026-11-08, see
  reference/performance/sort.md "Sort across the blob-merge engine move on
  unsorted Denmark"): sort and `cat --dedupe` became one
  engine (`crates/lib/src/commands/blob_merge.rs`), whose overlap runs are swept on
  dedicated worker threads and stream their blocks to the write loop in run
  order (a bounded channel per run, an admission window of two runs per
  worker), so buffered overlap output is bounded and the write loop overlaps
  the sweeps. The `SORT_OVERLAP_PARALLEL_START`/`_END` markers went with
  the collect-then-write phase; `SORT_WRITE_LOOP` now spans the sweeps.
  A run is now one overlap component; it was a maximal stretch of adjacent
  rewrite blobs of one kind, so input whose every blob overlaps a
  neighbour (a file merged with itself) had at most one run per kind, so
  the old `par_iter` ran at most three jobs, each swept serially.
  Workers read the pass-2 source by position instead of opening the input
  once per run. On already-sorted input (no runs) nothing starts and the
  pass is the coalesced copy as before. Later (2026-10-26, unmeasured) the
  runs moved onto the ordered pool engine's streamed entry point
  (`ordered_pool::run_ordered_streams`): the write loop issues runs itself,
  so the dispatcher thread, the admission gate and the order channel went,
  with the same window and per-run depth, and pass 2 now records stall
  counters (see "Worker-pool unification" below).

#### Do-not-reattempt

- **Streaming `fadvise(DONTNEED)` on a BufReader walk ("M3").** Tried
  2026-04-24 on top of `1f97fae`: europe 53.8 s (-21% vs walker, cleanup
  majflt 35k -> 0) but planet **136.3 s (+11% vs walker)** because it reads
  the whole file and gives up the walker's pass-1 IO reduction (20 s
  BufReader vs 6.7 s walker on planet). Zero-sum across europe+planet;
  walker wins the tiebreaker on the production scale.
- **Parallel-writer CFR chunking.** Parked, <=1.18x (above).
- **Pipelined -> sequential decode conversion.** Off the table per the
  project-wide anti-conversion rule
  (`reference/pipelined-reader-paths.md`); sort uses direct pread per blob,
  correct for the two-pass shape.

The walk term behind the europe pass-1 regression, why batched exact
probes cannot flatten it, and the cold read-ahead the pass 1 walk is granted
on files of small blobs are in `reference/blob-density.md` "The walk term";
sort pass 1 on europe has not been re-measured since.

#### Correctness: intra-blob disorder (fixed 2026-07-11)

Blob-level permutation sort assumed every blob is internally sorted and
nothing checked it: a file whose blobs are internally unsorted but whose
blob `(min_id, max_id)` ranges do not overlap passed through byte-identical
and stamped `Sort.Type_then_ID` - silent corruption. Fixed by
`scan_block_ids_checked` (tracks intra-blob monotonicity during the min/max
scan), keyed on the header's `Sort.Type_then_ID` claim rather than
indexdata presence; any out-of-order blob is folded into pass 2's decode +
re-encode. Full ruling in CORRECTNESS.md; tests in `crates/cli/tests/cli_sort.rs`.

---

#### Planet writer-side floor (storage-stack bound, not software)

At planet the producer does one syscall and the writer does all the wall.
Buffered: ~116 s of in-kernel ext4 CFR at ~800 MB/s (92 GB / 114.9 s).
`--io-uring` (`7f6288c0`): ~111 s of userspace range reads into registered buffers plus WriteFixed at ~827 MB/s,
total 118.1 s (**-4%**) - but reintroduces the `SORT_PASS2_END` page-cache
thrash (25,478 majflt / 1.65 s) that buffered post-walker eliminated,
because uring reads payload bytes through the page cache while ext4
in-kernel CFR bypasses it. Buffered stays the default; `--io-uring` only
when 4% beats cache cleanliness. (The bypass explanation was this host's
reading at the time and does not hold for buffered ext4 in general: the
generic kernel copy splices through the page cache, and advice ahead of it
measured a large gain, "Read-ahead inside the passthrough copy" above.)

Both paths are single-thread-bound. An ext4 CFR concurrency probe
(`probe_ext4_cfr.py`, deleted after use) measured 1 vs 2 concurrent
`copy_file_range` on the same partition: 792 -> 931 MB/s aggregate
(466 MB/s per thread under contention) = **1.18x**, ~21 s theoretical
planet savings. The probe was optimistic (different inodes = less
contention than same-file-different-offset), so real parallel-writer
chunking scales <=1.18x. **#2 parallel-writer chunking parked**: days of
`parallel_writer.rs` restructuring for <18% wall. The ~800 MB/s ceiling is
an ext4-CFR characteristic, not pbfhogg code.

Planet hotpath (`e42b0c8c`) + alloc (2026-04-27 at `4fc8e35`, UUIDs
`d64932d2` / `26fb329e`): 115.4 s wall, **94% in the pool worker's
`copy_range_to_fd`** (unannotated; the pool's copy loop, since folded
into `write::copy_range::copy_range`) inside `writer.flush()`; main thread
Blocked 20% avg CPU waiting on the writer drain. No allocation pressure
(459 MB exclusive, all `blob_wire::parse`; net diff 78.6 MB). Nothing to
chase in software on this storage stack.

