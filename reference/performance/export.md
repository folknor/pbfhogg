# export

## Located export with a read path of its own (bygg, 2026-12-26, against `7147bf95`)

The located export no longer runs the join of `add-locations-to-ways`: it builds no
nodes, no way blocks and no PBF header, and looks up only the ways that their tags
choose. The variant is `df98b8d1`, the state of the commit that landed before these
numbers were added to it. `--rounds 6`; Berlin is
`--bbox=13.0,52.3,13.8,52.7 --expression=w/highway`, and the last row is the
ordinary export, which shares the formatter and now checks every way for an ID.

| Command | Base | Variant | Faster in | Paired | Invocation |
|---|---:|---:|---:|---:|---|
| `locate-export --dataset germany --type way --route direct`, Berlin, `name,highway` | 4,699 ms | 2,820 ms | 6 of 6 | -1,857 ms | `6cf8752c` |
| `locate-export --dataset denmark --type way --route direct`, every tagged way | 1,196 ms | 1,117 ms | 5 of 6 | -88 ms | `4384b5c9` |
| `geojson-export --dataset germany --type way`, Berlin | 1,451 ms | 1,444 ms | 4 of 6 | -7 ms | `9195d05b` |

Kept: the gain is in what is not built. The ordinary export is level.

Europe with the Berlin selection, one cell each: the base refused it after 1.1 s,
since the estimate over all nodes was too large for a budget of 26.5 GB
(`683c5573`). The variant counts the nodes of the chosen ways first, needs a table of
6.3 GB for 782 million of them, and takes 26.0 s at a peak of 1.8 GiB of anonymous
memory (`d8635478`). Of this the count took 5.9 s, the relation blobs 0.1 s, the
nodes 6.6 s and the ways 10.9 s.

Before the change landed, with `--iterations 3` from the dirty tree: the Germany row
at 4.1 s (`42edcf5f`) and 2.6 s (`7b075220`). Every way of Germany says nothing: walls of
one arm went from 7.8 s to 56.7 s (`2e0ebe9d`) and the other took 33.7 s to 47.4 s
(`87d9046a`), with the drive's write cache used up.

On Denmark the direct route gives the bytes of the staged one, for the Copenhagen
selection below and for every way with `--metadata`.

## Library entry points in `pbfhogg::geojson` (bygg, 2026-12-26, against `5092e9c8`)

The formatter reads its options from a borrowed request, and the located
export hands its sink the number of missing locations with every blob and
writes to the caller's writer. Germany, `--rounds 6`, the boxed runs with
`--bbox=13.0,52.3,13.8,52.7`. The variant is `2a5d3c7b`, the state of the commit
that landed before these numbers were added to it.

| Export of Germany | Base | Variant | Faster in | Invocation |
|---|---:|---:|---:|---|
| `geojson-export --type node --expression n/amenity=cafe` | 858.6 ms | 852.3 ms | 4 of 6 | `75eb8cc1` |
| `geojson-export`, Berlin box | 3,059 ms | 3,030 ms | 5 of 6 | `2865b6d8` |
| `locate-export --type way --route direct`, Berlin box, `w/highway`, `name,highway` | 4,138 ms | 4,105 ms | 6 of 6 | `756c7053` |

Level: nothing in the change was meant to be faster, and under 1 % is no gain to
claim.

## Tagged judged on the tags it would emit (bygg, 2026-12-09, `ee9e0f61` against `a920b973`)

The tagged test asks whether any tag survives reserved-name suppression
and the `--properties` whitelist, stopping at the first that does, instead
of whether the raw iterator has one. Germany `altw-keep-untagged`,
`geojson-export --bbox 9.0,50.0,11.0,52.0`, `--rounds 4` (invocation
`a0b3bdb5`): base median 3356.5 ms, variant 3351.0 ms, faster in 2 of 4,
median paired difference -0.6 ms. Level, as expected for a test that reads
one tag of a normal element either way.

