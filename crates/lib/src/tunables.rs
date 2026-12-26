//! Every performance and behaviour tunable of the library, in one place.
//!
//! "What are the tunables?" has one answer: this file. Each constant keeps the
//! rationale it had where it was first needed. Sections are by scope.
//!
//! What does not live here: format and protocol constants fixed by a spec or
//! an on-disk layout (protobuf field numbers and wire tags, geocode record
//! sizes, `MAX_BLOB_DATASIZE`-style format limits, compact record offsets,
//! header feature strings). Those stay beside the code that encodes them.
//!
//! Merge-changes has no section of its own: its tunables are the worker
//! triple, the streaming batch size and in-flight budget, and the idle
//! `recv_timeout` below. The simplify path's chunking rule (one chunk per
//! worker) selects its gzip member layout, which makes it an output contract
//! fact rather than a tunable, so it stays in `merge_changes`.
//!
//! Public tunables (`pub const`) are re-exported from the path they were
//! public at, so no public path changed.
//!
//! Centralized is not configurable. These stay constants that the engines
//! read directly; there is deliberately no per-scope tuning struct (a read,
//! writer, pipeline, altw or geocode "tuning" passed in by the caller). Some
//! values were measured into place (the parallel writer's pool size came from
//! a pool-size sweep, several worker caps and walker thresholds from planet
//! runs), others are stated defaults (the ordered pool's window per worker
//! says so); a public knob would make each a contract its value then has to
//! defend, and would turn compile-time constants into runtime values on hot
//! paths. That second point is a reason not to make the change unmeasured,
//! not a finding that runtime values would be slower: nothing was measured
//! for this decision. Public configuration gets added for a named consumer
//! requirement, not to mirror this file.
//!
//! Tests reach small configurations through the seams that already exist:
//! `host::Resources` (`host::Fixed`) and `Parallelism` for worker counts
//! (each command keeps its own minimum, and the parallel writer always runs
//! its fixed pool), the engines' own parameters (`ordered_pool::PoolConfig`,
//! the private `par_fold_blobs` budget and batch sizes), and crate-private
//! dispatch functions for thresholds. When a constant blocks a named
//! small-fixture test, prefer a narrow private parameter at the mechanism that
//! owns it. The fault plan's nonzero threshold overrides (diff units, text
//! chunks, apply-changes create batches) are test instruments for the
//! library's integration tests, compiled only under the `pbfhogg_test_hooks`
//! cfg, which no feature reaches. One narrow exception to "no per-scope tuning
//! struct": merge-changes' `stream::Batching` carries the batch size, span
//! ceiling and in-flight budget below as the streaming mechanism's own parameter;
//! production callers pass `Batching::PRODUCTION` and only that mechanism's
//! tests pass anything else. It is not a precedent for caller-supplied
//! tuning. Known and accepted: altw external's small fixtures still open all
//! `NUM_BUCKETS` id-shard files per worker, which costs fixture time, not
//! coverage. No tunable reads the environment (ADR-0016).

// ---------------------------------------------------------------------------
// Worker sizing
//
// `host::sized_workers(resources, reserve, min, fallback)` computes
// `parallelism - reserve`, floored at `min`, or `fallback` when the host
// reports no parallelism. Each call-site family has its own triple.
// ---------------------------------------------------------------------------

/// The most threads any one worker pool is sized to, whatever the caller or
/// its `host::Resources` asks for. Pools reserve handles, channel slots and
/// windows from the count before they start a thread, so an absurd one
/// (`usize::MAX`) would panic on the reservation, and a merely huge one would
/// start threads until the system refuses. Set above what any machine we
/// know of can use. It bounds the counts only: every worker needs memory, and
/// this many can still need more than there is.
pub(crate) const MAX_WORKER_THREADS: usize = 1024;

/// Cores left out of the default decode-worker count at the pipelined and
/// hand-rolled decode pools (`sized_workers` reserve argument).
pub(crate) const DECODE_WORKERS_RESERVED: usize = 2;

/// Floor of the default decode-worker count at the pipelined and hand-rolled
/// decode pools (`sized_workers` min argument).
pub(crate) const DECODE_WORKERS_MIN: usize = 1;

/// Decode-worker count at the pipelined and hand-rolled decode pools when the
/// host reports no parallelism (`sized_workers` fallback argument).
pub(crate) const DECODE_WORKERS_FALLBACK: usize = 4;

/// Cores left out of the default `par_map_reduce` worker count: one thread for
/// the frame pump (the calling thread); the rest decode.
pub(crate) const PAR_READER_WORKERS_RESERVED: usize = 1;

/// Floor of the default `par_map_reduce` worker count.
pub(crate) const PAR_READER_WORKERS_MIN: usize = 1;

/// `par_map_reduce` worker count when the host reports no parallelism.
pub(crate) const PAR_READER_WORKERS_FALLBACK: usize = 3;

/// Cores left out of the default apply-changes worker count.
pub(crate) const APPLY_CHANGES_WORKERS_RESERVED: usize = 2;

/// Floor of the default apply-changes worker count.
pub(crate) const APPLY_CHANGES_WORKERS_MIN: usize = 2;

/// Apply-changes worker count when the host reports no parallelism.
pub(crate) const APPLY_CHANGES_WORKERS_FALLBACK: usize = 4;

/// Apply's parallel OSC ingest starts above daily planet diff sizes. Use
/// on-disk sizes so opening a small file need not read ahead to pick a path.
pub(crate) const APPLY_OSC_PARALLEL_GZIP_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const APPLY_OSC_PARALLEL_XML_BYTES: u64 = 1024 * 1024 * 1024;

/// Target decompressed bytes per apply span. The framer waits for the next
/// whole-object boundary before sealing it.
pub(crate) const APPLY_OSC_BATCH_BYTES: usize = 512 * 1024;

/// Bound the number of OSC batches waiting for ordered overlay updates,
/// independent of executor width.
pub(crate) const APPLY_OSC_INFLIGHT_BATCHES: usize = 16;

/// Bound the total raw bytes of apply's admitted spans as well as their
/// count, since a large object can overshoot the normal batch target. An
/// individual span larger than this budget is replayed serially.
pub(crate) const APPLY_OSC_INFLIGHT_BYTES: usize = 16 * 1024 * 1024;

/// Cores left out of the default merge-changes worker count.
pub(crate) const MERGE_CHANGES_WORKERS_RESERVED: usize = 0;

/// Floor of the default merge-changes worker count.
pub(crate) const MERGE_CHANGES_WORKERS_MIN: usize = 1;

/// Merge-changes worker count when the host reports no parallelism.
pub(crate) const MERGE_CHANGES_WORKERS_FALLBACK: usize = 8;

/// Inflated bytes per chunk the OSC reader's inflate-ahead thread hands to
/// the XML tokenizer, for a gzip OSC that is a regular file. Large enough
/// that one channel handoff per chunk is negligible against inflating it,
/// small enough that the tokenizer starts within a chunk's inflate time.
pub(crate) const OSC_INFLATE_CHUNK_BYTES: usize = 1024 * 1024;

/// Inflated chunks the inflate-ahead thread may queue before it blocks. With
/// the chunk the tokenizer holds and the one being filled this bounds each
/// gzip input's inflated read-ahead at `OSC_INFLATE_AHEAD_CHUNKS + 2` chunks.
pub(crate) const OSC_INFLATE_AHEAD_CHUNKS: usize = 4;

/// Batch bytes at which a merge-changes reader seals a batch for encoding:
/// document bytes for a regular-file input, whose reader frames the
/// document into spans, and recorded tag content for a stream, whose reader
/// tokenizes it. Every sealed batch becomes its own gzip member (or plain
/// fragment) with its own action sections, so changing it changes the
/// output bytes but never the changes or their order; nothing about the
/// host or `-j` does either. Small enough to spread one input over the
/// pool, large enough that member and section overhead stays negligible.
pub(crate) const MERGE_CHANGES_BATCH_BYTES: usize = 512 * 1024;

/// Document bytes a framing OSC reader may hold in one span it has not yet
/// sealed. A span is sealed at the first cut point past
/// `MERGE_CHANGES_BATCH_BYTES`, so only a stretch with no cut point (one
/// huge object, or valid markup the framer does not cut inside) reaches
/// this; past it the input is read to its end by the tokenizing reader
/// instead, which is exact and bounded but serial. Sized far above any
/// object in real OSC so production input never falls back.
pub(crate) const OSC_SPAN_CEILING_BYTES: usize = 64 * 1024 * 1024;

/// Bytes a framing OSC reader appends to its span per read. A cut copies
/// the scanned-past tail of the last read into the next span, so this
/// bounds that copy; small next to a batch, large next to a read call.
pub(crate) const OSC_FRAME_FEED_BYTES: usize = 64 * 1024;

/// Raw element bytes admitted to merge-changes encoding and not yet written
/// to the output or a spill file, summed over every input. Credit is taken
/// when a reader seals a batch and returned when the coordinator writes the
/// encoded member, so resident batch memory is a bounded multiple of this
/// (the lexical batch, its descriptors and the encoded member it becomes),
/// plus one batch under construction per reader. 64 MiB keeps 30+ workers
/// fed with 512 KiB batches while staying far below the old whole-output
/// residency.
pub(crate) const MERGE_CHANGES_INFLIGHT_BYTES: usize = 64 * 1024 * 1024;

/// Cores left out of the gzip worker count of the derive-changes OSC
/// assembler before applying the requested worker cap.
pub(crate) const DERIVE_GZIP_WORKERS_RESERVED: usize = 0;

/// Floor of the gzip worker count of the derive-changes OSC assembler.
pub(crate) const DERIVE_GZIP_WORKERS_MIN: usize = 1;

/// Gzip worker count of the derive-changes OSC assembler when the host
/// reports no parallelism.
pub(crate) const DERIVE_GZIP_WORKERS_FALLBACK: usize = 4;

// ---------------------------------------------------------------------------
// Hand-rolled decode pools: channel depths and reorder capacities
//
// Every hand-rolled descriptor -> worker -> reorder pool (classify, extract,
// tags-filter, altw passthrough and stage 4, ...) shares these depths.
// ---------------------------------------------------------------------------

/// Depth of the descriptor channel feeding a hand-rolled decode pool's
/// workers.
pub(crate) const POOL_DESCRIPTOR_CHANNEL_DEPTH: usize = 16;

/// Descriptors published together by a streaming header walk. A batch is
/// 6 KiB and feeds the default result window for 32 decode workers.
pub(crate) const SCHEDULE_STREAM_BATCH_BLOBS: usize = 256;

/// Full batches buffered between the walker and the ordered pool. The
/// producer and receiver can also each hold a batch, independently of the
/// pool's window of issued jobs.
pub(crate) const SCHEDULE_STREAM_QUEUE_BATCHES: usize = 2;

/// Depth of the result channel a decode pool's workers send to: the
/// unordered classify pools, extract's hand-built ones, and the counted
/// ordered pool (`crate::ordered_pool::run_ordered`, capped there at the
/// run's window). The streamed ordered pool has a channel per task instead
/// and uses this depth only as the slack of
/// `ordered_pool::single_terminal_window`. Altw stage
/// 4's 256-depth A/B probe, from when it was a hand-built pool, showed the
/// `s4_send_ms` pressure was steady-state consumer/compression saturation,
/// not burst absorption: a deeper channel just moved the wait into the
/// writer pipeline with no wall change.
pub(crate) const POOL_RESULT_CHANNEL_DEPTH: usize = 32;

/// Admission window of cat `--clean`'s ordered pool (at most this many
/// decoded results alive between decode and write).
pub(crate) const POOL_REORDER_CAPACITY_WIDE: usize = 64;

/// Default result window of the ordered pool (`crate::ordered_pool`), per
/// worker: at most `workers x` this many tasks are admitted but not yet
/// consumed. Large enough that a worker is never parked behind a slightly
/// slow neighbour, small enough that buffered results stay bounded. Carried
/// over from renumber's pool, where it was set; for every other pool it is a
/// default, not a measurement.
pub(crate) const ORDERED_POOL_WINDOW_PER_WORKER: usize = 8;

/// Floor of the ordered pool's default result window.
pub(crate) const ORDERED_POOL_WINDOW_MIN: usize = 32;

/// Maximum number of repack input results in the classify window. The
/// planner has a separate byte budget for sources it takes out of this
/// window. A depth of 64 gives a 32-worker decoder room to run ahead.
pub(crate) const REPACK_DECODE_WINDOW: std::num::NonZeroUsize =
    std::num::NonZeroUsize::MIN.saturating_add(63);

/// Repack grow partitions that trigger a parallel encode batch, in
/// addition to the source byte budget. A mixed blob can close a partition
/// per kind, so the queue can cross the threshold by two. Two tasks per
/// core on a 32-core host allow for uneven encoding and compression costs.
pub(crate) const REPACK_GROW_BATCH_BLOCKS: usize = 64;

/// Decoded source bytes retained by the repack grow planner. Charged once
/// per source, including its inline lookup tables, until its last slice
/// drops. 128 MiB leaves room for many normal input blobs while keeping
/// the planner's working set separate from the decoder and writer queues.
pub(crate) const REPACK_RETAINED_SOURCE_BYTES: usize = 128 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Read path
// ---------------------------------------------------------------------------

/// Pipelined reader: streams that can only be read drain a filtered blob's
/// body in chunks of this size through one buffer per stage 1 walk.
pub(crate) const FILTER_DRAIN_BUF_BYTES: usize = 8 * 1024;

/// Speculation for a walk in the positional mode (`read::positional`), on
/// `O_DIRECT` input: threads reading the bodies discovery authorizes ahead of
/// the walk, each one exact read per frame, into the body cache the walk
/// takes them from. They supply the read queue depth for kept bodies that
/// the page cache and `WILLNEED` supply on buffered input. Four readers left
/// the walk waiting on frames of about 75 KB and 32 did not (bygg,
/// 2026-12-03, `reference/performance/read-pipeline.md`).
/// `POSITIONAL_BODY_READ_BYTES` bounds the payload bytes all of them read at
/// once (one read is always admitted whatever its size): about four
/// official-planet frames, as many as were read at once before; it does not
/// bind on small frames, and was not measured against no bound.
pub(crate) const POSITIONAL_BODY_READERS: usize = 32;
pub(crate) const POSITIONAL_BODY_READ_BYTES: u64 = 8 * 1024 * 1024;

/// Speculation on `O_DIRECT` input: the bodies the body cache may hold or
/// have in flight ahead of the walk, and their bytes. A full cache holds
/// discovery, never the walk, which reads a body itself when it is not
/// there; one body is always admitted whatever its size. The bytes bound
/// what planet-sized frames hold (about 35 of them, near the 32 frames that
/// bounded them before); the frames give small ones room for the readers.
pub(crate) const POSITIONAL_BODY_FRAMES: usize = 128;
pub(crate) const POSITIONAL_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// Speculation on buffered input: the bytes of authorized bodies discovery
/// may have advised `WILLNEED` past the end of the walk's completed prefix.
/// The kernel reads them asynchronously, which is the read queue depth for
/// kept bodies; past this discovery waits for the walk.
pub(crate) const POSITIONAL_ADVICE_BYTES: u64 = 256 * 1024 * 1024;

