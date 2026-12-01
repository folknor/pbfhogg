# Performance work queue for bygg

Triage of the 52 entries at `d5dd14b0`. Rankings weigh wall time or memory saved against effort and confidence. File paths are repo-relative. Measurements are distinguished from estimates. Use the implementation specification contract when taking up an item. [Backlog](../performance.md), [measurement records](../../reference/performance/README.md), [bench registry](../../brokkr.d/benches.toml), [bygg inputs](../../brokkr.d/hosts/bygg.toml), [specification contract](../../reference/technical-implementation-spec.md).

Run one cell at a time. Start with the smallest listed workload that reaches the path. Use matched, interleaved `--iterations 1` cells for a keep decision, with equal predecessor work on scratch-heavy suites. Read span pairs, stalls and peaks as appropriate. Treat changes of 2-3% as noise. Use `brokkr check` and the command-specific gates below for DO items. Record the host, revision, run IDs, phase evidence and verdict in the owning performance record. Before retrying a rejected design, identify the changed premise and get the maintainer's go-ahead.

## DO, in dispatch order

### 1. PERF-041 / PERF-076, bounded parallel decode for unindexed diff and derive

**DONE.** Both inputs decode and validate ahead of the single merge.
On Germany raw snapshots on bygg, text diff and OSC derive took about
35 % less wall time than HEAD `d5dd14b0`. `brokkr check` passed, as did
the Denmark verifier's text and OSC diff checks. [Germany measurements](../../reference/performance/diff.md#parallel-decode-for-unindexed-diff-and-derive-bygg-2026-11-28-against-d5dd14b0).

### 2. PERF-082, reuse field-policies decodes and repeated policy walks

