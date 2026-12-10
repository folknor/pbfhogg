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
are matched and interleaved. Fix A has landed; Fix B is open.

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


### Fix B: time-filter snapshot peak memory, allocation churn

Peak anon about 700 MiB to about 1.24 GiB, wall unchanged. Bisected in
single cells (`--stat anon` max): low at `53360af4` (`ce1643bb`),
`7e220758`, `e5f80213`, `4edb8193`, `1361533e` (`d6886f9a`); high at
`da1f1a55` (`1de1cb2e`), `31d469b5`, `37b8a8d1`, `41f3d624`, `7bc83bbd`,
`5592cd50`, `99b31fdb` and HEAD. The first high commit is `da1f1a55`
("Drain the small performance residues across thirteen subsystems",
whose message says "Measurements follow separately"): time-filter
moved to a projection, `time_filter::project::Records`, built per
block.

Allocation profile, Germany, parent `1361533e` (`655dc9da`) against
`da1f1a55` (`e2bd5949`): total allocated 4.3 GB to 42.5 GB, each
worker thread about 165 MB to 1.6-1.8 GB, freed on its own thread,
none of it in an instrumented function. 38 GB over 62,461 blocks is
about 608 KB per block, which matches `Records.records` starting from
`Vec::new()` and growing by doubling to about 8,000 records of 40
bytes (final about 320 KB, about 650 KB allocated over the doublings).
The plateau is flat for the whole run, about 18 MiB per worker at 30
workers, not a queue backing up.

Proven: the churn, and that the extra resident is freed memory kept in
glibc's arenas (end-of-run `mallinfo2`: arena 1,290 MB, 1,290 MB free,
at `da1f1a55` against 394 MB, 393 MB free, at the parent; in-use and
mmapped equal). Not proven: that `Records` is what fills them;
`da1f1a55` is a 70-file commit that also changed the writer side, and
no cell isolates `Records`. The fix test settles it.

Settled since (2026-12-10, all planet single cells on bygg, recorded in
time-filter.md, "Planet snapshot wall and peak, bisected", split table):

- The whole rise is in time-filter's own code. `da1f1a55` with
  `crates/lib/src/commands/time_filter/` restored from `1361533e`
  (commit `59062f78`, built with git plumbing, on no branch) peaks at
  683 MiB (`19255965`). The other changes of `da1f1a55` (writer groups,
  block builder) are not involved.
- `Records` causes all the churn but little of the peak. A prototype that
  keeps the record vector in a thread-local spare (saved as
  `.plans/proto-fix-b.patch`, reverted) brings Germany's `--alloc` total
  back to the parent's 4.3 GB (`df1e4f90`) and the end arena to 477 MB,
  but planet peaks at 1,114 MiB at HEAD (`f4822333`) and 1,165 MiB on
  `da1f1a55` (`51bba630`, `32045a7c`).
- Ruled out, each still about 1,104 to 1,146 MiB: glibc's sliding mmap
  threshold (vector reserved once, `6ff49bb6`); the per-block
  `group_lengths` vector (`d4a270db`, `31c2f0fc`); the encoder's
  iteration (encoding from `block.elements()` as the parent did,
  `be9974b6`, `1983b0ec`); output in flight (writer counters of the low
  and high arms match).
- Left: the `Records` projection riding on validation
  (`BlockBuffer::project` with `Records::new` against the parent's
  `buffer.block()`, which is `project(NoProjection)` plus `into_block`).
  Germany does not show the gap (240 against 221 MB, `91aef601`,
  `9981b8b4`), so it needs planet cells, about 4 minutes each. An
  `--alloc` profile counts volume, not what is held; the next tool is one
  that shows live heap at the peak.

The fix, once the holder is known: the reusable records buffer (the
prototype is a hack; the real one is per-worker state, which the snapshot
path already has, `stream_project_phase_ordered`'s `worker_init`, and the
history path's thread-local scratch), plus whatever the holder needs.
Measure the planet peak back to about 700 MiB, and the wall (prototype
cells ran 115 to 117 s against 124 to 126 s, unmatched). Allocator
tuning is a settled area (see `set_mmap_threshold` in `process.rs`); fix
the allocation, not the allocator. Fix A changes the same function and
the same bench (`time-snapshot`): measure Fix B on top of landed Fix A.
Fix B touches only time-filter's code, not core, so no l4 reviews unless
the holder turns out to live in `read/block.rs`.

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

None left untested. Fix A (landed) and Fix B (open) above are the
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