/// Speculation on buffered input: the bodies discovery may have advised past
/// the end of the walk's completed prefix, whatever their bytes, so a run of
/// tiny kept frames behind a stalled walk does not grow discovery's record of
/// them without bound. Far above what `POSITIONAL_ADVICE_BYTES` admits of
/// planet-sized frames.
pub(crate) const POSITIONAL_ADVICE_FRAMES: usize = 4096;

/// Speculation, header warming: walker threads, each claiming the next
/// window ahead of discovery's header walk, at most
/// `POSITIONAL_SPECULATORS` windows past it. The header walk
/// is a dependency chain at queue depth one; the speculators walk later
/// windows from a resynchronised frame start so that the walk's probes
/// find their pages cached (on `O_DIRECT` input, their bytes in the read's
/// probe cache). Each speculator is itself a chain at device latency, so
/// their count is the queue depth the walk is warmed with: at eight the
/// walk outran them on planet and read thousands of headers itself. At most
/// one is spawned per smallest window (`POSITIONAL_WINDOW_MIN_BYTES`) past
/// the walk's own. `POSITIONAL_WINDOW_BYTES` is the largest window,
/// `POSITIONAL_WINDOW_FRAMES` what sizes one.
///
/// Discovery and the warmers run at most one window more than this past the
/// end of the walk's completed prefix, so a stalled consumer does not leave
/// them warming headers it will not reach for a long time. At a quarter of
/// that on planet, 2 GiB, the warmers fell behind a relation walk on
/// `O_DIRECT` input and it read about 11,600 headers itself instead of about
/// 3,100 (1.7 s against 1.1 s, bygg, 2026-12-02).
pub(crate) const POSITIONAL_SPECULATORS: usize = 32;
pub(crate) const POSITIONAL_WINDOW_BYTES: u64 = 256 * 1024 * 1024;

/// Speculation, header warming: a warmer window holds about this many frames
/// of the mean size discovery has walked, between
/// `POSITIONAL_WINDOW_MIN_BYTES` and `POSITIONAL_WINDOW_BYTES`. A warmer
/// takes one device latency per frame, so a frame count, not a byte count,
/// sets how long it needs, whatever the file's frame size; and a seed search
/// reads up to a frame, so it stays a small share of a window. With fixed
/// 256 MiB windows the first one, which has no warmer, held the walk of a
/// file of 75 KB frames back for its first half second (bygg, 2026-12-03).
pub(crate) const POSITIONAL_WINDOW_FRAMES: u64 = 200;
pub(crate) const POSITIONAL_WINDOW_MIN_BYTES: u64 = 4 * 1024 * 1024;

/// Speculation, header warming: the data frames discovery walks before the
/// first window is sized; the warmers wait for them.
pub(crate) const POSITIONAL_WINDOW_SAMPLE_FRAMES: u64 = 16;

/// Positional filtered read: how far into its window a speculative walker
/// searches for a frame start, in reads of `POSITIONAL_SEED_CHUNK_BYTES`.
/// Above the largest frame a writer produces in practice (the official
/// planet's are about 1.8 MB), so a window holds a frame start within it.
/// The search of a small window is cut to one part in
/// `POSITIONAL_SEED_SEARCH_SHARE` of it (a dozen frames, with
/// `POSITIONAL_WINDOW_FRAMES` in one, and never under one chunk), so a file
/// with no recognisable frame start does not have whole windows read.
pub(crate) const POSITIONAL_SEED_SEARCH_SHARE: u64 = 16;
pub(crate) const POSITIONAL_SEED_SEARCH_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const POSITIONAL_SEED_CHUNK_BYTES: usize = 64 * 1024;

/// Speculation on `O_DIRECT` input: the most probe bytes discovery and the
/// warmers may hold for the walk, which bypasses the page cache and so
/// cannot be warmed through it. Sized for the speculation's horizon
/// (`POSITIONAL_SPECULATORS`): on a planet with locations on ways
/// (about 470 KB frames) that was up to 18,800 frames, each a 4 KiB probe and
/// usually a header continuation. Windows sized by frames make that about
/// 6,600 where frames are of one size and no window is at its smallest; the
/// horizon follows the widest window there has been. Admission is first come, so a cache too
/// small for the lookahead keeps the far heads of the warmers' windows and
/// refuses what the walk reaches next; a full cache only means the walk
/// reads the rest itself.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) const POSITIONAL_PROBE_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Speculation on `O_DIRECT` input: the most probe entries held, whatever
/// their bytes, since a header continuation can be a few bytes and a
/// payload-byte cap alone would not bound the map. Two entries per frame of
/// the horizon, with room to spare.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) const POSITIONAL_PROBE_CACHE_ENTRIES: usize = 96 * 1024;

/// Read-ahead of a buffered stream that rejects nothing
/// (`read::stream_ahead`): the furthest past the walk its thread keeps the
/// file advised `WILLNEED`; it starts only when more than this is left to
/// read. With 64 MiB the node section of a planet read ran at about 6 GB/s
/// instead of 3.3 (bygg, 2026-12-03,
/// `reference/performance/read-pipeline.md`); no other distance was measured.
pub(crate) const STREAM_AHEAD_BYTES: u64 = 64 * 1024 * 1024;

/// How far ahead that thread starts; the distance then grows with what the
/// walk has read, so a read that ends early leaves little advised behind.
pub(crate) const STREAM_AHEAD_START_BYTES: u64 = 16 * 1024 * 1024;

/// How far the walk comes between two top-ups of the advice, so it wakes the
/// advising thread once per this many bytes.
pub(crate) const STREAM_AHEAD_REFILL_BYTES: u64 = 8 * 1024 * 1024;
const _: () = assert!(
    STREAM_AHEAD_REFILL_BYTES < STREAM_AHEAD_START_BYTES
        && STREAM_AHEAD_START_BYTES <= STREAM_AHEAD_BYTES
);

/// Bytes advised between two looks at the stop flag: what ending the read can
/// wait for.
pub(crate) const STREAM_AHEAD_BATCH_BYTES: u64 = 1024 * 1024;

/// Number of raw blobs the I/O thread can read ahead.
pub(crate) const DEFAULT_READ_AHEAD: usize = 16;

/// Number of decoded blocks that can be in-flight before backpressure stalls decode.
pub(crate) const DEFAULT_DECODE_AHEAD: usize = 32;

/// Number of decoded blocks buffered between the pipeline and the consumer iterator.
pub(crate) const BLOCK_QUEUE: usize = 8;

/// Total compressed bytes allowed in flight across the frame pump's queue and
/// the decode workers. Bounds the reader working set independent of file size.
pub(crate) const PAR_INFLIGHT_BUDGET: u64 = 256 * 1024 * 1024;

/// Maximum number of compressed blobs gathered into one batch handed to a
/// worker. Amortizes queue synchronization without starving load balancing.
pub(crate) const PAR_BATCH_MAX_BLOBS: usize = 64;

/// Byte target that flushes a batch: the pump flushes the current batch before
/// admitting a blob that would carry its retained weight past this, so a batch
/// exceeds it only when a lone blob larger than the whole target forms its own
/// one-element batch (blobs are never split).
pub(crate) const PAR_BATCH_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Slots ahead of `next_seq` a reorder buffer will grow to before it calls the
/// producer a runaway.
///
/// `push` sizes `pending` from the sequence number it is handed, so before
/// this bound existed a producer that ran away from a stalled slot could
/// grow the buffer to an arbitrary size and the only thing stopping it was
/// permit accounting in the caller - an invariant that lived nowhere near
/// the code that depended on it, and that every one of the twenty call
/// sites had to re-establish for itself.
///
/// The default is deliberately far above any real pipeline window (the
/// largest caller asks for a few hundred slots) so it never fires on a
/// working configuration: it converts an unbounded memory-exhaustion vector
/// into a localised panic that names the buffer. Callers that know their
/// exact permit count can pin it with `ReorderBuffer::with_max_window`.
pub(crate) const DEFAULT_MAX_WINDOW: usize = 65_536;

/// Size of the initial header probe `pread` per blob. One page covers the
/// 4-byte length prefix plus the header bytes for essentially every blob
/// in real PBFs; the fallback path in `next_header` handles the rare
/// exception where a blob's header exceeds the probe window. A header walk
/// reads at most this much at each refill, except the two that read
/// [`HEADER_WINDOW_SIZE`] windows over dense frames: an `O_DIRECT`
/// `HeaderWalker` walk and the public seekable reader.
pub(crate) const HEADER_PROBE_SIZE: usize = 4096;

/// Size of a window-reading header walk's read (an `O_DIRECT` `HeaderWalker`
/// walk, the public seekable reader: walks with no helpers to read ahead of
/// them, though not every walk without helpers reads windows; the
/// front-of-file probes do not) when its recent frames are dense
/// ([`HEADER_WINDOW_DENSE_FRAME_BYTES`]) for [`HEADER_WINDOW_STREAK`]
/// refills: one `pread` covering the next header and the frames after it,
/// kept across payload skips so the headers inside it cost no syscall. The
/// walk's frame N+1 offset is only known from frame N's header, so a 4 KiB
/// probe per frame is one device latency per frame with nothing else in
/// flight; a window this size resolves many headers per latency. It bounds
/// what the walk's own window read fetches past its last header when the
/// walk stops early. Walks with header helpers read no windows, their
/// helpers reading ahead without the payloads between headers. On the
/// seekable reader, cold Germany header walks took 5.4 s on probes and
/// 1.6 s with windows, both under `RANDOM` advice
/// (`reference/performance/read-pipeline.md`, "The public seekable
/// reader").
pub(crate) const HEADER_WINDOW_SIZE: usize = 1024 * 1024;

/// How far past each header window the public seekable reader advises
/// `WILLNEED` (`read::positional_source`): two windows. Over a sustained
/// run of dense frames its walk reads nearly every byte. In exploratory
/// cold cells on the bench host, Germany's header walk took 1.52 s without
/// the advice and 1.26 s with it, the old buffered stream 1.24 s; a window
/// bridged to the previous one's end without advice changed nothing (1.5 s)
/// (`reference/performance/read-pipeline.md`, "The public seekable
/// reader"). Successive leads overlap by about a window. Only this lead was
/// tried.
pub(crate) const HEADER_WINDOW_LEAD_BYTES: u64 = 2 * HEADER_WINDOW_SIZE as u64;

/// Payloads in a row the public seekable reader passes over sparse frames
/// (a full density ring above [`HEADER_WINDOW_DENSE_FRAME_BYTES`]) before it
/// advises its file `POSIX_FADV_RANDOM`; a payload it reads, a window or a
/// moving seek advises `POSIX_FADV_SEQUENTIAL` again
/// (`read::positional_source`). Readahead past each header probe otherwise
/// fetches the payloads the walk skips. In exploratory cold single cells on
/// the bench host, planet's header walk took 7.2 s with this and 8.4 s
/// (matched median) without, and a walk that reads every 50th frame whole
/// and skips the rest 8.3 s against 9.7 s
/// (`reference/performance/read-pipeline.md`, "The public seekable
/// reader"). Only this count was tried.
pub(crate) const SEEKABLE_RANDOM_AFTER_SKIPS: u32 = 8;

/// Block size of every `WILLNEED` call (`fadvise::will_need`). Linux caps
/// one call at the larger of the device's optimal I/O size and the file's
/// readahead window (128 KiB each on the bench host) and silently drops the
/// rest of a longer range, so a range is issued as consecutive calls, each
/// inside one block of this size aligned at a multiple of it. A host whose
/// cap is smaller than this would still drop the tail of each call.
pub(crate) const WILLNEED_CALL_BYTES: u64 = 128 * 1024;

/// The bytes one `copy_file_range` call asks for when the range copy reads
/// ahead of itself (`write::copy_range::CopyAhead`), the batch its `WILLNEED`
/// advice goes out in, and the deficit at which a reader refills it. Each
/// call is the point where the copy's progress moves the advice forward and
/// the cancellation token is checked. An exploratory pair suggests chunking
/// alone does not account for the gain: cold Germany `sort` ran 3.7 s with
/// 8 MiB calls and no advice against 2.2 s with advice
/// (`reference/performance/sort.md`, "Read-ahead inside the passthrough
/// copy"). Only this size was tried.
pub(crate) const COPY_AHEAD_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

/// How far past the demand a buffered range read or copy advises `WILLNEED`,
/// clipped to the range: the lead of a sink that runs one range at a time
/// (the buffered writer and the io_uring writer's inline advice); the
/// `pwrite` pool divides it among its workers. The copy's own demand reads
/// get the kernel's default readahead window and nothing deeper, so a cold
/// range copied whole reads at shallow queue depth; this keeps the device
/// queue full ahead of it. Cold `sort` on the bench host, matched against the old
/// pass 1 warming: Germany 3.0 to 2.2 s, planet 61 to 46 s
/// (`reference/performance/sort.md`). Only this distance was tried.
pub(crate) const COPY_AHEAD_BYTES: u64 = 64 * 1024 * 1024;

/// Mean frame size (prefix, header and payload) below which a header walk
/// that reads windows ([`HEADER_WINDOW_SIZE`] names the two) reads
/// [`HEADER_WINDOW_SIZE`] windows instead of [`HEADER_PROBE_SIZE`] probes.
/// Roughly one cold read latency times device bandwidth: above it, the bytes
/// a window reads between headers cost more than the latency they save. Geofabrik-style 8,000-element files (about 66 KB per frame) fall
/// below it, the official planet dump (about 1.8 MB per frame) above it, so
/// its walk keeps the per-frame probe.
pub(crate) const HEADER_WINDOW_DENSE_FRAME_BYTES: u64 = 128 * 1024;

/// How many recently completed frames the header walk's window decision
/// averages over. A fixed ring, so a change of density settles within this
/// many frames, and an alternation of small and large frames reads as its
/// mean rather than as whichever frame came last.
pub(crate) const HEADER_WINDOW_SAMPLE_FRAMES: usize = 8;

/// Dense header-walk refills in a row before a refill reads a
/// [`HEADER_WINDOW_SIZE`] window instead of a probe, on a walk that reads
/// windows (where every cold refill waits on the device). The
/// dense refill that completes the streak reads the first window, after one
/// probe for each dense refill before it; a sparse refill resets it.
pub(crate) const HEADER_WINDOW_STREAK: u32 = 4;

