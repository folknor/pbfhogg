# Performance

## Read throughput

Count all 59M elements in Denmark extract (461 MB), best of 3 runs, fat LTO, on plantasjen at commit `90df51f`:

| Tool | Mode | Time | Notes |
|------|------|------|-------|
| **pbfhogg** | parallel | **0.31s** | `par_map_reduce` on all cores |
| osmpbf 0.3 | parallel | 0.53s | upstream crate, same API |
| **pbfhogg** | pipelined | **1.3s** | `for_each_pipelined`, preserves file order |
| Planetiler 0.10 | parallel | 2.0s | Java, `OsmInputFile` + thread pool |
| **pbfhogg** | sequential | 2.8s | `for_each` |
| **pbfhogg** | blobreader | 2.9s | `BlobReader` sequential decode |
| osmpbf 0.3 | sequential | 5.6s | upstream `for_each` |
| osmium 1.19 | cat to opl | 5.7s | `osmium cat -f opl -o /dev/null` |
| Planetiler 0.10 | sequential | 8.7s | Java, `OsmInputFile` single-threaded |

Of the pbfhogg modes measured here, `par_map_reduce`, which gives no order, was the fastest, and `for_each_pipelined` the fastest that keeps file order. `for_each_block_pipelined` and `into_blocks_pipelined` were not measured.

## Write throughput

Decode all 59M elements then write through `BlockBuilder` + `PbfWriter` to `/dev/null`, on plantasjen at commit `def80d9`:

| Compression | Sync | Pipelined | Notes |
|-------------|------|-----------|-------|
| none | 6.2s | 6.2s | nothing to compress |
| zstd:3 | 8.1s | **6.2s** | pipelined hides compression cost |
| zlib:6 | 14.5s | **6.3s** | 2.3x speedup from parallel compression |

In this run the pipelined writer hid the cost of compression: its three walls are within 0.1 s. That does not hold everywhere: where compression is what the pool cannot keep up with, it shows in the wall. All element types are encoded directly to protobuf wire format using reusable scratch buffers (no per-element allocation, no external protobuf dependencies).

## CLI command benchmarks

Denmark (487 MB indexed file, 59M elements), pbfhogg commit `0fcba49c`
against osmium 1.19.1 on bygg, 2026-12-09. Both tools read the same
indexed file (`pbf.indexed`) with default options, and each run starts
with that file (and the change file) evicted from the page cache.
Each figure is the median of three single runs, the tools alternating,
and is the tool process's own wall, without the bench's cache-eviction
preparation. Where defaults differ in what is promised, osmium is given
the flag that matches pbfhogg: `--fsync` on every command that writes a
PBF, and `--keep-member-nodes` on add-locations-to-ways. osmium has one
add-locations-to-ways mode, so both add-locations-to-ways rows time the
same osmium command against pbfhogg's two index types. The commands are
the `vs-osmium` bench, `benches/compare/vs-osmium.lua`.

The bench pins zlib level 6 on both sides on every row that writes a
PBF (`--compression zlib:6` for pbfhogg,
`pbf_compression=zlib,pbf_compression_level=6` for osmium), so a change
of either tool's default cannot move the comparison. The
timings do not establish that the two tools' outputs are equivalent: a
successful exit proves the command ran. Whether the outputs agree is
checked by the verifier, `brokkr run verify
CHECK`, whose checks run the same commands against osmium
(reference/verify.md lists what each establishes).

To rerun the table, run three invocations, `DATASET` the dataset and
`OSC` an explicit key in its OSC table (`scripts/readme-vs-osmium.sh`
runs the osmium rows one invocation per row on Denmark):

```sh
brokkr bench --rounds 3 --versus tool vs-osmium --dataset DATASET --variant indexed \
  --row sort,tags-filter-highway,tags-filter-restaurant,cat-way,inspect-tags,inspect-tags-way,getid,altw-sparse,altw-external \
  --tool pbfhogg,osmium
brokkr bench --rounds 3 --versus tool vs-osmium --dataset DATASET --variant indexed \
  --row apply-changes --osc OSC --tool pbfhogg,osmium
brokkr bench --iterations 3 vs-osmium --dataset DATASET --variant indexed --row inspect --tool pbfhogg
brokkr bench --rounds 4 --versus tool vs-osmium --dataset DATASET --variant indexed \
  --row derive-changes --to SNAPSHOT --to-variant indexed --tool pbfhogg,osmium
```

