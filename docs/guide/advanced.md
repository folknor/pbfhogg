# Advanced Topics

## Indexdata

A blob header can record the element type and ID range of a nonempty blob holding a single kind of element. Only node blobs can also carry a bounding box. The writer omits the tag key list if it would overflow the header. Standard PBF readers silently skip these fields per protobuf wire format rules.

This metadata enables commands to skip decompression of irrelevant blobs entirely. For example, `apply-changes` classifies blobs in O(1) without decompressing them and passes the blobs a diff does not touch through as raw bytes. `tags-filter` skips blobs that provably lack required tag keys.

Generate an indexed PBF:

```sh
pbfhogg cat input.osm.pbf -o indexed.osm.pbf
```

Plain `cat` can scan a blob and add indexdata without recompressing its payload. A blob mixing element kinds can require re-encoding, as can cleaning or repairing data.

Which commands need indexdata, and what each does without it, is in [Indexdata](./indexdata.md#which-commands-require-indexdata).

## O_DIRECT for planet-scale I/O

Planet-scale operations read and write 80 GB+, polluting the entire page cache and evicting useful data from co-resident processes. The `linux-direct-io` feature enables `--direct-io` to bypass the page cache on supported paths. The [I/O capability matrix](../cli/commands.md#io-capability-matrix) lists which reads and writes use it; several bulk read paths remain buffered.

```sh
pbfhogg apply-changes base.osm.pbf changes.osc.gz -o output.osm.pbf --direct-io
```

The filesystem must accept O_DIRECT. If it refuses the open as unsupported, or reports an alignment that pbfhogg's buffers cannot keep, the command fails with exit code 3, and the library with `ErrorKind::PlatformUnsupported`. A filesystem can also accept it and still go through the page cache, as tmpfs does since Linux 6.6; before, it refused. The intended benefit is cache hygiene at planet scale, not wall time; whether it is faster or slower than buffered I/O depends on the command and the host, so measure on yours.

## io_uring writes

The `linux-io-uring` feature replaces the synchronous writer thread with io_uring `WriteFixed` and pre-registered page-aligned buffers. Requires Linux 5.1+ and an `RLIMIT_MEMLOCK` that holds the fixed 16 MiB registered pool (64 buffers of 256 KiB). A low limit can give exit 3, but ring setup on older kernels or another writer using the shared allowance can give exit 2. See [Configuration](./configuration.md). Unchanged blobs that `apply-changes`, `sort` and `cat --dedupe` copy from the input are read asynchronously on the same ring, several at once, on Linux 5.6 and later; older kernels read them one at a time on the writer thread.

```sh
pbfhogg apply-changes base.osm.pbf changes.osc.gz -o output.osm.pbf --io-uring
```

Whether it beats buffered writes depends on output size and host: when the page cache absorbs the whole output, buffered writes keep up. See [Performance](./performance.md).

## Embedding pbfhogg

Nearly everything that the commands do, a program can do with the library. From 0.8 the operations are in the modules `pbfhogg::changes`, `subset`, `transform`, `inspect` and `geojson`, each brought by the [feature](./install.md#features) of its name, and the [API documentation](https://docs.rs/pbfhogg) of a module begins with a table that gives the function for each command. The geocode index is [below](#build-geocode-index). This section covers what the library asks of the program around it.

The library never mutates process state, reads the environment or writes to stderr on its own (ADR-0016). Every operation takes a `&pbfhogg::host::Host`, which has no default: the caller states each policy that the CLI decides for itself. The [documentation of `Host`](https://docs.rs/pbfhogg/latest/pbfhogg/host/struct.Host.html) shows one that suits most programs. `Host`'s public fields, with the CLI's choice for each:

| Field | What it decides | The CLI's choice |
|-------|-----------------|------------------|
| `process: Arc<dyn ProcessActions>` | Process-wide actions, invoked at the exact point a command needs them: `fd_allowance(wanted)` before a run that holds many descriptors, answering with an `FdReservation` of how many it may open on top of those already open, which the command holds while those descriptors are open and drops after. A snapshot of the open descriptors (`FdReservation::unreserved`, what `NoProcessActions` answers) lets two concurrent calls see the same free descriptors; a caller running descriptor-heavy calls concurrently shares one `host::FdPool` across their hosts, whose grants come out of one caller-sized budget and return to it when each reservation drops, so the calls' grants never sum past it whatever their timing. The budget covers only the asked-for descriptors (`cat`'s pins and `cat --dedupe`'s pass-2 sources, a multi-region `extract`'s per-region writers, external `add-locations-to-ways`' stage-1 shard files); everything else every concurrent call opens stays the caller's to fit under the soft limit less the budget, a multi-region extract's per-output staging descriptors included, which are opened when the caller builds its `OutputSet`. The library never raises the limit itself: `cat` holds a descriptor per distinct input for its whole run, and `subset::extract_many` a writer per region, and each refuses up front, naming the remedy, when the answer is short, so an embedding program that cats many files or extracts many regions raises its own soft limit or grants more | `fd_allowance` raises the soft `RLIMIT_NOFILE` to the hard cap and subtracts the descriptors already open (`process::raise_nofile_to_hard_cap`) |
| `resources: Arc<dyn Resources>` | Thread counts and memory budgets, probed where each command sizes them | `MachineProbe` (`available_parallelism`, `MemAvailable` from `/proc/meminfo`, on Linux capped by the visible cgroup v2 `memory.max - memory.current` headroom) |
| `diagnostics: Diagnostics` | Where progress lines, warnings, notes and summaries go, one event per line | A sink that prints each event as one stderr line, with `Warning:` before warnings and `Note:` before notes |
| `page_cache: PageCachePolicy` | Whether host-bound buffered blob and element readers advise dropping input pages behind the read head (in `FileReader`'s positional mode too); raw-frame walks and scheduled positional body reads retain them (see below) | `Evict` |
| `executor: Executor` | Which rayon pool runs the library's shared rayon tasks: writer framing and the parallel-iterator work in repack, degrade, simple extract, the geocode index builder and merge-changes, and the batch workers of merge-changes and the OSC tags-filter (with a fixed limit of `n` jobs, at most `n` of those jobs run at once on it). It does not confine all library computation: dedicated pipelines (the pipelined reader's decode pool, the ordered and classify worker pools, per-stage threads) create their own workers for the call or the returned session, sized from explicit options, `resources` or fixed constants. Every thread the library starts itself is joined before the call ends, unwinding included - for a session such as `into_blocks_pipelined` or a writer, before its end or drop returns - so none of them, nor their thread-local destructors, are still running afterwards; a sink callback that runs on one of them must not leave work there that waits for the call to end (see `debug::InstrumentSink`). The executor's own workers are the caller's and outlive every call. `resources` is sizing input, not an aggregate concurrency limit | `Ambient` |
| `invocation: Invocation` | The run itself: its cancellation token and its counters. `Invocation::cancel` (from any thread) makes the run stop at its next checkpoint - a blob read or dispatched, a pool result received, a stage boundary, an output write, the publication decision - remove its staging and scratch, publish nothing and return `ErrorKind::Cancelled` (`Error::is_cancelled`); it also refuses every output bound to the invocation and not yet decided, and returns a `CancelOutcome` saying whether it came before a decision (`BeforeDecision`), after one (`AfterDecision`: that publication completes) or with none in sight. Every publication decision of the invocation is a row of `Invocation::for_each_publication`. Every pass of the run records its engine counters (`pipeline_*`, `ordered_pool_*`, `classify_unordered_*`, `writer_*`, `fadvise_failures`, `fadvise_input_evictions`, every input page-cache eviction it asked for, which stays 0 under `PageCachePolicy::Keep`, and `fadvise_scratch_evictions`, every eviction of its own scratch files it asked for, under either policy, and `fadvise_willneed_wait_ns`, the time spent in its read-ahead advice calls) into it, readable with `Invocation::for_each_counter`. Phase markers and counter samples go to the invocation's `debug::InstrumentSink`, if it was built with `Invocation::with_sink`; `Invocation::new()` emits nothing. Several invocations sharing one sidecar FIFO each own their own `debug::CallSink`, from `MarkerFifo::call(CallId::new("...")?)?` (an id is issued once per FIFO) handed to `Invocation::with_call_sink(sink, tap)`, which tags their lines with the call id on the FIFO's one descriptor and clock (`MarkerFifo::now_us` reads that clock for a call's start and end); the optional `tap` sees every ordinary record after the sink. `Invocation::seal()` ends an invocation without waiting (ADR-0020): it returns `SealOutcome::Sealed` with the final snapshot of its counters once no call is in progress and nothing issued to the caller (a block iterator, a writer, a bound output, a kept block) is alive, `Outstanding` with that census while something is, or `Refused` with the reason (a call in progress, as from inside a callback, among them). A seal of an invocation with a call sink ends its stream: every snapshot counter as a sealing emission, then the terminal record, accounted in `Invocation::stream_account()`. A sealed invocation admits nothing more: every entry under it returns `ErrorKind::Sealed`, and `cancel` returns `CancelOutcome::Ended`. Tripping is permanent and the counters only grow: give each independent run a fresh `Invocation::new()`. The `hotpath` and `hotpath-alloc` profiling features are outside this: their state is process-wide (and `hotpath-alloc` installs nothing itself; the CLI sets the counting global allocator), so their reports mean one run per process | A fresh token per process, tripped by the first SIGINT or SIGTERM (exits 130 or 143, ADR-0019), with a `debug::MarkerFifo` sink when `BROKKR_MARKER_FIFO` names one, on whose process stream the CLI also marks its command interval itself (`CLI_COMMAND_START` / `CLI_COMMAND_END`, see the CLI reference's "Sidecar marker FIFO") |

`NoProcessActions` leaves the process alone, `Fixed` supplies fixed resource values, `Diagnostics::discard()` drops every event, and `PageCachePolicy::Keep` prevents input eviction advice but still allows scratch eviction - the shape a long-running host process usually wants. Concurrent runs in one process can be kept apart: each run owns its own scratch directory, so two runs never share a scratch file, and give each run its own `Invocation`, and its counters, its instrumentation stream and its once-only diagnostics stay its own. A `Diagnostics` is only where events go: runs may share one (or clones of one), and each still reports its own warnings, but a sink shared between runs receives their events interleaved, so give each run its own `Diagnostics` to keep its events apart. The diagnostics a run reports only once (a missing-indexdata note, an unrecognised-indexdata warning, a writer degradation) are once per `Invocation`: two runs under one token, concurrent or one after the other, are one invocation, add into the same totals and report each such diagnostic once between them. Two publications under one token run one at a time, decision through completion, so their ordinals are their execution order and each `PUBLISH_START` .. `PUBLISH_END` span on the stream carries its own `publish_sync_*` samples. Two calls belong at the end of a run, once its writers are finished and before `Invocation::seal`: `Invocation::emit_counters()` sends the run's totals to its instrumentation sink, and `Host::report_degradations()` tells its diagnostics what worked in a poorer way than it could have, such as blobs written without their list of tag keys. No operation calls them, since a run can be several operations. To collect several runs in one place, give each its own sink that tags what it forwards; a sink's calls carry no run identity, arrive from many threads at once (and from destructors during unwinding), must be prompt, and must not call back into the library under the same invocation. A panic in a sink, instrumentation or diagnostic, switches that sink off and the run carries on; a diagnostic sink is switched off for the `Diagnostics` it was handed to and that handle's clones (not for another `Diagnostics::new` over the same sink), and `Diagnostics::sink_failed` then reports that its events are incomplete. A sink's own destructor must not panic. The allocator (`*_mallinfo_*`) and page-fault counters observe the whole process at the run's phase boundaries, so a concurrent run's work shows in them. Thread-local scratch peaks (`pipeline_scratch_st_capacity_peak_bytes`, `pipeline_scratch_gr_capacity_peak_bytes`) are the largest capacity any one decode worker of the invocation's reads reached, observed as each blob ends before an outlier list is released, and `pipeline_scratch_pool_capacity_peak_bytes` is the largest accounted total of one read's decode workers, sampled at the same points, a released list leaving the total (allocated capacity, not resident memory; reads that overlap are not added together); each read has its own decode pool, joined before the read ends, so they never carry over from another run.

`page_cache` controls input eviction by reader, not by command. On Linux,
`BlobReader::open_with` and the command blob/element readers built on it
honour `Host::page_cache`: `Evict` advises dropping the consumed prefix after
copying a payload out; `Keep` issues no input eviction advice. Header-only
advances and `skip_frame_payload` do not themselves request eviction; on a
stream a later payload read can advise away that earlier prefix. A selective
read of a regular file, which reads by position, advises away only the runs of
frames it read whole, not the headers of those it passed over. This
also covers sequential and pipelined element iteration. Public readers opened
without a host keep pages unless eviction is explicitly enabled. Advice is
best effort, not a guarantee that pages leave memory.

The other input walkers deliberately retain cached pages when they read
through the page cache, under either policy:

| Walker | Users and reason to retain pages |
|--------|---------------------------------|
| Sequential walks over raw frames | `cat` passthrough and type filtering, cat reindex, degrade, `check --index`, and `getid --invert` on indexed input. A walk that reads the whole file [reads ahead](./performance.md#read-ahead-on-buffered-input) on buffered input; the type-filtering walk reads a regular file in the positional mode, by exact reads of the frames it keeps, with readahead advised off. With `--direct-io`, `check --index` and plain `cat` passthrough on regular files use leased direct extents with read-ahead; every other direct stream on a regular file can start reading ahead once it is past its first 256 KiB. See the [I/O capability matrix](../cli/commands.md#io-capability-matrix) for the other direct paths. |
| Input-front probes | Header and indexdata probes read bytes the following pass can reuse. Evicting after a probe would discard that reuse. |
| `HeaderWalker`, including its inline `pread_data` reads | Header/schedule scans for getid (`--add-referenced`), inspect, checks, extract, tags-filter, sort/merge, apply-changes, renumber, add-locations-to-ways and geocode index building. The pages a walk reads stay in the page cache, where a later pass can find them; the walk's own payload buffers are not handed to later passes. A schedule producer advancing past a blob does not mean its consumers have read it. |
| Positional body/frame reads through `InputFile`, shared file descriptors and `ReadBuf`, including classify pools and range-copy/splice routes | Scheduled consumers in the commands above, including cat's cleaning path, can read out of order, overlap, or revisit input in later passes. They have no single consumed prefix that is safe to evict on behalf of all consumers. |

A command can combine these walkers with evicting blob/element passes, so its
`fadvise_input_evictions` count describes only advice actually requested by
those passes. In particular, raw cat and cat reindex request none even under
`Evict`. `Keep` prevents input eviction advice throughout; it does not prevent
scratch eviction. `O_DIRECT` readers bypass the page cache rather than issuing
input eviction advice, subject to the filesystem caveats above. No read path
promises to evict every page a command brought into cache.

Scratch is not a `Host` policy: some entry points that write scratch (`transform::add_locations_to_ways`, `changes::derive_changes`, `geojson::locate_and_export_ways`, `geocode_index::builder::build_geocode_index`) take a `pbfhogg::scratch::RunScratch` by value. `changes::diff` and `changes::diff_stats` write none and take none, at any worker count. `changes::merge_changes` takes it as an `Option`: it is required exactly when `MergeChangesOptions::requires_scratch(input_count)` is true (several inputs, unless set to one worker with `Parallelism::from_jobs(1)`). `changes::simplify_changes` writes none and takes none. `RunScratch::create(parent, &host)` checks that `parent` exists and is writable, makes the run's `.pbfhogg-run-*` directory in it, and removes the directory when the guard drops (a removal that fails is reported through `host.diagnostics` with the path left behind). Create it before opening any input, so a bad scratch location fails first. `scratch::find_stale(dir)` returns a typed `StaleScan` of what crashed runs left in a directory and `scratch::report_stale` renders it as warnings; nothing is ever deleted, and a `StaleKind::OutputBackup` entry can be the only copy of a previous output. The scratch parent and the path to it are trusted: they must stay stable for the run.

Neither the library nor the CLI changes allocator settings, and the library raises no allocator event: glibc's settings are process-global, so a program that wants one sets it once at start. `process::cap_malloc_arenas` (a `mallopt(M_ARENA_MAX, 2)` call, which overrides `GLIBC_TUNABLES=glibc.malloc.arena_max` for the rest of the process and cannot be raised again) and `process::set_mmap_threshold` (which overrides `glibc.malloc.mmap_threshold` and switches off glibc's sliding threshold) are there for a program that does. Two arenas make every worker's larger allocations queue on two locks: at planet, the re-encoding commands took 10 to 82 % more wall with them, and apply-changes twenty times as long, so cap arenas only for a workload measured to need it. glibc's sliding mmap threshold keeps freed blob-scale buffers resident in the arenas, which at planet raised multi-phase commands' peak memory by 4 to 41 %; a fixed threshold buys some of that back but costs wall where buffers are allocated per blob, and no value measured was better on every command ([reference/performance/memory.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/memory.md), "glibc's sliding mmap threshold across commands").

## Compression modes

The values `--compression` accepts, and which blobs it reaches, are in the CLI reference's [Common flags](../cli/commands.md#common-flags). `zlib` is the default, and what osmium writes by default. `none` is for intermediate files, or a filesystem that compresses. `zstd` is for files whose readers support it: libosmium 2.23 refuses it. How they compare in size and time depends on the data, the level and the host.

Zlib uses `zlib-rs`, which is pure Rust. Zstd uses libzstd, so building pbfhogg needs a C compiler, whichever mode you use.

## Add-locations-to-ways index types

`add-locations-to-ways` embeds node coordinates in ways. It supports two index strategies, chosen between at runtime by `auto`, the default, or named with `--index-type`:

```sh
pbfhogg add-locations-to-ways input.osm.pbf -o output.osm.pbf --index-type external
```

Which to choose:

- **auto** (the default) to let the run decide: unsorted or unindexed input goes to sparse, and sorted, indexed input to external when the estimated store exceeds a fixed share of the page-cache budget. Where that budget cannot be read from the host (every non-Linux host, some containers) or available memory is under about 3 GiB, it stays on sparse. The choice is reported on stderr. Its estimate counts every node, so a sorted file of mostly standalone nodes can be sent to external needlessly; name sparse there.
- **sparse** when the referenced nodes' working set (about 8 bytes per referenced node) fits the page cache. It accepts unsorted input. Wholly unindexed input needs `--force`, which excludes `--inject-prepass`. Partially indexed input is refused. With `--inject-prepass` its first pass also remembers which referenced nodes are shared, so its ID-set memory can approach double what it is without that flag.
- **external** when it does not: bounded memory at the cost of heavy scratch-disk use. It needs sorted input with indexdata.

The flag's exact contract is in the CLI reference's [add-locations-to-ways](../cli/commands.md#add-locations-to-ways) section; how each backend works, and the full routing rule, in [pipeline.md](https://github.com/folknor/pbfhogg/blob/main/reference/pipeline.md#add-locations-to-ways), and measured resource use in [Performance](https://github.com/folknor/pbfhogg/blob/main/reference/performance/add-locations-to-ways.md).

## Multi-extract

Extract multiple regions in one run over the input using a JSON config file:

```sh
pbfhogg extract input.osm.pbf --config regions.json --simple
```

```json
{
  "directory": "/data/extracts",
  "extracts": [
    { "output": "denmark.osm.pbf", "bbox": [8.09, 54.80, 12.69, 57.73] },
    { "output": "hamburg.osm.pbf", "polygon_file": "hamburg.geojson" }
  ]
}
```

Each entry of `extracts` has an `output` path and one region: `bbox`, `polygon` (a GeoJSON object) or `polygon_file`. It can also have a `description`, a text that is not used, and an `output_format`, which must be `pbf` or `osm.pbf`. Any other key is refused, in an entry and beside `directory` and `extracts`. Every strategy shares its passes across all regions, sorted input or not, with or without `--clean`. On sorted input `--simple` reads a kind once when its indexdata ID ranges are disjoint, otherwise twice (once to classify, once to write); on unsorted input it classifies every kind, then writes every region in one pass in file order. The complete-ways (default) and `--smart` strategies classify nodes, ways and relations once for all regions, resolve way and relation dependencies per region in shared membership tables, and then write every region in one pass over the input. Each region's output is the one its single-region extract with the same strategy writes. The shared route writes every region through a buffered writer, so `--direct-io` does not reach its outputs.

Use `-d` to override the output directory for all extracts:

```sh
pbfhogg extract input.osm.pbf --config regions.json --simple -d /data/extracts/
```

## Tags-filter with and without -R

On indexed PBF input, without `-R` (default mode), `tags-filter` resolves matched relation members transitively: member ways, member nodes, nested member relations are included, and node refs of included ways are pulled in. This takes multiple passes. References to elements missing from the input stay unresolved.

With `-R` (omit-referenced), only directly matched elements are emitted. This is a single pass and significantly faster, but the output may have dangling references.

```sh
# Follow references to available elements (default)
pbfhogg tags-filter denmark.osm.pbf -o highways.osm.pbf "highway=primary"

# Direct matches only - faster but may have dangling refs
pbfhogg tags-filter denmark.osm.pbf -o highways.osm.pbf -R "highway=primary"
```

Tags-filter also supports OSC input (autodetected from extension, or override with `--input-kind osc`). In OSC mode, delete directives are always preserved.

## Build-geocode-index

Build a reverse geocoding index from a PBF file:

```sh
pbfhogg build-geocode-index denmark.osm.pbf --allow-unindexed --output-dir geocode-index/
```

This runs a 4-pass pipeline: admin boundary relations, referenced node collection, node+way fused scan, and bucketed S2 cell assignment. The output is a set of memory-mappable binary files for fast reverse geocoding queries.

From Rust, `geocode_index::builder::build_geocode_index` refuses, as the CLI does, to replace an index directory that holds its own input: the name it was given, or the input file's last link, inside the directory (`OutputError::HoldsInput`). It checks once the input is pinned and again immediately before publication, and keeps rather than removes a backup of the replaced index that holds any link to the input.

Build time and memory use depend on the input and host. See [reference/performance/geocode.md](https://github.com/folknor/pbfhogg/blob/main/reference/performance/geocode.md) for measurements.

To query the index from Rust, a program needs only the `geocode-reader` feature:

```toml
[dependencies]
pbfhogg = { version = "0.7", default-features = false, features = ["geocode-reader"] }
```

To build the index too, name `geocode-builder` instead, which is new in 0.8 and needs a 64-bit target. In 0.7 that takes the default features.

`Reader::query` and `Reader::candidates` return a `Result`: a non-finite or
out-of-range latitude or longitude is a typed `QueryError` rather than a
silently wrong cell lookup. So is a corrupt index entry the lookup reads
(`QueryError::DanglingReference` or `DanglingSegment`: an entry naming a
record past its file), which `Reader::open` does not scan every entry for;
the lookup refuses rather than answering without it.

`Reader::query` answers each class (address, street, interpolation) with the
nearest record closer than the index's fine search radius, and for a class
with none there the nearest closer than its coarse radius, or nothing.
`Reader::candidates` lists every record closer than the fine radius, and for
a class with none there every one closer than the coarse radius. Both search
the whole radius, not only the cells next to the query's. Distances are the
reader's flat approximation: latitude and longitude differences in radians,
longitude scaled by the cosine of the query's latitude and taken the short
way around, times the Earth's mean radius.

Ranking is a total order, so an answer never depends on the order the search
meets records in. Among records at exactly the same distance the one stored
first in the index wins (lowest address index, or lowest way and segment
index), and among same-level admin polygons of equal stored area the lowest
polygon index wins. `Candidates::into_result` applies the same ranking, so
untouched candidates from one lookup give `Reader::query`'s answer at that
point. Every candidate borrows the reader that produced it and cannot be built
by a caller: `InterpolationCandidate::house_number` computes against that
reader's records, so a candidate can never be paired with another index's
data.

The on-disk format carries a version number. Readers reject any version but
their own outright with a message naming `build-geocode-index` as the remedy,
so an index of another format version must be rebuilt rather than migrated -
the index is a directory of regenerable derived files, not a document. The
changelog says which releases change the version; 0.8 reads the indexes of 0.7.

An index records which PBF it was built from: `Reader::input_xxh3_128` is
the whole-file XXH3-128 (seed zero) of the input and `Reader::input_bytes`
its size. `format!("{:032x}", reader.input_xxh3_128())` is the same 32-digit
hex any whole-file XXH3-128 of that PBF gives, so a caller that hashed its
PBF compares the two to know the index came from those bytes. It identifies
the input, provided the input was not changed during the build; it does not
check that the index files are intact. The replication sequence and
timestamp beside it (`Reader::replication_sequence` and
`Reader::replication_timestamp`, each `Option<i64>`, `None` where the input
header had none) are the input header's values verbatim and are no proof of
origin: two extracts of one replication state share them.

Every string an answer carries (names, house numbers, streets, postcodes,
country codes) is the tag value whole: a value holding a NUL byte, which PBF
allows, is not cut at it. A caller passing one to a C API or into XML has to
handle that byte itself.
