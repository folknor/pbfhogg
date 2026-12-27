/*!
A fast reader and writer for the OpenStreetMap PBF file format (\*.osm.pbf), and
operations on such files: extracts, filters, changes, checks and more.

Unix only. Positional reads and resource limits use Unix APIs (`libc` and
`std::os::unix`) without a platform shim, so non-Unix targets do not build; no
port is planned.

## Usage

Add this to your `Cargo.toml` to get all operations of the library:

```toml
[dependencies]
pbfhogg = "0.7"
```

To read and write PBF files without the operations, turn the default features off.
(In 0.7, change files and most commands still come along.)

```toml
[dependencies]
pbfhogg = { version = "0.7", default-features = false }
```

To do more, name the features for what your program does. This one cuts
regions out of PBFs:

```toml
[dependencies]
pbfhogg = { version = "0.8", default-features = false, features = ["subset"] }
```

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

The documentation of the module that a feature enables has an example. That of
`changes`, `subset`, `transform`, `inspect` and `geojson` begins with a table of
what the module can do. Most operations take a [`Host`](crate::host::Host), which says what
they may do to the process they run in. The list of modules at the end of this page
links to those whose features are on in this build of the documentation.

Building needs a C compiler, for libzstd, and no `protoc`.

## Example: Count ways

Both examples read the test file shipped in the source tree. Replace
`tests/test.osm.pbf` with the path to your own PBF in an application.

```rust
use pbfhogg::{ElementReader, Element};

let reader = ElementReader::from_path("tests/test.osm.pbf")?;
let mut ways = 0_u64;

// Increment the counter by one for each way.
reader.for_each(|element| {
    if let Element::Way(_) = element {
        ways += 1;
    }
})?;

println!("Number of ways: {ways}");
# assert_eq!(ways, 1);
# Ok::<(), pbfhogg::Error>(())
```

## Example: Count ways in parallel

In this second example, we also count the ways but make use of all cores by
decoding the file in parallel:

```rust
use pbfhogg::{ElementReader, Element};

let reader = ElementReader::from_path("tests/test.osm.pbf")?;

// Count the ways
let ways = reader.par_map_reduce(
    |element| {
        match element {
            Element::Way(_) => 1,
            _ => 0,
        }
    },
    || 0_u64,      // Zero is the identity value for addition
    |a, b| a + b   // Sum the partial results
)?;

println!("Number of ways: {ways}");
# assert_eq!(ways, 1);
# Ok::<(), pbfhogg::Error>(())
```

## Example: Write a PBF file

Build blocks with [`BlockBuilder`](crate::write::BlockBuilder) and write them with [`PbfWriter`](crate::write::PbfWriter):

```rust,no_run
use pbfhogg::Compression;
use pbfhogg::host::Executor;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new()
    .bbox(9.0, 54.0, 13.0, 58.0)
    .sorted()
    .build()?;
// `Executor::Ambient` frames on rayon's ambient pool; pass
// `Executor::Pool(pool)` to confine the work to a pool of your own.
let mut writer = PbfWriter::to_path(
    "output.osm.pbf".as_ref(),
    Compression::default(),
    &header_bytes,
    Executor::Ambient,
)?;

let mut bb = BlockBuilder::new();
bb.add_node(1, 556_761_000, 125_683_000, [("name", "Copenhagen")], None);

// Flush the block to the writer - compression dispatches to the executor
if let Some(block_bytes) = bb.take()? {
    writer.write_primitive_block(block_bytes)?;
}
writer.flush()?;
# Ok::<(), pbfhogg::Error>(())
```

## Example: Inspect an error

Nearly everything that can fail returns [`Error`], which keeps the typed
[`ErrorKind`] and - for failures detected by the framing layer - the byte
offset in the input. (Compression levels and geocode queries have small error
types of their own.) A conversion to `std::io::Error` (via the [`From`] impl)
hides both, so match on the kind instead:

```rust
use pbfhogg::{ElementReader, ErrorKind};

match ElementReader::from_path("does-not-exist.osm.pbf") {
    Ok(_reader) => {}
    Err(e) => {
        if let ErrorKind::Io(io_err) = e.kind() {
            println!("I/O error: {io_err}");
        }
        if let Some(offset) = e.byte_offset() {
            println!("detected at byte {}", offset.0);
        }
    }
}
```

## Example: Write to memory

For tests or small PBFs, use [`PbfWriter::new`](crate::write::PbfWriter::new) with any [`Write`](std::io::Write) impl:

```rust,no_run
use pbfhogg::Compression;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

let header_bytes = HeaderBuilder::new().sorted().build()?;
let mut buf = std::io::Cursor::new(Vec::new());
let mut writer = PbfWriter::new(&mut buf, Compression::default());
writer.write_header(&header_bytes)?;

let mut bb = BlockBuilder::new();
// ... add elements, write blocks synchronously ...
writer.flush()?;
# Ok::<(), pbfhogg::Error>(())
```
*/