## Untagged nodes counted, not built (bygg, 2026-12-04, against `1ebe0091`)

Export built every node as an element, computed its exact position, and then skipped
it for having no tags. It now reads the node columns, counts the untagged rows and
builds only the tagged ones. Without a bbox it tests the expressions before the
position.

```sh
brokkr bench --rounds 4 --commit BASE --commit VARIANT geojson-export --dataset germany --type node --expression n/amenity=cafe
brokkr bench --rounds 4 --commit BASE --commit VARIANT geojson-export --dataset germany
```

| Export of Germany (`altw-keep-untagged`, 408 million untagged nodes) | Base | Variant | Faster in | Invocation |
|---|---:|---:|---:|---|
| Cafes only, 30,236 features | 1,162 ms | 851 ms | 4 of 4 | `195ac63c` |
| Every tagged element, earlier variant | 11.8 s | 10.3 s | 2 of 4 | `b6f80bf8` |

The full export says nothing either way: its walls went from 8 to 13 s in both arms as
the drive filled its write cache. The variants are earlier states of the commit that
landed (`32bf0908` and `a6c043d4`), and what followed `32bf0908` is comments and documents.

Earlier steps took the first row to 1,108 ms by only deferring the position (`7beb3178`),
to 976 ms by counting untagged nodes (`7179bf0e`) and to 865 ms by also leaving out
metadata that `--metadata` did not ask for (`0bdc5577`).

## Direct sparse ALTW sink (bygg, 2026-11-29, worktree at `b3c7f14d`)

The route described here is gone: see "Located export with a read path of its own".

`export --type way --resolve-way-locations -o FILE` consumes the ordered
way payloads from the indexed sparse join. The handoff follows the ALTW
splice and block-size checks, so the GeoJSON formatter sees the same
way bytes as in the staged route. Node rebuilds and relation validation
still run. The direct route removes intermediate data framing,
compression, file writes and reads, and inflation. It retains inline
coordinate encoding and export's block validation.

The ordered pool bounds the number of in-flight blocks. Workers cap the
text they queue, and the consumer batches oversized blocks or formats
the pieces of a split one at a time. ALTW validates every way's refs,
including those excluded by export. An export-side data refusal is
retained until the join succeeds, so the join has the same priority as
when the two commands run in sequence. The existing staged output
publishes the GeoJSON only if both the join and export succeed.

For Denmark with the Copenhagen bbox, `w/highway`, and the
`name,highway` whitelist, `cmp` matched all 23,794,374 bytes and the two
export summaries agreed on 91,652 features. SHA-256 was
`e6b2fedf14e7323f23b7b3f8c2666f46ebb8ad916a882a0bf0fb27b999d611e8`.

The eight `locate-export` v2 cells used the same release artifact from
the dirty worktree, in staged/direct/staged/direct order for each
selection. A sequential read warmed the Germany indexed input before
each cell, and `fincore` reported the whole input resident. No trim.
Both selections used GeoJSON sequence without metadata. The Berlin
selector was `--bbox=13.0,52.3,13.8,52.7 --expression=w/highway
--properties=name,highway`. Full Germany used every tagged way and all
tag properties. The historical full cell below included tagged nodes.

```sh
brokkr bench --iterations 1 locate-export --dataset germany --type way --route staged \
  --bbox=13.0,52.3,13.8,52.7 --expression=w/highway --properties=name,highway
brokkr bench --iterations 1 locate-export --dataset germany --type way --route direct \
  --bbox=13.0,52.3,13.8,52.7 --expression=w/highway --properties=name,highway
brokkr bench --iterations 1 locate-export --dataset germany --type way --route staged
brokkr bench --iterations 1 locate-export --dataset germany --type way --route direct
```

