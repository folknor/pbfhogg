# Geocode defects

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

Defects from the 2026-11-17 defect hunt in the geocode index builder, the
index format and reader, and `geo.rs`. Every finding was made by one codex
hunter per scope reading source at `63d4ec1d`. None was built, run or
reproduced. "Reported by" names the scope or scopes, and the bracketed
priority is the hunter's own label. Entries are in no order of importance.

## GEO-027 - Zero search radii disable every distance match

Reported by: spar on the empty-index gate (source inspection, not run).

`--search-radius 0 --coarse-search-radius 0` is accepted (`format.rs` radius
validation), but the reader's strict distance comparison then rejects even an
exact hit, so an address- or street-only index publishes and can never answer.
Admin lookup still works, so refusing the pair at option validation would also
reject useful admin-only builds. Policy question: refuse the pair, refuse it
only when the output has no admin polygons, or document it.

Scouted 2026-12-09 (`.plans/scout-geocode.md`), verified at `a920b973`:

- Filed by `36b9b839` (2026-11-20) with the empty-index gate change; text
  unchanged since. No spar transcript or ruling survives.
- Zero was admitted on purpose: `a8bdc631` (2026-10-22) added
  `header_rejects_invalid_search_radii` with "zero is a valid
  non-negative search radius", and `55cd92d3` made the publication smoke
  test radius-free so a zero radius cannot fail a correct build (comments
  in `builder/mod.rs` and `reader.rs` `address_listed_in`). All three
  would change if zero is refused.
- Validation: `format::validate_radius` (finite, non-negative, at most
  `GEOCODE_MAX_RADIUS_CELL_WIDTHS` cell widths) runs in
  `BuildConfig::validate` before any input is read (exit 2) and in
  `Header::from_bytes`, so `Reader::open` refuses a bad header.
- Reader: `search_cell` compares `dist_sq < max_dist_sq`, strict since
  the first reader (`eff9c99f`); with 0 nothing matches.
  `presence_level` with a coarse radius of 0 resolves at once to the
  coarse level. traccar-geocoder uses the same strict comparison on a
  per-request distance.
- The finding's third claim is weak: admin lookup takes no radius, so an
  admin-only build never needs to pass 0, and refusing zero takes nothing
  from it. Refusing "only when the output has no admin polygons" could
  only happen after the whole build, at the empty-index gate.
- ADR-0023 calls the radii promises ("closer than"); nothing states a
  lower bound. `docs/cli/commands.md` option rows and "Search radius
  bounds" would gain one; CHANGELOG has the precedent of the cap entry.
- Tests: `rejects_invalid_levels_and_radii` (builder config) extends
  naturally; `header_rejects_invalid_search_radii` flips. No CLI test
  passes a radius flag.

Recommendation (2026-12-09): refuse a zero radius (either one) at build
and at header validation; a radius must be positive.

## GEO-018 - Open ways sharing a side between two holes are refused as a theta

Reported by: the ring-assembly rewrite.

Two inner rings built from open ways that share one side form a theta graph:
a biconnected block with a degree-3 vertex, which the assembler refuses as
ambiguous, withholding the whole relation. The relation is well formed (two
adjacent holes), so this is an over-refusal, the same trade as the other
ambiguous-topology refusals. Face parity on a validated planar embedding
would publish it; the current design deliberately refuses instead.

## GEO-023 - A tangent exclave drawn by open ways withholds the relation

Reported by: the crossing-ring review (spar with codex).

Open outer ways share one graph, and `NestedRings` runs per role before any
inner exists. A valid mainland whose enclave hole holds an exclave, all
three rings meeting at one shared node, is withheld when the outers are
split into open ways: the exclave cycle sits inside the mainland cycle of
the same graph. Drawn as closed ways the same rings are never compared and
publish correctly, so coverage depends on where the mapper split a way.
Over-refusal, not a wrong answer. Closing it needs nesting judged across
roles (a containment forest with alternating outer and inner roles), not
per role.

## GEO-024 - Invalid admin ring topology is published under even-odd, not refused

Reported by: the crossing-ring review (spar with codex).

A self-crossing ring, overlapping outers of one relation, or a hole that
crosses its shell is published with a defined answer (even-odd parity per
ring, union of outers, owned holes subtracted; `docs/cli/commands.md`
states it), where libosmium refuses the area. Overlapping outers also rank
by each record's own area. Refusing instead is a policy change to the CLI
contract and needs, per the `geo/rings.rs` module doc: a containment
forest with alternating roles, cyclic edge order at shared nodes, seam
normalisation for touching holes, a periodic frame for seam contacts and a
subquadratic sweep, measured against the admin assembly phase. Maintainer's
call. Valid topology already answers correctly, except a hole whose every
vertex and edge midpoint lies on its shell, which no witness can place and
is not owned.

