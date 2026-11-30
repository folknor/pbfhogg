brokkr check fails on your new test:

FAILED roundtrip_invariants::unindexed_diff_and_derive_report_later_faults_at_the_cursor
crates/lib/tests/roundtrip_invariants.rs:1085:21 assertion `left == right` failed
(sweep 'all': --features linux-direct-io,linux-io-uring, rustflags --cfg
pbfhogg_test_hooks)

Find out whether the test or the implementation is wrong; the contract is
that faults surface exactly as the serial path reports them. You are the only
agent running, so you may now run
`brokkr test unindexed_diff_and_derive_report_later_faults_at_the_cursor --sweep all`
(and other single `brokkr test NAME` runs) to iterate. Then run `brokkr check`
once at the end and make it pass. No benches, no commits. Report the cause
and the fix.
