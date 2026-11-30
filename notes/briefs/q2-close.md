Task: work the "CLOSE - Retire these specific shapes" section, the "Shelved
patches affected by later work" section and the "Stale claims and notable
findings" section of notes/briefs/queue2.md in pbfhogg.

For each CLOSE item: confirm the evidence still holds at HEAD, leave the
owed code comment at the named site (no finding IDs in code) and any
reference/ or docs/ correction, then remove that shape from
notes/performance.md per its header rules. For each affected shelved patch:
if a later commit made it obsolete, delete the patch file and say so where
it is cited; if its premise changed in a way that could revive it, add one
line to the matching notes/performance.md entry saying which commit changed
it. Fix every stale claim listed (in notes/ or in durable docs).

You may run `brokkr check` (it must pass at the end) and read-only brokkr
commands; no benches. Mark each item done in queue2.md. Do not commit.

Report: what was closed, deleted or corrected, files changed, and anything
whose evidence no longer held.
