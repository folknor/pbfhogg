Task: implement the first slice of PERF-030 in pbfhogg: deduplicated,
framed external add-locations-to-ways requests. Read PERF-030 in
notes/performance.md (plan and model recorded there), the external ALTW
sections of reference/performance/add-locations-to-ways.md and
reference/pipeline.md, and crates/lib/src/commands/altw/external/ (stage 1,
requests.rs, stage 2, stage2_table.rs, keys, stage 3). Recorded: germany
sample 2466ee76 found 17.7 % duplicate requests within fragments; framed
requests with delta-coded replies cut modelled scratch bytes by 29.2 % and
per-group dictionaries another 5.6 % at about 20 ns per occurrence; europe
spends 74.6 s in stage 2 at about 5.2 of 6 cores. Requests now go to one
private extent file per producer (5bd0c9e4), and whole-blob coordinates can
skip scratch (9550e5f1); rescans were closed.

Goal: the smallest slice of the format change that pays on its own - for
example within-fragment dedupe plus framing with blob identity once per
fragment - keeping output bytes, pin semantics, stale-location stripping,
refusals and their order, and the scratch precheck (update its estimate if
the format shrinks).

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- add-locations-to-ways --dataset denmark --mode all`,
interleaved A (--commit HEAD) / B pairs of `brokkr bench --iterations 1
embed-locations --dataset germany --variant indexed --index-type external`
(and up to four europe cells if germany cannot show it; say why). Report
wall, stage spans, scratch bytes and peak anon. Keep a real gain (wall or
scratch) without ugly code; else stash as
notes/stashed-perf-030-request-format.patch and restore. Record in the ALTW
record, update PERF-030 per the header rules, CHANGELOG if user-visible and
large. Durable docs never link to notes/. Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design, files, why output stays identical, cells and run IDs,
verdict, anything surprising.
