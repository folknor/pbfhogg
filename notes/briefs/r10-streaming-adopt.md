Task: adopt the streaming schedule from commit 5bd0c9e4..HEAD in pbfhogg
(the latest commit, "Stream time-snapshot's schedule to workers during the
header walk"; read its message, crates/lib/src/scan/classify.rs's streaming
producer and the time_filter caller) in the next dense consumers that wait
for a full header walk. The previous agent named all-kind `cat --clean` and
unindexed `repack` as candidates. Find others the same way (callers of the
full schedule walk that schedule every data blob and do not need global
sizing before work starts) and rank them by measured cold header-walk cost.

For each adopted consumer: keep its existing partial-index and buffering
policies, precondition order, refusal priority (including a partial index
found after workers started) and output bytes; add a regression test per
consumer like the time-snapshot one. Measure each with two interleaved cold
A (--commit HEAD) / B pairs on germany (evict the input with file-scoped
POSIX_FADV_DONTNEED before every cell, both arms, as the previous agent
did) plus one warm pair, using the consumer's registered bench (copy-pbf
--clean yes, reencode-pbf with its unindexed/forced param, etc.). Keep each
consumer's adoption only if it is a real gain without ugly code; revert the
others. Run the matching denmark verifies.

You are the only agent running and may run brokkr yourself, strictly one
command at a time; never fstrim. Record in the owning performance files and
read-pipeline.md, update PERF-004 per the header rules, extend the
CHANGELOG entry if a user-visible gain is above about 10 %. Durable docs
never link to notes/. Do not commit; stop after the first consumer you keep
or revert and report, I will message you to continue.

Report per consumer: walk cost, cells and run IDs, verdict, files changed.
