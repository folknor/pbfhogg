//! `check` command coverage.
//!
//! The checks of `pbfhogg::inspect` live behind the `inspect` feature, so `crates/lib/tests/all.rs`
//! mounts this module only with that feature on.

use crate::common::{TestMember, TestNode, TestRelation, TestWay, write_test_pbf_sorted};
use pbfhogg::MemberId;

/// Build a node-only sorted fixture with the given IDs, in the given order.
fn write_nodes_in_order(path: &std::path::Path, ids: &[i64]) {
    let nodes: Vec<TestNode> = ids
        .iter()
        .map(|&id| TestNode {
            id,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        })
        .collect();
    write_test_pbf_sorted(path, &nodes, &[], &[]);
}

/// `--max-errors` as the library takes it: 0 is no limit.
fn limit(max_errors: usize) -> Option<usize> {
    (max_errors > 0).then_some(max_errors)
}

/// `--show-ids` with its cap, `None` for no details, as the library takes it.
fn details(show_ids: Option<usize>) -> Option<usize> {
    show_ids.map_or(Some(0), limit)
}

fn verify_node_ids_with_max_errors(
    path: &std::path::Path,
    max_errors: usize,
) -> pbfhogg::inspect::IdReport {
    let opts = pbfhogg::inspect::CheckIdsOptions {
        max_violations: limit(max_errors),
        ..Default::default()
    };
    pbfhogg::inspect::check_ids(path, &opts, &crate::common::test_host())
        .expect("verify_ids")
        .into_report()
        .expect("verify_ids completes")
}

fn verify_node_ids(path: &std::path::Path) -> pbfhogg::inspect::IdReport {
    verify_node_ids_with_max_errors(path, 16)
}

/// `show_ids` is the `--show-ids` detail cap, `None` for no details.
fn run_check_refs(
    path: &std::path::Path,
    check_relations: bool,
    show_ids: Option<usize>,
) -> pbfhogg::Result<pbfhogg::inspect::ReferenceReport> {
    check_refs_outcome(path, check_relations, show_ids)
        .map(|outcome| outcome.into_report().expect("check_refs completes"))
}

fn check_refs_outcome(
    path: &std::path::Path,
    check_relations: bool,
    show_ids: Option<usize>,
) -> pbfhogg::Result<pbfhogg::inspect::CheckOutcome<pbfhogg::inspect::ReferenceReport>> {
    let opts = pbfhogg::inspect::CheckReferencesOptions {
        relations: check_relations,
        max_violations: details(show_ids),
        ..Default::default()
    };
    pbfhogg::inspect::check_references(path, &opts, &crate::common::test_host())
}

/// `check --ids` must judge monotonicity by the same canonical OSM ID order
/// (`0`, then `-1, -2, ...`, then `1, 2, ...`) that `sort` produces, not by
/// raw `i64` comparison. The two agree on every positive-only file, so this
/// pair of fixtures - both node-only, differing only in the order of the same
/// five IDs - is what separates them.
#[test]
fn check_ids_uses_canonical_osm_order_for_negative_ids() {
    let dir = crate::common::test_scratch();

    // `sort`'s own output order. Raw `<=` calls the step from 0 to -1
    // non-monotonic and rejects a file the sorter just produced.
    let canonical = dir.path().join("canonical.osm.pbf");
    write_nodes_in_order(&canonical, &[0, -1, -2, 1, 2]);
    let report = verify_node_ids(&canonical);
    assert_eq!(id_counts(&report)[0], Some(5));
    assert_eq!(
        report.total_violations, 0,
        "canonical OSM order is 0, then negatives by ascending absolute value, \
         then positives - `sort` emits exactly this and `check --ids` must accept it"
    );
    assert!(report.passed());

    // The passing counterpart's mirror image: raw-i64-sorted, which `sort`
    // considers unsorted. Every adjacent pair up to 0 is an inversion under
    // canonical order, so this must be rejected rather than waved through.
    let raw_sorted = dir.path().join("raw_sorted.osm.pbf");
    write_nodes_in_order(&raw_sorted, &[-2, -1, 0, 1, 2]);
    let report = verify_node_ids(&raw_sorted);
    assert_eq!(id_counts(&report)[0], Some(5));
    assert!(
        !report.passed(),
        "ascending raw i64 order puts -2 before -1 before 0, which is backwards \
         in canonical OSM order; a raw `<=` verifier passes it silently"
    );
    assert_eq!(
        report.total_violations, 2,
        "-2 -> -1 and -1 -> 0 are both canonical-order inversions; 0 -> 1 -> 2 are fine"
    );
}

#[test]
fn check_ids_zero_max_errors_retains_all_violation_details() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("raw_sorted.osm.pbf");
    write_nodes_in_order(&input, &[-2, -1, 0, 1, 2]);

    let unlimited = verify_node_ids_with_max_errors(&input, 0);
    assert_eq!(unlimited.total_violations, 2);
    assert_eq!(
        unlimited.violations.len(),
        2,
        "zero should retain every violation detail"
    );

    let limited = verify_node_ids_with_max_errors(&input, 1);
    assert_eq!(limited.total_violations, 2);
    assert_eq!(limited.violations.len(), 1);
}

fn node(id: i64) -> TestNode<'static> {
    TestNode {
        id,
        lat: 0,
        lon: 0,
        tags: vec![],
        meta: None,
    }
}

fn way(id: i64, refs: &[i64]) -> TestWay<'static> {
    TestWay {
        id,
        refs: refs.to_vec(),
        tags: vec![],
        meta: None,
    }
}

fn relation(id: i64, member: MemberId) -> TestRelation<'static> {
    TestRelation {
        id,
        members: vec![TestMember {
            id: member,
            role: "",
        }],
        tags: vec![],
        meta: None,
    }
}

/// Expect `check --refs` to refuse `path` as invalid data, naming `needle`.
fn assert_refs_refused(path: &std::path::Path, check_relations: bool, needle: &str) {
    let Err(e) = run_check_refs(path, check_relations, None) else {
        panic!("{}: check_refs must refuse it", path.display());
    };
    assert!(
        matches!(e.kind(), pbfhogg::ErrorKind::InvalidData { .. }),
        "{}: the refusal must be InvalidData, got: {e:?}",
        path.display()
    );
    let message = e.to_string();
    assert!(
        message.contains(needle),
        "{}: the refusal must name {needle}, got: {message}",
        path.display()
    );
}

/// The per-category missing counts and the `--show-ids` details of a
/// completed ref check, as `type id in type id` lines.
fn missing_summary(report: &pbfhogg::inspect::ReferenceReport) -> (Vec<u64>, Vec<String>) {
    let mut details: Vec<String> = report.missing.iter().map(ToString::to_string).collect();
    details.sort();
    let relations = relations_of(report);
    (
        vec![
            report.missing_nodes.elements,
            relations.missing_ways.elements,
            relations.missing_nodes.elements,
            relations.missing_relations.elements,
        ],
        details,
    )
}

/// What a check of the relations found, where the test asked for one.
fn relations_of(
    report: &pbfhogg::inspect::ReferenceReport,
) -> pbfhogg::inspect::RelationReferences {
    report.relations.expect("the relations were checked")
}

/// Every count of a report: elements by kind, then the missing elements and
/// the references to them, of nodes from ways and then of nodes, ways and
/// relations from relations. `None` where the relations were not checked.
fn counts_of(report: &pbfhogg::inspect::ReferenceReport) -> ([u64; 4], Option<[u64; 7]>) {
    let ways = report.missing_nodes;
    (
        [report.nodes, report.ways, ways.elements, ways.references],
        report.relations.map(|r| {
            [
                r.relations,
                r.missing_nodes.elements,
                r.missing_nodes.references,
                r.missing_ways.elements,
                r.missing_ways.references,
                r.missing_relations.elements,
                r.missing_relations.references,
            ]
        }),
    )
}

/// How many elements of each kind the ID check counted, `None` for a kind it
/// was not asked about.
fn id_counts(report: &pbfhogg::inspect::IdReport) -> [Option<u64>; 3] {
    [report.nodes, report.ways, report.relations].map(|kind| kind.map(|kind| kind.count))
}

fn has_negative_ids(report: &pbfhogg::inspect::IdReport) -> bool {
    report.nodes.expect("nodes were checked").has_negative
}

/// `check --refs` checks a negative ID like any other, on every path: a
/// negative element present and referenced resolves, and a reference to an
/// absent negative is missing under its own signed ID, never resolved by its
/// positive magnitude twin. The sets hold no pre-allocation for negatives,
/// so every negative element goes through the phase's side set.
#[test]
fn check_refs_checks_negative_ids_like_any_other() {
    let dir = crate::common::test_scratch();
    let write = |name: &str, nodes: &[TestNode], ways: &[TestWay], rels: &[TestRelation]| {
        let path = dir.path().join(name);
        write_test_pbf_sorted(&path, nodes, ways, rels);
        path
    };

    // Present negatives of every kind, each referenced: valid.
    let present = write(
        "present.osm.pbf",
        &[node(-5), node(1)],
        &[way(-10, &[-5, 1])],
        &[
            relation(-3, MemberId::Way(-10)),
            relation(3, MemberId::Relation(-3)),
        ],
    );
    for check_relations in [false, true] {
        let report = run_check_refs(&present, check_relations, Some(0)).expect("checked");
        assert!(report.passed(), "relations {check_relations}");
        assert_eq!(report.nodes, 2);
    }

    // A reference to an absent negative on each path, its positive twin
    // present: missing under the signed ID.
    let absent = write(
        "absent.osm.pbf",
        &[node(1), node(5)],
        &[way(6, &[1]), way(10, &[1, -5])],
        &[
            relation(3, MemberId::Node(-5)),
            relation(4, MemberId::Way(-6)),
            relation(7, MemberId::Relation(-7)),
        ],
    );
    let report = run_check_refs(&absent, true, Some(0)).expect("checked");
    assert_eq!(
        missing_summary(&report),
        (
            vec![1, 1, 1, 1],
            vec![
                "n-5 in r3".to_owned(),
                "n-5 in w10".to_owned(),
                "r-7 in r7".to_owned(),
                "w-6 in r4".to_owned(),
            ]
        )
    );
}

/// A relation member of a type no set can resolve is refused rather than
/// skipped, which would certify a reference nobody checked.
#[test]
fn check_refs_refuses_an_unknown_member_type() {
    use crate::common::adversarial;

    let dir = crate::common::test_scratch();
    let path = dir.path().join("unknown-member.osm.pbf");
    // The writers refuse an unknown member type, so write a node member and
    // turn its type into 7 on the wire. The relation blob is the last frame.
    write_test_pbf_sorted(&path, &[node(1)], &[], &[relation(3, MemberId::Node(99))]);
    let bytes = std::fs::read(&path).expect("read fixture");
    let last = adversarial::locate_blobs(&bytes).len() - 1;
    let mutated = adversarial::set_relation_last_member_type(&bytes, last, 0, 7);
    std::fs::write(&path, mutated).expect("write fixture");
    assert_refs_refused(&path, true, "r3 has member 99 of unsupported member type 7");

    // Without relations the member is never looked at.
    let report = run_check_refs(&path, false, None).expect("relations are not scanned");
    assert!(report.passed());
}

/// The unique-missing counts come from one set per category: a node missing
/// from several ways counts once, a node missing from a way and from a
/// relation counts in both categories, and the counts span blobs.
#[test]
fn check_refs_counts_unique_missing_ids_per_category_across_blobs() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("missing.osm.pbf");
    let ways = [way(10, &[5, 6, 5]), way(11, &[6, 7]), way(12, &[1])];
    let rels = [
        relation(3, MemberId::Node(5)),
        relation(4, MemberId::Node(5)),
        relation(5, MemberId::Way(20)),
        relation(6, MemberId::Way(20)),
    ];
    crate::common::write_multi_block_test_pbf(&path, &[node(1)], &ways, &rels, 1);

    let report = run_check_refs(&path, true, Some(0)).expect("check_refs");
    assert_eq!(report.missing_nodes.elements, 3, "n5, n6 and n7, each once");
    assert_eq!(
        report.missing_nodes.references, 5,
        "every way ref to a missing node, as osmium counts them"
    );
    let relations = relations_of(&report);
    assert_eq!(
        (
            relations.missing_nodes.elements,
            relations.missing_nodes.references
        ),
        (1, 2),
        "n5 again, in its own category, from two relations"
    );
    assert_eq!(
        (
            relations.missing_ways.elements,
            relations.missing_ways.references
        ),
        (1, 2)
    );
    assert_eq!(
        report.missing.len(),
        9,
        "every occurrence keeps its detail: five way refs, four members"
    );
}