| Selection | Pair | Route | Wall (s) | ALTW / export (s) | NVMe writes (GiB) | Peak anon (GiB) | Run |
|---|---:|---|---:|---:|---:|---:|---|
| Berlin | 1 | Staged | 8.875 | 7.308 / 1.566 | 5.25 | 6.92 | `c0c71d2668344d78ab093dd60af97c8d` |
| Berlin | 1 | Direct | 4.225 | - | 0.14 | 6.58 | `08105ea98ed8460c92fa6467861acadd` |
| Berlin | 2 | Staged | 9.154 | 7.361 / 1.792 | 5.25 | 6.92 | `434f9ffa37ea45fa9ab87610afcf2576` |
| Berlin | 2 | Direct | 4.273 | - | 0.36 | 6.58 | `6034e2adfed5436cb3d8755ce36c2ea8` |
| Full Germany | 1 | Staged | 13.352 | 7.344 / 6.006 | 31.01 | 6.92 | `79d89dc0e8b048bd8c74d7de74300b6f` |
| Full Germany | 1 | Direct | 8.719 | - | 24.34 | 6.87 | `cacd1ee494dd4dae9e09bb299c7db0fa` |
| Full Germany | 2 | Staged | 13.923 | 7.351 / 6.571 | 29.45 | 6.92 | `81946afacabe499c8aec7c79b7fb47a5` |
| Full Germany | 2 | Direct | 12.748 | - | 24.68 | 6.97 | `267e9a6b275a40d1b02c8d74b1266171` |

NVMe writes are device-wide through the post-block sample and include
filesystem traffic. Every staged cell wrote a 5,485,790,670-byte
intermediate. Berlin emitted 590,648 features and 147,030,601 bytes in
each arm. Full Germany emitted 69,091,547 features and 26,126,618,240
bytes in each arm. The full staged export children sampled 1.38 and
2.63 GB of device reads. The full direct children sampled zero device
reads.

Keep the direct sink. Berlin wall fell 52-53%, with the way pass and
formatting together taking about 2.48 s on both runs. The full direct
cells saved 35% and 8%. Their 4.03 s spread came with higher device
write wait (5.99 to 18.75 ms per request). The node pass stayed near
1.34 s. In the way pass, consumer time writing rose from 5.38 to
8.55 s and the longest worker send stall rose from 36 ms to 3.23 s.
The interval from way-pass completion to publication start grew from
1.08 to 2.10 s. Full-output wall is sensitive to sustained device
writes, and these cells do not isolate the device state. The repeatable
Berlin gain and the removal of intermediate reads and writes support
keeping the slice.

## Joined ALTW and export baseline (bygg, 2026-11-29, `861a8dc3`)

`locate-export` binds an unlocated indexed PBF, runs `add-locations-to-ways`,
then passes the resulting PBF to `export`. Its result is the whole block
wall. The ALTW and export child walls are stored separately, and the
record carries the intermediate and final file sizes. The files and the
join scratch are iteration-owned. Both unlocated indexed bases declared
`Sort.Type_then_ID`.

The cells used sparse ALTW and the default intermediate compression.
The full export used GeoJSON sequence with every tagged node and way and
all tag properties. The selective export used the city box, only ways
matching `w/highway`, and the `name,highway` property whitelist. Metadata
was off in both. Before each run a sequential read of the indexed base
into `/dev/null` populated the page cache.

```sh
brokkr bench --iterations 1 locate-export --dataset denmark --variant indexed \
  --type way --bbox=12.4,55.6,12.7,55.8 --expression=w/highway --properties=name,highway
brokkr bench --iterations 1 locate-export --dataset denmark --variant indexed
brokkr bench --iterations 1 locate-export --dataset germany --variant indexed \
  --type way --bbox=13.0,52.3,13.8,52.7 --expression=w/highway --properties=name,highway
brokkr bench --iterations 1 --hotpath locate-export --dataset germany --variant indexed \
  --type way --bbox=13.0,52.3,13.8,52.7 --expression=w/highway --properties=name,highway
brokkr bench --iterations 1 locate-export --dataset germany --variant indexed
brokkr results 61c894dc --top 25
brokkr sidecar e80c5ce3 --child 0 --durations
brokkr sidecar d74115ef --child 1 --samples --fields t,rd,wr,anon
```

