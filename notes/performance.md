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
apply-changes, splitting remains open for sparse updates that leave a long
untouched run and have a measured copy skew on the critical path. The io_uring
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

Geocode now scopes validation in passes 1, 1.5 and 2. Together with the
faster build smoke test, this cut planet build wall time by about 16 %
on bygg against HEAD `63e4e397`. See the
[geocode measurements](../reference/performance/geocode.md).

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
ID checks, reference checks, inspect tagged-node
count, extended inspect metadata, location checking's separate raw scanners,
geocode pass 2 dense address extraction, diff element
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
typed members; numeric tag pairs; timestamp and visibility; selected address
keys; selection plus retained wire fields). Separate required validation from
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
`Info` / `DenseInfo` fields. For multi-region extract, encode each distinct
selection once and share its frame.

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

## PERF-014 - Intra-blob unsort encoding and repack grow string interning

Reported by: copy, decode, encoding.

`--unsort-intra` sends selected records to a central builder. Its first two
same-kind ID runs determine the splice, and the remaining input-blob
boundaries give cuts for worker encoding. Measure intra-blob unsort with
its own bench selector before pricing that change. The historical
Germany slowdown and planet run stopped after 12 minutes were for
cross-blob unsort. The later Germany cross-blob encoder changes have
their own [measurement record](../reference/performance/repack-degrade.md#cross-blob-unsort-encoder-batches-bygg-2026-11-28-against-c9ff3a2d).

Repack grow profiles on Denmark `1k` at `c9ff3a2d` on bygg isolate material
destination interning (about 2.1 summed worker-seconds in 7.53 s of slice
encoding). Source string lookup is near the timer floor. Defer a SID-based
translation until tags, metadata users and relation roles can carry source
SIDs to the builder. Scope each translation to the source dictionary and
current output dictionary. [Repack grow string costs](../reference/performance/repack-degrade.md#repack-grow-string-costs-bygg-2026-11-28-c9ff3a2d).

## PERF-015 - Sort and blob merge serialize each overlap component on one worker

Reported by: sort, merge, encoding, copy.

Mechanism: the planner groups intersecting blob ranges into connected
components and `write_plan` gives each to one `Sweep::run`, which reads,
decompresses, keeps the cursor heap, resolves duplicates, encodes and
compresses on its worker. Parallelism is only between components. Scrambled
input or two files with different blob boundaries chain into one component
covering a whole kind. There is no external spill: cursor demotion only turns
mostly consumed cursors into owned tails, the same-ID group is accumulated
whole, so dense live overlap is unbounded. Unindexed or untrusted input is
decompressed in pass 1 to establish ranges and order, discarded, then reread;
mixed-kind frames can be decoded per kind. A single internally ordered blob
with two far apart IDs connects a long section and forces all of it through
decode and re-encode.

Redesign (sort): one adaptive engine - trusted ordered extents stay compressed;
small disorder is repaired in bounded memory; large disorder forms bounded
sorted runs (compact arenas and columns, small key-and-offset records, spill
when the budget fills) merged in parallel over disjoint key ranges with bounded
fan-in and skew splitting; the pass-1 scan produces the run representation;
the merge frontier supports whole-blob transfer when a blob's full range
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

Status: the sort half is stashed against `5a8af88b`. Large overlap components
above `SORT_RANGE_MIN_RECORDS` (1 million records in the patch tested on bygg)
decode once, spill packed records and merge disjoint key ranges in parallel.
On bygg, the Denmark `unsorted` A/B cells on `5a8af88b` and the patched B cells
for Denmark `unsorted-intra` and planet `history2` raw with `--force-sort`
emitted neither range span. No component crossed the threshold. The walls
and run IDs are in [sort performance](../reference/performance/sort.md#parallel-key-ranges-for-large-sort-overlap-components-stashed).
None of those workloads exercised the prototype. Before timing a new
fixture, verify its canonical output independently. The historical planet
`8k` repack had seven relation-order violations and its current order is
unverified. See the [command defect ledger](bugs-commands.md#cmd-091---the-planet-8k-snapshot-had-relations-out-of-id-order-after-repack).
The blob-merge redesign remains open.

To resurface, create a bench input whose disorder forms a large overlap
component, such as an element-level shuffle across the whole file. No such
bench input exists yet. Apply
[notes/stashed-perf-015-sort-parallel-key-ranges.patch](stashed-perf-015-sort-parallel-key-ranges.patch)
against `5a8af88b` and confirm both `SORT_RANGE_PREPARE` and `SORT_RANGE_MERGE`
spans before comparing walls. The patch carries `blob_merge.rs`, `sweep.rs`,
`sweep/ranges.rs` and `sweep/ranges/`, `sort/mod.rs`, `tests/merge_pbf.rs`,
and the `SORT_RANGE_MIN_RECORDS`, `SORT_RANGE_TARGET_RECORDS` and
`SORT_RANGE_TARGET_BYTES` tunables.

## PERF-016 - Broader raw passthrough for cat --dedupe

Reported by: copy, merge.

Passthrough currently covers isolated raw dense-node frames with strictly
ordered unique IDs, no tags or metadata, and framing equal to the sweep's.
Those frames are rare in real files. Extending passthrough requires proving
that the retained records and framing match the sweep's output. Indexdata
alone cannot prove uniqueness. See the
[self-dedupe measurements](../reference/performance/cat.md).

## PERF-019 - Node-frame reuse beyond indexed bbox plans

Reported by: spatial, framing.

Retained frames cover indexed single-region smart and complete-ways and
multi-region plans of up to 64 bounding boxes. Multi-region reuse admits
the blob's whole output under shared work and byte budgets and requires
its isolated extent clear of possible completion IDs across all regions.
The remaining multi-region shapes are polygon plans, plans over 64
regions, and reusing a destination's frame when another destination still
requires a decode. Unindexed reuse requires establishing isolation
against every observed node extent before retaining a frame. Germany raw
is registered. The `region-extract` bench still needs a switch to forward
`--force` for the complete-ways or smart arm. [Indexed
multi-region measurements](../reference/performance/multi-extract.md#node-frame-reuse-in-five-indexed-bbox-extracts-bygg-2026-11-28-against-a7296cf0).

## PERF-020 - Polygon extract measurement and coordinate-column classification

Reported by: spatial.

Real-data polygon verification passed for extract and multi-extract on
Denmark and Germany at `d5074628` on bygg. The Planet comparison on bygg
between `8fa7af9e` and `d64b3548` was neutral for `berlin-concave`.
See `reference/performance/extract.md` for the results.

Measure subdivision on a complex administrative boundary polygon with
thousands of segments and on a multi-extract workload with many regions.

Multi-region subdivision already handles polygon membership. Its
classifier accepts coordinate columns on bbox-only runs. When a polygon
is present, the current multi-region dispatch still feeds it through
element iteration. Audit single-region and fallback paths separately.
Price coordinate decoding and edge tests before extending a column path,
and preserve exact membership near edges and holes.

## PERF-021 - Multi-extract writes all destinations from one consumer

Reported by: spatial, pipeline, output.

Mechanism: `write_regions` drains every destination serially from one
aggregate result through synchronous writers; one slow destination stalls
others; admission credit covers an input blob's whole fan-out. `MultiLocal`
flushes every region's builder at each input-block boundary, making small
blocks for sparse matches. The multi-region complete-ways and smart engine
(`extract/multi_dep.rs` `write_pass`) has the same shape: its ordered-pool
consumer writes every region's frames for a blob through each region's
synchronous writer in turn (found by the 2026-11-26 spar accounting).

Redesign: per-destination ordered frontiers and write queues under one shared
byte budget and one shared output scheduler (not a full pool per region); pack
output across input blocks.

Payoff: removes artificial coupling between unrelated files and poor
compression from tiny blocks.

Risks: aggregate budget fairness.

Kind: high conviction (as part of PERF-011); local change (output).

Measurement on bygg: planet `region-extract --mode multi` with five simple
strips was about 2 % faster (noise), and one `--strategy complete` pair
was about 4 % faster, comparing the working tree on `b4e65632` with HEAD
`b4e65632`. The prototype did not land. The gains on this workload did
not justify changing rebuilt block boundaries. A retry needs a slow or
skewed destination workload, such as many regions with one huge region.
No registered bench has that shape. See the [multi-extract measurements](../reference/performance/extract.md#multi-extract-destination-queues-and-tail-packing-bygg-b4e65632).

To resurface: the code is in
`notes/stashed-perf-021-multi-extract-destination-queues.patch` (made against
`b4e65632` on bygg). It edits `extract/multi.rs`, `extract/multi_fused.rs`
and `extract/multi_dep.rs` and adds `extract/multi_output.rs`. Restore
`mod multi_output;` in `extract/mod.rs`, which the saved patch omits.
Restore the tunables used by the measured prototype in `tunables.rs`:
`EXTRACT_MULTI_OUTPUT_BYTES = 64 MiB`, `EXTRACT_MULTI_OUTPUT_WORKERS = 4`
and `EXTRACT_MULTI_PACK_BYTES = 256 KiB`.

## PERF-023 - Export should consume the ALTW join directly

Reported by: spatial.

Mechanism: export requires inline way locations and currently does no lookup;
producing an ALTW PBF first pays delta encoding, compression, intermediate I/O,
decompression and decoding to cross a command boundary. Extract of a located
input now keeps the locations, so extract followed by export works, but still
pays that boundary twice.

Redesign: put the export sink right after coordinate resolution - sparse
exposes the completed coordinate store to geometry workers, external delivers
per-way coordinate spans before PBF field conversion; filter before join
requests; include member ways needed for relation geometry; a future GeoParquet
writer builds geometry and property columns on the same workers with parallel
row groups and an ordered assembler, not via GeoJSON.

Risks: the join seam must expose missing-coordinate status and positional
association with refs; ALTW's output policy must not silently become export's
invalid-geometry policy.

Kind: architectural direction.

## PERF-025 - Sparse ID insertion outside the bounded reservation

Reported by: indexdata, altw-sparse, tags, check.

Under `--inject-prepass` the reservation factor is halved across both
sets, so a dense extract can spill the top chunks to the serial union.
In the Japan observation 97 M of 323 M refs spilled, with 617 ms in
serial union. Raising the bound trades memory for time. Partitioned
owners remain a separate option for sparse-ID inputs where parallel
insertion needs occupancy-driven chunks.

## PERF-028 - ALTW routing models only sparse's page-cache store

Reported by: altw-sparse.

Sparse already skips reference collection when its all-node store fits.
Germany peak anonymous memory rose from 3.36 GB at HEAD `31d469b5` to
7.27 GB on the working tree on `31d469b5`, on bygg. See
[the sparse all-node measurement](../reference/performance/add-locations-to-ways.md#sparse-all-node-store-skips-reference-collection-when-it-fits-bygg).

Auto's initial estimate charges the sparse file-backed store (8 bytes
per indexed node on files with ways) against available memory less a
fixed 3 GiB anonymous allowance. At initial routing the budget models
neither backend's
input-dependent anonymous memory. External grows with reference
occurrences per bucket at capped concurrency. Reference-selected sparse
can grow with the number and shape of occupied ID chunks. The sparse
recheck charges negative ID sets, and the eager all-node route has a
different footprint. See the [auto routing contract](../reference/pipeline.md#add-locations-to-ways).

Redesign: account for each regime's anonymous memory in routing, including
the resident all-node store and the reference-selected sparse path. Near the
boundary or with skewed input, consider resident partitions plus a bounded
spill join publishing into one ordered assembly. Sparse and external converge
in lifecycle and assembly, keeping different physical joins.

Risks: the hybrid is medium-confidence (duplicates, skew, scratch lifetime,
backpressure, keeping resident and spilled results in sync); choosing resident
versus bounded correctly is higher confidence.

Kind: high conviction (routing); medium (hybrid).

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
implicit queue. Payload format, even if the split stays: per-way entries that
are complete appendable PBF fields (9 packed lat deltas, 10 packed lon deltas,
20 optional pin bitmap), so stage 4 appends one range per way and computes
enclosing lengths directly into the block. Redesign (encoding): stage 3 emits
per-way lat and lon spans with lengths and optional field headers.

Payoff: removes a materialization, billions of varint checks and several copies;
highest-conviction change in the external scope.

Risks: byte-bounded admission across coordinates, decompressed input,
assembled blocks and compression queues; ordering behind a slow early group;
stale-location stripping, pin semantics, framing checks, publication; straddler
assembly and way alignment.

Kind: high-conviction architectural change.

The packed per-way payload variant remains stashed and uncommitted. On bygg
against HEAD `d64b3548`, the working tree on `d64b3548` showed no consistent
effect on the streaming span, and drive-state drift dominated planet wall
time. The worst-case precheck rose from about 267 GB to 348 GB, with about
5 GB of expected actual payload growth. A new matched suite needs equal
predecessor workloads and a fresh trim at its start. See the
[external payload measurements](../reference/performance/add-locations-to-ways.md#external-packed-per-way-payloads-inconclusive-bygg-baseline-d64b3548)
for the cells and verification results.

To resurface: the code is in `notes/stashed-perf-031-external-altw-payload.patch`
(made against `d64b3548`; it touches `altw/external/` coord_payloads, space,
stage3 and stage4, plus the id_signs inventory count) and, on bygg only, in
the git stash named "PERF-031 external ALTW payload experiment, inconclusive
on planet". The saved bundle includes an older version of the chunked slot
reader. The current reader was measured and kept separately.
[Stage 3 measurements](../reference/performance/add-locations-to-ways.md#stage-3-slot-bucket-input-memory-bygg-2026-11-29-4f9b49cf).

## PERF-032 - External ALTW private extents and stage 2 scratch writeback

Reported by: altw-external, pipeline.

Mechanism: stage 1 opens 256 buffered shard files per worker, so CPU
parallelism is capped by descriptor allowance and buffers scale workers x
buckets; stage 2 has one shared writer per bucket, flushing under a mutex that
can be held across a file write; `finish` serially flushes, `sync_data`s and
evicts every bucket before stage 3. Stage 1 copies each way's refs into a
blob-wide `blob_node_ids` vector and walks it again.

Redesign (altw-external): one or a few append-only private scratch files per
producer, large framed extents and a partition directory; readers `pread`
committed extents; publish completion per output group from the request
manifest so assembly starts when its contributors finish, without a global
sync-and-evict; cache management follows extent lifetime; intermediate files
need no durability. Emit fragments from the scanner callback with a blob-local
slot counter. Redesign (pipeline): a bounded descriptor cache over private
shard files to decouple CPU concurrency from open files (conditional value on
descriptor-constrained hosts). Keep the stage 1 extents producer-private.
The stage 2 slot writer and writeback barrier are a separate measurement.

Payoff: removes descriptor-bound utilization, append serialization and a forced
storage barrier.

Risks: poorly sized extents fragment reads; publication, short transfers,
cancellation, errors; a single shared arena reintroduces contention; an output
group may depend on nearly every partition.

Kind: high-conviction (altw-external).

## PERF-033 - Independently admitted external ALTW node encoding

Reported by: altw-external.

Stage 4 rereads retained node blobs for output after stage 2 has joined
coordinates. Price its node rereads and rebuild work separately from way
compression. If they bound stage 4, consider an independent encoder with
its own admission and ordering, fed from leased node work. Keep output
ownership unambiguous at partition boundaries and bound the work waiting
behind an early blob. Treat keep-untagged passthrough separately.

## PERF-034 - apply-changes location mode decodes every node blob and forces a whole-way refresh scan

Reported by: apply-locations, apply-core.

Mechanism: scanner routing (`scanner.rs`) forces every node blob through
decompression in location mode; each node is coordinate-decoded and checked
against `needed_set`, then the blob is fully parsed and classified, even when no
OSC way needs a base coordinate. `NodeLocationIndex` builds needed IDs in sorted
order and keeps them as a hash set, so the scanner cannot exclude node ranges.
Coordinates move through a local hash map, a worker slot map and a merged map;
`add_osc_way` collects refs and coordinates into fresh vectors. Any node
upsert enables `refresh_ways`, sending every indexed way blob through
decompression and probing; the blocked Bloom filter makes misses cheaper but
not the population-wide work. Way indexdata describes way IDs, not referenced
node IDs.

Redesign: give each distinct requested node an ordinal and each OSC-way ref a
slot; intersect sorted requests with node-blob ranges; decode a node blob only
if actual node changes or coordinate requests intersect it, resolving its
request slice during the core merge traversal into an ordinal array with
presence; OSC ways consume slots as prepared location payloads. For the
whole-way search, maintain a compressed exact reverse index from node IDs to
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

The selective node-blob decode experiment is stashed and uncommitted.
It decoded a blob only when a node change or coordinate request intersected
its range. On bygg, HEAD `c0ec89ca` ran in 4m22s (`50507100`) and 4m21s
(`05c983ef`). The prototype on `c0ec89ca` ran in 4m20s (`7c9e0669`) and
4m17s (`cba32b06`). The result is neutral. A daily planet OSC touches almost
every node blob for coordinates. A retry needs a small or geographically
concentrated change workload, which no bench currently registers, and a
decision on the relaxed refusals for malformed contents in skipped blobs.

To resurface: the code is in
`notes/stashed-perf-034-apply-requested-node-join.patch` (made against
`c0ec89ca`; it touches `apply_changes/` and `crates/lib/tests/fault_apply_changes.rs`)
and, on bygg only, in the git stash named "PERF-034 apply-changes -l
requested-node join, neutral on planet daily OSC". It carries a fix worth
keeping in mind for any retry: requests sort zero, then negatives by
magnitude, then positives, while blob index ranges are numeric, so a naive
range intersection admits negative requests outside the blob. Preserve
the signed-range fix in the prototype during any revival.
See the [apply-changes performance record](../reference/performance/apply-changes.md).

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

## PERF-050 - Renumber rewrite costs and sparse ALTW rank layout

Reported by: sort.

Pass 1 and stage 2d already run at host width with a shared way set.
See the [host-width measurements](../reference/performance/renumber.md#host-sized-rewrite-stages-planet-baseline-c73f2a73-bygg-2026-11-26).

Price wire-patch assembly, relation-member lockstep, the sequential
relation-ID collection tail and compact sort keys separately. Preserve
orphan detection and per-kind shift and overflow for missing refs.

Sparse add-locations-to-ways pass 2 (`SparseArrayIndex::get`,
`numeric_rank_if_set` per way ref) shares the `RankedIdSet` layout.
Measure rank CPU with a resident coordinate store separately from page
traffic near the residency boundary. A larger index can evict store
pages. Renumber's lookup trial did not measure this consumer.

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

Redesign: consume resolved way batches and produce spatial fragments
immediately; for bounded memory adapt the external ID-bucket join and slot
reordering, stopping before PBF encoding. Do not materialize an ALTW PBF.

Risks: geocode needs addresses from every node blob; straddling blobs must not
duplicate address extraction; geocode rejects conflicting duplicate
coordinates (sparse does not compare); geocode drops missing coordinates and
tracks interpolation completeness (zero substitution changes results); external
requires sorted indexed input.

Kind: reuse join algorithms; generalize later.

## PERF-057 - Geocode local changes

Reported by: geocode. Narrowed 2026-11-26: format 10 persists the
interpolation prefixes (germany query -12 %), pass 2 classifies address
keys once per string entry, and the CLI answers in ordered parallel
batches (germany CLI call 3.9 s to 1.1 s; reference/performance/
geocode.md).

Residue: fusing dense validation with decode and address extraction is not
done. It needs a validator projection in `read/`, and the build wall did
not move with the per-entry classification alone (germany 6.2 s both
arms), so the payoff is unlikely to be large.

## PERF-059 - Read-side local changes

Reported by: framing, pipeline. Narrowed 2026-11-26 to the two bullets no
measurement covers; both unmeasured.

- Raw (uncompressed) blobs are copied into a mutable `Vec`
  (`decompress_parsed_blob_body`, `decompress_blob_raw` Raw arms) because
  block construction appends its lookup tables to the payload. The
  table-append measurement (`read-pipeline.md`, "Cost of appending the offset
  tables") prices the append, not this copy, so it does not settle it. No
  registered dataset is uncompressed; a measurement first needs one
  (`repack --compression none`, promoted as a snapshot).
- The shared `Mutex` `DecompressPool` takes its lock on checkout and on
  return for every pooled decode, including fused projections that finish
  with the buffer on the worker. The escaping lifetime is real for `Blocks`
  and the owned iterator (the `Bytes` keeps the allocation and the pool's
  permit alive past the worker), not for every projection; a worker-local
  buffer needs a borrowing transform contract first. The 2026-03 pool revert
  (`a6ebbfe5`) was a different pool and gives no number for this one.

## PERF-061 - Copy-shaped local changes

Reported by: copy, osc, merge. Narrowed 2026-11-26: plain cat's unindexed
scan now runs on the frame pool, the dedupe sweep's loser validation stages
no members, and the interner and tags-count kind-filter proposals were declined
at their code sites.
Further narrowed 2026-11-26: forced `degrade --drop-ids` selects in one
`KindIds` pass (denmark forced -20 %, reference/performance/
repack-degrade.md), the OSC writers and the text diff sink no longer
allocate or copy per value or piece (planet diff neutral,
reference/performance/diff.md), and dedupe winners stream relation members
(denmark neutral).

- The serial diff planner reads both payload streams on one thread; the
  denmark common-output record already shows planner and head delays, with no
  evidence it limits planet today.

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
- One decoding per policy. A file compared under two policies decodes
  twice. A general projection from FULL to NO_LOCATIONS or CONTENT needs
  a control that exercises the projected path and a consumer with duplicate
  decodes on its critical path. The located extract listing trial on bygg
  against `b866c948` removed two decodes with wall within noise.
  [Located extract measurements](../reference/performance/verifier.md#located-present-members).
- The budget bounds retained idle bytes, not scratch headroom for the decode
  in flight or for producers. On indexed Germany, multi-extract now removes
  completed sequential decodings at last use. On bygg against `b866c948`
  that reduced peak OPL storage from 16.22 GB to 13.59 GB on the cold
  five-strip and polygon workload. The normal cache hit all 33 comparison
  pairs and needed no OPL scratch. Broader admission needs a workload with
  material headroom pressure after that change. [Measurements](../reference/performance/verifier.md#extract-decoding-lifetimes-and-policies-bygg-2026-11-28-against-b866c948).

Redesigns (as filed, for the residue):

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

Redesigns:

- Production side (other-codex): plan comparison work from actual payload
  key ranges. Compare byte-identical ranges once validated and counted,
  and merge divergent ranges by key. Preserve duplicate clusters at range
  boundaries and keep each serializer's comparison independent.

Risks: buffering large divergent ranges; duplicates at range boundaries.

Kind: high-conviction rewrite (other-codex).

## PERF-077 - The verifier's own frame reader is serial and reopens per blob

Reported by: engine-opus, engine-codex, heavy-opus, heavy-codex,
orchestration-opus.

Narrowed 2026-11-26: `index_truth` reads through one open file and
inflates on a worker pool folding in file order, and header-only walks use
positional reads with `POSIX_FADV_RANDOM` (verifier.md, "Shared expected
file and the pooled frame reader"). Further narrowed 2026-11-26: frame
audits are memoized per file identity within a run and shared by the
header, indexdata, size, layout and unsort checks; dedupe reads IDs and
group shape in one walk with reused buffers.

Residue: codex-engine's reuse of decode results for byte-equal payloads
across related files (an output and its input share most blobs), judging
each occurrence's framing separately. Unmeasured; warm runs no longer
inflate much, so this pays only cold.

Risks: sharing buffers only where both interpretations see the bytes they need;
keep `check --index` and the header-only paths.

Kind: medium local (engine-opus, heavy-opus); high-conviction rewrite
(engine-codex, its second).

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

## PERF-081 - Getparents and tags-filter run separate selections

Reported by: other-codex, other-opus.

Getparents makes separate requests. Its node request depends on the
selected way, and each request has its own add-self semantics. Sharing
the scan would need to preserve both dependencies.

Tags-filter scans separately for each expression, including its OSC
reference cases. A shared scan would need to preserve each expression's
membership, dependency closure and pruning.

Kind: medium.

## PERF-086 - Extract on an indexed history file has no bench input

Reported by: the overlap-component change to sorted simple extract.

Sorted simple extract and multi-extract now read overlapping-range blobs (a
history file's versions straddling a blob cut) as one component task, so an
indexed history input decodes each blob once instead of classifying and
writing per kind. No host registers an indexed history input: bygg's
`planet` snapshot `history2` has `pbf.raw` only, and `region-extract`
defaults to `--variant indexed`. Registering one (a `cat` of history2, then
`pbfhogg-datasets promote --producer cat --as-snapshot`) would let a matched
pair measure the saving and the component-length distribution, including how
often the 8-blob cap sends a kind back to two passes.

Kind: measurement gap; the change is neutral on normal input.

## PERF-088 - Staged buffered output has a writeback tail on ext4

Reported by: the daily apply range timing follow-up.

On bygg at `1c39f5c9`, the staged writer's truncating reopen triggered
ext4's delayed allocation on close. Germany daily apply and indexed cat
spent 524 ms and 642 ms respectively inside the writer descriptor close.
The parallel writer trial opened the empty stage without truncating it.
It moved about 0.5 s from writer flush to the existing publication sync
and saved 0.6% and 1.4% wall on daily Germany apply.
[Syscalls, filesystem probe and matched cells](../reference/performance/write-pipeline.md#ext4-delayed-allocation-at-writer-close-bygg-2026-11-29-1c39f5c9).

The open question is whether bounded writeback during streaming can
overlap more of that device work with rewrite or frame production without
increasing submission stalls. Price the writer close and publication
together, with device writes and dirty-page residency by phase. Keep
the writer's completion checks, the reservation descriptor's pre-install
`fsync`, the rename and the changed-directory syncs.

Kind: writeback overlap, with a measured tail on these buffered workloads.