/// IDs above what a small file pre-allocates: its kind's floor
/// (`*_ID_FLOOR` in `crates/lib/src/tunables.rs`), rounded up to the 2^25-ID chunk
/// `IdSet` allocates whole.
const HIGH_NODE: i64 = 15_000_000_000;
const HIGH_WAY: i64 = 2_500_000_000;
const HIGH_RELATION: i64 = 40_000_000;

/// IDs above a small file's pre-allocation (its floor; an indexed file's
/// claim cannot raise it past the file's size) take the serial overflow
/// path, counted on the run's token in test-hooks builds. Every reference
/// among them still resolves, for nodes, ways and relations, indexed or not.
#[test]
fn check_refs_resolves_ids_above_the_allocation() {
    let dir = crate::common::test_scratch();
    let nodes = [node(1), node(HIGH_NODE)];
    let ways = [
        TestWay {
            id: 10,
            refs: vec![1, HIGH_NODE],
            tags: vec![],
            meta: None,
        },
        TestWay {
            id: HIGH_WAY,
            refs: vec![HIGH_NODE, 1],
            tags: vec![],
            meta: None,
        },
    ];
    let relations = [
        TestRelation {
            id: 7,
            members: vec![TestMember {
                id: MemberId::Relation(HIGH_RELATION),
                role: "subarea",
            }],
            tags: vec![],
            meta: None,
        },
        TestRelation {
            id: HIGH_RELATION,
            members: vec![
                TestMember {
                    id: MemberId::Node(HIGH_NODE),
                    role: "label",
                },
                TestMember {
                    id: MemberId::Way(HIGH_WAY),
                    role: "outer",
                },
                TestMember {
                    id: MemberId::Relation(7),
                    role: "subarea",
                },
            ],
            tags: vec![],
            meta: None,
        },
    ];
    let indexed = dir.path().join("indexed.osm.pbf");
    write_test_pbf_sorted(&indexed, &nodes, &ways, &relations);
    let unindexed = dir.path().join("unindexed.osm.pbf");
    crate::common::write_test_pbf_non_indexed(&unindexed, &nodes, &ways, &relations);

    for path in [&indexed, &unindexed] {
        let host = crate::common::test_host();
        let opts = pbfhogg::inspect::CheckReferencesOptions {
            relations: true,
            max_violations: None,
            ..Default::default()
        };
        let report = pbfhogg::inspect::check_references(path, &opts, &host)
            .expect("check_refs")
            .into_report()
            .expect("check_refs completes");
        // The high node, way and relation lay above the pre-allocation.
        #[cfg(pbfhogg_test_hooks)]
        assert_eq!(
            host.invocation
                .faults()
                .check_overflow_ids
                .load(std::sync::atomic::Ordering::Relaxed),
            3,
            "{}: the high IDs must take the overflow path",
            path.display()
        );
        let missing: Vec<_> = report.missing.iter().map(|m| m.missing).collect();
        assert!(
            report.passed(),
            "{}: every reference resolves, missing {missing:?}",
            path.display()
        );
        assert_eq!(
            (report.nodes, report.ways, relations_of(&report).relations),
            (2, 2, 2)
        );
    }

    // Passing counterpart: drop the high node and its references go missing,
    // so the overflow path is what resolved them above.
    let without = dir.path().join("without.osm.pbf");
    write_test_pbf_sorted(&without, &nodes[..1], &ways, &relations);
    let report = run_check_refs(&without, true, None).expect("check_refs");
    assert_eq!(report.missing_nodes.elements, 1);
    assert_eq!(relations_of(&report).missing_nodes.elements, 1);
}

/// `--ids --full` finds a duplicate of an ID above the file's pre-allocation
/// across blobs, as it does one inside it.
#[test]
fn check_ids_full_finds_a_duplicate_above_the_allocation() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("dup.osm.pbf");
    let nodes = [node(1), node(HIGH_NODE), node(HIGH_NODE), node(HIGH_NODE)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);

    let opts = pbfhogg::inspect::CheckIdsOptions {
        find_duplicates: true,
        max_violations: None,
        ..Default::default()
    };
    let host = crate::common::test_host();
    let report = pbfhogg::inspect::check_ids(&input, &opts, &host)
        .expect("verify_ids")
        .into_report()
        .expect("verify_ids completes");
    // Every copy of the high node lay above the pre-allocation, so the
    // duplicates were found by the serial overflow insertion. Its blobs
    // settle in completion order, which may decide which copy counts as the
    // first, but never how many duplicates there are, nor where the report
    // puts them.
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(
        host.invocation
            .faults()
            .check_overflow_ids
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );
    assert!(!report.passed());
    let duplicates = report
        .violations
        .iter()
        .filter(|v| {
            matches!(
                v,
                pbfhogg::inspect::IdViolation::Duplicate { element } if element.id == HIGH_NODE
            )
        })
        .count();
    assert_eq!(
        duplicates,
        2,
        "three copies of {HIGH_NODE} are two duplicates, of {} violations",
        report.violations.len()
    );
}

#[cfg(pbfhogg_test_hooks)]
fn overflow_insertions(host: &pbfhogg::host::Host) -> u64 {
    host.invocation
        .faults()
        .check_overflow_ids
        .load(std::sync::atomic::Ordering::Relaxed)
}

fn duplicates_of(report: &pbfhogg::inspect::IdReport) -> Vec<i64> {
    report
        .violations
        .iter()
        .filter_map(|v| match v {
            pbfhogg::inspect::IdViolation::Duplicate { element } => Some(element.id),
            _ => None,
        })
        .collect()
}

/// Two blobs in strict order whose ID intervals are disjoint share no ID
/// whatever their file order: the step down is reported and neither blob is
/// read again, so the high ID never reaches the duplicate pass's side set.
#[test]
fn check_ids_full_does_not_reread_disjoint_blobs_out_of_order() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("swapped.osm.pbf");
    let nodes = [node(HIGH_NODE), node(1)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);
    let host = crate::common::test_host();
    let report = verify_ids_full(&input, 0, &host);
    assert!(!report.passed());
    assert_eq!(report.total_violations, 1);
    assert!(duplicates_of(&report).is_empty());
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(overflow_insertions(&host), 0);
}

/// Only the blobs whose intervals overlap are read again: of
/// `[H] | [1] | [H] | [H+5]`, the two holding `H`.
#[test]
fn check_ids_full_rereads_only_overlapping_blobs() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("overlap.osm.pbf");
    let nodes = [
        node(HIGH_NODE),
        node(1),
        node(HIGH_NODE),
        node(HIGH_NODE + 5),
    ];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);
    let host = crate::common::test_host();
    let report = verify_ids_full(&input, 0, &host);
    assert_eq!(report.total_violations, 2, "one step down, one duplicate");
    assert_eq!(duplicates_of(&report), vec![HIGH_NODE]);
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(overflow_insertions(&host), 2);
}

/// A blob out of order spans from its least to its greatest ID, not from
/// its first to its last: `[1, H, 2]` reaches `H`, so it overlaps the
/// strict `[H, H+1, H+2]` and the duplicate `H` is found.
#[test]
fn check_ids_full_bounds_an_unordered_blob_by_its_extrema() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("extrema.osm.pbf");
    let nodes = [
        node(1),
        node(HIGH_NODE),
        node(2),
        node(HIGH_NODE),
        node(HIGH_NODE + 1),
        node(HIGH_NODE + 2),
    ];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 3);
    let host = crate::common::test_host();
    let report = verify_ids_full(&input, 0, &host);
    assert_eq!(duplicates_of(&report), vec![HIGH_NODE]);
}

/// A capped report keeps the details an unlimited one lists first, and the
/// exact total, however many details the input holds.
#[test]
fn check_ids_full_caps_details_and_keeps_exact_totals() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("many.osm.pbf");
    let mut nodes = Vec::new();
    for _ in 0..3 {
        for id in (1..=40).rev() {
            nodes.push(node(id));
        }
    }
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 40);
    let host = crate::common::test_host();
    let all = verify_ids_full(&input, 0, &host);
    let capped = verify_ids_full(&input, 5, &host);
    assert_eq!(all.total_violations, capped.total_violations);
    assert_eq!(capped.violations.len(), 5);
    let all_keys = id_details(&all);
    assert_eq!(id_details(&capped)[..], all_keys[..5]);
    // Three blobs of 40 descending IDs: 39 steps each (each blob's first
    // ID follows the previous blob's last, 1, in order) and two extra
    // copies of every ID.
    assert_eq!(all.total_violations, 3 * 39 + 80);
    let wide = verify_ids_full(&input, 130, &host);
    assert_eq!(id_details(&wide)[..], all_keys[..130]);
}

fn verify_ids_full(
    path: &std::path::Path,
    max_errors: usize,
    host: &pbfhogg::host::Host,
) -> pbfhogg::inspect::IdReport {
    let opts = pbfhogg::inspect::CheckIdsOptions {
        find_duplicates: true,
        max_violations: limit(max_errors),
        ..Default::default()
    };
    pbfhogg::inspect::check_ids(path, &opts, host)
        .expect("verify_ids")
        .into_report()
        .expect("verify_ids completes")
}

/// A kind in strict order under `osm_id_cmp` holds no duplicate, so
/// `--ids --full` settles it from the order alone and never builds its ID
/// set: an ID above the pre-allocation is never inserted into the overflow
/// side set the duplicate pass would use.
#[test]
fn check_ids_full_proves_an_ordered_kind_duplicate_free_without_its_set() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("ordered.osm.pbf");
    let nodes = [node(1), node(2), node(HIGH_NODE)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);

    let host = crate::common::test_host();
    let report = verify_ids_full(&input, 0, &host);
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(
        host.invocation
            .faults()
            .check_overflow_ids
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "an ordered kind needs no duplicate pass"
    );
    assert!(report.passed());
    assert_eq!(id_counts(&report)[0], Some(3));
}

/// A file in canonical order passes `--ids --full` with its negative IDs,
/// and says it holds them; its positive-only counterpart says it does not.
#[test]
fn check_ids_full_passes_an_ordered_file_with_negative_ids() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("negatives.osm.pbf");
    write_nodes_in_order(&input, &[0, -1, -2, 1, 2]);
    let report = verify_ids_full(&input, 0, &crate::common::test_host());
    assert!(report.passed());
    assert_eq!(report.total_violations, 0);
    assert!(has_negative_ids(&report));
    assert_eq!(report.to_json_value("f")["has_negative_ids"], true);
    let streaming = verify_node_ids(&input);
    assert!(has_negative_ids(&streaming));

    let positive = dir.path().join("positive.osm.pbf");
    write_nodes_in_order(&positive, &[0, 1, 2]);
    assert!(!has_negative_ids(&verify_ids_full(
        &positive,
        0,
        &crate::common::test_host()
    )));
    assert!(!has_negative_ids(&verify_node_ids(&positive)));
}

/// A negative ID repeated across blobs is a duplicate under its own signed
/// ID, found through the duplicate pass's side set (no pre-allocation
/// covers a negative); its positive magnitude twin is not confused with it.
#[test]
fn check_ids_full_finds_a_negative_duplicate() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("dup_neg.osm.pbf");
    let nodes = [node(-2), node(-2), node(2)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);

    let report = verify_ids_full(&input, 0, &crate::common::test_host());
    // -2 -> -2 out of order, the second -2 a duplicate.
    assert_eq!(report.total_violations, 2);
    let duplicates: Vec<i64> = report
        .violations
        .iter()
        .filter_map(|v| match v {
            pbfhogg::inspect::IdViolation::Duplicate { element } => Some(element.id),
            _ => None,
        })
        .collect();
    assert_eq!(duplicates, [-2]);
}

