# pbfhogg Pipeline Reference

This document has two parts:

1. **Pipeline inventory** - all read, write, and command pipelines in the codebase, how they compose, and which commands use them.
2. **Author's production pipeline** - the specific deployment that drives pbfhogg's development: planet-scale PBF refresh feeding tile generation and reverse geocoding.

---

## Core Infrastructure Pipelines

### Pipelined Read

**3-stage pipeline** - `crates/lib/src/read/pipeline.rs`, driven by `ElementReader`

| Stage | Thread | Work | Buffer |
|-------|--------|------|--------|
| 1. I/O | Dedicated | Read raw compressed blobs sequentially via `BlobReader`; for a read of a regular file whose blob filter or transform can reject a blob by header, the same walk with the file in `FileReader`'s positional mode (`read/positional_source.rs`: exact header probes, rejected payloads passed by extent, kept ones read by exact `pread`) and speculative helpers reading ahead (`read/positional.rs`). A buffered stream that can reject nothing has one thread advising ahead of it (`read/stream_ahead.rs`) | 16-blob read-ahead channel; the helpers advise or hold bodies ahead of the walk, bounded from its completed prefix |
| 2. Decode | Per-read rayon pool, joined before the read returns (sized below) | Decompress (thread-local zlib and zstd contexts) + parse `PrimitiveBlock` | `DecompressPool` recycles `Vec<u8>` buffers |
| 3. Reorder | Caller's thread | `ReorderBuffer` restores file order, delivers blocks to consumer | 32-slot decode-ahead |

Entry points:
- `ElementReader::for_each_pipelined()` - element-level callback
- `ElementReader::for_each_block_pipelined()` - owned `PrimitiveBlock` callback
- `ElementReader::into_blocks_pipelined()` - returns `Iterator<Item = Result<PrimitiveBlock>>`

Decode admission is bounded (commit `a0a2e3b`): at most `decode_ahead`
(default 32) decode tasks may be admitted but not yet delivered from the
reorder buffer, so decoded-block memory is a fixed working set instead of
growing with file size, and consumer backpressure propagates through the
admission gate to the reader thread. Early drop or an error from the block
closure stops the pipeline within ~`decode_ahead` blobs.

Used by most commands. See Sequential Read below for exceptions.

### Sequential Read

Single-threaded: `BlobReader` → decompress → `PrimitiveBlock` on the calling thread. Much slower than pipelined on large files, since decode does not run in parallel, but avoids cross-thread allocation/free churn.

### Unordered pread accumulation

`inspect tags` uses pread workers to project each blob and merge its counts
into a shared table with one mutex per row-hash shard. The header walk
streams descriptors to the accumulate pool, pruning by kind and tag blob
filter with the completed schedule's rule; the walk keeps tagdata only when
a tag filter reads it. A clean walk reports its tag-index skips even when a
worker failed. The table stays private until framing and counting succeed.

`inspect --nodes` feeds the same accumulate pool from the streaming header
walk: node-claimed blobs on indexed input, every blob on forced unindexed
input. The batched producer feeds the existing 16-descriptor dispatch
queue. Each worker accumulates coordinate statistics and returns one
summary. The framing walk finishes even after a worker error, so a late
partial index takes precedence and the report is returned only after both
stages succeed.

Both kinds of route can advise `WILLNEED` over the bodies their workers will
read. The completed-schedule routes slide advice over the schedule ahead of
dispatch. The streamed routes have the walk offer each body it selects to
the pool's body adviser (`crates/lib/src/read/body_advice.rs`): one optional
thread, started by the pool once its required threads exist, that advises
only the selected bodies, charges each body's length until its read ends,
keeps at most `WILLNEED_WINDOW_BYTES` of body lengths charged, and skips a
body whose read has already started. It checks before each call, so one
call can still begin after a read starts, the run is cancelled or the pool
begins to end. A body is offered when selected, before its batch is sent,
so a framing refusal later in the walk can leave a few advised bodies
unread. Offers made before it starts, after the pool ends, or while it
cannot take them at once are dropped, and those bodies are read on demand:
nothing waits on it, and with no adviser no read touches its state. A
parked adviser is woken by its pool's end, which a cancellation brings.
Body advice is a stopgap until the streamed pools acquire owned payloads
(bz show 119); its single adviser thread, issuing every call in turn, is
the ceiling of the approach. Renumber's pass 1 is never advised and is not
on the regression list: it was measured streamed against scheduled, neither
with advice, and advice on it has never been measured. If tried, it would
apply to buffered input only.
A buffered walker reads at most a probe per refill and advises nothing; its
header helpers read ahead of it.
That includes the `sort` and `cat --dedupe` pass 1 walk: the bodies its pass 2
copies are read ahead by the copy itself (`write::copy_range::CopyAhead`): one
adviser per buffered range, driven by whoever reads it. The kernel copy makes
bounded `copy_file_range` calls, each after `WILLNEED` advice over the chunk
and a lead past it (the full lead on the buffered writer, one divided among
the workers on the `pwrite` pool); its userspace fallback continues that
advice; the io_uring writer advises a long range from a `StreamAhead` thread
paced by its admitted reads, and a short one inline.

### Ordered pread pool

**Workers in any order, results in schedule order, bounded** -
`crates/lib/src/ordered_pool.rs`

