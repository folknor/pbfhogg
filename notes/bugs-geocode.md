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

## GEO-040 - A pass 1.5 comment points at a source file that does not exist

Reported by: the scouts of the geocode builder feature split (2026-12-25),
lateral; read from source.

The comment on the node ID ranges in `run_pass1_5`
(`geocode_index/builder/pass1_5.rs`) says "Pattern follows
`renumber_external/pass1.rs`". There is no such directory or file:
`renumber_external` is a function in `commands/renumber/`. Point the comment
at the code that now holds the pattern, or say the pattern in place.

## GEO-041 - An admin assembly comment records a host and an unmeasured expectation

Reported by: the scouts of the geocode builder feature split (2026-12-25),
lateral; read from source.

The comment above the parallel loop in `assemble_admin_polygons`
(`geocode_index/builder/admin.rs`) says the Europe phase took 50.6 s at a
given run and was "expected" to speed up about five times on a named host's
cores. The expectation was never a measurement, the figure has no commit
beside it, and the multiplier is written with a non-ASCII sign, against the
no-gremlins rule. Reword to what the loop does and why its output order is
stable, with no timing or host.