/// On a kind out of order `--ids --full` reads it again with its set, and
/// the stored details stay in report order under the error cap: the second
/// pass's findings replace the first's rather than adding to them.
#[test]
fn check_ids_full_duplicate_pass_replaces_the_order_pass_findings() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("dup_neg.osm.pbf");
    let nodes = [node(-1), node(5), node(5)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);

    let report = verify_ids_full(&input, 0, &crate::common::test_host());
    // 5 -> 5 out of order, the second 5 a duplicate; -1 is in order.
    assert_eq!(report.total_violations, 2);
    assert_eq!(report.violations.len(), 2);

    let capped = verify_ids_full(&input, 1, &crate::common::test_host());
    assert_eq!(capped.total_violations, 2);
    assert_eq!(capped.violations.len(), 1);
}

/// The ID check's details as short strings, in report order.
fn id_details(report: &pbfhogg::inspect::IdReport) -> Vec<String> {
    use pbfhogg::inspect::IdViolation;
    report
        .violations
        .iter()
        .map(|v| match v {
            IdViolation::OutOfOrder { element, previous } => {
                format!("{} after {previous}", element.id)
            }
            IdViolation::Duplicate { element } => format!("dup {}", element.id),
            IdViolation::KindOrder { found, after } => format!("{found} after {after}"),
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

/// Duplicates follow their kind's order violations, canonically smallest
/// first, whichever blob a worker attributed them to: blobs `[-1] | [-2] |
/// [-1]` report the step down before the duplicate on every schedule, and a
/// cap of one keeps the step down.
#[test]
fn check_ids_full_reports_duplicates_after_the_order_violations() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("witness.osm.pbf");
    let nodes = [node(-1), node(-2), node(-1)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);

    let report = verify_ids_full(&input, 0, &crate::common::test_host());
    assert_eq!(id_details(&report), ["-1 after -2", "dup -1"]);
    let capped = verify_ids_full(&input, 1, &crate::common::test_host());
    assert_eq!(capped.total_violations, 2);
    assert_eq!(id_details(&capped), ["-1 after -2"]);
}

/// A cap that cuts through the duplicates keeps the canonically smallest,
/// which for negatives is not the smallest signed ID: `-1` before `-2`.
#[test]
fn check_ids_full_keeps_the_canonically_smallest_duplicates() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("two_dups.osm.pbf");
    let nodes = [node(-2), node(-1), node(-2), node(-1)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);

    let report = verify_ids_full(&input, 0, &crate::common::test_host());
    // Canonically -1 precedes -2, so each -2 -> -1 is a step down.
    assert_eq!(
        id_details(&report),
        ["-1 after -2", "-1 after -2", "dup -1", "dup -2"]
    );
    let capped = verify_ids_full(&input, 3, &crate::common::test_host());
    assert_eq!(capped.total_violations, 4);
    assert_eq!(
        id_details(&capped),
        ["-1 after -2", "-1 after -2", "dup -1"]
    );
}

/// A blob's step down from the previous blob comes at its first element, so
/// it precedes the blob's own order violations: blobs `[3, 4] | [1, 0]`.
#[test]
fn check_ids_reports_a_blob_step_down_before_its_own_violations() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("step.osm.pbf");
    let nodes = [node(3), node(4), node(1), node(0)];
    crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 2);

    let report = verify_ids_full(&input, 0, &crate::common::test_host());
    assert_eq!(id_details(&report), ["1 after 4", "0 after 1"]);
    let capped = verify_ids_full(&input, 1, &crate::common::test_host());
    assert_eq!(id_details(&capped), ["1 after 4"]);
}

#[test]
#[allow(clippy::too_many_lines)]
fn check_refs_show_ids_reports_unique_counts_and_occurrences() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    write_test_pbf_sorted(
        &input,
        &[TestNode {
            id: 1,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        }],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "residential")],
            meta: None,
        }],
        &[
            TestRelation {
                id: 100,
                members: vec![
                    TestMember {
                        id: MemberId::Node(3),
                        role: "label",
                    },
                    TestMember {
                        id: MemberId::Way(20),
                        role: "outer",
                    },
                    TestMember {
                        id: MemberId::Relation(200),
                        role: "subarea",
                    },
                    TestMember {
                        id: MemberId::Relation(200),
                        role: "defaults",
                    },
                ],
                tags: vec![("type", "boundary")],
                meta: None,
            },
            TestRelation {
                id: 101,
                members: vec![TestMember {
                    id: MemberId::Relation(200),
                    role: "subarea",
                }],
                tags: vec![("type", "boundary")],
                meta: None,
            },
        ],
    );

    let report = run_check_refs(&input, true, Some(0)).expect("check_refs with show_ids");

    let counts = counts_of(&report);
    assert_eq!(
        counts,
        // Three relation members refer to the one missing relation.
        ([1, 1, 1, 1], Some([2, 1, 1, 1, 1, 1, 3])),
        "missing elements count once, references each time"
    );
    assert!(
        !report.passed(),
        "the fixture misses something of every kind"
    );

    let mut got: Vec<String> = report.missing.iter().map(ToString::to_string).collect();
    got.sort_unstable();
    assert_eq!(
        got,
        [
            "n2 in w10",
            "n3 in r100",
            "r200 in r100",
            "r200 in r100",
            "r200 in r101",
            "w20 in r100",
        ],
        "every missing reference is described, also a repeated one"
    );

    let limited = run_check_refs(&input, true, Some(2)).expect("check_refs with max_errors");
    assert_eq!(limited.missing.len(), 2);
    assert_eq!(
        counts_of(&limited),
        counts,
        "limiting the described references must not limit the counts"
    );

    let counts_only = run_check_refs(&input, true, None).expect("check_refs without show_ids");
    assert!(counts_only.missing.is_empty());
    assert_eq!(counts_of(&counts_only), counts);
}

// ---------------------------------------------------------------------------
// A blob whose indexdata kind claim its contents contradict
// ---------------------------------------------------------------------------

/// Frame of the way blob in [`write_relabel_fixture`]'s file: the header,
/// then one blob per kind.
const WAY_BLOB: usize = 2;

/// A sorted, indexed file one blob per kind: nodes 1 and 2; ways 10 and 10
/// again (a duplicate) whose refs include the missing node 99; relation 30.
/// Honest, it fails both `--refs` (n99) and `--ids` (w10 twice).
fn write_relabel_fixture(path: &std::path::Path) {
    let relations = [relation(30, MemberId::Node(1))];
    write_test_pbf_sorted(
        path,
        &[node(1), node(2)],
        &[way(10, &[1, 99]), way(10, &[2])],
        &relations,
    );
}

/// The fixture with the way blob's indexdata kind byte set to `kind`
/// (0 node, 2 relation): a lie no producer writes, forged in the header.
fn relabelled_way_blob(dir: &std::path::Path, kind: u8) -> std::path::PathBuf {
    let honest = dir.join("honest.osm.pbf");
    write_relabel_fixture(&honest);
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying =
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, WAY_BLOB, |index| {
            assert_eq!(index[1], 1, "frame {WAY_BLOB} is the way blob");
            index[1] = kind;
        });
    let path = dir.join(format!("way-blob-claims-{kind}.osm.pbf"));
    std::fs::write(&path, lying).expect("write the forged file");
    path
}

fn assert_stopped<R>(
    outcome: pbfhogg::inspect::CheckOutcome<R>,
    claimed: pbfhogg::ElementKind,
    what: &str,
) {
    let pbfhogg::inspect::CheckOutcome::Stopped(stopped) = outcome else {
        panic!("{what}: the check must stop at the contradicted claim");
    };
    assert_eq!(
        stopped.reason,
        pbfhogg::inspect::StopReason::KindContradiction(pbfhogg::KindContradiction {
            claimed,
            found: pbfhogg::ElementKind::Way,
        }),
        "{what}"
    );
    assert_eq!(stopped.blob, Some(WAY_BLOB as u64), "{what}");
    assert!(stopped.offset.is_some(), "{what}");
}

fn verify_ids_outcome(
    path: &std::path::Path,
    full: bool,
    type_filter: Option<pbfhogg::TypeFilter>,
) -> pbfhogg::inspect::CheckOutcome<pbfhogg::inspect::IdReport> {
    verify_ids_limited(path, full, type_filter, 0)
}

fn verify_ids_limited(
    path: &std::path::Path,
    full: bool,
    type_filter: Option<pbfhogg::TypeFilter>,
    max_errors: usize,
) -> pbfhogg::inspect::CheckOutcome<pbfhogg::inspect::IdReport> {
    let opts = pbfhogg::inspect::CheckIdsOptions {
        type_filter: type_filter.unwrap_or_else(pbfhogg::TypeFilter::all),
        find_duplicates: full,
        max_violations: limit(max_errors),
        ..Default::default()
    };
    pbfhogg::inspect::check_ids(path, &opts, &crate::common::test_host()).expect("verify_ids runs")
}

/// The honest fixture fails both checks on its contents, so the relabelled
/// runs below fail for the claim, not for what the honest one already shows.
#[test]
fn the_relabel_fixture_fails_both_checks_honestly() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("honest.osm.pbf");
    write_relabel_fixture(&path);
    let refs = run_check_refs(&path, false, None).expect("check_refs");
    assert_eq!(refs.missing_nodes.elements, 1, "n99");
    let ids = verify_ids_outcome(&path, true, None)
        .into_report()
        .expect("verify_ids completes");
    assert!(!ids.passed(), "w10 twice");
}

/// A way blob labelled node or relation used to be skipped by the way phase
/// of `check --refs`, which then passed a file with a dangling reference.
/// Every phase that reads the blob now stops the check on it.
#[test]
fn check_refs_stops_on_a_way_blob_claiming_another_kind() {
    let dir = crate::common::test_scratch();
    let as_node = relabelled_way_blob(dir.path(), 0);
    for check_relations in [false, true] {
        assert_stopped(
            check_refs_outcome(&as_node, check_relations, None).expect("check_refs runs"),
            pbfhogg::ElementKind::Node,
            &format!("claims node, check_relations {check_relations}"),
        );
    }

    let as_relation = relabelled_way_blob(dir.path(), 2);
    assert_stopped(
        check_refs_outcome(&as_relation, true, None).expect("check_refs runs"),
        pbfhogg::ElementKind::Relation,
        "claims relation, check_relations",
    );
    // Without `check_relations` no phase decodes a blob claiming relations:
    // the gap `check --index` covers, pinned so a change to it is deliberate.
    let unseen = check_refs_outcome(&as_relation, false, None)
        .expect("check_refs runs")
        .into_report()
        .expect("the relation-claimed blob is never decoded");
    assert!(unseen.passed());
    assert_eq!(unseen.ways, 0);
}

/// `check --ids` used to examine no way of a way blob labelled node or
/// relation, passing a duplicate way ID; both modes now stop on it.
#[test]
fn check_ids_stops_on_a_way_blob_claiming_another_kind() {
    let dir = crate::common::test_scratch();
    for (kind, claimed) in [
        (0, pbfhogg::ElementKind::Node),
        (2, pbfhogg::ElementKind::Relation),
    ] {
        let path = relabelled_way_blob(dir.path(), kind);
        for full in [false, true] {
            assert_stopped(
                verify_ids_outcome(&path, full, None),
                claimed,
                &format!("claims {claimed}, full {full}"),
            );
        }
    }
    // Under `-t way` only way-claimed blobs are decoded: the lie is unseen.
    let as_node = relabelled_way_blob(dir.path(), 0);
    let ways_only = pbfhogg::TypeFilter {
        nodes: false,
        ways: true,
        relations: false,
    };
    let unseen = verify_ids_outcome(&as_node, true, Some(ways_only))
        .into_report()
        .expect("the node-claimed blob is never decoded under -t way");
    assert_eq!(id_counts(&unseen), [None, Some(0), None]);
}

/// `check --ids`, with or without `--full`, reads its blobs as the header
/// walk discovers them, in one ordered pool, so of two lying blobs of
/// different claimed kinds the one earlier in the file is named, every run:
/// here a blob claiming relations before one claiming ways, which a scan
/// phased by kind would reverse.
#[test]
fn check_ids_names_the_first_lying_blob_in_file_order() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_blobs(
        &honest,
        &[Blob::Ways(&[way(10, &[1])]), Blob::Nodes(&[node(1)])],
        true,
    );
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let bytes = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |index| {
        assert_eq!(index[1], 1, "frame 1 is the way blob");
        index[1] = 2;
    });
    let bytes = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 2, |index| {
        assert_eq!(index[1], 0, "frame 2 is the node blob");
        index[1] = 1;
    });
    let path = dir.path().join("two-lies.osm.pbf");
    std::fs::write(&path, bytes).expect("write the forged file");
    for full in [false, true] {
        for run in 0..16 {
            let pbfhogg::inspect::CheckOutcome::Stopped(stopped) =
                verify_ids_outcome(&path, full, None)
            else {
                panic!("full {full}, run {run}: the check must stop at a contradicted claim");
            };
            assert_eq!(stopped.blob, Some(1), "full {full}, run {run}");
            assert_eq!(
                stopped.reason,
                pbfhogg::inspect::StopReason::KindContradiction(pbfhogg::KindContradiction {
                    claimed: pbfhogg::ElementKind::Relation,
                    found: pbfhogg::ElementKind::Way,
                }),
                "full {full}, run {run}"
            );
        }
    }
}

