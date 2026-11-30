Task: continue draining notes/briefs/queue.md in pbfhogg. Do, in order:

A. The "CLOSE, with comments owed before removal" section: for each item,
   confirm the evidence it cites still holds in current code and records,
   leave the owed code comment (no finding IDs in code) and any reference/
   or docs/ correction, then remove the entry or sub-item from
   notes/performance.md per its header rules. If an item's premise no longer
   holds, do not close it; say why. Also act on "Checks on the backlog's
   premises" (fix stale claims in notes/performance.md).
B. The verifier MEASURE-FIRST items: PERF-067, PERF-065 / PERF-076 (cold and
   one-hit), PERF-076 (local verbose renderer), PERF-079, PERF-080. Also fix
   the stale verifier diagnostic that names `osmium fileinfo` for a relation
   count that comes from the OPL comparison (PERF-080).

You are the only agent running and may run brokkr yourself, strictly one
command at a time. Never `brokkr fstrim`, never verify on datasets larger
than germany. For each B item: measure, then CLOSE (remove from the backlog,
code comment, record in reference/performance/verifier.md), IMPLEMENT if
local with a clear measured bound (tests, `brokkr check`, before/after
verifier timings on matched warm or cold runs as the item needs; keep only
beyond noise, else stash as notes/stashed-<id>-<slug>.patch and restore), or
DEFER with the measurement recorded and the entry narrowed. Mark every item
in notes/briefs/queue.md.

Do not commit. Stop and report after part A, and after each B item that
leaves code changes; I will message you to go on.

Report per item: evidence or run IDs, verdict, files changed, anything
surprising.