/// Maximum capacity (bytes) of a buffer retained in a decompression pool.
/// Larger buffers are dropped on return instead of recycled, so an outlier
/// block cannot pin its size in the pool. A cache policy, not a format
/// bound: a decoded buffer holds the payload (up to 32 MiB) plus its inline
/// string and group tables, which can exceed the payload on table-heavy
/// input. Repeated blocks above it churn the allocator again.
///
/// 16 MiB retains every buffer of the planet file (payload plus tables; its
/// blocks run a few MiB, pool drops 0 at `getparents` planet on bygg). The
/// earlier 4 MiB cap, combined with a 4x-compressed-size reservation,
/// dropped every planet buffer (see `reference/performance/read-pipeline.md`, "Decode
/// buffers sized from the blob and recycled"). One retained outlier per
/// worker is the cost: up to this much per pread worker.
///
/// The same limit binds the plain decode buffers workers keep across blobs
/// outside a pool, checked once per task by `blob::release_decode_outlier`, so no
/// kept decode buffer holds more than this between blobs.
pub(crate) const DECOMPRESS_POOL_MAX_RETAINED_CAPACITY: usize = 16 * 1024 * 1024;

/// Maximum idle capacity (bytes, the sum of buffer capacities) one
/// decompression pool retains. Per pool, not per process: the pread engines
/// build one pool per worker, which in their synchronous shape holds one
/// buffer at a time; the shared `run_pipeline` pool holds up to its decode
/// window. It bounds idle storage only, not checked-out buffers.
pub(crate) const DECOMPRESS_POOL_MAX_RETAINED_BYTES: usize = 256 * 1024 * 1024;

/// Maximum number of buffers retained in a decompression pool.
/// Defense-in-depth beside the byte budget, which does not bound a pool of
/// tiny buffers.
pub(crate) const DECOMPRESS_POOL_MAX_BUFFERS: usize = 64;

/// Decompression buffer capacity guess, as a multiple of the compressed size:
/// the capacity requested for a blob that declares no `raw_size`. Blobs that
/// declare one are sized from it exactly.
pub(crate) const DECOMPRESS_EXPANSION_GUESS: usize = 4;

/// `WILLNEED` coalescing gap: schedule bodies separated by up to this many
/// bytes (a BlobHeader-sized gap) are joined into one advised range.
pub(crate) const WILLNEED_COALESCE_GAP_BYTES: u64 = 4 * 1024;

/// How far ahead of the dispatch position (bytes) the sliding `WILLNEED`
/// prefetch advises, rather than prefetching the entire schedule before any
/// reads begin.
pub(crate) const WILLNEED_WINDOW_BYTES: u64 = 256 * 1024 * 1024;

/// Bodies a streamed pass's body adviser (`read::body_advice`) tracks at
/// once, offered or being read: past it the walk's offers are dropped and
/// those bodies are read on demand. Between publication and the read sit the
/// walk's batch being filled, the two queued batches of
/// `SCHEDULE_STREAM_BATCH_BLOBS`, the batch the pool is taking from, and the
/// pool's window and descriptor queue: about 1,100 bodies at 32 workers,
/// which this covers. The stream's own backpressure (the batch queue and
/// the pool window) already bounds how many bodies are published and
/// unread; this cap bounds the stale tail of the adviser's queue and the
/// bodies it tracks while it waits on its `WILLNEED_WINDOW_BYTES` budget.
/// Only this value was tried.
pub(crate) const BODY_ADVICE_BODIES: usize = 2048;

/// Byte budget of the region grid's index.
pub(crate) const GRID_MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;

/// Coverage budget of the region grid in (cell, region) pairs: the index byte
/// budget over four bytes per pair.
pub(crate) const GRID_MAX_PAIRS: u64 = GRID_MAX_INDEX_BYTES / 4;

/// Largest soft `RLIMIT_NOFILE` the process helpers report, so downstream
/// arithmetic cannot overflow when the limit is `RLIM_INFINITY` (`u64::MAX`
/// on Linux).
pub(crate) const NOFILE_SOFT_LIMIT_CLAMP: u64 = 1 << 30;

/// Soft `RLIMIT_NOFILE` assumed when the `getrlimit` probe itself fails, so
/// callers can still compute a sensible cap.
pub(crate) const NOFILE_PROBE_FAILED_ASSUMED_SOFT: u64 = 1024;

// ---------------------------------------------------------------------------
// Write path
// ---------------------------------------------------------------------------

/// Shared buffered and aligned I/O transfer size. The direct backends'
/// fixed transfer buffers are whole multiples of it (direct read-ahead
/// transfers whole extents of several), so it bounds the direct I/O
/// alignment a file may require (a larger one is refused at open; see
/// `crate::direct_io`).
pub(crate) const IO_BUF_BYTES: usize = 256 * 1024;
const _: () = assert!(IO_BUF_BYTES.is_multiple_of(crate::direct_io::DIO_ALIGN_FLOOR));

/// Size of one leased direct-input extent (`read::direct_extents`): the
/// aligned allocation that frame bodies are leased from. A frame that does
/// not fit the rest of the current extent starts a new one, copying only
/// the read-ahead tail (under one `IO_BUF_BYTES` transfer), so this bounds
/// that copy's share of the input to about `IO_BUF_BYTES / this`. Extents
/// of this size are cached and reused; a larger one is sized to its frame
/// and freed. A multiple of `IO_BUF_BYTES`, so of every alignment a direct
/// open accepts.
pub(crate) const DIRECT_EXTENT_BYTES: usize = 8 << 20;
const _: () = assert!(DIRECT_EXTENT_BYTES.is_multiple_of(IO_BUF_BYTES));

/// Cap on the extent storage one leased direct source allocates, held by
/// leases, by read-ahead jobs or cached. The frames in flight pin extents (a
/// frame pool issues `workers + FRAME_POOL_WINDOW_SLACK` frames ahead of its
/// fold); past the cap the source stops reading ahead and copies bodies out
/// of its own buffer instead of waiting. Bodies copied because they span two
/// extents are owned allocations outside the cap.
/// Above the largest frame the format allows, so no frame size alone is
/// refused.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) const DIRECT_EXTENT_CAP_BYTES: usize = 256 << 20;

/// Read-ahead threads per direct source, each filling one whole
/// `DIRECT_EXTENT_BYTES` extent per transfer. On bygg's NVMe drive a cold
/// sequential direct read ran at 3.1-4.0 GB/s with up to 1 MiB in flight
/// (one 256 KiB read, or four 256 KiB reads on threads or io_uring) and at
/// 6.3-7.1 GB/s with 2 MiB or more in flight; two threads of 4 MiB reads
/// gave 7.0 GB/s (`crates/lib/examples/read_issue_probe.rs`). What raises
/// throughput is the bytes in flight, not the issuing mechanism.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) const DIRECT_READ_AHEAD_WORKERS: usize = 2;

/// Read-ahead jobs (whole extents) a leased direct source keeps issued: one
/// in each worker and one queued behind it, so a worker never idles while
/// the walk consumes a reply. Each is charged to the extent cap.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) const DIRECT_READ_AHEAD_JOBS: usize = 4;

/// Where a copying direct stream (every `O_DIRECT` `FileReader`) starts
/// reading ahead: it reads one `IO_BUF_BYTES` transfer at a time until its
/// position passes this, then hands the rest to the read-ahead workers. A
/// probe that reads the OSMHeader and the first data header usually ends
/// inside the first transfer, so it starts no worker and reads one
/// transfer; a stream pays one synchronous transfer before the workers
/// start.
#[cfg_attr(not(feature = "linux-direct-io"), allow(dead_code))]
pub(crate) const DIRECT_STREAM_READ_AHEAD_AFTER: usize = IO_BUF_BYTES;

/// Default per-block element cap used by `BlockBuilder::new`.
///
/// Matches the common PBF packing convention used by osmium. Non-zero by
/// type, like every element cap: a zero cap is unrepresentable rather than
/// checked.
pub const DEFAULT_ELEMENT_CAP: std::num::NonZeroUsize =
    std::num::NonZeroUsize::MIN.saturating_add(7999);

/// Number of worker threads doing `pwrite`s / `copy_file_range`s in
/// parallel. 16 is the empirical planet-bench value (commit `80b37dfb`,
/// 2026-04-21, raising it from 4); the smaller settings leave disk
/// bandwidth on the table. Could become a CLI flag later.
///
/// The doc here used to justify 8 while the constant read 16, because
/// that commit changed the number and rewrote the prose around a value
/// it did not use.
pub(crate) const POOL_SIZE: usize = 16;

/// Per-worker channel capacity. Kept small so the writer thread's
/// dispatch doesn't outrun the pool. A `WriteOp::Write` owns one frame's
/// buffer (a rewritten output frame, or a whole input frame on an owned
/// passthrough route); a `WriteOp::CopyRange` owns no buffer. The
/// channels therefore queue at most `PER_WORKER_CAPACITY` × `POOL_SIZE`
/// operations, and what that holds scales with `POOL_SIZE` and with the
/// allocated capacity of the frames queued. It is not the pool's whole
/// residency: each worker also holds the operation it is executing, and
/// the dispatcher one blocked on a full queue.
pub(crate) const PER_WORKER_CAPACITY: usize = 8;

/// Staged buffered output requests writeback in complete, page-aligned
/// ranges. One request per checkpoint keeps submission coarse.
pub(crate) const WRITEBACK_RANGE_BYTES: u64 = 128 * 1024 * 1024;

/// Capacity of the ordered channel between producers and the writer thread.
///
/// # Why this equals [`PIPELINE_DISPATCH_PERMITS`]
///
/// The channel has room for one full batch of dispatches. Permits bound tasks
/// dispatched but not yet sent: each sender returns its permit after sending,
/// even while its item is still buffered. Items in the channel and the
/// reorder buffer are bounded by [`PIPELINE_DELIVERY_WINDOW`] instead.
///
/// A send can block on a full channel while the writer is handing a chunk to
/// its backend.
/// This cannot create a scheduling deadlock with framing: the writer uses a
/// dedicated OS thread and receives items into its `ReorderBuffer` without
/// waiting for a particular seq. It can drain the channel even when all rayon
/// workers are blocked in sends. Only writing ready items is ordered by seq.
///
/// Backpressure comes from both the producer's permit wait and channel sends.
pub(crate) const WRITE_AHEAD: usize = PIPELINE_DISPATCH_PERMITS;

/// Maximum number of in-flight rayon dispatches in the pipelined writer.
///
/// Counting-semaphore cap that bounds how many uncompressed block `Vec<u8>`s
/// can be owned by rayon closures simultaneously (queued, being compressed,
/// or waiting on the bounded output channel). Without this, `rayon::spawn`'s
/// unbounded internal task queue grows without limit when the producer side
/// out-runs compression throughput - exactly what happened in commit
/// `e7219f0` on planet when parallel pass 1 / stage 2a / stage 2d started
/// emitting blocks faster than zlib:6 could drain them, killing pbfhogg via
/// OOM at 26 GB anon RSS.
///
/// What it bounds: dispatched framing work (queued, running, or blocked
/// sending) and producer-side raw sends - for the input blocks, about
/// `PIPELINE_DISPATCH_PERMITS × block size` (~256 MB at ~4 MB per
/// uncompressed block, an assumed size, not an enforced one). A permit
/// returns once its result is in the writer channel, so results waiting
/// there or in the writer's reorder buffer are bounded by
/// [`PIPELINE_DELIVERY_WINDOW`] instead.
pub(crate) const PIPELINE_DISPATCH_PERMITS: usize = 64;

/// Maximum number of pipelined-writer items reserved but not yet handed to
/// the backend: the end-to-end admission window.
///
/// The producer takes one window token per item before it is given a
/// sequence number, and the writer thread returns it only after the item's
/// ordered handoff. Sequence numbers are assigned in reservation order and
/// delivered in sequence order, so no item can sit more than this many
/// positions past the next one to deliver, and a slow head stalls the
/// producer here instead of letting finished frames pile up behind it. It
/// is a separate pool from [`PIPELINE_DISPATCH_PERMITS`] on purpose: that
/// one bounds retained input work, this one tolerated output latency, and
/// folding them together would either throttle framing behind a slow head
/// or admit as many queued input blocks as the window allows.
///
/// It counts items, not bytes; the bytes its reorder-buffer leg held at peak
/// are `writer_reorder_bytes_high_water`. The value is headroom above what planet runs
/// were seen to need - a reorder span in the low hundreds behind a slow
/// head, plus the dispatch permits and the channel - so that ordinary input
/// does not wait on it; it is not a guarantee that no input ever does.
pub(crate) const PIPELINE_DELIVERY_WINDOW: usize = 512;

/// The window must cover a full batch of dispatches plus the channel, or it
/// rather than the dispatch pool would cap framing parallelism.
const _: () = assert!(
    PIPELINE_DELIVERY_WINDOW >= PIPELINE_DISPATCH_PERMITS + WRITE_AHEAD,
    "PIPELINE_DELIVERY_WINDOW must cover the dispatch permits and the channel"
);

/// Keep room for a full batch of dispatches when changing either capacity.
/// This is a buffering choice; liveness comes from the writer's independent,
/// unordered receive loop, as described in [`WRITE_AHEAD`].
const _: () = assert!(
    WRITE_AHEAD >= PIPELINE_DISPATCH_PERMITS,
    "WRITE_AHEAD must have room for a full batch of dispatches"
);

/// Default chunk size: 2 MB uncompressed per gzip member. Larger chunks
/// amortize the 18-byte per-member framing and let DEFLATE find more
/// cross-sequence matches; smaller chunks expose more parallelism at
/// the worker pool. 2 MB is the `pigz` default and matches reviewer
/// consensus for typical text-like workloads.
pub const DEFAULT_CHUNK_SIZE: usize = 2 * 1024 * 1024;

/// Bounded channel depth for both raw-in and compressed-out queues.
/// Sized at `2 * worker_count` so a full queue on either side
/// backpressures the producer thread naturally without starving the
/// pool. Together with [`DEFAULT_CHUNK_SIZE`] it sets the writer's memory
/// envelope, which grows with the worker count; `ParallelGzipWriter::new`
/// states the bound.
pub(crate) const QUEUE_SLOTS_PER_WORKER: usize = 2;

/// Number of io_uring registered buffers, each `IO_BUF_BYTES`: 64 x 256 KiB
/// = 16 MiB, the one pool shape every io_uring bench measures. The writer
/// registers exactly this pool or refuses (see step 5 of
/// `uring_init_and_run`); it never shrinks it to fit. Registration charges
/// the pinned pages against the user's `RLIMIT_MEMLOCK` allowance, shared by
/// every process of that user.
#[cfg(feature = "linux-io-uring")]
pub(crate) const NUM_BUFS: u16 = 64;

/// The ring writer records which slots the kernel owns in one `u64` bitmask
/// (`UringState::outstanding`), one bit per buffer, and a completion is only
/// accepted for a slot whose bit is set. Widening the pool past 64 means
/// widening that mask.
#[cfg(feature = "linux-io-uring")]
const _: () = assert!(
    NUM_BUFS <= 64,
    "NUM_BUFS exceeds the u64 outstanding-slot mask of the io_uring writer; widen it first"
);

