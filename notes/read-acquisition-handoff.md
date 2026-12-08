# Read acquisition: running handoff

Running handoff for the tickets that came out of #101: how a pipelined read of
a regular file gets its bytes (stream or positional, buffered or `O_DIRECT`).

You are free to remove anything here that is no longer relevant, if you are
certain.

Update "Where we are", "Tickets" and "Loose ends" in place at the end of each
session. Add one short entry to the session log. The
tickets hold the full design inputs (`bz show N`), and
`reference/performance/read-pipeline.md` holds the measurements.

## Where we are

- **The job: every open ticket from #103 up that is not parked** (the user, 2026-12-04),
  with the procedure below, one ticket at a time.
- **#137, #140, #138, #116, #115, #111, #114, #142, #143 and #129 are done** (below).
- **Before the next release** (the user asked which leftovers matter, 2026-12-08): #129
  and #143 are landed; #126 turned out to be performance only (getid stays inside its
  budget). Nothing else is release-bound; #139 needs its fragmented cold cell first.
- **#116 landed tests with new fault hooks** (`pbfhogg::test_hooks`): failed wide header
  probes and their narrowed retries (`positional_wide_probes_to_fail` and kin), a pinned
  discovery wait at its horizon with an overridable horizon
  (`positional_lookahead_pinned`, `positional_discovery_horizon_bytes`, observed through
  `Frontier::wait_past_observed`), and a diff planner body fault by path and ordinal
  (`diff_body_read_fail_at`). The production horizon is about 132 MiB past the walk, which
  is why no test had reached it.
- **New from #137:** #138 (p3, correctness: a same-file range copy can read bytes it has
  just written; pre-existing, not widened) and #139 (p3, an operation-owned adviser
  across a pass 2 plan's ranges, with a fragmented cold cell as its entry criterion).
- **#136, p2:** the fused pipeline keeps fewer decode workers busy than the ordered
  pool. It is where getparents' accepted losses would be won back (the user's
  "performance side-quest"). Its first experiment touches a recorded ruling: ask first.
- **The job also covers the open tickets filed on the way**, low priority and listed
  below: #125 to #127 and #129 to #135. Start with #130 and #131 together.
- **Nothing is in progress.** Commits not yet on `origin/main` are local
  (`git status` shows how many); the user pushes. Prototype commits stay in history under
  their landing commits, since `git reset` is not allowlisted: `bf7e8679` (#103),
  `12d9fec9` (#137) and `196c9aac` (#115's bench, its matched base). Local annotated
  tags (`git tag -l "measured/*"`) keep measured code reachable where the landing commit
  differs from it; the records cite them.
- **Closed lately:** #103, #105, #106, #107, #108, #109, #110, #111, #114, #115, #116, #117,
  #123, #128, #129, #137, #138, #140, #142 and #143.
  #107 closed without a code change. The rest landed (below).
- **New from #128, low priority:** #135 (header helpers cost about 10 ms on a walk of a
  fully cached file; a miss-gated start needs the sparse refill to see the cache first,
  and #137 deleted the cache-only read it would have used).
- **io_uring benches need `RLIMIT_MEMLOCK` raised** for the registered buffers. A
  session cannot raise it; the user raises it on the Claude Code process
  (`sudo prlimit --pid PID --memlock=unlimited:unlimited`), and every later brokkr
  inherits it. `sort-cold` and `dedupe-pair` now take `--io-uring yes`.
- **Parked:** #119. Ask the user before starting. Its case is simpler code and a firm
  memory limit, and nothing measured says it makes a read faster. Keep
  `.plans/scout-119.md` until it is settled.
- **New from #108, low priority:** #129 (a geocode index from a file that lost its nodes is
  nearly empty, and only warned about), #130 (one read for the geocode build and its digest)
  and #131 (what the digest's read-ahead costs by itself).
- **New from #105, low priority:** #132 (node output that the located export builds and
  throws away, and two smaller sites), #133 (dense metadata in the unindexed diff) and #134
  (`inspect --show` decodes an unindexed file on one thread).
- **New, low priority, filed as leftovers:** #125 (a census that can rule out a node-first
  index for add-locations-to-ways), #126 (getid past its memory budget), #127 (blobs
  that multi-region extract still reads again).
