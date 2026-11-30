Committed. Before the next queue item, try the opportunity you found:
bounded read-ahead in frame_pool so the next frame's read overlaps waiting
for the ordered result (your estimate: about 72 ms of 914 ms on buffered
germany index-integrity, 80 ms of 1.72 s on warm raw cat). Keep it bounded
(a small number of frames or bytes, tunable in tunables.rs), preserve which
failure reaches the caller first and the existing cancellation behaviour,
and keep the cold path no slower.

Usual rules: tests (including a read failure arriving while a fold or a
result wait is in flight), brokkr check, the relevant denmark verify
(check-ids or cat), two interleaved A (--commit HEAD) / B pairs each on
germany index-integrity and warm raw copy-pbf. Keep only beyond 3 %, else
stash as notes/stashed-perf-005-frame-pool-readahead.patch and restore.
Record either way. Then stop and report.
