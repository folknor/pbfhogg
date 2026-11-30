Committed (3c2b3ce7 follow-up). Before the next queue item, chase your
surprising finding: on germany daily apply-diff the output descriptor close
took 532 ms of a 533 ms writer flush in a 3.0 s run, after the pool joined.

Find out why close is that slow (writeback forced on close, fsync or
sync_file_range, O_DIRECT tail handling, munmap, fallocate/truncate,
something in the publish step, or the filesystem), whether other commands
writing through the same writer pay it too (try a germany cat or repack),
and whether it is avoidable without weakening the durability or
publication contract documented in reference/ (read it). If there is a
clear, contract-preserving fix, implement it under the usual rules (tests,
brokkr check, denmark verify, two interleaved A/B pairs on germany, keep
beyond 3 %). Otherwise record the finding and add an entry to
notes/performance.md following its header rules. Then stop and report.
