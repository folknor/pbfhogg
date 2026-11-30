Task: implement parallel comparison for unindexed diff and derive in pbfhogg
(PERF-076 production side, "validated range units"). Read the current
PERF-076 and PERF-041 entries in notes/performance.md, the plan recorded
there, and reference/performance/diff.md. Context: both inputs already
decode ahead of the merge on workers (crates/lib/src/read/pipeline/pair.rs,
fe9a7199); the single merge is now the bound - germany raw diff-pair --format
osc spends about 49.9 s in the node phase at about 1.4 cores. No two blobs
were byte-identical across the germany snapshot pair, so compressed-body
elision is closed.

Goal: split comparison into key-range units that workers compare
independently, with output assembled in key order, so the node phase uses
many cores. Unit boundaries must come from validated observed keys (unindexed
input has no trusted index), each unit must see every element of both sides
in its range, and duplicates or equal IDs at unit edges must behave exactly
as the single merge does. Keep output (text and OSC, gzip and plain),
summary counts, refusals and their order identical to HEAD. Bound memory by
bytes; reuse the ordered-pool, tunables and test-scratch conventions.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- diff --dataset denmark --variant indexed --format text`
and `--format osc` (these build stripped inputs), and benches:
`brokkr bench --iterations 1 [--commit HEAD] diff-unindexed --dataset germany
--old base --old_variant raw --new 20260420 --new_variant raw` and
`diff-pair --dataset germany --from base --to 20260420 --variant raw
--to-variant raw --format osc`, two interleaved A/B pairs each. Keep only
beyond 3 %; else stash as notes/stashed-perf-076-unindexed-range-units.patch
and restore. Record cells in reference/performance/diff.md and update
PERF-076 in notes/performance.md per its header rules; CHANGELOG.md
"### Changed" if kept above about 10 %. Durable docs never link to notes/.
Do not commit.

This may be several days of work for a person; take the time it needs. If
you hit a design question that cannot be settled from the code and docs,
stop and report it rather than guessing.

Report: design, files changed, why output and refusals stay identical,
cells and run IDs, verdict, anything surprising.