/// Range reads the io_uring writer keeps in flight for `CopyRange` items,
/// each at most `IO_BUF_BYTES`: 32 x 256 KiB = 8 MiB, above the 2 MiB of
/// bytes in flight that direct reads need to run at drive speed
/// (`crates/lib/examples/read_issue_probe.rs`; 1 MiB or less held reads at 2.1-4.0
/// GB/s on bygg). Range bytes are usually short runs between rewritten
/// blobs (Germany daily apply-changes averages about 430 KB), so depth has
/// to come from reading several ranges at once, not from larger reads.
#[cfg(feature = "linux-io-uring")]
pub(crate) const URING_RANGE_READS: usize = 32;
/// The ring's submission queue (`2 * NUM_BUFS` entries) holds one write per
/// buffer plus every live range read.
#[cfg(feature = "linux-io-uring")]
const _: () = assert!(URING_RANGE_READS <= NUM_BUFS as usize);

/// Registered slots a direct input's range reads may hold as aligned staging
/// at once (4 MiB), out of `NUM_BUFS`. The rest stay for output slabs, so
/// staging can never take every slot from the output it fills.
#[cfg(feature = "linux-io-uring")]
pub(crate) const URING_RANGE_STAGING_SLOTS: u16 = 16;
#[cfg(feature = "linux-io-uring")]
const _: () = assert!(URING_RANGE_STAGING_SLOTS < NUM_BUFS / 2);

/// How long the io_uring writer waits for its next item while range reads
/// are in flight before it reaps completions and submits the slabs they
/// finished. Bounds how long a filled slab waits for its write when the
/// producers are quiet; one non-blocking reap per expiry.
#[cfg(feature = "linux-io-uring")]
pub(crate) const URING_IDLE_POLL: std::time::Duration = std::time::Duration::from_micros(100);

/// Times an io_uring range read that completed with `EINTR` or `EAGAIN` is
/// resubmitted before the writer reads that range synchronously instead.
#[cfg(feature = "linux-io-uring")]
pub(crate) const URING_RANGE_READ_RESUBMITS: u8 = 4;

/// Retained per-thread scratch is kept at or below 4 MiB per buffer. Blocks
/// built under the default 8000-element cap are normally below this (the
/// frame scratch's header and compression buffers are sized by the block's
/// header and compressed bytes; writer counters show few buffers capped at
/// planet), so the cap only
/// engages on outliers. It is independent of the read side's `DecompressPool`
/// limit, whose buffers also carry inline tables; a larger buffer is dropped
/// once its frame is assembled, then the thread-local scratch is allowed to
/// warm up again. A run whose blocks all exceed it (repack with a raised
/// `--elements-per-blob`) pays a fresh allocation per buffer per block, which
/// is small next to compressing a block of that size. Both write paths keep
/// both buffers across blobs (the pipelined path copies them into one owned
/// frame; the body's few head bytes have a buffer of their own that never
/// approaches the limit), so they retain at most 8 MiB per `FrameScratch`,
/// in addition to the reused compressor state.
///
/// The same limit applies, per buffer, to everything a `BlockBuilder` keeps
/// across blocks (its dense vectors, wire scratch, tag-key scratch, string
/// table, encode buffer, and the reservation it makes after an owned take)
/// and to the scratch vectors a worker keeps beside its builder, so a
/// builder kept by a pool worker for a whole run holds a fixed bound per
/// buffer rather than the largest of every block it met.
///
/// It also bounds an apply-changes worker's base-read buffer, which holds an
/// input frame rather than a built block, so there the limit does not engage
/// only on outliers: under `--locations-on-ways` an ordinary way frame
/// exceeds it (planet LocationsOnWays blob p99 about 5.4 MB), and the buffer
/// is dropped after about every way blob and regrown by the next. Measured at
/// planet against a 16 MiB line that kept every frame, that churn (about
/// 15,000 releases in 51,000 reads) cost no wall time above noise and lowered
/// the run's peak anon by about 100 MB more (`reference/performance/apply-changes.md`,
/// "apply-changes' worker scratch follows the release rule"). That is a
/// measured outcome under glibc, not a property of the rule: freed capacity
/// lowers the peak only as far as the allocator returns or reuses it.
pub(crate) const MAX_RETAINED_SCRATCH_CAPACITY: usize = 4 * 1024 * 1024;

/// The largest read-buffer allocation a holder keeps from one frame to the
/// next (`crate::read::read_buf`): every buffer that holds a compressed blob
/// payload or a whole input frame across blobs, and the aligned scratch of
/// the direct reads beneath them. An allocation grown past it by one frame
/// is freed once that frame is done with, counted in
/// `pipeline_read_buf_releases`.
///
/// It sits at the decode buffers' line, `DECOMPRESS_POOL_MAX_RETAINED_CAPACITY`,
/// as a policy choice, not a size relationship: a read allocation holds the
/// serialized Blob (sometimes the whole frame with its BlobHeader, or an
/// aligned span with its padding), so it can exceed its decoded size and be
/// released where its decode buffer is kept. On planet it never fires
/// (largest data frame 3.7 MB indexed, 9.6 MB under LocationsOnWays). It
/// bounds each kept allocation, not a worker: one holding both a plain buffer
/// and an aligned scratch, or a direct walk's caller buffer beside its
/// reader's scratch, keeps up to this much in each.
///
/// The scratch limit was measured in its place and costs time: on
/// `check --locations` over the LocationsOnWays planet a 4 MiB line freed
/// and regrew a buffer on most way-blob reads (90,972 releases) and ran
/// 214.4 and 222.9 s against 197.4 to 204.2 s, with no lower run peak; this
/// line ran 204.4 s with no release (bygg, `22a5f24a`,
/// `reference/performance/read-pipeline.md`, "Worker read buffers follow a retention
/// limit"). apply-changes keeps the stricter scratch limit on its base-read
/// buffer, measured neutral there (`MAX_RETAINED_SCRATCH_CAPACITY`).
pub(crate) const READ_BUF_MAX_RETAINED_CAPACITY: usize = DECOMPRESS_POOL_MAX_RETAINED_CAPACITY;

// ---------------------------------------------------------------------------
// Apply-changes
// ---------------------------------------------------------------------------

/// Channel capacity for the unified DrainItem stream from scanner +
/// workers: one item per input data blob, plus the scanner's node-boundary
/// control message under `--locations-on-ways`.
///
/// A rewritten blob's item carries every frame its rewrite produced (about
/// 4 MB at planet, more with the creates in its range), so this depth is
/// what bounds the results queued into a drain that is busy writing. While
/// the drain is writer-bound (the node phase at planet) the workers
/// out-produce it in bursts; the channel holds that backlog, and once it is
/// full each worker blocks sending its one finished result, which costs
/// nothing because the writer is the bottleneck. The backlog is about this
/// capacity plus the worker count times a rewrite result; at 256 it reached
/// about 1 GB at planet and stayed as allocator free memory, and 32 holds the
/// channel near 0.15 GB with the same wall time (`reference/performance/apply-changes.md`,
/// "apply-changes' drain channel held the node phase's backlog"). Fixed
/// rather than scaled with the worker count, which already adds one held
/// result per worker.
///
/// Not a ceiling on the run's memory: it does not bound the drain's
/// separate reorder buffer, which absorbs out-of-order arrivals beyond it
/// ([`APPLY_CHANGES_SEQ_WINDOW`] bounds the items in both together, as a
/// count; the node boundary is not a seq), the item the drain is writing,
/// or anything already handed to the writer.
pub(crate) const DRAIN_CHANNEL_CAPACITY: usize = 32;

/// Channel capacity for the scanner→workers candidate dispatch. Workers
/// pull at decompress + parse pace (ms per blob); the producer (scanner)
/// runs at header-walk pace (~µs per blob), so a moderate buffer keeps
/// workers fed during scanner pauses.
pub(crate) const CANDIDATE_CHANNEL_CAPACITY: usize = 64;

/// Apply-changes sequence admission window: the most blob seqs the scanner
/// may have reserved that the drain has not yet processed, wherever they
/// sit (candidate channel, workers, drain channel, reorder map). It bounds
/// how far completed blobs can pile up behind a slow head seq. A count, not
/// bytes: a rewritten blob's output grows with the creates in its range.
///
/// 512 is chosen to sit above what planet runs keep in flight, so that on
/// normal input it does not bind; it exists so a pathological stall cannot
/// grow the map without limit. The measured in-flight high water and the
/// planet A/B are in `reference/performance/apply-changes.md` ("Apply-changes sequence
/// window").
pub(crate) const APPLY_CHANGES_SEQ_WINDOW: usize = 512;

/// Owned-route (`--direct-io`) passthrough frames the drain coalesces into
/// one `write_raw_chunks` call are flushed once they reach this many bytes.
/// Without a cap a long unchanged same-kind run is buffered whole until the
/// next rewrite, gap create or kind change. 32 MiB keeps the batching that
/// makes the coalescer worth having (tens of frames) and bounds what it holds
/// to the cap plus one frame.
pub(crate) const OWNED_PASSTHROUGH_FLUSH_BYTES: usize = 32 << 20;

/// Blocks of one create run the drain encodes and frames in parallel per
/// executor call, before it writes them in order and starts the next batch.
/// A run longer than one block (the OSC's creates past the last base blob
/// of a kind, about 300 node blocks at planet) is encoded on the executor
/// so the drain is not busy for the whole run while the workers keep
/// producing behind it. The batch bounds what one call holds (its frames,
/// and a builder per running task), whatever the run's length; 64 keeps a
/// 32-thread executor busy through a batch. Scheduling only: blocks are
/// cut at the element cap whatever the batch. Tests reach small batches
/// through `write_run`'s parameter and the test-hooks fault plan; the one
/// tier-3 integration test that runs this value sizes its run at 65 full
/// blocks and one element, and a unit test in `stream_output.rs` fails if
/// this value grows past what that run crosses.
pub(crate) const APPLY_CHANGES_CREATE_BATCH_BLOCKS: std::num::NonZeroUsize =
    std::num::NonZeroUsize::MIN.saturating_add(63);

/// Framed bytes an apply-changes rewrite worker holds for one input blob
/// before it stops holding them. A rewritten blob's frames normally travel
/// to the drain in one item; a blob whose frames pass this (every block
/// repeating one large string its elements share, or many large changed
/// values), or one with a block over the PBF blob limit, is written a
/// second time once its item is sent instead, each frame streamed to the
/// drain as it is framed (`apply_changes/overflow.rs`). It is a delivery
/// threshold, never a refusal: it bounds what a worker retains, at this plus
/// the one frame that crosses it. A planet blob's rewrite frames a few MiB,
/// so real data never crosses it; two blob limits' worth.
pub(crate) const APPLY_CHANGES_REWRITE_RETAIN_BYTES: usize = 64 * 1024 * 1024;

/// Frames a streamed apply-changes rewrite may have queued for the drain
/// (`APPLY_CHANGES_REWRITE_RETAIN_BYTES`): the worker blocks past it until
/// the drain, which reads the stream only once the blob is the head of the
/// output, has written one. Each frame is at most a blob limit.
pub(crate) const APPLY_CHANGES_REWRITE_STREAM_FRAMES: usize = 2;

/// Filter bits per OSC node in the `--locations-on-ways` refresh probe
/// (`apply_changes/refresh.rs`), before rounding up to a power of two. The
/// filter is the only state the probe holds beside the sorted diff, and it is
/// consulted for every ref of every searched way, so it trades its size
/// against the exact searches its false positives cost: at 16 bits and four
/// bits per key in one word, about 0.35 % of absent IDs pass (8 MB at a
/// planet daily diff).
pub(crate) const APPLY_CHANGES_REFRESH_FILTER_BITS_PER_KEY: usize = 16;

/// Fixed per-descriptor byte cost added when accounting a drain or scanner
/// item for reorder high-water telemetry (not an admission permit or a memory
/// bound).
pub(crate) const DESCRIPTOR_OVERHEAD: usize = 64;

// ---------------------------------------------------------------------------
// Add-locations-to-ways (altw)
// ---------------------------------------------------------------------------

/// Route to external when the estimated sparse store exceeds this many
/// percent of the page-cache budget. This is a policy threshold selected
/// from the measured store-versus-cache behavior, not a measured optimum;
/// see `reference/performance/add-locations-to-ways.md` for the supporting measurements.
pub(crate) const AUTO_STORE_BUDGET_PCT: u64 = 80;

/// Admit ALTW's all-node store when its raw coordinate pairs fit within
/// this share of the existing page-cache budget. The presence/rank data
/// costs at most another eight bytes per node. Keep both under the auto
/// threshold with room for the directory and per-blob metadata.
pub(crate) const ALTW_EAGER_STORE_BUDGET_PCT: u64 = 35;

/// Cap the all-node lookup directory at 64K entries. Smaller files use
/// roughly one entry per node blob. This keeps the top-level candidate
/// ranges cheap to build and cacheable even for widely spaced IDs.
pub(crate) const ALTW_EAGER_DIRECTORY_BITS: u32 = 16;

/// Anon footprint a sparse run holds outside the mmap store (IdSet, decode
/// buffers, writer queues). Subtracted from available memory before applying
/// [`AUTO_STORE_BUDGET_PCT`], so the budget reflects what the page cache can
/// actually keep resident for the store. See `reference/performance/add-locations-to-ways.md` for
/// measured resource use.
/// Keep this measured allowance fixed: indexed node count estimates the
/// file-backed store, not the referenced-ID span or the decode/queue footprint.
/// Scaling anon headroom from that count would assert an unmeasured relation.
pub(crate) const AUTO_ANON_HEADROOM_BYTES: u64 = 3 << 30;

/// Number of buckets for radix partitioning. 256 = partition by high byte.
pub(crate) const NUM_BUCKETS: usize = 256;

/// Size of the write buffer per ALTW bucket file (256 KB).
///
/// This is an ALTW-specific batching tunable, separate from
/// `crate::write::IO_BUF_BYTES`. Bucket files have many independent buffered
/// writers, so this capacity also determines ALTW's aggregate buffering.
pub(crate) const BUCKET_BUF_SIZE: usize = 256 * 1024;

/// Widest equal-width bucket the packed id-shard record accepts. A
/// bucket-local id must fit in `LOCAL_ID_MASK` (31 bits; the top bit is
/// `CLOSURE_FLAG`), and the last bucket can extend one full width past its
/// nominal end, so a width of 2^30 keeps every local id at or below 2^30
/// with margin to spare. A layout past it runs the wide record instead.
pub(crate) const MAX_BUCKET_WIDTH: u64 = 1 << 30;

/// Stage-1 blob-level count stream: one u64 per way blob plus the total. This
/// sidecar batching capacity is distinct from the PBF writer transfer size in
/// `crate::write::IO_BUF_BYTES`.
pub(crate) const REF_COUNT_SIDECAR_BUF_BYTES: usize = 64 * 1024;

/// Stage-1 per-way stream: each blob's way count and each way's refcount as
/// varints. This sidecar batching capacity is distinct from the PBF writer
/// transfer size in `crate::write::IO_BUF_BYTES`, despite having the same value.
pub(crate) const PER_WAY_REFCOUNT_SIDECAR_BUF_BYTES: usize = 256 * 1024;

