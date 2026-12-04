# Pipelined reader paths

Reference for every current caller of the ordered pipelined reader
surfaces on `ElementReader`: the plain
`into_blocks_pipelined` / `for_each_block_pipelined` / `for_each_pipelined`
and the fused `for_each_fused_block` / `for_each_fused_blob`. Both are
one engine, `run_pipeline` in `crates/lib/src/read/pipeline.rs`, generic over the
`DecodeTransform` that runs on the decode worker: the plain surfaces
pass the identity transform `Blocks`, the fused ones a command's
transform. Workload profile, decode shape, and the rule for adding or
converting callers.

## Background

Both surfaces spawn a private rayon decode pool, sized by
`host::sized_workers` from the `DECODE_WORKERS_*` tunables in
`crates/lib/src/tunables.rs` (host parallelism minus a reserve, with a floor and a
fallback), unless the caller sets a thread count. It decompresses and
parses blobs into `PrimitiveBlock`s and delivers them in file order to a
consumer serialized on the calling thread.

**Plain** (`into_blocks_pipelined` and friends): the decode pool
produces `PrimitiveBlock`s and the consumer processes them directly.
The `time-filter` history path is not one (it reads through
`for_each_fused_blob`, below), nor is `build-geocode-index`, whose passes
pread schedules cut from one header walk.

**Fused** (`for_each_fused_block`, landed 2026-07-12, ADR-0009 in
`decisions/0009-fused-command-transforms.md`): the per-block command
transform runs INSIDE the decode worker - decode and transform on the
same thread - and only the compact `(Vec<OwnedBlock>, stats)` result
crosses to the ordered consumer (getid's single-pass scan and getparents'
full scan also compress and frame it there). There is no second rayon dispatch and
no 64-block materialization. The earlier shape that batch-dispatched
decoded blocks to the **global** rayon pool via `par_iter` (~14 threads
on an 8-core host) is gone; the fused callers below carry
their transform on the decode workers instead. Measured wins at high
blob count: getid `--add-referenced` -7.7 % (it has since left this path,
see below), getparents FullScan -6.5 %, tags-filter `-R` -7.0 %
(planet-8k, 2026-07-12).

Alternative primitives used elsewhere in the codebase:

- `parallel_classify_phase` / `parallel_classify_accumulate`
  (`crates/lib/src/scan/classify.rs`) - pread workers, no separate decode pool,
  no cross-thread-free churn, no oversubscription. Lower memory
  ceiling and lower thread count than pipelined decode.
- `parallel_classify_phase_ordered` and the ordered pool beneath it
  (`crates/lib/src/ordered_pool.rs`) - the same pread workers, results delivered
  in schedule order and bounded by an admission window (see
  [pipeline.md](pipeline.md) "Ordered pread pool").
- Raw `Frames::next_raw` / `HeaderWalker` (`crates/lib/src/read/frame.rs`,
  `crates/lib/src/read/header_walker.rs`) - sequential or pread-based,
  bypass the decode pool entirely. `Frames::next_leased` over
  `read::direct_extents::DirectExtents` is the sequential walk whose
  payloads are leases over aligned direct-read extents (its callers are
  the ones naming `next_leased`; direct `check --index` and plain `cat`
  passthrough among them).

## Invariants

**Retention is solved.** `DecompressPool` in `crates/lib/src/read/decompress.rs`
recycles decompression buffers via
`PooledBuffer::drop` instead of cross-thread freeing. The pool caps
each retained buffer's capacity, the sum of its idle capacities and its
buffer count (`DECOMPRESS_POOL_*` in `crates/lib/src/tunables.rs`). Reuse depends on
sizing: the decode helpers size a buffer from the blob's declared
`raw_size` with exact growth, so a caller fetches storage with
`pool_get(pool, 0)` and adds no capacity guess of its own; a guess past
the per-buffer cap makes every buffer a drop (what happened at planet
before the decode buffers were right-sized). The cap bounds idle
storage per pool, not checked-out buffers or process RSS. A worker that
keeps a plain decode buffer outside a pool (the raw scan, the pread
stages) applies the same per-buffer cap once per task through
`release_decode_outlier`, counted with the pool's own oversize drops; a
sequential loop that moves its buffer into each block keeps none and is
not pooled (the "Take loops" note in `crates/lib/src/read/decompress.rs`). The
compressed-frame read buffers beside them (every pread worker, the
header-walk consumers, the overlap sweeps, the direct reads' aligned
scratch) are `ReadBuf` (`crates/lib/src/read/read_buf.rs`): exact growth, and a
release past `READ_BUF_MAX_RETAINED_CAPACITY` once per blob, counted in
`pipeline_read_buf_releases`; apply-changes holds its base-read buffer to
the stricter scratch limit.

**Thread oversubscription is a known architectural concern** but
sequential conversion is *not* the answer. Measured evidence: a
sequential conversion of `getparents` (commit `c912e4d`, reverted)
regressed 4.7× on Denmark (1400 ms vs 300 ms baseline) because
decompression is the dominant cost, not the per-block processing the
sequential path would have left unchanged.

