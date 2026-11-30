Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-050-renumber-batched-lookups.patch (renumber
resolves way refs in batches of 32 and optionally uses an interleaved rank
layout; made against b25180b3; edits renumber/ and idset.rs; omitted
tunables RENUMBER_REF_BATCH = 32, RENUMBER_INTERLEAVED_RANKS = false,
RENUMBER_LOOKUP_SAMPLE_STRIDE = 1024 must be restored). Planet id-remap:
batching neutral, interleaving moved wall roughly 2-3 %. Later work
measured lookup at about half of sampled rewrite time. Judge batching and
interleaving separately; drop the sampling instrumentation unless it earns
its keep.
Where it was measured and recorded: reference/performance/renumber.md,
PERF-050 in notes/performance.md, and the comments in renumber/
wire_rewrite.rs and idset.rs. Prefer germany `brokkr bench --iterations 1
[--commit HEAD] id-remap --dataset germany --variant indexed` if it shows
the effect; planet at most eight cells. Verify: `brokkr run --with pbfhogg
pbfhogg-verify -- renumber --dataset denmark --variant indexed`.

Do: port the patch to current HEAD; run `brokkr check` and the verify. Decide whether a gain is real and not a hardware artifact:
interleaved A (--commit HEAD) / B pairs, as many as you need (start with
four), equal cache state, plus a profile showing lookup or the rewrite stage
shrinking. Judge whether it makes the code ugly. If real and clean, keep it
and delete the patch file; otherwise restore and leave the patch. Record
cells and verdict in renumber.md, update PERF-050 and the code comments per
the header rules. Durable docs never link to notes/. No CHANGELOG entry
unless user-visible and large.

You are the only agent running; brokkr strictly one command at a time; never
fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
