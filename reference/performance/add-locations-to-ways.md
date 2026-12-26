# Add Locations To Ways

### PBF writing apart from the node store (bygg, 2026-12-26, against `7147bf95`)

What writes the PBF moved to `commands/altw`, and `commands/way_locations` keeps
the store alone, which the located export shares. Every way is now also checked for an ID.
`brokkr bench --rounds 6 embed-locations --index-type sparse`, against the change
committed locally as `df98b8d1`: Japan 3,804 ms to 3,613 ms, faster in 5 of 6, paired
-194 ms (invocation `b5496463`). Nothing in the change explains a gain, so none is
claimed. No cost.

### Sparse join in a module of its own (bygg, 2026-12-25, against `c9d72c52`)

The sparse join moved out of the command into `commands/way_locations`, which
export shares, and one routine now chooses its store. No loop changed.
`brokkr bench --rounds 6 embed-locations --index-type sparse`, against the
change committed locally: Japan 3,711 ms to 3,745 ms, faster in 3 of 6, paired
+23 ms (invocation `11189dd4`). No cost. Denmark says nothing (`3e7d3e25`): its
walls jumped between 0.8 s and 1.5 s on both arms.

### External at HEAD against November and against 2026-12-01, matched (bygg, 2026-12-09)

```sh
brokkr bench --rounds 2 --commit 53360af4 --commit 65e8ffa8 embed-locations --dataset planet --index-type external --fstrim yes
brokkr bench --rounds 2 --commit 6c86e50c --commit 65e8ffa8 embed-locations --dataset planet --index-type external --fstrim yes
```

The README campaigns read 294 s at 11.1 GiB (2026-11-09, `53360af4`)
and 317 to 321 s at 5.8 to 6.0 GiB (2026-12-09), which looked like a
wall paid for memory. Matched, every cell trimmed by the bench hook:

| Invocation | Arm | Round 1 | Round 2 | Peak anon |
|---|---|---:|---:|---:|
| `007f7371` | `53360af4` | 382.3 s `3f96d828` | 395 s `4f319cd1` | 9.6 GiB |
| `007f7371` | `65e8ffa8` | 319.6 s `029b5f79` | 308 s `1ce21839` | 5.6 GiB |
| `fa57dd49` | `6c86e50c` | 304 s `1a6fcbdb` | 318 s `7df52312` | - |
| `fa57dd49` | `65e8ffa8` | 311 s `9d37c8bb` | 311 s `c6c16181` | - |

HEAD is about 20 % faster than `53360af4` at a little over half the
peak, and level with `6c86e50c`. There is no trade: the November 294 s
and the 2026-12-01 272 s of the section "altw external run history with
the stored host trace" were their days' drive. Cross-day walls of this
command differ by tens of seconds on identical code; compare matched
pairs only.

### Walks without windows (bygg, 2026-12-07, against `087cadf9`)

The buffered header walks no longer read dense windows or advise `WILLNEED`
past them. Cold Germany `embed-locations --index-type sparse --cache cold
--rounds 4` against `912ec5ad`: 7,765 ms to 7,646 ms, paired -123 ms, faster
in 4 of 4 (invocation `0908aaa6`). See `read-pipeline.md`, "Header windows off
beside the helpers".

### Node rebuild from raw columns (bygg, 2026-12-04, against `1ebe0091`)

With untagged nodes dropped, both engines built every node of a blob as an
element, metadata included, and then kept about one in twenty. They now walk the
ID, coordinate and tag columns and build only the nodes they keep. The sparse
engine also fills its coordinate store from that walk, where it scanned the blob
for it first.

```sh
brokkr bench --rounds 4 --commit BASE --commit VARIANT embed-locations --dataset germany --variant indexed --index-type sparse
brokkr bench --rounds 4 --commit BASE --commit VARIANT embed-locations --dataset germany --variant indexed --index-type external
brokkr bench --rounds 4 --commit BASE --commit VARIANT embed-locations --dataset planet --variant indexed --index-type external --fstrim yes
```

| Cells | Median, base | Median, variant | Paired difference | Faster in | Invocation |
|---|---:|---:|---:|---:|---|
| Germany, sparse | 7.48 s | 7.18 s | -0.31 s | 4 of 4 | `b44dddef` |
| Germany, external, earlier variant | 14.19 s | 14.08 s | -0.03 s | 4 of 4 | `ee945356` |
| Planet, external | 282.3 s | 281.1 s | -1.5 s | 2 of 4 | `0b30a25a` |
| Planet, external, earlier variant | 293.8 s | 282.6 s | -13.1 s | 4 of 4 | `4adea311` |

The variants are earlier states of the commit that landed, and the invocations are the
lasting handle: `32bf0908` in the first and third rows, `4b22f2f6` in the others. What
landed after `32bf0908` is comments and documents.

- **Planet, external: less CPU, no settled wall gain.** Stage 4's work on node blobs after
  inflating them (`s4_nonway_assemble_ns`: validation, rebuild, claim check and flush)
  fell from 544 to 310 worker-seconds (548 to 315 in the earlier set). The phase that runs
  stages 3 and 4 took 128.7, 127.5, 126.1 and 129.6 s against 132.7, 121.4, 124.3 and
  123.1 s, in round order. The earlier set's base cells were slower, the first one also in
  stages 1 and 2, which the change does not touch.
- **Germany, external** is level. An earlier node filter for stage 4 (`94d5b059`,
  dropped in `5e98cf8c`) also halved this work, with no reliable wall gain on Europe.
  Stage 4's workers have since taken over compressing their own output.
- **No planet cell of the sparse engine** was run.

What the prototypes showed, as worker-seconds in the Germany sparse node walk
(`--hotpath`, single cells):

| Shape | Worker-seconds | Run |
|---|---:|---|
| Base: every node built | 26.6 | `986e07da` |
| Metadata decoded only for kept nodes | 25.9 | `eed3f78f` |
| No metadata at all, the bound on the row above (output not equal) | 20.5 | `f134cb22` |
| A shortcut for the tag run of an untagged node | 26.3 | `bedb6b43` |
| Column walk, coordinates scanned separately | 17.2 | `84f6618f` |
| Column walk that also fills the store | 20.1 | `7f02b1c0` |

The last row includes the store's coordinates, which every other row scans
separately. The node pass took 1.45 s without them and 1.36 s with them, against 1.74 s
at the base. Reusing the scan's coordinates for the rebuild was as fast (1.36 s,
`ff059b44`), but the rebuild then depended on two row orders agreeing, and
the all-node store sorts its rows. `altw_pass2_nonway_ms` now includes scaling every
coordinate for the store, so it does not compare with earlier runs.

Block validation is not the larger cost. The profile of the last row puts it at 2.9
worker-seconds beside the walk's 20.1, so a validator that also did the walk was not
tried. A blob with several faults can now report a different one first: a fault in the
block or in a kept node comes before a false range or count.

### External way bodies read and inflated twice, closed without a change (bygg, 2026-12-04, stored run `ea41f46b` at `6c86e50c`)

Stage 1 reads and inflates every way body to emit reference records, and stage 4
reads and inflates them again to write the output. The question was whether stage 1
could keep something stage 4 writes from. Nothing new was measured or built.

Planet, 272.1 s wall: the way bodies are 29.2 GB compressed, and stage 1 spent 108
summed worker-seconds inflating them. If stage 4 spends as much, that is about 4 s
spread over its 30 workers. This is a capacity estimate, not a bound on the wall
saving: stage 4's read and inflate counters mix way and node blobs.

- **Kept on scratch**, the bodies add writes and reads to a drive that already takes
  72.8 GB of requests and 112.9 GB of replies in the same run.
- **Kept in memory**, they do not fit a 30 GB host across stage 2, and a small budget
  covers only a fraction of them.
- Two earlier trials spooled way node IDs to scratch between two passes of stage 1 and
  were reverted, with Europe no faster (`44913a5a`; `e8d4f06f` and `b034dc52`).

Verdict: closed. The recorded run does not show enough exposed way reading or
inflating to pay for the added traffic.

### Sparse pass 0 on the header walk's stream (bygg, 2026-12-01, variant uncommitted against `c605f280`)

```sh
python3 scripts/evict_page_cache.py <input>   # cold cells only, before each
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --index-type sparse --inject-prepass yes
brokkr bench --iterations 1 embed-locations --dataset germany --index-type sparse --inject-prepass yes
```

A is `c605f280`: pass 0 completes the split walk, then reserves its sets
from the node claim and reads the way blobs. B reads them as the walk
publishes them (`stream_scan_blobs_raw`), its sets reserved from the
file's size in the stream's setup. `--inject-prepass` because plain
explicit sparse takes the eager all-node route on this host and has no
pass 0, and injection skips both route estimates, so pass 0's walk is the
run's first, cold. Indexed Germany.

| Order | Arm | Cache | Run | Wall |
|---|---|---|---|---:|
| 1 | A | cold | `fcfcbfe9` | 10460.5 ms |
| 2 | B | cold | `f7a53612` | 9910.7 ms |
| 3 | B | cold | `993cd6be` | 9864.4 ms |
| 4 | A | cold | `c40e6387` | 10323.4 ms |
| 5 | A | warm | `26307b17` | 10201.7 ms |
| 6 | B | warm | `b9cefbd8` | 10176.2 ms |
| 7 | A | warm | `f81e70bb` | 10175.1 ms |
| 8 | B | warm | `bfb85ac0` | 10228.2 ms |

Cold, B is 5% faster: pass 0's counters land at 1.54 s instead of 2.01 s
(`f7a53612` against `fcfcbfe9`), its way reads hidden behind the walk over
the way and relation tail, though it reads no node blob. Warm, neutral.
Both arms spill no ref and insert all 534,766,601; peak anonymous memory
5.146 GB against 5.160 GB. Under `--index-type auto` with a known budget
the route estimate walks the headers first, so pass 0's walk is warm
there and the gain is the warm row's. Landed.

### External id-bucket completion census, closed (bygg, 2026-11-30, `140fc785` plus a diagnostic)

The question was whether external stage 2 could join an id bucket
before Pass A finishes, overlapping stages 1 and 2. A throwaway
diagnostic recorded each bucket's last referencing way-blob ordinal,
and how many distinct buckets each way blob's refs reach. It ran on
indexed Germany, run `ac447ccb`, stopped at `EXTJOIN_S1_PASS_A_END`.

| Way-schedule prefix | Buckets with no later reference | Records in them |
|---|---:|---:|
| 10 to 99 % | 0 | 0 |
| 99.9 % | 1 | 19,483 |
| 100 % | 256 | 583,910,626 |

The earliest bucket's last reference is at 99.7 % of the schedule. Per
way blob, the refs reach 164 buckets at minimum, 252 at the median
and 256 at most. Any two groups of whole way blobs share at least 72
buckets.

Verdict: closed under the maintainer's rule that dense dependencies
end the item. Publishing whole buckets early buys nothing in the
current way order. The same density defeats a stage 2 to 3/4 reading,
where an output group is a run of way blobs: every way blob depends on
most partitions.

What the census does not settle:

- **Bounded table prebuild during Pass A.** `e07cac34` spent 11.7
  worker-s of node-side table build across 256 partitions, about 46
  worker-ms each. Six resident tables (the stage 2 worker cap) cover
  about 2.3 % of that work. The ideal is about 46 ms of wall, under
  0.4 % of the run. In practice it competes with a saturated Pass A for
  cores.
- **Partial joins of committed extents.** Six fixed tables could also
  join committed request prefixes, which is about 146 ms of ideal wall
  for one batch. Rotating tables with per-producer cursors cover more
  partitions, but they rebuild or spill the node side for each tail,
  and nearly every partition has a tail. Neither was priced.
- **Retiring extents at last use.** Extents and bytes that could be
  retired by last use were not counted. That would bear on peak
  scratch, the secondary goal.
- **Request partitions keyed by way range.** These would close early
  by construction, but each would revisit most of the node input.

Planet's Pass A ran 25 to 44 s, against 0.67 s on Germany, so any
bounded partial join has more room there.

### Uncompressed blocks carried as body segments (bygg, 2026-11-30, against `84e0160a`)

