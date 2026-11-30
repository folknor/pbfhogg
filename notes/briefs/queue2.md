# Performance queue at 361ff996

Audited HEAD `361ff99602f12672fc61d01f31a83a00c677affe` on bygg against
[the findings](../performance.md), [the first queue](queue.md), the code and
the recorded trials. Timing and byte figures below are from bygg at the
named commit or its recorded trial unless specified. A phase time is a
ceiling on a saving. Worker-seconds and logical scratch traffic describe
different costs from elapsed time and physical I/O. In verifier records,
fresh means the reference cache was bypassed. Input residency is separate.
No new runs were needed for this audit.

## Completed

### 1. PERF-015 - Range-merge cat dedupe ways on the existing two-input slice

**KEPT.** On bygg against `361ff996`, the warm Denmark grow pair saved
73.1% and 68.4% wall with one admitted way component and 52 ranges. It
spilled 730 MB for ways after retiring the node spill, keeping the 4 GiB
peak cap. The same positive, disjoint per-source admission covers ways.
The new cuts keep each ID together and align with the sweep's output block
boundaries. [Measurements and checks](../../reference/performance/cat.md#bounded-way-range-dedupe-bygg-2026-11-30-against-361ff996).

### 2. PERF-030 - Frame external ALTW replies before stage 3 scatter

**KEPT.** On bygg against `1070c8d8`, indexed Germany saved 1.647 GB
of reply scratch in each direction (23.5%). Total scratch writes fell
13.3%. The warm wall pair was 13.749 s for A and 13.976 s for B, with
241 ms more in checked stage 2 finish and 70 ms less in streaming.
The compact table join frames one-byte destination deltas with explicit
fixed records for single replies and fixed-format fallback for wide keys,
wide slot buckets and the pin-counting prepass. No frame exceeds the
old record bound, so the scratch precheck still charges 23 bytes per
ref plus file slack. Stage 3 validates committed bytes, counts and
distinct destinations before publishing each bucket.
[Measurements and checks](../../reference/performance/add-locations-to-ways.md#compact-external-reply-frames-bygg-2026-11-30-against-1070c8d8).

### 3. PERF-076 / PERF-064 - Read the four cold derive roundtrip listings once each

**KEPT.** On bygg against `e07f1b30`, the shared walk halves the cold
Denmark OSC verifier's comparison reads from 28.83 GB to 14.42 GB and
cuts median wall from 36.9 s to 26.9 s. The decoder count and sampled OPL
scratch peak match. The verifier compares four separate osmium decodings
byte for byte, with one strict object-order cursor and the existing ordered
pair judgments. Summary hits use their existing gates. Oversized or
unequal streams and diagnostic cases use the original pair comparisons,
including the independent omission model on a discrepancy.
[Measurements and checks](../../reference/performance/verifier.md#shared-cold-derive-roundtrip-read-bygg-2026-11-30-against-e07f1b30).

### 4. PERF-025 - Route uncovered sparse ALTW refs to signed-chunk owners

**KEPT.** On bygg against `fa7845ed`, two Denmark `scattered-refs`
pairs cut wall by 30.0% and 23.1% and halved pass 0. Both baselines spent
93 ms in the caller's serial spill union. The owners' queues peaked at
1,179,648 and 1,212,416 bytes of ref capacity. The warm Japan control had
zero spills and 1.3% more wall. Each signed chunk has a single owner for
all admitted producers. The owners retain dense promotion and merge their
disjoint chunks after settlement.
[Measurements and checks](../../reference/performance/add-locations-to-ways.md#signed-chunk-owners-for-sparse-pass-0-bygg-2026-11-30-against-fa7845ed).

## Work gated by a decision or a missing workload

The NEEDS-DECISION entries below were walked with the maintainer on
2026-11-30. Each finding in [the findings](../performance.md) now carries a
"Maintainer recommendation (2026-11-30)" paragraph, a recommendation rather
than a ruling, and those paragraphs supersede the open questions here. The
GeoParquet and raw-position entry under PERF-023 is not performance work
and is dropped.

Ordered by the likely return on the next bounded step. NEEDS-INPUT names
the missing workload or facility, including workloads that can be built
on bygg. NEEDS-DECISION names the trade the maintainer would have to fund
or accept. Recorded negative trials stay closed in their measured shape.

### PERF-034 - Located apply routing

- **NEEDS-DECISION. Skip node blobs with no base coordinate request and
  revisit a bounded ordinal join for requested IDs.** Denmark one-way
  `apply-one-way` against `fa8e3c81` fell from 6,562 node decodes to one
  and 493-495 ms to 320 ms in a diagnostic. HEAD still decodes every
  node in locations mode, through `run_scanner` and the node coordinate
  path. Decide whether to permit unchecked coordinates in bypassed
  bodies, or require a validation proof bound to the exact base and
  carry its cost. Under the existing contract and without such a proof,
  keep the full decode. Only price the positional join after making this
  choice, with numeric range tests for negative requests. [Scanner](../../crates/lib/src/commands/apply_changes/scanner.rs),
  [sparse requests](../../reference/performance/apply-changes.md#sparse-location-requests-and-osc-way-lookups-bygg-2026-11-29-against-fa8e3c81).
- **NEEDS-DECISION. Persist a reverse node-to-way dependency index across
  a daily chain.** Germany `b75e6cf7` at `29ff24a1` searched 4,013
  refresh candidates. The probe identified 3,400 skippable decodes and
  took 3.522 s and 4.83 GB logical arrays to build. It needs roughly
  470 ms per apply over eight feeds before persistence and frame
  remapping. HEAD still routes the refresh population to way probes.
  Decide whether to fund exact-base validation, on-disk postings,
  identity remapping and atomic publication as a supported lifecycle.
  Price the 3,400 skips alone on the existing Germany located chain
  first, and stop if the chain cannot repay the build and maintenance.
  [Refresh measurements](../../reference/performance/apply-changes.md#reverse-way-dependency-index-budget-bygg-2026-11-29-29ff24a1).

### PERF-061 / PERF-001 / PERF-004 / PERF-059 - Cold reads, leased payloads and discovery

- **NEEDS-DECISION (061). Parallelize cold indexed diff body reads while
  keeping the unit planner ordered.** Germany at `d272fa86` spent 3.38 s
  reading 9.49 GB and 2.32 s in steady planner refill waits. Startup
  overlap landed in `60315294` for a 5.4% cold wall saving. Warm common
  Denmark had only 17.5 ms of steady planner wait. At HEAD,
  `FrameCursor::advance` validates the descriptors in order and
  `next_of` obtains bodies for the planner. Decide whether to fund a
  cold-specific bounded body reader experiment on the existing indexed
  Germany pair, including buffered and direct parity. The earlier
  sequential direct-reader concurrency trial had a different workload
  but argues for measuring issue throughput before adopting a queue.
  [Frame cursor](../../crates/lib/src/osc/merge_join.rs),
  [unit driver](../../crates/lib/src/commands/diff/units.rs),
  [planner split](../../reference/performance/diff.md#indexed-planner-and-ordered-head-waits-bygg-2026-11-29-d272fa86).
- **NEEDS-DECISION (001, 004). Lease input extents and reuse probe-resident
  bytes in a dense reader.** Germany direct index integrity at
  `884f0680` (`1ddbb6ee`)) attributed 291 ms to the aligned scratch copy
  of 1.667 s. At `29ff24a1` (`5459fc65`)) the reader copied 4.746 GB
  of bodies. There is no measured buffered lease saving. HEAD still
  fills owned frames, and the streamed schedule hands descriptors to
  workers that read separately. Decide whether to fund the shared
  ownership change for one regular-file adopter, beginning at index
  integrity or a dense streamed projection. Keep byte-based lease
  admission, a crossing-frame copy path, raw-block lifetime and
  ordered short-read/truncation/cancellation handling. The old wide
  transfer and four-reader patches leave the copy in place.
  [Direct reader](../../crates/lib/src/read/direct_reader.rs),
  [header walker](../../crates/lib/src/read/header_walker.rs),
  [read and copy split](../../reference/performance/read-pipeline.md#direct-frame-allocation-and-header-copy-bygg-2026-11-29-884f0680).
- **NEEDS-DECISION (004). Stream another paid header walk into workers or
  keep a command-local executing catalog where later phases can reuse it.**
  On indexed Germany the kept cold gains were 17.3-18.0% for time-snapshot
  (`99b31fdb`), 9.4-10.1% for all-kind cat clean (`4f23e216`)),
  13.8-14.7% for a PBF ID list (`60b8230c`)) and 33.8-34.3% for unfiltered
  inspect tags (`e8fb9b9b`)). Forced raw inspect nodes and repack saved
  33.2-33.8% and 10.3-10.8% (`60a723ad`, `42be8325`)). HEAD has these
  routes, preserves completed schedules for the filtered inspect and
  indexed repack cases, and maintains late framing refusal precedence.
  Decide which additional production workload is worth profiling.
  External ALTW is a candidate with about 1.22 s cold versus warm
  metadata spread against `68ebf4d8`, and uses global sizing and bucket
  planning before the join. Geocode already shares one discovery walk.
  Require a phase that can actually start before global facts are known.
  [Schedule producer](../../crates/lib/src/scan/classify.rs),
  [read history](../../reference/performance/read-pipeline.md#streaming-a-dense-projection-schedule-bygg-2026-11-29-against-5592cd50),
  [ALTW metadata split](../../reference/performance/add-locations-to-ways.md#compact-external-request-frames-bygg-2026-11-30-against-68ebf4d8).
- **NEEDS-INPUT (004). Persist an exact-file frame directory or use it
  for parallel first discovery.** The latest standalone discovery
  bound is 1.268 s cold and 33 ms warm for the same single walk
  (`29ff24a1`, runs `9d8c455e` and `bce0be27`). Streamed snapshot
  already overlaps this walk. HEAD's next header still depends on the
  previous frame length. Need a repeated cold consumer or update chain
  that keeps reusing the exact same input bytes and pays enough to
  justify validating and publishing the directory. A changed base
  requires a new bound directory. [Discovery split](../../reference/performance/time-filter.md#discovery-split-at-29ff24a1-bygg-2026-11-29).
- **NEEDS-DECISION (059). Borrow raw pread payloads and, separately, give
  owned blocks a payload lease.** The inspect projection saved
  1.252 GB of copies and 5.2-11.5% on Denmark uncompressed against
  `08dd2a13`. HEAD borrows on that projection, while
  `decompress_blob_raw` still extends a Vec and owned blocks still need
  their offset tables. No caller-specific pread or owned-copy bound is
  recorded. Decide whether uncompressed use is common enough to profile
  a pread caller on the registered replica first. Only pursue owned
  blocks if their own copy and retention budget warrants it.
  [Raw decoder](../../crates/lib/src/read/decompress.rs),
  [block ownership](../../crates/lib/src/read/block.rs),
  [inspect trial](../../reference/performance/read-pipeline.md#borrowing-uncompressed-inspect-payloads-bygg-2026-11-29-08dd2a13).

### PERF-031 / PERF-032 / PERF-033 / PERF-009 / PERF-028 - External ALTW staging

- **NEEDS-DECISION (031). Replace more of the stage 3 to 4 coordinate
  scratch handoff with whole-blob, output-ordered assembly.** `9550e5f1`
  removed 576 MB each way at comparable streaming wall on Germany,
  admitted 58 of 256 buckets and raised streaming anon by 562-608 MiB.
  Against `68ebf4d8` about 1.976 GB of coordinate files remained.
  HEAD's nonblocking 512 MiB allowance falls back to encoded files for
  misses and keeps bounded straddlers and a full fallback space charge.
  The earlier pairs had zero router readiness park. Decide whether a
  further scratch-only reduction warrants more resident memory or a
  whole-group scheduler. Price disk traffic and writer overlap before
  changing admission. [Payload ownership](../../crates/lib/src/commands/altw/external/coord_payloads.rs),
  [kept slice](../../reference/performance/add-locations-to-ways.md#whole-blob-assembly-in-memory).
- **NEEDS-DECISION (032). Retire request extents by output group and overlap
  the producer and join phases.** `5bd0c9e4` cut 7,680 request files to
  30 and configured Pass A capacity to 960 MiB. Germany's capped warm
  pairs saved 3.8% and 5.0% against `96932b56`. HEAD finishes stage 1
  before opening stage 2, and the latter removes request files at phase
  end. No group-dependency or reread census exists after the compact
  request port. Decide whether reducing peak scratch or barrier time is
  the goal. Count the distinct key partitions and last-use extents by
  output group before designing early publication. [Stage sequence](../../crates/lib/src/commands/altw/external/mod.rs),
  [extent follow-up](../../reference/performance/add-locations-to-ways.md#external-request-extent-memory-and-writeback-follow-up-bygg-2026-11-29-against-96932b56).
- **NEEDS-INPUT (033). Encode the default-mode node prefix independently
  during stage 2.** Germany `2933ab09` at `6c6bfacc` handed off the
  node prefix in 1.63 s, with the earliest way payload at 35 ms.
  Erasing node reread and inflate prices at about 0.32 s. Overlap would
  target 34.2 assembly and 14.7 compression worker-seconds during the
  7.20 s join. HEAD's stage 4 uses tagdata claims to skip nodes where
  applicable. Need a comparable indexed, node-tagdata-bearing input
  with a measured eligible prefix and enough scratch bandwidth to
  tell whether overlap pays. Germany's recorded input lacked node
  tagdata. Preserve one owner per node blob, refusal precedence and
  bounded ordered handoff. [Stage 4](../../crates/lib/src/commands/altw/external/stage4.rs),
  [node budget](../../reference/performance/add-locations-to-ways.md#external-node-output-budget-bygg-2026-11-29-6c6bfacc).
- **NEEDS-DECISION (009). Move external stage 4 framing to the existing
  way workers.** Germany at `d9961909` recorded 4.48 summed thread-s
  of writer permit wait and 102.48 MB of writer reorder capacity.
  At HEAD stage 4 still hands ordered blocks to writer framing, but
  whole-blob scatter leases and request extents changed the overlap.
  Decide whether to target a wall win or reduced retained memory.
  Reprice the handoff at HEAD before attempting it and keep router abort,
  size-cut and writer refusal order. [Stage 4](../../crates/lib/src/commands/altw/external/stage4.rs),
  [handoff record](../../reference/performance/add-locations-to-ways.md#encode-to-writer-handoff-bygg-2026-11-29-d9961909).
- **NEEDS-INPUT (028). Refine post-pass-0 routing from real pressure and
  consider a resident-plus-spill join.** Germany at `29ff24a1` routed to
  external, referenced sparse and all-node sparse with modeled 7.4, 7.6
  and 13.2 GB budgets (`3fc02d5b`, `be9bf151`, `2c592a74`)).
  Referenced sparse used 1.809 GB of ranked capacity and a 3.319 GB
  coordinate mmap. Fixed resources selected the branch, without enforcing
  the memory budget. HEAD's `route_sorted_indexed` and
  `recheck_routes_external` still choose between complete routes. Need
  a genuinely constrained run or host where both routes are costly
  under the same flags, with occupied positive and shared chunks, negative
  charges and the current external stage peaks accounted. Then price
  one class of resident partitions. Germany's old 2.90 GB external peak
  preceded the private extents and compact request ports.
  [Routing](../../crates/lib/src/commands/altw/mod.rs),
  [fixed-resource record](../../reference/performance/add-locations-to-ways.md#fixed-resource-route-boundary-on-germany-bygg-2026-11-29-29ff24a1).

### PERF-067 / PERF-064 - Verifier cache and scratch policy

- **NEEDS-DECISION (067). Evict reference artifacts by recompute cost.**
  At `2c5dfc74` Germany displaced 17 Denmark keys (6.61 GB).
  Denmark's first return rebuilt them in 65.18 s, and the second
  returned to warm wall. Access-aged replay saved 31.4 s of known
  first-return cost, with unpriced misses on repeated switches. HEAD's
  artifact cache still trims by recency. Decide whether switching
  datasets is frequent enough to persist build cost and access age, and
  how to price old manifests or misses without an observation. Replay
  both directions at the same 20 GiB budget before changing policy.
  [Cache trimming](../../crates/verify/src/reference_cache.rs),
  [switch trace](../../reference/performance/verifier.md#cross-dataset-reference-cache-retention-bygg-2026-11-28-2c5dfc74).
- **NEEDS-INPUT (064). Persist compressed OPL records across runs.**
  At `29ff24a1`, warm Denmark degrade decoded only its reused input
  in 4.5 s. Its 5.86 GB stream compressed to 978 MB in 7.74 s and
  replayed to `/dev/null` in 2.70 s. The ideal model needs five hits.
  HEAD retains summaries across runs and keeps record files within a
  run. Latest warm streamed degrade still spent 4.6 s on decode and
  comparison. Need an exact-policy workload with five or more *real
  listing reuses*, counting cache placement, hash validation and
  eviction. Summary hits do not count. [Decoding reuse](../../reference/verify.md#decoding-summaries),
  [codec budget](../../reference/performance/verifier.md#cold-single-use-decode-and-persistent-opl-budget-bygg-2026-11-29-29ff24a1),
  [later warm control](../../reference/performance/verifier.md#streamed-drop-and-unsort-decodes-bygg-2026-11-30-against-186c13c4).
- **NEEDS-INPUT (064). Admit in-flight decodes and producers by scratch
  headroom.** Cold Germany multi-extract against `b866c948` went from
  16.22 GB to 13.59 GB peak OPL via last-use removal, while the normal
  cache ran with zero OPL scratch. HEAD's decoding budget governs idle
  bytes and retains active pins and failure evidence. Need a cold
  check and scratch limit where *live* decodes or producers still run
  out of space after the last-use and streaming changes, with peak
  phase and available bytes measured. [OPL store](../../crates/verify/src/opl_compare.rs),
  [retention record](../../reference/performance/verifier.md#extract-decoding-lifetimes-and-policies-bygg-2026-11-28-against-b866c948).
- **NEEDS-DECISION (064). Adopt streaming in another one-use judge or a
  bounded group of missing decodes.** `34c9a3e5` saved 6.4-6.5 s in
  cold Denmark repack, avoiding about 23.4 GB each way. `ffcd85bb`
  avoided another four degrade output files, also about 23.4 GB, with
  about 16% median cold wall savings. Shared input records remain
  file-backed. HEAD has singleton streaming with settled-child
  summaries and file-backed diagnostics. Its multi-process reference
  group settles before observations can escape. Apart from the
  four-pair derive item, decide which remaining judge has enough
  one-use bytes to justify an adopter. Price a single adopter first.
  Any concurrent group must bound chunks, close pipes and settle
  *all* descendants before verdicts, cache publication or failure
  fallback. [OPL comparison](../../crates/verify/src/opl_compare.rs),
  [process supervisor](../../crates/verify/src/process.rs),
  [first streaming slice](../../reference/performance/verifier.md#streamed-one-use-equality-decodes-bygg-2026-11-30-against-eaedf60f),
  [drop and unsort](../../reference/performance/verifier.md#streamed-drop-and-unsort-decodes-bygg-2026-11-30-against-186c13c4).
- **NEEDS-INPUT (064). Project FULL into reduced policies outside
  field-policies.** At `29bf38f4` the field-policies port saved
  20.5-21.1% in warm Denmark, with 30 replaced decodes and eight
  literal oracle launches. The present-member trial against
  `b866c948` saved two decodes within wall noise. HEAD has byte-exact
  projection from an already successful retained FULL decoding at
  the proven adopter. Need another check with a redundant literal
  decode on the critical path and a successful FULL reading already
  required. [Policy evidence](../../reference/performance/verifier.md#field-policy-projection-on-warm-denmark-bygg-2026-11-29-against-29bf38f4).
- **NEEDS-DECISION (064). Replace OPL transport with an independently
  libosmium-decoded record source or broaden streamed summary hashing.**
  There is no typed-adapter or parallel-hash benchmark. The closest
  live contrast is the 4.5-4.6 s warm shared decode above, and the
  cold degrade audit at `60315294` priced cross-file frame reuse
  at only 1.17 s before proof costs. HEAD uses settled osmium OPL
  streams, run-local keyed files and digest shortcuts on eligible
  comparisons. Decide whether a new libosmium dependency and record
  ABI are worth supporting, and whether the existing summary equality
  contract suffices. Start only with a named consumer whose remaining
  record work is material. Preserve format/header interpretation,
  occurrence order, renumber attribution and failure listings.
  [Verifier contract](../../reference/verify.md#decoding-summaries),
  [frame audit](../../reference/performance/verifier.md#cross-file-frame-payload-reuse-in-cold-degrade-bygg-2026-11-29-60315294).

### PERF-079 / PERF-081 - Verifier OSC work

- **NEEDS-DECISION (079). Overlap pbfhogg producers across real merge
  modes.** At `337f2de9`, about 7 s was the ideal across-mode ceiling,
  ignoring contention. Within-mode overlap was capped at 1.16 s.
  Latest fresh Germany with listing scratch at `68ebf4d8` took
  50.3 s in `1795999906-248-42f5f07ba0721d81`. HEAD's case driver
  still stages and judges variants in order. Decide whether to permit
  across-mode concurrent producer load in this verifier and how much
  CPU and scratch it may occupy. Keep fixed report order, earliest
  refusal and the first-regression witness. [Driver](../../crates/verify/src/checks/merge_changes.rs),
  [overlap and parity record](../../reference/performance/verifier.md#merge-changes-xml-scans-and-parity-bygg-2026-11-28-against-337f2de9).
- **NEEDS-DECISION (079). Read XML once and join strict scan facts with
  osmium body records.** Reusable scratch is already in HEAD at
  `68ebf4d8`. Latest final listing build was 7.4 s in the 50.3 s run
  above. Reading and inflating the verifier's XML copy priced at
  2.23 s in the earlier probe. Osmium cat still takes about 16 s.
  `verify_change_listing` still parses XML beside the separate
  osmium result. Decide whether up to roughly 2 s of saved redundant
  XML work warrants a grouped pipeline with an independent body
  decoder. Keep exact attribute presence, actions, signed identity,
  ordinal and first-error semantics. [Listing builder](../../crates/verify/src/verify_change_listing.rs),
  [latest attribution](../../reference/performance/verifier.md#osc-listing-scratch-bygg-2026-11-30-against-f90e58a6).
- **NEEDS-DECISION (079). Build typed histories once and reuse them
  across replay and simplify cases.** Germany's independent models took
  about 2.9 s total in the `f90e58a6` record. The earlier replay model
  alone took 1.602 s at `337f2de9`. HEAD `model` still sorts
  occurrence descriptors and seeks to survivor text. Decide whether
  to fund a shared typed history as part of a larger listing change.
  The replay-only rewrite has a roughly 3% ceiling before replacement
  cost. Preserve permissive delete bodies, the first regression by
  input position, and signed survivor order. [Model](../../crates/verify/src/checks/merge_changes.rs),
  [latest phase split](../../reference/performance/verifier.md#osc-listing-scratch-bygg-2026-11-30-against-f90e58a6).
- **NEEDS-DECISION (079). Substitute normalized serial simplify parity
  for duplicate listing work.** Auto and jobs=1 both passed independent
  listing parity at `337f2de9`, with different section boundaries.
  Latest listing comparisons totaled about 1.6 s for the whole
  Germany check. There is no normalized shortcut bound. HEAD still
  independently judges simplify output and exact decompressed default
  parity. Decide whether the verifier should accept a normalized
  comparison gate and which work that gate can replace. Keep metadata,
  action, delete bodies and both first-regression checks.
  [Parity record](../../reference/performance/verifier.md#merge-changes-xml-scans-and-parity-bygg-2026-11-28-against-337f2de9).
- **NEEDS-INPUT (081). Share ordered tags-filter replay for large OSC
  listings.** Germany OSC 4705 at `1462b002`
  (`1795927616-90-71e63345e76c2b12`) spent 17.7-19.7 ms per replay
  in 1.9 s, with 23.72 MB input OPL. HEAD checks each expression and
  ordered action stream separately. The landed PBF oracle subset
  addresses a different path. Need a verifier-sized large change
  listing with repeated replay that materially moves wall, for example
  a representative multi-day Germany listing available as one bound
  OSC input. Keep independent expression decisions and delete bodies.
  [OSC cases](../../crates/verify/src/checks/tags_filter_osc.rs),
  [replay record](../../reference/performance/verifier.md#tags-filter-reference-subsets-bygg-2026-11-29-1462b002).

### PERF-019 / PERF-007 - Extract frame reuse and packing

- **NEEDS-DECISION (019). Extend retained node frames to polygon,
  mixed-region and over-64-region multi-extract.** Indexed Germany's
  five-bbox case saved 12.7-14.1% against `a7296cf0`. At HEAD,
  `multi_dep` still gates frame speculation on all-bbox, at most 64
  regions and a fully indexed write schedule. `361ff996` made
  polygon classification cheaper across all routes, changing the cost
  of avoiding a second pass. No reuse bound for these shapes exists.
  Decide which shape has priority. Count eligible isolated node frames
  and retained bytes after classification on the existing municipal
  polygons before widening the gate. Over-64 needs a fan-out witness
  that can price larger masks and admission. [Speculation gate](../../crates/lib/src/commands/extract/multi_dep.rs),
  [node reuse record](../../reference/performance/multi-extract.md#node-frame-reuse-in-five-indexed-bbox-extracts-bygg-2026-11-28-against-a7296cf0),
  [polygon update](../../reference/performance/extract.md#polygon-columns-in-simple-and-unsorted-extract-bygg-2026-11-30-against-7f56139b).
- **NEEDS-DECISION (019). Reuse retained frames on fully unindexed
  sorted multi-region input.** Berlin raw single smart saved 8.8-9.0%
  against `d75a6087`, with 39,569 of 53,654 node-bearing frames
  retained. The single-region path records observed extents.
  HEAD multi still requires every write entry indexed before it starts
  retaining. Decide whether forced raw multi-extract is a priority
  and census isolated node-only frames on raw Germany. Reuse the
  single-region extent proof while keeping mixed-kind frames and all
  destinations' possible completion IDs in the exclusion check.
  [Isolation proof](../../crates/lib/src/commands/extract/node_frames.rs),
  [single raw record](../../reference/performance/extract.md#retained-node-frames-on-sorted-unindexed-input-bygg-2026-11-29-against-d75a6087).
- **NEEDS-INPUT (019). Retain frames on partially indexed single
  complete/smart input.** Same 8.8-9.0% raw Germany precedent
  against `d75a6087`, with no mixed-index timing. HEAD cannot use
  observations only from classified frames as the isolation proof
  when indexed frames were skipped by bbox. Need an accepted sorted
  mixed-index fixture with skipped indexed extents, an independent
  oracle and cross-blob duplicate IDs that exercise the proof. Establish
  which entry point accepts the fixture before pricing reuse.
  [Single dependency path](../../crates/lib/src/commands/extract/mod.rs),
  [retention logic](../../crates/lib/src/commands/extract/node_frames.rs).
- **NEEDS-INPUT (019). Retain one destination's frame while another
  still needs the source decode.** HEAD's `RetainedNodes` and write
  consumer require safe reuse for the whole source blob. The
  measured indexed five-bbox run reused all destinations for 36,939
  source blobs. The old per-region *raw passthrough* trial
  `57b01f9` disproved a general large gain. Need a mixed geometry
  or completion-skew input where avoided per-region rebuild work
  remains material with the common decode still paid.
  [Multi write path](../../crates/lib/src/commands/extract/multi_dep.rs),
  [partial reuse history](../../reference/performance/multi-extract.md#partial-per-region-node-blob-passthrough-disproved-commit-57b01f9-2026-04-20-plantasjen).
- **NEEDS-DECISION (007). Share equal selections before building, or
  pack across source blobs without re-decoding.** The skewed Denmark
  witness at `72258dc8` found 1,999 identical rebuilt groups and
  only 0.308 worker-s of repeated framing. At `1d2bed18` synchronous
  tail packing cut Germany bytes 17.2-35.5% and increased wall
  74.9-100.6%. HEAD still frames per source blob and destination.
  Decide whether smaller output is a product goal even with extra
  buffering or different rebuilt cuts. Require a count of cheaply
  recognizable pre-builder equal memberships or a bounded plan that
  packs while building. Keep raw frame positions and history versions.
  [Framing](../../crates/lib/src/commands/extract/multi_fused.rs),
  [sharing census](../../reference/performance/extract.md#identical-rebuilt-batches),
  [packing re-judgment](../../reference/performance/extract.md#multi-extract-output-re-judgment-bygg-2026-11-29-against-1d2bed18).
- **NEEDS-INPUT (prior PERF-021). Isolate an actually blocked output
  destination.** The skewed Denmark target held 79.3% of bytes and
  gained 0.0-1.1% from its private queue at `72258dc8`. The later
  Germany port still had mixed/negative phase results. HEAD writes
  regions through the ordered consumer. The configured source and
  scratch on bygg are on the same NVMe device. Need an independent
  slow destination or a controlled throttle with measurable blocked
  writes on the shared consumer and measured sink throughput.
  [Ordered consumer](../../crates/lib/src/commands/extract/multi_fused.rs),
  [queue re-judgment](../../reference/performance/extract.md#destination-queues).

### PERF-015 / PERF-007 / PERF-014 / PERF-013 - Remaining merge and encoder work

- **NEEDS-DECISION (015). Build the final sort spill during pass 1.**
  Denmark `chained` (`a10663f4` at `7476cd59`) inflated 12,487
  frames twice, with a 392 ms pass 1 in 3.106 s. The later retention
  trial at `5bd0c9e4` saved 3,205 inflates on Denmark
  `sort-wide-overlap`, gaining 0.2-0.7% warm wall at about 512 MiB
  more peak anon. HEAD still indexes then plans then prepares
  the range spill. Decide whether to fund a different representation
  that writes a final run during proof, with no construction charge
  to passthroughs and original pass-1 refusal precedence. The rejected
  lookahead is a bound on retention, while the earlier 392 ms is a
  loose ceiling for all pass-1 work on a different shape.
  [Sort driver](../../crates/lib/src/commands/sort/mod.rs),
  [trial](../../reference/performance/sort.md#bounded-pass-1-decoded-block-reuse-trial-bygg-2026-11-29-against-5bd0c9e4).
- **NEEDS-INPUT (015). Splice safe whole blobs inside a connected
  overlap component.** HEAD plans passthroughs and rewrites at
  component boundaries. `8623a96d` saved about 87% on Denmark
  `sort-wide-overlap` against `5a554654`, spending 2.09 GB of
  spill. The separate-input self-content dedupe probe at
  `c2ad5979` found zero complete rebuild-frame matches. There is no
  current census of safe whole-frame fences *inside* a component.
  Need a wide-bridge workload with enough fully validated,
  noncompeting stretches, and a byte and wall estimate after the kept
  range merge. Require a proof against all unopened and active heads,
  including equal IDs and claim validation.
  [Component planner](../../crates/lib/src/commands/blob_merge.rs),
  [sort fixture](../../reference/performance/sort.md#wide-node-overlap-on-denmark-bygg-2026-11-29-against-5a554654).
- **NEEDS-INPUT (015). Extend dedupe ranges beyond the two-input way
  slice.** The kept way port leaves 121-126 ms after the way merge on
  the grow pair, including spill teardown and relations. Need a timed
  workload dominated by a residual case before broadening eligibility
  to aliasing, signed or overlapping intra-source ranges, relations or
  wider fan-in. Extend the history and spill-limit fixtures to each new
  case. [Eligibility](../../crates/lib/src/commands/blob_merge.rs),
  [warm grow pairs](../../reference/performance/cat.md#bounded-way-range-dedupe-bygg-2026-11-30-against-361ff996).
- **NEEDS-DECISION (007, 014). Carry source SIDs and wire spans across
  ordinary rewrites.** Denmark `1k` grow against `c9ff3a2d`
  measured roughly 2.1 destination interning worker-s in 7.53 s of
  slice encoding, with source lookup near the floor. Dedupe's local
  dictionary-only ceiling was 175 ms, about 2.1% of the then-wall
  (`1a505c6c` at `29ff24a1`)), before paying lookup costs. HEAD
  resolves semantic tags, users and roles through the builder in
  ordinary repack and sweeps, even where packed refs now carry through.
  Decide whether grow-heavy use justifies source-keyed SID translation
  alongside metadata preservation and field copying in one adopter.
  Use grow to price reusing the map within each output dictionary.
  Revisit clean/shrink and multi-source sweeps only where combined
  removals are material. [Repack partitions](../../crates/lib/src/commands/repack/partition.rs),
  [builder](../../crates/lib/src/write/block_builder.rs),
  [grow profile](../../reference/performance/repack-degrade.md#repack-grow-string-costs-bygg-2026-11-28-c9ff3a2d).
- **NEEDS-INPUT (007). Preserve packed runs or translated dictionaries
  in another retained-subset writer.** Time-snapshot's packed runs
  at `7bc83bbd` saved 15.7% warm Germany against `41f3d624`.
  On the already measured sparse tags-filter and smart extract at
  `ec55aa9f`, rebuild cost priced at about 9 and 57 ms, respectively.
  Pre-seeding the tag case grew its compressed frames from 30.4 to
  200.3 MB. HEAD's selective writers still rebuild through semantic
  fields. Need a different dense retention workload with sufficiently
  long runs and enough retained fields to repay SID remap and source
  pinning. [Snapshot precedent](../../reference/performance/time-filter.md#copying-packed-snapshot-runs-bygg-2026-11-29-against-41f3d624),
  [subset ruling](../../reference/performance/extract.md#smart-berlin-extraction-and-source-dictionary-size-bygg-2026-11-29-ec55aa9f).
- **NEEDS-DECISION (013). Assemble ordinary way and relation wire
  fields directly, with iterator/column input where it pays.**
  `d877f634` measured about 6.1-6.2 way-ref worker-s out of 23.5 s
  of reconstruction. The implied complete-ref-elimination ceiling was
  2-2.8% wall. Relation work was smaller. HEAD stages nested bytes
  inside the ordinary builder and lends the completed encoder buffer.
  The latest dense-column port measured a different path. Decide
  whether to fund wrapper/copy-only attribution on ordinary output
  before changing the builder. A field-only ref trial is already closed.
  [Builder](../../crates/lib/src/write/block_builder.rs),
  [ordinary profile](../../reference/performance/write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634).
- **NEEDS-INPUT (013). Remove the plain shadow for optional dense
  node output.** Germany shrink repack `5bc1a883` at `29ff24a1`
  took the optional route zero times among 499.7 million elements.
  HEAD's packed columns can size the dense candidate directly, while
  `shadow_plain` still stages the plain alternative. Need a
  metadata-sparse fixture that hits both arms often enough to
  profile shadow work, including exact wrapped-size ties.
  [Builder](../../crates/lib/src/write/block_builder.rs),
  [zero-use profile](../../reference/performance/write-pipeline.md#partial-node-sizing-in-shrink-repack-bygg-2026-11-29-29ff24a1).

### PERF-003 / PERF-012 / PERF-008 - Output representation

- **NEEDS-DECISION (003, 012). Carry encoded body allocations through
  frame headers and positional writes, then price aligned extents.**
  Germany direct uncompressed repack `87e29028` at `accfa1bb`
  spent 600 ms summed framing assembly, 282 ms packing aligned
  buffers and 2.69 s in aligned writes out of 3.376 s wall. HEAD
  already lends uncompressed encoder storage to framing, then fills
  contiguous frames and repacks direct writes. Decide whether to
  fund a one-adopter ownership port beginning with uncompressed
  repack. Prove prefix, boundary, exact tail length and failure
  handling before generalizing the recipe or changing direct I/O.
  [Writer implementation](../../crates/lib/src/write/pipeline.rs),
  [assembly and packing](../../reference/performance/write-pipeline.md#uncompressed-repack-assembly-and-packing-bygg-2026-11-29-accfa1bb).
- **NEEDS-DECISION (003). Compose header edits and pinned source-body
  ranges for indexed/type-filtered cat, explicit reindex and seekable
  header-only degrade.** HEAD's cat passthrough/filtered paths forward
  kept frame bytes, and reindex/degrade build replacement framing
  around copied bodies. Indexed Germany cat close work was substantially
  relieved by `69cd67db` (3.0% cold and 10.7-29.7% warm gains).
  Degrade direct fill at `e7499cb7` was 1.307 s versus 1.321 s at the
  twelve-pair median. Raw cat reframe at `e3646ded` was about 1.2%
  of sampled worker time. Decide whether measured copy or allocation
  savings after writeback justify a new mixed header/range sink. Start
  with one regular-file adopter and preserve streamed framing,
  truncation and validation behavior. ALTW immutable-frame transport
  has no paid adopter yet (external keep-untagged read/allocation
  was 307 ms or 2.3% at `e08d4f00`, with sparse relation reads 17 ms).
  [Cat](../../crates/lib/src/commands/cat/mod.rs),
  [degrade](../../crates/lib/src/commands/degrade/mod.rs),
  [buffered writeback](../../reference/performance/write-pipeline.md#staged-single-buffered-writeback-bygg-2026-11-29-against-42be8325),
  [degrade re-judgment](../../reference/performance/repack-degrade.md#header-only-degrade-direct-fill-bygg-2026-11-29-against-e7499cb7).
- **NEEDS-DECISION (003, 012). Generalize range scheduling and
  io_uring execution.** On the Denmark one-way fixture at
  `29ff24a1`, four requests copied 768 MB. The 32 MiB port split them
  into 25 and moved wall in opposite directions (-40.8%, +13.7%),
  at 3.3-4.3 times summed write work. HEAD coalesces apply runs and
  the io_uring sink copies a source range into registered buffers
  on one writer thread. Decide whether an io_uring-specific range
  workload merits separately pricing source preads and packing.
  For buffered apply the fixed-size extent patch is already closed.
  Balanced aligned read/write should be part of a paid ownership
  change, with completion proof before publication.
  [io_uring sink](../../crates/lib/src/write/uring_writer.rs),
  [one-way range trial](../../reference/performance/apply-changes.md#sparse-apply-copy-extents-bygg-2026-11-29-against-29ff24a1).
- **NEEDS-DECISION (008). Size packed-source apply output by encoded
  bytes.** `4da96e8f` framed about once per rewritten Germany
  source blob, versus about 33 times in the historical planet
  workload. Non-codec framing was 0.22% of codec time on both.
  HEAD applies the documented 8,000-element cuts and wire/builder
  overflow checks. Decide whether packed-source codec or output
  savings are worth changing that cap. A candidate needs material
  measured compression or byte savings, plus coverage of wire,
  fallback, creates and oversize recovery. [Apply contract](../../docs/cli/commands.md#apply-changes),
  [encoded-byte attribution](../../reference/performance/apply-changes.md#encoded-byte-cuts-bygg-2026-11-28-4da96e8f).

### PERF-053 / PERF-055 / PERF-056 / PERF-023 - Geocode and export

- **NEEDS-INPUT (055). Price a reused cold geocode index before
  page-local geometry or a hierarchy rewrite.** The latest Germany
  warm directory port `286336a8` against `9550e5f1` moved median
  best latency from 13.46 to 13.19 us/query. Profile B
  `1be444b5` still spent 2.84 s in level searches out of 5.38 s in
  `Reader::query` across 400,000 queries, with zero major faults.
  HEAD retains level walks, segment indirection and source-ordered
  geometry. The stock bench builds the index and warms exact query
  points. Need a reusable index and a cold page-fault-representative
  query corpus, measuring open separately from lookup. Start with
  one candidate class and preserve raw occurrence order, ties,
  interpolation indices and conservative distance bounds.
  [Reader](../../crates/lib/src/geocode_index/reader.rs),
  [query harness](../../benches/build-geocode-index/geocode-query.lua),
  [prefix measurements](../../reference/performance/geocode.md#cell-id-prefix-directory-bygg-2026-11-29-against-9550e5f1).
- **NEEDS-INPUT (053). Prepare per-cell ring edges and parity for
  unflagged admin entries.** Borrowed ring traversal at `0ab584e8`
  gained about 26% against `7f1c5c59`. Latest warm Germany prefix
  profile B `1be444b5` still spent 2.38 s in ranked admin, including
  fast cases. HEAD tests rings from mapped vertices and has a
  distinct antimeridian retry path. Need a boundary-heavy reused
  query corpus separating unflagged ordinary and crossing rings
  from accepted cell flags, then a scan-only bound before changing
  the index format. Include holes and exact ranking.
  [Ring traversal](../../crates/lib/src/geocode_index/reader.rs),
  [ring measurements](../../reference/performance/geocode.md#admin-containment-reads-stored-rings-directly-bygg-2026-11-28-against-7f1c5c59).
- **NEEDS-INPUT (056). Replace the geocode way store with bounded
  resolved geometry batches.** At `d7f0f6e2` the Germany resident-street
  trial removed 17.8% of the 923 MB store and lost 6.4% warm wall,
  with Pass 2a about 300 ms slower in both candidate cells. HEAD
  still writes the compact store in Pass 1.5 and resolves it in
  Pass 2b after visiting all address nodes. Need a workload where
  staging bytes cause real I/O pressure, or a specifically priced
  alternative that removes the measured node-pass cost. The external
  bucket/slot alternative has no measured bound. Preserve conflicts,
  gaps, interpolation completeness and all-node address extraction.
  [Pass 1.5](../../crates/lib/src/geocode_index/builder/pass1_5.rs),
  [Pass 2](../../crates/lib/src/geocode_index/builder/pass2.rs),
  [rejected port](../../reference/performance/geocode.md#shared-sparse-coordinates-and-resident-street-staging-bygg-2026-11-29-against-d7f0f6e2).
- **NEEDS-DECISION (023). Feed resolved external ALTW ways to export.**
  The kept sparse Germany route at `d7f0f6e2` saved 52-53% in
  both selective Berlin pairs and 8-35% for full ways against
  `b3c7f14d`. The Berlin baseline staged 5.486 GB for 147 MB of
  GeoJSON at `861a8dc3`. HEAD's located export dispatch forces
  sparse and hands off checked way blocks. Decide whether to support
  large located exports that need the external engine. If so, price
  selective and full output on a sorted indexed workload where
  auto ALTW naturally chooses external, splitting stage 4 framing
  and both output writes. Forced external Germany can isolate the
  pipeline costs before authorizing a larger run.
  [Current handoff](../../crates/lib/src/commands/export/located.rs),
  [export measurements](../../reference/performance/export.md#direct-sparse-altw-sink-bygg-2026-11-29-worktree-at-b3c7f14d).
- **NEEDS-DECISION (023). Expose raw resolved positions or add a
  GeoParquet sink.** No geometry-only handoff or GeoParquet
  performance bound exists. The closest result is the already kept
  sparse GeoJSON improvement above. HEAD exports by decoding the
  checked way block in `located`. Decide whether GeoParquet is a
  product feature, which geometry and schema contract to support,
  and whether its adopter needs a new handoff. A direct raw path
  must preserve size checks, all-way missing-ref accounting and
  ordered delivery. [GeoParquet design notes](../geoparquet-export.md),
  [located export code](../../crates/lib/src/commands/export/located.rs).

### PERF-006 / PERF-041 / PERF-042 - Decode, validation and tag counting

- **NEEDS-DECISION (041). Advance dense OSC output across gaps without
  constructing skipped rows.** Indexed Germany at `40b18036` counted
  344 million skipped rows, with 206,000 in clipped prefixes. Nonzero-skip
  calls took 10.29 worker-s *including returned rows*. HEAD shares
  accepted new-side bytes and tables, while `ElementCursor::output_at`
  still advances a full iterator with `.nth(skip)`. Decide whether to
  pay for skip-only attribution before writing a dense column kernel.
  Price delta and tag accumulators after validation. Keep the emitted
  row, metadata presence and refusal order. [Cursor](../../crates/lib/src/osc/merge_join.rs),
  [probe](../../reference/performance/diff.md#full-element-reads-for-indexed-osc-bygg-2026-11-28-against-40b18036).
- **NEEDS-DECISION (006). Avoid advancing rejected dense values in
  one-pass tags-filter.** At HEAD `tags_filter_single_pass` filters
  decoded blocks through dense row iteration. Its primary-highway
  control at `d9961909` spent 841 ms waiting for decoded results and
  1.5 ms on writer credits. Rejected-node advancement has no isolated
  bound. The two-pass 19% gain against `67510574` does not price it.
  Decide whether to profile a selective node predicate after blob
  pruning. Keep strict accumulator replay and retained-row validation.
  [Single-pass route](../../crates/lib/src/commands/tags_filter/mod.rs),
  [tags-filter measurements](../../reference/performance/tags-filter.md).
- **NEEDS-DECISION (006). Reuse extract group framing across classify
  and write.** Raw Berlin single frame reuse saved 8.8-9.0% against
  `d75a6087`, removing complete rereads. No framing-only bound exists.
  HEAD's projection scratch is per worker and the write phase
  reconstructs framing on surviving rereads. Decide whether to profile
  group-table work on a remaining complete-ways case after column
  classification and retained frames. Price table reuse and its pinned
  bytes separately from second inflates. [Extract](../../crates/lib/src/commands/extract/mod.rs),
  [block layout](../../crates/lib/src/read/block.rs),
  [validation record](../../reference/performance/extract.md#consumer-scoped-validation).
- **NEEDS-INPUT (006). Generalize validating projections or fuse packed
  validation, prefix sums and consumers.** The latest kept local
  variants saved 4.6% for resident Germany IDs against `12ce23ab`,
  3.7% for cold Germany indexed text against `bc183a76`, and about
  0.50-0.56 s in unsorted Denmark polygon selection against `7f56139b`.
  Geocode dense validation plus replay had a 103 ms ceiling at
  `bd508d77`. HEAD combines full validation and scoped projections,
  and some checked spans still replay. Need a separate adopter showing
  material repeated field work on its own path, such as a ref scan or
  metadata summary. No general SIMD or unified raw-scan speedup is
  measured. Keep results provisional through original block acceptance.
  [Projection code](../../crates/lib/src/read/block.rs),
  [ID measurements](../../reference/performance/check.md),
  [text measurements](../../reference/performance/diff.md#consumer-scoped-validation-for-indexed-text).
- **NEEDS-DECISION (042). Give inspect tags shard owners the merge.**
  Germany `edad8709` at `c504a940` took 1.481 s. Diagnostic
  `eae86b35` recorded 6.00 merge CPU-s, 3.25 summed thread-s of lock
  wait and at most 116 ms parked on one worker. HEAD still merges
  borrowed rows directly through shards. `e8fb9b9b` changed cold
  scheduling without a new lock bound. Decide whether to price a
  bounded handoff of copied or leased rows against the current warm
  `*=*` critical path. Owners still pay for table updates.
  [Count route](../../crates/lib/src/commands/tags_count/mod.rs),
  [contention record](../../reference/performance/inspect.md#shard-contention-in-inspect-tags-pair-counting-bygg-2026-11-28-c504a940).

### PERF-009 / PERF-010 / PERF-011 / PERF-050 - Workers, credits and renumber

- **NEEDS-DECISION (009). Frame renumber's remaining output on rewrite
  workers or fuse decode-all ALTW handoff.** Renumber at `d9961909`
  recorded 949 ms permit wait, 1.23 s backend handoff and 814 ms
  waiting for the stage 2d head. The later node-only trial at
  `29ff24a1` saved 21-25 ms in its span with mixed wall and higher
  anon. HEAD's `run_rewrite_stage` hands blocks to an ordered writer.
  Decode-all ALTW still uses split delivery and has no standalone
  handoff bound. Decide whether to price the current way-stage
  critical path and memory for a port. Keep cross-blob order and
  size-cut refusal timing. [Renumber pool](../../crates/lib/src/commands/renumber/pool.rs),
  [node trial](../../reference/performance/renumber.md#node-worker-framing-bygg-2026-11-29-against-29ff24a1).
- **NEEDS-INPUT (010). Share ready CPU work across an operation's reader,
  transform and writer.** The `29ff24a1` framing trial moved node
  phase time by 21-25 ms, with mixed wall and higher memory. There
  is no measured oversubscription saving. HEAD retains a private
  decode pool, scoped ordered/classification pools and a writer
  executor. Need a workload with demonstrated runnable
  oversubscription or starvation and a paid CPU handoff. Keep
  blocking I/O and callbacks out of CPU admission.
  [Read pool](../../crates/lib/src/read/pipeline.rs),
  [ordered pool](../../crates/lib/src/ordered_pool.rs),
  [writer](../../crates/lib/src/write/pipeline.rs).
- **NEEDS-INPUT (011). Admit retained results by bytes across stages.**
  Germany 32 strips at `2f6a6b79` held 23 MB of completed frames
  at about 0.9 GiB anon, with zero admission or send wait. HEAD counts
  items at the ordered and writer windows and has local byte caps.
  The `1d2bed18` queued-packing trial added 584 ms of park at its new
  64 MiB cap. Need an existing production fan-out or skew case
  that stalls or grows excessive live bytes. Reserve head progress
  and protect an oversized item. Shared apply credit stays closed.
  [Admission record](../../reference/performance/extract.md#admission-in-32-berlin-strips-bygg-2026-11-29-2f6a6b79),
  [current windows](../../crates/lib/src/tunables.rs).
- **NEEDS-DECISION (050). Parallelize renumber's serial R1 relation ID
  read and inflate.** At `d1ea5de8`, Germany's R1 fell from 257-271 ms
  to 62-64 ms. The warm pair was 3.430 s versus 3.453 s with 211 ms
  extra writer flush in B. HEAD still collects IDs serially in
  `relation_r1_collect_ids`. Both writer writeback changes came later.
  Decide whether the roughly 200 ms bound warrants a controlled
  whole-command re-judgment with the current writer. Keep the trial
  shelved pending a repeated wall gain and retain ordered wire and
  signed-ID checks. [R1 path](../../crates/lib/src/commands/renumber/relations.rs),
  [R1 measurements](../../reference/performance/renumber.md#bounded-parallel-r1-decode-trial).

### PERF-046 - Exact coordinate storage for location check

**NEEDS-DECISION.** Shrink the coordinate payload enough to drop a
whole planet partition. At `2b52b8dd`, Germany already fit in one.
The 16.09 GB planet budget needs 20.5% fewer encoded bytes for three
partitions or 73.5% fewer for one. Metadata and mismatch bits account
for about 10.8%. The original six-to-four port against `c0ec89ca`
gained about 15% wall. HEAD still visits every way blob for each
partition and skips location decoding for ways it does not own.
Decide whether planet location checking justifies an exact codec
study. Require a size-only result crossing the 20.5% threshold
under the same budget before a planet timing. Keep duplicate,
disagreement, missing-ID and diagnostic order semantics.
[Store](../../crates/lib/src/commands/check/locations/compressed.rs),
[partition scan](../../crates/lib/src/commands/check/locations/mod.rs),
[size and replay](../../reference/performance/check.md#partition-size-and-node-backed-replay-bygg-2026-11-28-2b52b8dd).

### PERF-030 - Dictionary and implicit reply slots

**CLOSED for the modeled dictionary port.** On bygg at `678c53a7`,
it offered another 5.6% scratch reduction over the then-framed pair for
about 20 ns more replay per occurrence. The kept reply frames retain
explicit destinations. Reopen only with a material marginal bound
against the measured reply stream. The cost comparison is recorded at
[reply emission](../../crates/lib/src/commands/altw/external/stage2_table.rs)
and in the [scratch-space contract](../../reference/pipeline.md#add-locations-to-ways).
[Traffic model](../../reference/performance/add-locations-to-ways.md#external-request-scans-and-fragment-traffic-bygg-2026-11-28-678c53a7).

## CLOSE - Retire these specific shapes

Checked against HEAD `97fed63f`. Existing measurements apply to the named
workloads and layouts. The affected code sites carry the rulings and the
remaining alternatives stay in the findings.

| Shape | Latest bound and HEAD judgment | Closure comment and contract |
|---|---|---|
| **Done.** PERF-001, bigger synchronous direct transfers, four outstanding 256 KiB reads, per-frame header allocation | At `29ff24a1` the 1 MiB path was 59-61% slower. At `69cd67db` four reads saved 2.1-2.5% on cold Germany index and 5.2% on cold extended inspect, but index lost 12.9-19.7% warm. Allocation and prefix/header copy at `884f0680` cost 14.8 and 2.2 ms. HEAD keeps the single refill and copy. | Keep the ruling at the direct reader's refill and the index call site. Reopen for ownership changes that eliminate the body copy. [Four reads](../../reference/performance/read-pipeline.md#four-outstanding-direct-reads-bygg-2026-11-30-against-69cd67db), [wide transfers](../../reference/performance/check.md#1-mib-direct-index-transfers-declined) |
| **Done.** PERF-003, fixed 32 MiB apply extents and serial buffered cat ranges | Denmark one-way at `29ff24a1` moved total wall -40.8% and +13.7%, with 3.3-4.3x summed writes. Dense Germany daily `3c2b3ce7` already issued 7,375 mostly short ranges. Indexed buffered cat's serial range path against `c0ec89ca` took 64-65 s against 43.5-54.1 s. HEAD keeps coalesced apply and buffered cat's original forwarding. | Keep the rationale at apply's unchanged-run drain, cat's indexed passthrough loop and the range writer API. Carry the one-way result to the apply coalescing choice if its existing comment only cites daily ranges. [Apply](../../reference/performance/apply-changes.md#sparse-apply-copy-extents-bygg-2026-11-29-against-29ff24a1), [cat](../../reference/performance/cat.md#rejected-range-copy-experiment) |
| **Done.** PERF-003, direct-fill degrade, raw cat and merge reframe copying, measured ALTW passthrough copy | At `e7499cb7`, twelve degrade pairs went from a 1.307 s median to 1.321 s after direct fill. At `e3646ded`, raw cat reframe was about 1.2% of worker time. At `8c5100a1`, Germany self-dedupe reframed zero passthroughs and raw sort's extra copy cost 76-77 ms producer time, at most 11 ms writer wait. External keep-untagged passthrough at `e08d4f00` was 2.3% of wall. HEAD preserves those copies. | Keep the comments at degrade's header-only loop, cat's raw reindex, blob-merge write handoff and ALTW ordered passthrough. A mixed-segment sink has a different premise. [Degrade](../../reference/performance/repack-degrade.md#header-only-degrade-direct-fill-bygg-2026-11-29-against-e7499cb7), [sort](../../reference/performance/sort.md#reframed-passthrough-handoff-bygg-2026-11-29-8c5100a1), [ALTW](../../reference/performance/add-locations-to-ways.md#ordered-passthrough-with-untagged-nodes-kept-bygg-2026-11-29-e08d4f00) |
| **Done.** PERF-004 and prior PERF-005, local warm schedule reuse, caller fold split, one-frame read-ahead and per-task channel replacement | Japan all-node ALTW at `655663ea` paid 39 ms for two repeat walks combined. Against `c9deb348`, caller read-ahead had no repeatable warm gain over 3% and cold walls were within 0.4%. At `ded4bf80`, check folded in 1.4 ms and raw cat under 2% of wall. At `a937217a`, channel creation/teardown took 14.3 summed ms, under 1%. HEAD keeps these choices. Six dense command paths now overlap discovery independently. | Keep the local schedule comments and the measured choices in `read/frame_pool.rs` and `ordered_pool.rs`. Add the cold-adopter list to the schedule prose if retiring the umbrella barrier claim. [Read history](../../reference/performance/read-pipeline.md#one-frame-read-ahead-trial-bygg-2026-11-29-against-c9deb348) |
| **Done.** PERF-006, ID judging, indexed text and stripped dependent early exit | `254a57ae` kept Germany ID judging (4.6% paired gain). `12ce23ab` kept Germany indexed text scoping (3.7% median paired gain). `e7499cb7` kept dependent early exit. The original stripped-node timing at `74eafb5a` was 3.3% and 0.7%. HEAD retains checked replay where writes need it, and full validation for shared new-side OSC and unindexed ranges. | The ruling belongs at `verify_ids`, `BlockState`/diff validation and the tags-filter pass-2 dense scan. Keep the indexed text refusal boundary in `DEVIATIONS.md`. No new decision comment needed for the implemented portions. [IDs](../../reference/performance/check.md#check---ids-judges-ids-during-validation-bygg-2026-11-29-12ce23ab), [text](../../reference/performance/diff.md#consumer-scoped-validation-for-indexed-text), [tags-filter](../../reference/performance/tags-filter.md) |
| **Done.** PERF-006, validation bypass for extract raw payloads, getid driver consolidation and geocode dense fusion | HEAD fully validates raw extract passthrough and uses its scoped getid projection. Sharing the tags-filter driver would force broader validation. Geocode at `bd508d77` put dense validation and replay at a 103 ms wall-equivalent ceiling against 6.2 s. | Keep the comments at extract raw-copy decisions, the two dependency drivers and geocode Pass 2a. Carry the full-versus-scoped contract in `DEVIATIONS.md`. [Extract](../../reference/performance/extract.md#consumer-scoped-validation), [getid](../../reference/performance/getid.md), [geocode](../../reference/performance/geocode.md#dense-validation-in-pass-2a-bygg-2026-11-29-bd508d77) |
| **Done.** PERF-007, field-only packed ref/member copies, local dedupe dictionary map, sparse whole dictionaries and framing-only sharing | `d877f634` gave a 2-2.8% ceiling for removing the entire ref slice in cat clean and shrink repack. Dedupe kept canonical packed refs at `bc183a76` after four wins (3.2% median paired saving against `78edb35b`). Its dictionary-only ceiling was 2.1% at `29ff24a1`. Sparse tag pre-seeding enlarged frames 30.4 to 200.3 MB at `ec55aa9f`. Multi-extract's identical frames cost only about 10 ms wall-equivalent at `72258dc8`. | Preserve the comments at cat/repack ordinary encoders, the dedupe packed-ref condition and sparse extract/tags output. The dedupe string-table comment scopes the 175 ms limit to the earlier serial sweep. `1070c8d8` changed the critical path for this admitted way component. Keep the measured framing limit at `multi_fused` and propagate it to the equivalent dependency builder if that candidate is retired there. [Writer profile](../../reference/performance/write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634), [dedupe](../../reference/performance/cat.md#packed-way-refs-in-the-overlap-sweep-bygg-2026-11-29-against-78edb35b), [sharing](../../reference/performance/extract.md#identical-rebuilt-batches) |
| **Done.** PERF-007, sparse ALTW filtered dense node wire copying | Germany at `7bc83bbd` priced all retained encode and flush at 3.1% of wall, kept 4.95% of nodes, and 64.2% of runs were singletons. HEAD rebuilds retained nodes. | Keep the refusal and selectivity reasoning at sparse ALTW node encoding. [Node encode](../../reference/performance/add-locations-to-ways.md#filtered-node-encoding-in-sparse-mode-bygg-2026-11-29-7bc83bbd) |
| **Done.** PERF-008/009 and prior PERF-035, non-codec framing, apply boundary, sparse ALTW and renumber node worker framing | At `4da96e8f` non-codec framing was 0.22% of codec time. The planet scanner barrier was 226 ms of 185.5 s at `a01df138`, and writer send and credit waits under 0.7%. Sparse ALTW at `d9961909` cut reorder capacity 94.40 to 2.69 MB with 7.624 vs 7.785 s warm wall. Renumber node framing at `29ff24a1` saved 21-25 ms phase with mixed wall and higher anon. HEAD retains the handoffs. | Keep apply's boundary and split comments and the local handoff rulings beside sparse ALTW node/way output and renumber `pool`. Record the memory-only success and the cost of adopting it before removing the latter notes. [Apply](../../reference/performance/apply-changes.md#node-boundary-creates-and-frame-handoff-bygg-2026-11-28), [sparse](../../reference/performance/add-locations-to-ways.md#indexed-sparse-worker-framing-trial), [renumber](../../reference/performance/renumber.md#node-worker-framing-bygg-2026-11-29-against-29ff24a1) |
| **Done.** PERF-011, split apply metadata and payload credits | At `02734efa` split credit removed 123-142 ms of scanner park. Four warm Germany pairs split two wins and two losses, medians 2.631 vs 2.639 s. The largest nominal win had about 4 GiB less input read. Located apply had zero park on either arm. HEAD shares the window. | `7f56139b` already records the reason at `WindowAdmit::admit`. Keep the head progress and byte caps. [Measurements](../../reference/performance/apply-changes.md#separate-metadata-and-payload-credit-bygg-2026-11-30-against-02734efa) |
| **Done.** PERF-012 and prior PERF-088, peer queue scan, dispatcher writeback, deferred single-writer writeback | At `6df179e2` the peer scan gave 0.9 ms median saving in eight pairs with 4-4 signs. At `0111fd6f` synchronous dispatcher writeback took over 0.8 s. HEAD dispatches round-robin, and the kept helper `7476cd59` saved 13% in both Germany daily apply pairs. `69cd67db` adopted the helper for the single buffered writer and saved 3.0% cold, 10.7-29.7% warm on Germany cat. | Keep the rationale at parallel writer dispatch and the scoped helper, with the buffered completed-prefix arithmetic in `file_writer.rs`. [Queue](../../reference/performance/write-pipeline.md#private-positional-writer-queue-scan-with-staged-writeback-bygg-2026-11-29-against-6df179e2), [buffered](../../reference/performance/write-pipeline.md#staged-single-buffered-writeback-bygg-2026-11-29-against-42be8325) |
| **Done.** PERF-013, dense column output and eager width prepass | `39b35a2b` kept direct packed dense bytes. Against `254a57ae`, matched cold planet clean cat saved 1.94-2.02 s in nodes and 0.74-2.52% wall. Warm Germany clean cat sampled the plain route and was flat. The previous eager width prepass slowed the node phase. | Keep packed-length sizing and the old prepass ruling at dense encoding and `resolve_optional_run` in the builder. Plain shadow remains open with a suitable input. [Dense re-judgment](../../reference/performance/write-pipeline.md#packed-dense-columns-re-judgment-bygg-2026-11-29-against-254a57ae) |
| **Done.** PERF-015, speculative decoded-block lookahead for pass 1 | At `5bd0c9e4` the 3,205 avoided inflates saved only 0.2-0.7% wall warm and added about 512 MiB peak anon. HEAD keeps decoded-block lifetimes local to the pass. | Keep the quantitative ruling at sort's pass-1 index call. Final-run construction during proof needs its own evidence. [Trial](../../reference/performance/sort.md#bounded-pass-1-decoded-block-reuse-trial-bygg-2026-11-29-against-5bd0c9e4) |
| **Done.** Prior PERF-020/021, unprojected polygon routes, same-device queues and tail packs that re-decode | `361ff996` landed columns on the remaining simple and unsorted routes. Denmark at `7f56139b` saved 42-55 ms in the sorted node spans and about 0.50-0.56 s in unsorted pass 1. At `1d2bed18`, queued packing lost 9.8-21.2% warm Germany. Cold planet complete-ways saved 0.13-0.56% wall and 21% bytes, with no repeatable simple wall gain. HEAD uses per-blob framing and a synchronous region consumer. | Keep the re-judgment in `multi_fused` and `multi_dep`, and record equivalent polygon predicate and plain-node coverage at the column routes. Separate-device throttling and packing without re-decoding are distinct candidates above. [Columns](../../reference/performance/extract.md#polygon-columns-in-simple-and-unsorted-extract-bygg-2026-11-30-against-7f56139b), [packing](../../reference/performance/extract.md#multi-extract-output-re-judgment-bygg-2026-11-29-against-1d2bed18) |
| **Done.** PERF-025, page-backed serial spill and more workers for covered word batching | `1129fda0` lazy pages saved 74% spill capacity and lost 17.5-26.7% wall on the signed fixture. `876d9dd7` moved check-refs by about 3% against `6808a7c1`. Signed-chunk owners retain dense promotion and the existing covered atomic inserts. | Keep the dense promotion ruling at the spill owner and the bounded-atomic ruling at check ref replay. [Spill](../../reference/performance/add-locations-to-ways.md#scattered-signed-ids-in-sparse-pass-0-bygg-2026-11-29-against-1129fda0), [check](../../reference/performance/check.md#check---refs-inserts-word-batched-bygg-2026-11-26-876d9dd7-against-6808a7c1) |
| **Done.** PERF-028, unconditional earlier external route or upfront pass 0 | `29ff24a1` reproduced the modeled Germany boundary while matching flags. Earlier eager sparse and external peaks (7.45 and 2.90 GB at `fec02d8c`) have different route economics. HEAD's admission guard and unknown-budget sparse fallback still apply. | Keep route-choice and cheap-eager comments near `route_sorted_indexed` and `recheck_routes_external`, with the queryable policy in `reference/pipeline.md`. [Route evidence](../../reference/performance/add-locations-to-ways.md#fixed-resource-route-boundary-on-germany-bygg-2026-11-29-29ff24a1) |
| **Done.** PERF-030/031/032, rescan work, packed per-way coordinate scratch, shared request appenders and standalone slot writeback | Europe/planet saw 256 populated buckets and 256 scans, with no excess bytes (`678c53a7` and trial on `b25180b3`). Packed per-way at `499b7f53` would add 279 MB on Germany for a 3% total rebuild ceiling. At `2a84ce00`, Europe stage 2 had only 17.75 worker-ms append-lock wait. At `49a03ebb` a shared-appender cap of 8 lost about a quarter of fast-drive Pass A. HEAD has private extents, bounded chunk reads and an in-memory coordinate path. | Preserve the per-bucket scan, interleaved coordinate scratch and append/writeback decisions in stages 1-3. Cite the unchanged full fallback precheck from the pipeline contract. [Scans](../../reference/performance/add-locations-to-ways.md#external-request-scans-and-fragment-traffic-bygg-2026-11-28-678c53a7), [payload model](../../reference/performance/add-locations-to-ways.md#stage-4-packed-per-way-payload-budget-bygg-2026-11-29-499b7f53), [writeback](../../reference/performance/add-locations-to-ways.md#external-ref-staging-and-slot-writeback-bygg-2026-11-29-2a84ce00) |
| **Done.** PERF-033, node encode on capped join workers or keep-all read forwarding | At `5973bfc4` both default planet stage-2-output pairs lost wall and keep-untagged was neutral. Germany later priced keep-all ordered node read/allocation at 292 ms (`e08d4f00`). HEAD separates the work and the node prefix still precedes ways. | Keep the independent admission requirement in stages 2 and 4. [Node output refusal](../../reference/performance/add-locations-to-ways.md#external-node-output-from-stage-2-refused-bygg-baseline-5973bfc4) |
| **Done.** PERF-034, standalone final OSC-way slot join | At `fa8e3c81` Denmark daily had 22,152 ref occurrences. Final map lookup replay was about 29 us. HEAD uses the final map. | Keep the lookup bound at OSC-way writes/`loc_mode`, independent of selective base-node routing. [Lookup profile](../../reference/performance/apply-changes.md#sparse-location-requests-and-osc-way-lookups-bygg-2026-11-29-against-fa8e3c81) |
| **Done.** PERF-041, clipped-window-only seek | At `40b18036` clipped prefixes were 0.06% of skipped rows on Germany. HEAD already carries a persistent cursor across peer boundaries. | `ElementCursor` already states why the remaining target is gaps between outputs. [Cursor evidence](../../reference/performance/diff.md#full-element-reads-for-indexed-osc-bygg-2026-11-28-against-40b18036) |
| **Done.** PERF-046, node-backed replay, whole-blob masks and observation spill | At `2b52b8dd`, a 12 GiB cache replay projected 1.04 million misses and 1.97 TB of compressed node traffic over its 96-way-blob witness model. Mask run `caf54bff` against `3789a66a` skipped one of 171,301 decodes. Observation spill would create an estimated 200-300 GB of scratch traffic. HEAD retains partitions and the scratch-free check. | Keep the replay and mask rationale at the partition/way scan, with the scratch-free check contract. [Partition and replay](../../reference/performance/check.md#partition-size-and-node-backed-replay-bygg-2026-11-28-2b52b8dd), [mask](../../reference/performance/check.md#check---locations-skips-ways-a-partition-does-not-own-bygg-2026-11-26-against-3789a66a) |
| **Done.** PERF-050, batched rank lookup and interleaved rank layout | Against `39b35a2b`, batching lost all four warm Germany pairs by 42.8 ms median paired. Interleaving lost 375-396 ms, roughly doubled peak anon and saw opposite cold planet signs. HEAD keeps scalar rank lookup and separate prefixes. | Keep the measured alternatives at renumber wire rewrites and in the rank directory. [Re-judgment](../../reference/performance/renumber.md#batched-lookups-and-interleaved-ranks-re-judgment-bygg-2026-11-29-against-39b35a2b) |
| **Done.** PERF-055/056, repeat suppression and the measured shared-table/street-staging port | Repeat projections were 56.6 ms across 400,000 queries at `29ff24a1`. The `d7f0f6e2` street staging port lost 6.4% warm with 17.8% less scratch. HEAD keeps occurrence order, the staged way store and its own node pass. | Keep the repeat rationale at `Reader::search_cell` and the failed staging cost at the Pass 2 boundary. The prefix directory and later locality work have their own evidence. [Repeat census](../../reference/performance/geocode.md#query-walks-and-the-way-store-bygg-2026-11-29-29ff24a1), [staging](../../reference/performance/geocode.md#shared-sparse-coordinates-and-resident-street-staging-bygg-2026-11-29-against-d7f0f6e2) |
| **Done.** PERF-059/061, local pooled buffer replacement and more warm planner overlap | At `f65e4444`, shared pool lock wait was less than 5 worker-ms in extended inspect and the entire checkout/return just 17.22 worker-ms. At `d272fa86`, warm Denmark common indexed diff waited 17.5 ms for steady refill in 1.259 s. HEAD keeps the shared pool and already starts diff workers on the first unit. | Keep the shared-pool comment in read projection support and the warm bound beside diff's planner startup. [Pool lock](../../reference/performance/read-pipeline.md#shared-decode-pool-lock-cost-bygg-2026-11-29-f65e4444), [planner](../../reference/performance/diff.md#indexed-planner-and-ordered-head-waits-bygg-2026-11-29-d272fa86) |
| **Done.** PERF-064 and prior PERF-077/080/082, content-key substitution, synthetic cross-file decode, present-member projection and cached passing controls | `60315294` priced ideal synthetic reuse at 1.17 s before proof on a 70 s fresh check. At `b866c948` present-member projection removed two decodes within noise. Field-policies retains successful FULL projection at `1129fda0` and within-pair comparison reuse at `78edb35b`. HEAD keeps filename-sensitive identity and re-exercises controls. | Keep comments at `Decodings` identity, the frame-audit memo, the located extract present-member gate and the control comparisons. Preserve the verifier contract for required proof, ordering before cat-dedupe metadata and retained failure evidence. [Contract](../../reference/verify.md#decoding-summaries), [frame audit](../../reference/performance/verifier.md#cross-file-frame-payload-reuse-in-cold-degrade-bygg-2026-11-29-60315294) |
| **Done.** PERF-064, old repack/degrade single-use materialization item | `34c9a3e5` and `ffcd85bb` cover four repack equality outputs and degrade strip plus four drop/unsort outputs. Their warm controls already use summaries. HEAD still materializes shared inputs and diagnostic fallbacks. | The comments at `compare_sequence_with_opl` and the degrade comparison dispatch owe the stream/fallback ordering, already covered by the process and decoding contracts. [Streamed runs](../../reference/performance/verifier.md#streamed-one-use-equality-decodes-bygg-2026-11-30-against-eaedf60f), [drop and swap](../../reference/performance/verifier.md#streamed-drop-and-unsort-decodes-bygg-2026-11-30-against-186c13c4) |
| **Done.** PERF-076, unindexed production serial comparison, compressed-body shortcut, omission model and daily text listing micro-optimizations | Against `9c85d526`, raw Germany OSC fell 30.587 to 9.679 s and text 25.002 to 7.400 s. HEAD covers all three kinds, with a serial fallback for uncuttable ranges. The raw pair had zero exact compressed-body matches at `29ff24a1`. Cold Denmark daily text spent about 12 ms in its listing judge at `6ad04cc0`. The omission model is only used on a discrepancy. At HEAD `fa7845ed` shares the exact cold read and falls back to the original independent pair comparisons. | Keep the range fallback proof and opt-in admission around `ranges::run`, the omission guard in the derive verifier, and the detailed renderer comments. Record that exact-byte elision had zero hits on the independent raw pair if removing its note. [Ranges](../../reference/performance/diff.md#validated-way-and-relation-ranges-for-unindexed-diff-and-derive-bygg-2026-11-29-against-9c85d526), [verifier](../../reference/performance/verifier.md#cold-derive-and-text-comparison) |
| **Done.** PERF-079, fixture model reuse, in-place UTF-8 check, simplify byte parity and within-mode overlap | At `337f2de9` fixture models took under 0.14 ms, the UTF-8 validator 82 ms, and within-mode overlap at most 1.16 s ideal. Simplify auto/jobs=1 matched independent content and differed in decompressed XML. HEAD retains these checks. | Keep the decision at XML scan, simplify/fixture judges and within-mode launch sites, and preserve decompressed default-mode parity in the verifier contract. [Earlier probes](../../reference/performance/verifier.md#merge-changes-xml-scans-and-parity-bygg-2026-11-28-against-337f2de9) |
| **Done.** PERF-081, PBF reference subsets and daily OSC replay | `b3c7f14d` kept two PBF subset oracles. Against `ef8a0794` accepted Denmark pairs saved 3.5% median wall with byte-identical references. Germany daily OSC at `1462b002` spent under 20 ms per replay. HEAD keeps independent replay per expression. | Preserve the case dependency and its oracle argument, and the daily bound next to the OSC loop. [PBF trials](../../reference/performance/verifier.md#tags-filter-reference-subsets-re-judgment-bygg-2026-11-29-against-ef8a0794), [OSC replay](../../reference/performance/verifier.md#tags-filter-reference-subsets-bygg-2026-11-29-1462b002) |

## Shelved patches affected by later work

These commits changed the dispatch premise or supplied a newer ruling.
The older rejection still applies wherever the failed mechanism survives.
A retained patch can still reproduce its original experiment. The findings
name changed premises for follow-up shapes with a remaining workload.

| Patch | Commit and consequence at HEAD |
|---|---|
| **Done.** 015 sort parallel key ranges (deleted `stashed-perf-015-sort-parallel-key-ranges.patch`) | `8623a96d` implements the range shape, measured on an activating fixture with an independent oracle. `29ff24a1` brought a bounded node variant to cat dedupe. The historical nonactivating cells are superseded as evidence for sort. |
| **Done.** [007 dedupe way attribution](../stashed-perf-007-dedupe-way-attribution.patch) | `bc183a76` kept the canonical packed-ref route. Use the later one-core interval for the way-range case. Kept as a historical probe. The matching finding names `1070c8d8` for the current way-range workload. |
| **Done.** [031 external ALTW payload](../stashed-perf-031-external-altw-payload.patch) | `499b7f53` bounds slot scatter input. `9550e5f1` bypasses encoded scratch on admitted whole blobs. The packed per-way shape would now target fallback and straddler traffic, with its expansion still a negative result. |
| **Done.** [033 external ALTW stage 2 node output](../stashed-perf-033-external-altw-stage2-node-output.patch) | `9550e5f1` changed stage 3/4 overlap, and `5bd0c9e4` and `02734efa` changed join scratch load. The old overlap budget is historical. Stage 2 remains capped, and the original negative result still rules out putting the encoder there. |
| **Done.** [028 fixed-resource route probe](../stashed-perf-028-fixed-resource-route-probe.patch) | `5bd0c9e4` halved configured Pass A buffer capacity and `02734efa` cut request bytes. The probe can still select routes but its old external footprint cannot price the current route. |
| **Done.** 088 dispatcher writeback (deleted `stashed-perf-088-dispatch-writeback.patch`) | `7476cd59` landed a scoped helper in place of synchronous dispatcher submission. `69cd67db` reused the helper for the buffered sink. |
| **Done.** [012 parallel writer queue scan](../stashed-perf-012-parallel-writer-queue-scan.patch) | `7476cd59` changed close and dispatch overlap. `a069e494` re-judged the patch and kept round-robin after eight matched pairs. |
| **Done.** [003 degrade read into frame](../stashed-perf-003-degrade-read-into-frame.patch) | `6df179e2` replaced the two-pair impression with a twelve-pair rejection. `69cd67db` changed buffered close behavior, so the old flush split no longer prices a local port. |
| **Done.** [005 frame pool read-ahead](../stashed-perf-005-frame-pool-readahead.patch) | `60315294` starts indexed diff on its first unit. `99b31fdb` and the five subsequent schedule adopters remove the startup barrier on their dense routes. The caller read-ahead patch itself still has its separate negative result. |
| **Done.** [009 sparse ALTW worker framing](../stashed-perf-009-sparse-altw-worker-framing.patch) | `d7f0f6e2` introduced a checked way-block sink for located export on the same passthrough path. The old reorder-memory result applies to the PBF sink. A broad early-framing port must also preserve the unframed export handoff. |
| **Done.** [009 renumber pass-1 framing](../stashed-perf-009-renumber-pass1-worker-framing.patch), [050 R1 parallel decode](../stashed-perf-050-renumber-r1-parallel-decode.patch) | `7476cd59` and `69cd67db` changed writer completion. The `29ff24a1` node trial already included the parallel helper, while R1's `d1ea5de8` trial predated both. Flush absorbed phase gains, so account for the backend if considering either again. The node port also had a memory penalty. |
| **Done.** [050 batched lookups](../stashed-perf-050-renumber-batched-lookups.patch) | `1d2bed18` split and retested the two ideas against `39b35a2b`. The resident Germany results distinguish slow batching from slow interleaved index construction. Both stay shelved. |
| **Done.** [021 multi-extract destination queues](../stashed-perf-021-multi-extract-destination-queues.patch) | `4da96e8f` added node-frame retention. `ef8a0794` re-judged queues and packing with retention preserved, then closed both measured shapes. `361ff996` further changed the polygon producer. |
| **Done.** 034 apply requested-node join (patch removed; in git at `b25180b3`) | The requested-blob routing landed with the relaxed coordinate contract; the ordinal join was declined. See the apply-changes performance record, "Requested node-blob routing in location mode". |
| **Done.** [054 geocode Pass 2 consumer](../stashed-perf-054-geocode-pass2-consumer.patch) | `53c1f364` kept parallel stage A streets and recorded the consumer trial with that improvement on both sides. Pass 2a used about 29 cores and moved from 17.5 to 18.0 s. |
| **Done.** [055 geocode street repeat probe](../stashed-perf-055-geocode-street-repeat-probe.patch) | `286336a8` reduced exact cell lookup work with a prefix directory, preserving raw occurrences. The old probe bounded a different part of the walk and still gives no case for local dedupe. |
| **Done.** [080 extract present-member projection](../stashed-perf-080-extract-present-members-projection.patch) | `1129fda0` proved projection from accepted FULL in field-policies. Located extract itself remains within noise. Last-use retirement and the diagnostic-source correction landed separately in `e3646ded`. |

The other eight checked-in patches retain their main premises.
The [wide transfer](../stashed-perf-001-wide-direct-index-transfers.patch)
and [concurrent direct read](../stashed-perf-001-concurrent-direct-reads.patch)
patches still copy bodies. The [apply extents](../stashed-perf-003-apply-copy-extents.patch)
and [apply credits](../stashed-perf-011-apply-credit.patch) trials already
measured their respective post-parallel-writeback baselines. The sort pass-1 retention patch was removed (in git at `318efea5`)
once a cold Germany measurement closed final-run-during-proof. The
[paged spill](../stashed-perf-025-paged-spill-chunks.patch) and
[geocode location join](../stashed-perf-056-geocode-location-join.patch)
still have their measured resource or warm-wall penalties. The
reverse index probe (removed; in git at `ec7b6018`) priced the
production payback floor, and the index was declined.

Several formerly shelved files were removed when a narrower port
landed. `e7499cb7` replaced the stripped-dense tags-filter probe,
`12ce23ab` the scoped text diff patch, `254a57ae` the fused ID patch,
`39b35a2b` the packed column patch, `78edb35b` the field-policies
comparison reuse patch, and `b3c7f14d` the PBF subset patch.

## Stale claims and notable findings

- **Done.** **PERF-034 signed-rank warning corrected.** `69b6eafb` made
  `RankedIdSet` signed over two private nonnegative families.
  `numeric_rank` handles all `i64`. The patch warning about
  intersecting numeric blob ranges with OSM-sorted requests stands.
  [Rank implementation](../../crates/lib/src/idset.rs)
- **Done.** **PERF-004's opening barrier is route-specific now.**
  `schedule_walk` describes the completed-schedule route.
  `with_schedule_stream` publishes descriptors while discovery
  continues. Filtering, sizing and refusal order still constrain
  other routes. `PreadSource` probe/body duplication remains.
  [Schedule code](../../crates/lib/src/scan/classify.rs)
- **Done.** **PERF-006 overstates replay and full validation as universal.**
  Indexed text and ID judging ports landed in `12ce23ab` and
  `254a57ae`. Duplicate-set insertion still follows accepted-block
  proof. Indexed OSC full output and unindexed ranges keep the full
  boundary. [Indexed text refusal contract](../../DEVIATIONS.md#diff-text-indexed-metadata-is-checked-when-a-version-is-printed)
- **Done.** **PERF-007 cites paths that already preserve wire fields.**
  Time-snapshot copies packed survivor runs (`7bc83bbd`), and the
  sweep uses the canonical packed-ref path (`bc183a76`).
  Broader SID translation and metadata assembly remain. PERF-013's
  dense candidate already has exact packed-length sizing at
  `39b35a2b`. The plain shadow is the optional-node residue.
- **Done.** **PERF-019's multi exclusion survives the polygon commit.**
  `361ff996` changes classification while retaining the all-bbox,
  64-region, fully indexed speculation gate. The prior queue's
  deferred simple and unsorted polygon kernels are complete. Updated
  the multi classifier comment and the remaining speculation finding.
  [Multi gate](../../crates/lib/src/commands/extract/multi_dep.rs)
- **Done.** **PERF-028 through 033 mix successive resource layouts.**
  The Germany request-framing trial recorded roughly 3.371 GB requests,
  7.007 GB replies and 1.976 GB coordinate payloads against
  `68ebf4d8`. The reply-framing trial against `1070c8d8` then cut
  1.647 GB in each direction. Old request widths, descriptor counts and external
  memory peaks belong to their measured layouts. The 1.30 GB
  request saving leaves the precheck unchanged because that check
  runs after requests are written.
  [Compact request record](../../reference/performance/add-locations-to-ways.md#compact-external-request-frames-bygg-2026-11-30-against-68ebf4d8)
- **Done.** **PERF-064 understates streaming coverage.** Its strip-only
  progress paragraph predates `ffcd85bb`, which also streams the
  four drop and unsort outputs. Shared input records and diagnostic
  fallback still materialize. The title predates grouped launches
  and one-/two-hit summaries. Treat historical hunter payoff
  multipliers and launch counts as hypotheses from the old source.
  [Current streaming](../../reference/performance/verifier.md#streamed-drop-and-unsort-decodes-bygg-2026-11-30-against-186c13c4)
- **Done.** **PERF-079 mixes the verifier model and the command.** Listing
  sorts and survivor seeks are in the independent verifier's
  `model`. The redundant XML scan persists. The model and
  producer ceilings overlap different parts of the check and
  cannot simply be summed as promised wall savings. The findings and
  the model comment now identify the verifier work.
  [Independent model](../../crates/verify/src/checks/merge_changes.rs)
- **Done.** **Phase wins failed to reach wall.** The apply credit split
  removed all 123-142 ms of scanner park without a warm wall gain.
  R1 arrived around 200 ms earlier and the warm writer flush
  grew 211 ms. Geocode's apparent cold join win came from a
  warmer schedule while its node pass grew about 300 ms.
- **Done.** **The direct-read cache control changed the verdict.** The
  four-reader trial's cold index cells gained about 2% with nearly
  twice the sampled peak anon. The warm repeat lost 12.9% even
  with zero sampled writes on both sides. The cause of the warm
  difference under O_DIRECT remains open.
  [Direct read trial](../../reference/performance/read-pipeline.md#four-outstanding-direct-reads-bygg-2026-11-30-against-69cd67db)
- **Done.** **Stronger controls recovered several small wins.** Indexed text
  validation, ID judging, packed way refs, dense packed output and
  geocode cell prefixes landed after neutral or declined ancestors.
  Germany clean cat sampled the plain route, while cold planet
  and the serializer profile isolated the packed dense saving.
- **Done.** **The historical verifier launcher workaround is superseded.**
  Reports passing a manual `--pbfhogg` after a copied launcher
  lost its plan predate `11b5052d`. HEAD stages the companion
  plan alongside the private launcher. The verifier contract and older
  brief instructions now point to the staged plan.

The briefs identify the first bounded landings. Their implementation
specs use [the repository spec contract](../../reference/technical-implementation-spec.md)
and the exact dataset, variant and verification commands in the linked
records.
