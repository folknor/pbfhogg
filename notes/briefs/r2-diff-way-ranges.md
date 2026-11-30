Task: extend pbfhogg's unindexed diff and derive range comparison to ways and
relations. Commit 9c85d526 added validated key-range units for the node phase
(crates/lib/src/commands/diff/ranges.rs and its wiring in diff/mod.rs,
derive.rs, merge_join.rs, read/pipeline/pair.rs; read its commit message and
reference/performance/diff.md). The node phase went from about 50 s at 1.4
cores to about 5 s at 23.4 cores on raw germany, and the way phase now takes
most of the remaining 25-31 s wall.

Goal: the same validated-cut planner and ordered drain for the way and
relation phases, reusing the node-phase machinery rather than duplicating it,
with identical output (text verbose, plain OSC, gzip OSC), counts, refusals
and their order. Respect whatever makes ways and relations different (refs
and members compared, larger elements, the per-unit byte cap). First confirm
from a sidecar of the current HEAD that the way phase is bound by the single
merge.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- diff --dataset denmark --variant indexed --format text`
and `--format osc`, and two interleaved
A (--commit HEAD) / B pairs each of `brokkr bench --iterations 1
diff-unindexed --dataset germany --old base --old_variant raw --new 20260420
--new_variant raw` and `diff-pair --dataset germany --from base --to 20260420
--variant raw --to-variant raw --format osc`. Keep only beyond 3 %, else
stash as notes/stashed-perf-076-way-range-units.patch and restore. Record in
reference/performance/diff.md, update PERF-076 in notes/performance.md per
its header rules, CHANGELOG.md only if kept above about 10 % (extend the
existing Unreleased entry). Durable docs never link to notes/. Do not commit.

Report: design, files, why output and refusals stay identical, cells and
run IDs, verdict, anything surprising.

The verifier stages the companion launcher plan since `11b5052d`.
