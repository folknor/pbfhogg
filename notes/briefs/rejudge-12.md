Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-081-tags-filter-reference-subsets.patch (the
tags-filter verifier filters osmium references from shared subsets instead
of the full input; saved 1.4-1.5 s of osmium filtering with byte-identical
oracle PBFs; verifier wall 34.45 to 33.50 s at the median at 1462b002).
Where it was measured and recorded: reference/performance/verifier.md,
PERF-081 in notes/performance.md, comments in crates/verify/src/checks/
tags_filter.rs. Workload: `brokkr run --with pbfhogg pbfhogg-verify --
tags-filter --dataset denmark --variant indexed --fresh-reference`, with the
A arm built from HEAD (`--commit HEAD` on brokkr run if supported, else the
method the earlier record used).

Do: port the patch to current HEAD; `brokkr check`. Decide
whether the gain is real and not a hardware artifact: interleaved A / B
pairs, as many as you need (start with four), equal cache state, plus the
osmium filter time shrinking and the oracle PBFs byte-identical. Judge
whether it makes the code ugly. If real and clean, keep it and delete the
patch; otherwise restore and leave it. Record cells and verdict in
verifier.md, update PERF-081 and the comment per the header rules. Durable
docs never link to notes/. No CHANGELOG entry (the verifier is internal).

You are the only agent running; brokkr strictly one command at a time; never
fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
