Task: implement the first slice of PERF-056 in pbfhogg: the geocode build
resolving way coordinates with the existing sparse location-join machinery
instead of its own pass-2 way resolution. Read PERF-056 and PERF-054 in
notes/performance.md (plans recorded there), reference/performance/
geocode.md, crates/lib/src/geocode_index/builder/, and the sparse ALTW code
in crates/lib/src/commands/altw/. Commit d7f0f6e2 just added a direct ALTW to
export handoff (export/located.rs, altw/passthrough.rs) - reuse that seam if
it fits. Latest planet build on bygg is about 77 s; germany build about
6 s; Pass 2 is the largest phase (planet 26.7 s; its consumer was already
judged not to be the bound). The germany build stages a 923 MB way store.

Constraints from the entry: geocode needs addresses from every node blob;
straddling blobs must not duplicate address extraction; geocode refuses
conflicting duplicate coordinates (sparse does not compare); geocode drops
missing coordinates and tracks interpolation completeness (zero
substitution would change results); do not materialize an ALTW PBF. The
built index must be byte-identical to HEAD's.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- geocode --dataset denmark --variant indexed`, and two
interleaved A (--commit HEAD) / B pairs of `brokkr bench --iterations 1
geocode-build --dataset germany --variant indexed`, plus at most four planet
cells if germany cannot show it. First confirm from a sidecar that way
resolution is a material share of the build. Keep a real gain without ugly
code; else stash as notes/stashed-perf-056-geocode-location-join.patch and
restore. Record in geocode.md, update PERF-056 per the header rules,
CHANGELOG "### Changed" if above about 10 %. Durable docs never link to
notes/. Do not commit.

Several days of work for a person is fine; stop and report a design
question the code and docs cannot settle rather than guess.

Report: design, files, why the index stays byte-identical, cells and run
IDs, verdict, anything surprising.
