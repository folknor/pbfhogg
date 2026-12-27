# Writing PBF Files

## Overview

Writing a PBF file involves three components:

1. **HeaderBuilder** - constructs the PBF header (bounding box, sort flag, replication metadata)
2. **BlockBuilder** - accumulates elements (nodes, ways, relations) and serializes them into `PrimitiveBlock` bytes
3. **PbfWriter** - handles blob framing, compression, and file output

## HeaderBuilder

Every PBF file starts with an `OsmHeader` blob. `HeaderBuilder` constructs it:

```rust
use pbfhogg::write::HeaderBuilder;

let header_bytes = HeaderBuilder::new()
    .bbox(9.0, 54.0, 13.0, 58.0)  // left, bottom, right, top
    .sorted()                       // declare Sort.Type_then_ID
    .build()?;
# Ok::<(), std::io::Error>(())
```

### Methods

| Method | Description |
|--------|-------------|
| `new()` | Create a blank header builder |
| `bbox(left, bottom, right, top)` | Set the bounding box (f64 degrees); `build()` refuses an inverted, out-of-range or non-finite box |
| `input_bbox(left, bottom, right, top)` | Set the bounding box from a header you read (an input file's box), serialized as read: only a non-finite coordinate is refused, so a passthrough does not fail on data you did not author |
| `sorted()` | Declare elements are sorted by type then ID |
| `source(s)` | Set `source` (field 17), e.g. the URL the data came from |
| `without_source()` | Clear a `source` set earlier on the builder |
| `writing_program(s)` | Override the writing program (default `pbfhogg/<version>`, the library's package version) |
| `build()` | Serialize to protobuf bytes |

A header that carries metadata over from an input file is built by setting each field explicitly (`input_bbox` for the box as read, or `bbox` for one you compute; `source`, `replication_timestamp`, `replication_sequence_number`, `replication_base_url`, `historical`, and `sorted` when the output is sorted). The builder models only those fields and cannot carry unknown or extension fields. An empty `source` or base URL is written as a present, empty field.

## BlockBuilder

`BlockBuilder` accumulates OSM elements and serializes them into `PrimitiveBlock` protobuf bytes. It handles string table construction, delta encoding, and dense node packing automatically. Each block holds up to 8000 entities (matching osmium's limit), and each block contains a single element type.

```rust
use pbfhogg::write::BlockBuilder;

let mut bb = BlockBuilder::new();
```

### add_node

```rust
use pbfhogg::write::BlockBuilder;

let mut bb = BlockBuilder::new();

// add_node(id, decimicro_lat, decimicro_lon, tags, metadata)
// Coordinates are in decimicrodegrees (10^-7 degrees)
// Copenhagen: 55.6761 N, 12.5683 E
bb.add_node(
    1,
    556_761_000,   // lat * 10^7
    125_683_000,   // lon * 10^7
    [("name", "Copenhagen"), ("place", "city")],
    None,          // optional metadata
);
```

Tags are passed as anything implementing `IntoIterator<Item = (&str, &str)>`. Slices, arrays, and vectors of tuples all work:

```rust
use pbfhogg::write::BlockBuilder;

let mut bb = BlockBuilder::new();

// Array of tuples
bb.add_node(1, 556_761_000, 125_683_000, [("name", "Copenhagen")], None);

// Empty tags
bb.add_node(2, 556_000_000, 125_000_000, [], None);

// Vec of tuples
let tags = vec![("highway", "primary"), ("ref", "E47")];
bb.add_node(3, 555_000_000, 124_000_000, tags, None);
```

### add_way

```rust
use pbfhogg::write::BlockBuilder;

let mut bb = BlockBuilder::new();

// add_way(id, tags, refs, metadata)
bb.add_way(
    100,
    [("highway", "residential"), ("name", "Main Street")],
    &[1, 2, 3, 4, 1],  // node ID refs (closed way)
    None,
);
```

### add_way_with_locations

For PBFs with LocationsOnWays (embedded node coordinates in ways):

```rust
use pbfhogg::write::BlockBuilder;

let mut bb = BlockBuilder::new();

// add_way_with_locations(id, tags, refs, locations, metadata)
bb.add_way_with_locations(
    100,
    [("highway", "residential")],
    &[1, 2, 3],
    &[(556_761_000, 125_683_000), (556_800_000, 125_700_000), (556_850_000, 125_750_000)],
    None,
);
```

### add_relation

```rust
use pbfhogg::write::{BlockBuilder, MemberData};
use pbfhogg::MemberId;

let mut bb = BlockBuilder::new();

// add_relation(id, tags, members, metadata)
bb.add_relation(
    200,
    [("type", "multipolygon"), ("landuse", "forest")],
    &[
        MemberData { id: MemberId::Way(100), role: "outer" },
        MemberData { id: MemberId::Way(101), role: "inner" },
    ],
    None,
);
```

### take - flushing blocks

`take()` serializes the accumulated elements and returns the block bytes. Returns `None` if the builder is empty. The builder is reset after `take()` and can be reused.

```rust
use pbfhogg::write::BlockBuilder;

let mut bb = BlockBuilder::new();
bb.add_node(1, 556_761_000, 125_683_000, [("name", "Copenhagen")], None);

if let Some(bytes) = bb.take()? {
    // bytes is a &[u8] containing the serialized PrimitiveBlock
    println!("Block size: {} bytes", bytes.len());
}
# Ok::<(), std::io::Error>(())
```

`BlockBuilder` does not flush by itself. Before each add, check `can_add_node()` / `can_add_way()` / `can_add_relation()`: they return `false` when the block is at its element cap or holds another element type (e.g. switching from nodes to ways), and then you `take()` the block and write it before adding. An add the block cannot take is refused, not encoded: the element is lost, and every later `take()` returns an error, so no output can be completed after the mistake. The same refusal applies to a way whose refs and locations differ in length and a relation member of an unknown type. Always call `take()` after adding all elements to flush the final partial block, and propagate its error. Dropping a builder is cleanup only: whatever it holds, a refusal included, is discarded without an error or a panic, so a refusal reaches you only through `take()`.

### Metadata

Optional metadata can be attached to any element:

```rust
use pbfhogg::write::{BlockBuilder, Metadata};

let mut bb = BlockBuilder::new();

let meta = Metadata {
    version: 1,
    timestamp: 1700000000,  // seconds since Unix epoch
    changeset: 12345,
    uid: 42,
    user: "mapper",
};

bb.add_node(1, 556_761_000, 125_683_000, [("name", "Copenhagen")], Some(&meta));
```

## PbfWriter

`PbfWriter` handles blob framing, compression, and file output. It has pipelined constructors (`to_path`, `to_path_parallel`, `to_path_direct`, `to_path_uring`) and synchronous ones (`to_path_sync`, `to_path_direct_sync`, `new`).

The `to_path*` constructors write the path they are given, in place. To get the guarantees the commands give their outputs - an existing file refused unless replacing it was asked for, a symlink refused, nothing under the final name until the write has succeeded - write through a `pbfhogg::Output`:

```rust
use pbfhogg::host::Diagnostics;
use pbfhogg::{Output, OutputBackend, Overwrite};

// Checks the destination and stages it; cleanup trouble goes to the
// diagnostics given here (`Diagnostics::discard()` to opt out).
let output = Output::new("output.osm.pbf", Overwrite::Refuse, &host.diagnostics)?
    // Before any work: the invocation now owes this output one decision.
    .bind(&host.invocation)?;
let mut writer = output.pbf_writer(
    Compression::default(),
    &header_bytes,
    OutputBackend::Buffered,  // or Parallel, Direct, Uring
    &host,
)?;
// ... write blocks ...
writer.flush()?;              // finishes the file; does not fsync
output.publish()?;            // decides, fsyncs, then renames into place
```

`Output::bind` ties the output to one invocation for good and enlists it in that invocation's publication log (an invocation already sealed refuses it with `ErrorKind::Sealed`); writing and publishing happen on the `BoundOutput` it returns, under that invocation. `BoundOutput::pbf_writer` opens the output's one writing session (refusing a `host` that runs another invocation): the output is published only if that writer's `flush` succeeded and none of its writes failed. Writing to `path()` with a writer of your own is not published at all; for a format that is not PBF use `BoundOutput::writer()`, an `std::io::Write` ended by `OutputWriter::finish`. Both writers observe the invocation on each write (the `PbfWriter` not in its final `flush`), and `publish` refuses a tripped token with `ErrorKind::Cancelled` before it touches anything; once it has decided it completes. Dropping a `BoundOutput` without publishing removes the staging file and records the publication as refused. The command entry points (`transform::sort`, `subset::extract`, ...) take an `Output` (bound to `host.invocation` at entry) or a `BoundOutput` (refused unless bound to `host.invocation`) and publish it themselves.

Every decision is a row of `host.invocation.for_each_publication(...)`: its ordinal (publications of one invocation run one at a time, in ordinal order), whether it was authorized or refused (cancelled, or for another reason), and for each destination what it did - `None`, `Installed`, `Restored` (the previous output was moved aside and put back after a failure) or `Displaced` (it was moved aside and kept in a backup the error names). `Invocation::cancel` refuses every output still pending and returns a `CancelOutcome` saying whether it came before a decision or after one.

### to_path - pipelined parallel compression

Compresses blobs in parallel using rayon, with a dedicated writer thread that reorders results back into sequence order. `to_path_parallel` takes the same arguments and writes the blobs from a pool of threads, for output that a single writing thread cannot keep up with.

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
    Compression::default(),  // zlib level 6
    &header_bytes,
    Executor::Ambient,       // frame on rayon's ambient pool
)?;

let mut bb = BlockBuilder::new();
bb.add_node(1, 556_761_000, 125_683_000, [("name", "Copenhagen")], None);

if let Some(bytes) = bb.take()? {
    writer.write_primitive_block(bytes)?;
}

writer.flush()?;
# Ok::<(), std::io::Error>(())
```

After successful writes, `flush()` checks completion and reports deferred errors. The file-backed pipelines, `to_path_sync` and `to_path_direct_sync` also sync the file. A synchronous `PbfWriter::new` only calls the underlying `Write::flush`, which does not guarantee durability. Dropping a writer without flushing is cleanup only and reports nothing, including a missing tail.

### Executor

Every pipelined constructor (`to_path`, `to_path_parallel`, `to_path_direct`, `to_path_uring`) takes an `Executor` (`pbfhogg::host::Executor`) naming where the framing and compression work runs. `Executor::Ambient` uses whatever rayon pool the calling thread is in, or rayon's global pool off any pool. `Executor::Pool(Arc<rayon::ThreadPool>)` confines the work to a pool you own:

```rust
use std::sync::Arc;
use pbfhogg::Compression;
use pbfhogg::host::Executor;
use pbfhogg::write::{HeaderBuilder, PbfWriter};

let pool = Arc::new(rayon::ThreadPoolBuilder::new().num_threads(4).build()?);
let header_bytes = HeaderBuilder::new().build()?;
let mut writer = PbfWriter::to_path(
    "output.osm.pbf".as_ref(),
    Compression::default(),
    &header_bytes,
    Executor::Pool(Arc::clone(&pool)),
)?;
// ... write blocks, then flush
writer.flush()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Under `Ambient` off any pool, rayon's global pool starts at the first framing job unless something started it earlier. Under glibc, when a pool starts decides which memory its threads reuse: each thread takes its malloc arena at its first allocation, preferring one left by threads that have exited, and rayon workers allocate as they start. A pool started just after another set of worker threads ended takes those threads' arenas and the free memory in them, which stays resident while the pool idles; a pool built before the work starts never takes them. Neither order is better for every workload.

Three things follow from handing the writer a pool:

- Thread-local framing and decompression scratch persists on whichever pool's threads ran it, for as long as those threads live. Release every owner of the pool, including its writers, to let its workers exit and free that scratch; dropping a pool does not join its workers.
- A panic in the framing work is handled by the pool's `panic_handler`. With no handler, rayon aborts the process; with one, the lost blob surfaces as an error from `flush()`.
- A writer driven from a worker of its executor's pool - even a one-thread pool - waits for its framing work cooperatively and cannot deadlock on it. A writer moved between pools mid-stream under `Ambient` is not covered by that wait.

To check where the framing ran, read the writer's invocation counters (`Invocation::for_each_counter`) once it has ended: `writer_payload_framed_on_executor_items` counts the framed payloads whose framing ran on a worker of the writer's executor (for `Pool`, a thread of that very pool), and equals `writer_payload_framed_items` when every one did. A synchronous writer frames on its caller and never adds to it.

However the writer ends - `flush()`, a write that reports the writer thread's failure, or dropping it - it first waits for all the framing work it handed to the pool, on error paths too, so none of it frames or moves the writer's counters afterwards (rayon's own bookkeeping, and a `panic_handler` after a framing panic, may still be running). That wait needs the pool to run the work: off the pool's workers it blocks, so a pool whose every worker is waiting on the thread that ends the writer never lets it return.

### to_path_direct - O_DIRECT writes

Writes with `O_DIRECT`, which keeps a large output from filling the page cache where the filesystem honours it. Requires the `linux-direct-io` feature and a filesystem that [accepts `O_DIRECT`](./advanced.md). The path must be a regular file or absent: a FIFO, socket, device or directory is refused with `OutputError::NotAFile` before it is opened (the same holds for `to_path_uring`).

```rust
use pbfhogg::Compression;
use pbfhogg::host::Executor;
use pbfhogg::write::{HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new().build()?;
let mut writer = PbfWriter::to_path_direct(
    "output.osm.pbf".as_ref(),
    Compression::default(),
    &header_bytes,
    Executor::Ambient,
)?;
// ... write blocks, then flush
writer.flush()?;
# Ok::<(), std::io::Error>(())
```

### to_path_uring - io_uring writes

Uses io_uring `WriteFixed` with pre-registered page-aligned buffers. Requires the `linux-io-uring` feature and Linux 5.1+ with sufficient `RLIMIT_MEMLOCK`.

```rust
use pbfhogg::Compression;
use pbfhogg::host::Executor;
use pbfhogg::write::{HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new().build()?;
let mut writer = PbfWriter::to_path_uring(
    "output.osm.pbf".as_ref(),
    Compression::None,
    &header_bytes,
    Executor::Ambient,
)?;
// ... write blocks, then flush
writer.flush()?;
# Ok::<(), std::io::Error>(())
```

### to_path_sync - synchronous file output

Compresses and writes on the calling thread into a file it creates, through a 256 KiB buffer it owns. `flush()` writes out the buffer and syncs the file, like the pipelined constructors. Useful when one thread drives many outputs at once, where a pipeline per output would multiply threads. No background threads, no rayon.

```rust
use pbfhogg::Compression;
use pbfhogg::write::{HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new().sorted().build()?;
let mut writer = PbfWriter::to_path_sync("output.osm.pbf".as_ref(), Compression::default())?;
writer.write_header(&header_bytes)?;
// ... write blocks, then flush (which syncs the file)
writer.flush()?;
# Ok::<(), std::io::Error>(())
```

`to_path_direct_sync` takes the same arguments and writes with O_DIRECT. It needs what `to_path_direct` needs. Nothing can be written after its `flush()`.

### new - synchronous mode

For tests, small PBFs, or any `Write` implementation (in-memory buffers, network streams). No background threads, no rayon.

```rust
use pbfhogg::Compression;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new().sorted().build()?;
let mut buf = std::io::Cursor::new(Vec::new());
let mut writer = PbfWriter::new(&mut buf, Compression::default());
writer.write_header(&header_bytes)?;

let mut bb = BlockBuilder::new();
bb.add_node(1, 556_761_000, 125_683_000, [("name", "Test")], None);
if let Some(bytes) = bb.take()? {
    writer.write_primitive_block(bytes)?;
}
writer.flush()?;

let pbf_bytes = buf.into_inner();
println!("Wrote {} bytes", pbf_bytes.len());
# Ok::<(), std::io::Error>(())
```

Note: with `new()`, `to_path_sync()` and `to_path_direct_sync()`, you must call `write_header()` explicitly before writing data blocks. The pipelined constructors write the header automatically.

## Compression

The `Compression` enum controls blob compression:

| Mode | Description |
|------|-------------|
| `Compression::Zlib(ZlibLevel)` | Zlib, which osmium writes by default too. Level 0-9, 6 is the default. |
| `Compression::Zstd(ZstdLevel)` | Zstd. Check that whatever reads the file supports it: libosmium 2.23 refuses it. |
| `Compression::None` | No compression, for intermediate files or a filesystem that compresses. |

The levels are checked types: `Compression::zlib(level)` and `Compression::zstd(level)` (or `ZlibLevel::new` / `ZstdLevel::new`) return an error for a level the backend does not support, zlib outside 0-9 and zstd outside the linked zstd library's own range, so a writer is never handed a level that fails while encoding. Parsing a spec string (`"zlib:9"`, `"zstd:19"`) goes through the same checks.

`Compression::default()` is zlib level 6 (`Compression::Zlib(ZlibLevel::DEFAULT)`).

The pipelined constructors compress the blocks on the workers of their `Executor`, beside the thread that writes, so what a mode costs in time depends on whether these keep up. The synchronous ones compress on the calling thread. [Performance](./performance.md#write-throughput) has a comparison.

Zlib uses `zlib-rs`, which is pure Rust. Zstd uses libzstd, so building pbfhogg needs a C compiler, whichever mode you use.

## Writer methods

| Method | Description |
|--------|-------------|
| `write_header(&[u8])` | Write the OsmHeader blob (`new`, `to_path_sync` and `to_path_direct_sync` only; the pipelined constructors do this automatically) |
| `write_primitive_block(&[u8])` | Write an OSMData blob from serialized `PrimitiveBlock` bytes |
| `write_raw(&[u8])` | Write pre-framed raw bytes (for blob passthrough without re-compression) |
| `flush()` | Drain the pipeline and finalize the file. Must be called before dropping the writer. |

### Raw passthrough

`write_raw` accepts pre-framed blob bytes (header + compressed data) and passes them through without decompression or re-compression. Commands like `apply-changes` and `sort` can copy unmodified blobs in the same way, and need not decode them where the input's order and indexes allow it.

## Complete example

Reading a PBF, filtering ways, and writing the result:

```rust
use pbfhogg::{Compression, Element, ElementReader};
use pbfhogg::host::Executor;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

let reader = ElementReader::from_path("crates/lib/tests/test.osm.pbf")?;

let mut header = HeaderBuilder::new().sorted();
if let Some(b) = reader.header().bbox() {
    header = header.input_bbox(b.left, b.bottom, b.right, b.top);
}
let header_bytes = header.build()?;

let mut writer = PbfWriter::to_path(
    "highways.osm.pbf".as_ref(),
    Compression::default(),
    &header_bytes,
    Executor::Ambient,
)?;

let mut bb = BlockBuilder::new();
// The closure cannot return an error, so keep the first one and stop writing.
let mut failed = None;

reader.for_each(|element| {
    if failed.is_some() {
        return;
    }
    if let Element::Way(way) = element {
        let is_highway = way.tags().any(|(k, _)| k == "highway");
        if is_highway {
            // Flush a full block before adding to it
            if !bb.can_add_way() {
                let flushed = match bb.take() {
                    Ok(Some(bytes)) => writer.write_primitive_block(bytes),
                    Ok(None) => Ok(()),
                    Err(e) => Err(e),
                };
                if let Err(e) = flushed {
                    failed = Some(e);
                    return;
                }
            }
            let tags: Vec<(&str, &str)> = way.tags().collect();
            let refs: Vec<i64> = way.refs().collect();
            bb.add_way(way.id(), tags, &refs, None);
        }
    }
})?;
if let Some(e) = failed {
    return Err(e.into());
}

// Flush the final partial block
if let Some(bytes) = bb.take()? {
    writer.write_primitive_block(bytes)?;
}
writer.flush()?;
# Ok::<(), std::io::Error>(())
```