Uncompressed Germany output with `--direct-io` (default index type) ran
3,908 and 3,855 ms against the base's 4,167 and 4,354 ms, interleaved.
The writer's framing jobs no longer copy each block into a contiguous
frame (framing 2,235 ms to 28 ms summed). Cells and attribution are in
the [write-pipeline record](write-pipeline.md#uncompressed-bodies-carried-to-the-backend-bygg-2026-11-30-against-84e0160a).

### Signed-chunk owners for sparse pass 0 (bygg, 2026-11-30, against `fa7845ed`)

Two interleaved A (`--commit HEAD`, `fa7845ed`) / B (working tree)
pairs per dataset, with `--iterations 1 embed-locations --variant indexed
--index-type sparse --inject-prepass yes`. Denmark uses `--snapshot
scattered-refs`. Wall is child time and pass 0 is its START/END span.
Times are in milliseconds. Owner insertion and waits sum elapsed time
across the threads involved. Queue bytes are the peak aggregate capacity of
reference vectors in the queues, excluding producer and consumer buffers
and queue metadata. Peak anon is the maximum sampled child value in KiB.

| Dataset | Cell | Run | Wall | Pass 0 | Serial union | Owner insert | Queue bytes | Queue send wait | Peak anon |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| Scattered refs | A1 | `c781a1d1c5994037ad3ace38fd257a0c` | 265.4 | 122.9 | 93 | - | - | - | 604,616 |
| Scattered refs | B1 | `2a282e358dde46fe94b688b2c66eddc8` | 185.7 | 60.7 | - | 171 | 1,179,648 | 667.7 | 578,584 |
| Scattered refs | A2 | `28360d9adf99492680e5237734ca8b4d` | 255.7 | 115.7 | 93 | - | - | - | 617,416 |
| Scattered refs | B2 | `fde35d2aa7ba4ecc94c18c6f7e048deb` | 196.6 | 56.9 | - | 156 | 1,212,416 | 620.2 | 605,412 |
| Japan | A1 | `cdb47852764843be8cf4caf8510dfac7` | 5,217.7 | 1,141.9 | 0 | - | - | - | 4,055,548 |
| Japan | B1 | `2032867a2aec49bc9eb2d2f0cc5e6f89` | 4,572.5 | 450.1 | - | 0 | 0 | 0 | 4,069,132 |
| Japan | A2 | `d50d9bf7413740e1a9e82b62019731a4` | 4,533.0 | 442.1 | 0 | - | - | - | 4,056,116 |
| Japan | B2 | `b2adf994a31a475389aaf09a489391a0` | 4,591.4 | 466.8 | - | 0 | 0 | 0 | 4,088,844 |

Kept. The scattered fixture spills 12,582,912 out of 16,777,216 refs.
Both pairs halve pass 0 and cut child wall by 30.0% and 23.1% (26.6%
at the medians). Eight owners receive admitted refs in at most eight
queued batches of up to 4,096 IDs each per owner, a 2 MiB payload cap.
Only the owner of a signed chunk counts repeated refs in that chunk.
After the owners settle, the final sets take the disjoint chunk
allocations whole. Both sets still have 65 dense chunks each, or 260 MiB
of bitmap capacity per set before directories. Both B cells match A's
83,200 shared IDs and 57,209,043 output bytes. The owner insertion
timers together exceed the serial time, but overlap one another and
the decode. Full queues cost about 11 producer threads' worth of wait
averaged over pass 0. With two samples per B cell and three per A cell,
the anon peaks give only a coarse comparison.

Japan kept all 322,807,555 refs on the atomic path. Its first baseline
read about 1.42 GiB during the 699 ms schedule walk. The other walks took
21-22 ms, so use the warm pair for the control. In that pair pass 0 took
25 ms longer and wall was 1.3% longer, within whole-command noise. Both
arms wrote 2,650,286,154 bytes and found 19,408,570 shared IDs.

`brokkr check` passed tier 1 across seven sweeps (18,511 tests passed).
The targeted owner test passed with cross-producer repeats at both signed
extremes and numeric ranks spanning negative IDs, zero and positive IDs.
The sparse verifier passed against osmium on primary Denmark
(`1796010505-335-3cb3a0ef10ae4388`) and `scattered-refs`
(`1796010512-211-72c71baa3ca63291`). Both passed inline coordinate
agreement at 1e-7 degrees with injection off.

Separate `brokkr run pbfhogg` pairs with `--index-type sparse
--inject-prepass` matched `fa7845ed` byte for byte and reported zero
missing locations on all three inputs.

| Input | Output bytes | SHA-256 |
|---|---:|---|
| Denmark `scattered-refs` | 57,209,043 | `76f957e5e3ceeb8e1fb717de652822be660e90737fcd7640c9dc1eafe972777c` |
| Primary Denmark | 531,544,046 | `587f92e1e2ec25ba6fd08cb1c8ac5265ae59c671379fa8e3352c14f81bb5351d` |
| Japan | 2,650,286,154 | `ad410b228c3f880427f7e7621f426b9d10cef79cf71cca2019269d6e332c09de` |

### Compact external reply frames (bygg, 2026-11-30, against `1070c8d8`)

Indexed Germany, `embed-locations --dataset germany --variant indexed
--index-type external`, interleaved A (`--commit HEAD`, `1070c8d8`) and
B (working tree) with `--iterations 1`. Stage times are START/END spans.
Stages 3 and 4 share the streaming span. Total scratch writes include
requests, replies, encoded coordinate files and both refcount sidecars.
Peak anon is the maximum sampled over the child.

| Cell | Run | Wall (s) | Metadata (s) | Stage 1 (s) | Stage 2 (s) | Stages 3/4 (s) | Reply bytes each way | Total scratch writes (bytes) | Peak anon (KiB) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A1 | `f3caeb46cee54962917cb66da23ffb06` | 15.244 | 1.262 | 0.991 | 7.171 | 5.700 | 7,006,927,512 | 12,423,222,034 | 2,671,372 |
| B1 | `16ae8660239b4c048ea88441bb877e76` | 13.728 | 0.034 | 0.905 | 7.015 | 5.656 | 5,359,511,024 | 10,776,238,603 | 2,664,900 |
| A2 | `100b2fbe28694a199570efabab31d14f` | 13.749 | 0.033 | 0.900 | 6.997 | 5.704 | 7,006,927,512 | 12,422,908,857 | 2,601,948 |
| B2 | `1fe7950492184dbc8588ef84e114f3a2` | 13.976 | 0.035 | 0.902 | 7.294 | 5.634 | 5,359,510,310 | 10,775,782,275 | 2,734,840 |

Kept for scratch. Both B cells saved 1.647 GB of replies in each
direction (23.5%), close to the 24% reply-only shadow estimate.
Total scratch writes fell 13.3% in both pairs. Summing requests,
replies and sidecars bounds their stage 2 scratch overlap at
10.448 GB in A and 8.800 GB in B. The free-space estimate stayed
13,446,983,758 bytes in every cell because the reply format can always
fall back within the fixed-record bound. Every cell produced
5,485,790,670 output bytes and retained 58 whole-blob buckets.

A1 read 2,195,324 KiB during the metadata scan. The other scans took
33-35 ms. In the warm pair, B wall was 1.7% longer. Stage 2's checked
finish took 241 ms longer, with 286 ms more in sync and 45 ms less in
cache eviction. Its workers took 16 ms longer. Streaming saved 70 ms:
the counters recorded 1.10 fewer worker-s reading reply files and
0.39 more worker-s decoding and scattering. All four anon peaks
occurred during stage 4 sends. Peak fell 6,472 KiB in the first pair
and rose 132,892 KiB in the warm pair. The maximum stage 3 worker
buffer counter rose from 37,542,972 to 38,113,216 bytes, including
the duplicate-slot bitmap.

Two candidate attempts ended before launching a benchmark child.
`fb2c02d04c064aaa90b8b863494dd7cf` found a type inference error.
`c57036d47dd146a49f4dec2cfc88cfb8` failed Brokkr's fresh-artifact probe
after source edits during the build. The table uses the successful rerun.

`brokkr check` passed the tier 1 profile across seven sweeps with
18,501 tests passed. Indexed Denmark verification passed in
`--mode all` (`1796008153-294-19623ab9ec3ac6d2`), including both
osmium comparisons and sparse/external full-record parity.
Separate full-file `cmp` runs against `1070c8d8` matched Denmark's
523,430,109-byte default external output and 531,544,046-byte
`--inject-prepass` output. The SHA-256 values were
`f33d62f8145586865c08bc02179d64abc451d7adc360b2c1ce5eadc6bf332be9`
and `587f92e1e2ec25ba6fd08cb1c8ac5265ae59c671379fa8e3352c14f81bb5351d`,
respectively.

### Compact external request frames (bygg, 2026-11-30, against `68ebf4d8`)

Indexed Germany, `embed-locations --dataset germany --variant indexed
--index-type external`, interleaved with `--iterations 1`. A is HEAD
`68ebf4d8` and B is the working tree on that commit. Times are child wall
and START/END spans. Stages 3 and 4 share the streaming span.
Scratch is logical bytes written across the request, slot, coordinate
payload and refcount files. Peak anon is the maximum sampled over the
child.

| Cell | Run | Wall (s) | Metadata (s) | Stage 1 (s) | Stage 2 (s) | Stages 3/4 (s) | Requests (bytes) | Total scratch (bytes) | Peak anon (KiB) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A1 | `8c3575bd` | 15.180 | 1.257 | 1.086 | 7.013 | 5.710 | 4,671,285,008 | 13,723,539,993 | 2,703,144 |
| B1 | `7e9254cf` | 13.901 | 0.033 | 0.893 | 7.190 | 5.669 | 3,370,869,174 | 12,423,449,271 | 2,760,716 |
| A2 | `34811851` | 13.778 | 0.032 | 0.915 | 6.971 | 5.747 | 4,671,285,008 | 13,723,522,443 | 2,823,132 |
| B2 | `32a26044` | 13.814 | 0.032 | 0.908 | 7.020 | 5.732 | 3,370,871,994 | 12,423,541,101 | 2,717,340 |

Kept for scratch. The candidate wrote and read back 1.30 GB fewer request
bytes (27.8%), saving 9.5% of total scratch writes in both pairs. About
81.46 million of 583.91 million occurrences used a back-reference
(14.0%). The earlier sample's 17.7% counted every duplicate across the
full way-blob/bucket fragment. Boundaries and cache collisions reduce
reuse. Stage 2 wrote 7,006,927,512 reply bytes in every cell. Stage 3 wrote
about 1.976 GB of coordinate payloads, with small variation in which
buckets received the memory allowance. The free-space precheck budget
was 13,446,983,758 bytes in every cell, after the requests were already
written. All cells produced 5,485,790,670 output bytes.

The first A cell read 2.17 million KiB during the metadata scan while the
other three scans were warm. The warm pair had a 6 ms Pass A increase
(0.669 to 0.675 s) and a 49 ms stage 2 increase, including 26 ms more
slot writeback time. Summed request scan time was 24.69 versus 24.67
worker-s. Warm child wall differed by 0.27% and peak anon fell 3.7%. In the
first pair peak anon rose 2.1%. Germany resolved the scratch savings
directly, so the trial used no Europe cells.

`brokkr check` passed the tier 1 profile across seven sweeps, with
18,477 tests passed. Denmark verification passed in `--mode all`
(`1796001219-294-9ea24804f7b3d024`), including sparse/external parity
and osmium's per-coordinate comparison. A separate HEAD/candidate
`cmp` of the indexed Denmark external outputs matched all 523,430,109
bytes. Their SHA-256 was
`f33d62f8145586865c08bc02179d64abc451d7adc360b2c1ce5eadc6bf332be9`.

### Sparse injected pass 0 reservation (bygg, 2026-11-29, `63e614d9`)

```sh
brokkr bench --iterations 1 embed-locations --dataset japan --variant indexed --index-type sparse --inject-prepass yes
brokkr sidecar 6e29eb8e --counters --grep altw_pass0 --human
brokkr sidecar 8f493a7f --counters --grep altw_pass0 --human
```

Japan's indexed input was 2,389,279,789 bytes. At four IDs per input byte
per set, the two atomic reservations stopped at ID 9,557,119,156 before
chunk rounding. Both overflowed into serial sets. Six IDs per byte per
set is the smallest integer rate covering the node blobs' claimed maximum
of 13,599,471,502. It leaves the plain sparse rate at eight IDs per byte
for its single set.

| Run | Child wall | Pass 0 | Serial union | Spilled refs | Pass 0 peak anon | Run peak anon |
|---|---:|---:|---:|---:|---:|---:|
| `2211385f`, clean baseline with cold input | 5.671 s | 1,291 ms | 609 ms | 97,352,338 | 3,101,112 KiB | 4,180,612 KiB |
| `6e29eb8e`, baseline with footprint probes | 5.204 s | 746 ms | 592 ms | 97,352,338 | 3,085,796 KiB | 4,113,512 KiB |
| `8f493a7f`, wider reservation with footprint probes | 4.820 s | 440 ms | <1 ms | 0 | 3,005,400 KiB | 4,193,856 KiB |

Pass 0 wall is from `brokkr sidecar RUN --durations --human`.
Pass 0 anonymous peaks are from the sampled segments inside that span
in `brokkr sidecar RUN --human`. The first cell read about 1.52 GB from
disk during Pass 0. The two probe cells had zero sampled device reads in
that phase. All three walked 322,807,555 refs and found 19,408,570 shared
node IDs. Worker insertion rose from 3.95 to 5.23 worker-seconds between
the warm probes as workers inserted the refs that used to spill.

| Bitmap capacity after pass 0 | Four IDs/byte per set | Six IDs/byte per set |
|---|---:|---:|
| Referenced nodes | 1,698,715,920 B | 1,698,709,360 B |
| Shared nodes | 1,673,554,704 B | 1,698,709,360 B |
| Combined | 3,372,270,624 B | 3,397,418,720 B |

The baseline separately built 508 MB of referenced and 482 MB of shared
storage in the serial spill sets, and moved their chunks into the final
sets. The wider reservation grew combined bitmap capacity by 25.15 MB,
almost all in the shared set. It materializes 4 MiB chunks on first write,
while the serial sets can keep sparsely populated chunks as arrays. The
bitmap-byte ceiling of the untrusted claim's two reserved ranges rises from
the input size to 1.5 times that size, plus chunk rounding. Negative refs
and refs beyond the reserved chunks still use the serial path. The probes
were temporary.

#### Matched whole-command comparison

```sh
brokkr test pass0_prepass_reserves_both_sets_and_spills_outside_the_cap --sweep all
brokkr test -p pbfhogg-cli backend_parity_inject_prepass --sweep all
brokkr check
brokkr run --with pbfhogg pbfhogg-verify -- add-locations-to-ways --dataset denmark --mode sparse
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset japan --variant indexed --index-type sparse --inject-prepass yes
brokkr bench --iterations 1 embed-locations --dataset japan --variant indexed --index-type sparse --inject-prepass yes
```

The bench commands ran in A/B/A/B order, with A at `63e614d9` and B on
the working tree without the probes. Each cell was preceded by reading
the full indexed Japan input into cache. Sidecar Pass 0 reads were at most
128 KiB in A1 and zero in the other cells.

| Cell | Run | Child wall | Pass 0 | Serial union | Pass 0 peak anon | Run peak anon |
|---|---|---:|---:|---:|---:|---:|
| A1 | `a1ec7b49` | 5.146 s | 793 ms | 632 ms | 3,093,904 KiB | 4,199,976 KiB |
| B1 | `474b19cd` | 4.833 s | 439 ms | <1 ms | 3,012,848 KiB | 4,206,672 KiB |
| A2 | `e679ff2b` | 5.149 s | 752 ms | 602 ms | 3,090,220 KiB | 4,178,944 KiB |
| B2 | `610b47f9` | 4.779 s | 438 ms | <1 ms | 3,011,348 KiB | 4,164,136 KiB |

Kept. The pairs improved wall by 6.1% and 7.2%, with the median down 6.6%.
The 314-354 ms Pass 0 reduction explains most of the wall gain. Both B
cells eliminated the 97,352,338 spills and peak anonymous memory across
the full command stayed near 4.0 GiB. All four runs produced
2,650,286,154 output bytes and identical element and missing-location
counts. The boundary and injected-extension parity tests passed. `brokkr
check` passed all sweeps (`1795923875419-2`). Denmark sparse ALTW with
injection off passed osmium and location agreement in verify run
`1795924039-175-9b7ce22dba605d64`. The injected extensions are covered
by the sparse/external parity test.

### Scattered signed IDs in sparse pass 0 (bygg, 2026-11-29, against `1129fda0`)

The synthetic `denmark/scattered-refs` snapshot is 39,132,752 bytes
(`7d80572342bb0a6440e1493fe393e598`). It holds 83,200 nodes and 16,384
ways of 1,024 refs each. One positive chunk is within the atomic
reservation. The other 64 chunks are scattered across both signs, with
1,280 distinct IDs over 16 of the 64 bitmap pages in each chunk.
Every ID repeats. The 256-element repack cap gives pass 0 64 way blobs.

```sh
mkdir -p data/bench-tmp/scattered-altw
set -o pipefail
python3 scripts/make_scattered_altw_fixture.py | osmium cat -F opl -f pbf --output-header=sorting=Type_then_ID -o data/bench-tmp/scattered-altw/raw.osm.pbf -
brokkr run --features linux-direct-io,linux-io-uring pbfhogg -- repack data/bench-tmp/scattered-altw/raw.osm.pbf --force --elements-per-blob 256 -o data/bench-tmp/scattered-altw/indexed.osm.pbf
brokkr run --with pbfhogg --with-features linux-direct-io,linux-io-uring pbfhogg-datasets -- promote denmark data/bench-tmp/scattered-altw/indexed.osm.pbf --producer repack --as-snapshot scattered-refs
brokkr bench --dry-run embed-locations --dataset denmark --snapshot scattered-refs --variant indexed --index-type sparse --inject-prepass yes
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset denmark --snapshot scattered-refs --variant indexed --index-type sparse --inject-prepass yes
brokkr bench --iterations 1 embed-locations --dataset denmark --snapshot scattered-refs --variant indexed --index-type sparse --inject-prepass yes
```

The last two commands ran twice in A/B order. A uses current 4 MiB
bitmap promotion. B promotes uncovered chunks to existing lazy 64 KiB
bitmap pages for both injected-prepass sets. The serial spill consumer
uses the existing atomic page insertion. The worker reservation is the
same in both arms. Pass 0 is the paired marker span.
Worker insert time is summed across workers and includes both atomic
inserts and routing uncovered refs into result vectors.

| Pair / arm | Run | Child wall | Pass 0 | Serial union | Worker insert | Sampled peak anon |
|---|---|---:|---:|---:|---:|---:|
| 1 A | `1ece1872` | 259.9 ms | 117 ms | 98 ms | 308 ms | 610 MiB |
| 1 B | `6cc639fb` | 305.4 ms | 179 ms | 167 ms | 306 ms | 269 MiB |
| 2 A | `2366100a` | 256.5 ms | 119 ms | 100 ms | 295 ms | 622 MiB |
| 2 B | `531e6119` | 324.9 ms | 170 ms | 159 ms | 288 ms | 418 MiB |

All four cells admitted 16,777,216 refs. Workers inserted 4,194,304
into the reservation and passed 12,582,912 to serial union, about
101 MB of logical spill IDs across the worker results. Each of the
referenced and shared sets held 83,200 IDs in 65 chunks. In A the 65
dense bitmaps account for 260 MiB per set before directories. B
measured 71,421,712 bytes per unranked set, including directories,
about 136 MiB combined. The sparse coordinate store was 665,600 bytes
in both arms. The short runs provided only three or four RSS samples.
Both pairs show the regression in pass 0 even though the rest of the
pipeline varied.

Dense promotion stayed in the serial spill union. The tested paged
path saved about 74% of set capacity and increased whole-command wall
17.5% and 26.7%. The serial union on A is 38-39% of total wall on this
fixture. The later [signed-chunk owner trial](#signed-chunk-owners-for-sparse-pass-0-bygg-2026-11-30-against-fa7845ed)
kept dense promotion and parallelized the spill union.

The fixture passed full signed ID, reference, and indexdata checks.
`brokkr check` passed on the paged trial, including signed membership
and numeric ranks after merging the spill sets. The two injected outputs
matched byte for byte and reported zero missing locations. Their SHA-256
was `76f957e5e3ceeb8e1fb717de652822be660e90737fcd7640c9dc1eafe972777c`.
The sparse verifier passed on the same fixture with injection off
(`1795939685-117-cdda2db2211b22ca`). Every inline coordinate matched
osmium at 1e-7 degrees.

```sh
scatter_pbf=data/denmark-scattered-refs-indexed-7d80572342bb0a6440e1493fe393e598.osm.pbf
brokkr run --features linux-direct-io,linux-io-uring pbfhogg -- check "$scatter_pbf" --ids --full --refs --index
brokkr run --commit HEAD --features linux-direct-io,linux-io-uring pbfhogg -- add-locations-to-ways "$scatter_pbf" --index-type sparse --inject-prepass -o data/bench-tmp/scattered-altw/dense-located.osm.pbf
brokkr run --features linux-direct-io,linux-io-uring pbfhogg -- add-locations-to-ways "$scatter_pbf" --index-type sparse --inject-prepass -o data/bench-tmp/scattered-altw/paged-located.osm.pbf
cmp data/bench-tmp/scattered-altw/dense-located.osm.pbf data/bench-tmp/scattered-altw/paged-located.osm.pbf
brokkr run pbfhogg-verify -- add-locations-to-ways --dataset denmark --snapshot scattered-refs --mode sparse --pbfhogg /home/folk/Programs/pbfhogg/.brokkr/artifacts/bc3fbfceee538be87804f8a5b7b25533/pbfhogg
```

### Sparse pass 2 rank and coordinate loads (bygg, 2026-11-29, `a441cd21`)

```sh
brokkr bench --iterations 1 embed-locations --dataset japan --variant indexed --index-type sparse --inject-prepass yes
brokkr bench --iterations 1 --hotpath embed-locations --dataset japan --variant indexed --index-type sparse --inject-prepass yes
```

| Run | Wall | Pass 0 | Relation scan | Pass 2 |
|---|---:|---:|---:|---:|
| `0c718e76`, clean | 5.657 s | 1.300 s | 49 ms | 2.894 s |
| `ca0bf1ee`, temporary timing probe | 5.147 s | 0.750 s | 46 ms | 2.943 s |
| `28f34029`, split by locality with capped timer samples | 5.207 s | 0.787 s | 45 ms | 2.963 s |

The hotpath command ran once for each probe. `brokkr results` and
`brokkr sidecar` counters, paired durations, markers and samples supply
the totals and phase cuts. All three cells reported
`altw_sparse_all_nodes=0`, used a 2,393,252,176-byte mapped coordinate
store and wrote 2,650,286,154 output bytes. Pass 0 in the clean cell
read 2.38 GB from disk during the sampled interval. Both later cells
had zero sampled Pass 0 reads and gained their wall time there.

In the clean Pass 2, anonymous RSS peaked at 4,137,872 KiB (3.95 GiB),
and file RSS at 2,346,136 KiB (2.24 GiB) including the mapped store.
Major faults stayed at 14,735 across the samples. Physical process
reads rose by 52 KiB, with `MADV_RANDOM` applied. The resident way pass
averaged 27.7 busy cores. The union of its blocked result-send spans
covered 2.39 s, and the writer did 84.65 worker-seconds of compression
across both output passes. Rank work and the writer overlap.

The probes sampled 691,183 of 353,908,450 refs and 83,792 of 42,903,021
ways, varying the offset by blob. An empty timer was sampled alongside
each cohort. The uncapped run extrapolated 8.94 worker-seconds of rank
work. Its empty clocks averaged 37 ns per ref sample and 69 ns per way
sample, and timing outliers obscured the shorter intervals. The second
probe capped each sample at 1 microsecond for the resident cost estimate.
Its empty clocks both averaged about 21 ns. The table subtracts the
corresponding clock cost before scaling.

| Work in the way rewrite | Estimated worker-seconds | Equivalent at 27.7 cores |
|---|---:|---:|
| Rank and membership | 4.43 | 160 ms |
| Load and unpack coordinate slot | 2.76 | 100 ms |
| Shared-node membership and pin bit update | 3.38 | 122 ms |
| Pin bitmap setup, tally and field emission | 0.75 | 27 ms |
| Relation member-way lookup and flag push | 0.15 | 5 ms |

Of the sampled adjacent refs, 77.6% shared a 512-key rank block and
69.1% shared a 64-bit word. The rank terms for those hits were 2.43 and
2.15 worker-seconds respectively, or 88 and 78 ms at the clean core
rate. Those figures assume eliminating the hit work in full. A cache
still needs a lookup and fill path, and even the entire rank budget is
only 2.8% of clean command wall. Close both the local rank-cache and
larger interleaved-prefix proposals for this resident workload. The
earlier Europe fault measurements show how sensitive a nonresident
store is to page traffic. [Europe page-fault record](#sparse-madv_random-on-the-coord-store-europe-plantasjen-2026-07-16-commit-25cb0df).

The temporary probes were removed.

### Memory terms before ALTW routing (bygg, 2026-11-29, `fec02d8c`)

```sh
brokkr sidecar e546563d --human
brokkr sidecar 0424426e --human
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type sparse
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type sparse --inject-prepass yes
```

The three Germany cells used temporary capacity counters on `fec02d8c`.
Sidecar `--counters`, `--markers` and `--samples` give the allocation
terms and phase peaks. The caller reported 30.71 to 31.03 GB available.
Capacity measurements and RSS miss allocator overhead and untouched
pages in different ways, and process RSS excludes unmapped page cache.

| Forced route | Run | Wall | Coordinate store | Peak anonymous RSS |
|---|---|---:|---|---:|
| Sparse, eager all-node | `b766f630` | 7.76 s | 3.434 GB anonymous pairs | 7.45 GB |
| External, default | `17f2ce98` | 14.96 s | partitioned scratch | 2.90 GB |
| Sparse, reference-selected with prepass | `5538073d` | 9.10 s | 3.319 GB file-backed mmap | 5.27 GB |

The injected cell needs a second ID set and changes the work and output,
so its wall is descriptive. The comparable historical default sparse
cells at `31d469b5` were `e546563d` (reference-selected) and `0424426e`
(eager trial). They used the same respective coordinate stores as above
and peaked at 3,365,332 and 7,288,728 KiB anonymous (3.45 and 7.46 GB).

The eager index used 2.332 GB of keys and 4.28 MB of finished metadata
in addition to its pairs, for 5.770 GB total. The pre-route guard can
price eight coordinate bytes per indexed node, at most eight more for
keys, and a per-blob metadata bound. Here those terms total 6.878 GB,
including at most 9.87 MB of metadata. The existing 35% test on the
coordinate pairs is tighter than the 80% test on that total for this file.
At the measured budget auto predicts eager for the default run and
reference-selected sparse for prepass, which disables eager. With the
same headers, the current rule predicts the default external route when
known available memory lies above 3 GiB and below 7.51 GB, then
reference-selected sparse until about 13.03 GB, then eager sparse.
An unknown budget or one at or below 3 GiB keeps reference-selected
sparse, without a header estimate walk. These thresholds come from the
routing arithmetic and the measured cells ran at the host's usual budget.

For reference-selected sparse, header node count prices 3.434 GB of
coordinate slots, 115 MB above the exact 414,849,582 distinct refs times
eight bytes. From the file length, highest claimed ID and prepass flag,
the reservation rule predicts the atomic directory's limit. Here each
set reserved through ID 13,596,564,006, covering 406 lazy 4 MiB chunks.
The reference set and the shared set both touched all 406 and each held
1.703 GB, even though the shared set held only 101,068,737 IDs (24% as
many). The main set's rank index brings its estimated allocation to
1.809 GB. No refs spilled in this run. Before decoding ways, neither
the reservation limit nor the indexed node count gives the occupied
chunks, spill footprint or exact mmap size. The post-pass recheck has
that information, including the actual shape of the positive and negative
sets. The existing recheck bills the negative families separately.

External's stage 1 peak was 2.896 GB. Its 30 CPU-limited workers each
opened 256 shard writers with 256 KiB buffers, a capacity term of
2.013 GB calculable from concurrency. The descriptor budget can lower
that worker count. Stage 2 peaked at 2.102 GB anonymous. Its default
coordinate tables have a 512 MiB per-worker cap on six workers here.
The largest recorded worker scratch, including table, read buffers and
slot buffers, was 200.3 MB. The biggest ID bucket held 10,340,242
requests, 4.5 times the mean. The default path streams those requests.
The sorted injected-prepass path loads a bucket's records and would
need that maximum for a tighter prediction. It was outside this
external cell.

The external streaming peak was 2.220 GB. Stage 3 used four workers
and 256 slot buckets over 583,910,626 refs. The widest bucket held
2,281,126 slots. Its logical scatter and bounded read scratch need
`8 * 2,281,126 + 1,048,572` bytes, or 19.30 MB. The largest reported
worker capacity was 37,542,972 bytes, exactly twice the regular bucket's
scatter bytes plus the read buffer. That is consistent with the vector
doubling when reused for the last bucket, which is just 226 slots larger.
Stage 1 still set the peak. Bucket width, straddler buffers and the
ID-bucket request maximum depend on the distribution of the decoded way
refs. Page cache and the writer's concurrent allocations are separate
from these per-stage terms.

Close using header node count or the pass 0 reservation as a complete
anonymous memory model. Retain the eager guard and unknown-budget
behavior. Defer changes to the route boundary until matched inputs put
both backends near a known budget with the same flags. A first candidate
is the post-pass-0 recheck, where occupied positive and shared chunks
can be charged and compared with an external bound using bounded tallies
of the way workload. The temporary counters were removed.

#### Fixed-resource route boundary on Germany (bygg, 2026-11-29, `29ff24a1`)

The probe enabled the CLI's existing fixed-resource test hook and added
the reference set's allocated chunk count and ranked byte estimate. It
left the input, compression, output flags and routing rules identical for
all cells. The values model available memory for the route and do not cap
the process or operating-system page cache.

```sh
PBFHOGG_TEST_RESOURCES=32:7400000000 brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type auto --verbose yes
PBFHOGG_TEST_RESOURCES=32:7600000000 brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type auto --verbose yes
PBFHOGG_TEST_RESOURCES=32:13200000000 brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type auto --verbose yes
```

| Modeled available | Run | Chosen route | Wall | Peak anonymous |
|---|---|---|---:|---:|
| 7.4 GB | `3fc02d5b` | External | 15.493 s | 2.68 GB |
| 7.6 GB | `be9bf151` | Referenced sparse | 7.997 s | 3.01 GB |
| 13.2 GB | `2c592a74` | All-node sparse | 7.336 s | 7.34 GB |

All cells wrote 5,485,790,670 bytes and reported zero missing locations.
External wrote 7,680 ID shard files across 30 workers and 2.55 GB of
worker coordinate scratch. Stage 2 took 7.954 s. The largest ID bucket
held 10,340,242 requests and the largest slot bucket had 2,281,126 slots.
At 7.6 GB the 563 ms Pass 0 found 414,849,582 referenced IDs. Its 406
occupied chunks priced at 1,809,399,120 bytes with rank. The exact
file-backed store was 3,318,796,656 bytes, and the negative charge was
zero. The all-node route skipped Pass 0 and held 3,433,835,272 bytes of
coordinate pairs, as predicted by the indexed count.

The routes and their footprints are consistent with the previous model.
The observed peaks plus the referenced sparse mmap fit the respective
modeled amounts. Neither route shows a common unmet budget on this
fixture. The times describe the actual unconstrained host and cannot
measure memory-pressure effects near the cutoffs. Defer a hybrid until
a capped or naturally constrained input exposes a gap and its partition
histogram prices material resident savings. The probes were removed.

### External node output budget (bygg, 2026-11-29, `6c6bfacc`)

```sh
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type external
brokkr results 2933ab09
brokkr sidecar 2933ab09 --markers
brokkr sidecar 2933ab09 --durations --human
brokkr sidecar 2933ab09 --counters --human
brokkr sidecar 2933ab09 --samples --range 8.199..9.828
brokkr sidecar 679383ce --counters --human
```

Germany `2933ab09` on the `6c6bfacc` working tree used temporary timers
for node input and writer compression by indexdata kind. The run took
14.64 s, including 7.20 s in stage 2 and 6.35 s streaming. Stage 4
read all 53,654 node blobs because they lacked tagdata. It retained
21.27 million of 429.23 million nodes (5.0%).

| Work during streaming | Summed worker time |
|---|---:|
| Stage 4 node pread (2.66 GB of compressed payloads) | 0.46 s |
| Stage 4 node inflate (6.27 GB expanded) | 9.54 s |
| Node parse, filter, validation and rebuild | 34.21 s |
| Node output size checks and cuts | 0.013 s |
| Writer node compression | 14.74 s |
| Writer way compression | 133.17 s |

The stage 4 consumer handed off the last node 1.63 s into streaming.
Stage 3 had published the first way blob's coordinates at 35 ms and
continued producing until about 3.92 s. Across process samples inside
the node prefix the process averaged 30.9 cores. Removing all node pread
and inflate work amounts to about 0.32 s (2.2% of command wall) at that
rate. This estimates the cost if every such read and inflate can be
reused. The 1.63 s prefix also includes work that must still run, and
overlaps stage 3, so it does not predict the wall gain from moving it.

Stage 2 averaged 5.3 busy cores. Overlapping assembly and compression
alone would require the equivalent of 6.8 additional workers running
throughout its 7.20 s window, before queueing and output I/O. Early
output would hand 951 MB of rebuilt blocks to the writer and produce
644 MB of framed nodes while the join is reading and writing scratch.
Stage 2 read node blobs 53,909 times, including 510 visits to straddlers,
so it cannot use a successful read as an unconditional output assignment.

Defer the independent encoder to a trial with byte-bounded admission,
one owner per output blob across key partitions, and a fallback for
retained blobs that stage 2 does not reach. The ordered staging output
would have to drain during the join, preserve claim checks and error
precedence, and publish only after all phases succeed. Measure the
overlap with concurrent scratch I/O and with tagdata that lets stage 4
skip whole blobs.
The [capped-worker trial](#external-node-output-from-stage-2-refused-bygg-baseline-5973bfc4)
added 53.4 s in stage 2 to save 14.8 s of streaming in the recorded
default planet split.

Close independent forwarding for keep-all on this evidence. With no
node rebuild or compression to move, the earlier Germany split
(`b7353670`) measured 292 ms of node reads and allocation, and the
corrected counter on `679383ce` measured 328 ms including relations,
2.2% of total wall. The earlier planet keep-all forwarding was neutral.
The temporary timers were removed.

### External per-event timer correction (bygg, 2026-11-29, `f0e917df`)

```sh
brokkr check
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external --keep-untagged-nodes yes
brokkr results 679383ce
brokkr sidecar 679383ce --counters --human
brokkr sidecar 679383ce --stalls --human
python3 scripts/altw_cells.py 7f3dddba 679383ce
```

Germany `679383ce` used the corrected counters on the working tree at
`f0e917df` and completed in 15.21 s. The stored Germany cell `7f3dddba`
at `e08d4f00` had the same 53,765 passthrough frames, 84,784 slot appends,
7,006,927,512 slot bytes and 7,507,933,640 output bytes.

| Operation | Stored `7f3dddba`, per-event millisecond total | Corrected `679383ce` counter | Corrected total |
|---|---:|---|---:|
| Ordered passthrough allocation and pread | 0 ms | `s4_passthrough_pread_ns` | 327.63 ms |
| Slot appends under lock | 0 ms | `s2_slot_flush_write_ns` | 725.20 worker-ms |
| Way-ref scan | 34 ms | `s1a_scan_way_refs_ns` | 4.86 worker-s |

Stage 2's genuine append-lock waits totaled 1.54 worker-ms in
`s2_slot_flush_lock_wait_ns`. The full lock acquisitions, including fast
paths, took 3.67 worker-ms in `s2_slot_flush_lock_ns`. The script loaded
both runs and flagged the old truncated values. [Counter retirement record](README.md#reading-rules).

### External ref staging and slot writeback (bygg, 2026-11-29, `2a84ce00`)

```sh
brokkr results dc4e0d37
brokkr sidecar dc4e0d37 --counters --human
brokkr sidecar 447d6525 --durations --human
brokkr sidecar 447d6525 --counters --human
brokkr bench --iterations 1 --hotpath embed-locations --dataset europe --variant indexed --index-type external --stop EXTJOIN_STAGE2
brokkr results a7118578
brokkr sidecar a7118578 --durations --human
brokkr sidecar a7118578 --human
brokkr sidecar a7118578 --counters --human
```

The stored Germany run `dc4e0d37` at `499b7f53` spent 2.20 summed
worker-ms waiting for slot-bucket locks and wrote 7.01 GB of slot records.
The stored Europe run `447d6525` at `678c53a7` wrote 56.28 GB, with
10.88 worker-ms of lock wait. Neither timed the post-join finish. The new
Europe probe `a7118578`, with temporary timers on `2a84ce00`, measured
that tail at the larger write volume. It stopped at `EXTJOIN_STAGE2_END`
after 101.60 s and published no output.

Pass A took 8.93 s. The probe timed 7,086,430 of 453,531,475 way-ref
copies, rotating the sample offset by blob. Subtracting the empty timer
and scaling gives about 2.45 summed worker-seconds for the blob-vector
copies. That is about 160 ms at the pass's observed process CPU rate and
2.4% of the stopped run's wall even if the estimated copy time is charged
serially. The copies staged 4.69 billion refs (37.52 GB across the run),
and the largest vector held 10.19 MB of capacity. The 30 workers opened
up to 7,680 shard files with 1.875 GiB of writer buffers. The descriptor
allowance would have supported 2,047 workers, so CPU count set the limit.
Shard emission took 90.17 summed worker-seconds, including 51.93 in file
writes over 147,011 calls. `s1a_id_shard_write_ms` already accumulates in
nanoseconds and converts the total at emission.

Stage 2 took 80.85 s with six workers and wrote 56.28 GB. Across 249,437
appends, the locks cost 17.75 summed worker-ms of waiting. The writes
under the locks took 6.66 worker-seconds. The retired
`s2_slot_flush_write_ms` reported 151 ms because it truncated each
append. `s2_slot_flush_write_ns` now sums every append in nanoseconds.
After the workers joined, the serial finish accounted for the following
times.

| Finish operation | Wall |
|---|---:|
| Flush 256 buffered writers | 4.76 ms |
| Checked `sync_data` | 952.63 ms |
| `DONTNEED` advice | 224.52 ms |
| Entire finish | 1.182 s |

Close direct ref emission as a local copy optimization. The small copy
budget buys a validation boundary before shard I/O for that blob. Close
local changes to the shared slot append locks and the finish loop. The
entire finish is 1.5% of stage 2 and 1.2% of time through stage 2. Checked
writeback surfaces scratch I/O errors before manifest handoff and lets
Linux discard the pages before stage 3. The larger producer-private
extent design remains open for descriptor-constrained hosts and lower
buffer or scratch use. The temporary timers were removed.

### External scratch topology at HEAD (bygg, 2026-11-29, `7476cd59`)

```sh
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type external
brokkr results 862f694c
brokkr sidecar 862f694c --durations --human
brokkr sidecar 862f694c --counters --human
brokkr sidecar 862f694c --stalls --human
```

Run `862f694c` took 15.762 s on indexed Germany. The initial metadata
walk took 1.235 s, Pass A 1.045 s, stage 2 7.183 s and streaming 6.134 s.
Germany has enough way blobs and slot buckets to measure both scratch
costs without a planet run.

Of 8,696 way blobs, 8,441 fit wholly inside a slot bucket. Stage 3
wrote 2,551,935,368 bytes of coordinate payload for those blobs and
stage 4 read the same bytes back. The 255 straddlers supplied the
remaining 78,124,044 bytes in memory. Payload reads and writes cost
about 1.10 summed worker-seconds. Stage 3's four workers emitted their
final counters 4.034 s into streaming, and stage 4 recorded zero parked
readiness time. The profile recorded 8.53 worker-seconds encoding
coordinate payloads and 145.68 framing final blobs. A first whole-blob
slice has a concrete scratch target of up to 2.55 GB and needs a matched
run to establish any wall benefit. With the existing chunked reader,
the largest combined input and scatter buffer capacity was 37.54 MB per
worker on this input. The [whole-blob assembly trial](#whole-blob-assembly-in-memory)
measured the replacement handoff with a bounded allocation lifetime and
the encoded fallback.

Stage 1 remained CPU-capped at 30 workers. Its 256 buffers of 256 KiB
per worker give 1,920 MiB of configured shard-buffer capacity. Stage 2
opened and statted 7,680 files. Pass A wrote 4,671,285,008 shard bytes in
21,419 calls with 2.034 summed worker-seconds in the write calls. The
Pass A sidecar segment peaked at 2,880,268 KiB of sampled anonymous RSS
in this hotpath run. The stage 1 timed-open counter covers descriptor
cache opens only and was zero on this host. The eager opens are
corroborated by the stage 2 file count. Producer-private
extents are still a file and memory opportunity. Defer the format
change because a useful first version needs bounded buffers and both
stage 2 readers, including extent-specific eviction and error handling.

### Producer-private external request extents (bygg, 2026-11-29, against `96932b56`)

A is `96932b56`, B is the working tree on that commit. The four pairs
ran in A/B order on the same indexed Germany input. Each command in a
pair ran once, and the capped pairs followed the default-limit pairs.

```sh
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant indexed --index-type external
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external
prlimit --nofile=1024:1024 -- brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant indexed --index-type external --nofile 1024
prlimit --nofile=1024:1024 -- brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external --nofile 1024
```

| Cap | Arm | Run | Child wall | Pass A | Stage 2 | Streaming | Pass A peak anon (KiB) | Overall peak anon (KiB) | Request files |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| Default | A1 | `8666a5d6` | 16.057 s | 1.064 s | 7.479 s | 6.109 s | 2,943,068 | 2,943,068 | 7,680 |
| Default | B1 | `28e2eeef` | 14.447 s | 0.654 s | 7.350 s | 6.034 s | 1,568,212 | 3,039,772 | 30 |
| Default | A2 | `d1e8e287` | 14.317 s | 0.923 s | 7.126 s | 6.087 s | 2,900,268 | 2,900,268 | 7,680 |
| Default | B2 | `a2486472` | 14.112 s | 0.654 s | 7.024 s | 6.036 s | 1,578,536 | 3,015,196 | 30 |
| 1,024 | A1 | `6ba844f3` | 14.618 s | 0.777 s | 7.271 s | 6.283 s | 2,632,468 | 2,770,660 | 7,680 |
| 1,024 | B1 | `4b806886` | 15.371 s | 0.652 s | 8.092 s | 6.223 s | 1,559,244 | 3,080,340 | 30 |
| 1,024 | A2 | `30ab0451` | 14.617 s | 0.795 s | 7.442 s | 6.109 s | 2,655,304 | 2,688,928 | 7,680 |
| 1,024 | B2 | `24efc0f8` | 15.013 s | 0.651 s | 7.756 s | 6.209 s | 1,570,092 | 3,010,984 | 30 |

Wall is the command child time. Phase walls use sidecar START/END
pairs, and anonymous RSS is sampled. All eight cells used 30 producers.
A configured 1,920 MiB of request buffers. B configured 960 MiB of
request buffers plus the extent directories. Each producer can have at
most one short tail extent per bucket, and every other extent is within
one maximum-size record of 128 KiB. At the default limit, up to 7,680
write descriptors became 30. Under the hard limit of 1,024, the
per-worker cache of 31 descriptors became one descriptor, for a total
bound of 930 becoming 30. A recorded 7,645 and 7,668 cache reopens in
the capped runs. Stage 2 opens and stats fell from 7,680 each to 30
opens and zero stats. The six bucket workers share the 30 read
descriptors for stage 2.

Every cell wrote and read 4,671,285,008 logical request bytes and wrote
7,006,927,512 slot bytes. The two refcount sidecars added 69,779,208
bytes. Peak logical scratch was 11,747,991,728 bytes at the end of stage
2, excluding the final output and filesystem metadata. The precheck
required 13,446,983,758 additional bytes after Pass A. The whole-blob
handoff admitted 58 slot buckets per cell and wrote 1.9747 to 1.9758 GB
of coordinate scratch after the request files were removed. All eight
cells produced 5,485,790,670 bytes of output. A drained the request
buffers 21,413 to 21,443 times. B drained 39,139 to 39,154 times and
read one extent per drain. Summed request write time fell from 1.850 to
2.084 worker-seconds in A to 1.454 to 1.465 in B.

The initial trial reduced descriptors and Pass A memory. Pass A peak
anonymous RSS fell by 1,048 to 1,343 MiB. Its warm wall improved 16% to 29%.
Stage 2 and streaming peaks rose. Whole-run peak anonymous RSS
increased 3% to 12% in the four pairs. The first default-limit
baseline's metadata scan took 1.256 s with about 2.24 GB of physical
reads, versus 30 to 32 ms in the other cells. The warm default-limit
pair was 1.4% faster end to end. Capped wall rose 5.2% and 2.7%. In
those two pairs stage 2 added 0.821 s and 0.314 s, with 4.55 and 4.77
average cores in B versus 5.37 and 5.30 in A. Both arms performed 256
request scans per cell. Summed request-scan time in capped B was
27.59 and 24.88 worker-seconds, versus 27.90 and 27.13 in A, and
stage 2 physical reads were under 1 MiB in all four capped cells.
The measured capped wall cost is concentrated in stage 2. The
physical I/O counts leave the cause of that wall delta unresolved.
Germany established the file-count and Pass A gains.

Each producer appends complete records and commits the corresponding
offset and length to its bucket directory after the write succeeds.
The readers check short transfers and logical counts and keep the
producer and drain order. Each range is advised away after its
final scan. Successful drains and refcount sidecars gate the
handoff. Scratch precheck, slot-bucket writeback checks and ordered
output keep their existing boundaries. Explicit caller grants still
size Pass A concurrency as before.

`brokkr check` passed. Indexed Denmark `cmp` against `96932b56`
matched the full PBF in both external modes.

| Mode | Output bytes | SHA-256 |
|---|---:|---|
| External | 523,430,109 | `f33d62f8145586865c08bc02179d64abc451d7adc360b2c1ce5eadc6bf332be9` |
| External with `--inject-prepass` | 531,544,046 | `587f92e1e2ec25ba6fd08cb1c8ac5265ae59c671379fa8e3352c14f81bb5351d` |

The indexed Denmark `pbfhogg-verify add-locations-to-ways --mode all`
run `1795980268-78-335585bcb2ea3eb8` passed both osmium comparisons
and the sparse/external full-record parity check. It used `--pbfhogg`
with Brokkr's release artifact after the default launcher peer lost
its plan.

### External request extent memory and writeback follow-up (bygg, 2026-11-29, against `96932b56`)

The saved capped samples put the two original wall losses at the end
of stage 2. After the join pool exited, A1 and B1 sampled about 0.6 and
1.4 s with two threads remaining. A2 and B2 sampled about 0.8 and
1.5 s. Request scans used fewer summed worker-seconds in B, and slot
append lock waits were 1 to 4 summed worker-ms in the four cells.
The original capped pairs read under 1 MiB from disk in stage 2.

Two capped Germany diagnostics added extent pread and advice timers,
timed the slot finish operations, and sampled glibc's allocator at
phase boundaries. These retained the original per-bucket heap buffers
and reclaimed the request files after slot finish. Both metadata
walks were cold.

| Run | Child wall | Peak anon (KiB) | Stage 2 workers | Slot finish | Slot sync | Request pread (worker-s) | Request advice (worker-s) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `75e870bb` | 15.902 s | 2,540,500 | 6.340 s | 0.884 s | 0.723 s | 0.148 | 0.575 |
| `0bb167f4` | 16.685 s | 2,375,092 | 7.376 s | 0.494 s | 0.333 s | 3.371 | 0.763 |

Both cells still created 30 request files and wrote 4,671,285,008
request bytes. Slot-buffer flushes took about 4 ms and the slot
eviction pass took about 157 ms in each cell. The second cell read
about 5.5 GB from disk during stage 2 and spent more time in worker
preads. The original capped losses accumulated after those preads,
during checked slot writeback. In the follow-up, stage 2 drops its
readers and removes the disposable request files as soon as its
workers join, before flushing and checking writeback on the slots.

The first stage 2 samples in the old capped B cells were 658 to 845 MiB
above A, before the join workers had filled their tables and slot
buffers. Live arena allocations fell by 967 to 974 MB during the
diagnostic drains, and free arena space rose by 298 to 299 MB. The
per-producer request buffers now occupy one anonymous mapping, which
unmaps when that producer finishes or aborts. This change ties those
pages to Pass A without changing process allocator policy.

The four rerun pairs used the commands above. A is `96932b56`, and B
contains both fixes. The measured B artifact was
`a6e73a9ec28febaa348ed3942590fa4d`.

| Cap | Arm | Run | Child wall | Pass A | Stage 2 | Overall peak anon (KiB) |
|---|---|---|---:|---:|---:|---:|
| Default | A1 | `317c9976` | 17.255 s | 1.326 s | 8.340 s | 2,562,516 |
| Default | B1 | `20bc6b7c` | 15.001 s | 0.757 s | 7.023 s | 2,539,828 |
| Default | A2 | `b9a6a8e3` | 17.252 s | 1.552 s | 8.251 s | 2,584,956 |
| Default | B2 | `6b95dd3d` | 14.578 s | 0.703 s | 7.232 s | 2,440,812 |
| 1,024 | A1 | `8a2ee559` | 15.034 s | 0.739 s | 7.777 s | 2,304,504 |
| 1,024 | B1 | `2158366a` | 14.466 s | 0.700 s | 7.149 s | 2,353,164 |
| 1,024 | A2 | `62faf684` | 15.090 s | 0.766 s | 7.852 s | 2,345,788 |
| 1,024 | B2 | `4a21b816` | 14.330 s | 0.696 s | 7.044 s | 2,343,052 |

All four capped runs had warm metadata scans and under 1 MiB of
stage 2 physical reads. Capped B wall improved 3.8% and 5.0%, with
stage 2 shorter by 0.628 and 0.808 s. Request release took 17 to 20 ms.
The new slot finish spans were 0.851 and 0.755 s, including 0.691
and 0.584 s of checked sync. The two-thread tail occupied about 0.9
and 0.8 s of capped B samples, versus 1.4 and 1.5 s before the fixes.
The two default-limit A cells had cold metadata scans and read
3.96 and 3.34 GB from disk during stage 2. Default B read 13.2 MB
and under 1 MiB there, so those wall deltas include cache state.

At stage 2 entry, B held 81 to 131 MB of free arena space, down from
432 to 433 MB in the instrumented original B cells. Live arena
allocations at that boundary were 1,497 MB in both versions. The
revised capped stage 2 entry samples were within 9 MiB of their
baselines. Whole-run peak anon fell 0.9% and 5.6% in the default
pairs. Under the cap it rose 2.1% in the first pair and fell 0.1%
in the second. Pass A peak anon fell 787 to 1,110 MiB across all
four pairs.

Keep the revised slice. Each candidate ran 30 producers, opened 30
request files in stage 2, and made zero request stats. Request and
slot bytes stayed at 4,671,285,008 and 7,006,927,512. With the same
sidecars, their sum still bounds peak logical scratch at
11,747,991,728 bytes. B releases request files before the final
slot-buffer flushes. The precheck still required 13,446,983,758
additional bytes after Pass A, and all eight outputs were
5,485,790,670 bytes.

`brokkr check` passed. Indexed Denmark verification passed both
osmium comparisons and full-record sparse/external parity
(`1795981887-78-20977e7ba267ce0a`). Full-file `cmp` against
`96932b56` passed with and without `--inject-prepass`, with the
same SHA-256 values as the initial trial.

### Whole-blob assembly in memory

Measured on bygg on 2026-11-29. A is `cb7bf17f`, and B is the working
tree on that commit. Both used the same indexed Germany input.

```sh
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant indexed --index-type external
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external
```

| Arm | Run | Child wall | Metadata | Stage 2 | Streaming | Peak anon, overall | Peak anon, streaming | Coordinate file bytes, each direction |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| A1 | `f7624363` | 15.875 s | 1.276 s | 7.214 s | 6.186 s | 2,939,844 KiB | 2,192,520 KiB | 2,551,935,368 |
| B1 | `ed9d86be` | 14.872 s | 0.033 s | 7.694 s | 6.107 s | 2,791,320 KiB | 2,767,688 KiB | 1,975,188,519 |
| A2 | `b8344a80` | 14.964 s | 0.033 s | 7.466 s | 6.379 s | 2,840,812 KiB | 2,186,952 KiB | 2,551,935,368 |
| B2 | `86a6e7e0` | 15.537 s | 0.032 s | 8.238 s | 6.183 s | 2,902,292 KiB | 2,809,408 KiB | 1,975,817,373 |

Wall is the command child time. Streaming uses the START/END span and
anonymous RSS is sampled. For A, the read count is its encoded payload
count less 78,124,044 bytes of in-memory straddler payloads. B reports
scratch preads directly, and reads matched writes in all four cells.
The slot stream was 7,006,927,512 bytes, giving 9,558,862,880 streaming
scratch bytes in A and 8,982,116,031 and 8,982,744,885 in B. The larger
on-disk overlap is at the end of stage 2, with 11,678,212,520 bytes of ID
shards and slot records plus sidecars in all four cells. The precheck
was 13,446,983,758 bytes for every cell.

Keep for scratch savings at comparable streaming wall. Both B cells
skipped about 576 MB of writes and 576 MB of reads (22.6% of the
coordinate file traffic, 6.0% of the streaming scratch footprint).
Stage 3 admitted 58 of 256 buckets in each B cell, serving 1,766 and
1,765 of the 8,441 wholly contained blobs from memory. Peak charged
scatter capacity was 529,168,800 bytes (505 MiB) against a 512 MiB cap.
The 198 remaining buckets in each run used the encoded fallback. All
four cells recorded zero parked router readiness time and wrote
5,485,790,670 output bytes. Streaming anon rose by 562 and 608 MiB.

Germany's first baseline read about 2.32 GB from disk in the metadata
walk. The other three metadata walks were warm. The warm B cell was
573 ms slower end to end, with 772 ms more in stage 2 and 196 ms less
in streaming. Stage 2 runs before the new admission path, did the same
logical scratch work and sampled 5.0 cores versus 5.2 in warm A. The two
pairs establish the scratch reduction, with no consistent command-wall
gain. Germany was sufficient for the decision.

Stage 3 validates the complete slot manifest before publishing and
checks each whole blob's sidecar record against its slot range. Stage 4
uses the same pinned input, refcount boundaries, delta and pin codec,
stale-field stripping, output size checks and writer for both sources.
Admission never blocks. The in-memory charge ends when the last slice
drops, including on abort.

`brokkr check` passed, including mixed routing, byte equality between
coordinate sources and abort with the budget full. Indexed Denmark
`pbfhogg-verify add-locations-to-ways --mode all` passed both osmium
comparisons and sparse/external full-record parity
(`1795956067-209-8ffff16d0fee7fba`). The passing invocation supplied the
brokkr-built executable with `--pbfhogg` after the default launcher peer
lost its plan.

### External stage 1 private descriptor cache (bygg, 2026-11-29, against `9d24d963`)

Indexed Denmark under an inherited hard `RLIMIT_NOFILE` of 1,024.
`--nofile` checks that hard limit before the measured child and records it
in the result's bound parameters. Both arms used 486,656,520 bytes of ID
shards. The CLI saw 1,014-1,015 descriptors available and a CPU cap of 30
workers. A ran three workers with 256 descriptors each. B ran 30 workers
with a private 31-entry descriptor cache apiece, a maximum of 930 open
shard descriptors with 64 reserved for other opens. Eviction closes the
descriptor, and the 256 KiB buffer and shard file stay with their bucket.
Explicit host grants size full shard fleets so the caller can bound the
worker count and buffer capacity.

```sh
prlimit --nofile=1024:1024 -- brokkr bench --dry-run embed-locations --dataset denmark --variant indexed --index-type external --nofile 1024
prlimit --nofile=1024:1024 -- brokkr bench --iterations 1 --commit HEAD embed-locations --dataset denmark --variant indexed --index-type external --nofile 1024
prlimit --nofile=1024:1024 -- brokkr bench --iterations 1 embed-locations --dataset denmark --variant indexed --index-type external --nofile 1024
```

The benchmark commands ran twice in A/B order. Phase times are from
`brokkr sidecar UUID --durations --human`; peak is sampled anonymous RSS
from `--stat anon`.

| Pair / arm | Run | Wall | Pass A | Stage 2 | Streaming | Peak anon |
|---|---|---:|---:|---:|---:|---:|
| 1 A | `1d21097d` | 2.174 s | 514 ms | 890 ms | 722 ms | 713 MiB |
| 1 B | `4acf9256` | 1.909 s | 240 ms | 903 ms | 726 ms | 815 MiB |
| 2 A | `ebf981b3` | 2.155 s | 525 ms | 871 ms | 720 ms | 754 MiB |
| 2 B | `0776d084` | 1.897 s | 202 ms | 910 ms | 743 ms | 827 MiB |

`brokkr sidecar UUID --counters --human` shows 769 and 783 reopens on B,
costing 1.068 and 1.074 summed worker-ms. First opens created 7,628 and
7,627 files and spent 4.863 and 3.968 summed worker-seconds. File creation
is the larger cost here, and stage 2 also visited about ten times as many
shards. The cache was kept, then superseded by producer-private request
extents (one file per producer, no reopens), recorded above. The
12.2% and 12.0% whole-command wins came from pass A despite the larger
shard fleet. Peak anonymous RSS rose by 73-102 MiB. The shard buffer
capacity bound rises from 192 MiB to 1,920 MiB when going from 3 to 30
workers. Producer-private extents remain an option for reducing the
shard file count and buffer capacity while keeping this concurrency.

`brokkr check` passed, including the eviction/append test and the
bench's hard-limit preflight contracts. The capped Denmark verifier
matched osmium's inline way coordinates record for record and passed
`check --locations --agreement`.

```sh
prlimit --nofile=1024:1024 -- brokkr run --with pbfhogg --with-features linux-direct-io,linux-io-uring pbfhogg-verify -- add-locations-to-ways --mode external --dataset denmark --variant indexed
```

### Stage 4 packed per-way payload budget (bygg, 2026-11-29, `499b7f53`)

```sh
brokkr sidecar 6131f50d --durations --human
brokkr sidecar 6669d313 --durations --human
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type external
```

The clean Germany run `dc4e0d37` took 14.677 s including 6.229 s
streaming. The stage 4 way reframe used 16.79 summed worker-seconds,
and compression used 145.37 worker-seconds. The old consumer receive
counter reported 29 ms with per-receive truncation, and stage 4
recorded zero parked router waits.

The same command with a temporary probe (`a2776e31`, 14.439 s)
timed 1,086,976 of 69,566,449 ways, with the sample offset rotated
by blob. After subtracting the measured empty timer cost, the
estimate is 11.02 worker-seconds for de-interleaving and 1.97 for
rebuilding the way and appending it to the group. Eliminating all
of both gives about 438 ms at the clean cell's sampled 29.7 busy
cores, or 3.0% of command wall. That estimate includes the way bytes
and enclosing lengths the packed route still has to write.

The probe counted 2,909,287,783 bytes of complete coordinate fields,
including tags and lengths, against 2,630,059,412 bytes of interleaved
coordinate scratch. Under the default flags, the packed layout would
add 279,228,371 bytes (10.6%) to the stage 3 write and the stage 4 read.
Both Germany runs produced the same 5,485,790,670-byte PBF size.

The old planet pair on `d64b3548` moved streaming from 132.42 s
(`6131f50d`) to 147.35 s (`6669d313`), with the other pair faster
on the variant. In the second pair the union of parked router spans
grew from 44.86 to 69.72 s. Stage 4 payload bytes grew from 54.83 GB
to 59.54 GB, and the scratch precheck rose from 266.39 GiB to
347.46 GiB. Drive-state drift affected that trial. The later
interleaved planet run `a23591d0` on the bounded stage 2 table trial
against `b25180b3` read the same 54.83 GB of payload and still
recorded 930 summed worker-seconds parked on router readiness.

Close the packed per-way scratch format. The Germany assembly budget
is small relative to compression, and the planet results give no
consistent streaming gain for the extra scratch. The temporary
counters were removed.

### Stage 3 slot-bucket input memory (bygg, 2026-11-29, `4f9b49cf`)

```sh
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type external
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external
```

The Germany hotpath cell `7f46745a` took 14.623 s, with stage 3 workers
active for 3.891 s inside 6.471 s of streaming. Its four stage 3 workers
read 7,006,927,512 bytes and scattered 583,910,626 entries in 256 buckets.
Reads including eviction took 4.99 summed worker-seconds. Scattering
took 1.63 worker-seconds by hotpath and 1.50 by the per-bucket counter.
Stage 4 recorded zero blocked readiness waits.

Clean Germany cell `ad65907c` took 14.758 s. Its largest combined
input and scatter buffer capacity on one worker was 63,867,912 bytes.
A full input bucket held about 27.37 MB, so replacing four such buffers
with 1 MiB each can remove about 105 MB of allocations. The process
peaked at 2,784,884 KiB of anonymous memory in stage 1. It reached
2,212,212 KiB during stage 3's live interval and 2,254,080 KiB after
stage 3 counters were emitted.

The recorded planet run `a23591d0` on the bounded stage 2 table trial
against `b25180b3` used the same stage 3 code. Its overall anonymous
peak, 10,291,996 KiB, occurred while stage 3 was live. It used four
workers and 256 buckets over 12,435,459,911 slots. From those counts,
the four full input buckets account for about 2.33 GB of allocations
that a bounded reader could avoid, with the 8-byte scatter array still
required. This is a capacity projection from the existing run.

#### Chunked reads into the stage 3 scatter array

```sh
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant indexed --index-type external
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external
```

A is `4f9b49cf` on bygg. B reads at most 1 MiB of whole records per
worker and scatters each chunk as it arrives. Stage 2's manifest still
sets the input length. A short read, trailing bytes or an I/O error
outranks a corrupt slot position, and all checks finish before any
payload from the bucket is published.

| Order | Arm | Run | Wall | Streaming wall | Active stage 3 peak anon | Overall peak anon |
|---|---|---|---:|---:|---:|---:|
| 1 | A | `28cef403` | 16.060 s | 6.195 s | 2,234,740 KiB | 2,938,848 KiB |
| 2 | B | `26efe9b2` | 14.449 s | 6.222 s | 2,121,952 KiB | 2,853,324 KiB |
| 3 | A | `d60c7bc3` | 14.718 s | 6.248 s | 2,315,584 KiB | 2,788,352 KiB |
| 4 | B | `fd7e559b` | 14.850 s | 6.296 s | 2,097,896 KiB | 2,839,220 KiB |

The first baseline spent about 1.1 s before stage 1 on the cold walk.
In the warm pair, total and streaming wall moved by less than 1%.
Stage 3 read time rose from 5.093 to 5.694 summed worker-seconds while
scatter time fell from 1.528 to 0.777. Stage 4 recorded zero parked
readiness waits in all four cells and each run wrote 5,485,790,670 bytes.

Keep the bounded reader for memory. Maximum combined read and scatter
buffer capacity per worker fell from 63,867,912 to 37,542,972 bytes
(41.2%) in both pairs. The process peak while stage 3 was active
(samples between the worker-count and final stage 3 counters, with
stage 4 concurrent) fell by 5.0% and 9.4%. Germany's overall peak
occurred in stage 1.

The chunk-boundary and manifest-length tests passed, as did
`brokkr check` and `pbfhogg-verify add-locations-to-ways --mode
external --dataset denmark` (`1795917936-175-b9853444280c84fd`).

### Encode-to-writer handoff (bygg, 2026-11-29, `d9961909`)

```sh
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type sparse
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type external
```

| Route | Run | Wall | Way pass or streaming | Writer permit wait | Delivery-credit wait | Writer reorder peak capacity | Compression across workers |
|---|---|---:|---:|---:|---:|---:|---:|
| Sparse | `60f1386c` | 7.685 s | 5.610 s | 5.199 s | 2.7 ms | 90.91 MB | 174.28 s |
| External | `d06ce04d` | 14.689 s | 6.263 s | 4.482 s | 3.0 ms | 102.48 MB | 147.27 s |

The sparse consumer spent a combined 1.322 s waiting for the ordered
results in the node and way passes. The workers spent 50.67 summed
seconds in result sends, with 4.47 s when at least one send was blocked.
The way reframe including coordinate lookups took 89.70 worker-seconds.
For external, the old stage 4 counters reported 12 ms in receives and
89.45 summed worker-seconds in sends, with per-event truncation.
The span with any stage 4 sender blocked covered 4.59 s. The router
reported zero parked readiness waits. The way reframe after the join
took 17.38 worker-seconds.

Dispatch-permit waits include the wait for compression throughput.
The delivery window itself rarely ran out of credits. Backend handoff
took 168 ms in the sparse run and 961 ms in the external run. Defer
external worker framing separately so a trial can account for stage 3
overlap and preserve the router abort and publication boundaries.

#### Indexed sparse worker framing trial

```sh
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant indexed --index-type sparse
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type sparse
```

A is `d9961909` on bygg. B fits the same blocks, then frames them on the
workers before the ordered window. The caller writes the finished frames
in schedule order. The fit, split and way-member bitmap rules are shared
with A.

| Order | Arm | Run | Wall | Estimate walk | Node pass | Way pass |
|---|---|---|---:|---:|---:|---:|
| 1 | A | `ea9d68e9` | 8.847 s | 1.213 s | 1.682 s | 5.593 s |
| 2 | B | `8b63ef59` | 7.835 s | 30 ms | 1.673 s | 5.785 s |
| 3 | A | `21fe2ed2` | 7.624 s | 31 ms | 1.691 s | 5.565 s |
| 4 | B | `8d999d12` | 7.785 s | 32 ms | 1.677 s | 5.723 s |

The first estimate walk was cold. In the warm pair, B was 2.1% slower
overall, within noise. Writer permit wait went from 5.267 s to 2.1 ms
and worker result-send time from 51.78 summed seconds to 58 ms.
The consumer's ordered result wait went from 1.233 s to 6.588 s.
Writer reorder capacity fell from 94.40 MB to one 2.69 MB frame. Peak
anonymous memory went from 7,246,592 KiB to 7,032,000 KiB (210 MiB
less). All four runs wrote 5,485,790,670 bytes. The queue reduction
did not shorten the command. Keep writer-side framing for this route.

`brokkr check` passed, as did the focused CLI tests
`backend_parity_inject_prepass` and
`a_way_blob_grown_past_the_limit_is_cut_with_its_member_bits`.
Denmark `pbfhogg-verify add-locations-to-ways --mode sparse` passed
with inline coordinates (`1795916900-175-8f03b7be080b321e`).

### Stage 4 worker framing (bygg, 2026-11-30, `5d4e90ef`)

```sh
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --index-type external
brokkr bench --iterations 1 embed-locations --dataset germany --index-type external
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset planet --index-type external
brokkr bench --iterations 1 embed-locations --dataset planet --index-type external
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant raw --force-altw yes --index-type sparse
brokkr bench --iterations 1 embed-locations --dataset germany --variant raw --force-altw yes --index-type sparse
```

A is `5d4e90ef`. B frames each fitted output block on the worker that
built it, with the same index, tagdata and WayMembers fields the
writer's framing job uses, and the consumer writes the finished frames
in order. In external mode that is the stage 4 workers; in the
decode-all fallback it is the fused transform on the read pipeline's
decode pool. Every B cell wrote the same bytes as A. The kernel was
`frame_owned_block_pipelined` taking a whole `OwnedBlock`, so its
WayMembers payload is framed as the writer frames it.

The HEAD reprice, `c8927270`, took 15.100 s (its first walk was cold).
Stage 4 ran at 31-32 of 32 cores for its last four seconds. Writer
permit wait was 4.40 s, writer reorder peaked at 102.14 MB, and
compression took 145.67 worker-seconds.

Germany, external:

| Order | Arm | Run | Wall | Peak anonymous |
|---|---|---|---:|---:|
| 1 | B | `cc89c13d` | 13.911 s | 2.27 GB |
| 2 | A | `e07cac34` | 13.854 s | 2.68 GB |
| 3 | B | `a514d9d6` | 14.033 s | 2.41 GB |
| 4 | A | `5dcb2cec` | 13.903 s | 2.50 GB |
| 5 | B | `f3d6c7b3` | 14.011 s | 2.28 GB |

B was within 1% on wall and held 0.1-0.4 GB less peak anonymous
memory. Writer permit wait fell from 4.40 s to 2 ms, writer reorder from
102 MB to one 2.7 MB frame, and writer compression from 146 to 119
worker-seconds.

Planet, external, one `brokkr fstrim` at the head of the suite:

| Order | Arm | Run | Wall | Stage 1 | Stage 3/4 span | Peak anonymous in the span |
|---|---|---|---:|---:|---:|---:|
| 1 | A | `862b4abd` | 290.9 s | 24.9 s | 123.3 s | 8.10 GB |
| 2 | B | `68c62011` | 278.2 s | 19.0 s | 128.9 s | 6.37 GB |
| 3 | A | `3c97283b` | 295.4 s | 44.2 s | 118.1 s | 8.30 GB |
| 4 | B | `67af8102` | 279.7 s | 22.2 s | 127.5 s | 6.44 GB |

The command-wall difference comes from stage 1, which the change does
not touch. The stage 3/4 span, which this change does touch, was 4.5% and
8% longer under B, and peak anonymous memory over it was 1.8 GB (22%)
lower. The A cells show parked sends and readiness waits
(`WAIT_S4_SEND`, `WAIT_S4_ROUTER`): at planet the workers wait on reads and
on stage 3, and the writer's pool compresses meanwhile. Under B each
worker finishes compressing before it starts its next blob. Germany is
CPU-saturated, which hides this. An April 2026 attempt at the same move
(`b641095a`, reverted in `1050111f`) lost 30 s of a 255 s planet stage
4 on plantasjen.

Landed for external mode. The maintainer accepted the estimated 2-3%
command-wall cost as within noise for a 1.8 GB (22%) reduction in peak
anonymous memory during planet's stage 3/4 span. Framing on the writer's
executor before ordered delivery, with a byte budget for uncompressed
work, remains unmeasured.

Germany decode-all fallback (`--force` on input without indexdata),
pass 2 span:

| Order | Arm | Run | Wall | Pass 2 | Pass 2 anonymous p50 |
|---|---|---|---:|---:|---:|
| 1 | B | `62237532` | 12.283 s | 8.238 s | - |
| 2 | A | `657db479` | 13.566 s | 8.262 s | - |
| 3 | B | `a8dcd205` | 14.339 s | 9.054 s | - |
| 4 | A | `619353ec` | 13.251 s | 7.980 s | - |
| 5 | B | `c03c72e6` | 13.504 s | 8.191 s | 3.21 GB |
| 6 | A | `b204de14` | 13.394 s | 8.065 s | 3.31 GB |
| 7 | B | `1f3c19c0` | 13.466 s | 8.130 s | 3.24 GB |
| 8 | A | `349d7a86` | 13.505 s | 8.204 s | 3.30 GB |

Pass 2 medians were within 1% (B slower), with about 80 MB (2.5%) less
anonymous memory. The first B cell's estimate walk ran warm, which is why
its wall was lower. Not landed: no wall gain, and the decode pool would
take on compression.

### Stage 3 to 4 readiness at planet (bygg, 2026-11-30, `9aa0072c`)

```sh
brokkr bench --iterations 1 embed-locations --dataset planet --index-type external
```

Do planet's stage 4 workers park on stage 3 bucket publication? The
gated `s4_readiness_wait_ns` (worker-seconds parked past the first
Condvar wait, both `wait_ready` calls per way blob) answers it. The
`_ms`/`_blobs` trio is ungated and counts every way blob, 17,529 on
planet, whether it parked or not.

| Run | Code | Wall | Stage 3/4 span | `s4_readiness_wait_ns` | Longest timed readiness call, ms-truncated |
|---|---|---:|---:|---:|---:|
| `862b4abd` | `5d4e90ef`, writer framing | 290.9 s | 123.3 s | 638.5 s | 913 ms |
| `3c97283b` | `5d4e90ef`, writer framing | 295.4 s | 118.1 s | 222.4 s | 964 ms |
| `68c62011` | worker framing | 278.2 s | 128.9 s | 0 | 0 |
| `67af8102` | worker framing | 279.7 s | 127.5 s | 0 | 0 |
| `259910e6` | `9aa0072c` + in-thread stage markers | 294.1 s | 130.1 s | 0 | 0 |

The last cell was a single untrimmed cell, so its wall is not
comparable to the suite above. Its `EXTJOIN_STAGE3_END` marker was at
272.909 s and `EXTJOIN_STAGE4_END` at 293.827 s, so stage 3 finished
20.9 s before stage 4 (spans 109.1 s and 130.0 s). That gap includes
stage 4's tail and final flush, so it is not a lower bound on how far
stage 3 led at any earlier publication. Every earlier writer-framing
planet external cell in the surveyed runs parked, from 26.8 to 1,737.9
worker-seconds (`bce05b91` through `5d4e90ef`), and the
two writer-framing cells at one commit differed threefold. Their
whole-blob admission differed too, 71 against 25 of 256 buckets, but
admission is timing-dependent, so that correlation does not say which
caused which.

Verdict: under writer-side framing, stage 4 ran ahead of stage 3's
publications. With the workers compressing their own output, none of
the three planet cells recorded a Condvar park waiting for publication.
That does not make the coordinate
files free. Stage 4 still reads encoded fallback payloads synchronously
before assembly, and their wall cost is not measured here. A change that
makes stage 4's workers faster can bring the park back, so read
`s4_readiness_wait_ns` on planet after one. Germany parks for zero time
under either framing, so it cannot answer this.

### Filtered node encoding in sparse mode (bygg, 2026-11-29, `7bc83bbd`)

```sh
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type sparse
```

Clean run `b12703c3` took 7.784 s. The all-node store route
(`altw_sparse_all_nodes=1`) held 3.43 GB of coordinates. The node pass
took 1.739 s and the way pass, including final flush, took 5.652 s.
Across workers, `process_block` took 25.45 s for the full node walk
and retained-element encoding. This excludes block validation and the
final builder flush. The way reframe, including the coordinate lookups,
took 90.28 summed worker-seconds, and the writer spent 175.55
worker-seconds compressing nodes and ways.

Temporary probe `c951cb83` (7.630 s) timed 332,284 retained nodes,
approximately one in 64 with the starting offset rotated across blobs.
The sample included capacity checks, metadata, checked coordinates,
tags and builder adds. Extrapolating the 80.47 ms sample, including
clock overhead, gives 5.15 worker-seconds. Final builder flushes took
2.24 worker-seconds and the output fit checks took 10 ms. At the 30-31
busy-core rate sampled in the node pass, removing all of the retained
encoder and final builder flush would save about 240 ms, or 3.1% of
wall. Packed copying still has to assemble blocks, emit compact
dictionaries and regenerate their indexdata.

Both runs wrote 21,265,304 of 429,229,409 nodes (4.95%) and produced
5,485,790,670 output bytes. The probe counted 7,783,482 contiguous
retained runs within input blobs, averaging 2.73 nodes. This count
allows adjacency across group boundaries in a blob. Of the counted
runs, 5,000,573 were singletons (64.2%). Close local packed-run copying
for the measured sparse filter. The probes were removed.

### Ordered passthrough with untagged nodes kept (bygg, 2026-11-29, `e08d4f00`)

```sh
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type external --keep-untagged-nodes yes
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type sparse --keep-untagged-nodes yes
```

| Run | Wall | Stage 2 or sparse node pass | External streaming or sparse way pass |
|---|---:|---:|---:|
| `7f3dddba`, external clean | 13.858 s | 7.681 s | 5.187 s |
| `b7353670`, external probe | 13.244 s | 7.060 s | 5.120 s |
| `c3e7b787`, sparse with inactive external probes | 6.784 s | 0.937 s | 5.672 s |

All three retained 53,654 node frames and 111 relation frames totaling
2,759,220,406 bytes. They decoded 8,696 way blobs and reported
7,507,933,640 output bytes. Most of the wall difference between the
external cells came from stage 2.

The external probe summed durations at nanosecond resolution, separating
consumer allocation and pread from writer submission. Allocation and
pread took 307 ms across all unchanged frames, including 65 ms of
requests for zeroed buffers. The retired `s4_passthrough_pread_ms`
reported 0 and 1 ms on these two cells because it summed per-frame
whole milliseconds. `s4_passthrough_pread_ns` now sums allocation
and pread in nanoseconds across all unchanged frames.

The external node prefix took 418 ms including 292 ms for read
and allocation and 119 ms for submission. The first way worker finished
its result 22 ms into the prefix. Stage 3 continued producing until 4.39 s
into the 5.12 s streaming span. The relation suffix took 15 ms and the
final writer flush took 494 ms. Way output compression took 134
summed worker-seconds and writer permit waits totaled 4.11 s across
the output pass.

The sparse node workers already pass their original node frame to the
writer after validating its decoded coordinates for the store. The
ordered consumer separately read only the 111 relation frames, about
93 MB in 17 ms. The passthrough byte and blob counters include the
node frames handed over by the workers.

Verdict: close local removal of ordered passthrough reads on this
workload. Even eliminating the external allocation and read time would
recover at most 2.3% of command wall directly. The corresponding
sparse time was 0.25%. A separate range-backed design would need an
input where the unchanged-frame transport materially bounds the wall.
The diagnostic probes were removed.

### External stage 2 coordinate table (bygg, baseline `b25180b3`)

The external join lands a coordinate table populated by the node callback.
Requests stream through 8-byte coordinate slots, using dense slots for ordinary
ranges and a compact rank index for sparse ranges. The 512 MiB per-worker
`ALTW_STAGE2_TABLE_BYTES` budget sizes partitions by table footprint.
Stage 3 still receives the same 12-byte records. `--inject-prepass` keeps
the sort path for pin counting.

On bygg, A is HEAD `b25180b3` and B is the working tree on
`b25180b3`. The planet cells ran interleaved with `--iterations 1`, with
one `fstrim` at the head of the planet suite. The workload was `embed-locations --dataset planet --index-type external`.

| Cell | Run | Wall | `EXTJOIN_STAGE2` span |
|---|---|---|---|
| A | `8f9787ce` | 5m07s | |
| B | `2c04b936` | 4m42s | |
| A | `e1e3614f` | 5m33s | 155.2 s |
| B | `a23591d0` | 5m16s | 134.4 s |

Lands at about 13 % less stage 2 time in the second pair and 5-8 % less
wall time across the pairs. Stage 1 and streaming times stayed level in
the second pair.

On bygg with all three trial changes in the working tree on `b25180b3`,
Denmark `verify all` passed 25 of 25 checks. Germany verification passed
`add-locations-to-ways --mode external` and `renumber`.

### External request scans and fragment traffic (bygg, 2026-11-28, `678c53a7`)

```sh
brokkr sidecar a23591d0 --counters --grep s2_request_scans
brokkr bench --iterations 1 embed-locations --dataset europe --variant indexed --index-type external --stop EXTJOIN_STAGE2
brokkr sidecar 447d6525 --counters
brokkr sidecar 447d6525 --durations --human
brokkr sidecar 447d6525 --human
brokkr sidecar a23591d0 --counters
brokkr bench --iterations 1 --hotpath embed-locations --dataset germany --variant indexed --index-type external
brokkr sidecar 2466ee76 --counters
brokkr sidecar 2466ee76 --durations --human
brokkr results 2466ee76
brokkr sidecar 2466ee76 --human
```

| Run | Initialized / nonempty ID buckets | Request scans | Request shards | Resolved slot records | Stage 2 wall |
|---|---:|---:|---:|---:|---:|
| Europe `447d6525`, `678c53a7` | 256 / 256 | 256 | 37.52 GB | 56.28 GB | 74.62 s |
| Planet `a23591d0`, working tree on `b25180b3` | 256 / 256 | 256 | 99.48 GB | 149.23 GB | 134.4 s |

Both runs scanned each populated bucket once, so extra scans cost zero
shard bytes. Europe stopped at the stage 2 end marker, with 95.90 s child
wall. It used 3 dense and 253 ranked table partitions. Pass A took 9.60 s
for 4.690 billion occurrences with zero packed-record escapes. Stage 2
averaged 5.2 cores across six workers. Its 314.81 summed worker-s in scans
include reading and decoding the shards, table lookup and reply emission.
Node reads, decompression and extraction took 23.27, 46.32 and 49.80
worker-s respectively. Close rescan optimization for the measured workloads.

Germany `2466ee76` used the working tree on `678c53a7` with a temporary
shadow encoder. Child wall was 15.92 s, including 1.05 s in pass A,
7.28 s in stage 2 and 6.17 s in stages 3 and 4 together. Production wrote
4.67 GB of request shards and 7.01 GB of slot records, with 256 request
scans and no escaped or unresolved records. Stage 2 averaged 5.2 cores
and showed about 12 MB of physical process reads in this warm cell.
It spent 25.74 worker-s on request scans, including reply emission.
The profile measured 145.62 worker-s in output compression and framing
and the stage 3 counters recorded 1.54 worker-s scattering slot records.

The shadow encoder sampled 128 of 8,696 way blobs at fixed intervals.
Each fragment grouped one way blob's requests to one ID bucket, in
ascending destination order. Its 32,097 fragments held 8,517,136
occurrences and 7,013,722 distinct keys counted per fragment, so 17.7%
of requests could use a previous coordinate reply. Unsigned varints
for destination gaps averaged 1.05 bytes per occurrence.

| Sample layout (MB written before reading back) | Requests | Membership map | Replies | Total |
|---|---:|---:|---:|---:|
| Current 8-byte requests and 12-byte replies | 68.14 | 0 | 102.21 | 170.34 |
| Framed requests and delta-coded replies | 43.24 | 0 | 77.44 | 120.69 |
| Dictionaries and implicit reply slots | 28.31 | 28.20 | 57.39 | 113.89 |

The plain frame model charges an 8-byte request header and 12-byte reply
header per fragment, a `u32` local key per request, the destination gap in
both directions, and eight coordinate bytes per reply. The dictionary
model writes local keys once, emits a separate map of destination gaps and
dictionary ranks for stage 3, and charges eight coordinate bytes plus a
presence bit per reply rank. These estimates include the respective
headers. They exclude extra split-fragment headers at slot boundaries
and model the ordinary positive-key workload without pin counting.

The framed pair reduces modeled scratch bytes by 29.2%, with requests
alone down 36.5%. Dictionaries save a further 5.6% over framed pairs.
In the in-memory sample the plain encoder and decoder took 32.5 and
14.0 worker-ms. Building ranks and writing the map took 192.0 worker-ms,
and decoding gaps and ranks to scatter stand-in coordinates took 26.8
worker-ms. The difference is about 20 ns per occurrence. This prices the
dictionary and scatter work while leaving actual table lookup savings,
scratch I/O, and stage scheduling to an end-to-end trial.

Defer the scratch-format rewrite. Request framing needs compatible
emission and decoding in stages 1 and 2. Reply framing also needs stage 3
scatter changes and a bounded mapping to the existing slot buckets.
Dictionaries add a membership stream and a rank lookup for every
destination. Simple framing accounts for most of the modeled byte
savings. The later [compact request-only trial](#compact-external-request-frames-bygg-2026-11-30-against-68ebf4d8)
measured the standalone request savings. The [compact reply trial](#compact-external-reply-frames-bygg-2026-11-30-against-1070c8d8)
measured the standalone reply savings with explicit destinations.

### Sparse all-node store skips reference collection when it fits (bygg)

Germany `embed-locations --index-type sparse` on bygg, interleaved
`--iterations 1` cells. A is HEAD `31d469b5` and B is the working tree on
`31d469b5`.

Sparse can skip pass 0 when indexdata shows that all raw coordinate pairs
fit within 35 % of the existing page-cache budget and the store has room for
keys and segment metadata. Node ingestion builds a per-blob segment store.
Coordinate domain and duplicate checks run when a way references the ID.
`--inject-prepass` keeps reference collection. The `altw_sparse_all_nodes`
counter reports 1 for the all-node path and 0 for the reference-selected path.

| Arm | Wall | Run |
|---|---|---|
| A | 8.3 s | `e546563d` |
| B | 7.6 s | `0424426e` |
| A | 8.4 s | `3d9532bf` |
| B | 7.6 s | `f00aa3cd` |

Verdict: kept for the fitting regime. Germany wall time fell about 9 %,
while peak anonymous memory rose from 3,365,332 KiB (A) to 7,288,728 KiB
(B), or 3.45 to 7.46 GB. Planet
exceeds the budget on bygg and stays on the reference-selected path.
Germany `verify add-locations-to-ways` passed on B, with sparse and external
agreeing.

#### Japan all-node schedule walks (bygg, 2026-11-29, `655663ea`)

```sh
brokkr bench --iterations 1 embed-locations --dataset japan --variant indexed --index-type sparse
```

Run `09854470` took 4.810 s and wrote 2,608,797,320 bytes. The
`altw_sparse_all_nodes=1` counter and absence of pass 0 confirm the eager
store, which retained 2,409,165,072 bytes of coordinates. There were three
full header walks through the same pinned input.

| Walk | Time | Purpose |
|---|---:|---|
| Sparse estimate | 521 ms | Count nodes for the store decision |
| Relation-member schedule | 18 ms | Select the 28 relation blobs |
| Shared node and output schedule | 21 ms | Plan node ingest and output |

The estimate had 249 cache misses and sampled about 1.47 GB of device
reads. Both later walks recorded zero misses and ran before store
ingestion. The relation phase was 34 ms including member collection,
node ingestion and output took 965 ms, and the remaining output phase
took 3.185 s. Sharing the warm metadata could recover at most about
39 ms (0.8% of wall) in this cell. The first walk would still be needed.
Keep the current walks for the fitting regime. The earlier consolidation
trial remains the record for the reference-selected path.
[Sparse walk history](../blob-density.md#the-walk-term-a-dependency-chain-and-the-read-ahead-that-shortens-it).

### Sparse node blobs decoded once, relation scan before pass 1 (bygg, 2026-11-26, baseline `17304b00`)

Pass 1 used to decode every node blob for the store, and pass 2 decoded it
again to write it (rebuilt unless `--keep-untagged-nodes`); the
relation-member scan ran between them. On indexed input pass 1 is now the
node pass of the output: the relation scan runs first, then one ordered
pool over the output schedule decompresses each node blob once, stores it
and writes it; pass 2 runs over the rest of the schedule. One header walk
(pass 1's own) is gone. `embed-locations --index-type sparse`,
`--iterations 1`, alternating uncommitted variant and `--commit 17304b00`
baseline, each baseline after a variant cell:

| Dataset | Codec | Variant walls | Baseline walls |
|---|---|---|---|
| germany | zlib:6 | 9.9 (`e5a404d2`, first after the build, cold), 8.6 (`0ff60900`), 8.7 (`26788b2b`) s | 9.0 (`722ebd42`), 9.0 (`27dc692e`), 8.9 (`4a901022`) s |
| germany | zstd:1 | 5.8 (`a22775af`), 6.3 (`127883e9`), 6.1 (`b91f7e71`) s | 6.4 (`58619fd3`), 6.4 (`9021b76d`), 6.4 (`326859ac`) s |
| north-america | zlib:6 | 58.5 (`98645544`, first after germany, cold), 44.5 (`09fee7ef`), 42.7 (`29e4c095`) s | 51.1 (`57977a8b`), 51.3 (`8781f15f`), 52.9 (`d6609e6a`) s |

Germany is writer-bound at zlib:6 (workers spend 72 to 77 core-seconds
blocked sending in both arms; reframe and decompress CPU are unchanged),
so the saved decode shows as about 3 % there and about 5 % at zstd:1.
North-america gains about 16 % from the walk order more than the decode:
the baseline's relation scan walked headers cold after pass 1 had evicted
them (`ALTW_REL_MEMBER_SCAN` 3.5 s in `d6609e6a`), while the variant's
walks run warm straight after pass 0 (0.24 s and 0.16 s in `29e4c095`).
Phase split, `29e4c095` against `d6609e6a`: pass 0 5.0 s both; node pass
11.1 s against pass 1 8.9 s plus pass 2's node share; pass 2 24.9 s
against 34.6 s. The cold first cells are each the first after a different
workload and are not compared. `ALTW_PASS1` now spans store and node output,
so it is not comparable with pass-1 figures recorded before this. Verdict:
kept.

### Sparse pass 0 inserts on the workers (bygg, 2026-11-26, baseline `ae651451`)

Pass 0 used to union every way reference on the calling thread
(`altw_pass0_union_ms` was the whole scan: 26.4 s of a 26.5 s planet scan
at `8b260ad2`). Workers now insert each admitted blob's refs into the
shared sets themselves, word-batched atomically, over a reservation sized
from the node blobs' claimed highest ID and capped at 8 IDs per input byte
across the sets (4 each under `--inject-prepass`); refs it does not cover
are unioned serially as before. `embed-locations --index-type sparse
--stop ALTW_PASS0_END`, `--iterations 1`, interleaved baseline
(`--commit HEAD`) and uncommitted variant, after `brokkr fstrim`:

| Dataset | Arm | UUID | Run wall | ALTW_PASS0 | Scan after the walk | Peak anon |
|---|---|---|---|---|---|---|
| planet | baseline | `322568c2` | 36.7 s | 36.5 s | 29.6 s | 3.03 GB |
| planet | variant | `a7b832b8` | 15.5 s | 15.3 s | 9.3 s at 30.4 cores | 2.30 GB |
| planet | variant | `8b1f4c75` | 15.7 s | | | |
| planet | baseline | `a62ae20e` | 36.6 s | | | |

Planet variant counters: 11,614,930,354 refs, 0 spilled,
`altw_pass0_worker_insert_ms` 86.0 s summed over workers, serial union
1 ms. Japan, best of 3 (warm): plain 0.50 s (`b848489a`) against 1.0 s
(`e773b4ea`); `--inject-prepass` 1.0 s (`75716230`) against 2.0 s
(`e149d1a2`). Under prepass the halved factor leaves Japan's top chunks
uncovered: 97.4 M of 322.8 M refs spilled and the serial union took
617 ms, so prepass on extracts of Japan's density is still partly serial;
the factor is the memory envelope (bitmap bytes at most the input size),
not a tuning knob to raise without that argument. Verdict: kept, pass 0
2.4x faster at planet.

### Output blocks pass through the shared cut (bygg, 2026-11-24, baseline `bce05b91`)

Every block a pass-2 or stage-4 worker produces now goes through
`commands/split.rs` `fit_scanned` (one length comparison for a block that
fits) and is collected into a fresh `Vec` per input blob. Planet,
`embed-locations --index-type external`, `--iterations 1`, interleaved
baseline (`--commit HEAD` at `bce05b91`) and uncommitted variant cells,
bygg, untrimmed. `EXTJOIN_STREAMING` (stages 3 and 4, the only code
touched) from `--durations`:

| Cell | Arm | UUID | Wall | EXTJOIN_STREAMING |
|---|---|---|---|---|
| 1 | baseline | `bf4be05e` | 334.5 s | 135.7 s |
| 2 | variant | `bf76913e` | 312.0 s | 135.1 s |
| 3 | baseline | `64b436ce` | 332.5 s | 125.8 s |
| 4 | variant | `99a2becd` | 341.7 s | 131.4 s |

Wall deltas change sign between pairs and are carried by stage 2, which
the change does not touch (167.0 s against 144.8 s in the first pair).
The streaming span moves -0.5 % and +4.4 %, opposite signs: no cost
measurable on normal input. Sparse was not measured; its pass 2 gained the
same per-blob call.

### Sparse pass 1 rank cursor, refused (bygg, 2026-11-26, baseline `406d8e1f`)

Variant: per node blob, seed an iterator at the first node ID with
`iter_numeric_from` and its rank with `numeric_rank`, then advance it along
an ascending node stream counting the members passed, falling back to
`numeric_rank_if_set` on the first descent or after a 64-member gap. It
replaced the per-node `numeric_rank_if_set` (chunk lookup, membership bit,
block prefix plus up to seven word popcounts). Japan,
`embed-locations --index-type sparse --stop ALTW_PASS1_END`,
`--iterations 1`, interleaved uncommitted variant and `--commit HEAD`
cells. `ALTW_PASS1` span from `--durations`:

| Cell | Arm | UUID | ALTW_PASS1 |
|---|---|---|---|
| 1 | variant | `3d6e4083` | 597 ms |
| 2 | baseline | `cbabe6f7` | 608 ms |
| 3 | variant | `75647aa2` | 592 ms |
| 4 | baseline | `a0af6941` | 597 ms |

Medians 594.5 against 602.5 ms, 1.3 %: noise, and both arms kept 28 to 29
cores busy through pass 1. Pass 1 is bound by decode, not by the rank
arithmetic; the cursor was not landed. Not measured: planet, where a larger
rank working set could weigh differently, and a word-aware cursor that skips
members by popcount instead of stepping them. A re-attempt needs a pass-1
attribution showing rank cost first.

### Sparse pass 1 swaps instead of storing (plantasjen, 2026-11-21, baseline `59bfcae3`)

The sparse store's per-slot write became `AtomicU64::swap`, so a duplicate
node ID at a different coordinate is refused instead of resolved by worker
timing. Planet, `embed-locations --index-type sparse --stop ALTW_PASS1_END`,
`--iterations 1`, interleaved baseline (`--commit HEAD` at `59bfcae3`) and
uncommitted variant cells, plantasjen, untrimmed. `ALTW_PASS1` span from
`--durations`:

| Cell | Arm | UUID | ALTW_PASS1 |
|---|---|---|---|
| 1 | baseline | `2dd863d3` | 77.6 s |
| 2 | variant | `e65bb91f` | 76.6 s |
| 3 | baseline | `59ec5f53` | 78.1 s |
| 4 | variant | `74db9676` | 76.7 s |

Variant medians 1.4 s (about 2 %) faster: noise. The swap costs nothing
measurable on sorted planet input, where pass 1 is bounded by decode and
the store's page traffic, not by the write instruction. The external stage-2
duplicate check (one comparison per distinct resolved key, plus one per
blob for the carry) and the apply-changes merge (a `HashMap::insert` that
already returned the old value) were not measured separately.

### Claim checks in add-locations-to-ways and time-filter (bygg, 2026-10-27, commits `5587582a` to `2d4e3404`)

Slice 3 holds every blob add-locations-to-ways decodes to its claim and
time-filter to the sort claim. All cells `--bench 1`, interleaved against
the parent `d0aea1d2` (built through `--commit`), bygg, untrimmed. Worker
counters are summed worker elapsed seconds, not CPU; span CPU is user
core-seconds summed over every sidecar segment of the span
(`scripts/sidecar_span_totals.py`; `scripts/altw_cells.py` tabulates the
counters).

**External, planet: the first commits cost CPU, removed before the final
one.** On `5587582a` stage 2's node extraction, where the shared
`ClaimWalk` ran per tuple, took 101.8 and 102.4 worker-seconds against
85.9 and 86.4 (`1bac7795`, `98b44690`, `2fc0c5da`, `e1b62c8a`), and on
`a4ffa7b3` stage 4's node re-encode, the same walk per node, took 720.8 and
727.3 against 608.2 and 633.7 (`7cbfa307`, `d13ba24d`, `7be2bd68`,
`a228bdb2`), the same sign in every pair. Both now use `AscendingTally`
(one raw compare, a store and a count per ID, decisive because external's
node claims are non-negative).

**Final code, planet external, settling sequence.** Earlier final-code
cells were confounded: a parent cell came first after each idle gap (a
rebuild, the test suite), and pass A, which writes 147 GB of id shards,
was 100 to 110 s on those cells and 150 to 200 s on cells run back to
back, with the same bytes written and less CPU. The sequence below was
agreed to settle it: one conditioning run (`56d0a576`, parent), then
parent and change alternating back to back with builds done beforehand.

| Cell, run order | Wall (s) | Pass A (s) | Stage 2 (s) | Streaming (s) | Streaming user core-s | Stage 2 extract (worker-s) | Stage 4 node re-encode (worker-s) |
|---|---|---|---|---|---|---|---|
| `43a495ea` parent | 571.8 | 173.3 | 206.6 | 183.6 | 2630.0 | 86.5 | 626.5 |
| `439cc375` change | 581.7 | 174.6 | 206.4 | 192.6 | 2636.6 | 89.1 | 643.1 |
| `20efc913` parent | 579.0 | 170.9 | 213.8 | 186.1 | 2717.1 | 86.2 | 634.9 |
| `56736441` change | 622.7 | 180.6 | 223.0 | 211.0 | 2656.3 | 89.0 | 629.4 |
| `cc799657` parent | 594.3 | 186.5 | 214.3 | 185.3 | 2626.2 | 86.3 | 618.9 |
| `50823a3d` change | 564.9 | 168.1 | 206.6 | 182.1 | 2749.2 | 91.6 | 626.5 |

Wall medians 579.0 (parent) against 581.7 s (change), +0.5 %, inside the
noise. Pass A, stage 2 and streaming medians move by +0.8 %, -3.4 % and
+3.9 %, and their user CPU by -2 %, +0.3 % and +0.9 %. The one cost the
data resolves is stage 2's node extraction, 86.3 to 89.1 worker-seconds
(+3.2 %, every change cell above every parent), about half a second of
wall at its 6 workers. Stage 4's node re-encode moves +0.5 % on the
medians, unresolved. The slow change cell `56736441` is slow in streaming
(211.0 s against 186.1 s for the parent before it) with 2.2 % less user
CPU, the same bytes read and written, and read and write throughput about
11 % lower; stage 3 reads, the coordinate-payload preads and stage 4's
preads rise 13 to 20 %: an I/O slowdown, not check CPU. Not explained:
stage 1's way scan, which now runs a `ClaimWalk` per way, is lower on the
change in every cell (median 58.2 against 50.9 worker-seconds).

**Sparse, north-america** (auto routes it to sparse here: store estimate
18.98 GB against an 80 % share of a 27.46 GB budget). Run order parent,
change, change, parent: walls 94.9 (cold page cache: its auto estimate walk
took 33 s), 61.1, 53.7 and 67.9 s (`9c85e66a`, `9943a40e`, `ebab1c11`,
`23b988fc`). Pass 1, which now tallies every node tuple, used 75.5, 75.2,
78.3 and 73.8 user core-seconds and took 10.7, 9.6, 9.6 and 10.8 s: CPU
level, and a wall 1.1 s lower on both change cells that the figures do not
explain (its kernel time is 1 to 3 core-seconds lower). Pass 2 used 501,
498, 495 and 486 user core-seconds; its walls (42.3, 41.9, 36.6, 49.8 s)
follow the store's page-cache residency, not CPU.

**time-filter, planet** (snapshot path, one key compare per element):
175.9, 174.9, 178.2 and 175.4 s, run order parent, change, change, parent
(`1cadc624`, `9bcc192d`, `13aaad48`, `176d004e`), medians +0.5 %.

**diff `-c`**, which now counts single-sided runs from the decoded block:
planet did not fit brokkr's stdout capture when these cells ran, so germany with OSC
4705 stands in: 3.2, 3.1, 3.1 and 3.1 s (`d0e29e64`, `bd8e6362`,
`f4204986`, `9bcdff49`).

## Add-locations-to-ways

The Europe and Planet figures directly below are historical: commit
`69a127f` ran the dense mmap index (16-byte slots, 128 GB of virtual
address space, only touched slots resident), which has since been
removed. The index types that exist now are compared in "Dense vs Sparse
vs External index" and the sections after it.

Commit `69a127f`, plantasjen (30 GB RAM, 8 GB swap).

### Europe (33.6 GB indexed, 4.2B elements)

3.7B nodes read, 149M written, 3.57B dropped. 453M ways, 8.2M relations.
1029 passthrough blobs, 521K decoded. 0 missing locations.

| I/O Mode | Time |
|----------|------|
| Buffered | **2565s** (42m45s) |
| `--direct-io` | 2611s (+2%) |

### Planet (87.7 GB indexed, 11.6B elements)

10.4B nodes read, 285M written, 10.2B dropped. 1.17B ways, 14.1M relations.
452 passthrough blobs, 50K decoded. 0 missing locations.
Output: 88.4 GB (+0.7% from embedded way-node coordinates).

| I/O Mode | Time |
|----------|------|
| Buffered | **5773s** (96m) |

Planet on 30 GB host with 8 GB swap - memory-latency-bound (page faults on
sparse mmap index), not compute-bound. Production host (64 GB RAM) should be
well under an hour.

`--direct-io` provides no benefit for ALTW - workload is compute/memory-bound,
not I/O-bound. Sequential I/O benefits from page cache prefetch.

### Dense vs Sparse vs External index (plantasjen, historical)

The `dense` index type has since been removed (`b70dd8c`): the rank-indexed
flat sparse index beat it at every measured scale and also works where dense
could not. `--index-type dense` now errors. The Dense column below is the
historical measurement from when it existed, kept as a record; the Sparse
column is the pre-rank-flat sparse, so those numbers are also superseded.
Current sparse and external figures are in the sections that follow.

| Dataset | Dense | Sparse | External | Commit |
|---------|-------|--------|----------|--------|
| Denmark (465 MB) | **6.8s** | 14.1s | 14s | `ee9b19f` |
| Japan (2.4 GB) | **42s** | - | - | `b3e8bf7` (node scanner) |
| Europe (33.6 GB) | 2,940s (49m)* | 6,453s (107m) | **400s (6.7 min)** | `3d977a0` |
| Planet (87.7 GB) | 5,773s (96m)* | - | **953s (15.9 min)**, 8.7 GB peak anon | `3d977a0` |

*Dense at Europe scale thrashes on 30 GB host (mmap working set ~16 GB > available
RAM). Japan 42s is with node-only scanner for pass 1 (commit `b3e8bf7`, previously
72s with pipelined PrimitiveBlock). Europe 2,940s is also with node scanner but
mmap thrashing dominates.

*Planet with dense thrashes on 30 GB host (memory-latency-bound).

Dense was fastest when the working set fit in RAM. External uses ~1.6 GB
anon RSS at Europe scale via 4-stage radix join pipeline (node-only wire
scanner for stage 2, scatter buffer for stage 3, sequential reader for
stage 4).

External's anon figures exclude the per-way ref-count sidecar, which
stages 3 and 4 read through a read-only mmap of the scratch file. Its
pages are file-backed and reclaimable: they show in RSS as file pages,
not in peak anon, and under memory pressure they are dropped and
re-read rather than swapped. The anonymous part of that index is one
byte offset per way blob. Before the mmap the whole encoded sidecar
was read into heap and counted in anon, so anon peaks recorded before
the change and after it are not directly comparable on this term.
The blob-order slot-start prefix vector (one `u64` per way blob) is
still anonymous.

Current Europe external baseline on `main` (post-A1 commit `0dc8ae1`):
**270.8 s** (`4m31s`, UUID `0b89f986`, `--bench 1`). A1 (rankless
node-ID bucketed stage 1+2, landed 2026-04-25) cut europe from
291.6 s at `6d71053` (-7.1 %) by replacing the two-pass way scan +
rank index with single-pass IdRecord emission and a streaming
merge-walk.

**Historical crossover point** (dense no longer exists): between Japan
(2.4 GB, dense 2x faster) and Europe (33.6 GB, external 7.4x faster). At
Europe scale, dense's mmap working set (~16 GB) exceeded available RAM,
causing thrashing. External's sequential I/O stays bounded.

### Sparse `MADV_RANDOM` on the coord store (europe, plantasjen, 2026-07-16, commit `25cb0df`)

Pass 2's random lookups no longer pay kernel readahead speculation: the
store mapping is advised `MADV_RANDOM` once pass 1 has populated it.
Adjudicated on the matched quiet pair (cells adjacent, same day,
post-trim). Four further same-day cells (`53763e55`, `7027481c`,
`9a72b914`, `6b9942e5`) ran under host load and adjudicate nothing
arm-vs-arm on wall, though every probe cell, the memory-pressured one
included, read fewer pass-2 bytes than the best baseline cell:

| | probe `3027542f` (`25cb0df`) | baseline `c45b45ee` (`13910d2`) | delta |
|---|---:|---:|---:|
| pass 2 minus schedule walk | 231.2 s | 260.8 s | **-11.3 %** |
| pass-2 disk read | 260 GB | 600 GB | **-57 %** |
| pass-2 KB per major fault | ~4.8 | ~43 | mechanism confirmed |
| total wall | **359 s** | 384 s | -6.5 % |

**359 s (`3027542f`) is the current europe sparse reference** (quiet
host, post-trim, `--bench 1`), superseding 363.1 s (`4ac11326`) as
bookkeeping only - the cells are not comparable. Caveat carried from
the adjudication: under severe external memory pressure the
no-readahead trade multiplies synchronous fault round-trips (104 M vs
54 M faults for identical work in the contaminated cell) and the wall
win can invert; inputs whose store fits comfortably in RAM are
unaffected either way.

### Auto routing threshold: sparse store versus page-cache budget (plantasjen, commit `dcc445e`, 2026-07-14)

The measurements behind `--index-type auto` and `AUTO_STORE_BUDGET_PCT`
(the routing rule itself is in [pipeline.md](../pipeline.md)). Sparse versus
external walls:

| Dataset | sparse store | sparse | external | winner |
|---|---:|---:|---:|---|
| germany | 3.32 GB | 25.7 s | 25.2 s | tie |
| north-america | 18.75 GB | **116.4 s** | 158.3 s | sparse, -26 % |
| europe | 28.94 GB | 363.1 s (`4ac11326`) | **285.7 s** (`cdfa9453`) | external |

The germany and north-america rows are matched `--bench 1` pairs. The
europe row is not matched (sparse `--bench 1`, external `--bench 3`), so
its margin is overstated; the ordering is not in doubt. The walls are
non-monotonic in store size, so the threshold is set from where sparse
pass 2 goes nonlinear rather than from where the walls cross. Per-ref
cost of sparse pass 2's random store lookups (`way_reframe_ms`
cumulative over refs):

| Dataset | store | refs | per ref |
|---|---:|---:|---:|
| north-america | 18.75 GB | 2.60 B | 0.145 us |
| europe | 28.94 GB | 4.37 B | **0.772 us** |

5.3x the per-ref cost for 1.68x the refs. With roughly 2-3 GB of anon
held outside the store, the measuring host's page-cache budget was about
25 GB: north-america's store sat near 75 % of it and stayed linear,
europe's near 116 % and thrashed. These two points bracket the knee
without locating it; 80 % is a choice inside the bracket biased toward
external, because routing a smallish input to external wastes seconds
while routing an oversized one to sparse costs minutes. The threshold is
relative to runtime available memory, never a byte constant fitted to
this host.

### Compression axis (Europe external, plantasjen, `--bench 1`)

| Compression | Wall | Peak anon | UUID | Commit | Δ vs zlib:6 |
|---|---:|---:|---|---|---:|
| `zlib:6` (default) | 270.8 s | n/a | `0b89f986` | `0dc8ae1` (post-A1) | - |
| `none` | **246.8 s** (`4m07s`) | 6.5 GB | `16c35911` | `4fc8e35` | -24.0 s, -8.9 % |
| `zstd:1` | **233.3 s** (`3m53s`) | 6.6 GB | `e2fba1bf` | `4fc8e35` | -37.5 s, -13.9 % |

The zlib:6 row was measured at an earlier commit (`0dc8ae1`); the
none/zstd:1 rows pin the compression-axis comparison to `4fc8e35`
(2026-04-27 overnight) but the cross-commit zlib:6 reference is not
co-pinned. Order of magnitude matches the prior 2026-04-14 finding
(419 s zlib:6 → 379 s zstd:1, -9.5 %, at the older `f3c53a34`/`66e43a11`
baselines): zstd:1 wins by relieving consumer/compression saturation
in stage 4, with similar output size.

> **This table is Europe-only and does not generalise to planet.** The
> 2026-07-14 planet cell (`0e9d93cc` vs `ed5dd6c5`, both `dcc445e`)
> found the planet streaming phase is *not* compression-bound: -80 % of
> compression CPU bought <=5 % of streaming wall, and the constraint
> moved to stage-3 -> stage-4 payload readiness instead. The "relieving
> consumer/compression saturation" mechanism above is real at europe and
> absent at planet. See the planet compression-ceiling callout below the
> planet baselines table before quoting -13.9 % at any other scale.

### altw external raw scanners read fallibly (bygg, 2026-10-31)

`e61e0ad7` replaced the external join's zipped `PackedSint64Iter`s (which
swallowed decode errors) with three `read_varint`s in lockstep. `brokkr
add-locations-to-ways --dataset planet --index-type external --bench 1`,
`--commit` cells, after `sudo fstrim -av`, two pairs in opposite order:

| Pair | `2ba3e170` (parent) | `e61e0ad7` | Delta | UUIDs |
|---|---:|---:|---:|---|
| 1 (parent first) | 369.9 s | 388.7 s | +5.1 % | `b3cc51d6` `ae2ba447` |
| 2 (change first) | 360.1 s | 352.3 s | -2.2 % | `2cda149e` `764b7ba2` |

Pair 1 is confounded by cell position: stage 1 pass A took 32.4 s in the
first cell (the first after the trim) and 96.9 s in the second, more than
the whole wall delta, while stage 2 ran 13 % faster on the change. This
was first read as the relation scan swinging (20 s against 87 s); that
figure is the `--human` row labelled `EXTJOIN_RELATION_SCAN_END`, which is
the segment that begins at that marker, the rest of pass A. The scan's own
START/END span is 12.0 and 10.3 s. In pair 2 both cells follow another
altw cell, pass A is 65.7 and 62.7 s, and stage 1, 2 and 4 are level or
slightly faster on the change. The whole-command walls cannot resolve a
cost below the position effect; the phase split shows none. Next section
for the position effect.

### altw external run history with the stored host trace (bygg, 2026-12-01, at `6c86e50c`)

Re-measures the two sections below with brokkr's per-iteration host
trace (`brokkr results UUID`: start Dirty and Writeback, their peaks,
the scratch device's writes and mean write wait). Both runs are
`brokkr bench --iterations 4 embed-locations --dataset planet
--index-type external` on one build (artifact `8d442313`), iterations
back to back. Untrimmed: one `brokkr fstrim` before the run, none
between iterations (`ea41f46b`). Trimmed: `--fstrim yes`, the bench's
hook trimming scratch before every iteration, outside the wall
(`cb27b6ef`, run straight after the untrimmed one, no suite-head trim).

| Iteration | Untrimmed wall | Pass A | Stage 2 | Write wait | Trimmed wall | Pass A | Stage 2 | Write wait |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 272.1 s | 18.5 s | 112.2 s | 7.7 ms | 286.4 s | 18.2 s | 126.8 s | 8.0 ms |
| 2 | 311.7 s | 36.9 s | 128.6 s | 23.0 ms | 272.3 s | 27.6 s | 112.3 s | 10.3 ms |
| 3 | 329.8 s | 48.0 s | 135.6 s | 25.6 ms | 273.9 s | 28.5 s | 112.0 s | 11.4 ms |
| 4 | 333.8 s | 50.1 s | 140.4 s | 23.7 ms | 274.3 s | 28.8 s | 111.8 s | 11.4 ms |

Every iteration of both runs started with Dirty at 0-11 MB and Writeback
at about zero, and wrote 313-317 GB to the scratch device. So a large
inherited kernel writeback backlog is ruled out as the cause of the
swing, and the work is the same in every cell; what moves is the
device's mean write wait, which roughly triples in the untrimmed chain
and stays at 8-11 ms when each iteration is trimmed. Untrimmed, the wall
drifts 62 s over four cells and saturates by the third; trimmed, the last
three iterations sit within 2 s of each other. The first trimmed
iteration (after a trim that freed 567 GB, the untrimmed run's leftover)
ran 14 s slower, in stage 2, and its pass A was the fastest; one cell
does not say why. Host counters still cannot separate trim debt, drive
cache exhaustion and controller GC, and the hook also syncs and adds
the trim's 33-71 s of elapsed time, so recovery is attributed to the
trim step as observed, not to discard as a mechanism.

Measurement consequence: a planet altw external A/B runs with
`--fstrim yes` on every competitor, which also works inside one
`brokkr bench --rounds` invocation, where a `brokkr fstrim` between
cells cannot reach. For `ea41f46b` and `cb27b6ef`, every stored
predecessor line reads "no earlier cell recorded on this host" because of
a brokkr cursor bug fixed in brokkr `be874d39`; the predecessor order for
these runs came from the recorded run sequence. Later runs name their
predecessor in the trace.

### altw external pass A swings with run history (bygg, 2026-10-31)

`brokkr add-locations-to-ways --dataset planet --index-type external
--bench 1`, `8ccb3a2e`, two cells back to back (about 6 s apart) right
after a `sudo fstrim -av`:

| Cell | Wall | Pass A | Relation scan | `s1a_pread_ms` | `s1a_id_shard_write_ms` | UUID |
|---|---:|---:|---:|---:|---:|---|
| 1 (first after trim) | 316.9 s | 32.4 s | 9.9 s | 147,288 | 558,332 | `a12a2f7d` |
| 2 | 353.4 s | 73.5 s | 12.7 s | 598,979 | 1,318,963 | `4cd2eddf` |

Pass A explains the whole 36.5 s wall delta; stage 2 and stage 4 are
within a few seconds. Pass A's work is byte-identical in every cell: 29.2
GB pread in 17,529 calls and 149.2 GB of id shards written in about
573,000 calls; only the time inside those calls moves (thread-cumulative
ms above). The same split holds across the twelve planet cells of
2026-10-30/31: the relation scan's span is 7-13 s in every one, pass A is
32-33 s in the cells that follow a different command, a long idle or a
trim (`13668dda`, `cf58d02e`, `b3cc51d6`) and 51-111 s in every cell that
follows another altw external cell or a large writer.

It is not input page cache. Per-process `/proc` io for `b3cc51d6` (fast)
and `ae2ba447` (slow, 5 s later) shows both reading about 28 GB from disk
during pass A, the whole way section; the slow cell did not lose cached
input and the fast one did not reuse any (the host has about 32 GB of RAM).
What differs is the rate at which pass A dirties shard pages: about 4.6
GB/s against 1.5 GB/s, steady across the pass. That is a dirtying rate
under kernel throttling, not a measured device rate. Each planet cell
writes and deletes hundreds of GB of scratch on an ext4 mount without
`discard`, so the freed blocks stay untrimmed until the next `fstrim`.
Trim debt, an exhausted drive write cache, controller GC and inherited
writeback state are not separated by these cells; that would need a trim
between consecutive cells, with device throughput and Dirty/Writeback
recorded.

Consequence for measurement: on this host, an altw external cell that
follows a scratch-heavy cell has run 30-80 s slower in pass A than one
that follows a trim or rest (11.5 % of wall in the pair above). A matched A/B must balance what precedes
each arm (predecessor workload and first-after-trim position), not only
alternate arms; when the arms write different scratch volumes, alternation
alone does not balance it. Read pass A against the rest of the command
before attributing a wall delta to code. Pass A's scratch volume was more
than it needed to be: the packed id-shard record below cuts it by a third.
The trim-between-cells chain further below ("pass A after a trim or after
another cell") narrows the mechanism.

### Packed id-shard records (bygg, 2026-11-09)

Pass A's id-shard record went from three `u32` fields (12 bytes) to one
`u64` word whose field widths are sized per run (`IdCodec` in
`crates/lib/src/commands/altw/external/mod.rs`; planet: 26-bit local id, 18-bit blob
ordinal, 19-bit slot, closure bit), with a second word only for a slot
that does not fit. Planet: 12,435,459,911 records, zero escaped, id shards
149.2 GB -> 99.5 GB written in pass A and read back in stage 2.

`brokkr add-locations-to-ways --dataset planet --index-type external
--bench 1`, baseline `0182566d` as a `--commit HEAD` worktree build
(brokkr#105 applies to it), variant uncommitted `--force` on the main tree,
five cells back to back, untrimmed (sudo refused in the session), in run
order:

| Cell | Wall | Pass A | Stage 2 | Shard write rate | ID |
|---|---:|---:|---:|---:|---|
| packed 1 (after unrelated cells) | 301.2 s | 22.3 s | 147.2 s | 4.5 GB/s | unstored |
| 12-byte 1 | 336.2 s | 41.5 s | 163.8 s | 3.6 GB/s | `39608b9a` |
| packed 2 | 335.9 s | 43.1 s | 159.2 s | 2.3 GB/s | unstored |
| 12-byte 2 | 370.9 s | 65.6 s | 169.9 s | 2.3 GB/s | `a0259d8c` |
| packed 3 | 367.0 s | 54.9 s | 164.3 s | 1.8 GB/s | unstored |

(Shard write rate is bytes written over the pass A span.) Every cell ran
slower than the one before it, by about 17 s, whichever arm it was: the
run-history drift of the section above. Against the mean of its two
neighbours, packed 2 is -17.6 s wall (-5.0 %) and -10.5 s in pass A;
across all five, drift-corrected, packed is about -19 s wall and -13 s
pass A (-25 %), and every adjacent pair has the packed cell faster or
equal. Stage 2 also gains (one third fewer bytes to read, and it now reads
and decodes one shard at a time). Peak anon 11.67 against 11.35 GB in the
last pair (stage 4's peak, not shards). The wall figure carries the
worktree-build confound; pass A, bound by scratch writes, is the clean
part of the result.

### altw external pass A after a trim or after another cell (bygg, 2026-11-09, at `098c89cb`)

`brokkr add-locations-to-ways --dataset planet --index-type external
--bench 1`, six stored cells in one chain, each preceded by the previous
cell, no `sync`. "Trim" is `sudo fstrim -av` between the previous cell
and launch; "no trim" launches a few seconds after the previous cell
ends. Drive: WD_BLACK SN850X 4 TB, ext4 without `discard`, 55 % used.
`/proc/meminfo` read at the boundaries showed about 12 MB Dirty and zero
Writeback. Seconds (shard write is `s1a_id_shard_write_ms`, summed over
threads):

| Cell | Before it | Trimmed | Pass A | Shard write | Stage 2 | Wall | UUID |
|---|---|---:|---:|---:|---:|---:|---|
| 1 | trim | 13.6 GiB | 22.6 | 163 | 129.9 | 276.4 | `6bf4f504` |
| 2 | no trim | - | 41.5 | 474 | 160.4 | 327.4 | `a2261b63` |
| 3 | trim, a few s | 600 GiB | 23.2 | 246 | 139.7 | 284.3 | `3b0b7eac` |
| 4 | no trim | - | 36.1 | 419 | 143.3 | 313.7 | `8bfccb49` |
| 5 | no trim | - | 41.2 | 641 | 150.9 | 315.9 | `32bd503e` |
| 6 | trim, over 120 s | 828 GiB | 29.3 | 349 | 145.0 | 290.4 | `6b7b97c5` |

Every trimmed cell's pass A is faster than every untrimmed one's, and
cell 5 shows the slow state persists through an untrimmed predecessor.
Cell 3 is the strongest contrast: a trim of a few seconds took pass A
from 41.5 to 23.2 s, where a few seconds without a trim left it at 36-41
s. Stage 2 moves the same way but less, so not the whole wall delta is
pass A. What this does and does not establish:

- A large inherited kernel dirty-page backlog at launch is ruled out by
  the boundary readings. Dirty throttling during pass A and outstanding
  device-side work are not.
- The no-trim arms were not given a gap matched to the trim's duration,
  and no idle-only rest cell was run, so trim is not isolated from
  elapsed time; cell 6 combines a trim with a gap over two minutes and
  apportions nothing between them. The finding is a short-gap
  trim-associated recovery, from one ordered chain.
- Host counters cannot see inside the drive, so trim debt and
  trim-enabled cache or GC recovery are not separated.

No code change follows: the library cannot trim (FITRIM needs
`CAP_SYS_ADMIN` and acts on the whole filesystem) and `discard` is host
mount policy. Reducing scratch bytes does reduce the exposure (the
packed records above). Sharing the shard files instead of keeping them
per worker was tried and refused (next section). Measurement consequence:
trim before every altw external cell of a matched A/B on this host, not
only before the suite; the bench's `--fstrim yes` now does it (the
2026-12-01 section above).

### altw external from `098c89cb` to `53360af4`, matched (bygg, 2026-11-09)

The README campaign's altw external cell (`2bf49e1d`, 301.6 s) came in
25 s behind the 276.4 s of cell 1 above. Its `sidecar --compare` against
`6bf4f504` put the gap in the relation scan (11.1 to 21.0 s at half the
cores) and in stage-4 segments that read several GB more from disk, with
no host difference annotated: a cache- or drive-state shape, not a code
one. It had followed a trim, but after two scratch-heavy apply-changes
cells. Matched check: four `--bench 1` cells, A B B A, `sudo fstrim -av`
before each, A = `--commit 098c89cb`, B = HEAD.

| Order | Arm | Wall | Peak anon | UUID |
|---|---|---:|---:|---|
| 1 | `098c89cb` | 282.6 s | - | `7cb3f140` |
| 2 | `53360af4` | 292.8 s | 11.1 GiB | `d9bdc5d7` |
| 3 | `53360af4` | 295.7 s | 11.0 GiB | `72ee9cd9` |
| 4 | `098c89cb` | 296.5 s | - | `167ee35f` |

B averages 294.3 s against 289.6 s, 1.6 %, and the pairs disagree in sign
(B +3.6 %, then -0.3 %). Not a regression. The A arm alone spans 282.6 to
296.5 s on identical code, so the trimmed band at planet is about 280-300
s; 276.4 s and 301.6 s are its edges. The README row is the B median,
294 s.

### Shared per-bucket id shards, refused (bygg, 2026-11-09, against `09c86a56`)

The variant replaced pass A's per-worker x 256 id-shard files with one
file per id bucket shared by every worker: 256 files and a fixed
256 + 64 descriptor need whatever the worker count, worker-local batches
of 128 KiB per bucket appended with `write_all` under a per-bucket
mutex (wait counted as `s1a_id_shard_lock_wait_ns`), no `BufWriter`, and
stage 2 streaming each bucket's one file in 8 MiB chunks. Its pass A
batch RAM bound was 30 x 256 x 128 KiB = 960 MiB against about 1.9 GiB of
`BufWriter`s. Gate green and `brokkr run --with pbfhogg pbfhogg-verify -- add-locations-to-ways
--mode external` on denmark passed. Planet, `--bench 1`, 30 workers,
99.5 GB of shard bytes in every cell, baseline as `--commit HEAD`
(brokkr#105 applies to its CPU phases), variant uncommitted with
`--force`, so its cells are unstored. Seconds; shard write and lock wait
are summed over threads:

| Cell | Arm | Before it | Pass A | Shard write | Write calls | Lock wait | Wall | UUID |
|---|---|---|---:|---:|---:|---:|---:|---|
| 1 | baseline | trim (359 GiB), after check-refs | 22.2 | 225 | 383,414 | - | 282.6 | `c3ed0b50` |
| 2 | shared | trim (529 GiB), after cell 1 | 28.2 | 27 | 762,897 | 241 | 289.1 | unstored |
| 3 | baseline | no trim, after cell 2 | 22.6 | 232 | 383,362 | - | 288.3 | `ffdca8a8` |
| 4 | shared | no trim, after cell 3 | 35.1 | 38 | 762,849 | 386 | 303.5 | unstored |

Pass A lost 6.0 s (27 %) after a trim and 12.5 s (55 %) without one.
Whole-command wall lost 2.3 % and 5.3 %. Summed pread time also rose,
162 to 299 s in the trimmed pair. The time the baseline spent in shard
writes moved into lock waits: workers queue on common buckets. Not
separated: whether they queue because adjacent way blobs reference the
same node-ID buckets, because a holder stalls (dirty throttling inside a
write, being descheduled under the lock), or in the final drain, where
every worker walks the buckets in the same order. A buffered ext4 write
holds the inode lock for its copy, so appending at atomically reserved
offsets to the same shared files without a mutex would queue the same
way. Cell 3 also shows that untrimmed does not always mean slow: the
baseline's pass A was 22.6 s untrimmed after a trimmed cell.

Ruling: the shared-file topology is refused at this batch size and lock
granularity. The later [private descriptor cache trial](#external-stage-1-private-descriptor-cache-bygg-2026-11-29-against-9d24d963)
kept each inode single-writer and bounded the open descriptors. Striping a
bucket across several files was left open.

### External stage 1 worker cap (bygg, 2026-10-28)

Question: should external stage 1 pass A cap its worker count like stages
2 and 3 do? Uncapped it runs host parallelism minus 2, 30 workers on bygg,
each owning one 256 KiB writer per id bucket: 7,680 shard files and about
1.9 GiB of shard buffers. Arm A is `49a03ebb` (uncapped); arm B is
`fea271fd` (cap 8 applied before the descriptor request; a measurement
commit whose code was not kept). Planet, `--index-type external`,
`--bench 1`, alternating A then B, untrimmed. Seconds:

| Pair | Arm | UUID | Wall | Pass A | Stage 2 | Streaming |
|---|---|---|---:|---:|---:|---:|
| 1 | A uncapped | `2cf75884` | 546.7 | 114.6 | 210.9 | 212.4 |
| 1 | B cap 8 | `d05cddff` | 599.7 | 144.1 | 224.8 | 222.6 |
| 2 | A uncapped | `3ccbb592` | 708.0 | 226.0 | 238.9 | 234.9 |
| 2 | B cap 8 | `eed6408f` | 676.3 | 224.7 | 227.1 | 216.2 |
| 3 | A uncapped | `b302f622` | 728.0 | 225.0 | 248.1 | 246.5 |
| 3 | B cap 8 | `c83e69bd` | 701.3 | 221.2 | 244.0 | 227.7 |

Wall medians 708.0 (A) against 676.3 s (B), signs +, -, -. Pass A tied in
the slow-drive pairs and lost 26 % under the cap in the one fast-drive
pair, where at 8 workers each worker's serial pread, decode and emit chain
had less company to hide it (cumulative pread 461 s at 8 workers against
289 s at 30). Cumulative shard write time collapses with the cap (pair 2:
6,050 against 746 worker-seconds) because fewer workers sit in `write()`
at once; these are occupancy figures, not device service time. The cap's
wall wins in pairs 2 and 3 sit in stage 2 and streaming, opposite in sign
to pair 1 and smaller than the drift between consecutive cells.

Verdict: a cap of 8 did not show a reliable whole-command improvement, and
stage 1 stays uncapped on the CPU side.
This does not show that 30 workers are free when the drive is slow, only
that capping did not pay. The later [private descriptor cache trial](#external-stage-1-private-descriptor-cache-bygg-2026-11-29-against-9d24d963)
decoupled open descriptors from worker count under a process limit.
Producer-private request extents later decoupled file count and buffer
RAM from the bucket count.

### Eager passthrough under `--keep-untagged-nodes` (bygg, 2026-11-09, at `b58e8ef3`)

The case the eager `before_item` above targets: altw external with
`--keep-untagged-nodes`, where stage 4 copies 33,287 node and relation
blobs (62.6 GB, `s4_passthrough_pread_ms` 51.4 s) between 17,529 decoded
way blobs. Arms: the tree's eager hook against an uncommitted lazy
variant that calls `before_item(k)` only once task `k`'s result is
popped, before its error is unwrapped (the pre-`e91e5f11` placement).
Both arms carry the read-ahead advice change of the next entry. Planet
reindexed input, `--bench 1`, `--force` (unstored), `sudo fstrim -av`
before every cell, order eager, lazy, lazy, eager. Seconds:

| Cell | Arm | Wall | Pass A | Stage 2 | Streaming (stages 3+4) | `WAIT_S4_SEND` total |
|---|---|---:|---:|---:|---:|---:|
| 1 | eager | 302.5 | 22.3 | 130.0 | 142.8 | 135.1 |
| 2 | lazy | 302.6 | 22.1 | 130.9 | 142.3 | 136.8 |
| 3 | lazy | 324.4 | 28.3 | 144.5 | 145.1 | 139.4 |
| 4 | eager | 297.5 | 22.4 | 129.1 | 138.7 | 133.3 |

`EXTJOIN_STAGE4` shares its START/END with `EXTJOIN_STAGE3`, so the
streaming span is stage 3's: stage 4's workers spend about 135 s of it
summed in `WAIT_S4_SEND`, and the consumer's own write time
(`s4_consumer_write_ms` about 64 s in both arms) fits inside the span
either way. Cell 3 is slow in every phase, pass A and stage 2 included,
which no stage 4 change reaches: drive state. Verdict: no measurable
effect; the passthrough copy is hidden behind stage 3 whether it runs
ahead of the next result or not. The eager hook stays, for its error
ordering and liveness contract, not for speed.

### Read-ahead advice after the credit (bygg, 2026-11-09, at `b58e8ef3`)

`ClassifyConsumer::on_advance` issues the sliding `POSIX_FADV_WILLNEED`
on the ordered pool's consumer thread. It ran before the consumed
result's credit was published, so a slow advice call held back workers
parked at the window. It now runs after `gate.advance`. Every task newly
admitted by a credit lies inside the byte window an earlier call already
advised, unless the schedule jumps more than `WILLNEED_WINDOW_BYTES`
between adjacent tasks, and advice issued in the instant before
admission gives such a task no lead either way. New counter
`fadvise_willneed_wait_ns`: the time the advising thread spends inside
the syscall (not the read-ahead I/O, not reclaim alone), emitted once per
advising pass. Variant (advice before credit, the old order) and tree
both uncommitted with the counter, `--force`, `cat --clean`. Seconds;
window and advice as % of wall:

| Dataset | Arm | Wall | `ordered_pool_window` | `fadvise_willneed` |
|---|---|---:|---:|---:|
| planet reindexed | after credit | 142.7 | 0 | 1.96 (1.4 %) |
| planet reindexed | before credit | 142.1 | 0 | 1.99 (1.4 %) |
| germany | before credit (first after planet, cold) | 8.9 | 1.07 (12 %) | 0.21 |
| germany | after credit | 7.0 | 0.91 (13 %) | 0.03 |
| germany | before credit | 7.0 | 1.01 (15 %) | 0.03 |
| germany | after credit | 7.1 | | |

An earlier planet cell of the tree arm before the counter was wired
measured 142.8 s. Verdict: no difference outside noise. The germany
window column is a sum of every worker's parked time divided by the
wall, so the percentages read about thirty times high: against the 30
workers' roughly 199 worker-seconds in the ordered pass, 0.8 to 1.1 s
parked is about 0.4 %, and removing it could gain at most about 27 ms of
wall, or about 150 ms if every idle core in the ways segment were
counted (2026-11-10, on stored sidecar `ccc17685`). The window does not
bind germany; its wall goes to decode and encode at about 30 cores, a
cold schedule walk and the final flush. On planet the consumer spends 2 s of a 143 s wall
in advice, 1.4 %, with `ordered_pool_result_recv` at 90 %: the consumer
placement is not a cost, and neither a worker-side cursor nor a dedicated
advisor thread has a cost to recover. Whether the advice pays at all on
the ordered pools is not decided by these cells.

## History

### External node output from stage 2, refused (bygg, baseline `5973bfc4`)

The experiment moved node output into stage 2. With
`--keep-untagged-nodes`, it forwarded node frames verbatim. In default
mode it rebuilt retained nodes from the bytes stage 2 had already
decompressed. Stage 4 read only way and relation frames. The reorder
budget was 512 MiB in the experimental working tree on `5973bfc4` on bygg.

Planet `embed-locations --index-type external`, after one fstrim on bygg:

| Mode | Baseline `5973bfc4` (bygg) | Experimental working tree on `5973bfc4` (bygg) |
|---|---|---|
| Default, first pair | 4m42s (`a016e9ce`) | 5m17s (`8a5dbe3a`) |
| Default, second pair | 5m12s (`d4425564`) | 5m50s (`bd941b54`) |
| `--keep-untagged-nodes yes` | 6m08s (`874e9f55`) | 6m11s (`12f30a2a`) |

| Span | Baseline `5973bfc4` (bygg, `d4425564`) | Experimental working tree on `5973bfc4` (bygg, `bd941b54`) |
|---|---|---|
| `EXTJOIN_STAGE2` | 132.6 s | 186.0 s |
| `EXTJOIN_STREAMING` | 122.0 s | 107.2 s |

Default mode was slower in both pairs. Moving node filtering and
re-encoding onto stage 2's capped six workers increased its span by
more than streaming saved. Keeping untagged nodes was neutral.
This design was refused. A retry needs independent encoder admission
outside stage 2's cap and evidence that stage 4 node work contributes
materially to the wall time.

### External packed per-way payloads, inconclusive (bygg, baseline `d64b3548`)

The uncommitted variant writes complete packed latitude, longitude and pin
fields per way in stage 3, allowing stage 4 to append one range per way. The
scratch precheck uses a worst case of 18 bytes per ref, raising the planet
free-space threshold from 266.39 GiB to 347.46 GiB on bygg. The measured
planet payload grew by 4.70 GB.

`embed-locations --dataset planet --index-type external`, `--iterations 1`,
on bygg after one `fstrim`. A is HEAD `d64b3548` and B is the experimental
working tree on `d64b3548`.

| Arm | Wall | Stage 1 | Streaming stages 3 and 4 | Run |
|---|---:|---:|---:|---|
| A | 5m20s | 22.9 s | 143.0 s | `3dca1454` |
| B | 5m42s | 49.0 s | 130.8 s | `c28f2a08` |
| A | 5m50s | 56.0 s | 132.4 s | `6131f50d` |
| B | 6m27s | 63.7 s | 147.3 s | `6669d313` |

Stage 1 ran identical code and slowed in every successive cell. Drive-state
drift dominates the wall comparison, and the streaming span moved in opposite
directions across the two pairs. The trial was inconclusive. The later
[stage 4 budget](#stage-4-packed-per-way-payload-budget-bygg-2026-11-29-499b7f53)
closed the packed per-way format. Denmark and Germany
`verify add-locations-to-ways --mode external` passed on B.

### Add-locations-to-ways

#### Slot bucket counts from stage 2's manifest (baseline `ca672c71`, bygg, 2026-11-18)

Stage 3 takes each slot bucket's entry count from stage 2's committed
counts instead of a `stat` per bucket, reads exactly that many bytes plus
a one-byte probe, and stage 2's slot writers close before streaming. That
is per-bucket work, not per-entry work. `embed-locations --dataset planet
--index-type external`, `--iterations 1`, no trim available; A built with
`--commit ca672c71`, B the uncommitted variant on it. Wall and the
`EXTJOIN_STAGE1` and `EXTJOIN_STREAMING` spans (stage 1 is code the change
does not touch; streaming holds stage 3):

| Cell | UUID | Wall | Stage 1 | Streaming |
|---|---|---:|---:|---:|
| A1 | `2476b356` | 312 s | 22.6 s | 129.5 s |
| B1 | `83af586a` | 342 s | 27.5 s | 142.2 s |
| A2 | `c8852ded` | 371 s | 58.8 s | 138.5 s |
| B2 | `dda5f930` | 419 s | 72.4 s | 162.3 s |
| B3 | `23bc3f11` | 434 s | 78.8 s | 160.8 s |
| A3 | `ace6cfbb` | 423 s | 77.4 s | 155.9 s |
| A4 | `64654984` | 430 s | 74.1 s | 159.9 s |
| B4 | `2e6e0a67` | 435 s | 83.0 s | 158.4 s |

Every cell ran slower than the one before it until about B3. That is drive
state from back-to-back planet scratch with no trim, and it penalised each
B that followed an A, in the untouched stage 1 as much as in streaming.
Once the drift levelled off, the pairs read +2.6 % (B first) and +1.2 %
(A first) on wall, and B4's streaming span is 1.5 s shorter than A4's.
Neutral: no cost on the measured path.

#### External joins negative IDs (baseline `69f83b46`, bygg, 2026-11-18)

The external join gained two node-key families, the metadata-scan decode
of a node blob straddling zero, per-family span lists in stage 2, and a
wide record path; positive input keeps the packed record, one family and
no decode. `embed-locations --dataset germany --index-type external`,
`--iterations 1`, after `fstrim -av`, in A B B A order; A built with
`--commit 69f83b46`, B the uncommitted variant on it.

| Cell | UUID | Wall | `s1a_id_emit_ms` |
|---|---|---:|---:|
| A1 | `dd4c0d58` | 14.1 s | |
| B1 | `a73ab1b9` | 12.8 s | |
| B2 | `8b082924` | 12.3 s | 7,200 |
| A2 | `686f9885` | 12.9 s | 8,701 |

Medians A 13.5 s, B 12.55 s; B is faster in both pairs, and the A2 to B2
phase split puts the gap in the stage 2 segment (5.33 against 4.81 s),
which the change does not make cheaper on positive input: run-to-run
noise, read as neutral. No regression on positive input.

#### Sparse joins negative IDs (baseline `8b260ad2`, bygg, 2026-11-18)

The three sign guards on the sparse path were deleted (pass 0 now pushes
every ref, pass 1 stores every node tuple, the relation scan emits members
of either sign) and auto gained the post-pass-0 recheck. Baseline built
with `--commit 8b260ad2`, variant uncommitted on it, `--iterations 1`
cells, positive inputs. Baseline cells were front-loaded while the design
was sparred, then the variant pairs ran followed by one more baseline
each, so every cell type has three baselines around two variants. No
trim was run.

| Cell | Baseline | Variant | Verdict |
|---|---|---|---|
| Japan `--stop ALTW_PASS0_END`, `altw_pass0_union_ms` over 322,807,555 refs | 745 / 784 / 725 ms (`17872a5a`, `8abf7e9b`, `4a7dd8b2`), median 2.31 ns/ref | 749 / 740 ms (`069e5dcf`, `be633a5b`), median 2.31 ns/ref | neutral |
| Japan full, prepass off | 5.8 / 5.4 / 5.4 s (`6b3b8742`, `77238189`, `4d6d2283`) | 5.3 / 5.4 s (`092fa9c9`, `7872d91d`) | neutral; store 2,393,252,176 bytes both |
| Japan full, prepass on | 6.7 / 6.4 / 6.5 s (`dcca04bd`, `6ef4ed9b`, `f5b5a31b`) | 6.4 / 6.9 s (`953381db`, `ecf3e90c`) | neutral; the 6.9 s cell's pass 0 and pass 1 match `f5b5a31b` within 1 %, the difference is in pass 2 |
| Planet `--stop ALTW_PASS1_END`, pass 0 span | 33.4 / 33.2 / 32.8 s (`3055b71f`, `b5b3a460`, `69f2dcfc`), union 26,269 / 26,310 / 26,395 ms over 11,614,930,354 refs | 33.8 / 33.3 s (`10ae20ae`, `c7ffc41d`), union 26,752 / 26,832 ms | +1.8 % on the union (2.27 against 2.31 ns/ref), under the noise rule |
| Planet, pass 1 span (82.2 GB store) | 61.8 / 63.8 / 74.8 s | 57.9 / 82.4 s | drive state: the spans climb with each 82 GB store written, in either arm |

Planet ran through pass 1 only: the variant's changes end there (pass 2's
lookups were already signed), and a full sparse planet on this 30 GB host
thrashes in pass 2. Verdict: neutral on positive input.

#### Signed `IdSet` (Japan, sparse, baseline `2b4e511c`, bygg, 2026-11-18)

The set became signed (a second, empty bitmap for negative IDs and one
sign branch per insert and rank). Matched `--iterations 1` cells in A B B A
order, baseline built with `--commit 2b4e511c`, variant uncommitted on it:
walls 6.05 s (cold first cell) / 5.54 / 5.45 / 5.43 s; `altw_pass0_union_ms`
over 322,807,555 refs 774 / 781 / 776 / 737 ms, so 2.34 ns/ref median
baseline against 2.41 variant (about 3 %, under the noise rule). UUIDs
`54097cb1`, `3ceecaf5`, `f469929d`, `5f29e8d0`. Verdict: neutral.

#### External join stage breakdown (Europe, commit `d3e13ed`, plantasjen)

Shared blob-metadata pass replaced three earlier separate scans
(`s1_way_schedule_build_ms` 24.8 s → 0.08 s,
`s1_node_map_build_ms` 30.9 s → 0.12 s,
`s4_schedule_scan_ms` 31.5 s → 0.14 s), collapsing ~87 s of repeated
work into ~31 s of shared scan.

| Phase | Time | RSS (anon) | Description |
|-------|------|-----------|-------------|
| Meta scan | 30.9s | 19 MB peak | Single reusable blob-metadata pass (`BlobMeta`) with tagdata state |
| Stage 1 (way pass) | 36.0s | 3.6 GB peak | Pass A + pass B; way schedule and node-blob mapping projected from metadata |
| Stage 2 (node join) | 92.9s | 7.15 GB peak | Parallel counting-sort per rank bucket, inline node-blob coord fill |
| Stage 3 (slot reorder) | 32.2s | 7.30 GB peak | Scatter 12-byte slot records directly into per-bucket `scatter_buf` |
| Finalize | 18.3s | 2.95 GB peak | Parallel `coord_payloads` tail |
| Relation scan | 14.3s | 0.85 GB peak | `collect_relation_member_node_ids()` between stage 3 and 4 |
| Stage 4 (assembly) | 90.6s | 3.25 GB peak | Way reframe + node decode/filter + relation passthrough |
| **Total** | **333s** | | |

Later at `e497e54` the finalize phase was replaced by an in-RAM
`BlobLocationRouter` routing table (finalize 18.3 s → 0.163 s on a
single-sample bench), trading a consolidated `coord_payloads` file for
95 MB of encoded straddler bytes in RAM plus ~21 GB of worker tmps kept
open across stage 4. See [notes-archive equivalent in commit history]
for the superseded `3d977a0` and `e497e54` breakdowns.

#### Europe ALTW phase breakdown post-seek_raw

`EXTJOIN_META_SCAN` is the only ALTW phase that walks blob headers; all
other stages use direct `pread` on the file (no `BlobReader`, no
`seek_raw`).

| Phase | Time (post-fix) | Time (pre-fix `ca6711e`) | Δ |
|-------|----------------:|-------------------------:|---:|
| Meta scan | 13.3s | 25.9s | **−12.6 s, −49 %** |
| Stage 1 (way pass) | 35.3s | 37.1s | −1.8 s |
| Stage 2 (node join) | 90.9s | 94.3s | −3.4 s |
| Stage 3 (slot reorder) | 32.9s | 33.2s | −0.3 s |
| Router build | 0.17s | 0.17s | 0 |
| Relation scan | 3.9s | 3.9s | 0 |
| Stage 4 (assembly) | 93.0s | 90.5s | +2.5 s (single-shot variance) |
| **Total** | **270.7 s** | **286.3 s** | **−15.6 s, −5.5 %** |

Meta scan delta is the direct effect of `BufReader::seek_relative`
preserving the buffer on every blob-body skip; the small downstream
deltas in stages 1+2 are page-cache benefit (header walk used to amplify
reads ~10× and push subsequent stages' working set out of cache).

#### External join planet (commit `aa3147c`, post-`seek_raw` fix)

Planet wall 700.6 s (UUID `e30f7ddc`, `--bench 1`), basically identical
to the pre-regression baseline of 698 s (within single-shot variance).
META_SCAN measures 17.5 s post-fix - vs the inferred ~30 s pre-fix on
the same code path, so the seek_raw fix saves ~12 s in that phase. As a
fraction of planet total wall (700 s), that's 1.7 %, comfortably inside
the noise floor of `--bench 1`.

The audit's 10-15 % wall prediction was based on Europe ratios where
META_SCAN is 9 % of total (28.5 / 320 s); planet's META_SCAN is only
2.5 % of total because Stages 1+2+4 dominate (~85 % combined). The
fix delivered exactly what it should at the phase level - wall just
doesn't move much because the targeted phase is small.

Phase breakdown (UUID `e30f7ddc`):

| Phase | Time |
|---|---:|
| META_SCAN | 17.5 s |
| STAGE1 (PASS_A + PASS_B) | 123.2 s |
| STAGE2 | 240.5 s |
| STAGE3 | 85.5 s |
| ROUTER_BUILD | 1.6 s |
| RELATION_SCAN | 6.3 s |
| STAGE4 | 223.3 s |
| **Total** | **700.6 s** |

#### External join optimization history

Planet `024422c..e30f7ddc`: original 256× re-read shape on Denmark was
302 s. Europe traced 2,060 s → 320 s across the intermediate landings
(single-pass merge, scatter buffer, P2b/P2c parallel assembly, external
radix, coord_payloads integration, shared blob metadata scan,
BlobLocationRouter).

The coord_payloads integration (2026-04-14) was pursued primarily for
non-wall benefits. Planet measured −29 s wall as a pleasant surprise;
Europe +7 s. The structural wins are: scratch peak 300 GB → 256 GB
(−44 GB), stage-4 major faults 555K → 3.2K (−99.4%), stage-4
delta-encode CPU 68 s cumulative → 0, no more 99 GB `coord_slots`
mmap thrashing across 6 workers.

Key earlier optimizations: node-only wire scanner (bypasses
PrimitiveBlock, eliminates 25 GB heap retention), scatter buffer
(eliminates sort + 4.69B pwrite calls, 15x speedup), BlobReader
fadvise(DONTNEED) (general infrastructure), deferred IdSetDense,
buffer reuse in bucket loads, shared blob metadata scan (collapses
three repeated header passes into one reusable `BlobMeta` vector).

A1 (rankless node-ID bucketed stage 1+2, landed 2026-04-25) cut europe
from 291.6 s at `6d71053` to 270.8 s at `0dc8ae1` (-7.1 %) by replacing
the two-pass way scan + rank index with single-pass IdRecord emission
and a streaming merge-walk.

---

#### ALTW external optimization arc (post-`3d977a0`)

Cumulative effect of the landed seam deletions (#8 `BlobLocationRouter`
`e497e54`, #4 stage-2 de-ranking `f1a4ada`, #9 L1 metadata-driven
relation scan `6d71053`, plus their predecessors).

| Commit | Change | Europe | Planet |
|--------|--------|-------:|-------:|
| `3d977a0` | Pre-structural-reports baseline | 400s | 953s |
| `4f059b67` | (pre-#8 planet baseline in structural reports) | - | 867.7s |
| `d3e13ed` | (pre-#8 Europe baseline in structural reports) | 333s | - |
| `e497e54` | #8 `BlobLocationRouter` (finalize consolidation removed) | 320.5s | - |
| `f1a4ada` | #4 stage-2 blob-local rank counter + drop rank index | 308.0s | - |
| `6d71053` | #9 L1 metadata-driven relation scan | 291.6s | - |
| `7904a95` | (current, #3/#11 attempted and reverted - bench `123f70f1`) | 291.6s | **698.1s** |

Planet drop `867.7s → 698.1s` (**−19.5%**) confirms the
stage-2/relation-scan wins scale more strongly with tuple count than
the Europe numbers suggest. Phase deltas vs `4f059b67` planet baseline:
stage 1 `148.5s → 112.8s` (−24%), stage 2 `266.6s → 235.2s` (−12%),
stage 3 `100.2s → 85.7s` (−14%), finalize/router `46.4s → 1.4s` (−97%,
all of #8), relation scan down to 6.0s (#9 L1), stage 4 `231.6s →
215.6s` (−7%).

