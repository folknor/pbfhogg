# Documentation contradictions

```
1. An entry is removed entirely when completely resolved. No historical record
   stays here.
2. Stable IDs never change and are never reused; removal leaves a gap.
3. An entry adjudicated against, verified incorrect, or whose outcome is that no
   action is taken owes comments at the code sites it names - and, where the
   claim touches a documented contract, the relevant `reference/` or `docs/`
   page - before the entry is removed, so the finding is not hunted again.
4. Once all findings are resolved, the file gets deleted.
5. Finding IDs are never written into the code or other documents. They are
   stable only until this document is drained; the next hunt writes new ones,
   and they are never deduplicated through git history. Carry the context
   inline instead.
```

Places where the 2026-11-17 defect hunt found a durable document or doc
comment contradicting the code, and the hunter judged the document to be the
wrong side. Every finding was made by one codex hunter per scope reading
source at `63d4ec1d`. Where a hunter judged the code wrong instead, the
finding is filed in the matching `notes/bugs-*.md` document. Entries are in no
order of importance.

## DOC-031 - Undeclared way coordinate arrays have no documented behaviour

Reported by: the TOOL-045 refusal (bf9266ed). Needs a maintainer decision.

A way can carry lat/lon coordinate arrays while the header does not declare
`LocationsOnWays`. `docs/cli/commands.md` says nothing about what `cat`,
`sort`, `getid --invert` and `cat --dedupe` do with such arrays. Today's
behaviour, read from source at bf9266ed: blobs copied whole keep the arrays
as bytes; re-encoded ways drop them; `cat`'s rebuild of a blob it cannot
classify keeps them. pbfhogg never declares `LocationsOnWays` on output when
the input does not, so the verifier compares these outputs without
coordinates and the arrays are outside every verdict. `repack` drops them by
design (pinned by `repack_strips_coords_when_input_flag_absent`) and
`degrade` always drops them; both are already settled.

The decision: either document the per-command behaviour as it is, which
makes byte-carry on passthrough a contract; or document that undeclared
arrays are unspecified and may be kept or dropped; or make the commands
treat them uniformly (always drop, as repack does). The first two are doc
edits; the third changes passthrough output and needs measuring.

Scouted 2026-12-09 (`.plans/scout-wayarrays.md`), verified at `a920b973`.
The behaviour above was read at `bf9266ed`; since then `bce05b91`,
`186acde8` and `59784554` changed the declared side only (keep under the
declaration via `WayCoords`, `Plan::keep_locations`). Undeclared input
today:

- Kept as bytes: `cat` passthrough (indexed blobs, and unindexed blobs the
  scan classifies), `cat --type` indexed matching blobs, `sort` and
  `cat --dedupe` passthrough blobs, `getid --invert` copied way blobs,
  `degrade` header-only modes (`--strip-indexdata`, `--strip-tagdata`,
  `--strip-bbox`, `--corrupt-*`; `degrade_passthrough` forwards payloads
  verbatim, so "degrade always drops them" above is wrong), `renumber`
  (splice copies fields 9 and 10), apply-changes `-l` splices.
- Kept by re-encode, by payload presence: `cat`'s rebuild of an
  unclassifiable blob (`reencode_unclassifiable`, also `cat/repair.rs`;
  from `1ee8ae2d`, the one payload-gated re-encoder).
- Dropped: every re-encode under `WayCoords::Drop` (getid select,
  getparents, tags-filter, extract, multi-extract, sort and dedupe
  rewrites), `cat --clean` and unindexed `cat --type`, repack (header
  gate since `d99b3089`, pinned by `repack_strips_coords_when_input_flag_absent`),
  degrade re-encodes, time-filter, apply-changes without `-l`.
- Never declared on output when the input does not declare
  (`output_header::build`); `warn_undeclared` warns only when an input
  declares. The geocode build reads arrays only under the declaration.
- osmium: libosmium decodes arrays by payload whatever the header says;
  osmium cat, sort, getid and merge write them only under
  `-f pbf,locations_on_ways=true`, so they drop them by default, with
  declaration and arrays always together.
- No CLI test pins keep or drop for undeclared arrays on cat, sort,
  getid --invert or cat --dedupe, so options one and two break no test.
  The verifier cannot see a change either way (`Policy::between` reads no
  coordinates unless both sides declare).