The derive-changes row diffs the dataset against a later capture of it,
`SNAPSHOT` (for Denmark, the `20261210` Geofabrik snapshot against the
2026-02-20 base); its two cells were measured at `5e2295c6` on
2026-12-10, after the rest of the table.

The first two interleave the tools as single-iteration cells, the order
reversed every other round; read each row's medians with `brokkr results
--invocation ID`, and publish only when every planned cell succeeded.
`--osc` belongs to the apply-changes row alone, so that row runs on its
own. The inspect row has no osmium side: take the median of its three
iteration walls from `brokkr results UUID`, not the stored best. The
bench also has an `extract` row, outside this table, which needs a
dataset with a configured `bbox`; add it to the first invocation's rows
only on such a dataset.

| Command | pbfhogg | osmium | speedup |
|---------|---------|--------|---------|
| inspect (indexdata) | **36 ms** | -- | answers from indexdata; no osmium counterpart |
| sort (already sorted, indexdata) | **272 ms** | 7727 ms | **28.4x** |
| apply-changes (indexdata) | **254 ms** | 4580 ms | **18.0x** |
| tags-filter -R w/highway=primary | **107 ms** | 370 ms | **3.4x** |
| tags-filter -R amenity=restaurant | **256 ms** | 811 ms | **3.2x** |
| cat --type way (raw passthrough) | **85 ms** | 1505 ms | **17.8x** |
| inspect tags (bare, every key) | **163 ms** | 1037 ms | **6.4x** |
| inspect tags --type way | **99 ms** | 417 ms | **4.2x** |
| getid (9 elements) | **43 ms** | 624 ms | **14.4x** |
| add-locations-to-ways (sparse) | **862 ms** | 7589 ms | **8.8x** |
| add-locations-to-ways (external) | **1742 ms** | 7545 ms | **4.3x** |
| diff --format osc (as derive-changes, indexdata) | **1095 ms** | 5014 ms | **4.6x** |
| diff --format osc (as derive-changes, no indexdata) | **1735 ms** | 4998 ms | **2.9x** |

The largest speedups come from blob passthrough (sort, apply-changes, cat --type) where pbfhogg avoids decompressing and re-compressing unmodified blobs entirely. The commands that answer from indexdata (inspect, inspect tags --type way, getid) spend most of their cold time walking the blob headers. Each header's position comes from the one before it, so on a cold cache a walk that reads one header at a time pays one device latency per blob; helper threads read the headers ahead of the walk, without reading the blob bodies between them.

## Extract benchmarks

Japan (2.4 GB, Tokyo bbox), indexed PBFs, on plantasjen at commit
`cadc3e6`. Best of three runs (or single-sample where noted in the source):
[reference/performance/extract.md, Extract](https://github.com/folknor/pbfhogg/blob/main/reference/performance/extract.md#extract).

| Strategy | pbfhogg |
|----------|---------|
| simple | **3.8s** |
| complete-ways | **3.7s** |
| smart | **4.7s** |

Simple extract uses a 3-phase barrier pipeline with parallel classification and raw frame passthrough. Complete-ways and smart use multi-pass parallel pread classification. Spatial blob filtering skips decompression of node blobs outside the extract region when indexdata is present.

## Apply-changes at scale

`apply-changes` uses blob-level indexdata to classify blobs and passes
unmodified blobs through without decompression. Runtime and memory depend
on the input and change set; see the commit- and host-pinned measurements in
[reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md).

## Apply-changes with LocationsOnWays

Denmark (501 MB with LocationsOnWays, daily diff), on plantasjen at commit `e7bbfa2`:

| Pipeline | pbfhogg | osmium | speedup |
|----------|---------|--------|---------|
| apply-changes `--locations-on-ways` | **3.9s** | 8.3s | **2.1x** |
| apply-changes + ALTW (separate) | 2.7s + 6.5s = 9.2s | 4.3s + 9.5s = 13.8s | -- |

These figures predate the inline-location refresh (commit `81f3fbe4`):
at `e7bbfa2` the flag did not update ways the diff left alone, so a node
the diff moved left them stale, and the run did less work than it does
now. Since the refresh, the flag replaces the two-step pipeline with a
single command, provided the base was made with
`add-locations-to-ways --keep-untagged-nodes`; see
[reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md) for measurements of the current code.

## Planet-scale pipeline

Runtime and resource use depend on the command, input snapshot, encoding, and
host. See [reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md) for measured command runs and
[reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md) for optimization history.

## Performance tips

### Use indexed PBFs

Generate an indexed PBF once with `pbfhogg cat`, then use it for all subsequent operations. Commands on indexed PBFs skip decompression of irrelevant blobs entirely, which is where the largest speedups come from.

### Choose the right ALTW index type

`sparse` is fastest while the referenced nodes' working set fits the page
cache; past that, `external` trades heavy scratch-disk use for bounded
memory, and `auto`, the default, picks between them at run time (staying on
sparse where it cannot read the host's memory). When to use each
is in [Advanced Topics](./advanced.md#add-locations-to-ways-index-types),
and measured comparisons between the strategies are in
[Performance](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md).

### O_DIRECT for planet-scale I/O

Planet-scale operations read and write 80 GB+, polluting the entire page cache. The `--direct-io` flag bypasses the page cache on the paths the [I/O capability matrix](../cli/commands.md#io-capability-matrix) lists. The benefit is cache hygiene at planet scale and avoiding eviction of useful data from co-resident processes.

Without the page cache there is no kernel read-ahead, so sequential direct input of a regular file reads ahead itself, on two threads per input, in whole 8 MiB extents, once it is past its first 256 KiB. Whether `--direct-io` is faster or slower than buffered I/O depends on the command and the host; see the commit- and host-pinned measurements in
[reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md).

### Read-ahead on buffered input

On Linux, an operation that reads a regular file through the page cache, from front to back, starts one more thread for each input with more than 64 MiB left to read. These are plain `cat`, `cat --reindex` and `--repair`, `check --index`, `degrade` where it copies blobs without decoding them, `getid --invert`, and every pipelined read that cannot pass any blob over (for example `inspect --extended`, or an `ElementReader` opened from a file and read through its pipelined methods without a filter). The thread asks the kernel to load the file up to 64 MiB ahead of the reader. If the thread cannot start, the read goes on without it.

On Linux, commands whose decode workers read the blobs a header walk selects (among them `check --ids` and `--refs`, `cat --clean`, `time-filter`, `repack`, `degrade`, `tags-filter`, tag counts and `inspect --nodes`) also ask the kernel to load those blobs ahead of the workers. Where the decoding starts while the walk is still running, the requests come from one more thread, which asks for the blobs the pass selects and not for those it skips, keeps the selected bytes it has asked for and not yet seen read to about 256 MiB, and leaves a blob it cannot keep up with to be read on demand. If the thread cannot start, the read goes on without it.

### io_uring for large writes

The `--io-uring` flag replaces the synchronous writer thread with io_uring `WriteFixed`. Compare it with buffered writes on the intended workload; see the commit- and host-pinned measurements in
[reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md).

### Compression choice

What a mode costs in time and saves in size depends on the data, the level and the host. Blobs that a command copies keep the compression they have.

- `none` - for intermediate files, or a filesystem that compresses
- `zlib` - the default, and what osmium writes by default
- `zstd` - for files whose readers support it; libosmium 2.23 refuses it

## System

The CLI command table was measured on bygg, AMD Ryzen 9 9950X3D2 (16c/32t), at commit `0fcba49c`, its derive-changes rows at `5e2295c6`. The read throughput, write throughput, extract and apply-changes with LocationsOnWays tables were measured on plantasjen, AMD Ryzen 9 5900X (12c/24t), 32 GB DDR4, NVMe SSD, at the older commits each table names; they have not been re-measured since. The CLI command table was measured with brokkr. `brokkr run verify` compares the output of commands with that of other tools on real data; `reference/verify.md` lists what each check establishes.
