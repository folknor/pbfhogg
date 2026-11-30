Task: parallelize the serial Pass 2 consumer of the pbfhogg geocode build.

Context: read PERF-054 in notes/performance.md. Pass 2 takes about 26.7 s of
a roughly 77 s planet build on bygg. Pass 2 parallelizes node processing and
way resolution, but one consumer still interns strings, encodes records,
assigns offsets, writes geometry, collects interpolation metadata and inserts
admin geometry. The entry's suggested shape: workers emit fragments keyed by
source position, remap local string offsets, and assign contiguous IDs and
offsets with prefix sums. The uncommitted working tree already parallelizes
Pass 3 stage A streets (builder/pass3.rs) - leave that alone, but follow the
style of it and of the stage B work (build executor, tunables in
crates/lib/src/tunables.rs, serial-oracle tests in builder/mod.rs).

Requirements:
- Byte-identical index output to the serial path. Preserve equal-distance tie
  order, duplicate admin-way replacement, interpolation identities and string
  equality/interning results. Add a serial-oracle test over input large
  enough to span several worker fragments, including duplicate strings across
  fragments and duplicate admin ways.
- First find out from code (and existing measurements in
  reference/performance/geocode.md) which parts of the consumer actually cost
  time; parallelize what matters, not everything. If the consumer is not the
  real bottleneck of Pass 2, stop and explain.
- Repo conventions in AGENTS.md apply. Do not run cargo, brokkr or
  benchmarks; do not commit.

Small bookkeeping, also yours: Pass 3 stage A interpolation was evaluated and
declined (0.40-0.61 s on planet, under 1 % of the build, per
reference/performance/geocode.md). Add a short code comment at its serial
flattening in pass3.rs saying why it stays serial (no finding IDs in code),
and remove the interpolation item from PERF-054.

Report changed files, why output stays identical, and anything surprising,
including bugs or optimizations outside scope.
