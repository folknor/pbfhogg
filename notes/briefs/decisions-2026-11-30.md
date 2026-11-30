# Decision walk, 2026-11-30

Maintainer recommendations (not absolute rulings) on the gated items in
queue2.md. Fold into notes/performance.md with context once the walk ends.

1. PERF-034 selective node decode in apply-changes -l: recommend A, relax
   the contract. Check coordinates only in decoded node blobs; unreferenced
   node bodies pass through unjudged. Context: the i32 rule came from
   3c1d750e as a side effect of the full scan, not a chosen promise; the
   same commit judges domain only where a coordinate joins an output way.
   Record in DEVIATIONS.md, docs/cli/commands.md, CHANGELOG. Osmium decodes
   every base node, so this departs from the reference; name that in the
   DEVIATIONS.md entry.
2. PERF-034 persistent reverse node-to-way index: lean B, decline. Context:
   osmium has no such index; it decodes every way and overwrites each ref
   from a sparse location map (command_apply_changes.cpp,
   update_nodes_if_way). pbfhogg already only searches way blobs when an
   OSC moves a node, at the wire level, copying unchanged blobs. A new
   persistent artifact goes beyond the reference for a high payback floor.
3. PERF-061 parallel cold body reads in indexed diff: recommend A, fund a
   bounded experiment. Context from the maintainer: production use is mostly
   cold (diffs are one-off per file pair; large inputs are rarely cached),
   so cold wins are the ones that matter. Guardrails: show a cold win with
   no warm regression (the four-reader check trial lost 13-20% warm);
   measure read-issue throughput before designing a queue; shape it so the
   PERF-001 leased reader can reuse it, or make diff that work's second
   adopter if both go ahead.
4. PERF-001 / PERF-004 leased input extents: recommend A, fund it with one
   adopter first (index integrity or a dense streamed projection). Measure
   cold and warm Germany: copied bytes, issue wait, peak retained extent
   bytes. Warm is the acceptance test, since the copy is what the losing
   four-reader trial kept. Spread only if the first adopter pays; PERF-061's
   diff reader is the natural second adopter. Likely a chain.
5. PERF-004 stream the header walk on more commands: recommend A, survey
   the remaining full-scan commands cold (walk span before first worker)
   and port each where work can start before global facts are known.
   External ALTW is checked in the survey. Six ports so far gained 10-34%
   cold; best return per effort given cold production use.
6. PERF-059 raw payload copies: recommend A. The raw arm is separate from
   compressed decode, so compressed input cannot regress; keep the small
   real gain per the benchmarking rule. Port the pread raw arm
   (decompress_blob_raw) now, same shape as the landed inspect borrow. Do
   owned blocks only inside PERF-001's lease work, which builds the payload
   lifetime they need. Maintainer notes the owned-block part is risky.
7. PERF-031 more in-memory stage 3 to 4 assembly in external ALTW: recommend
   B, decline. External mode exists to fit planet on a ~30 GB host; trading
   resident memory for scratch bytes works against that. Remaining ~1.98 GB
   of coordinate files is off the critical path (zero router park).
8. PERF-032 retire request extents by output group: recommend A, census
   only. Count per-output-group key-partition dependencies and last-use
   extents on Germany. Design early publication only if groups prove
   separable; goal is wall (stage 1/2 overlap), peak scratch secondary.
   Dense dependencies close the item with the census as the ruling.
9. PERF-009 external ALTW stage 4 compression on way workers: recommend A,
   reprice at HEAD (the d9961909 permit wait and reorder bytes predate
   later writer and staging changes), then port with the existing
   worker-framing pattern. Likely payoff is lower retained memory, which
   suits external mode; wall if permit wait is still critical. Keep router
   abort, size-cut and writer refusal order.
10. PERF-067 cost-aware verifier cache eviction: recommend B, decline. At
    most 30-65 s once per dataset switch; a larger cache budget fixes it
    without policy code. Dev-tool cost only.
