Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-055-cell-id-prefix-directory.patch (geocode reader
cell ID prefix directory; germany geocode-query 13.42/13.49 us to 13.21 us,
search_level 2.96 to 2.87 s).
Where it was measured and recorded: reference/performance/geocode.md, PERF-055
in notes/performance.md. Workload: `brokkr bench --iterations 1 [--commit
HEAD] geocode-query --dataset germany --variant indexed --bbox
5.9,47.3,15.0,55.0 --queries 100000 --rounds 3`; verify: `brokkr run --with
pbfhogg pbfhogg-verify -- geocode --dataset denmark --variant indexed`.

Do: apply the patch to current HEAD, adapting it if HEAD moved; run `brokkr
check` and the verify. Then decide whether the gain is real and
not a hardware artifact: interleaved A / B pairs on the workload, as many as
you need to be confident (start with four), plus the hotpath or counters
showing the span the patch touches shrinking. Judge also whether it makes
the code ugly. If it is real and clean, keep it in the working tree and
delete the patch file; otherwise restore the code and leave the patch.
Record the cells and verdict in the owning reference/performance/ file and
update the notes/performance.md entry per its header rules. Durable docs
never link to notes/. No CHANGELOG entry.

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
