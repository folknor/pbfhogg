Task: work through the "HUGE, with independently useful first slices" section
of notes/briefs/queue.md in pbfhogg, in queue order, plus the open deferred
items it references in notes/performance.md. Many earlier sub-items have
been closed or landed since the queue was written; read the current entry
in notes/performance.md and the reference/performance/ record before
starting each item, and skip what is already resolved.

For each item, take only its smallest first slice that pays on its own:
1. Measure first to confirm the slice's bound is still real at HEAD
   (sidecar phase splits, --hotpath, counters).
2. If confirmed and the slice is roughly a day of work or less: implement it
   with tests; `brokkr check`; the relevant denmark (or germany) verify; two
   interleaved A (--commit HEAD) / B pairs on the smallest dataset that
   shows the effect; keep only beyond 3 % (or a material memory/scratch cut
   at comparable wall), else stash as notes/stashed-<id>-<slug>.patch and
   restore. Planet cells only where smaller datasets cannot show the effect,
   at most four per item, no fstrim.
3. If the bound is gone, CLOSE (remove per the header rules, code comment).
   If even the first slice is far more than a day, record the measurement,
   write a short plan for the slice into the entry, and move on.
Durable docs never link to notes/. CHANGELOG.md "### Changed" only for kept
user-facing gains above about 10 %; never for the verifier. Mark every item
in notes/briefs/queue.md.

You are the only agent running; brokkr strictly one command at a time. Do
not commit. Stop and report after each item that leaves changes outside
notes/; I will message you to go on.

Report per item: what you measured (run IDs), what you built, verdict,
files changed, anything surprising.
