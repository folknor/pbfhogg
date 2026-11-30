Task: parallelize apply-changes OSC ingest in pbfhogg.

Read PERF-036 in notes/performance.md. On planet, applying a merged week of
OSCs (26.26 M changes, .osc.gz) spends 24.7 s of 153.4 s in the
APPLY_OSC_INGEST span (crates/lib/src/commands/apply_changes/rewrite.rs),
parsing serially on the calling thread with one tokenizer (inflate overlapped
on one helper thread) before converting to SortedDiff. merge-changes already
has concurrent per-input readers and lexical batches; reuse that machinery
where it fits. Earlier, parallel ingest was declined for a single daily OSC
(ingest about 5 s of 200 s); comments at `merge_to` and `CompactSink` say so.
Your change must not slow the single-OSC case and those comments must be
updated to reflect the new reality.

Scope: make ingest of one large OSC parallel (e.g. inflate once, split the
decompressed XML at safe element boundaries into batches, tokenize batches on
workers, reduce in source order). Taking a list of OSCs natively is out of
scope unless it falls out for free.

Requirements:
- Identical SortedDiff and identical refusals and error precedence for
  malformed input as the serial path (the first error in source order must
  win). Same apply semantics for duplicates and versions within the file.
- Add tests comparing parallel ingest against the serial path, including
  batch boundaries falling inside elements, duplicate IDs across batches and
  a malformed element in a later batch.
- Tunables go in crates/lib/src/tunables.rs. Library code takes its worker
  pool from the host or executor it is given, as the rest of apply does.
- Repo conventions from AGENTS.md apply. Do not run cargo, brokkr or
  benchmarks; do not commit.

Report changed files, why results stay identical, expected effect, and
anything surprising, including bugs or optimizations outside scope.
