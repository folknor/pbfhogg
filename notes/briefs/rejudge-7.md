Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-006-diff-scoped-validation.patch (indexed diff
text path validates only the fields element comparison reads; made against
63e4e397). Planet diff, HEAD 63e4e397 vs working tree: A 1m32s, B 1m30s,
A 1m32s, B 1m30s - consistent about 2 %. It touches read/block.rs,
osc/merge_join.rs, commands/diff/mod.rs, view.rs and DEVIATIONS.md, and it
relaxes refusals for fields comparison does not read; DEVIATIONS.md must
record that if kept. HEAD has moved a lot in diff since (borrowed views,
shared new-side block, range units), so port with care.
Where it was measured and recorded: reference/performance/diff.md, PERF-006
in notes/performance.md. Find the exact planet bench command in diff.md.
Prefer germany if it shows the effect (say which you used and why);
planet at most eight cells. Verify: `brokkr run --with pbfhogg
pbfhogg-verify -- diff --dataset denmark --variant indexed --format text`
and `--format osc`.

Do: port the patch to current HEAD; run `brokkr check` and the verifies. Decide whether the gain is real and not a hardware artifact:
interleaved A (--commit HEAD) / B pairs, as many as you need (start with
four), equal cache state, plus the phase split or a profile showing
validation time shrinking. Judge whether it makes the code ugly. If real and
clean, keep it and delete the patch file; otherwise restore and leave the
patch. Record cells and verdict in diff.md, update PERF-006 and the code
comment that explains the full validation, per the header rules. Durable
docs never link to notes/. No CHANGELOG entry unless user-visible and large.

You are the only agent running; brokkr strictly one command at a time; never
fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
