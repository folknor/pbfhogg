# Command defects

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

Defects from the 2026-11-17 defect hunt in the library commands
(`crates/lib/src/commands/`) and the OSC module. Every finding was made by one
codex hunter per scope reading source at `63d4ec1d`. None was built, run or
reproduced. "Reported by" names the scope or scopes, and the bracketed
priority is the hunter's own label. Entries are in no order of importance.

## CMD-069 - OSC readers ignore the root's version, which libosmium requires

Reported by: the OSC lexical-checks item (scout lateral, not reproduced).

Root attributes are only lexically checked, so `<osmChange>` with no
`version` or `version="0.7"` is read. libosmium's `top_level_element`
(`xml_input_format.hpp`) throws `format_version_error` unless `version`
is `0.6`. DEVIATIONS.md "OSC input: the root level is stricter than
libosmium" does not record this. Either refuse a missing or other version
or record the deviation.

## CMD-074 - renumber could keep SharedNodePins-v1 it already carries

Reported by: the renumber LocationsOnWays item (2026-11-24), spar
session 01a20ea3-2302-7893-b81b-e3d577f46209.

Renumber now keeps `LocationsOnWays` (`Ways::ReencodedWithLocations`) but
drops and warns `pbfhogg.SharedNodePins-v1`, although its way splice
copies field 20 byte for byte and the bitmap's meaning survives: live IDs
map by rank onto one interval and orphans bijectively onto its
complement (`IdSpace` in `renumber/wire_rewrite.rs`), so two ref
positions name one node after renumbering exactly when they did before,
and no node is dropped. `WayMembers-v1` must still go (field 5 is not
written). Keeping pins needs an amendment to ADR-0007's producer rule
(prepass features only on whole-blob copies from one input) and a header
test that tracks pins through the way-ID mapping and expects pins and
members separately. The reasoning for today's behaviour is now commented in
`renumber/mod.rs` (`59784554`: field 20 rides along undeclared because
ADR-0007 declares prepass features only on whole-blob copies). Maintainer
decision, still open: is a renumbered prepass file worth declaring pins on?

## CMD-024 - Polygon ring-area validation runs before antimeridian unwrapping

Reported by: extract (flagged as a surprising policy, not counted as a defect).

Ring-area validation (`extract/polygon.rs`) runs before antimeridian
unwrapping. `[(179,0),(-179,2),(180,1),(179,0)]` passes validation although
its unwrapped geometry is collinear. Conversely, some unwrapped triangles with
nonzero area are refused because their wrapped coordinates have zero area. The
recorded raw-ring refusal policy explains the second case, and the hunter did
not count widening the accepted set as a defect. DEVIATIONS.md ("extract:
polygon input beyond osmium") records the zero-area refusal but not that it
is judged on the wrapped coordinates.

## CMD-058 - Export writes LineStrings whose emitted positions all coincide

Reported by: export polygon-degeneracy work [P3].

`way_shape` (`export/geometry.rs`, formerly `write_way_geometry`) rejects a
LineString only below two emitted positions, counted without de-duplication. A way `[(0,0),(0,0)]`, or one whose distinct positions all
round to one seven-decimal position, is written and counted as exported.
RFC 7946 asks for two or more positions, which such a line has, so whether it
is invalid is a policy question; libosmium's `use_nodes::unique` would
collapse it and refuse it. Polygons are already judged on emitted area.

## CMD-050 - Cut workloads peak at twice the control, and the doubling is unattributed

Reported by: the CMD-049 implementer (2026-11-19); narrowed by spars
(2026-11-24, 2026-11-25); narrowed by measurement (2026-12-08, bygg).

Sparse add-locations-to-ways on synthetic input that cuts every way block
peaks at about twice the RSS of a control that cuts none (5.6 to 6.1 GB
against 2.6 to 2.9 GB) and runs about 70 % longer, for under 1 % more
rebuilt bytes (`reference/performance/cross-command.md`, "Oversize cut
peak memory"; inputs from `crates/lib/examples/oversize_ways.rs`). Open:
which part is the whole block alive beside its pieces (`split::fit_scanned`
via `altw::fit_output`), the repeated string table, or the writer's
backlog; that needs piece bytes and queue occupancy, not another RSS
pair. Also unmeasured: the worker-framed routes (`FramedBlocks::cutting`
in cat, extract and time-filter; `frame_fitted` in getid and getparents),
whose tasks hold frames rather than owned pieces.

Ruled, not open: no byte threshold in `can_add_*` or the
`ensure_*_capacity_local` funnel; repack and degrade refuse an over-limit
block by design; a repaired payload `cat --repair` frames under its input
header is not cut (comment in `cat/repair.rs`); `flush_or_overflow` stays
strict on an opted-in sink; the cut's search is sized by a monotone upper
bound and may miss a partition, ending in the same typed refusal.

## CMD-110 - Planet degrade --unsort drops ten billion owned records on one thread

Reported by: the planet unsort baseline (2026-12-08, bygg, `145a6174`);
attributed 2026-12-08.

The planet node phase (1161 s at 4.3 cores) is bound by the ordered
consumer in `degrade/cross_blob.rs`: of its 1172 s in `Batch::push`,
about 912 s is the serial drop of each flushed batch's `OwnedNode`
records, each with its own user and tag strings, and about 188 s is
`Vec::append` into the batch. Encode is 72 s (hotpath `9b93e060`;
`reference/performance/repack-degrade.md`, "Attribution"). Freeing those
records on the 30 encoding threads won Germany by 42 % but ran planet
past 2698 s at 19.8 kernel cores (`4dcc89df`; reverted), so the frees
cannot just be spread across threads. Still open: give the decoder result a
representation without per-record heap allocations (one string arena or
borrowed decoded block per worker result, encoded by the batch), then
a matched planet cell. The way phase (280 s at 7.8 cores) likely has the
same shape and was not attributed.

## CMD-121 - Export writes a feature whose every tag was a reserved name

Reported by: the CMD-038 scout (2026-12-08), lateral; verified at
`ded3e9fc`.

`export` decides whether a node or way is tagged from its raw tag iterator
(`node` and `way` in `crates/lib/src/commands/export/mod.rs` test
`tags.clone().next()`), before reserved-name suppression in
`properties.rs`. A node whose only tag is `@id=x` (or, under
`--metadata`, `@user=x`) is therefore exported as a feature carrying only
identity properties. osmium export's `add_tags` reports no tags when every
tag was dropped and skips the feature unless `keep_untagged` is set
(`export_format_json.cpp`). No test, DEVIATIONS.md entry or CLI reference
text covers the case. Either judge "tagged" after suppression, as osmium
does, or record the difference in DEVIATIONS.md and the export section of
`docs/cli/commands.md`.
