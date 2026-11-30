Committed. Before PERF-033, fix the sidecar counters you found that round
each sample to whole milliseconds before summing: the external stage 4
ordered passthrough read counter (reported 0 ms for about 307 ms) and the
stage 2 append counter (151 ms reported, 6.66 worker-seconds measured).
Search for other counters with the same pattern (per-event duration
truncated to ms, then accumulated) across crates/lib/src and fix them the
same way: accumulate nanoseconds. Where a counter's name says ms and
brokkr or a bench script reads it, keep or rename it consistently and
update every reader (benches/, brokkr.d/, reference docs); follow the
`<category>_wait_ns` convention in AGENTS.md where a counter is a wait.

Usual rules: brokkr check must pass; no benches needed beyond one germany
external embed-locations run to show the corrected values. Record the
correction where the misleading numbers were cited in reference/. Then stop
and report.
