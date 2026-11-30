Task: re-judge one shelved pbfhogg performance patch under the project's new
keep rule (AGENTS.md, Benchmarking Rules): "Keep a gain, however small, if it
is real and not a hardware artifact, and it does not make the code ugly."
It was shelved under the old rule, which discarded anything below 2-3 %.

Patch: PATCH_FILE
Where it was measured and recorded: RECORD

Do: apply the patch to current HEAD, adapting it if HEAD moved; run `brokkr
check` and the relevant denmark verify. Then decide whether the gain is real
and not a hardware artifact: interleaved A (--commit HEAD) / B pairs on the
same workload as before, as many as you need to be confident (start with
four), and the phase split or counters showing the span the patch touches
shrinking. Judge also whether it makes the code ugly. If it is real and
clean, keep it in the working tree and delete the patch file; otherwise
restore the code and leave the patch. Record the cells and verdict in the
owning reference/performance/ file and update the matching notes/
performance.md entry per its header rules. Durable docs never link to
notes/. No CHANGELOG entry unless the gain is user-visible and large.

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim; no verify above germany. Do not commit.

Report: cells and run IDs, the evidence it is real or not, your code
judgement, verdict, files changed.
