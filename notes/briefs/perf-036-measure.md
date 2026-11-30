Task: make the first measurement in PERF-036 runnable in pbfhogg.

Read PERF-036 in notes/performance.md. Its "First step" asks to measure a valid
catch-up chain on planet: base PBF at replication seq 4913, OSCs 4914..4920,
default (unsimplified) merge-changes, then one apply-changes of the merged
OSC. Wanted: merge-plus-apply wall, apply's OSC ingest wall, peak anon memory
during ingest and across the run.

Find out from brokkr.d/benches.toml, benches/, and `brokkr bench NAME --help`
(you may run `brokkr bench --dry-run ...` and `brokkr bench NAME --help`, and
`brokkr env`; no real benches, no cargo) whether this can already be expressed:
- which planet base snapshot sits at 4913 and whether OSCs 4914..4920 are
  registered for it (brokkr.d/hosts/bygg.toml);
- whether apply-diff can take a merged OSC produced by merge-diffs, and which
  markers delimit apply's ingest span.

If it cannot be expressed, add a registered script bench following the
convention in the header of brokkr.d/benches.toml (likely a compare-style or
apply-changes family script that runs merge-changes then apply-changes on the
merged output, timing both, with the stop and marker conventions of sibling
scripts). Validate it with `brokkr bench --dry-run`.

Do not run real benches, do not commit. Report the exact command(s) I should
run, what each measures, and anything surprising.
