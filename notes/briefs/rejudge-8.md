Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-006-fused-id-validation.patch (check --ids fuses
ID judging with block validation; made against 5caa1101; edits
read/block.rs and commands/check/verify_ids.rs). Planet id-order median
about 2 % faster, called within noise then. read/block.rs has changed since
(scoped validation for several consumers, including the commit just before
this one), so port with care.
Where it was measured and recorded: reference/performance/check.md
(section on check --ids fused validation), PERF-006 in notes/performance.md.
Find the bench command there. Prefer germany if it shows the effect (say
which and why); planet at most eight cells. Verify: `brokkr run --with
pbfhogg pbfhogg-verify -- check-ids --dataset denmark --variant indexed`.

Do: port the patch to current HEAD; run `brokkr check` and the verify. Decide whether the gain is real and not a hardware artifact:
interleaved A (--commit HEAD) / B pairs, as many as you need (start with
four), equal cache state, plus a profile showing the second ID walk or
validation time shrinking. Judge whether it makes the code ugly. If real and
clean, keep it and delete the patch file; otherwise restore and leave the
patch. Record cells and verdict in check.md, update PERF-006 per the header
rules. Durable docs never link to notes/. No CHANGELOG entry unless
user-visible and large.

You are the only agent running; brokkr strictly one command at a time; never
fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