/// Initial capacity of stage 1's varint scratch buffer.
pub(crate) const STAGE1_VARINT_BUF_CAPACITY: usize = 1024;

/// Headroom for the descriptors stage 1 opens beyond the shard fleet
/// after the allowance is taken: the input PBF, the sidecars and
/// whatever the reader and writer stages open.
pub(crate) const STAGE1_HEADROOM_FDS: u64 = 64;

/// Stage 2's per-slot-bucket local buffers are flushed when any buffer
/// exceeds this, and at the end of each id bucket. This worker-local batch
/// size controls mutex/write batching; it is separate from the shared file
/// `BufWriter` capacity.
pub(crate) const STAGE2_FLUSH_THRESHOLD: usize = 256 * 1024;

/// Cap on stage 2's worker count (applied on top of the decode-worker
/// sizing).
pub(crate) const ALTW_STAGE2_WORKERS_CAP: usize = 6;

/// Stage 2 coordinate table budget per worker, including any sparse rank
/// keys. A typical planet ID bucket (about 55 million keys) fits as one
/// dense partition. Wider populated ranges are split before decoding.
pub(crate) const ALTW_STAGE2_TABLE_BYTES: usize = 512 * 1024 * 1024;

/// Stage 1's per-bucket buffer capacity and stage 2's maximum request
/// extent read. Drain only between records so packed escapes stay whole.
pub(crate) const ALTW_REQUEST_EXTENT_BYTES: usize = 128 * 1024;

/// Cap on the external join's stage 3 worker count (applied on top of the
/// decode-worker sizing). Backed off from the pre-streaming cap of 6 because
/// stage 3 and stage 4 worker buffers are now both resident at the same time
/// (streaming stage 3 -> 4 landed in `beb7838` + `f93d896` + `eecb46c`). The
/// stage 3 worker pool and its router backing files share this count; the
/// scratch precheck counts one payload file per worker.
pub(crate) const ALTW_STAGE3_WORKERS_CAP: usize = 4;

/// Maximum input scratch per stage 3 scatter worker. The reader carries
/// incomplete records or frames across reads within this buffer.
pub(crate) const ALTW_STAGE3_SLOT_READ_BYTES: usize = 1024 * 1024;

/// Total capacity of stage 3 scatter allocations retained for whole-blob
/// assembly. A bucket that would exceed this budget uses the scratch path.
pub(crate) const ALTW_WHOLE_BLOB_BYTES: usize = 512 * 1024 * 1024;

/// Node IDs per input byte that the plain sparse pass 0 reference set may
/// cover with atomic insertion, from the input's size alone.
/// Each touched chunk costs 4 MiB even if a serial array chunk could hold
/// its members. Eight IDs per byte caps the atomic bitmap at the input's
/// size plus chunk rounding. Uncovered refs go to signed-chunk owners.
pub(crate) const ALTW_PASS0_PREALLOC_IDS_PER_BYTE: u64 = 8;

/// IDs per input byte for each of the two sparse sets with injected prepass.
/// Their atomic bitmaps together can reach 1.5 times the input size plus
/// chunk rounding. At four each, Japan spent about 0.6 s in the serial
/// union. Six covers its claim and added only 25.15 MB across both sets.
/// See the pass 0 reservation measurement in
/// `reference/performance/add-locations-to-ways.md`.
pub(crate) const ALTW_PASS0_PREPASS_IDS_PER_BYTE: u64 = 6;

/// Maximum number of sparse pass 0 spill owners. Smaller hosts use fewer
/// owners. Covered references stay with the classify workers.
pub(crate) const ALTW_PASS0_SPILL_OWNERS: usize = 8;

/// References per handoff batch and batches queued per spill owner. Each
/// producer holds at most one in-progress batch per owner.
pub(crate) const ALTW_PASS0_SPILL_BATCH_REFS: usize = 4096;
pub(crate) const ALTW_PASS0_SPILL_QUEUE_DEPTH: usize = 8;

// ---------------------------------------------------------------------------
// Renumber
// ---------------------------------------------------------------------------

/// Cap on the relation stage's decode-worker count (applied on top of the
/// decode-worker sizing).
pub(crate) const RENUMBER_RELATIONS_WORKERS_CAP: usize = 6;

/// IDs the pass 1 node pre-allocation may cover per input byte, passed to
/// `IdSet::lazy_file_bound` with the file's size: no claimed highest ID
/// sizes it, since pass 1 starts before the walk that would claim one ends.
///
/// Unlike `check`'s `id_alloc_bound` there is no live-OSM floor, because
/// nothing depends on the bound covering every ID: pass 1 hands an ID
/// outside the pre-allocation back as overflow and inserts it after the
/// pass, where `IdSet` memory follows the number of distinct IDs. A small
/// extract carrying real ~1e10 node IDs therefore costs memory in proportion
/// to its nodes, not to its largest ID, and is not refused. The overflow path
/// is serial (~3.7 ns per ID on bygg), and honest files gain nothing from a
/// tight bound: their set ends as the same bitmaps either way. At 8 per
/// byte, denmark (highest node ID about 29 times its size in bytes) sent 37
/// of its 52 M nodes through overflow, 137 ms of a 0.85 s run; at 64 every
/// country-sized extract stays on the parallel path, and only small files
/// with high IDs, whose overflow is small, take it.
pub(crate) const RENUMBER_PREALLOC_IDS_PER_BYTE: u64 = 64;

// ---------------------------------------------------------------------------
// Degrade
// ---------------------------------------------------------------------------

/// How far a `--corrupt-indexdata` index overstates the blob it describes, or
/// understates its count where more would be no index to a reader.
pub(crate) const CORRUPT_INDEXDATA_INFLATION: i64 = 1_000_000;

/// Maximum full blocks per cross-blob unsort encoder group. A group gives
/// the executor a backlog of block-sized tasks while bounding the finished
/// blocks held before the writer drains them.
pub(crate) const DEGRADE_UNSORT_BATCH_BLOCKS: usize = 64;

/// Owned-record byte budget for a cross-blob unsort batch, which can fill
/// before the block-based limit when records or the element cap are large.
/// An oversized tail is encoded on its own because the decoder already
/// owns the whole tail.
pub(crate) const DEGRADE_UNSORT_BATCH_BYTES: usize = 128 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Blob-level merge (sort, cat --dedupe)
// ---------------------------------------------------------------------------

/// Overlap runs admitted ahead of the write loop per sweep worker: run `k`
/// is handed to a worker only while `k < drained + window`, with the window
/// this times the worker count. Two keeps every worker fed while the run at
/// the head drains. With [`OVERLAP_RUN_CHANNEL_DEPTH`] and
/// [`OVERLAP_RUN_CHUNK_BYTES`] it bounds the framed output buffered between
/// the sweeps and the writer at `window x depth` chunks.
pub(crate) const OVERLAP_RUN_WINDOW_PER_WORKER: usize = 2;

/// Chunks one overlap run's sweep may have framed ahead of the write loop
/// before its worker parks. A run of a single giant overlap component (two
/// regional extracts whose ID ranges interleave) therefore streams through
/// the writer instead of being held whole.
pub(crate) const OVERLAP_RUN_CHANNEL_DEPTH: usize = 4;

/// Allocation capacity of framed blobs a sweep packs into one chunk before
/// sending it; a frame larger than this is framed into pieces of at most
/// this size, so no chunk exceeds it. Sized so a typical
/// run (two dense planet blobs merged, about 2 MB compressed) completes in a
/// chunk or two without parking behind the write loop, which is what lets
/// later runs proceed while the head drains; the planet self-merge's
/// `overlap_run_chunks` bears that out (reference/performance/sort.md). The wall
/// effect of other sizes is not measured.
pub(crate) const OVERLAP_RUN_CHUNK_BYTES: usize = 2 << 20;

/// Bytes one overlap sweep's open cursors may be charged for (decoded block
/// payloads, and the view vectors of sorted-views cursors) before it
/// demotes mostly consumed cursors (less than an eighth of their elements
/// left) to owned tails, releasing their blocks. On planet merged with
/// itself the largest run charge, two dense twin blobs, is about a fifth of
/// this (`overlap_run_pinned_high_water_bytes`, reference/performance/sort.md),
/// so ordinary runs never demote; a run with many sparse tails stops
/// pinning whole blocks for a few elements each.
///
/// This value, [`OVERLAP_RUN_CHUNK_BYTES`] and [`OVERLAP_RUN_CHANNEL_DEPTH`]
/// size the resource tests in `crates/lib/tests/merge_pbf.rs`, which cannot read them;
/// a unit test in `blob_merge/sweep.rs` fails when one changes, so changing
/// one means resizing those fixtures.
pub(crate) const SWEEP_PINNED_BYTES: usize = 64 << 20;

/// Heap removals (emitted elements and dropped duplicates alike) an overlap
/// sweep makes between two checks of cancellation and abandonment, beside
/// the check before each blob it reads. Without it a run's final heap drain,
/// or a long stretch of exact duplicates that fills no block, ran unchecked
/// to the end. Two atomic loads per check, so the interval only has to
/// keep a check's cost far below the removals it covers; not measured.
pub(crate) const SWEEP_CHECKPOINT_REMOVALS: usize = 4096;

/// Distinct versions an overlap sweep's same-ID group holds before its
/// dedupe lookup switches from a linear scan of the group to a per-group
/// version index. Ordinary groups (one version, a few copies) never reach
/// it, so they pay no hashing; a group of very many versions (a history
/// object, adversarial input) costs linear time instead of quadratic. Not
/// measured: any value far above ordinary group sizes and far below the
/// sizes where a scan dominates serves.
pub(crate) const SWEEP_GROUP_INDEX_THRESHOLD: usize = 32;

/// Sort spills a large overlap component into indexed runs before merging
/// its key ranges. A million records amortize the spill and the extra pool
/// startup over work that would otherwise occupy one sweep worker.
pub(crate) const SORT_RANGE_MIN_RECORDS: u64 = 1_000_000;

/// Maximum records per parallel sort range when an ID group permits the
/// cut. This gives a worker about 32 full output blocks per task while
/// leaving several tasks available in a component at the spill threshold.
pub(crate) const SORT_RANGE_TARGET_RECORDS: u64 = 256_000;

/// Packed bodies per sort range when an ID group permits the cut. This
/// limits work on ways and relations whose ref or member lists can make a
/// record count alone a poor estimate of encode and compression time.
pub(crate) const SORT_RANGE_TARGET_BYTES: usize = 64 << 20;

/// Cap the optional spill for one cat dedupe component. A two-source
/// Denmark pair with staggered boundaries uses just under 4 GiB.
pub(crate) const DEDUPE_RANGE_MAX_SPILL_BYTES: u64 = 4 << 30;

// ---------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------

/// Work budget for one ordered sequence diff in `diff -v` details (a
/// relation's member list, a way's node refs, or a tag list with a duplicate
/// key). Counts the Myers search's diagonal visits plus snake comparisons;
/// since the traceback keeps one snapshot entry per diagonal visit, it also
/// caps that storage (8 bytes an entry, so 8 MiB at most). Past the budget
/// the detail prints one line naming the replaced old and new ranges instead
/// of an edit script. Per call and independent of shard count, so a run's
/// memory does not grow with it beyond one budget per worker. Release-mode
/// unit timing on bygg, 2026-11-10, 0e42bba3 + diff changes: 30k integer
/// sequences, 11 calls each, disjoint median 1.18 ms / max 2.54 ms;
/// 500 scattered replacements (1000 edits) median 1.43 ms / max 1.46 ms.
/// Keep 1 << 20: near-cap search stays in low milliseconds. This is a work
/// bound, not a latency bound for arbitrary Eq implementations or lengths.
/// The in-process probe that gave those figures is gone; the
/// `diff-verbose-budget` script bench times the same two shapes through
/// `diff -v` (cells in reference/performance/diff.md).
pub(crate) const VERBOSE_SEQUENCE_DIFF_MAX_WORK: usize = 1 << 20;

/// Most detail lines one tag list or ordered sequence prints
/// under a modified element in `diff -v`. A larger script, including a pure
/// bulk insertion or deletion that needs no search at all, prints one
/// summary line naming the replaced old and new ranges instead. This is a
/// readability bound on output, independent of the search budget above
/// (which by itself already stops near 1023 edits): it is what keeps a
/// reversed long way or a rebuilt large relation from printing tens of
/// thousands of lines. Per list, not per element. Unique-key tags use the
/// same cap, counting each removal, addition, value change and order-change
/// line; overflow replaces the entire keyed detail with a count summary.
pub(crate) const VERBOSE_SEQUENCE_DIFF_MAX_EDITS: usize = 1000;

/// Compressed frame bytes (both inputs together) at which the block-pair
/// planner closes a work unit, at the next cut its closure rule allows.
/// Larger units cost memory (a window of them is held); smaller ones cost
/// CPU, since a blob crossing a cut is decoded once by each unit it
/// touches, about one blob per unit. At ~1 MB planet blobs this is a few
/// dozen blobs a unit, so the crossing decode stays a few percent. Measured
/// on planet diff (bygg, 32 workers, reference/performance/diff.md): 16 MiB cost
/// about 4 % wall for about a third less peak memory.
pub(crate) const DIFF_UNIT_TARGET_BYTES: usize = 32 << 20;

/// Claimed elements of single-sided frames (no frame of the other input can
/// share a key with them) past which a unit closes at its next cut, beside
/// the byte target. Every element of such a frame becomes output, so a unit
/// cut by bytes alone there makes tens of MB of text that its channel cannot
/// hold: later units park on a full channel and the head formats the stretch
/// alone. About 2 MB of compact lines, under the text channel's depth of
/// 1 MiB chunks; a target, not a cap, since a frame is never split (planet
/// blobs of ~318k nodes make one-blob units). Only a scheduling input:
/// claims never change the output.
///
/// A text diff that prints common elements (no `-c`) turns every element of
/// every frame into a line, so there every taken frame's elements count,
/// both sides summed. Without that, a diff of two equal files framed
/// differently ran serial on the head unit: denmark against its own
/// `cat --dedupe` output took 8.2 s at `4e0eaa50` on bygg, 0.65 s with every
/// frame counted (reference/performance/diff.md, "Common lines cut by elements").
/// Verbose details on modified elements, and frames on both inputs too
/// large for a cut between them (a one-sided oversized frame is carried and
/// clipped at the other side's cuts), are not bounded by any element count and can still outrun the channel; the text
/// diff absorbs that run-ahead in memory up to
/// [`DIFF_TEXT_OVERFLOW_BYTES`].
pub(crate) const DIFF_UNIT_LONE_ELEMENTS: u64 = 1 << 17;

/// Frame bytes past which a unit that still cannot close is refused as a
/// resource limit. A unit of duplicate-free input closes within the target
/// plus a few maximum-size frames (one crossing each cut per input, one read
/// past the target per input: under 200 MiB at the 32 MiB frame limit), so
/// only many adjacent blobs starting at one ID - a duplicate-ID run no
/// window can split - reach this.
pub(crate) const DIFF_UNIT_CAP_BYTES: usize = 1 << 30;

