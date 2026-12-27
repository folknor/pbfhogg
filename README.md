<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/public/pbfhogg-logo-text-dark.svg">
    <img src="docs/public/pbfhogg-logo-text.svg" width="300" alt="pbfhogg">
  </picture>
  <br>
  <em>Fast OpenStreetMap PBF reader and writer for Rust</em>
</p>

<p align="center">
  <a href="https://crates.io/crates/pbfhogg"><img src="https://img.shields.io/crates/v/pbfhogg" alt="crates.io"></a>
  <a href="https://docs.rs/pbfhogg"><img src="https://img.shields.io/docsrs/pbfhogg" alt="docs.rs"></a>
  <img src="https://img.shields.io/badge/rust--version-1.99-blue?logo=rust" alt="rust-version 1.99">
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue" alt="License"></a>
</p>

Rust library and CLI for reading, writing, and transforming OpenStreetMap PBF files. The [Planet scale](#planet-scale) table records runs on full-planet PBFs (87 GB, 11.6B elements) and their daily change files, on a machine with 30.5 GiB of RAM.

Unix only. Developed and tested on Linux, untested elsewhere.

Built with LLMs. See [LLM.md](LLM.md).

## Features

- **Read** `.osm.pbf` files sequentially, in parallel (`par_map_reduce`), or with a 3-stage pipelined decoder
- **Write** valid `.osm.pbf` files with `HeaderBuilder`, `BlockBuilder`, and `PbfWriter` - dense node packing, delta encoding, configurable compression (none, zlib, zstd)
- **Blob passthrough** for copying unmodified blobs during merge/cat - kernel-space copy eliminates userspace buffer overhead
- **Blob indexdata** - records kind and ID range for nonempty, single-kind blobs. Node blobs can also carry a bounding box
- **Blob tag index** - a key list can rule out matches without decompression. The writer omits it if it would overflow the header
- **O_DIRECT I/O** - optional `linux-direct-io` feature bypasses the page cache for planet-scale reads and writes
- **io_uring writes** - optional `linux-io-uring` feature that writes through io_uring with registered buffers

## Planet scale

Measured on the developer's host `bygg`: AMD Ryzen 9 9950X3D2 (16c/32t), 30.5 GiB RAM, one NVMe SSD for input, output and scratch. Input: the 2026-02-23 indexed planet PBF (87 GB, 11.6B elements); `merge-changes` reads only change files. The rows were measured with binaries built at commits [`0fcba49c`](reference/performance/cross-command.md#readme-campaign-bygg-2026-12-09-at-0fcba49c) and [`5e2295c6`](reference/performance/cross-command.md#readme-release-cells-bygg-2026-12-10-at-5e2295c6), whose sections name the run of each. The `add-locations-to-ways` row is the mean wall of two runs and the larger of their peaks.

The extract and inverted tag filter rows use current CLI spellings for the historical measurements.

| Command | Wall | Peak anon RSS |
|---------|------|---------------|
| `add-locations-to-ways --index-type external` | 319 s | 5.98 GiB |
| `apply-changes` (OSC-only daily diff, `zstd:1`) | 89.4 s | 1.54 GiB |
| `apply-changes --locations-on-ways` (daily diff, base keeps untagged nodes) | 194 s | 2.37 GiB |
| `build-geocode-index` | 85.0 s | 13.5 GiB |
| `cat` (indexdata generation) | 47.0 s | 180 MiB |
| `cat --clean version` | 137 s | 768 MiB |
| `cat --dedupe` (the planet merged with itself) | 163 s | 787 MiB |
| `cat --type way` (raw passthrough) | 28.0 s | 154 MiB |
| `check --ids` (streaming, default) | 16.3 s | 347 MiB |
| `check --ids --full` | 16.3 s | 341 MiB |
| `check --refs` | 18.9 s | 2.08 GiB |
| `diff -j 16` (two independent 47-day-apart planets, text) | 113 s | 1.36 GiB |
| `diff --format osc -j 16` (two independent 47-day-apart planets) | 127 s | 1.29 GiB |
| `extract` (default complete ways, Europe bbox) | 113 s | 2.64 GiB |
| `extract --simple` (Europe bbox) | 104 s | 2.45 GiB |
| `extract --smart` (Europe bbox) | 118 s | 2.74 GiB |
| `getid` | 0.10 s | not sampled |
| `getid --invert` | 47.2 s | 291 MiB |
| `getparents` | 10.0 s | 356 MiB |
| `inspect` (cold header walk) | 0.40 s | not sampled |
| `inspect --extended` | 25.7 s | 336 MiB |
| `inspect --nodes` | 12.1 s | 302 MiB |
| `inspect tags` (key counts, as `osmium tags-count`) | 19.2 s | 460 MiB |
| `merge-changes` (1-OSC daily) | 0.85 s | 48 MiB |
| `merge-changes` (7-OSC, ~1 week of dailies) | 3.1 s | 204 MiB |
| `extract --simple --config` (5 regions, Europe bbox) | 125 s | 3.71 GiB |
| `extract --smart --config` (5 regions, Europe bbox) | 140 s | 4.22 GiB |
| `renumber` | 90.0 s | 4.14 GiB |
| `sort` (already-sorted input) | 48.3 s | 14 MiB |
| `tags-filter` (default two-pass, `w/highway=primary`) | 34.2 s | 2.16 GiB |
| `tags-filter --invert-match w/highway=primary` (invert-match) | 180 s | 6.90 GiB |
| `tags-filter -R highway=primary` | 32.2 s | 424 MiB |
| `time-filter` (snapshot, cutoff 2024-01-01) | 116 s | 650 MiB |

The largest temp files go to the output's parent directory (or `--tmp-dir`): `add-locations-to-ways --index-type external` (hundreds of GB at planet) and `diff --format osc` (its change XML: compressed, about the output's size, for a `.osc.gz` from indexed inputs; plain and several times larger otherwise).

