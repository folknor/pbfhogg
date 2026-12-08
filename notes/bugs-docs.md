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

## DOC-007 - Rebuild metadata docs describe behaviour the encoder dropped

Reported by: write-encoding, sort-renumber, passthrough-rewrite; narrowed by
a liveness check at `0e956994` (CORRECTNESS.md is already corrected).

`docs/cli/commands.md` (cat, "Such an unindexed block is rebuilt ...") says
"metadata with an absent or sentinel version discarded, missing fields of
retained metadata written as defaults". cat's `cat.reencoded_unclassifiable`
note text and the doc comment on the rebuild function in `cat/mod.rs` say
the same. The rebuild path uses `element_metadata` (`owned.rs`), which keeps
exactly the fields the `Info` carries, and `dense_node_metadata`, which keeps
the dense columns; a versionless node carrying only a timestamp keeps that
timestamp, and the builder splits runs where metadata presence flips. The
code agrees with the newer "absent metadata fields stay absent" deviation,
so the three passages are wrong. The same doc comment contradicts itself
(it also says no metadata is backfilled) and has a stray unwrapped line
("... this rebuild keeps inline way locations and theirs drops them. Kept:
ids, ..."), where "theirs" means the `--clean` pass.

## DOC-131 - merge_join.rs comments still name shards and a header walk

Reported by: the DOC-024 scout (2026-12-08); read from source.

In `crates/lib/src/osc/merge_join.rs`, the `BlockPairMergeStats` doc says
"Accumulated per shard and summed over every shard and phase of a run", and
the doc of `missing_index_error` names "the header walk and the one-shard
stream" as the block-pair routes, while the same file's `BlobCursor` doc
says there is no up-front walk: the engine streams each input once and cuts
work units (`crates/lib/src/commands/diff/units.rs`). Reword both to units
and the planner's cursor. Not done with DOC-024 because the file was another
agent's at the time.

## DOC-132 - The -j section says unindexed ways and relations use the element stream

Reported by: the DOC-024 scout (2026-12-08); verified against
`crates/lib/src/commands/diff/mod.rs`.

`docs/cli/commands.md`, `-j` section, diff bullet: "With `N > 1`, selected
nodes compare in parallel over validated ID ranges ... Ways, relations and
any node suffix the planner cannot safely cut use the element stream."
Since the key-range planner was extended to ways and relations, an
unindexed diff at `N > 1` sends every selected kind to it (`range_kinds` is
the whole filter when `jobs > 1`). The diff section and
`reference/pipeline.md` were updated then; this bullet was not. Not done
with DOC-024 because the file held another agent's uncommitted work.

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

## DOC-034 - No durable document says when inspect JSON bumps schema_version

Reported by: the spar accounting of the inspect tagged_nodes null change
(window 2).

`inspect --json` carries `schema_version` (hard-coded in
`crates/lib/src/commands/inspect/json.rs`; `docs/cli/commands.md` now lists
what each bump changed, but not the rule). Its history follows an unwritten
policy: removing `ordering.sequence` bumped it, adding the key
`data.has_negative_ids` did not, and turning `elements.tagged_nodes` from a
number into a nullable number bumped it. The rule applied in that last change
was "changing an existing field's type, including to nullable, bumps the
version; a purely added key does not". It is recorded only in a transient
session ledger. Neither `docs/cli/commands.md` (the `--json` row names only
the current version), the doc comment in `json.rs`, nor CHANGELOG states it,
so a JSON consumer cannot tell what a version change promises, and the next
schema edit has nothing to follow.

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

## DOC-042 - Partial way coordinate arrays are refused with no DEVIATIONS.md entry

Reported by: the scout of the node_locations doc fix, verified 2026-11-24.

libosmium's `decode_way` (`pbf_decoder.hpp`) decodes refs and inline
coordinates while all three arrays still have entries, so a way with lat
present and lon missing or shorter yields a shortened (possibly empty) node
list. pbfhogg refuses such a block at construction
(`validate_way_geometry_arrays`, `read/block.rs`). DEVIATIONS.md has no
entry for this difference.

## DOC-126 - osmium-parity tables call merge-changes "Same"

Reported by: the OSC declaration and child-read deviations item (scout
lateral), 2026-12-08.

`docs/cli/osmium-parity.md` and `reference/osmium-parity.md` both list
`merge-changes` as "Same" as osmium's, while DEVIATIONS.md carries several
merge-changes and OSC-input entries (delete locations, empty metadata,
strict child reads, the dropped `nd` locations, the declaration and
encoding rules). The row should point at those entries rather than claim
sameness.
