Task: implement the first slice of PERF-001 in pbfhogg: several outstanding
O_DIRECT reads instead of one. Read PERF-001 in notes/performance.md (plan
recorded there), reference/performance/read-pipeline.md and check.md, and
crates/lib/src/read/direct_reader.rs, frame.rs, blob.rs. Recorded: germany
index-integrity with direct I/O spent 1.28 s in synchronous reads and 291 ms
copying out of aligned scratch in a 1.66 s run; per-frame buffers and copies
were closed at 2.2 %; widening single refills to 1 MiB was 59-61 % slower
(stashed). Today DirectReader::fill_with issues one synchronous 256 KiB read
and append_with copies it out before the next, so direct input has one
request in flight regardless of decode workers.

Goal: a bounded pool of aligned buffers with several reads in flight
(threads or io_uring, whichever the code base's existing conventions and
features favour - look at the io_uring writer and the feature gates),
walking frame boundaries over completed extents; handle frames crossing
extents, short reads, oversized frames, cancellation with reads outstanding
and EOF; refusals and their order unchanged. Bound by bytes; tunables in
tunables.rs.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests (the direct-I/O tests skip where the host refuses
O_DIRECT; this host accepts it), `brokkr check`, the relevant denmark
verifies, and interleaved A (--commit HEAD) / B pairs of `brokkr bench
--iterations 1 index-integrity --dataset germany --variant indexed
--direct-io yes`, cold and warm, plus one other direct-I/O reader that uses
the same path. Keep a real gain without ugly code; else stash as
notes/stashed-perf-001-concurrent-direct-reads.patch and restore. Record in
read-pipeline.md, update PERF-001 per the header rules, CHANGELOG if
user-visible and above about 10 %. Durable docs never link to notes/.
Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design, files, why refusals stay identical, cells and run IDs,
verdict, anything surprising.
