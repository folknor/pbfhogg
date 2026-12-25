//! Ring assembly from member ways, by node topology.
//!
//! Members are joined by node ID, never by coordinate: two distinct nodes at
//! one coordinate are two vertices. Every member contributes the edges
//! between its consecutive distinct node IDs. A closed member (first ID equal
//! to last) is its own graph, so an explicitly authored ring never pairs with
//! another member; all open members share one graph.
//!
//! Each graph is cut into its biconnected components (blocks):
//!
//! - a block of one edge is a bridge, on no ring, and is dropped, as an
//!   unclosed chain always was;
//! - a block in which every vertex has degree two is a simple cycle, and is
//!   exactly one ring whatever order the members came in;
//! - any other block (a theta, several paths between two nodes, a branching
//!   even block) has no unique ring decomposition, and the input is refused.
//!
//! A ring that touches itself only at a node is therefore split at that node
//! into its lobes. The rest is refused rather than guessed: a repeated
//! segment (a retrace or spike), a ring that revisits a coordinate through
//! distinct nodes, a ring whose points all lie on one line (fewer than three
//! distinct points among them), both judged in the frame containment uses,
//! where a ring that unwraps across the antimeridian has `+180` and `-180`
//! as one point, and two
//! rings of one connected graph whose interiors are not provably disjoint
//! (splitting a nested lobe off its walk would turn the walk's even-odd hole
//! into an area of its own). Disjointness is judged by edge-midpoint
//! witnesses in an order fixed by coordinates and node IDs, so for rings
//! with a start-invariant frame neither member order nor walk start can
//! change it; two rings that cross get the verdict of their first strict
//! witness, and a ring meeting another at many edge midpoints through
//! distinct nodes is refused (see `outside`).
//!
//! Geometric validity beyond that is not checked: rings that cross, or touch
//! other than at a shared node, are returned as walked, and rings of
//! different graphs (separate closed members) are never compared. That is a
//! policy, not an oversight. For valid topology the published answer is
//! already right: each outer is its own polygon, holes subtract, and
//! neighbouring relations sharing edges are independent. What a crossing
//! changes is only the answer for invalid topology, which even-odd parity
//! still defines. Refusing it the way libosmium does would need more than a
//! segment-intersection pass: a containment forest with alternating roles
//! (an exclave inside an enclave inside a mainland is valid), the cyclic
//! order of incident edges at shared nodes (two rings sharing two nodes can
//! cross with every edge midpoint outside the other), seam normalisation
//! for touching holes, a periodic frame for seam contacts, and a sweep that
//! stays subquadratic on long rings.
//!
//! The work is linear in the member refs, apart from the pairwise
//! disjointness check between rings of one connected graph.

use rustc_hash::{FxHashMap, FxHashSet};

/// One member way: its node IDs and their coordinates, one per ref, in
/// source order. Coordinates are `(lat_e7, lon_e7)`.
#[derive(Debug, Clone, Copy)]
pub struct RingMember<'a> {
    /// Node IDs, one per ref.
    pub nodes: &'a [i64],
    /// `(lat_e7, lon_e7)` of each ref, the same length as `nodes`.
    pub coords: &'a [(i32, i32)],
}

/// Why [`assemble_rings`] refused its members. Every refusal is of the whole
/// input: no partial ring set is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingRefusal {
    /// `nodes` and `coords` of a member differ in length.
    MismatchedMember,
    /// A block that is not a simple cycle: its rings could be paired more
    /// than one way. A segment joined twice (a retrace, a spike, two
    /// members along one segment) inside a larger block lands here; a block
    /// of only the two copies is a [`RingRefusal::DegenerateRing`].
    AmbiguousJunction,
    /// A ring revisits a point through a distinct node.
    SelfTouchingRing,
    /// A ring's points all lie on one line (fewer than three distinct
    /// points included), so it has no even-odd interior.
    DegenerateRing,
    /// Two rings of one connected graph are not provably disjoint.
    NestedRings,
}