**DECLINED.** HEAD already retained the small decodes, and both versions launched 77 `osmium cat` processes. Reuse reduced OPL merges from 60 to 45 with warm wall time still about 0.25 s. The two whole-input `osmium getid` results used to acquire the slice are cached across runs. [Verifier measurements](../../reference/performance/verifier.md#field-policies-comparison-reuse-bygg-2026-11-28-against-fe9a7199).

### 3. PERF-061, bound plain simplify's output copy

**DONE.** Plain simplify writes the surviving XML through the staged writer's
fixed-size buffer after validation and version-floor reduction. On bygg,
median peak anonymous RSS fell from 14.02 to 8.64 GiB and median wall time
from 4.755 to 3.993 s for the planet week at `fe9a7199` plus the change.
Plain output matched the owned writer byte for byte at 1, 3 and 8 workers.
`brokkr check` and the Denmark indexed verifier at OSC 4705 passed.
[Planet measurements](../../reference/performance/merge-changes.md#plain-simplify-writes-through-a-bounded-buffer-bygg-2026-11-28-against-fe9a7199).

### 4. PERF-065 / PERF-070, prove the summary paths end to end

**DONE.** The cache-backed fixture asserts sort's two-hit and one-hit
equality verdicts and merge diagnostics when only the pbfhogg output
changes. Renumber's two canonical readings accept outputs with different
orphan IDs. Repack and degrade accept matching sequences from stored
summaries, including degrade's drop and swap listings. A stored degrade
output with the swap missing rejects the prediction and reports the
merge's failure. [Verifier summary contract](../../reference/verify.md#decoding-summaries).

## MEASURE-FIRST, in dispatch order

### PERF-087, indexed gzip derive

**CLOSE.** Germany indexed gzip took 6.401 s before `1b3dfe61` and 6.428 s after. The assembly span fell from 157 ms to 128 ms as creates moved into the scan. The old span was 2.5% of wall and device writes within the iteration fell by 86.6 MB. Germany resolved the assembly cost. [Commands and runs](../../reference/performance/diff.md#indexed-gzip-assembly-bygg-2026-11-28-1b3dfe61-against-eecbc773).

### PERF-014, cross-blob unsort and repack grow string translations

**IMPLEMENT, kept cross-blob unsort.** Germany hotpath `5f6d2ce4` showed the central builder starving the writer and backing up the decode workers. Batching full blocks after the splice cut wall from about 67 s to 28 s in both pairs at `c9ff3a2d` and its working tree. Peak anon rose by about 0.25 GiB. `brokkr check` and the Denmark degrade verifier passed. [Commands, runs and phase split](../../reference/performance/repack-degrade.md#cross-blob-unsort-encoder-batches-bygg-2026-11-28-against-c9ff3a2d).

**DEFER, repack grow SID translation.** Denmark `1k` profiles `c8f65d6a` and `5dfeb69b` put destination interning at roughly 2.1 summed worker-seconds within 7.53 s of slice encoding. Source lookup was near the timer floor. Translating frequent tags, users and roles by SID needs a reader and builder handoff across the encoding paths. [Repack grow string costs](../../reference/performance/repack-degrade.md#repack-grow-string-costs-bygg-2026-11-28-c9ff3a2d).

### PERF-046, read each way once or reduce the number of coordinate partitions

**CLOSE, node-backed lookup. DEFER, denser exact representation.** The planet shadow replay at `2b52b8dd` on bygg grouped refs by node blob within each way blob. Even at 12 GiB of decoded coordinates, 96 way blobs incurred 1.04 million modeled misses, including 962,000 repeats, and 1.97 TB of compressed node-body traffic. Germany used one partition. The four-partition planet store needs about 20.5% fewer bytes to drop to three. Block metadata and mismatch bits account for about 10.8%, so a candidate must shrink the coordinate payload. [Commands, runs and cache replay](../../reference/performance/check.md#partition-size-and-node-backed-replay-bygg-2026-11-28-2b52b8dd).

### PERF-019, reuse selected node frames in indexed multi-extract

**IMPLEMENT, kept whole-blob reuse for indexed bbox plans.** The Germany probe at `a7296cf0` on bygg found 48,691 node rereads, 103,087 reusable blob/destination pairs and 85.2 MB of reusable frames. The kept path reused all destinations for 36,939 source blobs. The two matched warm pairs saved 12.7% and 14.1% wall, with peak anonymous memory about 576-583 MiB. `brokkr check` and the Denmark indexed multi-extract verifier passed. [Commands, runs and phase split](../../reference/performance/multi-extract.md#node-frame-reuse-in-five-indexed-bbox-extracts-bygg-2026-11-28-against-a7296cf0).

### PERF-042, tags-count partition owners

**DEFER.** Germany `*=*` ran in 1.481 s at 27.5 scan cores on `c504a940`. The probe measured 3.25 thread-seconds of shard lock wait, up to 116 ms on one worker, and 6.00 CPU-seconds of merge work. The busiest shard received 1.69 times the median updates. Owners need a bounded handoff for borrowed rows, with copying or retained source buffers. [Commands, runs and shard measurements](../../reference/performance/inspect.md#shard-contention-in-inspect-tags-pair-counting-bygg-2026-11-28-c504a940).

### PERF-030, external ALTW request traffic and split buckets

**CLOSE, repeated scans. DEFER, request/reply format and dedupe.** Europe at `678c53a7` and the stored planet run at the `b25180b3` working tree on bygg both scanned 256 populated buckets 256 times. Excess shard reads were zero. A Germany shadow sample at `678c53a7` put framed requests and delta-coded replies at 29.2% fewer scratch bytes. Dictionaries and implicit replies saved a further 5.6% over those frames while adding about 20 ns per occurrence in the in-memory replay. The format needs coordinated writers and readers across the scratch stages. [Commands, runs and byte model](../../reference/performance/add-locations-to-ways.md#external-request-scans-and-fragment-traffic-bygg-2026-11-28-678c53a7).

### PERF-053, boundary admin query fast path

**IMPLEMENT, kept borrowed ring traversal.** Germany ranked admin lookup used 58% of profiled query time. The allocation probe reported 105.5 GB of cumulative ring reconstruction traffic across 400,000 queries. Reading ordinary rings directly from their mapped coordinates cut best timed query latency about 26% in both pairs at `7f1c5c59` and its working tree. `brokkr check` and the Denmark geocode verifier passed. The remaining per-cell edge format depends on a boundary-heavy workload. [Commands, profiles and timing pairs](../../reference/performance/geocode.md#admin-containment-reads-stored-rings-directly-bygg-2026-11-28-against-7f1c5c59).

### PERF-054, Pass 2b string pool clone

**CLOSE.** The indexed Germany clone took 0.704 ms and allocated 11.7 MB on the diagnostic tree at `c504a940`. The clean Pass 2b was 359 ms at 18.3 average cores and peaked at 2.70 GiB anonymous. The clone accounts for about 0.2% of pass time and under 0.5% of that peak. [Commands, runs and clone costs](../../reference/performance/geocode.md#pass-2b-string-pool-clone-bygg-2026-11-28-c504a940).

### PERF-035 / PERF-009, apply scheduler boundary and frame handoff

**CLOSE, node-to-way wait, create scheduling and frame handoff.** On bygg, the full scanner barrier took 226 ms in 185.5 s on the planet working tree at `a01df138`, and about 5 ms in 6.85 s on Germany at `4da96e8f`. Both include required coordinate publication. Both runs emitted zero gap creates. Transition and trailing creates together took under 0.4% of wall, and writer send and credit waits together took under 0.7%. [Commands, runs and phase split](../../reference/performance/apply-changes.md#node-boundary-creates-and-frame-handoff-bygg-2026-11-28).

### PERF-008, apply output sizing by encoded bytes

**DEFER, packed-source compression.** On bygg, Germany at `4da96e8f` made about one framing call per rewritten source blob, compared with roughly 33 on the historical planet run. Non-compression framing took 0.22% of codec time on both. The remaining opportunity is to prove a codec-time or output-byte reduction on packed sources and revisit the documented 8,000-element cut with size-limit and overflow recovery coverage. [Commands, runs and phase split](../../reference/performance/apply-changes.md#encoded-byte-cuts-bygg-2026-11-28-4da96e8f).

### PERF-041, indexed changed OSC full-element reads

**IMPLEMENT, kept shared new-side payload.** The Germany probe at `40b18036` on bygg attributed 10.29 worker-seconds and 10.45 GB of cloned payload to 61,894 full builds. Reusing accepted bytes and offsets cut wall 4.4% and 6.2% in matched pairs. Clipped prefixes were 0.06% of skipped node rows, so the remaining dense replay work is scoped to gaps between requests. `brokkr check` and the Denmark indexed OSC verifier passed. [Commands, runs and phase split](../../reference/performance/diff.md#full-element-reads-for-indexed-osc-bygg-2026-11-28-against-40b18036).

### PERF-067, reference cache eviction by recompute cost

**DEFER.** On bygg at `2c5dfc74`, Germany run `1795897446-92-0d879d8cf0eedd7a` touched 68.30 GB and displaced 17 Denmark keys totaling 6.61 GB. Denmark's warm baseline and two returns were 3m30s, 4m29s and 3m25s. The first return spent 65.18 s rebuilding exactly those keys. Recency replay reproduced all five retention sets. Access-aged cost density saved 31.4 s of priced first-return work in replay, while the GreedyDual-Size bootstrap lost warm hits and wall-clock decay depended on the half-life. A cost-complete repeat trace and a durable way to age entries by accesses remain open. [Runs, key sizes, and replay](../../reference/performance/verifier.md#cross-dataset-reference-cache-retention-bygg-2026-11-28-2c5dfc74).

### PERF-065 / PERF-076, verifier cold and one-hit comparisons

**CLOSE, strict one-hit savings.** On indexed Denmark on bygg at `6ad04cc0`, the existing path took 6.2 s in both runs against 8.7 and 8.5 s for the forced pair. Only the pbfhogg output's generator changed, and the probe asserted exactly one reference hit. The fast path decoded and read one 5.73 GB OPL stream.

**IMPLEMENT, kept renumber one-hit reading.** Interleaved pairs at `6ad04cc0` on bygg took 14.3 to 8.3 s and 14.2 to 8.6 s on indexed Denmark. The kept path decodes and reads only the changed output, verifies its strict canonical reading under the planned tool binding and publishes it on a match. The fixture asserts one decode, the subsequent two-hit decision and the paired diagnostic on mismatch.

**DEFER, cold multi-way derive walk. CLOSE, measured daily text listing.** At `6ad04cc0` on bygg, cold OSC spent 11.8 s merging 28.83 GB across 14.42 GB of unique OPL. The 9.1 s warm run took the summary shortcut for all four pairs. Neither run entered the omission model. A multi-way design still needs bounded admission and independent pair diagnostics. The cold text judge took 12 ms with a 1.92 MB oracle listing in a 17.9 s run. [Runs and phase timings](../../reference/performance/verifier.md#one-hit-summaries-and-cold-diff-comparisons-bygg-2026-11-28-against-6ad04cc0).

### PERF-076, local verbose verifier renderer

**CLOSE.** In the indexed Denmark probe `1795903006-132-e9f278c860932c99` at `4d840380` on bygg, refs and members detail took 3.32 ms, tag detail took 1.20 ms including 0.60 ms for keyed rendering, and parsing those fields took 2.46 ms. The whole listing judge took 13.62 ms in a 17.9 s check. Comments at the detail and parser record the workload bound. [Run and phase split](../../reference/performance/verifier.md#verbose-text-listing-judge-bygg-2026-11-28-4d840380).

### PERF-079, verifier OSC comparison and scan

**IMPLEMENT, kept bulk XML spans.** Interleaved Germany eight-diff runs on bygg against `337f2de9` took 59.3 to 54.2 s and 59.6 to 54.0 s with fresh references. Listing construction dropped from 16.7-16.8 to 11.3 s. All 49 retained listings matched across the second pair. The regression test covers quote delimiters, raw `<` refusal and split UTF-8. It passed along with `brokkr check` and the final Germany rerun `1795903989-132-dae263ea08e5c36a` at 53.6 s.

**CLOSE, fixture model reuse, in-place UTF-8 validation, direct simplify byte parity and within-mode producer overlap.** The two sets of fixture models cost under 0.14 ms together, UTF-8 validation took 82 ms, and overlapping only each auto/jobs=1 pair has a ceiling of 1.16 s. Successful simplify outputs both matched the model and differed in decompressed bytes. Source comments preserve the reasoning and the first-regression witness.

**DEFER, normalized simplify parity and bounded across-mode producer overlap.** The latter has an ideal ceiling of about 7 s across both real cases. The backlog retains the required proof and admission bounds. [Runs and phase split](../../reference/performance/verifier.md#merge-changes-xml-scans-and-parity-bygg-2026-11-28-against-337f2de9).

### PERF-080, verifier multi-extract retention and located present members

**IMPLEMENT, remove completed sequential decodings.** On bygg against `b866c948`, indexed Germany with five strips and the Berlin polygon peaked at 16.22 GB of OPL. Returning completed strips to the idle LRU lowered the peak to 15.91 GB. Removing them at last use lowered it to 13.59 GB, with 15 reuse hits, 51 decodes and identical 76 s rounded wall. The 59.1 s normal-cache run made no decodings. The retirement test covers alias registrations, pins and kept failure evidence.

**CLOSE, present-member projection.** On bygg against `b866c948`, two independent no-locations decodes spent 417 ms of the 21.0 s cold located Denmark run. The warm projection cut two decodes, with 4.5 to 4.4 s and 4.5 to 4.5 s in matched pairs and ten byte-identical listings per pair. The required complete_ways decodes share those warm launch groups. Keep the independent decode. [Saved patch](../stashed-perf-080-extract-present-members-projection.patch).

**FIXED, relation-count diagnostic.** It now names the complete_ways OPL comparison. [Runs, phase timings and retention replay](../../reference/performance/verifier.md#extract-decoding-lifetimes-and-policies-bygg-2026-11-28-against-b866c948).

`brokkr check` and the final Germany and Denmark verifier reruns passed with the probes removed.

### PERF-006, remaining scoped validation and small residue

- **CLOSE, relation closure. IMPLEMENT, kept member-way projection.** In the indexed Germany route-master probe at `0ab584e8` on bygg, skipping unused validation saved 47 ms summed across closure workers and 1.94 s across member-way workers. The member-way scan now records selected ref spans during scoped validation and reuses them. In two matched pairs the scan was 20-21% faster and command wall fell 4.2% in both. `brokkr check` and the Denmark indexed tags-filter verifier passed. [Commands, runs and phase split](../../reference/performance/tags-filter.md#validation-in-indexed-relation-dependency-scans-bygg-2026-11-28-against-0ab584e8).
- **CLOSE, offset tables for no matches. IMPLEMENT, stashed dense ID early exit.** In the indexed Germany `w/highway=primary --remove-tags` probe at `74eafb5a` on bygg, 3,679 of 62,350 table builds produced no output and their appends cost 2.54 ms across workers. The dense search made 302 million extra probes in 1.94 worker-seconds. The early exit saved 3.3% and 0.7% wall in two matched pairs, within noise. `brokkr check` and the Denmark indexed tags-filter verifier passed on the trial. [Commands and runs](../../reference/performance/tags-filter.md#offset-tables-and-stripped-dense-tags-in-pass-2-bygg-2026-11-28-against-74eafb5a). Commit `e7499cb7` landed the early exit and removed the patch.
- **MEASURE-FIRST, rejected dense values in single-pass tags-filter.** `brokkr bench --iterations 1 --hotpath tag-select --dataset germany --input indexed --filter 'n/amenity=school' --omit-referenced yes`. Price coordinate/metadata advancement after blob pruning, keeping the dense delta replay and retained-row validation costs in scope. Broad projection evidence came from the two-pass route and cannot price this one. Touch `crates/lib/src/commands/tags_filter/{mod,classify}.rs` and the dense reader in `crates/lib/src/read/elements.rs`.
- **MEASURE-FIRST, extract group framing reuse.** `brokkr bench --iterations 1 --hotpath region-extract --dataset germany --variant indexed --mode single --strategy complete`. Compare the cost of rebuilding group framing against retained layout bytes and the second-pass inflates still present after node-frame reuse. Files include `crates/lib/src/commands/extract/{mod,node_frames,common}.rs` and `crates/lib/src/read/block.rs`. [Scoped extract record](../../reference/performance/extract.md).

### PERF-003 / PERF-012, existing copy paths and writer limits

- **CLOSE, local degrade frame copy and plain raw cat reframe.** On bygg at
  `e3646ded`, Germany indexed degrade spent 335 ms reading bodies and 292 ms
  reframing. Reading straight into the final frame saved 0.5% and 10.8% wall in
  matched pairs. The trial passed `brokkr check` and the Denmark verifier, then
  was stashed. The final writer flush still took about 0.74 s. On Germany raw
  cat, reframing was about 1.2% of measured worker time across inflation, index
  scan and reframe in both cold and warm cells.
  [Degrade measurements](../../reference/performance/repack-degrade.md#header-only-degrade-frame-assembly-bygg-2026-11-28-against-e3646ded),
  [Cat measurements](../../reference/performance/cat.md#raw-cat-reframe-cost-bygg-2026-11-28-e3646ded).
- **CLOSE, long unchanged copies in daily apply.** On bygg at `3c2b3ce7`,
  indexed Germany OSC 4705 submitted 7,375 ranges totaling 3.16 GB. The
  largest was 5.08 MB, took under 12 ms and overlapped work on all 15 peer
  writers. The last range finished 16-17 ms before dispatch ended. Closing
  the output descriptor took 532 ms after the pool joined. Sparse updates
  with long ranges remain open under the extent design.
  [Apply measurements](../../reference/performance/apply-changes.md#unchanged-range-dispatch-bygg-2026-11-29-3c2b3ce7).
- **CLOSE, ordered ALTW passthrough reads with untagged nodes kept.** On
  bygg at `e08d4f00`, indexed Germany external spent 307 ms on allocation
  and ordered reads of unchanged frames, 2.3% of wall. Summing rounded
  per-frame milliseconds hid this cost. Sparse already forwards node
  frames from its coordinate scan and spent 17 ms separately reading
  relation frames.
  [ALTW measurements](../../reference/performance/add-locations-to-ways.md#ordered-passthrough-with-untagged-nodes-kept-bygg-2026-11-29-e08d4f00).
- **CLOSE, blob-merge reframe ownership.** On bygg at `8c5100a1`,
  indexed Germany self-dedupe reached zero reframed passthroughs.
  Forced raw sort reframed 62,461 frames. The extra writer handoff copy
  took 76-77 ms on the producer while the buffered writer waited at most
  11 ms for input, below 0.5% of wall.
  [Self-dedupe coverage](../../reference/performance/cat.md#indexed-self-dedupe-reframe-coverage-bygg-2026-11-29-8c5100a1),
  [Sort measurements](../../reference/performance/sort.md#reframed-passthrough-handoff-bygg-2026-11-29-8c5100a1).
- **CLOSE, local flattening/packing and peer queue scan.** On bygg at
  `accfa1bb`, uncompressed Germany repack spent 600 ms across workers
  assembling frames, 282 ms packing aligned output and 2.69 s in direct
  writes. The encoder already lends its reusable buffer. In daily apply,
  scanning peer queues shortened dispatch but did not give a repeatable
  wall gain. The trial passed `brokkr check` and Denmark apply verification,
  then was stashed. Segmented frame ownership, aligned extents and larger
  operations with sustained skew remain open under the extent design.
  [Repack measurements](../../reference/performance/write-pipeline.md#uncompressed-repack-assembly-and-packing-bygg-2026-11-29-accfa1bb),
  [Queue measurements](../../reference/performance/write-pipeline.md#private-positional-writer-queues-bygg-2026-11-29-accfa1bb).

### PERF-001, local per-frame allocation and copy

**CLOSE, local frame allocation and copy.** On bygg at `884f0680`,
Germany direct index integrity spent 14.8 ms allocating frames and
2.2 ms copying prefixes and headers on the producer. Frame releases
took 19.6 ms summed across workers. Extended inspect spent 16.9 ms
allocating bodies. Synchronous reads and aligned-scratch copies dominate
the index walk and remain open under the input extent design.
[Read measurements](../../reference/performance/read-pipeline.md#direct-frame-allocation-and-header-copy-bygg-2026-11-29-884f0680).

### PERF-004 / PERF-005, discovery, read overlap and reusable result slots

- **CLOSE, separate frame-pool reads from folds.** On bygg at `ded4bf80`,
  buffered Germany index integrity folded in 1.4 ms. Raw cat folded in
  41 ms cold and 30 ms warm, under 2% of wall in both cases. The larger
  warm overlap budget comes from waiting for the ordered head, so
  bounded read-ahead remains open with admission and result slots.
  [Read and fold measurements](../../reference/performance/read-pipeline.md#frame-pool-reads-and-ordered-folds-bygg-2026-11-29-ded4bf80).
- **CLOSE, follow-up one-frame read-ahead on the caller.** On bygg against
  `c9deb348`, the trial produced no repeatable warm wall gain above 3%
  on indexed Germany check or raw cat. Cold walls were within 0.4%.
  It passed `brokkr check` and Denmark check-ids, then was stashed.
  [Read-ahead trial](../../reference/performance/read-pipeline.md#one-frame-read-ahead-trial-bygg-2026-11-29-against-c9deb348).
- **CLOSE, per-task result-channel allocation.** On bygg at `a937217a`,
  warm Germany raw cat allocated 40.5 MiB in 62,460 short-lived channels
  and 4.4 GiB in raw frames. Creating and dropping both ends of all
  channels took 14.3 ms summed across threads, under 1% of wall.
  [Channel measurements](../../reference/performance/read-pipeline.md#per-task-result-channels-bygg-2026-11-29-against-a937217a).
- **CLOSE, local dense schedule reuse. DEFER, cold discovery overlap.**
  On bygg at `655663ea`, Germany time-snapshot's one walk took 26 ms
  warm and 1.257 s cold while scheduled work stayed around 5.4 s.
  Archived indexed planet geocode spent 6.470 s on its shared cold
  schedule. Japan sparse ALTW chose the all-node store, paying a 521 ms
  first walk and 39 ms combined for the two warm repeats. The first
  cold walk remains open under the executing-catalog design.
  [Snapshot schedule](../../reference/performance/time-filter.md#snapshot-schedule-with-warm-and-cold-headers-bygg-2026-11-29-655663ea),
  [Geocode schedules](../../reference/performance/geocode.md#earlier-planet-build-baseline-bygg-working-tree-on-63e4e397),
  [Sparse schedule walks](../../reference/performance/add-locations-to-ways.md#japan-all-node-schedule-walks-bygg-2026-11-29-655663ea).

### PERF-011, byte admission and head-of-line blocking

**CLOSE, local multi-extract admission. DEFER, apply credit separation.**
On bygg at `2f6a6b79`, Germany's 32-strip complete extract wrote 298 MB.
Completed results peaked at 23 MB, with zero ordered admission or send
wait. Daily apply hit the 512-sequence limit and parked the scanner for
129-133 ms. Its reorder count peak was primarily metadata, while its
54.5 MB byte peak occurred separately. Writer window wait was under
1 ms. Keep the current gates pending separate apply planning and payload
credits with head progress and an oversized-task rule.
[Extract measurements](../../reference/performance/extract.md#admission-in-32-berlin-strips-bygg-2026-11-29-2f6a6b79),
[Apply measurements](../../reference/performance/apply-changes.md#daily-germany-sequence-and-byte-peaks-bygg-2026-11-29-2f6a6b79).

### PERF-007 / PERF-009, worker framing and wire preservation in selected transforms

- **CLOSE, local packed-field copy on cat clean and repack shrink.**
  On bygg at `d877f634`, Germany way-ref decode and pack cost about
  6.1-6.2 worker-seconds out of roughly 23.5 s of way reconstruction.
  Eliminating the whole ref slice would be worth about 2% wall in
  cat clean and 2.8% in shrink repack at the observed worker rate.
  The sampled relation slice was smaller. Dictionary and metadata
  reconstruction remain open with broader representation changes.
  [Ordinary-field measurements](../../reference/performance/write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634).
- **CLOSE, sparse one-pass tags-filter and smart extract. IMPLEMENT, kept packed time-snapshot runs.**
  On bygg at `ec55aa9f`, Germany reconstruction cost about 9 ms at the
  tag scan's worker rate and about 57 ms across the two smart extract
  encoder paths. Pre-seeding source tables grew the tag case's compressed
  data frames from 30.4 MB to 200.3 MB. The packed snapshot encoder
  against `41f3d624` cut warm Germany wall by 15.7% at identical frame
  size. It remaps source SIDs in retained element order. Denmark output
  matched HEAD byte for byte, matched osmium's decoded records, and
  passed ID and blob metadata checks.
  [Tags filter](../../reference/performance/tags-filter.md#compact-dictionaries-for-sparse-one-pass-selections-bygg-2026-11-29-ec55aa9f).
  [Smart extract](../../reference/performance/extract.md#smart-berlin-extraction-and-source-dictionary-size-bygg-2026-11-29-ec55aa9f).
  [Snapshot](../../reference/performance/time-filter.md#copying-packed-snapshot-runs-bygg-2026-11-29-against-41f3d624).
- **CLOSE, sparse ALTW filtered nodes.** The indexed Germany hotpath
  `b12703c3` and probe `c951cb83` at `7bc83bbd` on bygg put retained
  node encoding and the entire final builder flush at about 3.1% of wall.
  Packed copying could save only part of that cost. The filter kept 4.95%
  of nodes, and 64.2% of retained runs were singletons.
  [Measurements](../../reference/performance/add-locations-to-ways.md#filtered-node-encoding-in-sparse-mode-bygg-2026-11-29-7bc83bbd).
- **CLOSE, tags-filter. IMPLEMENT, stashed indexed sparse ALTW worker framing. DEFER, external ALTW and renumber.**
  On bygg at `d9961909`, tags-filter writer credits cost at most 18 ms.
  In the warm sparse ALTW pair, moving compression before ordered
  delivery shrank the writer reorder peak from 94.40 MB to 2.69 MB.
  Wall was 7.624 s on HEAD and 7.785 s with the change. Denmark sparse
  verify and `brokkr check` passed. External stage 4 and renumber still
  have material writer permit waits. Scope their trials to stage 3
  overlap and router aborts, or cross-blob refusal order, respectively.
  [Tags filter](../../reference/performance/tags-filter.md#encode-to-writer-handoff-bygg-2026-11-29-d9961909).
  [ALTW](../../reference/performance/add-locations-to-ways.md#encode-to-writer-handoff-bygg-2026-11-29-d9961909).
  [Renumber](../../reference/performance/renumber.md#ordered-rewrite-and-writer-admission-bygg-2026-11-29-d9961909).

### PERF-031 / PERF-032, local external ALTW scratch costs

- **IMPLEMENT, kept stage 3 chunked scatter.** On bygg against
  `4f9b49cf`, 1 MiB record-aligned reads cut maximum stage 3 buffer
  capacity per worker by 41.2% in Germany. Peak anon while stage 3
  was live fell 5.0% and 9.4%. Warm streaming wall stayed within noise.
  The overall Germany peak was in stage 1. The existing planet cell
  peaked during stage 3 and projects 2.33 GB less input capacity.
  `brokkr check` and Denmark external verification passed.
  [Measurements](../../reference/performance/add-locations-to-ways.md#stage-3-slot-bucket-input-memory-bygg-2026-11-29-4f9b49cf).
- **CLOSE, packed per-way payload.** On bygg at `499b7f53`, all of
  Germany's de-interleaving and way rebuild was worth about 3.0% of
  command wall at the observed core rate. Appendable PBF fields would
  add 279 MB of coordinate scratch (10.6%). The existing planet trial
  grew measured payload traffic by 4.70 GB and its precheck by 81 GiB,
  with mixed streaming signs.
  [Measurements](../../reference/performance/add-locations-to-ways.md#stage-4-packed-per-way-payload-budget-bygg-2026-11-29-499b7f53).
- **CLOSE, stage 1 ref vector and local stage 2 append and writeback changes.** On bygg at `2a84ce00`, the Europe probe `a7118578` estimated 2.45 worker-seconds of ref copies in 101.60 s through stage 2. Stage 2 wrote 56.28 GB with 17.75 worker-ms of append-lock wait. The 1.182 s finish comprised 4.76 ms of flush, 952.63 ms of checked writeback and 224.52 ms of eviction advice. The descriptor allowance was above the CPU cap. The low-descriptor case and private extents remain under their own entries. [Commands and measurements](../../reference/performance/add-locations-to-ways.md#external-ref-staging-and-slot-writeback-bygg-2026-11-29-2a84ce00).

### PERF-033, decouple node encoding from capped stage 2 workers

**DEFER, independent default-mode encoder. CLOSE, keep-all forwarding.** Germany on bygg at `6c6bfacc` (`2933ab09`) spent 1.63 s handing off rebuilt nodes. The first way payload was ready 35 ms into streaming. Removing all node reread and inflate work prices at about 0.32 s. The remaining opportunity needs to overlap 34.2 worker-seconds of assembly and 14.7 of node compression with the join, under bounded admission and ordered publication. Germany lacked node tagdata, so this budget covers the no-skipping case. With untagged nodes kept, no nodes were rebuilt, and ordered node allocation and reads took 292 ms in the earlier probe. [Commands and measurements](../../reference/performance/add-locations-to-ways.md#external-node-output-budget-bygg-2026-11-29-6c6bfacc).

### PERF-028, sparse and external routing memory models

**CLOSE, sizing anonymous memory from header node count or pass 0 reservation alone. DEFER, changing routing from the measured footprints.** Germany on bygg at `fec02d8c` peaked at 7.45 GB anonymous eager sparse, 5.27 GB reference-selected with prepass, and 2.90 GB default external. The two injected sparse bitmaps each used 1.70 GB despite a fourfold difference in member count. The default external peak occurred in stage 1, whose shard writers account for 2.01 GB of capacity. The actual largest request and scatter buckets depend on way refs. Keep the eager guard and sparse fallback for an unknown budget. Scope the next comparison to matched flags under a known budget near the existing route boundary. [Commands and measurements](../../reference/performance/add-locations-to-ways.md#memory-terms-before-altw-routing-bygg-2026-11-29-fec02d8c).

### PERF-057 / PERF-006, geocode dense validation and address extraction

**CLOSE, local dense validation and address fusion.** Indexed Germany on bygg at `bd508d77` (`3cd35a25`) spent 1.59 worker-seconds on scoped validation and an estimated 1.42 on tag replay across 429 million nodes. Even removing both prices at 103 ms against the recorded 6.2 s full build. Address key folding and record construction together added about 0.60 worker-seconds. The visit retains exact coordinate-domain and duplicate-coordinate checks after block acceptance. [Commands and measurements](../../reference/performance/geocode.md#dense-validation-in-pass-2a-bygg-2026-11-29-bd508d77).

### PERF-050, remaining renumber work and sparse ALTW rank

- **CLOSE, sparse ALTW lookup layout.** On bygg at `a441cd21`, indexed Japan with prepass used the ranked store and the clean run `0c718e76` had no new major faults in sampled Pass 2. In the refined probe `28f34029`, 4.43 worker-seconds of resident rank were about 160 ms at the clean core rate (2.8% of wall). Adjacent same-block ranks accounted for about 88 ms before cache overhead. The separate load, pin and relation costs are recorded with the run. [Commands and measurements](../../reference/performance/add-locations-to-ways.md#sparse-pass-2-rank-and-coordinate-loads-bygg-2026-11-29-a441cd21).
- **CLOSE, wire assembly, relation lockstep and local compact sort keys. DEFER, parallel R1 decode.** On bygg at `d1ea5de8`, Germany's measured ceilings were 61 ms of dense-node assembly, about 54 ms of way assembly and 19-27 ms of relation member pre-walk. Intra-blob Denmark spent 1.26 worker-ms collecting and sorting views. The R1 trial saved about 200 ms in both spans. One baseline had cold input and the warm pair finished within 1% after writer flush. Serial R1 remains in place pending a repeatable wall gain under matched input and writer state. [Renumber commands and measurements](../../reference/performance/renumber.md#local-rewrite-and-relation-tail-budget-bygg-2026-11-29-d1ea5de8), [sort measurements](../../reference/performance/sort.md#sort-view-collection-on-intra-blob-disorder-bygg-2026-11-29-d1ea5de8).

### PERF-059, pooled decode mutex

**CLOSE, worker-local projection buffer to avoid the shared mutex.** On bygg at `f65e4444`, indexed Germany extended inspect (`50595e41`) waited 4.405 worker-ms on checkout and 0.472 on return across 62,461 blobs. The full checkout and return methods summed to 17.22 worker-ms, or 1.23% of the 1.404 s wall even if serialized. The codec and size checks took 14.48 worker-seconds of the 14.50 in `decompress_pooled`. [Commands and measurements](../../reference/performance/read-pipeline.md#shared-decode-pool-lock-cost-bygg-2026-11-29-f65e4444).

### PERF-025, dense injected prepass reservation

**IMPLEMENTED, wider reservation for both injected sets.** On bygg against `63e614d9`, six IDs per input byte per set eliminated all 97,352,338 Japan spills and cut the median wall by 6.6% in two interleaved pairs. The final sets gained 25.15 MB combined, with full-run peak anonymous memory near 4.0 GiB in both arms. The atomic bitmap cap is 1.5 times the input size plus rounding. [Commands and measurements](../../reference/performance/add-locations-to-ways.md#sparse-injected-pass-0-reservation-bygg-2026-11-29-63e614d9).

### PERF-016, prove broader raw passthrough for dedupe

**CLOSE, broader whole-frame passthrough.** On bygg at `c2ad5979`, `twin` was refused because it lacks a sorted header (`13751201`). The fallback used the sorted Denmark base and a separate byte-identical copy. Clean run `c5ffeda0` rewrote all 14,792 input frames in 7,396 isolated runs. Probes `2112643e` and `cab20fb2` confirmed strict order and unique IDs, unchanged winners and 6,385 identical uncompressed payloads. Zero complete frames, headers or compressed streams matched the rebuild. [Commands and measurements](../../reference/performance/cat.md#whole-frame-reuse-across-separate-dedupe-inputs-bygg-2026-11-29-c2ad5979).

### PERF-061, indexed diff planner reads payloads serially

**IMPLEMENTED, workers start on the first unit. CLOSE, steady planner changes for warm common output. DEFER, parallel cold payload reads.** On bygg against `d272fa86`, the first-unit start improved both cold Germany pairs, 5.4% at the median. The cold probe found 390 ms in pre-spawn refill and 2.32 s in steady caller waits for the planner. Warm Germany had 232 ms of steady planner wait and 3.84 s of head wait. Denmark common output had 17.5 ms of steady planner wait in 1.259 s. The remaining question is cold body-read throughput under bounded admission and the existing refusal order. [Commands and measurements](../../reference/performance/diff.md#indexed-planner-and-ordered-head-waits-bygg-2026-11-29-d272fa86).

### PERF-077, cold verifier frame reuse across files

**CLOSE, cross-file decode reuse.** On bygg at `60315294`, the cold Denmark degrade probe found 1.22 GB of compressed payloads across 18,621 exact repeats. All six audits took 4.30 s. Keeping the existing four-slot batches, ideal reuse prices at 1.17 s before proof or lookup costs, versus 70 s of clean verify wall and 27.4 s of osmium `cat`. Keep the file-identity audit memo. [Commands and measurements](../../reference/performance/verifier.md#cross-file-frame-payload-reuse-in-cold-degrade-bygg-2026-11-29-60315294).

### PERF-081, related verifier selections

- **IMPLEMENTED, getparents reuses each add-self reference for the plain oracle.** On bygg against `15de0883`, the Denmark cold check went from 4.7 s in both baseline runs to 3.5 and 3.4 s. The pbfhogg modes still run on the original and each has its own verdict. Osmium's way add-self output still selected node `571329` for the later requests. [Commands and measurements](../../reference/performance/verifier.md#getparents-parent-subsets-bygg-2026-11-29-15de0883).
- **CLOSED, PBF subset trial and daily OSC scans. DEFER, replay on larger OSC listings.** On bygg against `1462b002`, the PBF trial saved 1.4 to 1.5 s in osmium and 2.8% at the median check wall. Both changed reference PBFs matched byte for byte. The trial passed the targeted test, `brokkr check` and the Denmark LocationsOnWays check, then was stashed. Germany OSC 4705 capped the typed scan at 50 ms and the three repeated replays at 56 ms in total. [Commands and measurements](../../reference/performance/verifier.md#tags-filter-reference-subsets-bygg-2026-11-29-1462b002).

### PERF-064, verifier in-flight decoding and scratch headroom

**DEFER, broader scratch admission.** On bygg against `b866c948`, indexed Germany with five strips and the Berlin polygon peaked at 16.22 GB of OPL cold, including 1.40 GB of retained strips and 1.80 GB of pinned decodes at that peak. Last-use removal brought the peak to 13.59 GB. The normal-cache run decoded nothing. An admission change needs evidence of material in-flight or producer headroom pressure outside that workload. [Measurements](../../reference/performance/verifier.md#extract-decoding-lifetimes-and-policies-bygg-2026-11-28-against-b866c948).

## NEEDS-BENCH, in dispatch order

### PERF-020, complex polygons and column classification

**CLOSE, subdivision measurement.** Registered the Copenhagen, Aarhus and Aalborg municipal boundaries on bygg, with 35,917 segments and one hole between them. Against `f4deca0e`, skipping subdivision shortened multi-region wall by under 2% in both pairs and lengthened single-region classification. Keep the prepared classifier.

**IMPLEMENT, kept coordinate columns for sorted dependency extracts.** At `f4deca0e` plus the working-tree change on bygg, the indexed Denmark multi case went from 556 to 513 ms twice. The single Copenhagen extract went from 345 to 292 ms and 331 to 290 ms. The CLI regression covers plain nodes in single and mixed-region polygon extracts. `brokkr check` and both indexed Denmark extract verifiers passed.

**DEFER, simple and unsorted routes.** The measured phases are specific to complete-ways and the classifier smart shares with it. Price the fused simple nodes phase and the element-based fallback phases separately before extending this projection. [Fixtures, commands, runs and phase split](../../reference/performance/extract.md#municipal-boundary-subdivision-and-coordinate-projection-bygg-2026-11-29-against-f4deca0e).

### PERF-019, unindexed retained node frames

**IMPLEMENT, kept single-region reuse on fully unindexed sorted input.** Added and dry-ran `region-extract --force-extract yes`. Warm Berlin smart pairs on Germany raw at `d75a6087` and its working tree on bygg saved 8.8% and 9.0% wall. Classification observed 53,654 node-bearing blobs and reused 39,569 isolated frames clear of completion IDs. `brokkr check`, the indexed Denmark extract verifier and direct osmium comparisons for forced raw Denmark complete-ways and smart passed. Partially indexed input and multi-region reuse remain in the backlog. [Commands, runs, and phase timings](../../reference/performance/extract.md#retained-node-frames-on-sorted-unindexed-input-bygg-2026-11-29-against-d75a6087).

### PERF-021 / PERF-007, skewed multi-extract and output sharing

**CLOSE, same-device destination queue.** Added repeatable `--region-bbox` to `region-extract` and dry-ran sixteen Copenhagen strips, a country-scale bbox and two overlapping bboxes. At `72258dc8` on bygg the large destination held 79.3% of bytes. Queueing it separately changed wall by 0.0% and 1.1% in matched pairs. A measured slow destination on another device or under throttling stays open.

**DEFER, tail packing.** Repacking two representative strips from the same output reduced their size by 27.5% and 33.4% at `72258dc8` on bygg. The size opportunity needs a bounded inline design that preserves region order and raw frame positions, with its own wall measurement.

**CLOSE, framing-only sharing. DEFER, pre-encode sharing.** At `72258dc8` on bygg, 1,999 same-source rebuilt batches were identical, with 0.308 summed worker-seconds in repeated framing, for an estimated 10 ms of wall before lookup cost. Earlier builder reuse needs a cheap proof of equal selections. [Commands, runs, destination census and packing audit](../../reference/performance/extract.md#skewed-destination-output-and-frame-sharing-bygg-2026-11-29-against-72258dc8).

### PERF-034, requested-node selectivity and ordinal joins

**DEFER, selective node decode.** Cat-promoted the Denmark keep-untagged base as `apply-one-way` and registered a scoped OSC 4705 containing one real way edit. The dry run and indexed Denmark location verifier passed. Against `fa8e3c81` on bygg, a diagnostic reduced node decodes from 6,562 to one and wall from 493-495 ms to 320 ms. Full decoding preserves the documented coordinate checks on the base. A production shortcut needs a refusal-contract decision or input-bound validation proof.

**CLOSE, standalone OSC-way slots. DEFER, ordinal base join.** The Denmark daily control at `fa8e3c81` on bygg had 22,152 ref occurrences and 19,581 distinct IDs. The warm lookup replay priced the final coordinate-map reads at about 29 microseconds. Revisit base-node ordinals with a selective routing contract. [Fixture, commands, runs and lookup measurements](../../reference/performance/apply-changes.md#sparse-location-requests-and-osc-way-lookups-bygg-2026-11-29-against-fa8e3c81).

### PERF-015, pathological sort overlap

**IMPLEMENT, kept sort range merge.** Two repacked traffic-signal node blobs added to indexed Denmark form a 6,560-blob overlap component with 52,475,623 records. Promoted `sort-wide-overlap`, retained the osmium oracle and validated the existing `sort-pbf` bench binding. Against `5a554654` on bygg, both range spans fired and wall fell about 87% in each pair. Peak anonymous RSS rose from about 44 to 182 MiB, with 2.09 GB of spill for the component. The serial and range outputs matched the complete osmium OPL stream, `brokkr check` passed, and the standard sort verifier passed on Denmark `unsorted`. First-pass decode reuse and range merge for dedupe remain open. [Fixture, commands and runs](../../reference/performance/sort.md#wide-node-overlap-on-denmark-bygg-2026-11-29-against-5a554654).

### PERF-086, indexed history extraction input

**CLOSE, measurement gap filled.** Promoted Denmark `history-cuts`, an indexed 535 MB history from the base and its daily OSC 4705. Validated both header claims, the full OPL stream and all 66,520 blob indexes. Nodes and ways each had two two-blob components and fused. One nine-blob relation component sent the relation kind to classify and write. Two interleaved pairs per mode on bygg at `8623a96d` priced the eight-blob cap against a temporary one-blob control. It was 11.2-18.4% faster for single and 4.6-8.0% for five strips, with byte-identical outputs across arms. Restored and documented the eight-blob cap. [Fixture and single measurements](../../reference/performance/extract.md#denmark-history-version-cuts-bygg-2026-11-29-8623a96d), [multi measurements](../../reference/performance/multi-extract.md#denmark-history-version-cuts-bygg-2026-11-29-8623a96d).

### PERF-059, raw blob copy

**IMPLEMENT, kept the borrowed inspect projection.** Repacked Denmark with `--compression none`, verified the index and promoted the `uncompressed` indexed snapshot. The `file-info --mode extended` dry run passed. On bygg against `08dd2a13`, the two interleaved pairs saved 11.5% and 5.2% wall and lowered sampled peak anonymous RSS. Borrowing removed 1,252,363,090 bytes of payload copies while retaining the same scratch tables and block validation. `brokkr check` and the Denmark repack verifier passed, and the extended reports matched HEAD on compressed, uncompressed and direct-I/O inputs. Pread scans borrowed in `826fc69b`; owned blocks priced and declined, scan-only copy sites borrowed (2026-12-01). [Owned-block pricing](../../reference/performance/read-pipeline.md#raw-payload-copies-into-owned-blocks-priced-bygg-2026-12-01-against-caed31f5), [fixture, timings and profiles](../../reference/performance/read-pipeline.md#borrowing-uncompressed-inspect-payloads-bygg-2026-11-29-08dd2a13).

### PERF-023, direct ALTW-to-export sink

**DEFER, direct sink.** Registered `locate-export` with an iteration-owned intermediate and measured selective and full output on Denmark and Germany at `861a8dc3` on bygg. Berlin spent 7.63 s in ALTW and 1.76 s in export, staging 5.486 GB for 147 MB of GeoJSON. Full Germany spent 7.58 s and 7.40 s respectively and wrote 30.872 GB of GeoJSON. The first slice is ways-only on sorted indexed sparse input, with the existing formatting and output order, equal geometry and properties, unchanged missing-reference behavior and bounded handoff to the writer. [Commands, runs, device bytes and profile](../../reference/performance/export.md#joined-altw-and-export-baseline-bygg-2026-11-29-861a8dc3).

### PERF-014, intra-blob unsort

**IMPLEMENT, kept worker encoding after the intra-blob splice.** Added `perturb-pbf --unsort-intra yes` and measured indexed Denmark. The existing per-blob encoder control took 0.85 s before the change. Two interleaved pairs on bygg against `d40542bf` moved wall from 7.31-7.37 s to 1.42-1.46 s, with about 230-255 MiB less peak anonymous RSS. The original splice still settles on the ordered consumer, and workers use the existing input-blob cuts for the suffix. Output matched HEAD byte for byte. The dry run, bench contracts, `brokkr check`, split-prefix regression and Denmark degrade verifier passed. [Commands, runs and phase split](../../reference/performance/repack-degrade.md#intra-blob-unsort-after-the-id-swap-bygg-2026-11-29-d40542bf).

### PERF-032, descriptor-bound external ALTW

**IMPLEMENT, kept private descriptor cache under a process limit.** Registered `embed-locations --nofile` and ran indexed Denmark with an inherited hard cap of 1,024. Against `9d24d963` on bygg, stage 1 went from 3 to 30 workers, using at most 31 shard descriptors each. Both interleaved pairs cut whole-command wall by about 12%. Reopening shards cost about 1.1 summed worker-ms per run. Peak anonymous RSS rose by 73-102 MiB. Producer-private extents remain open to reduce the number of files and writer buffers. [Commands, runs and phase split](../../reference/performance/add-locations-to-ways.md#external-stage-1-private-descriptor-cache-bygg-2026-11-29-against-9d24d963).

### PERF-064, verifier policy projection control

**IMPLEMENT, kept projection in the field-policies verifier.** Registered the `field-policies` bench and added a literal osmium byte oracle. On warm indexed Denmark against `29bf38f4` on bygg, two interleaved pairs saved 21.1% and 20.5% wall, including the added oracle. Each run replaced 30 literal decodes with projections and added eight oracle launches. The real slice and the edge-case witness matched both literal policies. A bad inline coordinate confirmed that a successful FULL decode must already exist. Projection for other consumers still needs a duplicate decode on their critical path. [Commands, runs and witnesses](../../reference/performance/verifier.md#field-policy-projection-on-warm-denmark-bygg-2026-11-29-against-29bf38f4).

### PERF-025, sparse-ID membership owners

**DEFER, insertion owners.** Promoted the 39 MB `scattered-refs` Denmark snapshot and validated its `embed-locations` binding. On bygg against `1129fda0`, 12.58 million of 16.78 million refs spilled and each injected set promoted 65 chunks. Dense serial union took 98-100 ms, about 38-39% of whole wall. The paged-spill trial saved about 74% of set capacity but cost 17.5% and 26.7% wall, so the patch was shelved. A follow-up should route only uncovered refs by signed chunk and price bounded queue storage and backpressure. [Fixture, commands and runs](../../reference/performance/add-locations-to-ways.md#scattered-signed-ids-in-sparse-pass-0-bygg-2026-11-29-against-1129fda0).

### PERF-088, staged output writeback

**IMPLEMENT, kept a scoped helper for the staged parallel writer.** Germany daily apply on bygg against `0111fd6f` saved 13.0% in both interleaved pairs. Combined writer flush and publication sync fell from 488-535 ms to 65-88 ms. The one-slot helper moved sampled writes into streaming. Direct submission from the dispatcher took over 0.8 s and left the second pair within noise, so that trial was shelved. The Germany sparse ALTW control went from 6.976 s to 6.460 s. **DEFER, the single buffered writer**, on the indexed cat workload with the measured close tail. [Commands, runs, device writes and dirty peaks](../../reference/performance/write-pipeline.md#staged-parallel-writeback-during-streaming-bygg-2026-11-29-against-0111fd6f).

## HUGE, with independently useful first slices

### PERF-031 / PERF-032, external ALTW scratch topology

- **SKIP, bounded chunked scatter. DEFER, whole-way-blob assembly.** Chunked scatter landed in `499b7f53`. Indexed Germany at `7476cd59` on bygg (`862f694c`) still wrote and reread 2.55 GB of coordinate scratch with zero stage 4 readiness stalls. The remaining slice needs byte-bounded scatter leases for complete blobs and the existing encoded fallback for straddlers and unadmitted blobs. Its plan is in PERF-031. [HEAD measurement](../../reference/performance/add-locations-to-ways.md#external-scratch-topology-at-head-bygg-2026-11-29-7476cd59).
- **DEFER, producer scratch extents and barrier removal.** The same run confirmed 7,680 files and 1,920 MiB of configured shard buffers across 30 workers. The plan in PERF-032 starts with one file per producer, a smaller buffer budget and committed per-bucket offsets that both stage 2 readers can consume. Keep the current handoff while pricing that slice. [HEAD measurement](../../reference/performance/add-locations-to-ways.md#external-scratch-topology-at-head-bygg-2026-11-29-7476cd59).

### PERF-015 / PERF-007, large blob merge and sort representation

- **LANDED in `29ff24a1`, bounded node range dedupe.** The indexed Denmark grow pair at `7476cd59` on bygg (`1304aa6c`) had 12,487 frames in three overlap components and spent 19.277 s in the write loop at one busy core. The kept slice partitions a large node component from two distinct indexed inputs by actual ID and caps the spill at 4 GiB. Both matched pairs cut wall by about 58%, using 4.18 GB of scratch and 157-163 MiB peak anonymous RSS. [Baseline, interleaved runs and verification](../../reference/performance/cat.md#bounded-node-range-dedupe-same-host-and-baseline).
- **DEFER, sort pass 1 reuse.** The sort-only range merge is already landed. The same frames concatenated as Denmark `chained` (`a10663f4`) still inflate twice in sort. Pass 1 took 392 ms of 3.106 s. PERF-015 outlines bounded provisional retention before the final overlap plan. [Sort profile](../../reference/performance/sort.md#pass-1-decode-on-chained-denmark-bygg-2026-11-29-7476cd59).
- **CLOSE, local dictionary translation. STASH, packed way refs.** The profile at `29ff24a1` on bygg (`1a505c6c`) priced destination interning at 175 ms and ref preparation at 308 ms in the 6.665 s way sweep. The canonical ref trial shortened the serial phase by 166-188 ms and saved 0.8% and 0.5% wall. [Profile, matched runs and verification](../../reference/performance/cat.md#ordinary-way-reconstruction-after-node-range-dedupe-bygg-2026-11-29-29ff24a1).

### PERF-034, node-to-way reverse dependency index

**MEASURED, read-only reverse index. DEFER, production routing.** On bygg at `29ff24a1`, Germany OSC 4705 (`b75e6cf7`) searched 4,013 refresh candidates. The index and full scan agreed that 3,400 decodes were avoidable. The logical prototype covered 4705-4712, built 4.83 GB of arrays in 3.522 s and needed about 470 ms saved per apply to break even across eight feeds before persistence. PERF-034 records the next skip-only timing and identity plan. [Apply refresh record](../../reference/performance/apply-changes.md#reverse-way-dependency-index-budget-bygg-2026-11-29-29ff24a1).

### PERF-001 / PERF-004, input extents and frame catalogs

- **STASH, 1 MiB synchronous transfers. DEFER, leased extents and multiple direct reads.** Indexed Germany `5459fc65` on bygg at `29ff24a1` confirmed the reader bound and 4.75 GB of copying. The 1 MiB trial was 59% and 61% slower in the two matched pairs and doubled job wait. It passed checks and was restored. PERF-001 records the remaining bounded concurrent-read plan. [Transfer measurements](../../reference/performance/check.md#direct-index-check-transfer-size-bygg-2026-11-29-29ff24a1).
- **DEFER, executing catalog / parallel discovery.** Indexed Germany time-snapshot at `29ff24a1` on bygg confirmed 1.268 s of cold discovery (`9d8c455e`) and 33 ms warm (`bce0be27`). PERF-004 records a single-command plan to start bounded ordered work before that walk completes. [Cold and warm phase split](../../reference/performance/time-filter.md#discovery-split-at-29ff24a1-bygg-2026-11-29).
- **DEFER, persistent exact-file directory.** The warm snapshot already uses one 33 ms walk. Revisit with a paid single-command catalog or a repeated cold workload after pricing exact-file identity and publication. [Header prefetch history](../../reference/performance/read-pipeline.md).

### PERF-003 / PERF-012, source segment recipes and output extents

- **STASH, balanced positional copy extents.** Indexed Denmark one-way apply at `29ff24a1` on bygg (`7b1640a3`) copied 768 MB in four jobs. The 32 MiB cap made 25 jobs and shortened flush, with opposite wall changes and over three times the summed pool write time. `brokkr check` and the snapshot's apply verifier passed. The source is restored. [Measurements](../../reference/performance/apply-changes.md#sparse-apply-copy-extents-bygg-2026-11-29-against-29ff24a1), [saved patch](../stashed-perf-003-apply-copy-extents.patch).
- **DEFER, shared source/body segments and aligned or io_uring execution.** PERF-012 records the first ownership slice for uncompressed repack and the separate range-read and buffer-packing measurements needed for io_uring. Header-plus-body recipes need a sink that can compose small headers and payloads cheaply. Preserve source lifetime, non-overlapping offsets, exact length, tail alignment and failure visibility. [Writer model and backend record](../../reference/performance/write-pipeline.md).

### PERF-006 / PERF-007 / PERF-013, generalized decode and field-aware encode

- **SKIP, geocode dense validation and address fusion. DEFER, general projection.** The geocode candidate was already closed at `bd508d77` on bygg. The next independent projection needs duplicated field work above the gate on its own command, with provisional output held until validation. [Dense validation record](../../reference/performance/geocode.md#dense-validation-in-pass-2a-bygg-2026-11-29-bd508d77).
- **CLOSE, local dictionary map on the Denmark grow pair. STASH, borrowed way refs. DEFER, shared retention.** Destination interning accounts for about 2.1% of wall there. The packed ref trial passed `brokkr check` and both Denmark verifiers, then was restored. A more general design needs an adopter that removes multiple reconstruction costs together. [Profile and matched runs](../../reference/performance/cat.md#ordinary-way-reconstruction-after-node-range-dedupe-bygg-2026-11-29-29ff24a1). Commit `bc183a76` landed canonical packed refs and removed the candidate patch.
- **DEFER, partial-node sizing and direct ordinary assembly.** Germany shrink-repack `5bc1a883` at `29ff24a1` on bygg took the optional node route zero times. The builder fixtures cover it. The remaining assembly plan starts by isolating wrapper and buffer-copy costs. The repack and serial Denmark ref measurements place a field-only trial below the wall gate. [Encoder experiments](../../reference/performance/write-pipeline.md#partial-node-sizing-in-shrink-repack-bygg-2026-11-29-29ff24a1).

### PERF-009 / PERF-010 / PERF-011, operation-wide executor and byte scheduling

- **STASH, renumber node worker framing.** Indexed Denmark at `29ff24a1` on bygg (`e7f40107`) showed 88 ms of node submission. The trial shortened the node pass by 21-25 ms, but writer flush drove opposite wall changes and peak anonymous memory rose. The candidate passed `brokkr check` and Denmark renumber verification and was restored. [Profile and pairs](../../reference/performance/renumber.md#node-worker-framing-bygg-2026-11-29-against-29ff24a1), [saved patch](../stashed-perf-009-renumber-pass1-worker-framing.patch).
- **DEFER, unified CPU workers, byte admission and output coordinator.** PERF-010 outlines starting with one paid ready-work handoff. PERF-011 retains the measured apply planning and payload split, including head progress and oversized-item rules. Keep blocking I/O and callbacks independent of CPU admission. [Read pipeline](../../reference/performance/read-pipeline.md), [writer windows](../../reference/performance/write-pipeline.md).

### PERF-064 / PERF-070, verifier decoded stream architecture

- **DEFER, streaming single-use equality.** On bygg at `29ff24a1`, fresh indexed Denmark degrade spent 27.9 s in six osmium decodes. The strip case already skips its merge and leaves a 5.86 GB temporary decoding to remove. PERF-064 records a single-leader pipe plan with settlement, cancellation and file-backed failure evidence. Cold drop and swap remain separate adopters. [Fresh and normal-cache runs](../../reference/performance/verifier.md#cold-single-use-decode-and-persistent-opl-budget-bygg-2026-11-29-29ff24a1).
- **DEFER, persistent OPL and cross-file content reuse.** The warm check decoded only the shared input (4.5 s). Its 5.86 GB expected stream compressed to 978 MB, and the measured codec would require at least five hits at the observed replay rate before cache costs. PERF-064 records the first exact-policy workload and storage plan. The earlier synthetic frame reuse ruling still stands for cold Denmark audits. [Codec and reuse budget](../../reference/performance/verifier.md#cold-single-use-decode-and-persistent-opl-budget-bygg-2026-11-29-29ff24a1).

### PERF-055 / PERF-056, geocode query layout and build join

- **CLOSE, local repeat street suppression. DEFER, page-packed hierarchy.** Germany on bygg at `29ff24a1` (`dadd7619`) spent 53% of query time in level walks. Exact repeats (`52c7cd8c`) accounted for about 1% of query time. PERF-055 calls for a separate cold index-reuse workload before changing the layout. [Profiles](../../reference/performance/geocode.md#query-walks-and-the-way-store-bygg-2026-11-29-29ff24a1).
- **DEFER, resolved way batches.** Germany through Pass 2b (`c53fa5bb`) staged a 923 MB way store in the 712 ms Pass 1.5 and spent 462 ms in Pass 2b without sampled disk reads. PERF-056 outlines one budgeted geometry class while reading all address nodes and preserving conflict, missing-node and interpolation behavior. [Build phases](../../reference/performance/geocode.md#query-walks-and-the-way-store-bygg-2026-11-29-29ff24a1).

### PERF-028, hybrid ALTW

**MEASURED, fixed-resource routing. DEFER, resident plus spill join.** Indexed Germany on bygg at `29ff24a1` selected external (`3fc02d5b`), referenced sparse (`be9bf151`) and all-node sparse (`2c592a74`) at modeled 7.4, 7.6 and 13.2 GB with identical workload flags. The referenced path held 1.809 GB of ranked set capacity and 3.319 GB of coordinates. These runs set sizing inputs only. PERF-028 calls for a genuinely constrained case that misses both envelopes before trialing resident buckets. [Runs and allocation terms](../../reference/performance/add-locations-to-ways.md#fixed-resource-route-boundary-on-germany-bygg-2026-11-29-29ff24a1).

### PERF-076, parallel unindexed comparison beyond decode

**CLOSE, compressed-body elision on the independent raw pair. DEFER, real-range comparison units.** Germany `88b2be10` at `29ff24a1` on bygg put the OSC node phase at 49.930 s and 1.4 cores. Its two raw snapshots shared zero exact compressed bodies. PERF-076 records a bounded validated node planner with full duplicate clusters, ordered fragments and separate serializer verdicts. [Phase split and census](../../reference/performance/diff.md#unindexed-osc-node-merge-at-head-bygg-2026-11-29-29ff24a1).

### PERF-023, GeoParquet sink

**DEFER, resolved GeoJSON sink and GeoParquet.** On bygg at `29ff24a1`, selective Copenhagen `c4b50dfc` staged 523 MB in sparse ALTW for 23.8 MB of GeoJSON. PERF-023 records the first ordered geometry adapter, with all-way missing-ref validation, existing properties and byte parity. No GeoParquet format gain has been measured. [Profile](../../reference/performance/export.md#selective-denmark-profile-at-head-bygg-2026-11-29-29ff24a1).

### PERF-079, verifier OSC physical model rewrite

**DEFER, single XML inflation, typed histories and replay reuse.** Fresh Germany at `29ff24a1` on bygg passed in 54.1 s (`1795948992-78-c589a8f44a152372`), including 16.2 s of osmium cat. The prior 1.602 s replay model is about 3% of wall before replacement costs. PERF-079 records a bounded positional join for one input with playback, delete bodies and the first version regression preserved. [HEAD run and existing phase split](../../reference/performance/verifier.md#eight-diff-verifier-at-head-bygg-2026-11-29-29ff24a1).

## CLOSE, with comments owed before removal

The closures apply to the specific measured or ruled-out shape. Open work
under the same ID stays in the backlog.

- **PERF-003, serial buffered cat ranges. CLOSED.** Plain 16 MiB ranges took 64-65 s versus 43.5-54.1 s on bygg at `c0ec89ca` and its variant. Cat's indexed loop overlaps reads with writer output. The buffered sink copies ranges serially, while the parallel sink can run separate submissions concurrently. The ruling is now at the passthrough loop and writer API. [Cat range results](../../reference/performance/cat.md#rejected-range-copy-experiment).
- **PERF-006, fused ID validation and judging. CLOSED.** The recorded planet difference on bygg at `5caa1101` was about 2%, within noise. Decompression is a likely bound. Recorded at the projection and its checked-span replay. [Check history](../../reference/performance/check.md#check---ids-fused-validation-and-id-judging-bygg-baseline-5caa1101).
- **PERF-006, indexed text diff scoped validation. CLOSED.** Planet changed by about 2% on bygg at `63e4e397` and its variant. Decoded indexed comparisons still use full validation, including checks on unused fields. Recorded at the indexed decoder, borrowed view and in DEVIATIONS.md. [Rejected trial](../../reference/performance/diff.md#consumer-scoped-validation-for-indexed-diff-and-derive-changes-bygg-2026-11-27-against-63e4e397).
- **PERF-006, extract raw passthrough and getid closure driver. CLOSED.** Simple and fused raw output still validate the entire copied payload. Getid uses scoped IDs and members, while the shared tags-filter driver fully validates its scheduled blobs. Sharing the traversal is a maintenance change. Recorded at both raw-copy branches, both closure drivers and in DEVIATIONS.md. [Extract measurements](../../reference/performance/extract.md#consumer-scoped-validation), [getid record](../../reference/performance/getid.md).
- **PERF-008 / PERF-007, apply coordinate scan, fallback expansions and wire survivors. CLOSED for those shapes.** Planet run `d7552e29` at `8d1019fe` on bygg put about 70% of CPU in default zlib and 124 core-s in `copy_coords`. The scan still checks coordinate ranges and produces the exact bbox. Eligible survivors keep wire bytes and the builder preserves fallback semantics. Recorded in the wire rewrite, dense scan and builder. Encoded-byte sizing and other transforms stay open. [Apply wire profile](../../reference/performance/apply-changes.md#hotpath-profile-after-perf-008-steps-1-and-2).
- **PERF-013, packed dense columns and eager size prepass. CLOSED.** The packed-column planet clean-cat trial at `b25180b3` on bygg was within noise and the earlier width prepass slowed the node phase. Both dense decision points are in `block_builder.rs`. The existing `lend_encoded` path already lends the buffer to compression. Ordinary elements and partial-node sizing remain open. [Encoder history](../../reference/performance/write-pipeline.md).
- **PERF-025, additional insertion workers for the measured check-refs replay. CLOSED.** Word batching moved the planet check about 3% on bygg at `876d9dd7` versus `6808a7c1`. Comments at replay and the ALTW and tags-filter reservations record where bounded atomic insertion already handles the common range. Dense injected and sparse-ID spill work stays open. [Reference check record](../../reference/performance/check.md#check---refs-inserts-word-batched-bygg-2026-11-26-876d9dd7-against-6808a7c1).
- **PERF-028, unconditional earlier external routing and up-front pass 0. CLOSED.** Both existing decision comments still apply. The auto-routing contract now links the Germany all-node time and memory trade at `31d469b5` on bygg. Input-dependent routing models stay open. [Auto routing](../../reference/pipeline.md#add-locations-to-ways).
- **PERF-032, shared stage 1 bucket appenders and cap of 8. CLOSED.** Existing comments at `stage1_way_pass` already record both outcomes. The cap cost about a quarter of Pass A in the fast-drive pair at `49a03ebb` versus `fea271fd` on bygg. Private extents and stage 2 writeback stay open. [External scratch history](../../reference/performance/add-locations-to-ways.md).
- **PERF-033, stage 2 owns node output. CLOSED for capped join workers.** Both default planet pairs slowed and keep-untagged was neutral on bygg at `5973bfc4` and its variant. The comments at stages 2 and 4 record the independent admission and stage 4 timing requirements for the remaining proposal. [Stage 2 output refusal](../../reference/performance/add-locations-to-ways.md#external-node-output-from-stage-2-refused-bygg-baseline-5973bfc4).
- **PERF-037, compact descriptors, survivor-only render and measured gzip drain. CLOSED.** Instrumented run `6325ad69` on bygg at `876d9dd7` supports an estimated 1 GB descriptor saving. The module note now requires a clean peak that exceeds the target memory envelope before reopening that work. On the measured gzip workload 3.2% of changes were superseded, and the ordered drain trial at `5affed23` was neutral. Plain output now has its own bounded path. [Simplify history](../../reference/performance/merge-changes.md).
- **PERF-046, whole-blob masks and scratch observation spill. CLOSED.** Mask run `caf54bff` skipped one of 171,301 decodes. Spilling was estimated to write and reread 200-300 GB on that planet input and would change the scratch-free contract. Recorded at the partition scan and in the check docs. Denser coordinates stay open. [Partition history](../../reference/performance/check.md#check---locations-skips-ways-a-partition-does-not-own-bygg-2026-11-26-against-3789a66a).
- **PERF-050, batched ranks and interleaved layout for renumber. CLOSED.** Planet at `b25180b3` on bygg gave noise-floor differences. The 18-blob sample `c9509d73` did not establish a wall bound. Recorded at the scalar rewrite and rank directory. [Renumber trial](../../reference/performance/renumber.md#batched-lookups-and-interleaved-ranks-neutral-bygg-baseline-b25180b3).
- **PERF-054, Pass 2 blob-local dedupe and ordered consumer rewrite. CLOSED.** With parallel stage A streets present in both arms, `b37fcdad` and `338c6733` on bygg moved Pass 2a from 17.5 s to 18.0 s at about 29 cores. The decision is pinned at the Pass 2a/2b boundary. The backlog already had no separate entry. [Pass 2 record](../../reference/performance/geocode.md#pass-2-consumer-record-batches-bygg-2026-11-28-working-tree-on-ebffbee6).
- **PERF-064, cat-dedupe cross-policy shortcut and optimistic content-key substitution. CLOSED for those call sites.** The existing CONTENT gate preserves order-before-metadata refusal and saving it avoids at most one cold decode. Stamp identity keeps name-sensitive fixture artifacts separate. Comments at the gate and decoding identity and the explicit binding in the contract preserve both rulings. Projection and cross-run reuse stay open. [Verifier contract](../../reference/verify.md#decoding-reuse).
- **PERF-069, shared unsort producer and shared production OSC parse. CLOSED.** The original note overstated argv differences. Both unsort calls use the same PBF and `--force`. An explicit cap and indexed cross-blob witness and an index-stripped intra-blob witness still require distinct artifacts. Apply, merge and OSC tags-filter still exercise their own command ingest. The memo already shares identical prerequisites. Recorded at the calls and under producer reuse. [Shared producers](../../reference/performance/verifier.md#shared-producers-and-extract-comparison-reuse-bygg-5a8af88b-working-trees), [apply ingest](../../reference/performance/apply-changes.md#parallel-ingest-for-large-oscs-bygg-2026-11-28-37b8a8d1).
- **PERF-076, omission-exception cursor optimization. CLOSED.** Only the osmium roundtrip discrepancy reaches the model. The normal pairs have summary shortcuts, while the omission fixtures exercise the independent merge and reject extra or altered records. Recorded at both model sites and in the derive contract. Cold ordinary comparisons stay open. [Verifier contract](../../reference/verify.md).
- **PERF-080, diagnostic naming. FIXED in Part B.** `verify_extract_simple.rs` now names the complete_ways OPL comparison that provides the relation count. The backlog item is closed.
- **PERF-082, persistent passing control verdict. CLOSED.** Controls deliberately re-exercise the merge on each invocation. The expensive getid artifacts already use the reference cache. Comment and contract updated. The backlog already had no separate entry. [Field-policies measurements](../../reference/performance/verifier.md#field-policies-comparison-reuse-bygg-2026-11-28-against-fe9a7199).

## Checks on the backlog's premises

**REVIEWED in Part A.**

- The sort cells never activated the stashed range path, including the raw planet history cell. The backlog retains both required activation markers and now calls out the unverified planet `8k` repack order. The selected-node apply entry preserves the prototype's signed-range fix. The old Germany slowdown and stopped planet unsort cell were cross-blob workloads and now sit alongside the link to the later Germany improvement. [Command defect ledger](../bugs-commands.md).
- Unindexed diff already has bounded pair workers and releases oversized decode scratch. The generic pipeline counts dispatched extension blobs, while the pair feeder filters them before dispatch. Both counts describe tasks. The backlog now calls for decompression observations when comparing reader paths. [Reader defect ledger](../bugs-format.md).
- Germany raw is registered and the extract bench still lacks force forwarding. The multi-region subdivision classifier has a dense-column interface used for bbox-only dispatch. Mixed and polygon plans feed it through element iteration. The backlog now names the actual routes.
- The derive backlog now distinguishes the four summary-eligible ordinary pairs from the verifier-written omission model. The geocode ordered-consumer and serial buffered cat rulings are pinned at their decision sites with narrow reopen conditions.
- Simplify now records the instrumented descriptor estimate alongside the later clean plain-output phase peak. Gzip's measured peak was dominated by rendered input batches.
- The landed scoped-validation, sparse all-node and atomic pass 0, geocode stage A, diff borrowed views, and verifier producer, frame audit and summary changes are accounted for where they constrain remaining work. The diagnostic remains attached to the Part B checkpoint.
