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
  <img src="https://img.shields.io/badge/rust--version-1.99%20unverified-orange?logo=rust" alt="rust-version 1.99, an unverified floor">
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue" alt="License"></a>
</p>

Rust library and CLI for reading, writing, and transforming OpenStreetMap PBF files. **The full planet (87 GB, 11.6B elements) processes on a 32 GB machine - every command, bounded memory, no compromises.**

Developed on Linux, untested elsewhere.

Built with LLMs. See [LLM.md](LLM.md).

## Features

- **Read** `.osm.pbf` files sequentially, in parallel (`par_map_reduce`), or with a 3-stage pipelined decoder
- **Write** valid `.osm.pbf` files with `HeaderBuilder`, `BlockBuilder`, and `PbfWriter` - dense node packing, delta encoding, configurable compression (none, zlib, zstd)
- **Blob passthrough** for copying unmodified blobs during merge/cat - kernel-space copy eliminates userspace buffer overhead
- **Blob indexdata** - embeds element type + ID range + spatial bbox in BlobHeader for O(1) blob classification without decompression
- **Blob tag index** - per-blob tag key metadata enables skipping decompression of blobs that provably lack required tag keys
- **O_DIRECT I/O** - optional `linux-direct-io` feature bypasses the page cache for planet-scale reads and writes
- **io_uring writes** - optional `linux-io-uring` feature for maximum throughput when I/O-bound

## Planet scale

Every command listed below runs on the full planet on normal hardware, within 28 GB of RAM. Measured on bygg: AMD Ryzen 9 9950X3D2 (16c/32t), 30.5 GiB RAM, one NVMe SSD for input, output and scratch. Input: the 2026-02-23 indexed planet PBF (87 GB, 11.6B elements). Each row is one stored brokkr cell; the commit is on the row. Most were run one after another in table-measurement order by `scripts/readme-planet-cells.sh` and are stored as `0fcba49c-dirty`: the tree differed from that commit only in documentation and the bench scripts. The rows at `65e8ffa8` are separate cells on a rested drive (footnote 4). The rows at `5e2295c6` were re-measured for the release after two read and memory fixes, in `scripts/readme-planet-cells.sh`'s order, and are stored as `5e2295c6-dirty` on the same terms.

| Command | Wall | Peak anon RSS | Commit |
|---------|------|---------------|--------|
| `add-locations-to-ways --index-type external` ² | 319 s | 5.98 GiB | `0fcba49c` |
| `apply-changes` (OSC-only daily diff, `zstd:1`) | 89.4 s | 1.54 GiB | `0fcba49c` |
| `apply-changes --locations-on-ways` (daily diff, base keeps untagged nodes) ¹ | 194 s | 2.37 GiB | `0fcba49c` |
| `build-geocode-index` | 85.0 s | 13.5 GiB | `0fcba49c` |
| `cat` (indexdata generation) ⁴ | 47.0 s | 180 MiB | `65e8ffa8` |
| `cat --clean version` | 137 s | 768 MiB | `5e2295c6` |
| `cat --dedupe` (the planet merged with itself) | 163 s | 787 MiB | `0fcba49c` |
| `cat --type way` (raw passthrough) | 28.0 s | 154 MiB | `0fcba49c` |
| `check --ids` (streaming, default) | 16.3 s | 347 MiB | `5e2295c6` |
| `check --ids --full` | 16.3 s | 341 MiB | `5e2295c6` |
| `check --refs` | 18.9 s | 2.08 GiB | `5e2295c6` |
| `diff -j 16` (two independent 47-day-apart planets, text) | 113 s | 1.36 GiB | `0fcba49c` |
| `diff --format osc -j 16` (two independent 47-day-apart planets) | 127 s | 1.29 GiB | `0fcba49c` |
| `extract --complete` (Europe bbox) | 113 s | 2.64 GiB | `0fcba49c` |
| `extract --simple` (Europe bbox) | 104 s | 2.45 GiB | `0fcba49c` |
| `extract --smart` (Europe bbox) | 118 s | 2.74 GiB | `0fcba49c` |
| `getid` ³ | 0.10 s | not sampled | `0fcba49c` |
| `getid --invert` | 47.2 s | 291 MiB | `0fcba49c` |
| `getparents` | 10.0 s | 356 MiB | `0fcba49c` |
| `inspect` (cold header walk) | 0.40 s | not sampled | `0fcba49c` |
| `inspect --extended` | 25.7 s | 336 MiB | `0fcba49c` |
| `inspect --nodes` | 12.1 s | 302 MiB | `5e2295c6` |
| `inspect tags` (key counts, as `osmium tags-count`) | 19.2 s | 460 MiB | `5e2295c6` |
| `merge-changes` (1-OSC daily) | 0.85 s | 48 MiB | `0fcba49c` |
| `merge-changes` (7-OSC, ~1 week of dailies) | 3.1 s | 204 MiB | `0fcba49c` |
| `multi-extract --simple -c` (5 regions, Europe bbox) | 125 s | 3.71 GiB | `0fcba49c` |
| `multi-extract --smart -c` (5 regions, Europe bbox) | 140 s | 4.22 GiB | `0fcba49c` |
| `renumber` | 90.0 s | 4.14 GiB | `0fcba49c` |
| `sort` (already-sorted input) ⁴ | 48.3 s | 14 MiB | `65e8ffa8` |
| `tags-filter` (default two-pass, `w/highway=primary`) | 34.2 s | 2.16 GiB | `5e2295c6` |
| `tags-filter -i w/highway=primary` (invert-match) | 180 s | 6.90 GiB | `0fcba49c` |
| `tags-filter -R highway=primary` | 32.2 s | 424 MiB | `0fcba49c` |
| `time-filter` (snapshot, cutoff 2024-01-01) | 116 s | 650 MiB | `5e2295c6` |

