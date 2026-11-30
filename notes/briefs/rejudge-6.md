Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

The candidate patch (cat --dedupe way sweep copies packed way refs instead
of rebuilding them) was removed after `bc183a76` landed canonical packed
refs. Its original trial saved 0.8% and 0.5% at `29ff24a1`. There is also notes/stashed-perf-007-dedupe-way-
attribution.patch from the same investigation; read it and say whether it is
a probe (leave it) or a candidate (judge it too, separately).
Where it was measured and recorded: reference/performance/cat.md, the
PERF-007 / PERF-015 entries in notes/performance.md. Workload: the cat
dedupe pair used there (find the exact brokkr bench command in cat.md; it
was two indexed denmark grow repacks deduped); verify: `brokkr run --with
pbfhogg pbfhogg-verify -- cat-dedupe --dataset denmark --variant indexed`.

Do: apply the patch to current HEAD, adapting it if HEAD moved; run `brokkr
check` and the verify. Then decide whether the gain is real and
not a hardware artifact: interleaved A (--commit HEAD) / B pairs, as many as
you need to be confident (start with four), equal cache state across arms,
plus the phase split or counters showing the way sweep shrinking. Judge also
whether it makes the code ugly. If real and clean, keep it and delete the
patch file; otherwise restore the code and leave the patch. Record the cells
and verdict in cat.md, update the notes/performance.md entry per its header
rules. Durable docs never link to notes/. No CHANGELOG entry.

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
