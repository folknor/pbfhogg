# Extract

## multi-extract --simple, November against December, matched (bygg, 2026-12-09)

```sh
brokkr bench --rounds 2 --commit 53360af4 --commit 65e8ffa8 region-extract --dataset planet --mode multi --regions 5 --strategy simple --bbox=-10,35,32,72
```

The README campaigns read 119 s (2026-11-09) and 125 s (2026-12-09).
Matched (invocation `507fd72a`): `53360af4` 115 s (`d6f18ccc`) and
120 s (`13f72448`), HEAD 119 s (`309b75b7`) and 120 s (`b3acd43f`).
Level; only the invocation's first cell stands out. The campaign delta
was drive state: this cell writes heavily, and the December campaign
did not trim before it. Its routes run scheduled classify passes, so
the streamed passes' missing read-ahead (check.md) does not reach it.

## Current baselines

Planet single-region `region-extract` on bygg, with interleaved
`--iterations 1` cells for each workload. A is HEAD `ae36d2c9` and B is
the working tree on that commit.

| Strategy and region | Arm | Wall | Run |
|---|---|---:|---|
| Smart, Berlin bbox | A | 1m01s | `4b94863c` |
| Smart, Berlin bbox | B | 40.3 s | `218cde2e` |
| Smart, Berlin bbox | A | 54.8 s | `1a121b28` |
| Smart, Berlin bbox | B | 39.5 s | `2ac7655a` |
| Simple, `--polygon berlin-concave` | A | 46.7 s | `81580047` |
| Simple, `--polygon berlin-concave` | B | 39.5 s | `a9d23fd5` |
| Simple, `--polygon berlin-concave` | A | 46.8 s | `fc111ed9` |
| Simple, `--polygon berlin-concave` | B | 39.6 s | `3402bd46` |

Smart wall time fell about 28 % against the warm A cell. The first A cell
likely had a colder cache. The Berlin bbox was `13.08,52.33,13.77,52.68`.
Simple wall time fell about 15 %, with the same direction in both pairs.

### Simple extract on input without indexdata (bygg, 2026-12-07, `d53dfc4c` against `e532f89a`)

On an unindexed file sorted simple extract read and inflated every blob six
times: a classify and a write per kind, each over every blob, since no blob's
kind is known before decoding (Denmark raw hotpath `d54562e2`: 44,376
`decompress_blob_raw` calls for 7,396 blobs). Now the node classify decodes
every blob once and observes each blob's ID extent of every kind; the way and
relation kinds read only their blobs and plan the fused pass by those
extents, and the node write takes kept frames for isolated node blobs and
rereads only the rest whose extent may hold a selected node. `--config` does
the same, its frames through the multi-region speculation (bbox regions, at
most 64). Unsorted simple narrows its later classify sweeps and its
file-order write the same way. Matched `--rounds 4`, Germany `--variant raw`,
Berlin box, faster in every round:

| Workload | `e532f89a` | `d53dfc4c` | Invocation |
|---|---:|---:|---|
| `--strategy simple` | 5.8 s | 2.6 s | `c355dcfb` |
| `--mode multi` (five strips) | 6.2 s | 2.9 s | `fd23e500` |
| indexed `--strategy simple`, guard | 2.2 s | 2.2 s | `89fa672a` |

