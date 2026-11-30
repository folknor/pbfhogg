Task: implement item 1 of notes/briefs/queue.md ("PERF-041 / PERF-076, bounded
parallel decode for unindexed diff and derive") in pbfhogg. Read that section,
the PERF-041 and PERF-076 entries in notes/performance.md, and the records it
links.

Summary of the brief there: unindexed diff/derive drive both sides'
decompression and validation from the merge through
`StreamingBlocks::new_sequential`. Add ordered, byte-bounded decode and
validation running ahead of each cursor on workers (sharing one worker budget,
head of each input always able to progress), keeping the single merge, the
sinks, per-side order and exactly the same results, refusals and error
locations (source blob identity, late kind or partial-index faults, skipped
kinds, signed or repeated keys). Reuse the existing pipelined reader
machinery where it fits. Tunables in crates/lib/src/tunables.rs.

Requirements: identical output and errors to today; tests covering ordering,
a fault in a later blob on either side, and bounded memory behaviour; repo
conventions in AGENTS.md (the source-policy audits in crates/source-policy
catch things like `as usize` on IDs; you may run `brokkr test -p
pbfhogg-source-policy <name> --sweep all` for those audits only). No other
cargo/brokkr, no benches, no commits.

Report changed files, why results stay identical, and anything surprising,
including bugs or optimizations outside scope.
