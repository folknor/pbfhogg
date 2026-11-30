Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: notes/stashed-perf-013-packed-column-encoder.patch (dense node
encoder writes varints straight into packed byte columns; made against
b25180b3; edits write/block_builder.rs and write/encode.rs). Planet
copy-pbf --clean yes was about 3 % faster then. block_builder.rs has
changed since (raw dense runs for time-snapshot 7bc83bbd, packed way refs
for dedupe bc183a76), so port with care.
Where it was measured and recorded: reference/performance/write-pipeline.md
(packed column encoder section), PERF-013 entries in notes/performance.md
and the comments at block_builder.rs's dense decision points. Prefer germany
`brokkr bench --iterations 1 [--commit HEAD] copy-pbf --dataset germany
--variant indexed --clean yes` if it shows the effect; planet at most eight
cells. Also check one other dense-rebuilding command (e.g. repack shrink on
germany) is not slower. Verify: `brokkr run --with pbfhogg pbfhogg-verify --
cat --dataset denmark --variant indexed` and `-- repack`.

Do: port the patch to current HEAD; run `brokkr check` and the verifies. Decide whether the gain is real and not a hardware artifact:
interleaved A (--commit HEAD) / B pairs, as many as you need (start with
four), equal cache state, plus a profile showing dense encoding time
shrinking. Judge whether it makes the code ugly. If real and clean, keep it
and delete the patch file; otherwise restore and leave the patch. Record
cells and verdict in write-pipeline.md, update the notes entry and the
block_builder comments per the header rules. Durable docs never link to
notes/. No CHANGELOG entry unless user-visible and large.

You are the only agent running; brokkr strictly one command at a time; never
fstrim. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.

The verifier stages the companion launcher plan since `11b5052d`.