/// `check --ids` (with or without `--full`), `check --refs` and the default
/// pair start their workers on the header walk's stream, before the walk
/// reaches an unindexed blob past them. The walk's partial-index verdict
/// still decides every check, at that blob, over valid blobs and over a
/// payload the workers refused long before the walk reached the tail.
#[test]
#[allow(clippy::too_many_lines)]
fn checks_stop_on_a_late_partial_index_after_workers_start() {
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

    let dir = crate::common::test_scratch();
    let path = dir.path().join("late-unindexed.osm.pbf");
    let header = HeaderBuilder::new().sorted().build().expect("build header");
    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer.write_header(&header).expect("write header");
    let mut nodes = BlockBuilder::new();
    nodes.add_node(1, 0, 0, [], None);
    let node = nodes.take().expect("take").expect("a block");
    // The tail lies beyond the scanner queue and the reorder window.
    for _ in 0..2_048 {
        writer.write_primitive_block(node).expect("node");
    }
    let prefix = writer.into_inner().expect("bytes");
    let stop = |prefix: Vec<u8>, what: &str| {
        let tail = prefix.len() as u64;
        let mut ways = BlockBuilder::new();
        ways.add_way(1, [], &[1], None);
        let mut writer = PbfWriter::new(prefix, Compression::None);
        writer
            .write_primitive_block_no_indexdata(ways.take().expect("take").expect("a block"))
            .expect("unindexed way");
        std::fs::write(&path, writer.into_inner().expect("bytes")).expect("write fixture");

        let host = crate::common::test_host();
        let mut outcomes = Vec::new();
        for full in [false, true] {
            outcomes.push((
                format!("ids, full {full}"),
                verify_ids_outcome(&path, full, None),
            ));
        }
        let mut refs_outcomes = Vec::new();
        for check_relations in [false, true] {
            refs_outcomes.push((
                format!("refs, relations {check_relations}"),
                check_refs_outcome(&path, check_relations, None).expect("refs runs"),
            ));
            for full in [false, true] {
                let ids_opts = pbfhogg::inspect::CheckIdsOptions {
                    find_duplicates: full,
                    max_violations: None,
                    ..Default::default()
                };
                let refs_opts = pbfhogg::inspect::CheckReferencesOptions {
                    relations: check_relations,
                    max_violations: Some(0),
                    ..Default::default()
                };
                let pair =
                    pbfhogg::inspect::check_ids_and_references(&path, &ids_opts, &refs_opts, &host)
                        .expect("the pair runs");
                let label = format!("pair, full {full}, relations {check_relations}");
                outcomes.push((
                    format!("{label}: ids"),
                    pair.ids.expect("the pair's ids run"),
                ));
                refs_outcomes.push((
                    format!("{label}: refs"),
                    pair.references.expect("the pair's refs run"),
                ));
            }
        }
        let stopped_at = |stopped: Option<pbfhogg::inspect::StoppedCheck>, check: &str| {
            let Some(stopped) = stopped else {
                panic!("{what}, {check}: a late partial index stops the check");
            };
            assert!(
                matches!(
                    stopped.reason,
                    pbfhogg::inspect::StopReason::PartiallyIndexed
                ),
                "{what}, {check}: {stopped:?}"
            );
            assert_eq!(stopped.blob, Some(2_049), "{what}, {check}");
            assert_eq!(
                stopped.offset,
                Some(pbfhogg::ByteOffset(tail)),
                "{what}, {check}"
            );
        };
        for (check, outcome) in outcomes {
            stopped_at(
                match outcome {
                    pbfhogg::inspect::CheckOutcome::Stopped(s) => Some(s),
                    pbfhogg::inspect::CheckOutcome::Complete(_) => None,
                },
                &check,
            );
        }
        for (check, outcome) in refs_outcomes {
            stopped_at(
                match outcome {
                    pbfhogg::inspect::CheckOutcome::Stopped(s) => Some(s),
                    pbfhogg::inspect::CheckOutcome::Complete(_) => None,
                },
                &check,
            );
        }
    };
    stop(prefix.clone(), "valid nodes");
    stop(
        crate::common::adversarial::mutate_blob_payload(&prefix, 2, |payload| {
            *payload = vec![0xff];
        }),
        "a refused node payload",
    );
}

// ---------------------------------------------------------------------------
// Unindexed input: one combined pass, rejudged on a miss
// ---------------------------------------------------------------------------

/// One blob of a fixture, all of one kind.
#[derive(Clone, Copy)]
enum Blob<'a> {
    Nodes(&'a [TestNode<'a>]),
    Ways(&'a [TestWay<'a>]),
    Relations(&'a [TestRelation<'a>]),
}

