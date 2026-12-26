# Getting Started

## What is pbfhogg?

pbfhogg is a Rust library and CLI toolkit for reading, writing, and transforming OpenStreetMap PBF files. It supports planet-scale workflows; see [reference/performance/README.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/README.md) for measured inputs and resource use.

## Quick Start

### As a library

```toml
[dependencies]
pbfhogg = "0.7"
```

This enables all operations of the library. A program that needs only some of them, or only reads and writes PBFs, can say so with [features](./install.md#features).

```rust
use pbfhogg::{ElementReader, Element};

let reader = ElementReader::from_path("input.osm.pbf")?;
reader.for_each(|element| {
    if let Element::Way(way) = element {
        println!("Way {} has {} refs", way.id(), way.refs().count());
    }
})?;
```

### As a CLI

```sh
cargo install pbfhogg-cli

# Inspect a PBF file
pbfhogg inspect denmark.osm.pbf

# Extract a region
pbfhogg extract denmark.osm.pbf -o copenhagen.osm.pbf -b 12.4,55.6,12.7,55.8

# Apply a daily diff
pbfhogg apply-changes denmark.osm.pbf changes.osc.gz -o updated.osm.pbf
```

## Features

- **Read** PBF files sequentially, in parallel, or with a 3-stage pipelined decoder
- **Write** valid PBF files with dense node packing, delta encoding, and configurable compression
- **Blob passthrough** - unmodified blobs are copied as raw bytes, no decompression needed
- **Blob indexdata** - element type, ID range, and spatial bbox embedded per blob for fast filtering
- **25+ CLI commands** - inspect, sort, extract, merge, diff, tags-filter, getid, and more
- **Cross-validated** against osmium on all commands

## Next Steps

- [Installation](./install.md) - CLI and library install, feature flags, platform
- [Basic Usage](./usage.md) - walkthroughs of the common CLI commands
- [Reading PBF Files](./reading.md) - ElementReader API, read modes, blob filtering
- [Writing PBF Files](./writing.md) - BlockBuilder, PbfWriter, compression options
- [Indexdata](./indexdata.md) - what it is, how to generate it, which commands use it
- [Configuration](./configuration.md) - compression, index type, output header, I/O modes
- [Performance](./performance.md) - benchmarks, optimization tips, planet-scale considerations
- [Advanced Topics](./advanced.md) - O_DIRECT, io_uring, embedding the library, geocode index
- [CLI reference](../cli/commands.md) - every command, flag and output contract
