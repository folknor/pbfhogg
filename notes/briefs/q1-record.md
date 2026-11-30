Task: record a landed measurement in pbfhogg docs. Markdown only.

The uncommitted tree decodes and validates both inputs of unindexed diff and
derive ahead of the single merge (crates/lib/src/read/pipeline/pair.rs and
wiring; see `git diff`). brokkr check passes; pbfhogg-verify diff on denmark
PASS for --format text and --format osc.

Germany on bygg, A = HEAD d5dd14b0, B = working tree on d5dd14b0, interleaved
--iterations 1:
- `diff-unindexed --old base --old_variant raw --new 20260420 --new_variant raw`:
  A 1m43s (0fa67537), B 1m07s (366eb608), A 1m43s (fcedee80), B 1m07s
  (ba5201a2). About 35 % faster.
- `diff-pair --from base --to 20260420 --variant raw --to-variant raw
  --format osc`: A 1m52s (e864d5e3), B 1m15s (eda83101). Node phase 66.0 s
  to 50.6 s at 1.0 to 1.4 cores, way phase 44.3 s to 23.0 s, relation 1.8 s
  to 1.0 s. Peak anon about 71 MB in B. The node phase is now bound by the
  serial merge.

Do:
1. reference/performance/diff.md: add a section in that file's style.
2. notes/performance.md: update PERF-041 and PERF-076 (production side) -
   parallel decode landed; what remains is the serial merge/comparison
   (node phase at about 1.4 cores) and the indexed changed-OSC revalidation.
   Remove any sub-item now resolved, per the header rules.
3. notes/briefs/queue.md: mark item 1 done.
4. CHANGELOG.md Unreleased: user-facing entry (unindexed diff and derive
   about 35 % faster on germany).
No cargo, benches or commits. Report what you changed.
