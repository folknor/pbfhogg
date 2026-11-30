Task: continue draining notes/briefs/queue.md in pbfhogg: every MEASURE-FIRST
section from "PERF-003 / PERF-012, existing copy paths and writer limits"
through "PERF-064, verifier in-flight decoding and scratch headroom", in
queue order. Skip sub-items already marked done/closed/declined in queue.md
(an earlier agent closed several in its CLOSE pass). Entries live in
notes/performance.md; the queue names commands.

You are the only agent running and may run brokkr yourself, strictly one
command at a time. Never `brokkr fstrim`, never verify on datasets larger
than germany. Planet or europe cells only where germany cannot resolve the
question, at most four per item.

For each item: measure, then
- CLOSE: remove from notes/performance.md per its header rules, code
  comment at the site (no finding IDs in code), record in the owning
  reference/performance/ file;
- IMPLEMENT if local with a clear measured bound: tests, `brokkr check`,
  the relevant denmark verify, two interleaved A (--commit HEAD) / B pairs,
  keep only beyond 3 % noise, else stash as notes/stashed-<id>-<slug>.patch
  and restore. Durable docs (reference/, docs/) must never link to notes/;
  name a stashed patch in notes/performance.md only;
- DEFER: record the measurement and narrow the entry.
Add a CHANGELOG.md "### Changed" entry only for kept gains above about 10 %.
Mark every item in notes/briefs/queue.md.

Do not commit. Stop and report after each item that leaves code changes
(comments count); I will message you to go on.

Report per item: commands and run IDs, what bounds it, verdict, files
changed, anything surprising.
