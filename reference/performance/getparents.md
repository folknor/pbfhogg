# getparents

Earlier getparents cells (planet and europe walls, the projection change, the
arm dispatch) are in `classify.md`, `projections.md`, `cross-command.md`,
`read-pipeline.md`, `write-pipeline.md` and `memory.md`.

## One read at every blob count: the walker arm and the dispatch go (bygg, 2026-12-07)

ADR-0030. The measured code `ff33e90f` (no indexdata probe, no estimate)
against base `13d25147`, `brokkr bench --rounds 4`, same workload and cache
control as the prototype table below, the planet cells in the same suite after
its trim. The landed commit adds to `ff33e90f` a leading-header fix that
concerns malformed input only, plus tests and documents:

| Dataset, cache | Base | Final | Paired | Invocation |
|---|---|---|---|---|
| planet, cold | 9,742 ms | 9,882 ms | final slower 4 of 4, +144 ms (+1.5 %) | `1035e355` |
| germany, cold | 1,144 ms | 891 ms | final faster 4 of 4, -255 ms | `32bfcfc1` |
| germany, warm | 658 ms | 721 ms | final slower 4 of 4, +63 ms | `b702ba77` |
| germany unindexed (`--variant raw`), cold | 1,341 ms | 1,396 ms | final slower 4 of 4, about +55 ms (+4 %) | cells `b205e562` to `af6005ba` |

The unindexed row measures the landed commit `f22f4d3d`. There the base was
pinned to the walker and the selection can skip nothing, so the final code
reads every body by position through its one stage-1 thread; both arms print
the unindexed-input note.

Before the final code, base `13d25147` dispatched on an estimated blob count (walker below
150,000, full scan at or above, both with the header helpers). Two measurement
variants on top of it: `bf7e8679` always took the full scan, `f162e194` always
the walker. Each row is one `brokkr bench --rounds 4 --commit BASE --commit
VARIANT parent-select`, the configured IDs, no `--add-self`, the input put out
of or wholly into the page cache before each cell (`--cache`). The planet suite
started after one trim. Kernel 7.3.7.

| Dataset, cache | Base picks | Walker | Full scan | Paired | Invocation |
|---|---|---|---|---|---|
| germany (62,461 blobs), cold | walker | 1,142.7 ms | 903.1 ms | full scan faster 4 of 4, -236 ms | `69c450c6` |
| germany, warm | walker | 665.1 ms | 722.2 ms | full scan slower 4 of 4, +56 ms | `ee5237a9` |
| planet (50,816 blobs), cold | walker | 9,766.6 ms | 10,007.0 ms | full scan slower 4 of 4, +239 ms (+2.4 %) | `44461b3a` |
| europe (522,168 blobs), cold | full scan | 7.23 s (`f162e194`) | 6.16 s | walker slower 4 of 4 | `82406315` |

Verdict: the full scan for every input. The threshold sent cold Germany to the
slower read, and Germany changes winner with its cache state, which no file
property predicts. The losses on cold planet and warm Germany are accepted as
measured, end to end, for this query; their cause is not established (below).

A behaviour change beside the timing: under the CLI's `PageCachePolicy::Evict`
the positional read advises dropping each run of kept frames it consumed,
where the walker and its pool retained those pages. Each cell above started
from a prepared cache state, so what that does to a following query is not
measured; the advice issued during a timed query is inside its wall.

The variants are prototypes: both still ran the first-blob indexdata probe the
final code drops, and the base also paid the blob-count estimate on indexed
input, so the Germany and planet rows price the route change and the estimate's
removal together.

What the losing cells show (one base and one final cell each, read from the
store, not a separate measurement):

- Warm Germany (base `2f300bd9`, final `6eb02c1b`): the base's
  `GETPARENTS_DECODE` span ran at a phase average of 30.0 cores, the final's
  at 25.1, for about the same aggregate CPU (17.7 against 17.6 core-seconds).
  In the final cell stage 1 accumulated 444 ms of send wait
  (`pipeline_raw_send_wait_ns`) in a 720 ms run, and the dispatcher 591 ms of
  admission wait over 2,407 blocked admissions; the two overlap. The reorder
  window reached its cap of 32 at least once. Every kept body came from the
  walk's own read (`pipeline_positional_body_from_helper` 0).
- Cold planet (base `ec9b3518`, final `1ad19286`): steady-state user CPU
  samples of about 29.5 to 29.9 cores for the base and 27.9 to 28.4 for the
  final, about the same user CPU by 9.6 s; stage 1 send wait 3.83 s,
  admission wait 9.38 s over 8,035 blocks; 137 against 2,608 involuntary
  switches.

So the fused read used fewer cores during the measured phase for the same
work, and its stage 1 was held back by the stages after it, which makes a
sustained acquisition shortfall less plausible than a supply or admission
limit downstream. What binds is open: the fixed 32-item decode admission
window against 30 workers, the single stage-1 thread supplying every body to
one dispatcher, intermittent gaps in that supply, ordered delivery, and on
planet contention with the read's helper threads are all candidates, and
these cells do not separate them.

Not measured: `--direct-io` (the input now reads direct, where the walker arm
read buffered), the planet `8k` snapshot, a planet warm cell (this host cannot
cache it whole), and a repeated query, two queries of one arm in a row from a
defined state, which the bench cannot express yet.

## getparents scopes validation to selection and retained output

Selection validates the references it uses, and re-encoding checks the
fields retained in the output. A record with several defects can now
report a reference error first. See
[DEVIATIONS.md](../../DEVIATIONS.md#id-and-reference-commands-validation-follows-the-fields-used).

On bygg, A is HEAD `aa824014` and B is the working tree on that commit.
Planet `parent-select`, one interleaved pair with `--iterations 1` per cell,
took 10.8 s on A (`fdc55a01`) and 9.6 s on B (`82df57c2`). The roughly
11 % reduction is a modest single-pair result in the same direction as
the [tags-filter](tags-filter.md) and [extract](extract.md) measurements.
`getparents` passed on germany.

## `--add-self` selects node and way blobs by claimed ID range (bygg, 2026-11-26)

Baseline `dfd36268` (`brokkr bench --commit`), variant the same tree with the
change uncommitted; `parent-select --add-self yes`, `--iterations 1` cells
interleaved baseline first. Germany uses its configured `getparents_ids`
(`n442734 n442740 w481211268`), europe the built-in Denmark IDs.

| Dataset (arm) | Baseline cells | Variant cells | Blobs decoded / skipped, baseline -> variant |
|---|---|---|---|
| germany (walker) | 2.3 s `31e035e2` (cold first cell), 1.0 s `498fb38e` | 665 ms `1ec8236c`, 669 ms `5988f3d1` | scheduled 62,461 / 0 -> 8,808 / 53,653 |
| europe (full scan) | 10.8 s `fb037e8d`, 10.5 s `23ac5a48` | 10.9 s `0c5f7301`, 10.4 s `7c6dff52` | 464,446 skipped before decompression in the variant |

Germany: a node query with `--add-self` used to schedule every node blob; it
now reads only the node blob whose claimed range holds the queried nodes, and
the wall falls to the plain query's (plain `parent-select`, no add-self:
657 ms `fef8b5ef` vs 661 ms `6bda96de`, unchanged). Europe: the full scan arm
streams every byte whatever it decodes (34 GB disk read in both arms), so
the wall does not move; the skipped decompression shows as CPU, 21.0 average
cores down to 14.9 over `GETPARENTS_DECODE`. Not a regression on either arm.
