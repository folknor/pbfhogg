Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-082-field-policies-reuse.patch (verifier
field-policies: reuse each distinct comparison by ordered operand pair and
policy; opl merges 60 to 45, PASS 248/245 ms to 241/240 ms on warm denmark
at fe9a7199). Since then the field-policies check changed: 1129fda0
projects retained FULL decodings to NO_LOCATIONS and CONTENT, so the patch
may no longer apply or may no longer matter; establish that first.
Where it was measured and recorded: reference/performance/verifier.md;
there is no backlog entry left for it (PERF-082 was removed); the reason
the comparisons stay separate is a comment at judge_policies in
crates/verify/src/checks/field_policies.rs. Workload: the registered
`field-policies` script bench (benches/compare/field-policies.lua; see
`brokkr bench field-policies --help`), with `--commit HEAD` for A, and
`brokkr run --with pbfhogg pbfhogg-verify -- field-policies --dataset
denmark --variant indexed`.

Do: apply or port the patch to current HEAD; run `brokkr check` and the
verify. Then decide whether a gain is real and not a hardware
artifact: interleaved A / B pairs, as many as you need to be confident
(start with four), plus the merge and launch counts. Judge also whether it
makes the code ugly. If real and clean, keep it, update the judge_policies
comment and delete the patch file; otherwise restore the code and leave the
patch (or delete it if it is obsolete at HEAD, saying why). Record the cells
and verdict in reference/performance/verifier.md. Durable docs never link to
notes/. No CHANGELOG entry (the verifier is internal).

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