The device column is the NVMe write delta sampled inside the whole block.
It includes filesystem traffic and depends on when buffered writeback
reaches the device. The two file columns are exact logical lengths.

| Dataset and selection | Block (s) | ALTW / export (s) | Located PBF (GB) | GeoJSON (GB) | Device writes (GB) | Run |
|---|---:|---:|---:|---:|---:|---|
| Denmark, Copenhagen | 1.093 | 0.929 / 0.163 | 0.523 | 0.024 | 0.529 | `957a2daba159459b80817abb5f9d38fc` |
| Denmark, full | 2.325 | 0.927 / 1.396 | 0.523 | 3.510 | 3.948 | `21920b9e2bc042ff80649702a68ad70b` |
| Germany, Berlin | 9.392 | 7.632 / 1.760 | 5.486 | 0.147 | 5.497 | `e80c5ce3474e4ce68e53a242b0060bed` |
| Germany, Berlin hotpath | 9.350 | 7.615 / 1.734 | 5.486 | 0.147 | 5.579 | `61c894dc0bd04c61bb99871bfb81ab77` |
| Germany, full | 14.973 | 7.575 / 7.396 | 5.486 | 30.872 | 36.103 | `d74115efd65c4a56be30b949df956756` |

The PBF is the same size in every selection of a dataset. On Berlin the
ALTW child charged 5.486 GB of writes and the export sampled only 4 KiB of
disk reads. Full Germany's export charged 30.872 GB of writes and sampled
3.485 GB of reads, consistent with a larger export contending with the
cached intermediate. Peak sampled anonymous RSS in the Germany baseline
was 6.91-6.92 GiB for ALTW, 98 MiB for Berlin export and 266 MiB for full
export. The ALTW node and way marker spans on Berlin were 1.691 and
5.575 s, respectively.

The Berlin profile measured 172.78 worker-seconds in 62,316
`frame_blob_into` calls across the PBF writer, including compression.
`reframe_way_blob_with_locations` took 87.83 worker-seconds, including
coordinate lookup that a direct sink still needs. Export inflated the
8,696 way frames in 13.72 worker-seconds and validated them in 9.74
worker-seconds. The ALTW writer flush took 448 ms. Worker sums overlap
each other and the writer waits. They price individual scopes without
predicting a wall saving.

Both selections passed `brokkr bench --dry-run` on both datasets and
the bench's `brokkr bench --test` contracts passed. `brokkr check`
passed the seven tier-1 sweeps. Outside the bench,
the Copenhagen selectors produced 91,652 byte-identical features from
the staged PBF and the registered `altw-keep-untagged` variant.

Keep the staged bench and defer a direct sink. The selective case has a
37-times-larger intermediate than final output, and even a cached reread
pays inflation and another validation pass. Begin with ways-only export
on sorted indexed sparse input, using the existing exporter for geometry
and properties. A comparable route needs the same missing-coordinate
refusals, invalid-geometry accounting, and ordered output, with bounded
state while the output writer is busy. Use identical selection and
properties against this baseline when that route exists. Full Germany
still has about 31 GB of final output to write.

### Selective Denmark profile at HEAD (bygg, 2026-11-29, `29ff24a1`)

```sh
brokkr bench --iterations 1 --hotpath locate-export --dataset denmark --variant indexed --type way --bbox=12.4,55.6,12.7,55.8 --expression=w/highway --properties=name,highway
```