**Rule: do not convert any pipelined path to sequential decode.**
If the 4.7× regression didn't flip for the lightest workload
(getparents - mostly `IdSet::get`), it won't flip for anything
heavier. Adding to the list of pipelined callers is fine; removing
from it is not.

**The decode pool is joined.** It is a `joined_pool::JoinedPool`
(`crates/lib/src/joined_pool.rs`), built per read on the calling thread before
any stage starts; every worker has exited, thread-local destructors included, before the read
returns (for `into_blocks_pipelined`, before `PipelinedBlocks`' drop
returns), on success, error and unwind. A new pipelined caller inherits
this; rayon's own pool constructors are disallowed in `clippy.toml` for
the shipped library.

**Admission is bounded.** The decode stage gates spawning decode
tasks (inside a rayon scope on the private decode pool) behind
`decode_ahead` admission permits. A permit is released only after the
decoded item is delivered from the reorder buffer, so queued,
decoding, blocked-on-send, channel-held, and reorder-held items are
capped together. `pipeline_reorder_high_water` records filled slots
and `pipeline_reorder_window_high_water` records the old gap-inclusive
window diagnostic. Those and the other `pipeline_*` counters are
invocation totals, never reset: every pipelined read of one invocation
(the `Invocation` its reader was opened under) adds into that
invocation's set and emits the whole set after its stages have joined.
Every counter only grows, so the maximum emitted value of each name is
the invocation's total (for sequential reads, simply the last emission;
concurrent reads can emit out of order), which is how `brokkr sidecar
--stalls` reads `*_wait_ns`. They are not per-read numbers by design;
`crates/lib/src/read/pipeline_metrics.rs` says why.
Dropping `PipelinedBlocks` or returning an error
from a block closure closes the decoded receiver before the scoped
threads join, and shutdown propagates through channel disconnection:
stage 1 stops when a send observes its receiver has closed, normally
instead of reading the rest of the file. Cleanup joins the pipeline and
so waits for reads of the caller-supplied `Read` to complete; it cannot
interrupt them, and the drop does not cancel the invocation (invocation
cancellation is checked before each frame, not during its reads).
`PipelinedBlocks::next` checks the token itself before it waits and again
after a block arrives, so a cancel is reported at the caller's position:
blocks or a failure the pipeline queued ahead are given up, and the
dropped queue releases a pipeline parked in its send.

## Callers

### `getparents` FullScan arm

- **Surface:** fused (`for_each_fused_blob`: a blob the command's
  indexdata selection refuses is skipped before decompression, then a
  projection on the block validator, the block built only for a blob
  holding a match)
- **Path:** `crates/lib/src/commands/getparents/mod.rs`, FullScan arm
- **Scale:** high-blob-count encodings only. ADR-0006 dispatches
  low-blob-count planet (~50 k blobs) to the `HeaderWalker` arm; the
  FullScan arm runs at ~150 k+ estimated OSMData blobs (Geofabrik-style
  8k encodings).
- **Per-block work:** light - membership check per element, matched
  parents re-encoded through `BlockBuilder`

### `tags-filter -R <expr>` single-pass

- **Surface:** fused (`for_each_fused_block`)
- **Path:** `crates/lib/src/commands/tags_filter/mod.rs` single-pass branch
- **Scale:** every element touched
- **Per-block work:** heavy - tag iteration, expression match
  against N expressions via `element_matches`, matching elements
  re-encoded through `BlockBuilder`
- **Related:** the default path (without `-R`, following references)
  is separate and uses pread workers via `parallel_classify_phase`;
  it doesn't go through this code.

### `add-locations-to-ways` decode-all fallback

- **Surface:** fused (`for_each_fused_block`)
- **Path:** `crates/lib/src/commands/altw/mod.rs`, `write_output_decode_all`
- **Scale:** triggered only by `--force` on non-indexed PBFs.
  Production `--index-type external` uses pread workers.
- **Per-block work:** heaviest of any pipelined caller. Every
  element processed:
  - Nodes: tag check + conditional `BlockBuilder` write
  - Ways: collect refs, look up every node location from the
    index or pre-resolved map, `add_way_with_locations`
  - Relations: full member collection + `BlockBuilder` write

### `digest`

- **Surface:** fused (`for_each_fused_blob`, with `DigestTransform`)
- **Path:** `crates/lib/src/commands/digest.rs`
- **Scale:** every blob; the transform sees every blob, not only
  element blocks, and returns a per-blob summary
- **Per-block work:** the summary is computed on the decode worker;
  only the summary crosses to the ordered consumer, which absorbs it

### `time-filter` history path

- **Surface:** fused (`for_each_fused_blob`, with `HistoryBlobs`)
- **Path:** `crates/lib/src/commands/time_filter/mod.rs`, history mode
- **Scale:** history PBF scan; every element touched
- **Per-block work:** on the decode worker: version selection, encoding of
  the objects the blob closes, two endings for the object it leaves open;
  the ordered consumer only joins objects across blob seams and writes

