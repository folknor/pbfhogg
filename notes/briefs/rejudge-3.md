Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-003-degrade-read-into-frame.patch (header-only
degrade: read each body straight into its output frame instead of reframing
through a copy; germany perturb-pbf --strip-indexdata yes saved 0.5 % and
10.8 % in two pairs at e3646ded, the larger confounded by a slow HEAD
passthrough).
Where it was measured and recorded: reference/performance/repack-degrade.md
and cat.md, PERF-003 in notes/performance.md. Workload: `brokkr bench
--iterations 1 [--commit HEAD] perturb-pbf --dataset germany --variant
indexed --strip-indexdata yes`; verify: `brokkr run --with pbfhogg
pbfhogg-verify -- degrade --dataset denmark --variant indexed`.

Do: apply the patch to current HEAD, adapting it if HEAD moved; run `brokkr
check` and the verify. Then decide whether the gain is real and
not a hardware artifact: interleaved A / B pairs on the workload, as many as
you need to be confident (start with four), with equal cache state across
arms, plus the phase split or counters showing the span the patch touches
shrinking. Judge also whether it makes the code ugly. If it is real and
clean, keep it in the working tree and delete the patch file; otherwise
restore the code and leave the patch. Record the cells and verdict in the
owning reference/performance/ file, update the notes/performance.md entry
and the code comment in degrade that explains why the copy stays, per the
header rules. Durable docs never link to notes/. No CHANGELOG entry.

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