¹ On a base made with `add-locations-to-ways --keep-untagged-nodes`, which the flag needs; on a base without its untagged nodes most of the diff's way references go unresolved and the command refuses. See [reference/performance/apply-changes.md](reference/performance/apply-changes.md).

² Median of two cells (317 s and 321 s), each run after its own scratch trim (`embed-locations --fstrim yes`); the peak is the higher of the two.

³ Run after `inspect`, so the header walk was already cached; a cold `getid` pays about the `inspect` row's header walk on top. Runs this short are not reliably caught by the memory sampler.

⁴ Both copy the 92 GB planet through to a new file, so the wall follows the drive's write state more than the code. This drive takes about the first 60 GB at roughly 3 GB/s and the rest at its sustained rate of about 1.2-1.3 GB/s; a copy that starts while an earlier large write has used up the fast phase runs at the sustained rate throughout. Both rows are cells on a rested drive; the same binary took 85.0 s (`cat`) and 81.2 s (`sort`) right after the planet `diff` cells, and a `sort` started right after a fresh `cat` took 74.8 s at about 1.15 GB/s throughout, with 0.3 s of it in pass 1.

`add-locations-to-ways` defaults to `--index-type auto`, which runs sparse unless the estimated coordinate store exceeds the page-cache budget it can read from the host, and then runs external. At planet scale the sparse store is larger than the page cache of a 28 GB host; the row above is `--index-type external`, the mode auto picks for planet on such a host.

The largest temp files go to the output's parent directory (or `--tmp-dir`): `add-locations-to-ways --index-type external` (hundreds of GB at planet) and `diff --format osc` (its change XML: compressed, about the output's size, for a `.osc.gz` from indexed inputs; plain and several times larger otherwise). A text `diff` writes none at any `-j`: its output goes out as it is produced.

History-shaped input (per-element version history and visibility, consumed by `time-filter` on multi-version files) is functional but deliberately outside this validation surface, and the table above says nothing about it. The only history input benchmarked is a two-version file merged by osmium from two planet snapshots (cells in [reference/performance/time-filter.md](reference/performance/time-filter.md)); no real multi-version history file is configured.

Per-command phase breakdowns are in [reference/performance/README.md](reference/performance/README.md); per-command optimization arcs and retired phase breakdowns at older architectures are in [reference/performance/README.md](reference/performance/README.md). Note that recorded results always track the latest git head and may not match the released version.

The goal for pbfhogg 1.0 is that every CLI command must be planet-scale safe on a 32GB RAM host (28-ish free GB.)

## Usage

