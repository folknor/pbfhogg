# Installation

## CLI

Install the `pbfhogg` binary from crates.io:

```sh
cargo install pbfhogg-cli
```

This builds from source. The binary is called `pbfhogg`. Cargo refuses toolchains older than the `rust-version` in the workspace `Cargo.toml` (the README badge). The project builds and tests on a current nightly. Before each release, a CI job builds the library and the CLI on the latest stable and on that floor version; the tests themselves run only on nightly.

## Library

Add the library to your `Cargo.toml`:

```toml
[dependencies]
pbfhogg = "0.7"
```

This enables the default `commands` feature. For PBF reading and writing, disable it to skip the command implementations and their dependencies.

```toml
[dependencies]
pbfhogg = { version = "0.7", default-features = false }
```

### Feature flags

| Feature | Default | Description |
|---------|---------|-------------|
| `commands` | yes | All commands, with `osc`, `geocode-reader` and `geocode-builder` |
| `osc` | included by `commands` | OpenStreetMap change file parsing with `pbfhogg::osc` |
| `geocode-reader` | included by `commands` | Enables `geocode_index::reader::Reader` for reverse geocoding queries (depends on `s2`) |
| `geocode-builder` | included by `commands` | Enables `geocode_index::builder`, which builds the index; includes `geocode-reader` (64-bit targets only, from 0.8) |
| `linux-direct-io` | no | O_DIRECT read/write paths - bypasses page cache for planet-scale I/O (Linux only) |
| `linux-io-uring` | no | io_uring writer with registered buffers (Linux only, requires kernel 5.1+) |

The two Linux features gate only `O_DIRECT` and `io_uring`. Every Linux build, with or without them, copies passthrough blobs with `copy_file_range`, hints sequential readahead on buffered reads, and drops `add-locations-to-ways --index-type external` scratch from the page cache once it is read.

For reverse geocoding queries without the full `commands` feature:

```toml
[dependencies]
pbfhogg = { version = "0.7", default-features = false, features = ["geocode-reader"] }
```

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

pbfhogg is developed on Linux and untested elsewhere. The core read/write functionality has no platform-specific code, but the production-relevant features (`linux-direct-io`, `linux-io-uring`) are Linux-only. O_DIRECT requires a real filesystem (not tmpfs). io_uring requires Linux 5.1+ and sufficient `RLIMIT_MEMLOCK`.

## Verifying the installation

```sh
pbfhogg --version

pbfhogg --help
```

To check that a PBF file can be read:

```sh
pbfhogg inspect denmark.osm.pbf
```
