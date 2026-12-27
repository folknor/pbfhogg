# pbfhogg

Rust library for reading, writing, and transforming OpenStreetMap PBF files. Designed for planet-scale operations on normal hardware.

All encoding and decoding is hand-rolled wire-format protobuf: there is no `protoc` to install and no allocation per element. How fast it is, on which machine and file, is in the [performance guide](https://github.com/folknor/pbfhogg/blob/main/docs/guide/performance.md).

Unix only. Developed and tested on Linux, untested elsewhere. The optional features for O_DIRECT and io_uring are Linux-only.

For the CLI toolkit (`pbfhogg-cli`), see [the CLI crate](https://crates.io/crates/pbfhogg-cli).

## Usage

```toml
[dependencies]
pbfhogg = "0.7"
```

This enables all operations of the library. To read and write PBF files without the operations, turn the default features off. (In 0.7, change files and most commands still come along.)

```toml
[dependencies]
pbfhogg = { version = "0.7", default-features = false }
```

To do more, name the features for what your program does. This one cuts regions out of PBFs:

```toml
[dependencies]
pbfhogg = { version = "0.8", default-features = false, features = ["subset"] }
```

[Features](#features) lists them all.

### Reading

```rust
use pbfhogg::{ElementReader, Element};

let reader = ElementReader::from_path("input.osm.pbf")?;

// Check if the PBF declares sorted elements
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

### Parallel aggregation

```rust
use pbfhogg::{ElementReader, Element};

let reader = ElementReader::from_path("input.osm.pbf")?;
let ways = reader.par_map_reduce(
    |element| match element {
        Element::Way(_) => 1,
        _ => 0,
    },
    || 0_u64,
    |a, b| a + b,
)?;
println!("Number of ways: {ways}");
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

### In-memory writing

For tests or small PBFs, use `PbfWriter::new` with any `Write` impl:

```rust
use pbfhogg::Compression;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new().sorted().build()?;
let mut buf = std::io::Cursor::new(Vec::new());
let mut writer = PbfWriter::new(&mut buf, Compression::default());
writer.write_header(&header_bytes)?;

let mut bb = BlockBuilder::new();
// ... add elements, write blocks synchronously ...
writer.flush()?;
# Ok::<(), std::io::Error>(())
```

## Read modes

| Method | Order | Use case |
|--------|-------|----------|
| `for_each` | File order | Sequential processing, order-dependent consumers |
| `for_each_pipelined` | File order | Ordered processing, with parallel decompression overlapping I/O |
| `for_each_block_pipelined` | File order | Consumers that need owned `PrimitiveBlock`s for parallel per-block processing |
| `into_blocks_pipelined` | File order | Iterator interface - early exit, zipping two files |
| `par_map_reduce` | Arbitrary | Aggregation (counts, statistics) where order doesn't matter |

`for_each_pipelined` uses a 3-stage pipeline (I/O thread → rayon decode pool → reorder buffer) to overlap reading, decompression, and element processing while preserving file order.

`for_each_block_pipelined` and `into_blocks_pipelined` deliver owned `PrimitiveBlock`s that can be sent to other threads, enabling overlapped I/O + decode + consumer parallelism. `into_blocks_pipelined` requires `R: 'static` (`ElementReader<FileReader>` satisfies this).

## Features

| Feature | What your program does | What it enables |
|---|---|---|
| no feature | reads or writes PBF files | the readers and writers, `pbfhogg::geo` and `pbfhogg::geocode_index::format` |
| `osc` | reads change files (OSC) | `pbfhogg::osc` |
| `changes` | makes, combines, filters or applies change files, or compares two PBFs | `pbfhogg::changes`, and `osc` |
| `subset` | takes part of a PBF, by region, tags, IDs or time | `pbfhogg::subset` |
| `transform` | combines, sorts, renumbers or cleans PBFs, changes their blobs or indexdata, or adds node locations to ways | `pbfhogg::transform` |
| `inspect` | gets a report or a digest of a PBF, counts tags, looks up one element, or checks a file | `pbfhogg::inspect` |
| `geojson` | exports nodes and ways as GeoJSON | `pbfhogg::geojson` |
| `geocode-reader` | looks up addresses in an index | `pbfhogg::geocode_index::reader` |
| `geocode-builder` | builds that index, on a 64-bit target | `pbfhogg::geocode_index::builder`, and `geocode-reader` |
| `commands` (default) | any of the above | every feature above |
| `linux-direct-io` | bypasses the page cache with `O_DIRECT`, on Linux | direct reads and `OutputBackend::Direct`, which other builds refuse |
| `linux-io-uring` | writes through io_uring, on Linux 5.1 or later | `OutputBackend::Uring`, which other builds refuse |

`subset` reads the GeoJSON polygons that it cuts by, without `geojson`. To count or
look at elements in code of your own, the readers are enough, without `inspect`.
The default needs a 64-bit target, since it includes `geocode-builder`.

Cargo combines the features that all dependencies of an application ask of the
same pbfhogg. If one of them leaves the default features on, they are on for all.

`commands`, `geocode-reader` and the two Linux features exist in 0.7 too. The
others are new in 0.8.

The [documentation](https://docs.rs/pbfhogg) of the module that a feature enables has an example. That of `changes`, `subset`, `transform`, `inspect` and `geojson` begins with a table of what the module can do.

## Compression

`PbfWriter` supports three compression modes via `Compression`:

| Mode | Description |
|------|-------------|
| `Compression::zlib(level)` | Zlib, which osmium writes by default too. Level 6 is the default |
| `Compression::zstd(level)` | Zstd. Check that whatever reads the file supports it: libosmium 2.23 refuses it |
| `Compression::None` | No compression, for intermediate files or a filesystem that compresses |

The first two return an error for a level that does not exist. Zlib uses `zlib-rs`, which is pure Rust. Zstd uses libzstd, so building pbfhogg needs a C compiler, whichever mode you use. The pipelined constructors, such as `to_path`, compress the blocks on the workers of their `Executor`, so what a mode costs in time depends on whether these keep up. The synchronous ones compress on the calling thread.

## BlobHeader extensions

`PbfWriter` can include two indexes in a blob header:

- **Indexdata** (field 2): element type and ID range. Empty blobs and blobs mixing element types have no such index. Only node blobs can also have a bounding box. Enables O(1) blob classification for merge, sort, and spatial filtering without decompression.
- **Tagdata** (field 4): the set of tag keys in the blob. The writer drops the set if it would overflow the header. Enables skipping decompression of blobs that provably lack required tag keys.

## Correctness

See [CORRECTNESS.md](https://github.com/folknor/pbfhogg/blob/main/CORRECTNESS.md) for parser/encoder edge cases and data representation limits accepted by design, and [DEVIATIONS.md](https://github.com/folknor/pbfhogg/blob/main/DEVIATIONS.md) for intentional behavioral differences from osmium.

## Acknowledgements

pbfhogg started as a fork of [osmpbf](https://github.com/b-r-u/osmpbf/) by Thomas Brüggemann, which provided the foundation for PBF reading in Rust.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.