/// Planned units waiting for a worker, beyond the ones the pool's window
/// already holds: enough that a worker freeing up rarely waits on the
/// planner's reads. Not measured.
pub(crate) const DIFF_UNIT_QUEUE_DEPTH: usize = 4;

/// Units issued beyond one per worker. The pool holds at most `workers +
/// DIFF_UNIT_WINDOW_SLACK` units, which with the queue above bounds the
/// frame memory of a run; a little slack keeps every worker busy while the
/// consumer drains the head. Not measured.
pub(crate) const DIFF_UNIT_WINDOW_SLACK: usize = 2;

/// Read-ahead storage per input of an unindexed diff or derive. Each input
/// has separate credits so a backlog on one side cannot hold up the other's
/// head. A larger single blob can occupy the lane by itself.
pub(crate) const DIFF_STREAM_DECODE_BYTES: u64 = 64 << 20;

/// Bound the shared unindexed decode pool's worker-local inflate and
/// validation scratch even on hosts with many cores. The caller's jobs
/// limit can lower the worker count further.
pub(crate) const DIFF_STREAM_DECODE_WORKERS: usize = 8;

/// Aim for several decoded blocks per range to amortize ordered handoff.
pub(crate) const DIFF_RANGE_TARGET_BYTES: usize = 4 << 20;

/// Hard per-range byte limit, including any output actions held until drain.
/// Charge carried blocks to every range that holds them. An uncuttable range
/// or oversized block resumes on the element stream.
pub(crate) const DIFF_RANGE_CAP_BYTES: usize = 16 << 20;

/// Bound issued key ranges even when the worker budget is large. The
/// planner and the two paired read-ahead lanes have their own limits.
pub(crate) const DIFF_RANGE_WINDOW_BYTES: usize = 512 << 20;

/// Frames issued beyond one per worker by `read::frame_pool` (`check
/// --index`, `cat --reindex`): the walk runs at most `workers +
/// FRAME_POOL_WINDOW_SLACK` raw frames ahead of the in-order fold, which
/// bounds the frames in flight, and a little slack keeps every worker busy
/// while the fold waits on the head. Not measured.
pub(crate) const FRAME_POOL_WINDOW_SLACK: usize = 2;

/// Believed blobs (indexed, under a sorted claim, read from their headers
/// alone) that `sort` / `cat --dedupe` pass 1 carries in one pool task ahead
/// of the next scanned blob. Batching keeps a wholly believed walk from
/// paying one pool round trip per blob; the cap keeps the walk streaming
/// into the fold (each held entry is a header-sized record). Pass 1 issues
/// at most `workers + FRAME_POOL_WINDOW_SLACK` tasks ahead of its fold, as
/// the frame pool does. Not measured.
pub(crate) const PASS1_BELIEVED_BATCH: usize = 4096;

/// Record buffers `digest` keeps for reuse once its ordered consumer has
/// hashed them; beyond it a returned buffer is freed. A buffer is taken by
/// an admitted decode task and returned before that task's permit is
/// released, so with the read pipeline's default window
/// ([`DEFAULT_DECODE_AHEAD`]) no more than that many exist, pooled or in
/// use, and a cap at the window never refuses one. Retention is by
/// capacity, not count: a planet block's full-form records run to tens of
/// megabytes, so at planet this holds a few hundred megabytes for the run.
pub(crate) const DIGEST_RECORD_BUFFERS_KEPT: usize = DEFAULT_DECODE_AHEAD;

/// Formatted output bytes a unit's worker gathers before handing a chunk to
/// the consumer, so a unit with a large output streams it instead of
/// holding it whole. The text diff formats a whole merge action into a
/// worker-local buffer and hands it over in pieces of exactly this size (the
/// rest waits for the next action), so every text chunk it queues holds this
/// many bytes or, at a unit's end, fewer; derive polls single-sided runs
/// element by element, so a derive chunk (one gzip member of a `.osc.gz`)
/// passes it by at most one element. Not measured.
pub(crate) const DIFF_OUTPUT_CHUNK_BYTES: usize = 1 << 20;

/// Read buffer for copying a derive unit's spill file or a deferred
/// fragment range onward; the cancellation token is checked once per
/// buffer. Not measured.
pub(crate) const DIFF_SPILL_COPY_BUFFER: usize = 1 << 20;

/// Unit spill files a deferred derive section (modify, delete) keeps as
/// their own scratch files until assembly copies them into the output.
/// Past it, a further unit spill is appended to the section's fragment as it
/// arrives, which costs that spill one more scratch write and read but keeps
/// the retained file count and the segment list bounded however many units
/// spill. A bound on inodes and metadata, not a measured trade-off.
pub(crate) const DIFF_DEFERRED_SPILL_FILES: usize = 4096;

/// Output chunks one unit may have queued for the consumer before its
/// worker blocks (text) or spills the rest of the unit to scratch (derive).
pub(crate) const DIFF_OUTPUT_CHUNK_DEPTH: usize = 4;

/// Text-diff chunks, in bytes summed over the whole run, that units whose
/// channels are full may hold in memory instead of blocking. A unit the
/// consumer is not reading yet keeps formatting into this shared allowance
/// and blocks only once it is spent, so a burst of output past the channel
/// (verbose details, an oversized frame) does not park every later unit
/// behind the head. A bound on run-ahead, not sustained parallelism: units
/// that each outrun it still wait. The text diff writes no scratch, so
/// memory is the only place this run-ahead can live. Not measured beyond
/// the oversized-frame cell in reference/performance/diff.md.
pub(crate) const DIFF_TEXT_OVERFLOW_BYTES: usize = 256 << 20;

// ---------------------------------------------------------------------------
// Cat
// ---------------------------------------------------------------------------

/// Descriptors a `cat` run asks the host for beyond its baseline input
/// count: one new pin per distinct input path for plain cat (a caller's
/// pin is already open), one pass-2 source per argument for
/// `cat --dedupe`. It covers, at worst, the writer's own open
/// of the output's staging path, the io_uring ring when that backend is
/// chosen, and one input descriptor beside the baseline (a header reader,
/// indexdata probe, body reader or classify walker, a pin's procfs check
/// while pins are taken, or dedupe's newly opened source before the pin it
/// came from is dropped), with slack over their sum; recheck this when an output backend or a cat pool starts holding more.
/// A fixed, conservative allowance rather than per-backend arithmetic,
/// which would be a second copy of the writers' internals.
pub(crate) const CAT_EXTRA_FDS: u64 = 8;

// ---------------------------------------------------------------------------
// Filtering and extract
// ---------------------------------------------------------------------------

/// Descriptors a multi-region `extract` asks the host for beyond its
/// per-region count (one held writer per region on the single-pass route)
/// and its new input pin. It covers, at worst, one region's extract on the
/// sequential route (the writer's own open of the output's staging path, the
/// io_uring ring when that backend is chosen, and the up-to-three input
/// descriptors a strategy holds at once: a header reader, a classify input
/// and a walker), or on the single-pass route the shared input descriptor
/// the classify and write phases pread through, the sortedness probe that
/// closes before the writers open, and the pin's transient procfs check,
/// with slack over each. Every output's staging descriptor is opened when
/// the caller builds the output set, before the call, so it is already
/// counted as open and not asked for. Recheck this when a strategy or
/// output backend starts holding more.
pub(crate) const EXTRACT_MULTI_EXTRA_FDS: u64 = 8;

/// Largest overlap component (blobs whose claimed ID ranges overlap, in a
/// contiguous schedule run) a sorted simple extract's fused kind pass reads
/// as one task, holding every member's decoded block until the component's
/// ID union is known. A kind with a larger component runs classify, then
/// write. History files make components where an ID's versions straddle a
/// blob cut; their length is geometric in the straddle rate, so 8 is rarely
/// reached, and the pool window is divided by the kind's largest component
/// so the blobs admitted at once never exceed the plain window.
///
/// The indexed Denmark history benchmark has two split version pairs each
/// in nodes and ways. Its deliberately chained nine-blob relation component
/// sends the relation kind to two passes in both single and multi extract.
pub(crate) const EXTRACT_FUSED_COMPONENT_MAX: usize = 8;

/// Maximum local region hits in a node blob considered for speculative
/// framing in complete-ways and smart extract, per region in multi-extract.
/// Extra versions
/// of those IDs count toward the same cap when written. At this size the
/// ordinary node builder can hold the selected occurrences in one block.
pub(crate) const EXTRACT_NODE_FRAME_HITS: usize = 1_024;

/// Cumulative speculative work per extract, in units of one selected node
/// or one scan quantum. This caps duplicated work even when most frames
/// fit the byte budget but later need a reread for completion.
pub(crate) const EXTRACT_NODE_FRAME_WORK: usize = 8_000_000;

/// Decompressed input bytes charged as one unit of speculative work, to
/// account for walking the input even when very few nodes will be written.
pub(crate) const EXTRACT_NODE_FRAME_SCAN_QUANTUM: usize = 64 * 1024;

/// Shared budget for retained frames, including reservations on workers
/// and frames in the classify result channel.
pub(crate) const EXTRACT_NODE_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Bytes reserved before starting a speculative node walk. A frame whose
/// compression bound cannot fit falls back to the ordinary write pass.
pub(crate) const EXTRACT_NODE_FRAME_RESERVATION: usize = 256 * 1024;

/// Encoded way output a multi-region extract may keep between classifying the
/// ways and writing them, beside the node frames' budget.
pub(crate) const EXTRACT_WAY_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Region count from which multi-extract builds a `RegionGrid` to prune
/// candidates instead of testing every region linearly.
pub(crate) const GRID_REGION_THRESHOLD: usize = 16;

/// Largest member count a multi-extract membership page (4096 IDs) stores
/// as a sorted offset list instead of a union bitmap. A lookup policy, not
/// the memory crossover (about 264 members): above it a binary search on the
/// hot way-classify path costs more than the bitmap's rank.
pub(crate) const MEMBERSHIP_SPARSE_MEMBERS_MAX: usize = 256;

/// Largest member count of one region's sorted offset list inside a mutable
/// multi-extract membership page, before it becomes a 64-word bitmap.
pub(crate) const MEMBERSHIP_PART_SPARSE_MAX: usize = 32;

/// Whole-page merges a compact multi-extract membership page takes before it
/// converts, one way, to its mutable form. Honest sorted input merges only
/// pages two blobs share; the budget bounds what a page that keeps being
/// revisited (duplicates, false sort claims, tiny blobs) costs to rebuild.
pub(crate) const MEMBERSHIP_MERGE_BUDGET: u8 = 2;

/// Pages a multi-extract membership chunk (2^25 IDs) keeps in a sorted list
/// before it switches to its 8192-slot table, so scattered isolated IDs do not
/// each pay a whole table.
pub(crate) const MEMBERSHIP_SPARSE_TABLE_MAX: usize = 256;

/// Maximum number of extracts a multi-extract config may declare.
pub(crate) const MAX_EXTRACTS: usize = 500;

/// String-table entries per tags-count key counter page. One touched page
/// costs 512 bytes, and nearby keys share a page lookup without sizing the
/// counters to the whole string table.
pub(crate) const TAGS_COUNT_KEY_PAGE_SIDS: usize = 64;

/// Region subdivision: refine at least this many times to expose constant
/// interior and exterior cells, even when a polygon starts with fewer
/// segments than the leaf limit.
pub(crate) const REGION_SUBDIVISION_MIN_DEPTH: usize = 4;
/// Region subdivision: lookup depth limit, even at dense crossings and
/// coincident boundaries.
pub(crate) const REGION_SUBDIVISION_MAX_DEPTH: usize = 28;
/// Region subdivision: bound on the segment walk in a leaf, charging a slot
/// for each bbox check too.
pub(crate) const REGION_SUBDIVISION_LEAF_TESTS: usize = 8;
/// Region subdivision: bound on fixed cell storage.
pub(crate) const REGION_SUBDIVISION_MAX_CELLS: usize = 32_767;
/// Region subdivision: bound on replication of segments and parity events;
/// past it the build falls back to the exact predicate.
pub(crate) const REGION_SUBDIVISION_MAX_WORK: usize = 2_097_152;

// ---------------------------------------------------------------------------
// export
// ---------------------------------------------------------------------------

/// Bytes of GeoJSON a decode worker may format for one block. The read's
/// admission window counts blocks, not bytes, and a block's text is not
/// bounded by its payload: a long string-table value referenced by every
/// element of a block is repeated, escaped, in every feature. A block whose
/// text would pass this cap is handed to the ordered consumer instead, which
/// formats and writes it a batch at a time, so the decode-ahead window holds
/// at most about this much formatted text per block. The run's
/// `export_oversize_blocks` counter says how many blocks took that path.
///
/// The cap is on the text alone. Beside it a worker holds the positions of the
/// longest way so far, those before a way's first one in the box, and the escaped
/// strings of the block. A block goes to the consumer with these strings, and in
/// `locate_and_export_ways` with a location of 8 bytes for each reference of its
/// chosen ways: 256 MiB if a block of the largest size holds nothing but
/// references of one byte. And one feature is always formatted whole, on
/// the consumer without a cap. Its tags can repeat one long value of the string
/// table under many keys.
pub(crate) const EXPORT_WORKER_CHUNK_CAP: usize = 64 << 20;

/// Bytes of complete features the consumer formats before writing them,
/// for a block a worker handed back past [`EXPORT_WORKER_CHUNK_CAP`]. One
/// feature is always formatted whole, as the writer receives it whole.
pub(crate) const EXPORT_CONSUMER_BATCH_BYTES: usize = 1 << 20;

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// Squared segment length below which a segment is treated as degenerate (a
/// single point) by the Douglas-Peucker code. The geocode closest-point
/// search does not use it: it measures to every point of a segment however
/// short, since a query on one is at distance zero.
pub(crate) const DEGENERATE_SEGMENT_EPSILON: f64 = 1e-30;

// ---------------------------------------------------------------------------
// Relation closure (getid --add-referenced, default tags-filter)
// ---------------------------------------------------------------------------

/// Records (16 bytes each) in the relation-closure edge store's first
/// anonymous mapping, 1 MiB. The store doubles from there; a file without
/// relations in relations never maps it at all.
pub(crate) const RELATION_EDGE_STORE_FIRST_RECORDS: usize = 1 << 16;

/// Worklist steps (pops plus edges examined) between cancellation checks
/// in the in-memory walk of a relation closure.
pub(crate) const RELATION_CLOSURE_CHECK_EVERY: u32 = 1 << 14;

/// Encoded way output `getid --add-referenced` may keep between reading the
/// ways for their node references and writing them: enough for every way of
/// Denmark out of planet (reference/performance/getid.md).
pub(crate) const GETID_PREPARED_WAY_BYTES: usize = 384 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Check and inspect
// ---------------------------------------------------------------------------

/// Minimum node ID-space allocation used by check commands.
pub(crate) const NODE_ID_FLOOR: i64 = 14_000_000_000;