/// Write `blobs` as unindexed blobs in the given order, under a header that
/// claims no sort order.
fn write_unindexed_blobs(path: &std::path::Path, blobs: &[Blob<'_>]) {
    write_blobs(path, blobs, false);
}

/// Write `blobs` in the given order, each with its indexdata when `indexed`,
/// under a header that claims no sort order.
fn write_blobs(path: &std::path::Path, blobs: &[Blob<'_>], indexed: bool) {
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, MemberData, PbfWriter};

    let file = std::fs::File::create(path).expect("create fixture");
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer
        .write_header(&HeaderBuilder::new().build().expect("header"))
        .expect("write header");
    for blob in blobs {
        let mut bb = BlockBuilder::new();
        match *blob {
            Blob::Nodes(nodes) => {
                for n in nodes {
                    bb.add_node(n.id, n.lat, n.lon, n.tags.iter().copied(), None);
                }
            }
            Blob::Ways(ways) => {
                for w in ways {
                    bb.add_way(w.id, w.tags.iter().copied(), &w.refs, None);
                }
            }
            Blob::Relations(relations) => {
                for r in relations {
                    let members: Vec<MemberData<'_>> = r
                        .members
                        .iter()
                        .map(|m| MemberData {
                            id: m.id,
                            role: m.role,
                        })
                        .collect();
                    bb.add_relation(r.id, r.tags.iter().copied(), &members, None);
                }
            }
        }
        let bytes = bb.take().expect("take").expect("a block");
        if indexed {
            writer.write_primitive_block(bytes)
        } else {
            writer.write_primitive_block_no_indexdata(bytes)
        }
        .expect("write block");
    }
    writer.flush().expect("flush");
}

/// Every counter a run emits, by name (the last sample of each).
#[derive(Default)]
struct Counters(std::sync::Mutex<Vec<(String, i64)>>);

impl pbfhogg::debug::InstrumentSink for Counters {
    fn marker(&self, _name: &str) {}
    fn counter(&self, name: &str, value: i64) {
        self.0
            .lock()
            .expect("counters")
            .push((name.to_owned(), value));
    }
}

impl Counters {
    fn get(&self, name: &str) -> i64 {
        self.0
            .lock()
            .expect("counters")
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map_or_else(|| panic!("no counter {name}"), |&(_, v)| v)
    }
}

/// A refs report as comparable values: the counts and the sorted details.
type RefsSummary = (([u64; 4], Option<[u64; 7]>), Vec<String>);

fn refs_summary(report: &pbfhogg::inspect::ReferenceReport) -> RefsSummary {
    let mut details: Vec<String> = report.missing.iter().map(ToString::to_string).collect();
    details.sort_unstable();
    (counts_of(report), details)
}

/// The elements of the unindexed fixtures below, and the indexed sorted
/// file holding the same: nodes 1 to 4, way 10 resolving, way 11 missing
/// n99 twice, relations whose node, way and relation members resolve and
/// miss (n98, w97, r96) and one forward relation member (r21).
fn refs_fixture_elements() -> (
    Vec<TestNode<'static>>,
    Vec<TestWay<'static>>,
    Vec<TestRelation<'static>>,
) {
    let nodes = vec![node(1), node(2), node(3), node(4)];
    let ways = vec![way(10, &[1, 2]), way(11, &[3, 99, 4, 99])];
    let member = |id| TestMember { id, role: "" };
    let relations = vec![
        TestRelation {
            id: 20,
            members: vec![
                member(MemberId::Node(1)),
                member(MemberId::Way(10)),
                member(MemberId::Relation(21)),
            ],
            tags: vec![],
            meta: None,
        },
        TestRelation {
            id: 21,
            members: vec![
                member(MemberId::Node(98)),
                member(MemberId::Way(97)),
                member(MemberId::Relation(96)),
                member(MemberId::Way(11)),
            ],
            tags: vec![],
            meta: None,
        },
    ];
    (nodes, ways, relations)
}

/// An unindexed file is judged exactly as its indexed twin, in any blob
/// order: references that miss while their targets were not yet in their
/// set are judged again after them, and a dropped provisional judgement
/// counts nothing twice. Each blob is read once by the combined pass and at
/// most once more per kind.
#[test]
fn check_refs_judges_an_unindexed_file_as_its_indexed_twin_in_any_order() {
    let dir = crate::common::test_scratch();
    let (nodes, ways, relations) = refs_fixture_elements();
    let indexed = dir.path().join("indexed.osm.pbf");
    write_test_pbf_sorted(&indexed, &nodes, &ways, &relations);

    let (n, w, r) = (
        Blob::Nodes(&nodes),
        [Blob::Ways(&ways[..1]), Blob::Ways(&ways[1..])],
        [
            Blob::Relations(&relations[..1]),
            Blob::Relations(&relations[1..]),
        ],
    );
    let orders: [(&str, Vec<Blob<'_>>); 2] = [
        ("sorted", vec![n, w[0], w[1], r[0], r[1]]),
        ("reversed", vec![r[1], r[0], w[1], w[0], n]),
    ];

    for check_relations in [false, true] {
        for show_ids in [None, Some(0)] {
            let want = refs_summary(
                &run_check_refs(&indexed, check_relations, show_ids).expect("indexed"),
            );
            for (name, blobs) in &orders {
                let path = dir.path().join(format!("{name}.osm.pbf"));
                write_unindexed_blobs(&path, blobs);
                let counters = std::sync::Arc::new(Counters::default());
                let mut host = crate::common::test_host();
                host.invocation =
                    pbfhogg::host::Invocation::with_sink(std::sync::Arc::clone(&counters)
                        as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>);
                let opts = pbfhogg::inspect::CheckReferencesOptions {
                    relations: check_relations,
                    max_violations: details(show_ids),
                    ..Default::default()
                };
                let report = pbfhogg::inspect::check_references(&path, &opts, &host)
                    .expect("check_refs")
                    .into_report()
                    .expect("completes");
                let what = format!("{name}, relations {check_relations}, show_ids {show_ids:?}");
                assert_eq!(refs_summary(&report), want, "{what}");
                assert_eq!(counters.get("checkrefs_unindexed_blobs"), 5, "{what}");
                assert_eq!(counters.get("checkrefs_node_blobs"), 0, "{what}");
                // Way 11 misses n99 in fact, so its blob is always judged
                // again; way 10's only if it raced the node blob.
                let ways_again = counters.get("checkrefs_way_blobs");
                assert!((1..=2).contains(&ways_again), "{what}: {ways_again}");
                let relations_again = counters.get("checkrefs_relation_blobs");
                if check_relations {
                    assert!(
                        (1..=2).contains(&relations_again),
                        "{what}: {relations_again}"
                    );
                } else {
                    assert_eq!(relations_again, 0, "{what}");
                }
                assert_eq!(
                    counters.get("checkrefs_missing_node_refs_occurrences"),
                    2,
                    "{what}: n99 twice, counted once per occurrence"
                );
                assert_eq!(
                    report.missing_nodes.references, 2,
                    "{what}: the report carries the same occurrences"
                );
            }
        }
    }
}

/// An unindexed file whose references to negative elements come before
/// them: the combined pass meets each reference while its target is still
/// in the side set, so the blob is judged again after the merge and every
/// reference resolves, in any blob order. An absent negative stays missing
/// under its signed ID beside its present positive twin.
#[test]
fn check_refs_resolves_negative_ids_in_an_unindexed_file_in_any_order() {
    let dir = crate::common::test_scratch();
    let nodes = [node(-5), node(1), node(6)];
    let ways = [way(-10, &[-5, 1]), way(11, &[-6])];
    let rels = [
        relation(-3, MemberId::Way(-10)),
        relation(3, MemberId::Relation(-3)),
    ];
    for order in [
        vec![
            Blob::Relations(&rels),
            Blob::Ways(&ways),
            Blob::Nodes(&nodes),
        ],
        vec![
            Blob::Nodes(&nodes),
            Blob::Ways(&ways),
            Blob::Relations(&rels),
        ],
        vec![
            Blob::Ways(&ways),
            Blob::Relations(&rels),
            Blob::Nodes(&nodes),
        ],
    ] {
        let path = dir.path().join("unindexed.osm.pbf");
        write_unindexed_blobs(&path, &order);
        let report = run_check_refs(&path, true, Some(0)).expect("checked");
        assert_eq!(
            missing_summary(&report),
            (vec![1, 0, 0, 0], vec!["n-6 in w11".to_owned()])
        );
    }
}

/// `check --ids` reads an unindexed file once and reports exactly what it
/// reports for the indexed twin, in both modes and under a type filter:
/// order violations and duplicates of each kind, in kind order.
#[test]
fn check_ids_reports_an_unindexed_file_as_its_indexed_twin() {
    let dir = crate::common::test_scratch();
    let nodes = [node(1), node(3), node(2), node(5), node(5)];
    let ways = [way(10, &[1]), way(12, &[1]), way(11, &[1]), way(12, &[1])];
    let relations = [
        relation(30, MemberId::Node(1)),
        relation(30, MemberId::Node(1)),
    ];
    let indexed = dir.path().join("indexed.osm.pbf");
    crate::common::write_multi_block_test_pbf(&indexed, &nodes, &ways, &relations, 2);
    let unindexed = dir.path().join("unindexed.osm.pbf");
    crate::common::write_multi_block_non_indexed_pbf(&unindexed, &nodes, &ways, &relations, 2);
    crate::common::assert_non_indexed(&unindexed);

    let filters = [
        None,
        Some(pbfhogg::TypeFilter {
            nodes: false,
            ways: true,
            relations: true,
        }),
    ];
    for full in [false, true] {
        for filter in filters {
            let report = |path: &std::path::Path| {
                let r = verify_ids_outcome(path, full, filter)
                    .into_report()
                    .expect("verify_ids completes");
                // Compared in report order: no detail's place follows
                // completion order on either file.
                let json = r.to_json_value("f");
                let violations: Vec<String> = json["violations"]
                    .as_array()
                    .expect("violations")
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                (id_counts(&r), r.total_violations, violations)
            };
            let want = report(&indexed);
            assert!(want.1 > 0, "the fixture has violations");
            assert_eq!(report(&unindexed), want, "full {full}, filter {filter:?}");
        }
    }
}

/// The stored violations of a complete `check --ids` report as JSON
/// strings, and its type-order inversions as `(found, after)`, in report
/// order.
fn ids_violations(r: &pbfhogg::inspect::IdReport) -> (Vec<String>, Vec<String>) {
    let json = r.to_json_value("f");
    let violations = json["violations"].as_array().expect("violations");
    let pairs = violations
        .iter()
        .filter(|v| v["type"] == "type_order")
        .map(|v| format!("{} after {}", v["found"], v["after"]).replace('"', ""))
        .collect();
    (violations.iter().map(ToString::to_string).collect(), pairs)
}

const NOT_NODES: pbfhogg::TypeFilter = pbfhogg::TypeFilter {
    nodes: false,
    ways: true,
    relations: true,
};

const NODES_ONLY: pbfhogg::TypeFilter = pbfhogg::TypeFilter {
    nodes: true,
    ways: false,
    relations: false,
};

/// Type order on single-kind blobs: the unindexed file, judged from its
/// decoded kinds, reports what its indexed twin reports from the claims,
/// in both modes and whatever `-t` selects, since type order covers every
/// kind in both arms.
#[test]
fn check_ids_judges_type_order_on_an_unindexed_file_as_on_its_indexed_twin() {
    let dir = crate::common::test_scratch();
    let nodes = [node(1), node(2)];
    let ways = [way(10, &[1])];
    let relations = [relation(30, MemberId::Node(1))];
    let (n, w, r) = (
        Blob::Nodes(&nodes),
        Blob::Ways(&ways),
        Blob::Relations(&relations),
    );
    let cases: [(&str, Vec<Blob<'_>>, &[&str]); 4] = [
        ("in-order", vec![n, w, r], &[]),
        (
            "reversed",
            vec![r, w, n],
            &[
                "node after way",
                "node after relation",
                "way after relation",
            ],
        ),
        ("way-after-relation", vec![n, r, w], &["way after relation"]),
        (
            "node-after-relation-no-ways",
            vec![r, n],
            &["node after relation"],
        ),
    ];
    for (name, blobs, want) in cases {
        let indexed = dir.path().join(format!("{name}-indexed.osm.pbf"));
        write_blobs(&indexed, &blobs, true);
        crate::common::assert_every_data_blob_indexed(&indexed);
        let unindexed = dir.path().join(format!("{name}-unindexed.osm.pbf"));
        write_blobs(&unindexed, &blobs, false);
        crate::common::assert_non_indexed(&unindexed);
        for full in [false, true] {
            for filter in [None, Some(NOT_NODES), Some(NODES_ONLY)] {
                let judge = |path: &std::path::Path| {
                    let r = verify_ids_outcome(path, full, filter)
                        .into_report()
                        .expect("verify_ids completes");
                    let counts = id_counts(&r);
                    (ids_violations(&r), r.total_violations, r.passed(), counts)
                };
                let got = judge(&unindexed);
                let what = format!("{name}, full {full}, filter {filter:?}");
                assert_eq!(got, judge(&indexed), "{what}");
                assert_eq!(got.0.1, want, "{what}");
                assert_eq!(got.2, want.is_empty(), "{what}");
            }
        }
    }
}

/// An unindexed blob is judged by the order the element walk reads it in:
/// its groups in turn, each group's nodes, then ways, then relations,
/// whatever its field order (a group holding two kinds breaks the format,
/// but is read). So a later group holding a kind below an earlier group's
/// is an inversion, two kinds in one group are not, and an empty group or
/// an empty dense message holds no kind.
#[test]
fn check_ids_judges_an_unindexed_blob_by_its_group_order() {
    use crate::common::groups::{Field, block, write_unindexed_blocks};
    use Field::{Dense, Nodes, Relations, Ways};

    /// A fixture's name, its blocks, and the inversions it must report.
    type Case = (&'static str, Vec<Vec<u8>>, &'static [&'static str]);

    let dir = crate::common::test_scratch();
    let cases: [Case; 7] = [
        (
            "ways-group-then-dense-group",
            vec![block(&[&[Ways(&[10])], &[Dense(&[1])]])],
            &["node after way"],
        ),
        (
            "dense-group-then-ways-group",
            vec![block(&[&[Dense(&[1])], &[Ways(&[10])]])],
            &[],
        ),
        (
            "ways-field-before-dense-field-in-one-group",
            vec![block(&[&[Ways(&[10]), Dense(&[1])]])],
            &[],
        ),
        (
            "plain-nodes-ways-plain-nodes",
            vec![block(&[&[Nodes(&[1])], &[Ways(&[10])], &[Nodes(&[2])]])],
            &["node after way"],
        ),
        (
            "sorted-mixed-blob-then-node-blob",
            vec![
                block(&[&[Dense(&[1])], &[Ways(&[10])]]),
                block(&[&[Dense(&[2])]]),
            ],
            &["node after way"],
        ),
        (
            "empty-groups-hold-no-kind",
            vec![block(&[
                &[Ways(&[10])],
                &[Dense(&[])],
                &[],
                &[Relations(&[30])],
            ])],
            &[],
        ),
        (
            "relations-group-then-ways-group",
            vec![block(&[
                &[Dense(&[1])],
                &[Relations(&[30])],
                &[Ways(&[10])],
            ])],
            &["way after relation"],
        ),
    ];
    for (name, blocks, want) in cases {
        let path = dir.path().join(format!("{name}.osm.pbf"));
        write_unindexed_blocks(&path, &blocks);
        crate::common::assert_non_indexed(&path);
        for full in [false, true] {
            for filter in [None, Some(NODES_ONLY)] {
                let r = verify_ids_outcome(&path, full, filter)
                    .into_report()
                    .expect("verify_ids completes");
                let what = format!("{name}, full {full}, filter {filter:?}");
                assert_eq!(ids_violations(&r).1, want, "{what}");
                assert_eq!(r.total_violations, want.len() as u64, "{what}");
                assert_eq!(r.passed(), want.is_empty(), "{what}");
            }
        }
    }
}

/// Type-order inversions come first in the report and count against
/// `--max-errors` like any violation, every one counted in the total, on an
/// unindexed file as on its indexed twin.
#[test]
fn check_ids_type_order_is_reported_first_and_counted_past_the_limit() {
    let dir = crate::common::test_scratch();
    let nodes_hi = [node(2)];
    let nodes_lo = [node(1)];
    let ways = [way(10, &[1])];
    let relations = [relation(30, MemberId::Node(1))];
    let blobs = [
        Blob::Relations(&relations),
        Blob::Ways(&ways),
        Blob::Nodes(&nodes_hi),
        Blob::Nodes(&nodes_lo),
    ];
    let all = [
        r#"{"after":"way","found":"node","type":"type_order"}"#,
        r#"{"after":"relation","found":"node","type":"type_order"}"#,
        r#"{"after":"relation","found":"way","type":"type_order"}"#,
        r#"{"elem_type":"node","id":1,"prev_id":2,"type":"non_monotonic"}"#,
    ];
    for indexed in [false, true] {
        let path = dir.path().join(format!("limits-{indexed}.osm.pbf"));
        write_blobs(&path, &blobs, indexed);
        for (max_errors, stored) in [(1, 1), (3, 3), (0, 4)] {
            let r = verify_ids_limited(&path, false, None, max_errors)
                .into_report()
                .expect("verify_ids completes");
            let what = format!("indexed {indexed}, max_errors {max_errors}");
            assert_eq!(ids_violations(&r).0, all[..stored], "{what}");
            assert_eq!(r.total_violations, 4, "{what}");
        }
    }
}

/// A header-only PBF whose HeaderBlock requires `feature` beside the schema.
fn write_header_requiring(path: &std::path::Path, feature: &str) {
    let mut header_block = vec![0x22, 14];
    header_block.extend_from_slice(b"OsmSchema-V0.6");
    header_block.push(0x22);
    header_block.push(u8::try_from(feature.len()).expect("short"));
    header_block.extend_from_slice(feature.as_bytes());
    // Blob { raw = header_block }.
    let mut blob = vec![0x0a, u8::try_from(header_block.len()).expect("short")];
    blob.extend_from_slice(&header_block);
    // BlobHeader { type = "OSMHeader", datasize }.
    let mut blob_header = vec![0x0a, 9];
    blob_header.extend_from_slice(b"OSMHeader");
    blob_header.extend_from_slice(&[0x18, u8::try_from(blob.len()).expect("short")]);
    let mut frame = u32::try_from(blob_header.len())
        .expect("short")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&blob_header);
    frame.extend_from_slice(&blob);
    std::fs::write(path, frame).expect("write");
}

fn is_unsupported(result: Result<(), pbfhogg::Error>, what: &str) {
    let err = result.err().unwrap_or_else(|| panic!("{what}: admitted"));
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::UnsupportedRequiredFeature(f) if f == "UnsupportedExtension"),
        "{what}: {err}"
    );
}

/// A header requiring a feature pbfhogg does not implement is refused by
/// every reader: the element reader, the header-walk schedule (which never
/// needed the header otherwise), the index verifier and inspect. A
/// supported requirement still reads.
#[test]
fn an_unsupported_required_feature_refuses_every_reader() {
    let dir = crate::common::test_scratch();
    let ok = dir.path().join("ok.osm.pbf");
    write_header_requiring(&ok, "DenseNodes");
    pbfhogg::ElementReader::from_path(&ok).expect("a supported requirement reads");
    assert!(
        run_check_refs(&ok, false, None)
            .expect("a supported requirement checks")
            .passed()
    );

    let bad = dir.path().join("bad.osm.pbf");
    write_header_requiring(&bad, "UnsupportedExtension");
    is_unsupported(
        pbfhogg::ElementReader::from_path(&bad).map(drop),
        "element reader",
    );
    is_unsupported(run_check_refs(&bad, false, None).map(drop), "check refs");
    let opts = pbfhogg::inspect::CheckIdsOptions {
        max_violations: None,
        ..Default::default()
    };
    is_unsupported(
        pbfhogg::inspect::check_ids(&bad, &opts, &crate::common::test_host()).map(drop),
        "check ids",
    );
    let opts = pbfhogg::inspect::CheckBlobIndexesOptions {
        max_violations: None,
        ..Default::default()
    };
    is_unsupported(
        pbfhogg::inspect::check_blob_indexes(&bad, &opts, &crate::common::test_host()).map(drop),
        "check index",
    );
    let opts = pbfhogg::inspect::InspectRequest::default();
    is_unsupported(
        pbfhogg::inspect::inspect_report(&bad, &opts, &crate::common::test_host()).map(drop),
        "inspect",
    );

    // The first-data-blob probe decodes the header too: it answers for a
    // supported requirement and refuses an unsupported one.
    let probe =
        |path| pbfhogg::probe_blob_indexes(path, &Default::default(), &crate::common::test_host());
    let first = probe(&ok).expect("ok probes");
    assert!(
        first.is_none(),
        "a header alone has no data blob: {first:?}"
    );
    is_unsupported(probe(&bad).map(drop), "probe_blob_indexes");
}

// ---------------------------------------------------------------------------
// The default pair over one read
// ---------------------------------------------------------------------------

/// An ID outcome as a comparable string: where it stopped, or its counts,
/// totals and details in report order.
fn ids_key(outcome: &pbfhogg::inspect::CheckOutcome<pbfhogg::inspect::IdReport>) -> String {
    match outcome {
        pbfhogg::inspect::CheckOutcome::Stopped(s) => {
            format!("stopped {:?} {:?}", s.reason, s.blob)
        }
        pbfhogg::inspect::CheckOutcome::Complete(r) => format!(
            "{} {} {:?} {:?} {:?} {} {:?}",
            r.header_sorted,
            r.indexed,
            r.nodes,
            r.ways,
            r.relations,
            r.total_violations,
            id_details(r)
        ),
    }
}

/// A reference outcome as a comparable string: its error, where it
/// stopped, or its counts and sorted details.
fn refs_key(
    result: &pbfhogg::Result<pbfhogg::inspect::CheckOutcome<pbfhogg::inspect::ReferenceReport>>,
) -> String {
    match result {
        Err(e) => format!("error {e}"),
        Ok(pbfhogg::inspect::CheckOutcome::Stopped(s)) => {
            format!("stopped {:?} {:?}", s.reason, s.blob)
        }
        Ok(pbfhogg::inspect::CheckOutcome::Complete(r)) => format!("{:?}", refs_summary(r)),
    }
}

/// Run the pair and the two separate calls with the same options and
/// compare: each check's outcome or error is the one its own call returns, and
/// the pair fails, with the ID check's error, only where both calls fail.
fn assert_pair_matches_the_two_calls(
    path: &std::path::Path,
    full: bool,
    type_filter: Option<pbfhogg::TypeFilter>,
    check_relations: bool,
) {
    let host = crate::common::test_host();
    let ids_opts = pbfhogg::inspect::CheckIdsOptions {
        type_filter: type_filter.unwrap_or_else(pbfhogg::TypeFilter::all),
        find_duplicates: full,
        max_violations: None,
        ..Default::default()
    };
    let refs_opts = pbfhogg::inspect::CheckReferencesOptions {
        relations: check_relations,
        max_violations: None,
        ..Default::default()
    };
    let what = format!(
        "{}, full {full}, filter {}, relations {check_relations}",
        path.display(),
        type_filter.is_some()
    );
    let pair = pbfhogg::inspect::check_ids_and_references(path, &ids_opts, &refs_opts, &host);
    let ids = pbfhogg::inspect::check_ids(path, &ids_opts, &host);
    let refs = pbfhogg::inspect::check_references(path, &refs_opts, &host);
    match pair {
        Ok(pair) => {
            assert_eq!(
                (ids_result_key(&pair.ids), refs_key(&pair.references)),
                (ids_result_key(&ids), refs_key(&refs)),
                "{what}"
            );
            assert!(
                ids.is_ok() || refs.is_ok(),
                "{what}: neither check has an outcome"
            );
        }
        Err(pair) => {
            assert_eq!(format!("error {pair}"), ids_result_key(&ids), "{what}");
            assert!(
                refs_key(&refs).starts_with("error "),
                "{what}: the pair lost the outcome of the references"
            );
        }
    }
}

/// [`ids_key`], or the error.
fn ids_result_key(
    result: &pbfhogg::Result<pbfhogg::inspect::CheckOutcome<pbfhogg::inspect::IdReport>>,
) -> String {
    match result {
        Err(e) => format!("error {e}"),
        Ok(outcome) => ids_key(outcome),
    }
}

/// Every mode the pair takes on `path`: each check reports what its own
/// call reports.
fn assert_pair_matches_everywhere(path: &std::path::Path) {
    let filters = [
        None,
        Some(pbfhogg::TypeFilter {
            nodes: false,
            ways: false,
            relations: true,
        }),
        Some(pbfhogg::TypeFilter {
            nodes: false,
            ways: true,
            relations: false,
        }),
    ];
    for full in [false, true] {
        for type_filter in filters {
            for check_relations in [false, true] {
                assert_pair_matches_the_two_calls(path, full, type_filter, check_relations);
            }
        }
    }
}

/// An honest file failing both checks, and the same file with its way blob
/// claiming nodes or relations: a relation claim stops the ID check but
/// passes the reference check without `check_relations`, and `-t` keeps the
/// ID check off a node-claimed lie.
#[test]
fn the_pair_reports_each_check_as_its_own_call_on_lying_claims() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_relabel_fixture(&honest);
    assert_pair_matches_everywhere(&honest);
    assert_pair_matches_everywhere(&relabelled_way_blob(dir.path(), 0));
    assert_pair_matches_everywhere(&relabelled_way_blob(dir.path(), 2));
}

/// A member type no set resolves fails the reference check alone; the ID
/// check completes beside it.
#[test]
fn the_pair_reports_each_check_as_its_own_call_on_an_unknown_member() {
    use crate::common::adversarial;

    let dir = crate::common::test_scratch();
    let unknown = dir.path().join("unknown-member.osm.pbf");
    write_test_pbf_sorted(
        &unknown,
        &[node(1)],
        &[way(5, &[1])],
        &[relation(3, MemberId::Node(99))],
    );
    let bytes = std::fs::read(&unknown).expect("read fixture");
    let last = adversarial::locate_blobs(&bytes).len() - 1;
    let mutated = adversarial::set_relation_last_member_type(&bytes, last, 0, 7);
    std::fs::write(&unknown, mutated).expect("write fixture");
    assert_pair_matches_everywhere(&unknown);
}

/// Negative IDs, a disordered indexed file, its unindexed twin and a header
/// the readers refuse.
#[test]
fn the_pair_reports_each_check_as_its_own_call_on_order_and_headers() {
    let dir = crate::common::test_scratch();
    let negative = dir.path().join("negative.osm.pbf");
    write_test_pbf_sorted(
        &negative,
        &[node(-5), node(1), node(2)],
        &[way(-10, &[-5, 1, 7]), way(4, &[2])],
        &[
            relation(-3, MemberId::Way(-10)),
            relation(3, MemberId::Relation(-4)),
        ],
    );
    assert_pair_matches_everywhere(&negative);

    let nodes = [node(2), node(1), node(3)];
    let ways = [way(10, &[1, 99]), way(10, &[2])];
    let relations = [relation(30, MemberId::Way(10))];
    let blobs = [
        Blob::Ways(&ways),
        Blob::Nodes(&nodes),
        Blob::Relations(&relations),
    ];
    let unindexed = dir.path().join("unindexed.osm.pbf");
    write_unindexed_blobs(&unindexed, &blobs);
    assert_pair_matches_everywhere(&unindexed);
    let disordered = dir.path().join("disordered.osm.pbf");
    write_blobs(&disordered, &blobs, true);
    assert_pair_matches_everywhere(&disordered);

    let unsupported = dir.path().join("unsupported.osm.pbf");
    write_header_requiring(&unsupported, "UnsupportedExtension");
    assert_pair_matches_everywhere(&unsupported);
}

/// The unindexed pass the pair shares between its checks: negative IDs and
/// references ahead of their targets in any blob order, and an unknown
/// member type, which fails the reference check alone, each reported as the
/// two calls report them.
#[test]
fn the_pair_reports_each_check_as_its_own_call_on_unindexed_input() {
    use crate::common::adversarial;

    let dir = crate::common::test_scratch();
    let nodes = [node(-5), node(1), node(6)];
    let ways = [way(-10, &[-5, 1]), way(11, &[-6])];
    let rels = [
        relation(-3, MemberId::Way(-10)),
        relation(3, MemberId::Relation(-3)),
    ];
    let (n, w, r) = (
        Blob::Nodes(&nodes),
        Blob::Ways(&ways),
        Blob::Relations(&rels),
    );
    for (name, order) in [
        ("sorted", vec![n, w, r]),
        ("reversed", vec![r, w, n]),
        ("ways-first", vec![w, r, n]),
    ] {
        let path = dir.path().join(format!("{name}.osm.pbf"));
        write_unindexed_blobs(&path, &order);
        assert_pair_matches_everywhere(&path);
    }

    let unknown = dir.path().join("unknown-member.osm.pbf");
    let member = [relation(3, MemberId::Node(99))];
    write_unindexed_blobs(&unknown, &[n, w, Blob::Relations(&member)]);
    let bytes = std::fs::read(&unknown).expect("read fixture");
    let last = adversarial::locate_blobs(&bytes).len() - 1;
    let mutated = adversarial::set_relation_last_member_type(&bytes, last, 0, 7);
    std::fs::write(&unknown, mutated).expect("write fixture");
    assert_pair_matches_everywhere(&unknown);
}

/// The pair reads each blob of an unindexed file once for both checks; the
/// reference check reads again only the blob whose way misses in fact.
#[test]
fn the_pair_reads_an_unindexed_file_once() {
    let dir = crate::common::test_scratch();
    let (nodes, ways, relations) = refs_fixture_elements();
    let path = dir.path().join("unindexed.osm.pbf");
    write_unindexed_blobs(
        &path,
        &[
            Blob::Nodes(&nodes),
            Blob::Ways(&ways),
            Blob::Relations(&relations),
        ],
    );
    let counters = std::sync::Arc::new(Counters::default());
    let mut host = crate::common::test_host();
    host.invocation = pbfhogg::host::Invocation::with_sink(
        std::sync::Arc::clone(&counters) as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>
    );
    let ids_opts = pbfhogg::inspect::CheckIdsOptions {
        max_violations: None,
        ..Default::default()
    };
    let refs_opts = pbfhogg::inspect::CheckReferencesOptions {
        max_violations: Some(0),
        ..Default::default()
    };
    let pair = pbfhogg::inspect::check_ids_and_references(&path, &ids_opts, &refs_opts, &host)
        .expect("the pair runs");
    assert!(pair.ids.expect("ids runs").into_report().is_some());
    assert!(pair.references.expect("refs runs").into_report().is_some());
    assert_eq!(counters.get("checkpair_physical_blobs"), 3);
    assert_eq!(counters.get("checkrefs_unindexed_blobs"), 3);
    assert_eq!(counters.get("checkrefs_node_blobs"), 0);
    // Way 11 misses n99 in fact; way 10 may also have raced the node blob,
    // but both are in the one way blob.
    assert_eq!(counters.get("checkrefs_way_blobs"), 1);
    assert_eq!(counters.get("checkrefs_relation_blobs"), 0);
}

/// The pair reads each blob of an indexed file once, the node and way blobs
/// for both checks; the reference check's counters still describe what it
/// consumed.
#[test]
fn the_pair_reads_an_indexed_file_once() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("honest.osm.pbf");
    write_relabel_fixture(&path);
    let counters = std::sync::Arc::new(Counters::default());
    let mut host = crate::common::test_host();
    host.invocation = pbfhogg::host::Invocation::with_sink(
        std::sync::Arc::clone(&counters) as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>
    );
    let ids_opts = pbfhogg::inspect::CheckIdsOptions {
        max_violations: None,
        ..Default::default()
    };
    let refs_opts = pbfhogg::inspect::CheckReferencesOptions {
        max_violations: Some(0),
        ..Default::default()
    };
    let pair = pbfhogg::inspect::check_ids_and_references(&path, &ids_opts, &refs_opts, &host)
        .expect("the pair runs");
    assert!(pair.ids.expect("ids runs").into_report().is_some());
    assert!(pair.references.expect("refs runs").into_report().is_some());
    // One blob per kind, each read once.
    assert_eq!(counters.get("checkpair_physical_blobs"), 3);
    assert_eq!(counters.get("checkrefs_node_blobs"), 1);
    assert_eq!(counters.get("checkrefs_way_blobs"), 1);
    assert_eq!(counters.get("checkrefs_relation_blobs"), 0);
}

