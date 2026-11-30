Task: extend PERF-088's in-run writeback to pbfhogg's single buffered writer.
Commit 7476cd59 added a scoped helper that submits writeback for completed
128 MiB ranges of staged parallel output through a one-slot queue (read its
message, crates/lib/src/write/parallel_writer.rs, metrics.rs, output.rs's
publication comment, and reference/performance/write-pipeline.md). It cut
writer flush plus publication sync on germany daily apply from about 0.5 s
to under 0.1 s. PERF-088 in notes/performance.md says the single buffered
writer, used by indexed copy-pbf (cat passthrough), is still open, and an
earlier trace measured its close at 642 ms on germany (ext4 allocate-on-close
after the O_TRUNC reopen; see that record).

Goal: the same overlap for the single buffered writer, reusing the helper
rather than duplicating it, keeping publication exactly as documented
(fsync of the reserved file before install, directory syncs after) and
64-bit-Linux-only like the existing helper.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- cat --dataset denmark --variant indexed`, and interleaved
A (--commit HEAD) / B pairs of `brokkr bench --iterations 1 copy-pbf
--dataset germany --variant indexed` (as many as needed; start with four),
reading flush and publication-sync spans and host dirty pages. Keep a real
gain without ugly code; else stash as
notes/stashed-perf-088-buffered-writeback.patch and restore. Record in
write-pipeline.md, update PERF-088 per the header rules, extend the existing
CHANGELOG entry if the gain is user-visible. Durable docs never link to
notes/. Do not commit.

Report: design, files, cells and run IDs, verdict, anything surprising.

The verifier stages the companion launcher plan since `11b5052d`.
