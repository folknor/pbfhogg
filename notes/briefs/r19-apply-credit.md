Task: implement the apply-changes slice of PERF-011 in pbfhogg: separate
sequence-window credit for metadata-only entries from payload-bearing ones.
Read PERF-011 in notes/performance.md (plan recorded there),
reference/performance/apply-changes.md (the admission measurement, runs
22fccdeb / 22e1bb2b), and crates/lib/src/commands/apply_changes/window.rs,
scanner.rs, drain.rs and stream_output.rs. Recorded: germany daily apply
(OSC 4705) fills its 512-sequence window and parks the scanner for 129-133
ms; 488 of 508 reorder entries were metadata-only and the map held under
1 MB against a 54.5 MB byte peak; writer window wait stayed under 1 ms.

Goal: let cheap passthrough/metadata descriptors advance without consuming
the credit that bounds expensive rewritten results, so one slow blob no
longer stops discovery, while keeping progress at the head, the oversized
rewrite path, cancellation, failure propagation, exact create placement and
a byte bound on retained output. Tunables in tunables.rs.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests (including a slow head with many cheap followers),
`brokkr check`, `brokkr run --with pbfhogg pbfhogg-verify -- apply-changes
--dataset denmark --variant indexed`, interleaved A (--commit HEAD) / B
pairs of `brokkr bench --iterations 1 apply-diff --dataset germany --variant
indexed --osc 4705` (as many as needed; start with four) plus one
locations-on-ways cell pair (`--variant altw-keep-untagged
--locations-on-ways yes`). Report wall, scanner park time and peak anon.
Keep a real gain without ugly code; else stash as
notes/stashed-perf-011-apply-credit.patch and restore. Record in
apply-changes.md, update PERF-011 per the header rules. Durable docs never
link to notes/. Do not commit.

Report: design, files, why output and refusals stay identical, cells and
run IDs, verdict, anything surprising.
