Not committing yet. Under the project's rules a regression is only ignored
below 2-3 % when the patch has other benefits; the capped cells regress 5.2 %
and 2.7 % (mostly stage 2), and whole-run peak anon rises 3-12 % although
Pass A's falls. Both need explaining and, if possible, fixing before keep:

1. Why is capped stage 2 slower now that it opens 30 files instead of
   7,680? Find the cause (pread pattern, extent order, advice calls,
   readahead, the drain order vs the old per-shard files) from a sidecar
   and counters, and fix it if you can.
2. Where does the whole-run peak rise come from (which phase, which
   allocation), given Pass A fell by 1.0-1.3 GiB? Fix it if it is avoidable.

Then re-run two interleaved pairs each, default and capped, and report.
Keep only if neither regression remains above 2-3 % or you can show it is
not real; otherwise stash as notes/stashed-perf-032-private-extents.patch,
restore, and keep the records. Same rules as before; do not commit.
