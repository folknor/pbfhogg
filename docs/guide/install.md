# Installation

## CLI

Install the `pbfhogg` binary from crates.io:

```sh
cargo install pbfhogg-cli
```

This builds from source. The binary is called `pbfhogg` and always has every command. Of the features of the library below, only the two Linux ones change what it can do. Cargo refuses toolchains older than the `rust-version` in the workspace `Cargo.toml` (the README badge). The project builds and tests on a current nightly. Before each release, a CI job builds the library and the CLI on the latest stable and on that floor version; the tests themselves run only on nightly.

## Library

Add the library to your `Cargo.toml`:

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

This guide follows the `main` branch, which can be ahead of the latest release. If crates.io does not have the version you need yet, use the repository:

```toml
[dependencies]
pbfhogg = { git = "https://github.com/folknor/pbfhogg", default-features = false, features = ["subset"] }
```

### Features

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

The [documentation](https://docs.rs/pbfhogg) of the module that a feature enables has an example. That of `changes`, `subset`, `transform`, `inspect` and `geojson` begins with a table of what the module can do. Docs.rs has the latest release. What the library asks of the program around it is in [Embedding pbfhogg](./advanced.md#embedding-pbfhogg).

The two Linux features gate only `O_DIRECT` and `io_uring`. What the library does otherwise to spare the page cache and copies needs neither: on Linux it copies unchanged blobs with `copy_file_range` where the kernel allows it, hints sequential readahead on buffered reads, and drops the scratch of an external `add-locations-to-ways` join from the page cache once it is read.

### Release build time

If your application sets `codegen-units = 1` for release builds, you can
let Rust compile parts of pbfhogg in parallel while keeping the rest of
the profile unchanged. Put this override in the application's workspace
root manifest.

```toml
[profile.release.package.pbfhogg]
codegen-units = 16
```

Check runtime performance and binary size on your workload before adopting
the override.

## Building from source

```sh
git clone https://github.com/folknor/pbfhogg
cd pbfhogg
cargo install --path crates/cli
```

To enable O_DIRECT and io_uring support:

```sh
cargo install --path crates/cli --features linux-direct-io,linux-io-uring
```

### Build requirements

- Rust at or above the workspace `rust-version` in `Cargo.toml` (built, not tested, at that version; see above)
- A C compiler: the `zstd` dependency builds libzstd from source. zlib uses `zlib-rs` (pure Rust)
- No `protoc` or Protocol Buffers toolchain needed - all protobuf encoding is hand-rolled wire format

## Platform

pbfhogg builds on Unix only. It is developed and tested on Linux and untested elsewhere. The features `linux-direct-io` and `linux-io-uring` are Linux-only. O_DIRECT requires a filesystem that [accepts it](./advanced.md). io_uring requires Linux 5.1+ and sufficient `RLIMIT_MEMLOCK`.

## Verifying the installation

```sh
pbfhogg --version

pbfhogg --help
```

To check that a PBF file can be read:

```sh
pbfhogg inspect denmark.osm.pbf
```
