Task: implement item 4 of notes/briefs/queue.md ("PERF-065 / PERF-070, prove the
summary paths end to end") in pbfhogg's verifier (crates/verify). Read that
section and PERF-065 and PERF-070 in notes/performance.md.

Goal: repeatable test coverage asserting which decided path ran: a two-hit
equality decision, a one-hit decision after changing exactly one output, a
mismatch fallback with its failure diagnostics (including a drop or swap
mismatch for degrade), the renumber canonical two-hit verdict, and the
repack/degrade predicted-sequence path. Keep the existing filename-sensitive
fake oracle for its current cases. If a stable branch observation is needed,
add the smallest one that is not test-only behaviour leaking into
production output.

You are the only agent running and may run brokkr yourself, one command at a
time: `brokkr test NAME`, `brokkr check`, and warm repeats of
`brokkr run --with pbfhogg pbfhogg-verify -- renumber|repack|degrade
--dataset denmark --variant indexed`. `brokkr check` must pass at the end.
If you find a real bug in a summary path, fix it and say so.

Update PERF-065 and PERF-070 in notes/performance.md (remove the "no test
reaches" residue bullets that you resolve, per the header rules), update
reference/verify.md if the contract wording changes, and mark item 4 in
notes/briefs/queue.md. Do not commit.

Report changed files, what each new test proves, and anything surprising.
