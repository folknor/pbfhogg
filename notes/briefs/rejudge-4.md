Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-012-parallel-writer-queue-scan.patch (parallel
writer dispatches to the first private queue with room instead of strictly
round-robin; on germany daily apply-diff it shortened handoff 69-121 ms but
added 1.9-3.0 summed worker-seconds of write time; median 0.8 % over two
warm pairs at accfa1bb, one pair replaced for cache confounding). Note that
writeback of completed ranges now starts during the run (7476cd59), which
changes the writer's timing; that is a plausible reason the result may
differ now.
Where it was measured and recorded: reference/performance/write-pipeline.md,
PERF-012 in notes/performance.md. Workload: `brokkr bench --iterations 1
[--commit HEAD] apply-diff --dataset germany --variant indexed --osc 4705`;
verify: `brokkr run --with pbfhogg pbfhogg-verify -- apply-changes
--dataset denmark --variant indexed`.

Do: apply the patch to current HEAD, adapting it if HEAD moved; run `brokkr
check` and the verify. Then decide whether the gain is real and
not a hardware artifact: interleaved A / B pairs on the workload, as many as
you need to be confident (start with four), equal cache state across arms,
plus the writer counters showing the waits the patch targets shrinking.
Judge also whether it makes the code ugly. If it is real and clean, keep it
in the working tree and delete the patch file; otherwise restore the code
and leave the patch. Record the cells and verdict in the owning
reference/performance/ file, update the notes/performance.md entry and the
parallel_writer comment explaining the dispatch, per the header rules.
Durable docs never link to notes/. No CHANGELOG entry.

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