Materialized schedules use `ordered_pool::run_ordered`: classify's ordered phase
(`parallel_classify_phase_ordered`: geocode pass 2, indexed repack's way and
relation phases, degrade's way and relation phases and every phase under
`--drop-ids` or forced unindexed input (on forced unindexed input the
blobs that hold the phase's kind, but every blob in a node phase without
`--drop-ids`, and element-free blobs too in one with it), tags-filter pass 2,
multi-extract's region writer), renumber's rewrite stages after pass 1, extract's
`pread_execute`, multi-extract's node pass, and altw's sparse passthrough,
external stage 1 pass A and external stage 4. Workers claim tasks from an
atomic counter; a task may only be worked once it is inside a window of
the results the consumer has finished with, so at most a window of tasks is
admitted and not yet consumed however slow one blob is (the bound counts
tasks, not bytes). The default window is `ORDERED_POOL_WINDOW_PER_WORKER` per
worker with a floor of `ORDERED_POOL_WINDOW_MIN`. Results reach the consumer
through a channel no deeper than `POOL_RESULT_CHANNEL_DEPTH`, the depth the
hand-built pools used: a consumer-bound run blocks its workers in `send`,
as those pools did, and the window binds only behind a slow head, when the
consumer drains the channel into its reorder buffer while it waits. Worker
failures surface in schedule order (the lowest failing task's error, or the
consumer's own at its position), cancellation is checked on the consumer,
and any consumer exit closes the gate and drops the result receiver before
the scope joins. Work already admitted is not interrupted, but a failing run
calls the consumer's `abandon` first, which altw stage 4 uses to abort its
router so workers parked in its readiness wait are released before the
join. `abandon` covers returned errors only; a panic never reaches it, so
stage 4 also guards its consumer callbacks and each worker body, and the
guard aborts the router during the unwind. A worker panic otherwise reaches
the consumer only once every other worker has finished its admitted task,
which a worker parked in the readiness wait does only when stage 3 publishes
its slot. A refused worker spawn is a returned error like any other: the pool
calls `abandon`, then joins the workers already born.

On the producing side of that router, stage 3 owns its terminal state at
every exit: a returned error aborts it, success marks the producer done, and
an unwind of the stage 3 thread (including one before any worker, with its
own guard, exists) aborts it through a guard. A refused stage 3 worker spawn
is recorded as stage 3's error and aborts the router before the workers
already born are joined, and a refused stage 4 thread aborts it before stage
3 is joined. Both stage threads are joined explicitly before an error is
chosen, the stage 3 error first. Every run records its gate, send and receive waits into its
invocation's one set of stall counters (`ordered_pool_*_wait_ns`).

Where only some schedule positions are decoded and the rest are passthrough
frames the consumer copies itself (extract, multi-extract's node pass, altw
passthrough and stage 4), the pool runs over the decode items alone and the
consumer emits the passthrough positions between them (`Interleaved`), so
passthrough takes no worker, channel slot or window slot, and output and
failure order are the full schedule's. `commands::blob_merge` (sort,
`cat --dedupe`) streams each overlap run's blocks before the run finishes,
so it is not one result per task; it runs on the engine's streamed entry
point, `run_ordered_streams`. There each task has its own channel (an
overlap run's `OVERLAP_RUN_CHANNEL_DEPTH` chunks of frames the sweep
compressed itself, each at most `OVERLAP_RUN_CHUNK_BYTES`; a frame larger
than that is cut into pieces of at most a chunk, since the writer takes a
chunk as bytes in order), and the consumer
dispatches: it issues a task by making its channel and queueing the sender
on a FIFO job queue, at most a window of tasks ahead of the one it is
reading, so no gate is involved. Its result send and receive waits go to
the same `ordered_pool_*_wait_ns` counters, and its workers' wait for a job
to `ordered_pool_job_lock_wait_ns` and `ordered_pool_job_recv_wait_ns`. The
read pipeline above keeps its own permit gate.

Snapshot `time-filter`, `cat --clean` (with or without `--type`, whose
kind blob filter prunes in the walk) and forced raw `repack` use
`stream_project_phase_ordered` and the ordered pool's
`run_ordered_streams_started` entry point, which starts the workers before it
asks the stream for its first entry. After the leading header
check, a scoped `HeaderWalker` publishes batches of 256 descriptors. Two
batches fit in the queue. The pool issues individual blob jobs within its
result window, using the walker's file description for positional reads.
Each job ends in one result and the dispatching pool never blocks a
finished worker, so the window is also how many finished results can wait
for a busy merge. Without a caller window it is therefore workers plus
`POOL_RESULT_CHANNEL_DEPTH` (`single_terminal_window`), the counted pool's
ordinary run-ahead, not the eight-per-worker default; `cat --clean` and
`repack` set their own 64.
The initial precondition reader uses its own description of the same pin.

`check --ids` without `--full` runs one pass on the same pool through
`stream_project_phase_ordered_routed`, whose route sees every data blob on
the walk's thread: it records each claimed blob's frame offset for type
order, whether or not the blob is read, and publishes the blobs claiming a
selected kind and every unindexed blob. Results merge in file order, so of
two damaged blobs the earlier in the file is reported, on every run.
`--full` runs that same pass as its proof pass, its route also recording
every blob by kind (`KindRecorder`), and reads the replay its findings
name once the walk has ended; so `--full` too reports the first damaged
blob in file order.

`check --refs` and the bare check pair read their node blobs on the
walk's stream through `stream_node_phase`, on the unordered pool the
completed phases use (`run_stream_unordered`), and run the way and
relation phases over the recorded schedules once the walk has ended. No
check sizes an ID set from a claimed maximum: the sets are reserved from
the size the walker captured at open (`check::id_alloc_bound`), inside the
stream, so a walk refusal outranks everything. The pair keeps its node
phase's per-check outcome until the walk has ended cleanly; only a read
failure that ends the pair (not a finding, while the ID check reads nodes)
is returned at once, so a cancelled walk yields to it.

Two-pass tags-filter runs pass 1 on the stream through `stream_catalog`:
the route sees every data blob, the ones the tag index skips included,
and keeps them all in the catalog the later phases are cut from, while
the pool reads the selected ones as they are published. Its way-ref sets
are reserved from the walker's size, as no node claim is complete before
the walk ends. A clean walk reports its tag-index skips before a pass-1
failure ends the run.

Sparse add-locations-to-ways pass 0 runs on the stream too
(`stream_scan_blobs_raw`, whose setup reserves the reference sets from the
walker's size before any worker): it reads only way blobs, every blob of
an unindexed file, so on sorted input its workers overlap the walk over
the way and relation tail, a large share of a cold walk. Under
`--index-type auto` with a known budget the route estimate has just
walked the headers, so that walk is warm.

Forced raw `repack` feeds its existing planner with a 64-blob result
window and the same retained-source budget. It writes nodes to staged
output and spools ways and relations for replay in kind order. The replay
starts after discovery and the ordered pass succeed.

Indexed `repack` runs its node phase on the stream (`stream_node_phase`):
the walk publishes node-claimed descriptors to the planner and keeps the
way and relation descriptors, which run as completed phases once the walk
and the node phase both succeed. Node frames go to staged output, so a late
refusal publishes none. A file whose first data blob proves unindexed
publishes nothing to the node phase and takes the unindexed route. If the
input's size cannot be read before the walk, repack takes the completed
walk instead, so a framing refusal still precedes that failure.

`degrade`'s decode path without `--drop-ids` runs its node phase the same
way. The input size (an fstat of the walk's file description), the output
header and the staged writer are all taken inside the node phase, so a
framing refusal also outranks their failures. The streamed node phase's
bodies are advised by the body adviser, the completed way and relation
phases' by their schedule.
`--drop-ids` keeps the completed walk: its selection needs every blob and
must finish before the writer opens, and as a fixture-making perturbation
it has no cold workload that the overlap would pay for. A forced
unindexed input publishes nothing to the node phase, which then reads
every blob of the completed schedule and records the kinds each holds; the
way and relation phases read only the blobs holding their kind, so a
node-only or element-free blob is inflated once and a blob of a later kind
twice. Under `--drop-ids` the selection reads every blob and records the
kinds, and each phase reads only its own blobs, an element-free blob going
through the node phase so it is still validated whole: a one-kind blob is
inflated in the selection and in its rewrite, a mixed blob in each rewrite
of its kinds. On a corrupt file a full-validation failure is reported by
the phase of the blob's kind, so of two defects in different blobs the one
in a node blob can be reported first though it lies later in the file.

The producer returns its framing outcome separately. On a consumer error,
dropping the descriptor receiver releases the producer from queue waits so
it can finish validation. Framing refusals keep the full schedule's
precedence, including a partial-index refusal located at an earlier
unindexed frame on routes that refuse partial indexdata. Worker and merge
refusals still surface in file order. Effects are staged until both the
walk and the ordered pass succeed.

### Blob Filtering (pre-decode)

Skips entire blobs before decompression using metadata embedded in `BlobHeader`:

| Filter | Source | Effect |
|--------|--------|--------|
| Element type | `BlobIndex::kind` (`ElementKind`) (indexdata) | Skip blobs with wrong type (~85% reduction for single-type queries) |
| Tag key/prefix | Tagdata (BlobHeader field 4) | Skip blobs without required tag keys |
| Spatial bbox | Coordinate bounds in indexdata | Skip blobs outside bounding box (nodes only) |

**Every filter here believes the claim it filters on**; what a false one
costs per command is in [indexdata-trust.md](indexdata-trust.md). One
mechanism detail belongs here: `repack` and `degrade` schedule an indexed
blob into the per-kind phase its indexdata names. Repack refuses a false
kind claim and routes unindexed blobs by their decoded kinds in one pass.
Degrade's classify closure receives only the decoded block and re-encodes
elements of the current kind. An unindexed blob reaches the phases of the
kinds its first decoding phase saw in it, and only those (see the
`degrade` paragraph above). `cat --clean` has no
per-kind phases: it skips a blob whose indexdata names an unselected kind and
keeps every decoded element of a selected kind, whatever its blob claims.

Applied via `ElementReader::with_blob_filter()`. In the CLI, single-pass
`tags-filter` is its one user; `cat --type`, `extract` and the schedule
builders apply the same `BlobFilter` rules through their own walks. A
transform can carry a selection of its own, judged from each header the same
way (`DecodeTransform::wants`: `getid`, `getparents`, and `export`, which never
emits relations and passes over the kinds `--type` leaves out). A transform
that prunes by indexdata can ask for the unindexed-input note a filter gets
(`DecodeTransform::notes_unindexed`: `getparents`); `export` does not, and
proceeds without indexdata silently.
Only the pipelined iteration methods honour it; the sequential `for_each` and
`par_map_reduce` decode every blob and ignore a configured filter. A reader
opened from a regular file reads a selection that can reject a blob in
`FileReader`'s positional mode (`crates/lib/src/read/positional_source.rs`):
the stage 1 walk is the stream's, frame for frame, but a rejected data blob's
payload is passed by its declared extent, without a payload read of its own,
and its envelope never checked. Any other reader, or a selection that can
reject nothing, streams.
A frame of unknown type takes no part in this: every element reader passes it
by its declared extent, its body never delivered or parsed, on the stream as
in the positional mode (`reference/truncation-handling.md`), so it moves no
read to the positional mode. `digest` alone asks to see it, to refuse it.
"Can reject" is a property of the selection's configuration, decided once
before the walk, not of what it rejects in a given file: a kind filter over
an unindexed file goes positional and reads every body by position. Files that
did not pass through pbfhogg are unindexed, so this is the ordinary case for a
library reader with a kind filter; some commands need `--force` for it. On one NVMe
host, in single exploratory cells, that read was somewhat slower than the
stream (`reference/performance/read-pipeline.md`, "Read-ahead for the buffered
stream" and "Positional helpers sized by frames"). `getid` knows from the first
data blob whether the input is indexed and streams it when it is not; a filter
on a library reader has no such check. Whether it is
ahead or behind on `O_DIRECT` planet is unknown, and slower storage was not
measured. The same mode serves the serial header-first walks (`cat --type`,
`inspect --show`, a kind-restricted `diff`, the front probes). These
walks advise readahead off and read 4 KiB header probes
(`positional_source::Acquisition::PROBES_RANDOM`), with or without helpers.

The public seekable reader (`BlobReader::seekable_from_path`,
`SeekableBlobReader`) is the one positional-mode walk that reads windows
(`positional_source::Acquisition::WINDOWS_SEQUENTIAL`, the only window-enabled preset of
`PositionalSource`; the `O_DIRECT` `HeaderWalker` reads windows through its own
source). It opens with sequential advice, so a whole-file iteration reads
like a stream; over dense frames it reads 1 MiB header windows instead of
probes and advises `WILLNEED` two windows ahead, so a header walk of a cold
file of small frames does not wait one device latency per frame; and over a
run of skipped payloads of sparse frames it advises `RANDOM`, back to
sequential at the next payload it reads, window or moving seek, so readahead
past each probe does not fetch what it skips
(`reference/performance/read-pipeline.md`, "The public seekable reader").
It opens through a pin
(`read::input::PinnedInput`), so a FIFO is refused without connecting to its
writer.

Under the caller's eviction policy a positional read asks to drop only the runs
of frames it read whole, so a repeated selective read can find the headers of
the frames it passed over in the page cache.

A read of a whole buffered regular file reads ahead of its stream
(`crates/lib/src/read/stream_ahead.rs`): one optional thread keeps a bounded
range past the walk advised `WILLNEED`, by byte range, without parsing; the
range grows with what the walk has read. Advice cannot be taken back, so the
operation that will read whatever it reaches starts it, never the reader: a
pipelined read whose selection can reject nothing, the frame pool
(`crates/lib/src/read/frame_pool.rs`) once its workers have started, and a
walk on the calling thread run under `Frames::with_read_ahead` (the blobs plain
`cat` and `getid --invert` copy whole, and `degrade`'s passthrough). A file with
no more left to read than the largest range gets no thread. The walk's own
reads are unchanged.

Speculative helpers read ahead for a positional walk
(`crates/lib/src/read/positional.rs`): a discovery thread walking the true
header chain ahead of the walk and prefetching the bodies the selection keeps
(`WILLNEED` over each body's exact extent on buffered input, reads into a
bounded body cache on `O_DIRECT` input), and cache warmers seeding header
walks further ahead, in windows sized by the frames discovery has walked.
They never decide or report anything: the walk reads,
judges and completes every frame itself, in its own order. An operation starts
them once the threads it requires exist, and every one is optional: a refused
spawn leaves fewer, and a walk with none reads the same frames. A pipelined read
builds its decode pool before any of its stages, and an indexed `diff` starts its
merge workers before the planner that reads its inputs. Each of a kind-restricted
`diff`'s two walks has its own helpers and byte budgets. `cat --type` creates its writer first, whose constructor
returns once every thread the writer requires exists.

A buffered `HeaderWalker` walk runs with helpers that seek headers and prefetch
no body whole, in a session on the walking thread
(`HeaderWalker::with_header_helpers_when`): the helpers start the first time
the walk, after a frame, finds its admission open, and are stopped and joined
when the session ends, on an unwind too. Until then the walk reads as it would
with none: at most a 4 KiB probe per refill, so on a cold file each frame
waits one device latency. The same holds for a walk whose discovery helper is
refused, which is correct and only slower; where the warmers' seed search finds
no frame start, discovery is limited by serial header I/O. The walk reads no windows and advises nothing of its own, since the
helpers read the headers ahead without the payloads between them
(`reference/performance/read-pipeline.md`, "Header windows off beside the
helpers"). Who opens the admission depends on what runs beside the walk:

- A walk that completes before its caller starts any worker (the classify
  schedule and split walks, the geocode build, the add-locations-to-ways route,
  pass 2 and external metadata walks, the extract schedule walks, index-only
  `inspect`) is admitted from its start.
- A streamed walk (`classify::stream_discovery`: the streamed classify routes
  and `renumber` pass 1) is admitted by its consumer's pool once every thread
  of the pool exists (`StreamRx::admission`): the ordered pools at their
  `start_source`, the unordered and accumulating pools as the dispatcher's
  first act, after the workers. `degrade` opens its writer before its pool.
  A consumer that asks for an entry early only delays the helpers. An empty
  stream starts the workers too. Once the consumer returns, the rest of the
  walk is admitted whatever the consumer did, since no thread is still to
  be started.
- The `apply-changes` scanner is admitted by the worker pool once every worker
  has started.
- `sort` and `cat --dedupe` pass 1 start the pool's workers before the walk
  opens its first input, so each input's helpers start with its walk; they are
  stopped and joined before the next input opens. If a worker is refused before
  the pool starts, the walk runs to its end without helpers: it reads and
  validates each input's leading `OSMHeader` and walks the frame headers, but
  issues no `OSMData` scan job or explicit `OSMData` payload read, and a
  refusal it meets outranks the spawn refusal.

`O_DIRECT` walks have none, and read 1 MiB windows on files of small frames
instead. The ordering covers the threads an operation starts
itself. Under `Executor::Ambient` the library can start rayon's global pool at
its first job while helpers run, as it can beside a positional read's helpers:
that pool is the caller's.

### Pipelined Write

**Parallel compression with sequential output** - `crates/lib/src/write/writer.rs`

| Stage | Thread | Work |
|-------|--------|------|
| 1. Frame + compress | Rayon pool | Per-thread `FrameScratch` (reusable buffers + lazy-init compressors). Zlib/zstd/none. |
| 2. Reorder + write | Dedicated writer thread | `ReorderBuffer` (window pinned to `PIPELINE_DELIVERY_WINDOW`, the producer's end-to-end admission bound), writes to `FileWriter` |

Every pipelined constructor takes a `host::Executor` naming the rayon pool that runs stage 1 (`Ambient` or a caller-owned `Pool`); a writer driven from a worker of that pool waits for permits cooperatively instead of blocking.

Stage 1 jobs are detached and the writer thread stops at its first error, so joining it proves nothing about the jobs behind it. Every way a writer ends (`flush`, `Drop`, a write that recovers the writer thread's error) therefore first takes back every dispatch permit and returns them (`WritePipeline::wait_for_framing`): a job returns its permit as its last act, after dropping its invocation, sender and block bytes, so holding all of them means no stage 1 job can still frame, hold the invocation or record a counter (rayon's own bookkeeping and a pool's `panic_handler` may still run). A write after a recovered writer-thread error is refused without dispatching anything.

Output modes:
- `PbfWriter::to_path()` - buffered I/O
- `PbfWriter::to_path_parallel()` - buffered I/O from a pool of `pwrite` workers
- `PbfWriter::to_path_direct()` - O_DIRECT (Linux, `linux-direct-io` feature)
- `PbfWriter::to_path_uring()` - io_uring with registered buffers (Linux, `linux-io-uring` feature)

Each syncs its output when `flush()` completes. `PbfWriter::to_path_sync()`
is the synchronous counterpart: no pipeline and no executor, compression on
the calling thread into a 256 KiB buffer it owns, and the same sync on
`flush()`. `PbfWriter::new()` wraps a caller-owned `Write` and only calls its
`flush`.

`OutputBackend` names these four. A command takes an `Option` of it: a named
backend is the one it builds, and without one apply-changes and the sparse
add-locations-to-ways routes build the parallel writer, every other command the
buffered one. Multi-extract takes none.

Command-layer writers are different: they write an `Output`'s staging file
(`BoundOutput::pbf_writer` on any of the backends above, and multi-extract's
synchronous per-region writers over their staged files), finish the file at
`flush()` without calling `fsync`, and leave that call to the output's
publication, which runs after the command's phase markers have ended
(ADR-0017). The filesystem can still start writeback at writer close.
On ext4, reopening the empty stage with `O_TRUNC` can put that work in
`writer_flush_ns`. [Close and publication measurements](performance/write-pipeline.md#ext4-delayed-allocation-at-writer-close-bygg-2026-11-29-1c39f5c9).

On 64-bit Linux the staged parallel and single buffered writers start data
writeback during streaming. The parallel writer uses per-worker completed
offsets to bound the completed prefix. The single buffered writer uses the
output offset minus pending buffered bytes. A scoped helper submits
128 MiB ranges through a one-slot queue. The writer skips a full queue
and can try again at a later checkpoint. It joins the helper before
reporting completion. Publication checks the reserved file descriptor
with `fsync` before install and syncs the changed directories after install.
[Parallel measurements](performance/write-pipeline.md#staged-parallel-writeback-during-streaming-bygg-2026-11-29-against-0111fd6f),
[single buffered measurements](performance/write-pipeline.md#staged-single-buffered-writeback-bygg-2026-11-29-against-42be8325).

Special: raw passthrough for unmodified blobs, with no decompression or recompression: `write_raw()` / `write_raw_chunks()` write bytes already in memory, and `write_raw_copy()` queues an input range, which the buffered and pool sinks copy with `copy_file_range` on Linux. `write_raw_copy()` refuses an input that is the output file itself (same device and inode) and any copy into a direct I/O output, both before queueing.

### io_uring Writer

`crates/lib/src/write/uring_writer.rs` - replaces the buffered writer thread when `--io-uring` is set.

64 × 256 KB page-aligned registered buffers. Accumulates data, submits `WriteFixed` SQEs when a buffer fills, reaps CQEs to recycle buffers. Supports `CopyRange` for passthrough blobs: a range's output bytes are reserved in order and read asynchronously on the same ring (up to `URING_RANGE_READS` reads in flight across consecutive ranges; a direct input through aligned staging buffers from the same pool), and a buffer is written once full and every read into it has landed, at the file offset it was opened with. While reads are in flight the delivery loop polls (`URING_IDLE_POLL`) instead of sleeping on the inbox. The mechanism, its failure precedence and its teardown rule are documented at "Range reads" in that file.

See the [I/O capability matrix](../docs/cli/commands.md#io-capability-matrix)
for the command paths that support `--io-uring`.

### Block Builder

`crates/lib/src/write/block_builder.rs` - accumulates elements into PBF blocks.

- Default element cap from `block_builder::DEFAULT_ELEMENT_CAP`, one element type per block
- `StringTable` over one byte arena, deduplicated with FxHash
- Reusable wire scratch buffers (`wire.rs` encoding primitives)
- Output: `OwnedBlock { bytes: Vec<u8>, index: BlobIndex, tagdata: Option<Vec<u8>>, way_members: Option<Vec<u8>> }` - serialized data + index + optional tagdata + optional BlobHeader field-5 way-member payload (`None` from the builder; add-locations-to-ways `--inject-prepass` sets it on the way blocks it reframes, and the shared cut in `commands/split.rs` gives each piece of such a block the bits of its own ways)

Used by all commands that produce PBF output.

Individual LEB128 varints retain scalar encoding: the common one-byte
fast path is well predicted, while SIMD setup costs more than it saves.
Batch decode into columnar arrays is a separate optimization question.

Raw group passthrough must preserve original string-table indices or emit
raw and re-encoded groups in separate blobs, increasing boundary-blob
count. ID-sorted blobs are neither geographically nor tag coherent, so
whole-blob selection is a poor predictor of a useful group-level hit rate.
Unused raw-group scaffolding was removed; measure group selection before
building a consumer.

### Node-Only Wire Scanner

`crates/lib/src/scan/node.rs` - parses `DenseNodes` directly from decompressed wire format, bypassing `PrimitiveBlock` construction. Zero per-block heap allocation. Extracts `(id, lat, lon)` tuples.

Used internally by external join (stage 2) and ALTW sparse (pass 1, both
the indexed node pass and the unindexed store-only pass).
Apply-changes uses its separate checked coordinate extractor in
`crates/lib/src/commands/apply_changes/node_coords.rs`.

---

## Command Pipelines

### cat (passthrough)

No `--type` filter: one sequential frame walk (`Frames::next_raw`) on the
calling thread. A data blob that already carries indexdata is copied raw,
frame bytes as read, with no decompression. A blob without indexdata is
decompressed to derive ID and tag metadata, then its original compressed
payload is reframed via `reframe_raw_with_index()`, not recompressed; one
no single index can describe is re-encoded into single-kind indexed blocks.

### cat --type

Sequential frame walk: an indexed blob of a selected kind is copied raw, one
of another kind is skipped, and a blob without indexdata is decoded, filtered
by element kind and re-encoded.

### cat --clean

One pass per input. The header walk feeds the ordered pread pool as it
discovers blobs, with or without `--type`. The walk uses indexdata to skip
blobs whose claimed kind is unselected. Both routes accept partial
indexdata and decode every scheduled blob once. Workers keep
selected elements by their actual kind, clean and re-encode them through
`BlockBuilder`, and frame the output. The ordered merge writes in file order
with a 64-result admission window. `CAT_FILTERED_*` covers the ordered pass,
including discovery on the all-kind route. `CAT_NODES_*`, `CAT_WAYS_*` and
`CAT_RELATIONS_*` inside it mark write-side kind transitions. Migrated
off the earlier `into_blocks_pipelined` + batch-budget path, then off one
phase per kind (see `crates/lib/src/commands/cat/mod.rs`).

### cat --dedupe

K-way sorted merge of multiple PBFs. Blob-level passthrough for non-overlapping ranges, decode + dedup for overlaps. All inputs must be sorted. The same engine as `sort` (below, `crates/lib/src/commands/blob_merge.rs`), over several inputs, keeping one element per (type, id, version), the copy from the earliest input, then frame, then position; an absent version is 0.

The sweep can reuse an isolated aliased frame when its wire bytes prove
the rebuild would emit the exact same frame, including its payload,
compression and header. [Whole-frame reuse measurements](performance/cat.md#whole-frame-reuse-across-separate-dedupe-inputs-bygg-2026-11-29-c2ad5979).

Sidecar phases: `MERGEPBF_*` spans both passes (from after the input pins
and indexdata probes to the writer's flush, before publication), with
`MERGEPBF_PASS1_*` (index walk and plan) and `MERGEPBF_PASS2_*` inside it,
and `MERGEPBF_WRITE_LOOP_*` (the ordered write with the overlap sweeps
beside it, the pool's join included) and `MERGEPBF_FLUSH_*` (the writer
draining) inside pass 2, as `sort`'s `SORT_*` phases nest.

### sort

Two-pass blob-level permutation sort, through the engine `cat --dedupe`
shares (`crates/lib/src/commands/blob_merge.rs`).
1. Walk all blob headers (`HeaderWalker`, pread only), build index of
   (element_type, min_id, max_id). For
   inputs whose header does not declare `Sort.Type_then_ID` (including
   indexed inputs - blob indexdata alone does not prove intra-blob
   order), pass 1 decodes every blob payload and checks intra-blob ID
   monotonicity along the way, flagging any internally out-of-order
   blob for the rewrite path even when its range does not overlap its
   neighbours. Declared-sorted inputs keep the header-only fast path
   (index built from indexdata, no payload decode) and trust the
   header's claim.
2. Non-overlapping, intra-sorted blobs: raw passthrough, coalesced into
   one queued range copy per contiguous stretch of an input where the
   output can splice (run as bounded `copy_file_range` calls that read
   ahead of themselves). Overlapping, internally unsorted or restructured
   blobs: decode → k-way merge over borrowed cursors (one per opened blob,
   a small heap of cursor heads, elements of one ID emitted as a group ordered
   by version)
   → re-encode → frame on the sweep's worker, one sweep per run: an overlap
   component (a kind-bounded group of blobs whose ranges chain together),
   or one non-overlapping entry for a kind in an internally unsorted or
   restructured block. Workers sweep the runs and stream framed chunks to
   the write loop in run order
   through a bounded channel per run, with an admission window of
   `OVERLAP_RUN_WINDOW_PER_WORKER` runs per worker, so the output buffered
   is bounded whatever the input. A sweep's open cursors are not: they pin
   the decoded blocks of whatever overlaps the current position, which one
   blob spanning a kind's whole ID range makes the whole kind, and a cursor
   over an internally unsorted or restructured block also holds one sorted
   view per element of its kind. Both are charged against
   `SWEEP_PINNED_BYTES`. Past that limit, mostly consumed cursors are demoted
   to owned tails. What the sweeps held is reported in the `overlap_run_*` counters
   (`crates/lib/src/commands/blob_merge/sweep.rs`, "Resource counters").
   A component of at least `SORT_RANGE_MIN_RECORDS` records skips the
   sweep: its records are prepared in parallel, spilled to scratch beside
   the staging file, and merged over disjoint key ranges in parallel
   (`crates/lib/src/commands/blob_merge/sweep/ranges.rs`), which bounds a
   dense overlap by scratch instead of memory.

Under `--direct-io` both passes read `O_DIRECT`: pass 1 through
`HeaderWalker::open_direct`, pass 2 through one direct descriptor per
argument, each reading thread holding its own aligned scratch. That holds
whatever the output: the transport rides on the opened input
(`InputFile::direct_align`), and a frame the output copies through
(`--io-uring`, whose copy is an asynchronous read on its ring into a
registered staging buffer, or a library backend that supports
copy-range, read by `crates/lib/src/write/copy_range.rs`) is read in the
aligned chunks of `IO_BUF_BYTES` that file defines and copied into the
output, never handed to `copy_file_range`. So a splicing run
holds no second descriptor and reads nothing buffered. A self-merge reads
every frame twice, which a buffered pass 2 serves the second time from the
page cache and a direct one reads again from the device.

### export

Ordinary export uses one pipelined read (`for_each_fused_blob`). It
refuses inline way export if the header lacks `LocationsOnWays`. A data blob
whose indexdata claims a kind export does not emit (relations always,
the other kind under `--type`) is skipped undecoded, and a decoded block
holding a kind its claim does not name is refused
([indexdata-trust.md](indexdata-trust.md)); the library's
`distrust_blob_indexes` turns both off. On the decode workers, per
element: tag filter → (for ways) geometry assembly and area/winding
classification, each position formatted once → property serialization,
appended to the block's chunk of complete feature bodies. The ordered
consumer on the calling thread writes each chunk's features in file
order, one `write_all` per body and separator, so the writer sees the
calls a serial walk made. A worker's refusal (a metadata claim export
cannot print) rides in its chunk after the features before it, so those
are written first; a write failure ends the read at once, behind only the
work already admitted. A block whose text would pass
`EXPORT_WORKER_CHUNK_CAP` is handed to the consumer, which formats and
writes it a batch at a time. `geojsonseq` writes one Feature per line.
`geojson` writes each Feature into a single FeatureCollection array,
which the writer closes at the end. Untagged nodes/ways and nodes/ways
with invalid geometry (including any emitted position outside the
geographic domain) are skipped and counted, not errored.

`--resolve-way-locations` uses the indexed sparse ALTW worker pool
and the same formatter and ordered writer. Workers pass their checked
way payloads in memory after the ALTW splice and any split. Each result
queues one capped text chunk or its source blocks for the consumer to
format and write in batches. Node and relation checks, plus missing
reference accounting on all ways, come from sparse ALTW. Unless missing
nodes are ignored, the consumer writes nothing from the first input blob with a
missing location on, while the join goes on to count them all. The command
publishes the file once both the join and the formatter have succeeded.

### apply-changes (merge)

Descriptor-first streaming pipeline applying an OSC diff to a sorted PBF (`crates/lib/src/commands/apply_changes/`). OSC parsed into `CompactDiffOverlay` (arena-packed, `FxHashMap` index, defined in `crates/lib/src/osc/parse.rs`), which is then turned into `SortedDiff` (`crates/lib/src/osc/sorted.rs`) for the run: per kind the upserted IDs sorted in OSM order with their record offsets, and the deleted IDs sorted, beside the unchanged arenas. The parse-time hash indexes, deleted sets, version floors and interner lookup are dropped there; every stage reads the diff in ID order (binary search for overlap, forward cursors in the workers and the drain), except the `--locations-on-ways` refresh probe below, whose lookups follow way refs and so binary-search the sorted node lists.

Stages:
1. **Scanner** (`scanner.rs`) - walks blob headers, emits a `BlobDescriptor` per blob classified as `Passthrough` or `Candidate` using indexdata + `SortedDiff::range_overlaps`. Indexdata lets the scanner pass through blobs whose ranges miss the diff without decoding them.
2. **Workers** (`streaming.rs`, `rewrite_block.rs`) - pull candidate descriptors, perform precise overlap check, rewrite and frame each output block as it completes (the blob's frames leave as one item), or demote to false-positive passthrough. A rewritten output block is pre-seeded with its source block's whole string table (survivors copy their string indices) and cut at the element cap, so it can pass the 32 MiB payload limit when OSC strings join a large table; such a block's framing refusal is recorded with the operations it held, and a blob whose held frames pass `APPLY_CHANGES_REWRITE_RETAIN_BYTES` stops holding them. Either defers the blob (`overflow.rs`). After the walk each recorded overflow is planned by trial writes whose frames are dropped as framed: first into blocks whose table holds only the source strings that piece's survivors use, their indices translated (`BlockBuilder::pre_seed_subset_string_table`), halved and recollected while a piece still overflows; and, should that end in a single element's framing refusal, that overflow (only that one; the others keep their compact plans) again with whole-table blocks from a fresh, unseeded builder, halved the same way, so the replay refuses nothing the whole-table pass alone recovers. A single node without metadata that overflows dense under either strategy is tried once more as a plain `Node` without `Info` (same claims, a few bytes smaller alone), and the plan records that form so the second writing repeats it. Then the walk's own refusal is returned, so a refused blob sends nothing; otherwise the worker sends the blob's item carrying a frame stream (`RewrittenFrames::Stream`, `APPLY_CHANGES_REWRITE_STREAM_FRAMES` deep) and writes the blob again, sending each frame as it is framed and writing each overflow's plan in its place. The drain reads the stream when the item is the head; the worker checks the token and the failure slot before every operation and frame, and keeps the stream's sender in a slot outside its unwind boundary, dropped only after a failure is published, so a stream that closes without its end always has a published cause. No head waits on a streaming worker: candidates are dequeued in seq order, so every earlier seq is held by another producer. The drain's create runs, which carry no source table, cut an overflowing block in halves (`stream_output.rs::settle`), writing each piece as it is framed; a lone create node without metadata that overflows dense is retried plain the same way (`encode_and_frame`). Normal input never overflows or crosses the threshold; what it pays is an operation counter per written element, a range update and a byte count per flush and one content-length check per OSC element.
3. **Drain / stream output** (`drain.rs`, `stream_output.rs`) - results reordered to file order; consecutive passthroughs coalesced (owned-route frames flushed at `OWNED_PASSTHROUGH_FLUSH_BYTES`); the creates no blob's range holds are written by the drain as create runs at their sorted positions: gap creates before the blob they precede, and the remaining upserts of every kind an item's own kind passes (a kind after its last blob, or one the base never holds, before its first blob or between two of its kinds) when that item arrives, and of the rest at end of input. One rule closes kinds in order, so no kind's upserts are skipped whatever kind the base starts or ends with. Every create run is checked by the output-order guard before it is written. A run is cut into blocks of the element cap, as one builder filling to it would cut it; a run of more than one block is encoded and framed in parallel on the invocation's executor, `APPLY_CHANGES_CREATE_BATCH_BLOCKS` blocks per call (on the drain thread under an explicit `-j 1`, which runs sequentially), so the drain is not held for the whole run while the workers produce behind it. Every block leaves as a raw frame (`write_raw_owned`); apply-changes frames nothing through the writer's own framing job.

Sequence admission (`window.rs`): the scanner takes one token from a window of `APPLY_CHANGES_SEQ_WINDOW` (512) before it dispatches a seq on either route, after any barrier wait, and the drain returns it once it has processed that seq. Seqs reserved and not yet processed, wherever they sit (candidate channel, workers, drain channel, reorder map), never exceed the window, so completed blobs cannot pile up without limit behind a slow head. It bounds a count, not bytes: a held rewritten blob's output grows with the creates in its range, up to the retention threshold past which it is streamed instead. The drain still receives every message unconditionally; gating its receive would deadlock a missing head behind later items on the shared channel. The node boundary takes no token. The drain owns the only token sender, so any drain exit wakes a parked scanner; every reserved seq owes the drain one item or a published failure. Counters: `merge_seq_window_high_water` (exact), `merge_scanner_window_wait_ns`.

The drain channel (`DRAIN_CHANNEL_CAPACITY`, 32 messages) is what bounds the results queued into a drain that is busy writing: a rewritten blob's item carries every frame its rewrite produced, and while the drain is writer-bound (the node phase at planet) the workers block sending once it is full, each holding at most its one finished result. That backlog is therefore about the capacity plus the worker count times a rewrite result, not a ceiling on the run's memory: the item the drain is writing, the reorder map (bounded in count by the window), worker scratch and the frames already handed to the writer are outside it.

Worker scratch (`WorkerScratch` in `streaming.rs`) follows the release rule once per blob, after its handler returns: every buffer a worker keeps across blobs is dropped if one blob grew it past `MAX_RETAINED_SCRATCH_CAPACITY`, except the decode buffer, which follows the decode pool's own limit (`release_decode_outlier`, the check every worker-kept plain decode buffer in the crate takes, counted in `pipeline_decompress_pool_oversize_drops`). The base-read buffer is the crate's worker read buffer (`ReadBuf` in `crates/lib/src/read/read_buf.rs`: exact growth, a fresh allocation, never a doubling) but is held to the common scratch limit rather than the read buffers' 16 MiB line, although ordinary `--locations-on-ways` way frames exceed it, so under `-l` it is released and regrown on about every way blob; at planet that cost no measurable wall and lowered the peak (`reference/performance/apply-changes.md`, "apply-changes' worker scratch follows the release rule"), while the same limit on `check --locations` cost wall time ("Worker read buffers follow a retention limit"), which is why the stricter line stays this command's own. Counters: `merge_streaming_read_buf_peak_bytes`, `merge_streaming_read_buf_allocs`, `merge_streaming_scratch_peak_bytes`, and the invocation totals `pipeline_read_buf_releases` / `pipeline_read_buf_release_capacity_bytes` (allocations freed and their capacity, across every read buffer of the run).

Optional `--locations-on-ways` keeps inline way-node coordinates current through the merge, from two separate sources:

- **Coordinate map for OSC ways** (`node_locations.rs`): seeded from the OSC nodes that OSC ways reference; every node blob (by indexdata kind) is a Candidate, so workers decompress it and extract base records for the remaining refs; the drain publishes the merged map at the node-to-way barrier, taking each worker's coordinate slot table whole so its storage is freed rather than kept beside the published map for the way phase (`merge_drain_barrier_slot_bytes_freed`). The scanner sends the node boundary at the first way or relation header (at end of input when there is none) and blocks there until the drain's signal is in, then dispatches that descriptor and every later one as it walks: way work starts at publication and no descriptor is buffered. A node blob after a way (a base whose header lies about its order) is only walked after publication, so it never reaches the map; the run is refused by the missing-node refusal or by the drain's output-order guard. `loc_missing` is the number of unique node IDs referenced by OSC ways that the map lacks; unless `--ignore-missing-nodes`, a nonzero count fails the run at the barrier, before publication, through the drain's error exit (the scanner, waiting for the signal, stops there), so no way blob is read or written. A producer failure or cancellation already in at that decision outranks it.
- **Refresh probe for surviving base ways** (`refresh.rs`): every node the OSC creates, modifies or deletes, as a Bloom filter built before the pipeline starts over `SortedDiff`'s node upserts and deletes, which an admitted ID is binary-searched in; it holds no copy of the nodes and is kept apart from the map, whose size `loc_missing` is computed from. A surviving base way takes the OSC coordinate at each position naming an upserted node whose coordinate differs; base node records are never consulted for it. When the OSC upserts any node, every indexed way blob is a Candidate: one whose range misses the diff is read as a whole frame, decompressed and searched at the wire level without a full parse, and passed through (`CopyRange`, or `OwnedBytes` from that frame) unless a way in it is stale; a range-overlapping false positive is searched on its parsed block. A blob found stale by either search has no merge work of its own; it is rewritten through `rewrite_block_parallel` and counted in `loc_refresh_only_blobs`, not `blobs_forced_rewrite`. Blobs rewritten for merge work refresh their surviving ways in the same rewrite. Relation blobs keep the splice.

Surviving base ways and relations in a rewritten blob are written into a default-framed block, so a source block's non-default coordinate framing or `date_granularity` is converted on the way (coordinates to decimicrodegrees, timestamps to whole seconds), as base nodes already were.

### diff / derive-changes

Two-pointer merge-join over two sorted PBFs. Three phases per element type (nodes, ways, relations). Each element compared by content equality (coordinates, tags, refs, members).

- Indexed inputs (`diff/units.rs`, `diff/merge_join.rs`): one engine at every `-j`. A planner thread reads each input once, front to back, as a `BlobReader` stream, or by position with helpers reading ahead where the diff is restricted to some kinds (`BlobCursor`, honouring `--direct-io` and page-cache eviction, checking each header as it arrives and walking the unread rest before success) and cuts each kind into work units: a half-open OSM-order key window and the blobs of both inputs intersecting it, held in memory, a blob crossing a cut shared by both units and clipped by each. A unit closes at the target size (`DIFF_UNIT_TARGET_BYTES`), or once the blobs it took that share no claimed key with the other input claim `DIFF_UNIT_LONE_ELEMENTS` elements (every element of such a blob is output, so a byte-sized unit there makes far more text than its channel holds; a text diff without `-c` prints every element, so there every blob it took counts, both inputs summed, never a carried one), at the first cut its closure rule allows: the smaller of the two inputs' next claimed first keys, past every first key the unit took. Units run on the ordered pool's streamed runs (`run_ordered_streams_started`), the planner feeding a bounded queue; each worker merges its unit and hands its output over in bounded chunks, which the calling thread writes in unit order, so the text diff writes no scratch and derive writes creates straight into the output and appends modifies and deletes to two deferred action fragments. A text unit formats each action into a worker-local buffer and hands it over in pieces of exactly `DIFF_OUTPUT_CHUNK_BYTES`, each in its own allocation; once its `DIFF_OUTPUT_CHUNK_DEPTH` slots are full it holds further pieces in memory against one run-wide allowance (`DIFF_TEXT_OVERFLOW_BYTES`), strictly in order, and only blocks once the allowance is spent. That absorbs what the element cut cannot bound (verbose details, frames on both inputs too large to cut between) without scratch; it bounds run-ahead, it does not promise parallelism for units that each outrun it. A derive unit instead spills the rest of its output to a per-unit, per-action scratch file once its channel is full (one-way, so each action's members stay in order), which the calling thread places after the unit's queued chunks: a create spill is copied into the output at once; a modify or delete spill stays its own file, recorded between ranges of the deferred fragment and copied once at assembly (past `DIFF_DEFERRED_SPILL_FILES` retained spills, a further one is appended to the fragment instead). The output's writing session opens before the body scan, and `</create>`, the deferred sections and the document's end are written only after the units and planner have finished, so a failed scan leaves the output unfinished and unpublished. Without the spill and the element-count cut, a stretch of units whose output dwarfs the channel (a planet's new-node tail) formats on one core, the head unit's; with the cut, such a stretch is units of about one planet blob each, whose whole text fits the channel, so the window formats them in parallel. Derive polls single-sided blob runs element by element, so a chunk passes `DIFF_OUTPUT_CHUNK_BYTES` by at most one element. For a `.osc.gz` from indexed inputs each chunk is deflated on its worker into one gzip member, creates and the deferred fragments hold members, and only the document framing between them is deflated, the members copied verbatim; the unindexed element stream keeps plain fragments, which assembly deflates through `ParallelGzipWriter`. One sink per command (`DiffSink`, `ChangeWriters`) at every worker count.
- For unindexed inputs, two sequential frame readers feed a shared decode pool bounded by `-j` and `DIFF_STREAM_DECODE_WORKERS` (`read/pipeline/pair.rs`). Per-input `DIFF_STREAM_DECODE_BYTES` credits cover the compressed frame and reserve storage for the decoded block, including its inline tables. An oversize reservation can run alone on its input. Each reader can hold one additional frame while waiting for credit. Workers release results without waiting for the merge.
- With more than one worker, the decode workers also check ID order in single-kind blocks of the selected kinds and record the observed bounds. The planner (`diff/ranges.rs`) closes a half-open range of one kind at the lesser of the last keys it has seen on the open inputs. A crossing block is shared with the next range. Every occurrence of the cut ID goes to the next range. The first block of a later kind is stashed for its phase. Workers on the ordered pool compare the two ranges of borrowed elements. The 16 MiB per-range cap charges retained block capacity and text action storage. The ordered window keeps at most 512 MiB of charged ranges. The read-ahead lanes, one planner range and bounded OSC output channels are additional. A warning, input error or oversized range returns the retained suffix to the element stream. That stream encounters the deferred event in its usual order.
- Unindexed text drains ordered actions through the caller's writer. For a verbose modification the range worker names both rows where it met them (a dense row's coordinate and ID sums and tag run, a plain record's message, as positions in the retained block), so the caller rebuilds only those two rows, without metadata, beside the versions the worker read; it never walks the range again. Unindexed derive serializes element XML on the workers and drains its writes into the three existing plain scratch fragments. The repeat guard for a range's last ID closes when the next action reaches the sink or the phase ends. Both serializers use the same equality rules and output assembly as the element stream.
- `diff` → text or summary output
- `diff --format osc` (derive-changes) → OSC XML output

The indexed pool starts its workers before the planner reads anything. The
planner can fill the rest of the same bounded window while they merge.
Planner errors still follow every earlier unit in the output and error
order. [Startup measurements](performance/diff.md#indexed-planner-and-ordered-head-waits-bygg-2026-11-29-d272fa86).

For indexed OSC, the comparison walk and the full output share the
validated new-side block. The reader appends offset tables from the
existing validation. A created or modified element is built from the
comparison row being emitted: its decoded coordinates, tag run and
parsed record. Dense metadata is folded forward from the start of the
row's group, column by column, across the rows not emitted, including
a clipped prefix. Verbose text builds its elements the same way without
metadata.

### extract

Geographic extraction with three strategies:
- `--simple` - single pass, blob-filter by bbox, may leave dangling refs
- Default (complete-ways) - two passes: pass 1 collects way-referenced node IDs and matched relations, then closes the relation set over parent relations (every relation's relation-type members are recorded as member-to-parent edges during the relation classify phase, sorted, and walked from the matched set); pass 2 emits all
- `--smart` - three passes: also completes multipolygon/boundary relation members

Complete-ways and smart take one route whatever the header's sort flag:
pass 1 walks the headers once, routing each blob to its claimed kind's
schedule, and runs the node, way and relation classify phases on the worker
pool in that order. On a file without indexdata (under `--force`) the node
classify reads every blob, observes each one's ID extent of every kind it
holds and gives every dense message holding no ID the write pass's checks,
and the way and relation classify read only the blobs holding their kind.
The phase order, not file order, supplies the kind order matching needs, so
a file whose blobs are not kind-ordered classifies the same way. The passes
after classification read only the blobs that may
hold an ID they need (`extract/common.rs` `WriteSpan`): the way and relation
classify phases record each blob's observed ID extent, every occurrence
included, so smart's extra-way pass reads only way blobs whose extent may hold
an extra way, and the write pass only way and relation blobs whose extent may
hold a selected one and node blobs whose claimed ID range may hold a selected
node; a blob without indexdata only when one of its observed kind extents may
hold a member of that kind's sets (for `--config`, of any region's, and it is
then read for every region). Unsorted simple classifies the
same way over one header walk, then writes every admitted blob in file order
through the pread write pool. On a file without indexdata its node classify
reads every blob, observes each one's ID extent of every kind it holds and
gives every dense message holding no ID the write pass's checks; the way and
relation classify read only the blobs holding their kind, and the
file-order write (single region and `--config` alike) reads an unindexed
blob only when one of its kind extents may hold a member of that kind's
final selection. On an indexed file at a small region the node write still
reads most node blobs: OSM IDs are chronological, so a city's nodes reach
nearly every node blob.

Sorted simple extract (single region and `--config`) on a file without
indexdata decodes every blob in its node classify, which also records each
blob's observed ID extent of every kind it holds (every occurrence) and
gives every dense message holding no ID the write pass's checks, since a
write phase may never read that blob. The way and relation kinds then read
only the blobs that hold them and plan the fused pass by those observed
extents as an indexed file's are planned by claimed ranges: a kind the
planner admits decodes each of its blobs once more, and a kind it declines
classifies, then writes only the blobs whose extent may hold a selected ID.
The node classify also encodes, within the speculation budget, the output of
node blobs that hold a selected node and whose observed extent meets no
other node blob's (`extract/node_frames.rs`; for `--config`, bbox regions
and at most 64 of them), which the node write takes from memory; it rereads
only the other blobs whose extent may hold a selected node.

The membership rules each strategy implements are stated in
`docs/cli/commands.md` "### extract". Bbox membership is integer: every edge is
quantized once (`geo::BboxInt::inside_bbox`, decimal text by
`geo::quantize_decimal_text`, an f64 by `geo::quantize_f64`) and every
classifier - element walk, dense columns plus plain nodes, the multi-extract
grid, the raw-passthrough proof - compares stored decimicrodegrees against that
one box.

Multi-extract via `--config` JSON: one shared run producing multiple output
files, sorted input or not - for simple on sorted input, one fused read per
kind whose blobs all carry indexdata ID ranges (`extract/multi_fused.rs`:
selection, emission and framing on the worker, blobs whose ranges overlap
read as one task) and classify and write passes for a kind the planner
refuses (`extract/multi.rs`); for simple on unsorted input, the three
classify phases, then one file-order write over the union of the regions'
single-extract write schedules, through the dependency engine's write pass
with no completion sets and each node occurrence restricted to the regions
whose bbox its blob meets; for complete-ways and smart, sorted or not, a
dependency engine (`extract/multi_dep.rs`) that keeps per-region bit masks
per kind in shared `Membership` tables (spatial nodes, matched ways,
way-completion nodes, relations after the parent closure, smart's extra
ways and their nodes) and writes every region in one pass in file order
over the blobs that may hold an element some region needs, cut as the
single-region write is: every range test against a `Membership` is exact,
and a node blob's occurrences, of any kind, go only to the regions whose own
selected nodes its claimed range holds, so the run reads the union of the
single extracts' write schedules and each region takes from a blob only what
its single extract would. Node classification against N regions
(`RegionClassifier`, `commands/extract/polygon/subdivision.rs`) uses a
shared subdivision of every region when one can be built; otherwise it
prunes candidates with a CSR grid (`RegionGrid`,
`crates/lib/src/read/region_grid.rs`; 3600x1800 cells of 0.1 degree over
the region bboxes) once `N >= 16` and the grid fits a 256 MiB coverage
budget, and below either threshold falls back to the linear per-region
scan. Output is identical on every path - each only narrows which regions
get tested per node.

Complete-ways and smart plans with up to 64 regions, of any mix of boxes
and polygons, can retain a node blob's spatial output frames during
classification. All destinations share one work and frame-byte budget.
An indexed node blob qualifies when its observed ID extent lies inside
its claimed range; an unindexed blob qualifies only when it holds no ways
or relations, while every unindexed blob's observed node extent still
joins the isolation check. The writer reuses the frames in blob order
when the observed ID extent is isolated and completion membership cannot
contain an ID in that extent for any region. Single-region complete-ways
and smart apply the same per-blob rule.

The same multi-region plans encode the matched ways of a blob holding only
ways (an indexed way blob, or one without indexdata that node classify saw
holding nothing else) while classifying it and keep the output, under a byte budget of its own
(`extract/way_frames.rs`). The write pass writes it in blob order. A blob is
read again when another record of one of its way IDs may exist, when smart
may add a way to it, when encoding failed or when the budget is spent.
An extract without `--config` does not do this.

### tags-filter

Tag expression matching with dependency expansion. The default route
(`tags_filter_two_pass`, `commands/tags_filter/mod.rs`):
1. One header walk, the run's only one: it publishes the pass-1 blobs
   (those not skipped by the tag-key `BlobFilter` against their indexdata
   and tagdata) as it finds them and records a catalog of every OsmData
   blob, from which every later schedule is cut in memory.
2. Pass 1 classifies the published blobs on pread workers while the walk
   runs (`stream_catalog`, `run_stream_unordered`), collecting direct node,
   way and relation matches and the node refs of matched ways.
3. When a relation matched, the relation closure
   (`commands/relation_closure.rs`): at most two fully validated reads
   of the relation blobs plus an in-memory worklist, whatever the nesting
   depth.
4. Only when the closure added member ways, a way-dependency walk over the
   way blobs collects those ways' node refs. The scoped validator records
   the selected ways' ref spans while it checks block structure.
5. Pass 2 decodes the needed blobs on pread workers and writes the
   included elements. Its schedule filters by kind only (an element can be
   included without the matching tag key), and node blobs are read only
   when some node is included.

With `-R`: single pass, direct matches only.

Also supports `--input-kind osc` for filtering OSC change files.

### getid / getparents

`getid`'s single-pass query runs on the pipelined reader for every input
(`scan_by_id`): on indexed input a transform passes over each blob whose
claimed kind and ID range hold no requested ID, and on unindexed input
(forced) the whole file is streamed and decoded. `getid --invert` (removeid)
takes the same scan on unindexed input. On indexed input it reads the file front
to back and copies the blobs that hold no requested ID whole: on the calling
thread up to the first blob it must decode, and from there through the frame
pool, whose workers decode the others. That scan ends where the file did when the
scan opened it, and refuses a file it finds shorter.

`getparents` takes the same shape at every blob count, indexed or not
(ADR-0030): one pipelined read whose transform passes over each blob its
selection rejects by kind or claimed ID range, decodes the rest on the decode
workers and frames their output there. A frame of unknown type is passed over
by its extent.

Both commands read `--id-osm-file` before the query. The
header walk publishes batches to the unordered projection pool, which
keeps its 16-descriptor and 32-result queues. Workers project one ID
batch per blob and the consumer merges those batches into private sets
in completion order. The complete framing verdict, including a late
partial-index refusal, takes precedence before those sets can reach the
query.

- `getid`: optional `--add-referenced`, as osmium's `getid -r`. Pass 1
  follows the references from one header walk: when a relation is
  requested, a read of the relation blobs collects the requested
  relations' members and every relation-in-relation edge, the closure is
  walked in memory, and a second relation read collects the node and way
  members of the relations it reached (only when it reached one); then a
  read of the way blobs collects the nodes of every way requested or
  pulled in. On indexed input that read also encodes those ways and keeps
  the output in memory, up to a byte budget (`commands/prepared.rs`). Pass 2
  writes the requested and pulled-in objects in file order, the kept ways
  from memory and the rest from the ordered pread pool. The
  walk keeps each blob's indexdata claim, and every read but the first
  relation read takes only the blobs whose claimed ID range holds an ID it
  needs; the first relation read takes every relation blob (it needs every
  relation's relation members) and holds each to its exact claim, because
  the later relation reads select by it. On unindexed input (forced) the
  first read (the relation read, or the way read of a request naming no
  relation) reads every blob and records each one's observed ID extent of
  every kind it holds; every later read selects by those extents as an
  indexed one selects by claims, and pass 2 reads a blob holding several
  kinds once. A request naming no way or relation pulls nothing in and runs
  as a plain single-pass query.
- `getparents`: reverse-lookup of ways/relations referencing given IDs.

### add-locations-to-ways

Embeds node coordinates in ways. Index strategies (`--index-type`, default
`auto`, which routes to one of the other two; `dense` was removed. See
[performance/add-locations-to-ways.md](performance/add-locations-to-ways.md) for measured comparisons):

**Sparse**: one table of node locations. Indexed input without prepass
injection can get a table of all nodes in memory, where the known page-cache
budget has room for it: that skips pass 0 and the exact check after it. The
rest of this section is about the other table, a rank-indexed flat mmap of the
way-referenced nodes. It builds an `IdSet` of them. In pass 0, workers on the header walk's stream insert
each admitted way blob's refs word-batched and atomically into sets reserved
from the captured input size via `IdSet::lazy_file_bound`, including on
unindexed input. Signed-chunk spill owners collect refs outside the
reservation. The relation-member scan runs next, before any node is read,
because retention needs its member set; a run that keeps all nodes and injects
no prepass fields skips it. On indexed input pass 1 is the
node pass of the output: one ordered pool over the output schedule's node
blobs decompresses each once, stores its coordinates, and writes the node
blobs before the first way blob (every node blob on sorted input) from the
same bytes, rebuilt or, under `--keep-untagged-nodes`, copied raw; node
blobs after the first way blob are stored only and rewritten by pass 2 in
their place, so output keeps input blob order. Pass 2 starts only once
every node task has succeeded, on the same writer. The unindexed `--force`
fallback keeps a separate store-only pass 1. Pass 1 workers store packed `(lat, lon)` at byte
offset `numeric_rank_if_set(node_id) << 3` via relaxed `AtomicU64::swap`
(a duplicate ID whose coordinates disagree is refused)
directly into a pre-allocated, `MmapMut`-mapped values file
(`referenced_count * 8` bytes) - no chunk format, no
serial writer bottleneck. Pass 2's `get(node_id)` is
`numeric_rank_if_set(node_id)` plus an `AtomicU64::load` at the same offset;
once pass 1 finishes, the store is advised `MADV_RANDOM` so pass 2's
genuinely-random per-ref lookups stop paying kernel readahead
speculation. The effect on disk reads and wall time depends on the dataset
and host; see [performance/add-locations-to-ways.md](performance/add-locations-to-ways.md) for measured results. Its
working-set limit depends on available page cache. The set is signed and
its ranks numeric over both families (negative IDs take ranks
`0..negatives`, non-negative ones follow), so negative refs, relation
members and prepass pins resolve like any other; a set with no negative ID
builds no negative rank index.

**External** (`altw/external/`, 4-stage bounded-memory join; requires
sorted + indexed input):
1. Way pass groups requests into 256 node-key buckets in producer-private
   files. The compact table join writes frames with the way-blob ordinal
   and first slot once per frame, then bucket-local keys and 16-bit slot
   offsets. A bounded per-frame cache lets a repeated key use a short
   back-reference. Large slot spans and extent boundaries start new
   frames.
2. Node join builds a bounded coordinate table for each node-key partition
   and streams its requests, expanding back-references to the original
   keys and slots in occurrence order. With `--inject-prepass`, it sorts
   requests by node key for the pin-counting merge walk. Both paths emit
   resolved coordinates into slot buckets. The compact table join uses
   the high bit of the local slot to tag a frame when every bucket fits
   in 31 bits. A frame has a first slot and coordinate pair, a count,
   and up to 1,023 more pairs with one-byte positive slot deltas. A
   frame stays within one bucket. A gap that does not fit or a buffer
   drain cuts the run. Single replies use fixed records, as do wide-key joins,
   pin-counting joins and layouts that need the full local-slot field.
   The manifest records committed entries and bytes for each bucket.
   The sum of entries must equal the resolved reference count.
3. Slot reorder → per bucket, read exactly the manifest's bytes, check the
   decoded reply count and scatter only distinct, in-range local slots.
   A one-bit-per-slot bitmap detects repeats, including at (0, 0).
   The reader uses a 1 MiB buffer per worker and carries any unfinished
   reply into its next read. I/O and length errors take precedence over
   decode and scatter errors. Zero-count buckets need no file reads.
   For wholly contained way blobs,
   stage 3 can hand off slices of the scatter allocation. The allowance
   is 512 MiB across retained allocations, charged at capacity until the
   last slice is released. When the allocation exceeds the available
   allowance, the worker writes the interleaved delta-varint payloads to
   its scratch file. Straddlers join their halves into an encoded payload
   in memory. Zero-ref blobs are ready at router construction.
4. Assembly → pread workers reframe way blobs. For retained slices they
   build the packed coordinates and pin bits directly. For encoded
   payloads they de-interleave the varints. Both routes use the same way
   reframe and block fitting, and the workers compress and frame their
   own output blobs; the ordered consumer writes those framed bytes in
   order, between the passthrough blobs it copies itself.

Each active way-pass producer appends to its own file, with a 128 KiB
buffer per node-key bucket. The buffers share one producer-owned
anonymous mapping that is released at the handoff. Drains stop at frame
or record boundaries and record their offset and length in an in-memory
directory after a successful write. The directory is handed off after
the final drains and refcount sidecars finish. These request files have
no durability requirement.
Stage 2 opens each file once and preads extents in producer and drain
order for each bucket. It checks the expanded occurrence count and advises
away each range after its final read. It removes the request files
after the join workers exit, ahead of checked slot-bucket writeback.

The caller's explicit descriptor grant still sizes stage 1 using 256
descriptors per worker plus 64 for headroom. The reservation ends after
the producer descriptors close. With a process-probed allowance, worker
sizing leaves room to reopen the producer files alongside the slot
writers in stage 2.

Stage 2 flushes each slot bucket before handing off its manifest. On Linux
it checks writeback for I/O errors and then advises away the clean scratch
pages to make room for the stage 3 working set.

Bounded memory with high scratch-disk demand. See
[performance/add-locations-to-ways.md](performance/add-locations-to-ways.md) for measured resource use. Requires sorted
input with indexdata.

Node IDs are joined by key, in two families when the node claims hold a
negative ID: the IDs `<= 0` keyed by their magnitude and the positive IDs
keyed by themselves, so each family ascends with canonical order in every
sorted blob and across blobs. Without a negative node claim there is one
family, every ID `>= 0` keyed by itself. The families share the 256
buckets, split by claimed node count. The one node blob of a sorted file
that holds both families (its claim reaches below and above zero) is
decoded by the metadata scan, which gives its exact per-family ranges and
holds its first element to the sorted order its range cannot show. A
layout whose keys fit 256 equal buckets of at most 2^30 (keys up to about
2^38) uses framed requests for the table join. The pin-counting prepass
uses packed 8-byte records with an extra word for a slot that exceeds
its packed field. A wide layout writes 16-byte records carrying the whole
key. Its bucket boundaries are placed at node-blob ranges by claimed node
count, so IDs far from zero still spread over buckets.
`--index-type external` accepts both layouts. Auto routing admits the
compact layout (see below).

Its scratch records carry fixed-width fields, so the backend has encoding
limits the sparse index does not, each refused as invalid data naming the
sparse index, never wrapped: more than 2^32 way blobs (the `u32` blob
ordinal of each way-pass record, refused while the way schedule is built);
more than 2^32 node blobs (refused before the way pass); and a slot bucket of
more than 2^32 way node refs (the `u32` bucket-local slot of each resolved
record, refused after the way pass, when the exact ref count is known and
before the node join). Slot buckets are `refs / 256` wide with the last
absorbing the remainder, so the ref limit is about 2^40 in total. The same
check refuses a slot bucket whose scatter allocation (8 bytes per slot)
or maximum reply length (12 bytes per slot) would not be representable on
the target.

Free space is checked once, between the way pass and the node join, on
Linux: the way pass yields the exact ref count, and the join then refuses
unless the scratch filesystem holds 23 bytes per ref (up to 12 reply
bytes and up to 11 payload bytes) plus per-file slack, on top of the way
pass's own request files already on disk. Compact requests reduce space
used before this check without changing its formula. A reply frame fits within the
fixed-record size of the same replies, including its header. The indexed
Germany model at `678c53a7` priced a further dictionary and implicit-slot
scheme at 5.6% fewer bytes beyond plain frames and about 20 ns more replay
per occurrence. Replies retain explicit destinations. Indexdata counts
elements, not refs, so no earlier figure is exact without an extra
decode of every way blob; a full scratch filesystem during the way pass
itself still fails as an ordinary write error within that pass. The
final output's space is not included.

The precheck budgets for the full encoded fallback because admission is
decided while the stages run. A producer can fall back immediately when
later buckets hold the allowance, so a slow early bucket can still publish
to the ordered consumer.

**Auto** (the default, CLI and library): sparse is selected unless the
input is sorted and indexed, the page-cache budget is known, and the
estimated sparse store (the per-blob indexed node count times 8 bytes)
exceeds 80 % of that budget. The budget is the host's available memory
minus 3 GiB of anonymous-memory headroom. Available memory comes from the
caller's `host::Resources`: `Fixed` resources supply it directly on any
platform, and the CLI's machine probe reads `MemAvailable` and, on Linux,
caps it by the smallest `memory.max - memory.current` headroom of the
process's cgroup v2 group and every ancestor visible through this mount
namespace. Charged page cache counts against that headroom, so the cap is
conservative. Cgroup v1 limits, `memory.high` and ancestors hidden above a
delegated mount are not observed; a cgroup v1-only host uses `MemAvailable`
alone.

The budget is unknown when `/proc/meminfo`, `/proc/self/cgroup` or
`/proc/self/mountinfo` cannot be read (`/proc/meminfo` is absent on every
non-Linux target), when the process is in a unified hierarchy but no
`cgroup2` mount covering its group is visible (common in containers that
do not mount cgroupfs), when the group's path relative to that mount is
not a plain descent, or when a limited group's `memory.max` or
`memory.current` cannot be read or parsed. There is also no budget when
the available memory does not exceed the 3 GiB headroom. Without a budget,
auto keeps sparse, the default before auto, and skips the store estimate's
header walk, which could not change the decision; the auto-select note
says which case applied. The rule is that auto leaves sparse only on
positive evidence: external's scratch-disk demand is not imposed on a
caller who never asked for it. It is not a performance claim: a huge input
on a host whose memory cannot be read runs sparse, exactly as it did when
sparse was the default.

The below-headroom case is a compatibility rule, not a resource model. The
3 GiB headroom was measured at large scale, and subtracting it from a small
host's memory would leave a zero budget that sends even a store of a few
megabytes to external. The rule is not monotonic in memory: a large store
routes external with a little more than 3 GiB available and sparse with a
little less. A monotone rule needs both backends' input-dependent anonymous
footprints. The all-node sparse path charges coordinates, a bound on keys,
and metadata against the budget. The reference-selected path maps its
coordinate store from a file and allocates bitmaps as refs touch chunks.
External can price its request buffer capacity and default coordinate table
cap before scanning ways. The sorted prepass join's request buckets and
stage 3's scatter storage depend on the actual way refs. [Germany memory
breakdown](performance/add-locations-to-ways.md#memory-terms-before-altw-routing-bygg-2026-11-29-fec02d8c).

The store estimate's header walk refuses a partially indexed input (some
OsmData blobs indexed, others not) with the missing-indexdata error, so a
sorted input whose first data blob is indexed always gets an estimate; an
unavailable estimate would keep sparse. Unsorted or unindexed inputs always
select sparse, since external cannot run on them. The same walk holds
every data blob's indexdata to the external join's own header checks
(the canonical order of the ranges, the `u32` way-blob ordinal) and
builds the join's own node-key plan from the same claims; an input that
fails a check, or whose plan needs the wide record, runs sparse, which
joins it, and the note says why. Auto does not choose the wide record
because such inputs ran sparse before external could take them, and
their header estimate cannot tell a large store from many standalone
nodes. Checks that need the way pass (slot-bucket widths, scratch space),
the decode of a node blob holding both key families, and the trust placed
in a false but well-formed claim stay with external. Whether the input is
indexed is read from the first data blob's indexdata, the same hint the
backends' own indexdata check reads, so a header-only file counts as indexed
and frames before the first data blob are skipped. An unreadable or malformed
frame header up to there is an input error, not a reason to pick sparse; the
data blob payloads are not read by the selection. This runtime rule follows the measured
store-versus-cache behavior documented in [performance/add-locations-to-ways.md](performance/add-locations-to-ways.md).

When the estimate keeps sparse on an input external could take, the
budget it routed on is kept, and after the first sparse pass (which
counts the referenced node IDs) the exact store is judged against it
before the store is allocated: 8 bytes per distinct referenced ID, which
includes IDs the input does not hold, plus the negative-ID sets (the
referenced set's negative family with its rank index, and under
`--inject-prepass` the shared-node set's), priced by what their chunks
hold and charged as anon memory outside the measured allowance. External
is chosen when `100 * store + 80 * anon > 80 * budget`; the pass's sets
are dropped, the input is opened again from its pin, and the join runs
under the same missing-location gate, after a second note under the
`altw.auto_recheck` key. Both charges are zero for a file without
negative IDs, and the budget is the one probed for the estimate rather
than a fresh probe, which would charge the first pass's own sets twice.
The recheck can re-route an input whose estimate was zero (no node
blobs, dangling refs), and never re-routes the other way: an input the
estimate sent to external is not run through sparse's first pass.

Limits of the rule, both accepted with auto as the default:

- The 80 % threshold is a chosen point between two measured inputs on a
  single host (one near 75 % of its budget that stayed linear on sparse,
  one near 116 % that thrashed), biased toward external; it is not a fitted
  crossover. It decides only inputs whose store falls in that band. Outside
  it the measured ordering holds, and with no budget auto behaves as the
  old sparse default did.
- The store estimate counts every indexed node, while the sparse store
  holds only way-referenced ones. A file with no way blob at all is
  estimated at an empty store and stays sparse. A sorted file with many
  standalone nodes and few ways can still route external with a small
  real store, and external's scratch check (above) can then refuse a run
  sparse would have completed. Indexdata counts elements, not references,
  so no tighter bound is available without decoding, and running sparse's
  first pass before every external route would add its full cost to large
  inputs, where the referenced-ID count is within a few percent of the
  node count; `--index-type sparse` is the remedy. The opposite error, an estimate below the real store, is caught
  by the recheck.

### renumber

Multi-stage parallel rewrite using rank-indexed `IdSet` bitsets (not hashmaps) for old→new ID mapping (`crates/lib/src/commands/renumber/`):
1. **Pass 1** (`pass1.rs`) - parallel wire-format node rewriter, sized from the host, uncapped, running on the schedule walk's stream (`scan::classify::stream_discovery` with renumber's own walker, `O_DIRECT` under direct reads, opened on the producer thread): each node blob is issued with its base new ID as the walk finds it, on the dispatching ordered pool, its workers started before the first task is pulled (`run_ordered_streams_started`); that pull admits the buffered walk's header helpers. The walk runs to the end of the file whatever pass 1 does; a framing refusal outranks the node range refusal, which outranks pass 1's errors in blob order, and the node output is staged until the run publishes. The partial descriptor batch is flushed at the first way or relation, but pass 1's task source ends only with the walk, so the last node tasks can wait for the walk's tail. Every worker records seen node IDs in one shared `IdSet` pre-allocated from the file size, through atomic inserts; IDs outside the pre-allocation travel with their blob's result and are inserted after the pass.
2. **Stage 2** (`stage2.rs`, `wire_rewrite.rs`) - parallel way assembly at host width on the counted ordered pool, over the way schedule the completed walk returned; records way IDs in a second shared, pre-allocated `IdSet` the same way, and remaps node refs via rank-indexed lookup. The set's storage does not grow with the worker count.
3. **Relations** (`relations.rs`) - sequential collect of relation IDs on its own thread beside the way rewrite (step 2), admitted after it so every earlier refusal outranks the scan's, then parallel rewrite remapping member refs across all three kinds.

Renumber has one external variant; there is no separate mode-specific flag
permutation to validate.

The way IdSet also supplies reverse lookup in R2d. Deriving way ranks from
the schedule cannot replace it: real planet blobs do not have dense ID
ranges, and the alternatives add more storage or work than they save.

### time-filter

Two paths, picked from the header's `HistoricalInformation` (`crates/lib/src/commands/time_filter/mod.rs`):
- **History input**: fused read (`for_each_fused_blob`) on the reader that read the header. Each decode worker selects its blob's versions from identity, version, timestamp and visibility, decides and encodes every object the blob closes (latest version with `timestamp <= cutoff`, omitted when deleted), and pre-encodes the blob's last block both without and with the last object's candidate (the second on a clone of the builder taken before the candidate, so the block's other elements are encoded once). The ordered consumer joins objects across blob seams (order and strict version checks, one count per object), writes nothing it did not receive encoded, and picks one of the two endings once the straddling object resolves; it holds at most one blob's ending.
- **Snapshot input**: each object appears once, so blocks are independent. The streaming schedule feeds workers during the header walk. Workers filter and frame one blob at a time, and the consumer checks cross-blob order and stages the frames in file order.

The input is pinned before the header read (see "One input, one file, across passes").

### inspect

The report comes from one of two scans, each a library operation of its own. The index-only walk (`summarize_blob_indexes`, `inspect/blob_indexes.rs`) reads blob headers without decompression and serves the whole report, `--blocks` included, from the blobs' indexdata; it gives up at the first data blob without any. The full-decode scan (`summarize`, `inspect/scan.rs`) looks at indexdata only to count the blobs that have it, and takes nothing from it: it reads the file once through the ordered read pipeline, summarizing each blob on the decode workers and folding the summaries in file order. The command line (`inspect_report`) takes the walk unless `--locations`, `--extended` or `--distrust-metadata` is set, and the decode from the start where the walk gives up. A `--get` key (`inspect_get`) goes the same way with a scan that collects only what the key needs (`Collect`), and always decodes for a `data.*` or `metadata.*` key. Those keys check that every timestamp can be scaled, whether their value uses one or not; beside `--extended` a key collects all of the extended scan. Without a scanning flag, a header or file key goes to `inspect_header` instead. The box of `--extended` comes from the lowest and highest raw coordinate of each blob, which also decide whether they all fit. `--nodes` is a separate read, `measure_node_coordinates` on the classify pool over a node schedule, or over every blob for a library caller that distrusts the indexdata. It decodes with wrapping arithmetic and proves each blob's coordinates representable from the lowest and highest raw value of each axis (`read::dense_coords::representable`), as the columnar decode does per dense group.

For an uncompressed blob, the inspect projection borrows its payload from
the worker's input blob after checking the size limit and `raw_size`.
Compressed blobs use pooled decode storage. Both forms validate through
the same block validator and keep offset tables in worker scratch.
[Uncompressed Denmark measurements](performance/read-pipeline.md#borrowing-uncompressed-inspect-payloads-bygg-2026-11-29-08dd2a13).

Pinning (see "One input, one file, across passes") is decided per library entry: the report pins when its index-only walk may run, since a data blob without indexdata sends it back to the start for a full decode; a decode-only report (`--extended`, `--locations`, `--distrust-metadata`), and `summarize`, opens once and takes no pin; `measure_node_coordinates` pins (indexdata probe, unless the caller distrusts indexdata, then schedule walk); `find_element` (`--show`) opens once and takes no pin; the `--get` header route (`inspect::inspect_header`) opens once and takes `file.size` from that open's descriptor. The CLI pins once itself when `--nodes` joins the scanning report, and hands the pin to every call (`--indexed` is refused beside the report, so it never joins one).

Opt-in block and anomaly listings retain all per-blob records, although the
request says beforehand which of them are printed (`InspectRequest::blocks`).
The exact distributions of every sort of blob, and the anomalies, which go by the
median, need them all.

### check

- `--ids`: one ordered parallel pass on the header walk's stream checking ID ordering, the blobs merged in file order; an unindexed blob is judged for every kind, its type order taken from the decoded group kinds. `--full` adds duplicate detection: a kind the scan finds in strict `osm_id_cmp` order holds no duplicate and is final; each kind found out of order is read again with an ID bitmap, after the walk.
- `--refs`: referential integrity via `IdSet` (custom chunked bitset, `crates/lib/src/idset.rs`), one parallel phase per kind, the node phase on the header walk's stream. Optional `--check-relations`.

Both read each blob through a projection on the block validator (`crates/lib/src/read/project_ids.rs`), not a built block, so they refuse exactly the blobs block construction refuses.

- `--locations`: on the pinned input's header walk, `stream_scan_blobs_raw`
  streams every blob except those claiming ways into the node prepass. The
  prepass validates those blobs, collects node IDs and retains node
  projections within its memory budget. The walk's framing and partial-index
  refusals take precedence over errors from that pass. Later passes use the
  walk's file handle and route the prepass blobs by decoded kinds and node ID
  ranges. With `--agreement`, a way reference pass adds referenced IDs to
  the key set. The store build joins projected or reread nodes in rank
  windows and packs them into chunks. Each store partition gets one way
  comparison pass, with partition-independent checks in the first. Blobs
  claiming ways are validated on first read, during the reference pass with
  `--agreement` or during the first partition's way pass otherwise. A
  validated way-claiming blob containing another kind stops the check.

Pinning (see "One input, one file, across passes"): `check_ids` pins (header and indexdata probe, then schedule walk) and takes its `--full` allocation size from the pin. `check_blob_indexes` reads front to back through one open and `check_references` opens once (its schedule walk, sizing its allocation from the size that walk captured at open), so neither pins of its own; `check_blob_indexes` alone still reads a FIFO, while `check_references` reads by position and cannot. All three take an `InputSource`. The CLI pins once itself when two or more checks run, and hands the pin to every check. `--ids` with `--refs` (a bare `check`) is one call, `check_ids_and_references`, which pins, probes the front and walks the schedule once for both, then reads each kind's blobs once for every check that reads that kind; on an unindexed file, or where either check is told to distrust the indexdata, one pass reads every blob once for both checks through one projection, after which the reference check re-reads only the blobs whose judgement it dropped.

### build-geocode-index

One header walk schedules the blobs of each kind, then:
1. Pass 1: relations (admin boundaries)
2. Pass 1.5: ways, written to a scratch way store (with their inline coordinates when the header declares `LocationsOnWays`), and the node IDs they reference (`IdSet`)
3. Pass 2a: nodes (compact rank-indexed coord array); on a `LocationsOnWays` input the stored inline coordinates are then installed into the same array, every source of a node agreeing; then Pass 2b: the stored ways, resolved against it
4. Pass 3: bucketed S2 cell assignment (256 temp-file buckets per level)

A thread of its own hashes the whole input from Pass 2 on, for the digest in the index header.

Outputs one binary file per table named in `format.rs`. Self-contained module in `crates/lib/src/geocode_index/`.

### merge-changes

OSC-only: merges multiple OSC XML files into one. No PBF I/O.

Both modes read through the same stage (`merge_changes/stream.rs`): one
reader thread per input (capped by the worker count) cuts the document into
batches of whole elements under a byte credit ledger, and pool workers feed
each batch into a byte sink that checks every element with the shared
parsers and writes the owned writers' XML bytes, without building owned
elements.

For a regular file the reader only frames (`osc/xml_parse/framer.rs`): it
finds where markup begins and ends, with quick-xml's own quote-aware tag and
PI scanners, and seals a span of document bytes at the first `<` past the
batch target that stands directly inside the root or an action section. A
worker parses the span with the full OSC driver, every check included, from
a quick-xml reader primed with the open root and section, and refuses unless
the span ends exactly at the continuation the next span starts from (the
last must close the root after a clean end of input). A cut quick-xml would
not have made therefore ends its span inside markup or at the wrong
continuation, and is refused, never read differently. Markup the framer does
not follow (a DOCTYPE, the empty comment `<!---->`), or a span past
`OSC_SPAN_CEILING_BYTES` with no cut point, finishes the input with the
tokenizing reader instead, primed at the unsealed span's start. A stream
(a FIFO, `/dev/stdin`) is always tokenized on its reader thread: the reader
drives the OSC driver itself and records each element's tags as a
transcript the worker replays, because a framer waiting on a stream's writer
could not report an error the tokenizer has already found.

A failure is reported per input at its earliest position: the coordinator
waits for every earlier batch of the failing input before it returns, so a
batch that starts where an earlier fault left the framing never decides the
error, and the report is what a serial parse gives. Across inputs the first
failing input wins.

Every OSC parse (these readers, apply-changes' serial ingest and the
library's `parse_osc_file`) inflates a gzip input that is a regular file on
a scoped thread of its own, a few chunks ahead of the tokenizer or framer
(`OSC_INFLATE_CHUNK_BYTES`, `OSC_INFLATE_AHEAD_CHUNKS`), so inflate overlaps
reading instead of adding to it. One gzip member is still inflated
serially, and every upstream OSC is one member. Plain XML and streams (a FIFO,
`/dev/stdin`) are read inline: a read-ahead blocked on a stream's writer
could not be interrupted when the tokenizer has already failed.

- **Default**: each batch becomes its own gzip member; one coordinator
  writes members in input and batch order, spilling a later input's output
  to scratch until it becomes the head. A reader slot is reused only once
  its input is written, and the coordinator advances the head before it
  drains again, so with one input, or one reader, no member of a later
  input is drained before that input is the head and nothing can spill.
  The command line guarantees one reader only at `Fixed(1)` (`Auto` may
  resolve to one on a small host), so one input and `Fixed(1)` are the
  runs that take no run directory (`MergeChangesOptions::requires_scratch`).
- **`--simplify`** (`merge_changes/simplify.rs`): the batches are collected
  as plain rendered XML plus a per-element record (kind, ID, action, version
  claim, byte range). A parallel sort of `(kind, canonical ID ordinal,
  position)` groups each object's changes in input order; the version floor
  is applied per group and the last change survives. Survivors, in kind then
  canonical ID order (`0`, the negative IDs by magnitude, the positives) and grouped
  create, modify, delete, are cut into at most one chunk per worker, and each
  chunk's rendered bytes are spliced into its own `<action>` section (and,
  under gzip, its own member).
  Memory is the rendered XML of every input change, not owned elements.
  The output order requires retaining changes until survivors are known.
  Bounding this further requires spilling rendered batches and reading
  survivor ranges back, or an index-only pass followed by a re-parse into
  key-range buckets; both add a full payload write and read.

`tags-filter --input-kind osc` is the default streaming merge of one input
with a keep predicate: `stream::run`'s workers check every element of a
batch and write the kept ones in input order, each batch its own gzip
member or plain fragment with its own action sections, drained in order to
the output as they finish. Input order is required, not incidental: an
apply lets the later of two equal-version changes win, so regrouping by
action reverses a delete and a same-version re-create. Memory is the
readers' in-flight ledger; nothing of the output is retained. Its one
reader frames the document as above; the workers run on the host's executor, at
most `n` at once under `Fixed(n)`, unbounded under `Auto`. One input never
spills, so the run has no scratch.

---

## Author's Production Pipeline

_The following describes the specific deployment that drives pbfhogg's development. It documents how the author uses pbfhogg in a planet-scale OSM refresh pipeline feeding tile generation and reverse geocoding. It is not part of the library's public API or general documentation - it records operational context, allocation budgets, and performance measurements specific to this ecosystem._

**Production pipeline** (ratified 2026-07-10):

```
Bootstrap (once):  pbfhogg cat → indexed planet PBF
Daily refresh:     pbfhogg apply-changes                      (plain merge)
                   pbfhogg add-locations-to-ways              (external, re-enrichment)
                   pbfhogg build-geocode-index                (rebuild)
                                      │
                                      ├── elivagar → PMTiles → nidhogg (tile serving)
                                      └── nidhogg (PBF ingest + reverse geocoding)
```

**altw runs in the daily loop, not once at bootstrap.** The original
design ran `add-locations-to-ways` once and maintained inline way-node
coordinates through daily diffs via `apply-changes --locations-on-ways`.
That architecture dates from when altw meant the dense path at ~96 min
planet; post-A1 external is ~9 min (546.0 s, UUID `7fd04130`, commit
`16e3694`, plantasjen), and the daily loop already carries a post-merge
rebuild of the same magnitude (`build-geocode-index`, ~7 min planet).
Re-running altw after each merge was ratified 2026-07-10 because it keeps
every enrichment fresh each cycle:

- `LocationsOnWays` inline coordinates, and
- the injected-prepass fields (`pbfhogg.WayMembers-v1` BlobHeader field 5,
  `pbfhogg.SharedNodePins-v1` Way field 20 - landed 2026-07-11, see
  `decisions/0007-injected-prepass-wire-extensions.md`), which cannot be maintained
  incrementally through `apply-changes`: stale field 5 is a
  false-negative membership risk (wrong tiles downstream), and field 20
  needs exact global ref counts with decrement.

Consequences:

- The production merge drops `--locations-on-ways`. The feature stays in
  the library and CLI for users who do not re-enrich; it is just no
  longer load-bearing for this pipeline.
- Enrichment injection is flag-gated (`add-locations-to-ways
  --inject-prepass`); default altw output stays byte-identical, brokkr
  passes the flag when enriching, and sparse implements both fields too
  so the backend-parity canary keeps covering them (decision 2 of the
  same note, ratified alongside).
- Daily write volume at planet comes from two full outputs. Apply-changes
  writes the updated base and add-locations-to-ways writes the enriched
  file. NVMe endurance is the number to watch if the host changes.

**`sort` is not in the pipeline.** Geofabrik and planet PBFs are always `Sort.Type_then_ID`, and every pipeline step preserves sorted order: `cat` copies blobs in input order, `merge` interleaves upserts at sorted positions, `add-locations-to-ways` passes through or decodes without reordering. The `sort` command exists for repairing unsorted PBFs from other tools (osmosis, custom exporters) - a one-time fix, not a recurring step.

The two downstream consumers are:
- **elivagar** (`~/Programs/elivagar`) - vector tile generator. Reads the enriched PBF (with inline way coordinates via `Way::node_locations()`) to produce PMTiles. Pre-processing with `add-locations-to-ways` eliminates elivagar's node store (~44 GB at planet scale), dropping peak RSS from ~65-75 GB to ~15-20 GB.
- **nidhogg** (`~/Programs/nidhogg`) - planet refresh service. Reads the planet PBF for data ingest, then merges daily OSC diffs to keep it current.

## Downstream Consumers

**Elivagar** - tile generation (read-only)
- `Cargo.toml`: `pbfhogg = { path = "../pbfhogg" }` (default features = `commands`)
- Only uses the **read pipeline**; no writes
- Locations-on-ways path (production shape): elivagar's own bounded read
  loop over `BlobReader` + `Blob::to_primitiveblock()` - Option 3 of the
  decode-backpressure decision (`reference/performance/read-pipeline.md`
  "Pipelined-reader decode-admission bound"). The raw-Geofabrik path stays
  on the legacy pipelined reader.
- With injected-prepass landed 2026-07-11, that loop sets `parse_waymembers`
  on `BlobReader` when the header declares `pbfhogg.WayMembers-v1` and
  consumes `Blob::way_members()` / `Way::shared_node_pins()` (their
  Bricks 4/5).
- `Blob::to_primitiveblock_projecting` with a `WayProjection` is the route
  for that loop to take its way count and each way's validated ref count
  (the field-20 length check) in the validating pass instead of a second
  walk over the built block. Its selective geometry decode runs after
  acceptance and is not part of that pass.
- API surface: `node.id()`, `.decimicro_lat()`, `.decimicro_lon()`, `.tags()`, `way.id()`, `.refs()`, `.node_locations()`, `.tags()`, `rel.id()`, `.tags()`, `.members()`
- `Way::node_locations()` yields `WayNodeLocation` (lat/lon) from enriched PBFs - eliminates the node coordinate store entirely (~44 GB at planet; peak RSS ~65-75 GB → ~15-20 GB)
- Also uses `protohoggr` directly for MVT/PMTiles protobuf encoding (unrelated to PBF I/O)

**Nidhogg** - planet refresh pipeline (read + merge)
- `Cargo.toml`: `pbfhogg = { path = "../pbfhogg" }` (default features = `commands`)
- **Read path**: `ElementReader::from_path()` → `.for_each_pipelined(|element| ...)` - two-pass ingest
  - File: `~/Programs/nidhogg/src/ingest/mod.rs:72-324`
- **Merge path**: delegates entirely to `pbfhogg::apply_changes::merge(base, osc, output, &MergeOptions { .. })`
  - File: `~/Programs/nidhogg/src/merge.rs:6`
  - Currently: zlib compression, no direct I/O or io_uring, no locations_on_ways
  - `locations_on_ways` stays `false` by design: the ratified steady
    state re-runs `add-locations-to-ways` after each merge instead of
    maintaining coordinates through the diff (the earlier TODO to enable
    it is retired)
- **No direct BlockBuilder/PbfWriter usage** - nidhogg never constructs PBF blocks itself
- Also reads PBF headers via `BlobReader::from_path()` → `.to_headerblock()` for replication state
  - File: `~/Programs/nidhogg/src/update.rs:95-114`

## Cargo Features in Play

Both consumers use default features. In practice:
- `commands` feature: **enabled** (brings in `quick-xml`, `serde_json`, `s2`, `memmap2` and `xxhash-rust` - needed for merge + geocode builder)
- `geocode-reader` feature: **implied by `commands`**. nidhogg can alternatively depend on just `geocode-reader` for the reverse geocoding reader, or on `geocode-builder` to build indexes as well, without the commands and `serde_json`.
- `linux-direct-io`: **disabled** (nidhogg passes `false`)
- `linux-io-uring`: **disabled** (nidhogg passes `false`)
- Neither feature gates passthrough splicing (`copy_file_range`), the
  sequential-readahead hint or altw scratch eviction: those run in every
  Linux build, so the consumers get them with default features.
- Zlib backend: **zlib-rs** (hardcoded, pure Rust, via flate2)
- Zstd: available but **unused** - nidhogg hardcodes `Compression::Zlib(6)`

## One input, one file, across passes

A command that reads its input in several passes opens it once per pass or
access pattern, and keeps those opens separate: `posix_fadvise` advice and
readahead state belong to an open file description, so the header walker's
`FADV_RANDOM` and a buffered pass's `FADV_SEQUENTIAL` stay on their own
descriptions. A pool handed the walker's description (the classify
schedule builders, extract multi and smart pass 1, geocode
pass 1.5, altw sparse passthrough) reads under `FADV_RANDOM`, and the
handoff keeps the scheduled file's identity for a path source. Which advice
a pool wants follows how its readers walk the file: altw external stage 2,
whose workers each pread a contiguous run of node blobs, read three times
slower under `FADV_RANDOM` than plain on europe, while stage 4, which
dispatches blobs one at a time across the pool, and extract simple's
classify pools (with their sliding `WILLNEED`) measured indifferent
(`reference/performance/read-pipeline.md`, "Scheduled-read advice: RANDOM against
plain"). A reader of contiguous runs therefore keeps a plain description of
its own; for the other plain pools (apply-changes, renumber, extract's
`pread_execute`) advice sensitivity is unmeasured. Opening the path
each time would resolve it each time, so a file renamed over the input
mid-run would be read partly from each file.

`read::input::PinnedInput` is the guard. A command pins each input once, at
its start, and every later open of it is an `InputSource::Pinned` open:

- On Linux, when `/proc/self/fd` can reopen the pin (checked with a real
  open when the pin is taken), each open is a new description of the pinned
  file itself. A replaced or unlinked input does not affect the run.
- Otherwise each open goes through the path, non-blocking, and an open that
  finds a different file there (device and inode) fails the run with
  `ErrorKind::InputReplaced` instead of mixing files. A device put in the
  input's place still sees that open before it is refused. An `O_DIRECT`
  open that a replacement makes fail with `EINVAL` or `EOPNOTSUPP` (a FIFO,
  or a file on a filesystem without direct I/O) leaves nothing to check, so
  the path is `stat`ed after the failure and a different file there is
  `InputReplaced`, not a direct-io platform refusal (exit 3). That look is
  best effort: it follows the failure, so a replacement already undone is
  missed. Any other open failure stays an ordinary I/O error.

What a pin does not catch: a change behind the same file (an in-place
rewrite or truncation), and a replacement before the pin is taken. Only a
regular file can be pinned; a block device (its `st_size` is zero, which the
header walker would read as empty), FIFO, socket or character device is
refused when the pin is taken. On Unix each pin holds one descriptor for the run. Off Unix,
where `std` reports no device and inode, a pin holds only the path and
nothing is verified. One-shot opens
(`InputSource::Path`) resolve the path as before. Scratch files are not
inputs and are not pinned: they are created and read back through
`crate::scratch`, by path inside the run directory (ADR-0018), and a store
written and read at once, or unlinked once created, keeps the `ScratchFile`
it was created as.

A library entry point may take its input as an `InputSource` and turn it
into a pin with `InputSource::pin`: a path is pinned there, a caller's pin is
shared as it is (keeping the host it was taken under). That lets a caller
that does other work on the run's inputs first pin them all up front; the
getid and getparents CLIs pin their input, then their `-I` PBF, before
reading any ID file. `has_indexdata` opens once and does not pin: handed a
pin, it probes through it.

`cat`, which takes any number of inputs, pins them all, in argument order,
before it opens any (`read::input::pin_sources`, which uses a caller's pin
as it is, as `diff` does below). An argument spelled exactly
as an earlier one shares that argument's pin, so `cat a a` reads one file
twice rather than two files if `a` is replaced while the pins are taken;
other spellings of one file are pinned separately. Each argument's opens
stay its own. Since its input count is unbounded, `cat` first asks the host
for the descriptors it will hold (`ProcessActions::fd_allowance`) and
refuses the run up front when allowed fewer: plain `cat` holds its pins
for the whole run and asks for one per distinct path spelling (a caller's
pin is shared as it is and opens nothing new); `cat --dedupe` asks for one
per argument, caller's pins included, because its second pass opens a
source per argument from the pins, each pin dropped as its sources open.
Both ask for a fixed allowance on top (`CAT_EXTRA_FDS`), for the active
reader, the writer and its ring, and the transient procfs probe, with
slack: the request is conservative, not an exact minimum. The answer is an
`FdReservation` held to the end of the run (for `cat --dedupe`, across
both passes) and dropped at once on a refusal, so a reserving provider
(`host::FdPool`) has its grant back when the descriptors close.
External `add-locations-to-ways` holds its stage-1 reservation until stage
1 returns, when its shard files are closed.

A multi-region `extract` (`subset::extract_many`) admits the same way, through
the same helper (`commands::descriptors::admit`), once its output set is
bound and before its input is pinned. Every strategy takes its shared
route on every input (simple's pass, cleaned or not, or the complete-ways
and smart dependency engine, `extract/multi_dep.rs`), which holds a
synchronous writer per region for the whole run, so it asks for one
descriptor per region. It adds the new pin and a fixed allowance (`EXTRACT_MULTI_EXTRA_FDS`), and holds
the reservation past the pin and every writer. Each output's staging
descriptor (ADR-0017) is opened when the caller builds the `OutputSet`,
before the call, so the probe already counts it as open and the request
leaves it out; the CLI asks its process policy to raise the soft limit
before it builds the set. A single-region `extract` asks for nothing: its
peak is the same fixed handful whatever its arguments.

The library never raises the open-file limit (ADR-0016), so a library
caller at a default soft limit of 1024 cannot cat about a thousand files
in one call, which it could before cat pinned, when it held one input at a
time. That is deliberate. The pins must span the run because every
input's header is read before any blob (the output header reconciles
them all), and the alternatives were weighed and refused: re-pinning each
input by path between its header and its blobs cannot prove it is the same
file (an inode freed by an unlink may be reused, and timestamps are not a
generation number), and copying inputs to scratch to bound descriptors
would silently demand the inputs' size in scratch space. The refusal names
the remedy instead: for a probed limit, the soft limit to raise to when
the hard limit allows it (the caller raises it); for a host grant, the
host's `ProcessActions::fd_allowance`.

`diff` pins its two inputs the same way, `old` first, once its options are
accepted and before either is read, so `diff a a` compares one pinned file
with itself. Its entry points take each input as an `InputSource`, and
`read::input::pin_sources` keeps a caller's pin apart from the spelling
rule: a pin is used as it is, only paths share a pin with an earlier path
spelled the same, and a path is never folded into a caller's pin of the
same path (the two may name different files on purpose). With a fixed two
inputs, `diff` asks the host for no descriptors. A run refused at a later
open (`InputReplaced`) may already have written text to the caller's
writer; the CLI publishes a named output only after the run succeeds.
`derive_changes` (`diff --format osc`) pins its pair through the same
rule, after its output-name refusal; it owns its `Output` and writes it
only after every input open, so a refused run publishes nothing.

A command whose route is known before it opens anything pins only the
routes that reopen. `degrade` chooses its route from its options alone
(`DegradeFlags::reencode`; on the command line, whether a decode-path flag
is given): the decode path pins the input and derives its three opens (the indexdata
probe, the header reader, the schedule walk) from the pin, while the
header-only passthrough reads the header and every data frame through one
open and takes no pin of its own, so it reads a FIFO. A caller's pin is
honoured on both routes. A command that learns from the input itself
whether it will reopen has to pin before that read instead: `time-filter`
picks its path from the header's `HistoricalInformation`, and only the
snapshot path opens the input again (its schedule walk), so it pins before
the header read and refuses a FIFO on the history path too, which reads
once. `inspect`'s scan is the same case: whether its index-only walk falls
back to a full decode is learned from the walk, so it pins before the walk,
while a scan the options make decode-only reads once and takes no pin.
Where a front end composes several entry points on one input, it pins once
and hands the pin to each (the `inspect` CLI does, when `--nodes` joins
the scan; the `check` CLI does, when more than one check
runs).

A pass whose reads a later pass repeats can be folded into that pass
instead of pinned. `digest` checks the blob envelope (each blob's
indexdata claims, the partial-index refusal) in its one decoding pass
rather than in a header walk ahead of it, through
`ElementReader::for_each_fused_blob`, whose transform sees each data
blob's indexdata and provenance as well as its block; its reader refuses a
frame of unknown type at that frame's header, in the same walk. It takes no pin of
its own, reads a FIFO, and opens a caller's pin as it is.

## Read-path internals (both consumers)

Upstream PBFs (Geofabrik/AWS) are zlib-compressed; the reader also decodes
zstd and uncompressed blobs. Every compressed read decompresses.

**3-stage pipeline** - `crates/lib/src/read/pipeline.rs`
1. **I/O thread**: reads raw blobs sequentially, sends via channel (READ_AHEAD=16 slots)
2. **Rayon decode pool**: parallel decompress + parse. A dedicated per-read rayon pool, not the host's `Executor`. Thread count = `host::sized_workers` over the reader's resources, reserving threads for the I/O reader and the consumer. The reader's resources are, in order: those set by `ElementReader::resources`, the host's for a reader opened with a host, else the machine probe. An explicit `ElementReader::decode_threads` count overrides all three here and in `par_map_reduce`, and then no resources are consulted. The setter is lazy and touches nothing but worker sizing. Built as a `joined_pool::JoinedPool` on the calling thread before any stage starts, which joins every worker (thread-local destructors included, so the per-thread decompressor and scratch below are freed) before the read returns
   - `Blob::decompress_pooled` - zlib through a thread-local `flate2::Decompress` reset per blob, zstd one-shot on a thread-local decompression context
   - `DecompressPool` - returns `Vec<u8>` to pool on drop instead of freeing
   - `PooledBuffer` wrapper - custom Drop via `Bytes::from_owner`
3. **Reorder buffer**: `crate::reorder_buffer::ReorderBuffer` restores file order, bounded by the decode admission gate

**PrimitiveBlock ownership** - `crates/lib/src/read/block.rs`:
- Owns `Bytes` buffer (decompressed ~1.4 MB) + `WireBlock<'static>` (self-referential, unsafe transmute)
- Every block is built through `BlockBuffer` (`block.rs`): `validate_block` scans the block (`wire::scan_block_fields`) into the worker's reused `(u32, u32)` scratch for the string-table entries and group ranges, then `ValidatedBlock::into_block` appends both lists as LE bytes after the protobuf payload (`WireBlock::inline_tables`), so the block's tables live in its own buffer - no separate allocation. A projection reader (`BlockBuffer::project` without `into_block`) reads the tables from scratch and never appends. A caller holding the payload borrowed that needs only the verdict, the scan or a projection calls `validate_in_place`, the same check `BlockBuffer::project` runs, on the bytes where they lie; it never copies them into a `Vec` to build a block it would drop. A caller that needs the block hands its buffer over instead of copying it
- The append reserves exactly the tables' size. A buffer that arrives full (a fresh one) grows once and may move; a recycled pooled buffer grows only when payload plus tables exceed the most it has held. The pool's retained-capacity limits charge the tables too. `decompressed_size()` reports the payload alone
- Why the tables are not kept in separate storage: `WireBlock::inline_tables`, with the measured cost of the append
- An uncompressed (`Blob.raw`) payload is the one input an owned block copies: its bytes belong to the read allocation, and the tables need a buffer the block owns. Keeping the input instead was priced and declined (`DecodedPayload::into_scratch` in `read/decompress.rs`; the record is in `reference/performance/read-pipeline.md`). The rule above still binds raw input: a scan, validation or projection of a raw payload borrows it (`decompress_blob_raw` then `as_bytes`)

**Element iteration** - zero-copy, zero-alloc:
- `WireGroup` lazy scanner - scans protobuf on-the-fly
- Tag/ref iterators use `PackedSint64Iter`/`PackedUint32Iter` from protohoggr - decode varints from raw bytes, no Vec

**Key allocation sites per blob (read path):**
- Decompression buffer: ~1.4 MB (pooled and reused on the pool-backed paths; a fresh `Vec` per block on the unpooled paths, such as the sequential reader and the block-pair diff path)
- `WireStringTable`: (offset, length) pairs appended to the decompressed buffer - zero separate allocation
- `WireBlock` group ranges: (offset, length) pairs appended to the decompressed buffer - zero separate allocation
- Element wrappers: stack-allocated (~24 bytes each)

## Apply-changes passthrough accounting

The apply-changes summary reports source blob counts and output data bytes
separately.

- **Source blobs** counts input blobs by disposition: passthrough or
  rewritten. `blobs_rewritten` counts each rewritten source blob once,
  even if it yields zero or several output frames.
- **Output data bytes** partitions the on-disk bytes of all output OSMData
  frames, including framing and excluding the file header. Passthrough
  bytes come from frames passed through. Rewritten bytes include every
  frame a rewritten source blob yields, including any inline creates.
  Created bytes come from standalone create runs. The reported percentage
  divides rewritten plus created bytes by total output data bytes.

In the recorded planet daily-diff run `3ad57fc5` (commit `16e3694`,
plantasjen), apply-changes rewrote 43,670 of 50,816 source blobs (86% by
count). See [apply-changes measurements](performance/apply-changes.md).

## Write Side (shared by merge rewrite + cat filtered + add-locations-to-ways)

**BlockBuilder** - `crates/lib/src/write/block_builder.rs`:
- Dense node vectors pre-allocated up to the requested cap and preallocation budget
- String table: one byte arena plus `(start, end)` slots, deduplicated through a `hashbrown::HashTable` of slot numbers keyed by the slot's bytes - no allocation per string; `clear()` keeps the capacity
- Wire scratch buffers: `group_buf`, `elem_scratch`, `packed_scratch`, `info_scratch` - grow once, reused
- `encode_block` writes the string table and the dense-node group straight into `encode_buf` behind lengths computed first, so no scratch buffer stages a whole block's string table or group: `elem_scratch` holds one element's body or one packed field, `group_buf` the way or relation messages, or one dense group copied once
- Every retained buffer (dense vectors, wire scratch, string table, encode buffer) above `MAX_RETAINED_SCRATCH_CAPACITY` is released at the next block, so a builder kept for a whole run holds a fixed bound per buffer
- `take()` - lends the block from `encode_buf`, which stays with the builder
- `lend_encoded(f)` - lends the block, its index and tagdata to `f` for the duration of the call; once `f` has succeeded, an `encode_buf` grown past the retention limit is released, so a lender never keeps its last outlier block between tasks
- `take_owned()` - returns `OwnedBlock { bytes, index, tagdata, way_members }`, moving `encode_buf` out; the next block reserves the last owned block's length (capped) up front instead of regrowing from empty

A builder is not tied to a blob. The re-encoding commands' ordered-pool
workers (`cat --clean`, the time-filter snapshot path, repack's blobs of at
least the cap and degrade's blobs outside an unsort mode, each encoded
whole, its remainder as its own block) and apply-changes' rewrite workers
each keep one builder as worker-local state for the run
(`commands::framed_blocks::WorkerBuilder`) and frame every block as it fills, straight from
the builder's buffer (`commands::framed_blocks::FramedBlocks`, a `BlockSink`), so no
builder is preallocated per blob and no encode buffer changes hands.
Repack's grow workers encode partitions into frames. Repack emits those
frames in order through `FrameOutput`, which sends them to the writer or
spools ways and relations for ordered replay when required.
Degrade's merge-thread builder uses `Vec<OwnedBlock>` (the other `BlockSink`)
for elements that coalesce across input blobs. It hands each completed
block to `PbfWriter::write_primitive_block_owned`, which frames it on the
writer's executor in sequence order with the raw frames around it.

**PbfWriter** - `crates/lib/src/write/writer.rs`:
- `FrameScratch` - `body_head` (the Blob body's few bytes ahead of its payload), `header_buf`, `compress_buf` (the compressed payload), lazy-init `Compress`/`zstd::Compressor`
- Thread-local `PIPELINE_SCRATCH` - per-rayon-thread, reused across blobs
- `frame_in_scratch()` - the one framing implementation (size guards, header encoding, metrics); frames in place as four borrowed parts (prefix, header, body head, payload), the payload left in `compress_buf` or, uncompressed, in the caller's block, never copied into the scratch
- `frame_blob_into()` - pipelined hand-off: copies the four parts into one exactly sized frame (timed into `writer_frame_ns`); the scratch keeps all its buffers, an outlier above the retention limit dropped once the frame is assembled. The frame travels as `OutputChunk::Raw` and no backend flattens anything
- `write_framed_blob()` - sync hand-off: writes the parts straight from the scratch, no per-blob allocation after warmup
- `compress_zlib()` - `flate2::Compress` with `reset()`, reuses `compress_buf`
- Pipelined writer thread - a sequence-number reorder buffer
  (`deliver_in_order`) fed by a channel of `WRITE_AHEAD` =
  `PIPELINE_DISPATCH_PERMITS` slots. Two pools admit work. A dispatch
  permit is taken before a framing job is spawned (or a raw item sent) and
  returned once its result is in the channel, so permits bound dispatched
  work - queued, running or blocked sending - not results. Results are
  bounded end to end by the delivery window (`PIPELINE_DELIVERY_WINDOW`
  items): the producer takes a window token before it assigns a sequence
  number, and the writer thread returns it only after that item's ordered
  handoff to the backend. A slow head therefore stalls the producer
  (`writer_window_wait_ns`) once the window's worth of items is reserved
  past the last handoff, and the reorder buffer's window is pinned to the
  same value. The window counts items, not bytes, and ends at the handoff:
  the pwrite pool and io_uring keep their own queues downstream. The
  window's only sender lives in the writer thread's inbox beside the item
  receiver, so a producer waiting on it is released when the writer thread
  exits. Every reserved sequence number owes exactly one result: a framing
  job that panics or is dropped unrun sends an ordered error for its seq,
  since a missing head would otherwise never be delivered and the window
  never refill. The channel size is not a liveness condition either:
  the writer thread receives in any order, so a full channel only throttles
  framers until it drains. A compile-time assertion keeps the channel at
  least as deep as the permit count, as a buffering choice.

## Error propagation and provenance

Every fallible library function returns `pbfhogg::Result`. An error is an
`ErrorKind` (`Io`, `PlatformUnsupported`, `InvalidArgument`, `InvalidData`,
`Internal`, `Panicked`, `External`, plus the PBF-structure kinds; a caught
worker panic is `Panicked`, never `Internal`), optional context text,
an optional `Location` (file, blob ordinal, byte offset) and, where the cause
has a type of its own, that cause as `source()`. `Error` is `Clone`, so a
first-failure slot or a cross-thread channel carries the error itself.

**Rule: a typed error keeps its kind and its cause for as long as it travels.**

- Propagate with `?`. Add words with `Error::context`, which never changes the
  kind. Reclassify only at a deliberate boundary (a config bbox that fails a
  range check becomes `InvalidData` for that config, with the leaf error as the
  cause), never as a side effect of passing an error along.
- Text is produced in two places only: the final rendering (`Error::report`,
  and the CLI's print of it) and the message of a caught panic
  (`panic_error`). Nothing in between turns an error into a `String`, an
  `io::Error::other`, a `Box<dyn Error>` or an `Error` built from
  `format!("... {e}")`. What enforces this is chiefly the type system:
  `Error` has no `From<String>` or `From<&str>`, so a string cannot become an
  error by `?` or `.into()`, and every constructor that takes text says which
  kind it is. The `brokkr.toml` textlint rules `no-io-error-other`,
  `no-io-error-new-other`, `no-io-error-restringing`, `no-map-err-to-string`,
  `no-string-error-result`, `no-box-dyn-error`, `no-error-kind-construction`
  and `no-error-interpolated-into-message` are guardrails over `crates/lib/src/` against
  common flattening shapes, including calls and types that wrap across lines.
  `crates/lib/src/error.rs` is the
  one file exempt, because it owns the constructors and the `io::Error`
  carrier.
- Decisions that depend on an OS error (both `copy_file_range` loops falling
  back to userspace on the errnos `copy_range::kernel_copy_refused` names, the
  shared `EINTR` retry in `copy_range::retry_eintr`, `sync_file` tolerating an
  unsupported fsync, classifying a failed `O_DIRECT` open) look at the original
  `io::Error` before it is converted. Once it is a `pbfhogg::Error`, the kind
  is the answer.
- An error returned through a standard `Write`/`Read`/`Seek` implementation is
  an `io::Error`; a `pbfhogg::Error` crossing that boundary rides inside it as
  a carrier, and `Error::from(io::Error)` and `report()` see through the carrier
  to the original.

**Provenance.** The code that walks the file owns it. `HeaderWalker` hands out
the blob's true ordinal and frame start (`BlobHeaderMeta`); a pool that decodes
what the walker scheduled keeps those two numbers in its work item, captures
the input path once per worker, and stamps a failure with
`Error::locate(Location::new(Some(path), Some(blob_index), Some(frame_start)))`.
`locate` applies only when the error has no location yet and applies as a unit,
so the innermost, most precise site wins. A pipeline sequence number is never a
location: it counts a filtered subset, not the file. Errors that came out of a
caller-supplied callback are never located by the library. The pread classify
pools schedule `ScheduledBlob`s: `ScheduledBlob::location` stamps the frame
start, and the blob ordinal only when the schedule knew it. Pools whose work
items carry only a frame offset (extract's `pread_execute`, altw external
stage 4) stamp the offset alone. None invents a blob ordinal.

**Size refusals of re-encoded blocks.** The pipelined writer frames a block
on the executor and returns a framing failure as that slot's ordered result,
observed by a later write or the flush, and a write error names the output,
never an input. So a block the writer would refuse must not reach it: the
shared oversize cut (`commands/split.rs`, `fit_scanned`, `fit_blocks`, and
renumber's `split::fit`) refuses a block it finds no plan for on the spot,
with the error the writer would raise (`write::check_data_frame`: payload,
body, then BlobHeader after the tagdata drop), and passes on whole only a
block the writer frames. The cut runs where the block is built, so the
refusal is located like any other failure of that blob's work: by the pool
on a worker, by the sequential caller's `locate`, by renumber's consumer at
the item's blob, and by the history stitcher at the held blob for an ending
it carries. The sort / `cat --dedupe` sweep frames on its own thread and
locates a refusal at the input and frame of the refused block's first
element, since the block gathers many inputs' elements. `FramedBlocks`
frames inside the worker and keeps the writer's refusal there.

**Exit codes.** The CLI picks exit `3` by walking the error chain for
`ErrorKind::PlatformUnsupported`, through context, `io::Error` carriers and
`External` wrappers, not by matching text. A command that runs several stages
on several threads must therefore hand the typed error across the join, not a
string.

## Compression Summary

| Path | Decompress | Compress | Backend |
|---|---|---|---|
| Read (all ingest) | every blob | - | zlib-rs via flate2 |
| Merge passthrough | none | none | - |
| Merge rewrite | yes | zlib:6 | zlib-rs via flate2 |
| Cat passthrough | none | none | - |
| Cat filtered | every blob | zlib (default) | zlib-rs via flate2 |
| add-locations-to-ways passthrough | none (~89% keep-untagged) | none | - |
| add-locations-to-ways decode | yes (way blobs + filtered nodes) | zlib (default) | zlib-rs via flate2 |

## Benchmark context (daily loop at planet, plantasjen)

The measurement record is indexed by `reference/performance/README.md`: each
target file holds current baselines and per-command breakdowns first, then
arcs and retrospectives under History. Headline planet figures
for the ratified daily loop:

| Step | Wall | Pin |
|---|---:|---|
| `apply-changes` (zstd:1, cross-disk, parallel pwrite) | 80.9 s | performance/apply-changes.md apply-changes table |
| `add-locations-to-ways --index-type external` | 546.0 s | UUID `7fd04130`, commit `16e3694` |
| `build-geocode-index` | 432.9 s | 2026-04-18 arc, performance/geocode.md |

Total ~17-18 min per daily refresh on a 30 GB-class host. The
injected-prepass flag (landed 2026-07-11) must stay inside the standing
**external <= 3% regression bound** (~16 s against the 546.0 s
baseline); the flag-on planet verdict awaits the brokkr
`--inject-prepass` passthrough and an explicit green-light, and the
enriched run becomes its own brokkr variant with its own recorded
price.