/// Assemble the closed rings of `members`.
///
/// Each ring is explicitly closed (its last vertex repeats its first), starts
/// at its earliest edge in source order (member index, then position within
/// the member) and runs in that edge's source direction; rings are returned
/// in the same order. The module documentation states which inputs are
/// refused.
///
/// Performance: each call allocates its own node graph and owned rings. That
/// per-relation allocation was weighed and left alone: the caller is the
/// geocode builder's admin pass, not a throughput path (export does no ring
/// assembly), and the old backtracking search whose worst cases did cost
/// something is already gone. Revisit only if a profile shows this here.
pub fn assemble_rings(members: &[RingMember<'_>]) -> Result<Vec<Ring>, RingRefusal> {
    let mut rings: Vec<KeyedRing> = Vec::new();
    let mut open = Vec::new();
    for (index, member) in members.iter().enumerate() {
        if member.nodes.len() != member.coords.len() {
            return Err(RingRefusal::MismatchedMember);
        }
        let closed = member.nodes.len() > 1 && member.nodes.first() == member.nodes.last();
        if closed {
            // The usual case: no coordinate repeats, so no node does, and
            // the member is one simple ring as written.
            if member.coords.windows(2).all(|w| w[0] != w[1])
                && check_coordinate_runs(member.coords).is_ok()
            {
                rings.push(((index, 0), member.coords.to_vec()));
                continue;
            }
            Graph::build(&[(index, *member)]).rings(&mut rings)?;
        } else {
            open.push((index, *member));
        }
    }
    Graph::build(&open).rings(&mut rings)?;
    rings.sort_by_key(|(key, _)| *key);
    Ok(rings.into_iter().map(|(_, ring)| ring).collect())
}

/// An explicitly closed ring of `(lat_e7, lon_e7)` vertices.
pub type Ring = Vec<(i32, i32)>;

/// A ring and its source-order key (member index, position).
type KeyedRing = ((usize, usize), Ring);

struct Edge {
    from: usize,
    to: usize,
    /// (member index, position of `from` in the member): source order.
    key: (usize, usize),
}

struct Graph {
    node_ids: Vec<i64>,
    coords: Vec<(i32, i32)>,
    edges: Vec<Edge>,
    /// Per vertex: (neighbour, edge index).
    adjacency: Vec<Vec<(usize, usize)>>,
}

impl Graph {
    /// Repeated segments are kept as parallel edges: the block rule refuses
    /// them (see [`RingRefusal::AmbiguousJunction`]).
    fn build(members: &[(usize, RingMember<'_>)]) -> Self {
        let refs: usize = members.iter().map(|(_, m)| m.nodes.len()).sum();
        let mut index_of: FxHashMap<i64, usize> =
            FxHashMap::with_capacity_and_hasher(refs, Default::default());
        let mut graph = Graph {
            node_ids: Vec::with_capacity(refs),
            coords: Vec::with_capacity(refs),
            edges: Vec::with_capacity(refs),
            adjacency: Vec::with_capacity(refs),
        };
        for &(member_index, member) in members {
            let mut previous: Option<usize> = None;
            for (position, (&id, &coord)) in member.nodes.iter().zip(member.coords).enumerate() {
                let vertex = *index_of.entry(id).or_insert_with(|| {
                    graph.node_ids.push(id);
                    graph.coords.push(coord);
                    graph.adjacency.push(Vec::new());
                    graph.node_ids.len() - 1
                });
                if let Some(from) = previous
                    && from != vertex
                {
                    let edge = graph.edges.len();
                    graph.edges.push(Edge {
                        from,
                        to: vertex,
                        key: (member_index, position - 1),
                    });
                    graph.adjacency[from].push((vertex, edge));
                    graph.adjacency[vertex].push((from, edge));
                }
                previous = Some(vertex);
            }
        }
        graph
    }

    /// Append this graph's rings, each with its source-order key.
    fn rings(&self, out: &mut Vec<KeyedRing>) -> Result<(), RingRefusal> {
        let mut scratch = WalkScratch {
            degree: vec![0; self.node_ids.len()],
            block_of: vec![usize::MAX; self.edges.len()],
        };
        let mut block_id = 0;
        // Rings per connected component, for the disjointness check.
        for component in self.blocks() {
            let mut walked: Vec<WalkedRing> = Vec::new();
            for block in component {
                if block.len() < 2 {
                    continue;
                }
                walked.push(self.walk(&block, block_id, &mut scratch)?);
                block_id += 1;
            }
            if walked.len() > 1 {
                for ring in &mut walked {
                    ring.node_set = ring.nodes.iter().copied().collect();
                }
            }
            for (i, a) in walked.iter().enumerate() {
                for b in &walked[i + 1..] {
                    if !outside(a, b) || !outside(b, a) {
                        return Err(RingRefusal::NestedRings);
                    }
                }
            }
            out.extend(walked.into_iter().map(|ring| (ring.key, ring.coords)));
        }
        Ok(())
    }

    /// Biconnected components as edge lists, grouped by connected component.
    /// Iterative Tarjan. The parent is skipped by edge index, not by vertex,
    /// so a parallel edge back to the parent is a back edge and puts both
    /// copies in one block.
    fn blocks(&self) -> Vec<Vec<Vec<usize>>> {
        let n = self.node_ids.len();
        let mut disc = vec![0_usize; n];
        let mut low = vec![0_usize; n];
        let mut time = 0_usize;
        let mut components = Vec::new();
        let mut edge_stack: Vec<usize> = Vec::new();
        // (vertex, edge it was entered by, next adjacency position)
        let mut frames: Vec<(usize, Option<usize>, usize)> = Vec::new();
        for root in 0..n {
            if disc[root] != 0 {
                continue;
            }
            time += 1;
            disc[root] = time;
            low[root] = time;
            frames.push((root, None, 0));
            let mut blocks = Vec::new();
            while let Some(frame) = frames.last_mut() {
                let (v, parent_edge, next) = *frame;
                if let Some(&(w, edge)) = self.adjacency[v].get(next) {
                    frame.2 += 1;
                    if Some(edge) == parent_edge {
                        continue;
                    }
                    if disc[w] == 0 {
                        edge_stack.push(edge);
                        time += 1;
                        disc[w] = time;
                        low[w] = time;
                        frames.push((w, Some(edge), 0));
                    } else if disc[w] < disc[v] {
                        edge_stack.push(edge);
                        low[v] = low[v].min(disc[w]);
                    }
                    continue;
                }
                frames.pop();
                let Some(&(u, _, _)) = frames.last() else {
                    continue;
                };
                low[u] = low[u].min(low[v]);
                if low[v] >= disc[u]
                    && let Some(entry) = parent_edge
                {
                    let mut block = Vec::new();
                    while let Some(edge) = edge_stack.pop() {
                        block.push(edge);
                        if edge == entry {
                            break;
                        }
                    }
                    blocks.push(block);
                }
            }
            if !blocks.is_empty() {
                components.push(blocks);
            }
        }
        components
    }

    /// Walk one block of two or more edges as a ring, from its earliest edge
    /// in source order and in that edge's direction.
    fn walk(
        &self,
        block: &[usize],
        block_id: usize,
        scratch: &mut WalkScratch,
    ) -> Result<WalkedRing, RingRefusal> {
        for &edge in block {
            scratch.block_of[edge] = block_id;
            scratch.degree[self.edges[edge].from] += 1;
            scratch.degree[self.edges[edge].to] += 1;
        }
        let branching = block.iter().any(|&edge| {
            scratch.degree[self.edges[edge].from] != 2 || scratch.degree[self.edges[edge].to] != 2
        });
        for &edge in block {
            scratch.degree[self.edges[edge].from] = 0;
            scratch.degree[self.edges[edge].to] = 0;
        }
        if branching {
            return Err(RingRefusal::AmbiguousJunction);
        }
        let mut current = block
            .iter()
            .copied()
            .min_by_key(|&edge| self.edges[edge].key)
            .ok_or(RingRefusal::DegenerateRing)?;
        let key = self.edges[current].key;
        let start = self.edges[current].from;
        let mut vertex = start;
        let mut nodes = Vec::with_capacity(block.len());
        let mut coords = Vec::with_capacity(block.len() + 1);
        for _ in 0..block.len() {
            nodes.push(self.node_ids[vertex]);
            coords.push(self.coords[vertex]);
            let edge = &self.edges[current];
            vertex = if edge.from == vertex {
                edge.to
            } else {
                edge.from
            };
            let Some(&(_, next)) = self.adjacency[vertex]
                .iter()
                .find(|&&(_, e)| e != current && scratch.block_of[e] == block_id)
            else {
                return Err(RingRefusal::AmbiguousJunction);
            };
            current = next;
        }
        if vertex != start {
            return Err(RingRefusal::AmbiguousJunction);
        }
        coords.push(self.coords[start]);
        check_coordinate_runs(&coords)?;
        Ok(WalkedRing {
            key,
            node_set: FxHashSet::default(),
            nodes,
            coords,
        })
    }
}

/// Per-graph buffers for [`Graph::walk`]: block degree per vertex (reset
/// after each block) and the block each edge was assigned to.
struct WalkScratch {
    degree: Vec<u32>,
    block_of: Vec<usize>,
}

struct WalkedRing {
    key: (usize, usize),
    /// Node ID of each open vertex, in walk order.
    nodes: Vec<i64>,
    /// `nodes` as a set, filled only when the ring shares a connected
    /// graph with another ring.
    node_set: FxHashSet<i64>,
    /// Explicitly closed: `coords[i]` is the coordinate of `nodes[i]`.
    coords: Vec<(i32, i32)>,
}

/// A closed ring must visit each point in one cyclic run: distinct nodes at
/// one point are allowed only next to each other. Its points must not all
/// lie on one line, which also covers fewer than three distinct points.
///
/// Points are judged in the frame containment tests the ring in
/// ([`frame`]), not as raw coordinates: when the ring unwraps, `+180` and
/// `-180` (or any longitudes a whole turn apart) spelling one lifted point
/// are one point, and collinearity is that of the lifted walk.
///
/// The collinearity rule is what makes an accepted ring have an even-odd
/// interior. The interior is empty exactly when the walk covers every
/// segment an even number of times. A walk not on one line turns somewhere,
/// a turn needs a vertex, and making both turning rays even needs a second,
/// non-adjacent visit to that point, which the run rule refuses. So among
/// rings passing the run rule, an empty interior is a collinear one, and
/// that is refused rather than published as an area that answers nothing.
/// (Floating-point containment can still toggle along an exact E7 line, as
/// it can on any boundary; that is not an interior.)
fn check_coordinate_runs(closed: &[(i32, i32)]) -> Result<(), RingRefusal> {
    let unwraps = closed
        .windows(2)
        .any(|w| (i64::from(w[1].1) - i64::from(w[0].1)).abs() > HALF_TURN_E7)
        || match (closed.first(), closed.last()) {
            (Some(a), Some(b)) => (i64::from(b.1) - i64::from(a.1)).abs() > HALF_TURN_E7,
            _ => false,
        };
    // A ring that does not unwrap is its own frame: read it raw, with no
    // allocation, as the usual closed-member fast path does.
    if unwraps {
        let (lifted, _) = frame(closed);
        check_points(lifted.len(), |i| lifted[i])
    } else {
        check_points(closed.len(), |i| {
            (i64::from(closed[i].1), i64::from(closed[i].0))
        })
    }
}

/// [`check_coordinate_runs`] over the closed walk `at(0..len)` in frame
/// `(x, y)`. The last point is dropped for the run rule (it is the first
/// raw coordinate), but kept for collinearity: when the lift does not close
/// it is a real vertex the predicate joins back to the first by a chord.
fn check_points(len: usize, at: impl Fn(usize) -> (i64, i64)) -> Result<(), RingRefusal> {
    let n = len.saturating_sub(1);
    // Rotate to begin a run, so no run wraps the end of the slice.
    let Some(first_break) = (0..n).find(|&i| at(i) != at((i + n - 1) % n)) else {
        return Err(RingRefusal::DegenerateRing);
    };
    let mut seen: FxHashSet<(i64, i64)> =
        FxHashSet::with_capacity_and_hasher(n, Default::default());
    let mut previous: Option<(i64, i64)> = None;
    for offset in 0..n {
        let point = at((first_break + offset) % n);
        if previous == Some(point) {
            continue;
        }
        if !seen.insert(point) {
            return Err(RingRefusal::SelfTouchingRing);
        }
        previous = Some(point);
    }
    if points_are_collinear(len, &at) {
        return Err(RingRefusal::DegenerateRing);
    }
    Ok(())
}

/// Whether every point of `at(0..len)` lies on one line, exactly.
fn points_are_collinear(len: usize, at: &impl Fn(usize) -> (i64, i64)) -> bool {
    if len == 0 {
        return true;
    }
    let first = at(0);
    let Some(second) = (0..len).map(at).find(|&p| p != first) else {
        return true;
    };
    let (dx, dy) = (
        i128::from(second.0 - first.0),
        i128::from(second.1 - first.1),
    );
    (0..len)
        .map(at)
        .all(|(x, y)| dx * i128::from(y - first.1) == dy * i128::from(x - first.0))
}

/// Whether the closed `(lat_e7, lon_e7)` ring lies on one line in its
/// containment frame, so it has no even-odd interior. Simplification can
/// flatten a ring that had one; the geocode builder stores the unsimplified
/// ring then.
#[cfg(feature = "geocode-builder")]
pub(crate) fn ring_is_collinear(len: usize, at: impl Fn(usize) -> (i32, i32)) -> bool {
    let lon = |i: usize| i64::from(at(i).1);
    let unwraps = len > 1 && (0..len).any(|i| (lon((i + 1) % len) - lon(i)).abs() > HALF_TURN_E7);
    if unwraps {
        let closed: Vec<(i32, i32)> = (0..len).map(&at).collect();
        let (lifted, _) = frame(&closed);
        return points_are_collinear(lifted.len(), &|i| lifted[i]);
    }
    points_are_collinear(len, &|i| {
        let (lat, lon) = at(i);
        (i64::from(lon), i64::from(lat))
    })
}

const HALF_TURN_E7: i64 = 1_800_000_000;
const FULL_TURN_E7: i64 = 3_600_000_000;

/// The ring in the planar frame the antimeridian-aware predicate uses, as
/// `(lon, lat)` in E7: as given, or with longitudes unwrapped when any edge
/// (closing edge included) spans more than half a turn. The flag says the
/// predicate retries a point a full turn either way.
fn frame(ring: &[(i32, i32)]) -> (Vec<(i64, i64)>, bool) {
    let raw: Vec<(i64, i64)> = ring
        .iter()
        .map(|&(lat, lon)| (i64::from(lon), i64::from(lat)))
        .collect();
    let crosses = raw
        .windows(2)
        .any(|w| (w[1].0 - w[0].0).abs() > HALF_TURN_E7)
        || match (raw.first(), raw.last()) {
            (Some(a), Some(b)) => (b.0 - a.0).abs() > HALF_TURN_E7,
            _ => false,
        };
    if !crosses {
        return (raw, false);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut previous: Option<i64> = None;
    for (lon, lat) in raw {
        let adjusted = match previous {
            Some(p) => lift_near(lon, p),
            None => lon,
        };
        out.push((adjusted, lat));
        previous = Some(adjusted);
    }
    (out, true)
}

/// `lon` shifted by whole turns to within half a turn of `previous`: the
/// result of shifting it a turn at a time while it lies more than half a turn
/// above `previous`, then while it lies more than half a turn below, computed
/// in one step. Integer arithmetic makes the one step exact, so the frame is
/// the turn-at-a-time frame, but a ring winding round a pole costs time
/// linear in its length rather than in its winding. Exactly half a turn
/// either way is left as is, as the loops left it.
fn lift_near(lon: i64, previous: i64) -> i64 {
    // Whole turns needed to bring a positive excess within the half turn.
    let turns = |excess: i64| (excess + FULL_TURN_E7 - 1) / FULL_TURN_E7;
    let d = lon - previous;
    if d > HALF_TURN_E7 {
        lon - FULL_TURN_E7 * turns(d - HALF_TURN_E7)
    } else if d < -HALF_TURN_E7 {
        lon + FULL_TURN_E7 * turns(-HALF_TURN_E7 - d)
    } else {
        lon
    }
}

#[derive(PartialEq, Eq)]
enum Side {
    Inside,
    Outside,
    Boundary,
}

/// Exact even-odd classification of a point, in doubled E7 coordinates,
/// against a ring in doubled E7 coordinates.
fn classify(px: i64, py: i64, ring: &[(i64, i64)]) -> Side {
    let n = ring.len();
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = ring[j];
        let (bx, by) = ring[i];
        j = i;
        let cross =
            i128::from(bx - ax) * i128::from(py - ay) - i128::from(by - ay) * i128::from(px - ax);
        if cross == 0
            && px >= ax.min(bx)
            && px <= ax.max(bx)
            && py >= ay.min(by)
            && py <= ay.max(by)
        {
            return Side::Boundary;
        }
        if (ay > py) != (by > py) {
            // px < x-intercept, sign-corrected for the edge direction.
            let left = i128::from(px - ax) * i128::from(by - ay);
            let right = i128::from(bx - ax) * i128::from(py - ay);
            if (by > ay && left < right) || (by < ay && left > right) {
                inside = !inside;
            }
        }
    }
    if inside { Side::Inside } else { Side::Outside }
}

/// True when `a` is provably outside `b`, judged by witnesses: the midpoints
/// of `a`'s edges with neither node a node of `b`, in doubled E7 with the
/// seam spelled +180, sorted by (latitude, longitude) and deduplicated, so
/// the order depends on the rings' coordinates and node IDs alone, never on
/// member order or where a walk starts. A witness on `b`'s boundary
/// abstains; the first strict one decides, strictly outside being the proof.
/// No strict witness is no proof. Two rings that share only cut vertices
/// have each boundary, minus those vertices, on one side of the other, so
/// every strict witness agrees; two rings that cross get the answer of the
/// first.
///
/// Each abstention costs a scan of `b`, so a pair whose first
/// `tunables::RING_DISJOINTNESS_MAX_BOUNDARY_WITNESSES + 1` distinct
/// witnesses in that order are all on the boundary is taken as unproven and
/// refused, rather than scanned once per contact.
///
/// The answer is a property of the two rings as point sets only for rings
/// whose frame is start-invariant (`frame_is_start_invariant`); the geocode
/// builder withholds the others after assembly anyway.
fn outside(a: &WalkedRing, b: &WalkedRing) -> bool {
    let b_frame = OuterFrame::new(&b.coords);
    let ids = &a.nodes;
    let mut witnesses: Vec<(i64, i64)> = a
        .coords
        .windows(2)
        .enumerate()
        .filter(|&(i, _)| {
            !b.node_set.contains(&ids[i]) && !b.node_set.contains(&ids[(i + 1) % ids.len()])
        })
        .map(|(_, w)| doubled_midpoint(w[0], w[1]))
        .collect();
    witnesses.sort_unstable();
    witnesses.dedup();
    let mut abstained = 0;
    for &(py, px) in &witnesses {
        match b_frame.side(px, py) {
            Side::Inside => return false,
            Side::Outside => return true,
            Side::Boundary => {
                abstained += 1;
                if abstained > crate::tunables::RING_DISJOINTNESS_MAX_BOUNDARY_WITNESSES {
                    return false;
                }
            }
        }
    }
    false
}

/// A doubled E7 longitude folded into the seam-spelled-+180 domain
/// `(-2 * 180, 2 * 180]`.
fn canonical_doubled_lon(x: i64) -> i64 {
    let seam = 2 * HALF_TURN_E7;
    let folded = (x + seam).rem_euclid(2 * FULL_TURN_E7) - seam;
    if folded == -seam { seam } else { folded }
}

/// The midpoint of the edge from `a` to `b` (closed-ring `(lat_e7, lon_e7)`
/// vertices) as doubled E7 `(lat, lon)`, the edge lifted across the seam as
/// the antimeridian-aware frame lifts it and the longitude folded back to
/// the domain a query carries.
fn doubled_midpoint(a: (i32, i32), b: (i32, i32)) -> (i64, i64) {
    let x = 2 * i64::from(a.1) + lifted_delta(i64::from(a.1), i64::from(b.1));
    (i64::from(a.0) + i64::from(b.0), canonical_doubled_lon(x))
}

/// Longitude change along the edge from `a` to `b` (E7): the raw difference,
/// or that difference a turn the other way when it spans more than half a
/// turn, as the antimeridian-aware frame lifts it. Antisymmetric in `a` and
/// `b`. An exact half turn comes back as is, and is ambiguous: which way
/// round it runs depends on how the vertex before it was lifted.
fn lifted_delta(a: i64, b: i64) -> i64 {
    let d = b - a;
    if d > HALF_TURN_E7 {
        d - FULL_TURN_E7
    } else if d < -HALF_TURN_E7 {
        d + FULL_TURN_E7
    } else {
        d
    }
}

/// Whether the antimeridian-aware point-in-ring answer for `ring` (closed,
/// `(lat_e7, lon_e7)`) is a property of the ring as a cyclic sequence, so
/// that the vertex it starts at, which follows member order, cannot change
/// it. True for a ring no edge of which spans a half turn or more (closing
/// edge included): the frame is the ring as given. Otherwise the ring is
/// lifted from its first vertex, and the answer is start-invariant when
///
/// - no edge spans exactly a half turn, so every lifted step is unique and
///   the lift of any rotation is the same path shifted by whole turns;
/// - the lift closes (zero net winding), so the planar ring is the whole
///   boundary and no closing chord at the start vertex's latitude, which
///   a ring winding round a pole has, enters the test;
/// - the lift spans less than a full turn of longitude, so it lies within a
///   turn and a half of zero, the point and its two retries a turn either
///   way meet every image of the lift, and their union is the same set for
///   every rotation.
///
/// The test is sufficient, not necessary: any ring with an exact half-turn
/// edge fails it, also one the f64 frame would keep as given in every
/// rotation (its raw edges compare at about 180 degrees, so whether f64
/// calls it crossing is decided by conversion rounding, not by the data).
/// The geocode builder withholds the relation of a ring that fails.
#[cfg(feature = "geocode-builder")]
pub(crate) fn frame_is_start_invariant(ring: &[(i32, i32)]) -> bool {
    let n = ring.len();
    if n < 2 {
        return true;
    }
    let lon = |i: usize| i64::from(ring[i % n].1);
    if (0..n).all(|i| (lon(i + 1) - lon(i)).abs() < HALF_TURN_E7) {
        return true;
    }
    let (mut at, mut lo, mut hi) = (0_i64, 0_i64, 0_i64);
    for i in 0..n {
        let d = lifted_delta(lon(i), lon(i + 1));
        if d.abs() == HALF_TURN_E7 {
            return false;
        }
        at += d;
        lo = lo.min(at);
        hi = hi.max(at);
    }
    at == 0 && hi - lo < FULL_TURN_E7
}

/// Twice the signed shoelace area of the closed `(lat_e7, lon_e7)` ring, in
/// square E7, exactly, taken over its lift relative to the first vertex:
/// each step's longitude change is [`lifted_delta`], so a ring across the
/// antimeridian is measured unwrapped and a ring that does not cross it is
/// measured as given. For a ring [`frame_is_start_invariant`] accepts, the
/// lift of every rotation is the same closed path translated, so the exact
/// result is the same for every rotation, and only its sign follows the
/// direction.
#[cfg(feature = "geocode-builder")]
pub(crate) fn lifted_doubled_area(ring: &[(i32, i32)]) -> i128 {
    let Some(&(first_lat, first_lon)) = ring.first() else {
        return 0;
    };
    let mut raw_lon = i64::from(first_lon);
    let (mut x, mut y) = (0_i64, 0_i64);
    let mut doubled = 0_i128;
    // The ring is closed, so the last step returns to the first vertex.
    for &(lat, lon) in &ring[1..] {
        let lon = i64::from(lon);
        let next_x = x + lifted_delta(raw_lon, lon);
        let next_y = i64::from(lat) - i64::from(first_lat);
        doubled += i128::from(x) * i128::from(next_y) - i128::from(next_x) * i128::from(y);
        (raw_lon, x, y) = (lon, next_x, next_y);
    }
    doubled
}

/// A ring prepared for exact side tests ([`OuterFrame::owns`], and the
/// disjointness check in assembly): its antimeridian-aware frame in doubled
/// E7 `(lon, lat)`, built once per ring.
pub(crate) struct OuterFrame {
    doubled: Vec<(i64, i64)>,
    wraps: bool,
    /// Whether the ring passed [`frame_is_start_invariant`], which the
    /// boundary-point shortcut in [`OuterFrame::owns`] rests on.
    #[cfg(feature = "geocode-builder")]
    start_invariant: bool,
    /// Built on the first [`OuterFrame::owns`] call: `None` for a ring that
    /// is not start-invariant, otherwise its points known to lie on its
    /// boundary ([`OuterFrame::boundary_points`]).
    #[cfg(feature = "geocode-builder")]
    boundary: std::cell::OnceCell<Option<FxHashSet<(i64, i64)>>>,
}

impl OuterFrame {
    /// `ring` is closed `(lat_e7, lon_e7)`, as [`assemble_rings`] returns it.
    pub(crate) fn new(ring: &[(i32, i32)]) -> Self {
        let (frame, wraps) = frame(ring);
        Self {
            doubled: frame.iter().map(|&(x, y)| (2 * x, 2 * y)).collect(),
            wraps,
            #[cfg(feature = "geocode-builder")]
            start_invariant: frame_is_start_invariant(ring),
            #[cfg(feature = "geocode-builder")]
            boundary: std::cell::OnceCell::new(),
        }
    }

    /// Every vertex of the ring and every edge midpoint, as doubled
    /// `(lat, lon)` with the seam spelled +180: the form [`OuterFrame::owns`]
    /// gives its witnesses. Each lies on a framed edge, so [`Self::side`]
    /// calls it `Boundary` unless another image of it is strictly inside.
    /// For a start-invariant ring none can be: the lift spans less than a
    /// full turn, so an image a turn away falls outside its longitude range,
    /// and a ring that does not wrap meets a seam point's other spelling
    /// only at the extreme of its range. A witness in this set therefore
    /// abstains without a scan, and the answer is the one the scan gives.
    #[cfg(feature = "geocode-builder")]
    fn boundary_points(&self) -> Option<&FxHashSet<(i64, i64)>> {
        self.boundary
            .get_or_init(|| {
                if !self.start_invariant {
                    return None;
                }
                let mut set =
                    FxHashSet::with_capacity_and_hasher(2 * self.doubled.len(), Default::default());
                for &(x, y) in &self.doubled {
                    set.insert((y, canonical_doubled_lon(x)));
                }
                // Doubled coordinates are even, so the halved sums are exact.
                for w in self.doubled.windows(2) {
                    let (x, y) = ((w[0].0 + w[1].0) / 2, (w[0].1 + w[1].1) / 2);
                    set.insert((y, canonical_doubled_lon(x)));
                }
                Some(set)
            })
            .as_ref()
    }

    /// Exact side of one doubled point: strictly inside if any image a turn
    /// either way is strictly inside (the predicate is the union of the
    /// images), on the boundary if none is inside and some image is on it,
    /// otherwise outside. A ring that does not wrap meets only the point
    /// itself, and at the seam its other spelling.
    fn side(&self, px: i64, py: i64) -> Side {
        let seam = 2 * HALF_TURN_E7;
        let images: &[i64] = if self.wraps {
            &[0, 2 * FULL_TURN_E7, -2 * FULL_TURN_E7]
        } else if px == seam {
            &[0, -2 * FULL_TURN_E7]
        } else if px == -seam {
            &[0, 2 * FULL_TURN_E7]
        } else {
            &[0]
        };
        let mut boundary = false;
        for &shift in images {
            match classify(px + shift, py, &self.doubled) {
                Side::Inside => return Side::Inside,
                Side::Boundary => boundary = true,
                Side::Outside => {}
            }
        }
        if boundary {
            Side::Boundary
        } else {
            Side::Outside
        }
    }

    /// Whether this outer owns `hole` (closed `(lat_e7, lon_e7)`): decided by
    /// one witness point of the hole's trace, exactly classified. Witnesses
    /// are tried in an order fixed by their coordinates alone, the hole's
    /// distinct vertices and then its edge midpoints, each sorted by
    /// (latitude, longitude) with the seam spelled +180; the first that is
    /// strictly inside or strictly outside decides. A witness on the outer's
    /// boundary (a node the rings share, or a vertex lying on an outer edge)
    /// abstains. The answer therefore does not depend on where the hole's
    /// walk starts or which way it runs.
    ///
    /// For a hole whose trace stays on one side of the outer apart from
    /// contacts, every strict witness gives the same answer, so the first is
    /// right. One whose every vertex and midpoint is on the outer has no
    /// witness and is not owned; one that crosses the outer gets the answer
    /// of its first witness. The CLI contract promises neither case.
    ///
    /// A witness that is a vertex or edge midpoint of the outer abstains
    /// without a scan ([`Self::boundary_points`]), so a hole sharing a long
    /// stretch of nodes with its outer costs one scan per strict witness
    /// tried, not one per contact. A hole lying along an outer edge at
    /// points that are neither still costs a scan per such witness.
    #[cfg(feature = "geocode-builder")]
    pub(crate) fn owns(&self, hole: &[(i32, i32)]) -> bool {
        let mut vertices: Vec<(i64, i64)> = hole
            .iter()
            .map(|&(lat, lon)| {
                (
                    2 * i64::from(lat),
                    canonical_doubled_lon(2 * i64::from(lon)),
                )
            })
            .collect();
        if let Some(decided) = self.first_strict(&mut vertices) {
            return decided;
        }
        let mut midpoints: Vec<(i64, i64)> = hole
            .windows(2)
            .map(|w| doubled_midpoint(w[0], w[1]))
            .collect();
        self.first_strict(&mut midpoints).unwrap_or(false)
    }

    /// The answer of the first strict witness among `points` (doubled
    /// `(lat, lon)`) in sorted order.
    #[cfg(feature = "geocode-builder")]
    fn first_strict(&self, points: &mut Vec<(i64, i64)>) -> Option<bool> {
        points.sort_unstable();
        points.dedup();
        let boundary = self.boundary_points();
        points.iter().find_map(|&(py, px)| {
            if boundary.is_some_and(|set| set.contains(&(py, px))) {
                return None;
            }
            self.strict_answer(px, py)
        })
    }

    #[cfg(feature = "geocode-builder")]
    fn strict_answer(&self, px: i64, py: i64) -> Option<bool> {
        match self.side(px, py) {
            Side::Inside => Some(true),
            Side::Outside => Some(false),
            Side::Boundary => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Ring, RingMember, RingRefusal, assemble_rings};

    /// `(lon, lat)` whole degrees to a closed `(lat_e7, lon_e7)` ring.
    #[cfg(feature = "geocode-builder")]
    fn closed(lonlat: &[(i32, i32)]) -> Vec<(i32, i32)> {
        let mut ring: Vec<(i32, i32)> = lonlat
            .iter()
            .map(|&(lon, lat)| (lat * 10_000_000, lon * 10_000_000))
            .collect();
        ring.push(ring[0]);
        ring
    }

    /// Which framings have a start-independent answer: plain rings and
    /// rings crossing the seam do; a ring winding a pole, a ring whose lift
    /// spans a full turn without winding, and a crossing ring with an edge of
    /// exactly half a turn do not, in every rotation.
    #[cfg(feature = "geocode-builder")]
    #[test]
    fn start_invariant_frames() {
        use super::frame_is_start_invariant as ok;
        assert!(ok(&closed(&[(0, 0), (10, 0), (10, 10)])));
        assert!(ok(&closed(&[(175, 0), (-175, 0), (-175, 5), (175, 5)])));
        // A plain ring with a half-turn edge and no seam crossing.
        assert!(!ok(&closed(&[(-90, 0), (90, 0), (90, 10)])));
        let winding = [(0, 80), (120, 81), (-120, 80)];
        // A narrow band lifted from 0 to 600 degrees and back.
        let wide: Vec<(i32, i32)> = (0..6)
            .map(|k| (k * 120, k * 10))
            .chain((0..6).rev().map(|k| (k * 120, k * 10 + 2)))
            .map(|(lon, lat)| (((lon + 180) % 360) - 180, lat))
            .collect();
        let half = [(170, 0), (-10, 0), (-10, 5), (-170, 5)];
        for shape in [&winding[..], &wide[..], &half[..]] {
            for k in 0..shape.len() {
                let rotated: Vec<_> = shape[k..].iter().chain(&shape[..k]).copied().collect();
                assert!(!ok(&closed(&rotated)), "{rotated:?}");
            }
        }
    }

    type Member = (Vec<i64>, Vec<(i32, i32)>);

    /// Members as (node IDs, coordinates) pairs.
    fn run(members: &[Member]) -> Result<Vec<Ring>, RingRefusal> {
        let members: Vec<RingMember<'_>> = members
            .iter()
            .map(|(nodes, coords)| RingMember { nodes, coords })
            .collect();
        assemble_rings(&members)
    }

    /// A member through the named nodes of `at`.
    fn way(ids: &[i64], at: impl Fn(i64) -> (i32, i32)) -> Member {
        (ids.to_vec(), ids.iter().map(|&id| at(id)).collect())
    }

    /// A square `[0, 10] x [0, 10]` with named corners and midpoints, as
    /// `(lat, lon)`: 1 (0,0), 2 (0,10), 3 (10,10), 4 (10,0), 5 (5,10),
    /// 6 (5,0); other IDs as the tests place them.
    fn grid(id: i64) -> (i32, i32) {
        match id {
            1 => (0, 0),
            2 => (0, 10),
            3 => (10, 10),
            4 => (10, 0),
            5 => (5, 10),
            6 => (5, 0),
            _ => (
                i32::try_from(id / 100).unwrap(),
                i32::try_from(id % 100).unwrap(),
            ),
        }
    }

    #[test]
    fn split_members_close_one_ring_from_the_earliest_edge() {
        let rings = run(&[
            way(&[1, 2], grid),
            way(&[3, 2], grid),
            way(&[3, 4, 1], grid),
        ])
        .unwrap();
        assert_eq!(
            rings,
            vec![vec![(0, 0), (0, 10), (10, 10), (10, 0), (0, 0)]]
        );
    }

    #[test]
    fn an_open_chain_is_no_ring_and_nothing_is_nothing() {
        assert_eq!(
            run(&[way(&[1, 2], grid), way(&[2, 3], grid)]),
            Ok(Vec::new())
        );
        assert_eq!(run(&[]), Ok(Vec::new()));
    }

    /// Four ways between the same two nodes pair more than one way; the
    /// answer must not depend on which pairing the member order suggests.
    #[test]
    fn several_paths_between_two_nodes_are_refused_in_any_order() {
        let mut ways = vec![
            way(&[1, 102, 2], grid),
            way(&[1, 304, 2], grid),
            way(&[1, 506, 2], grid),
            way(&[1, 708, 2], grid),
        ];
        for _ in 0..4 {
            assert_eq!(run(&ways), Err(RingRefusal::AmbiguousJunction));
            ways.rotate_left(1);
        }
        // A theta is refused too.
        assert_eq!(
            run(&[
                way(&[1, 2], grid),
                way(&[2, 3, 4, 1], grid),
                way(&[2, 4], grid)
            ]),
            Err(RingRefusal::AmbiguousJunction)
        );
    }

    /// A leaf and many loops at its end node, beside a disconnected closed
    /// ring: every loop and the ring are kept, the leaf is dropped.
    #[test]
    fn a_leaf_beside_loops_keeps_every_ring() {
        let mut ways = vec![way(&[9_999, 1], grid)];
        for k in 1..=20 {
            ways.push(way(&[1, 100 * k + 1, 100 * k + 2, 1], grid));
        }
        ways.push(way(&[5_050, 5_060, 6_060, 5_050], grid));
        let rings = run(&ways).unwrap();
        assert_eq!(rings.len(), 21);
        assert_eq!(rings[20], vec![(50, 50), (50, 60), (60, 60), (50, 50)]);
    }

    /// A self-closed member met by a chain at one node is its own ring, not
    /// a lobe of a figure-eight through the chain.
    #[test]
    fn a_loop_met_mid_chain_is_its_own_ring() {
        // Chain round the square through 5; a loop at 5 outside the square.
        let rings = run(&[
            way(&[1, 2, 5], grid),
            way(&[1_520, 1_525, 1_020, 5], grid),
            way(&[5, 1_520], grid),
            way(&[5, 3, 4, 1], grid),
        ])
        .unwrap();
        // The loop's open ways meet the chain only at 5, a cut vertex.
        assert_eq!(rings.len(), 2);
        let rings = run(&[
            way(&[1, 2, 5, 3, 4, 1], grid),
            way(&[5, 1_520, 1_525, 5], grid),
        ])
        .unwrap();
        assert_eq!(
            rings,
            vec![
                vec![(0, 0), (0, 10), (5, 10), (10, 10), (10, 0), (0, 0)],
                vec![(5, 10), (15, 20), (15, 25), (5, 10)],
            ]
        );
    }

    /// Two triangles touching at one node, drawn by open ways, are two
    /// rings, not one figure-eight.
    #[test]
    fn touching_rings_split_at_their_shared_node() {
        let at = |id: i64| match id {
            1 => (0, 0),
            2 => (10, 0),
            3 => (5, 5),
            4 => (10, 10),
            5 => (0, 10),
            _ => unreachable!(),
        };
        let rings = run(&[
            way(&[1, 2], at),
            way(&[2, 3], at),
            way(&[3, 4], at),
            way(&[4, 5], at),
            way(&[5, 3], at),
            way(&[3, 1], at),
        ])
        .unwrap();
        assert_eq!(
            rings,
            vec![
                vec![(0, 0), (10, 0), (5, 5), (0, 0)],
                vec![(5, 5), (10, 10), (0, 10), (5, 5)],
            ]
        );
    }

    #[test]
    fn a_retrace_is_refused() {
        assert_eq!(
            run(&[way(&[1, 2, 1], grid)]),
            Err(RingRefusal::DegenerateRing)
        );
        assert_eq!(
            run(&[way(&[1, 2], grid), way(&[2, 1], grid)]),
            Err(RingRefusal::DegenerateRing)
        );
        assert_eq!(
            run(&[way(&[1, 2, 3, 1, 2, 3, 1], grid)]),
            Err(RingRefusal::AmbiguousJunction)
        );
        assert_eq!(
            run(&[way(&[1, 2, 3], grid), way(&[3, 2, 1], grid)]),
            Err(RingRefusal::DegenerateRing)
        );
        // A spike on an otherwise simple ring: its two copies are a block
        // of their own at the cut vertex.
        assert_eq!(
            run(&[way(&[1, 2, 3, 708, 3, 4, 1], grid)]),
            Err(RingRefusal::DegenerateRing)
        );
    }

    /// Two distinct nodes at one coordinate do not close a ring.
    #[test]
    fn an_equal_coordinate_on_a_distinct_node_does_not_close() {
        let at = |id: i64| if id == 7 { grid(1) } else { grid(id) };
        assert_eq!(
            run(&[way(&[1, 2, 3], grid), way(&[3, 4, 7], at)]),
            Ok(Vec::new())
        );
    }

    /// One ring through two nodes at one point is a figure-eight whose
    /// lobes cancel in the area: refused.
    #[test]
    fn a_ring_revisiting_a_coordinate_is_refused() {
        let at = |id: i64| match id {
            1 | 4 => (0, 0),
            2 => (10, 10),
            3 => (10, -10),
            5 => (-10, -10),
            6 => (-10, 10),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 4, 5, 6, 1], at)]),
            Err(RingRefusal::SelfTouchingRing)
        );
    }

    /// A ring on one line has no even-odd interior, horizontal or not, in
    /// the fast path for a closed member and in the graph path alike.
    #[test]
    fn a_collinear_ring_is_refused() {
        let flat = |id: i64| match id {
            1 => (0, 0),
            2 => (0, 10),
            3 => (0, 20),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 1], flat)]),
            Err(RingRefusal::DegenerateRing)
        );
        let diagonal = |id: i64| match id {
            1 => (0, 0),
            2 => (7, 14),
            3 => (3, 6),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 1], diagonal)]),
            Err(RingRefusal::DegenerateRing)
        );
        assert_eq!(
            run(&[way(&[1, 2], diagonal), way(&[2, 3, 1], diagonal)]),
            Err(RingRefusal::DegenerateRing)
        );
    }

    /// Collinearity is that of the containment frame. Raw points on one
    /// line that unwrap across the antimeridian enclose a triangle; and a
    /// ring that unwraps has `+180` and `-180` as one point, so a walk out
    /// to the seam and back through its other spelling retraces itself.
    #[test]
    fn rings_are_judged_in_the_containment_frame() {
        let e7 = |deg: i64| i32::try_from(deg * 10_000_000).unwrap_or(0);
        let unwrapped = move |id: i64| match id {
            1 => (e7(17), e7(170)),
            2 => (e7(-17), e7(-170)),
            3 => (-175_000_000, -1_750_000_000),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 1], unwrapped)]).map(|r| r.len()),
            Ok(1)
        );
        let seam = move |id: i64| match id {
            1 => (0, e7(179)),
            2 => (0, e7(180)),
            3 => (e7(1), e7(179)),
            4 => (0, e7(-180)),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 4, 1], seam)]),
            Err(RingRefusal::SelfTouchingRing)
        );
        // A ring that does not unwrap keeps the two spellings apart: its
        // frame is the raw rectangle, which has an interior.
        let band = move |id: i64| match id {
            1 => (0, e7(-180)),
            2 => (0, e7(-60)),
            3 => (0, e7(60)),
            4 => (0, e7(180)),
            5 => (e7(1), e7(180)),
            6 => (e7(1), e7(60)),
            7 => (e7(1), e7(-60)),
            8 => (e7(1), e7(-180)),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 4, 5, 6, 7, 8, 1], band)]).map(|r| r.len()),
            Ok(1)
        );
    }

    /// A closed way whose walk returns to one node splits into lobes when
    /// they are disjoint, and is refused when one lobe lies in the other
    /// (the walk's even-odd hole would become an area of its own).
    #[test]
    fn lobes_of_one_walk_must_be_disjoint() {
        let at = |id: i64| match id {
            1 => (5, 10),
            2 => (0, 10),
            3 => (0, 0),
            4 => (10, 0),
            5 => (10, 10),
            // Outside the square, right of 1.
            6 => (4, 14),
            7 => (6, 14),
            // Inside the square, left of 1.
            8 => (4, 8),
            9 => (6, 8),
            _ => unreachable!(),
        };
        let rings = run(&[way(&[1, 2, 3, 4, 5, 1, 6, 7, 1], at)]).unwrap();
        assert_eq!(rings.len(), 2);
        assert_eq!(
            run(&[way(&[1, 2, 3, 4, 5, 1, 8, 9, 1], at)]),
            Err(RingRefusal::NestedRings)
        );
    }

    /// A witness on the other ring's boundary is no proof of disjointness:
    /// the inner triangle's only usable edge touches the tip of a notch.
    #[test]
    fn a_witness_on_the_boundary_refuses() {
        // (lat, lon) of the (lon, lat) shape A (0,5), notch tip (7,5).
        let at = |id: i64| match id {
            1 => (5, 0),
            2 => (0, 0),
            3 => (0, 10),
            4 => (4, 10),
            5 => (5, 7),
            6 => (6, 10),
            7 => (10, 10),
            8 => (10, 0),
            9 => (4, 7),
            10 => (6, 7),
            _ => unreachable!(),
        };
        assert_eq!(
            run(&[way(&[1, 2, 3, 4, 5, 6, 7, 8, 1, 9, 10, 1], at)]),
            Err(RingRefusal::NestedRings)
        );
    }

    /// Every rotation of the member list, each also reversed member by
    /// member and in list order.
    fn member_orders(ways: &[Member]) -> Vec<Vec<Member>> {
        let mut out = Vec::new();
        for reversed in [false, true] {
            let mut base: Vec<Member> = ways.to_vec();
            if reversed {
                base.reverse();
                for (nodes, coords) in &mut base {
                    nodes.reverse();
                    coords.reverse();
                }
            }
            for _ in 0..base.len() {
                out.push(base.clone());
                base.rotate_left(1);
            }
        }
        out
    }

    /// Two rings sharing one node, where one ring's edge midpoint lies on
    /// a corner of the other, are accepted whatever order the members come
    /// in: the walk's start no longer picks the witness.
    #[test]
    fn a_boundary_witness_abstains_in_any_member_order() {
        // (lat, lon) of the (lon, lat) square (0,0)-(4,4) and a ring through
        // (0,4), (-1,1), (1,-1), (-3,-1), (-3,4).
        let at = |id: i64| match id {
            1 => (4, 0),
            2 => (0, 0),
            3 => (0, 4),
            4 => (4, 4),
            5 => (1, -1),
            6 => (-1, 1),
            7 => (-1, -3),
            8 => (4, -3),
            _ => unreachable!(),
        };
        let ways = [
            way(&[1, 2, 3], at),
            way(&[3, 4, 1], at),
            way(&[1, 5, 6, 7], at),
            way(&[7, 8, 1], at),
        ];
        for order in member_orders(&ways) {
            assert_eq!(run(&order).map(|rings| rings.len()), Ok(2), "{order:?}");
        }
    }

    /// Two crossing rectangles of one graph (joined by a bridge) get one
    /// verdict whatever order the members come in.
    #[test]
    fn crossing_rings_get_one_verdict_in_any_member_order() {
        let at = |id: i64| match id {
            11 => (0, 0),
            12 => (0, 10),
            13 => (10, 10),
            14 => (10, 0),
            21 => (2, 5),
            22 => (2, 15),
            23 => (8, 15),
            24 => (8, 5),
            _ => unreachable!(),
        };
        let ways = [
            way(&[11, 12, 13], at),
            way(&[13, 14, 11], at),
            way(&[21, 22, 23], at),
            way(&[23, 24, 21], at),
            way(&[13, 23], at),
        ];
        let verdicts: Vec<bool> = member_orders(&ways)
            .iter()
            .map(|order| run(order).is_ok())
            .collect();
        assert!(verdicts.iter().all(|&v| v == verdicts[0]), "{verdicts:?}");
    }

    /// Boundary witnesses abstain up to the cap, whatever the member order:
    /// a ring whose first `cap` witnesses lie on the other ring is still
    /// judged by the strict one after them, and one more boundary witness
    /// refuses the pair without a scan per contact.
    #[test]
    fn boundary_witnesses_abstain_up_to_the_cap() {
        let cap = i64::try_from(crate::tunables::RING_DISJOINTNESS_MAX_BOUNDARY_WITNESSES).unwrap();
        for order in member_orders(&sawtooth(cap)) {
            assert_eq!(run(&order).map(|rings| rings.len()), Ok(2), "{order:?}");
        }
        for order in member_orders(&sawtooth(cap + 1)) {
            assert_eq!(run(&order), Err(RingRefusal::NestedRings), "{order:?}");
        }
    }

    /// Two disjoint lobes of one graph, joined by a bridge, where `teeth`
    /// edge midpoints of the upper lobe touch tooth tips of the lower one
    /// through distinct nodes. Those midpoints sort before every other
    /// witness of the upper lobe.
    fn sawtooth(teeth: i64) -> Vec<Member> {
        // Upper lobe: a base along latitude 0 from lon 0 to 2 * teeth in
        // steps of 2, closed above. Lower lobe: a sawtooth below it whose
        // tips touch the base's segment midpoints (odd longitudes), joined
        // to the upper lobe by a bridge.
        let base: Vec<i64> = (0..=teeth).map(|k| 1000 + k).collect();
        let mut upper = base;
        upper.extend([3000, 3001, 1000]);
        let tooth_count = teeth;
        let at = move |id: i64| -> (i32, i32) {
            let v: (i64, i64) = match id {
                1000..2000 => (0, 2 * (id - 1000)),
                2000..3000 => (0, 2 * (id - 2000) + 1),
                3000 => (10, 2 * tooth_count),
                3001 => (10, 0),
                4000..5000 => (-1, 2 * (id - 4000) + 2),
                5000 => (-1, 0),
                6000 => (-10, 0),
                _ => unreachable!(),
            };
            (i32::try_from(v.0).unwrap(), i32::try_from(v.1).unwrap())
        };
        let lower_ring: Vec<i64> = {
            let mut ids = vec![5000];
            for k in 0..teeth {
                ids.extend([2000 + k, 4000 + k]);
            }
            ids.extend([6000, 5000]);
            ids
        };
        vec![
            way(&upper[..upper.len() - 2], at),
            way(&upper[upper.len() - 3..], at),
            way(&lower_ring[..3], at),
            way(&lower_ring[2..], at),
            way(&[3001, 6000], at),
        ]
    }

    /// One-step lifting matches the turn-at-a-time loops it replaced.
    #[test]
    fn lift_near_matches_the_turn_at_a_time_loops() {
        use super::{FULL_TURN_E7, HALF_TURN_E7, lift_near};
        let looped = |lon: i64, p: i64| {
            let mut adjusted = lon;
            while adjusted - p > HALF_TURN_E7 {
                adjusted -= FULL_TURN_E7;
            }
            while adjusted - p < -HALF_TURN_E7 {
                adjusted += FULL_TURN_E7;
            }
            adjusted
        };
        let lons = [
            -1_800_000_000,
            -1_799_999_999,
            -1,
            0,
            1,
            1_799_999_999,
            1_800_000_000,
        ];
        for &lon in &lons {
            for turns in -5_i64..=5 {
                for &offset in &[
                    0,
                    1,
                    -1,
                    HALF_TURN_E7,
                    -HALF_TURN_E7,
                    HALF_TURN_E7 + 1,
                    -HALF_TURN_E7 - 1,
                ] {
                    let p = lon + turns * FULL_TURN_E7 + offset;
                    assert_eq!(lift_near(lon, p), looped(lon, p), "{lon} {p}");
                }
            }
        }
    }

    #[test]
    fn mismatched_members_are_refused() {
        let nodes = [1, 2];
        let coords = [(0, 0)];
        assert_eq!(
            assemble_rings(&[RingMember {
                nodes: &nodes,
                coords: &coords
            }]),
            Err(RingRefusal::MismatchedMember)
        );
    }
}
