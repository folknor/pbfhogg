Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-021-multi-extract-destination-queues.patch
(per-destination ordered output queues and tail packing for multi-extract;
made against b4e65632; edits extract/multi.rs, multi_fused.rs, multi_dep.rs,
adds extract/multi_output.rs; restore `mod multi_output;` in extract/mod.rs
and the tunables EXTRACT_MULTI_OUTPUT_BYTES = 64 MiB,
EXTRACT_MULTI_OUTPUT_WORKERS = 4, EXTRACT_MULTI_PACK_BYTES = 256 KiB).
Planet five-strip simple multi-extract was about 2 % faster and one
--strategy complete pair about 4 % faster then; it changes rebuilt block
boundaries, which was one reason to decline. Later work (fa8e3c81) closed a
dedicated queue for a skewed same-device destination at 0.0 / 1.1 %, and
node frame reuse landed in multi_dep.rs (4da96e8f), so port with care and
judge the queues and the tail packing separately.
Where it was measured and recorded: reference/performance/extract.md and
multi-extract.md, PERF-021 in notes/performance.md, comments in
multi_fused.rs. Prefer germany `brokkr bench --iterations 1 [--commit HEAD]
region-extract --dataset germany --variant indexed --mode multi --regions 5`
(simple and --strategy complete) if it shows the effect; planet at most eight
cells. Verify: `brokkr run --with pbfhogg pbfhogg-verify -- multi-extract
--dataset denmark --variant indexed --regions 5`.

Do: port; `brokkr check` and the verify. Decide whether a gain is
real and not a hardware artifact: interleaved A / B pairs, as many as you
need (start with four), equal cache state, plus the phase split showing the
write path shrinking; for tail packing also compare output bytes. Judge
whether it makes the code ugly. If real and clean, keep it and delete the
patch; otherwise restore and leave the patch. Record cells and verdict in
the extract records, update PERF-021 and comments per the header rules.
Durable docs never link to notes/. No CHANGELOG entry unless user-visible
and large.

You are the only agent running; brokkr strictly one command at a time; never
fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