/// One blob whose payload fails to decode, on each of the pair's routes
/// (the indexed shared phases and the unindexed single pass): the failure
/// belongs to every check consuming the blob, so each check reports what
/// its own call reports. With every kind in the ID check the call fails,
/// located at the blob; with the ID check filtered off the blob's kind, on
/// indexed input the ID check completes and the reference check carries the
/// failure, and on unindexed input the call still fails.
///
/// The blob's payload is corrupt rather than its read failed through a
/// fault hook: a failed pread and a refused payload leave the classify
/// worker as the same located error, on the same channel, into the same
/// per-check attribution, so a read hook would test nothing more.
#[test]
fn the_pair_attributes_an_unreadable_blob_to_each_check_reading_it() {
    use crate::common::adversarial;

    let dir = crate::common::test_scratch();
    let (nodes, ways, relations) = refs_fixture_elements();
    let indexed = dir.path().join("indexed.osm.pbf");
    write_test_pbf_sorted(&indexed, &nodes, &ways, &relations);
    let unindexed = dir.path().join("unindexed.osm.pbf");
    write_unindexed_blobs(
        &unindexed,
        &[
            Blob::Nodes(&nodes),
            Blob::Ways(&ways),
            Blob::Relations(&relations),
        ],
    );
    let host = crate::common::test_host();
    let refs_opts = pbfhogg::inspect::CheckReferencesOptions {
        relations: true,
        max_violations: Some(0),
        ..Default::default()
    };
    for (route, source) in [("indexed", &indexed), ("unindexed", &unindexed)] {
        let bytes = std::fs::read(source).expect("read fixture");
        let blobs = adversarial::locate_blobs(&bytes);
        assert_eq!(blobs.len(), 4, "{route}: a header and one blob per kind");
        for (blob, kind) in [(1, "nodes"), (2, "ways"), (3, "relations")] {
            let path = dir.path().join(format!("{route}-{kind}.osm.pbf"));
            let corrupt = adversarial::mutate_blob_payload(&bytes, blob, |payload| {
                payload.truncate(payload.len() - 2);
            });
            std::fs::write(&path, corrupt).expect("write fixture");
            assert_pair_matches_everywhere(&path);

            let what = format!("{route}, unreadable {kind} blob");
            let all = pbfhogg::inspect::CheckIdsOptions {
                max_violations: None,
                ..Default::default()
            };
            let Err(e) = pbfhogg::inspect::check_ids_and_references(&path, &all, &refs_opts, &host)
            else {
                panic!("{what}: the pair ran past the blob");
            };
            let at = format!("blob {blob}, at byte offset {})", blobs[blob].frame_start);
            assert!(
                e.to_string().starts_with("wire format error: ") && e.to_string().ends_with(&at),
                "{what}: not a decode refusal located at the blob: {e}"
            );

            // The ID check filtered to another kind. On indexed input it
            // never reads the blob, so it completes and the reference
            // check, which reads every kind, carries the failure. Unindexed,
            // a blob's kind is known only once it decodes, so the ID check
            // reads it too and the call fails as before.
            let other = pbfhogg::TypeFilter {
                nodes: kind != "nodes",
                ways: false,
                relations: kind == "nodes",
            };
            let filtered = pbfhogg::inspect::CheckIdsOptions {
                type_filter: other,
                ..all
            };
            let pair =
                pbfhogg::inspect::check_ids_and_references(&path, &filtered, &refs_opts, &host);
            if route == "unindexed" {
                let Err(filtered) = pair else {
                    panic!("{what}, filtered: the pair ran past the blob");
                };
                assert_eq!(filtered.to_string(), e.to_string(), "{what}, filtered");
                continue;
            }
            let pair =
                pair.unwrap_or_else(|e| panic!("{what}, filtered: the ID check failed: {e}"));
            assert!(
                pair.ids.is_ok_and(|outcome| outcome.report().is_some()),
                "{what}: the ID check stopped"
            );
            let Err(refs) = pair.references else {
                panic!("{what}: the reference check ran past the blob");
            };
            assert_eq!(refs.to_string(), e.to_string(), "{what}");
        }
    }
}