Cell `c4b50dfc` took 1.005 s total: 838.6 ms in sparse ALTW and
164.6 ms in export. It wrote a 523,430,109-byte intermediate and
23,794,374 bytes of GeoJSON sequence for 91,652 ways. The target
sampled zero device reads during the export command. The ALTW profile
recorded 17.23 worker-seconds in framing, including compression, and
9.18 in the way reframe including lookup. Export inflated all 828 way
blobs in 1.22 worker-seconds and validated them in 838 ms summed time.
Denmark shows the materialization cost without a larger input. There is
no GeoParquet measurement here.

Defer the shared join adapter. Start on the indexed sparse way pass and
feed an ordered resolved-way stream to the existing GeoJSON formatter.
Run the selector and bbox over the same geometry and preserve missing
references on every way, including one the selector would discard. Keep
invalid-geometry counts, exact properties, output failure and atomic
publication. The first artifact should match the staged Copenhagen output
before any change to the file format or the external join.

## Escaped string cache and the fused way walk (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Each string-table entry is escaped at most once per block, and a way's
refs and locations are read in one walk. Germany `geojson-export`
(geojsonseq, no bbox), `--iterations 1` interleaved: `1361533e` 8.9 s
`270b27e9`, 8.8 s `7a336892`; `da1f1a55` 8.9 s `ab486fc9`, 8.7 s
`2a9859b2`. Neutral: the ordered consumer's write path bounds the run, as
expected. With `--bbox 9.0,50.0,11.0,52.0` (the fused walk's case):
`1361533e` 3.7 s `55540878`, 3.6 s `7b5d1e73`; `6808a7c1` 3.5 s
`1348b818`, 3.6 s `6fef7137`. Neutral.

`pbfhogg export` to GeoJSON, measured with the `geojson-export` script bench
(output to an iteration-owned file on scratch). All cells below: host bygg
(16c/32t, 30 GB, one NVMe for data, scratch and target), default
`geojsonseq`, every kind, no metadata, `--iterations 1`.

## Current baselines

Workers format, ordered consumer writes (variant measured uncommitted against
`7ddcd4b6`; it landed as the commit that adds this file).

| Dataset (variant) | Baseline `7ddcd4b6` | Variant | Output | Peak RSS |
|-------------------|---------------------|---------|--------|----------|
| denmark (altw-keep-untagged) | 20.7 s (`1e43b678`) | 1.6 s (8 KiB output buffer) | 4.4 GB | - |
| germany (altw-keep-untagged) | 187 s (`38195b60`) | 10.8 s (8 KiB buffer, `b7b8f65d`), 8.7 s (256 KiB buffer, `7fbff77d`) | 30.9 GB | 269 MB |
| planet (altw) | over 21 min, stopped (see below) | 300 s (`826dc283`) | 523 GB | 791 MB |

The planet baseline cell was stopped by hand after 21 min 25 s, when it had
read 37.4 GB of the 88 GB input on one core (`brokkr lock` reading), so
its full wall is not recorded; at that rate it is about 50 minutes, and 21
minutes is a hard lower bound, over four times the variant.

Phase split of the planet variant (`brokkr sidecar 826dc283`): 6.5 cores on
average, 523 GB written at 1.7 GB/s mean against a peak Dirty of 5.6 GB and
a 20 ms mean write wait, so the run is bound by the drive's sustained write
rate, not by formatting; on germany, whose 31 GB output fits the drive's
fast write window, the same build averages 18 cores at 3.5 GB/s. No planet
block reached the worker's chunk cap (`export_oversize_blocks` 0).

The output buffer: the library's staged text output (`OutputWriter`) wrote
through an 8 KiB `BufWriter`, 3.9 million write calls for germany's 31 GB on
the one consumer thread. 256 KiB (`IO_BUF_BYTES`) took germany from 10.8 s
to 8.7 s.

Output bytes are identical to the baseline's (`cmp`, denmark, sequence with
`--metadata`, and a FeatureCollection of `--type way` with an expression).

## History

None before this file: export had no bench until `geojson-export`.
