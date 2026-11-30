Task: implement item 2 of notes/briefs/queue.md ("PERF-082, reuse
field-policies decodes and repeated policy walks") in pbfhogg's verifier
(crates/verify). Read that section and PERF-082 in notes/performance.md.

In short: keep the generated base's real osmium decodes under each literal
policy for the life of the controls via the existing run-owned decode store;
reuse each distinct comparison by ordered operand pair and policy, preserving
labels, failure listings, both declaration directions and the independent
literal OPL witness; still call and check `Policy::between`. Fixture policy
observations and failure reporting must behave as today.

You are the only agent running. You may run `brokkr test NAME`, `brokkr
check`, and `brokkr run --with pbfhogg pbfhogg-verify -- field-policies
--dataset denmark --variant indexed` (one at a time). Measure that verify on
HEAD first (use `git stash` is NOT allowed; instead record the HEAD numbers
before editing: run it twice to warm, note the PASS line's osmium cat launch
count and wall), then after your change, twice. `brokkr check` must pass at
the end. Do not commit.

Report changed files, the before/after PASS lines, and anything surprising,
including bugs or optimizations outside scope. Also update
reference/performance/verifier.md with the measurement and PERF-082 in
notes/performance.md (remove it if fully resolved, per its header rules), and
mark item 2 done in notes/briefs/queue.md.
