Task: implement the first slice of PERF-079 in pbfhogg's verifier: the
OSC listing path. Read PERF-079 in notes/performance.md (plans from both
hunters, and what was already closed or landed: bulk memchr scanning in
b866c948, closed fixture reuse, UTF-8 validation and within-mode overlap),
reference/verify.md and reference/performance/verifier.md, and
crates/verify/src/osc.rs, checks/merge_changes.rs and
verify_change_listing.rs. Latest: fresh germany merge-changes verify (eight
diffs) passed in 54.1 s with 16.2 s in osmium decoding; the earlier model
put replay at about 3 % before replacement costs. The path reads each file
twice, joins the XML metadata scan to osmium's OPL by position, writes an
escaped listing, concatenates listings, externally sorts occurrence
descriptors, seeks back into text per survivor, re-sorts by action.

Pick the slice the measurements support (for example one decompressed XML
stream feeding both the strict scan and osmium's body decoder, or emitting
survivors as already-ordered action streams without the second sort), after
first attributing the 54 s with step timing. Keep the first-regression
witness, byte parity for listings, the independent model ahead of any
production verdict, and the mixed-timestamp, delete body and absent-vs-empty
attribute behaviour.

You are the only agent running and may run brokkr yourself, strictly one
command at a time: tests, `brokkr check`, `brokkr run --with pbfhogg
pbfhogg-verify -- merge-changes --dataset germany --osc-range 4705..4712`
(--fresh-reference for cold) and denmark merge-changes. Interleaved A / B
pairs, as many as needed. Keep a real gain without ugly code; else stash as
notes/stashed-perf-079-<slug>.patch and restore. Record in verifier.md and
verify.md, update PERF-079 per the header rules. No CHANGELOG (internal).
Durable docs never link to notes/. Do not commit.

Report: attribution, design, files, cells and run IDs, verdict, anything
surprising.
