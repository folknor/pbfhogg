# Merge Changes

## Merge-changes

`pbfhogg merge-changes` squashes N OSC (gzip + XML) inputs into one OSC
output. Two production code paths on the same per-input readers:
**streaming** (`write_streaming`, the default) and **simplify**
(`--simplify`, collects every change as rendered XML, dedupes by a
parallel sort and splices the survivors' bytes).

### Plain simplify writes through a bounded buffer (bygg, 2026-11-28, against `fe9a7199`)

After input validation and version-floor reduction, plain `--simplify`
writes the surviving batch slices through the staged writer's 256 KiB
buffer. Each worker-sized chunk still gets its own XML action section.
Gzip still compresses chunks in parallel and drains the resulting members.

Planet 7-OSC `4914..4920`, 32 workers, `merge-diffs --simplify yes
--output-name merged.osc`, one iteration per cell in A B A B order. A
used `--commit HEAD` at `fe9a7199701e6bca654543d7f103663484b3c9ec`.
B used the uncommitted tree at the same base (`fe9a7199-dirty` in brokkr).

| Cell | Run ID | Wall (ms) | Peak anon (KiB) | Emit (ms) | Drain (ms) |
|---|---|---:|---:|---:|---:|
| A1 | `cc50e7e04f5842fbaf447206bd18e9e7` | 4632.773 | 14815900 | 414 | 1581 |
| B1 | `1ffe059bf2d74ccbbce2499803266ac7` | 4038.446 | 8989620 | 980 | 518 |
| A2 | `8af481860f724e3385bae820934527e5` | 4876.317 | 14585780 | 383 | 1912 |
| B2 | `ac092c39f0c148319d8d66a0ca57b946` | 3948.409 | 9139056 | 940 | 540 |

Kept. Median peak anonymous RSS fell from 14.02 to 8.64 GiB (-38 %),
with the peak moving from emit to dedupe. Median wall fell from 4755 to
3993 ms (-16 %), with the same sign in both pairs. Most plain writes move
into emit, so compare emit and drain together. Their combined spans went
from 1995 to 1498 ms in pair 1 and from 2295 to 1480 ms in pair 2.
Parse was within 1 % in both pairs. The variant flushes while copying
the slices, overlapping device writeback with emit. All four cells wrote
6,364,768,447 bytes and retained 25,417,990 of 26,261,540 changes.

The plain differential test matched the owned writer at 1, 3 and 8
workers, including an element larger than the buffer. `brokkr check`
passed (tier1), as did `pbfhogg-verify merge-changes` on Denmark indexed,
OSC sequence 4705.

### Readers frame spans, workers tokenize (bygg, 2026-11-26, `a1d7434a` + change)

Each reader of a regular file now only frames its document into spans of
bytes, and the workers run the full OSC driver on them; profile and
mechanism in tags-filter.md (same change) and `reference/pipeline.md`.
Planet 7-OSC `4914..4920`, `--iterations 1`, interleaved against `--commit
a1d7434a`:

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `9ca64033` 2.8 s | `fe817840` 2.6 s |
| 2 | `762049e4` 2.9 s | `cc48ef19` 2.6 s |

About -9 %, both pairs the same sign. `MERGECHANGES_PARALLEL_EMIT` 2647 to
2356 ms in pair 2 at 23.4 to 29.9 average cores of bygg's 32, so the merge
is no longer bound by its readers but by CPU: the workers now tokenize
every input as well as render and deflate it. The rulings below that rest
on "the run is bound by its readers" (held members instead of spill,
streamed simplify drain) were measured before this change; the binding
resource they name has moved, which is the named change their re-measure
clause asks for, should one be wanted. Peak RSS in the emit phase 243 to
215 MB.

### Gzip inflated ahead of the tokenizer (bygg, 2026-11-26, `1b3dfe61` + change)

Each reader thread used to inflate its gzip input inside the XML reader's
`read()` calls, so inflate and tokenizing added up on one thread. A regular
gzip file is now inflated on a scoped thread of its own into 1 MiB chunks,
four queued ahead, that quick-xml reads in place. Planet 7-OSC
`4914..4920`, `--iterations 1`, interleaved, baseline on `--commit HEAD`:

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `dbb1fb21` 3159 ms | `2113ec7e` 2899 ms |
| 2 | `d516f6b7` 3115 ms | `5857c94e` 2834 ms |
| 3 | `97a54739` 3057 ms | `1bf90362` 2886 ms |

Medians 3115 against 2886 ms, -7.4 %, every pair the same sign. The gain
is all in `MERGECHANGES_PARALLEL_EMIT` (2799 to 2633 ms in pair 3, cores
21.2 to 23.2); drain is unchanged. Peak RSS in the emit phase 183 to 240
MB, the read-ahead chunks of seven inputs. The saving is well short of
the per-reader inflate time (0.5-0.9 s), so the readers are now bound by
tokenizing and framing, not inflate. This supersedes the pre-flight below
that ruled out decoupled decompression on the serial whole-input shape.

### Later inputs' members held in memory instead of spilled: declined (bygg, 2026-11-26, `eecbc773` + change)

The streaming coordinator writes every member of an input that is not the
head yet to that input's spill file and copies it back at promotion. The
variant kept a later input's in-order members in memory against a run-wide
allowance of encoded bytes (1 GiB, 256 MiB per input, charged by
allocation capacity), spilling only the members past it and never waiting
on it. Planet 7-OSC `4914..4920`, `--iterations 1`, interleaved, variant on
the uncommitted tree:

| Pair | Baseline | Variant |
|---|---|---|
| 1 | `055c8d74` 3097 ms | `7d78e3e9` 3105 ms |
| 2 | `eb6194cf` 3078 ms | `d15a5606` 3128 ms |
| 3 | `dae98caa` 3063 ms | `426b0d0c` 3149 ms |

Medians 3078 against 3128 ms, within noise and if anything worse. The
variant held about 92-105 MB per input (the per-input cap, charged at
capacity) and spilled 13-65 MB each. The run is bound by its readers
(decompression ends at about 2.8 s); each promotion copies in about 15 ms
from the page cache at the tail, so neither the spill write nor the
copy-back is on the critical path. Reverted; the reason sits at
`stream.rs` `Sink`.

### Simplify descriptor footprint (bygg, 2026-11-26, `876d9dd7`)

The planet week `4914..4920` had 26.3 million changes. At 40 bytes per
rendered record and 24 bytes per sort key, its live descriptors accounted
for about 1.7 GB. Allocation profile `6325ad69` reported a 7.3 GB RSS
peak in a 4.0 s run. Compact records and deriving the sort key were
estimated to save about 1 GB. Reopen when a clean run shows descriptors
materially contributing to a peak that exceeds a target host's memory.
The clean plain-output comparison above describes a later implementation
and reports peak anonymous RSS.

### Simplify output streamed in order: declined (bygg, 2026-11-26, `5affed23` + change)

The variant planned the chunks of all three action groups in output
order (same boundaries, so identical bytes), ran them on the pool in a
window of `min(lanes, workers)` admitted ahead of the next to write, and
had the calling thread write each as soon as it and every earlier chunk
was done, instead of collecting `all_chunks` before a serial drain.
Planet 7-OSC (`--osc 4914..4920`) `--simplify yes`, `.osc.gz`, 32
workers, `brokkr bench --iterations 1 merge-diffs`, after `brokkr
fstrim`, baseline a `--commit HEAD` worktree, variant uncommitted,
interleaved A B A B: baseline 4393 (`21095d0b`), 4498 ms (`846832fc`);
variant 4403 (`017625db`), 4422 ms (`44a0ecdb`). Medians 4446 against
4413 ms, -0.7 %, pair signs mixed: neutral. Split of `21095d0b` against
`017625db`: parse 2602 vs 2660 ms, simplify 237 vs 245 ms, emit 1112 vs
1146 ms, drain 319 vs 239 ms (the variant's drain is `finish` alone, its
chunk writes ran inside emit); peak anon in emit 11.6 vs 12.0 GB, no
reduction, since the rendered batches dominate the peak. Reverted. Plain
`.osc` output, where the collected chunks are an uncompressed second
copy, was not measured. Rendering only survivors was not attempted: 3.2
% of elements are superseded on this workload (26,261,540 in, 25,417,990
out) and dedupe as a whole is about 240 ms.

### XML lexical checks: references, separators, names, document grammar (bygg, 2026-11-24, `b13a2c8d` + change)

The change adds a `<` lane to the start-tag SWAR word test, a
whitespace-before-key compare per attribute, `Name` checks on unmatched
keys only, and checks on rare non-element events. Planet 7-OSC
(`--osc 4914..4920`), `brokkr bench --iterations 1 merge-diffs`, baseline
a `--commit HEAD` worktree, variant uncommitted, interleaved A B A B A B:
baseline 3014 (`2e42fc6b`), 3109 (`ad5a257e`), 2997 ms (`f45e9446`);
variant 3067 (`a8d55848`), 3095 (`c5dd2e83`), 3040 ms (`50bbd00c`).
Medians 3014 against 3067 ms, +1.8 %, pair signs mixed: noise. The OSC
tags-filter cells are in tags-filter.md.

### Hidden create or modify node may omit coordinates (bygg, 2026-11-23, `c37ad061` against `0b353eba`)

`c37ad061` adds, per node, a hidden test on the decoded metadata and
routes the location through one `node_coords` helper. Planet 7-OSC
(`--osc 4914..4920`), `brokkr bench --iterations 1 merge-diffs`, both arms
`--commit` worktrees, interleaved:

| Mode | `0b353eba` | `c37ad061` | Medians |
|---|---|---|---|
| default | 3094 (`596788cd`), 3087 (`5e7cb795`), 3096 ms (`16283553`) | 3155 (`dc525628`), 2966 (`602951bf`), 3030 ms (`a5116c07`) | 3094 against 3030 ms, -2.1 % |
| `--simplify` | 4475 (`6f448d86`), 4335 ms (`95b543e1`) | 4486 (`4f34aa0a`), 4386 ms (`8ae64dfe`) | 4405 against 4436 ms, +0.7 % |

Order was A B B A A B for default and A B B A for simplify. In the
simplify pair `95b543e1` against `8ae64dfe` every phase is within 3 %
(parse 2567 vs 2592 ms, simplify 242 vs 239 ms, emit 1097 vs 1132 ms).
Within noise on both paths. The OSC tags-filter cells are in
tags-filter.md.

### Child attribute lists checked to the end (plantasjen, 2026-11-23, `68629f07` + change)

Every `tag`, `nd` and `member` attribute list is walked to its end, in one
pass for `tag` and `member` (formerly two and three lookups). Planet
7-OSC default merge (`--osc 4914..4920`), `--iterations 1`, `--commit`
baseline interleaved: baseline 5821, 5793 ms (`dce677c4`, `9c76af3c`),
variant 5763, 5740 ms (`c32c8357`, `fe73afbf`). No cost. Those variant
cells ran the generic one-pass reader on `nd` too, the form that cost
about 4 % on OSC tags-filter (see tags-filter.md); the landed `nd` loop
is that form's cheaper replacement and was not re-measured here.

### Exact decimal coordinate rounding (plantasjen, 2026-11-20, `a36f263e` + change)

OSC coordinates keep the `f64` reading and fall back to an exact decimal
rounder only near a half-unit tie or for tokens over 32 bytes. Planet
7-OSC default merge (`--osc 4914..4920`), `--iterations 1`, `--commit HEAD`
baseline interleaved: baseline 6052, 6034 ms (`7074ce29`, `8bdea66a`),
variant 6018, 6025 ms (`ed8b723c`, `acbbbf7e`). No cost.

### XML 1.0 character check on every input event (bygg, 2026-11-19, `a664c724` + change)

The shared OSC driver checks each event's bytes for forbidden scalars and
character references, on the per-input reader thread. After `fstrim`,
`--iterations 1`, planet 7-OSC default merge (`--osc 4914..4920`):
`a664c724` 2940, 2946, 2977 ms (`cc997e9a`, `625d253c`, `2bbf14e4`). A first
variant folding a per-byte predicate over 32-byte chunks cost about 19 %:
3503, 3485 ms (`ffbb512d`, `b28b2bed`), so the compiler did not vectorize
it. The landed form tests eight bytes per word (below 0x20, 0xEF, `&`) and
walks bytes only from the first candidate word: 3014, 3080 ms (`85537dfb`,
`34841998`), about +2 to 3 %, at the noise band and not chased.

### XML 1.0 character check folded into the escape scan (bygg, 2026-11-19, `29fd352a` + change)

Every user-text attribute's existing tab/LF/CR byte scan now also refuses
characters XML 1.0 cannot carry. `--iterations 1`, A B A B, planet 7-OSC
default merge (`--osc 4914..4920`): `29fd352a` 3.0, 3.1 s (`4c7fb2d5`,
`48119317`); variant 2.9, 2.9 s (`436b7bdc`, `543cd61e`). No cost.

Re-measured when the change was ported to the line after `c7417dc6`
(plantasjen, 2026-11-20, same workload, `--commit HEAD` baseline
interleaved). The single exact scan cost about 3 % with a consistent sign:
baseline 5832, 5844, 5683, 5682 ms (`59d6003f`, `aceefd07`, `78558e95`,
`c052e26f`), variant 5967, 6028, 5862, 5896 ms (`cf31b6af`, `dde6a36b`,
`49436a71`, `479e38b6`). Adding a plain fast-path scan for any byte below
0x20 or 0xEF, with the exact scan only behind it, brings it within noise:
baseline 5843, 5519, 5670 ms (`ecd3fcdf`, `918e4683`, `bd33a9ed`),
variant 5856, 5714, 5680 ms (`1779f6b0`, `93888103`, `938dc75f`), medians
+0.8 %. That variant landed.

### Decoded typed attributes, whitespace-preserving metadata escape (bygg, 2026-11-19, `ceab35f2` + change)

Typed attribute reads (IDs, refs, coordinates, numeric and timestamp
metadata) normalize and re-parse only after the raw parse fails, and
`timestamp`, `changeset`, `uid` and `visible` are written with the
whitespace-preserving escape `user` already used. `--iterations 1`,
A B A B, planet 7-OSC default merge (`--osc 4914..4920`): `ceab35f2`
2880, 2842 ms (`dcc17f96`, `c9f9e962`); variant 2933, 2907 ms
(`32bb910b`, `19afba54`). About +2 % with the same sign in both pairs,
inside the noise band; not chased.

### Encode-job wakes, no idle poll (bygg, 2026-11-12, `ab647536` + change)

The coordinator's 1 ms idle `recv_timeout` and the credit wait's 1 ms
`wait_timeout` became blocking waits: every encode-job spawn sends a wake
on the result channel, and a cancellation notifies the credit condvar.
`--iterations 1`, A B B A, planet 7-OSC default merge (`--osc
4914..4920`): `ab647536` 2864, 3030 ms (`ac99611e`, `71dee67c`); variant
2891, 2799 ms (`fddf6eee`, `5618ab70`). Noise.

### Hardware gzip CRC (bygg, 2026-11-11, `9b76817b` + change)

flate2 builds zlib-rs without its `std` feature, and without `std` zlib-rs
never detects carry-less multiply at runtime, so every gzip CRC ran the
table-driven braid code. A direct `zlib-rs` dependency with `std` turns the
detection on through feature unification. Both arms `--commit`,
`--iterations 1`:

| Cell | `9b76817b` | `9b76817b` + `std` |
|---|---|---|
| planet merge-diffs 4914..4920 `--simplify yes` | 6.2 s (`5c5f081e`) | 4.2, 4.2 s (`45991a26`, `282dad7a`) |
| planet merge-diffs 4914..4920 | 3.6 s (`eeb1edf8`) | 2.8 s (`7a125123`) |

`brokkr run --with pbfhogg pbfhogg-verify -- merge-changes --dataset denmark` passes on the change.

### Simplify slowdown traced to a page-splitting CRC load (bygg, 2026-11-11)

`5de56b61` (Executor lanes and joined scopes) took planet
`merge-diffs 4914..4920 --simplify yes` from 5.4 s to 6.2 s with no real
cost of its own. The loss was all in the parse phase (3.17 to 3.94 s), with
`merge_changes_decompress_ns` on the readers at 2.54 s against 1.63 s on
identical input. `9b76817b` did not recover it. Reverting either half of
`5de56b61` did, and so did changes that only move the reader stack:

| Build, against main at `9b76817b` | Wall | UUIDs |
|---|---|---|
| main, control | 6.2, 6.1 s | `9fa3203d`, `ae863eed` |
| `fa5b4d5e`, the parent of `5de56b61`, control | 5.4 s | `28ad7c87` |
| main, readers on a raw `std` scope | 5.3, 5.3 s | `f4a4b1b9`, `a03ac853` |
| main, merge-changes as of `fa5b4d5e`, joined scope kept | 5.4, 5.4 s | `5883bfac`, `de820680` |
| main + 16, 32, 48 bytes of unused code | 6.2, 6.2, 6.1 s | `e25c61e1`, `44d1ecc5`, `28ecea2e` |
| main + one leaked 64-byte heap block | 6.1 s | `0c5278ea` |
| main, reader stack shifted 1040 bytes | 5.4, 5.4 s | `12046bb2`, `5abeb633` |
| main, reader stack shifted 4096 bytes | 6.2 s | `461f6d13` |

The code padding moved `inflate` through all four 16-byte offsets within a
cache line, the fast variant's placement included, without moving the wall,
so function alignment is not the cause. `perf stat` around `brokkr bench` on
the two stack-shift builds (`17d73bd6` at 4096, `8b50acbd` at 1040) counted
13.6 G against 0.15 G `ls_misal_loads.ma4k`; `ls_bad_status2.stli_other` was
6.65 G against 6.23 G, so this is not 4K aliasing. Sampling that event put
the page-crossing loads in `zlib_rs::crc32::braid::braid_core`, a 32-byte
vector load from its on-stack `[usize; 5]`, which straddles a page at some
stack positions. `braid_core` was 12 % of all user cycles on the slow build.
The hardware CRC above takes bulk checksums off that code.

### Delete bodies kept (bygg, 2026-11-10, `f5e01579` against `17644689`)

merge-changes and the OSC tags-filter write a delete's tags, refs,
members and node location; on the batched path the reader thread now
records delete children as bytes and the workers parse and render them.
After a trim, `--iterations 1`, both arms `--commit`, A B B A:

| Cell | A, `17644689` | B, `f5e01579` |
|---|---|---|
| planet merge-diffs 4914..4920 | 3.6, 3.6 s (`5a1cc6cb`, `6382fcc8`) | 3.7, 3.7 s (`05e85f56`, `9253cc77`) |
| planet merge-diffs 4914..4920 `--simplify yes` | 5.4, 5.4 s (`382b33df`, `0c030e90`) | 5.4, 5.4 s (`0f4dc009`, `4ad7d60c`) |
| planet tag-select `--input-kind osc --input 4913` | 2.4, 2.4 s (`a1c2be75`, `b6e7e9cb`) | 2.7, 2.5 s (`b1993429`, `ea7a58bc`) |
| denmark merge-diffs 4705 | 11, 11 ms (`580159f4`, `df325935`) | 10, 12 ms (`7e355b8d`, `43deb9bf`) |

Neutral on simplify and denmark; the default merge sits at the 3 %
noise edge and the OSC tags-filter is mixed on cells of 2.5 s. Kept:
the change makes the output correct, and no cell shows a cost outside
noise. The simplify and single-OSC cells needed `76c903fb`, which
stopped the bench passing `--tmp-dir` where merge-changes refuses it.

### Run directory only where a merge may spill (bygg, 2026-11-01)

The streaming merge takes an optional scratch, given only for several
inputs at any `-j` but 1; the coordinator's spill site unwraps it once per
spilled input. Matched interleaved `--bench 1` cells on bygg, 7-OSC
`4914..4920`, default mode: baseline `6a9807d9` built in brokkr's
`--commit` worktree (stored), variant `6a9807d9` + change (`--force`,
unstored).

| Cell | Baseline | Variant |
|---|---|---|
| merge-changes 7-OSC (default), three pairs | 3.667, 3.726, 3.721 s (`3ea1430d`, `497ad8ea`, `16d34181`) | 3.693, 3.716, 3.695 s (median -0.7 %, noise) |

The phase split of the third pair is identical (parallel emit 3467 ms
against 3440 ms, drain 249 ms on both). One-input, `--simplify` and `-j 1`
runs lose only the run directory's creation and were not measured: brokkr
passes `--tmp-dir` to every merge-changes, which those command lines now
refuse.

### Simplify and OSC tags-filter on the batch readers (bygg, 2026-10-31)

`--simplify` used to parse each input on one thread into owned elements,
concatenate them, dedupe them serially through a `BTreeMap`, then re-emit
the survivors. It now runs on the streaming path's readers: workers render
each batch to plain XML and record per element its kind, ID, action,
version claim and byte range; a parallel sort of `(kind, id, position)`
replaces the map; survivors' bytes are spliced into the same per-worker
chunks, so the output bytes are unchanged (a differential test against the
owned path holds them, gzip members included). `tags-filter --input-kind
osc` moved onto the same readers, its workers rendering kept elements into
nine (action, kind) groups.

Matched interleaved `--bench 1` cells on bygg. Baseline `44c62853`: the
simplify cells were built in brokkr's `--commit` worktree, the others in
the main tree (stash, `--bench 1`, stored); variant `44c62853` + change
(`--force`, unstored). Spans from `--durations` START/END pairs.

| Cell | Baseline | Variant |
|---|---|---|
| merge-changes `--simplify` 7-OSC `4914..4920` | 20.9 s, 18.3 s; peak anon 22.5 GB (`0df5c0ad`, `2b1d6966`) | 5.44, 5.49, 5.41, 5.40 s; peak anon 12.0 GB (11.8 GB before element ranges widened to 64-bit offsets) |
| merge-changes 7-OSC (default), three pairs | 3.619, 3.657, 3.625 s (`0028f8ee`, `dc3aebc0`, `1849bf51`) | 3.636, 3.704, 3.656 s (median +0.9 %, noise) |
| `tags-filter --input-kind osc` 4913 `w/highway=primary` | 5.31 s, peak anon 244 MB (`68a6c81f`) | 2.46, 2.46 s; peak anon 131 MB |

Variant simplify spans: parse and render 3.18 s (was 6.9 s of owned parse
plus a 0.6-1.8 s concatenation), dedupe 0.23 s (was 4.3 s), emit 1.59 s,
drain 0.29 s. The peak is the rendered XML of all 26.3 M input changes
plus a 24-byte sort key and a 40-byte record per change, then the deflated
chunks during emit.

### Streaming path on lexical batches with spill (bygg, 2026-10-30)

The streaming path no longer makes one whole input the unit of work. One
reader thread per input (capped by the worker count, started in input
order) drives the OSC driver and records each element's raw tags into
batches of `MERGE_CHANGES_BATCH_BYTES`; pool workers replay a batch into
the owned sink, re-emit XML and gzip it as its own member; one
coordinator writes each member as soon as it is next in order for its
input, the head input's to the output and later inputs' to a spill file
in the run scratch, copied into the output when that input becomes the
head. A byte ledger (`MERGE_CHANGES_INFLIGHT_BYTES`) bounds admitted
batches. The single-input run takes the same path and is no longer
serial.

| Cell | Baseline (commit `627883d7`) | This change (`418739bd` + change, `--force`) |
|---|---|---|
| planet 7-OSC `--osc-range 4914..4920` | 30.0 s, peak anon 895 MB (`f24c29af`) | **9.9 s, peak anon 286 MB** (an earlier cell of the same design before review fixes: 10.0 s, 304 MB) |
| planet 1-OSC `--osc-seq 4913` | 24.0 s, peak anon 1.6 MB (`bf6db512`) | **2.74 s, peak anon 53 MB** |

Same change counts as the baselines (26,261,540 and 4,305,714). The
7-OSC output is 965.1 MB against 962 MB (one gzip member per batch).
Spill: about 787 MB written for inputs 2-7 and copied back. The readers
spent 15.6 s summed waiting for credit
(`merge_changes_credit_wait_ns`), so the 64 MiB budget bound at planet;
since `179f1b7e` the readers never wait on it (below). The 1-OSC peak rises
from a single-threaded stream to the batch working set, accepted.

### One deflate per batch, no owned elements (bygg, 2026-10-31)

At `82be10a4` the workers were the bound (30.7 cores, readers parked
16.8 s summed on the credit ledger), but not because of the XML: every
quick-xml event went straight into a `GzEncoder`, so deflate ran once
per tiny write. `179f1b7e` writes each batch's XML to a plain buffer and
deflates it in one call, and replays batches into a byte sink that
writes the owned writers' bytes without building owned elements. The
borrowed sink alone, measured first as an uncommitted cell, moved the
7-OSC wall only from 9.9 to 9.35 s; the deflate change took it to 3.7 s.

| Cell | `82be10a4` | `179f1b7e` |
|---|---:|---:|
| 7-OSC `--osc-range 4914..4920` | 9.93 s (`c8b6af17`) | 3.73, 3.70 s (`ba9e4ad7`, `444fd7fa`) |
| 1-OSC `--osc-seq 4913` | 2.61 s (`b0175d10`) | 2.40 s (`bd19099c`) |
| 7-OSC `--simplify` | 34.2 s (`2f49e9c1`) | 17.7 s (`3ae86540`) |
| `tags-filter --input-kind osc`, 4913 | 6.25 s (`e6749613`) | 5.24 s (`c1e30598`) |

The 7-OSC run is now reader bound: 19 cores, no credit wait, peak anon
123 MB from 295 MB. The plain-XML output of the 7-OSC merge is
byte-identical to `82be10a4`'s; the gzip members differ in deflate
chunking only.

### OSC driver enforces the element hierarchy (bygg, 2026-10-30)

The OSC driver now tracks a fixed-depth level (root, section, object,
leaf) and refuses misplaced elements; the `End` arm pops by level instead
of classifying the closing name. Matched interleaved `--bench 1` cells on
bygg, baseline clean `b1f522f7` (stored), variant `b1f522f7` + change
(`--force`, unstored):

| Cell | Baseline | Variant |
|---|---|---|
| merge-changes planet 7-OSC, pair 1 | 9.886 s (`05f37130`) | 9.921 s |
| merge-changes planet 7-OSC, pair 2 | 9.900 s (`6d76714f`) | 9.914 s |
| tags-filter `--input-kind osc` planet 4913 | 6.205 s (`9e459dcd`) | 6.008 s |

All deltas are inside noise (+0.4 %, +0.1 %, -3.2 %); the hierarchy check
costs nothing measurable on the reader-thread-bound merge path.

The sections below record the earlier whole-input shapes.

### Streaming-path planet 7-OSC: 5.0× speedup (commit `99057fa`, plantasjen, superseded)

| Stage | UUID | Wall | vs serial baseline |
|---|---|---:|---:|
| Serial baseline | `c612c5e6` (commit `fb1719c`) | 272.6 s | 1.00× |
| Parallel parse, serial drain | `07ee92ee` (commit `43dd620`) | 235.8 s | 1.16× |
| **Parallel-drain (current)** | **`b6e964cc`** | **54.7 s** | **5.0×** |
| 1-OSC fast path | `941a5784` | 44.2 s | (within noise of pre-parallel 43.1 s) |

The middle row is the abandoned intermediate shape. It correctly
parallelized the 12.6 s parse phase (21× phase speedup) but exposed a
223 s serial drain on the main thread - per-change `quick_xml::Writer`
emit + zlib level-1 gzip-compress of 26.3 M changes, one thread,
~118 K changes/s ceiling. The current shape moves emit + gzip onto the
worker threads: each worker runs the full per-input pipeline (parse +
re-emit + gzip-compress) into its own `OscWriter<Vec<u8>>` and returns
self-contained gzip bytes. Main thread writes a pre-built prelude
gzip member, the 7 worker chunks in input order, and a postlude gzip
member. Multi-member gzip is valid (osmium, osmosis, gzip CLI,
`MultiGzDecoder` all support it); output decompresses to the
concatenation of all members.

A later bounded window over whole-input members still held every
admitted input's compressed output in memory, so with fewer inputs than
threads peak memory was about the output size (895 MB in `f24c29af`).

Phase breakdown of the 54.7 s `b6e964cc` run:

- `MERGECHANGES_PARALLEL_EMIT`: **54.1 s** - 7 workers running parse +
  XML emit + gzip-compress in parallel. Worker completion order
  (from per-worker `merge_changes_decompress_ns` counter timestamps):
  31.2 s, 33.3 s, 36.5 s, 40.3 s, 41.4 s, 47.9 s, 54.1 s. The longest
  worker is OSC 3 (5.8 M changes, the heaviest input by a factor of
  ~2 over the others) - the wall is gated by the heaviest single OSC.
- `MERGECHANGES_DRAIN`: **0.59 s** - main thread concatenates prelude
  + 7 worker chunks + postlude through a `BufWriter<File>` raw-bytes
  copy. Drain is essentially free; the work it used to do is now
  spread across the workers.

### Cross-dataset matrix (commit `16e3694`, plantasjen, `--bench 1`)

Pre-parallel baselines, retained for cross-dataset shape:

| Dataset | OSC count | Default wall | `--simplify` wall | Per-OSC effective rate | UUIDs (default / simplify) |
|---|---:|---:|---:|---:|---|
| Germany | 1 (`--osc-seq 4705`) | **2.5 s** | - | 2.5 s | `1ba15f41` / - |
| Germany | 7 (`--osc-range 4706..4712`) | **18.0 s** | 16.2 s | 2.6 s/OSC | `91cb8465` / `638a4b99` |
| Europe | 7 (`--osc-range 4716..4722`) | **153.2 s** | 152.9 s | 21.9 s/OSC | `993ae62a` / `745ee521` |
| Planet | 1 (`--osc-seq 4913`) | **43.1 s** | - | 43.1 s | `76f78e8b` / - |
| Planet | 7 (`--osc-range 4914..4920`) | **267.2 s (4m27s)** | 262.2 s (4m22s) | 38.2 s/OSC | `bef0f1fa` / `c0d140b6` |

Planet 7-OSC walls have dropped substantially at `abd1d9e`: default
to **54.7 s** (UUID `b6e964cc` at `99057fa`), `--simplify` to
**73.7 s** (UUID `3e3ef119` at `abd1d9e`). The germany/europe rows
have not been re-benched; expected speedup at those scales is similar
in shape (max-per-OSC + small drain) but smaller in magnitude because
the heaviest OSC dominates and germany 7-OSC walls are already short.

### Simplify-path planet 7-OSC: 3.6× speedup (commit `abd1d9e`, plantasjen)

| Stage | UUID | Wall | vs serial baseline |
|---|---|---:|---:|
| Pre-parallel baseline | `c0d140b6` (commit `16e3694`) | 262.2 s | 1.00× |
| Parallel parse only | `37fbe5b5` (commit `488d1f0`) | 220.9 s | 1.19× |
| **Parallel parse + parallel write_simplified** | **`3e3ef119`** | **73.7 s** | **3.6×** |

Phase breakdown of the 73.7 s `3e3ef119` run:

- `MERGECHANGES_PARALLEL_PARSE`: **12.3 s** - same shape as the
  streaming-path parse (workers each call `parse_osc_into` into a
  local `ChangeStream`, main thread concatenates in input order).
- `MERGECHANGES_SIMPLIFY`: **6.9 s** - serial `BTreeMap` dedupe of
  26.3 M changes into 25.4 M deduped; cheap relative to parse + emit.
- `MERGECHANGES_PARALLEL_EMIT`: **49.4 s** - the new shape. After
  dedupe, each non-empty action group (creates / modifies / deletes)
  is split into chunks of size `group.len().div_ceil(num_workers)`
  via rayon's `par_chunks`. Each worker emits its chunk as a
  self-contained `<action>...</action>` gzip member and returns the
  bytes. Same multi-member gzip output shape as the streaming path.
  This phase replaces a previous ~197 s serial XML + gzip emit
  through a single OscWriter (4.0× phase speedup).
- `MERGECHANGES_DRAIN`: **0.33 s** - main thread concatenates prelude
  + per-chunk members in (group, chunk-index) order + postlude.

At `abd1d9e` the simplify wall was 19 s slower than the streaming wall
on the same input: the dedupe phase (6.9 s) plus a less efficient parse
fan-out (workers parsed to a separate owned buffer in simplify, vs the
streaming path's fused parse and emit of that time).

Pre-parallel observations from the matrix that still hold:

- **`--simplify` is a near-zero overhead** at every scale measured
  (planet −5.0 s / −1.9 %; europe −0.3 s; germany −1.8 s / −10 %
  inside single-shot variance). The `BTreeMap` dedupe is cheap
  relative to the parse cost; the simplify path's win comes when
  multiple OSCs touch the same object IDs (which dailies on planet
  do at low percentages).
- **Per-OSC rate scales with input size, not OSC count**. Germany
  2.6 s/OSC, europe 21.9 s/OSC, planet 38.2 s/OSC. Each OSC is
  roughly proportional to the dataset's daily-diff size; planet's
  ~140 MB/OSC takes ~38 s of gzip + XML parse on the main thread.

### Pre-flight measurements that locked in the implementation choice

The `c612c5e6` instrumented re-bench (commit `fb1719c`) added a
`TimedRead<R>` wrapper around the file reader to attribute gzip
decompress wall separately from the surrounding `quick_xml` machinery:
**gzip = 1.5 % of wall** (3.98 s of 272.6 s, 1.4-1.5 % per-OSC). That
killed the parallel-decompress + sequential-XML alternative outright -
no win to extract there - and forced the buffer-and-drain shape that
landed at `43dd620` and `99057fa`. (Once the merge became reader-bound
on lexical batches, inflate was a quarter or more of each reader's life
and inflating ahead paid; see "Gzip inflated ahead of the tokenizer"
above.) The same pre-flight added
`merge_changes_changes_per_osc` (per-input change-count delta) which
sized peak per-worker `ChangeStream` residual at 5.8 M changes for
the heaviest OSC.

The `4fc8e35` `--hotpath` companion (UUID `ee108ec9`, 2026-04-27)
recorded 7 calls to `parse_osc_streaming` totalling 264.42 s = 100 %
of wall, with per-OSC avg 37.8 s and **P95 50.9 s**. The `--alloc`
companion (UUID `13615a4a`) attributed 62.4 GB cumulative
allocation across the 7 calls entirely to `parse_osc_streaming`;
no other function showed on the alloc table. The parser was the only
allocation hotspot pre-parallel.

