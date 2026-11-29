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

A 1 MiB direct transfer trial limited to `check --index` was slower
than 256 KiB in both indexed Germany pairs at `29ff24a1` on bygg.
Its job and job-lock waits nearly doubled. The direct-refill test,
`brokkr check`, Denmark report comparison and repack verifier passed.
The code was restored. [Matched cells](../reference/performance/check.md#1-mib-direct-index-transfers-declined),
[saved trial](stashed-perf-001-wide-direct-index-transfers.patch).

Defer multiple in-flight leased extents. Start under index integrity
with regular files, using a small ordered queue of aligned positional
reads on the same pinned input. Keep the allocation leased until the
last frame or raw block releases it. Copy a frame that straddles two
extents in the first slice. A read error stays at its logical frontier,
and cancellation joins the read workers before releasing the last
buffers. Test split frames, partial and interrupted transfers, late
truncation and raw-block leases. Track issue wait, copy bytes and peak
retained extent bytes in the indexed Germany direct check. Run
`brokkr check` and compare direct and buffered index reports on indexed
Denmark. This first leased route touches the reader, frame walker and
worker admission together. See the
[technical implementation specification](../reference/technical-implementation-spec.md).

## PERF-003 - Source ranges are not a first-class output representation

Reported by: output, framing, copy, altw-sparse, altw-external, apply-core,
merge, sort.

Mechanism: range copy exists (`PbfWriter::write_raw_copy`, blob merge
`CopyRun`), but many paths do not reach it: indexed `cat_passthrough` reads
complete frames and hands buffers to the writer; type-filtered cat skips
rejected bodies and buffers kept frames; header-only degrade still reads
every payload, including for seekable sources; explicit `cat --reindex` uses
`reframe_with` to copy the unchanged body under the edited header.
External ALTW reads unchanged frames on the ordered consumer. Sparse ALTW
can read interleaved kept node frames again on unsorted input. On sorted
input the node pass forwards the original frame from the coordinate scan.
A coalesced range is one operation on a parallel-writer worker. For
apply-changes, the indexed Denmark one-way fixture copied 768 MB in four
jobs at `29ff24a1` on bygg. Capping positional ranges at 32 MiB made 25 jobs
and cut the flush span, but total wall fell 40.8% and rose 13.7% across
the pairs. Summed pool write time rose 3.3x to 4.3x. The cap is saved in
`stashed-perf-003-apply-copy-extents.patch`.
[Sparse apply measurements](../reference/performance/apply-changes.md#sparse-apply-copy-extents-bygg-2026-11-29-against-29ff24a1).
The io_uring
`CopyRange` (`UringSink::copy_range`) reads into userspace on its single
writer thread although `supports_copy_range()` includes io_uring.

Redesign: an ordered output recipe of owned byte segments and source-file
range references; a header rewrite becomes a small owned header plus a range
for the original body; unchanged runs stay ranges end to end; the scheduler
coalesces for planning and then splits into balanced, independently scheduled
extents (parallel range execution for buffered, parallel aligned read and
write for direct). Commands hand ranges and replacement segments instead of
reading a frame to call `write_raw_owned`. Target userspace traffic for indexed cat,
type-filtered cat and header-only degrade is roughly 0 % of payload; for
apply-changes, header and probe bytes plus compressed candidate payload bytes
(copy gives a per-command budget table in its report). For seekable degrade,
the remaining design needs a sink that can compose short headers with source
ranges cheaply while still diagnosing truncation. Streams require the
sequential body read. The local trial that filled the final frame directly is
saved in `stashed-perf-003-degrade-read-into-frame.patch`.

Payoff: removes frame allocation, userspace payload reads, synchronous reads on
ordered consumers and transport of unchanged bytes through result queues. An
ALTW range-backed design needs a workload where unchanged-frame transport is
material to wall.

Risks: preserving framing and truncation checks; source lifetime until
completion; backends without kernel copy; preserving which frames and header
fields carry forward; header-only scans must still detect malformed framing.
Kernel copy does not guarantee storage avoids the bytes.

Kind: high-conviction rewrite.

## PERF-004 - Header discovery and payload work are separate walks with a full-file barrier

Reported by: framing, pipeline, indexdata, apply-core, copy, altw-sparse.

Mechanism: `PreadSource::refill` reads probe windows that can contain payload,
but `HeaderWalker::next_header` exposes metadata only and `pread_data` reads the
payload again into another buffer. `schedule_walk` finishes the whole walk and
materializes `Vec<ScheduledBlob>` before workers start, and
`WillneedPrefetch` walks that vector again; workers then issue one positional
read per entry and block on it inside `run_unordered_per_blob`.
Coalescing prefetch advice leaves separate payload reads. The remaining
dense opportunity is the cold first walk: indexed Germany time-snapshot
on bygg at `655663ea` spent 1.257 s of 7.237 s on discovery when cold,
and 26 ms when warm. Geocode already derives all kind schedules from
one header walk. The all-node sparse ALTW path keeps repeated warm walks
below 1% of the measured Japan wall.
[Snapshot schedule](../reference/performance/time-filter.md#snapshot-schedule-with-warm-and-cold-headers-bygg-2026-11-29-655663ea),
[Geocode schedules](../reference/performance/geocode.md#earlier-planet-build-baseline-bygg-working-tree-on-63e4e397),
[Sparse schedule walks](../reference/performance/add-locations-to-ways.md#japan-all-node-schedule-walks-bygg-2026-11-29-655663ea).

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
and ordered results to its admission window. The caller-side prototype is
saved in `notes/stashed-perf-005-frame-pool-readahead.patch`.
[Read-ahead measurements](../reference/performance/read-pipeline.md#one-frame-read-ahead-trial-bygg-2026-11-29-against-c9deb348).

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

Defer the executing catalog. For indexed time-snapshot, open a producer
over the pinned source and append compact descriptors as framing is
checked. Let the existing ordered workers consume a bounded window
before the catalog reaches EOF. Use staged output so a late truncation
or partial-index refusal cannot publish any prefix. Retain observed
payload facts separately from header claims. Use the indexed Germany
`time-snapshot` bench with file-specific cold eviction between cells
and a warm control, plus indexed Denmark verification of time-filter.
The first incremental route needs scheduler and error-order changes.
Price an exact-file persistent directory only after this route or a
repeated cold user workload pays. The measured warm scan alone cannot
cover the persistence machinery. See the
[technical implementation specification](../reference/technical-implementation-spec.md).

## PERF-006 - Validation, then a second walk to decode what was validated

Default two-pass PBF `tags-filter` now uses consumer-scoped validation.
Pass 1 checks tags for kinds with predicates and skips metadata. Pass 2
checks retained fields before re-encoding. The planet workload was about
19 % faster in the warm pair on bygg, comparing HEAD `67510574` with its
working tree. See [tags-filter measurements](../reference/performance/tags-filter.md).

Extract now scopes validation for simple, complete-ways and smart, in
single- and multi-region runs. Classification validates selection fields,
and the write pass validates retained fields for re-encoding. Raw
passthrough still uses full validation. See [extract measurements](../reference/performance/extract.md).

ID and reference consumers now use scoped validation in `check --ids`,
`check --refs` (standalone and combined), getid's PBF ID-list read,
dependency discovery, include and invert paths, and getparents. The
selective projection and checked-span replay validate the fields each
scan uses. Writers check retained fields before re-encoding. See the
[check](../reference/performance/check.md),
[getid](../reference/performance/getid.md) and
[getparents](../reference/performance/getparents.md) measurements.

Diff's indexed text path was measured on planet, comparing HEAD `63e4e397`
with the working tree on that commit: A 1m32s, B 1m30s, A 1m32s, B 1m30s.
The measured result is neutral; the roughly 2 % difference is noise. Element
comparison reads most fields, so the prototype's validation savings did not
justify relaxing refusals; it did not land. Before shelving, it passed tier 1,
`pbfhogg-verify all` on Denmark (25 of 25), and diff on Germany. See the
[diff measurements](../reference/performance/diff.md).

- Explore reusing extract's group framing from classification in the
  write pass.

Mechanism: `validate_groups` (block.rs) parses every ordinary element and its
`Info`, checks every packed array and fully decodes dense `keys_vals`, then
discards most of it; iteration parses messages again, `info()` again; group
framing is walked by validation and again by separate searches for each kind.
Dense tags are decoded three times (validation, `DenseNodeIter::next` to find
runs, the tag iterator). `elements_skip_metadata` still pays construction-time
metadata validation. `GroupProjection` / `BlockBuffer::project` hooks run after
validation scanned the arrays, so `KindIds`, `WaySpans` and `IdScratch::each`
re-decode spans. Raw scanners avoid this but materialize: node scans build all
`(id, lat, lon)` tuples, way scans always build a full reference `Vec`, and
callbacks cannot return errors. `blob_meta` `Walk::run` does nearly the same
work for ID-only and tag-only requests. Examples of the second walk include
ID checks, reference checks, inspect tagged-node count, extended inspect
metadata, location checking's separate raw scanners, and diff element
iteration that decodes dense metadata content equality ignores. Single-pass
`tags-filter` dense output still advances coordinates and metadata before
selection, including for rejected nodes.

Redesign: one block scan establishes framing, string table and group layout;
the consumer states which fields need values and which only validation; values
are decoded and consumed in the validating traversal into bounded numeric
batches (prefix sums, coordinate conversion, classify, reuse), with fallible
sinks, reference folds without a mandatory `Vec`, summaries accumulated in the
same decode, and results kept provisional until the block passes. Per-consumer
projection table in the decode report (IDs; IDs and coordinates; way refs;
typed members; numeric tag pairs; timestamp and visibility; selection plus
retained wire fields). Separate required validation from
requested summaries (`packed_varint_count` can check cardinality without
reconstructing values). Batch cumulative decoding in `protohoggr` is unused; a
strict batch decoder that validates, counts and prefix-sums together is the
stronger kernel, with SIMD inside it.

Payoff: removes repeated interpretation across billions of elements and enables
the fused passes in other entries; ID-only and coordinate-only consumers stop
advancing unrelated streams.

Risks: dense-first order in mixed groups; wrapping deltas, narrowing, metadata
presence; provisional results discarded on late failure; descriptor-per-node
memory; raw scanners and the full validator accept different malformed inputs,
so unifying them must not change refusals; do not replace cheap validation of
an unused column with full reconstruction.

Kind: high-conviction architectural rewrite; medium conviction on whole-command
payoff (indexdata).

## PERF-007 - Transforms decode and rebuild fields they do not change

Reported by: decode, encoding, tags, spatial, copy, merge, sort, apply-core,
apply-locations, altw-sparse.

Mechanism: `BlockBuilder` accepts semantic values, so commands lose source
provenance before choosing representation. For an unchanged retained way:
decode ref deltas, materialize a `Vec`, resolve SIDs to strings, hash into a
new table, delta-encode again, rebuild metadata and nested messages.
Paths: two-pass tags-filter `filter_block_pass2`, extract
`extract_block_pass2`, history time-filter and sort sweep
`Output::encode`.
Apply-changes already preserves wire spans
for eligible survivors. `pre_seed` copies and hashes every source string
table entry, including unused ones.
Sparse selections also flush at every input-block boundary, producing output
blocks sized by input partition.

For cat clean and repack shrink, the remaining scope is dictionary and
metadata reconstruction or a representation change that removes several
components together. The local ref and member copy question is settled
on the measured workloads.
[Ordinary-field measurements](../reference/performance/write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634).

For cat dedupe, the Denmark connected-overlap run `1304aa6c` at `7476cd59`
on bygg was serial for 19.277 s. With node range merge, `f7f9fb3a` and
`49df7808` spent about 6.7 s after that range merge, including the way and
relation sweeps and scratch teardown. The profile at `29ff24a1` on bygg
(`1a505c6c`) separated 175 ms of destination interning from roughly 308 ms
preparing refs and 136 ms reconstructing metadata in the 6.665 s way
sweep. Interning alone accounts for 2.1% of wall, before the replacement
map would pay for lookups. Close a dictionary-only trial on this pair.
Any broader translation needs a use that removes more work together and
preserves loser validation, inline locations and destination SID order.
[Dedupe reconstruction profile](../reference/performance/cat.md#ordinary-way-reconstruction-after-node-range-dedupe-bygg-2026-11-29-29ff24a1).

The same pair's packed way ref trial reused canonical source bytes in
the unlocated sweep. It shortened the post-node phase by 166-188 ms and
whole-command wall by 0.8% and 0.5%. Checks and both Denmark verifiers
passed. The source is restored and the candidate is saved in
`stashed-perf-007-dedupe-packed-way-refs.patch`.

Precedents already in the tree: raw accessors on ways and relations
(`elements.rs`), apply-changes raw surviving-base writers, ALTW `reframe.rs`,
renumber `wire_rewrite.rs`, `pre_seed_string_table` and raw-way/raw-relation
builder methods (the sweep and filters do not use them).

Redesign: carry source ownership, dictionary identity, framing and field spans
to output. Selection produces retained positions or runs; cleaning produces
retained elements with specific metadata replacements; the output worker copies
unchanged fields and encodes replacements. Way ref and relation member deltas
reset per element so they survive reordering. Dense: unchanged groups keep
packed columns; contiguous retained runs copy interior deltas and repair the
first delta of each column; sparse selections re-delta but keep tag bytes.
Dictionaries: borrow and preserve IDs for single-source output; for
multi-source output a lazy `(source dictionary, SID) -> output SID` map built
once per source and output block; compact referenced entries for sparse output;
pack survivors across contiguous input ranges. Clean rewrites only selected
`Info` / `DenseInfo` fields. For multi-region extract, the remaining sharing
question is whether identical retained occurrences can be detected before
builder work without rescanning membership. Framing-only sharing is closed
for the measured overlapping Denmark layout. [Frame sharing
measurements](../reference/performance/extract.md#skewed-destination-output-and-frame-sharing-bygg-2026-11-29-against-72258dc8).

Payoff: removes hashing, reference reconstruction, metadata reconstruction and
memory traffic for partial selections and modifications where whole-blob
passthrough cannot help; broadest plausible payoff in encoding's reading.

Risks: whole dictionaries retained for tiny subsets enlarge output and
compression work; block-level coordinate and timestamp framing; dense metadata
presence, signed wrapping, empty keys, duplicate strings, slot zero; pinned
source buffers must be charged; recovery behaviour such as `cat --clean user`
not resolving a discarded bad user SID; structural validation does not prove
SIDs valid, so raw copy must not bypass the checks needed for valid output;
commands that deliberately strip way locations must still strip them;
multi-source merges flushing per source would create tiny blocks.

Kind: high-conviction architectural rewrite.

## PERF-008 - Size apply output by encoded bytes on packed sources

Reported by apply-core and apply-locations.

String-table compaction and wire rewrites for eligible indexed blobs are
covered in the [apply-changes performance record](../reference/performance/apply-changes.md#wire-rewrites-of-indexed-blobs-bygg-baseline-a01df138).

- Size packed-source output by encoded bytes if larger blocks measurably
  reduce codec time or output bytes. Germany at `4da96e8f` on bygg had
  almost one framing call per rewritten source blob, versus roughly 33 on
  the planet run. Non-compression framing was 0.22% of codec time on both.
  Changing the [documented element cap](../docs/cli/commands.md#apply-changes)
  requires covering size limits and overflow recovery across wire rewrites,
  builder fallback and creates. See the [encoded-byte cuts record](../reference/performance/apply-changes.md#encoded-byte-cuts-bygg-2026-11-28-4da96e8f).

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

Indexed Denmark at `29ff24a1` on bygg (`e7f40107`) spent 88 ms submitting
node output and 18 ms submitting way output. The node-only trial framed
ordinary blocks on the rewrite workers and kept the ordered size-cut
fallback. It shortened the node pass by 21-25 ms. Command wall moved in
opposite directions, following writer flush. Peak anonymous memory and
the writer's reorder capacity grew in both pairs. The source is restored
and the trial is saved in `stashed-perf-009-renumber-pass1-worker-framing.patch`.
[Runs and verification](../reference/performance/renumber.md#node-worker-framing-bygg-2026-11-29-against-29ff24a1).

The saved indexed sparse ALTW trial on `d9961909` reduced writer reorder
capacity from 94.40 MB to 2.69 MB in warm Germany, with wall within noise.
[Saved trial](stashed-perf-009-sparse-altw-worker-framing.patch).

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

Reported by: pipeline, apply-core.

Mechanism: the read pipeline admits at most 32 tasks regardless of workers or
result size and holds permits through ordered consumption; the ordered pool
uses `max(32, workers * 8)`; a multi-extract result can hold a blob's output for
every region. Writer constants prescribe 16 write workers, eight queued
operations per worker, 64 framing permits and a 512-item window
(`tunables.rs`), counting unlike things. In apply-changes the sequence window
charges a cheap passthrough descriptor and an enormous rewritten result the same
token, returned only after ordered drain.

On bygg at `2f6a6b79`, the Germany 32-strip complete extract write pool
had zero admission and send waits. Its completed frames peaked at 23 MB
against about 0.9 GiB anonymous memory. Keep the local gate until a
larger or skewed fan-out has measured pressure. Germany daily apply
filled the sequence window and parked the scanner for 129-133 ms.
At the probe's reorder count peak 488 of 508 entries were metadata-only,
and the byte peak occurred separately. Separate planning credit from
payload and completed-result credit before widening this window.
[Extract measurements](../reference/performance/extract.md#admission-in-32-berlin-strips-bygg-2026-11-29-2f6a6b79),
[Apply measurements](../reference/performance/apply-changes.md#daily-germany-sequence-and-byte-peaks-bygg-2026-11-29-2f6a6b79).

Redesign: account CPU work and retained bytes separately; completed frames
release decode storage but keep output credit until committed; compact
summaries run further ahead than expanded output; admission suspends or leaves
tasks unissued rather than parking workers; prioritize the earliest unfinished
output and its dependencies; split large groups into child tasks; reserved
progress capacity and an oversized-item rule. The unordered reader's byte
budget (`reader.rs`) is a local precedent. Separate the bounded metadata plan
from bounded payload storage in apply-changes.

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

The local queue scan trial for indexed Germany daily apply shortened
handoff by 69 and 121 ms, with warm wall changes of 3.2% faster and
1.7% slower. Saved as `notes/stashed-perf-012-parallel-writer-queue-scan.patch`.
Revisit dispatch with sustained skew from large operations.
[Queue measurements](../reference/performance/write-pipeline.md#private-positional-writer-queues-bygg-2026-11-29-accfa1bb).

Risks: buffer lifetime through async completion, short writes, non-overlapping
direct extents, never publishing holes; keep an explicit proof every extent
completed.

## PERF-013 - Direct assembly for ordinary elements and partial-node sizing

Reported by: encoding.

Way and relation encoders stage packed fields and copy them through the
element and group buffers. The partial-node path can build a plain shadow
and a dense candidate before keeping the smaller one. Profile these
routes separately from compression before trying direct ordinary-element
assembly or deciding partial-node size without materializing both forms.
Iterator or column inputs for way refs and relation members also need a
profile showing material work. Builders using `lend_encoded` already
expose the encoded buffer directly to compression.

Indexed Germany shrink repack at `29ff24a1` on bygg (`5bc1a883`) called
neither optional-node encoder or resolver across 499.7 million elements.
Keep the existing size choice pending a workload with materially more
partial metadata. For direct ordinary assembly, first separate wrapper
assembly and buffer copies from actual ref and member coding. The prior
ordinary ref budget was below 3% in parallel repack, and the serial
Denmark trial also stayed below 1% of wall.
[Encoder measurements](../reference/performance/write-pipeline.md#partial-node-sizing-in-shrink-repack-bygg-2026-11-29-29ff24a1).

## PERF-014 - Repack grow string interning

Reported by: copy, decode, encoding.

Repack grow profiles on Denmark `1k` at `c9ff3a2d` on bygg isolate material
destination interning (about 2.1 summed worker-seconds in 7.53 s of slice
encoding). Source string lookup is near the timer floor. Defer a SID-based
translation until tags, metadata users and relation roles can carry source
SIDs to the builder. Scope each translation to the source dictionary and
current output dictionary. [Repack grow string costs](../reference/performance/repack-degrade.md#repack-grow-string-costs-bygg-2026-11-28-c9ff3a2d).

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
disjoint key ranges in parallel. Cat dedupe also uses this for a bounded
positive-node slice on two distinct indexed inputs. The Denmark pair at
`7476cd59` on bygg fell 57.6% and 57.8% in matched pairs, using 4.18 GB of
scratch and peaking at 157-163 MiB anonymous RSS. [Dedupe record](../reference/performance/cat.md#bounded-node-range-dedupe-same-host-and-baseline).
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

Defer pass 1 reuse. First try provisional reuse for indexed sort input
whose headers lack the sorted claim. Track overlap candidates by their
carried ranges, retain their validated decoded bodies within a fixed byte
budget, then bind each retained frame to the final plan in the same pinned
invocation. Frames displaced from the budget and ranges invalidated by
the pass-1 scan use the existing range prepare path. Price the overlap
fixture and a mostly passthrough control because speculative retention
starts before the final plan is known. A useful slice needs both the
selection and bounded-body lifetime, plus tests for false index claims,
restructured blocks and validation order. Use the `sort-pbf` command in
the profile record without `--hotpath` for the interleaved pairs and run
`brokkr check` and the Denmark sort verifier. The spilled bytes and
inflate count matter alongside wall. See the
[technical implementation specification](../reference/technical-implementation-spec.md)
for the full plan contract.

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

## PERF-020 - Polygon coordinate projection in simple and unsorted extract

Reported by: spatial.

The sorted complete-ways and smart node classifiers now decode dense
columns for polygons. Their measured win and the closed subdivision
question are in [the municipal boundary record](../reference/performance/extract.md#municipal-boundary-subdivision-and-coordinate-projection-bygg-2026-11-29-against-f4deca0e).

The sorted simple fused paths still use element iteration for polygon
selection in `fused.rs` and `multi_fused.rs`. Start with the registered
municipal polygons and `region-extract --strategy simple`, reading the node
fused span separately from later kinds. Fused selection shares phase time
with output and must keep occurrence order within each dense or plain stream
and preserve the overlap and passthrough checks.

The sorted simple two-pass fallbacks in `simple.rs` and `multi.rs` and
the unsorted passes in `simple.rs` and `smart.rs` need separate activation
and phase measurements before a change. Preserve exact membership near
edges and holes, checked coordinates, and plain nodes on every trial.

## PERF-021 - Multi-extract tail packing and measured slow sinks

Reported by: spatial, pipeline, output.

The registered Denmark layout resolved same-device volume skew. A
dedicated queue for the destination holding most bytes was neutral.
Reopen independent queues on a workload with demonstrated destination
throttling or different backing devices. Measure the shared consumer's
blocked write time and the separate destination's throughput before
adding queues. [Skewed
workload](../reference/performance/extract.md#skewed-destination-output-and-frame-sharing-bygg-2026-11-29-against-72258dc8).

`MultiLocal` and the fused and dependency writers flush rebuilt blocks at
input-blob boundaries. Standalone packing materially shrinks sparse strips.
An inline design must keep a bounded aggregate budget and flush before
interleaved raw frames and kind transitions. Measure output bytes,
re-decoding or accumulator cost, and wall independently of writer queueing.

The historical combined prototype is saved in
`stashed-perf-021-multi-extract-destination-queues.patch` against `b4e65632`
on bygg. It omits the `mod multi_output;` declaration in `extract/mod.rs`
and tunables `EXTRACT_MULTI_OUTPUT_BYTES = 64 MiB`,
`EXTRACT_MULTI_OUTPUT_WORKERS = 4` and `EXTRACT_MULTI_PACK_BYTES = 256 KiB`.
[Five-strip measurements](../reference/performance/extract.md#multi-extract-destination-queues-and-tail-packing-bygg-b4e65632).

## PERF-023 - Export should consume the ALTW join directly

Reported by: spatial.

Mechanism: export requires inline way locations and currently does no lookup;
producing an ALTW PBF first pays delta encoding, compression, intermediate I/O,
decompression and decoding to cross a command boundary. Extract of a located
input now keeps the locations, so extract followed by export works, but still
pays that boundary twice.

The registered `locate-export` bench measures that boundary. On bygg at
`861a8dc3`, Berlin used 7.63 s of ALTW and 1.76 s of export for a 5.486 GB
intermediate and a 147 MB output. The intermediate reread was cached, but
the profile measured 172.78 worker-seconds of PBF framing and 13.72 of
way-frame decompression. Full Germany sampled 3.485 GB of intermediate
disk reads while writing 30.872 GB of GeoJSON. [Runs and attribution](../reference/performance/export.md#joined-altw-and-export-baseline-bygg-2026-11-29-861a8dc3).

Defer the direct sink. The first slice is sorted indexed sparse input
with ways-only output. Reuse export's geometry and property selection
over resolved positions. Preserve ALTW's missing-reference refusal on the
same input, export's invalid-geometry accounting, ordered output and a
bounded writer handoff. Compare byte-for-byte output on the selective
bench before pricing the fused route. External ALTW and any new output
format can follow a measured improvement on that slice.

The same Copenhagen selection at HEAD on bygg (`29ff24a1`, `c4b50dfc`)
spent 839 ms in sparse ALTW and 165 ms in export. It staged 523 MB to
produce 23.8 MB. The ALTW framing work was 17.23 worker-seconds, and
the export reread reinflated and revalidated 828 way blobs. Keep this as
the byte-identity witness for the first resolved-geometry sink. On this
slice the adapter needs all-way missing-ref validation even for ways the
export selection discards. Plan bounded ordered batches with the existing
geometry and property formatter before adding a new format.
[Selective profile](../reference/performance/export.md#selective-denmark-profile-at-head-bygg-2026-11-29-29ff24a1).

Kind: architectural direction.

## PERF-025 - Sparse-ID insertion owners

Reported by: indexdata, altw-sparse, tags, check.

The 39 MB signed, scattered fixture on bygg against `1129fda0` spilled
12,582,912 refs and promoted 65 chunks per injected-prepass set. Dense
serial union occupied 98-100 ms of 256-260 ms wall. Lazy pages cut the
two sets' capacity about 74% and raised wall 17.5-26.7%.
[Measurements](../reference/performance/add-locations-to-ways.md#scattered-signed-ids-in-sparse-pass-0-bygg-2026-11-29-against-1129fda0).

Price a bounded worker handoff for uncovered refs by signed chunk.
One owner per chunk must reconcile first and repeated visits across
all admitted blobs. Preserve the covered worker atomics, move disjoint
chunks into the final two sets, and count live queue bytes and owner
wait as well as the set footprint. Test against the scattered fixture
before broadening admission.

## PERF-028 - Compare ALTW memory charges near the route boundary

Reported by: altw-sparse.

Germany on bygg at `fec02d8c` peaked at 7.45 GB anonymous for eager sparse,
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

## PERF-030 - External ALTW request deduplication and fragment formats

Reported by: altw-external.

Landed: the bounded stage 2 coordinate table streams requests in way order.
`--inject-prepass` retains the sorted pin-counting path. On bygg, planet
external `embed-locations` improved about 5-8 % wall and 13 % in stage 2,
comparing HEAD `b25180b3` with the working tree on `b25180b3`. See the
[external stage 2 measurements](../reference/performance/add-locations-to-ways.md#external-stage-2-coordinate-table-bygg-baseline-b25180b3).

Remaining: frame requests with one blob identity and count per fragment,
then use destination deltas in requests and replies. Germany at
`678c53a7` on bygg modeled 29.2% fewer bytes across both streams.
Coordinate dictionaries and implicit reply slots modeled 5.6% fewer
bytes beyond that, with another rank map and about 20 ns per occurrence
in the in-memory replay. Price that incremental cost against the simpler
frames before adopting dictionaries. A new scratch format needs bounded
framing, a route for straddling blobs, and coverage for wide keys, missing
locations and closure flags. See the [request traffic record](../reference/performance/add-locations-to-ways.md#external-request-scans-and-fragment-traffic-bygg-2026-11-28-678c53a7).

## PERF-031 - External ALTW materializes a third scratch stream between stage 3 and 4

Reported by: altw-external, encoding.

Mechanism: stage 3 reads a slot bucket, scatters into an 8-byte-per-slot
array, encodes per-blob payloads, `pwrite`s them, publishes locations through a
router, and stage 4 `pread`s them back; concurrency does not remove the
storage. Stage 3 emits interleaved latitude and longitude varints
(`coord_payloads.rs`); stage 4 walks every reference to find varint boundaries
and copies into separate buffers, then into way, group and block.

Redesign (altw-external): a bounded group of whole way blobs, sized by
reference count with boundaries between blobs, is the assembly unit; one worker
reconstructs its coordinates, reads the way blobs, splices and compresses; no
straddler halves or readiness router; an oversized group has an explicit
bounded path; removes the 2P round trip and stops page cache acting as an
implicit queue.

Payoff: removes a materialization, billions of varint checks and several copies;
highest-conviction change in the external scope.

Risks: byte-bounded admission across coordinates, decompressed input,
assembled blocks and compression queues; ordering behind a slow early group;
stale-location stripping, pin semantics, framing checks, publication; straddler
assembly and way alignment.

Kind: high-conviction architectural change.

First-slice status: bounded chunked scatter landed in `499b7f53`. Indexed
Germany hotpath run `862f694c` at `7476cd59` on bygg confirmed the remaining
scratch lane. The 8,441 wholly contained blobs wrote and reread 2.55 GB,
with zero stage 4 readiness stalls in 6.134 s of streaming. Final blob
framing took 145.68 worker-seconds. The mixed wall budget and scratch
volume support a scratch-saving slice. The packed per-way scratch trial
is already closed. [HEAD measurement](../reference/performance/add-locations-to-ways.md#external-scratch-topology-at-head-bygg-2026-11-29-7476cd59).

Defer the first whole-blob assembly path. After verifying the entire slot
bucket against its manifest, let stage 3 publish whole-blob slices of its
scatter allocation to the ordered stage 4 workers. Charge the backing
allocation against a separate byte budget until the last consumer releases
it. Use nonblocking admission and the current encoded file path when
admission fails. Keep the existing path for straddlers and oversized
allocations. In stage 4, build the latitude, longitude and pin fields from
the admitted coordinates and reuse the existing wire reframe, fit and write
steps. This is beyond a day because it changes the lifetime and error
handling of both stages and needs parity for both coordinate sources.
Test mixed routes, zero refs, missing locations, stale fields, injected pin
bits and cancellation with the byte budget full. Run `brokkr check`,
`brokkr run --with pbfhogg pbfhogg-verify -- add-locations-to-ways --mode external --dataset denmark --variant indexed`,
then two interleaved A/B pairs with `brokkr bench --iterations 1
embed-locations --dataset germany --variant indexed --index-type external`
and `--commit HEAD` before the bench name for A. Count actual bytes
written and read, peak charged bytes and admission fallback. Keep the
slice only for a material scratch cut at comparable wall or a wall gain
beyond 3%. See the [technical implementation specification](../reference/technical-implementation-spec.md)
for the full plan contract.

## PERF-032 - External ALTW producer-private scratch extents

Reported by: altw-external, pipeline.

Stage 1's private descriptor cache restored 30 workers under a 1,024
hard descriptor cap on Denmark. The remaining cost is the shard file
count and per-worker buffers. Europe on bygg at `2a84ce00` was CPU-capped
at 30 workers with up to 7,680 files and 1.875 GiB of shard buffers.
[Descriptor cache measurements](../reference/performance/add-locations-to-ways.md#external-stage-1-private-descriptor-cache-bygg-2026-11-29-against-9d24d963).

Redesign (altw-external): one or a few append-only private scratch files
per producer with framed extents and a partition directory. First price
file count, buffer capacity and stage 2 wall with the current handoff. A later
per-output-group handoff could publish committed extents once all its
contributors have finished. Manage cache and checked I/O errors over
extent lifetimes before changing that handoff.

Payoff: reduces shard files and buffer capacity at full worker concurrency.

Risks: poorly sized extents fragment reads; publication, short transfers,
cancellation, errors; a single shared arena reintroduces contention; an output
group may depend on nearly every partition.

Kind: high-conviction (altw-external).

First-slice status: Germany hotpath run `862f694c` on bygg at `7476cd59`
confirmed the full 30-worker shape. Stage 2 opened and statted 7,680 files.
Stage 1 configured 1,920 MiB of shard buffers and wrote 4.67 GB over 21,419
calls. Pass A took 1.045 s and the stage 2 join took 7.183 s. The live
opportunity is fewer files and smaller buffers with the same concurrency.
[HEAD measurement](../reference/performance/add-locations-to-ways.md#external-scratch-topology-at-head-bygg-2026-11-29-7476cd59).

Defer the private extent slice. Give each producer one append-only file
and a smaller byte budget across its bucket buffers. Append only complete
records. Record offset and length after each successful drain, and publish
the per-bucket lists after the existing checked finish. Have both stage 2
paths read those ranges in producer and drain order, validate the logical
counts, and evict ranges after their final consumer. Preserve the descriptor
grant boundary and delete the files after stage 2. Bound the extent
directory from the drain size. This is beyond a day because the new format
needs both the default table reader and the sorted injected reader, plus
short-transfer, cancellation, descriptor grant and scratch eviction tests.
Run `brokkr check` and the indexed Denmark external verifier command in
the preceding entry. Use two interleaved A/B pairs on indexed Germany to
measure files, buffer capacity, peak anonymous RSS, reads, writes and
stage 2 fragmentation. Confirm a material memory cut at comparable wall
or a wall gain beyond 3% before changing the stage barrier. See the
[technical implementation specification](../reference/technical-implementation-spec.md)
for the full plan contract.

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
unreferenced nodes, so skipping them changes refusals; `RankedIdSet` stores
nonnegative IDs only; reverse-index construction cost and size, scattered
changes still touch many blobs; Bloom summaries per blob can admit most blobs.

Kind: high conviction (requested join); larger storage redesign (reverse index).

The historical selective decode and ordinal prototype is in
`notes/stashed-perf-034-apply-requested-node-join.patch` (made against
`c0ec89ca`; it touches `apply_changes/` and `crates/lib/tests/fault_apply_changes.rs`)
and, on bygg only, in the git stash named "PERF-034 apply-changes -l
requested-node join, neutral on planet daily OSC". It carries a fix worth
keeping in mind for any retry: requests sort zero, then negatives by
magnitude, then positives, while blob index ranges are numeric, so a naive
range intersection admits negative requests outside the blob. Preserve
the signed-range fix in the prototype during any revival.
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

## PERF-041 - Indexed OSC output replays dense rows across gaps between emissions

Reported by: decode, osc, merge.

The comparison and output readers now share the accepted new-side OSC
payload. In the Germany indexed probe on bygg at `40b18036`, the full node
cursor skipped 344 million rows, only 206,000 before window starts.
Calls with a nonzero skip took 10.29 worker-seconds including their
returned rows. That is a ceiling on the work available to a faster skip.
The remaining opportunity is advancing densely encoded coordinates,
tag runs and metadata across gaps while preserving the accumulators
and checks that the next emitted row relies on. A window-only seek has
little leverage here. [Germany measurements](../reference/performance/diff.md#full-element-reads-for-indexed-osc-bygg-2026-11-28-against-40b18036).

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

## PERF-046 - Location checking still rereads ways across coordinate partitions

Reported by: check.

The compressed coordinate store is implemented. On bygg, planet
`altw-keep-untagged` went from 6 partitions at HEAD `c0ec89ca` to 4 in the
working tree on `c0ec89ca`, with about 16.1 GB of encoded store per
partition and about 15 % lower wall time.
See the [check performance record](../reference/performance/check.md).

Every partition still decompresses every way blob and scans every ref.
Later partitions skip coordinate decoding for ways they do not own.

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
query time in level searches. In `52c7cd8c`, repeat street projections
were 4.6% of occurrences and cost an inclusive 56.6 ms over 400,000
queries, about 1% of query time before a dedupe lookup. Close that local
trial. The remaining layout slice needs a reused index and a cold-query
mode. First price mmap misses for one class and compare exact ranked
answers with the existing walk. Preserve raw occurrence order, tie keys
and error positions when evaluating any page-local representation.
[Query measurements](../reference/performance/geocode.md#query-walks-and-the-way-store-bygg-2026-11-29-29ff24a1).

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
duplicate address extraction; geocode rejects conflicting duplicate
coordinates (sparse does not compare); geocode drops missing coordinates and
tracks interpolation completeness (zero substitution changes results); external
requires sorted indexed input.

Kind: reuse join algorithms; generalize later.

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

## PERF-064 - OPL decodings are reused within a run, but still serial, file-materialized and per policy

Reported by: all eight (orchestration, engine, heavy and other, both models).

Landed: a run-owned decoding store (`opl_compare::Decodings`, owned by
`run::Run`, files in `RUN/decodings/`) keyed by the file's identity stamp
(dev, ino, size, mtime) plus its name from the first dot, and the policy.
Every comparison, order scan, counts call, reencode reference and
apply-changes model read takes its decoding from it; order and counts are
recorded per source once any decoding of it was read whole for its keys.
Idle decodings are bounded by `DECODING_BUDGET` with LRU eviction; failed
calls keep theirs. reference/verify.md "Decoding reuse" is the contract.
Measured once on plantasjen, denmark `verify cat-dedupe` PASS: 11 osmium cat
runs (the hunt counted 13-16 at e3782a4f), wall 3m5s; no matched baseline
on this host.

What remains:

- A call's missing decodes now run together as one launch group, but they
  are still written to files and read back, never streamed (`-o -`): a pipe
  needs the launch group to hand out stdout pipes and the merge to read
  while the group runs, which barrier settlement forbids (a settled
  ruling of the launch-group work: no member output is read before its
  whole group settles).
- Across runs, the cache retains decoding summaries. Reusing record bytes
  across invocations would require a separate storage policy.
- The field-policies verifier reuses its retained FULL decoding for
  NO_LOCATIONS and CONTENT, proven byte-exact against literal osmium.
  Keep the literal group for other consumers until a redundant decode
  costs wall time there. The located extract listing trial on bygg
  against `b866c948` removed two decodes with wall within noise.
  [Field-policy projection](../reference/performance/verifier.md#field-policy-projection-on-warm-denmark-bygg-2026-11-29-against-29bf38f4),
  [located extract](../reference/performance/verifier.md#located-present-members).
- The budget bounds retained idle bytes, not scratch headroom for the decode
  in flight or for producers. On indexed Germany, multi-extract now removes
  completed sequential decodings at last use. On bygg against `b866c948`
  that reduced peak OPL storage from 16.22 GB to 13.59 GB on the cold
  five-strip and polygon workload. The normal cache hit all 33 comparison
  pairs and needed no OPL scratch. Broader admission needs a workload with
  material headroom pressure after that change. [Measurements](../reference/performance/verifier.md#extract-decoding-lifetimes-and-policies-bygg-2026-11-28-against-b866c948).

Redesigns (as filed, for the residue):

On bygg at `29ff24a1`, indexed Denmark fresh degrade
`1795947661-78-d1b579bc46a3d8bf` spent 27.9 s in six osmium decodes. The
fresh summary already avoids the merge for the unchanged strip case.
First streaming slice: start with that output only. Add a bounded stdout
drain under the one-leader supervisor, accumulating a provisional strict
summary. Join the drain and settle descendants before accepting the exit,
revalidate file stamps and decoder identity, then publish on equality.
Replay into the existing file-backed listing on mismatch with the same
binding. Test stderr overflow, partial records, an early consumer error,
signal cancellation and a descendant holding the stdout pipe open before
exposing the adapter to launch groups. This changes process settlement and
failure arbitration, so defer the production slice.

The normal-cache run `1795947803-78-592854a9ded01dba` decoded only the
shared input, at 4.5 s in 31.5 s. Its 5.86 GB expected OPL compressed to
978 MB in 7.74 s and replayed to `/dev/null` in 2.70 s. The ideal price
needs five hits even before cache work. First persistent slice needs a
repeated workload with real listings, verified admission of one policy key
under an independent budget and hash-checked replay without rebuilding a
second raw artifact. Keep filename sensitivity and immutable publication.
[Measurements](../reference/performance/verifier.md#cold-single-use-decode-and-persistent-opl-budget-bygg-2026-11-29-29ff24a1).

- orchestration-opus: a run-wide, single-flight `Decodings` service keyed by
  osmium identity, policy and content. It streams `osmium cat -o -`, derives
  order, counts and first/last key once per decoding, and stores zstd OPL
  chunks with per-chunk summaries (about 1 GB for denmark FULL).
  - Blob granularity: chunks are keyed by (osmium identity, format, header
    features, Blob payload digest). Synthetic PBFs of the missing blobs are
    decoded and the output split per blob by `pbf_frames::blob_ids` counts,
    refusing the split if first/last keys disagree. Passthrough outputs then
    decode only their rewritten blobs, and the merge skips whole chunks whose
    stored digests match.
  - Proposed sequencing: local fixes first, then an in-run file-granular memo
    plus the fixture store, then streaming plus the concurrent launcher, and
    blob granularity plus persistence last.
- engine-opus: one streamed decoding per distinct content digest, always at
  FULL (`opl,locations_on_ways=true`).
  - NO_LOCATIONS and CONTENT become field-level projections of the FULL line.
  - A `Summary` is folded while streaming: per-kind counts, the strict-order
    verdict with its first violation (never an early error), XXH3-128 stream
    digests per policy, and the header facts. Hashing is chunk-parallel on
    worker threads.
  - A comparison is decided from the summaries when both sides are ordered and
    the digests are equal. Otherwise it runs a concurrent streamed merge that
    writes today's listings unchanged.
  - Record adapters replace the files written only to be read back
    (apply-changes expected, derive omission model, kind filters).
  - API sketch: `Engine { identity, summary, records, compare }`,
    `Summary { counts, order, digest {full, no_locations, content},
    locations_declared }`.
- heavy-opus: plan-then-execute inside each check. Producers run first. The
  check declares its decodings as (file, policy), memoized by content digest,
  and its relations: sequence, strict, against_expected, order and counts. An
  executor starts one piped `osmium cat` per distinct decoding (pipe enlarged
  with `F_SETPIPE_SZ`) and broadcasts line-aligned `Arc<[u8]>` chunks over
  bounded channels to consumer threads that run today's walk bodies unchanged.
  The wait graph is acyclic. Measured against this design, degrade goes 14 to
  7 decodes, add-locations to 3, and cat --dedupe to one pass of the input plus
  6 outputs.
- other-opus: a `Decoded` handle per (content, policy), with keys, counts and
  order as by-products, and an N-way merge that writes every pair's listing
  byte-identical to today. derive-changes becomes 4 decodes instead of 10,
  extract 6 per region instead of 16 (with `present_members` turned into a
  sorted intersection), getid-removeid 4 instead of 9 full-size, and getparents
  16 instead of 32. Order becomes a recorded verdict that keeps scanning, after
  which the same error is raised.
- codex-orchestration: one decoded record source per immutable PBF. It feeds
  order, duplicates, counts and comparisons from one ordered scan, streams
  single-use outputs into their judges, and keeps a replayable block-oriented
  form for high-fan-out artifacts (base, updated PBF, roundtrips, locations
  reference). The decoder is libosmium-backed: it first emits the OPL
  projection through bounded streams, then structured records once equivalence
  is shown.
- codex-engine: libosmium as the semantic decoder through a thin batch adapter
  over `osmium cat`'s reader. It produces compact batches holding identity,
  source position, normalized metadata, coordinates, ordered tags, refs and
  members, with key-only projections for counts. Two batch cursors accumulate
  order and counts and deliver typed pairs to the judges, and OPL is generated
  only for diagnostics. It copies the architecture of pbfhogg's
  `into_blocks_pipelined` and its fused transforms without linking them. It
  also sorts compact identity indexes for comparison-only sorting, and turns
  repack's stable kind partition into a projection instead of 3 filtered cats
  plus a join.

The hunters disagree in four places:

- **Wire format.** engine-opus keeps OPL as the wire and calls a
  verifier-owned decoder a later two-tier option at most. Both codex hunters
  propose a libosmium-backed typed decoder.
- **Projections from FULL.** engine-opus derives NO_LOCATIONS and CONTENT from
  FULL by projection, proved once on denmark and kept as a field-policies
  control. heavy-opus (its L9) says to decode once per (file, policy) without
  projection until field-policies gains that control.
- **Equality by hash.** engine-opus and orchestration-opus accept a PASS
  decided by XXH3-128 digest equality, noting the cache already trusts that
  hash, with BLAKE3 or comparing chunk digests of the decoded text as the
  conservative alternatives. heavy-opus would rather cache compressed text
  than hash streams.
- **pbfhogg's library readers.** Every Opus hunter and codex-engine reject the
  library as a decoder, because the crate links no pbfhogg and a shared
  decoder bug would hide. codex-orchestration and codex-heavy cite
  `ElementReader` for pbfhogg-native observations only.

Payoff: heavy-opus expects about 2x on the heavy checks from the local
removals alone and 3-5x overall. other-opus expects 4-8x on getid-removeid and
derive-changes. engine-opus says that if decode and compare are at least half
the run, they shrink by 3-4x. Every redesign also removes tens of GB of scratch
writes per run, a recorded wall-time hazard on these drives.

Risks:

- One shared decoding feeds many checks.
- Per-blob decode equivalence under a synthetic header needs its own control.
- Header-dependent decoding.
- Specific strictness diagnostics and byte-identical listings must survive.
- The storage budget on germany.
- Hash-equality trust.
- Streaming loses the "OPL pair kept on error" property; re-decode on the
  failure path.
- CPU oversubscription from several osmium pools (`OSMIUM_POOL_THREADS`).
- Lifecycle concurrency (launch groups settle at a barrier; see
  reference/verify.md "Processes").
- An extra FULL decode for files only ever compared under CONTENT.
- renumber's attribution needs paired events even for equal records, and
  degrade needs ordered removal events, so the merge must be exposed, not only
  its verdict (codex-engine, codex-heavy).

Kind: high-conviction rewrite (all eight).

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

## PERF-070 - degrade and repack still decode and merge on cold runs

Reported by: heavy-opus, heavy-codex, engine-codex. Narrowed 2026-11-22.

Landed: every warm case, drop and unsort included, is decided from the
output's stored summary against a stream predicted from the expected file
(reference/verify.md "Decoding summaries"); warm denmark degrade 1m55s to
1m13-1m17s (reference/performance/verifier.md). Since 2026-11-26 the
warm drop case inflates once, `partition` reads once and reuses grouped
input, the stripped expected file is built once per run, and the layout
predictors walk the claims once (warm denmark degrade 56.4 s to 41 s,
repack 32.5 s to 22.2 s).

Residue:

- A cold whole-stream equality case now decides from the summary scan
  (cold repack 54.8 s to 48.4 s), but cold drop and unsort cases still
  merge, since their judges need the removal or swap listing; cold degrade
  stays at about 71 s, 27.8 s of it osmium `cat`. Streaming that decode
  is PERF-064.

## PERF-076 - diff and derive-changes prepare each input pair repeatedly

Reported by: other-codex, other-opus, orchestration-codex, engine-codex.

On the verifier side, the first derive pair checks order, the in-run
store reuses decodes while its budget permits, and the four ordinary
roundtrip pairs can be decided from equal strict summaries. The two
derives run in a launch group. The recorded warm Denmark wall was
dominated by the unindexed derive. See
[verifier performance](../reference/performance/verifier.md#diff---format-osc-both-derives-in-one-launch-group).

The cold Denmark run on bygg at `6ad04cc0` spent 11.8 s in four
roundtrip merges, reading 28.83 GB across 14.42 GB of unique OPL.
Warm summaries settled all four pairs. Defer the four-way walk until it
can admit all live files and preserve each pair's order verdict, cursor
errors and listing. At larger scale, price whether idle eviction
requires another decode before choosing that admission shape.
[Cold and warm measurements](../reference/performance/verifier.md#cold-derive-and-text-comparison).

On the production side, both unindexed inputs now decode and validate in
parallel ahead of the single merge. The pair workers release oversized
string-table and group scratch after a block. The shared
`pipeline_decode_tasks` metric counts dispatched work, so use actual
decompression observations when comparing reader paths. The Germany OSC
node phase remains bound by the merge at about 1.4 cores. [Germany
measurements](../reference/performance/diff.md#parallel-decode-for-unindexed-diff-and-derive-bygg-2026-11-28-against-d5dd14b0).

On bygg at `29ff24a1`, `88b2be10` stopped after the raw Germany OSC node
phase at 49.930 s and 1.4 cores. A full compressed `OSMData` body census
found no cross-file byte matches across 125,341 bodies. Close that shortcut
for this pair. First comparison-unit slice: plan validated node ranges
on the paired feed only, close a unit beyond the entire boundary ID
cluster of both sources, charge retained decoded bytes and emit the ordered
OSC fragments through the existing sink. Keep the serial refusal positions
and independent serializer verdicts. [Phase split and census](../reference/performance/diff.md#unindexed-osc-node-merge-at-head-bygg-2026-11-29-29ff24a1).

Redesigns:

- Production side (other-codex): plan comparison work from actual payload
  key ranges. Compare byte-identical ranges once validated and counted,
  and merge divergent ranges by key. Preserve duplicate clusters at range
  boundaries and keep each serializer's comparison independent.

Risks: buffering large divergent ranges; duplicates at range boundaries.

Kind: high-conviction rewrite (other-codex).

## PERF-079 - merge-changes and the OSC listing path sort pointers into text

Reported by: engine-codex, heavy-codex, heavy-opus, engine-opus.

Mechanism: the OSC path reads each file twice, joins the XML metadata scan to
osmium's OPL by position, and writes an escaped listing. merge-changes then
concatenates the listings (again for replay), externally sorts occurrence
descriptors, seeks back into the text one survivor at a time, sorts the
survivors again by action. Germany's eight-diff runs on bygg against
`337f2de9` measured about 16 s in osmium cat, 11.3 s in listing construction
with bulk spans, and 2.9 s in the models. See the
[verifier performance record](../reference/performance/verifier.md#merge-changes-xml-scans-and-parity-bygg-2026-11-28-against-337f2de9).

The fresh Germany HEAD run on bygg (`29ff24a1`,
`1795948992-78-c589a8f44a152372`) passed in 54.1 s, including 16.2 s of
osmium cat. It still refuses the same first replay regression and checks
the permissive body listing independently. The earlier replay model's
1.602 s is about 3% before replacement costs. Defer replay-only reuse.
For the combined pipeline, start with one input decode. Join the strict
XML claims and independent libosmium body records by signed identity and
ordinal, with bounded batches. Require the same identities, exact presence,
delete bodies and first error before reusing occurrence storage or moving
to replay. [HEAD run](../reference/performance/verifier.md#eight-diff-verifier-at-head-bygg-2026-11-29-29ff24a1).

Redesigns:

- engine-codex and heavy-codex: one decompressed XML stream feeds the strict
  scan and osmium's body decoder, joined by occurrence. Fold histories by
  signed identity, keeping the first claim, high water mark, first regression
  and winner. Emit the survivors as three already-ordered action streams with
  no second sort. Replay reuses the occurrence storage.
- A normalized serial simplify comparison would need to prove the same
  listing equality as the existing independent judge, including metadata
  and delete bodies. The Germany inputs produce different XML section
  boundaries under auto and jobs=1. Both workers must name the first
  regression on refusal.
- Group across modes with bounded producer and scratch admission and hold
  the current verdict order. Ignoring contention, overlapping all pbfhogg
  producers in each real case could save about 7 s total on the measured
  workload on bygg against `337f2de9`.

Risks: occurrence order, delete bodies, absent versus empty attributes, the
mixed-timestamp condition, exact decompressed parity in default mode.

Kind: rewrite and bounded orchestration for large OSC inputs.

## PERF-081 - Ordered tags-filter replay on large change listings

Reported by: other-codex, other-opus.

On bygg at `1462b002`, Germany daily OSC 4705 spent 18 to 20 ms
per expected replay in a 1.9 s check. Revisit shared replay only on a
change listing where repeated scanning and parsing alone are material.
Each expression still needs its own match decisions, input order and
delete bodies. The Denmark PBF subset trial is saved in
`stashed-perf-081-tags-filter-reference-subsets.patch`.
[Verifier measurements](../reference/performance/verifier.md#tags-filter-reference-subsets-bygg-2026-11-29-1462b002).

Kind: medium.

## PERF-088 - Single buffered writer still has a writeback tail on ext4

Reported by: the daily apply range timing follow-up.

On bygg at `1c39f5c9`, the staged writer's truncating reopen triggered
ext4's delayed allocation on close. Germany daily apply and indexed cat
spent 524 ms and 642 ms respectively inside the writer descriptor close.
The parallel writer trial opened the empty stage without truncating it.
It moved about 0.5 s from writer flush to the existing publication sync
and saved 0.6% and 1.4% wall on daily Germany apply.
[Syscalls, filesystem probe and matched cells](../reference/performance/write-pipeline.md#ext4-delayed-allocation-at-writer-close-bygg-2026-11-29-1c39f5c9).

The staged parallel writer now submits completed ranges through a
bounded helper. It cut daily Germany apply wall 13.0% in both pairs on
bygg against `0111fd6f`. Direct submissions from the dispatcher consumed
over 0.8 s there and left the second wall gain within noise.
[Streaming writeback measurements](../reference/performance/write-pipeline.md#staged-parallel-writeback-during-streaming-bygg-2026-11-29-against-0111fd6f).

The single buffered writer remains open. Start with indexed Germany
`copy-pbf`, whose buffered close spent 642 ms on bygg at `1c39f5c9`.
Price a completed byte prefix after buffer drains and raw splices.
Keep the same publication sync and compare the combined close and sync
with streaming stalls and sampled dirty bytes.
