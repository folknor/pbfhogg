Task: triage the remaining pbfhogg performance backlog into a work queue.

Read notes/performance.md (every remaining entry) and, as needed, the code it
names, the reference/performance/ records, and brokkr.d/benches.toml plus
brokkr.d/hosts/bygg.toml for what can be measured on this host. Read-only:
write only notes/briefs/queue.md. No cargo, brokkr or commits.

Context: we are draining this file one item at a time. Each item gets an
implementing agent, then the orchestrator runs brokkr check and matched
planet (or smaller) A/B cells, then lands or shelves it. Recent lessons:
several prototypes were neutral because the targeted stage was not the bound
(compression or decompression dominated, or the stage already ran on all
cores). Prefer items whose bound is shown by existing sidecar or profile
evidence in the reference records.

For each remaining entry (and each separable sub-item), give:
- verdict: DO (concrete, measurable now), MEASURE-FIRST (needs a cheap
  measurement or profile to decide; say exactly which brokkr command),
  NEEDS-BENCH (needs a new bench input or script; say what), CLOSE (no
  plausible payoff, or settled by recorded evidence; say which evidence and
  which code comments the closure owes), or HUGE (multi-week rewrite; say
  the smallest first slice that would pay on its own, if any);
- expected payoff with the evidence behind it;
- files it would touch (to avoid overlap);
- a one-paragraph implementer brief for DO items.

Order queue.md by expected payoff per effort, DO items first. Flag anything
surprising you notice, including bugs or stale claims in the file.
