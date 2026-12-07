# ADR-0006: Blob-count threshold dispatch for selective scans

Date: 2026-07-11
Status: Superseded by 0030 (withdrawn for `getid` on 2026-12-03, for `getparents` on 2026-12-07)

## Amendment, 2026-12-06: the `getparents` walker arm has header helpers

The walker arm now runs with helpers that read the header chain ahead of it
(`reference/pipeline.md`): on the cold planet dump its schedule walk went from
6.5 s to 0.34 s (`reference/performance/read-pipeline.md`). The 150,000-blob
threshold below was set against a walker that paid one device latency per
header, and has not been measured again since. The blob-count estimate itself
still reads up to 1,000 headers without helpers. Whether the threshold, the
estimate or the dispatch should stay is open.

## Amendment, 2026-12-03: `getid` no longer dispatches

`getid`'s single-pass query runs on the pipelined reader at every blob count,
indexed or not. The rejection of that reader below was measured when every
frame crossed the pipeline's channels. Since then a transform rejects a blob by
its header, its payload is never read, and helpers read ahead of the header
walk, which both arms did one device latency at a time by the time they were
replaced. On the planet-8k file of that measurement a cold query takes 5.1 s on
the pipelined reader. The high-count arm took 28 s there while it streamed, and
124 s after it read by position without helpers. With the headers cached the
pipelined reader is 0.11 s slower (`reference/performance/getid.md`). One precedence changed with it: the
blob-count estimate no longer reads up to 1,000 frame headers before the scan,
so a malformed frame there is met in file order.

`removeid` on indexed input no longer walks headers either. It reads the whole
file front to back with read-ahead, copies the blobs that hold no requested ID
and decodes the rest on the frame pool, at every blob count. This is the
body-carrying iterator the record below defers
(`reference/performance/getid.md`).

The rest of this record is the original decision. It still holds for
`getparents`.

## Decision

`getparents` and `getid` include mode choose between the pread-only
`HeaderWalker` and a full-file scan from a bounded estimate of the
number of OSMData frames. The policy threshold is 150,000 blobs:
smaller inputs use the walker and larger inputs use the full scan.

The full-scan mechanism is per-command, matching what the reference
baselines actually measured. `getparents` decodes a large byte fraction
(every way and relation blob), so its scan is the pipelined reader with
classify parallelized across rayon batch workers. `getid` include
decodes almost nothing under its ID-range prescreen, so its scan is a
sequential raw-frame streaming loop (`Frames::next_raw`); routing millions of small
frames through the pipeline's per-blob machinery measured 62 % slower
than plain sequential reads on the 8k-packed planet.

The estimate probes at most 1,000 leading frame headers. A probe that
reaches EOF reports an exact count. Otherwise it projects the OSMData
count from the sampled OSMData frame mean. Each dispatched command emits
the estimate; both arms of getid and the walker arm of getparents also
emit the exact count observed during the scan.

`removeid` remains walker-only: fusing its raw-frame passthrough into
the streaming scan is possible but unmeasured. Inputs forced without
indexdata also remain walker-only because the filtered full-scan regime
has not been measured. The indexdata gate probes the first data blob
only; a file with an indexed head and an unindexed tail is refused as
partially indexed by the frame readers of both arms, so the gate's choice
never meets one.

## Alternatives considered

- Streaming read-and-discard after a header walk: rejected because it reads
  bodies twice outside cache and the prior measurements did not price it.
- The pipelined reader as getid's scan arm: implemented first, refuted by
  the landing gates (53.9 s vs the 33.2 s sequential baseline at planet-8k;
  consumer-thread classify was a second refuted shape at 142.8 s for
  getparents). Per-blob pipeline overhead is the scaling hazard on
  high-blob-count encodings.
- A body-carrying sequential iterator for removeid: deferred. The getid
  streaming arm now is one; extending it to invert-mode passthrough is
  unmeasured, independent work.
- Applying this rule to every HeaderWalker consumer: rejected pending
  per-command measurements. `sort` pass 1 has a third, seek-skip mechanism.

## Consequences

The choice is internal: no CLI flag or environment variable exposes it.
Tests may force an arm through command-private entry points. Future changes
to the threshold require measurements at both low and high blob densities.
