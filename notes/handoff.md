# Handoff

Running handoff for the read-acquisition tickets that came out of #101 (how
a pipelined read of a regular file gets its bytes: stream or positional,
buffered or `O_DIRECT`), and the working procedure used for them, which
serves any ticket.

Update "Where we are", "Tickets" and "Loose ends" in place at the end of each
session. History is not kept here: what landed is in git log and in each
ticket's closing comment (`bz show N`), measurements in
`reference/performance/`.

## Where we are

- **The job: every open ticket from #103 up that is not parked** (the user,
  2026-12-04), with the procedure below, one ticket at a time.
- **Before the next release** (the user asked which leftovers matter,
  2026-12-08): nothing in this series is release-bound. #136 was
  suspected for the `check --ids` regression on 2026-12-09 and cleared:
  the cause is the streamed classify passes having no body read-ahead,
  a gap this series left (`7942e2ae` covered frame walks only, and
  `046547d3` removed the walk's payload windows without auditing those
  passes). That fix is release work and is written up as Fix A in
  `notes/release.md`; it touches the core, so it follows the procedure
  below.
- **Scout report `.plans/scout-136.md`** (2026-12-09) is kept for #136;
  its laterals L1 to L10 still need an ending each.
- **Next:** the low-priority leftovers, starting with #130 and #131 together
  (both on the geocode build's digest read; #129 now reads inline way
  coordinates, so the build reads more of the way blobs than when #130 was
  filed). Then #125 to #127 and #132 to #135. #139 needs its fragmented cold
  cell first.
- **Ask first:** #136 (its first experiment touches a recorded ruling; it is
  where getparents' accepted losses would be won back, the user's
  "performance side-quest") and #119 (parked: its case is simpler code and a
  firm memory limit, and nothing measured says it makes a read faster; keep
  `.plans/scout-119.md` until it is settled).
- **Nothing is in progress.** Commits not yet on `origin/main` are local; the
  user pushes.
- **io_uring benches need `RLIMIT_MEMLOCK` raised** for the registered
  buffers. A session cannot raise it; the user raises it on the Claude Code
  process (`sudo prlimit --pid PID --memlock=unlimited:unlimited`), and every
  later brokkr inherits it. `sort-cold` and `dedupe-pair` take
  `--io-uring yes`.
- **Do not build the direct header work** (#117). It is worth at most 0.18 s,
  on `--direct-io` reads of unindexed files with small frames. See
  `read-pipeline.md`, "Where a direct read of small frames waits".
- #101 stays as decided: a filter that can reject goes positional.

## Tickets

| Ticket | What it is | What to know |
|---|---|---|
| #136 | Fused pipelined reads keep fewer decode workers busy | The performance side-quest; ask before its first experiment |
| #119 | One owned-payload acquisition for every pipelined read | Parked. See "Design inputs for #119" |
| #139 | Operation-owned read-ahead across a pass 2 plan's ranges | Needs a fragmented cold cell first |
| #141 | The library cannot build off Unix, yet `input.rs` keeps not-unix arms | Low priority cleanup, from #140's review; keep the non-Linux Unix paths |
| #145 | time-filter history holds a 40-byte record per element on large blocks | From #144; the ticket has codex's starting shape. Measure history peak on planet first |

## Loose ends

- **No matched stream comparison.** The #101 A/B compares old and new code.
  The stream figures are separate runs with the positional branch switched
  off by hand.
- **Scout and review reports**: `.plans/scout-119.md` is kept until #119 is settled; the
  #103, #111, #114, #115, #128, #129, #137, #138, #140, #142 and #143 reports are deleted.
  `rm` asks for confirmation here; use `rm -f`.
- **`pipeline_decode_tasks` counts extension frames it never decodes** (FMT-012, removed
  from `notes/bugs-format.md` by #114's landing without a code change; the #143 scout's
  L8). A counter only; fix it when that code is next touched.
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

Read notes/handoff.md for the standing rulings, and carry into your report
the ones that bear on this ticket.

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

## Rulings and lessons carried from past sessions

- **l4 findings are never lost** (the user, 2026-12-04): every one gets a
  disposition and a spar, the ones you agree with too, and ends settled,
  fixed or in a ticket.
- **No step says stop and report.** A finding that bears on the design goes
  to the spar, and the work goes on.
- **Step 8 means commit and close** the ticket in bz; stopping at "ready"
  is not done.
- **Run `brokkr check` after the last edit** before calling a landing green.
- **Measure every route and backend the change moves**, the unindexed and
  io_uring arms included; a bench that cannot reach a path proves nothing
  about it (read its header for what it exercises).
- **`verify all` runs the indexed variant.** For a change on the unindexed
  path, also run the relevant checks with `--variant raw`.
- **Prototype before designing.** A prototype in the dirty tree answers most
  design questions in one or two cells; prototype numbers are not landing
  numbers, so quote matched rounds of the final code.
- **A test of a wait must observe the wait itself**, and each new test is
  shown to fail without its fix before it is kept.
- **An ADR states the rule, never the figures.** Measurements go in
  `reference/performance/`, user-visible effects in the CHANGELOG.
- **Post commit hashes to bz only after the final amend**; amending changes
  the hash. bz comments cannot be edited: put a correction in a new comment.
- **`git apply` and `git reset` are not allowlisted.** Commit prototypes and
  benchmark by hash; a `git stash` entry is a commit, so its hash works as a
  matched control with `--commit`.
- **A long inline hrafnar prompt can be refused** by the permission check
  without a reason: write it to `.plans/` and pipe it with `cat`.
- **The first cell of a `--rounds` invocation often runs seconds faster**
  than the rest, and a cold exploratory cell after a write-heavy one lies.

