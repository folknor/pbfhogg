# Architecture Decision Records

This directory holds the project's policy and architecture decisions, one
decision per file, in Architecture Decision Record (ADR) format.

The intent is to have a permanent, searchable, time-ordered record of
*why* pbfhogg is shaped the way it is. Code shows *what*; git log shows
*when*; these ADRs capture the *why*, in a form that survives the
context in which the decision was made.

## When to add an ADR

Add one when any of the following holds:

- The decision establishes a project-wide convention (e.g. "all commands
  with file output must route the output through `pbfhogg::Output`").
- The decision is a policy call with multiple defensible alternatives and
  the rationale is non-obvious from the code.
- The decision changes or cements how pbfhogg diverges from a reference
  implementation (e.g. osmium).
- Future you, reading the code in six months, would plausibly ask "why
  was this done this way?" and the answer isn't derivable from the code.

Don't add one when:

- The change is a one-line bug fix, a local refactor, a test addition,
  or a performance tweak that doesn't shift policy.
- The rationale is already captured in an existing `reference/` doc,
  `DEVIATIONS.md`, or a rich commit message, and no cross-cutting
  decision is being made.
- You're documenting *behavior* rather than a *decision*. How the thing
  is built goes in `reference/`, how it is used (the CLI reference
  included) in `docs/`. Decisions go here.

## File naming and numbering

`decisions/NNNN-short-kebab-title.md`, zero-padded to four digits.
Numbers are monotonic and never reused. Filenames must be *timeless* -
no version numbers, release labels, or calendar dates. An ADR is a
permanent decision or it isn't an ADR. When an ADR is superseded, the
old one stays in place with status `Superseded by NNNN` and the new one
links back with `Supersedes NNNN`.

## Skeleton

The document is read top-to-bottom by someone with no conversational
context. Lead with the decision, not the backstory. Assume the reader
hasn't read the bug sweep, the ticket, or the email thread that led
here. Minimise preamble.

```markdown
# ADR-NNNN: Short title (imperative mood)

Date: YYYY-MM-DD
Status: Accepted | Superseded by NNNN | Rejected

## Decision

What we decided, stated as a rule or convention the reader can apply
immediately. One short paragraph. No history, no options survey, no
walk through how we got here - just the rule. If the decision needs
framing, one sentence of scope is enough.

## Alternatives considered

Bulleted list of the options that were on the table. For each, one
sentence on why it wasn't chosen. This is the most important section
for posterity: it documents the *rejected* options so future work
doesn't re-argue them from scratch.
```

The skeleton has exactly two sections. `Context`, `Consequences`, and
`Cross-references` are deliberately omitted:

- **No Context:** if the Decision needs a sentence of framing to
  stand alone, put it right under the Decision heading. Don't
  narrate the situation that led here.
- **No Consequences:** user-visible outcomes belong in
  `CHANGELOG.md`; commit history captures what landed; nobody will
  care about the rest in six months. If the decision creates a
  migration path or a conditional trigger for reversing the
  decision, put that single sentence at the bottom of the Decision
  section.
- **No Cross-references:** when another ADR or doc is relevant to
  the decision, reference it *inline* in the Decision or
  Alternatives where it's load-bearing - not in a footer that
  duplicates what the reader already has context for.

## Interaction with other docs

- **`DEVIATIONS.md`** owns the "how we differ from osmium" comparison
  tables. When a decision is *about* an osmium divergence, the ADR
  captures the rule and the DEVIATIONS entry captures the behavior
  comparison. The ADR references DEVIATIONS.md inline where it's
  load-bearing (usually a sentence in the Decision section).
- **`reference/`** owns architectural and implementation reality (blob
  encoding, pipeline shapes, performance topology), and **`docs/`** the
  behaviour a user relies on, the CLI's flags and output contract in
  `docs/cli/commands.md` among it. ADRs reference these inline when
  relevant; they don't duplicate them.
- **`CHANGELOG.md`** owns user-visible release notes. ADRs are for the
  *why*, not the *what shipped*.
- **`CLAUDE.md`** owns rules for AI-assisted work. When an ADR
  establishes a coding rule, a one-liner in `CLAUDE.md` can mirror it
  with a pointer to the ADR.
- **The work-item list** (the todo file under `notes/`) cites ADRs
  from its decision paragraphs. The ADR does *not* link back to it -
  the ADR is the permanent decision, the work item a transient
  organizing artifact, and nothing durable cites `notes/`. An ADR also
  must not name a specific bug-sweep cluster or release label in its
  title or filename; those labels live in the work-item list and
  evolve, the ADR stays.

## Index

- [ADR-0002](0002-negative-ids-rejected-project-wide.md) - Negative
  input IDs rejected project-wide; hard reject in renumber, getid,
  external altw, `check --locations` and `check --refs`, canonical
  `id_order` windowing in the diff / derive work-unit planner, silent
  inheritance through `IdSet` for tags-filter / altw-external.
  Superseded by ADR-0028.
- [ADR-0003](0003-error-path-hygiene-via-pathguard.md) - Error path
  hygiene: `PathGuard` for run-owned paths, plus a counters-after-write
  rule. Its caller-named-output rules are superseded by ADR-0017 and its
  scratch-directory and sweep rules by ADR-0018.
- [ADR-0004](0004-defensive-input-errors-and-fixtures.md) -
  Defensive handling of adversarial or malformed input: promote
  indexdata/varint/sortedness-trust sites to hard errors at
  once-per-blob boundaries, seed a lying-input test fixture suite.
- [ADR-0005](0005-latent-invariant-debug-asserts.md) - Cheap
  insurance for latent-only invariants: triage rule of
  `debug_assert` + comment / doc-only / drop-from-triage, no
  blanket sweep. Superseded by ADR-0021.
- [ADR-0006](0006-blob-count-threshold-dispatch.md) - `getparents`
  and `getid` dispatched on estimated OSMData blob count (bounded
  header probe): `HeaderWalker` below 150,000 blobs, full scan at or
  above. Superseded by ADR-0030.
- [ADR-0007](0007-injected-prepass-wire-extensions.md) - Private,
  opt-in PBF wire extensions (`pbfhogg.WayMembers-v1` BlobHeader
  field 5, `pbfhogg.SharedNodePins-v1` Way field 20) for
  `add-locations-to-ways --inject-prepass`; presence-is-validity
  superset semantics, rewriting commands must not carry the flags
  forward.
- [ADR-0009](0009-fused-command-transforms.md) - Full-scan command
  transforms run in decode workers; decoded-input admission remains the
  memory budget, while command-side batches and their byte override are
  retired.
- [ADR-0010](0010-geojson-export-format-and-area-heuristic.md) - GeoJSON
  export framing, identity properties, reserved-name precedence, area
  detection, and polygon validity rules.
- [ADR-0011](0011-commands-feature-stays-partial.md) - Partial dependency
  gate. Superseded by ADR-0031.
- [ADR-0012](0012-cli-bridge-stays-doc-hidden.md) - Document entry points
  when their feature group ships. Keep CLI plumbing public and hidden
  from generated documentation. Give every public item one path.
- [ADR-0013](0013-blob-metadata-is-trusted-by-default-and-verified-on-demand.md) -
  `BlobHeader` `indexdata` and `tagdata` stay trusted on every read path;
  verification is opt-in via `check --index`, which by construction gets no
  `--distrust-metadata` flag, and anything sized from the metadata must
  survive it being wrong.
- [ADR-0014](0014-output-backends-stay-separate.md) - The buffered,
  `O_DIRECT`, `io_uring` and `pwrite`-pool output backends stay four
  separate implementations; what they must share is shared explicitly and
  by name, and only two of the four ever duplicated the alignment logic
  that unification proposals cite.
- [ADR-0015](0015-defer-s2-admin-region-coverer.md) - Defer the S2 admin
  region coverer rewrite and keep the reader's interior bypass off.
  Superseded by ADR-0022.

Numbering gaps are deliberate, per the never-reuse rule: 0001 was a
transient process note retired at the 0.3.0 release (commit `30ca861`);
0008 was never assigned to a landed decision.

- [ADR-0016](0016-the-library-does-not-own-the-process.md) - The caller
  owns process policy and supplies a `Host` for each invocation to control
  resources, diagnostics, execution and input page-cache eviction.
- [ADR-0017](0017-outputs-are-published-by-the-library.md) - Every output
  is a `pbfhogg::Output`: refused before any work if it exists
  without overwrite permission or is a symlink, written to a staging
  sibling, bound to one invocation, and published (exclusively under
  `Refuse`, with group rollback) by the library entry point that owns it;
  every publication reports what it did to each destination.
- [ADR-0018](0018-scratch-is-one-run-directory-and-leftovers-are-reported.md) -
  Scratch is one exclusively created, flock-guarded per-run directory owned
  by the entry point; `--tmp-dir` chooses where; leftovers of crashed runs
  are returned as typed values and reported, never reaped, and backups are
  never touched.
- [ADR-0019](0019-cancellation-is-a-caller-token-checked-where-the-run-already-passes.md) -
  A run stops early only through the caller's `Invocation` token, checked where
  the run already passes (blob dispatch, pool receives, stage boundaries,
  output writes, the publication decision), and ends like a failure:
  nothing published, staging and scratch removed, `Cancelled` returned.
  Each bound output is decided once in the invocation's publication log;
  cancel refuses every pending one and reports whether it came before or
  after a decision. The CLI trips it from SIGINT/SIGTERM and exits 130/143;
  a second signal exits at once.
- [ADR-0020](0020-an-invocation-is-sealed-by-one-exchange-that-never-waits.md) -
  `Invocation::seal` ends an invocation by one exchange on its transition
  word, from Open with no call, permit or saturated count, and never waits:
  it refuses a call in progress, reports the census of values still issued,
  and once sealed admits nothing. Finalization runs no caller code: the
  snapshot, then the owned call sink's sealing emissions and terminal
  record, then Sealed.
- [ADR-0021](0021-broken-internal-invariants-fail-in-release.md) - A
  broken internal invariant fails in release builds: make the type carry
  it, else `Error::internal` where the function returns `Result`, else a
  release panic (never in `Drop`), else drop a tautology with a comment.
  Input-reachable means an ADR-0004 refusal; `debug_assert!` only where a
  planet A/B measures real cost. Supersedes ADR-0005.
- [ADR-0022](0022-admin-edges-are-covered-in-the-point-in-polygon-geometry.md) -
  Geocode admin edge cells are a conservative cover of the reader's
  point-in-polygon boundary (planar ring edges in its frame, the closing
  edge, the antimeridian for unwrapped rings), so an interior-flagged cell
  is wholly inside. Its reader half (test every candidate of nine cells,
  since older indexes carried unsound flags) is amended by ADR-0029, which
  trusts the flag on the query's own cell. Supersedes ADR-0015.
- [ADR-0023](0023-geocode-search-radii-are-searched-in-full.md) - A geocode
  search radius is a promise: the reader answers the nearest record closer
  than it, wherever it lies, by reading the 3x3 block, proving how far that
  reaches, and walking further only for classes that need it; a radius over
  a fixed number of cell widths is refused at build and open. No format
  change.
- [ADR-0024](0024-interpolation-ends-take-the-address-on-their-node.md) - A
  geocode interpolation way's end numbers are the addresses on its end
  nodes (same street, equal coordinate), never a nearby address; an end
  whose addresses disagree or whose number is not a positive integer, a
  wrong-parity `even`/`odd` range and an unsupported mode leave the way
  unresolved. No cell level or distance takes part. No format change.
- [ADR-0025](0025-geocode-strings-are-stored-whole.md) - Geocode index
  strings are length-prefixed (canonical LEB128, no terminator), so every
  tag value, one holding a NUL included, is stored and answered whole;
  format version 4. Open validates that each referenced offset frames a
  whole entry, not that it is an entry start.
- [ADR-0026](0026-interpolation-ways-are-read-as-osm-tags-them.md) - A
  geocode interpolation way needs only `addr:interpolation` (not with
  `addr:housenumber`); a way without `addr:street` takes the one street its
  end addresses share. Interior address nodes split it into one record per
  section; equal or wrong-parity numbers refuse the way, adjacent ones drop
  the section. No format change.
- [ADR-0027](0027-geocode-addresses-name-a-street-or-a-place.md) - A
  geocode address names a non-empty `addr:street`, `addr:place` or both and
  answers each in its own field; an interpolation way numbers along one
  street or one place (a place holds only addresses naming no street;
  inference tries shared streets, then shared places), and steps digits 1 to
  9 on a grid from its lower anchor. `addr:substreet` is not read. Format
  version 5.
- [ADR-0028](0028-negative-ids-are-handled-like-any-other-id.md) - An
  object's identity is its kind plus its signed ID: every command handles a
  negative ID like any other, ordering canonically where it orders, and
  keeps the signed identity where osmium folds IDs onto their magnitude; a
  drop, misplacement or refusal for an ID's sign is a bug. Supersedes
  ADR-0002.
- [ADR-0029](0029-the-reader-trusts-the-admin-cover-of-the-query-cell.md) -
  Geocode format 9 makes the admin cell lists a binding cover over the
  cell a query is assigned (every containing polygon listed, once; a flag
  means every query assigned the cell is inside), so the reader reads only
  the query's own cell and skips the test for flagged entries; a polygon
  with a ring unwrapped past 1e5 degrees fails the build as a broken
  invariant. Amends ADR-0022.
- [ADR-0030](0030-selective-id-reads-are-one-pass-at-every-blob-count.md) -
  `getparents`, like `getid`, reads its input in one pipelined pass at every
  blob count, a rejected payload unread and an unknown frame passed over by
  its extent; no command estimates a blob count to choose a read. A slower
  file calls for a better shared read, not a second read path. Supersedes
  ADR-0006.
- [ADR-0031](0031-group-library-features-by-consumer-job.md) - Group
  library features by consumer job. The default `commands` sums the
  groups. Supersedes ADR-0011.