#![recursion_limit = "1024"]
// docs.rs sets `docsrs` and builds on nightly: its pages then say which
// features an item behind a gate needs. The settings are in Cargo.toml.
#![cfg_attr(docsrs, feature(doc_cfg))]
// Library code never writes stdout or stderr (ADR-0016): diagnostics go through
// the host, debug output through `crate::debug`. Crate-level so it binds the
// library target only (not pbfhogg-cli, examples, benches or `crates/lib/tests/`, which are
// separate crates); `not(test)` leaves the library's own unit tests free to print.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]
// The filesystem choke points `clippy.toml` lists (outputs through
// `crate::output`, scratch through `crate::scratch`, inputs through
// `crate::read::input`, which names the path in a failure) bind the whole
// library, so a module added anywhere is covered without anyone remembering to
// opt it in. `output` and `scratch` are the owners and allow the lint
// module-wide; every other exemption sits on the one statement or the
// one-call helper that makes the privileged call, with its reason beside it.
// `not(test)`: unit-test fixtures build their inputs directly; `--all-targets`
// still lints the shipped library target under the deny.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

// Module tree
// A shared helper may lose its last caller in a partial build. Keep the
// allowances on shared leaves, or individual items where a module also
// owns children. The full commands build checks them all.
pub(crate) mod blob_meta;
#[cfg(feature = "changes")]
pub mod changes;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "inspect",
    feature = "geojson"
))]
pub(crate) mod commands;
#[cfg(any(feature = "changes", feature = "inspect", test))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod content;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod coord_fmt;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod coord_pack;
// Sidecar counter machinery: declared counter sets, the shared max update and
// the shared stopwatch for timed counters.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod counters;
// Public for `InstrumentSink`, the caller's side of a run's instrumentation,
// and `MarkerFifo`, the sidecar sink the separate `pbfhogg-cli` crate opens;
// the library never reads `BROKKR_MARKER_FIFO` itself.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub mod debug;
// The one owner of `O_DIRECT` opens and of the alignment direct I/O keeps.
pub(crate) mod direct_io;
mod element_id;
mod element_kind;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod error;
// The one owner of `posix_fadvise`: page-cache advice on the library's own
// descriptors.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod fadvise;
pub mod geo;
pub mod geocode_index; // format is always available; its module docs name the reader's and builder's features
#[cfg(feature = "geojson")]
pub mod geojson;
#[cfg(any(
    feature = "subset",
    feature = "transform",
    feature = "inspect",
    feature = "geojson",
    feature = "geocode-builder",
    test
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod idset;
#[cfg(feature = "inspect")]
pub mod inspect;
// The one way the library builds a rayon pool: its workers are joined before
// the call that built it ends.
pub(crate) mod joined_pool;
// The one ordered worker pool and its admission gate: every pool that hands
// results to the calling thread in schedule order bounds them through it.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod ordered_pool;
#[cfg(feature = "osc")]
pub mod osc;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod osm_id;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod output;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod owned;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod parallelism;
#[doc(hidden)]
pub mod path_guard;
mod publication;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod read;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod reorder_buffer;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod retention;
pub(crate) mod scan;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub mod scratch;
#[cfg(feature = "subset")]
pub mod subset;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "inspect",
    feature = "geojson",
    test
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod tag_expr;
// The one way the library opens a scope of `std` worker threads: every thread
// is joined, thread-local destructors included, before the scope returns.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod threads;
// Shared with the CLI's `inspect tags` printer; not a library API.
#[cfg(any(feature = "changes", feature = "inspect", test))]
#[doc(hidden)]
pub mod text_quote;
// Shared unit-test skip reporting and platform probes.
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(any(
    feature = "osc",
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "inspect",
    feature = "geojson",
    test
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod timestamp;
#[cfg(feature = "transform")]
pub mod transform;
// Every performance and behaviour tunable lives here; public ones are
// re-exported from the paths they were public at.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod tunables;
pub mod write;

// ---------------------------------------------------------------------------
// Public API re-exports
//
// Every public item has one public path (ADR-0012), held by the source-policy
// rule `public_surface`. The root has what a reader of PBFs needs and what
// several jobs share: inputs, outputs, elements, errors, how output is
// compressed. What belongs to one job is in the public module of that job.
// ---------------------------------------------------------------------------

pub use blob_meta::{BlobBbox, BlobFilter};
pub use element_id::ElementId;
pub use element_kind::{ElementKind, ElementKindSet};
pub use error::{
    BlobError, Error, ErrorKind, KindContradiction, OutputError, OversizePart, Result,
    StagingProblem, Unresolved,
};
pub use output::{
    BindOutput, BindOutputSet, BoundOutput, BoundOutputDir, BoundOutputSet, DirWriter, Output,
    OutputDir, OutputSet, OutputWriter, Overwrite, Staging, Validator,
};
pub use owned::{ParseTypeFilterError, TypeFilter};
pub use parallelism::Parallelism;
pub use publication::{CancelOutcome, Decision, Effect, Publication, PublishedMember};
pub use read::blob::{
    Blob, BlobDecode, BlobHeader, BlobReader, BlobReaderSource, BlobType, ByteOffset,
    MAX_BLOB_DATASIZE, MAX_BLOB_HEADER_SIZE, MAX_BLOB_MESSAGE_SIZE, SeekableBlobReader,
};
pub use read::block::{
    BlockElementsIter, BlockType, GroupIter, GroupNodeIter, GroupRelationIter, GroupWayIter,
    HeaderBBox, HeaderBlock, HeaderFeature, PrimitiveBlock, PrimitiveGroup, ValidatedWay,
    WayProjection,
};
pub use read::dense::{
    DenseColumns, DenseNode, DenseNodeInfo, DenseNodeInfoIter, DenseNodeIter, DenseRawTagIter,
    DenseTagIter,
};
pub use read::elements::{
    Element, Info, MemberId, MemberType, Node, RawTagIter, RelMember, RelMemberIter, Relation,
    TagIter, Way, WayNodeLocation, WayNodeLocationsIter, WayRefIter,
};
pub use read::file_reader::FileReader;
pub use read::input::{InputFile, InputSource, PinnedInput};
pub use read::probe::{BlobIndexProbe, ProbeBlobIndexesOptions, probe_blob_indexes};
pub use read::reader::{ElementReader, PipelinedBlocks};

#[cfg(any(feature = "subset", feature = "transform"))]
pub use commands::clean::CleanAttrs;
// The command line's `--output-header` entry.
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
#[doc(hidden)]
pub use commands::header_overrides::OutputHeaderEntry;
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
pub use commands::header_overrides::{FieldOverride, HeaderOverrides};
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "inspect",
    feature = "geojson"
))]
pub use tag_expr::TagExpression;
// The expressions file of the command line's tag filters.
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "inspect",
    feature = "geojson"
))]
#[doc(hidden)]
pub use tag_expr::read_expressions_file;
pub use write::compression::{Compression, CompressionError, ZlibLevel, ZstdLevel};
pub use write::options::OutputBackend;