/// Minimum way ID-space allocation used by check commands.
pub(crate) const WAY_ID_FLOOR: i64 = 2_000_000_000;

/// Minimum relation ID-space allocation used by check commands.
pub(crate) const RELATION_ID_FLOOR: i64 = 25_000_000;

/// How many violations a check describes unless told otherwise, as the command
/// line's `--max-errors` does: enough to see what is wrong with a file, and a
/// bound on the report of one that is wrong everywhere. Every violation is
/// counted whatever the limit.
pub(crate) const CHECK_MAX_VIOLATIONS: usize = 100;

/// IDs of range per input byte that `id_alloc_bound` reserves above the
/// floor: at one bit per ID, a bitset no larger than the input file.
pub(crate) const CHECK_IDS_PER_BYTE: u64 = 8;

/// `check --locations`: share, in percent, of the host's available memory
/// (measured before the check reads any blob, less
/// `CHECK_LOCATIONS_HEADROOM_BYTES` and an upper bound on the node-ID set and
/// its rank index) that one partition's coordinate store may take. The store is anonymous memory touched at random by every way
/// worker, so it must stay resident; the remainder is left for the page
/// cache the sequential blob reads stream through and for worker buffers.
pub(crate) const CHECK_LOCATIONS_STORE_BUDGET_PCT: u64 = 60;

/// `check --locations`: memory held back from the store budget for the
/// decode workers' blob buffers and the rest of the process.
pub(crate) const CHECK_LOCATIONS_HEADROOM_BYTES: u64 = 2 << 30;

/// `check --locations`: store budget when the host reports no available
/// memory. Planet needs several partitions at this size; a smaller file runs
/// in one.
pub(crate) const CHECK_LOCATIONS_FALLBACK_BUDGET_BYTES: u64 = 4 << 30;

/// `check --locations`: the least store budget a run is given, so a host
/// whose available memory is already spent still makes progress rather than
/// planning one partition per handful of nodes.
pub(crate) const CHECK_LOCATIONS_MIN_BUDGET_BYTES: u64 = 64 << 20;

/// `check --locations`: planned partitions above which the run warns that it
/// will read every way blob that many times (the budget it was given and the
/// reason are in the warning).
pub(crate) const CHECK_LOCATIONS_PARTITION_WARN: usize = 16;

/// `check --locations`: shards of the key-set build. Workers insert IDs
/// straight into the shard owning their `IdSet` chunk, so the build is not
/// serialised on one merge thread and no per-blob ID vector is queued.
pub(crate) const CHECK_LOCATIONS_KEY_SHARDS: usize = 64;

/// `check --locations`: IDs a worker buffers before inserting them into the
/// key-set shards, bounding its buffer at 512 KiB however many IDs a blob
/// holds.
pub(crate) const CHECK_LOCATIONS_KEY_BATCH: usize = 1 << 16;

/// `check --locations`: maximum ranks per compressed chunk. At 32 Ki
/// ranks, word offsets fit in a `u16` and rounding a partition by one
/// chunk costs at most 280 KiB, including the side arrays.
pub(crate) const CHECK_LOCATIONS_CHUNK_SLOTS: usize = 1 << 15;

/// `check --locations`: maximum ranks staged as raw coordinates at once,
/// bounding staging at 512 MiB. Large windows amortize node scan pool
/// startup and rereads of blobs that straddle windows.
pub(crate) const CHECK_LOCATIONS_BUILD_WINDOW_SLOTS: usize = 1 << 26;

/// `check --locations`: share, in percent, of the host's available memory
/// (measured before the check reads any blob, less
/// `CHECK_LOCATIONS_HEADROOM_BYTES`) that node projections and the key set's
/// chunks may take together during the key passes, so the store build joins
/// projected blobs' records without decoding them again. Key chunks are
/// charged first and evict projections when they cross it. Provisional:
/// once the key set and the store budget are known, projections beyond the
/// memory the store, the key set and one build window leave are dropped and
/// their blobs replayed. The store's own share leaves 40 % of that memory.
pub(crate) const CHECK_LOCATIONS_PROJECTION_PCT: u64 = 40;

/// `check --locations`: node records one blob may have and still be
/// projected, bounding each worker's projection scratch at 18 MiB of
/// payload (10-byte ID deltas at worst, 8-byte words), about 24 MiB of
/// retained capacity. A blob with more is replayed from the file. The
/// reindexed planet's node blobs hold more than 128 Ki records, so a
/// smaller bound projects almost none of them.
pub(crate) const CHECK_LOCATIONS_PROJECTION_BLOB_RECORDS: usize = 1 << 20;

/// `inspect --anomalies` flags a block whose element count is below
/// `ANOMALY_SMALL_NUMERATOR / ANOMALY_SMALL_DENOMINATOR` of its type's median.
pub(crate) const ANOMALY_SMALL_NUMERATOR: u64 = 1;
/// Denominator of the small-block anomaly ratio; see `ANOMALY_SMALL_NUMERATOR`.
pub(crate) const ANOMALY_SMALL_DENOMINATOR: u64 = 2;
/// `inspect --anomalies` flags a block whose element count is above
/// `ANOMALY_LARGE_NUMERATOR / ANOMALY_LARGE_DENOMINATOR` of its type's median.
pub(crate) const ANOMALY_LARGE_NUMERATOR: u64 = 3;
/// Denominator of the large-block anomaly ratio; see `ANOMALY_LARGE_NUMERATOR`.
pub(crate) const ANOMALY_LARGE_DENOMINATOR: u64 = 2;

/// `inspect`: ordering segments (runs of same-kind blobs) the report keeps
/// with their block ranges; the rest are only counted, so a file whose kind
/// changes every blob costs no per-blob memory. A standard order has at most
/// three segments, so a head of four or more always holds the segment where
/// a file first leaves standard order (asserted where it is used). 64 leaves
/// room to see the shape of a non-standard file.
pub(crate) const INSPECT_ORDERING_HEAD_SEGMENTS: usize = 64;

/// `inspect tags`: the count table has `1 << TAGS_COUNT_SHARD_BITS` shards,
/// each behind its own mutex. Every decode worker merges its blob's distinct
/// pairs into the shards itself, one shard locked at a time, so the merge is
/// not serialised on one thread (a single consumer merging per-blob maps was
/// the whole wall at planet, workers parked behind it). Each blob takes each
/// shard it touches once, passing over a shard a peer holds and coming back
/// to it last. Workers still meet on shards: warm Germany `*=*` pair counting
/// waited about 3 thread-seconds on shard locks before the pass-over and
/// about 1.4 after (`tags_count_shard_lock_wait_ns`). In one cell of an
/// earlier pass-over variant, 1024 shards cut that wait to about 0.4
/// thread-seconds with no wall gain, and raised the interned key slots
/// across all shards from about 374 k to 675 k
/// (`reference/performance/inspect.md`).
pub(crate) const TAGS_COUNT_SHARD_BITS: u32 = 8;

/// `inspect tags`: bytes per chunk of a count shard's string arena. A shard
/// appends strings to fixed chunks instead of a doubling vector, which at
/// planet reserved about half again what it stored and copied on every
/// growth. A string longer than this gets a chunk of its own. The unfilled
/// rest of each shard's current chunk is the floor of the waste, so the
/// shard count times this stays small beside a planet table.
pub(crate) const TAGS_COUNT_ARENA_CHUNK_BYTES: usize = 256 * 1024;

/// `inspect tags`: how far a worker moves the shard its next blob starts
/// merging at, and the multiple of the worker's seed its first blob starts
/// at, so the workers' walks over the shards start apart rather than all at
/// shard 0. Odd, so a worker's starts cycle through every shard of the
/// power-of-two table.
pub(crate) const TAGS_COUNT_ROTATION_STEP: usize = 97;

// ---------------------------------------------------------------------------
// Debug sidecar
// ---------------------------------------------------------------------------

/// Longest marker line the FIFO emitter will write. POSIX guarantees a write of
/// at most `PIPE_BUF` bytes to a pipe/FIFO is atomic; 512 is the POSIX
/// minimum, Linux is 4096.
pub(crate) const PIPE_BUF: usize = 512;

// ---------------------------------------------------------------------------
// Geocode index: mechanism
// ---------------------------------------------------------------------------

/// How far Pass 2 classification may run ahead of the earliest unmerged blob.
/// Both merges must see blobs in file order (record order, string offsets and
/// the surviving duplicate admin way depend on it), and this bounds the
/// results held for reordering to this many per-blob outputs, each bounded by
/// one input blob's contents. Wide enough that a slow blob at the head rarely
/// parks the workers.
pub(crate) const GEOCODE_MERGE_WINDOW_BLOBS: usize = 256;

/// Write buffer of each index data file the builder streams record by
/// record. The Pass 2 merges are serial and write one small record per
/// address, street or node. With std's 8 KiB default, growing `AddrPoint`
/// from 20 to 24 bytes made the node merge the bottleneck of Pass 2a on
/// Germany (0.95 s to 1.44 s on bygg); a 1 MiB buffer took it back to
/// 0.95 s. See `reference/performance/geocode.md`, build-geocode-index.
pub(crate) const GEOCODE_DATA_FILE_BUFFER_BYTES: usize = 1 << 20;

/// Read size of the builder's background whole-file input hash, which runs
/// on its own sequentially advised description from pass 2 on. One
/// fixed buffer, so its memory does not follow the input; 8 MiB keeps the
/// read count low on a planet-sized input without holding a large
/// allocation.
pub(crate) const GEOCODE_INPUT_HASH_CHUNK_BYTES: usize = 8 << 20;

/// IDs the dense node-ID bitmap may cover per input byte, passed to
/// `IdSet::file_bounded_max_id` because `max_node_id` can come from
/// unverified indexdata. References above the resulting bound are collected
/// as plain per-worker ID lists and inserted with `IdSet::insert` after the
/// parallel scan, as in external renumber, so an honest high-ID extract is
/// not rejected or silently dropped. Same factor as renumber's, for the same
/// reason: country-sized extracts stay on the parallel path.
///
/// The lists are deliberately not per-worker `IdSet`s: every worker that
/// sees more IDs in a 2^25-ID chunk than an array chunk holds would promote
/// its own 4 MiB copy of that chunk, multiplying the overflow range's bitmap by the
/// worker count - the per-worker accumulation shape this pass was moved off.
pub(crate) const NODE_PREALLOC_IDS_PER_BYTE: u64 = 64;

/// Number of spilled refs a geocode worker sorts before publishing a batch.
/// A small batch bounds duplicate storage while amortizing the shared lock.
pub(crate) const OVERFLOW_COMPACT_MIN: usize = 4096;

/// Maximum number of distinct sample IDs kept for a build diagnostic.
pub(crate) const DIAGNOSTIC_ID_SAMPLE_LIMIT: usize = 16;

/// Per-segment cell budget for the street and interpolation cover: 2^24 raw
/// cell entries, before deduplication. In the pathological case (a pole to
/// pole segment half the globe wide) that is a 134 MB `Vec<u64>` on one rayon
/// worker, twice that while it grows; every real OSM segment is a small
/// fraction of a degree and covers a handful of cells.
pub(crate) const MAX_SEGMENT_CELLS: f64 = 16_777_216.0;

/// Highest S2 level accepted for the street and coarse cells.
///
/// Pinned to `MAX_SEGMENT_CELLS` by `level_exceeds_segment_cell_budget` and by
/// the unit test in the path cover, which walks every level and asserts this
/// is exactly the boundary - raising the constant without raising the budget
/// fails the test rather than reintroducing unbounded work.
pub(crate) const MAX_BUILD_S2_LEVEL: u8 = 19;
const _: () = assert!(MAX_BUILD_S2_LEVEL <= crate::geocode_index::format::S2_MAX_LEVEL);

/// Maximum number of S2 cells the admin flood fill may visit for one polygon.
/// This is the full sphere's cell count at level 10: six faces times 4^10.
pub(crate) const ADMIN_CELL_COUNT_BUDGET: u64 = 6_291_456;
const _: () = assert!(
    ADMIN_CELL_COUNT_BUDGET == 6 * (1 << 20),
    "the admin cell budget is documented as six faces times 4^10"
);

/// Largest distance, as a fraction of the globally smallest S2 cell width at
/// the level, between a covered lat/lon path and the great-circle chords the
/// path cover replaces it with. The cover dilates each chord by the distance
/// it actually proves, so this only decides how finely a long or strongly
/// curved path is cut: smaller means more chords, larger means more cells
/// that lie near the path without touching it. At 1/1024 an ordinary street
/// segment (a few hundred metres at most) is one chord at the default street
/// level.
pub(crate) const PATH_COVER_TOLERANCE_WIDTH_FRACTION: f64 = 1.0 / 1024.0;

/// Absolute slack, in S2 face (u, v) units, added to every comparison of the
/// path cover against the cell grid. It absorbs the f64 rounding of the
/// projection, the clip and the index conversions (each of order 1e-15), so a
/// path running on a cell boundary emits the cells on both sides. 1e-9 is
/// about 6 mm on the ground.
pub(crate) const PATH_COVER_UV_SLACK: f64 = 1e-9;

/// Largest absolute longitude, in degrees, an admin ring may reach in its
/// point-in-polygon frame (`geo::pip_ring_frame`, which unwraps a ring
/// across the antimeridian and so can leave [-180, 180]) for the builder to
/// cover it. The reader trusts the admin cover (format `AdminEntry`), and
/// the cover's rounding grows with the frame's longitudes: interpolating and
/// projecting a chord from endpoints of magnitude M errs by about
/// 12 * 2^-53 * M degrees, which at 1e5 is some 5e-11 in face units against
/// `PATH_COVER_UV_SLACK`'s 1e-9. Ring assembly withholds every ring whose
/// lift winds round a pole or spans a full turn, so no published frame comes
/// near it; the builder refuses one past it as a broken invariant.
pub(crate) const ADMIN_FRAME_MAX_ABS_LONGITUDE_DEG: f64 = 1e5;

/// Edge midpoints of one ring lying on the boundary of another that ring
/// assembly (`geo::assemble_rings`) will pass over before taking two rings
/// of one connected graph as not provably disjoint, and refusing them. Each
/// such midpoint costs an exact scan of the other ring, so without a cap a
/// ring touching another at every one of its edge midpoints costs time
/// quadratic in the rings' length. Rings that touch at shared nodes never
/// reach it (edges at a shared node are not witnesses); only rings that
/// touch, through distinct nodes, at more midpoints than this are refused.
pub(crate) const RING_DISJOINTNESS_MAX_BOUNDARY_WITNESSES: usize = 64;

/// Longest piece, in radians of the path's own (lat, lon) parameter
/// (`sqrt(dlat^2 + dlon^2)`), the path cover turns into one chord. It keeps
/// every chord far from antipodal and short enough that the cube faces it can
/// reach are found by a fixed dot-product test.
pub(crate) const PATH_COVER_MAX_PIECE_RAD: f64 = 0.1;

