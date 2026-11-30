Task: implement the first slice of PERF-004 in pbfhogg: overlap the cold
header walk with payload work. Read PERF-004 and PERF-005 in
notes/performance.md (plan recorded there), reference/performance/
time-filter.md, read-pipeline.md and check.md, and the schedule code
(schedule_walk, HeaderWalker, run_unordered_per_blob in crates/lib/src/).
Recorded: on cold germany time-snapshot the one header walk took 1.257 s of
7.237 s (17.4 %) while scheduled payload work stayed about 5.4 s; planet
geocode's cold schedule took 6.47 s against 579 ms header-warm; catalog
discovery was 1.268 s cold and 33 ms warm. Warm, the walk is negligible,
and reusing schedules across phases was closed.

Goal: publish bounded batches of scheduled blobs to workers while the walk
continues (a streaming schedule), for at least one dense consumer that today
waits for the full walk (time-snapshot is the measured one), keeping global
sizing that genuinely needs completion correct, partial-index refusals
aborting even after workers started, lazy precondition ordering, and the
first error in source order winning. No change in output.

You are the only agent running and may run brokkr yourself, strictly one
command at a time. For cold cells, evict the input the way earlier agents
did (file-scoped POSIX_FADV_DONTNEED; say how) before every cell, both arms.
Tests (including a partial-index refusal arriving after workers started);
`brokkr check`; the matching denmark verify; two interleaved cold A
(--commit HEAD) / B pairs and one warm pair of `brokkr bench --iterations 1
time-snapshot --dataset germany --variant indexed`. Keep a real gain without
ugly code; else stash as notes/stashed-perf-004-streaming-schedule.patch and
restore. If it is clean and generic, say which other consumers could adopt
it next. Record in time-filter.md (and read-pipeline.md if shared), update
PERF-004 per the header rules, CHANGELOG if user-visible and above about
10 %. Durable docs never link to notes/. Do not commit.

Report: design, files, why output and refusal order stay identical, cells
and run IDs, verdict, anything surprising.