Scouted 2026-12-09 (`.plans/scout-geocode.md`), verified at `a920b973`:

- Filed by `28f9f565` (2026-11-20), which adjudicated against GEO-017 (a
  crossing check over assembled rings) because valid topology answers
  correctly without it, and wrote the even-odd semantics into
  `docs/cli/commands.md` (the ring paragraph of `build-geocode-index`)
  and the needed design into the `geo/rings.rs` module doc. Rewritten
  once by `3b534693` (the ownership residue). No transcript of the spar.
- libosmium: `basic_assembler.hpp` `create_rings` returns false on any
  segment intersection (`find_intersections`, a sorted pairwise loop,
  quadratic worst case) and also gives up past 100 split locations.
  traccar-geocoder skips any polygon S2 calls invalid
  (`build_index.cpp`). There is no osmium oracle for geocode, so verify
  cannot judge a refusal either way.
- Since filing, `bd2fd814` refuses collinear rings, `3b534693` refuses
  start-dependent frames, `03c6fdeb` gives crossing rings of one graph a
  deterministic verdict (`crossing_rings_get_one_verdict_in_any_member_order`
  pins it). ADR-0029's cover is stated over the even-odd predicate, so a
  refusal would not change the format, only which rings reach it.
- Cost anchor if ever built: planet admin assembly 2.13 to 2.18 s
  (invocation `870518a8`, bygg, 2026-12-08); `50a00440`'s disjointness
  witness alone took it from 1.17 to 2.29 s.
- Lateral: the verifier module doc `crates/verify/src/checks/geocode/admin.rs`
  still says the builder decides "by the first such midpoint of its walk,
  so member order picks the answer"; false since `03c6fdeb`.
- Lateral: `docs/cli/commands.md` does not mention the residue that a
  hole lying wholly on its shell is not owned.

Recommendation (2026-12-09): keep the even-odd contract and close as no
action. The contract is documented and the design for refusal is recorded
at `geo/rings.rs`, which meets rule 3; add the shell-hole residue to the
CLI text when closing.

## GEO-025 - Holes sharing an edge can both miss a point at roundoff scale

Reported by: the crossing-ring review (spar with codex).

Two closed inner rings that split one hole along a shared edge, wound the
same way, traverse that edge in opposite directions, and the reader's f64
ray intercept differs between the two directions. A point strictly inside
one hole, within about one ulp of the seam, can miss both, so the shell
matches. Within the tolerance contract but not exact; an exact or
direction-normalised edge intercept would close it.

Deferred to the next geocode format bump (spar, 2026-12-08). Anchoring the
intercept at the lower-latitude end makes the two traversals bit-identical,
but the crossing expression, rounding included, is the predicate format
10's binding admin cover is stated over (ADR-0029), so a format-10 producer
covering the old predicate could be answered by a different one; the change
needs a version bump. The difference lies inside the rounding every edge's
intercept already has, and holes simplified independently rarely keep a
shared seam bit-identical except at `--admin-tolerance 0`. When it lands,
`PreparedRing::new` (`builder/pass3_admin.rs`) must bound the rounded
intercept by evaluating `crossing_lon` at both endpoint latitudes: with the
anchor no longer the current vertex, the raw anchor longitude plus one
evaluation can miss the rounded high end (codex found a triangle where the
early-out then answers outside for an inside point). The reasons are
recorded at `geo::ray_crosses_ring_edge`.

## GEO-033 - Hole ownership scans the outer once per boundary witness

Reported by: the GEO-031 spar (codex), lateral.

`OuterFrame::owns` (`geo/rings.rs`) tries the hole's sorted vertices and
then midpoints until one is strictly inside or outside the outer, each try
an exact scan of the outer. A witness equal to an outer vertex or outer
edge midpoint now abstains from a hash set without a scan (answer
unchanged, for start-invariant outers), so a hole sharing a stretch of
nodes with its outer is linear. What remains: a hole lying along an outer
edge at points that are neither (the two sides subdivided differently)
still costs one scan per such witness, quadratic in that stretch.
Ownership cannot refuse past a cap as `outside` does without changing
which holes are owned. Not measured; no planet profile shows it.
