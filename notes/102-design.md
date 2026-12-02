# pbfhogg#102 design: header selection over a speculative positional transport

Settled with codex (review profile) on 2026-12-02, sessions
`01a2378d-b224-7b72-998e-d2d7bf04ffee` (scoping, with pbfhogg#99) and
`01a237a5-2057-7c30-a6cb-3580be1afc67` (design). Transient: deleted once the
item lands.

## The rule

A frame rejected from its header owes framing, declared extent and
header-level checks at the caller's existing logical point. It does not owe
payload validity or readability. No dedicated read of a rejected payload is
issued; bounded incidental touches stay allowed and documented (a 4 KiB probe
spanning a small payload, warmer seed searches, `O_DIRECT` alignment). No
density windows or `WILLNEED` advice over unclassified spans.

## Transport split (round 3)

- Buffered: the page cache is the speculation cache. The logical walk is a
  probe-only `PreadSource` over the `File`. Discovery's own probes warm header
  pages; each authorized body gets `WILLNEED` over its exact extent. Both
  advised body bytes and header lookahead are capped from the logical cursor.
  Page or folio overlap with a rejected payload is the same incidental touch
  as a probe; no advice ever bridges an unclassified gap.
- `O_DIRECT`: owned bytes. Header probes in the existing probe cache; bodies
  in a separate cache keyed by exact frame extent, sliced after matching the
  pending frame, pruned by completed extent, late deposits for completed
  frames refused, the owned buffer taken without a body-sized copy under the
  lock, demand ahead of queued prefetch.
- Kept-body reads do not go through `PreadSource::append` (which clips to the
  captured extent): the walk reads the declared length itself, then completes
  the frame.
- Parallel copy-out for dense buffered keeps only if measurement shows stage 1
  binding; split its payload read, envelope parse, send wait and discovery's
  advice time first.

## The shape

The caller drives a plain serial `Frames` walk, as today: `next_header`, then
its own checks, then `read_payload` / skip, in its own order. Every precedence
and location is therefore the current serial one by construction, for every
consumer, including the pipeline.

The speed lives in the transport under that walk, a speculative positional
source over the handed-over open file:

- Logical reads (prefix, header, payload, skip) are served from a bounded
  speculation cache of exact byte ranges, else read by exact `pread` on the
  caller's thread. A skip is the extent check against the size captured at
  open.
- Helpers, started on demand and optional (a refused spawn is one fewer,
  never a failure):
  - discovery walks the true header chain ahead of the logical position,
    hands header bytes over in contiguous runs, and, where the caller gave
    a body predicate, queues prefetch of the bodies it authorizes;
  - body readers prefetch authorized bodies;
  - warmers seed-search windows further ahead for headers only, as in
    0119514b.
- The body predicate authorizes reads; it may be narrower than the caller's
  final selection, never wider. A warmer's guessed boundary may contribute
  bytes, never authorize a body.
- Nothing speculative is published. A failed speculative read is dropped and
  the logical read redoes it. The partial-index guard, diagnostics, index
  warnings, eviction and every error belong to the logical walk.
- A demanded range already in flight is joined, not read twice; a helper
  stopping wakes a waiting demand, which then completes in the foreground.
- Bounds count from the logical cursor: bytes and entries for cached headers,
  cached bodies and queued jobs, and how far discovery may run ahead.
  Capacity is reserved for demand, so a full speculation budget or
  downstream backpressure never blocks the foreground. A leased body keeps
  its charge until released downstream.
- Cancellation is checked at the logical walk's frame boundary.

Kept-frame semantics that change (state in `reference/truncation-handling.md`
and the CHANGELOG):

- A failed prefetch followed by a successful demand read succeeds; a
  successful prefetch can satisfy a demand that would have met a transient
  EIO.

Kept-frame semantics that stay:

- A kept read whose declared extent crosses the captured size is still
  attempted at its declared length: an EIO in the bytes that exist precedes
  truncation, and a read that succeeds past the size is the growth refusal.
- At logical EOF the shrink and read-past-size checks run, only when the
  caller reaches EOF.

## Consumers

- Pipeline stage 1 (filtered read of a regular file): a serial walk over the
  transport with the filter as body predicate; kept bodies leased, not
  copied. Replaces positional's release state machine, detached guard and
  serial-to-threaded walk handoff: the walk never moves threads. Worker-side
  envelope parsing stays available as a prepared result applied only after
  the logical completion and the guard, if dense keeps need it.
- getparents full-scan arm: `Selection` becomes the pipeline's header
  predicate, shared with the walker arm. The pipeline's filter input
  generalizes from `BlobFilter` to a crate-internal header predicate;
  `BlobFilter` stays the public surface.
- typed `cat`: keeps prefix and header bytes from the walk, appends the
  exact body read; unindexed fallback and partial-index acceptance unchanged.
- pair cursor (`osc/merge_join.rs` `BlobCursor`, `diff` / `derive-changes`):
  two transports sharing one budget, each side with a bounded lookahead
  allowance; bodies on demand only. `peek` exposes the claim, `next_of` is
  where the body takes effect, `old.finish()` before `new.finish()`.
- `inspect --show-element`: serial positional walk; helpers start only after
  the walk has passed the first data frame without a hit. A hit ends the
  read with no later diagnostic or EOF check.
- getid force-stream arm and the `input_front` first-data probe: their
  `Frames<FileReader>::skip_payload` goes positional; the probe stays a
  short serial walk with no helpers, and keeps "a truncated deciding frame
  beats the missing-index verdict".

## Acceptance tests

- Pair: an excluded frame both out of claim order and truncated (claim order
  wins); an unreadable claim on a truncated frame (truncation wins); an
  old-side kept body failure against a new-side peek failure (new-side peek
  wins), each at its existing location.
- A kept read crossing the captured extent (EIO in existing bytes precedes
  truncation; success past size is growth).
- Foreground progress with the speculation budget full.
- getparents: both arms apply the same predicate and agree on rejected
  envelopes.

## As built, and the review round (2026-12-02)

- The positional transport is a mode of `FileReader`
  (`read/positional_source.rs`), entered by `Frames::into_positional` /
  `BlobReader::positional`; `Frames` carries separate header and payload
  appends. The pipeline's stage 1 is the plain `feed_raw` walk over a
  positional reader; the release state machine is gone. A transform can
  select by header (`DecodeTransform::SELECTS` / `wants`): getparents
  full scan, export.
- Helpers (`read/positional.rs`): readers spawn before discovery; the body
  cache is the readers' queue (reserve, claim, take or take over, retire,
  all under one lock; a body passed while in flight stays charged until its
  read returns; a reader that unwinds fails its body so the walk reads it);
  every frame completion retires; a whole cached body is moved into the blob
  read, not copied, and uncharged when the walk takes it: downstream, the
  pipeline's own channels bound it (not the lease the shape above names). Advice is admitted after the body's length
  is known, with a byte and an entry cap. The helpers' horizon counts from
  the walk's completed prefix, sized to the warmers' own reach.
- No helpers for the pair cursor or getid's forced scan: both start required
  threads (the ordered pool, the writer's writeback) after the walk begins,
  and optional threads must never crowd those out. Both keep the positional
  mode.
- Probe and window retries cover every refill, probing or not, except a
  short read on a `HeaderWalker` walk, which is how it sees a shrink. The
  shared blob-count estimate walks probe-only.
- Exception to "no density windows over unclassified spans": the getparents
  walker arm's `HeaderWalker` schedule walk keeps its dense windows and
  `WILLNEED` episodes. Probe-only, a cold Germany walk took 6.0 s against
  0.64 s warm (bygg), one device round trip per dense frame; the windows
  trade read volume over rejected payloads for fewer dependent reads.
  Semantics hold (a failed window is retried for the needed bytes, so a
  rejected payload owes no readability). Replacing the windows with
  header-only helpers on the walker arm is pbfhogg#103's question.
- Filed separately: extension frames passed by extent on every route
  (routing and the block transforms, not only the positional mode); the
  public `seekable_from_path` skip.

## Out of scope

pbfhogg#101 (stream or positional when the filter prunes nothing), mutation
detection beyond the existing EOF checks, a general I/O scheduler.
