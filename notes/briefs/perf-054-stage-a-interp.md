Task: parallelize geocode build Pass 3 stage A interpolation in pbfhogg.

Context: the uncommitted working tree already parallelizes Pass 3 stage A
streets (crates/lib/src/geocode_index/builder/pass3.rs, new tunable in
tunables.rs, serial-oracle test in builder/mod.rs): workers cover and
partition contiguous runs of ways on the build executor instead of a serial
flattening step between parallel S2 coverage and bucket writes. Planet wall
dropped about 5 %, the streets span 10.1 s to 6.8 s. Stage A interpolation
still uses the same serial flattening pattern. Apply the same approach to it,
reusing the streets machinery where it fits rather than duplicating it.

Requirements:
- Byte-identical output to the serial path, including equal-cell record order
  and interpolation identities. Extend or add a serial-oracle test covering
  interpolation across several runs.
- Repo conventions from AGENTS.md apply. Do not run cargo, brokkr or
  benchmarks; do not commit. Do not undo or restructure the streets change
  except to share code with it.
- If interpolation volume is too small for this to matter, or it cannot be
  done without changing output, stop and explain.

Report changed files, why output stays identical, and anything surprising,
including bugs or optimizations outside scope.
