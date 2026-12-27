# Read Pipeline

## The public seekable reader (bygg, 2026-12-07, `2ccd37f3` against `196c9aac`)

`BlobReader::seekable_from_path` used to return a `BlobReader<BufReader<File>>`
whose header walk passed each payload by seeking to its last byte and reading
a sentinel, which refilled the 256 KiB buffer at the far side. It now returns a
`SeekableBlobReader` in `FileReader`'s positional mode: sequential advice from
the open, 1 MiB header windows over dense frames with `WILLNEED` two windows
ahead, and `RANDOM` advice over a run of skipped sparse payloads. The
instrument is `pbfhogg-bench seekable-walk` (bench `seekable-walk`), which calls
only `seekable_from_path`, `next_header_skip_blob` and the iterator, so both
revisions run the same source. Base `196c9aac` is the old reader with the
instrument. The measured code is `2ccd37f3` (tag `measured/115-final`); the
landing commit differs from it in documents only. The control `9473edf5` (tag
`measured/115-control`) is that code with the walk-following advice disabled,
for the mixed walk, which the base instrument does not have. Matched
`brokkr bench --rounds 4`, kernel 7.3.7-x64v3-xanmod1, `--cache cold` (the
input evicted before each child). One trim at the head of the planet rows.

| Walk | Base median | Final median | Paired median | Faster | Invocation |
|---|---:|---:|---:|---|---|
| headers, Germany (62,462 frames of about 75 KB) | 1,251 ms | 1,256 ms | +4 ms | 2 of 4 | `7a4ab152` |
| iteration (`next()`), Germany | 1,243 ms | 1,082 ms | -163 ms | 3 of 4 | `0c8dfa85` |
| headers, planet (about 1.8 MB frames) | 19,096 ms | 6,645 ms | -12,450 ms | 4 of 4 | `db3f6abd` |
| mixed, planet: every 50th frame whole, the rest by header (control, then final) | 9,750 ms | 8,364 ms | -1,390 ms | 4 of 4 | `445c8d7c` |

Device reads by the last /proc sample of the first round's cells (sampled
every 0.1 s, so short of the full total): planet headers, old 23,355,617,280
bytes at 19.6 s (`fbad0f36`), new 690,921,472 at 6.6 s (`68d1dd0d`); Germany headers, old
4,576,665,600 at 1.3 s (`1a346970`), new 2,736,361,472 at 1.2 s
(`f75e078a`). Why the Germany walk is now level is inferred, not observed:
without the forward advice the windows read the same bytes and the walk took
+285 ms (`1d65e5a1`, the variant before it); with it the gap closed.

Superseded matched rounds, kept for the record: the variant before the
forward advice, the walk-following advice and the pin-based open (`d4308f27`,
unreferenced): Germany headers 1,236 to 1,521 ms (`1d65e5a1`), Germany
iteration 1,240 to 1,244 ms (`d5a87a85`), planet headers 19,243 to 8,387 ms
(`e6d66072`).

How the design was chosen, from exploratory cells on the same host, cold
(Germany `--iterations 3`, best of three; planet `--iterations 1`, one
iteration each, so the planet advice difference rests on one cell per arm;
prototypes in the dirty tree on `3a66c579`, not kept). The old constructor
opened with no advice of its own (default kernel readahead); the new one
advises `POSIX_FADV_SEQUENTIAL`.

| Arm | Germany headers | Germany `next()` | Planet headers |
|---|---:|---:|---:|
| old stream | 1,242 ms (`146831cb`) | 1.2 s (`b6148ad9`) | 19.6 s (`9c1f16ed`) |
| positional, probes, `RANDOM` | 5.4 s (`3782d718`) | | |
| positional, windows, `RANDOM` | 1.6 s (`2e7f8a73`) | 2.7 s (`4d2bf7dd`) | 7.2 s (`b329d20b`) |
| positional, windows, sequential | 1.5 s (`2768aff8`) | 1.2 s (`73c0228f`) | 8.9 s (`e41414a1`) |

- **Probes alone** pay one device latency per frame on a cold file of small
  frames: Germany 5.4 s. Windows close most of that.
- **`RANDOM` advice** (what the pipeline's positional walks use) more than
  doubled a whole-file iteration, each kept body a synchronous read at queue
  depth one. Sequential advice matched the stream. On planet it costs 1.7 s
  of header walk, the readahead past each probe: 1.39 GB read against 0.68 GB.
  The planet header walks should read no windows (the frames are above the
  threshold), so they would differ in advice alone; the instrument counts
  no windows, so that is inferred from the frame sizes, not observed.
- **Warm**, Germany headers: the new reader 62 ms (`f18ad086`), the old 108 ms
  (`f6020aa9`), at the variant before the forward advice.
- **The cold dense loss** (+285 ms on Germany headers at that variant):
  bridging each window to the previous one's end changed nothing (1.5 s,
  `2556285d`); advising `WILLNEED` two windows past each window gave 1,257 ms
  (`61c65c8f`), and 1.1 s on Germany iteration (`bea5ba27`). Kept, with the
  matched result above.
- **Advice that follows the walk**: `RANDOM` after 8 skipped payloads of
  sparse frames in a row, sequential again at a kept payload, a window or a
  moving seek. Exploratory single cells: planet headers 7.2 s (`6efb13f1`),
  planet mixed 8.3 s (`65c44383`) against 9.7 s with it disabled
  (`465df8f6`). Kept, with the matched mixed result above. A walk that keeps a
  frame at least every 8 frames stays sequential throughout; that boundary
  was not measured.