// ---------------------------------------------------------------------------
// Indexdata that is not to be believed
// ---------------------------------------------------------------------------

const WAYS_ONLY: pbfhogg::TypeFilter = pbfhogg::TypeFilter {
    nodes: false,
    ways: true,
    relations: false,
};

/// Two way blobs, the second labelled relation, over one node: way 10, then way
/// 9, which is out of order and uses the missing node 42.
fn hidden_way_blob(dir: &std::path::Path) -> std::path::PathBuf {
    let honest = dir.join("two-way-blobs.osm.pbf");
    write_blobs(
        &honest,
        &[
            Blob::Nodes(&[node(1)]),
            Blob::Ways(&[way(10, &[1])]),
            Blob::Ways(&[way(9, &[42])]),
        ],
        true,
    );
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 3, |index| {
        assert_eq!(index[1], 1, "frame 3 is the second way blob");
        index[1] = 2;
    });
    let path = dir.join("hidden-way.osm.pbf");
    std::fs::write(&path, lying).expect("write the forged file");
    path
}

/// A check that skips the blobs of a kind passes a file whose claims hide a
/// fault there. Told to distrust the indexdata it finds the fault, alone and in
/// the pair, where one of the two asking for it is enough.
#[test]
fn a_check_that_distrusts_the_indexdata_finds_what_a_claim_hides() {
    let dir = crate::common::test_scratch();
    let path = hidden_way_blob(dir.path());
    let host = crate::common::test_host();
    let ids = |distrust_blob_indexes| pbfhogg::inspect::CheckIdsOptions {
        type_filter: WAYS_ONLY,
        distrust_blob_indexes,
        ..Default::default()
    };
    let refs = |distrust_blob_indexes| pbfhogg::inspect::CheckReferencesOptions {
        distrust_blob_indexes,
        ..Default::default()
    };
    let check_ids = |distrust| {
        pbfhogg::inspect::check_ids(&path, &ids(distrust), &host).expect("the ID check runs")
    };
    let check_refs = |distrust| {
        pbfhogg::inspect::check_references(&path, &refs(distrust), &host)
            .expect("the reference check runs")
    };

    assert!(check_ids(false).passed(), "the way out of order is hidden");
    assert!(check_refs(false).passed(), "its missing node is hidden");

    let assert_ids_found = |outcome: &pbfhogg::inspect::CheckOutcome<_>, what: &str| {
        let report: &pbfhogg::inspect::IdReport = outcome.report().expect(what);
        assert_eq!(id_counts(report), [None, Some(2), None], "{what}");
        assert_eq!(id_details(report), ["9 after 10"], "{what}");
        assert!(
            report.indexed,
            "{what}: the file has indexdata all the same"
        );
        assert!(!outcome.passed(), "{what}");
    };
    let assert_refs_found = |outcome: &pbfhogg::inspect::CheckOutcome<_>, what: &str| {
        let report: &pbfhogg::inspect::ReferenceReport = outcome.report().expect(what);
        assert_eq!(report.ways, 2, "{what}");
        assert_eq!(report.missing.len(), 1, "{what}");
        assert_eq!(report.missing[0].to_string(), "n42 in w9", "{what}");
        assert!(!outcome.passed(), "{what}");
    };
    assert_ids_found(&check_ids(true), "IDs alone");
    assert_refs_found(&check_refs(true), "references alone");

    for (ids_distrust, refs_distrust) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let what = format!("the pair, {ids_distrust} and {refs_distrust}");
        let pair = pbfhogg::inspect::check_ids_and_references(
            &path,
            &ids(ids_distrust),
            &refs(refs_distrust),
            &host,
        )
        .expect("the pair runs");
        let ids_outcome = pair.ids.expect("the IDs have an outcome");
        let refs_outcome = pair.references.expect("the references have an outcome");
        if ids_distrust || refs_distrust {
            assert_ids_found(&ids_outcome, &what);
            assert_refs_found(&refs_outcome, &what);
        } else {
            assert!(ids_outcome.passed() && refs_outcome.passed(), "{what}");
        }
    }
}

/// A false claim that a check meets stops it. Told to distrust the indexdata it
/// goes on, and reports what the honest file shows, duplicates included.
#[test]
fn a_check_that_distrusts_the_indexdata_does_not_stop_at_a_false_claim() {
    let dir = crate::common::test_scratch();
    let host = crate::common::test_host();
    let honest = dir.path().join("honest.osm.pbf");
    write_relabel_fixture(&honest);
    for kind in [0, 2] {
        let lying = relabelled_way_blob(dir.path(), kind);
        for find_duplicates in [false, true] {
            let ids = |path: &std::path::Path, distrust_blob_indexes| {
                let options = pbfhogg::inspect::CheckIdsOptions {
                    find_duplicates,
                    distrust_blob_indexes,
                    ..Default::default()
                };
                pbfhogg::inspect::check_ids(path, &options, &host).expect("the ID check runs")
            };
            assert!(ids(&lying, false).report().is_none());
            assert_eq!(ids(&lying, true), ids(&honest, false), "claims {kind}");
            assert!(!ids(&lying, true).passed());
        }
        for relations in [false, true] {
            let refs = |path: &std::path::Path, distrust_blob_indexes| {
                let options = pbfhogg::inspect::CheckReferencesOptions {
                    relations,
                    distrust_blob_indexes,
                    ..Default::default()
                };
                let report = pbfhogg::inspect::check_references(path, &options, &host)
                    .expect("the reference check runs")
                    .into_report()
                    .expect("completes");
                refs_summary(&report)
            };
            assert_eq!(refs(&lying, true), refs(&honest, false), "claims {kind}");
        }
    }

    // A file of which only some blobs have indexdata stops the checks all the
    // same.
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let partial = dir.path().join("partial.osm.pbf");
    let cleared =
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, WAY_BLOB, Vec::clear);
    std::fs::write(&partial, cleared).expect("write the fixture");
    let ids = pbfhogg::inspect::CheckIdsOptions {
        distrust_blob_indexes: true,
        ..Default::default()
    };
    let refs = pbfhogg::inspect::CheckReferencesOptions {
        distrust_blob_indexes: true,
        ..Default::default()
    };
    let pbfhogg::inspect::CheckOutcome::Stopped(stopped) =
        pbfhogg::inspect::check_ids(&partial, &ids, &host).expect("the ID check runs")
    else {
        panic!("a partially indexed file stops the ID check");
    };
    assert_eq!(
        stopped.reason,
        pbfhogg::inspect::StopReason::PartiallyIndexed
    );
    assert_eq!(stopped.blob, Some(WAY_BLOB as u64));
    let refs = pbfhogg::inspect::check_references(&partial, &refs, &host).expect("runs");
    assert!(refs.report().is_none() && !refs.passed());
}

