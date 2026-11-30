Task: shelve the field-policies reuse change in pbfhogg and close PERF-082.

The uncommitted tree (on HEAD fe9a7199) changes crates/verify/src/checks/
field_policies.rs and crates/verify/src/opl_compare.rs, plus reference/
verify.md, reference/performance/verifier.md, notes/performance.md and
notes/briefs/queue.md. Measured on warm denmark: PASS 248/245 ms before,
241/240 ms after; osmium cat launches 77 in both (HEAD already retained the
small decodes), opl merges 60 -> 45. Neutral; not worth the code.

Do:
- Save the crates/verify changes as
  notes/stashed-perf-082-field-policies-reuse.patch (against fe9a7199; you
  may use git diff), then restore those code files to HEAD.
- Revert the reference/verify.md edits that describe the shelved behaviour.
- In reference/performance/verifier.md, keep the measurement but record it
  as declined, with the patch name.
- Remove PERF-082 from notes/performance.md entirely: the estimated 40
  launches were already saved at HEAD, the remaining whole-check cost is about
  0.25 s warm, and cold slice acquisition (two cached osmium getid runs) is
  cached across runs. Leave a short code comment at judge_policies saying why
  the per-policy comparisons are not deduplicated (no finding IDs in code).
- Mark item 2 in notes/briefs/queue.md as declined.
- Run `brokkr check` once at the end; it must pass. No commits.
Report what you changed.
