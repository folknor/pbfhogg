Task: record a measurement in pbfhogg docs. Markdown only, plus nothing else.

The working tree adds the `apply-backlog` bench (benches/apply-changes/
apply-backlog.lua, registered in brokkr.d/benches.toml) and
APPLY_OSC_INGEST_START/END markers in apply_changes/rewrite.rs.

Run f0c463f3 on bygg, planet, tree ebffbee6-dirty, one cell:
`brokkr bench --iterations 1 apply-backlog --dataset planet --snapshot base
--variant indexed --prepare-osc 4913 --osc 4914..4920`.
Children: prepare apply of 4913 111.1 s; merge-changes 4914..4920
unsimplified gzip 2.7 s (26,261,540 changes); apply of the merged OSC
153.4 s, of which APPLY_OSC_INGEST 24.7 s, MERGE_LOOP 128.7 s. Peak anon:
2.95 GB during ingest, 3.56 GB across the apply. Diff: 19.6 M nodes, 3.93 M
ways, 74 k relations; 60.5 % of output bytes rewritten or created; OSC diff
heap 2.69 GB. You may read more with `brokkr sidecar f0c463f3 --child 2 ...`
or `brokkr results f0c463f3` (children are 0-indexed).

Do:
1. Add a section in reference/performance/apply-changes.md in that file's
   style (baselines first, History after).
2. Rewrite PERF-036 in notes/performance.md: the first step is done; state
   the split (ingest 24.7 s of 153.4 s serial, merge only 2.7 s), the upper
   bound (parallel ingest could take the chain from about 156 s to about
   135 s), and that a native backlog apply is mostly an ingest-parallelism
   question. Keep the constraints paragraph. Follow the header rules.
3. If the bench needs a doc mention elsewhere (AGENTS.md bench list or
   bench docs), add it in the existing style.
No cargo, brokkr benches, or commits. Report what you changed.