Per-command phase breakdowns and history are in [reference/performance/README.md](reference/performance/README.md). They track the latest git head and may not match the released version.

The goal for pbfhogg 1.0 is that every CLI command must be planet-scale safe on a 32GB RAM host (28-ish free GB.)

## Usage

```toml
[dependencies]
pbfhogg = "0.7"
```

This enables all operations of the library. A program that needs only some of them, or only reads and writes PBFs, can say so with [features](docs/guide/install.md#features).

```rust
use pbfhogg::{ElementReader, Element};

let reader = ElementReader::from_path("input.osm.pbf")?;

if reader.header().is_sorted() {
    println!("PBF is sorted by type then ID");
}

reader.for_each(|element| {
    if let Element::Way(way) = element {
        // process way
    }
})?;
# Ok::<(), std::io::Error>(())
```

### Writing

```rust
use pbfhogg::Compression;
use pbfhogg::host::Executor;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new()
    .bbox(9.0, 54.0, 13.0, 58.0)
    .sorted()
    .build()?;
let mut writer = PbfWriter::to_path(
    "output.osm.pbf".as_ref(),
    Compression::default(),
    &header_bytes,
    Executor::Ambient,
)?;

let mut bb = BlockBuilder::new();
bb.add_node(1, 556_761_000, 125_683_000, [("name", "Copenhagen")], None);
if let Some(bytes) = bb.take()? {
    writer.write_primitive_block(bytes)?;
}
writer.flush()?;
# Ok::<(), std::io::Error>(())
```

### Read modes

| Method | Order | Use case |
|--------|-------|----------|
| `for_each` | File order | Sequential processing, order-dependent consumers |
| `for_each_pipelined` | File order | Ordered processing with parallel decompression |
| `for_each_block_pipelined` | File order | Consumers that need owned `PrimitiveBlock` for parallel processing |
| `into_blocks_pipelined` | File order | Loop control: early exit, zipping two files |
| `par_map_reduce` | Arbitrary | Aggregation where order doesn't matter |

## CLI

```
pbfhogg inspect <file>                    File inspection (blocks, ordering, counts)
pbfhogg inspect --indexed <file>          Probe the first data blob for indexdata (header alone counts as indexed)
pbfhogg inspect tags <file>               Tag key frequencies (key=value with an expression)
pbfhogg check <file> --ids                Validate ID uniqueness and ordering
pbfhogg check <file> --refs               Validate referential integrity
pbfhogg check <file> --locations          Validate inline way locations against node records
pbfhogg cat <files...> -o <out>           Concatenate PBFs (-t node,way,relation to filter)
pbfhogg sort <file> -o <out>              Sort into standard order (nodes, ways, relations by ID)
pbfhogg repack <file> -o <out>            Re-encode at a configurable --elements-per-blob N cap
pbfhogg degrade <file> -o <out>           Adversarial PBF generator
pbfhogg renumber <file> -o <out>          Renumber all IDs sequentially, remap cross-references
pbfhogg extract <file> -o <out> -b <bbox> Extract by bounding box
pbfhogg extract <file> -o <out> -p <geo>  Extract by GeoJSON polygon
pbfhogg extract <file> --config <config>  Multi-extract from JSON config
pbfhogg add-locations-to-ways <f> -o <o>  Embed node coordinates in ways
pbfhogg apply-changes <base> <osc> -o <o> Apply OSC diff (--locations-on-ways)
pbfhogg merge-changes <oscs...> -o <out>  Merge multiple OSC files (--simplify)
pbfhogg diff <old> <new>                  Compare two PBFs (-v verbose, --format osc)
pbfhogg digest <file>                     Digest header and elements by default (--form content omits header and metadata)
pbfhogg tags-filter <file> -o <out> <exp> Filter by tag expressions (PBF or OSC input)
pbfhogg getid <file> -o <out> <ids>       Extract elements by ID (--invert to remove)
pbfhogg getparents <file> -o <out> <ids>  Find ways/relations referencing given IDs
pbfhogg time-filter <file> -o <out> <ts>  Filter history PBF to a timestamp
pbfhogg export <file> -o <out>            Export nodes and ways as GeoJSON
pbfhogg build-geocode-index <f> -o <dir>  Build reverse geocoding index
pbfhogg geocode-query <dir> <points>      Reverse geocode LAT LON lines, JSON per line
```

For PBF output, `--compression` selects the codec for newly encoded blobs (`none`, `zlib`, `zstd`, or with level: `zlib:9`). Default is `zlib:6` for osmium interop (`renumber`: `zlib:1`). For internal pipelines that don't need osmium/JOSM compatibility, `zstd:1` can be a substantial wall-time win where output compression is what limits the pipeline.

Commands that need indexdata refuse a PBF without it. Index the file once with `pbfhogg cat input.osm.pbf -o indexed.osm.pbf`. Where offered, `--force` permits a slower fallback. `renumber` has no fallback. For `build-geocode-index` use `--allow-unindexed`, since `--force` also permits overwrite.

**Applying several diffs:** merge them first, then apply once. Each `apply-changes` rewrites the whole base; the merge is cheap.

```
pbfhogg merge-changes --simplify day1.osc.gz ... day7.osc.gz -o week.osc.gz
pbfhogg apply-changes planet.osm.pbf week.osc.gz -o updated.osm.pbf
```

`--simplify` keeps only the last change per object, which also cuts the memory `apply-changes` holds the OSC in. List the diffs oldest first. By default it refuses a version below the highest already seen for that object, including deletes. Equal versions are allowed. This does not check the order of the files.

See [docs/cli/commands.md](docs/cli/commands.md) for detailed command documentation, [docs/guide/advanced.md](docs/guide/advanced.md) for O_DIRECT, io_uring, index types and embedding the library (`Host`, scratch).

## Performance

Read-throughput figures against osmpbf, Planetiler and osmium are in the [performance guide](docs/guide/performance.md).

CLI commands vs osmium 1.19.1 - Denmark (487 MB indexed), bygg, at commit `0fcba49c` (the two `diff` rows at `5e2295c6`), both tools starting with their inputs evicted from the page cache, median of three or four alternating single runs ([brokkr](https://github.com/folknor/brokkr) script bench `vs-osmium`; the full table, method and rerun invocations are in the [performance guide](docs/guide/performance.md)):

| Command | pbfhogg | osmium | speedup |
|---------|---------|--------|---------|
| cat --type way (raw passthrough) | 85 ms | 1505 ms | 17.8x |
| sort (already sorted, indexdata) | 272 ms | 7727 ms | 28.4x |
| apply-changes (indexdata) | 254 ms | 4580 ms | 18.0x |
| add-locations-to-ways (sparse) | 862 ms | 7589 ms | 8.8x |
| add-locations-to-ways (external) | 1742 ms | 7545 ms | 4.3x |
| tags-filter -R w/highway=primary | 107 ms | 370 ms | 3.4x |
| tags-filter -R amenity=restaurant | 256 ms | 811 ms | 3.2x |
| inspect tags (every key) | 163 ms | 1037 ms | 6.4x |
| inspect tags --type way | 99 ms | 417 ms | 4.2x |
| getid (9 elements) | 43 ms | 624 ms | 14.4x |
| diff --format osc against a later capture (as derive-changes) | 1095 ms | 5014 ms | 4.6x |
| the same without indexdata | 1735 ms | 4998 ms | 2.9x |

Times are the tool process's own wall, without the bench's cache-eviction preparation. osmium writes with `--fsync`.

Library API timings are in [reference/performance/library-capabilities.md](reference/performance/library-capabilities.md).

See [reference/osmium-parity.md](reference/osmium-parity.md) for the full comparison matrix, [DEVIATIONS.md](DEVIATIONS.md) for intentional behavioral differences, and [CORRECTNESS.md](CORRECTNESS.md) for parser/encoder edge cases. Detailed per-command benchmarks and phase breakdowns are in [reference/performance/README.md](reference/performance/README.md).

## Acknowledgements

pbfhogg started as a fork of [osmpbf](https://github.com/b-r-u/osmpbf/) by Thomas Bruggemann. [osmium-tool](https://osmcode.org/osmium-tool/) and [libosmium](https://osmcode.org/libosmium/) by Jochen Topf are the reference implementation - pbfhogg's CLI covers the same use cases, cross-validated against osmium using [brokkr](https://github.com/folknor/brokkr).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

Contributions require agreeing to the short [Contributor License Agreement](CLA.md).