11. PERF-064 stream another one-use verifier judge: recommend A, single
    adopter. Count one-use decode bytes per judge, port the largest if
    material. Grouped streaming of several missing decodes stays out of
    scope until a single adopter pays.
12. PERF-064 replace OPL transport (linked libosmium records, or broader
    summary hashing): recommend C, decline both. OPL from the osmium binary
    is what keeps the verifier an independent oracle; a linked adapter
    weakens that and adds a C++ build dependency. No consumer has material
    record work left after streaming; item 11 covers the next adopter.
13. PERF-079 concurrent merge-changes verifier producers across modes:
    recommend B, decline. Producers already use most cores, so the ~7 s
    ideal mostly vanishes under contention; sequential runs keep verify
    failures and timing readable.
14. PERF-079 read OSC XML once for scan and osmium bodies: recommend B,
    decline. About 2 s of 50 s; tying the strict scan to osmium's stream
    erodes oracle independence (the scan reading its own copy is a feature).
15. PERF-079 shared typed histories across replay and simplify: recommend
    B, decline. About 3-6% ceiling; the model is a deliberately simple
    independent re-derivation and should not become a second optimized
    implementation of what it checks.
16. PERF-079 normalized simplify parity gate: recommend B, decline. At most
    ~1.6 s of 50 s; replacing an exact check with a normalized one weakens
    what the verifier proves.
17. PERF-019 node-frame reuse for more multi-extract shapes: recommend A,
    polygon first (with mixed bbox/polygon alongside). Census eligible
    isolated node frames and retained bytes on the existing municipal
    polygons, then widen the gate if it pays. Over-64 deferred until a
    fan-out witness exists. Polygon is the common real-world shape.
18. PERF-019 frame reuse on fully unindexed sorted multi-extract: recommend
    A. Census isolated node-only frames on raw Germany, then extend the
    single-region extent proof to all destinations' completion IDs, mixed
    kinds still excluded. Raw input is what users have straight from
    Geofabrik; single-region precedent 8.8-9.0%.
19. PERF-007 multi-extract output packing / equal-selection sharing:
    recommend C, decline both. Extracts are consumed right away, so time
    beats size; every packing design cost 10-100% wall. Sharing census found
    ~0.3 worker-s. No opt-in flag.
20. PERF-015 build sort's final spill during pass 1: recommend A,
    measurement first. Maintainer notes the 12% pass-1 share on Denmark
    chained scales with size. Caveats: a redesign removes only the second
    inflate (the retention trial got 0.2-0.7%), and at planet scale it
    trades the cold input reread for a spill write and read. Build unsorted
    Germany (perturb-pbf --unsort yes), sort cold, read pass-1 decode share
    and pass-2 reread/inflate. Fund the redesign if duplicated work is still
    >~10% of wall; otherwise close with the numbers.
21. PERF-007 / PERF-014 carry source SIDs through rewrites: recommend A,
    one adopter (repack grow, ~2.1 of 7.53 worker-s in destination
    interning on Denmark 1k). Price map reuse within each output
    dictionary; extend to clean, shrink and sweeps only where material.
22. PERF-013 direct way/relation wire assembly in the builder: recommend B,
    decline. Removing all ref work caps at 2-2.8% wall and the staging
    copies are a fraction of that. Builder effort goes to item 21.
23. PERF-003 / PERF-012 carry encoded body allocations through framing and
    positional writes: fold into PERF-001's ownership work (item 4). Only
    stands out on uncompressed output; it is the write-side mirror of the
    read leases, so build it on that machinery rather than alone.
24. PERF-003 mixed header/source-range sink for cat, reindex, degrade:
    recommend B, decline. Every measured copy is 1-2% or noise (degrade
    1.307 vs 1.321 s, raw cat reframe ~1.2%, ALTW passthrough 2.3%); the
    big cat win came from writeback. May grow out of item 4/23 machinery.
