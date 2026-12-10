# Pre-release checklist

Items that must be settled before the next release is cut. Delete an item
when it is done; delete this file when the release is out.

The README tables were re-measured on 2026-12-09 at `0fcba49c` (cells and
UUIDs in `reference/performance/cross-command.md`, "README campaign
(bygg, 2026-12-09, at `0fcba49c`)"; rerun with
`scripts/readme-planet-cells.sh` and `scripts/readme-vs-osmium.sh`).
Against the 2026-11-09 campaign at `53360af4`, the rows below came out
slower. Each needs a verdict: a real regression to fix, an accepted
trade recorded as such, or an artifact of the measurement.

One difference between the two campaigns colours every writer row: the
November campaign trimmed the drive before each write-heavy planet cell,
the December one did not (AGENTS.md reserves trims for matched A/B
suites). The drive takes about the first 60 GB of a write at about
3 GB/s and the rest at about 1.2-1.3 GB/s, and a write that follows
another large one gets only the slow rate.

## Root-caused on 2026-12-09 (bygg)

Every number below is a stored cell on bygg; the `--rounds` invocations
are matched and interleaved. Fix A and Fix B have landed.

### Fix A: landed

Streamed classify passes lost their body read-ahead (the 2026-12-09
investigation: `check --ids`, `check --refs`, time-filter and
`cat --clean` 1 to 8 s slower on planet). Landed as "Advise the bodies a
streamed classify pass will read" (`read::body_advice`), after the full
procedure: scouts, design spar, step-4 review, codex and claude l4
rounds, every new test mutation-proved. Record, final matched cells and
counters: check.md, "Streamed passes advise their bodies"; all four
regressed commands faster than both the streamed base and the old
scheduled parents, every other streamed workload faster too; `verify
all` on Denmark 25 of 25 on the final build. Reports and dispositions in
`.plans/` (`fix-a-design.md`, `l4-*`, `review-fix-a-claude.md`).

Decided, do not reopen: per-body state stays in one offset-keyed map
(state on the job is #119's shape); no advice-lead counters; no
cancellation waker for a parked adviser (a cancelled pool's end wakes
it); renumber pass 1 gets no advice (never had any; advice on it never
measured); no pre-start offer queue (a body read before tracking opens
could be charged and never settled). No CHANGELOG entry: the regressing
conversions landed after 0.6.0, so no release regressed, and
`## Unreleased` already says `check` and the others got faster. Body
advice is a stopgap until #119; its single adviser thread is the ceiling
(about 13 s of WILLNEED calls in a 16 s `check --ids` run, `8d312186`).

The 2026-12-09 proposal, the shared `StreamAhead`, was not taken: a
byte-range adviser reads the bodies subset passes skip.


### Fix B: landed (#144)

time-filter snapshot peak memory, about 700 MiB to about 1.25 GiB from
`da1f1a55`. The holder was the `Records` projection's per-element
vector: 40 bytes per element, and planet blocks of this input hold
about 229,000 elements, so 9 to 20 MB per worker. The earlier reading
of "little of the peak" assumed Germany's 8,000-element blocks. Landed
as "Time-filter snapshot judges elements without a per-element
projection", after the procedure: design spar, area scout, step-4
review, every new test mutation-proved.
Matched planet: 118.2 to 116.1 s, faster 4 of 4, peak 1,180 to 1,255
MiB down to 657 to 674 MiB; Germany about 1 % slower, accepted. Record:
time-filter.md, "Snapshot path without the per-element projection". No
l4 rounds: the only `read/` edit is one shared `pub(crate)` claim
helper in `read/dense.rs`, not read machinery. No CHANGELOG entry: the
regression landed after 0.6.0. The history path keeps `Records` (#145).

### #136 is not involved

The scout (`.plans/scout-136.md`, its L4) found `check --ids` does not
run on `run_pipeline`; it runs `stream_project_phase_ordered_routed`.
#136 stays post-release. The scout's other laterals still need an
ending before the report is deleted.

### Cleared: `multi-extract --simple` (119 to 125 s)

Its routes run scheduled passes only, so Fix A does not reach it.
`53360af4` against HEAD `65e8ffa8`, matched (invocation `507fd72a`):
115 and 120 s against 119 and 120 s; only the first cell of the
invocation stands out, the known first-cell effect. No regression;
the campaign delta was drive state.

### Cleared: external `add-locations-to-ways` is not a trade

The campaign read 294 to 319 s for peak 11.1 to 6.0 GiB and this list
called it a deliberate trade. Matched with `--fstrim yes` on every
cell:

- `53360af4` against HEAD (invocation `007f7371`): 382.3 and 395 s
  against 319.6 and 308 s, HEAD faster 2 of 2, about 20 %; peak anon
  9.6 GiB (`3f96d828`) against 5.6 GiB (`029b5f79`).
- `6c86e50c` (2026-12-01) against HEAD (invocation `fa57dd49`): 304 and
  318 s against 311 and 311 s, level; so nothing regressed after the
  memory work either.

HEAD is faster and smaller. November's 294 s at `53360af4` and the
2026-12-01 272 s at `6c86e50c` were that day's drive; the walls of
these cells move tens of seconds between days on identical code. The
CHANGELOG's "Reduced memory" entry is correct as it stands.

## Regressions to investigate

None left untested. Fix A and Fix B, both landed above, are the
regressions found.
`sort` is cleared: on a rested, trimmed drive it ran 48.3 s
(`a24e7254`), level with the rested `cat`, and the README row takes it.

## Tickets to land first

- [ ] **#141: the library cannot build off Unix, yet `input.rs` keeps
  not-Unix arms and docs for it.** The one open ticket that can mislead a
  user about what ships. Remove the dead arms and make the docs and crate
  metadata say Unix-only; keep the non-Linux Unix paths (the handoff's
  note on the ticket). `bz show 141` has the detail from #140's review.

## Before cutting the release

- [ ] Re-measure on the release commit, and update in the README and the
  performance guide, the rows Fix A and Fix B change: `check --ids`,
  `check --refs`, bare `check`, `cat --clean version`, `time-filter`
  (wall and peak), `inspect --nodes`, tag counts, two-pass `tags-filter`,
  `repack`, `degrade`. They still carry `0fcba49c` walls.
- [ ] `brokkr check --profile full` green on the release commit.
- [ ] `brokkr run verify all --dataset denmark` and
  `--dataset germany` pass on the release commit.
- [ ] CHANGELOG: give `## Unreleased` its version and date; re-read the
  Breaking section against the final code.
- [ ] Version bumps in `crates/lib/Cargo.toml` and `crates/cli/Cargo.toml`,
  with `Cargo.lock` committed.