/// By default a blob without elements counts as the kind it claims, so it can
/// be out of order, whether its kind is one whose IDs are checked or not. Told
/// to distrust the indexdata the check sees that nothing is.
#[test]
fn an_empty_blob_is_out_of_order_only_by_its_claim() {
    let dir = crate::common::test_scratch();
    let host = crate::common::test_host();
    let honest = dir.path().join("honest.osm.pbf");
    write_blobs(
        &honest,
        &[Blob::Ways(&[way(10, &[1])]), Blob::Nodes(&[node(1)])],
        true,
    );
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let empty = crate::common::adversarial::mutate_blob_payload(&bytes, 1, |payload| {
        // The required string table and no group.
        *payload = vec![0x0a, 0x02, 0x0a, 0x00];
    });
    let path = dir.path().join("empty-way-blob.osm.pbf");
    std::fs::write(&path, empty).expect("write the fixture");
    let nodes_only = pbfhogg::TypeFilter {
        nodes: true,
        ..pbfhogg::TypeFilter::none()
    };
    for (distrust_blob_indexes, want) in [(false, vec!["node after way"]), (true, vec![])] {
        for (type_filter, others) in [(pbfhogg::TypeFilter::all(), Some(0)), (nodes_only, None)] {
            let options = pbfhogg::inspect::CheckIdsOptions {
                distrust_blob_indexes,
                type_filter,
                ..Default::default()
            };
            let report = pbfhogg::inspect::check_ids(&path, &options, &host)
                .expect("runs")
                .into_report()
                .expect("completes");
            assert_eq!(id_details(&report), want);
            assert_eq!(id_counts(&report), [Some(1), others, others]);
        }
    }
}

// ---------------------------------------------------------------------------
// What a report knows
// ---------------------------------------------------------------------------

/// The number of duplicates is known where the order of the IDs proves that
/// there are none, or where they were looked for, and is never a 0 that nobody
/// established.
#[test]
fn an_id_report_tells_unknown_duplicates_from_none() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("ids.osm.pbf");
    let duplicates = |ids: &[i64], find_duplicates| {
        let nodes: Vec<_> = ids.iter().map(|&id| node(id)).collect();
        crate::common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);
        let options = pbfhogg::inspect::CheckIdsOptions {
            find_duplicates,
            max_violations: Some(0),
            ..Default::default()
        };
        let report = pbfhogg::inspect::check_ids(&input, &options, &crate::common::test_host())
            .expect("runs")
            .into_report()
            .expect("completes");
        assert!(report.violations.is_empty(), "none are described");
        (
            report.nodes.expect("nodes were checked").duplicates,
            report.total_violations,
        )
    };
    // In order, and out of order with blobs that cannot share an ID.
    assert_eq!(duplicates(&[1, 2, 3], false), (Some(0), 0));
    assert_eq!(duplicates(&[3, 1], false), (Some(0), 1));
    // Twice out of order, and two more than the first 7.
    assert_eq!(duplicates(&[7, 7, 7], false), (None, 2));
    assert_eq!(duplicates(&[7, 7, 7], true), (Some(2), 4));
}

/// The order of the kinds is checked whatever kinds the IDs are checked of.
#[test]
fn no_kind_of_id_still_checks_the_order_of_the_kinds() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("reversed.osm.pbf");
    for indexed in [false, true] {
        write_blobs(
            &path,
            &[Blob::Ways(&[way(10, &[1])]), Blob::Nodes(&[node(1)])],
            indexed,
        );
        let report = verify_ids_outcome(&path, true, Some(pbfhogg::TypeFilter::none()))
            .into_report()
            .expect("completes");
        assert_eq!(id_counts(&report), [None; 3]);
        assert_eq!(id_details(&report), ["node after way"]);
        assert!(!report.passed());
    }
}

/// Without a violation described the count stays, for the claims of blobs too,
/// where the finding about the whole file is not described either.
#[test]
fn a_blob_index_report_can_describe_nothing() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("honest.osm.pbf");
    write_relabel_fixture(&path);
    let bytes = std::fs::read(&path).expect("read the fixture");
    let lying = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |index| {
        index[1] = 1;
    });
    let mut partial =
        crate::common::adversarial::mutate_blob_header_indexdata(&lying, WAY_BLOB, Vec::clear);
    // A blob of an unknown type behind the header has a number too: a
    // BlobHeader of type "Extra", and a Blob with one raw byte.
    let first = crate::common::adversarial::locate_blobs(&partial)[1].frame_start;
    let extra = b"\0\0\0\x09\x0a\x05Extra\x18\x03\x0a\x01x";
    partial.splice(first..first, extra.iter().copied());
    let way_blob = WAY_BLOB as u64 + 1;
    std::fs::write(&path, partial).expect("write the fixture");
    let report = |max_violations| {
        let options = pbfhogg::inspect::CheckBlobIndexesOptions {
            max_violations,
            ..Default::default()
        };
        pbfhogg::inspect::check_blob_indexes(&path, &options, &crate::common::test_host())
            .expect("runs")
    };
    let all = report(None);
    assert!(all.violations.len() >= 2 && !all.passed());
    assert_eq!(all.total_violations, all.violations.len() as u64);
    // Every violation names its blob by its place in the file.
    let blobs = crate::common::adversarial::locate_blobs(&std::fs::read(&path).expect("read"));
    for violation in &all.violations {
        let blob = usize::try_from(violation.blob).expect("small");
        assert_eq!(violation.offset.0, blobs[blob].frame_start as u64);
    }
    let last = all.violations.last().expect("not empty");
    assert_eq!(
        (&last.kind, last.blob),
        (
            &pbfhogg::inspect::BlobIndexViolationKind::MissingAmongIndexed,
            way_blob
        )
    );
    let one = report(Some(1));
    assert_eq!(one.violations, std::slice::from_ref(last));
    let none = report(Some(0));
    assert!(none.violations.is_empty());
    assert_eq!(none.total_violations, all.total_violations);
}

/// Once the reference check has an outcome, an error that the ID check meets
/// later is its own: here a relation blob that cannot be decoded, which a
/// reference check without relations does not need. Nothing is kept of a check
/// that failed too.
#[test]
fn the_pair_keeps_a_finished_reference_check_beside_an_error_of_the_id_check() {
    use crate::common::adversarial;

    let dir = crate::common::test_scratch();
    let (nodes, ways, relations) = refs_fixture_elements();
    let honest = dir.path().join("honest.osm.pbf");
    write_test_pbf_sorted(&honest, &nodes, &ways, &relations);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let path = dir.path().join("unreadable-relations.osm.pbf");
    let corrupt = adversarial::mutate_blob_payload(&bytes, 3, |payload| {
        payload.truncate(payload.len() - 2);
    });
    std::fs::write(&path, corrupt).expect("write fixture");
    let host = crate::common::test_host();
    let pair = |relations| {
        pbfhogg::inspect::check_ids_and_references(
            &path,
            &Default::default(),
            &pbfhogg::inspect::CheckReferencesOptions {
                relations,
                ..Default::default()
            },
            &host,
        )
    };

    let outcomes = pair(false).expect("the reference check has an outcome");
    let error = outcomes.ids.expect_err("the ID check read the blob");
    assert_eq!(error.blob_index(), Some(3));
    let references = outcomes.references.expect("it had ended");
    let alone = run_check_refs(&path, false, Some(0)).expect("the reference check alone");
    assert_eq!(
        refs_summary(references.report().expect("completes")),
        refs_summary(&alone)
    );

    let Err(both) = pair(true) else {
        panic!("neither check has an outcome");
    };
    assert_eq!(both.to_string(), error.to_string());

    // A reference check that had stopped keeps that outcome as well.
    let lying = adversarial::mutate_blob_header_indexdata(
        &std::fs::read(&path).expect("read"),
        WAY_BLOB,
        |index| index[1] = 0,
    );
    std::fs::write(&path, lying).expect("write fixture");
    let ids = pbfhogg::inspect::CheckIdsOptions {
        type_filter: pbfhogg::TypeFilter {
            relations: true,
            ..pbfhogg::TypeFilter::none()
        },
        ..Default::default()
    };
    let outcomes =
        pbfhogg::inspect::check_ids_and_references(&path, &ids, &Default::default(), &host)
            .expect("the reference check has an outcome");
    let error = outcomes.ids.expect_err("the ID check read the relations");
    assert_eq!(error.blob_index(), Some(3));
    let references = outcomes.references.expect("it had stopped");
    assert!(references.report().is_none() && !references.passed());
}

/// The scan of the pair is one span however it ends, a run that fails as a whole
/// included.
#[test]
fn the_pair_closes_its_scan_on_every_way_out() {
    use crate::common::adversarial;

    #[derive(Default)]
    struct Scans(std::sync::Mutex<Vec<String>>);
    impl pbfhogg::debug::InstrumentSink for Scans {
        fn marker(&self, name: &str) {
            if name.starts_with("CHECKPAIR_SCAN") {
                self.0.lock().expect("sink").push(name.to_owned());
            }
        }
        fn counter(&self, _: &str, _: i64) {}
    }
    let dir = crate::common::test_scratch();
    let path = dir.path().join("in.osm.pbf");
    for indexed in [true, false] {
        write_blobs(
            &path,
            &[Blob::Nodes(&[node(5)]), Blob::Ways(&[way(10, &[5])])],
            indexed,
        );
        let good = std::fs::read(&path).expect("read fixture");
        let frames = adversarial::locate_blobs(&good);
        for (what, len, ends_well) in [
            ("whole", good.len(), true),
            ("cut in the way blob", frames[2].blob_end - 1, false),
            ("cut in the node blob", frames[1].blob_end - 1, false),
        ] {
            std::fs::write(&path, &good[..len]).expect("write fixture");
            let sink = std::sync::Arc::new(Scans::default());
            let host = pbfhogg::host::Host {
                invocation: pbfhogg::host::Invocation::with_sink(std::sync::Arc::clone(&sink)
                    as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>),
                ..crate::common::test_host()
            };
            let outcomes = pbfhogg::inspect::check_ids_and_references(
                &path,
                &Default::default(),
                &Default::default(),
                &host,
            );
            assert_eq!(outcomes.is_ok(), ends_well, "{what}, indexed {indexed}");
            assert_eq!(
                *sink.0.lock().expect("sink"),
                ["CHECKPAIR_SCAN_START", "CHECKPAIR_SCAN_END"],
                "{what}, indexed {indexed}"
            );
        }
    }
}

/// An error of the pass that looks for duplicates does not cost the reference
/// check its outcome either. That pass reads blobs that could be read before, so
/// the file is cut short when it starts.
#[test]
fn the_pair_keeps_a_finished_reference_check_beside_a_failed_duplicate_pass() {
    use crate::common::adversarial;

    struct CutShort {
        path: std::path::PathBuf,
        len: u64,
    }
    impl pbfhogg::debug::InstrumentSink for CutShort {
        fn marker(&self, name: &str) {
            if name == "VERIFYIDS_DUPLICATES_START" {
                let file = std::fs::File::options().write(true).open(&self.path);
                file.and_then(|file| file.set_len(self.len))
                    .expect("cut the fixture short");
            }
        }
        fn counter(&self, _: &str, _: i64) {}
    }
    let dir = crate::common::test_scratch();
    for indexed in [true, false] {
        let twice = dir.path().join("twice.osm.pbf");
        write_blobs(
            &twice,
            &[
                Blob::Nodes(&[node(5)]),
                Blob::Nodes(&[node(5)]),
                Blob::Ways(&[way(10, &[5])]),
            ],
            indexed,
        );
        let bytes = std::fs::read(&twice).expect("read fixture");
        let sink = CutShort {
            path: twice.clone(),
            len: adversarial::locate_blobs(&bytes)[1].frame_start as u64,
        };
        let host = pbfhogg::host::Host {
            invocation: pbfhogg::host::Invocation::with_sink(std::sync::Arc::new(sink)),
            ..crate::common::test_host()
        };
        let outcomes = pbfhogg::inspect::check_ids_and_references(
            &twice,
            &pbfhogg::inspect::CheckIdsOptions {
                find_duplicates: true,
                ..Default::default()
            },
            &Default::default(),
            &host,
        )
        .expect("the reference check has an outcome");
        let error = outcomes.ids.expect_err("the second read fails");
        assert!(
            matches!(error.blob_index(), Some(1 | 2)),
            "indexed {indexed}: {error}"
        );
        let references = outcomes.references.expect("it had ended");
        assert!(references.passed(), "indexed {indexed}");
    }
}
