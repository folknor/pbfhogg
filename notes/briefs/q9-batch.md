Task: continue draining notes/briefs/queue.md in pbfhogg: the "NEEDS-BENCH,
in dispatch order" section, then PERF-088 in notes/performance.md (new:
overlap the output file's writeback with earlier work; see its entry and
reference/performance/write-pipeline.md). Skip sub-items already marked.

Each NEEDS-BENCH item needs an input or bench shape that does not exist yet.
For each: build what is needed the project's way - a registered script bench
(convention in the header of brokkr.d/benches.toml; scripts in benches/;
validate with `brokkr bench --dry-run`) and/or a derived dataset produced
with `brokkr run pbfhogg -- ...` and registered with `brokkr run --with
pbfhogg pbfhogg-datasets -- promote ...` (see reference/dataset-promotion.md
and AGENTS.md). Keep derived inputs no larger than the question needs; never
build planet-sized derivatives without saying why first. Then measure and
decide exactly as before:
- CLOSE (remove from notes/performance.md per its header rules, code comment
  at the site, record in reference/performance/);
- IMPLEMENT if local with a clear bound (tests, `brokkr check`, the
  relevant denmark verify, two interleaved A (--commit HEAD) / B pairs, keep
  only beyond 3 %, else stash as notes/stashed-<id>-<slug>.patch and
  restore; durable docs never link to notes/);
- DEFER (record, narrow).
If an item needs a bench input that cannot reasonably be built on this host,
record that and move on. CHANGELOG.md "### Changed" only for kept user-facing
gains above about 10 % (the verifier is internal: never changelog it).
Mark every item in notes/briefs/queue.md.

You are the only agent running; brokkr strictly one command at a time; never
`brokkr fstrim`; no verify above germany. Do not commit. Stop and report
after each item that leaves changes outside notes/ (new bench scripts,
datasets config, comments, code); I will message you to go on.

Report per item: what you built, commands and run IDs, verdict, files
changed, anything surprising.
