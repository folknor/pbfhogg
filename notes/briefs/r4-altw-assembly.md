Task: implement whole-blob assembly for pbfhogg's external add-locations-to-
ways join (PERF-031, first slice). Read PERF-031 and PERF-032 in
notes/performance.md including the plan recorded there, the external ALTW
sections of reference/performance/add-locations-to-ways.md and
reference/pipeline.md, and crates/lib/src/commands/altw/external/. Latest
measurement (germany 862f694c): stage 3 writes and stage 4 rereads 2.55 GB
of coordinate scratch for 8,441 whole blobs, stage 4 never stalls waiting
for coordinates; earlier planet runs show the scratch precheck and payload
volume at planet scale (hundreds of GB). Stage 3 slot reads are already
chunked (499b7f53); a packed per-way payload format was closed.

Goal: for bounded groups of whole way blobs, one worker reconstructs their
coordinates, reads the way blobs, splices and compresses, so those blobs
skip the stage 3 to stage 4 coordinate scratch; keep the existing path as
the fallback for straddlers and oversized groups. Preserve output bytes,
stale-location stripping, pin semantics, framing checks, refusals and their
order, and cancellation. Bound memory by bytes; tunables in tunables.rs.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- add-locations-to-ways --dataset denmark --mode all`, and two interleaved A (--commit HEAD) / B pairs of `brokkr bench
--iterations 1 embed-locations --dataset germany --variant indexed
--index-type external`. If germany cannot show the effect, up to four
europe cells are allowed; say why. Report peak anon and scratch bytes as
well as wall. Keep for a wall gain beyond 3 % or a material scratch cut at
comparable wall; else stash as notes/stashed-perf-031-whole-blob-assembly.patch
and restore. Record in the ALTW performance record, update PERF-031 per the
header rules, CHANGELOG.md if a user-visible gain is above about 10 %.
Durable docs never link to notes/. Do not commit.

This may be several days of work for a person; take the time it needs, and
stop and report if a design question cannot be settled from code and docs.

Report: design, files, why output and refusals stay identical, cells and
run IDs, verdict, anything surprising.

The verifier stages the companion launcher plan since `11b5052d`.
