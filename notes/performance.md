# Performance findings

```
1. An entry is removed entirely when completely resolved. No historical record
   stays here.
2. Stable IDs never change and are never reused; removal leaves a gap.
3. An entry adjudicated against, verified incorrect, or whose outcome is that no
   action is taken owes comments at the code sites it names - and, where the
   claim touches a documented contract, the relevant `reference/` or `docs/`
   page - before the entry is removed, so the finding is not hunted again.
4. Once all findings are resolved, the file gets deleted.
5. Finding IDs are never written into the code or other documents. They are
   stable only until this document is drained; the next hunt writes new ones,
   and they are never deduplicated through git history. Carry the context
   inline instead.
```

Findings from the 2026-11 performance hunt: 18 codex hunters (gpt-6.1-sol, high
effort), one per scope, reading code only. The original findings were source-derived hypotheses. Subsequent
measurements and decisions are recorded where available. "Reported by" names the scopes that raised a finding and is a fact
about the reports, not a verdict. "Kind" is the hunter's own label. Where
hunters proposed different redesigns for one bottleneck, the entry records
each. Entries are in no order of importance. Defects found on the way are in
`notes/bugs.md`.

Entries marked "Maintainer recommendation (2026-11-30)" record the
maintainer's lean from a decision walk over the gated work. They are
recommendations, not rulings: an implementer who finds evidence against one
reports it rather than following it. Standing context from that walk, for
judging any entry here:

- Production use is mostly cold. Large inputs are rarely in page cache and
  diffs and extracts are one-off per input, so a cold win counts even where
  the warm bench shows none. Warm still guards against regressions.
- io_uring is the maintainer's default production output, so the io_uring
  writer thread is a production critical path. Measure an io_uring arm
  wherever output staging changes.
- A win is a win: a real gain is taken even when small, if it is not a
  hardware artifact and the code stays clean.
- Building a located (ALTW) PBF once and consuming it is the established
  workflow; several commands refuse early without locations on ways.
- The verifier stays an independent oracle: its strict scans, models and
  exact comparisons are not traded for speed.

Scope names: framing (framing and blob I/O), decode (decompression and block
decode), pipeline (pipelining and scheduling), encoding, output (compression
and output I/O), indexdata (indexdata and scanning), check (check, inspect and
digest), altw-sparse, altw-external, osc (OSC ingest), apply-core,
apply-locations, merge (merge-changes, blob merge and diff), sort (sort and
renumber), copy (copy-shaped commands and ID lookups), tags (tag selection),
spatial (extract and export), geocode.

## PERF-001 - Single outstanding direct read and owned input extents

Reported by: framing.