An earlier variant without kept frames for `--config` and without the extent
cuts measured 6.25 to 3.3 s (`a6d3289b`, `55aa6bb7`); the kept frames
account for most of the difference. In an exploratory cell of the single
region route (`4abd6d42`), node classify took 1.48 s against 0.99 s before
(observing way and relation IDs and encoding frames), the node write 93 ms
against 1.27 s (46,863 of 53,654 node blobs' frames kept), and the way and
relation kinds fused. The gap left to indexed input is the node classify
inflating the way and relation blobs their own passes inflate again.

### Forced complete-ways and smart on input without indexdata (bygg, 2026-12-08, `e429d425` against `076b1285`)

Under `--force` on an unindexed file, complete-ways and smart put every blob
in all three classify schedules, so the way and relation classify each
inflated every blob, and the write pass read every unindexed blob but the
retained node frames. Now node classify observes each blob's kinds and ID
extents; the way and relation classify read only the blobs holding their
kind, and the write reads a blob only where an observed extent may hold a
selected element. Multi-region way frames also cover unindexed blobs observed
to hold only ways. The measured commit is kept by the local annotated tag
`measured/142-final`; the landing commit adds only documents. Matched
`--rounds 4`, Germany `--variant raw`, `--force-extract yes`, faster in every
round:

| Workload | `076b1285` | `e429d425` | Invocation |
|---|---:|---:|---|
| single `--strategy smart`, Berlin box | 4.28 s | 3.16 s | `46c0eeee` |
| `--mode multi --strategy smart` (five strips) | 4.87 s | 3.37 s | `c9d8bcfe` |
| `--mode multi --strategy complete` (five strips) | 4.52 s | 2.87 s | `81447d4b` |
| indexed `--mode multi --strategy smart`, guard | 2.87 s | 2.82 s | `5efbafb3` |

Exploratory cells on the uncommitted variant: single smart (`c00b811e`
against `a0e10368`) read 8,696 blobs in way classify and 111 in relation
classify against 62,461 each, took 709 and 40 ms against 1,029 and 791 ms,
and decoded 17,997 blobs in the write against 22,892; node classify, which
now also observes kinds, was level (1,401 against 1,387 ms). Multi smart
(`11dc06d0`, 3.32 s, against `33584f64`, 5.02 s) reused 6,943 way frames and
wrote in 755 against 1,446 ms; with the way-frame extension switched off by
hand it ran 3.7 s (`5555cc68`), so the extension is about 0.4 s of the gain.
No single-region complete-ways cell was run.

### Node bbox claims that leave deleted records out (bygg, 2026-12-01, variant uncommitted against `9199dba8`)

The variant indexes a node blob under the box of its visible records (v4)
where a deleted record lies outside it; every other blob keeps its v3 box.

Population. Denmark `pbf.raw` plus OSC 4705 through `osmium apply-changes
-H` keeps each delete at the OSC's last position: no node blob's box leaves
the WGS84 domain. The same file passed once more through `osmium cat` (so
libosmium reads the deleted nodes without a location and writes its
undefined location) and indexed by plain `cat`: at `9199dba8`, 127 of 6,563
node blobs claim a box reaching 214.7 degrees; with the variant those 127
are v4, none leaves the domain, and `repack` writes the same 127.
`check --index` passes on the v3-indexed and the v4-indexed file and on the
repack. The files are not registered datasets; the recipe is above.

Benefit. Simple extract of the dataset bbox from the two indexings, warm,
`brokkr run`: 350 ms on the v3 file, 343 ms on the v4 file, outputs byte
identical. 127 blobs are 2% of the node blobs, inside run-to-run spread on
Denmark; the gain is for full-history input, where most node blobs hold a
deleted record. Not measured there (no such dataset on bygg).

Cost on normal input, Germany, warm, alternating `--iterations 1` cells,
A `9199dba8`, B the variant:

| Workload | A | B |
|---|---|---|
| `copy-pbf --variant raw` (scanner indexes every blob) | `fd8cba48` 1,190 ms, `b5fa9bbf` 1,194 ms | `eeed27ec` 1,183 ms, `0d92d2ba` 1,196 ms |
| `copy-pbf --clean yes` (`BlockBuilder` re-encodes) | `4ae4253a` 10,219 ms, `1f06e018` 10,076 ms, `06fb8c4e` 10,101 ms | `96023b8d` 10,075 ms, `2c6f5972` 10,079 ms, `979f5ddd` 10,105 ms |

The first raw A cell (`09a348fb`, 2,250 ms) was cold and is not counted.
Verdict: no cost on input without deleted records.

### Deleted records at the undefined location; bbox simple on columns (bygg, 2026-12-01, variant uncommitted against `096d7e13`)

```sh
brokkr bench --iterations 1 --commit HEAD region-extract --dataset germany --strategy S
brokkr bench --iterations 1 region-extract --dataset germany --strategy S
```

A is `096d7e13`. B reads each dense group's `visible` column during
classification and places a deleted record at the undefined location,
and every simple route now classifies a bbox through the checked dense
columns (polygon regions already did, previous record's "Polygon columns"
section), not the element walk. Germany sorted indexed, dataset bbox, warm,
alternating.

| Strategy | Arm | Run | Wall |
|---|---|---|---:|
| simple | A | `5f91c1a1` | 3,738 ms (first cell, cold, not counted) |
| simple | B | `42350357` | 2,124 ms |
| simple | A | `1a1f9675` | 2,445 ms |
| simple | B | `2d80f8d5` | 2,127 ms |
| simple | A | `16f797b8` | 2,452 ms |
| simple | B | `81db0fe8` | 2,130 ms |
| smart | A | `6a57d285` | 2,670 ms |
| smart | B | `72236ee1` | 2,694 ms |
| smart | A | `9c8c254a` | 2,664 ms |
| smart | B | `eac2aedf` | 2,692 ms |

Simple about 13 % faster in both warm pairs: the bbox element walk was
slower than the columns, as the polygon routes found. Smart, which already
classified on columns and only gains the `visible` read, is +0.9 % in both
pairs, inside noise. Germany is a snapshot with no deleted record, so
neither number prices the masking itself, which only history-shaped input
reaches.

### Unsorted multi-extract in one shared run (bygg, 2026-12-01, variant uncommitted against `e893de62`)

```sh
python3 scripts/evict_page_cache.py <input>   # before each Germany cell
brokkr bench --iterations 1 --commit HEAD region-extract --dataset D --snapshot unsorted --mode multi --strategy S
brokkr bench --iterations 1 region-extract --dataset D --snapshot unsorted --mode multi --strategy S
```

A is `e893de62`: on a header without `Sort.Type_then_ID`, `--config` ran
one full single-region extract per region. B takes one shared run on every
input: complete-ways and smart through the dependency engine unchanged;
simple classifies every kind once for all regions (no fused pass, no raw
copies, as its single unsorted extract), then writes once in file order
through the dependency engine's write pass, each node occurrence limited
to the regions whose bbox its blob meets. Default five longitude strips
over the dataset bbox. Germany cold (input evicted before each cell),
Denmark warm.

| Order | Dataset | Strategy | Arm | Run | Wall |
|---|---|---|---|---|---:|
| 1 | germany | simple | A | `d1d69c33` | 19.0 s |
| 2 | germany | simple | B | `759eded3` | 4.5 s |
| 3 | germany | complete-ways | A | `141c178f` | 12.0 s |
| 4 | germany | complete-ways | B | `4c689aae` | 4.3 s |
| 5 | germany | smart | A | `7fb63930` | 12.9 s |
| 6 | germany | smart | B | `dda55ac7` | 4.6 s |
| 7 | denmark | simple | A | `696ba72b` | 1.4 s |
| 8 | denmark | simple | B | `482fab26` | 369 ms |
| 9 | denmark | smart | A | `b6586754` | 1.4 s |
| 10 | denmark | smart | B | `261e3e0d` | 453 ms |

About 3x to 4x in every pair, one pair per cell since the effect dwarfs any
drift. B's Germany walls sit level with one single-region extract of the
same snapshot (previous record). The Germany snapshot is ID-ordered within
each kind apart from three overlap swaps, so these cells do not price the
membership merge on input whose blobs are shuffled by ID: there a page is
revisited by many blobs and turns to its incidence form after the merge
budget (`membership.rs`), a cost no cell here measures.

Sorted input is unchanged: Germany (sorted, indexed) simple, five strips,
warm, alternating A `89e3f15e` 3.8 s (first cell, colder cache, not
counted), B `8cecdb39` 2.5 s, A `4a48d750` 2.5 s, B `4277a9f7` 2.4 s, A
`2ea5a3c0` 2.5 s, B `42f3afe2` 2.5 s. These sorted B cells include a later
edit that skips the unsorted route's region bookkeeping on sorted input;
the unsorted B cells above predate it, and it does not change the unsorted
route.

### Repeated way IDs completed from every record (bygg, 2026-12-01, variant uncommitted against `214db5af`)

```sh
brokkr bench --iterations 1 --commit HEAD region-extract --dataset germany --strategy complete
brokkr bench --iterations 1 region-extract --dataset germany --strategy complete
```

B adds a per-way canonical order check to the way classify and a repeat
sweep that rereads only way blobs that may repeat an ID (not strictly
increasing inside, or overlapping another blob's span). On sorted Germany
the sweep reads no blob (`extract_way_repeat_blobs` 0). Dataset bbox, no
eviction between cells, after one cold first cell not counted.

| Order | Arm | Run | Wall |
|---|---|---|---:|
| 1 | A | `e451aced` | 2,406 ms |
| 2 | B | `e5141759` | 2,403 ms |
| 3 | A | `bdc74878` | 2,348 ms |
| 4 | B | `f986b3c5` | 2,393 ms |
| 5 | A | `c3a4a36e` | 2,374 ms |
| 6 | B | `5528d0d9` | 2,387 ms |

Median pair delta +0.5 %, no clear wall effect in three pairs. An earlier B that computed the
canonical ordinal on every way (`de59627f` 2,378 ms and `1f780518` 2,421 ms
against `7a96c55e` 2,356 ms and `bcac5907` 2,364 ms) put about 11 ms on the
way classify; the kept form compares signed IDs on the non-negative fast
path and takes ordinals once per blob. On repeated input, one B cell on
Denmark `history-cuts` (`95d21d99`, dataset bbox, 323 ms): the sweep reread
417 of 7,446 way blobs in 4 ms.

### Unsorted extract on the sorted route's phases (bygg, 2026-12-01, variant uncommitted against `258c9dae`)

```sh
python3 scripts/evict_page_cache.py <input>   # before each cell
brokkr bench --iterations 1 --commit HEAD region-extract --dataset germany --snapshot unsorted --strategy S
brokkr bench --iterations 1 region-extract --dataset germany --snapshot unsorted --strategy S
```

A is `258c9dae`: on a header without `Sort.Type_then_ID`, pass 1 of every
strategy swept the whole file once per kind on the calling thread (0.9
cores, 14.4 GB read for a 4.93 GB file on `f7da4cb4`). B sends unsorted
input through the route sorted input already took: one header walk routes
blobs to per-kind schedules by claim, the node, way and relation phases run
on the worker pool in that order, and the later passes read only the blobs
the observed extents and node claims allow. Unsorted simple classifies the
same way and writes in file order through the pread write pool. Germany
`unsorted` snapshot (indexed, kind-ordered apart from three overlap swaps),
dataset bbox, input evicted before each cell.

| Order | Strategy | Arm | Run | Wall |
|---|---|---|---|---:|
| 1 | smart | A | `e3a40f0f` | 37.4 s |
| 2 | smart | B | `fcf1a931` | 4.03 s |
| 3 | smart | B | `9ef18211` | 4.1 s |
| 4 | smart | A | `47ff74eb` | 37.4 s |
| 5 | simple | A | `b637c416` | 37.2 s |
| 6 | simple | B | `b71967d2` | 4.5 s |
| 7 | complete-ways | B | `02b79a8d` | 3.8 s |
| 8 | complete-ways | A | `2b11ec78` | 37.3 s |

About 9x in every pair. Each pair's output summary and byte count are
identical (smart 188,239,125 bytes, simple 185,528,408). B's smart split on
`fcf1a931`: schedule walk 1,443 ms, node classify 889 ms, way classify
714 ms, relation classify 45 ms, pass 2 73 ms, pass 3 839 ms, level with
the sorted Germany file's 3.9-4.0 s (`e0261f9e`, `133ce870`). Unsorted
multi-extract then still ran one such extract per region; see the next
record up.

### Unsorted smart pass 2 on the header walk's stream (bygg, 2026-12-01, variant uncommitted against `7635933d`)

```sh
python3 scripts/evict_page_cache.py <input>   # before each cell
brokkr bench --iterations 1 --commit HEAD region-extract --dataset germany --snapshot unsorted --strategy smart
brokkr bench --iterations 1 region-extract --dataset germany --snapshot unsorted --strategy smart
```

A is `7635933d`: on unsorted input smart's extra-way pass completes a way
schedule walk, then decodes. B decodes way blobs as the walk discovers
them (`stream_project_phase_unordered`). Germany `unsorted` snapshot
(indexed), dataset bbox, input evicted before each cell. Pass 2 is the
`SMART_PASS2` span.

| Order | Arm | Run | Wall | Pass 1 | Pass 2 |
|---|---|---|---:|---:|---:|
| 1 | A | `783f560c` | 39.37 s | 35.64 s | 1954 ms |
| 2 | B | `7b5ab2a1` | 37.51 s | 34.09 s | 1651 ms |
| 3 | B | `78021c50` | 37.78 s | 34.37 s | 1655 ms |
| 4 | A | `f7da4cb4` | 37.59 s | 33.89 s | 1952 ms |

Pass 2 is 15% shorter in both pairs (about 300 ms). The walk is still the
pass's critical path: it runs cold (1.42 s in A) although pass 1 read the
whole file, and under B it stretches to 1.64 s while the workers finish
16 ms after it. The wall differences are pass 1's variance (33.9-35.6 s),
which the change does not touch. Landed as a small real gain; superseded
by the section above, where unsorted pass 2 reads the pass 1 schedule cut
by extent.

### Complete-ways write-pass work and group-table reuse (bygg, 2026-11-30, against `f48ba9a6`)

```sh
brokkr bench --iterations 1 region-extract --dataset germany --strategy complete
```

Indexed Germany, default bbox `13.0,52.3,13.8,52.7`. A temporary probe
(run `604e0f88`) timed each write-pass worker over 13,605 blobs and
5.17 GB inflated:

| Work | Summed worker time |
|---|---:|
| Inflate | 8.28 s |
| `BlockBuffer::for_selection` (offset scan, inline tables, UTF-8 check) | 0.63 s |
| Selection visit and encoding | 8.22 s |

`PREAD_WRITE_EXECUTE` took 651 ms at 30 cores, in a 3.67 s command. Reusing
the classification pass's group framing can remove at most the 0.63
worker-seconds, about 3 % of pass-2 work and about 0.6 % of command wall,
and only on blobs that classification framed and the write pass rereads.
Carrying tables between passes would pin their bytes through the schedule
cut. Deferred: below what a wall measurement can resolve. Keeping inflated
payloads instead (5.17 GB) is not a candidate.

Replaying retained dense rows without metadata for the discarded ones
(see the tags-filter record of the same date) moved the pass-2 execute
span from 654 to 649 ms and from 653 to 645 ms in two warm pairs
(`9df30014` / `3bc30d63`, `febcd137` / `b4c22f61`). Command walls,
2,438 / 2,458 and 2,469 / 2,414 ms, are within noise.

### Retained node frames on sorted unindexed input (bygg, 2026-11-29, against `d75a6087`)

The existing Germany raw input reaches smart's forced fallback. The
bench now accepts `--force-extract yes` for complete and smart. This
command passed the dry run and measured the working tree. A used the
same command with `--commit HEAD` before the bench name.

```sh
brokkr bench --iterations 1 region-extract --dataset germany --variant raw \
  --mode single --strategy smart --force-extract yes --bbox 13.0,52.3,13.8,52.7
```

| Arm | Child wall (s) | Header scan (s) | Node classify (s) | Write execute (s) | Run |
|---|---:|---:|---:|---:|---|
| A, cold header scan | 5.890 | 1.251 | 0.939 | 1.746 | `6310f19e` |
| B | 4.266 | 0.033 | 1.389 | 0.863 | `ccb2bda6` |
| A | 4.671 | 0.033 | 0.949 | 1.719 | `630087f2` |
| B | 4.259 | 0.033 | 1.381 | 0.860 | `039e3d78` |
| A | 4.668 | 0.033 | 0.940 | 1.717 | `33b008e2` |
| B | 4.248 | 0.034 | 1.380 | 0.864 | `8145dc44` |

The first A read 2.05 GiB from disk during header discovery. The two
warm A/B pairs establish wall savings of 8.8% and 9.0%. Observing
extents and encoding in classification added about 0.44 s and took
about 0.86 s out of write execution, which averaged 30.1 cores in both
warm arms. Sampled peak anonymous RSS rose from 1.62-1.65 GiB to
1.70-1.73 GiB.

The node phase observed 53,654 node-bearing blobs among 62,461 OsmData
blobs. It encoded 46,863 frames within the existing budget and all passed
the extent isolation check. Completion-ID checks left 39,569 reusable
frames. Node-bearing blobs decoded again by the writer fell from 53,654
to 14,085. Total write decodes fell from 62,461 to 22,892. All six runs
reported the same element counts and 188,239,144 output bytes.

Keep reuse for single-region complete-ways and smart on sorted input
with no indexdata. Every node extent is known there. A block holding a
way or relation contributes its node extent and remains on the ordinary
write path. A partially indexed input still takes the original route
because the node phase can skip indexed blobs by spatial claims.

`brokkr check` passed, including byte parity with frame reuse disabled
on unindexed fixtures covering overlapping extents, mixed-kind blobs
and completion IDs. The indexed Denmark verifier
(`brokkr run --with pbfhogg pbfhogg-verify -- extract --dataset denmark --variant indexed`)
passed in run `1795930143-175-8829db3b8bfa1a61`. On Denmark raw
(`data/denmark-20260220-seq4704.osm.pbf`), `brokkr run pbfhogg -- extract`
with `--force --bbox=12.4,55.6,12.7,55.8` passed `osmium diff -q` against
`osmium extract -s complete_ways` and, with `--smart`, against
`osmium extract -s smart -S types=multipolygon,boundary`.

### Smart Berlin extraction and source dictionary size (bygg, 2026-11-29, `ec55aa9f`)

```sh
brokkr bench --iterations 1 --hotpath region-extract --dataset germany --variant indexed --strategy smart
```

The Berlin bbox was `13.0,52.3,13.8,52.7`. Clean hotpath run
`1a45387c` took 3.974 s, with 2.98 s in pass 1, including 1.26 s for
cold header discovery. Pass 3's retained
walk and encoder took 11.69 summed worker-seconds. The output was
188.24 MB and held 12,530,694 elements.

A temporary probe (`74be1ded`, 4.012 s) separated the encoder
callbacks from the retained walk by timing one in 64 records.
Extrapolated callback times, including the clocks, were 1.10
worker-seconds in pass 3 and 0.61 in pass 1's speculative node
encoding, including work later discarded. At about 30 busy cores in
both phases, the combined estimate is 57 ms or 1.4% of command wall.
Pass 3 retained 6.81 million
records in 463,274 contiguous runs within their source groups.
207,716 runs contained one record. There were also 5.72 million nodes
in 39,569 speculative frames accepted for reuse.

The output's rebuilt frames contained 58.15 MB of uncompressed
string-table fields, of which 23.94 MB came from reused speculative
frames. Keeping each rebuilt frame's full source table would give
755.65 MB of string-table fields before compression. The full-table
figure is a projection from the source fields. Keep compact tables and
semantic encoding for this workload.

### Consumer-scoped validation

The planet smart extract hotpath on bygg at `ae36d2c9` used the same
Berlin bbox and took 59.1 s (`07f23b96`). `decompress_blob_raw` used
455 core-s. `validate_block` through `BlockBuffer::project` used 307
core-s over 76,869 projections. `PrimitiveBlock::from_vec_pooled_with_scratch`
used 132 core-s in the write pass.

Extract extends the selective projection API in `read/block.rs` to simple,
complete-ways and smart, for both single- and multi-region runs.
Classification checks IDs, node coordinates, way refs and relation members.
`DenseNodeColumns::decode_append`, checked coordinate accessors and the
node scanner preserve exact refusal for coordinates outside the `i32`
decimicrodegree range. Smart reads the first `type` tag on demand for
directly matched relations. Re-encoding validates the retained tags,
metadata and member roles it writes. Raw passthrough still requires full
block validation. See [extract refusal rules](../../DEVIATIONS.md#extract-pbf-validation-follows-classification-and-retained-output).

B passed tier 1 and `pbfhogg-verify extract` and `multi-extract` on
Denmark and Germany, covering their bboxes and the `copenhagen-concave`
and `berlin-concave` polygons, respectively.

## History

### Earlier dataset baselines

Plantasjen. Best of 3 runs (or single-sample where noted), indexed PBFs.

| Dataset | Size | simple | complete | smart | Commit |
|---------|------|--------|----------|-------|--------|
| Denmark | 487 MB | 2259 ms | 2399 ms | 2693 ms | `aacbe80` |
| Japan | 2.4 GB | **3.8s** | **3.7s** | **4.7s** | `cadc3e6` |
| Europe | 32.4 GB | **96.3s** | **164.9s** | **181.4s** | `cadc3e6` |
| Planet † | 87.7 GB | - | - | **279s** | `cadc3e6` |

† Planet smart extract: single-sample `--bench 1`, Europe bbox, UUID
`2d028196`. Peak anon RSS 11.17 GB on 32 GB host (27.9 GB avail at run
start, 16.7 GB headroom to the ~25 GB "ship as-is" threshold). Peak
anon is dominated by PASS3 write work (bbox-sized), not by PASS1
scanning the input file. The mechanism identified during the
2026-04-10/11 investigation was a cold-arena-page residency cascade
triggered by post-PASS1 header scans touching pages glibc had reserved
but not populated; fixed by plumbing the PASS1 schedule forward into
PASS2 and PASS3 (`Pass1Result::schedules`) and
`pread_write_pass_with_schedule`.

Denmark bbox `12.4,55.6,12.7,55.8`, Japan bbox `139.5,35.5,140.0,36.0`,
Europe and Planet bbox `-25.0,34.0,45.0,72.0` (full-continent). Europe's
is its configured dataset bbox; planet's dataset bbox in `brokkr.toml` is a
Berlin box chosen for `brokkr run --with pbfhogg pbfhogg-verify --` cost, so planet extract cells that
want the continent box pass `--bbox` explicitly.

Sorted simple extract runs one phase per kind (nodes, ways, relations). On
indexed input each phase is fused: one read, decompression and decode per
blob, selected and re-encoded on its worker; only node blobs verified
wholly inside the region are copied raw. Blobs whose ID ranges overlap (a
history file's versions straddling a blob cut) are read as one component
task; a kind the planner refuses (an overlap skipping a blob, or a run of
overlapping blobs longer than the planner reads together) classifies, then
rereads and writes. On input without indexdata the node phase decodes every
blob and observes the kinds and ID extents each holds, and the way and
relation kinds are planned by those extents (see "Simple extract on input
without indexdata" below).

### Retained node frames for single-region smart and complete-ways extract (bygg)

Node classification encodes and retains output frames for node blobs with
in-region hits, under a per-blob hit cap and shared work and byte budgets.
The write pass reuses a retained frame at its scheduled slot when the blob's
ID extent is isolated and cannot hold a completion ID.

Planet `region-extract --bbox 13.08,52.33,13.77,52.68` (Berlin) on bygg.
Cells are listed in interleaved order, all with `--iterations 1`.
A is HEAD `31d469b5` and B is the working tree on `31d469b5`.

| Strategy | Arm | Wall | Run |
|---|---|---|---|
| smart | A | 1m10s | `e80f96b9` |
| smart | B | 54.1 s | `63615b21` |
| smart | A | 1m03s | `5444755a` |
| smart | B | 53.9 s | `cb878f4b` |
| complete-ways | A | 1m02s | `55fcc1d9` |
| complete-ways | B | 49.4 s | `4ba57af1` |

Smart B counters: `extract_node_frames_encoded` 29,067,
`extract_node_frames_admitted` 29,067, `extract_node_frames_reused` 23,219.

Verdict: kept. Smart wall time fell about 18 % across the interleaved
cells. Complete-ways fell about 20 % in one pair. Denmark and Germany
`verify extract` passed on B with bbox regions before dataset polygons
were registered.

### Prepared polygon subdivision

Polygon membership uses a prepared adaptive subdivision with exact fallback.
Multi-extract uses one classifier for the region set, including bboxes. The
subdivision bounds are set by the `REGION_SUBDIVISION_*` tunables.

At `d5074628` on bygg, Denmark registers `polygon.copenhagen-concave` and
Germany and Planet register `polygon.berlin-concave`. Both GeoJSON files
live under `data/polygons/`. Each polygon lies inside its dataset bbox and
has a concave outer ring with 9 vertices, a notch, and one hole.

On bygg at `d5074628`, `pbfhogg-verify extract` passed on Denmark and
Germany for both the bbox and the polygon, testing all three strategies
against osmium. For `simple`, the documented first-member rule accounts
for 157 relations only in pbfhogg's output on `copenhagen-concave` and
899 on `berlin-concave`. `pbfhogg-verify multi-extract` also passed on
both datasets with the mixed strips-plus-polygon config.

Planet `region-extract --dataset planet --polygon berlin-concave --strategy simple`
ran on bygg with `--iterations 1`, interleaving the subdivision commit
`d64b3548` with its parent `8fa7af9e`. Rows are in run order.

| Commit | Host | Wall | Run |
|---|---|---:|---|
| `8fa7af9e` | bygg | 53.5 s | `4e9c64fb` |
| `d64b3548` | bygg | 52.1 s | `7c278e81` |
| `8fa7af9e` | bygg | 50.7 s | `a8c666bb` |
| `d64b3548` | bygg | 50.9 s | `ed72c79f` |

Wall time was neutral on bygg between `8fa7af9e` and `d64b3548`, as
expected for a 9-vertex ring whose per-point segment walk was already
cheap. The complex-boundary measurements below use actual municipal rings.

### Municipal boundary subdivision and coordinate projection (bygg, 2026-11-29, against `f4deca0e`)

The indexed Denmark base supplies both the extracted data and the municipal
rings. The registered `copenhagen-admin`, `aarhus-admin`, and `aalborg-admin`
GeoJSON files under `data/polygons/` are individual administrative Features
from `osmium export --geometry-types polygon --add-unique-id type_id` on a PBF
containing relations 4384727, 3569327, and 4198389 with their references.
To recreate the files, select the three administrative Features by ID
(`a4384727`, `a3569327`, `a4198389`) and save one per file with the
original geometry and ring closures.

```bash
brokkr run pbfhogg -- tags-filter data/denmark-20260220-seq4704-with-indexdata.osm.pbf \
  $'r/name=K\u00f8benhavns Kommune,Aarhus Kommune,Aalborg Kommune' \
  --overwrite -o data/bench-tmp/denmark-admin-boundaries.osm.pbf
osmium export --geometry-types polygon --add-unique-id type_id -f geojson -O \
  -o data/bench-tmp/denmark-admin-boundaries.geojson \
  data/bench-tmp/denmark-admin-boundaries.osm.pbf
```

| Polygon | OSM relation | Outer rings | Holes | Segments |
|---|---:|---:|---:|---:|
| Copenhagen | 4384727 | 43 | 1 | 7,660 |
| Aarhus | 3569327 | 11 | 0 | 9,683 |
| Aalborg | 4198389 | 27 | 0 | 18,574 |

Every distinct ring vertex matched an actual source node at decimicrodegree
resolution, including 813 vertices on the Copenhagen hole.

Both commands bind the same indexed Denmark base and use complete-ways.
The multi case uses the configured Copenhagen bbox as one strip and appends
the three polygons in the listed order. Both shapes passed the bench dry
run. Run the prepared baseline with `--commit HEAD` before the bench name.

```sh
brokkr bench --iterations 1 region-extract --dataset denmark --variant indexed \
  --mode single --strategy complete --polygon copenhagen-admin
brokkr bench --iterations 1 region-extract --dataset denmark --variant indexed \
  --mode multi --strategy complete --regions 1 --polygon copenhagen-admin \
  --polygon aarhus-admin --polygon aalborg-admin
```

The diagnostic arm skipped subdivision construction once for the single
polygon and once for the multi-region classifier. It kept the same
integer envelope and banded-exact tests. Times are child wall and the
node-classification span, rounded to milliseconds.

| Workload | Arm | Wall (ms) | Node classify (ms) | Run |
|---|---|---:|---:|---|
| Multi | Prepared | 585 | 156 | `1f4c4edc` |
| Single | Prepared | 324 | 139 | `72b6832c` |
| Multi | Banded exact | 574 | 122 | `b76e3fd6` |
| Single | Banded exact | 338 | 151 | `83497015` |
| Multi | Prepared | 553 | 135 | `b2e2c532` |
| Single | Prepared | 327 | 141 | `5a0bdb6a` |
| Multi | Banded exact | 549 | 133 | `e36d7240` |
| Single | Banded exact | 336 | 148 | `d9cbbb3f` |

The banded-exact arm's multi-region wall savings were 1.9% and 0.7%.
The prepared single-region arm saved 4.2% and 2.4% against banded exact.
Keep subdivision. The multi-region wall difference was below the decision
threshold, while subdivision shortened the single-region classify span.

The coordinate trial kept subdivision and changed only the sorted dependency
classifiers: decode dense columns per blob, apply the same spatial predicate,
then handle plain nodes separately. The ID membership structures merge both
streams and the ordered writer still emits source occurrences. The two
interleaved pairs for each case used the commands above, with `--commit HEAD`
on the element-iterator arm.

| Workload | Arm | Wall (ms) | Node classify (ms) | Write (ms) | Run |
|---|---|---:|---:|---:|---|
| Multi | Element iterator | 556 | 136 | 298 | `17af4392` |
| Single | Element iterator | 345 | 143 | 75 | `8cbbbe54` |
| Multi | Columns | 513 | 95 | 297 | `9b8b77b8` |
| Single | Columns | 292 | 101 | 88 | `0c987f94` |
| Multi | Element iterator | 556 | 135 | 299 | `f3231a0e` |
| Single | Element iterator | 331 | 143 | 76 | `4f877e60` |
| Multi | Columns | 513 | 95 | 296 | `2dbf3f7d` |
| Single | Columns | 290 | 104 | 76 | `36cb940a` |

Keep the columns for sorted complete-ways and smart. The multi wall fell
7.7% in both pairs and the single wall fell 15.4% and 12.4%. The classify
spans fell by about 40 ms. Multi sampled peak anonymous RSS was 348 MiB
before and 345-347 MiB after. Single sampled peaks were 674-677 MiB
before and 618-621 MiB after, with only three to four samples per child.

An instrumented columns run of the multi command (`e27708a3`, 514 ms
child wall, 97 ms node classify) priced validation and membership inside
that phase. Building the shared subdivision took 11.6 ms wall. Across
52,489,653 scheduled node occurrences, workers spent 0.131 s in selection
validation, 0.614 s decoding dense ID and coordinate columns, and 0.679 s
in spatial tests and membership pushes. These are sums of elapsed worker
intervals. Inflation, batch finalization, merging and the 297 ms write
phase are outside the three intervals. The timers were removed after the
probe.

The output sizes and observed counts matched across the trials. The
single case matched the Copenhagen row of the multi case.

| Region | Spatial nodes | Way-completion nodes | Output bytes |
|---|---:|---:|---:|
| Bbox | 2,692,065 | 14,517 | 35,088,606 |
| Copenhagen | 947,874 | 11,075 | 15,739,623 |
| Aarhus | 1,686,040 | 13,958 | 19,565,197 |
| Aalborg | 1,544,968 | 16,521 | 16,831,967 |

`brokkr check` passed, including plain-node selection in single and mixed
polygon dependency extracts. Both Denmark indexed verifiers passed on the
bbox and registered polygons.

| Command | Verification run |
|---|---|
| `brokkr run --with pbfhogg pbfhogg-verify -- extract --dataset denmark --variant indexed` | `1795929096-214-d87af6538fa2a0ab` |
| `brokkr run --with pbfhogg pbfhogg-verify -- multi-extract --dataset denmark --variant indexed` | `1795929126-90-0af2e27529b2b5da` |

The [simple and unsorted trials below](#polygon-columns-in-simple-and-unsorted-extract-bygg-2026-11-30-against-7f56139b)
use the same municipal rings.

### Polygon columns in simple and unsorted extract (bygg, 2026-11-30, against `7f56139b`)

The single-region cells use `--polygon copenhagen-admin`. The multi-region
cells use `--mode multi --regions 1 --polygon copenhagen-admin --polygon
aarhus-admin --polygon aalborg-admin`. The one strip is the configured
Copenhagen bbox. All cells use `brokkr bench --iterations 1 region-extract
--dataset denmark` and the following inputs and strategies.

| Route | Bench args |
|---|---|
| Sorted fused simple, single and multi | `--variant indexed --strategy simple` |
| Sorted two-pass simple, single and multi | `--variant raw --strategy simple` |
| Unsorted, single | `--snapshot unsorted --variant indexed --strategy all` |

Denmark raw declares sorted order and has no indexdata, so the simple
fused planner declines it. The indexed `unsorted` snapshot lacks the
sort declaration. Its indexdata lets the dependency strategies run with
normal admission. Unsorted multi-extract delegates to these single-region
sweeps per destination. (These cells predate the observed route: raw input
no longer reaches the two-pass way and relation route the second row names,
unless the planner declines its observed extents; see "Simple extract on
input without indexdata".)

Before changing the classifiers, temporary `--hotpath` timers measured
the existing node selection loops, including coordinate decoding, membership
tests and recording hits. An initial build and launch probe lost freshness
after a source edit, before timing (`283c0589`). The completed profiles used
fixed source throughout their build and run.

| Route | Child wall (ms) | Fused node, node classify, or pass 1 span (ms) | Node loop (summed worker-s) | Profile |
|---|---:|---:|---:|---|
| Single fused simple | 303 | 157 | 2.05 | `312562c8` |
| Multi fused simple | 493 | 283 | 2.75 | `9958edf2` |
| Single two-pass simple | 771 | 145 | 2.00 | `d54562e2` |
| Multi two-pass simple | 831 | 168 | 2.60 | `3d3b1f2f` |
| Unsorted simple | 3525 | 3194 | 0.932 | `0659234b` |
| Unsorted complete-ways | 3526 | 3241 | 0.984 | `0659234b` |
| Unsorted smart | 3540 | 3184 | 0.928 | `0659234b` |

The sorted loops account for substantial parallel work. The unsorted
loops run on the caller and account for 26-28% of the child wall.
The two-pass profiles each spent 8.95 summed worker-seconds in
decompression across all kinds and both passes. The multi fused profile
spent 3.99 worker-seconds in retained output visits beside 2.75 in node
selection.

The variant decodes checked dense ID, latitude and longitude columns into
reused scratch and separately visits plain nodes. It applies the same
integer polygon predicates. Single fused selection tallies every
occurrence for its exact indexdata claim. Multi fused uses the existing
dense and plain occurrence streams with the same region admissions,
raw-copy checks and component unions. The selection walks build
membership and the existing write walks emit source occurrences.

The timers were removed for the following cells. Each route ran in
`A B A B` order with `--iterations 1`. A adds `--commit HEAD` before the
bench name and B measures the working tree on that commit. Times are
CLI child wall and paired marker spans in milliseconds.

| Route | Pair | A wall | B wall | A span | B span | A run | B run |
|---|---:|---:|---:|---:|---:|---|---|
| Single fused simple | 1 | 284.4 | 242.7 | 158 | 116 | `dd1dd2e7` | `b3eeebbb` |
| Single fused simple | 2 | 282.1 | 235.4 | 157 | 112 | `db455e3f` | `7e588bde` |
| Multi fused simple | 1 | 484.8 | 425.8 | 283 | 237 | `7d61294a` | `f970a2e2` |
| Multi fused simple | 2 | 482.7 | 444.5 | 281 | 235 | `338b2027` | `75495976` |
| Single two-pass simple | 1 | 670.0 | 607.3 | 163 | 108 | `50fa33e8` | `1fe37593` |
| Single two-pass simple | 2 | 658.1 | 632.3 | 154 | 104 | `c8c49f11` | `46f93190` |
| Multi two-pass simple | 1 | 834.4 | 783.4 | 177 | 131 | `1ebc675f` | `56d6fee6` |
| Multi two-pass simple | 2 | 825.9 | 785.1 | 178 | 131 | `45b13b2c` | `f9d5b825` |
| Unsorted simple | 1 | 3539.4 | 2977.8 | 3216 | 2661 | `6f8a907a` | `e7185a37` |
| Unsorted simple | 2 | 3509.5 | 2971.4 | 3186 | 2658 | `6ccb8929` | `d0394c5a` |
| Unsorted complete-ways | 1 | 3471.4 | 2960.2 | 3192 | 2669 | `6f8a907a` | `e7185a37` |
| Unsorted complete-ways | 2 | 3482.1 | 2953.1 | 3177 | 2675 | `6ccb8929` | `d0394c5a` |
| Unsorted smart | 1 | 3529.0 | 2969.7 | 3175 | 2613 | `6f8a907a` | `e7185a37` |
| Unsorted smart | 2 | 3533.3 | 3018.8 | 3181 | 2667 | `6ccb8929` | `d0394c5a` |

Keep the columns on all measured routes. Fused node spans fell by
42-46 ms and two-pass node classify spans by 46-55 ms. In the second
single two-pass pair, publication grew from 9 to 38 ms and absorbed part
of the classification gain. Unsorted pass 1 saved 0.50-0.56 s in every
pair. The benchmark counts and per-destination byte sizes matched in
every pair. Replaying the same workloads through `brokkr run` and
comparing the complete PBF files matched all 13 outputs byte for byte.

Tier 1 `brokkr check` passed with 18,477 test executions. The extended
plain-node regression passed on sorted indexed, sorted
unindexed and unsorted fixtures, for single extracts and mixed configs.
Both indexed Denmark verifiers passed on the bbox and registered polygons.

| Verifier | Run |
|---|---|
| `extract` against osmium | `1796003788-294-db1b32d63f41cfeb` |
| `multi-extract` against sequential extracts | `1796003801-209-5c52b397b1216ed7` |

### Complete-ways and smart read only blobs that may hold a needed ID (bygg, 2026-11-26, variant uncommitted against `4edb8193`)

After classification, smart's extra-way pass reads only the way blobs whose
observed ID extent may hold a relation-pulled way, and the write pass only
blobs whose span may hold a selected element (observed extents for way and
relation blobs, the claimed ID range for node blobs). Planet, dataset (Berlin)
bbox, `--iterations 1` cells after one `brokkr fstrim`:

| Cell | Wall | Pass 1 scan | Node classify | Pass 2 | Write |
|---|---|---|---|---|---|
| smart baseline `406b3160` | 81.47 s | 7.1 s | 12.6 s | 9.70 s | 39.36 s |
| smart baseline `46085506` | 75.18 s | 0.5 s | 12.6 s | 9.79 s | 39.49 s |
| smart variant `cde3a170` | 70.25 s | 6.8 s | 12.4 s | 0.72 s | 37.57 s |
| complete baseline `e6860783` | 68.26 s | 4.5 s | 12.7 s | - | 38.32 s |
| complete variant `acbf8d01` | 62.11 s | 0.1 s | 12.5 s | - | 36.55 s |

Pass 2 read 1,221 of 17,529 way blobs; the write pass 48,487 of 50,816
blobs. The pass 1 header walk swings 0.1 to 7.1 s on page-cache state in
both arms, so read the phases: smart gains the 9 s of pass 2 and about 2 s
of write, complete about 2 s of write. The node write is barely cut: the
node blobs (32,826, about 270,000 nodes each) nearly all hold a Berlin node,
since IDs are chronological; only 6,720 of them may hold a way- or
relation-completion node (a probe counter, not landed). A first form that
also tallied observed node extents in node classify (`17da5be4`,
`bf61e35d`) put node classify at 15.2 s in both cells against 12.6 to
12.7 s, so node blobs are cut on their claimed range instead.

Germany, dataset (Berlin) bbox, smart: baseline 3.96 s (`e0261f9e`), variant
4.01 s (`1223ec40`); pass 2 588 to 81 ms (8,696 to 1,144 way blobs), write
62,461 to 57,566 blobs, 2.02 to 1.94 s. Multi-extract cells are in
multi-extract.md.

### Overlap components in the fused kind pass (bygg, 2026-11-26, variant uncommitted against `61e55c62`)

The whole-kind disjointness gate replaced by a planner that groups
overlapping blobs into contiguous component tasks; on disjoint input every
component is one blob. Matched `--iterations 1` cells, interleaved, after one
fstrim at the head of the suite. Single region,
`region-extract --dataset planet --strategy simple --bbox=-25,34,45,72`:
baseline 96.17 s (`a31fe38f`) and 93.94 s (`e66d16e6`), variant 94.72 s
(`9212ef9d`) and 94.05 s (`5c533917`). Verdict: neutral on normal input.
Multi-extract cells are in multi-extract.md. These cells cover normal input.
See [Denmark history version cuts](#denmark-history-version-cuts-bygg-2026-11-29-8623a96d)
for indexed history.

### Denmark history version cuts (bygg, 2026-11-29, `8623a96d`)

Apply the Denmark daily OSC 4705, then merge the two states by type, ID
and version. The merge keeps unchanged versions once. This fixture
represents the objects present in either state, including version gaps.

```sh
work=data/bench-tmp/history-cuts
base=data/denmark-20260220-seq4704-with-indexdata.osm.pbf
osc=data/denmark-20260221-seq4705.osc.gz
mkdir -p "$work"
brokkr run pbfhogg -- apply-changes "$base" "$osc" -o "$work/next.osm.pbf"
osmium merge -f pbf,history --output-header=sorting=Type_then_ID \
  "$base" "$work/next.osm.pbf" -o "$work/denmark-two.osh.pbf"
brokkr run pbfhogg -- cat "$work/denmark-two.osh.pbf" -o "$work/denmark-two-indexed.osm.pbf"
brokkr run pbfhogg -- repack "$work/denmark-two-indexed.osm.pbf" \
  --elements-per-blob 997 -o "$work/denmark-two-cut997.osm.pbf"
osmium cat -t relation -f opl "$work/denmark-two.osh.pbf" -o "$work/relations.opl"
```

The original 8,000-record packing split no version pairs. The 997-record
repack split two node and two way pairs. For an over-cap control within
the same file, split `relations.opl` before the second occurrence of
each of IDs 26863, 108676, 108689, 108691, 148152, 309907, 394576 and
721738, in that order. Encode each of the nine pieces with
`osmium cat -F opl -f pbf,history`. Replace the repack's relation frames
with those pieces' `OSMData` frames in order, keeping the repack's header,
node frames and way frames. Copy complete PBF frames using the four-byte
big-endian header length and the `BlobHeader` payload size. The repack's
first relation frame is the first frame with kind 2 in indexdata. This
makes `denmark-history-cuts.osh.pbf`. Reindex the assembled file and
register it under Denmark.

```sh
brokkr run pbfhogg -- cat --reindex "$work/denmark-history-cuts.osh.pbf" \
  -o "$work/denmark-history-cuts-indexed.osm.pbf"
brokkr run pbfhogg -- check --index "$work/denmark-history-cuts-indexed.osm.pbf"
brokkr run --with pbfhogg pbfhogg-datasets -- promote denmark \
  "$work/denmark-history-cuts-indexed.osm.pbf" --producer cat --as-snapshot history-cuts
```

The 535,266,118-byte file declares `HistoricalInformation` and
`Sort.Type_then_ID`. All 66,520 index and tag claims passed `check --index`.
`osmium fileinfo -e` confirmed ordered objects and repeated IDs. The
complete `osmium cat -f opl` stream matched the original two-state file
by SHA-256 (`969dbb923ae548b898ccfe32b83b17a7059fb5ea2cc4f16619378b4b49a90712`).

Counting closed-range components from the checked index claims gives
the following distribution. The node filter for box `10,54.9,12.8,56.9`
keeps 46,137 of the 59,060 node blobs, including both overlapping pairs.
The five-strip multi case covers the same box.

| Kind | Full-file components, length:count | Scheduled components, length:count | Eight-blob cap |
|---|---|---|---|
| Nodes | 1:59056, 2:2 | 1:46133, 2:2 | fused |
| Ways | 1:7442, 2:2 | 1:7442, 2:2 | fused |
| Relations | 1:5, 9:1 | 1:5, 9:1 | classify and write |

The existing bench passed both binding dry runs. For single-region timing,
run one iteration per cell, interleaving the current cap with a temporary
one-blob cap on the same revision. The latter sends every kind with an
overlap back to the former classify/write schedule.

```sh
brokkr bench --dry-run region-extract --dataset denmark --snapshot history-cuts \
  --variant indexed --strategy simple --bbox=10,54.9,12.8,56.9
brokkr bench --iterations 1 --commit HEAD region-extract --dataset denmark \
  --snapshot history-cuts --variant indexed --strategy simple --bbox=10,54.9,12.8,56.9
```

Omit `--commit HEAD` for the cap-1 working-tree control. The table lists
child times, in run order, with classify and write spans summed for kinds
that used both passes.

| Cap | Wall (ms) | Nodes (ms) | Ways (ms) | Relations (ms) | Run |
|---|---:|---:|---:|---:|---|
| 8 | 642.6 | 342 | 168 | 33 | `2adb89b3811a41da97c1e931c65edf11` |
| 1 | 723.6 | 375 | 187 | 16 | `ddf3badc9f744dffb629e1b03644a1f1` |
| 8 | 583.5 | 300 | 167 | 15 | `81c7fda751bc4a579f973446eba1e37a` |
| 1 | 714.8 | 361 | 187 | 14 | `196dd65008fa44a5ad591ed992ad1d4e` |

The existing cap saved 11.2% and 18.4% wall. Both node and way spans
were faster in both pairs. Single-region writer completion after the
relation phase also varied (47-57 ms at cap 8 and 101-105 ms at cap 1)
and contributes to the wall difference. Peak sampled anonymous RSS
was about 1.3 GiB in both arms. The index audit and phase markers agree
on the node and way fusion and the relation fallback. Re-running the
same `extract --simple --bbox=10,54.9,12.8,56.9` with `brokkr run` on
both builds produced byte-identical 271,066,556-byte files. The fixture
closes the measurement gap and leaves the production cap at eight.
[Five-strip timings](multi-extract.md#denmark-history-version-cuts-bygg-2026-11-29-8623a96d).

### Fused kind passes for sorted simple extract (bygg, 2026-11-24, variant uncommitted against `ac9b331b`)

Each kind's classify pool and write pool replaced by one pool that decodes
each blob once (selection walk, exact claim tally, emission walk on the same
block). `region-extract --dataset planet --strategy simple
--bbox=-25,34,45,72`, `--iterations 1`, interleaved variant first, baseline
built with `--commit ac9b331b`; no fstrim before the suite. Verdict: about
9 % faster, sign consistent in both pairs; landed. Peak anon unchanged
within the run-to-run band (node phase 2.38 GB against 2.24/2.33 GB).

| Span | baseline | variant |
|------|----------|---------|
| wall | 108.99 s (`71e0d208`), 107.99 s (`59f84ae9`) | 100.13 s (`bba8ee98`), 98.33 s (`2d84567e`) |
| nodes (`SIMPLE_NODE_CLASSIFY` + `_WRITE` / `SIMPLE_NODE_FUSED`) | 16.07 + 50.13 s | 60.30 s |
| ways (`SIMPLE_WAY_CLASSIFY` + `_WRITE` / `SIMPLE_WAY_FUSED`) | 7.54 + 27.65 s | 31.60 s |
| relations | 0.30 + 0.88 s | 0.98 s |

Per-kind numbers are the `71e0d208` and `2d84567e` pair. The saving is
smaller than the removed classify spans: the fused selection walk over the
decoded block costs most of what the scanner classify cost, and what goes
is the second pread and decompression.

### Unsorted simple extract: kind skips and worker decode (bygg, 2026-11-25, variant uncommitted against `e48ff097`)

The unsorted fallback (`extract_simple_two_pass`) used to decode every
indexed blob in each of its three classify sweeps and again, on the calling
thread, in its write pass. Variant: each classify sweep decodes only the
blobs claiming its kind; the write pass skips bbox-missed node blobs and
blobs of a kind with an empty selection, and its workers decompress and
decode the batch. No planet, europe or germany unsorted input is
registered, so the cells are Denmark's `unsorted` snapshot (a
`degrade --unsort` of Denmark). `region-extract --dataset denmark
--snapshot unsorted --strategy simple`, `--iterations 1`, interleaved,
baseline built with `--commit HEAD`. Output bytes (34,979,366) and summary
identical. Verdict: about 2.2x faster, both pairs; landed. The sorted route
is untouched.

| Span | baseline | variant |
|------|----------|---------|
| wall | 7.3 s (`3ca42ef5`), 7.4 s (`be7dd1e2`) | 3.3 s (`1f9b787d`), 3.3 s (`1b6ffa5d`) |
| `SIMPLE_UNSORTED_PASS1` | 5.43 s | 2.86 s |
| `SIMPLE_UNSORTED_PASS2` | 1.93 s | 0.39 s |

Per-span numbers are the `be7dd1e2` and `1b6ffa5d` pair.

At the time of these cells, complete-ways and smart pass 1
(`collect_pass1_generic`) ran three-phase parallel pread classification
(nodes, then ways, then relations) on sorted input only; unsorted input kept
three sequential `BlobReader` sweeps until the change recorded in "Unsorted
extract on the sorted route's phases" above.

### Coordinates converted exactly on every route (bygg, 2026-11-19, variant uncommitted against `364e45e6`)

The change that made every extract classifier and writer refuse a node
coordinate that does not fit an `i32` decimicrodegree: the columnar decode
tracks the minimum and maximum cumulative value of each axis per dense
group and scales only those two exactly, the element routes and writers
call the checked accessors. `region-extract --dataset planet --strategy
smart` (columnar node classify plus every writer), `--iterations 1`,
interleaved, after `sudo fstrim -av`, baseline built with `--commit HEAD`.
Verdict: neutral.

| Span | baseline | variant |
|------|----------|---------|
| wall | 81.16 s (`db699244`), 74.73 s (`572388d3`) | 75.29 s (`48843705`), 79.06 s (`6f2b0e81`) |
| `PASS1_NODE_CLASSIFY` | 12.41 s, 12.52 s | 12.60 s, 12.58 s |
| `SMART_PASS3_WRITE` | 39.50 s, 39.64 s | 39.49 s, 39.57 s |

The wall spread is `SMART_PASS1_SCHEDULE_SCAN` (0.1 to 7.1 s across the four
cells, header walk under page-cache state), code this change does not touch.
Node classify is about 1 % slower on the medians, under the noise floor;
the write pass is unchanged. Multi-extract's all-bbox route runs the same
columnar decode and was not measured separately.

### Negative IDs selected exactly (bygg, 2026-11-18, against `c79e6cfd`)

The change that deleted extract's `id >= 0` insertion guards and keyed
multi-extract's region membership by the ID's two's-complement bits, so
negatives are members. Positive input reaches no new code: the guards were
one branch per insertion, and membership's `split` lost its sign check.
`region-extract`, `--iterations 1`, interleaved, variant uncommitted (dirty)
against the baseline built with `--commit c79e6cfd`; no trim before the
suite. Verdict: neutral on both cells.

| Cell | baseline | variant |
|------|----------|---------|
| japan, `--mode multi --strategy simple` (5 strips) | 1964 ms (`8fe4daa8`), 1966 ms (`06548c61`); first cell 2352 ms cold (`1d1c3b03`) | 1937 ms (`6629190d`), 1930 ms (`1a888b66`), 1915 ms (`ce916c08`) |
| germany, single `--strategy smart` | 3951 ms (`856e3f67`), 3929 ms (`133ce870`) | 3955 ms (`ffeefacb`), 3932 ms (`5cc40d31`) |

Japan multi is 1.7 % faster on the medians, under the noise floor; Germany
smart is unchanged.

### Parent relations, integer bbox edges and plain nodes (bygg, 2026-11-03, against `4a3ba718`)

The change that brought extract's membership to osmium's: complete-ways and
smart close the relation set over parent relations (member-to-parent edges
collected in the relation classify phase, sorted, walked from the matched
set), every bbox membership test compares integers against one quantized box
(simple's node classify included, where the f64 product comparison ran per
node), and the sorted columnar classifier also walks plain Node messages.
Planet, Europe box `-25.0,34.0,45.0,72.0`, `--bench 1` main-tree cells,
interleaved, after `fstrim`; baseline = `4a3ba718` stored, variant = the same
tree with the change, `--force`:

| Strategy | baseline | variant | baseline peak | variant peak |
|----------|----------|---------|---------------|--------------|
| smart | 132.99 s (`d6c01405`), 132.56 s (`a49fcc12`) | 133.15 s (`dea99869`), 132.42 s (`39c9957b`) | 8.14 / 8.11 GB | 8.10 / 8.13 GB |
| complete | 118.90 s (`f7cb91a2`) | 119.05 s (`ccaa5096`) | 4.92 GB | 4.93 GB |
| simple | 108.37 s (`01fcae89`) | 108.15 s (`0a37fc61`) | - | - |

All within noise. The parent closure (`PASS1_RELATION_PARENTS`) is 209 ms
over 1 042 815 edges and adds 78 408 relations; the relation classify phase
that collects the edges stays at 0.94 s. Variant UUIDs are dirty sidecar
rows (`brokkr sidecar <uuid>`), not `results` rows.

### Polygon membership on osmium's banded integer test (bygg, 2026-11-03, against `c4ed2ad8`)

The polygon predicate moved from an f64 ray cast over every vertex per node
to osmium's integer test over the segments of the node's latitude band.
brokkr runs extract and multi-extract with bbox regions only, so these are
direct runs of the two release binaries, interleaved, wall clock, not stored
cells; bbox extracts do not reach the changed code. Boundaries exported by
`osmium export` from the same input:

| Input, region (vertices), strategy | `c4ed2ad8` | variant |
|------------------------------------|------------|---------|
| denmark-20260220, Aarhus Kommune (9694), simple, 4 pairs | 1.26 s median (1.26 to 1.28) | 0.35 s median (0.35 to 0.36) |
| germany-20260224, Berlin (6017), complete, 2 pairs | 5.70 s warm, 11.10 s cold first run | 3.28 s, 3.31 s |

Prepared segments and bands are built once per region; the per-node cost is
the band's segments instead of every vertex, so the gain grows with the
polygon's vertex count.

### ID sets that hold only what the writer does not already have (bygg, 2026-11-08, against `0973c352`)

complete and smart keep the node refs of matched ways only where they are
outside the region set (the writer includes the union and tests the region
set first, so a ref in both bought nothing); smart's relation-driven extras
skip matched ways and already-included nodes, and its pass-1 relation
classify sends member IDs per blob instead of accumulating an `IdSet` per
worker. Planet (`planet-20260223-reindexed`), Europe box
`-25,34,45,72`, `--bench 1` main-tree cells; baseline = `0973c352` stored,
variant = the uncommitted change, `--force` (dirty sidecar rows):

| Strategy | baseline wall | variant wall | baseline peak anon | variant peak anon |
|----------|---------------|--------------|--------------------|-------------------|
| complete | 116.98 s (`80089cbc`) | 116.14 s (`8c487309`) | 4.44 GB | 2.76 GB |
| smart | 129.21 s (`05bbc210`) | 128.73 s (`15c17254`) | 8.06 GB | 2.87 GB |
| simple, node set dropped before the way write | 106.81 s (`38954d07`) | 107.51 s (`6d5424f1`) | 2.57 GB | 2.60 GB |

complete's way classify fell from 16.1 s to 12.5 s (it sets far fewer IDs).
smart's 8 GB was the relation classify phase: 32 workers each promoting
dense chunks for dispersed member IDs; per-blob send removes it, and the
phase falls from 0.85 s to 0.36 s. The simple row is a refusal: moving the
relation classify ahead of the way write so the node set could be dropped
there freed live memory but moved no peak, since the freed chunks stay in
the arenas and the way write's worker-side buffers do not reuse them; it was
not landed (the reason sits at the site in `simple.rs`).

### Ways written under the input's coordinate policy (2026-11-25, bygg)

Every way writer now goes through `owned::WayScratch` under a
`WayCoords` policy read from the input header, keeping inline coordinates
on a `LocationsOnWays` input. On the plain indexed planet it adds one
branch per written way. Matched `--iterations 1` cells of
`region-extract --strategy simple`, interleaved, baseline at `c3cb52a5`
against the uncommitted change on top of it:

| Pair | c3cb52a5 | change |
|---|---|---|
| 1 | 50.6 s (`6b11d894`, first after the build, cold) | 43.8 s (`d23c33a5`) |
| 2 | 44.0 s (`d63d9160`) | 43.5 s (`44dfea5c`) |

Verdict: no cost on undeclared input. A declared input's coordinate cost
was not measured: no planet cell of extract on `altw` exists yet.

### Multi-extract destination queues and tail packing (bygg, `b4e65632`)

The prototype used per-destination ordered queues with up to four shared
output workers under a 64 MiB payload budget. It packed small rebuilt tails
across input blobs, moving rebuilt block boundaries while preserving element
content and order. The CLI and verifier contracts leave those boundaries open.

Planet `region-extract --mode multi` on bygg, with `--iterations 1`
interleaved and one fstrim at the head of the planet suite. The simple workload
used five strips. The rows are in run order.

| Strategy | Arm on bygg | Wall | Run |
|---|---|---:|---|
| simple | A, HEAD `b4e65632` | 52.8 s | `36c1d7f4` |
| simple | B, working tree on `b4e65632` | 51.7 s | `852cd896` |
| simple | A, HEAD `b4e65632` | 52.7 s | `bdbfde95` |
| simple | B, working tree on `b4e65632` | 51.9 s | `360765da` |
| `--strategy complete` | A, HEAD `b4e65632` | 1m11s | `3792acc1` |
| `--strategy complete` | B, working tree on `b4e65632` | 1m08s | `ed9cad87` |

The prototype stayed out of production. On bygg, B versus A at `b4e65632`
was about 2 % faster for simple, within noise, and about 4 % faster in
the single complete pair. Those results did not justify the byte-layout
change on this workload. The current port below measures the queues
and packing separately.

### Multi-extract output re-judgment (bygg, 2026-11-29, against `1d2bed18`)

The port kept the whole-node-frame reuse added in `4da96e8f`. Retained
frames enter each destination at their existing schedule positions and
fence any pending tail pack for that destination, as do raw copies and
other already-framed blocks. The baseline is A (`--commit HEAD`).
B runs the 64 MiB shared queue with up to four output workers and the
original block cuts. C packs tails at the synchronous writers. D combines
that packing with the queues. A pack has the builder's 8,000-element cap
and a 256 KiB limit on input fragment payload.

```sh
brokkr bench --iterations 1 region-extract --dataset germany --variant indexed \
  --mode multi --regions 5 --strategy simple
brokkr bench --iterations 1 region-extract --dataset germany --variant indexed \
  --mode multi --regions 5 --strategy complete
```

The benchmark divides the configured Berlin box into five longitude
strips. Wall is the CLI child time. Write is the sum of the three
`MULTI_*_FUSED` spans for simple or `MULTI_DEP_WRITE` for complete-ways.
The first simple A ran after the baseline build. For subsequent Germany
runs the 4,748,739,680-byte input was read sequentially before the cell
and `fincore` confirmed full residency. Two A cells waited behind another
project's check after that warmup. The sidecar records cold scans in both,
so the first three simple pairs are retained here outside the matched
comparison. The four remaining pairs had zero sampled process disk reads.

#### Destination queues

| Strategy | Arm | Run | Wall (ms) | Schedule (ms) | Write (ms) | Sampled read (KiB) |
|---|---|---|---:|---:|---:|---:|
| Simple | A1 | `b4c0eab3` | 2876.540 | 390 | 2408 | 680,684 |
| Simple | B1 | `b4364261` | 2490.939 | 33 | 2365 | 0 |
| Simple | A2 | `b5bdea20` | 3789.681 | 1235 | 2463 | 3,771,044 |
| Simple | B2 | `1c8b3144` | 2486.075 | 34 | 2366 | 0 |
| Simple | A3 | `28c65003` | 3659.859 | 1131 | 2453 | 3,953,160 |
| Simple | B3 | `d4585ac5` | 2491.326 | 31 | 2371 | 0 |
| Simple | A4 | `028555a6` | 2512.259 | 31 | 2361 | 0 |
| Simple | B4 | `791f39e3` | 2484.976 | 32 | 2364 | 0 |
| Complete | A1 | `023fd7b9` | 2819.614 | 33 | 978 | 0 |
| Complete | B1 | `7ba90099` | 2860.414 | 33 | 1025 | 0 |
| Complete | B2 | `c87e2150` | 2812.707 | 32 | 988 | 0 |
| Complete | A2 | `3dad58fd` | 2849.746 | 33 | 1014 | 0 |
| Simple | B5 | `a1dbd62d` | 2490.608 | 31 | 2372 | 0 |
| Simple | A5 | `4ffd67b7` | 2494.142 | 32 | 2354 | 0 |

In the warm simple pairs B saved 27.3 and 3.5 ms of wall. The fused
spans grew by 3 and 18 ms. The wall differences occur after those
spans, where the port also moves work across the end marker. Complete
wall changed by +40.8 and -37.0 ms, and its write span changed by +47
and -26 ms. Mean device write wait moved in the same direction as
complete's wall in each pair (0.17 to 0.36 ms and 0.26 to 0.19 ms).
The summed writer handoff time also grew in all four warm pairs.

All A and B output sizes matched per destination. Totals were 215,783,423 B
for simple and 217,613,871 B for complete. Every complete arm reused
36,939 source blobs. The queue reached 2.54 to 4.16 MB of charged
payload, with zero budget waits. Peak anonymous RSS in warm cells was
396 to 400 MiB (simple A), 395 to 406 MiB (simple B), 469 to 505 MiB
(complete A) and 494 to 532 MiB (complete B).

#### Synchronous tail packing

The synchronous packer holds one open pack per destination. It flushes
packs under the same aggregate payload cap and re-decodes and rebuilds
multi-fragment packs on the ordered consumer. It keeps a single
fragment's original encoding.

| Strategy | Arm | Run | Wall (ms) | Schedule (ms) | Write (ms) | Output bytes |
|---|---|---|---:|---:|---:|---:|
| Simple | A5 | `4ffd67b7` | 2494.142 | 32 | 2354 | 215,783,423 |
| Simple | C1 | `b19dfbd4` | 5002.849 | 32 | 4892 | 139,265,810 |
| Complete | A3 | `4cd220cc` | 2865.078 | 32 | 1026 | 217,613,871 |
| Complete | C1 | `da5b3533` | 5012.101 | 33 | 3182 | 180,224,960 |

Packing cut output 35.5% for simple and 17.2% for complete while
increasing wall 100.6% and 74.9%. Neither pair recorded sampled process
disk reads. Compression time fell from 4.84 to 2.43 worker-s for simple
and from 5.70 to 4.60 worker-s for complete. The larger fused and write
spans show the cost of decoding and rebuilding the packed tails in
series. The complete arms again reused the same 36,939 source blobs.

#### Tail packing on the destination queues

| Strategy | Arm | Run | Wall (ms) | Schedule (ms) | Write (ms) | Output bytes |
|---|---|---|---:|---:|---:|---:|
| Simple | A6, cold | `34d1d8d5` | 3770.803 | 1240 | 2452 | 215,783,423 |
| Simple | D1 | `700403af` | 2730.469 | 33 | 2297 | 139,265,810 |
| Simple | A7 | `961e4079` | 2487.112 | 33 | 2362 | 215,783,423 |
| Complete | D1 | `72715b32` | 3424.087 | 34 | 1569 | 194,284,371 |
| Complete | A4 | `024f31d0` | 2824.647 | 34 | 965 | 217,613,871 |

Simple A6 followed another lock wait and read 3,785,948 KiB. The two
warm pairs recorded zero sampled reads. Simple D cut 65 ms from the
fused spans, then spent 383 ms between the relation span and publication
versus 78 ms at HEAD. The drain consumed the saving and wall grew 9.8%.
Output shrank 35.5%, the same size as in C. Charged output held up to
62.0 MiB with zero budget waits.

Complete D kept reusing 36,939 source blobs. Its queue reached 64 MiB
and the producer waited 584 ms for byte credit, within a write span
that grew by 604 ms. Wall grew 21.2%. Output shrank 10.7%. Flushing
open packs to release credit also left D with 14,059,411 more bytes than
the synchronous packer's output. Peak anonymous RSS increased from
398 to 423 MiB (simple) and 484 to 577 MiB (complete).

All Germany cells in each strategy reported identical element summaries
per destination.

#### Cold-cache planet with five Berlin strips

The same bench commands used `--dataset planet` and the same configured
Berlin box. Before each cell, `dd iflag=nocache count=0` evicted the
92,010,514,804-byte indexed input and `fincore` reported zero resident
pages. The table follows run order. Read is sampled process disk reads.

| Strategy | Arm | Run | Wall (s) | Schedule (s) | Write (s) | Read (GiB) | Output bytes |
|---|---|---|---:|---:|---:|---:|---:|
| Simple | A1 | `a9f52746` | 46.335 | 7.061 | 39.227 | 85.28 | 245,578,613 |
| Simple | D1 | `e5b28ab0` | 46.244 | 7.069 | 39.127 | 85.51 | 160,769,976 |
| Complete | D1 | `dd66ece9` | 49.996 | 7.069 | 15.490 | 131.60 | 195,702,155 |
| Complete | A1 | `77c454b0` | 50.062 | 7.070 | 15.613 | 131.84 | 247,751,885 |
| Simple | D2 | `1df16653` | 46.376 | 7.067 | 39.262 | 85.47 | 160,769,976 |
| Simple | A2 | `f5e3a37c` | 46.212 | 6.457 | 39.708 | 85.47 | 245,578,613 |
| Complete | A2 | `b00e94ae` | 49.713 | 6.476 | 15.589 | 132.42 | 247,751,885 |
| Complete | D2 | `dbb1501b` | 49.433 | 6.494 | 15.393 | 132.42 | 195,702,155 |

Simple's fused spans shrank by 100 and 446 ms. The first pair saved
92 ms of wall. The reverse pair lost 164 ms because its schedule scan
grew by 610 ms despite the same starting input residency. Simple D2
started with 1.37 GB of dirty host memory versus 8.7 MB in A2, and
mean device write wait was 0.29 and 0.87 ms respectively. Compression
time fell from about 7.00 to 3.84-3.87 worker-s. The ordered consumer
spent 38.8-39.4 s waiting for results in all four cells. Packing saved
84,808,637 B (34.5%) in both pairs.

Complete D saved 66 and 280 ms of wall (0.13% and 0.56%) and 123 and
196 ms in the write span. Both pairs reused 20,098 source blobs in
each arm. Compression fell from 8.14-8.31 to 7.11-7.15 worker-s.
The second pair sampled essentially the same process disk reads
(within 652 KiB) and the same 0.09 ms mean device write wait per
request. Its write phase read 48,245 and 48,191 MiB at 25.8 and 25.9
cores. Together the pairs support a small complete-ways gain with
cold input on this host. The output was 52,049,730 B smaller (21.0%)
in both pairs. All planet D cells had zero waits for output credit
and reached 3.8-5.0 MB of charged payload. Peak anonymous RSS was
834-870 MiB in A and 845-903 MiB in D.

#### Verdict

Keep per-blob framing and the synchronous consumer. The queues alone
add a scheduler with destination ordering, byte credit, worker wakeups
and failure teardown. The warm fused spans grew in both simple pairs,
and the complete-ways write delta changed sign. Packing cuts bytes and compression work. It
also decodes rebuilt blocks again and repeats metadata handling and
element emission. The packed planet complete-ways gain comes with
substantial warm write regressions and the complexity of maintaining
both the scheduler and pack fences for raw and retained frames.
Changed rebuilt block boundaries are permitted by the extract contract.

A separate-device or throttled-destination trial needs evidence of
blocked writes on the shared consumer and a measure of the slow sink's
throughput. Packing without re-decoding rebuilt fragments would also
be a separate trial.

#### Validation

`brokkr check` passed on the full port with 18,413 test executions.
The port's fixtures exercised element parity across rebuilt block cuts,
raw frame positions, cleaned metadata, LocationsOnWays and ordered queue
admission. The indexed Denmark verifier passed for all three strategies
in run `1795974228-78-64a70c5d81f7ed0f`. It confirmed strict order and
per-region element parity with sequential extracts in both the five-strip
and mixed polygon configs. The default launcher lost its plan before the
first extract in run `1795974217-294-28c21db087d2a89b`. The retry used
the Brokkr-built artifact `9a17241bd8b88968866db9abacfc7192` via
`--pbfhogg`.

### Skewed destination output and frame sharing (bygg, 2026-11-29, against `72258dc8`)

The registered workload appends three explicit bboxes to the sixteen
strips of the indexed Denmark base's Copenhagen bbox. The first explicit
bbox covers nearly all of the input. The other two overlap each other and
the strips, with different extents.

```sh
brokkr bench --iterations 1 --commit HEAD region-extract \
  --dataset denmark --variant indexed --mode multi --strategy simple --regions 16 \
  --region-bbox 7.4,54.4,16,58 --region-bbox 12.32,55.55,12.68,55.81 \
  --region-bbox 12.4,55.6,12.72,55.86
```

The same args after `brokkr bench --dry-run` bound successfully. Drop
`--commit HEAD` for the diagnostic worktrees. Run `91a6e704` uses
`--strategy complete` in the same config. The simple baseline
`16febf5f` took 1.401 s. The output census `c11bfe03` took 1.403 s
with timers around per-region framing and exact comparison of nonempty
rebuilt frame batches from the same source blob.

| Destination | File bytes | Rebuilt frames | Frames under 4 KiB |
|---|---:|---:|---:|
| Strip 0 | 2,769,691 | 2,021 | 1,931 |
| Strip 1 | 2,252,470 | 2,041 | 1,954 |
| Strip 2 | 3,437,496 | 2,360 | 2,239 |
| Strip 3 | 3,893,036 | 2,344 | 2,200 |
| Strip 4 | 3,972,684 | 2,633 | 2,498 |
| Strip 5 | 3,914,199 | 2,864 | 2,720 |
| Strip 6 | 3,832,877 | 3,033 | 2,901 |
| Strip 7 | 4,583,897 | 3,263 | 3,107 |
| Strip 8 | 4,620,012 | 3,415 | 3,233 |
| Strip 9 | 5,466,063 | 3,686 | 3,484 |
| Strip 10 | 3,988,799 | 3,027 | 2,885 |
| Strip 11 | 1,886,020 | 1,970 | 1,907 |
| Strip 12 | 1,241,888 | 1,257 | 1,210 |
| Strip 13 | 611,551 | 809 | 793 |
| Strip 14 | 322,245 | 388 | 376 |
| Strip 15 | 39,253 | 50 | 47 |
| Large bbox | 495,777,192 | 7,396 | 0 |
| Overlap 1 | 44,041,858 | 5,829 | 3,562 |
| Overlap 2 | 38,324,353 | 5,732 | 3,717 |

The large bbox produced 79.3% of the 624,975,584 bytes. The census saw
no raw copies in this cell. Of 54,118 rebuilt frames, 40,764 were under
4 KiB and accounted for 37,479,775 bytes (6.0% of output).

#### Independent queue for the large destination

The queue probe kept frame boundaries and handed the large destination
to a dedicated writer with a four-frame queue. The consumer wrote the
other destinations synchronously. The writer drained before each kind
ended. All four cells recorded the same per-file sizes.
Attempt `3b10bfd5` stopped at build before timing because the probe
referenced an absent channel crate. The completed cells used a standard
library synchronous channel.

| Arm | Wall (ms) | Node fused (ms) | Way fused (ms) | Queue wait (ms) | Run |
|---|---:|---:|---:|---:|---|
| A | 1,401.3 | 757 | 374 | - | `16febf5f` |
| Queue | 1,400.8 | 760 | 374 | 22.8 | `95872658` |
| A | 1,408.9 | 757 | 376 | - | `42baaaed` |
| Queue | 1,393.7 | 760 | 374 | 32.9 | `6bde462b` |

The wall savings of 0.0% and 1.1% are within noise. In the clean simple
cells the caller waited 846-861 ms for worker results, synchronous
handoff took 111-115 ms, and sampled anonymous peaks were 651-655 MiB.
The clean complete cell took 1.538 s with 845 ms of result receive wait,
114 ms of writer handoff, and zero result send waits. Keep the common
consumer on this same-device workload. A different device or measured
write throttling remains a separate workload.

#### Identical rebuilt batches

Exact byte comparison found 1,999 duplicate batches within their source
blob. Of those, 1,896 were node batches and 103 were way batches. The two
overlapping bboxes alone matched in 1,002 node batches and 61 way batches.
The duplicate batches held 14,312,877 bytes and 1,932,935 of the
69,752,255 emitted occurrences. Each file still needs its own copy.

Duplicate batches spent 0.308 out of 13.694 summed worker-seconds in
framing. At the measured 30.1 average cores in the node and way phases,
that is about 10 ms of parallel work before finding equivalent selections.
Close framing-only sharing on
this workload. Price any earlier builder reuse with occurrence equality
and selection-discovery cost included.

#### Packing across source blobs

Replayed the simple config through `brokkr run pbfhogg -- extract` with
local output paths and took strips 1 and 9, a medium and the largest
strip. The replay sizes matched the recorded bench sizes. Each strip
ran through `brokkr run pbfhogg -- repack INPUT --elements-per-blob 8000 -o OUTPUT`
with the same default zlib level. `brokkr run pbfhogg -- inspect FILE --get blocks.total`
counted the data blobs and `osmium diff -q INPUT OUTPUT` passed for both.

| Strip | Data blobs before | Data blobs packed | Bytes before | Bytes packed | Reduction |
|---|---:|---:|---:|---:|---:|
| 1 | 2,041 | 21 | 2,252,470 | 1,632,520 | 27.5% |
| 9 | 3,686 | 38 | 5,466,063 | 3,640,694 | 33.4% |

The standalone repack prices attainable size with a full element-cap
pack. The two strips together saved 2.45 MB, or 0.39% of the full
workload. The [inline trial](#multi-extract-output-re-judgment-bygg-2026-11-29-against-1d2bed18)
measured that tradeoff with a shared budget and destination-local frame
fences on five Berlin strips.

### Admission in 32 Berlin strips (bygg, 2026-11-29, `2f6a6b79`)

```sh
brokkr bench --iterations 1 region-extract --dataset germany --variant indexed --mode multi --regions 32 --strategy complete
```

The default Berlin bbox is split into 32 longitude strips. The clean
cell `a4d48228` took 3.657 s, and the temporary byte probe `29dbe09a`
took 3.678 s. Both wrote 297,561,603 bytes across all 32 files, with
individual outputs from 2.45 to 20.24 MB.

| Measure | Clean | With probe |
|---|---:|---:|
| Header and schedule phase | 32 ms | 33 ms |
| Write phase | 1.735 s | 1.720 s |
| Peak anonymous memory | 891 MiB | 878 MiB |
| Caller result receive wait during write pool | 1.382 s | 1.382 s |
| Worker admission and result send waits | 0 | 0 |

At the end of discovery, the initialized scheduling tables and masks
accounted for 12.0 MB. Selected node frames retained across phases held
27.9 MB entering the write pass. During that pass, active inflated
buffers peaked at 64.1 MB of capacity after inflation. Completed
results held at most 23.0 MB of frame capacity from worker completion
through the ordered fold. The largest single completed result was
3.12 MB. The byte peaks need not coincide and exclude idle buffers,
builder scratch and dependency sets.

The caller waited for the pool to produce the next result. The process
averaged 27.1 busy cores across the write phase. The full
23.0 MB of completed result capacity is about 2.5% of the observed
anonymous peak. Tightening result admission has little memory to
recover in this shape and the existing task gate has zero measured
stall cost. Keep the gate. Revisit under a measured larger or skewed
fan-out. All probes were removed.

### Extract

#### PASS1 schedule reuse (commits `d4ea760`, `0b085b1`, 2026-04-10/11)

The parallel_classify_regression investigation discovered that every
header scan running *after* PASS1's parallel allocator work was
redundant - `collect_pass1_generic` already scans the whole file once.
By plumbing `full_way_schedule` and `pass3_blob_schedule` out of
`collect_pass1_generic` via `Pass1Result` and consuming them via
`mem::take` in PASS2/PASS3, smart extract now does ONE file scan instead
of THREE. Europe impact at commit `cadc3e6` vs pre-investigation
`fc17b51`:

| Strategy | Pre-investigation | Post | Δ |
|---|---|---|---|
| smart | 208.2s (`fc17b51`) | **181.4s** | **−13%** (−29% vs mid-investigation `5ca2df9` peak of 254s) |
| complete | 198.0s (`fc17b51`) | **164.9s** | **−17%** |
| simple | 113.1s (`fc17b51`) | **96.3s** | **−15%** |

Complete benefits because `extract_complete_ways` PASS2 now also consumes
`pass3_blob_schedule` via `pread_write_pass_with_schedule`. Simple benefits
from shared instrumentation and scan-path improvements in the same commit
range.

#### Europe simple phase breakdown (commit `b95e5ab`)

- Node classify: 13s, Node write: 11s
- Way classify: 6s, Way write: 40s
- Rel classify: 13s, Rel write: 2s

#### Per-worker accumulation drops single-extract alloc (Japan)

Single-extract Japan alloc, `parallel_classify_phase` per-worker
accumulation (baseline `ec43a8b` -> final `201a4cf`, plantasjen): total
alloc 6.4 GB -> **2.0 GB (-69%)**; `parallel_classify_phase` fell from
5.0 GB (48.8% of churn) out of the top 10. Workers accumulate `Vec<i64>`
across all blobs and send once at scope exit - no per-blob allocation
through the channel.

#### Historical (single-pass simple for sorted input, commit `1fea0b77`)

Impact on simple, as recorded in that commit's message: Denmark -14%
(2625→2277ms), Japan -8% (12,619→11,948ms). Single-pass classification on sorted input
eliminates the second file read. Superseded by the parallel classify +
raw frame passthrough architecture.

---