// Short paths for the crate's own modules (`crate::blob`, `crate::writer`).
pub(crate) use read::{blob, block, elements, file_reader, frame};
pub(crate) use write::block_builder;
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
pub(crate) use write::file_writer;
#[cfg(any(feature = "changes", feature = "subset", feature = "transform", test))]
pub(crate) use write::writer;

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub mod host;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub mod process;

#[cfg(pbfhogg_test_hooks)]
#[doc(hidden)]
pub mod test_hooks;

#[doc(hidden)]
pub use tunables::GEOCODE_QUERY_BATCH_SIZE;

#[doc(hidden)]
pub use tunables::{
    TEST_CHILD_BUDGET, TEST_CHILD_CAPTURE_CHUNK, TEST_CHILD_CAPTURE_EDGE, TEST_CHILD_CLEANUP,
    TEST_CHILD_POLL, TEST_CHILD_TIMEOUT, TEST_FD_ADMISSION_BOUND, TEST_HANG_BOUND,
    TEST_HANG_REPORT_GRACE, TEST_HEAVY_RUN_FDS, TEST_LIGHT_FD_GRANT, TEST_LIGHT_FD_RESERVE,
    TEST_OBSERVE_BOUND, TEST_RENDEZVOUS_BOUND, TEST_RUNNER_WATCHDOG,
};
