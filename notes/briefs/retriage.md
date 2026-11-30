Task: re-rank what remains open in pbfhogg's notes/performance.md against
current HEAD. Read-only except for writing notes/briefs/queue2.md. Since
notes/briefs/queue.md was written, a long run of work landed or was
shelved (see `git log --oneline -80` and the reference/performance/
records). Many entries were narrowed; some may now be stale.

For every remaining entry or sub-item, give: what it is in one line; the
latest measured bound with its run or commit; whether the premise still
holds at HEAD (check the code); a verdict - NEXT (worth an implementing
agent now, with the expected payoff), NEEDS-DECISION (needs the
maintainer: say exactly what decision), NEEDS-INPUT (needs a bench input
or host this machine lacks: say what), or CLOSE (no plausible payoff or
superseded: say which evidence and which code comment the closure owes).
List shelved patches under notes/stashed-*.patch whose premise changed
because of later commits, with the commit that changed it.

Order queue2.md by expected payoff per effort, NEXT items first, each with
a one-paragraph implementer brief. Flag stale or wrong claims in
notes/performance.md and anything surprising. No cargo, brokkr or commits.
