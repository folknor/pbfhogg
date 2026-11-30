Task: record a landed measurement in pbfhogg docs. Markdown only.

The uncommitted tree parallelizes apply-changes OSC ingest for large OSC
files (inflate once, frame at whole-object boundaries with the merge-changes
framer, parse on the host executor, reduce in source order; serial below
256 MiB gzip / 1 GiB plain). See `git diff` for the code.

Planet `brokkr bench --iterations 1 apply-backlog --dataset planet --snapshot
base --variant indexed --prepare-osc 4913 --osc 4914..4920` on bygg,
interleaved, A = HEAD 37b8a8d1, B = working tree on 37b8a8d1:
A 4m28s (0d181e22), B 4m13s (60318432), A 4m30s (9f4493bf), B 4m17s
(ddd99164). Apply child, pair 1: A 154.1 s with APPLY_OSC_INGEST 24.7 s;
B 140.3 s with ingest 9.8 s; MERGE_LOOP unchanged at about 130 s. Peak anon
3.6 GB both. Output statistics and output_bytes (98887020398) identical.
Read the second pair with `brokkr sidecar <uuid> --child 2 --durations
--human` (children 0-indexed) and include its spans.

Do:
1. reference/performance/apply-changes.md: add a section in that file's style.
2. notes/performance.md PERF-036: parallel ingest landed with these numbers;
   what remains is serial inflate and the serial reduction, plus taking a list
   of OSCs natively (now worth at most the 2.7 s merge plus remaining ingest).
   Judge whether the remainder is still worth an entry; if not, remove the
   entry entirely per the header rules, leaving any needed code comments.
3. CHANGELOG.md Unreleased: add a user-facing entry (large OSC apply ingest
   about 2.5x faster, catch-up apply about 9 % faster on planet).
No cargo, benches or commits. Report what you changed.