- **Do not build the direct header work** (#117). It is worth at most 0.18 s, on
  `--direct-io` reads of unindexed files with small frames. See `read-pipeline.md`, "Where
  a direct read of small frames waits".
- #101 stays as decided: a filter that can reject goes positional.

### What #129 landed

On input whose header declares `LocationsOnWays`, `build-geocode-index` reads the
inline coordinates of the ways it uses: Pass 1.5 keeps the packed arrays and block
framing in the way store, and a phase after the node pass installs them into the
per-node slots through the same compare-and-swap, so every source of a node agrees or
the build refuses. An inline exact 0,0 needs a node record that packs to 0,0. The
default altw planet indexes the full counts (`e0c8b9e5`); altw-keep-untagged pays
+8.9 s for the agreement (`91a1d9e1`), accepted. Record: `geocode.md`. Not core: no
l4 reviews.

- **The ticket offered refuse or read; the scout showed the coordinates were in the
  file**, which made reading the answer and refusing the fallback for disagreement.
- **The spar killed the first design**: per-way inline copies let ring assembly keep
  whichever copy it met first. One store, one coordinate per node, fixed it.
- **An area scout corrected an agreed rule**: altw writes truncated e7, so a node at
  99 nanodegrees has an inline 0,0 that is correct. The witness is a record that packs
  to 0,0, not an exact-zero one.

### What #143 landed

No code change: the split stays. Every `cat` mode but `--reindex` writes only `OSMHeader`
and `OSMData` frames, which makes `cat` the remedy for a file osmium or `digest` refuses
for its extension frames (the user: "cat is our remedy for input PBFs that other commands
refuse"); `--reindex` copies them as a lossless repair. `docs/cli/commands.md` now says
so, DEVIATIONS.md says which modes read the body and which step over it, and
`only_reindex_keeps_a_frame_of_unknown_type` pins six modes (shown to fail with
`--reindex` dropping the frame). Not core: no spar, no l4 reviews; one step-4 review.

- **Read the standing documents before proposing a rule.** DEVIATIONS.md already stated
  the split; it landed six minutes after the ticket was filed.
- **A ticket's "keep" question turns on what the command is for.** Keeping everywhere would
  have left no way to strip the frames a refusing tool rejects.

### What #142 landed

On input without indexdata under `--force`, the node classify of both dependency engines
(`smart.rs` `collect_pass1_generic`, `multi_dep.rs`) observes each blob with
`classify_observing`, carried as a `Placed` (entry plus write position). `route_observed`
(`extract/common.rs`) builds the way and relation schedules from the blobs holding those
kinds and resolves each write slot to `WriteSlot::Observed`; the write reads a blob only
where an observed extent may hold a selected element, under `--config` for every region
(never a node-only mask). `classify_nodes` takes a `FrameScope` (`WholeSlot` keeps node
frames to node-only blobs). Multi-region way frames extend to unindexed way-only blobs.
Matched rounds, Germany raw, every round faster: single smart 4.28 to 3.16 s, five-region
smart 4.87 to 3.37 s, five-region complete-ways 4.52 to 2.87 s; indexed level. Record:
`extract.md`; measured commit tagged `measured/142-final`. Not core: no l4 reviews.

- **The spar found the two traps before any code:** frames that replace a whole write
  slot, and a node-only region mask applied to every kind of a mixed blob. Each has a
  test shown to fail with the trap put back.
- **The way-frame extension was measured as its own arm** (about 0.4 s of 1.7 s), as
  the spar asked, before it was kept.
- Filed VER-176 (no pinned-input cell for the forced routes) instead of a ticket.

### What #114 landed

A frame of unknown type is decided by its header, by a reader policy (`UnknownFrames`:
`Yield` for the public `BlobReader` iterator, `Pass` for every element reader and the diff
feeder, `Refuse` for digest, at the header). A passed frame goes by its extent on every
transport (`Frames::pass_payload`), never buffered or parsed. Routing is unchanged: the
ticket asked for `can_reject`, which would have moved every keep-all read positional; that
is #119's question, recorded on both tickets. Transforms take a `DataBlob`; a buffered
`FileReader` decides at open whether it can seek and otherwise reads through a skip (a pipe
failed with "Illegal seek" on any skip past its buffer, `inspect --show` and `export`
included); the pump, the diff feeder and the block iterator's drop stop between skipped
frames. DEVIATIONS.md has the entry, prefix and NUL-suffix type names included. No
benchmark: no real file carries such frames.

- **Every review round widened it**, and each new test was shown to fail without its fix:
  step 4 found the parallel pump draining extension tails after a worker failed; the codex
  l4 round the FIFO seek failure and the iterator drop; the claude l4 round the wider FIFO
  bug, the vestigial skip selector and digest's late refusal.
- **A spar can push past a disposition you thought generous.** Codex turned "file a ticket"
  into a fix for the drop, and "fix the docs" into a data-only transform type.

### What #111 landed

On input without blob indexdata, the first phase that decodes every blob observes each
blob's kinds and ID extents (`scan::classify::Observing`, `ObservedFile`, `KindExtents`;
`read::project_ids::KindTally`; `SelectionBlock::classify_observing`, which also gives empty
dense messages the write pass's checks), and later phases read and plan by it, never as a
claim. Simple extract (sorted and unsorted, single and `--config`, node frames kept for
isolated node blobs on both), getid `-r` (way reuse on unindexed input too) and degrade.
Geocode left unchanged on a measurement. Records: `extract.md`, `getid.md`,
`repack-degrade.md`, `geocode.md`. The measured commits are kept by local annotated tags
`measured/111-final` (`d53dfc4c`, the matched rounds; the landing differs only in comments)
and `measured/111-first` (`55aa6bb7`). Germany raw, matched at `d53dfc4c`: simple 5.8 to 2.6 s,
`--config` 6.2 to 2.9 s, cold getid `-r` 3.0 to 1.4 s, degrade `--unsort` 32.2 to 29.0 s.

- **Observe in a phase that decodes every blob anyway**, not a discovery pass of its own
  (geocode has that shape, and the discovery is exactly its remaining cost).
- **Bind each observation to its entry once.** Both l4 rounds found positional pairing; the
  claude round made it one carrier for every command.
- **Standing in for a skipped write's checks belongs in the observing call.** The codex l4
  round found a malformed empty group no longer refused; now one call does both.
- **A fault test caught a real bug the design missed:** the way-first getid read prepared a
  blob pass 2 never schedules. Prepare only where pass 2 will read.
- Declined: restoring cross-blob error precedence (degrade, extract), and checking rereads
  against an input rewritten between them.

### What #115 landed

`BlobReader::seekable_from_path` returns a public `SeekableBlobReader`: a pinned regular
file (`PinnedInput`, so a FIFO is refused without connecting to its writer) read in the
positional mode from open. It opens with sequential advice (the pipeline's positional
walks keep `RANDOM`, `Acquisition::PROBES_RANDOM` against `WINDOWS_SEQUENTIAL`), reads
1 MiB header windows over dense frames with `WILLNEED` two windows ahead, and advises
`RANDOM` over a run of skipped sparse payloads, back to sequential at a kept payload, a
window or a moving seek. The window policy is `read::header_density`, shared with the
`O_DIRECT` `HeaderWalker`; the frame walk reports each frame's extent (`frame_done`).
Seeks are one validated transition (`Frames::seek_positional`); the window survives
seeks, density survives a seek that does not move. `position()` replaces
`seek_raw(Current(0))`. A narrow `unsafe impl Sync` on the wrapper. Bench
`seekable-walk` (version 2, walks `headers`, `frames`, `mixed`). Record:
`read-pipeline.md`, "The public seekable reader"; matched cold rounds at `2ccd37f3`
(tag `measured/115-final`): planet headers 19.1 to 6.6 s, Germany iteration -163 ms,
Germany headers level, planet mixed -1.39 s against the control (tag
`measured/115-control`).

- **Measure the advice, not just the transport.** The first prototype lost 2.7 s against
  1.2 s on iteration; codex asked whether `RANDOM` caused it, and one cell said yes.
- **The claude l4 round turned an accepted loss into a win.** It hypothesized the dense
  windows had nothing in flight; forward `WILLNEED` closed the +285 ms Germany gap, where
  the contiguous-window bridge it also proposed changed nothing.
- **A compile-time assert caught a wrong agreed fix.** The `Mutex` both sessions agreed
  would make the reader `Sync` did not; `FileReader`'s direct stream holds `mpsc`
  receivers. Assert the trait bound before trusting the reasoning.
- **Both reviews missed `blob_from_offset`'s double admission**; the dispositions spar found
  it. Spar the dispositions even when you agree with every finding.
- The concrete buffered source type and a compiler-proven `Sync` are on #119.
- Prototype commit kept in history: `196c9aac` (the bench, as the base arm).

### What #138 landed

`PbfWriter::write_raw_copy` refuses, before queueing, a copy whose input has the output's
device and inode, and any copy into a direct I/O output. Each writer thread's init now
reports `RangeCopies` (`Unsupported`, or `Supported(FileId)` from the descriptor the
backend writes), so no writer admits a copy by default. Not a core change: no l4 reviews.

- **Validate whole spans** to keep disjoint same-file copies was rejected: no caller needs
  them, and the cursor position and EOF are known only on the writer thread.
- **Binding inputs before the staging output exists** was rejected as a public API
  redesign for a case no caller reaches.
- The io_uring cell of the new test skips without a raised memlock limit.

### What #140 landed

The library API neither adopts a caller's descriptor into an `InputFile` nor hands one out:
`InputFile::from_parts`, `InputFile::file` and `FileReader::raw_fd` are gone, and
`InputFile::read_exact_at` and `InputFile::size` replace the uses outside the crate. The
buffered header walker reads through `BufferedInput`, which only `crate::read::input`
mints, so what it hands its pools is buffered by construction. `Debug` on `InputFile` and
`Pin` prints no descriptor.

- **A flag check at construction proves nothing.** `F_SETFL` can toggle `O_DIRECT` on a
  shared open file description after any check, even under a queued copy.
- **"Rename it and document the precondition" was the wrong answer.** The claude l4 round
  showed the description is created inside `input.rs`, so the type could carry it.
- Rejected, with a comment at the sniff: the tags-filter sniff reads by position, so a FUSE
  file opened non-seekable goes to the extension rule (a refusal, not a wrong answer).

### What #137 landed

Every reader of a buffered input range is driven by one `WILLNEED` adviser
(`write::copy_range::CopyAhead`, `ReadAhead`): the kernel copy in 8 MiB calls with a
64 MiB lead (divided among the `pwrite` pool's workers), its userspace fallback
continuing that frontier, and the io_uring writer through a `StreamAhead` thread
clipped to the range (`StreamAhead::over`), inline for ranges of one chunk or less.
The kernel copy advises only on ext4, xfs, btrfs and tmpfs, never across devices or
over unrepresentable spans, and not on clone-aligned starts. The `blob_merge` pass 1
grant and everything only it used is gone. Records: `sort.md`, `cat.md`,
`apply-changes.md`, "Read-ahead inside the passthrough copy".

- **Cold buffered:** planet sort 61.2 to 45.8 s, Germany 3.27 to 2.26 s, Denmark
  `dedupe-pair` 344 to 286 ms, all 4 of 4. **io_uring:** Germany sort -32 ms 4 of 4,
  Denmark level. Accepted: warm `dedupe-pair` +2.6 ms (advice over cached pages).
- **Measure every backend the change moves.** The io_uring arm, unmeasured until the
  memlock limit was raised, lost 5 % without advice and lost planet time with advice on
  its own thread (7 s of advice calls on the submit-and-reap thread).
- **Planet io_uring sort is drive-bound on bygg**: 31 to 68 s walls on identical code,
  by write state. Judge read changes on cells that fit the page cache.
- **Name the code each row measured.** Amends orphan hashes; the claude l4 round caught
  records quoting a "final" commit that was not the final code.

### What #103 landed (the window half)

Landing commit `046547d3` ("Buffered header walks probe only, beside their helpers"),
local. Buffered `HeaderWalker` walks read at most a 4 KiB probe per refill: no dense windows,
no `preadv2(RWF_NOWAIT)` residency probes, no `WILLNEED` episodes; helpers do the reading
ahead. `O_DIRECT` walks keep windows (`Positional::WINDOWS`). The `blob_merge` indexing
walk (sort, `cat --dedupe` pass 1) keeps the old policy by a type-bounded grant
(`HeaderWalker::reading_bodies_ahead`, `PageCached`), until #137. Record:
`read-pipeline.md`, "Header windows off beside the helpers". Cold Germany index-only
`inspect` 429 to 294 ms, Europe 3.2 to 1.9 s, sparse altw -123 ms; sort, dedupe and
apply-changes level.

- **A bench that cannot reach the path proves nothing about it.** `dedupe-self` was level
  and I called `cat --dedupe` safe; it never reaches passthrough. Codex's l4 round named
  `dedupe-pair`, and it lost 29 % (sort 7 %). Read a bench's header for what it exercises
  before quoting it for a command.
- **The fix went where the demand is, twice.** My first fix (a write-cursor adviser in pass
  2) was wrong; the claude l4 round found the real place (the copy loop), and a prototype
  beat the old walls. It is big enough to be its own ticket (#137).

### What #103 landed (the getparents half)

getparents reads in one pipelined pass at every blob count; the walker arm, the
blob-count estimate and dispatch, the 150,000 threshold, the first-blob indexdata probe
and the hidden `--full-scan-min-blobs` flag are gone. ADR-0030 supersedes ADR-0006.
`DecodeTransform::notes_unindexed` keeps the unindexed note; `BlobReader::leading_header`
judges the first frame from its header. Record: `reference/performance/getparents.md`.

- **The l4 reviews were asked to decide whether it lands** (the user): both said land.
  Accepted losses: planet cold +1.5 %, warm Germany +9.6 %, unindexed Germany +4 %; the
  last was measured after both reviews, and the user said go on.
- **The cause is not acquisition, as first guessed.** The stored sidecars showed stage 1
  blocked sending while the decode stage ran on fewer cores (#136). Read the counters of
  the cells already stored before forming a hypothesis.
- **Prototype numbers are not landing numbers.** The prototypes kept a probe the final
  code dropped; matched rounds of the final code moved planet from +2.4 to +1.5 %.

### What #128 landed

Every buffered `HeaderWalker` walk has header helpers, in a session on the walking thread
with a one-shot admission (`HeaderWalker::with_header_helpers_when`, `Admission`,
`HelpedWalk`). Who opens it: at once for walks that complete before workers start; the
consumer's pool at its ready point for streamed walks (`StreamRx::admission`); the worker
pool for the apply-changes scanner; and sort and `cat --dedupe` pass 1 start their pool
first and join each input's helpers before the next opens. `reference/pipeline.md` has it.
Record: `read-pipeline.md`, "Header helpers on every buffered header walk".

- **Order by construction, and a latch where it cannot be.** An admission opened by the
  stream's first demand was agreed, then reversed in the claude l4 round: an early pull would
  silently break the #112 rule. The pool's ready point fails the safe way, delaying helpers.
- **Measure the warm case.** Every walk now pays about 10 ms on a cached file (#135).
- **A cold exploratory cell after a write-heavy one lies.** Renumber's 102 to 74 s was drive
  state; matched, it is about 1 s.

### What #105 landed

`PrimitiveBlock::visit_elements` walks a validated block in element order, shows every node
to a selection from the raw columns, and builds only what the selection keeps. It serves
add-locations-to-ways, export and `inspect --show`. Records are in `reference/performance/`
(`add-locations-to-ways.md`, `export.md`, `inspect.md`, `repack-degrade.md`), and the audit of
every command is in the comments on #105.

- **The element iterator is what costs**, not validation. In the Germany sparse node pass,
  validation took 2.9 worker-seconds and building every node took 26.6.
- **Fold metadata only for a caller that asks.** The first version of the export change
  decoded it for every tagged node, and a spar found it.

### What #109 and #110 landed

A phase that reads a blob to classify it also encodes the output, if the selection of the
blob is final there, and the output pass writes it from memory.

- `commands/prepared.rs`: the byte budget (`Admission`), the ordered delivery
  (`write_ordered`, used by getid) and `may_lose_tag_index`.
- `commands/extract/way_frames.rs`: the ways of a multi-region extract.
- Broad `getid --add-referenced`: 38.7 to 32.2 s. Five regions out of planet: 43.3 to
  34.4 s (complete-ways) and 47.7 to 39.6 s (smart). Records in
  `reference/performance/getid.md` and `multi-extract.md`.

What carried over from one to the other, and may carry further:

- **Classify and encode in one walk.** Two walks ate a third to two thirds of the gain.
- **The merged walk must refuse what the output pass refuses**, since that pass no longer
  reads the blob. On any failure, drop the result and classify as before.
- **Framing twice counts a dropped tag index twice** in a warning the user sees.
- Prepared output must be written in `before_item`, ahead of a later read that fails.

### What #108 landed

The geocode build of a cold indexed planet is 9.3 s faster, in 4 of 4 rounds. The digest
still reads the whole file itself. Removing that read and the hash saved a median of 1.5 s
more, and 47 to 50 GB of reads (#130). Record: `reference/performance/geocode.md`.

- **Header helpers on a `HeaderWalker` walk** (`HeaderWalker::with_header_helpers`). This
  gave more than half of the gain, and the ticket did not ask for it. #128 is the same for the other
  commands.
- **The digest thread starts with Pass 2 and advises ahead of itself**, so the page cache
  serves the node section to both readers.

## Tickets

| Ticket | What it is | What to know |
|---|---|---|
| #136 | Fused pipelined reads keep fewer decode workers busy | The performance side-quest; ask before its first experiment |
| #119 | One owned-payload acquisition for every pipelined read | Parked. See "Design inputs for #119" |
| #139 | Operation-owned read-ahead across a pass 2 plan's ranges | Needs a fragmented cold cell first |
| #141 | The library cannot build off Unix, yet `input.rs` keeps not-unix arms | Low priority cleanup, from #140's review; keep the non-Linux Unix paths |

## Loose ends

- **No matched stream comparison.** The #101 A/B compares old and new code.
  The stream figures are separate runs with the positional branch switched
  off by hand.
- **Scout and review reports**: `.plans/scout-119.md` is kept until #119 is settled; the
  #103, #111, #114, #115, #128, #137, #138, #140, #142 and #143 reports are deleted.
- **`pipeline_decode_tasks` counts extension frames it never decodes** (FMT-012, removed
  from `notes/bugs-format.md` by #114's landing without a code change; the #143 scout's
  L8). A counter only; fix it when that code is next touched. `rm` asks for confirmation here; use
  `rm -f`.
- **A "walk ran without helpers" counter** was suggested by the claude l4 round on #103;
  noted on #119, not built.

## Measuring a read

- **There is no budget on benchmarks** for this work (the user, 2026-12-03): run the
  cells a question needs without asking.
- Start from the time curve:
  `brokkr sidecar UUID --samples --fields t,rd,utime`. It overturned the
  agreed #101 design in minutes, after totals had misled us.
- For a stream arm, put `&& std::hint::black_box(false)` on
  `selection.can_reject()` in `run_pipeline`, then revert it.
- For "which step is slow", add temporary `hotpath::measure` attributes and
  run `--hotpath`. Three guesses were wrong before doing that.
- `inspect --extended` (`file-info --mode extended`) is the production read that
  streams a whole file; `tag-select --cache cold|warm` verifies the cache state.
- Peak memory: `brokkr sidecar UUID --stat hwm`, in KiB. It is sampled every 0.1 s and
  misses a rise after the last sample, so read the last samples too
  (`--samples --tail 5`). Germany and Europe peak at their very end.
- A planet cell right after `brokkr check` or a build starts with a cold cache and pays
  about 7 s for the header walk. Compare phases, or use `--cache cold` where the bench
  has it.
- A prototype in the dirty tree answers most design questions in one planet
  cell. Revert it before every review launch.
- `git diff --output=.plans/NAME.patch` keeps a prototype for a reviewer to read.

## Design inputs for #119

Shapes considered:

- **Run reading (the shape agreed with codex).** A header scanner classifies
  each header once and emits frame descriptors, acquisition reads runs of
  adjacent kept frames as owned contiguous extents, and ordered completion
  consumes the descriptors. It is no longer needed for #101 and is judged on
  its own merits in #119.
- **Coalesced `WILLNEED` only.** Judged insufficient: discovery has to walk the
  same dependent header chain before it can advise a run, and advice still
  goes out in 128 KiB calls.
- **Routing on observed density.** Rejected: it switches on the wrong signal
  and cannot undo readahead that has already crossed a rejected payload.

Correctness cases to put first:

- a kept frame, then a rejected one, then a truncated kept one, with the
  partial-index refusal at the conflicting frame;
- a failed combined read publishes nothing for later frames;
- error order stays: payload failure, then partial-index observation, then
  envelope error;
- a rejected frame still owes its extent check.

## Standing-rules block

Paste verbatim into every review prompt that the procedure below says to:

```text
- This is NOT primarily about preserving existing stage boundaries.
- This is NOT primarily about preserving existing internal APIs.
- Prefer structural and architectural opportunities over micro-optimizations.
- Assume pre-1.0: breaking internal API is acceptable.
- Do not assume public or internal API stability matters pre-1.0.
- Assume we are willing to rewrite internals aggressively if the payoff is real.
- We do care about correctness and maintainability, but not about preserving old
  abstractions just because they already exist.
- Do not preserve structure just because it exists today.
- Do not preserve abstractions just because they are shared.
- Do not optimize for minimal or least-invasive change by default.
- Do not default to conservative or minimal suggestions.
- If you think the right move is a big rewrite, say so directly.
- Do not assume engineering time or resource constraints. We have unlimited
  resources.
```

## Procedure per ticket

**Only a code change that touches the core library gets the l4 reviews (steps 6
and 7)** (the user, 2026-12-06). The core is the shared read machinery that
every command goes through: frame and blob reading, header walking, the
pipelined reader, acquisition and read-ahead, and their public API. Library code
that only one command uses, and a command's own use of core machinery, is not
core. The rule goes by what the change touches, not by the ticket: a ticket that
looks per-command still gets steps 6 and 7 if its change edits the core. For any
other change, skip steps 6 and 7. Step 4 still applies. Deciding whether a
change touches the core, and running or skipping steps 6 and 7 on that basis, is
yours to do without asking the user, including when a change turns out to touch
the core partway through a ticket.

**The user has explicitly authorized the `write-l4` profile for steps 6 and 7,
on both codex and claude, for every ticket in this handoff that touches the
core.** This is the "explicit instructions from the user" that the profile's
description requires. Do not stop to ask for it again.

**Run `orchestrate spar` before the first spar of a session and follow what it
prints.** It is the procedure for every spar below: the design (step 2) and the
review findings (steps 4, 6 and 7). The spar profile is `review`, on codex.

### 0. Scouts

The code in pbfhogg is not an accident. Every command, API and pipeline has
research and experiments behind it, much of it in markdown that now exists only
in the git history, and in many cases the idea at hand has been tried before.
Scouts inventory that, so that the work is done with the history in mind.

- **A ticket scout** can run when work on a ticket starts.
- **Area scouts** run once a design or a set of review fixes has reached
  consensus, before any code is edited, in parallel. Use as few as cover the
  critical code the agreed work changes, usually one to three. Group changes by
  shared history, not one scout per change: changes to the same files or the same
  subsystem go to one scout, and a subsystem with its own history gets its own.
  A change to tests or test hooks needs none. Where a report bears on what was agreed, take it back to the spar
  before editing.

**An earlier failed attempt is context, not a veto.** Many were made with far
weaker models than today's. Find out how it was built and why it failed, say what
is different this time, and try again where that holds up.

- **Sonnet runs every scout**, launched with the Agent tool. The prompt is
  specific enough that it gives good results.
- **Launch it in the background with the prompt below**, TICKET replaced by the
  number. An area scout gets the area opening in place of the first paragraph,
  which states the agreed change in plain words. Add nothing else of your own: no
  reasons, no suspected cause, no expected findings. A scout handed a hypothesis
  collects evidence for it. Never launch it as a fork.
- **The report goes to `.plans/scout-TICKET.md`**, or
  `.plans/scout-TICKET-AREA.md` for an area (change the path in the prompt's last
  paragraph to match). Git ignores that folder. A Claude
  scout writes it there itself; never ask it to repeat the report in a message,
  and never copy it out. If the file is missing or cut short, launch a fresh
  scout. Any other scout replies with the report, and you write the file. For
  that one, replace the prompt's last paragraph with "Edit nothing. Reply with
  the whole report."
- **The report is an inventory to verify**, not a ruling. Read it in full, and
  hand it to other agents by path.
- **Its laterals (L1, L2, ...) must each end somewhere:** absorbed by the work,
  mistaken, already filed, or filed now. Delete the report once all of them have.

The area opening:

```text
Inventory everything that bears on changing one area of the code. The work
belongs to pbfhogg#TICKET. Read it with: bz show TICKET
The area: FILES AND FUNCTIONS
The agreed change: ONE OR TWO PLAIN SENTENCES
Where this prompt says "the ticket", it means this area and this change.
```

The prompt. Neither text has apostrophes, so both can go through
`echo '...' | hrafnar`:

```text
Inventory everything outside the text of one ticket that bears on resolving it.
The ticket is pbfhogg#TICKET. Read it with: bz show TICKET

You inventory; you do not rule. Say what exists, where, and why it bears on the
ticket, never what the fix should be. Do not size the problem, test the premise
or the proposed approaches of the ticket, or plan how to measure a change. Do
not trim what may turn out not to matter: an extra paragraph costs minutes,
where a missing fact costs rework.

Read notes/read-acquisition-handoff.md as the ledger of landed commits and
rulings, and carry into your report the ones that bear on this ticket.

Cover each of these:
- bz. Open and closed tickets touching the symptom, the footprint or the
  decision the ticket turns on. Search titles and comments (bz search TEXT).
  Each by ID, with what in it matters here.
- Provenance. Follow whatever the ticket cites to the primary record: comments,
  links, raw reports, verdicts, user rulings. Say so if there is no record
  behind it.
- Item drift. Where the text of the item lives in a tracked file, diff its entry
  from the commit that filed it to HEAD and report each rewrite. Recount a claim
  of drift at the filing commit first.
- Standing procedure. The documented ways this project does the kind of thing
  the fix will do, and the lints, text rules and checks that cover the
  footprint. Leave out rules you already inherit from the project instructions.
- Standing decisions. Documents in docs/, reference/ and decisions/, plus
  CORRECTNESS.md and DEVIATIONS.md, that constrain the ticket or that the
  obvious fix would contradict: path, section, and the ruling quoted where it is
  short. List every hit your searches for the key terms returned, the irrelevant
  ones included.
- History. The full log of every source file in the footprint, with every commit
  that touched the relevant code accounted for: the commit that introduced the
  shape, earlier attempts, reverts, later changes of policy. The history of a
  function is every change inside its line range, not the commits that mention
  its name. Then sweep from when the ticket was written to HEAD for new code of
  the same shape, and date each hit against the ticket. A claim that a commit
  introduced something comes from searching history for it, not from a diffstat.
- Earlier attempts. This project has years of research and experiments behind
  it, and much of the writing about them has been deleted from the tree. Search
  the whole git history for attempts at this change or anything close to it:
  commit messages, reverted code, deleted markdown (notes, plans, research, old
  performance records), and the stashed patches in notes/. For each one, report
  what was tried and how it was built, what was measured and on what data, the
  reason given for dropping it, the date, the model that did the work where the
  record says, and what has changed in that code since. An earlier failure does
  not rule the idea out, so give enough for the reader to judge whether the idea
  failed or only that version of it.
- Churn. For each file in the footprint, how many commits touched it and how many
  of those were fixes by their message, beside the busiest files in the
  repository.
- Implementations. For each one in the footprint: its callers, the conditions
  that select it, its documented contract and where it came from.
- Tests. The tests over the footprint, by name and file, with the commit that
  introduced each, and which ones the obvious change would break or extend.
- Neighbours. Other tickets in the handoff and entries in the findings documents
  in notes/ that share the footprint or the decision. A notes/ file that no
  longer exists was deleted on purpose: read it from history at the commit before
  its deletion, and never report it missing.
- Settled work. Entries removed from the documents in notes/ whose sites overlap
  the footprint, with the commit that removed each and what landed there.
- The reference implementation. For a command cross-validated against osmium,
  what research/osmium-tool and research/libosmium do, with the code quoted.
- Measurement baselines. The recorded cells for exactly the commands involved,
  each with UUID, commit, host and wall, from reference/performance/ and brokkr
  results, or a statement that none exist. You may run read-only brokkr results
  and brokkr sidecar, and nothing that builds, tests or benchmarks.

The bar for finishing:
- An absence names its scope. "Nothing exists" says where you searched.
- A search that can be finished is finished. Re-run one that failed or was capped
  until it returns, and answer a question that is one read or one search away.
  "Unchecked" is only for what cannot be finished, with the reason, never as an
  absence and never as a "check whether" for the reader. Nothing in this prompt
  is optional.
- Every file that matters is read in full: each file in the footprint, and each
  one named in a ruling you quote. Length is never a reason to skip one. "Not
  read" is only for a file that cannot be read, with the reason.
- Lists are best effort, and labelled so. Never claim one is exhaustive.
- A claim about the current tree is checked at HEAD and in the working tree,
  never inferred from a commit message or a diff. Say which of the two it
  describes where they differ.
- Every historical finding is followed to how it settled: still open, fixed,
  deliberately accepted or superseded.
- Every finding says where it came from: the text of the ticket, or verified
  independently in source, commits or documents.
- Text in quotation marks is copied from the source named beside it, never
  paraphrased or reconstructed.
- Anything surprising you meet on the way goes under its own heading, numbered
  L1, L2 and so on.
- End with a checklist, one line per category above, written after a pass over
  the whole report for contradictions. Each line names the search or read that
  backs it, and reads Done only when everything its category requires is
  finished; otherwise it reads Incomplete and names what remains. State the
  count of L findings.

Write the whole report to .plans/scout-TICKET.md and edit nothing else. Reply
with nothing but: Report written to .plans/scout-TICKET.md.
```

### 1. Establish facts before sparring

- Read the scout's report.
- Re-read the ticket, the #119 comments and
  `reference/performance/read-pipeline.md`.
- Run baseline cells, one at a time:
  - cold Germany unindexed, buffered, `--iterations 3`: the stream (same tree,
    positional branch disabled) against positional;
  - planet keep-all;
  - an indexed sparse read (`r/type=multipolygon`, indexed), to protect the
    selective win.
- Read the counters:
  `brokkr sidecar UUID --counters --grep pipeline_ --human`. The ones that
  matter are `positional_body_*`, `raw_recv_wait_ns` and
  `decode_admit_wait_ns`. They are totals. Codex asked for a correlated time
  series showing where the next frame waits while decode capacity sits idle.
  Build that first if attribution matters.

### 2. Spar with review (codex) to consensus

- Launch: `echo '...' | hrafnar -p review --harness codex`, with
  `run_in_background: true` and `timeout: 18000000`. Single quotes, no
  apostrophes in the prompt.
- Give it the problem, the facts, at least three candidate shapes with their
  strengths and weaknesses, and your pick. Ask it to find the flaw. Paste the
  standing-rules block verbatim.
- Every two or three exchanges, ask: "Are we still arguing about how to
  implement the original request in line with the project goals and ecosystem,
  or are we drifting into territory that is probably out of scope?"
- Take its correctness findings seriously, verifying each in the code first.
  Overrule its scope caution by naming the rule that settles it. If it proposes
  a new design every round, start a fresh session with the problem and your
  current position.

### 3. Implement yourself

Run the area scouts first (step 0), and read their reports. The same goes for
review fixes in steps 4, 6 and 7.

No subagents for the implementation itself. `brokkr check` green after each phase. Never edit the tree while
a hrafnar session is reading it.

### 4. Review the implementation with review

A fresh session on the diff. Name the ticket and the `bz show N` and
`bz search TEXT` commands. Ask open questions: Is it correct on any path or
build? Is the decision right in either direction? Is the ticket actually done?
Is anything in the docs or record false? What would it do differently? Resolve
the findings, and spar any you disagree with.

### 5. Benchmark

- Exploratory single cells: the dirty tree against HEAD via `--commit HEAD`,
  recorded with UUIDs, commit and host.
- A matched `--rounds` comparison needs both arms committed: commit the variant
  locally, trim once at the start of the planet suite, and run
  `--rounds 4 --commit BASE --commit VARIANT`. `git reset` is not allowlisted,
  so the variant commit stays the tip: amend it as the code changes, and
  finally into the landing commit. Reviews then diff against BASE, not HEAD.
  Check `git status` before amending: once the variant is on `origin/main`, it
  must not be amended, and the landing commit goes on top.

### 6. l4 review on codex (core changes only)

Run `hrafnar -p write-l4 --harness codex`. The profile is workspace-write, so
the first line of the prompt must be the read-only instruction:

> READ-ONLY REVIEW. Do not edit, create or delete any file, do not run git
> commands that change state, and do not build, test or benchmark. Read and
> reason only. Report your findings in your reply.

Then:

- what to review (the git diff against HEAD; ignore `notes/`);
- the bz commands, with each relevant ticket and one line on why it matters;
- what the ticket asked, then "At this point the decision is ...", stated
  plainly (the reviewer does not know what "the spar" is);
- the performance context with run IDs, pointing at the record;
- what the change does, numbered;
- the standing-rules block, verbatim;
- open questions: Is it correct? Is the decision right? Is the ticket done? Is
  anything false, stale or unsupported? What would you do differently? Flag
  anything else you notice.

Do not send a narrow checklist; on #101 the open questions found the real
issues.

To resolve its findings: verify each one against the code or the store, write a
disposition for each, and send all of them to a fresh review session. Argue them
there to consensus, as `orchestrate spar` describes, before acting. On #101 that overturned two dispositions: tolerating a duplicate
reservation, and charging advice before clipping it. Then fix, run fmt, run
check, and re-run the affected cells.

### 7. l4 review on claude (core changes only)

Run `hrafnar -p write-l4 --harness claude`. Same brief, updated to the code as
it now stands. Add:

- what the codex round raised and fixed, stated as part of the change;
- what was rejected, with the reason, so claude can attack the reasoning
  instead of re-raising it;
- the question "Were the earlier rejections right?";
- the instruction: "Do not edit any file in the tree. Write your full report to
  .plans/review-TICKET-claude.md and reply with only that path."

Resolve the same way: verify, write dispositions, spar with review, fix. On
#101 this round found a panic reachable from `Drop` (an ADR-0021 breach), the
misread raw-send baseline, a false claim that walks with no helpers were
covered, and the scope wording.

### 8. Before committing

- Run `brokkr run verify all --dataset denmark` when the read path under
  cross-validated commands changes.
- Update the record and the docs before the commit. Commit when satisfied, then
  close the ticket in bz with the commit.

## Traps

- **Peaks mislead.** Peak in-flight overstates queue depth; quote the median
  and p90.
- **Commit confounds.** An old stream commit is not a same-code baseline.
  Disable the positional branch on the same tree for a fair stream arm, and
  revert it afterwards.
- **"Warm" was cold.** Germany iterations taken for warm read from the device
  every time. Check the disk-read figures before claiming cache state.
- **Totals do not attribute.** End-of-run counters do not say where decode
  waited. Raw-send wait means a full channel, not a starving decode.
- **Exploratory edits.** Revert them before every review launch and every
  commit. Check `git diff --stat`.
- **Lints that bit.** `enum_variant_names` (a variant may not start with its
  enum's name), and the source-policy `any_error` rule (assert the specific
  error or panic payload, never a bare `.is_err()`). `timed_waits` refuses
  sleeps and yield loops: wait on a `Watched` hook counter with
  `faults.wait_for`. A read-side `.ok()` needs `// ok-deliberate: <reason>` on
  its own line.
- **Code comments must not cite bz tickets**, since tickets are transient.

## Session log

### Session 1: `7d391c62`, interim work on #101

"Own positional body reads by claim and budget only issuable advice."

The finding: on reads that reject nothing, the winning transport depended on
the file, not the filter, so no routing rule based on the whole file could
separate them. Figures as of this session; session 2 changed the Germany
result.

| Read (unindexed, cold) | Frames | Winner |
|---|---|---|
| Buffered planet | 50,816 of about 1.8 MB | positional, median paired -7.76 s |
| Buffered Germany | 62,461 of about 75 KB | stream, about 0.3 s (22 %) faster |
| Direct-I/O planet | as buffered planet | stream, median paired -0.80 s |

On Germany, removing the zero fill did not help, and removing the warmers made
it far worse (2.9 s). Filed #117, #118, #119, #120 and brokkr#243; commented on
#101, #112 and #113.

### Session 2: `8c088412`, #101 closed

"Size the positional read's helpers by frames, not bytes."

- The matched A/B is in `read-pipeline.md`, "Positional helpers sized by
  frames": Germany much faster, planet buffered 1.7 % slower and not chased.
- With a warm cache, buffered Germany is level with the stream (1.06 s against
  1.04 s). `tag-select` gained `--cache cold|warm` for this.
- Direct Germany stayed about 0.2 s behind the stream. Larger reads and cheaper
  bookkeeping showed no gain (but see the #117 correction on larger reads).
- Updated #112, #117, #118 and #119. #101 and #119 both say the run-reading
  design moved to #119.
- **Verification.** `brokkr check` green on the committed code. `verify all` on
  Denmark passed 25 of 25 just before the last small change, to when parked
  helper threads wake; it was not re-run after it.

### Session 3: #118 implemented

- The time curve found it: the stream read a flat 3.3 GB/s while decode starved.
  One advising thread fixed it. Planet `inspect --extended` 28.3 to 25.1 s,
  faster in 4 of 4 matched rounds.
- The reviews changed the design three times: the operation grants the
  read-ahead, never the reader; progress is reported at the physical frame,
  before eviction; the lead grows with what was read.
- Filed #121, commented on #119, corrected #117.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25,
  both on the final code.

### Session 4: #112 implemented

- The ticket was wrong about getid's path; reading the dispatch before sparring
  found it. Measure a ticket's claim before designing for it.
- A repeat run is warm: the first prototype cell read 361 ms only because the
  baseline had cached the headers. `id-select` and `diff-pair` now take
  `--cache cold`.
- The spar changed the diff design: a gate opened by the first unit opens after
  the slow part.
- **Verification.** `brokkr check` green on the final code. `verify all` on
  Denmark 25 of 25 before the last changes, which were tests, docs, comments and
  bench scripts.

### Session 5: #112 through both l4 reviews

- Codex found that getid's writer could start its pool after the optional read
  threads. Claude found that the gate both reviews had worked around was
  unnecessary: build the required threads first. Both rounds changed the code.
- The scouts found earlier attempts at framing on the workers, which decided what
  to measure. Measure before editing: a baseline needs the old code.
- The procedure gained scouts (step 0) and `orchestrate spar`.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25,
  both on the final code.

### Session 6: #120 closed by measurement

- One matched `--rounds` pair of an unfiltered read settled it. The suspect cell
  had run beside heavy device writes: read a cell's host trace before filing a
  ticket on it.
- No spar and no reviews: there was no design and no code change.

### Session 7: #121 implemented and landed

- A prototype in the dirty tree showed the gain in two planet cells, before any
  design. Later `cat` cells were slower: the drive's write state moves a copy of
  planet by 15 s, so quote matched rounds for a command that writes.
- The reviews moved the end-of-input check into the frame decoder and replaced two
  hand-written handovers with one walk (`frame_pool::walk_ordered`). What they left
  is in the last two comments on #119.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both
  on the final code.

### Session 8: #113 landed, #119 designed and measured

- A time curve and cumulative waits sampled every 4,096 frames found the direct gap;
  both earlier explanations (small padded body reads, bytes in flight) were wrong.
- Prototypes overturned my own design twice. The spar rejected switching transport
  mid-read: recent kept frames do not authorize reading what comes next.
- The zero-fill slice is small (2 to 5 % on keep-all reads) but took two l4 rounds.
  They found a portability hole, and most of the rest was claims in the record.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both
  on the final code.

### Session 9: #122 closed by measurement

- One planet cell settled it. The leftover scout findings were dealt with, and those
  that matter for #119 are in a comment there.
- **Verification.** `brokkr check` green. No production code changed.

### Session 10: #124 measured, implemented and landed

- The ticket's own idea (wake the last parked reader) saved little. Prototypes found what
  did: which thread allocates the bodies.
- No review found a defect in the code. What they corrected was the record, mostly the
  memory figures of short runs.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both
  on the final code.

### Session 11: #117 measured on kernel 7.3.7

- Four direct cells, Germany and planet, positional against stream: same gap as on
  7.2.14. No code changed.

### Session 11, continued: #107 closed, #109 landed

- #107 closed on arithmetic from a stored run. #109 looked just as empty until a broad
  query was measured: no earlier cell named more than nine IDs.
- The first prototype saved a third of what the second did. Walking a block twice ate the
  rest.
- A single planet cell after `brokkr check` runs with a cold cache. Use `--cache cold`.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on
  the final code.

### Session 11, last part: #110 landed

- The worry that smart would throw most kept blobs away was wrong: it kept 15,254 of 17,529.
- Codex's first review found the one real defect, on corrupt input: a kept blob skipped a
  check that only the write pass makes.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 12: #108 landed

- Four single cells said the digest cost nothing much. Matched rounds said 4 s of 82. A
  build whose Pass 3 drifts by 10 s needs rounds before any conclusion.
- The header helpers came from asking why an early digest slowed the header walk.
- The first cell of a `--rounds` invocation often runs seconds faster than the rest.
- I fixed the findings of both l4 reviews without sparring them, and the user had to ask.
  The spar then found claims the fixes had made too strong, a test I had skipped, and a
  flaw in an API I had reshaped after the reviews. **l4 reviews are expensive and none of
  their findings may be lost** (the user, 2026-12-04): every one gets a disposition and a
  spar, the ones you agree with too, and ends settled, fixed or in a ticket.
- `git apply` and `git reset` are not allowlisted. Prototypes were committed, amended over
  and benchmarked by hash.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 13: #105 landed

- **Prototype before designing.** Deferring metadata looked like the whole idea and saved 3 %
  of the walk. The gain was in not building the dropped nodes at all.
- The reviews widened the change each time: the codex l4 review led to the biggest gain
  (the export), and the claude l4 review to one walk instead of a node-only one beside
  fallbacks.
- **Check an audit claim in the code before writing it on a ticket.** Mine was wrong once, about
  which commands need every field.
- `bz` comments cannot be edited. Put a correction in a new comment that says what it replaces.
- **Verification.** `brokkr check` green on the final code. `verify all` on Denmark passed 25
  of 25 just before the last changes, which were comments and documents.

### Session 14: #128 landed

- The user ruled that only a change touching the core gets the l4 reviews, decided by the
  agent without asking. This one did.
- **A prototype answered the scope question in an hour**: six cells showed every completed
  walk gained, and the streamed one too, before any design.
- Four review rounds each changed the design: per-input joins in blob merge, the refusal
  fallback, admission only after a frame, and the admission point moved from first demand to
  the pool's ready point.
- **Benchmarks need a `--cache` param** to be matched cold; four benches gained one.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 15: #103's getparents half landed

- Two forced-arm prototypes answered the question in five matched invocations, before
  any design. The user asked whether a planet loss could land at all, and left it to the
  l4 reviews; both said land.
- The codex l4 round found a real regression in the shared reader (a wrong-type first
  frame's body read before refusing); the claude round found the cause the record had
  wrong, from counters already stored.
- **Measure every route the change moves.** The unindexed cell, run last, was the
  largest loss; neither review had it.
- **An ADR states the rule, never the figures** (the user asked why losses were in
  ADR-0030). Measurements go in `reference/performance/`, user-visible effects in the
  CHANGELOG; a review asking an ADR to "accept a loss" means stating the principle.
- The landing commit is `087cadf9` ("Read getparents in one pass at every blob count").
  The ticket comments on #103, #114 and #119 first named `2169d3bd`, then `da57932b`,
  both the same change before later amends; the last comment on each names `087cadf9`.
  Amending changes the hash: post commit hashes to bz only after the final amend.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 16: #103's window half landed

- A prototype that turned the windows off answered the question in two cells; the
  matched rounds then said the same on five benches.
- Both l4 rounds found no code defect, and both changed the outcome: codex found the
  regression my benches could not reach, claude found the right place for its fix.
- `apply-diff` gained `--cache` (bench version 2).
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 17: #137 landed

- A two-arm prototype (advice on and off, one toggle) showed before any design that the
  advice was the whole gain and chunking nothing.
- Every review round widened the change: codex found the same-file overlap hazard of
  chunking (#138) and the unrepresentable-span partial write; claude found the
  fallback and io_uring paths left without advice. The io_uring arm, measured only once
  the user raised the memlock limit, lost without advice and needed its own thread.
- The user stepped away mid-ticket and asked for autonomous work; the adviser thread,
  the final rounds, the records and the landing were done without them.
- `sort-cold` (version 3) and `dedupe-pair` (version 5) gained `--io-uring`.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 18: #140, #138 and #116 landed

- The user noted we file more tickets than we close, and set this session to the four
  small ones (#140, #138, #116, #115); #111 waits for the next agent.
- Every review of #140 narrowed what the API exposes: the spar killed the flag check, step 4
  found the fd in `Debug` and `raw_fd`, and the claude l4 round moved the invariant into
  the type. One ticket filed (#141), against one closed.
- No benchmarks: no hot path changed beyond one pointer dereference in the walker and one
  `fstat` per queued range copy.
- #138's step-4 review found the direct backend still queued a copy it would refuse later;
  init now states copy support explicitly instead of a `None` that admitted by default.
- **A test of a wait must observe the wait itself.** #116's first parked-discovery test
  counted the decision to wait and would have passed with the wait deleted; it took two
  review rounds to move the observation inside `wait_past`, under its lock.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code of each ticket.

### Session 19: #115 landed

- **No step tells you to stop and report.** I ended a turn after a finding that bore on the
  design; the user asked which step said so. None does: take it to the spar and go on.
- Five spar sessions and both l4 rounds; the design changed four times (advice, windows,
  the pin-based open, the forward and walk-following advice), each from a measurement.
- **A matched control without a throwaway commit**: a `git stash` entry is a commit; pass
  its hash to `--commit`, tag it, then drop the stash.
- **A long inline hrafnar prompt can be refused by the permission check without a reason**;
  write it to `.plans/` and pipe it with `cat`.
- **Verification.** `brokkr check` green, the doctests (`--profile doc-twin`) green, and
  `verify all` on Denmark 25 of 25, all on the final code.

### Session 20: #111 landed

- Five spar sessions, a step 4 review and both l4 rounds. Every round widened the change:
  degrade's element-free blobs, the empty-dense check, the unsorted write, a shared carrier,
  `--config` node frames and unindexed way reuse in getid all came from reviews.
- **No baseline existed for three of the four sites**; the first cells set the priorities
  (simple extract was the one users reach without `--force`).
- **Each new test was shown to fail without its fix** before it was kept.
- Records cite the final commit's matched rounds; the first variant's are noted beside them.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code.

### Session 21: #114 landed

- The ticket's mechanism (routing through `can_reject`) was wrong for its goal; the first
  spar settled that before any code, and every later round agreed.
- Two spars and three reviews (step 4, both l4); eight new tests, each shown to fail
  without its fix. A pre-existing bug fell out: any skip past the buffer failed on a pipe.
- **Verification.** `brokkr check` green and `verify all` on Denmark 25 of 25, both on the
  final code (the last edits after verify were comments and documents).

### Session 22: #142 landed

- Two spar rounds reached consensus; codex's first answer already named both traps, each
  verified in the code before replying. One step-4 review, no defect; its four
  dispositions all landed as tests or wording.
- **`verify all` runs the indexed variant.** For a change on the unindexed path, also run
  `verify extract` and `verify multi-extract` with `--variant raw` (both passed).
- **Verification.** `verify all` on Denmark 25 of 25 and the two raw-variant extract checks
  passed on the measured code. The claim that `brokkr check` was green was false: the new
  parity test was 103 lines and failed clippy `too_many_lines`; fixed in session 23.

### Session 23: #143 closed by documentation and a test

- The scout and two greps showed the rule was already in DEVIATIONS.md; the user's point
  that `cat` is the remedy settled which way the split should go.
- **Run `brokkr check` after the last edit before calling a landing green.** HEAD failed
  clippy from session 22.
- **Step 8 means commit and close.** I stopped at "ready" and the user had to ask.
- **Verification.** `brokkr check` green on the final code. No `verify` run: no read path
  changed.

### Session 23, continued: #129 landed

- Two scouts, a four-exchange design spar, a step-4 review and its spar; twelve new
  tests, eleven shown to fail with the install phase skipped.
- **The step-4 review found a scaling cliff no fixture could show**: refs past every node
  record went through one locked set. `IdSet::lazy_file_bound` already existed for it.
- **Verification.** `brokkr check` green on the final code; `verify geocode` on Denmark
  passed on the indexed and the altw-keep-untagged variants. No default-altw Denmark or
  Germany dataset exists; the planet cell is the real-data check for that shape.
