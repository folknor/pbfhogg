Task: extend pbfhogg's verifier streaming to degrade's cold drop and unsort
cases (PERF-070 residue). Commit 34c9a3e5 streams eligible single-use osmium
decodes into the summary reader for repack and degrade (read its message,
crates/verify/src/process.rs, opl_compare.rs, the degrade and repack checks,
reference/verify.md and reference/performance/verifier.md). What remains,
per PERF-070 in notes/performance.md: cold drop and unsort cases still merge
through files because their judges need the removal or swap listing; those
four merges took 12.4-13.3 s in the latest cold denmark degrade (about 59 s).

Goal: stream those decodes too, keeping the drop and swap judges' listings
and diagnostics, the launch-group barrier guarantee as 34c9a3e5 keeps it,
retained OPL evidence on failure (replay or re-decode on the failure path is
acceptable), and every verdict.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- degrade --dataset denmark --variant indexed`
(--fresh-reference for cold; the default launcher should now work, commit
11b5052d). Interleaved A / B pairs cold, as many as needed, and one warm
pair. Keep a real gain without ugly code; else stash as
notes/stashed-perf-070-streamed-drop-unsort.patch and restore. Record in
verifier.md and verify.md, update PERF-070 per the header rules. No
CHANGELOG (internal). Durable docs never link to notes/. Do not commit.

Report: design, files, how listings and the barrier are kept, cells and run
IDs, verdict, anything surprising.
