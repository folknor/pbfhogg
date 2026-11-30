Task: work through the following MEASURE-FIRST items of notes/briefs/queue.md in
pbfhogg, in this order: PERF-087 (indexed gzip derive), PERF-014 (both
sub-items), PERF-042 (tags-count partition owners), PERF-054 (Pass 2b string
pool clone), PERF-053 (boundary admin query fast path). Each section in
queue.md names the exact command(s); the entries live in notes/performance.md.

You are the only agent running and may run brokkr yourself, strictly one
command at a time (benches, sidecar, results, test, check, verify on denmark
or germany). Never `brokkr fstrim`, never verify on datasets larger than
germany, no planet cells without a reason stated in the item.

For each item:
1. Run the measurement and read the phase split / profile.
2. Decide:
   - CLOSE if the evidence shows no material payoff: remove the entry or
     sub-item from notes/performance.md per its header rules, leave a code
     comment at the named site saying why (no finding IDs in code), and
     record the measurement in the owning reference/performance/ file.
   - IMPLEMENT if the evidence shows a clear bound and the change is local
     (roughly one module, under a day): implement it with tests, pass
     `brokkr check`, run matched interleaved A (--commit HEAD) / B cells
     (two pairs), keep only if beyond 3 % noise, otherwise stash as
     notes/stashed-<id>-<slug>.patch and restore the code. Record either way.
   - DEFER if it needs a large rewrite: record the measurement and narrow
     the entry to what the measurement showed.
3. Mark the item in notes/briefs/queue.md with the verdict.

Do not commit; but after each item that leaves code changes, stop and report
so I can commit before you continue (I will message you to go on). Items
that only change markdown you may continue past.

Report, per item: commands and run IDs, what bounds it, verdict, files
changed, and anything surprising.
