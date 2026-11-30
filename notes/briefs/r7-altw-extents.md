Task: implement the first slice of PERF-032 in pbfhogg: producer-private
scratch extents for the external add-locations-to-ways join. Read PERF-032
and PERF-031 in notes/performance.md (plans recorded there), the external
ALTW sections of reference/performance/add-locations-to-ways.md and
reference/pipeline.md, and crates/lib/src/commands/altw/external/ and
crates/lib/src/scratch.rs. Recent context: stage 1 workers keep a bounded
descriptor cache under a tight limit (29bf38f4); stage 3 hands whole-blob
coordinates to stage 4 in memory (9550e5f1); germany stage 2 opens and
stats 7,680 files and the 30 stage 1 workers hold 1,920 MiB of shard
buffers (862f694c).

Goal of the slice (from the plan): one or a few append-only private scratch
files per producer with large framed extents and a partition directory, so
readers pread committed extents instead of opening a file per shard, with
smaller buffers; keep the scratch precheck, cancellation, error surfacing
before handoff, and the no-durability rule for intermediates. Output must be
byte-identical.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- add-locations-to-ways --dataset denmark --mode all`,
two interleaved A (--commit HEAD) / B pairs of `brokkr bench --iterations 1
embed-locations --dataset germany --variant indexed --index-type external`,
the same under `prlimit --nofile=1024:1024` with `--nofile 1024`, and up to
four europe cells if germany cannot show it. Report wall, peak anon, file
count and scratch bytes. Keep a real gain (wall, memory or descriptors)
without ugly code; else stash as notes/stashed-perf-032-private-extents.patch
and restore. Record in the ALTW record, update PERF-032 per the header
rules, CHANGELOG if user-visible and large. Durable docs never link to
notes/. Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design, files, why output stays identical, cells and run IDs,
verdict, anything surprising.

The verifier stages the companion launcher plan since `11b5052d`.
