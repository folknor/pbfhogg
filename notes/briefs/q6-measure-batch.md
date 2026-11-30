Task: work through these MEASURE-FIRST items of notes/briefs/queue.md in
pbfhogg, in this order: PERF-006 residue (both bullets), PERF-041 (indexed
changed OSC full-element reads), PERF-019 (multi-region node frames),
PERF-008 (apply output sizing), PERF-035 / PERF-009 (apply scheduler
boundary), PERF-046 (location check partitions), PERF-030 (external ALTW
request traffic). Each section in queue.md names the exact command(s); the
entries live in notes/performance.md. Items already marked in queue.md are
done - skip them.

You are the only agent running and may run brokkr yourself, strictly one
command at a time (benches, sidecar, results, test, check, verify on denmark
or germany). Never `brokkr fstrim`, never verify on datasets larger than
germany. Planet or europe cells only where the item says germany cannot
resolve it, and then at most four cells per item.

For each item:
1. Run the measurement and read the phase split / profile.
2. Decide:
   - CLOSE if the evidence shows no material payoff: remove the entry or
     sub-item from notes/performance.md per its header rules, leave a code
     comment at the named site saying why (no finding IDs in code), and
     record the measurement in the owning reference/performance/ file.
   - IMPLEMENT if the evidence shows a clear bound and the change is local
     (roughly one module, under a day): implement with tests, pass
     `brokkr check` and the relevant denmark verify, run matched interleaved
     A (--commit HEAD) / B cells (two pairs), keep only if beyond 3 % noise,
     otherwise stash as notes/stashed-<id>-<slug>.patch and restore the code.
     Record either way, and add a CHANGELOG.md Unreleased entry under
     "### Changed" for a kept user-visible gain, matching existing entries.
   - DEFER if it needs a large rewrite: record the measurement and narrow
     the entry to what the measurement showed.
3. Mark the item in notes/briefs/queue.md with the verdict.

Do not commit; after each item that leaves code changes (comments count),
stop and report so I can commit; I will message you to go on.

Report, per item: commands and run IDs, what bounds it, verdict, files
changed, and anything surprising.