- The only durable statement of undeclared behaviour is
  `reference/verify.md` (around "The option follows the declaration, not
  the payload"), in verifier terms. `docs/cli/commands.md` "Output
  header" covers the declared case only.
- Lateral: the `repack/mod.rs` comment contrasting repack with
  tags-filter and extract ("Unlike tags-filter / extract, repack
  round-trips way payloads with their inline coordinates") is stale since
  `186acde8`.

Recommendation (2026-12-09): option two. Document in `docs/cli/commands.md`
"Output header" that coordinate arrays on an undeclared input are not
content: an output may keep them as bytes or drop them, and never
declares them. Commits to nothing, matches osmium's view that they are
not data without the option.

## DOC-041 - Versions below -1 are accepted with no DEVIATIONS.md entry

Reported by: the scout of the dense-claims doc fix, verified 2026-11-24.

libosmium refuses a version below -1 ("object version must not be
negative", `pbf_decoder.hpp`, plain Info and DenseInfo alike). pbfhogg
accepts it and reads it as "no version" for claims; only CORRECTNESS.md's
inspect --extended section says so, and DEVIATIONS.md has no entry. The two
encodings also differ on re-encode: plain Info maps only -1 to absent
(`WireInfo::parse`), so -2 stays raw behind `claimed_version`, while the
dense re-encode (`reencoded_version` in `owned.rs`) writes -2 as decoded.
Either the deviation is recorded, or the input is refused as libosmium does.

Scouted 2026-12-09 (`.plans/scout-versions.md`), verified at `a920b973`:

- Filed by `f06f7220` (2026-11-24). "DEVIATIONS.md has no entry" is only
  half true: "inspect --extended: metadata coverage at the edges of
  fileinfo" already says "versions and changesets libosmium refuses are
  accepted and judged by value" (since `a8f81482`, 2026-10-30). What has
  no entry is decoding and re-encoding.
- libosmium (`pbf_decoder.hpp`) refuses `version < -1` in plain Info and
  DenseInfo alike, and also refuses changesets below -1 or at least
  2^32-1 ("object changeset_id must be between 0 and 2^32-1"). The
  changeset half is not in this entry; CORRECTNESS.md and the census
  entry already pair them.
- Readers: `WireInfo::parse` maps only -1 to `None`; `claimed_version`
  (plain and dense) keeps only `>= 1`, so every printing path (diff,
  OSC writers, inspect --show, export, apply-changes rewrite) reads -2 as
  no version. A third raw reader, `read/block.rs` `diff_info_version`,
  does no -1 mapping. Sort keys and dedupe use raw values (`owned.rs`
  `version_or_zero`), so -2 orders below 0 and -1; `blob_merge` sweep
  ranges carry a deliberate comment for a dense version below -1
  (`8623a96d`).
- Re-encode: plain keeps `Some(-2)` raw; dense `reencoded_version`
  writes only -1 as 0 and the rest as decoded, as the entry says.
- Earlier attempt: the construction-time width check (`bc38ad55`,
  2026-10-26) was written, sparred and rejected for putting a per-byte
  state machine on every dense metadata array; recorded in
  `reference/truncation-handling.md`. A `< -1` value test is a different
  predicate, but it sits on the same dense hot path, in `read/`, which is
  core.
- No test uses a version below -1; all fixtures use -1.

Recommendation (2026-12-09): record, do not refuse. No answer comes out
wrong (every claim reads it as no version), and AGENTS.md ranks speed on
normal input over refusing malformed input in that case. Add a DEVIATIONS.md
entry for decoding versions and changesets libosmium refuses, including
the plain and dense re-encode difference, next to "Re-encoding: absent
metadata fields stay absent".

## DOC-144 - A read-pipeline rerun command names an unreachable commit

Reported by: the DOC-007 scout (2026-12-08), lateral; verified at
`ded3e9fc`.

`reference/performance/read-pipeline.md`, section "Way hook carries the
validator's ref count", names `24a1b3c6` as the measured variant and gives
the rerun command `brokkr bench --rounds 4 --commit 87606898 --commit
24a1b3c6 ...`. `24a1b3c6` is not an ancestor of HEAD; the change landed as
`6e3224dc` ("Expose a validated per-way projection from block
construction"). Under the standing rule for these records (rerun commands
cite reachable commits, measured hashes stay for provenance), the command
should name `6e3224dc` and the text keep `24a1b3c6` only as the hash that
was measured.

