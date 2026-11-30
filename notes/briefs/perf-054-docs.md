Task: record a landed measurement in pbfhogg docs. Edit only markdown.

The uncommitted working tree parallelizes geocode build Pass 3 stage A
streets: workers cover and partition contiguous runs of ways on the build
executor (crates/lib/src/geocode_index/builder/pass3.rs, new tunable in
tunables.rs), output byte-identical to the serial path, with a serial-oracle
test.

Measurement on host bygg, planet `brokkr bench --iterations 1 geocode-build`,
interleaved after one fstrim. A = HEAD ebffbee6, B = working tree on ebffbee6:
A 1m23s (run f8636bad), B 1m18s (3efaa757), A 1m21s (27cc02ce), B 1m17s
(b37fcdad). About 5 % faster, sign-consistent in both pairs.

Do:
1. Add a section to reference/performance/geocode.md in the style of its
   existing sections (current baselines first, History after; follow that
   file's conventions). You may read the sidecars for per-phase detail with
   `brokkr sidecar <uuid> --durations --human` if it helps state the stage A
   streets span change; no other commands.
2. Update PERF-054 in notes/performance.md: stage A streets is done; what
   remains is the serial Pass 2 consumer and Stage A interpolation, which uses
   the same serial flattening pattern stage A streets had. Follow the rules in
   the file header.
3. Add nothing to CHANGELOG.md unless its existing entries show it records
   perf gains of this size.

Report what you changed.
