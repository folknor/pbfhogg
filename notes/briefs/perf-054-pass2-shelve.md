Task: shelve the geocode Pass 2 parallel-consumer prototype in pbfhogg.

The uncommitted working tree on HEAD ebffbee6 contains three things:
1. Pass 3 stage A streets parallelization (builder/pass3.rs, its tunable,
   its serial-oracle test in builder/mod.rs, docs in
   reference/performance/geocode.md, CHANGELOG.md, PERF-054). KEEP.
2. A code comment in pass3.rs on why stage A interpolation stays serial, and
   the PERF-054 edit dropping interpolation. KEEP.
3. The Pass 2 consumer parallelization: builder/pass2.rs, the new
   builder/pass2/records.rs, its batch tunable in tunables.rs, its
   serial-oracle test in builder/mod.rs, and any related edits. SHELVE.

Measurement (bygg, planet geocode-build --iterations 1, same suite after one
fstrim): streets-only working tree 1m18s (3efaa757) and 1m17s (b37fcdad);
streets + Pass 2 1m20s (338c6733). Sidecar compare b37fcdad vs 338c6733:
PASS2A 17.5 s -> 18.0 s, PASS2B 5.5 s -> 5.2 s, i.e. neutral. Pass 2a already
runs at about 29 cores, so the serial consumer was not its bound.

Do:
- Save item 3 alone as notes/stashed-perf-054-geocode-pass2-consumer.patch
  (made against ebffbee6 plus the streets change; say so). You may use git
  read commands such as git diff to produce it. Then revert item 3 from the
  tree so items 1 and 2 remain intact and compile-consistent.
- Record the cells and verdict in reference/performance/geocode.md, following
  that file's conventions.
- Update PERF-054 in notes/performance.md: the Pass 2 consumer prototype was
  neutral, why, and a "To resurface" paragraph naming the patch, its base and
  what a retry needs (a profile showing the consumer, not pass 2a CPU work,
  bounds the pass). Mention the noticed Pass 2b node string pool clone as
  remaining. Follow the file header rules; leave a code comment at the Pass 2
  consumer explaining why it stays serial (no finding IDs in code).
- No cargo, brokkr or commits.

Report what you changed.
