Task: implement and measure item 3 of notes/briefs/queue.md ("PERF-061, bound
plain simplify's output copy") in pbfhogg. Read that section, the PERF-061
entry in notes/performance.md and the linked merge-changes record.

You are the only agent running and may run brokkr yourself, one command at a
time: `brokkr test NAME`, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- merge-changes --dataset denmark --variant indexed --osc-seq
4705`, and benches. Do not run anything in parallel, never `brokkr fstrim`.

Measure: `brokkr bench --iterations 1 [--commit HEAD] merge-diffs --dataset
planet --osc 4914..4920 --simplify yes --output-name merged.osc`, interleaved
A (--commit HEAD) / B (working tree) / A / B. Read peak anon RSS
(`brokkr sidecar UUID --stat anon`) and wall. Keep the change only if peak
memory drops materially at comparable wall; otherwise save it as
notes/stashed-perf-061-plain-simplify-stream.patch (against HEAD), restore
the code, and record it as declined.

Requirements if kept: byte-identical plain output at one and many workers
(add a test), same validation, cancellation and output-failure behaviour,
gzip path unchanged. `brokkr check` and the denmark verify must pass.

Either way, record the cells (host bygg, commits, run IDs, verdict) in
reference/performance/merge-changes.md, update PERF-061 in
notes/performance.md per its header rules (remove the bullet if resolved
either way, leaving a code comment when declined), and mark item 3 in
notes/briefs/queue.md. Add a CHANGELOG.md Unreleased entry only if kept and
user-visible. Do not commit.

Report the cells, verdict, changed files and anything surprising.