```toml
[dependencies]
pbfhogg = "0.7"
```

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
use pbfhogg::write::block_builder::{HeaderBuilder, BlockBuilder};
use pbfhogg::write::writer::{PbfWriter, Compression};
use pbfhogg::host::Executor;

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
| `for_each_pipelined` | File order | Fastest ordered read (parallel decompression) |
| `for_each_block_pipelined` | File order | Consumers that need owned `PrimitiveBlock` for parallel processing |
| `into_blocks_pipelined` | File order | Loop control: early exit, zipping two files |
| `par_map_reduce` | Arbitrary | Aggregation where order doesn't matter |

## CLI

```
pbfhogg inspect <file>                    File inspection (blocks, ordering, counts)
pbfhogg inspect --indexed <file>          Check if PBF has indexdata (exit code 0/1)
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
pbfhogg digest <file>                     Encoding-independent digest of header and elements (--form content)
pbfhogg tags-filter <file> -o <out> <exp> Filter by tag expressions (PBF or OSC input)
pbfhogg getid <file> -o <out> <ids>       Extract elements by ID (--invert to remove)
pbfhogg getparents <file> -o <out> <ids>  Find ways/relations referencing given IDs
pbfhogg time-filter <file> -o <out> <ts>  Filter history PBF to a timestamp
pbfhogg build-geocode-index <f> -o <dir>  Build reverse geocoding index
pbfhogg geocode-query <dir> <points>      Reverse geocode LAT LON lines, JSON per line
```

All write commands accept `--compression` (`none`, `zlib`, `zstd`, or with level: `zlib:9`). Default is `zlib:6` for osmium interop (`renumber`: `zlib:1`). For internal pipelines that don't need osmium/JOSM compatibility, `zstd:1` can be a substantial wall-time win where output compression is what limits the pipeline - measured ≈ −14 % on Europe `add-locations-to-ways --index-type external` (270.8 s zlib:6 at `0dc8ae1` → 233.3 s zstd:1 at `4fc8e35`, UUID `e2fba1bf`) by relieving consumer/compression saturation in stage 4, at similar output size. **This does not generalise by dataset size:** the same command at planet scale is *not* compression-bound, and `zstd:1` buys ≤5 % of the streaming phase there for ~80 % less compression CPU, at ~4 % larger output (2026-07-14, UUIDs `0e9d93cc` vs `ed5dd6c5`). Measure your own pipeline before assuming the Europe number transfers. Commands that benefit from indexdata will error without it - pass `--force` to proceed (slower), or generate indexed PBFs with `pbfhogg cat input.osm.pbf -o indexed.osm.pbf`.

**Applying accumulated dailies:** when several OSC diffs have piled up (say a week of dailies), squash them with `merge-changes` first and run `apply-changes` once on the result, instead of applying each diff in turn:

```
pbfhogg merge-changes day1.osc.gz day2.osc.gz ... day7.osc.gz -o week.osc.gz
pbfhogg apply-changes planet.osm.pbf week.osc.gz -o updated.osm.pbf
```

One merge plus one apply is much cheaper than N applies: each `apply-changes` pass rewrites the whole base PBF, while the squash itself is cheap (see the 7-OSC `merge-changes` row in the table above). Adding `--simplify` keeps only the last change per object across the merged diffs, so the single apply can also touch fewer elements than the individual applies would in sequence.

See [docs/cli/commands.md](docs/cli/commands.md) for detailed command documentation, [docs/guide/advanced.md](docs/guide/advanced.md) for O_DIRECT, io_uring, index types and embedding the library (`Host`, scratch).

## Performance

Read-throughput figures against osmpbf, Planetiler and osmium are in the [performance guide](docs/guide/performance.md).

CLI commands vs osmium 1.19.1 - Denmark (487 MB indexed), bygg, both tools starting with their inputs evicted from the page cache, median of three alternating single runs (brokkr script bench `vs-osmium`; the full table, method and rerun invocations are in the [performance guide](docs/guide/performance.md)):

