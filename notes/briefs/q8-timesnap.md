Committed. Before the next queue item, try the time-snapshot opportunity you
found: 51.1 worker-seconds rebuilding survivors in a 6.0 s germany run,
83.3 % of records kept, average run 27.2.

Scope it to what can be done within time_filter plus narrow additions to
the block builder: for contiguous retained runs in a dense group (and
whole unchanged ways/relations where applicable), copy packed columns and
repair the first delta of each column at run boundaries, keeping the
source dictionary only where every retained string's SID maps (or remap
SIDs through a per-block table) - do not grow output (check compressed
frame bytes against HEAD). Preserve the validation today's path does
before encoding and identical output semantics; byte-identical output is
not required if element content and framing rules hold, but say which.

Usual rules: tests, brokkr check, `brokkr run --with pbfhogg pbfhogg-verify
-- time-filter` (or the matching check name) on denmark, two interleaved
A (--commit HEAD) / B pairs on germany time-snapshot, keep only beyond 3 %
and without output growth, else stash as
notes/stashed-perf-007-time-snapshot-run-copy.patch and restore. If it turns
out not to be containable in roughly a day of work, stop, record why and
report. Then stop and report.
