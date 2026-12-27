# pbfhogg CLI

Fast command-line toolkit for OpenStreetMap PBF files. Built on the [pbfhogg](https://crates.io/crates/pbfhogg) library.

## Install

```
cargo install pbfhogg-cli
```

Requires the Rust version named by the crate's `rust-version`. The binary is called `pbfhogg`.

## Commands

| Command | Description |
|---------|-------------|
| `inspect` | File inspection: metadata, block breakdown, ordering, tag frequencies |
| `check` | Validate IDs and referential integrity |
| `cat` | Concatenate PBFs with optional type filtering; `--dedupe` for sorted merge |
| `sort` | Sort into standard order (nodes, ways, relations by ID) |
| `repack` | Re-encode a PBF at a configurable `--elements-per-blob N` cap |
| `degrade` | Produce a valid-but-adversarial PBF: unsort, strip hints/locations/bbox, drop elements |
| `extract` | Extract by bounding box or GeoJSON polygon (simple/complete/smart) |
| `export` | Stream tagged nodes and ways to GeoJSON / GeoJSONSeq |
| `tags-filter` | Filter elements by tag expressions (also supports OSC input) |
| `diff` | Compare two PBFs; `--format osc` generates an OSC diff |
| `digest` | Print an encoding-independent digest of a PBF's header and elements; `--form content` gives one equal for files `diff` finds identical |
| `getid` | Extract or remove (`--invert`) elements by ID |
| `getparents` | Find ways/relations referencing given IDs |
| `apply-changes` | Apply OSC diff to a sorted PBF with blob passthrough |
| `add-locations-to-ways` | Embed node coordinates in ways |
| `renumber` | Renumber all element IDs sequentially |
| `time-filter` | Filter history PBF to a point-in-time snapshot |
| `merge-changes` | Merge multiple OSC files into one |
| `build-geocode-index` | Build a reverse geocoding index (S2 cells, mmap-ready) |
| `geocode-query` | Answer reverse geocoding queries over an index, as JSON lines |

## Flags

`pbfhogg <command> --help` lists a command's flags. Every flag, the rules
they share (one meaning per short flag across all commands, a flag that
would have no effect refused rather than ignored, every flag checked before
any input is opened), the exit codes and the output contract are in the
[CLI reference](https://github.com/folknor/pbfhogg/blob/main/docs/cli/commands.md).

## Indexdata

A blob header can record the element type and ID range of a nonempty blob holding a single kind of element. Only node blobs can also carry a bounding box. The writer omits the tag key list if it would overflow the header. Commands like `apply-changes`, `sort`, `tags-filter`, and `extract` use this to skip decompression of irrelevant blobs. Generate an indexed PBF with:

```
pbfhogg cat input.osm.pbf -o indexed.osm.pbf
```

Commands that benefit from indexdata will error if it's missing. Pass `--force` to proceed anyway (where a mode needs indexdata whatever happens, such as `add-locations-to-ways --index-type external`, `--force` is refused instead). For `build-geocode-index`, use `--allow-unindexed` to opt into the slower fallback while keeping overwrite permission separate; its `--force` flag remains a shorthand for both `--overwrite` and `--allow-unindexed`.

## Performance

Benchmarked on Denmark (487 MB, 59M elements):

| Command | pbfhogg | osmium | speedup |
|---------|---------|--------|---------|
| inspect (indexed) | 0.036s | - | 109x vs full decode |
| sort (sorted, indexed) | 0.14s | 11.6s | 83x |
| apply-changes (indexed) | 2.7s | 7.2s | 2.7x |
| tags-filter | 0.24s | 0.56s | 2.3x |
| add-locations-to-ways | 6.5s | 12.1s | 1.9x |

For `apply-changes` measurements at larger scales, including commit and host, see [reference/performance/apply-changes.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/apply-changes.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