### `read` bench, pipelined mode

- **Surface:** plain (`for_each_pipelined`)
- **Path:** `crates/cli/src/lib.rs`, `BenchReadMode::Pipelined`
- **Scale:** whole file; counts elements by kind
- **Per-block work:** trivial

### `build-geocode-index` pass 1

- **Surface:** plain (`for_each_block_pipelined`)
- **Path:** `crates/lib/src/geocode_index/builder/pass1.rs`, `only_relations()`
- **Scale:** filtered relation scan
- **Per-block work:** bounded relation metadata extraction

## Callers that use something else (deliberately not pipelined)

These paths were evaluated and chose non-pipelined primitives, and
should stay that way:

- `inspect --nodes` and `inspect --tags` - `stream_project_accumulate`
  (streamed schedule, pread workers and a projection on the block
  validator). For tags, each worker merges its blobs into a sharded
  count table.
- Simple `extract` - `parallel_project_accumulate` (completed schedule,
  using the same accumulator pool)
- `inspect` default - `HeaderWalker`
- `inspect --indexed` alone - the first-data-blob probe (`Frames` over a
  `FileReader`, stopping after the first data frame)
  (pread-only header walk)
- `check --ids` (with or without `--full`) - one ordered pool on the
  streamed schedule (`stream_project_phase_ordered_routed`), `--full`'s
  duplicate reread on `parallel_project_phase`; `check --refs` and the bare
  pair - the node phase on the streamed schedule (`run_stream_unordered`),
  the later phases on `parallel_project_phase` (pread workers, a
  projection on the block validator throughout)
- `getid --add-referenced` pass 1 and `getid -I` -
  `parallel_project_phase`; `--add-referenced` pass 2 -
  `parallel_project_phase_ordered` over the blobs whose claimed ID range
  holds a selected ID, from pass 1's header walk, less the way blobs whose
  output pass 1 kept. It was a fused
  pipelined caller until the range selection: a pass that reads a
  handful of blobs has nothing to gain from a reader that frames every
  one
- `tags-filter` two-pass - pread workers, pass 1 on the streamed schedule
- `cat --type` / `cat --clean` re-encoding - pread classification
  and writer-side reframe paths
- `extract` (simple / complete / smart / multi) - pread workers
- `sort` - direct pread per blob
- `diff`, `derive_changes` (aka `diff --format osc`) - one sequential
  `BlobReader` stream per input, cut into work units for the ordered pool,
  for indexed inputs at every `-j`. Unindexed inputs use paired decode
  read-ahead with parallel comparison of validated node ranges when
  more than one worker is available.
- `apply-changes` - descriptor-first scanner + worker pool, pread
  per blob (`crates/lib/src/commands/apply_changes/`)
- `renumber` - external-join style stages (`pass1.rs`, `stage2.rs`,
  `wire_rewrite.rs`, `relations.rs`). Previously a pipelined caller;
  converted to pread workers when the external-join rewrite landed.
- ALTW external stages 1-4 (`crates/lib/src/commands/altw/external/`) -
  pread workers
- `getid --invert` on indexed input - a raw-frame walk and the frame pool (every
  other single-pass `getid` run is a fused pipelined caller)
- `getparents` walker arm - `HeaderWalker` (pread-only). The FullScan
  arm IS a fused pipelined caller (see Callers above); ADR-0006 picks
  the arm by blob count.
- `time-filter` snapshot path - `stream_project_phase_ordered` (the header
  walk feeds pread workers, and the ordered pool delivers their projected
  results in file order)

## Adding a new pipelined caller

Decision order:

1. **Is per-blob work a pure function of one blob?** If yes, prefer
   `parallel_classify_phase` (per-blob result),
   `parallel_classify_phase_ordered` (per-blob result needed in schedule
   order; never reorder `parallel_classify_phase`'s output by hand, which
   bounds nothing) or `parallel_classify_accumulate` (per-worker state).
   Lower memory
   ceiling, no oversubscription, no double rayon pool. Accumulate
   costs worker-count × per-worker state size at peak, so pick
   phase when the accumulator grows with blob count. See the safety
   envelope in the classify module doc.
2. **Does the consumer need residuals or streaming merge across
   blobs?** (e.g. merge-join, ID-remap with cross-blob state). If
   yes, pipelined decode is the right primitive. Retention is
   handled for you by `DecompressPool`.
3. **Does the consumer run a per-block transform (decode, then
   re-encode or filter)?** Use the fused surface `for_each_fused_block`:
   the transform runs on the decode worker and only the compact
   `(Vec<OwnedBlock>, stats)` result crosses to the ordered consumer -
   no second rayon pool, no 64-block materialization. This replaced the
   earlier decode-then-`par_iter` shape (see the four fused callers
   above). A transform that must also see non-element blobs uses
`for_each_fused_blob`.

Do not convert an existing pipelined caller to sequential decode
"to avoid oversubscription" without a fresh benchmark showing the
getparents conclusion has flipped. The 4.7× Denmark regression is
the gate.
