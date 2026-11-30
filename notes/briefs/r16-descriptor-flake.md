Task: a pbfhogg test intermittently exceeds brokkr's 20 s per-test watchdog:
`descriptor_limit_scenarios` in the musl-all sweep timed out once during a
`brokkr check` and passed on retry. AGENTS.md says no test may run longer
than 20 s, and a watchdog kill looks like a deadlock but usually means the
test is slow; reference/testing.md covers test bounds, `HangBound`, and
the `.brokkr/test-hung/` snapshots.

Find the test, check `.brokkr/test-hung/` for the snapshot from that run if
present, and measure its normal duration with repeated `brokkr test NAME
--sweep musl-all` (and -p pbfhogg-cli if it lives there). Decide whether it
is slow (close to 20 s normally, or variable), or genuinely hangs on some
interleaving. Fix the root cause: make it fast and bounded without
weakening what it asserts, or fix the hang if it is a real bug (and record
a real product bug in notes/bugs.md if it is in library code). Do not raise
the watchdog. Confirm with at least ten repeated runs on musl-all and one
`brokkr check`.

You are the only agent running; brokkr one command at a time. Do not
commit. Report cause, fix, files, and the repeated-run timings.