25. PERF-003 / PERF-012 io_uring range scheduling: recommend A, measurement
    first. Maintainer context: io_uring is the maintainer's default
    production output, so its writer thread is the production critical
    path. Build a range workload on production commands (apply-changes
    daily catch-up at least), time source preads and registered-buffer
    packing separately on the writer thread, then choose a remedy. Do not
    start from the 32 MiB split shape (opposite signs, 3.3-4.3x write work).
    Items 4 and 23 should include an io_uring arm in their measurements.
26. PERF-008 size apply output by encoded bytes: recommend B, decline. Keep
    the documented 8,000-element cap. Non-codec framing is 0.22% of codec
    time; a compression gain from larger blocks is a codec lever the
    project does not pursue as a performance argument.
27. PERF-023 external ALTW in located export: recommend B, decline.
    Maintainer context: several commands already refuse early without
    locations on ways, so "build a located PBF once, then consume it" is the
    established workflow; --resolve-way-locations is a shortcut where sparse
    fits. Follow-through: when the forced sparse route would exceed a known
    memory budget, refuse up front pointing at the two-step route instead of
    running into OOM (same budget test auto routing uses).
28. PERF-023 GeoParquet sink / raw resolved positions: not a performance
    item. GeoParquet export does not exist; the queue turned PERF-023's
    passing "any new output format" mention into a decision. Drop the
    clause from PERF-023 and the queue entry; raw positions has no consumer
    either, drop it too. notes/geoparquet-export.md stays untouched.
29. PERF-041 skip dense rows across gaps in indexed OSC output: recommend A,
    attribute first. Time skip-only cost apart from returned rows (10.29
    worker-s includes returns, 344M rows skipped on Germany), then write the
    dense skip kernel if material. Keep emitted row, metadata presence and
    refusal order.
30. PERF-006 rejected dense nodes in single-pass tags-filter: recommend A,
    profile only. Isolate rejected-row advancement after blob pruning on the
    primary-highway control, build a selective predicate if material. Same
    "skip what you will not emit" idea as item 29; one kernel may serve both.
31. PERF-006 reuse extract group framing across classify and write:
    recommend A. Maintainer: "a win is a win" - a real gain is taken even
    when small. Profile group-table work on a remaining complete-ways case,
    pricing table reuse and its pinned bytes apart from second inflates;
    land it if the gain is real.
32. PERF-042 inspect tags shard owners take the merge: recommend A. Price a
    bounded handoff of copied or leased rows against the 3.25 thread-s of
    lock wait on warm Germany *=* (1.48 s wall), port if it wins.
33. PERF-009 renumber way-stage framing on rewrite workers (and decode-all
    ALTW handoff): recommend A. Reprice at HEAD (d9961909 figures predate
    both writer completion changes), port with the item 9 pattern if it
    pays. Keep cross-blob order and size-cut refusal timing; watch the
    memory rise the node trial showed.
34. PERF-050 parallel renumber R1 relation-ID read: recommend A. Rerun the
    shelved patch (stashed-perf-050-renumber-r1-parallel-decode.patch) in a
    controlled whole-command comparison at HEAD with matched cache and
    writer state; land it if the ~200 ms phase win reaches wall. The writer
    flush that absorbed it at d1ea5de8 has changed since.
35. PERF-046 exact coordinate codec for planet check --locations: recommend
    A, size-only study first; planet timing only once a candidate crosses
    the threshold. Context: the 16.09 GB budget is not fixed. store_budget
    in check/locations/mod.rs takes 60% (CHECK_LOCATIONS_STORE_BUDGET_PCT)
    of memory available before the run, less 2 GiB headroom and the key set;
    the 16.09 GB is what bygg had free in that run (another run got 16.31).
    The 20.5% / 73.5% thresholds are bygg-specific; on a smaller host
    planet uses more partitions and every byte saved still cuts passes.
    State the thresholds relative to available memory, not as a fixed size.