| Command | pbfhogg | osmium | speedup | Commit |
|---------|---------|--------|---------|--------|
| cat --type way (raw passthrough) | 85 ms | 1505 ms | 17.8x | `0fcba49c` |
| sort (already sorted, indexdata) | 272 ms | 7727 ms | 28.4x | `0fcba49c` |
| apply-changes (indexdata) | 254 ms | 4580 ms | 18.0x | `0fcba49c` |
| add-locations-to-ways (sparse) ⁵ | 862 ms | 7589 ms | 8.8x | `0fcba49c` |
| add-locations-to-ways (external) ⁵ | 1742 ms | 7545 ms | 4.3x | `0fcba49c` |
| tags-filter -R w/highway=primary | 107 ms | 370 ms | 3.4x | `0fcba49c` |
| tags-filter -R amenity=restaurant | 256 ms | 811 ms | 3.2x | `0fcba49c` |
| inspect tags (every key) | 163 ms | 1037 ms | 6.4x | `0fcba49c` |
| inspect tags --type way | 99 ms | 417 ms | 4.2x | `0fcba49c` |
| getid (9 elements) | 43 ms | 624 ms | 14.4x | `0fcba49c` |
| diff --format osc against a later capture (as derive-changes) ⁶ | 1095 ms | 5014 ms | 4.6x | `5e2295c6` |
| the same without indexdata ⁶ | 1735 ms | 4998 ms | 2.9x | `5e2295c6` |

Times are the tool process's own wall, without the bench's cache-eviction preparation. osmium writes with `--fsync`. Each row is one `brokkr bench --rounds 3 --versus tool vs-osmium` invocation (`scripts/readme-vs-osmium.sh`).

On Japan (2.4 GB indexed), `extract` of the dataset's Tokyo bbox with complete ways takes 2.4 s against osmium's 7.2 s, 2.9x, median of three alternating single runs at `4b08aa07` on bygg (`vs-osmium --row extract`).

⁵ osmium has one add-locations-to-ways mode (run with `--keep-member-nodes`), so both rows time the same osmium command against pbfhogg's two index types.

⁶ The 2026-02-20 Denmark base against the 2026-12-10 Geofabrik capture, gzip OSC out; median of four alternating rounds (`vs-osmium --row derive-changes`).

Library scenarios call the API through the `pbfhogg-harness` worker. List and verify them with the independent driver:

```sh
brokkr run library list
brokkr run library verify repeat-cat --dataset denmark
brokkr run library verify --all --dataset denmark
brokkr bench --iterations 1 library-scenario --scenario repeat-cat --dataset denmark
```

The bench measures whole-worker wall time. Verification and certification belong to the driver. See [the library protocol](reference/library-protocol.md) and [historical per-call measurements](reference/performance/library-capabilities.md).

Development datasets are acquired with
`brokkr run datasets download REGION`.
See [dataset contracts](reference/datasets.md) and
[completed-output promotion](reference/dataset-promotion.md).

The commands listed in [reference/verify.md](reference/verify.md) are cross-validated against osmium on Denmark (`brokkr run verify`); `apply-changes --locations-on-ways` runs on a base that keeps its untagged nodes, with pbfhogg's output held to `check --locations`. See [reference/osmium-parity.md](reference/osmium-parity.md) for the full comparison matrix, [DEVIATIONS.md](DEVIATIONS.md) for intentional behavioral differences, and [CORRECTNESS.md](CORRECTNESS.md) for parser/encoder edge cases. Detailed per-command benchmarks and phase breakdowns are in [reference/performance/README.md](reference/performance/README.md).

Run a workload with `brokkr bench --iterations 1 copy-pbf --dataset denmark`; bare `brokkr bench` lists every registered bench, and `brokkr bench NAME --help` gives its params. Runner options such as `--hotpath`, `--alloc`, `--commit REF` and `--dry-run` go before NAME.

System: every table above on bygg, AMD Ryzen 9 9950X3D2 (16c/32t), 30.5 GiB RAM, NVMe SSD. Measured with brokkr.

## Acknowledgements

pbfhogg started as a fork of [osmpbf](https://github.com/b-r-u/osmpbf/) by Thomas Bruggemann. [osmium-tool](https://osmcode.org/osmium-tool/) and [libosmium](https://osmcode.org/libosmium/) by Jochen Topf are the reference implementation - pbfhogg's CLI covers the same use cases, cross-validated against osmium using [brokkr](https://github.com/folknor/brokkr).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.
