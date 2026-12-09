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

Scouted 2026-12-09 (`.plans/scout-versions.md`), verified at `a920b973`:

- Filed by `0a986fbc` (2026-11-24) as a lateral of the lexical-checks
  work; text unchanged since. No scout report, reproduction or user ruling
  behind it.
- libosmium (`xml_input_format.hpp` `top_level_element`) applies the
  check to both `<osm>` and `<osmChange>`, and an empty `version=""`
  throws too (`strcmp("", "0.6") != 0`). Messages: "Can not read file
  without version (missing version attribute on osm element)." and "Can
  not read file with version " + v. Its tests are `101-missing_version`,
  `102-wrong_version`, `103-old_version` in `testdata-xml.cpp`.
  osmium-tool adds nothing of its own. Every osmium-tool OSC fixture
  carries `version="0.6"`.
- The reader has never validated the root version. The `Level::Doc` arm
  of `handle_open` (`osc/xml_parse.rs`) checks the root name and runs
  `check_attrs` (lexical only, since `fa235757`). Every pbfhogg OSC
  writer emits `version="0.6"` (`merge_changes/mod.rs`,
  `tags_filter/osc.rs`, `diff/derive.rs`).
- Framed parallel parsing: `Continuation::prefix` primes later spans with
  a bare `<osmChange>` and starts them at `Level::Root`, so only the first
  span reaches the Doc arm. That is where a check belongs; later spans
  never see the root.
- Test churn if refused: about 30 library unit tests build a root with no
  version (`osc/xml_parse/apply.rs`, `xml_parse/framer.rs` about 20 cases,
  `osc/sorted.rs`, the two `osc/write.rs` round-trip tests,
  `cli_output_contract.rs` truncated `<osmChange><create>`).
  `crates/lib/tests/osc_parser_parity.rs` already uses `version="0.6"`
  everywhere and is the natural home of a cross-consumer refusal test
  (`assert_all_refuse`). The verifier's own parser (`crates/verify/src/osc.rs`)
  links no pbfhogg code and is unaffected.
- Precedent for the change shape: `0a986fbc`, `b6dff3df`, `d32febb0`
  landed reader refusals with CORRECTNESS.md, DEVIATIONS.md,
  `docs/cli/commands.md` (OSC input contract) and CHANGELOG together.
  The lexical checks cost +1.8 % on planet merge-changes
  (`reference/performance/merge-changes.md` "XML lexical checks"); a root
  check runs once per document.
- If the DEVIATIONS heading is renamed, the anchor linked from
  `reference/osmium-parity.md` and `docs/cli/osmium-parity.md` breaks.

Recommendation (2026-12-09): refuse a missing, empty or non-`0.6` root
version, as libosmium does; the reader is already stricter at the root.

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

Scouted 2026-12-09 (`.plans/scout-extract-polygon.md`), verified at
`a920b973`:

- Origin of the check: `3459a4a2` (2026-10-22) added the shoelace
  `== 0.0` refusal in `parse_ring` ("polygon ring must enclose a non-zero
  area"), before extract had any unwrapping. `59802597` (2026-11-03)
  moved it into `Polygon::new` / `validate_ring` and introduced the
  unwrapping in the same commit, leaving the check on the raw ring. No
  commit or ruling chose wrapped over unwrapped; the order is an accident
  of the move.
- `validate_ring` runs on raw f64 lon/lat for every ring, before
  `geo::ring_crosses_antimeridian` and before `unwrap_turns` /
  `Lifted::new`. Orientation is already judged on the lifted ring.
- The ticket's ring passes by hand calculation on the raw coordinates and
  is collinear unwrapped: it is accepted and selects nothing, an empty
  extract with exit 0, which is the silent wrong answer `3459a4a2` was
  written to refuse.
- No test has a zero-area crossing ring, or a crossing triangle refused
  for its wrapped area. Unit tests `antimeridian_rectangle`,
  `periodic_hole_stays_with_its_outer`,
  `a_ring_winding_around_a_pole_is_refused` (polygon.rs) and
  `polygon_rejects_degenerate_exterior_without_publishing_output`
  (`cli_extract.rs`) are the neighbours to extend.
- Documents stating the refusal without the caveat: DEVIATIONS.md
  "extract: polygon input beyond osmium", the `polygon.rs` module doc,
  `docs/cli/osmium-parity.md` and `reference/osmium-parity.md` polygon
  rows. osmium checks only three positions, no area, and does not support
  antimeridian polygons at all.
- Lateral: `extract/mod.rs` `parse_ring` repeats the three-position check
  `validate_ring` also makes.

Recommendation (2026-12-09): judge the area on the lifted ring for a
crossing geometry, so the refusal means what it says on both paths. A
small change confined to `extract/polygon.rs`, not core.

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