- Not measured: a walk whose headers are cached and whose payloads are not,
  where a window can turn a cached probe into a device read across skipped
  payloads; and a header walk followed by `blob_from_offset` over chosen
  frames (the guide's pattern), whose cost depends on how many frames it
  revisits and in what order.

## Header windows off beside the helpers (bygg, 2026-12-07, against `087cadf9`)

A buffered `HeaderWalker` walk reads at most a 4 KiB probe per refill (a probe
can hold several small frames, and a long header takes one more exact read).
Three mechanisms are gone from it together: the dense 1 MiB windows, the
cache-only residency probes (`preadv2(RWF_NOWAIT)`) that gated them, and the
32 MiB forward `WILLNEED` episodes after them. The buffered open's
`FADV_RANDOM` stays. The cells below compare that bundle. They do not price any
one of the three alone. Two walks keep them: `O_DIRECT` walks, which have no
helpers, keep their windows, and the `sort` and `cat --dedupe` pass 1 indexing
walk keeps all three (below).

Matched `brokkr bench --rounds 4`, kernel 7.3.7-x64v3-xanmod1, no trim (no
planet cell), base `087cadf9` in every row. `--cache cold` evicts the input
before each child, and `--cache warm` reads it whole first. The measured
variants are local commits that later amends replaced. In the first table the
variant is `a56582cb`, or `25d8939a` where named: both have no exception for
`sort` and `cat --dedupe`. On the walks the first four rows measure, the
landing commit differs from them only in no longer recording frame sizes on
walks that never read windows.

| Bench | Base median | Variant median | Paired median | Faster | Invocation |
|---|---:|---:|---:|---|---|
| `file-info` (index-only `inspect`), Germany, cold | 429 ms | 294 ms | -158 ms | 4 of 4 | `236b68cd` |
| `file-info`, Europe, cold | 3,222 ms | 1,861 ms | -1,343 ms | 4 of 4 | `3b2ee230` |
| `tag-select --filter r/type=multipolygon`, Germany, cold | 2,588 ms | 2,466 ms | -118 ms | 4 of 4 | `c94cc05e` |
| `file-info`, Germany, fully cached | 55.8 ms | 54.7 ms | -0.9 ms | 3 of 4 | `1c99c1db` |
| `dedupe-self` (`cat --dedupe`, self-merge), Germany, cold | 8,278 ms | 8,271 ms | +42 ms | 2 of 4 | `9fd165e3` |
| `dedupe-pair --with one-relation`, Denmark, cold, variant `25d8939a` | 336 ms | 433 ms | slower | 0 of 4 | `7e5ac9e3` |
| `sort-cold --variant indexed`, Germany, variant `25d8939a` | 3,421 ms | 3,661 ms | +224 ms | 0 of 4 | `053f1d78` |

`25d8939a` has the same window policy as `a56582cb`. The self-merge sends every
blob through an overlap sweep. The two-input `dedupe-pair` and `sort` also copy
long stretches through passthrough, and there both lost. Pass 1 got faster
(sort's index build 448 ms to 272 ms, `e5a83dfa` against `5194710a`) and pass 2
slower (2,797 ms to 3,368 ms, device reads in it 2,750 MiB to 4,001 MiB). Pass
2 gives the kernel no advice of its own. The walk's windows and episodes had
been warming the bodies it then copies.

So the `blob_merge` pass 1 indexing walk is granted the old policy
(`HeaderWalker::reading_bodies_ahead`). The walk that only validates after a
refused worker is not. This is a scoped exception: the grant is speculative
warming, not a promise that pass 2 reads every byte it warms. Its benefit was
measured only on inputs that fit in the page cache, on one host. With the
variant `c8b3375e`, which has the grant (the landing commit adds only the type
bound that keeps the grant off `O_DIRECT` walks):

| Bench | Base median | Variant median | Paired median | Faster | Invocation |
|---|---:|---:|---:|---|---|
| `dedupe-pair --with one-relation`, Denmark, cold | 321 ms | 325 ms | +2 ms | 2 of 4 | `dbd064ac` |
| `sort-cold --variant indexed`, Germany | 3,350 ms | 3,298 ms | -10 ms | 2 of 4 | `029e5ecb` |
| `dedupe-self`, Germany, cold | 8,141 ms | 8,166 ms | +28 ms | 1 of 4 | `d7c0b5d1` |
| `apply-diff --osc 4705`, Germany, cold, variant `912ec5ad` | 3,211 ms | 3,208 ms | -1.5 ms | 3 of 4 | `aa06b2d3` |
| `embed-locations --index-type sparse`, Germany, cold, variant `912ec5ad` | 7,765 ms | 7,646 ms | -123 ms | 4 of 4 | `0908aaa6` |

The last two rows are commands whose buffered walks pass over bodies that a
later stage reads, and which the grant does not cover. `912ec5ad` has the
landing commit's production code. `apply-diff` gained its `--cache` param for
this.

A pass 2 that reads ahead of its own demand would let the grant go. It is not
built here. In an exploratory prototype, the copy loop (`copy_range_with`) copied
in 8 MiB calls and advised `WILLNEED` up to 64 MiB ahead of each, with the grant
off. Cold Germany `sort-cold` ran 2,168, 2,138 and 2,272 ms (`6138c8c3`), and
cold Denmark `dedupe-pair` 274 ms best of three (`d1d0751e`), both below the
base medians above. Whether that holds as a policy for every writer backend is
open.

Superseded the same day: the grant is gone, and pass 2's copy reads ahead of
itself instead, on every writer backend (`sort.md` and `cat.md`, "Read-ahead
inside the passthrough copy"). Every buffered walk now probes only. The
symbols this section names (`HeaderWalker::reading_bodies_ahead`, the
`header_walk_prefetch_*` and `header_walk_cached_*` counters) no longer exist.

The other walks read less from the device. At the last 0.1 s sample, a
Germany `inspect` round had read 2,017 MB at the base (`291bdab2`, t=0.401 s of
0.421 s) and 473 MB in the variant (`2d338e8a`, t=0.201 s of 0.256 s). The
sampler misses what each read after its last sample, so the totals are not
established, only that sampled reads fell substantially. In the exploratory
HEAD cell (`80957186`), the base walk opened 49 windows and advised 1,644 MB.

In an exploratory pair, the sparse filter's schedule walk went from 380 ms to
263 ms and read 223 MiB instead of 876 MiB (`51cc59b8` against `3a296b7b`). Its
later pass took about 60 ms longer there, plausibly because the walk's advice
had warmed bodies that pass reads. The matched rounds above show no net loss.
The recorded planet helper cells below had zero window and episode activity.
Planet was not measured against this change.

A walk without helpers reads one frame per device latency on a cold file of
small frames, where it would have read windows before. That covers a walk
whose discovery helper is refused or not yet admitted. A refused warmer leaves
discovery running, and the walk still gains from it. The seed search recognises
`OSMData` only as the first header field, which the framing parser does not
require. On a file written otherwise no warmer starts, and discovery is
limited by serial header I/O. Not measured.

The ticket's third part, the schedule adviser's coalescing
(`coalesce_willneed_ranges`), is declined without a change. It joins two
selected body ranges whose gap is at most 4 KiB, whatever the gap holds, a
whole rejected tiny frame included. The extra advised span is the sum of the
bridged gaps, at most 4 KiB per join. That bounds the logical span, not the
device reads the advice causes, which were not measured.

Not measured: the geocode build's schedule walk, the extract schedule walks
and the `O_DIRECT` walks, whose window policy did not change.

## Header helpers on every buffered header walk (bygg, 2026-12-06, against `04facd7b`)

Buffered `HeaderWalker` walks now run with helpers that seek headers ahead of
them. `reference/pipeline.md`, after the positional helpers, names which walks,
and the one left without by design (the `getparents` arm choice's blob-count
probe). Matched `brokkr bench --rounds 4 --commit 04facd7b --commit 1c290168`,
planet, kernel 7.3.7-x64v3-xanmod1, one trim at the head of the suite.
`1c290168` and the later `7ca1c17e` are successive measurement variants, the
second amended into the landing commit; `7ca1c17e` moved the streamed routes'
admission from the stream's first demand to the pool's ready point, and the
`tag-select` row was measured again on it. `--cache cold` evicts the input
before each child; the last two rows have no cache preparation, and planet
does not fit in memory.

| Bench | Base median | Helpers median | Paired median | Faster | Invocation |
|---|---:|---:|---:|---|---|
| `file-info` (index-only `inspect`), cold | 7,240 ms | 412 ms | -6,829 ms | 4 of 4 | `df31234e` |
| `parent-select` (getparents walker arm), cold | 16,088 ms | 10,045 ms | -6,034 ms | 4 of 4 | `393f9418` |
| `id-select --add-referenced yes`, cold | 6,999 ms | 716 ms | -6,282 ms | 4 of 4 | `3ec6bbf2` |
| `tag-select` (streamed classify walk), cold | 39,775 ms | 36,075 ms | -3,695 ms | 4 of 4 | `3d008349` |
| `tag-select`, cold, against `7ca1c17e` | 39,753 ms | 35,940 ms | -3,789 ms | 4 of 4 | `de97635a` |
| `sort-cold --variant indexed` (pass 1 is the walk) | 68,173 ms | 61,630 ms | -6,600 ms | 4 of 4 | `20d5e949` |
| `id-remap` (renumber), cold | 64,802 ms | 63,606 ms | -962 ms | 3 of 4 | `2a8f1f77` |
| `id-remap`, no cache preparation | 64,674 ms | 61,625 ms | -2,542 ms | 3 of 4 | `eb9c83d5` |
| `apply-diff --osc 4913` | 114,685 ms | 114,146 ms | -525 ms | 3 of 4 | `596d06b2` |

Where a command's wall was its cold walk, the walk is gone from it: the
getparents schedule span went from 6,537 ms to 340 ms (exploratory cells
`048aa20f`, `1f2486f1`), decode unchanged. Cold renumber, whose walk feeds
pass 1 as it goes, and apply-changes with no cache preparation, whose scanner
walks beside its workers, moved by under 2 % end to end; renumber with no
cache preparation moved 3.9 % by paired median, 3 of 4 rounds, more than the
cold rows, which these cells do not explain. Why their cold walk cost so
little before is not established by these cells. An exploratory renumber pair (`df8b38fd` 102 s,
`7251e250` 74 s) is not a result: the base cell started 16.4 s after the
variant cell, during whose run the device wrote 104,537 MB, and ran at a mean
write wait of 43.4 ms per request, against about 5 to 9 ms in the matched
cells.

Small frames (Germany, `file-info` cold, exploratory, `74a1362e` against
`18203de3`): 1,260 ms to 401 ms. Device reads at each run's last sample were
2,606 MiB and 1,693 MiB. The walker's dense windows still ran (43 windows and
advice episodes against 77). Turning them off beside the helpers is measured
in "Header windows off beside the helpers".

The add-locations-to-ways external join stopped at the end of its metadata
scan, planet cold, `--rounds 2 --commit 04facd7b --commit 7ca1c17e`
(`embed-locations --index-type external --cache cold --stop
EXTJOIN_META_SCAN_END`, invocation `e2e8ab7a`): 8,401 ms to 1,301 ms, faster in
2 of 2; the `EXTJOIN_META_SCAN` span 8,246 ms to 1,104 ms (`5d595283`,
`e1ab3965`), what is left being mostly the boundary node blobs it decodes.

Warm, the helpers cost their start: index-only `inspect` of Germany with its
input fully cached, `--rounds 4 --commit 04facd7b --commit 7ca1c17e --cache
warm` (invocation `06deec15`), 38.8 ms to 49.6 ms, slower in 4 of 4, +10.5 ms
paired. A walk that never waits on the device still starts a discovery thread
and up to 32 warmers. A start gated on the walk meeting a cache miss could
not use the walker's residency counters, which only saw dense refills and now
count only on the walk granted read-ahead ("Header windows off beside the
helpers"). Such a gate needs its own signal on the reads the walk needs.

Not measured: the extract schedule walks, which take the same helpers as the
completed walks above, and a warm planet cell (planet does not fit in memory
on bygg).

## Peak memory of the positional read (bygg, 2026-12-03, `ffe9644a`)

Question: how much more memory does the positional read take than the stream? Peak
resident size (`hwm`) of `tag-select --omit-referenced yes`, three iterations per
cell, Linux 7.2.14 (xanmod). The stream cells are the same tree with the positional
branch disabled. The tree was dirty in comments, tests and markdown only.

| Read | Positional | Stream |
|---|---:|---:|
| Planet indexed, `w/highway=primary`, `--direct-io yes` | 962 to 1,014 MB (`1544e466`) | 453 to 471 MB (`bcd4b489`) |
| Planet raw, `r/type=multipolygon --force yes`, `--direct-io yes` | 1,064 to 1,105 MB (`98c0149a`) | 604 to 618 MB (`759b81f6`) |
| Planet raw, the same, buffered | highest 562 MB (`4e548a20`) | highest 575 MB (`ca364158`) |
| Germany raw, the same, `--direct-io yes` | highest sampled 203 MB (`39dbf9cc`) | highest sampled 209 MB (`1989cddc`) |

Direct planet reads took about 0.5 GB more than the stream. The buffered planet read is
level. Germany is not settled. `hwm` is sampled every 0.1 s and misses a rise after the
last sample, and Germany rises to its peak in its last 0.1 s. The same code gave 194 MB
(`cc9fb3b1`) and 258 MB (`ec9ff827`).

Discovery now allocates the body it queues for a reader, where each reader allocated
its own, and the readers share their aligned buffers (pbfhogg#124). Matched rounds of
such reads, `--direct-io yes`, against `95bca33b`, which has the code of the table
above. `673d2bb7` is the measured revision, an earlier state of the landing commit. Its
`positional_direct_body_wait_ns` also covers taking and returning the aligned buffer.
Peaks are the range over the rounds:

| Read | Peak, `95bca33b` | Peak, `673d2bb7` | Wall, `95bca33b` | Wall, `673d2bb7` | Slower in | Invocation |
|---|---:|---:|---:|---:|---:|---|
| Planet, `w/highway=primary` | 952 to 1,019 MB | 642 to 663 MB | 11,469 ms | 11,604 ms | 4 of 4 | `27ff5f62` |
| Planet raw, everything kept | 1,062 to 1,188 MB | 733 to 766 MB | 17,885 ms | 17,893 ms | 3 of 4 | `3059c2aa` |
| Europe raw, everything kept | 421 to 434 MB | 397 to 424 MB | 8,586 ms | 8,634 ms | 3 of 4 | `11485d18` |
| Germany raw, everything kept | not compared | not compared | 1,203 ms | 1,206 ms | 6 of 10 | `b09c81a4` |

Europe also peaks at its very end, so its peaks depend on the last sample. Its mean
resident size from 5.0 to 7.5 s, one run each, was 303 MB before (`861329fe`) and 254 MB
after (`e547f780`).

Verdict: landed, as an interim fix. The direct payload work in pbfhogg#119 is meant to
replace this allocation and the copy. Against the stream cells of the first table, about
0.2 GB is left on the highway read and about 0.15 GB on the planet read that keeps
everything. The highway read was slower in every round. The median of the paired
differences is 157 ms (1.4 %), cause not looked for.

Prototypes on the direct highway read, dirty trees, all 11.5 to 11.7 s:

- `POSITIONAL_BODY_READERS` at 4 instead of 32: 612 to 625 MB (`89d2918f`). Four are too
  few for small frames ("Positional helpers sized by frames").
- Waking the reader that parked last: 875 to 950 MB (`3a62ac9c`). 15 to 17 of the 32
  readers still read a body (`12c851b7`).
- Discovery allocating the body: 695 to 715 MB (`2fc05ec1`). Sharing the aligned buffers
  as well: 653 to 682 MB (`480c1e0e`).

Hypothesis, not measured: each reader allocated from a malloc arena of its own, the
decode threads freed the bodies, and every arena kept its own peak. Minor page faults on
the highway read fell from 429,837 (`e136d36b`) to 167,345 (`bb256589`), which fits that
and does not prove it.

## Positional payloads read without a zero fill (bygg, 2026-12-03, against `7942e2ae`)

The positional walk reads a kept buffered payload into spare capacity, where it
zero-filled the buffer first and so wrote every byte twice (pbfhogg#113). It also no
longer allocates a buffer that a helper's body replaced unused. Matched rounds of
`tag-select --omit-referenced yes`, host kernel Linux 7.2.14 (xanmod). `7ba3d939` is
the landing commit's code, and is not on the branch.

| Read, buffered | `7942e2ae` | `7ba3d939` | Faster in | Median paired | Invocation |
|---|---:|---:|---:|---:|---|
| Planet raw, `r/type=multipolygon --force yes` (keeps everything, 91.5 GB of bodies) | 19,307 ms | 18,728 ms | 4 of 4 | -581 ms | `29245922` |
| Germany raw, the same, `--cache cold` | 1,324 ms | 1,261 ms | 6 of 6 | -64 ms | `8ea1f390` |
| Planet indexed, `r/type=multipolygon`, `--cache cold` (selective) | 1,090 ms | 1,069 ms | 3 of 4 | -38 ms | `85b102ed` |
| Planet indexed, `w/highway=primary` (a whole section kept, 29.2 GB of bodies) | 11,672 ms | 11,676 ms | 2 of 4 | +7 ms | `c2428a05` |

Verdict: landed. The two reads that keep everything gain. The last one does not: it
already kept the pipeline fed, with stage 1 blocked 4.0 to 4.6 s on a full raw channel
and the dispatcher waiting about 0.1 s for frames (`7f185f74`, `8963d3f6`). CPU was not
compared. Earlier states of the code, after one trim, gave -465 ms on planet
(`48c03100`, `ed1ebf7c`), -56 ms on Germany (`01b53772`), +0.1 ms on the selective read
(`8f02dc9e`, `55b6efa7`) and +37 ms on the last (`ea97dfd2`). The earlier Germany cell
without the zero fill (`cfa780d9`, section "Small frames") showed no gain, before the
helpers were sized by frames.

A prototype ran the direct body readers (32 threads, at most 8 MiB being read at
once) on buffered input too, each body advised `WILLNEED` first. One planet cell
each, on dirty trees: 18.8 s (`473daa2c`) against 18.7 s with the zero fill alone
removed (`b9ee810a`), so no gain was seen. That does not settle how pbfhogg#119
should read bodies. Without the advice it was 28.4 s (`0c60fb24`), cause not
isolated.

## Where a direct read of small frames waits (bygg, 2026-12-03, `7942e2ae`)

Question (pbfhogg#117, pbfhogg#119): why does the positional read trail the stream
by about 0.2 s on direct Germany, where everything is kept? The positional cells
are clean `7942e2ae`, before the zero fill went (section above). The stream cells are
the same revision with the positional branch disabled in the tree. Germany ran three
iterations (the best is shown), planet one:

| Read, everything kept | Positional | Stream |
|---|---:|---:|
| Germany, buffered, cold | 1,292 ms (`5262ac9b`) | 1,193 ms (`3ceb0fd1`) |
| Planet, buffered | 19.5 s (`41939b86`) | 18.6 s (`ad16f141`) |
| Germany, `--direct-io yes` | 1,196 ms (`f9874fbb`) | 1,028 ms (`913584e9`) |
| Planet, `--direct-io yes` | 18.0 s (`cea378dc`) | 17.7 s (`0c357930`) |

Prototypes on direct Germany, dirty trees, 3 to 5 iterations each. They show where
the gap builds up in those runs and leave its cause open:

- **Where it builds up.** An instrumented stream (`024ab8cc`) and the positional
  read with merged body requests as below (`8ec003cc`) were compared. By frame
  53,248 the stream stood at 0.418 s and the positional read at 0.575 s, and the
  dispatcher had waited 0.050 and 0.212 s on an empty raw channel. The rest of the
  two runs took about the same time. The walk had waited 0.229 s on body reads in
  flight, which can overlap the dispatcher's wait.
- **Merging body requests did not move the wall.** The body readers made one request
  per body, 62,461 in all. Taking neighbours into one request of up to 1 MiB left
  about 18,000 (`c128549d`), and about 12,500 with 32 MiB in flight (`0e562512`).
  The prototypes counted requests in `pipeline_positional_body_failed`.
- **Hypothesis: header latency.** Discovery spent 0.44 s fetching headers, 0.41 s of
  it in about 1,850 of 61,000 steps, at about 220 us each (`80870d34`). With 64
  warmers instead of 32, on top of the merged requests, the read took 1,148 to
  1,168 ms and such steps fell to about 970 (`11ebc7eb`). Whether the slow steps
  held up the walk was not shown.

- **A window read at a missed header did not help.** On the landing commit of the
  section above, a header discovery did not find read 1 MiB there, which served the
  headers after it. The wall was 1,190 to 1,211 ms (`43774298`). With merged body
  requests as well it was about 1.25 s (`4233ed67`), which also copied each merged
  body once more than before. Slow steps fell to 608 and took about 810 us each, so
  discovery spent as long on headers as before.

Verdict: nothing landed for it. Not run: several windows in flight ahead of discovery,
which is what the stream does; 64 warmers without merged requests; 64 warmers on
planet; where the next frame waits while a decode worker is idle.

Measured again on a newer kernel (bygg, 2026-12-04, `334163bf`, Linux 7.3.7 xanmod;
the cells above ran on 7.2.14). Same filter and same arms, the stream again with the
positional branch disabled in the tree. Best of three on Germany, one run on planet:

| Read, everything kept | Positional | Stream |
|---|---:|---:|
| Germany, `--direct-io yes` | 1,201 ms (`ad0a0b73`) | 1,022 ms (`cba839f2`) |
| Planet, `--direct-io yes` | 17.8 s (`89158c78`) | 17.6 s (`4a0ca391`) |

The gap on Germany is the same, and neither arm got noticeably faster. These are
separate cells, not matched rounds. Buffered reads were not run on this kernel.

## Read-ahead for whole-file walks outside the pipelined read (bygg, 2026-12-03, against `4aabc0de`)

Question (pbfhogg#121): do the commands that read every byte of a buffered file
without the pipelined reader wait on the read? They did: `check --index` read
planet at a flat 3.2 GB/s with at most 4 device requests in flight at a sample and
14.9 cores busy, and the writers of `cat` and `getid --invert` waited for input for
most of the run. Host kernel Linux 7.2.14 (xanmod).

Plain `cat`, matched rounds after one trim: `brokkr bench --rounds 4 --commit
4aabc0de --commit 8bfeaf98 copy-pbf --dataset planet`, invocation `9e61c22a`.
`8bfeaf98` is the measured variant, an earlier state of the landing commit with the
same read-ahead, reachable only through the reflog.

| Round | `4aabc0de` | `8bfeaf98` |
|---|---:|---:|
| 1 | 43.3 s | 48.3 s |
| 2 | 59.8 s | 56.2 s |
| 3 | 58.5 s | 47.7 s |
| 4 | 58.2 s | 47.7 s |

Medians 58.3 and 48.0 s, faster in 3 of 4, median paired difference -7.0 s. The
lost round is the first cell after the trim, which the old code had. The copy
writes 92 GB to the drive it reads. Without read-ahead the writer waits for input
(48 s of 58 s in `ea3a04fc`); with it the reader waits for the writer
(`12ac825c`), so the gain follows how fast the drive takes the output. Single cells
of the change ran from 30.5 s (`936818e5`, a prototype) to 45.4 s (`12ac825c`).

The others are single planet cells on dirty trees, with unequal predecessors, so
they show that the runs were faster and not by how much:

| Command | `4aabc0de` | With read-ahead | Tree |
|---|---:|---:|---|
| `index-integrity` (`check --index`) | 28.8 s (`1c62ab5e`) | 18.2 s (`ae7f985f`) | early |
| `id-select --invert yes --cache cold` (`getid --invert`) | 85.9 s (`44704de3`) | 30.6 s (`da771383`) | final |
| the same, snapshot `8k` (1.45 M blobs) | 99.8 s (`179d4119`) | 41.6 s (`85553c0e`) | early |
| `perturb-pbf --strip-indexdata yes` (`degrade`) | 58.4 s (`c37b9f59`) | 42.0 s (`81fe45e0`) | early |

The `getid --invert` cells also change its walk, from one read at a time behind a
header walk to whole frames and a decode pool, and do not separate the two. `check
--index` had 96 requests in flight and 27.6 cores busy with read-ahead.

On a cached file it costs nothing measurable: warm Germany `index-integrity`,
iterations 2 to 5, 912 to 920 ms (`265da544`) against 919 to 936 ms (`6d3f386f`).

Sampled peak anonymous memory rose by about 180, 100, 42 and 45 MB over the `cat`
rounds, and in the single pairs by about 240 MB for `getid --invert`, 200 MB for
`degrade` and 55 MB for `check --index`. Dirty pages peak higher too, since the
reader now outruns writeback: 0.4 against 5.4 GB in round 3 of `cat`.

Verdict: landed. Not run: matched rounds of the others, `cat --reindex` and
`--repair`, slower storage, input and output on separate drives.

## Unfiltered buffered stream, no slowdown (bygg, 2026-12-03, `76b125ab` against `2a7bf0f3`)

Question (pbfhogg#120): did the buffered stream get about 5 % slower between
these commits? The suspicion was one dirty cell of the forced filtered read
with the positional branch off, 28.2 s (`815a8bd2`), against committed rounds
of 26.2 to 27.6 s (`a6ccab2e`).

One trim at the suite head, then `brokkr bench --rounds 4 --commit 2a7bf0f3
--commit 76b125ab file-info --dataset planet --mode extended`, a read that
streams the whole file at both commits, invocation `efaeaeb5`: medians 28,310
against 28,261 ms, `76b125ab` faster in 4 of 4, median paired difference
-56 ms (0.2 %).

Verdict: no slowdown on the unfiltered stream. The suspect cell differed from
the rounds in more than its code: it was a live-tree build, it started with
1.8 GB of dirty pages, and the device wrote about 2 GB during it, against
about 0.26 GB. Which of these cost the time was not isolated. Not run: a
committed variant of `76b125ab` with the positional branch off, so the
filtered stream itself has no matched pair. A filtered read of a regular file
goes positional, so that stream is no longer its route.

## Read-ahead for the buffered stream (bygg, 2026-12-03, `3b0c1391` against `8c088412`)

`3b0c1391` holds the read-ahead code. `brokkr bench --rounds 4`, planet indexed,
buffered, in the suite that the earlier state `b0666328` opened with one trim:

| Read | `8c088412` | `3b0c1391` | Faster in | Median paired | Invocation |
|---|---:|---:|---:|---:|---|
| `file-info --mode extended` (`inspect --extended`) | 28,297 ms | 25,109 ms | 4 of 4 | -3,188 ms | `298e45cf` |
| `tag-select r/type=multipolygon --omit-referenced yes` (guard, positional) | 1,041 ms | 1,063 ms | 1 of 4 | +19 ms | `6f88bc57` |

The guard is there because positional discovery shares the walk frontier that
changed. Its 1.8 % is under the line for chasing, and `b0666328`, with the same
frontier, measured -21 ms (3 of 4 faster, `ae5efefd`).

`b0666328` advised its whole 64 MiB at once, where the landing code starts at
16 MiB and grows. Its `inspect --extended` rounds (28,299 to 25,393 ms, 4 of 4,
`46a67d84`) show the mechanism: the device never had more than 4 requests in
flight at a sample without advice and peaked at 43 to 61 with it, cores went
from 23.2-24.7 to 29.7-29.8, and in round 2 the dispatcher's wait on an empty
raw channel fell from 23.2 to 0.14 s (`48a57ca5`, `afbf525c`). Peak anonymous
memory rose by a median of about 70 MB over the paired rounds, cause not
measured.

Question (pbfhogg#118): why does a buffered stream read slower than the drive?
One thread reading front to back through the kernel's readahead window keeps
about three requests in flight (`read_ahead_kb` is 128 on bygg's drive). On
planet raw that was a flat 3.3 GB/s through the node section while decode had
cores to spare; with advice the same section read at 6.2 GB/s (device reads over
the first 10 s of `815a8bd2` and `708cbf55`). The baseline with the device's own
readahead raised was not run, so the window as the cause is inferred.

The change: where a pipelined read of a buffered regular file can reject
nothing, one optional thread keeps up to 64 MiB past the walk advised
`WILLNEED`, by byte range (`read::stream_ahead`). The rest of this section is single
exploratory cells on the dirty tree, not matched rounds; host kernel Linux
7.2.14 (xanmod):

| Read, buffered | Before | With read-ahead |
|---|---:|---:|
| Planet indexed, `inspect --extended` | 29.2 s (`9ae272f9`) | 25.4 s (`222387a2`) |
| Planet raw, nothing rejected, positional branch off | 28.2 s (`815a8bd2`, at `76b125ab`) | 18.5 s (`4aa99abd`) |
| Germany raw, the same, cold | 1.3 to 1.4 s (`243ff89a`) | 1.18 to 1.20 s (`8de037af`) |

`9ae272f9` was a clean run of `8c088412`. The planet raw baseline is an older
commit, and a cell that ran beside heavy device writes (section "Unfiltered
buffered stream, no slowdown").

Prototypes, on the same cells, that decided the shape:

| Advice | Planet raw, positional branch off | `inspect --extended` |
|---|---:|---:|
| none | 28.2 s (`815a8bd2`) | 29.2 s (`9ae272f9`) |
| issued by the reading thread, in bursts | 20.9 s (`14953861`) | 25.3 s (`641e302d`) |
| issued by a thread of its own | 18.7 s (`708cbf55`) | 25.3 s (`5098b0ba`) |

The reading thread gets most of the gain but does not keep the drive busy
where the read is bound by it: issuing the advice takes about 14 s of a 25 s
`inspect --extended` (`fadvise_willneed_wait_ns`, `e0e69ad7`). On a file already
in the page cache one pair of cells was level to the precision recorded: warm
Germany 1.0 s with it (`f24b790e`) and 1.04 s without (`8b05d5c7`). Total kernel CPU on planet raw rose from about 8 to 27
core-seconds (the positional read uses about 25); cause not measured.

Against the positional read, which is what a filter that can reject takes even
where it rejects nothing (the pbfhogg#101 question), same base with the stream
arm forced: planet 18.5 s stream (`4aa99abd`) against 19.5 s positional
(`7be3bc41`), cold Germany 1.18 to 1.20 s (`8de037af`) against 1.28 to 1.31 s
(`275034e5`). The stream was 5 to 8 % ahead in these single cells. The read is a
kind filter over an unindexed file, which is any file that did not pass through
pbfhogg: the ordinary case for a library reader. Some commands need `--force`
for it.
Verdict: the routing stays, since nothing known before the walk tells that file
from one the filter does reject in, and pbfhogg#119 is where one acquisition
serves both. Not run:
the same on `O_DIRECT`, other lead distances, slower storage.

## Positional helpers sized by frames, direct discovery from the probe cache (bygg, 2026-12-03, `4676930e` against `7d391c62`)

`4676930e` is the code of the landing commit, reachable only through the
reflog. One trim at the suite head, then `brokkr bench --rounds 4 --commit
7d391c62 --commit 4676930e tag-select --input raw --force yes --filter
r/type=multipolygon --omit-referenced yes`, tag-select v6, every read keeping
everything:

| Read | `7d391c62` | `4676930e` | Faster in | Median paired | Invocation |
|---|---:|---:|---:|---:|---|
| Germany, `--cache cold` | 1,674 ms | 1,290 ms | 4 of 4 | -383 ms | `f06f874e` |
| Germany, `--direct-io yes` | 3,166 ms | 1,214 ms | 4 of 4 | -1,955 ms | `ca177b67` |
| Planet, buffered | 19,067 ms | 19,396 ms | 0 of 4 | +331 ms | `2648cf73` |
| Planet, `--direct-io yes` | 18,050 ms | 17,875 ms | 4 of 4 | -184 ms | `2cad1fb4` |

Buffered planet is 1.7 % slower, below the line for chasing. The stream was
not an arm of these rounds; the exploratory cells below carry it.

Question: why does a positional read that rejects nothing lose to the
stream on small frames (section "Small frames" below)? Germany raw, 62,461
frames of about 75 KB, `tag-select --input raw --force yes --filter
r/type=multipolygon --omit-referenced yes`, `--iterations 3`. Host kernel
Linux 7.2.14 (xanmod).

Cumulative device reads over time placed the whole buffered loss in the
first half second (`6d5ebb7b` read 0.72 GB by 0.5 s where the stream,
`8d71f59c`, read 1.78 GB; afterwards positional was the faster). The first
256 MiB warmer window had no warmer, so about 3,400 small frames were walked
at one device latency each. Planet puts about 140 frames there.

Single exploratory cells on the dirty tree, the best of three iterations
where three ran; not a matched A/B:

| Read | `7d391c62` | Final code | Stream (positional branch off) |
|---|---:|---:|---:|
| Germany, buffered | 1,673 ms (`6d5ebb7b`) | 1,255 ms (`9be9f01c`) | 1,324 ms (`f915d3cf`) |
| Germany, `--direct-io yes` | 3,317 ms (`87b60265`) | 1,206 ms (`8134e498`) | 1,012 ms (`aee8cb79`) |
| Planet raw, keep-all, buffered | 20.0 s median of four | 19.5 s (`e05e17b4`) | not run on this tree |
| Planet raw, keep-all, direct | 18.5 s median of four | 18.0 s (`04ec24df`) | not run on this tree |
| Planet indexed, selective, buffered | about 1.06 s | 1,079 ms (`28c15c23`) | - |
| Planet indexed, selective, direct | about 1.1 s | 1,037 ms (`ec6a2461`) | - |
| Denmark raw, keep-all, buffered | 220 ms (`31cf3a6d`) | 153 ms (`2ea85e31`) | - |
| Denmark indexed, selective, direct | 450 ms (`44290a87`) | 48 ms (`48e1b2f5`) | - |

The planet keep-all medians are the `7d391c62` arms of the A/B below; the
selective baselines are earlier cells of this file. The direct planet cells
of the day span 17.5 to 18.2 s, single, so their sign against the stream is
unknown. Planet with locations on ways, before the direct changes, was
1,602 ms (`ce300c03`) against 1,637 ms at `7d391c62` (`7655371e`). Every
Germany iteration read the whole file from the device.

What changed, in the order the cells separated it:

- **Windows sized by frames.** Warmer windows hold about 200 frames of the
  mean size discovery has walked, instead of a fixed 256 MiB. Buffered
  Germany 1,264 ms (`62a992c5`). Small windows over the first 1.25 GiB only,
  coarse ones after, stalled where the coarse ones began (`14b0fbed`,
  1,491 ms). What a window needs is lead: its warmer takes about one device
  latency per frame, so the window has to be claimed that much ahead of the
  walk, and width and reach scale together when the window is sized by
  frames. The coarse windows of the earlier code were claimed seconds ahead,
  which is why only the first one, which had no warmer, was cold. Alone,
  direct Germany was 2,937 ms (`fee2de9c`).
- **Discovery takes headers from the probe cache on `O_DIRECT` input.** It
  read each from the device itself, so the walk overtook it and read most
  bodies itself (53,146 of 62,461 bodies absent in `dd1ad412`).
  Direct Germany 2,196 ms (`b386444e`).
- **32 body readers, at most 8 MiB being read at once.** Direct Germany
  about 1.2 s. Before the discovery change 32 readers alone had changed
  nothing (`dd1ad412`, 2,964 ms).
- **Body readers wait apart from the walk.** The 32 readers first cost the
  selective planet read 0.2 to 0.3 s (`29440c3b`, `f9f78525`): every frame the
  walk passed woke them all, and kernel CPU in the skipping phase was about
  ten times higher. With their own condition variable it returned to 1.03 s.

The other cells of the day, all single and on the dirty tree as it then
stood: 16 MiB windows everywhere, buffered Germany 1,252 ms (`55f8329f`, the
first sign that windows were the cause); frame-sized windows after the
wake-up fixes, buffered Germany 1,261 ms (`6d79fe53`) and 1,279 ms
(`9827fd5c`); direct Germany with 32 readers and 512 frames 1,231 ms
(`72af41da`), with the byte bound 1,239 ms (`dbc30012`), with the readers'
own wait queue 1,202 ms (`ad4677d0`) and 1,194 ms (`e4ba45fa`); buffered
planet keep-all 18,558 ms (`46e38da2`); direct planet keep-all 17,504 ms
(`2d5ae7c0`) and 18,176 ms (`628f95fa`); selective planet buffered 1,056 ms
(`41f4b41a`), and direct 1,028 ms (`ffa7744e`), 1,020 ms (`3482cf89`, four
readers) and 1,032 ms (`f5bf80b4`). Cells later in the day on the same table
rows, before the scheduler was put under one lock: buffered Germany 1,265 ms
(`8e7045f2`), direct 1,191 ms (`186ebac4`), planet keep-all buffered 19.4 s
(`67910655`), direct 17.8 s (`e5376064`), selective buffered 1,064 ms
(`ea2f13f4`) and direct 1,052 ms (`27cf8671`).

Direct Germany, attributed. Of 62,461 bodies 62,458 came from helpers, the
walk waited 0.28 s on them in all and 14 headers missed the probe cache
(`186ebac4`), so warming is not what separates it from the stream. Function
profiles of both arms show the same decode cost per frame (237 and 244 us of
decompression, 150 and 149 us of block validation; `f4aadaf8`, `c55ef9e8`),
so the helper threads do not slow decode. The walk spent 0.52 s in the body
cache's bookkeeping, which scanned the cache and notified it at every frame
(`9057902b`); with no scan of the cache, and notifying only parked threads, the
wall did not move (`f53bd671`, 1,198 ms) though the walk then waited on a full
decode queue as the stream does. Reading neighbouring queued bodies in one
request of up to 1 MiB did not help either (`b5684c19` 1,199 ms, with eight
readers `85d74af1` 1,240 ms) and was removed. What is left is the device
traffic: 5.3 GB read against the stream's 4.7 GB, the difference being each
header probed on its own before its body. At the stream's 6 GB/s that is
about 0.1 s of the gap: inferred from the totals, not isolated. A read that
takes headers and bodies together is pbfhogg#119.

With the page cache prepared by brokkr (tag-select v6 `--cache`), buffered
Germany was level both ways: warm, 1,058 ms positional (`9e6eafa1`) against
1,038 ms stream (`8b05d5c7`); cold, 1,292 ms (`34691876`) against 1,341 ms
(`487d73d7`).

Verdict, from before the buffered stream had read-ahead (the section above has
the comparison since): the positional read stays the acquisition for a
selection that rejects nothing, with no routing to the stream, on one host and
unmatched cells. On buffered input it is level with the stream on Germany and, from
the matched pair below, ahead on planet (`76b125ab` against `2a7bf0f3`); on
direct Germany it is about 0.2 s behind (pbfhogg#117). Reopen it if the
buffered stream gets a real device queue (pbfhogg#118). Not run: a matched
stream arm, the stream on planet with this tree, a selective read of a
small-frame file beyond Denmark's size, files whose frame size shrinks
sharply between sections, slower storage. The walks that start no helpers
(pbfhogg#112) gain nothing from it.

The interim change before it, `7d391c62` against `76b125ab`, planet raw,
`r/type=multipolygon --force yes --omit-referenced yes`, one trim at the
suite head, `--rounds 4`: direct faster 4 of 4, medians 18,471 against
18,646 ms, median paired -243 ms (`7b31194d`); buffered slower 4 of 4,
medians 20,032 against 19,913 ms, median paired +122 ms, 0.6 %
(`80a90213`), under the line for chasing.

## Unindexed kind filter, stream against positional with advice (bygg, 2026-12-02, `76b125ab` against `2a7bf0f3`)

The F cell of the committed A/B below, re-measured after the positional
mode gained discovery's `WILLNEED` advice over authorized bodies. One trim
at the suite head, then `brokkr bench --rounds 4 --commit 2a7bf0f3
--commit 76b125ab tag-select --dataset planet --input raw --force yes
--filter r/type=multipolygon --omit-referenced yes`, tag-select v5,
invocation `a6ccab2e`:

| Arm | Rounds | Median |
|---|---|---:|
| `2a7bf0f3`, stream | 27.4, 26.2, 26.3, 27.6 s | 26.9 s |
| `76b125ab`, positional | 18.9, 19.2, 19.0, 19.4 s | 19.1 s |

Host kernel Linux 7.2.14 (xanmod). Disk-read figures in this section are
converted from brokkr's sidecar display, which then showed MiB under an MB label
(brokkr#243); older sections of this file that quote sidecar disk reads in
GB divided that display by 1000 and read about 4.6 % low.

Positional faster in 4 of 4, median paired difference 7.763 s. Phase
split, round 2 (`e50699f0` against `8031855f`): the one scan phase 26.2 to
19.2 s, disk read 91.1 to 91.5 GB, cores 16.8 to 25.7, sampled device
requests in flight median 3 to 14 and p90 4 to 39. Both arms read every
body. The comparison changes the whole acquisition path, so it does not
assign the gain to the `WILLNEED` advice alone. The F cost recorded below
(1.8 s) is reversed on this host and read.

Same suite with `--direct-io yes`, invocation `8244be83`: stream rounds
18.1, 18.9, 18.0, 17.8 s (median 18.0 s), positional 18.8, 18.9, 18.9,
18.8 s (median 18.8 s); positional slower in 4 of 4, median paired
difference +797 ms (4 %). Round 3 (`4103b66f` against `b02264dd`): cores
26.8 to 25.2, disk read 90.9 to 92.3 GB. `--direct-io` switches the output
writer as well as the input reader, and the scan span includes the
writer's flush, so buffered and direct walls compare end to end, not
reader to reader. Both pairs compare the two revisions; the same-HEAD
stream cells below cross-check the commit confound.

Exploratory single dirty cells on the direct read, each named against
HEAD; the rows after the first two carry the changes they name together:

| Variant | Wall | Peak in flight | Run |
|---|---:|---:|---|
| `POSITIONAL_BODY_READERS` 16 | 19.2 s | 66 | `57eb0414` |
| no warmers (spawn count 0, horizon kept) | 19.2 s | - | `22fb89a3` |
| no warmers, and the body read without zero fill | 18.7 s | 44 | `f1623633` |
| body read without zero fill, `POSITIONAL_BODY_FRAMES` 256 | 18.6 s | 48 | `f4e571cd` |
| same, and `POSITIONAL_BODY_READERS` 16 | 18.5 s | 59 | `f8cac6d7` |
| HEAD with the positional branch disabled (stream), direct | 18.0 s | - | `49f242f6` |
| HEAD with the positional branch disabled (stream), buffered | 28.2 s | - | `815a8bd2` |

The two stream rows are single dirty runs against committed round
medians, with other predecessors; they address the commit confound of the
A/Bs above, not drift. On them, at HEAD on this read: buffered stream
28.2 s against positional 19.1 s, direct stream 18.0 s against positional
18.5 to 19.2 s over the variants. Counters on every direct positional cell
show stage 1 blocked on a full raw channel for long stretches (raw send
wait about 8.5 s) and total CPU matching the stream (about 475 core-s).
These settings did not recover the gap in these runs; they do not rule
out interactions among them, and no cell measured where decode waits. The
mechanism is open (pbfhogg#117).

The interim change for pbfhogg#101 (claim-owned body cache with no
release on any drop path, direct body read without zero fill, advice
budgeted on what can be issued, a probed payload served from the probe,
body-service and dispatcher counters), single cells on the dirty tree,
direct, against `--commit 76b125ab`. The first column is an early state of
the change; the second is the code as committed:

| Read | Early | Committed | HEAD | Runs |
|---|---:|---:|---:|---|
| `raw --force`, `r/type=multipolygon` (keeps all) | 18.5 s | 18.7 s | 19.1 s | `6fb246d6`, `8419da79`, `712ed6fa` |
| `indexed`, `w/highway=primary` (whole way section) | 11.6 s | 11.7 s | 11.8 s | `8bb9f869`, `6409f3fa`, `fb4e2a9d` |
| `indexed`, `r/type=multipolygon` (selective) | 1.1 s | 1.1 s | 1.1 s | `54f79911`, `fc13fd3b`, `eb427b23` |

Single cells, not a matched A/B, with different predecessors: they show
the change level with HEAD on these reads and measure no gain. For scale,
the same code (HEAD) is 18.8 s as a round median and 19.1 s as a single
cell. The committed keep-all cell's new counters: 50,758 bodies from the
helpers and 58 read by the walk (54 with none held, 4 taken over while
queued); the walk waited on a helper's read in flight 29,632 times, 9.7 s
in all, and the dispatcher waited 9.7 s on an empty raw channel. These are
totals: they cannot say whether those waits coincide.

### Small frames: Germany, buffered, cold

Same code in both arms, the stream arm with the positional branch in
`run_pipeline` disabled; `tag-select --dataset germany --input raw --force
yes --filter r/type=multipolygon --omit-referenced yes`, `--iterations 3`,
buffered. Germany raw is 62,461 frames of about 75 KB (planet raw: 50,816
of about 1.8 MB). Every iteration read the whole file from the device
(sidecar disk read about 4.3 GiB each):

| Arm | Iterations | Run |
|---|---|---|
| stream | 1,575 / 1,384 / 1,403 ms | `8d71f59c` |
| positional | 1,694 / 1,700 / 1,691 ms | `5c00903d` |
| positional, walk body read without zero fill | about 1.7 s each | `cfa780d9` |
| positional, no warmers | 3.3 / 2.9 / 2.9 s | `b89ca12b` |

Positional is about 0.3 s (22 %) slower here. Removing the zero fill did not
improve the wall in this run (section "Positional payloads read without a zero
fill" has the matched result since); the warmers are essential to the walk's dependent header chain on a
cold small-frame file. Against the stream: stage 1 raw send wait 0.23 s
against 0.03 s, decode admission wait 0.55 s against 0.22 s, dispatcher
empty-channel wait 1.07 s against 1.10 s, total CPU about equal (29
against 28 core-s). The dispatcher's extra time is admission, whose cause
these totals do not identify.

Superseded by the section above: the small-frame loss was the helpers
falling behind, not the acquisition of bodies, and the record's verdict is
there. The buffered stream's shallow device queue is pbfhogg#118.

## Positional mode in `FileReader`, speculative helpers (bygg, 2026-12-02, uncommitted against `36d98807`)

The positional filtered read becomes a mode of `FileReader`
(`read::positional_source`): the pipeline's stage 1 is the stream's own
walk, serial, with rejected payloads passed by extent and kept ones read by
exact `pread`, and the release state machine, body budget and walk handoff
are gone. Speculative helpers (`read::positional`) read ahead: a discovery
thread on the true header chain advising `WILLNEED` over each kept body's
exact extent (buffered) or reading it into a body cache (`O_DIRECT`), plus the
32 warmers. The serial header-first commands enter the same mode. Single
exploratory `--iterations 1` cells on the dirty tree; the HEAD figures for
the tag-select shapes are the committed A/B medians recorded below, the
copy-pbf and parent-select ones fresh `--commit 36d98807` cells:

| Shape (planet) | HEAD | Dirty | Run(s) |
|---|---:|---:|---|
| `tag-select r/type=multipolygon --omit-referenced yes` | 1.06 s | 1.1 s | `bc157faf` |
| same, `w/highway=primary` (whole way section kept) | 12.4 s | 11.8 s | `03d3f2c1` |
| relation, `--direct-io yes` | 1.03 s | 1.1 s | `9c1c80d3` |
| `copy-pbf --type relation` (`cat --type relation`) | 12.2 s | 0.68 s | `4454dfce`, `3a5f7b17` |
| `parent-select` (walker arm, unchanged) | 9.4 s | 9.4 s | `82313a59`, `ce1305c6` |

After the review fixes (body cache as the readers' queue, retirement on
every frame, whole-body moves on `O_DIRECT`, and the helpers' horizon
counted from the walk) the direct relation cell took 1.7 s (`a3f5390e`):
the warmers were capped at 2 GiB past the walk instead of their own 8 GiB
past discovery, and the walk read 11,570 headers itself (1.02 s of miss
wait) against 3,079 (0.37 s) before. With the horizon at the warmers' reach
plus one window: 1.1 s direct (`7b930bac`), 1.2 s buffered (`30e75271`).

Serial copy-out of kept bodies on stage 1 does not bind the dense keep
(11.8 s); parallel copy-out stays unbuilt. `parent-select`'s default query
takes the walker arm on planet, which already selected before fetching, so
the full-scan arm's change does not show there. No bench restricts the
indexed `diff` pair to some kinds. A committed matched A/B replaces these
cells.

## Positional read keeps header continuations, 32 warmers (bygg, 2026-12-02, `36d98807` against `54e6b83e`)

New counters split the direct relation read's 3.3 s: the header walk
missed the probe cache 29,829 times against 69,310 hits and spent 2.81 s
in its own device reads, while the direct body reads summed 0.48 s over
all readers. Neither the first window nor the body copy was the cost.
Single exploratory cells on the dirty tree (`brokkr bench --iterations 1`,
same filter, direct) then separated two causes:

| Cell | Wall | Walk misses | Miss wait |
|---|---:|---:|---:|
| `54e6b83e` shape (`e283b149`) | 3.3 s | 29,829 | 2.81 s |
| 32 warmers only (`9e66a350`) | 3.3 s | 29,100 | 2.81 s |
| every warmer exact read kept, 8 warmers (`763e14d9`) | 1.76 s | 12,728 | 1.09 s |
| same, cache budget 512 MiB (`89ecb0bb`) | 1.75 s | 12,915 | 1.08 s |
| every exact read kept, 32 warmers (`9b9c4f78`) | 1.06 s | 3,185 | 0.37 s |

The warmers deposited only reads up to a 4 KiB probe, but most planet
frames' headers run past the probe, and the continuation read was never
kept, so the walk read it itself on every such frame. With those kept, the
walk outran eight latency-bound warmers; 32 keep ahead. The cache budget
was not a limit.

The measured variant `0b12ea47` landed as `36d98807` with comment and
documentation edits. It keeps every successful warmer exact read, raises
`POSITIONAL_SPECULATORS` to 32 for both transports and spawns at most one
warmer per window past the read's first. The suite used one trim at its
head. To rerun with the landed variant:
`brokkr bench --rounds 4 --commit 54e6b83e --commit 36d98807 tag-select
--dataset planet --omit-referenced yes`, tag-select v5:

| Shape | Base | Variant | Faster in | Invocation |
|---|---:|---:|---:|---|
| `r/type=multipolygon --direct-io yes` | 3,307 ms | 1,029 ms | 4 of 4 | `f07a9e70` |
| `r/type=multipolygon`, buffered | 1,651 ms | 1,061 ms | 4 of 4 | `62cc25ce` |
| `w/highway=primary --direct-io yes` | 12,473 ms | 11,828 ms | 4 of 4 | `dd60189f` |

Phase split, round 1 of each: relation direct (`7eac83d0` against
`3fd91802`) scan 3,313 to 1,007 ms, cores 5.7 to 20.5, disk read 2,260 to
1,711 MB, peak RSS 588 to 618 MB, walk misses 3,046; relation buffered
(`ebc1363f` against `961f0e71`) 1,712 to 1,066 ms, cores 11.8 to 21.0;
highway direct (`5d06952b` against `b15ce17e`) 12,452 to 11,765 ms, peak
RSS 675 to 842 MB. The 167 MB is not attributed: the probe cache is
bounded at 64 MiB of data, and the extra warmers' buffers are a few MiB.
Verdict: landed. Direct input is now level with buffered on the relation
read.

## Positional read warmers on direct input (bygg, 2026-12-02, `54e6b83e` against `adb4ed93`)

The measured variant `cc8214b0` landed as `54e6b83e` with test feature
gating, comment and documentation edits. The positional warmers use
`O_DIRECT` on direct input and store their header probes in a bounded
in-memory cache keyed by exact offset and length. The header walk checks
that cache before reading a range itself. Before, the direct walk was about
50,000 serial 4 KiB device round trips. The suite used one trim at its
head. To rerun with the landed variant:
`brokkr bench --rounds 4 --commit adb4ed93 --commit 54e6b83e tag-select
--dataset planet --omit-referenced yes`, tag-select v5:

| Shape | Base | Variant | Faster in | Invocation |
|---|---:|---:|---:|---|
| `r/type=multipolygon --direct-io yes` | 7,354 ms | 3,329 ms | 4 of 4 | `b4508edc` |
| `w/highway=primary --direct-io yes` | 15,586 ms | 12,631 ms | 4 of 4 | `90e2ad53` |
| `r/type=multipolygon`, buffered (guard) | 1,654 ms | 1,642 ms | 2 of 4, +3.0 ms paired | `063bbdbb` |

Phase split, relation direct round 2 (`23cbb24e` against `f77609ba`): the
one scan phase 7,340 to 3,316 ms, cores 2.4 to 5.7, disk read 1,652 to
2,256 MB (the warmers' seed searches, 337 MB, and header continuations
the walk read itself, which the next section attributes). The variant's counters: 50,672 speculative
steps, 69,553 header-walk reads served from the cache, 452 body reads.
Verdict: landed. The buffered path is unchanged within noise. The direct
read was still twice the buffered one (3.3 s against 1.6 s); the section
above closes that.

## Positional read starts serially, threads optional (bygg, 2026-12-02, `4d42163b` against `7aa6b16b`)

The measured variant `7450cc02` landed as `4d42163b` with this performance
record added. It starts the positional filtered read serially on stage 1 and
moves it to the threaded shape at the first frame boundary after the decode
pool is built, every positional thread spawned as optional. The normal path
changes only at startup. The suite used one trim at its head. To rerun
with the landed variant:
`brokkr bench --rounds 4 --commit 7aa6b16b --commit 4d42163b tag-select
--dataset planet --filter r/type=multipolygon --omit-referenced yes`.
Invocation `773d2f5d`: base median 1640.2 ms, variant 1640.1 ms, 2 faster
and 2 slower of 4 paired rounds, median paired difference +3.2 ms. The
phase split (`6e79da4b` against `e5582920`) is flat. The variant's warmers
ran (47,937 speculative steps, 452 body reads), so the read did move to the
threaded shape. Verdict: no cost. The `w/highway=primary` cell and
`--direct-io` were not run; startup is the only changed path and the
relation cell is the shortest planet read, so it is the most sensitive to it.

## Positional filtered read, committed A/B (bygg, 2026-12-02, `0119514b` against `2a7bf0f3`)

`brokkr bench --rounds 4 --commit 2a7bf0f3 --commit 0119514b tag-select
--dataset planet --omit-referenced yes`, tag-select v5, one trim at the
suite head, every shape one invocation; A to C were repeated afterwards
with the commit order and the shape order reversed. Medians of the
paired rounds; every pair wrote the same element counts. Disk read is the
scan phase's `brokkr sidecar --compare` column for one round-2 pair.

| Shape | Base | Landing | Disk read base / landing | Invocations |
|---|---:|---:|---:|---|
| A `r/type=multipolygon`, official planet (`indexed`) | 24.8 s | 1.6 s | 36.9 / 1.7 GB | `c5d689d7`, reversed `7100624d` |
| B same, `altw` planet | 30.6 s | 3.2 s | 78.5 / 2.6 GB | `14819c2d`, reversed `06e8f165` |
| C `w/highway=primary`, `indexed` (whole way section kept) | 27.5 s | 12.4 s | - | `57d22478`, reversed `b21b21cf` |
| D1 A with `--direct-io yes` | 13.4 s | 7.4 s | 87.1 / 1.7 GB | `19cbe84f` |
| D2 C with `--direct-io yes` | 20.0 s | 15.4 s | - | `31f08d0e` |
| E `w/military_service=*`, `indexed` (about 1,675 of 17,529 way frames kept, scattered) | 25.0 s | 1.7 s | - | `6d5c72e9` |
| F A on the unindexed planet (`raw`, `--force yes`) | 26.2 s | 28.0 s | 86.9 / 87.0 GB | `9bdb9262` |
| F again, `4d42163b` as the variant | 26.2 s | 27.9 s | - | `897832cd` |

The only round off its arm's median is each invocation's first cell when
it is the base (A 13.1 s, B 32.0 s, C 28.0 s, F 27.4 s), the entry state;
the reversed repeats put the landing first and agree.

Verdicts. A, B, C, E: the win stands, the base walls of A and B are lower
than the earlier single cells (25.6 and 44.8 s). D: a win on direct input
too, but the positional direct read is latency-bound, 2.4 cores on 1.7 GB
against 12.7 on the buffered landing; synchronous aligned header probes
and body reads without warmers. F: a cost, about 1.8 s or 7 %, unchanged
by `4d42163b`. Both arms read the same 87 GB; an unindexed frame cannot be
rejected before its body, so every body is read by exact `pread` under
`POSIX_FADV_RANDOM` where the stream had sequential read-ahead. Reaching it
from the CLI takes `tags-filter --force`; a library reader over an
unindexed file with a kind filter takes it without asking. Decided by
pbfhogg#101 in the section "Unindexed kind filter" above: since the
positional mode's `WILLNEED` advice, the positional read wins this cell.

## Positional filtered read (bygg, 2026-12-02, uncommitted against `2a7bf0f3`)

Superseded by the committed A/B above; kept for the mechanism and the frame
counts.

Question: does a filtered pipelined read of a file still read the bodies
its filter rejects? It did. Since `c0ec89ca` the reader thread decides a
frame from its header and seeks over a rejected body, but the buffered
stream's one-byte sentinel read after each seek refills the 256 KiB buffer
at the far side, the rejected envelope's leading bytes are read, and
`POSIX_FADV_SEQUENTIAL` readahead follows. Single-pass
`tag-select --filter r/type=multipolygon --omit-referenced yes`,
`--iterations 1`, at `2a7bf0f3`:

| Input | Size | Frames skipped | Disk read | Wall | Cores | Run |
|---|---:|---:|---:|---:|---:|---|
| official planet (`indexed`), about 1.8 MB frames | 92.0 GB | 50,364 | 37.8 GB | 25.6 s | 0.8 | `44f7811d` |
| planet with locations on ways (`altw`), about 470 KB frames | 92.6 GB | 197,133 | 80.5 GB | 44.8 s | 0.5 | `017081ad` |

On `altw` that is 87 % of the file at 1.8 GB/s, below a plain sequential
read of the whole file: the synchronous refills defeat the read-ahead.

The change (`read::positional`): for a filtered read of a regular file the
reader's frame walk is detached from its stream and attached to a
probe-only positional source on the same open file; rejected data frames
are passed over by their declared extent, kept bodies are read by position
on four threads, an ordered release completes each frame as the stream
would, and up to eight warmers walk windows ahead of the header walk to
warm its probes' pages. Same cells on the uncommitted tree at `2a7bf0f3`:

| Input | Disk read | Wall | Cores | Body reads | Run |
|---|---:|---:|---:|---:|---|
| official planet | 1.7 GB | 1.7 s | 11.7 | - | `ec864bf8` |
| `altw` planet | 2.6 GB | 3.3 s | 6.2 | 452, 848 MB | `96e98cd4`, repeated after the review fixes as `7fa04019` (3.3 s) |

The relation bodies are 848 MB of the 2.6 GB; the rest is the 4 KiB header
probes of about 197,000 frames and the warmers' probes and searches. The
official-planet cell is now decode-bound. The case a positional read could
regress, a filter keeping a whole section,
`tag-select --omit-referenced yes` (`w/highway=primary`, official planet):
27.1 s at `d64b3548` (`4651a102`) against 12.5 s (`2c870196`), the same
3,983,027 ways written; the relation cells wrote the same 7,795,333
relations as their baselines.

These were single dirty-tree cells, and the `w/highway=primary` baseline
came from another commit; the committed A/B above replaces their numbers.

## Way hook carries the validator's ref count (bygg, 2026-12-01, `24a1b3c6` against `87606898`)

`24a1b3c6` makes `validate_way_geometry_arrays` return the `refs` count it
already computed and passes it through every `GroupProjection::way` hook,
so the public `WayProjection` can hand it out; block construction's
`NoProjection` ignores it. It landed as `6e3224dc`; `24a1b3c6`, the
measured hash, is not reachable from the branch, so a rerun names the
landing commit. Matched planet A/B after one suite-head trim, measured as
`brokkr bench --rounds 4 --commit 87606898 --commit 24a1b3c6
library-scenario --scenario decode-pipelined --dataset planet --inputs
indexed`, invocation `a461986c`: medians 183,243 ms against 184,140 ms,
the variant slower in all four rounds, median paired difference +858 ms
(+0.5 %). The sidecar shows one phase, about 3 cores and 87.7 GB read on
both arms; the wall is the pipelined drain, with validation on the decode
workers. Below the 2-5 % threshold: not chased, the change stands.

## Raw payload copies into owned blocks priced (bygg, 2026-12-01, against `caed31f5`)

Question: does an owned `PrimitiveBlock` built from an uncompressed
(`Blob.raw`) payload pay for copying that payload into its own buffer,
which it needs because `WireBlock::inline_tables` appends the offset
tables there? Keeping the input body instead would need the tables in a
second per-block allocation and the body (or a leased direct extent)
pinned for the block's life.

Method: a variant that copies every raw payload twice (copy, clear, copy
again, each behind `black_box`) against clean `caed31f5` built by
`--commit`, interleaved `--iterations 1` cells on the Denmark
`uncompressed` snapshot (1.26 GB, 7,396 raw blobs). An extra copy costing
nothing at the wall says removing the existing one gains nothing there; it
does not price the allocation or residency a different layout would
change.

| Workload | Block shape | Extra copy (ms) | HEAD (ms) |
|---|---|---|---|
| `copy-pbf --clean yes --compression none` | built and dropped on the worker | 525 / 456 / 491 | 512 / 462 / 506 |
| `library-scenario --scenario decode-pipelined` | pooled, crosses threads through the reorder buffer | 925 / 921 / 923 | 927 / 921 / 924 |
| `index-integrity` (copy then scan, no block) | none | 141 / 133 / 136 | 130 / 139 / 122 |

The pipelined drain's wall is the consumer walking elements; the copy runs
on decode workers off the critical path. A hotpath cell of `cat --clean`
(`e4729354`) puts block validation at 855 ms of core time over the 7,396
blocks, which the copy feeds. Verdict: owned blocks keep copying raw
payloads; the reasoning sits at `DecodedPayload::into_scratch`.

The scan-only sites were the ones the copy did cost: `check --index`,
plain `cat`'s unindexed reframe, `cat --reindex` and `cat --repair` now
scan and validate a raw payload where it lies, owning it only to
re-encode an unclassifiable block. `index-integrity` on the same snapshot,
borrowing vs `caed31f5`: 106 / 111 / 110 ms vs 129 / 122 / 123 / 127 ms,
medians 110 vs 125 (-12%), every pair the same sign. A first borrow cell
of 370 ms ran straight after the rebuild with a cold page cache and is
excluded; the fourth pair replaced it. Compressed input is unchanged: its
payload is inflated into the same worker scratch as before.

## Direct streams read ahead in whole extents (bygg, 2026-12-01, against `4a3df15d`)

Every direct `FileReader` (the `BlobReader` and `ElementReader` streams,
the raw-frame walks and the front probes) moved from one synchronous
256 KiB read at a time to a copying `read::direct_extents` stream: one
256 KiB transfer at a time until its position passes the first transfer,
then two threads filling whole 8 MiB extents, four queued, in file order,
with the bytes copied out as before. A is `4a3df15d` (`--commit HEAD`), B
the working tree, interleaved `--iterations 1` cells (Denmark probe:
`--iterations 3`, fastest). Direct input bypasses the kernel page cache,
so the cells were not cache-prepared.

| Workload | A runs (ms) | B runs (ms) | Peak RSS A / B |
|---|---|---|---|
| `file-info --dataset germany --mode extended --direct-io yes` | `9a3b6c3e` 1,764.1, `18ebaab3` 1,755.0 | `cbfad70b` 1,404.1, `3f22ce71` 1,420.9 | 47 / 156 MB |
| `file-info --dataset denmark --direct-io yes` (header probe) | `4170b51b` 4 | `82fb185d` 3 | |

Extended inspect fell 20%. Denmark's header probe ends inside its first
transfer and starts no worker. Type-filtered cat and direct diff are in cat.md and
diff.md (-36 to -42% and -32%). The two declined trials below held 1 MiB
in flight; this holds up to 32 MiB, past the 2 MiB the drive needs
(check.md probe).

## Four outstanding direct reads (bygg, 2026-11-30, against `69cd67db`)

A used `--commit HEAD`. B was the uncommitted trial. On sequential regular
files, four workers each issued an aligned 256 KiB positional read on the
already-open direct descriptor. The reader took completions in file order
and passed bytes through the existing frame parser and owned frame buffers.
Including the current extent, the pool held up to 1.25 MiB of aligned
input storage per reader. The first extent and recovery from short transfers
or interruptions used synchronous direct reads. Forward skips kept their
existing validation.

```sh
brokkr bench --iterations 1 --commit HEAD index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 --commit HEAD file-info --dataset germany --variant indexed --mode extended --direct-io yes
brokkr bench --iterations 1 file-info --dataset germany --variant indexed --mode extended --direct-io yes
```

Before each cell, advise the 4,748,739,680-byte input out with
`POSIX_FADV_DONTNEED`. For warm cells, read the whole file through buffered
I/O with `dd if=FILE of=/dev/null bs=8M`. `fincore --bytes` measured zero
resident bytes for cold cells and full page-rounded residency for warm
cells, both before and after each call. Each child exited 0. Peak anonymous
memory is the sidecar's sample for `CHECK_INDEX` or the extended inspect
command span.

| Order | Workload | Page cache | Arm | Run | Child wall (s) | Peak anon (KiB) |
|---:|---|---|---|---|---:|---:|
| 1 | Index integrity | Cold | A | `f2a00f0052ee4d9eabd77b49c626357b` | 1.652 | 40,064 |
| 2 | Index integrity | Cold | B | `b19b208cf5a34808a9fc81424950e164` | 1.618 | 84,700 |
| 3 | Index integrity | Warm | A | `95930446978948198632f3e361bd2f6e` | 1.418 | 83,868 |
| 4 | Index integrity | Warm | B | `b475a93d772c4be5a8ec80c68a4461a0` | 1.697 | 40,396 |
| 5 | Extended inspect | Cold | A | `38bdcb3d7bd84fffaab2f83278f90afd` | 1.782 | 40,180 |
| 6 | Extended inspect | Cold | B | `ce8a220b1f544d30a301bc8dcb0050cb` | 1.689 | 40,936 |
| 7 | Index integrity | Warm | B | `575eb9ad7b8d4f8d8a7b2e8380364c26` | 1.633 | 45,800 |
| 8 | Index integrity | Warm | A | `1de60c8823ac4ff69fd4aebce6ff4ef0` | 1.447 | 38,564 |
| 9 | Index integrity | Cold | B | `bd2b5f627d7544b49778daff7f75b0c2` | 1.621 | 84,000 |
| 10 | Index integrity | Cold | A | `5be05d51f6bb457185c40924cd2046c0` | 1.661 | 40,068 |

Cold index integrity saved 2.1% and 2.5%, and cold extended inspect saved
5.2%. The cold sidecars measured a peak of eight device requests in flight
with B against two with A. The first cold `CHECK_INDEX` pair's summed worker
job and job-lock wait fell from 28.68 to 27.38 thread-seconds. Sampled peak
anonymous memory roughly doubled in both cold index pairs, well beyond the
1 MiB added pool capacity.

Warm index integrity took 19.7% and 12.9% longer. Roughly 378 MiB of device
writes overlapped B in the first pair. The reverse pair sampled zero device
writes in either arm and still moved `CHECK_INDEX` from 1.444 to 1.631 s.
Its summed job and job-lock waits rose from 22.79 to 27.83 thread-seconds.
The two warm baselines were faster than both cold baselines even with
O_DIRECT. These measurements leave the cause of the warm difference open.

Decline concurrent reads with this pool and restore the single-refill
reader. The cold gains came with a larger warm regression. The trial still
copied the full input from aligned storage into frame buffers, leaving that
cost open for a design that leases payloads.

`brokkr check` passed all seven tier-1 sweeps. The added tests exercised
refill ordering after short transfers and interruptions, joining with
outstanding reads, and framing and refusal parity across extent boundaries.
Indexed Denmark direct and buffered JSON reports matched byte for byte for
`check --index` (7,396 clean data blobs) and `inspect --extended`. The
Denmark direct repack and cat verifiers passed in
`1795994518-143-92176f349d7b0eca` and `1795994542-78-b7d220b694905886`.
Both used the Brokkr build artifact through the verifier's `--pbfhogg`
option after the default peer launcher copy lost its plan.

## Borrowing uncompressed inspect payloads (bygg, 2026-11-29, `08dd2a13`)

```sh
work=data/bench-tmp/raw-payload-copy
base=data/denmark-20260220-seq4704-with-indexdata.osm.pbf
mkdir -p "$work"
brokkr run pbfhogg -- repack "$base" --compression none -o "$work/denmark-uncompressed.osm.pbf"
brokkr run pbfhogg -- check --index "$work/denmark-uncompressed.osm.pbf"
brokkr run --with pbfhogg pbfhogg-datasets -- promote denmark \
  "$work/denmark-uncompressed.osm.pbf" --producer repack --as-snapshot uncompressed
brokkr bench --dry-run file-info --dataset denmark --snapshot uncompressed --variant indexed --mode extended
```

The 1,259,029,761-byte file has 7,396 data blobs. Each carries indexdata
and a raw `Blob` payload. Those payloads sum to 1,252,363,090 bytes, so
the existing pipelined route copies exactly that many bytes into pooled
decode buffers during the extended scan. The borrowing trial projects
directly from the input blob's existing read allocation after the usual
payload limit and `raw_size` checks. It shares the block validator and
kind-claim policy with the pooled route. A borrowed projection ends on
its worker, before the blob's read allocation can be reclaimed.

Both arms construct string and group offset tables in worker scratch.
The 5,373,127 string entries and 7,396 group entries represent 43,044,184
bytes of such pairs over the scan. That is cumulative work, with each
worker reusing its tables across blobs. Extended inspect builds no
`PrimitiveBlock` and appends no inline tables in either arm.

Warm the promoted file with `cat FILE > /dev/null` before each cell.
Run two interleaved pairs with one iteration per cell. A uses HEAD and
B uses the borrowing candidate in the working tree.

```sh
brokkr bench --iterations 1 --commit HEAD file-info --dataset denmark \
  --snapshot uncompressed --variant indexed --mode extended
```

| Arm | Child wall (ms) | Sampled peak anon (MiB) | Busy cores | Run |
|---|---:|---:|---:|---|
| Pooled copy | 171.788 | 33.3 | 12.8 | `ad4afc891c924f4186c0c653f32e0bac` |
| Borrow | 152.050 | 10.8 | 12.9 | `9d07217f3da14e208469759cf7df0648` |
| Pooled copy | 130.188 | 50.2 | 17.6 | `425efaaeb4ba46988089c4efb3fb8681` |
| Borrow | 123.432 | 20.4 | 18.0 | `54c7a6ee68b34e1eb30f77fa0b81575d` |

The first pair saved 11.5% wall and the repeat saved 5.2%. The first
baseline sampled five major faults and 160 KiB of disk reads. The
second pair had zero of both, and averaged more busy cores in both arms.
The 100 ms sampler caught one in-command RSS sample per cell, so the
table gives sampled peaks. The warm repeat's combined worker offset
scratch capacity peaked at 3,933,120 bytes in both arms.

The two attribution runs used `brokkr bench --iterations 1 --hotpath
file-info --dataset denmark --snapshot uncompressed --variant indexed
--mode extended`, with a warm file and temporary probes on
`decompress_parsed_blob_body` and `scan_block_fields`. Each active scope
below made 7,396 calls. The table scan includes top-level framing and
construction of the scratch entries. Times in those columns are summed
over workers and overlap on the wall clock.

| Arm | Child wall (ms) | Raw copy branch (worker-ms) | Offset scan (worker-ms) | Full validator (worker-s) | Run |
|---|---:|---:|---:|---:|---|
| Pooled copy | 153.779 | 50.49 | 9.59 | 1.60 | `8738aa838efa46acb566bc0978b666a0` |
| Borrow | 143.664 | 0 calls | 11.73 | 1.63 | `49bd4541d0664290a3d4a5ce6a501a33` |

Keep the borrowed reader for inspect. The worker projects while the
read buffer is live and releases its scratch under the same policy.
Compressed inputs continue through the decode pool. The probes were
removed. The owned and pread decoders still need a measured raw copy
bound on a caller that uses those paths.

`brokkr check` passed all seven tier-1 sweeps, including the inspect
regression test for a mismatched raw `raw_size`. `brokkr run pbfhogg --
inspect FILE --extended --json` produced byte-identical reports against
`--commit HEAD` on the compressed base and the uncompressed fixture.
`--direct-io` on the uncompressed fixture also matched the buffered report.
The Denmark repack verifier passed in run
`1795934876-781-be607e8c815906b0`.

```sh
brokkr run --with pbfhogg --with-features linux-direct-io,linux-io-uring \
  pbfhogg-verify -- repack --dataset denmark --snapshot uncompressed --variant indexed
```

## Shared decode pool lock cost (bygg, 2026-11-29, `f65e4444`)

```sh
brokkr bench --iterations 1 --hotpath file-info --dataset germany --variant indexed --mode extended
brokkr results 50595e41 --top 22
brokkr sidecar 50595e41 --counters --grep decompress_pool --human
brokkr sidecar 50595e41 --stalls --human
brokkr sidecar 50595e41 --human
```

Extended inspect `50595e41` ran on the working tree at `f65e4444` with
temporary timers. It took 1.404 s at 26.1 busy cores with zero sampled
device reads. Its projection returns the decode buffer on the worker
before sending the summary. The run checked out and returned one buffer
for each of 62,461 blobs. No buffers were rejected by pool limits.

| Scope | Summed elapsed time | Contended acquisitions | Time acquiring after a busy first attempt |
|---|---:|---:|---:|
| Pool checkout | 9.71 worker-ms | 6,893 | 4.405 worker-ms |
| Pool return | 7.51 worker-ms | 1,109 | 0.472 worker-ms |
| `decompress_pooled`, inclusive | 14.50 worker-s | | |
| Codec dispatch, decompression and size checks | 14.48 worker-s | | |
| Block validation and inspect projection, inclusive | 20.08 worker-s | | |

The wait timers ran only after `try_lock` found the mutex busy, and
recorded the elapsed acquisition after that attempt. The total contended
acquisition time was 4.88 worker-ms, or 0.35% of wall even if serialized.
The entire checkout and return methods together summed to 17.22 worker-ms,
or 1.23% of wall under the same assumption. These scopes are nested in
the decode and projection figures above. The codec scope includes sizing
work, so its timing is the cost of decompressing and checking the blob.

Keep the shared pool for compressed projections. The measured acquisition
and reuse work is too small to justify replacing it. Owned blocks
still need the `Bytes` owner to return buffers and keep the invocation
permit alive past worker exit. The older `a6ebbfe5` revert measured a pool
shared by rewrite workers and a writer. The temporary probes were removed.

## Frame-pool reads and ordered folds (bygg, 2026-11-29, `ded4bf80`)

```sh
brokkr bench --iterations 1 --hotpath index-integrity --dataset germany --variant indexed
brokkr bench --iterations 1 --hotpath copy-pbf --dataset germany --variant raw
```

The frame pool issues a bounded window before starting its workers,
then reads one more frame after each ordered fold. It already overlaps
reads with worker decompression and scans. The index command folds
verdicts. Raw cat folds by submitting owned frames to its writer and
updating the report.

| Run | Wall | Frame walk | Ordered result wait | Fold | Writer flush | Avg busy cores in phase |
|---|---:|---:|---:|---:|---:|---:|
| `1b5302c9`, index, clean hotpath | 913.5 ms | 564 ms | 292 ms | | | 26.7 |
| `8f40c149`, index with probes | 936.1 ms | 577 ms | 293 ms | 1.4 ms | | 26.0 |
| `e43591e0`, raw cat with probes, cold | 2.319 s | 1,620 ms | 29.5 ms | 40.9 ms | 551 ms | 11.6 |
| `4c55b156`, raw cat with probes, warm | 1.724 s | 540 ms | 477 ms | 30.2 ms | 588 ms | 17.2 |

Raw cat wrote 4,878,750,591 bytes in each cell. The cold cell sampled
about 4.4 GB of device reads during `CAT_SCAN`. The repeated cell sampled
zero, with the same writer and output. The cat core averages include
final flush. Initial frame-pool fill took 0.56 ms on index integrity
and 1.56 ms cold or 0.42 ms warm on raw cat.

The probes paired each refill's next source call with the preceding
head wait and fold. The sum of the shorter time in each pair is the
overlap available to one-frame lookahead in those observed timings,
assuming free synchronization and unchanged operation times.

| Run | Can overlap with head wait | Can overlap with head wait and fold | Extra overlap from fold |
|---|---:|---:|---:|
| `8f40c149` | 72.0 ms | 73.3 ms | 1.2 ms |
| `e43591e0` | 4.2 ms | 44.1 ms | 39.9 ms |
| `4c55b156` | 79.7 ms | 102.9 ms | 23.3 ms |

Keep reads and folds on the caller for this scope. Folding alone is
under 2% of wall in every probe. Most of the warm one-frame overlap
comes from waits on the ordered head, which the fold itself cannot
shorten. The estimate prices possible overlap before the cost of
another handoff, with no measurement of a dedicated reader. Carry that
opportunity forward with bounded read-ahead and admission, including
ordered failure and cancellation on streams. All probes were removed.

### One-frame read-ahead trial (bygg, 2026-11-29, against `c9deb348`)

On buffered regular files, the caller tried to read one extra frame
when the ordered head's result channel was empty. The existing worker
and result window stayed in force. The frame or read failure remained
unissued until its slot opened, so an earlier worker or fold error still
won. The caller did the read on its existing thread. FIFO and direct
input used the original read path. The regression test
made the head worker wait for a read failure and checked the successful
fold, worker-error and fold-error outcomes. `brokkr check` passed.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- cat --dataset denmark --variant raw
brokkr run --with pbfhogg pbfhogg-verify -- cat --dataset denmark --variant indexed
brokkr run --with pbfhogg pbfhogg-verify -- check-ids --dataset denmark --variant indexed
brokkr bench --iterations 1 --commit HEAD index-integrity --dataset germany --variant indexed
brokkr bench --iterations 1 index-integrity --dataset germany --variant indexed
brokkr bench --iterations 1 --commit HEAD copy-pbf --dataset germany --variant raw
brokkr bench --iterations 1 copy-pbf --dataset germany --variant raw
```

The raw cat verifier refused its type-filtered command because the
input lacked indexdata. Indexed cat and check-ids passed. The latter
used plain cat when building indexed fixtures.

Warm cells were preceded by a sequential read of the exact input
file. For each cold cell the input file was advised out of cache with
`POSIX_FADV_DONTNEED`. Sidecars reported at most 112 KiB of device
reads during warm measured phases, about 4.55 GB for cold index, and
4.71 GB for cold raw cat. A is HEAD and B is the trial.

| Germany workload | Cache and pair | A wall | B wall | A/B ordered result wait | A/B writer flush |
|---|---|---:|---:|---:|---:|
| Index integrity | Warm 1 | `579d216a` 897.9 ms | `4f14b631` 903.3 ms | 310/310 ms | |
| Index integrity | Warm 2 | `ca448d24` 909.5 ms | `76426d56` 889.6 ms | 318/296 ms | |
| Index integrity | Cold | `5270fc70` 1,362.2 ms | `2c5154a4` 1,357.9 ms | 7/8 ms | |
| Raw cat | Warm 1 | `1811f4ad` 1,673.2 ms | `b974f9a8` 1,696.8 ms | 477/474 ms | 552/588 ms |
| Raw cat | Warm 2 | `1520d10a` 1,638.2 ms | `1a0662b1` 1,686.9 ms | 466/457 ms | 535/584 ms |
| Raw cat | Cold | `011c85c9` 2,291.9 ms | `79f53f7d` 2,287.2 ms | 27/17 ms | 499/539 ms |

Warm index wall moved 0.6% slower and 2.2% faster. Average busy cores
were 26.4/26.3 and 26.0/27.2 in the two A/B pairs. Warm raw cat
was 1.4% and 2.97% slower, with the extra flush time accounting for
the wall differences. Before flush the two warm cat pairs saved
about 12 ms and 0 ms. All raw cat cells wrote 4,878,750,591 bytes.
Cold walls differed by less than 0.4%. The estimated overlap from
the earlier probes failed to turn into a repeatable wall gain above
3%. Restore the original pool and keep the measurement as the ruling
for one-frame read-ahead on the caller.

`reference/pipeline.md` names the streaming adopters. Completed schedules
still serve routes that size from global facts or plan across kinds before
work, and routes whose workers read only blobs at the file's tail. Streaming keeps late framing refusals ahead of
worker errors where the completed walk had that precedence. Probe windows
and positional body reads still use separate storage.

### Streaming a dense projection schedule (bygg, 2026-11-29, against `5592cd50`)

The shared ordered pool can start consuming a dense header schedule during
discovery. Indexed Germany `time-snapshot` saved 18.0% and 17.3% wall in two
cold pairs. The warm snapshot span changed by 51 ms on 4.535 s. The cold
streaming scan span included about 3.4 GB accepted by the output writer and
averaged about 29 busy cores. [Matched cells](time-filter.md#streaming-snapshot-schedule-bygg-2026-11-29-against-5592cd50),
[pipeline contract](../pipeline.md#ordered-pread-pool).

### Cold header walks by dense consumer (bygg, 2026-11-29, `99b31fdb`)

For each Germany input, a read-only file descriptor received
`POSIX_FADV_DONTNEED` immediately before launching the bench. The times
measure `SCHEDULE_SCAN_LOOP` from its START and END markers. The cat
cell ran to completion. The other diagnostics asked Brokkr to stop at
the walk's end marker.

| Consumer | Input | Cold walk | Run |
|---|---|---:|---|
| All-kind `cat --clean version` | Indexed | 1.266 s | `5ee728ae` |
| Forced `inspect --nodes` | Raw | 1.262 s | `dc01747f` |
| `getid --id-osm-file` ID-list read | Indexed | 1.259 s | `fb9a3783` |
| Unfiltered `inspect tags` | Indexed | 1.257 s | `4468448f` |
| Forced `repack` | Raw | 1.244 s | `8c95886e` |

The measured walks are within 22 ms. Cat was the first trial because it
had the longest measured walk and already consumed results in file
order. Unindexed repack also uses an ordered pool. The inspect and
ID-list readers use unordered pools with their own reduction and failure
behavior. Indexed per-kind passes, schedules that select only some blobs,
and consumers that size result storage or ID sets from the full schedule
have different dependencies. [Repack](repack-degrade.md#cold-discovery-for-unindexed-repack-bygg-2026-11-29-99b31fdb),
[Inspect](inspect.md#cold-discovery-for-dense-tag-and-node-scans-bygg-2026-11-29-99b31fdb),
[Getid](getid.md#cold-discovery-for-a-pbf-id-list-bygg-2026-11-29-99b31fdb).

All-kind `cat --clean` now uses the shared producer with partial-index
acceptance. The two cold pairs saved 9.4% and 10.1% wall. Both savings
were already present before the final flush. The warm pair also kept up
with the resident input. [Matched cells](cat.md#streaming-all-kind-cleanup-bygg-2026-11-29-against-99b31fdb).

Forced raw `inspect --nodes` now feeds its unordered accumulate pool
from the same producer. On bygg against `4f23e216`, the two cold Germany
pairs saved 33.8% and 33.2%, and the warm pair saved 5.3%. The first
cold baseline spent 1.254 s in discovery and 1.076 s draining the pool
afterward. The streaming pass had 35 ms of work after discovery.
[Matched cells](inspect.md#streaming-forced-node-statistics-bygg-2026-11-29-against-4f23e216).

The PBF ID-list reader now streams into the unordered per-blob pool.
On bygg against `60a723ad`, using indexed Germany for the ID list and
warm indexed Denmark as the selection target, cold wall fell 14.7% and
13.8%. The savings before the target scan were 750 and 708 ms. The warm
control was within 1.1% wall.
[Matched cells](getid.md#streaming-a-pbf-id-list-bygg-2026-11-29-against-60a723ad).

Unfiltered `inspect tags` also feeds the unordered accumulate pool
from the shared producer. Indexed Germany on bygg against `60b8230c`
saved 34.3% and 33.8% wall in the cold pairs. The warm pair differed by
1.6%. In the first cold pair the work after discovery fell from 1.038 s
to 40 ms. [Matched cells](inspect.md#streaming-unfiltered-tag-counts-bygg-2026-11-29-against-60b8230c).

Forced raw `repack` feeds its ordered planner from the header walk. On
bygg against `e241a1dd`, raw Germany wall fell 10.8% and 10.3% in the cold
pairs. Both pairs saved about 0.9 s before ways and relations replayed
from their spools. The warm pair was within 3% wall.
[Matched cells](repack-degrade.md#streaming-forced-raw-repack-bygg-2026-11-29-against-e241a1dd).

### Per-task result channels (bygg, 2026-11-29, against `a937217a`)

```sh
brokkr bench --iterations 1 --alloc copy-pbf --dataset germany --variant raw
```

The input was read sequentially before the cell to warm the cache.
The probe run `81ea921f` had zero device reads in `CAT_SCAN` and wrote
4,878,750,591 bytes in 1.712 s. The same source code at `c9deb348`
had warm uninstrumented walls of 1.673 s and 1.638 s (`1811f4ad`,
`1520d10a`). The caller handles the first unindexed frame before
starting the pool. The remaining 62,460 frames each used one
depth-one result channel.

| Operation | Allocated | Time |
|---|---:|---:|
| Construct result channels | 680 bytes each, 40.5 MiB cumulative | 3.24 ms on the caller |
| Drop result receivers | | 5.21 ms on the caller |
| Drop result senders | | 5.85 ms summed across workers |
| Read raw frames | 4.4 GiB cumulative | 553 ms on the caller |

The queue held up to 32 pending receivers, whose channels account for
about 21 KiB at that bound. A worker can still be dropping its sender as
the caller finishes a result. Channel lifetime through the ordered fold
averaged 0.567 ms and peaked at 10.76 ms. Frame residence from the start
of the read through completion of its worker averaged 0.480 ms.
Raw cat's worker drops the input frame after
building the reframed output, which travels on the result channel.

Creation and both endpoint drops together took 14.3 ms, or 0.84% of
wall, even counting parallel drops in full. The same run spent 473 ms
waiting at the ordered head, with zero result send wait, and spent
575 ms in writer flush. Keep the per-task channels for this path.
The measured allocation and release time leaves little for reuse
to recover. All temporary probes were removed.

## Direct frame allocation and header copy (bygg, 2026-11-29, `884f0680`)

```sh
brokkr bench --iterations 1 --alloc index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 --hotpath index-integrity --dataset germany --variant indexed --direct-io yes
brokkr bench --iterations 1 --hotpath file-info --dataset germany --variant indexed --mode extended --direct-io yes
```

The indexed file is 4,748,739,680 bytes and has 62,461 data frames.
The allocation profile (`cdb90d6a`, 1.662 s) attributed about 4.4 GiB
to `Frames::next_raw`, 2.3 GiB to index and tag scanning, and 162.3 MiB
to decompression. These are cumulative bytes allocated. The clean cell
(`1b78ec05`, 1.661 s) peaked at 39.4 MiB anonymous memory during the
check. It averaged 12.6 busy cores (12.4 user and 0.2 kernel) and peaked
at 32 threads. Ordered result wait was 4.9 ms. The job receive and job
lock waits totaled 29.2 thread-seconds, corresponding to about 17.6
threads waiting for issued work on average.

The hotpath cells used temporary probes for each allocation, copy and
read. The release probe is specific to the index workers.

| Measured operation | Index integrity `1ddbb6ee` | Extended inspect `1b8e575f` |
|---|---:|---:|
| Wall | 1.667 s | 1.759 s |
| Synchronous direct reads (18,116 calls) | 1.28 s | 1.37 s |
| Copies out of aligned scratch | 291 ms | 296 ms |
| Compressed frame allocations (62,462 calls) | 14.8 ms | 16.9 ms |
| Prefix and header copies into final raw frame | 2.2 ms | |
| Frame buffer releases (summed across index workers) | 19.6 ms | |

Index integrity reads whole raw frames and inflates into worker-local
scratch. Its compressed-buffer allocations and final header copies
together cost about 1% of wall on the reader. Adding the parallel frees
gives 2.2% of wall even if the frees get counted in full. Extended
inspect exercises `BlobReader::read_frame`, which allocates just the
body, with a similar allocation cost. The aligned-scratch copies include
touching the destination pages. The clean index cell counted 65,818
minor faults across the process, so it gives no separate estimate of
first-touch savings from keeping those pages resident.

Keep the local frame buffers. The direct reader's synchronous I/O
occupied about 77% of wall and the scratch copies another 17%. Those
costs motivate leased, concurrently read extents on the regular-file
route. A local free list would still copy the payload. All temporary
probes were removed.

### Read-side copies, zero fills and fast-path clocks removed (bygg, 2026-11-26, uncommitted against `908626e7`)

Four CPU-only changes measured together: slice-framed decodes (check
`--index`, cat reindex and repair, getid, degrade, blob merge) parse the
borrowed envelope instead of copying the blob into `Bytes`; a direct
header walker's payload reads are lent from the read buffer's own aligned
scratch instead of copied out; `ReadBuf` zero fills each byte of an
allocation once instead of re-zeroing on every longer read; and the read
pipeline's `*_wait_ns` counters time only operations that found the
channel or admission gate unready. Germany, `--iterations 1`, interleaved,
HEAD via `--commit HEAD` (each first HEAD cell, a cold one, dropped):

| Bench | HEAD | Variant |
|---|---|---|
| `file-info --mode extended` | 1,468.6 ms (`4d5ba9c2`), 1,394.3 ms (`85668ee1`) | 1,481.2 ms (`c15ff5d5`), 1,400.6 ms (`b24c4aa2`), 1,404.6 ms (`1eaecde1`) |
| `index-integrity` | 970 ms (`4b7751ed`) | 954 ms (`946dd31d`), 968 ms (`131caae0`) |
| `id-select --direct-io yes --invert yes` | 1.2 s (`a67db52f`) | 1.2 s (`c0337acf`, `19a76724`) |

No wall difference: every pair is inside noise, as expected of walks
bound on decode or on disk. Kept as removed work, not a measured win. The
counter change is visible: `pipeline_decoded_send_wait_ns` went from
67.5 ms (`85668ee1`) to 0 (`1eaecde1`), its whole old value having been
fast-path clock overhead summed over the decode workers; the raw-send,
admission and receive waits, genuine blocks, barely moved. Pipeline wait
totals from before this change are not comparable with later ones.

### Zstd blobs decoded one-shot on a reused context (bygg, 2026-11-26, uncommitted against `7140a8ed`)

Zstd decode moved from a per-blob `zstd::stream::read::Decoder` read
through `take(..).read_to_end(..)` to one-shot `ZSTD_decompressDCtx` on a
thread-local context, decoding into a destination bounded at one byte past
the cap. No registered dataset is zstd, so the input was denmark repacked
with `--compression zstd:3` and promoted as snapshot `zstd3`. Library
scenario `decode-sequential`, `--iterations 1`, interleaved, HEAD via
`--commit HEAD`:

| Pair | HEAD | Variant |
|---|---|---|
| 1 | 2,004.7 ms (`d7dce129`) | 1,977.9 ms (`ad985c2a`) |
| 2 | 1,985.9 ms (`55a9d2f0`) | 1,942.9 ms (`e9671be9`) |

Sign-consistent, 1.3 % and 2.2 %: below the noise floor, so no wall claim.
Decompression is a small share of this single-threaded decode next to block
parsing. Kept for removing the per-blob context and streaming copy, not for
a measured win.

### Blob envelope fields matched by wire type (plantasjen, 2026-11-20, uncommitted against `70cc559a`)

One borrowed Blob envelope parser, matching field number and wire type
together, now serves the owned, direct and comparison routes. Planet
`file-info --mode nodes`, `--iterations 1`, interleaved, HEAD via
`--commit 70cc559a`:

| Pair | HEAD | Variant |
|---|---|---|
| 1 | 31.2 s (`7e4cefad`, first cell after the gate) | 24.4 s (`7c33116b`) |
| 2 | 24.6 s (`d7dccae3`) | 24.2 s (`2e203b49`) |

The first HEAD cell sits in the slow mode of the bimodal walls recorded
below; in the matched fast mode the arms agree within noise. No cost.
Kept.

### Repeated StringTable refused in the block scan (plantasjen, 2026-11-20, uncommitted against `e89eb1b8`)

`scan_block_fields` tracks the string table occurrence through the
shared one-data-bearing-occurrence rule instead of keeping the last one;
one branch per block. Planet `file-info --mode nodes`, `--iterations 1`,
interleaved, HEAD via `--commit e89eb1b8`:

| Pair | HEAD | Variant |
|---|---|---|
| 1 | 32.0 s (`ecc43bb2`) | 30.8 s (`5a0c4445`) |
| 2 | 31.7 s (`762dd8a7`) | 30.6 s (`6f02f367`) |

All four in the slow mode; the variant is not slower. No cost. Kept.

### Tag string indices resolved at block validation (plantasjen, 2026-11-19, uncommitted against `8ca7880c`)

Block validation now checks every tag key and value string index against
the string table in the same scan that checks their width. Planet
`file-info --mode nodes`, `--iterations 1`, interleaved, HEAD via
`--commit 8ca7880c` against the uncommitted tree:

| Pair | HEAD | Variant |
|---|---|---|
| 1 | 31.6 s (`30ac0a7e`, cold first cell) | 25.0 s (`965f7512`) |
| 2 | 24.8 s (`920eb33d`) | 24.7 s (`2b866378`) |
| 3 | 31.1 s (`2a0765c9`) | 32.1 s (`2860083e`) |
| 4 | 31.4 s (`5210c14b`) | 31.1 s (`b652483e`) |

Walls are bimodal (about 25 s and 31 s) with another project's builds
sharing the host between cells; within each mode the arms agree to
about 1 %. No cost. Kept.

### DenseInfo columns read per group (bygg, 2026-11-10, `9e098409` against `9a7e719b`)

Column presence is decided once per group and the dense iterator keeps
one no-value test per column, with a cold helper for a missing column;
BlockBuilder groups dense runs by column set. After a trim,
`--iterations 1`, both arms `--commit`, A B B A, planet:

| Cell | A, `9a7e719b` | B, `9e098409` |
|---|---|---|
| decode-workload `--modes pipelined` (measured call) | 189, 188 s (`76be6a97`, `e8393e6e`) | 184, 184 s (`22e0956a`, `cac5129b`) |
| copy-pbf `--clean yes` | 145, 140 s (`f72848bb`, `b3db61ca`) | 143, 142 s (`81ba07ad`, `75cdc0ee`) |

The decode loop is about 2 % faster on both pairs and cat clean is
neutral: no cost on complete-column input. Kept.

### Decode buffers sized from the blob and recycled (bygg, 2026-10-30)

The pread decode workers asked the per-worker `DecompressPool` for
`4 x compressed size` (about 7.2 MB for a 1.8 MB planet blob), Vec
doubling on the inline offset tables grew other buffers past the pool's
4 MiB retention cap, and so every planet buffer was dropped on return
(drops = scheduled blobs in every cell): one multi-MB allocate-and-free
per blob per worker. mallinfo2 sampled mid-run in getparents at
`c97b9985` showed 175-250 MB in use against 280-420 MB free inside the
arenas, all resident (THP `always` on bygg). Now the decode helpers size
the buffer from the declared `raw_size` with exact growth (tables
included), callers pass no guess, and the pool retains buffers up to
16 MiB under a 256 MiB idle budget per pool: zero pool drops at planet.
The apply-changes workers recycle theirs through a per-worker pool too.

Once decode buffers stop being freed, nothing raises glibc's sliding mmap
threshold early, and time-filter's in-worker build and frame buffers went
through mmap/munmap per blob: main phase 139.9 s to 169.1 s, kernel time
1.8 to 5.7 cores. The CLI's allocator hook then pinned
`M_MMAP_THRESHOLD` at 32 MiB beside its two-arena cap, which recovered
it. Commands without the hook (getparents, extract, tags-filter,
apply-changes) showed no work-phase regression. The churn was costly only
under the arena cap: with glibc's default arenas time-filter runs the same
wall with or without the pin, and the CLI now sets neither (see "The CLI
no longer caps malloc arenas").

Planet (`planet-20260223-with-indexdata`), `--bench 1`, peak anon RSS.
Variant cells are unstored `--force` cells on `c97b9985` plus the change.
Wall compares the work phases (sidecar phase split): the variant cells ran
with the schedule header walk out of page cache (about 6 s per walk,
code unchanged), which the stored baselines had cached.

| command | baseline | peak before | peak after | work phases |
|---|---|---:|---:|---|
| `getparents` | `dd453b3f` | 705 MB | 288 MB | decode 13.41 s to 13.29 s |
| `check --ids` | `4edab6b2` | 646 MB | 566 MB | -1 % / -2 % |
| `time-filter` | `4f093a45` (`c97b9985`, same day) | 1,177 MB | 841 MB | 139.9 s to 139.0 s |
| `cat --clean version` | `a8a4384e` | 1,242 MB | 994 MB | nodes -4 %, ways -2 % |
| `apply-changes` (4913, `zstd:1`) | `f2b8beed` | 3,123 MB | 2,965 MB | streaming 120.0 s to 120.4 s |
| `extract --simple` (`-25,34,45,72`) | `6b3c88cc` | 3,522 MB | 3,094 MB | equal or faster per phase |
| `tags-filter w/highway=primary` | `b8491cfd` | 2,845 MB | 2,568 MB | equal per phase |
| `inspect --extended` | unstored 571 MB cell | 571 MB | 355 MB | 41.4 s to 42.2 s |

What is left in the larger peaks is not decode storage: apply-changes'
overlay (575 MB by `merge_diff_heap_bytes` as it was then, an
allocated-capacity estimate, not resident memory; its parts are counted
in "Apply-changes retained lookup storage") and
drain reorder (415 MB high water; since bounded by a
sequence window that does not bind on this input, see "Apply-changes
sequence window"); the
persistent ID sets of extract, tags-filter and check `--ids --full`. The
`pwrite` pool's queue is unquantified: no counter samples its occupancy,
and on the default splice route it queues rewritten output frames, which
average about 146 KB at `f2b8beed` (`627883d77`, bygg;
`writer_payload_raw_bytes` over `writer_payload_raw_items`), not the
1.8 MB input blobs.

### Worker-kept decode buffers follow the pool limit (bygg, 2026-11-03, against `d4c97d42`)

Every plain decode buffer a worker keeps across blobs outside a pool (the
raw scan behind `check --locations`, altw sparse and sorted
`extract --simple`; altw external stages 1, 2 and 4; altw passthrough's
way path; geocode pass 1.5; apply-changes' refresh-scan buffer) now takes
the decode pool's per-buffer limit once per blob through
`release_decode_outlier`, counted in
`pipeline_decompress_pool_oversize_drops`. The sequential take loops
(altw external stage 4's non-way blobs, and the unsorted extract sweeps
until they moved onto the worker pools) keep handing their buffer to the
block unpooled and now reuse their parse scratch.

On planet the limit never fires: zero oversize drops in both variant cells
below, as for the pooled paths. Variant cells are unstored `--force` cells
on `d4c97d42` plus the change, `--bench 1`.

| command | baseline | wall before | wall after | notes |
|---|---|---:|---:|---|
| `check --locations` (`altw-keep-untagged`) | `c17025ee` (`7feb4370`; same-commit cells 203.9-208.1 s) | 206.7 s | 201.8 s | every partition phase -1 % to -8 % |
| `add-locations-to-ways --index-type external` | `a12a2f7d` (`8ccb3a2e`; same-commit cells 317.0-353.5 s) | 317.0 s | 322.1 s | stage 4 127.1 s to 122.6 s, `s4_nonway_assemble_ms` 623,354 to 607,361; stage 1 32.4 s to 36.2 s |

The altw stage 1 delta is run history, not the change: the variant
followed a `check --locations` cell over a different 147 GB file, and the
untouched phases before and beside it moved with it (blob metadata scan
5.2 s to 7.9 s, relation scan 9.9 s to 11.6 s, disk read in the segment
after pass A starts 11,373 MB to 13,517 MB). Stage 1's code change is one capacity compare per blob.

### Worker read buffers follow a retention limit (bygg, 2026-11-04, against `22a5f24a`)

Every buffer that keeps a compressed blob payload or a whole frame across
blobs is now `crate::read::read_buf::ReadBuf`: exact growth (the old
`resize` doubled, so a buffer kept up to nearly twice its largest frame)
and a release past `READ_BUF_MAX_RETAINED_CAPACITY` once per blob, counted
in `pipeline_read_buf_releases`. The direct reads' aligned scratch follows
the same line. Two lines were measured on `check --locations` over
`planet-20260223-altw-keep-untagged` (way frames median 4.5 MB, max
9.6 MB), `--bench 1`, run order HEAD, HEAD, 4 MiB, 16 MiB, 4 MiB, HEAD
(HEAD cells stored, variant cells `--force`):

| arm | walls (s) | max phase anon (GB) | releases |
|---|---|---|---|
| `22a5f24a` (`d030ae1a`, `b91bc0b6`, `9cb69c5a`) | 197.4, 203.2, 204.2 | 17.65, 18.14, 17.96 | - |
| 4 MiB, the scratch limit (sidecars `eea69fb4`, `28ac76b5`) | 214.4, 222.9 | 17.98, 18.10 | 90,972 |
| 16 MiB, landed (sidecar `48fea30c`) | 204.4 | 17.99 | 0 |

The 4 MiB line freed and regrew a way-frame buffer on most way reads (452 GB
of released capacity over the six partitions); partitions 2 to 5 ran 2 to
4 % slower in both of its cells, partition 1 17 and 39 %, and the run peak
did not fall. The 16 MiB line runs phase for phase as HEAD and never fires
on planet. apply-changes keeps its own 4 MiB line on the base-read buffer
(see "apply-changes' worker scratch follows the release rule" below).

`add-locations-to-ways --index-type external` on the indexed planet
(largest frame 3.7 MB, zero releases), variant then HEAD: 325.5 s
(`7a756d41`) against 356.4 s (`c0b11c81`). Stage 2 159.2 against 158.9 s,
stage 4 123.8 against 121.7 s; the wall gap is the HEAD cell's stage 1 pass
A at 67.9 s against 33.9 s here and 32 to 36 s in earlier records, run
history rather than the change.

### Parallel-array iterator ends are checked in release (bygg, 2026-11-03, against `ebe69342`)

The change: the end arm of every lockstep iterator over an element's
parallel arrays (`TagIter`, `RawTagIter`, `WayNodeLocationsIter`,
`RelMemberIter`, `MemberIdIter`, `DenseNodeIter`) checks in release that
all its arrays ended together, through one inlined branch onto a cold,
never-inlined panic with a static message; it was a `debug_assert!`. The
same tree also carries the other invariant-check dispositions of that day
(all per block, blob, chunk or run).

Planet (`planet-20260223-with-indexdata`), the default `w/highway=primary`
expression, `--bench 1`. Its way passes skip no blob on tagdata
(`tagsfilter_single_pass_tagidx_skipped_blobs=0`), so every way's tags are
walked through `TagIter`, twice. The A arm is the stored main-tree cell of
the previous entry, whose `crates/lib/src/read/elements.rs` and `dense.rs` are
identical to the variant's base `9c4d6c81`; the variant is `9c4d6c81`
plus the change, built in the main tree. No trim of its own.

| arm | wall (s) |
|---|---|
| `ebe69342` (`53d5f705`) | 77.7 |
| variant (`--force`, sidecar `32433dfa`) | 74.1 |

No cost: the variant is faster, by an amount within the run-to-run spread
these cells show, so no gain is claimed either.

### Required IDs and coordinates checked at element parse (bygg, 2026-12-26, against `0695d8b3`)

The parsers of plain nodes and relations refuse a message without its ID or, for
a node, without a coordinate, where they started from 0. They now track whether
each of the fields was there and look at the end of the message. Ways did so
already for their ID. The variant is the commit that added this section.

Files as others write them pack their nodes, so there only relations pay. The
worst case is a file without packed nodes. Such a Denmark was made with
`cat --clean version --compression none` from `denmark-20260220-seq4704`
(59.2 M elements), which leaves the parse a large part of the wall. `--rounds`
with both arms from `--commit`, walls in ms, medians:

| cell | rounds | `0695d8b3` | variant | variant slower in | invocation |
|---|---|---|---|---|---|
| `index-integrity`, plain nodes | 10 | 217.3 | 216.7 | 5 | `e08b4b0c` |
| `locate-export`, plain nodes, direct, `highway=motorway` | 10 | 202.6 | 203.3 | 8 | `7e972a78` |
| `file-info` tags of relations, Germany | 10 | 82.3 | 81.0 | 3 | `1a14c04a` |
| `index-integrity`, Germany | 6 | 948.1 | 925.3 | 1 | `1d9a7d7e` |

No cost on the files as they come, and no gain claimed there. On the file of
plain nodes the located export was slower in 8 of 10 rounds, the median pair
by 2.3 ms, so a cost of about 1 % is possible there. `embed-locations` on that
file resolved nothing: whole runs fell into two groups, about 0.9 s and 1.4 to
1.8 s, in both arms (`b7569b53`), and runs stopped after the node pass came out
in steps of 100 ms (`2416060c`).

### Element parse and re-encode refusals checked in release (bygg, 2026-11-08, `5a9d40e4` vs `85c1428c`)

The pair brackets exactly three changes (`5a9d40e4` itself touches only
altw external): `e28fdf69` (`take_message` refuses a second data-bearing
`Info` or `DenseInfo` at element parse; the `info()` accessors panic on a
broken invariant instead of defaulting), `9c85d37e` (the block iterators
and the per-node dense `keys_vals` walk go through `validated`, an inlined
branch onto a cold panic, instead of skipping or reading less) and
`85c1428c` (the re-encoding paths in `crates/lib/src/owned.rs` return a `Result` per
element for the user lookup and per member for the role, through
`relation_members_into`).

Planet (`planet-20260223-reindexed`), both arms `--commit` worktree builds
(the same build path, so brokkr#105's worktree offset cancels), `--bench 1`,
arms alternated A B B A, kernel 7.2.14. `brokkr read` runs the element parse
and iterator checks but never touches `info()` or a re-encode; `repack`
re-encodes every element with its metadata (10.45G nodes, 1.17G ways,
14.1M relations through `relation_members_into`, 98.4 GB written), so it
runs every `85c1428c` site. A way-only `tags-filter` was rejected as the
re-encode cell: it keeps no relation and never reaches the role loop.

| cell | `5a9d40e4` (s) | `85c1428c` (s) | delta |
|---|---|---|---|
| read sequential, round 1 | 512.3 (`a5bbad97`) | 508.4 (`a3bdd79a`) | -0.8 % |
| read sequential, round 2 | 512.9 (`a139aae7`) | 508.3 (`314f89ac`) | -0.9 % |
| read parallel, round 1 | 28.6 (`6ce94499`) | 28.7 (`65019195`) | +0.2 % |
| read parallel, round 2 | 30.2 (`16bf1999`) | 30.2 (`b8df6cad`) | 0.0 % |
| repack, round 1 | 260.5 (`1000e419`) | 261.8 (`65d789b4`) | +0.5 % |
| repack, round 2 | 263.5 (`2d9e0431`) | 264.6 (`00e308e4`) | +0.4 % |

No measurable cost on any cell: every delta is under 1 %, inside the noise
floor, and both rounds agree. This is a screen for a regression, not a
proof of a bound: the pair can say the checks cost nothing visible at
planet, not that their cost is under any figure. The verdict is for the
pair; the checked functions are unchanged since, but the code around them
is not, so it is not re-claimed for later trees without a cell there.

### The partial-index guard, not measured by `brokkr read` (bygg, 2026-11-08, at `71c0a4d3`)

`84f50b31` armed every command-input frame walk against a partially
indexed file: an armed walk parses the 42-byte indexdata, deserializes it
and observes it once per completed data frame, including on readers whose
caller asked not to keep it. The proposed screen, `brokkr read --dataset
planet` at `84f50b31^` against `84f50b31`, was not run because it cannot
see the guard: `bench-read` opens every mode through the public library
constructors (`ElementReader::open_with` and `BlobReader::open_with` at
HEAD, `from_path_with_eviction` at `84f50b31`), which never arm the walk,
so both arms run with no guard. `par_map_reduce` has no armed caller.

On the armed command paths the added work is fixed per frame: a stack
copy and a scalar `BlobIndex::deserialize`, with no allocation, element
walk, payload read or seek. These figures are a source estimate, not a
measurement. At 100 ns a frame, a planet walk of 50,816 frames costs about
5 ms and a europe walk of 522,168 frames about 52 ms. At 1 us a frame the
same walks cost about 51 ms and 522 ms. Either way the cost sits far below
the noise floor of a minutes-long planet run. Inputs packed more densely
than europe, and short header-only walks, have a different denominator,
so this is not a claim of insignificance everywhere.

### HeaderWalker / next_header_skip_blob regression check (commit `436998b`, re-measured 2026-04-26 at `16e3694`)

The `436998b` (2026-04-26) read-path truncation alignment added small
per-blob branches in `HeaderWalker::next_header` (payload-extent
check, probe-pread arm cleanup) and rewired
`BlobReader::skip_blob_body` from `seek_relative(n)` to
`seek_relative(n-1) + read_exact(1)`. First-order analysis predicted
no extra syscalls in steady state. Verified empirically against the
four heaviest users of the touched primitives:

| Command | Pre-`436998b` | Post-`436998b` (`16e3694`) | Δ |
|---|---:|---:|---:|
| getid (include) | 6.1 s (`24362e36`) | 6.8 s (`41413398`) | +0.7 s, +11 % (within `--bench 1` noise at sub-10 s walls) |
| check --refs | 72.5 s (`862547e4`) | **53.8 s** (`7d9f5dfd`) | **−18.7 s, −25.8 %** |
| add-locations-to-ways external | 603.7 s (`aa0dc719`, post-A1) | **546.0 s** (`7fd04130`) | **−57.7 s, −9.6 %** |
| build-geocode-index | 432.9 s (`b4b25c05`) | 424.8 s (`2b412af4`) | −8.1 s, −1.9 % (within noise) |

No regression from the truncation-alignment commit. check-refs and
ALTW external both moved materially faster than noise; the wins are
attributable to commits landed between the prior baselines and
`16e3694` (the ALTW row carries A1's effect against the older
pre-A1 row in the audit comment).

### Kind claims checked at decode (bygg, 2026-10-27, commit `7ecb8a43`)

Every block now records the element kinds it holds in its construction
validation pass, the classify pools compare them with a scheduled blob's
claimed kind under `KindClaims::Refuse` (adopted by `check --refs` and
`check --ids`), and the pipelined reader carries the setting unused.
Matched `--bench 1` cells against the parent `e8ae74f3`, alternating parent
then new, three pairs each, bygg, untrimmed:

| Cell | New `7ecb8a43` | Parent `e8ae74f3` | UUIDs (parent, new) per pair |
|---|---:|---:|---|
| check-refs planet | 41.9, 41.5, 41.5 s | 41.8, 41.2, 41.3 s | `9a095693` `efbdc9ab`, `584ca62b` `fcf76ae8`, `8bfaed50` `7cb61453` |
| check-ids planet | 38.1, 38.1, 38.2 s | 37.8, 37.9, 38.0 s | `3d84b122` `418b6270`, `13be238e` `81d53a8b`, `7e1ec65b` `519d0c43` |
| tags-filter -R planet (pipelined, `w/highway=primary`) | 30.5, 30.5, 30.4 s | 30.4, 30.4, 30.4 s | `70a58d33` `0e6b810d`, `d6694f01` `b7ae4e70`, `794d7302` `cb88fee3` |

Medians move by 0.5 % (check-refs), 0.5 % (check-ids) and 0.3 %
(tags-filter), inside the noise band. The checks' sign is consistent across
pairs; the phase splits (`584ca62b` vs `fcf76ae8`, `13be238e` vs `81d53a8b`)
put the difference in the way phase, about 0.2 s of 11 to 14 s at the same
cores, with the schedule walk and the node phase identical.

The adoption by every other per-kind phase (`431d3130`) and the raw
walkers returning the kinds they read (`43e20723`) were measured where they
add work per element, the raw-walker adopters; elsewhere the check is one
compare per decoded block. Interleaved `--bench 1` cells against
`6bb0ad09`, two pairs each, bygg, untrimmed:

| Cell | New `43e20723` | Parent `6bb0ad09` | UUIDs (new, parent, parent, new) |
|---|---:|---:|---|
| extract simple planet, Europe bbox | 119.1, 120.6 s | 118.6, 122.1 s | `7341cc2c`, `0f7da82d`, `0111601a`, `9a2799ee` |
| build-geocode-index planet | 316.7, 315.2 s | 321.1, 321.2 s | `02bd5b17`, `c6f71f3e`, `838241cf`, `471766ed` |

Both inside the noise band (extract medians 119.9 against 120.4 s, geocode
316.0 against 321.2 s).

### Packed varint count (bygg, 2026-10-31)

Block construction counts every packed varint array (the dense id, lat, lon
and metadata arrays, way refs and coordinates, relation members) to check
parallel-array lengths. `e61e0ad7` made the count refuse a tenth byte above
1 by carrying a position within the varint through a per-byte loop, which
replaced a plain terminal-byte count. `brokkr read --dataset planet
--bench 1`, its parent `2ba3e170` then `e61e0ad7`, one pair, untrimmed:

| Mode | `2ba3e170` | `e61e0ad7` | Delta | UUIDs |
|---|---:|---:|---:|---|
| sequential | 524.9 s | 622.7 s | +18.6 % | `37e81b55` `9d17af61` |
| parallel | 28.7 s | 31.5 s | +9.7 % | `c7fd866a` `9dd0794c` |
| pipelined | 197.4 s | 196.1 s | -0.7 % | `2bac0419` `bb0de759` |
| blobreader | 562.2 s | 646.0 s | +14.9 % | `be0344af` `05ca943b` |

`brokkr sidecar --compare 37e81b55 9d17af61` shows the same single core and
the same bytes read: pure decode CPU. `cat --clean --dataset europe` on the
same pair is flat (158.7 s `c6513257` against 156.3 s `a822749f`): its
encode and compression hide the count.

The count now works eight bytes at a time (a mask and a popcount per word,
only the continuation run length carried between words; arrays holding a
run of nine continuation bytes take the exact per-byte scan), with the same
refusal. HEAD `14909999` as a stored `--commit` cell against the change
uncommitted on top of it (`--force`, not stored), alternating, two pairs:

| Mode | `14909999` | change | Delta (pair 1, pair 2) |
|---|---:|---:|---:|
| sequential | 597.6, 597.2 s | 528.9, 526.4 s | -11.5 %, -11.9 % |
| parallel | 31.1, 30.7 s | 28.8, 28.9 s | -7.4 %, -6.1 % |
| pipelined | 193.2, 192.6 s | 190.0, 190.7 s | -1.7 %, -1.0 % |
| blobreader | 635.2, 637.8 s | 567.2, 567.0 s | -10.7 %, -11.1 % |

`14909999` UUIDs: `fe3c0729` `302e9434` `4ecbe852` `a6d47169` (pair 1),
`f6a3283c` `acb37618` `f7c4555d` `6c041b12` (pair 2). The signs agree across
pairs, and the change brings sequential and blobreader back to the level of
`2ba3e170`. Pipelined read is bound elsewhere and does not move.

The whole read-path range, `ce6f20d9^` (`c0f67d9e`) against `307982d7`
(the one frame decoder) and HEAD `82be10a4`, alternating cells later the
same day:

| Mode | `c0f67d9e` | `307982d7` | `82be10a4` |
|---|---:|---:|---:|
| sequential | 524.4, 522.5 s | 604.7, 602.7 s | 534.9, 535.2 s |
| parallel | 28.6, 29.1 s | 31.4, 31.4 s | 29.1, 29.5 s |
| pipelined | 196.0, 195.6 s | 195.3, 195.8 s | 191.8, 191.1 s |
| blobreader | 562.4, 560.8 s | 642.7, 641.9 s | 574.9, 577.6 s |

The range's +15 % is the count above and nothing else: HEAD sits within
about 2.5 % of the range's start on every mode (sequential and blobreader
+2.2 to +2.6 %, both cells; pipelined -2 %), inside the noise floor. UUIDs
per run in mode order: `fa1a43ed` `cf9ee896` `aa12912c` `6104a00d` and
`c2a44d9a` `50eb615e` `4d6151f6` `dc6ccb4e` (`c0f67d9e`); `725c022a`
`a9baa55a` `0adb24b2` `02d7558c` and `6e9f2082` `1f946c48` `b6f51bdd`
`ddbaec65` (`307982d7`); `d52a1091` `455504be` `e0f24d30` `c432d7cc` and
`0a3ca1d6` `cbb3177c` `4738d079` `c70c136d` (`82be10a4`).

## Coordinate scaling (bygg, 2026-10-28)

`71fd420b` below is the measurement build of the commit that landed these
changes: the same non-test code, with this record and one more unit test
added when the commit was amended, so the stored result's hash is not on
`main`.

### Columnar granularity-100 shortcut

The columnar dense-node decode (`DenseNodeColumns::decode_append`, used by
`extract --strategy smart` and multi-extract node classification) once had a
granularity-100 shortcut, `cumulative + offset / 100`, that skipped the
per-node multiply and divide. It was added on an estimate (about 8 cycles x
4B nodes, about 10 s at planet), never measured, and it wrapped at a
different point from the element accessors, so on a block whose true
nanodegree value overflows `i64` it classified a node at a different
coordinate from every other reader. Removing it was measured as matched,
interleaved `--bench 1` cells on planet, `64e478f8` (with) against
`71fd420b` (without; the same build also carries the exact node-scanner
scaling below, which these commands do not run):

| Command | With (s) | Without (s) | Median delta |
|---|---|---|---:|
| `extract --strategy smart --bbox=-25.0,34.0,45.0,72.0` | 139.3 `fcd813b1`, 140.3 `61ae1b01`, 141.2 `f73d8063` | 138.3 `2275347f`, 140.9 `c5c4c31f`, 140.9 `069114e2` | +0.4 % |
| `multi-extract --regions 5 --strategy smart --bbox=-10.0,35.0,32.0,72.0` | 481.5 `c207a1e9`, 487.5 `a0e311f1`, 486.7 `7a65cd87` | 482.9 `71901454`, 487.8 `167d427e`, 487.4 `9137d2c6` | +0.1 % |

Node classification is the phase the shortcut lived in, and it did not
move: `PASS1_NODE_CLASSIFY` 21.76 s against 21.62 s (`61ae1b01` against
`c5c4c31f`), about 19 s on both sides in multi-extract. The phase reads
about 56 GB and runs about 25 cores; it is bound by decompression and I/O,
not by the scaling arithmetic. The shortcut was deleted.

### Exact node-scanner scaling

The node scanner (`scan/node.rs`, used by add-locations-to-ways and the
apply-changes `--locations-on-ways` extractors) scales with checked `i64`
arithmetic and falls back to exact `i128` only when an intermediate
overflows, so the hot path keeps its `i64` multiply and divide. Matched,
interleaved `--bench 1` cells on planet, `64e478f8` against `71fd420b`:

| Command | Before (s) | After (s) | Median delta |
|---|---|---|---:|
| `add-locations-to-ways --index-type external` | 735.6 `a8fe2f08`, 707.8 `bec9aaf8`, 675.1 `ba12609f` | 669.5 `20585f4b`, 691.2 `73adb2d8`, 698.5 `9874e28c` | -2.3 % |
| `apply-changes --locations-on-ways`, `altw-keep-untagged` base, OSC 4913 | 335.6 `c5ff6ab4`, 307.3 `f95e13b2`, 307.5 `558d3e1e` | 311.5 `029a1e71`, 305.5 `b40e1b3c`, 310.8 `49d568d7` | +1.1 % |

Both inside noise, with mixed signs across pairs. The altw pair that
overlapped a manual disk cleanup (`974d616a` / `10f71ab4`) was discarded and
rerun as `ba12609f` / `9874e28c`. The altw node stage reads about 199 GB at
under 3 cores, so it is I/O bound. No fstrim preceded these cells.

### Scanner granularity read and the join-time domain check

The node scanner reads `PrimitiveBlock.granularity` as any `int32`, like
every reader, instead of bounding it to `1..=1e9` (a per-block change), and
apply-changes `--locations-on-ways` refuses a kept base node outside the
geographic domain (one branch on the kept-node path of the extraction sink,
not per scanned node). Matched, interleaved `--bench 1` cells on bygg,
2026-10-28, after a fresh `fstrim`: baseline is a clean `38f6ee8c`; the
variant is the same tree with the change as uncommitted edits, run with
`--force`, so its cells were not stored and its numbers come from
the run output and `brokkr sidecar dirty`.

| Arm | Wall (s), in run order | Median | `merge_streaming_coord_extract_ns` summed over workers (s), median |
|---|---|---:|---:|
| Baseline `38f6ee8c` | 305.6 `f1973516`, 301.4 `bc1e7026`, 302.4 `8995dd68` | 302.4 | 235.7 |
| Variant (forced) | 295.6, 297.9, 299.8 | 297.9 | 237.9 |

Wall -1.5 % (variant faster in all three pairs), extraction time +0.9 %:
both inside noise. add-locations-to-ways was not re-measured: its per-node
code is untouched, and the granularity read runs once per block.

## Cost of appending the offset tables to the payload (bygg, 2026-11-01)

What block construction pays to append the string-table and group
offset tables to the decompressed payload (`WireBlock::inline_tables`),
the question being whether keeping the tables in separate per-block
storage would pay. Planet `planet-20260223-with-indexdata`, `--hotpath`
cells on `d7d4f967` plus a `hotpath::measure` attribute on
`inline_tables` (unstored `--force` cells):

| Command, buffer source | Calls | Avg | P50 | P95 | P99 | Total | Decode it rides on |
|---|---:|---:|---:|---:|---:|---:|---|
| cat `--clean`, pooled | 50,816 | 10.7 us | 7.7 us | 26.2 us | 44.5 us | 0.55 core-s | `decompress_blob_raw` 339 core-s, wall 154.6 s |
| diff-snapshots base to `20260411`, fresh buffer per block | 107,701 | 35.2 us | 9.6 us | 167.8 us | 272.4 us | 3.79 core-s | block-pair `decode` 1,113 core-s, wall 111.2 s |

The unpooled path's tail is consistent with the payload moving on the
growth (a buffer arrives exactly full), though the timer covers the
reservation and the serialization together. Even there the append is
0.3 % of decode work; spread over the run's cores it is about 0.1 s of
wall, a throughput share rather than a bound. Separate storage would not
remove the table bytes, only move them; what it would remove is a moving
realloc's transient old payload per active decoder and any allocator
retention of it, neither measured. It was not built. time-filter's
snapshot path builds a block per blob on the ordered pool, so it
appends like cat `--clean`; it was not measured separately.

## What the read pipeline's decode scratch holds (bygg, 2026-11-03, on `26db96fe`)

The pipelined reader's decode workers each kept a string-table and a
group-range scratch list for the whole read when this was measured; they
now release a list grown past `MAX_RETAINED_SCRATCH_CAPACITY` after its
blob, which these planet sizes never reach. Planet
`planet-20260223-with-indexdata`, `inspect --extended --bench 1`, one
unstored `--force` cell on `26db96fe` plus the
`pipeline_scratch_pool_capacity_peak_bytes` counter (30 decode workers,
25.2 average cores):

| Counter or measure | Value |
|---|---:|
| `pipeline_scratch_pool_capacity_peak_bytes` (one read's workers summed) | 33,088,768 B (31.6 MiB) |
| `pipeline_scratch_st_capacity_peak_bytes` (one worker) | 2,097,152 B |
| `pipeline_scratch_gr_capacity_peak_bytes` (one worker) | 4,096 B |
| Peak anon | 283,696 kB (277 MiB) |
| Wall | 27.09 s |

The pool sum is allocated capacity, 11 % of the read's peak anon at most
(an upper bound on what is resident). This run's scan is a projection,
which reads the tables from scratch, so building the tables straight into
the payload tail would remove none of it; the reasoning for not building
that is at the thread-locals in `crates/lib/src/read/pipeline.rs`. The wall is in
line with the stored 26.80 s cell `5b8e6c29` (`179f1b7e`, not a matched
pair); the counters record only when a list grows, a few dozen times per
worker at most, instead of on every blob.

## Reader scratch follows the retention rule (bygg, 2026-11-24, baseline `f0f4e9f0`)

Releasing an outlier string-table or group list after each blob in all
three `ElementReader` engines adds two capacity compares per blob and never
fires on planet. Planet `file-info --mode extended`, `--iterations 1`,
interleaved baseline (`--commit HEAD`) and variant (uncommitted on
`f0f4e9f0`) cells:

| Pair | Baseline | Variant |
|---|---:|---:|
| 1 | 28.9 s (`99c8f7c9`) | 28.9 s (`97d28ee7`) |
| 2 | 27.8 s (`9b6148f1`) | 27.7 s (`1facd228`) |

Neutral; landed. `par_map_reduce` has no CLI caller and was not measured
separately; its loop gains the same per-blob compare.

## Header walk read-ahead on cold dense files (bygg, 2026-11-08, baseline `bb414882`)

`PreadSource` (`crates/lib/src/read/header_walker.rs`) keeps its read window across
payload skips and, on a refill, reads a 1 MiB window instead of the 4 KiB
probe when two gates pass: density (mean of the last 8 completed frames
below 128 KiB, so the planet dump's ~1.8 MB frames never qualify) and
residency (a 4 KiB `preadv2(RWF_NOWAIT)` probe first; a hit is the window
at no I/O, and only 4 dense refills missing in a row authorise a window).
The walk is a dependency chain, so read-ahead is the only lever: in-flight
exact probes cannot overlap it. Variant cells are `bb414882` plus the
uncommitted change (bench store marks them dirty); baseline cells are
`--commit bb414882`. Every `vs-osmium` cell starts with its input evicted.

Density gate alone (first variant), alternating pairs:

| Row | Baseline | Variant |
|---|---|---|
| denmark inspect | 644 (`e7be7f03`), 638 (`e009a69f`) ms | 227 (`c108e83b`), 190 (`24f225ca`) ms |
| denmark inspect tags --type way | 693 (`9a53c4ee`), 691 (`92a2efbd`) ms | 263 (`b5f2b35b`), 240 (`c4cf854d`) ms |
| denmark getid | 650 (`2fb09f94`), 649 (`6e3c7fae`) ms | 198 (`6e0f1abd`), 199 (`f274ac24`) ms |
| planet inspect | 6.1 (`8d48e999`), 6.8 (`eb1cb944`) s | 6.8 (`c0c93714`), 6.1 (`6b01c0bb`) s |
| europe inspect | 45.6 s (`1f4345fc`) | 14.4 s (`1520f7b2`) |

Planet is unchanged: both arms read 654-659 MB and the second cell of each
pair was the faster one, an order effect. But density alone regressed a
header-warm walk: europe `check --refs` after a cold europe inspect had left
the headers cached and the bodies not, baseline `3dee9165` 8.3 s with
`SCHEDULE_SCAN_LOOP` 270 ms and no disk read, variant 27.6 s with the walk at
19.8 s reading 15.9 GB - windows fired at refills whose headers were
resident and read the bodies between them, and on a file larger than RAM
(35 GB against 29.8 GB) every walk of a multi-walk command would repeat it.
That is what the residency gate is for.

Final shape (both gates):

| Row | Cells | Median |
|---|---|---|
| denmark inspect | 224, 208, 217 ms | 217 ms (baseline 638-644 ms) |
| denmark inspect tags --type way | 266, 259, 264 ms | 264 ms (baseline 691-693 ms; osmium 395 ms, `7e13294a`) |
| denmark getid | 217, 216, 194 ms | 216 ms (baseline 649-650 ms; osmium 619 ms, `ac1e2007`) |
| europe inspect | 14.4 s (`445a6c9a`) | baseline 45.5-45.6 s (`1f4345fc`, `cb4aad64`) |
| planet inspect | 6.8 s (`8fdf1ee1`) | inside the baseline's 6.1-6.8 s |
| europe check --refs, headers cached | 8.24 s, walk 288 ms, no disk read | baseline 8.28 s (`3dee9165`), walk 270 ms |

The header-warm check-refs cell followed the same predecessor as its
baseline (a cold baseline europe inspect, `cb4aad64`); its counters were
464,510 cache hits, no misses, no windows. A warm denmark inspect is still
5 ms. Not measured: a header-warm walk under memory pressure with scattered
evicted headers (the unit tests pin that isolated misses read no window,
not its wall), and the multi-walk commands on a cold europe.

## Header walk prefetch on cold dense files (bygg, 2026-11-09, baseline `bd2408d5`)

The windows above are still one synchronous read each: under the walk's
`fadvise(RANDOM)` Linux fills a 1 MiB window in readahead-sized steps, one
after another, and caps every `WILLNEED` call at the larger of the device's
optimal I/O size and the readahead window (128 KiB each on bygg's
nvme0n1). A cold denmark `cat --dedupe` (`dedupe-pair --with one-relation
--cache cold`, baseline `e4484a26`) read 306 MB in 292 windows during its
177 ms pass 1, about 1.7 GB/s, and its copy then read the other ~150 MB cold;
the old engine's SEQUENTIAL `BufReader` pass 1 read the whole file at about
3.5 GB/s and copied from cache. So the cold gap was the walk's queue depth,
not a header-only walk.

Change: a window read at or past the end of the last prefetch episode
advises `WILLNEED` over the 32 MiB after it, in 128 KiB calls; crossing an
episode's end restarts the miss streak, so only fresh misses in unadvised
bytes open the next. Variant = `bd2408d5` plus the uncommitted change
(stored dirty), baseline = `--commit bd2408d5`, alternated, after
`sudo fstrim -av`. Walls are bench iterations; child walls in parentheses.

| Row | Baseline | Variant |
|---|---|---|
| denmark dedupe-pair cold | 554 (`19906e02`), 538 (`45668a5a`), 534 (`66f7bbbc`) ms | 370 (`23f1b16e`), 380 (`0b904335`), 391 (`f9a5570b`) ms |
| europe inspect cold (`vs-osmium`) | 14.2 s (`59ab7bd5`) | 9.7 s (`81c02c14`) |
| planet inspect cold (`vs-osmium`) | 6.8 s (`69bb00b9`) | 6.8 s (`7766bd50`) |

Denmark phase split, `45668a5a` against `0b904335`: pass 1 223 to 126 ms,
copy flush 272 to 210 ms (warm flush 152 ms, `abfcf184`), child 509 to
351 ms; the variant's walk read 12 windows, opened 12 episodes advising
403 MB, and hit cache on 6,203 refills. The old engine's cold cells were
327-389 ms (`4f376168` and the callout above), so cold passthrough is back
at the old engine's wall. Planet never qualifies for windows
(`header_walk_prefetch_episodes` 0). Not measured: the header-warm europe
`check --refs` cell above (by construction a walk with cached headers has no
misses and opens no episode; the unit test
`a_cached_header_tail_ends_the_prefetch_within_one_episode` pins the mixed
case), cold sort on a dense file, and memory pressure.

## Zero-free FileReader append (bygg, 2026-11-09, `3286a9c5` vs uncommitted variant)

Every `Frames` built over a `FileReader` now appends through
`FileReader::append_to`: buffered bytes copied out of the `BufReader`, a
remainder of at least its capacity read by a bounded `read_to_end` on the
`File` (native `read_buf`, no zero-fill), O_DIRECT copied from its aligned
buffer. Baseline cells stored at `3286a9c5`; variant cells `--force`
(sidecar ids). Buffered, untrimmed, A B B A per command.

| Cell | Arm | Wall | utime | read syscalls |
|---|---|---:|---:|---:|
| planet plain cat | base (`dc7ccb05`) | 42.2 s | 2.96 s | 351,017 |
| planet plain cat | zero-free (`2605125d`) | 41.4 s | 0.45 s | 152,452 |
| planet plain cat | zero-free (`2179f0ea`) | 57.7 s | - | - |
| planet plain cat | base (`907f94f4`) | 59.0 s | - | - |
| europe getid full-scan arm | base (`5eb33820`) | 8.96 s | - | - |
| europe getid full-scan arm | zero-free (`66b28f09`) | 9.02 s | - | - |
| europe getid full-scan arm | zero-free (`a752d494`) | 8.95 s | 0.30 s | 134,052 |
| europe getid full-scan arm | base (`b983f104`) | 8.97 s | 0.44 s | 130,853 |

The mechanism shows (planet: about 3.9 fewer read syscalls and 50 us less
user CPU per blob; europe getid, 458k blobs under the 256 KiB buffer: a
third less user CPU, syscalls unchanged), the walls do not: both commands
are I/O bound (planet 0.4 cores with walls climbing per back-to-back 92 GB
write, europe getid 0.2 cores at about 3.9 GB/s from disk). The
warm-cache many-small-blob walk where the zeroing could reach the wall
cannot be built on this 30 GB host (europe and planet 8k exceed RAM).
Landed as a CPU reduction with no wall cost. Not to be re-measured
without a change to the append or a host that can hold such a walk warm.

## Scheduled-read advice: RANDOM against plain (bygg, 2026-11-09, at `3d980bee`)

The header walker's description is advised `FADV_RANDOM`, and the pools a
walk hands it to read under that advice; the other pools open plain
descriptions. Neither choice had been measured. Variants were uncommitted
(`--force`, not stored); `read_ahead_kb` is 128 on bygg's nvme. Europe
`add-locations-to-ways --index-type external --bench 1`, consecutive cells:

| Arm | Wall | Stage 1 pass A | Relation scan | Stage 2 | `s2_node_pread_ns` sum | Stage 4 | `s4_pread_ms` sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| HEAD, all plain (`36c31139`) | 112.3 s | 12.14 s | 4.55 s | 47.90 s | 22.3 s | 44.90 s | 64.6 s |
| stage 4 RANDOM (dirty `1f9fc4cb`) | 111.0 s | 12.16 s | 4.60 s | 46.93 s | 22.0 s | 44.63 s | 65.2 s |
| stages 1, 2, 4 and the relation scan RANDOM (dirty `9c63619a`) | 118.3 s | 12.30 s | 4.69 s | 53.05 s | 68.1 s | 45.66 s | n/a |

Stage 2 is the cost: each worker preads the contiguous run of node blobs
for its id bucket in file order (464,702 preads, 21.3 GB, identical in all
arms), a sequential stream that readahead pipelines and RANDOM turns into
synchronous demand reads. Stage 4 dispatches blobs one at a time across 30
workers, so no reader has a run and the advice does not matter there.

The classify side, extract `--simple -b=-25,34,45,72` on europe with the
three classify pools on a fresh RANDOM description against their usual
fresh plain one (WILLNEED unchanged; both arms dirty, order V B V B):
node classify 5.90 / 5.82 / 5.89 / 5.82 s, way classify 3.31 / 3.28 /
3.29 / 3.28 s, walls 51.7 / 51.1 / 51.2 s and B's second cell not run.
About 1 % against RANDOM, consistently, which is below noise.

Ruling: advice follows how a pool's readers walk the file. Readers of
contiguous runs keep a plain description (altw external stage 2,
measured). Per-blob dispatched pools are indifferent (stage 4, extract
simple's classify pools), so the walker handoff stays: it keeps the
scheduled file's identity for a path source at no measured cost.
Unmeasured: apply-changes' pool, renumber's pools, extract's
`pread_execute` (its consumer reads passthrough frames in schedule order)
and the relation scan in isolation; planet, where stage 4 is
readiness-bound (eb94af17: readiness waits sum 1622 s against pread
552 s). Not to be re-measured without a code reason.

## History

#### Read throughput (commit `d387301`)

Count all elements, best of 3 runs.

| Dataset | Size | sequential | parallel | pipelined | blobreader | mmap |
|---------|------|-----------|----------|-----------|------------|------|
| Malta | 9 MB | 49 ms | 9 ms | 24 ms | 50 ms | 52 ms |
| Denmark | 487 MB | 2.86s | 463 ms | 1.46s | 2.93s | 2.93s |
| Norway | 1.4 GB | 8.4s | 1.33s | 4.9s | 8.9s | 8.8s |
| Japan | 2.4 GB | 14.5s | 2.1s | 8.0s | 15.2s | 15.2s |
| Germany | 4.7 GB | 26.9s | 4.2s | 13.0s | 27.8s | 27.6s |

North America (18.8 GB, 2.58B elements, commit `a6ebbfe`):
parallel 22s, pipelined 57s, sequential 130s.

#### `seek_raw` BufReader-discard fix (2026-04-18, commit `aa3147c`)

`BlobReader::seek_raw(SeekFrom::Current(_))` was the hot-path "skip past
just-read blob body." Stdlib `Seek::seek` on `BufReader<File>` always
discards the buffer, so every blob-body skip forced a buffer refill
(~10× file-size read amplification at the default 256 KB buffer).
Fixed via a public `BlobReaderSource` trait: default `skip_relative`
falls through to `Seek::seek` (correct, slow), `BufReader<R>` impl
overrides to call `BufReader::seek_relative` (preserves buffer when
in-range). Internal hot-path methods (`next_header_skip_blob`,
`next_header_with_data_offset`) route through a new `skip_blob_body`
helper using the trait. Public `seek_raw(SeekFrom)` API unchanged for
absolute-seek case. Bound widening on `BlobReader::new_seekable` and
`IndexedReader::new` is the public-API impact (one-line workaround for
downstream library users with non-standard reader types).

Per-caller wall deltas (`--bench 1` single-shot, plantasjen, 2026-04-18):

| Caller / Command | Dataset | Pre-fix `ca6711e` | Post-fix `aa3147c` | Δ |
|---|---|---:|---:|---:|
| extract --smart | Europe | 211.2 s | 195.2 s | **−16.0 s, −7.6 %** |
| add-locations-to-ways --index-type external | Europe | 286.3 s | 270.7 s | **−15.6 s, −5.5 %** |
| add-locations-to-ways --index-type external | Planet | (skipped) | 700.6 s | within noise |
| tags-filter | Europe | 91.7 s | 93.1 s | within noise (+1.5 %) |
| renumber | Planet | 218.6 s | 206.7 s | **−11.9 s, −5.4 %** |

#### Pipelined-reader decode-admission bound (`a0a2e3b`, 2026-07-10, plantasjen)

The 3-stage pipelined reader's stage-2 dispatcher used to `rayon::spawn`
per blob without backpressure, and the reorder buffer admitted far-ahead
blocks unboundedly - so decoded-block memory grew with file size, not
with the nominal `read_ahead`/`decode_ahead` caps (another program
reading through the library had a reorder window high-water of 660 and
a 21.5 GB RSS peak on a 19 GB North America run: plantasjen, at that
program's commit `899f436`, brokkr run `6a13f306`, the pbfhogg revision
not recorded; the same unfiltered-full-scan shape was live in pbfhogg's
own `time-filter` and `altw` sparse residual paths). Fix: an
`AdmissionGate` with release-after-deliver permits - a permit rides each
decoded item through the channel and reorder slot, so
`admitted - delivered <= decode_ahead` is a hard cap on live decoded
blocks. Landed `a0a2e3b`; validated same day, all gates kept:

| Gate | V0 (`86a03f2`) | V1 (`a0a2e3b`) | Bound | Result |
|------|---------------:|---------------:|-------|--------|
| read japan pipelined | 7.78 s | 7.48 s | <= x1.03 | PASS (−3.9%) |
| read europe pipelined | 110.2 s | 95.9 s | <= x1.05 | PASS (−13%) |
| getid europe `--add-referenced` | ~73 s | 74.3 s | <= x1.03 | PASS (+1.8%) |
| tags-filter europe `-R` | 19.59 s | 19.8 s | <= x1.03 | PASS (+1.1%) |
| memory: reorder filled high-water | unbounded, filled slots not recorded | 32 | <= 64 | PASS |
| backpressure engaged | - | `decode_admit_blocked=10216` | > 0 | PASS |
| denmark smokes | fast | fast | no blowup | PASS |

Provenance: V1 rows were stored at `a0a2e3b` (japan read
`ba5e1f0a`, europe read `7f35648f`, getid `cc846f0c`, tags-filter
`4241316a`); V0 *read* baselines were captured post-hoc via
`brokkr read --commit 86a03f2` (japan `3285d2af`, europe `e3c62000`).
The V0 getid/tags-filter numbers were never stored as DB rows - they
survive only in the validation-session log and orphaned sidecar
artifacts, so treat those two baselines as approximate.

Counter-semantics change that rides along: `pipeline_reorder_high_water`
now counts FILLED reorder slots (the memory diagnostic); the old
window-length meaning (the completion-skew diagnostic) moved to
`pipeline_reorder_window_high_water`. Cross-run comparisons against
pre-`a0a2e3b` UUIDs (e.g. the 660) must use the window column. New
counters `pipeline_decode_admit_wait_ns` / `pipeline_decode_admit_blocked`
capture the read backpressure that `raw_send_wait_ns` structurally never
saw (stage 2 never let the raw channel fill).

Deliberately deferred alternative: exporting the
`scan::classify::parallel_classify_phase` machinery as `pub` API (so
external consumers could adopt the bounded-by-construction pread-worker
shape) was weighed and postponed - the classify surface is still moving
in-tree, and `pub` is a hard-to-walk-back contract.

---

### Env-gated read-path batch (2026-07-12 overnight, commit `a65cecc`, plantasjen)

Five read-path follow-ups from the 2026-07-11 architecture reports
(codex xhigh + Fable, verbatim in git history) were landed behind default-off
`PBFHOGG_*` env gates and adjudicated in one overnight A/B run - one binary,
one commit, gate-off IS the baseline, same-day A/B by construction. Host
plantasjen (23 GB RAM this run; the reports' "26-30 GB" was swap-inclusive).
Pre-registered noise floor +/-3%. The working read-out lived in a plan
note deleted on landing; this is the durable record.

| Item | Gate | Verdict | Key numbers |
|---|---|---|---|
| 1 fadvise DONTNEED watermark | `PBFHOGG_FADVISE_BATCH_BYTES` | REVERT | planet-8k all modes +0.75% to +2.68%, inside noise, mildly slower |
| 2 byte-aware buffer knobs (x4) | `READ_AHEAD/DECODE_AHEAD/BLOCK_QUEUE/CMD_BATCH_BYTES` | REVERT | 8k pipelined +3.13%, CMD_BATCH getid-8k +3.49% regressed; no win anywhere |
| 3 command-transform fusion | `PBFHOGG_FUSE_TRANSFORM` | **KEEP** | getid-8k -7.68%, getparents-8k -6.51%, tags-filter-R 8k -6.97%; getid-primary GETID_PASS2 RSS 1.18 GB -> 596 MB (-50%) |
| 4 ordered batched pipeline | `PBFHOGG_BATCHED_PIPELINE` | REVERT | getparents-8k -6.67% (redundant with fusion); combination getid-8k +9.30% regression |
| 5 europe prefetch WILLNEED | `PBFHOGG_PREFETCH_WILLNEED` | **KEEP** | check-refs europe -6.16%, tags-filter europe -5.66% |

**Failed experiments, recorded so they are not blindly re-attempted:**

- **Ordered batched-pipeline rebuild (item 4)** - a byte-bounded ordered
  batch engine with long-lived workers, both architecture reports'
  "high-conviction" rewrite. Measured: no isolated win. Its one
  floor-clearing cell (getparents-8k FullScan -6.67%, base `357c360f`
  62.0 s -> `53a9e76a` 58.8 s bench-3) is redundant - fusion delivers the
  same win on the same cell. Reads neutral (pipelined 8k +2.10%, primary
  +1.59%, europe -1.40%), getid-8k isolation +0.05%, tags-filter-R 8k
  -0.65%. The both-gates combination (BATCHED+FUSE getid-8k, `f1d76362`)
  REGRESSED +9.30% vs baseline (197.9 -> 216.3 s) - and +18.4% vs
  fusion-alone (182.7 s, `895184ee`), the figure that actually kills the
  candidate since fusion-alone is the shipped end state - with deeper
  reorder skew (`pipeline_batched_reorder_high_water` 32 vs 14,
  `pipeline_batches` 43564 vs 30977). Diagnosis: at 1.45 M blobs the per-blob channel/task/
  permit/reorder seams cost LESS than the reports estimated, and the batch
  engine's own per-batch coordination gave the difference back. Do not
  re-propose a batch-rebuild of `run_pipeline` on "per-blob seam overhead
  x blob count" reasoning without first measuring that the seams are the
  binding cost - here they were not.
- **fadvise DONTNEED watermark batching (item 1)** - watermark-batched
  eviction to replace the per-blob cumulative-prefix `posix_fadvise`. The
  1.45 M advisory syscalls on the 8k encoding are real but carry no
  measurable wall cost; every planet-8k mode came out inside +/-3% and
  slightly slower gated. Mispriced (user confidence was already zero).
- **byte-aware buffer knobs (item 2)** - making `read_ahead`/`decode_ahead`/
  `BLOCK_QUEUE`/command-batch admission byte-primary instead of count-primary.
  No configuration improved anything; two knobs regressed just past the
  floor. Count-vs-byte admission was not the binding constraint at either
  encoding.

**Kept (promoted to default; current numbers in `reference/performance/README.md`):**

- **Command-transform fusion (item 3)** - moving getid pass-2, getparents
  FullScan, tags-filter `-R`, and altw decode-all transforms INTO the decode
  workers, deleting the 64-block (~90 MB) materialization + second rayon
  dispatch. All three surviving signal cells cleared +3% (getid-8k
  `a57807df` 197.9 -> `895184ee` 182.7 s; getparents-8k `357c360f` 63.0 ->
  `f461f307` 58.9 s; tags-filter-R 8k `0aa45689` 45.9 -> `896b8ffc` 42.7 s,
  all bench-3). Executing no-regression controls also improved: getid-primary
  -12.88% with GETID_PASS2 peak RSS halved (1.18 GB -> 596 MB) and pass-2
  wall -17% at higher core occupancy; tags-filter-R primary -6.25%. The altw
  europe-raw signal pair OOM-killed on the 23 GB host (anon decode-all +
  re-encode), so altw fusion is correctness-proven but performance-unmeasured
  - a follow-up night on a bigger host owes it. Resolved as State 3 of the
  fusion/batching four-state matrix (keep fusion, revert batching), since the
  two share the `run_pipeline` seam.
- **Europe WILLNEED prefetch (item 5)** - `POSIX_FADV_WILLNEED` over the
  scan schedule's `(data_offset, data_size)` ranges, reclaiming the
  page-warming the 2026-04-20 HeaderWalker swap to `POSIX_FADV_RANDOM` gave
  up. The TODO estimate ("~14 s") was unbacked; the first real measurement
  is ~6% on both europe consumers (check-refs `a64f56dd` 56.8 -> `7d114432`
  53.3 s; tags-filter `9b47383c` 61.8 -> `c8681230` 58.3 s, bench-3).
  Europe-only: planet is larger than RAM so prefetched pages evict before
  reuse.

