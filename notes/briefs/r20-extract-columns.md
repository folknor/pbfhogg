Task: extend pbfhogg's dense-column polygon classification to the extract
routes that still use general element iteration (PERF-020 residue). Commit
d75a6087 made sorted complete-ways and smart polygon extracts (single and
multi-region classifier) read dense coordinate columns: 12-15 % on denmark
Copenhagen. Read its commit message, PERF-020 in notes/performance.md (it
names the remaining simple and unsorted routes), reference/performance/
extract.md, and crates/lib/src/commands/extract/ (polygon.rs, simple.rs,
fused.rs, multi*.rs, common.rs). Bench regions: the three denmark municipal
boundaries registered in brokkr.d/hosts/bygg.toml.

Goal: the same column path for the remaining routes, with exact polygon
membership (holes, boundaries, antimeridian rules) unchanged and identical
output. First confirm on a profile that classification is material on each
route; skip a route where it is not and say so.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests (extend the plain-node regression test), `brokkr
check`, `brokkr run --with pbfhogg pbfhogg-verify -- extract --dataset
denmark --variant indexed` and `-- multi-extract`, and interleaved A
(--commit HEAD) / B pairs of `brokkr bench --iterations 1 region-extract
--dataset denmark --variant indexed ...` with the polygon regions and the
simple strategy, and the unsorted route (find how the bench reaches it,
e.g. a raw or unsorted snapshot plus --force-extract). As many pairs as
needed; small walls on denmark may need more pairs or germany. Keep a real
gain without ugly code; else stash as
notes/stashed-perf-020-extract-columns.patch and restore. Record in
extract.md, update PERF-020 per the header rules, extend the existing
CHANGELOG entry if user-visible. Durable docs never link to notes/.
Do not commit.

Report: per route attribution, design, files, cells and run IDs, verdict.
