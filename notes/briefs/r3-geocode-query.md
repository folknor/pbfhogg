Task: speed up pbfhogg reverse geocode queries, PERF-055. Read the PERF-055
and PERF-056 entries in notes/performance.md (including the first-slice plan
recorded there), reference/performance/geocode.md, and the reader in
crates/lib/src/geocode_index/. Latest measurement (germany, run dadd7619 on
bygg): about 53 % of query time is spent in level walks over the cell grid;
exact repeat suppression was closed at about 1 %. Admin containment was
already made allocation-free in 0ab584e8 (queries about 13.7 us).

Goal: cut the level-walk cost with the smallest change that pays - for
example skipping empty cells or levels via an occupancy summary, walking
fewer levels when the candidate radius allows, or a cheaper cell iteration -
without changing any answer, tie order or raw-candidate API output. A change
to the on-disk index format is allowed if clearly worth it: then bump the
format version, follow how the previous format bump (format 10, see
CHANGELOG.md Unreleased Breaking) was documented, and keep the builder and
reader consistent.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- geocode --dataset denmark --variant indexed`, and
`brokkr bench --iterations 1 [--commit HEAD] geocode-query --dataset germany
--variant indexed --bbox 5.9,47.3,15.0,55.0 --queries 100000 --rounds 3`
(two interleaved A/B pairs; --hotpath for attribution). A format change also
needs a geocode-build cell on germany to show build cost. Keep only beyond
3 %, else stash as notes/stashed-perf-055-<slug>.patch and restore. Record
in reference/performance/geocode.md, update PERF-055 per the header rules,
CHANGELOG.md if kept above about 10 %. Durable docs never link to notes/.
Do not commit.

Report: design, files, why answers stay identical, cells and run IDs,
verdict, anything surprising.
