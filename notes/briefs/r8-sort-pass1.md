Task: implement the first slice of the remaining PERF-015 sort work in
pbfhogg: reuse pass-1 decoding in sort so unindexed or untrusted input is not
inflated twice. Read PERF-015 in notes/performance.md (plan recorded there),
reference/performance/sort.md, and crates/lib/src/commands/sort/ and
blob_merge/. Recorded: sort run a10663f4 confirmed two inflates per frame
and priced pass 1 at 392 ms of 3.106 s on denmark; large overlap components
already decode once into spilled range records (8623a96d), and cat dedupe
uses the same range merge (29ff24a1).

Goal: where pass 1 decompresses a frame to establish ranges and order, keep
what the later pass needs (decoded bytes within a byte budget, or the range
records the component path already builds) so that frame is not inflated
again; already-sorted indexed input keeps its raw copy path. Preserve
output bytes, every occurrence and its order, refusals and their order, and
cancellation. Bound memory by bytes; tunables in tunables.rs.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- sort --dataset denmark --variant indexed` and on the
denmark unsorted snapshots, and interleaved A (--commit HEAD) / B pairs of
the sort-pbf benches the record uses (denmark unsorted, unsorted-intra,
sort-wide-overlap, germany raw --force-sort; pick the ones the change
touches; at least two pairs each). Keep a real gain without ugly code; else
stash as notes/stashed-perf-015-sort-pass1-reuse.patch and restore. Record
in sort.md, update PERF-015 per the header rules, CHANGELOG if user-visible
and above about 10 %. Durable docs never link to notes/. Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design, files, why output stays identical, cells and run IDs,
verdict, anything surprising.
