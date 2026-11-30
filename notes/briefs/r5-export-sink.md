Task: implement the first slice of PERF-023 in pbfhogg: export consuming the
add-locations-to-ways join directly instead of through an intermediate
located PBF. Read PERF-023 in notes/performance.md (its deferred scope and
plan), reference/performance/export.md, the locate-export bench
(benches/export/locate-export.lua), and the export and sparse ALTW code.
Measurements (bygg): Berlin ALTW 7.63 s plus export 1.76 s over a 5.49 GB
intermediate, with 173 summed worker-seconds of PBF framing in ALTW and 14 s
of decompression in export; full germany 7.58 + 7.40 s with 3.49 GB of
intermediate reads and 36.1 GB of device writes.

Scope of the slice (from the entry): ways-only GeoJSON export on sorted
indexed input with the sparse index, as an opt-in way to run export on an
input that lacks inline locations (decide the CLI surface by reading how
export and add-locations-to-ways are documented in docs/cli/commands.md and
follow the existing flag conventions; do not change the default behaviour
of either command). Output must be identical to running add-locations-to-
ways then export; missing-coordinate status and refusals must match that
two-step run, and ALTW's output policy must not silently become export's
invalid-geometry policy.

You are the only agent running and may run brokkr yourself, strictly one
command at a time. Tests; `brokkr check`; a correctness comparison against
the two-step run on denmark (byte-identical GeoJSON); extend the
locate-export bench or add a sibling registered bench so both routes can be
timed; two interleaved pairs each on Berlin and full germany. Keep for a
real gain without ugly code; else stash as
notes/stashed-perf-023-direct-export-sink.patch and restore. Record in
export.md, update PERF-023 per the header rules, document the new surface in
docs/cli/commands.md, and add a CHANGELOG "### Added" entry if kept.
Durable docs never link to notes/. Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design and CLI surface, files, why output and refusals match the
two-step run, cells and run IDs, verdict, anything surprising.