Measured on bygg at `884f0680`, Germany direct index integrity spent
1.28 s in synchronous 256 KiB reads and 291 ms copying from aligned scratch
out of 1.667 s wall (`1ddbb6ee`). The clean run averaged 12.6 busy cores
and result wait was 4.9 ms. The remaining case is a reader with several
aligned extents in flight that can lend payload bytes to decode.
[Read measurements](../reference/performance/read-pipeline.md#direct-frame-allocation-and-header-copy-bygg-2026-11-29-884f0680).

Redesign: read contiguous extents into a bounded pool of aligned owned buffers
with several in flight independently of decode; walk frame boundaries over
completed extents and hand out descriptors with leased payload ranges;
decompression borrows the lease and releases compressed storage right after
inflation; recycle an extent when its last user releases it. Decompression
must accept immutable payload storage plus metadata (`WireBlob::parse` already
slices without copying; `pool_wrap` already returns storage via
`Bytes::from_owner`). The scheduler must admit by retained extent bytes, not
blob count. Prefer owned extents over universal mmap: `PinnedInput` preserves
identity not immutability, truncation can fault a mapping, and mmap moves I/O
into decoder page faults.

Payoff: removes most compressed-byte copies and allocator traffic, lets direct
reads use storage concurrency; applies to every full-file command and pass;
largest where ingestion cannot keep decoders fed.

Risks: blobs crossing extents, oversized frames, short reads, cancellation with
outstanding I/O, premature reuse; raw uncompressed blocks whose lease outlives
decode.

Kind: high-conviction architectural rewrite.

Indexed Germany at `29ff24a1` on bygg (`5459fc65`) still spent 1.61 s
of 1.667 s in the frame reader. Workers waited about 28.91 thread-seconds
for input and the job lock. The direct path copies 4,745,928,916 blob
body bytes plus 2,810,764 prefix and header bytes into owned frames.
[HEAD measurement](../reference/performance/check.md#direct-index-check-transfer-size-bygg-2026-11-29-29ff24a1).

The compressed-byte copies remain open. Price a leased route under index
integrity with regular files before adopting a queue depth. Keep each
extent leased until the last frame or raw block releases it. Copy a frame
that straddles extents until segmented ownership is supported. Keep read
errors at the logical frontier and join outstanding I/O before releasing
its buffers. Test split frames, partial and interrupted transfers, late
truncation and raw-block leases. Measure both cold and warm indexed
Germany, tracking issue wait, copied bytes and peak retained extent bytes.
Run `brokkr check` and compare direct and buffered index reports on
indexed Denmark. The leased route touches the reader, frame walker and
worker admission together. See the
[technical implementation specification](../reference/technical-implementation-spec.md).

Maintainer recommendation (2026-11-30): fund it, one adopter first (index
integrity or a dense streamed projection), likely as a chain. Measure cold
and warm Germany plus an io_uring arm: copied bytes, issue wait and peak
retained extent bytes. Warm is the acceptance test, because the body copy is
what the losing four-reader trial kept. Spread to other commands only if
the first adopter pays. Indexed diff's cold body reads (PERF-061) are the
natural second adopter. Owned-block payload leases (PERF-059) and carrying
encoded write allocations through framing (PERF-012) are folded into this
work rather than built separately.

## PERF-003 - Compose replacement headers and source ranges through output

An ordered recipe could combine owned headers with pinned source ranges for
unchanged frames and payloads. Start with seekable header-only degrade on
a backend that executes mixed segments with overlapping reads and writes.
Preserve frame order and late framing and truncation errors. Streams still
need the sequential body read. Price transport separately from storage I/O.
The io_uring range path still reads into userspace on its writer thread.

Commit `69cd67db` changed buffered close. Any mixed-segment trial needs a
current flush and submission split.

Maintainer recommendation (2026-11-30): decline the mixed header and
source-range sink for cat, reindex and degrade. Every measured copy is
1-2% or noise (degrade direct fill 1.307 against 1.321 s, raw cat reframe
about 1.2%, ALTW passthrough 2.3%), and the large cat win came from
writeback. It may grow out of PERF-001's ownership machinery later.
io_uring range scheduling is the exception: io_uring is the maintainer's
production output. Build a range workload on production commands
(apply-changes daily catch-up at least) and time source preads and
registered-buffer packing separately on the writer thread before choosing
a remedy. Do not start from the 32 MiB split shape, which gave opposite
signs and 3.3-4.3x the write work.

## PERF-004 - Overlap discovery and reuse payload bytes on remaining routes

Reported by: framing, pipeline, indexdata, apply-core, copy, altw-sparse.

Mechanism: `PreadSource::refill` reads probe windows that can contain payload,
but `HeaderWalker::next_header` exposes metadata only and `pread_data` reads the
payload again into another buffer. The materialized `schedule_walk` finishes
the whole walk and collects a `Vec<ScheduledBlob>` before workers start, and
`WillneedPrefetch` walks that vector again; workers then issue one positional
read per entry and block on it inside `run_unordered_per_blob`.
Coalescing prefetch advice leaves separate payload reads. The cold first
walk showed the dense opportunity: indexed Germany time-snapshot
on bygg at `655663ea` spent 1.257 s of 7.237 s on discovery when cold,
and 26 ms when warm. Geocode already derives all kind schedules from
one header walk.
[Snapshot schedule](../reference/performance/time-filter.md#snapshot-schedule-with-warm-and-cold-headers-bygg-2026-11-29-655663ea),
[Geocode schedules](../reference/performance/geocode.md#earlier-planet-build-baseline-bygg-working-tree-on-63e4e397).

Redesign (indexdata): one executing catalog per command (ordinal, offsets,
lengths, complete index claim, optional compact tag metadata, observed facts
kept apart from claims, views of blob IDs, explicit completion and failure)
that publishes bounded batches to workers while appending entries; later
phases plan from it without touching headers. Dense consumers build the
catalog during consumption; sparse ones keep probing and batch nearby ranges
into extent reads. Reuse the observed framing within the lifetime of the
pinned input and validate claims at the consuming pass. Redesign (apply-core,
copy): for repeated update chains or
repeated queries, the output side retains a compact blob directory (offsets,
lengths, kinds, counts, bounds) bound to the exact file so the next run need
not probe headers. Redesign (pipeline): a validated frame directory from the
I/O side would unlock parallel initial range discovery. Charge read-ahead
and ordered results to its admission window.

Payoff: removes whole dependent traversals and overlaps discovery with work.

Risks: the next offset depends on the current header, so the first walk stays
serial; global sizing may still need completion; partial-index refusals must
abort even after workers start; keep `InputFront` lazy precondition ordering
and separate file descriptions where advice needs isolation; a directory that
describes another file is a correctness failure; overreading gaps and pinning
windows behind slow consumers.

Kind: high-conviction architecture (dense scans); conditional for sparse; lower
conviction for the persisted directory on one-off runs.

At `29ff24a1` on bygg, indexed Germany time-snapshot rediscovered the
cold bound (`9d8c455e`, 1.268 s of 6.314 s) and the small warm sum
(`bce0be27`, 33 ms of 5.131 s). Each cell scheduled 62,461 blobs in one
walk. Work after discovery inside the snapshot span took 4.495 s for
both. [Current measurements](../reference/performance/time-filter.md#discovery-split-at-29ff24a1-bygg-2026-11-29).

Snapshot `time-filter` now streams bounded batches of descriptors from
the framing walk into the ordered projection pool. On indexed Germany
on bygg against `5592cd50`, it saved 18.0% and 17.3% wall in two cold
pairs. The warm control had nearly the same snapshot span. The complete
walk still decides framing refusals, including a late partial index,
before staged output can be published. [Matched cells](../reference/performance/time-filter.md#streaming-snapshot-schedule-bygg-2026-11-29-against-5592cd50).

All-kind `cat --clean` uses the same producer with its partial-index
exemption and 64-result window. Indexed Germany on bygg against
`99b31fdb` saved 9.4% and 10.1% wall in two cold pairs.
[Matched cells](../reference/performance/cat.md#streaming-all-kind-cleanup-bygg-2026-11-29-against-99b31fdb).

Forced unindexed `inspect --nodes` streams into the existing unordered
accumulate pool. Raw Germany on bygg against `4f23e216` saved 33.8% and
33.2% wall in two cold pairs. A late partial-index refusal still takes
precedence over worker errors.
[Matched cells](../reference/performance/inspect.md#streaming-forced-node-statistics-bygg-2026-11-29-against-4f23e216).

The PBF ID-list reader streams into the existing unordered per-blob
pool. On bygg against `60a723ad`, indexed Germany as `--id-osm-file`
with indexed Denmark as the target saved 14.7% and 13.8% cold wall. The
serial ID-set merge and the pool's completion-order refusals are kept.
[Matched cells](../reference/performance/getid.md#streaming-a-pbf-id-list-bygg-2026-11-29-against-60a723ad).

Unfiltered `inspect tags` streams into the unordered accumulate pool.
Indexed Germany on bygg against `60b8230c` saved 34.3% and 33.8% cold
wall. Kind and tag blob filters keep their completed schedule and skip
diagnostics.
[Matched cells](../reference/performance/inspect.md#streaming-unfiltered-tag-counts-bygg-2026-11-29-against-60b8230c).

Forced raw repack streams into the ordered planner, keeping its result
window and per-kind spool. On bygg against `e241a1dd`, raw Germany saved
10.8% and 10.3% cold wall. The completed per-kind schedules still serve
indexed input.
[Matched cells](../reference/performance/repack-degrade.md#streaming-forced-raw-repack-bygg-2026-11-29-against-e241a1dd).

Repeated payload reads remain open. Retain completed walks where global
sizing needs them. A
persistent exact-file directory still needs a repeated cold workload that
can pay for it. See the
[technical implementation specification](../reference/technical-implementation-spec.md).

Commit `60315294` removed indexed diff startup refill before its first unit. The six descriptor-streaming ports above address cold discovery independently.

Maintainer recommendation (2026-11-30): continue the streamed schedule.
Survey the remaining full-scan commands cold, reading the walk span before
the first worker starts, and port each where work can begin before global
facts are known. Check external ALTW in that survey. The six ports gained
10-34% cold, the best return per effort given cold production use. The
persisted exact-file directory still waits for a repeated cold workload.
Leased probe-resident payloads belong to PERF-001.

## PERF-006 - Reuse checked framing and fuse remaining consumer-specific replay

Explore retaining extract group framing from classification for its write
pass. Selection validates consumed fields and re-encoding checks retained
fields. Raw passthrough requires full validation. Where checked-span replay
is still material, fold values into bounded provisional batches during
validation and publish after block acceptance. Duplicate-set insertion
still follows acceptance. Indexed text checks metadata when printing a
version. Indexed OSC full output and unindexed ranges retain full validation.
Keep dense-first order and refusal precedence. Also price checked replay
for retained tags or metadata on a workload where it matters. A numeric
visitor should validate cardinality and cumulative values in bounded batches
without reconstructing unused columns.

Maintainer recommendation (2026-11-30): pursue two slices. First, profile
rejected dense-row advancement in single-pass tags-filter after blob
pruning on the primary-highway control, and build a selective node
predicate if material. Keep strict accumulator replay and retained-row
validation. The skip kernel may be shared with PERF-041. Second, reuse
extract group framing from classify in the write pass: profile group-table
work on a remaining complete-ways case, pricing table reuse and its pinned
bytes apart from second inflates, and land it if the gain is real, however
small.

## PERF-007 - Translate dictionaries and retained metadata together

Look for a rewrite where source dictionary identity, retained wire fields
and metadata can eliminate several reconstruction costs together. Snapshot
copies packed survivor runs and the overlap sweep reuses canonical packed
way refs where eligible. The parallel two-input way merge in `1070c8d8`
changed the critical path of the serial attribution workload.
Price SID translation and metadata assembly on a current adopter, with
loser validation, inline locations, destination SID order and existing wire
refusals preserved. Price sparse payload packing across input-block boundaries.

Maintainer recommendation (2026-11-30): carry source SIDs through one
adopter, repack grow, where destination interning measured about 2.1 of
7.53 worker-s on Denmark `1k` (see PERF-014). Price map reuse within each
output dictionary and extend to clean, shrink and the sweeps only where
material. Decline multi-extract output packing and equal-selection sharing:
extracts are consumed right away, so time beats size, every packing design
cost 10-100% wall, and the sharing census found about 0.3 worker-s. No
opt-in packing flag.

## PERF-008 - Size apply output by encoded bytes on packed sources

Reported by apply-core and apply-locations.

String-table compaction and wire rewrites for eligible indexed blobs are
covered in the [apply-changes performance record](../reference/performance/apply-changes.md#wire-rewrites-of-indexed-blobs-bygg-baseline-a01df138).

- Size packed-source output by encoded bytes if larger blocks measurably
  reduce codec time or output bytes. Germany at `4da96e8f` on bygg had
  almost one framing call per rewritten source blob, versus roughly 33 on
  the planet run.
  Changing the [documented element cap](../docs/cli/commands.md#apply-changes)
  requires covering size limits and overflow recovery across wire rewrites,
  builder fallback and creates. See the [encoded-byte cuts record](../reference/performance/apply-changes.md#encoded-byte-cuts-bygg-2026-11-28-4da96e8f).

Maintainer recommendation (2026-11-30): decline; keep the documented
8,000-element cap. Non-codec framing is 0.22% of codec time, and a
compression gain from larger blocks is a codec lever the project does not
pursue as a performance argument.

## PERF-009 - Encode and compress cross an ordered boundary between them

Reported by: pipeline, output, encoding, altw-sparse, sort, tags, apply-locations, apply-core.

Mechanism: a worker encodes, the uncompressed `OwnedBlock` goes through
an ordered pool to a serial consumer, and the consumer reserves a writer
window token and dispatch permit and spawns a `FramingJob`. The writer
then reorders again. The remaining measured cases are external ALTW
stage 4 and renumber's rewrite stage (`pool.rs`). ALTW decode-all also
uses the split handoff.

On bygg at `d9961909`, external Germany stage 4 had 4.48 s of writer
permit wait and 102.48 MB in writer reorder slots. Test its overlap
with stage 3 and router abort boundaries before moving compression.
Renumber had 949 ms of permit wait, 1.23 s of backend handoff, and
814 ms waiting for the stage 2d head. Preserve its cross-blob order
and size-cut refusal order in a trial.
[External ALTW measurements](../reference/performance/add-locations-to-ways.md#encode-to-writer-handoff-bygg-2026-11-29-d9961909).
[Renumber measurements](../reference/performance/renumber.md#ordered-rewrite-and-writer-admission-bygg-2026-11-29-d9961909).

`take_owned` gives the builder allocation away (`lend_encoded` is the
alternative). The stronger kernel already exists in `FramedBlocks`
(repack worker output, apply-changes worker framing, extract, cat clean)
and `frame_blob_pipelined`.

Redesign: one task reads, decompresses, transforms, encodes and compresses and
returns finished segments or ranges with statistics; multi-blob tasks stream
pieces keyed by `(input task, piece ordinal)` with an end marker so zero-output
and one-to-many transforms work; one coordinator advances the frontier and
assigns offsets; ordering is restored once, when committing bytes. Keep
asynchronous compression behind genuinely serial encoders.

Payoff: fewer ownership transfers, less queued uncompressed data, no barrier
before compression, builder buffers stay with workers. Compression is already
parallel, so this is medium value per path (altw-sparse, sort) and strongest
where ordered consumers mediate much encoded output.

Risks: load imbalance at expensive levels; large expansions; deadlock if
workers block holding resources others need; admission must bound bytes;
moving blocking writer calls inside each encode closure is an incomplete
rewrite.

Kind: high-conviction (pipeline, output); medium-value (altw-sparse, sort).

Commit `d7f0f6e2` added an unframed export sink on sparse ALTW. Commits `7476cd59` and `69cd67db` changed writer completion, so further framing trials need backend-specific attribution.

Maintainer recommendation (2026-11-30): reprice both remaining cases at
HEAD, since the `d9961909` figures predate the writer completion and
staging changes, then port with the existing worker-framing pattern if they
pay. For external ALTW stage 4 the likely payoff is lower retained memory,
which suits external mode, and wall if permit wait is still critical; keep
router abort, size-cut and writer refusal order. For renumber's way stage
and the decode-all ALTW handoff, keep cross-blob order and size-cut refusal
timing and watch the memory rise the node trial showed.

## PERF-010 - Several independently sized CPU pools instead of one scheduler

Reported by: pipeline, output.

Mechanism: `run_pipeline` builds a private rayon decode pool
(`pipeline.rs`); ordered and classify pools spawn scoped OS workers; writer
framing runs on `Host::executor`; the CLI supplies `Executor::Ambient` sized
independently; `sized_workers` subtracts a fixed reserve from machine
parallelism rather than sharing a budget. Two pools each asking for about all
cores compete.

Redesign: one execution context per operation spanning its readers and
writers; CPU workers run ready kernels from any stage; commands hand block or
key-range kernels with worker-local state, projection requirements, output
destinations and dependencies; per-element `FnMut` stays only as an adapter.
Blocking reads, backend writes and caller callbacks get separate treatment.
Operation-owned task groups replace a fresh worker set per phase while keeping
`JoinedPool` / `threads::scope` completion guarantees.

Payoff: capacity follows the actual bottleneck, locality kept; sharing threads
alone does not guarantee a win.

Risks: moving today's blocking loops onto one rayon pool creates starvation and
deadlock; teardown semantics.

Kind: high conviction in architecture; workload-dependent gain; full
execution-engine rewrite.

First shared-executor slice: use one phase with measured oversubscription
and a paid worker handoff before moving another command. Account for ready
CPU jobs separately from the caller, reader and writer threads. Test a
single-thread caller executor, cancellation while credits are exhausted and
ordered refusal. The Denmark renumber trial moved codec work between pools
and lowered node-pass time, with mixed command walls and a higher memory
peak. It does not establish a payoff for a common executor.

## PERF-011 - Task-count backpressure instead of memory-aware admission

Reported by: pipeline.

Mechanism: the read pipeline admits at most 32 tasks regardless of workers or
result size and holds permits through ordered consumption; the ordered pool
uses `max(32, workers * 8)`; a multi-extract result can hold a blob's output for
every region. Writer constants prescribe 16 write workers, eight queued
operations per worker, 64 framing permits and a 512-item window
(`tunables.rs`), counting unlike things.

On bygg at `2f6a6b79`, the Germany 32-strip complete extract write pool
had zero admission and send waits. Its completed frames peaked at 23 MB
against about 0.9 GiB anonymous memory. Keep the local gate until a
larger or skewed fan-out has measured pressure.
[Extract measurements](../reference/performance/extract.md#admission-in-32-berlin-strips-bygg-2026-11-29-2f6a6b79).

Redesign: account CPU work and retained bytes separately; completed frames
release decode storage but keep output credit until committed; compact
summaries run further ahead than expanded output; admission suspends or leaves
tasks unissued rather than parking workers; prioritize the earliest unfinished
output and its dependencies; split large groups into child tasks; reserved
progress capacity and an oversized-item rule. The unordered reader's byte
budget (`reader.rs`) is a local precedent.

Payoff: strongest on many-core hosts, skewed blobs and expanding transforms.

Risks: memory accounting can deadlock if later tasks consume what the head
needs; one zlib stream is not internally parallel; a slow head can still idle a
bounded stream.

Kind: high conviction that the bounds describe the wrong resources.

## PERF-012 - Segmented frame ownership and aligned destination extents

Reported by: output.

Uncompressed Germany repack on bygg at `accfa1bb` (`87e29028`) spent
600 ms across framing workers allocating and filling contiguous frames.
The direct writer spent 282 ms packing aligned buffers and 2.69 s in
aligned writes out of 3.376 s wall. The uncompressed input already
borrows the reusable encoder buffer. Keep local framing and packing
until an output representation can carry the allocation through I/O.
[Repack measurements](../reference/performance/write-pipeline.md#uncompressed-repack-assembly-and-packing-bygg-2026-11-29-accfa1bb).

Redesign: give compression or encoding an allocation whose ownership
travels to I/O with reserved prefix space or separately owned headers.
Schedule aligned destination extents once offsets are known, gathering
segments and owning each boundary fragment once. Pad only the tail.
Measure registered-buffer packing and range reads separately for
io_uring. Shared ready work sized by destination bytes can also split
giant ranges (PERF-003).

First slice for the remaining segment design: retain one encoded body
allocation through framing and positional output for ordinary repack.
Price removed copies and output fragments on the uncompressed Germany
arm before adding a shared recipe type. For io_uring, separately time
source-range reads and registered-buffer packing on a range-heavy input
before scheduling either away from the writer.

Risks: buffer lifetime through async completion, short writes, non-overlapping
direct extents, never publishing holes; keep an explicit proof every extent
completed.

Maintainer recommendation (2026-11-30): fold into PERF-001's ownership
work rather than build alone. It stands out only on uncompressed output and
is the write-side mirror of the read leases. Include an io_uring arm, since
io_uring is the maintainer's production output and its registered-buffer
packing copy is part of this.

## PERF-013 - Direct assembly for ordinary elements and the partial-node shadow

Reported by: encoding.

Way and relation encoders stage packed fields and copy them through the
element and group buffers. Profile that assembly separately from
compression, ref coding and member coding before changing it. Iterator or
column inputs for way refs and relation members also need a profile showing
material work. Builders using `lend_encoded` expose the encoded buffer
directly to compression.

Optional node runs derive the wrapped dense size from their packed
columns and still serialize a plain shadow. Indexed Germany shrink
repack at `29ff24a1` on bygg (`5bc1a883`) took the optional path zero times
across 499.7 million elements. Revisit the plain shadow when a workload
takes that path often enough to profile it.
[Encoder measurements](../reference/performance/write-pipeline.md#partial-node-sizing-in-shrink-repack-bygg-2026-11-29-29ff24a1).

Maintainer recommendation (2026-11-30): decline direct way and relation
wire assembly. Removing all ref work caps at 2-2.8% wall and the staging
copies are a fraction of that; builder effort goes to SID translation
(PERF-007, PERF-014). The plain shadow still waits for a workload.

## PERF-014 - Repack grow string interning

Reported by: copy, decode, encoding.

Repack grow profiles on Denmark `1k` at `c9ff3a2d` on bygg isolate material
destination interning (about 2.1 summed worker-seconds in 7.53 s of slice
encoding). Source string lookup is near the timer floor. Defer a SID-based
translation until tags, metadata users and relation roles can carry source
SIDs to the builder. Scope each translation to the source dictionary and
current output dictionary. [Repack grow string costs](../reference/performance/repack-degrade.md#repack-grow-string-costs-bygg-2026-11-28-c9ff3a2d).

Maintainer recommendation (2026-11-30): fund it with repack grow as the
one adopter; see PERF-007.

## PERF-015 - Reuse sort's first-pass decode and parallelize blob-merge dedupe

Reported by: sort, merge, encoding, copy.

Mechanism: the planner groups intersecting blob ranges into connected
components. The serial sweep reads, decompresses, keeps the cursor heap,
resolves duplicates, encodes and compresses one component on its worker.
Scrambled input or two files with different blob boundaries chain into
one component covering a whole kind. Outside the range paths, cursor
demotion turns mostly consumed cursors into owned tails and one ID's
group is accumulated whole, so dense live overlap can be unbounded.
Unindexed or untrusted input is
decompressed in pass 1 to establish ranges and order, discarded, then reread;
mixed-kind frames can be decoded per kind. A single internally ordered blob
with two far apart IDs connects a long section and forces all of it through
decode and re-encode.

Sort now prepares and spills large rewrite components, then merges their
disjoint key ranges in parallel. Cat dedupe uses this for positive node and
way components on two distinct indexed inputs with disjoint ranges within
each source. The Denmark node port against `7476cd59` on bygg saved
57.6% and 57.8%, using 4.18 GB of scratch. The way port against `361ff996`
saved another 68.4-73.1% with byte-identical PBF output. The 730 MB way
spill follows the node spill under the same 4 GiB per-component cap.
[Node measurements](../reference/performance/cat.md#bounded-node-range-dedupe-same-host-and-baseline),
[way measurements](../reference/performance/cat.md#bounded-way-range-dedupe-bygg-2026-11-30-against-361ff996).
Pass 1 still scans and discards the payload
decode when it has to establish order. The remaining sort work is to produce
the run representation during that scan. The merge frontier should support
whole-blob transfer when a blob's full range
precedes every competing head and unopened range, so only blobs with actual
insertion points are rebuilt, and the sweep emits source extents as well as
framed chunks. Redesign (merge): range-partitioned executor - decode
contributing frames once in parallel into records of key, version, provenance
and payload handle; assign bounded output key ranges to independent merge
workers; compress independently; assemble in range order; partition between
IDs of one kind (a giant single-ID group can split by version after
normalizing). Both readings require decode-once sharing so ranges do not each
decompress wide blobs. Rebuilt blobs should use dictionary translation rather
than semantic round trips (PERF-007). Already sorted indexed input keeps
today's coalesced raw copy.

Payoff: largest in the sort scope - removes single-core execution of the
largest component, a redundant decompression pass, and gives unsorted planet
input a defined memory bound.

Risks: scratch amplification; skew; intermediate representation that expands
PBF (use dictionaries, packed payloads and dense columns, not serialized owned
elements, and not repeated PBF intermediates); duplicate precedence (earliest
input, then frame, then occurrence); versions out of order within a blob; OSM
ordering of negative IDs; equal IDs at boundaries; partial metadata; sort must
retain every occurrence independently of merge deduplication.

Kind: high-conviction full rewrite.

The Denmark `sort-wide-overlap` snapshot activates both range spans and has
an independent canonical oracle. Use it for further sort work. The
historical planet `8k` repack order remains unverified. [Denmark sort
measurements](../reference/performance/sort.md#wide-node-overlap-on-denmark-bygg-2026-11-29-against-5a554654),
[command defect ledger](bugs-commands.md#cmd-091---the-planet-8k-snapshot-had-relations-out-of-id-order-after-repack).

Pass 1 reuse remains open for sort. On bygg at `7476cd59`, the indexed
Denmark `chained` run `a10663f4` inflated each of its 12,487 frames twice.
Pass 1 took 392 ms of 3.106 s. The same two files as separate indexed cat
operands (`1304aa6c`) took 7 ms for the header and plan walk and inflated
each contributor only during the sweep. [Sort profile](../reference/performance/sort.md#pass-1-decode-on-chained-denmark-bygg-2026-11-29-7476cd59),
[cat baseline](../reference/performance/cat.md#connected-overlap-between-two-indexed-inputs-bygg-2026-11-29-7476cd59).

The remaining decode reuse work needs a way to produce the final range
representation during pass 1 without charging passthroughs for speculative
block construction and without moving pass-2 failures ahead of pass 1.
The whole-blob merge frontier remains open. Dedupe coverage beyond this
two-input node and way slice needs a workload dominated by a residual
case such as relations, aliasing, signed or overlapping intra-source
ranges, or wider fan-in.

Maintainer recommendation (2026-11-30): measure pass-1 reuse at scale
before any redesign. The maintainer notes that the 12% pass-1 share on
Denmark `chained` scales with input size. Two caveats: a redesign removes
only the second inflate (the retention trial got 0.2-0.7%), and at planet
scale it trades the cold input reread for a spill write and read. Build an
unsorted Germany with `perturb-pbf --unsort yes`, sort it cold and read the
pass-1 decode share and the pass-2 reread and inflate time. Fund the
final-run-during-proof redesign if the duplicated work is still more than
about 10% of wall; otherwise close it with the numbers.

## PERF-019 - Node-frame reuse for remaining extract plans

Reported by: spatial, framing.

Sorted single-region smart and complete-ways retain frames on indexed
and fully unindexed input. The latter observes every node extent and
retains only isolated node-only blobs clear of completion IDs. [Unindexed
single-region measurements](../reference/performance/extract.md#retained-node-frames-on-sorted-unindexed-input-bygg-2026-11-29-against-d75a6087).

Indexed multi-region plans of up to 64 bboxes admit the blob's whole
output under shared work and byte budgets and require its isolated
extent to be clear of possible completion IDs across all regions.
Unindexed, polygon and over-64-region plans are still open, along with
reusing a destination's frame when another destination still requires a
decode. Partially indexed single-region input still needs an isolation
proof that covers indexed node blobs skipped by bbox. [Indexed
multi-region measurements](../reference/performance/multi-extract.md#node-frame-reuse-in-five-indexed-bbox-extracts-bygg-2026-11-28-against-a7296cf0).

Commits `4da96e8f` and `361ff996` changed frame retention and polygon classification. Multi speculation still requires fully indexed input, all bbox regions and at most 64 regions.

Maintainer recommendation (2026-11-30): widen multi speculation in two
steps. Polygon first, with mixed bbox and polygon plans alongside, since
polygon is the common real-world shape: census eligible isolated node
frames and retained bytes on the existing municipal polygons, then widen
the gate if it pays. Then fully unindexed sorted multi input, which is what
users have straight from Geofabrik: census isolated node-only frames on raw
Germany and extend the single-region extent proof to every destination's
completion IDs, mixed-kind frames still excluded. Over 64 regions waits for
a fan-out witness.

## PERF-028 - Compare ALTW memory charges near the route boundary

Reported by: altw-sparse.

In the historical resource layout on bygg at `fec02d8c`, Germany peaked at 7.45 GB anonymous for eager sparse,
5.27 GB for reference-selected sparse with prepass and 2.90 GB for default
external. The injected bitmaps used equal bytes for 415 million and 101
million IDs because both touched all 406 reserved chunks. The latter two
routes were measured with different flags. [Measurements and pre-route
terms](../reference/performance/add-locations-to-ways.md#memory-terms-before-altw-routing-bygg-2026-11-29-fec02d8c).

Measure matched inputs near a known memory budget with the same flags.
At the post-pass-0 recheck, price occupied positive and shared chunks in
addition to the exact mmap store and existing negative-family charges.
Compare against external's known per-stage caps and bounded tallies of
the way workload. Preserve the unknown-budget fallback. A resident plus
spill join remains conditional on inputs that miss both existing
envelopes and enough resident partitions to reduce scratch I/O.

At `29ff24a1` on bygg, the same default indexed Germany workload routed
external, referenced sparse and all-node sparse at modeled 7.4, 7.6 and
13.2 GB. The referenced route used 406 chunks, with 1.809 GB of ranked set
capacity and a 3.319 GB coordinate mmap. The fixed resources drive routing
only. No shared regime failure was observed. The first hybrid slice needs
a real bounded input where both routes are costly, then one class of
resident ID buckets selected from measured retained bytes and spill I/O.
Keep existing unknown-budget fallback and the external route's slot order.
[Fixed-resource runs](../reference/performance/add-locations-to-ways.md#fixed-resource-route-boundary-on-germany-bygg-2026-11-29-29ff24a1).

Commits `5bd0c9e4` and `02734efa` reduced Pass A capacity and request bytes. Use current external stage peaks when comparing routes.

## PERF-031 - External ALTW materializes a third scratch stream between stage 3 and 4

Reported by: altw-external, encoding.

First slice kept. After stage 3 verifies a complete slot bucket, it can
publish whole-way-blob slices of its scatter allocation. Stage 4 builds the
packed coordinates and pins directly and uses the ordered writer. Admission
is nonblocking and charges the allocation's capacity to a 512 MiB limit
until the final slice drops. Straddlers and buckets that exceed the available
allowance use the encoded handoff.

Indexed Germany on bygg, against `cb7bf17f`, eliminated about 576 MB of
coordinate scratch in each direction (22.6%) in both pairs. Streaming wall
was comparable. Overall wall varied with the cold metadata scan and stage 2.
The peak charge was 529,168,800 bytes and streaming anonymous RSS rose by
562 and 608 MiB. See the [matched cells and verification](../reference/performance/add-locations-to-ways.md#whole-blob-assembly-in-memory).

Remaining mechanism: when stage 3 gets ahead of the ordered way workers,
the encoded scratch absorbs the excess. Germany admitted 58 of 256
buckets in each trial and still wrote about 1.98 GB of coordinate files.
Straddlers still use two halves and zero-ref blobs remain ready immediately.
The free-space refusal still prices the full encoded fallback.

The larger design would make bounded groups of whole way blobs the
assembly and compression work unit and release verified slot data in
output order. It still needs a bounded straddler route and an explicit
oversized-group path. Before a follow-up, price the remaining traffic
against its actual overlap with node output and the writer on a workload
where retained buckets exhaust the allowance. Preserve slot-manifest
precedence, pinned input, stale-location stripping, pin bits, byte-bounded
admission and the writer's ordered framing refusals. The first slice's mixed
route and full-budget abort tests are part of that gate.

Commit `9550e5f1` moved admitted whole blobs into memory. Price further scratch work on encoded fallback and straddlers.

Maintainer recommendation (2026-11-30): decline further in-memory assembly.
External mode exists to fit planet on a 30 GB-class host, and trading
resident memory for scratch bytes works against that. The remaining
coordinate files are off the critical path: router readiness park was zero.

The Germany trial against `68ebf4d8` on bygg wrote about 3.371 GB requests, 7.007 GB replies and 1.976 GB coordinate payloads. Commit `e07f1b30` then removed 1.647 GB of reply traffic in each direction. The precheck still charges the full fallback after requests are on disk.

## PERF-032 - External ALTW producer-private scratch extents

Reported by: altw-external, pipeline.

First slice kept after the writeback and memory follow-up. Pass A puts
its extent buffers in one anonymous mapping per producer and releases
it at handoff. Stage 2 removes the request files when its workers exit,
before checked slot-bucket writeback. Both join paths read committed
extents in producer and drain order and validate the logical counts.

On indexed Germany on bygg against `96932b56`, the revised slice
retained all 30 workers with 30 request files in place of 7,680.
Configured Pass A buffer capacity halved to 960 MiB. Both capped
pairs were warm, and wall fell 3.8% and 5.0%. Whole-run peak anon
rose 2.1% and fell 0.1% in those pairs. The default pairs had
warmer candidate inputs and lower candidate peak anon.
[Diagnostics, measurements and verification](../reference/performance/add-locations-to-ways.md#external-request-extent-memory-and-writeback-follow-up-bygg-2026-11-29-against-96932b56).

Remaining: price the per-output-group handoff. The stage barrier still
holds until all producers have finished. Measure how many committed
extents could be retired by early groups and how many would be reread
when a group depends on nearly every ID partition. A trial needs a
bounded directory and admission, checked write completion before range
publication, and cache eviction after each range's last consumer.
Keep the measured slot-manifest and ordered-output contracts. See the
[technical implementation specification](../reference/technical-implementation-spec.md)
for the plan contract.

Commit `02734efa` reduced request traffic after the private-extent trial. Use current framed request bytes to price overlap.

Maintainer recommendation (2026-11-30): census only. Count per-output-group
key-partition dependencies and last-use extents on Germany, and design
early publication only if groups prove separable. The goal is wall time
through stage 1 and 2 overlap, with peak scratch secondary. Dense
dependencies close the item with the census as its ruling.

## PERF-033 - Independently admitted external ALTW node encoding

Reported by: altw-external.

Default Germany on bygg at `6c6bfacc` (`2933ab09`) handed off the rebuilt
node prefix in 1.63 s after streaming started. The first way payload was
ready at 35 ms. Removing every stage 4 node read and inflate prices at
about 0.32 s at the observed core rate. The larger opportunity is to run
34.2 worker-seconds of assembly and 14.7 of node compression during the
7.20 s join. Germany lacked node tagdata, so stage 4 had to examine every
node blob. Establish the eligible prefix and overlap on inputs whose
tagdata lets it skip whole blobs.

Any trial needs one output owner per input blob across key partitions, a
path for retained blobs the join never decodes, and byte-bounded admission
while the ordered staging writer drains. Preserve the join's error
precedence and decoded claim checks. Price scratch contention from earlier
output against the measured prefix. [Measurements](../reference/performance/add-locations-to-ways.md#external-node-output-budget-bygg-2026-11-29-6c6bfacc).

Commits `9550e5f1`, `5bd0c9e4` and `02734efa` changed overlap and join scratch load. Reprice independently admitted node output on that layout.

## PERF-034 - apply-changes location routing and whole-way refresh

Reported by: apply-locations, apply-core.

Mechanism: scanner routing (`scanner.rs`) forces every node blob through
decompression in location mode; each node is coordinate-decoded and checked
against `needed_set`, then the blob is fully parsed and classified, even when no
OSC way needs a base coordinate. `NodeLocationIndex` builds needed IDs in sorted
order and keeps them as a hash set, so the scanner cannot exclude node ranges.
Coordinates move through a local hash map, a worker slot map and a merged
map. Any node upsert enables `refresh_ways`, sending every indexed way blob through
decompression and probing; the blocked Bloom filter makes misses cheaper but
not the population-wide work. Way indexdata describes way IDs, not referenced
node IDs.

The one-way Denmark snapshot now exposes the sparse routing ceiling. Keep
full decoding under the current CLI contract that every base node's
coordinate fit an `i32` decimicrodegree. A selective route needs a
deliberate refusal-contract change or proof tied to the base, including
validation of the bodies it would splice. If that exists, intersect
numeric request IDs with blob ranges and price a bounded ordinal join
alongside the route. Keep the existing final OSC-way map lookup as a
standalone path. [Sparse and daily
measurements](../reference/performance/apply-changes.md#sparse-location-requests-and-osc-way-lookups-bygg-2026-11-29-against-fa8e3c81).

For the whole-way search, maintain a compressed exact reverse index from node IDs to
stable way or logical block identities plus an identity-to-range directory,
published atomically with the PBF, falling back to scanning when absent or
mismatched (apply-locations calls this the largest asymptotic opportunity;
apply-core regards it as a separate architectural project). `WayMembers-v1` is
per-way relation membership, not this index. Reuse ALTW join techniques
(positional payload encoding), not the ALTW pipeline: surviving ways need an
overlay patch, only created or modified OSC ways need a join.

Payoff: avoids node decompression where no request needs it (less when requests
spread over most blobs); refresh discovery proportional to changed-node
dependencies.

Risks: duplicate-node winners, missing-node accounting, geographic checks,
(0,0) versus absent; the current path rejects malformed coordinates on
unreferenced nodes, so skipping them changes refusals; reverse-index
construction cost and size, scattered changes still touch many blobs;
Bloom summaries per blob can admit most blobs.

Kind: high conviction (requested join); larger storage redesign (reverse index).

The historical selective decode and ordinal prototype is in
`notes/stashed-perf-034-apply-requested-node-join.patch` (made against
`c0ec89ca`; it touches `apply_changes/` and `crates/lib/tests/fault_apply_changes.rs`)
and, on bygg only, in the git stash named "PERF-034 apply-changes -l
requested-node join, neutral on planet daily OSC". `RankedIdSet` has
supported the full signed ID range since `69b6eafb`. The prototype's
request order is zero, then negatives by magnitude, then positives.
Blob index ranges use signed numeric order. Preserve the prototype's
signed-range fix so a range intersection admits only IDs inside the blob.
See the [apply-changes performance record](../reference/performance/apply-changes.md).

Reverse dependency first slice measured at `29ff24a1` on bygg. Germany
`b75e6cf7` searched 4,013 refresh candidates in 3.488 worker-seconds
before frame read and inflate costs. The exact prototype priced 3,400
avoidable frame decodes for OSC 4705, matching the existing full-scan
diagnostic. Across 4705-4712, the in-memory build took 3.522 s and used
4.83 GB of logical arrays. Queries took 22-39 ms and way-list updates
1.8-5.3 ms. That is a 470 ms per-apply payback floor over the eight feeds
before persistence or physical remapping. [Measurements](../reference/performance/apply-changes.md#reverse-way-dependency-index-budget-bygg-2026-11-29-29ff24a1),
[read-only probe](stashed-perf-034-reverse-way-index-probe.patch).

Defer production routing. Price reads and inflates of the 3,400 proven
skip candidates separately in a Germany located daily apply. If that
wall budget can cover the build and updates, replace packed pairs with
delta-coded postings to stable way IDs. Bind the directory and its
validation proof to the exact base file. For each OSC, update only the
edited way lists and bind its new frame directory at publication. Fall
back to the full scan when the base or validation proof differs. Test
way edits, deletes, split frames and failed publication, then run
`brokkr check` and the indexed Denmark located apply verifier. Use the
Germany command in the performance record without `--hotpath` for
the wall pairs and include build and maintenance in the chain total.
See the [technical implementation specification](../reference/technical-implementation-spec.md)
for the full plan contract.

Commit `5a554654` supplied a one-way workload where selective routing paid. Full-coordinate validation still requires a proof for bypass.

Maintainer recommendation (2026-11-30), selective node decoding: relax the
contract. Judge `i32` representability only in node blobs the run decodes,
and let unreferenced node bodies pass through unjudged. The rule came from
`3c1d750e`, which let the node scanner read any int32 granularity and
refuse an unrepresentable result; the full scan made that refusal fire for
every base node. It was a side effect, not a chosen promise. The same
commit judges the geographic domain only where a coordinate joins an
output way, never per scanned node. An unreferenced node feeds no output
and its blob is copied byte for byte. Record the change in DEVIATIONS.md,
`docs/cli/commands.md` and the CHANGELOG. Osmium decodes every base node,
so the DEVIATIONS.md entry names the departure from the reference. With
the contract settled, price the bounded ordinal join, with numeric range
tests for negative requests.

Maintainer recommendation (2026-11-30), reverse node-to-way index: lean
toward declining. Osmium has no such index: it decodes every base way and
overwrites each ref from a sparse location map (`update_nodes_if_way` in
`research/osmium-tool/src/command_apply_changes.cpp`). pbfhogg already
searches way blobs only when an OSC moves a node, at the wire level, and
copies unchanged blobs. A new persistent artifact would go beyond the
reference for a high payback floor.

## PERF-041 - Indexed OSC output replays dense rows across gaps between emissions

Reported by: decode, osc, merge.

The comparison and output readers now share the accepted new-side OSC
payload. In the Germany indexed probe on bygg at `40b18036`, the full node
cursor skipped 344 million rows, only 206,000 before window starts.
Calls with a nonzero skip took 10.29 worker-seconds including their
returned rows. That is a ceiling on the work available to a faster skip.
The remaining opportunity is advancing densely encoded coordinates,
tag runs and metadata across gaps while preserving the accumulators
and checks that the next emitted row relies on. [Germany measurements](../reference/performance/diff.md#full-element-reads-for-indexed-osc-bygg-2026-11-28-against-40b18036).

Maintainer recommendation (2026-11-30): attribute first. Time skip-only
cost apart from the returned rows, then write the dense skip kernel if
material, keeping the emitted row, metadata presence and refusal order.
The kernel may also serve tags-filter's rejected rows (PERF-006).

## PERF-042 - Tags-count merges accepted rows through shared shards

Reported by: tags, decode.

The Germany indexed `*=*` scan at `c504a940` on bygg averaged 27.5 cores in
the clean cell. A diagnostic measured 6.00 CPU-seconds in shard merging
and 3.25 summed thread-seconds of shard lock wait, up to 116 ms for one
worker. The busiest shard received 1.69 times the median updates while
final distinct pairs were evenly spread. A partition-owner rewrite needs
a bounded handoff for rows currently borrowed from source blocks. Price
that handoff and continued merge work against the measured lock wait.
[Shard measurements](../reference/performance/inspect.md#shard-contention-in-inspect-tags-pair-counting-bygg-2026-11-28-c504a940).

Maintainer recommendation (2026-11-30): price a bounded handoff of copied
or leased rows to shard owners against the lock wait on the warm `*=*`
path, and port it if it wins.

## PERF-046 - Location checking still rereads ways across coordinate partitions

Reported by: check.

The compressed coordinate store is implemented. On bygg, planet
`altw-keep-untagged` went from 6 partitions at HEAD `c0ec89ca` to 4 in the
working tree on `c0ec89ca`, with about 16.1 GB of encoded store per
partition and about 15 % lower wall time.
See the [check performance record](../reference/performance/check.md).

Every partition still decompresses every way blob and scans every ref.
Later partitions skip coordinate decoding for ways they do not own.

The partition budget is not fixed: `store_budget` gives one partition's
store a share (`CHECK_LOCATIONS_STORE_BUDGET_PCT`) of the memory available
before the run, less a headroom and the key set. The figures below are what
bygg had free in one run (another got 16.31 GB); on a smaller host planet
needs more partitions, and every byte saved still removes way passes.
At the recorded 16.09 GB planet budget, dropping from four partitions to
three requires about 20.5% fewer encoded bytes. Getting to one needs about
73.5% fewer, or 12.32 bits per key. Block descriptors and mismatch bits
together account for about 10.8% of storage, so a candidate must shrink
the coordinate payload. Germany at `2b52b8dd` on bygg already fits in
one partition. Preserve duplicate precedence, exact first-coordinate or
disagreement state for absent IDs under `--agreement`, violation order
and accurate partition and blob-decode counts. See the [partition size
and node-backed replay](../reference/performance/check.md#partition-size-and-node-backed-replay-bygg-2026-11-28-2b52b8dd).

Kind: scaling payoff (check).

Maintainer recommendation (2026-11-30): fund a size-only codec study.
Encode the stored payload with candidate schemes offline and measure bytes;
run planet only once a candidate crosses the threshold for dropping a
partition under the same available memory. Keep duplicate, disagreement,
missing-ID and diagnostic order semantics.

## PERF-050 - Renumber relation-ID decode tail

Reported by: sort.

On bygg at `d1ea5de8`, a six-worker ordered read and decode trial cut
Germany's R1 from 257-271 ms to 62-64 ms. A cold baseline skewed the first
pair. The warm pair took 3.430 s serial and 3.453 s parallel, with 211 ms
more writer flush in the latter. The patch was shelved as
`stashed-perf-050-renumber-r1-parallel-decode.patch`.
[Measurements and verdict](../reference/performance/renumber.md#bounded-parallel-r1-decode-trial).

Keep the serial scan until a whole-command comparison controls input
cache and writer state on both arms. The trial retains ordered wire and
ID checks. The remaining question is whether delivering R2d about 200 ms
earlier improves end-to-end wall after the writer drains.

Commits `7476cd59` and `69cd67db` changed writer completion after the R1 trial.

Maintainer recommendation (2026-11-30): rerun the shelved patch in a
controlled whole-command comparison at HEAD, with matched cache and writer
state on both arms, and land it if the roughly 200 ms phase win reaches
wall.

## PERF-053 - Geocode admin boundary lookup still scans whole rings

Reported by: geocode.

The borrowed ring traversal on `7f1c5c59` and its working tree on bygg cut
Germany indexed query latency by about 26%. Ordinary rings are tested
straight from the mapped coordinates. Unflagged entries still walk whole
rings, and antimeridian rings use the existing unwrap and retry path.
[Germany measurements](../reference/performance/geocode.md#admin-containment-reads-stored-rings-directly-bygg-2026-11-28-against-7f1c5c59).

Defer the prepared per-cell edge format until a boundary-heavy workload
prices the remaining scan. An entry would use the crossing expression on
edges that cross the cell and carry base parity for the crossings outside
it, per ring and longitude retry. This changes the index format.

Risks: holes, even-odd self-intersections, implicit closing edges, antimeridian
retries, simplification, stored f32 area, polygon-index ties, and the cover
rules at `AdminEntry`.

Kind: highest-conviction query rewrite.

## PERF-055 - Geocode street lookup chases references across source-ordered files

Reported by: geocode.

Mechanism: lookup goes cell table -> segment reference list -> way record ->
coordinate file per candidate, geometry in source way order; segments examined
through several cells; fine and coarse indexes duplicate references; search
walks empty grid cells.

On bygg at `29ff24a1`, warm indexed Germany (`dadd7619`) spent 53% of
query time in level searches. The remaining layout slice needs a reused index and a cold-query
mode. First price mmap misses for one class and compare exact ranked
answers with the existing walk. Preserve raw occurrence order, tie keys
and error positions when evaluating any page-local representation.
[Query measurements](../reference/performance/geocode.md#query-walks-and-the-way-store-bygg-2026-11-29-29ff24a1).

Fine and coarse exact cell lookups now use a prefix directory.
[Prefix directory measurements](../reference/performance/geocode.md#cell-id-prefix-directory-bygg-2026-11-29-against-9550e5f1).

Redesign: one bulk-loaded page-packed hierarchy over address points and
original street and interpolation segments, leaves holding coordinates, internal
nodes with conservative bounds and class presence, best-first search with
per-class best distances; ranked lookup needs one search within
`max(fine_radius, coarse_radius)` (true even if coarse is smaller), so one
physical index suffices; raw candidate API keeps its per-class rules via compact
occurrence metadata outside the hot path. Target: small resident directory,
page-sized leaves, local strings, compact admin refs, overflow handling; one or
two data pages for ordinary queries.

Risks: conservative bounds for the latitude-cosine metric, poles and periodic
longitude; keep original endpoints; equal-distance ties; raw API exposes
duplicates, ordering and interpolation indices.

Kind: larger end-to-end rewrite.

Commit `286336a8` changed exact cell lookup with a prefix directory. Profile the current path before pricing a page-local representation.

## PERF-056 - Geocode build should consume resolved ALTW coordinates

Reported by: geocode.

Mechanism: the indexed build reads relations, ways (writing a compact store),
nodes, then resolves ways from scratch; about one full payload decode plus a
separate whole-file digest read; unindexed classification adds decoding. The
rank-indexed join resembles sparse ALTW.

At `29ff24a1` on bygg, indexed Germany through Pass 2b (`c53fa5bb`)
spent 712 ms in Pass 1.5 writing a 923 MB way store and 462 ms in
Pass 2b with zero sampled device reads. Address nodes and the
117,292,492-reference coordinate table still have to be built. First
join slice needs a budgeted resolved-street producer with ordered handoff,
spilling outside its byte allowance and using today's store for the other
geometry classes. Price removed bytes before adopting new classes. Keep
exact coordinate conflicts, missing-node refusal or omission as appropriate
and interpolation completeness. [Measured stop](../reference/performance/geocode.md#query-walks-and-the-way-store-bygg-2026-11-29-29ff24a1).

Redesign: consume resolved way batches and produce spatial fragments
immediately; for bounded memory adapt the external ID-bucket join and slot
reordering, stopping before PBF encoding. Do not materialize an ALTW PBF.

Risks: geocode needs addresses from every node blob; straddling blobs must not
duplicate address extraction; geocode and sparse must refuse conflicting
duplicate coordinates; geocode drops missing coordinates and tracks
interpolation completeness (zero substitution changes results); external
requires sorted indexed input.

Kind: reuse join algorithms; generalize later.

Commit `53c1f364` parallelized stage A streets. Price further producer/consumer changes with that path on both arms.

## PERF-059 - Raw payload copies in pread and owned readers

Reported by: framing, pipeline.

Inspect's full-decode projection now borrows raw payloads from the pipelined
read buffer. On indexed uncompressed Denmark at `08dd2a13` on bygg, it
avoided 1,252,363,090 bytes of copying and cut wall 5.2-11.5% in the two
matched pairs. [Fixture, timings and attribution](../reference/performance/read-pipeline.md#borrowing-uncompressed-inspect-payloads-bygg-2026-11-29-08dd2a13).

The raw arms of `decompress_blob_raw` and the owned block decoder still
fill a mutable `Vec`. Revisit a pread or owned-block consumer whose raw
copy share is material in its own profile. An owned block needs storage
for its offset tables and must keep the payload alive after worker return.

Maintainer recommendation (2026-11-30): port the pread raw arm
(`decompress_blob_raw`) now, in the same shape as the landed inspect
borrow. The raw arm is separate from compressed decode, so compressed input
cannot regress and the small real gain is worth taking. Owned blocks come
only inside PERF-001's lease work, which builds the payload lifetime they
need; the maintainer notes that part is risky.

## PERF-061 - Cold indexed diff payload reads

Reported by: copy, osc, merge.

On bygg against `d272fa86`, starting indexed diff workers after the first
unit improved cold Germany wall by 5.4%. The cold attribution probe spent
2.32 s awaiting steady refills and 3.38 s reading 9.49 GB of blob bodies;
warm Germany waited 232 ms for steady refills and Denmark common output
waited 17.5 ms. These waits can overlap work on other units.
[Planner measurements](../reference/performance/diff.md#indexed-planner-and-ordered-head-waits-bygg-2026-11-29-d272fa86).

Limit the remaining work to whether concurrent, byte-bounded readers can
increase cold input throughput. Keep each header's validation and refusal
position, ordered units, and the current buffered and direct-read support.

Maintainer recommendation (2026-11-30): fund a bounded experiment. Diffs
are one-off per file pair and large inputs are rarely cached, so the cold
case is the production case. Show a cold win with no warm regression (the
four-reader check trial lost 13-20% warm), and measure read-issue
throughput before designing a queue. Shape the reader so PERF-001's leased
extents can reuse it, or make diff that work's second adopter if both go
ahead.

# pbfhogg-verify (2026-11-21 hunt)

Findings from the 2026-11-21 verifier performance hunt, prompted by `verify
all` on denmark growing from about 3 minutes to 12-20. Eight hunters, two per
scope (Opus at high effort as a harness subagent, and codex gpt-6.2-sol at high
effort), reading code at `e8377a78` only. Nothing was built, run or measured:
every count and payoff is a source-derived hypothesis, and where the hunters'
counts differ, the entry gives both. "Reported by" names scope and model and
states a fact about the reports, not a verdict. Defects found on the way are in
`notes/bugs-tooling.md`.

Scope names: orchestration (main, all, run, selection, harness, process,
stream, reference, reference_cache), engine (opl_compare, verify_opl, the diff
and listing readers, pbf_frames, osc, verify_reencode, verify_input_order,
verify_extsort, counts), heavy (degrade, add-locations, apply-changes, sort,
repack, cat, cat-dedupe, renumber, merge-changes, field-policies), other
(geocode, extract, multi-extract, check-ids, check-refs, getid, getparents,
diff, derive-changes, tags-filter, inspect-tags).

## PERF-064 - Extend verifier decoding reuse and scratch admission

Reported by: all eight (orchestration, engine, heavy and other, both models).

Landed: a run-owned decoding store (`opl_compare::Decodings`, owned by
`run::Run`, files in `RUN/decodings/`) keyed by the file's identity stamp
(dev, ino, size, mtime) plus its name from the first dot, and the policy.
File-backed comparisons, order scans, counts calls, reencode references and
apply-changes model reads share it. Order and counts are recorded per source
once a decoding of it was read whole for its keys.
Idle decodings are bounded by `DECODING_BUDGET` with LRU eviction; failed
calls keep theirs. reference/verify.md "Decoding reuse" is the contract.
Measured once on plantasjen, denmark `verify cat-dedupe` PASS: 11 osmium cat
runs (the hunt counted 13-16 at e3782a4f), wall 3m5s; no matched baseline
on this host.

What remains:

- The nonempty whole-sequence equality outputs of repack and degrade now stream
  through a singleton launch into a private summary. The supervisor settles
  the process tree before the verifier can use that summary. A mismatch or
  an unusable fold re-decodes into the existing file-backed comparison.
  Degrade also streams four drop and unsort outputs. Shared inputs still
  materialize. Grouped launches and one- and two-hit summaries already
  cover other callers. Streaming a merge of several
  missing decodes would need a group design that isolates provisional
  computation and preserves the barrier for results, diagnostics and
  cache publication.
- Across runs, the cache retains decoding summaries. Reusing record bytes
  across invocations would require a separate storage policy.
- The four ordinary derive roundtrip comparisons share one exact cold read
  when their CONTENT decodings fit the budget and are identical and ordered.
  The independent pair walks handle discrepancies and diagnostics.
  [Measurements](../reference/performance/verifier.md#shared-cold-derive-roundtrip-read-bygg-2026-11-30-against-e07f1b30).
- The field-policies verifier reuses its retained FULL decoding for
  NO_LOCATIONS and CONTENT, proven byte-exact against literal osmium.
  Keep the literal group for other consumers until a redundant decode
  costs wall time there.
- The budget bounds retained idle bytes, not scratch headroom for the decode
  in flight or for producers. On indexed Germany, multi-extract now removes
  completed sequential decodings at last use. On bygg against `b866c948`
  that reduced peak OPL storage from 16.22 GB to 13.59 GB on the cold
  five-strip and polygon workload. The normal cache hit all 33 comparison
  pairs and needed no OPL scratch. Broader admission needs a workload with
  material headroom pressure after that change. [Measurements](../reference/performance/verifier.md#extract-decoding-lifetimes-and-policies-bygg-2026-11-28-against-b866c948).

On bygg at `29ff24a1`, the normal-cache run `1795947803-78-592854a9ded01dba` decoded only the
shared input, at 4.5 s in 31.5 s. Its 5.86 GB expected OPL compressed to
978 MB in 7.74 s and replayed to `/dev/null` in 2.70 s. The ideal price
needs five hits even before cache work. First persistent slice needs a
repeated workload with real listings, verified admission of one policy key
under an independent budget and hash-checked replay without rebuilding a
second raw artifact. Keep filename sensitivity and immutable publication.
[Measurements](../reference/performance/verifier.md#cold-single-use-decode-and-persistent-opl-budget-bygg-2026-11-29-29ff24a1).

Commit `1129fda0` proved projection from accepted FULL in field-policies. Further adopters need a paid decode and a literal control.

Maintainer recommendation (2026-11-30): stream one more single-use judge.
Count single-use decode bytes per judge and port the largest if material;
grouped streaming of several missing decodes stays out of scope until a
single adopter pays. Decline replacing OPL transport, whether by linked
libosmium records or by broader summary hashing: OPL from the osmium binary
is what keeps the verifier an independent oracle, and a linked adapter
weakens that and adds a C++ build dependency.

## PERF-067 - Cost-aware retention across verifier datasets

Reported by: orchestration-opus, other-opus.

On bygg at `2c5dfc74`, Denmark touched 6.74 GB of reference artifacts and
Germany touched 68.30 GB. The 20 GiB policy displaced 17 Denmark keys
totaling 6.61 GB. The first Denmark return spent 65.18 s rebuilding them
and the next was warm. Geocode accounted for 4.27 s of this cost.

Deferred pending a cost-complete replay of repeated switches. A score
aged by access count saved 31.4 s of known first-return cost in replay.
It needs persisted cost and access age, and the repeat replay still has
unpriced misses. GreedyDual-Size with zero prior cost lost warm hits.
Wall-clock decay was sensitive to the half-life and would age entries
during checks that do no cacheable work. Resolve how older manifests
are priced and compare both datasets' misses before changing LRU. The
policy addresses post-run retention. [Measurements and replay](../reference/performance/verifier.md#cross-dataset-reference-cache-retention-bygg-2026-11-28-2c5dfc74).

Maintainer recommendation (2026-11-30): decline; keep LRU. The cost is at
most 30-65 s once per dataset switch, and a larger cache budget removes it
without policy code. It is a dev-tool cost only.

## PERF-079 - merge-changes and the OSC listing path sort pointers into text

Reported by: engine-codex, heavy-codex, heavy-opus, engine-opus.

Kept the first listing slice on bygg against `f90e58a6`. After the bulk
span scan in `b866c948`, the scanner now reuses tag scratch and borrows
literal attribute values. The join borrows the OPL line and reuses its
record buffer. Comparison projects the expected record in place.
Two cold Germany pairs moved from 54.2-54.4 s to 50.3-50.6 s, with listing
construction down from 11.0-11.1 s to 7.2-7.3 s. Osmium cat still accounts
for about 16 s. Listing bytes, replay's first regression and permissive
delete-body checks agreed. [Matched runs and attribution](../reference/performance/verifier.md#osc-listing-scratch-bygg-2026-11-30-against-f90e58a6).

The verifier still reads each OSC twice. Its independent merge-changes
model concatenates listings for each case, sorts occurrence descriptors, seeks
back into the text per survivor and sorts the survivors by action. The
per-case models together take about 2.9 s. The earlier replay model alone
took 1.602 s, about 3% before replacement costs. Replay-only reuse stays
deferred.

Redesigns:

- engine-codex and heavy-codex: one decompressed XML stream feeds the strict
  scan and osmium's body decoder, joined in bounded batches by signed
  identity and ordinal, preserving exact presence, bodies and the first
  error. Fold histories by signed identity, keeping the first claim, high
  water mark, first regression and winner. Emit the survivors as three
  already-ordered action streams with no second sort. Replay reuses the
  occurrence storage.
- Group across modes with bounded producer and scratch admission and hold
  the current verdict order. Ignoring contention, overlapping all pbfhogg
  producers in each real case could save about 7 s total on the measured
  workload on bygg against `337f2de9`. Measure the model, XML scan and
  producers separately. Their ceilings do not add directly to wall savings.

Risks: occurrence order, delete bodies, absent versus empty attributes, the
mixed-timestamp condition, exact decompressed parity in default mode.

Kind: rewrite and bounded orchestration for large OSC inputs.

Maintainer recommendation (2026-11-30): decline all four remaining shapes.
Concurrent producers across modes: pbfhogg producers already use most
cores, so the ideal 7 s mostly vanishes under contention, and sequential
runs keep verify failures and timing readable. Reading the XML once for
the strict scan and osmium's bodies: about 2 s of 50 s, and the scan
reading its own copy is part of the oracle's independence. Shared typed
histories across replay and simplify: about a 3-6% ceiling, and the model
is a deliberately simple re-derivation that should not become a second
optimized implementation of what it checks. A normalized simplify parity
gate: at most about 1.6 s, and it would weaken an exact check.

## PERF-081 - Ordered tags-filter replay on large change listings

Revisit sharing when repeated scans are material on a large change listing.
Keep per-expression decisions, action order and delete bodies.
[Daily replay bound](../reference/performance/verifier.md#tags-filter-reference-subsets-bygg-2026-11-29-1462b002).