/// Number of pass 3 buckets for bucketed cell assignment. Pass 3 buckets a
/// cell by its top byte (`cell_id >> 56`), so this must stay 256.
pub(crate) const GEOCODE_NUM_BUCKETS: usize = 256;
const _: () = assert!(
    GEOCODE_NUM_BUCKETS == 1 << 8,
    "pass 3 buckets by the top byte of the cell id (bucket_for_cell)"
);

/// Pass 3 stage A chunk size, in street ways.
pub(crate) const GEOCODE_STREET_CHUNK: u32 = 100_000;

/// Street ways per parallel cover and bucket-partition job. Each job keeps
/// its variable-length cover local and pays for one pair of bucket histograms.
pub(crate) const GEOCODE_STREET_RUN_WAYS: u32 = 4_096;

/// Pass 3 stage A chunk size, in address points.
pub(crate) const GEOCODE_ADDR_CHUNK: usize = 500_000;

/// Pass 3 stage A chunk size, in interpolation ways.
pub(crate) const GEOCODE_INTERP_CHUNK: usize = 100_000;

/// Estimated live Stage B buffer bytes admitted in one batch. Leave room
/// under the former eight-bucket window's planet anonymous-memory peak
/// for the rest of the builder and allocator retention. A bucket whose
/// working set exceeds this allowance runs by itself.
pub(crate) const GEOCODE_STAGE_B_BATCH_BYTES: u64 = 4 << 30;

/// Positional read and decode grain for large Stage B buckets. This is just
/// under 1 MiB of packed records per read and 1 MiB of decoded output.
pub(crate) const GEOCODE_STAGE_B_READ_CHUNK_RECORDS: usize = 64 * 1024;

/// Grain for the histogram and output passes of a large bucket's first
/// partition. Keep about 1 MiB of decoded records per job to amortize the
/// prefix and gather work. Smaller buckets partition in place.
pub(crate) const GEOCODE_STAGE_B_PARTITION_CHUNK_RECORDS: usize = 64 * 1024;

/// Minimum records on both sides of a Stage B partition before offering a
/// parallel sort job. Each side then has at least 256 KiB of decoded data.
pub(crate) const GEOCODE_STAGE_B_SORT_PAR_MIN_RECORDS: usize = 16 * 1024;

/// Target records per parallel encode and write in geocode pass 3 stage B.
/// About 1 MiB of decoded records per range keeps writes large and lets a
/// single heavy bucket use multiple workers. Move boundaries to whole cells.
pub(crate) const GEOCODE_STAGE_B_CHUNK_RECORDS: usize = 64 * 1024;

/// Total length (radians) under which an interpolation way is unusable to the
/// reader.
pub(crate) const INTERP_MIN_TOTAL_LEN: f64 = 1e-15;

// ---------------------------------------------------------------------------
// Geocode index: policy (what counts as a street, an admin boundary, ...)
// ---------------------------------------------------------------------------

/// Highway classes excluded from the street set. Shared vocabulary for the
/// wire scanner and decoded-way classifier.
pub(crate) const GEOCODE_EXCLUDED_HIGHWAYS: [&[u8]; 9] = [
    b"footway",
    b"path",
    b"track",
    b"steps",
    b"cycleway",
    b"service",
    b"pedestrian",
    b"bridleway",
    b"construction",
];

/// The `admin_level` whose boundaries carry the country code.
pub(crate) const GEOCODE_COUNTRY_ADMIN_LEVEL: u8 = 2;

/// Longest longitude extent, in degrees of the ring's point-in-polygon frame,
/// that one simplified admin edge may span. `geo::simplify_ring` splits any
/// longer chord even when every vertex under it lies on it, so no stored edge
/// can reach the 180 degrees at which the reader's antimeridian frame would
/// read it the other way round the globe. Any value below 180 is sound; this
/// one leaves a wide margin and only binds on long straight parallels (a ring
/// running round a pole).
pub(crate) const ADMIN_SIMPLIFY_MAX_CHORD_LON_DEG: f64 = 90.0;

/// Default street-cell S2 level of `BuildConfig`.
pub(crate) const GEOCODE_DEFAULT_STREET_LEVEL: u8 = 17;

/// Default coarse-cell S2 level of `BuildConfig`.
pub(crate) const GEOCODE_DEFAULT_COARSE_LEVEL: u8 = 14;

/// Default admin-cell S2 level of `BuildConfig`.
pub(crate) const GEOCODE_DEFAULT_ADMIN_LEVEL: u8 = 10;

/// Default `admin_tolerance_m` of `BuildConfig`: the most, in metres, that a
/// simplified admin boundary may move. A point farther than this from every
/// original ring of a polygon gets the same containment answer as against the
/// unsimplified rings. Smaller keeps more vertices, so a larger index and more
/// point-in-polygon work per admin candidate.
pub(crate) const GEOCODE_DEFAULT_ADMIN_TOLERANCE_M: f32 = 20.0;

/// Default fine search radius of `BuildConfig`, in metres.
pub(crate) const GEOCODE_DEFAULT_FINE_SEARCH_RADIUS_M: f32 = 75.0;

/// Default coarse search radius of `BuildConfig`, in metres.
pub(crate) const GEOCODE_DEFAULT_COARSE_SEARCH_RADIUS_M: f32 = 1000.0;

/// Widest search radius, in smallest S2 cell widths at the radius's level,
/// that a build accepts and a reader opens. A query reads every cell that
/// can hold a point within the radius, roughly `(2 * ratio + 1)^2` cells per
/// level searched, so this bounds the per-query work a header can ask for.
/// The default radii are a few widths at their default levels; this leaves
/// room for deliberately wide searches while refusing a radius that would
/// make each query walk thousands of cells.
pub(crate) const GEOCODE_MAX_RADIUS_CELL_WIDTHS: f64 = 32.0;

/// Smallest width, in coarse search radii, of the cells the geocode reader
/// proves a region empty with before a coarse search. The 3x3 block of such
/// cells around a query reaches at least about one width, so at two radii it
/// covers the coarse radius for nearly every query; a finer level would test
/// emptiness more sharply but cover the radius less often.
pub(crate) const GEOCODE_PRESENCE_CELL_RADII: f64 = 2.0;

/// Maximum high bits of a cell ID used to narrow the reader's binary search.
/// Nineteen bits cover the face and eight S2 levels. Small tables use fewer
/// bits so the number of prefix slots stays proportional to the record count.
pub(crate) const GEOCODE_CELL_PREFIX_BITS: u32 = 19;

/// Cells a geocode query's search of one level keeps inline before its walk
/// spills to the heap. A default radius reaches a few dozen cells at most,
/// rejected border cells included, so the ordinary query allocates nothing.
pub(crate) const GEOCODE_WALK_INLINE_CELLS: usize = 128;

/// Slack, in radians, taken off each axis gap of the geocode reader's cell
/// lower bound (about 6 micrometres on the ground), so float rounding in the
/// gap and in the distance it is compared with can never lift the bound
/// above a real distance.
pub(crate) const GEOCODE_CELL_BOUND_SLACK_RAD: f64 = 1e-12;

// --- Test time bounds ---
//
// Every bound below is a failure bound: a correct run never reaches it, and a
// broken one fails at it with a named message. Each must therefore expire
// before the test runner's own per-test watchdog kills the test unnamed, so
// they are asserted below a mirror of that watchdog. The mirror is a copy:
// brokkr does not expose its watchdog to the test process, so a change there
// is not seen here. Being below the watchdog individually does not make a
// test that waits on several of them in sequence, or starts one late, finish
// before it; such a test carries one deadline through its waits (the
// children of one test share TEST_CHILD_BUDGET).

/// brokkr's fixed per-test watchdog (`brokkr man test`), mirrored.
pub const TEST_RUNNER_WATCHDOG: std::time::Duration = std::time::Duration::from_secs(20);
/// A test's wait for a transition a correct implementation makes at once (a
/// thread reaching a wait it was set up to reach, a child ending at once
/// after a signal it was sent).
pub const TEST_OBSERVE_BOUND: std::time::Duration = std::time::Duration::from_secs(5);
/// A test's bound on a whole operation whose defect would be a hang. On
/// expiry the test binary ends (`pbfhogg_test_scratch::HangBound`): a hung
/// thread cannot be joined, and one left running would outlive its test.
pub const TEST_HANG_BOUND: std::time::Duration = std::time::Duration::from_secs(10);
/// How long an expired [`TEST_HANG_BOUND`] waits for its one-line report to
/// reach stderr before ending the binary anyway: a blocked stderr must not
/// keep a hung binary alive.
pub const TEST_HANG_REPORT_GRACE: std::time::Duration = std::time::Duration::from_secs(1);
/// Every bounded fault-hook wait (`test_hooks`): longer than any legitimate
/// park in a fault test.
pub(crate) const TEST_HOOK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// Two parties of a harness scenario meeting each other. It runs inside a
/// child the harness tests bound by [`TEST_CHILD_TIMEOUT`], so it must expire
/// first for the scenario to report the broken rendezvous itself.
pub const TEST_RENDEZVOUS_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

const _: () = {
    let watchdog = TEST_RUNNER_WATCHDOG.as_millis();
    assert!(TEST_OBSERVE_BOUND.as_millis() < watchdog);
    assert!(TEST_HANG_BOUND.as_millis() + TEST_HANG_REPORT_GRACE.as_millis() < watchdog);
    assert!(TEST_HOOK_WAIT.as_millis() < watchdog);
    assert!(TEST_CHILD_TIMEOUT.as_millis() < watchdog);
    assert!(TEST_RENDEZVOUS_BOUND.as_millis() < TEST_CHILD_TIMEOUT.as_millis());
    assert!(TEST_CHILD_CLEANUP.as_millis() < TEST_CHILD_TIMEOUT.as_millis());
    assert!(TEST_CHILD_TIMEOUT.as_millis() <= TEST_CHILD_BUDGET.as_millis());
    // One owner's cleanup after an expiry: the reap, then each pipe's EOF.
    assert!(TEST_CHILD_BUDGET.as_millis() + 3 * TEST_CHILD_CLEANUP.as_millis() < watchdog);
};

/// How long a descriptor-heavy integration test waits to be admitted by its
/// binary's descriptor gate (`crates/lib/tests/common/fd_gate.rs`) before
/// skipping as environmental. Not a failure bound: on an ordinary host the
/// gate never waits, and on one whose limit admits few heavy scenarios at a
/// time, a test that would otherwise run past the watchdog behind its
/// siblings skips instead. A same-thread nested ticket fails without
/// waiting and a ticket outliving its scenario fails that scenario's test,
/// so an expiry is never the only report of either. Admission plus the scenario itself must still
/// finish before the watchdog; heavy scenarios are small fixtures.
pub const TEST_FD_ADMISSION_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

const _: () = assert!(TEST_FD_ADMISSION_BOUND.as_millis() < TEST_RUNNER_WATCHDOG.as_millis());

// --- Test descriptor admission ---
//
// Every in-process test shares its binary's one RLIMIT_NOFILE. The tests'
// hosts split into light ones, whose provider grants little enough that no
// descriptor-heavy command (external add-locations-to-ways stage 1 needs at
// least 256 + 64) is admitted on them, and heavy ones, each built from a
// ticket of whole-run units that the binary's gate admits against the soft
// limit less a reserve for every light test's unrequested descriptors.

/// What a light test host grants per request: room for small `cat` and
/// multi-region `extract` admissions, below any external join's minimum.
pub const TEST_LIGHT_FD_GRANT: u64 = 128;
/// One heavy run's whole-lifetime descriptor bound as the gate charges it:
/// its stage-1 grant (at most 1024 on a test host), later stages' slot
/// buckets and router files, the input pin, outputs and scratch. Witnessed
/// in `crates/lib/tests/process_nofile.rs` for the largest external join the
/// heavy grant admits (three stage-1 fleets and the relation scan's input
/// open at once, then four stage 3 bucket files with stage 4's input and
/// output open at once, 256 slot buckets), reached as External and as Auto,
/// with buffered, O_DIRECT and io_uring output where the host accepts them,
/// each completing under a kernel limit leaving exactly this many
/// descriptors free. Fault paths are bounded from the code (no fault hook
/// opens a descriptor).
pub const TEST_HEAVY_RUN_FDS: u64 = 1024;
/// The part of the soft limit the gate never hands to heavy tickets: the
/// process's baseline and every concurrently running light test's
/// descriptors, which nothing requests or counts. Asserted, not measured.
pub const TEST_LIGHT_FD_RESERVE: u64 = 1024;

const _: () = assert!(TEST_LIGHT_FD_GRANT < NUM_BUCKETS as u64 + STAGE1_HEADROOM_FDS);

/// Test children leave time for cleanup before the runner's watchdog.
pub const TEST_CHILD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// What all the children one test thread spawns share, from its first child
/// (`crates/lib/tests/common/process.rs`): a test running children in
/// sequence fails naming this instead of reaching the watchdog unnamed. Once
/// spent, the next spawn is refused and a wait that has not yet seen its
/// child exit kills it.
pub const TEST_CHILD_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);
/// Bounded cleanup and pipe completion, including a descendant holding a pipe open.
pub const TEST_CHILD_CLEANUP: std::time::Duration = std::time::Duration::from_secs(1);
/// How often a test child's exit is re-checked on a kernel without
/// `pidfd_open` (before Linux 5.3), the one case where nothing notifies a
/// non-reaping waiter of the exit; with a pidfd every child wait ends on the
/// exit itself. Not a failure bound.
pub const TEST_CHILD_POLL: std::time::Duration = std::time::Duration::from_millis(5);
/// Keep the first and last MiB of child output, draining everything else.
pub const TEST_CHILD_CAPTURE_EDGE: usize = 1024 * 1024;
/// Bounded stack buffer for test child pipe reads.
pub const TEST_CHILD_CAPTURE_CHUNK: usize = 8192;

// --- Vectored output groups ---

/// Amortize writer pipeline handoffs while bounding pending rewritten bytes
/// in the drain. An oversized frame is submitted alone.
pub(crate) const APPLY_CHANGES_REWRITE_GROUP_BYTES: usize = 2 * 1024 * 1024;

/// Bound iovec setup and stay within the POSIX minimum IOV_MAX.
pub(crate) const WRITE_GROUP_MAX_CHUNKS: usize = 16;

// --- CLI reverse geocoding ---

/// Keep enough independent queries to distribute across the executor while
/// bounding the number of rows serialized independently per batch.
pub const GEOCODE_QUERY_BATCH_SIZE: usize = 256;

// --- Renumber atomic ID collection ---

/// Limit the cost of an isolated ID while keeping one page lookup useful
/// across many consecutive word runs in the renumber decoder.
pub(crate) const RENUMBER_ATOMIC_ID_PAGE_BYTES: usize = 64 * 1024;

// --- Tags-filter way dependencies ---

/// Cap the claim-sized atomic node bitmap at one bit per ID and roughly
/// one byte per input byte. Refs beyond the cap use the signed spill set.
pub(crate) const TAGS_FILTER_PREALLOC_IDS_PER_BYTE: u64 = 8;
