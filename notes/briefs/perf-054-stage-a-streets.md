Task: parallelize geocode build Pass 3 stage A streets in pbfhogg.

Context: notes/performance.md entry PERF-054 (read it). The last two commits
(f1426852, ebffbee6) parallelized Pass 3 stage B bucket sorts, reads and the
first partition on the build executor. In the latest planet run Pass 3 stage A
streets took 11.4 s serially, Pass 2 26.7 s. Stage A streets is the target
here; leave Pass 2 alone. Look at how stage B was parallelized and follow the
same style (build executor, tunables in crates/lib/src/tunables.rs).

Requirements:
- Output must be byte-identical to the serial path: preserve equal-distance
  tie order, record order, string identities. Add a test that compares the
  parallel result against a serial oracle the same way the stage B tests do.
- Follow the repo conventions in AGENTS.md (strict clippy, no unwrap/expect,
  invariants checked in release, no gremlin characters).
- Do not run cargo, brokkr or any benchmark; the orchestrator builds, tests and
  measures. Do not commit.
- If stage A streets turns out not to be parallelizable without changing
  output, or the serial part is something else, stop and explain rather than
  forcing it.

Report: what you changed (files), why output stays identical, anything
surprising you noticed along the way, including bugs or other optimizations
outside this scope.
