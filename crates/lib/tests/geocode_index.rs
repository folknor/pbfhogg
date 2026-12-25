//! Reverse-geocode coverage on synthetic inputs.
//!
//! The index builder lives behind the `geocode-builder` feature (and the
//! reader behind `geocode-reader`, which that enables). Builder/query
//! integration lives here; independently encoded reader fixtures live in
//! `geocode_reader.rs`.

use std::path::Path;

use crate::common::{
    TestMember, TestNode, TestRelation, TestWay, write_synthetic_indexed_input,
    write_test_pbf_sorted,
};
use pbfhogg::MemberId;

/// Build an index into `output_dir`, replacing an existing one when
/// `overwrite` is set: the output is checked and staged first, exactly as
/// the CLI does, then handed to the builder, which publishes it.
pub(crate) fn build_index<'a>(
    input: impl Into<pbfhogg::read::input::InputSource<'a>>,
    config: &pbfhogg::geocode_index::builder::BuildConfig,
    output_dir: &Path,
    overwrite: bool,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<pbfhogg::geocode_index::builder::BuildStats> {
    let output = pbfhogg::geocode_index::builder::index_output(
        output_dir,
        pbfhogg::Overwrite::from_flag(overwrite),
        &host.diagnostics,
    )?;
    pbfhogg::geocode_index::builder::build_geocode_index(
        input,
        config,
        output,
        host,
        crate::common::scratch_in(output_dir.parent().unwrap_or(Path::new("."))),
    )
}

fn assert_invalid_queries_are_rejected(reader: &pbfhogg::geocode_index::reader::Reader) {
    use pbfhogg::geocode_index::reader::QueryError;

    assert!(matches!(
        reader.query(f64::NAN, 12.0),
        Err(QueryError::NonFiniteLatitude(value)) if value.is_nan()
    ));
    assert!(matches!(
        reader.query(55.0, f64::INFINITY),
        Err(QueryError::NonFiniteLongitude(value)) if value.is_infinite()
    ));
    assert_eq!(
        reader
            .query(90.000_000_1, 100.0)
            .expect_err("invalid latitude"),
        QueryError::LatitudeOutOfRange(90.000_000_1)
    );
    assert_eq!(
        reader
            .candidates(80.0, -180.000_000_1)
            .expect_err("invalid longitude"),
        QueryError::LongitudeOutOfRange(-180.000_000_1)
    );
}

fn write_synthetic_admin_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 10,
                lat: 556_990_000,
                lon: 124_990_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 11,
                lat: 556_990_000,
                lon: 125_020_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 12,
                lat: 557_010_000,
                lon: 125_020_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 13,
                lat: 557_010_000,
                lon: 124_990_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 20,
            refs: vec![10, 11, 12, 13, 10],
            tags: vec![],
            meta: None,
        }],
        &[TestRelation {
            id: 30,
            members: vec![TestMember {
                id: MemberId::Way(20),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Syntheticland"),
                ("ISO3166-1:alpha2", "SL"),
            ],
            meta: None,
        }],
    );
}

#[allow(clippy::too_many_lines)]
fn write_synthetic_nested_admin_same_level_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 40,
                lat: 556_980_000,
                lon: 124_980_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 41,
                lat: 556_980_000,
                lon: 125_030_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 42,
                lat: 557_020_000,
                lon: 125_030_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 43,
                lat: 557_020_000,
                lon: 124_980_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 44,
                lat: 556_995_000,
                lon: 124_995_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 45,
                lat: 556_995_000,
                lon: 125_015_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 46,
                lat: 557_005_000,
                lon: 125_015_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 47,
                lat: 557_005_000,
                lon: 124_995_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestWay {
                id: 50,
                refs: vec![40, 41, 42, 43, 40],
                tags: vec![],
                meta: None,
            },
            TestWay {
                id: 51,
                refs: vec![44, 45, 46, 47, 44],
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestRelation {
                id: 60,
                members: vec![TestMember {
                    id: MemberId::Way(50),
                    role: "outer",
                }],
                tags: vec![
                    ("type", "boundary"),
                    ("boundary", "administrative"),
                    ("admin_level", "8"),
                    ("name", "Bigshire"),
                ],
                meta: None,
            },
            TestRelation {
                id: 61,
                members: vec![TestMember {
                    id: MemberId::Way(51),
                    role: "outer",
                }],
                tags: vec![
                    ("type", "boundary"),
                    ("boundary", "administrative"),
                    ("admin_level", "8"),
                    ("name", "Smallshire"),
                ],
                meta: None,
            },
        ],
    );
}

fn write_synthetic_admin_with_hole_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 70,
                lat: 556_990_000,
                lon: 124_990_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 71,
                lat: 556_990_000,
                lon: 125_020_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 72,
                lat: 557_010_000,
                lon: 125_020_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 73,
                lat: 557_010_000,
                lon: 124_990_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 74,
                lat: 556_997_000,
                lon: 124_997_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 75,
                lat: 556_997_000,
                lon: 125_013_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 76,
                lat: 557_003_000,
                lon: 125_013_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 77,
                lat: 557_003_000,
                lon: 124_997_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestWay {
                id: 80,
                refs: vec![70, 71, 72, 73, 70],
                tags: vec![],
                meta: None,
            },
            TestWay {
                id: 81,
                refs: vec![74, 75, 76, 77, 74],
                tags: vec![],
                meta: None,
            },
        ],
        &[TestRelation {
            id: 90,
            members: vec![
                TestMember {
                    id: MemberId::Way(80),
                    role: "outer",
                },
                TestMember {
                    id: MemberId::Way(81),
                    role: "inner",
                },
            ],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "6"),
                ("name", "Holeland"),
            ],
            meta: None,
        }],
    );
}

/// A single admin polygon large enough to span many admin S2 cells. Pass 3
/// seeds its flood fill from every non-edge neighbor of an edge cell whose
/// center lies inside the polygon. This fixture checks that the interior
/// flag decides containment only in its own cell: a query just outside the
/// boundary must not be attributed to the polygon via an adjacent
/// interior-flagged cell.
///
/// Axis-aligned square: latitude 54.0..57.0, longitude 10.0..13.0 (each side
/// ~3 degrees, hundreds of km - far wider than one ~8 km level-10 admin cell).
fn write_synthetic_large_admin_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 100,
                lat: 540_000_000,
                lon: 100_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 101,
                lat: 540_000_000,
                lon: 130_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 102,
                lat: 570_000_000,
                lon: 130_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 103,
                lat: 570_000_000,
                lon: 100_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 110,
            refs: vec![100, 101, 102, 103, 100],
            tags: vec![],
            meta: None,
        }],
        &[TestRelation {
            id: 120,
            members: vec![TestMember {
                id: MemberId::Way(110),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Bigland"),
                ("ISO3166-1:alpha2", "BL"),
            ],
            meta: None,
        }],
    );
}

fn write_synthetic_interpolation_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 100,
                lat: 557_000_000,
                lon: 125_000_000,
                tags: vec![("addr:housenumber", "10"), ("addr:street", "Interp Street")],
                meta: None,
            },
            TestNode {
                id: 101,
                lat: 557_000_000,
                lon: 125_060_000,
                tags: vec![("addr:housenumber", "30"), ("addr:street", "Interp Street")],
                meta: None,
            },
        ],
        &[TestWay {
            id: 200,
            refs: vec![100, 101],
            tags: vec![
                ("addr:interpolation", "even"),
                ("addr:street", "Interp Street"),
            ],
            meta: None,
        }],
        &[],
    );
}

fn write_synthetic_unresolved_interpolation_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 110,
                lat: 557_000_000,
                lon: 125_000_000,
                tags: vec![
                    ("addr:housenumber", "10"),
                    ("addr:street", "Missing End Street"),
                ],
                meta: None,
            },
            TestNode {
                id: 111,
                lat: 557_000_000,
                lon: 125_060_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 210,
            refs: vec![110, 111],
            tags: vec![
                ("addr:interpolation", "all"),
                ("addr:street", "Missing End Street"),
            ],
            meta: None,
        }],
        &[],
    );
}

/// An interpolation way spanning the antimeridian: 179.9E to 179.9W, a
/// segment 0.2 degrees wide whose midpoint is at +/-180, not at 0.
fn write_synthetic_antimeridian_interpolation_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 120,
                lat: 0,
                lon: 1_799_000_000,
                tags: vec![
                    ("addr:housenumber", "10"),
                    ("addr:street", "Dateline Street"),
                ],
                meta: None,
            },
            TestNode {
                id: 121,
                lat: 0,
                lon: -1_799_000_000,
                tags: vec![
                    ("addr:housenumber", "30"),
                    ("addr:street", "Dateline Street"),
                ],
                meta: None,
            },
        ],
        &[TestWay {
            id: 220,
            refs: vec![120, 121],
            tags: vec![
                ("addr:interpolation", "even"),
                ("addr:street", "Dateline Street"),
            ],
            meta: None,
        }],
        &[],
    );
}

/// A near `all` interpolation way plus a farther resolvable `even` one. With
/// `near_end` None the near way is UNRESOLVABLE (node 131 carries no house
/// number, so the way's end number stays 0); with a number it resolves
/// 10..that. The near way is inside the fine radius, the far one only inside
/// coarse.
fn write_synthetic_shadowed_interpolation_input(path: &Path, near_end: Option<&'static str>) {
    let near_end_tags = match near_end {
        Some(number) => vec![("addr:housenumber", number), ("addr:street", "Near Street")],
        None => vec![],
    };
    write_test_pbf_sorted(
        path,
        &[
            // ~10 m north of the query point.
            TestNode {
                id: 130,
                lat: 557_000_898,
                lon: 125_000_000,
                tags: vec![("addr:housenumber", "10"), ("addr:street", "Near Street")],
                meta: None,
            },
            TestNode {
                id: 131,
                lat: 557_000_898,
                lon: 125_060_000,
                tags: near_end_tags,
                meta: None,
            },
            // ~100 m north of the query point: fully resolvable.
            TestNode {
                id: 132,
                lat: 557_008_983,
                lon: 125_000_000,
                tags: vec![("addr:housenumber", "10"), ("addr:street", "Far Street")],
                meta: None,
            },
            TestNode {
                id: 133,
                lat: 557_008_983,
                lon: 125_060_000,
                tags: vec![("addr:housenumber", "30"), ("addr:street", "Far Street")],
                meta: None,
            },
        ],
        &[
            TestWay {
                id: 230,
                refs: vec![130, 131],
                tags: vec![
                    ("addr:interpolation", "all"),
                    ("addr:street", "Near Street"),
                ],
                meta: None,
            },
            TestWay {
                id: 231,
                refs: vec![132, 133],
                tags: vec![
                    ("addr:interpolation", "even"),
                    ("addr:street", "Far Street"),
                ],
                meta: None,
            },
        ],
        &[],
    );
}

fn write_synthetic_postal_boundary_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 300,
                lat: 556_990_000,
                lon: 124_990_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 301,
                lat: 556_990_000,
                lon: 125_020_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 302,
                lat: 557_010_000,
                lon: 125_020_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 303,
                lat: 557_010_000,
                lon: 124_990_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 310,
            refs: vec![300, 301, 302, 303, 300],
            tags: vec![],
            meta: None,
        }],
        &[TestRelation {
            id: 320,
            members: vec![TestMember {
                id: MemberId::Way(310),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "postal_code"),
                ("postal_code", "4242"),
            ],
            meta: None,
        }],
    );
}

#[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
fn generate_nonzero_nodes(count: usize, start_id: i64) -> Vec<TestNode<'static>> {
    (0..count)
        .map(|i| TestNode {
            id: start_id + i as i64,
            lat: 557_000_000 + (i % 1000) as i32,
            lon: 125_000_000 + (i / 1000) as i32,
            tags: vec![],
            meta: None,
        })
        .collect()
}

// The u16 overflow fixtures below are all 65 536 (u16::MAX + 1) wide on
// purpose. The caps are on-disk format widths (`ListCount`, `node_count:
// u16`), not tunables, so a lowered test cap would refuse representable data
// and bypass the real `try_from` that fails; the six refusals together cost
// about a second in the debug test build.
#[allow(clippy::cast_possible_wrap)]
fn write_oversized_street_input(path: &Path) {
    let node_count = 65_536;
    let nodes = generate_nonzero_nodes(node_count, 1);
    let refs: Vec<i64> = (1..=node_count).map(|id| id as i64).collect();

    write_test_pbf_sorted(
        path,
        &nodes,
        &[TestWay {
            id: 400,
            refs,
            tags: vec![("highway", "residential"), ("name", "Huge Street")],
            meta: None,
        }],
        &[],
    );
}

#[allow(clippy::cast_possible_wrap)]
fn write_oversized_interpolation_input(path: &Path) {
    let node_count = 65_536;
    let nodes = generate_nonzero_nodes(node_count, 1);
    let refs: Vec<i64> = (1..=node_count).map(|id| id as i64).collect();

    write_test_pbf_sorted(
        path,
        &nodes,
        &[TestWay {
            id: 410,
            refs,
            tags: vec![
                ("addr:interpolation", "all"),
                ("addr:street", "Huge Interp Street"),
            ],
            meta: None,
        }],
        &[],
    );
}

/// Tier B5b fixture: 65 536 tiny streets all sharing the same two
/// nodes, so every street's single segment lands in the same S2
/// cell. Triggers the per-cell street u16 cap at
/// `encode_list` in `crates/lib/src/geocode_index/builder/pass3.rs`.
#[allow(clippy::cast_possible_wrap)]
fn write_street_cell_overflow_input(path: &Path) {
    let nodes = vec![
        TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 2,
            lat: 557_000_010,
            lon: 125_000_010,
            tags: vec![],
            meta: None,
        },
    ];
    let names: Vec<String> = (0..65_536u32).map(|i| format!("Street{i}")).collect();
    let ways: Vec<TestWay> = (0..65_536u32)
        .zip(&names)
        .map(|(i, name)| TestWay {
            id: 1_000 + i64::from(i),
            refs: vec![1, 2],
            tags: vec![("highway", "residential"), ("name", name.as_str())],
            meta: None,
        })
        .collect();
    write_test_pbf_sorted(path, &nodes, &ways, &[]);
}

/// Tier B5b fixture: 65 536 tiny interpolation ways all sharing the
/// same two nodes, so every interp way's single segment lands in
/// the same S2 cell. Triggers the per-cell interp u16 cap at
/// `encode_list` in `crates/lib/src/geocode_index/builder/pass3.rs`.
#[allow(clippy::cast_possible_wrap)]
fn write_interp_cell_overflow_input(path: &Path) {
    let nodes = vec![
        TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![("addr:housenumber", "1"), ("addr:street", "Interp")],
            meta: None,
        },
        TestNode {
            id: 2,
            lat: 557_000_010,
            lon: 125_000_010,
            tags: vec![("addr:housenumber", "3"), ("addr:street", "Interp")],
            meta: None,
        },
    ];
    let ways: Vec<TestWay> = (0..65_536u32)
        .map(|i| TestWay {
            id: 1_000 + i64::from(i),
            refs: vec![1, 2],
            tags: vec![("addr:interpolation", "all"), ("addr:street", "Interp")],
            meta: None,
        })
        .collect();
    write_test_pbf_sorted(path, &nodes, &ways, &[]);
}

/// Tier B5 fixture: 65 536 admin relations all referencing the same
/// tiny outer ring, forcing every polygon's bbox into one S2 cell.
/// Each relation gets a unique `name` so it counts as a distinct
/// admin polygon. Triggers the per-cell admin u16 cap at
/// `write_admin_index` in `crates/lib/src/geocode_index/builder/admin.rs`.
#[allow(clippy::cast_possible_wrap)]
fn write_admin_cell_overflow_input(path: &Path) {
    // Tiny closed ring: 4 nodes around (55.7, 12.5).
    let nodes = vec![
        TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 2,
            lat: 557_000_010,
            lon: 125_000_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 3,
            lat: 557_000_010,
            lon: 125_000_010,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 4,
            lat: 557_000_000,
            lon: 125_000_010,
            tags: vec![],
            meta: None,
        },
    ];
    // Closed way: ring of the 4 nodes.
    let ways = vec![TestWay {
        id: 100,
        refs: vec![1, 2, 3, 4, 1],
        tags: vec![],
        meta: None,
    }];
    // 65 536 admin relations, all referencing the same outer way.
    // Names are owned for this write and borrowed by the fixtures, so every
    // distinct polygon name is reclaimed when fixture construction returns.
    let names: Vec<String> = (0..65_536u32).map(|i| format!("Polygon{i}")).collect();
    let relations: Vec<TestRelation> = (0..65_536u32)
        .zip(&names)
        .map(|(i, name)| TestRelation {
            id: 1_000 + i64::from(i),
            members: vec![TestMember {
                id: MemberId::Way(100),
                role: "outer",
            }],
            tags: vec![
                ("boundary", "administrative"),
                ("admin_level", "8"),
                ("name", name.as_str()),
                ("type", "boundary"),
            ],
            meta: None,
        })
        .collect();

    write_test_pbf_sorted(path, &nodes, &ways, &relations);
}

fn write_addr_cell_overflow_input(path: &Path) {
    let node_count = 65_536;
    let nodes: Vec<TestNode> = (0..node_count)
        .map(|i| TestNode {
            id: 1 + i as i64,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![
                ("addr:housenumber", "1"),
                ("addr:street", "Dense Address Cell"),
            ],
            meta: None,
        })
        .collect();

    write_test_pbf_sorted(path, &nodes, &[], &[]);
}

#[test]
fn synthetic_build_query_matches_low_level_api() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_indexed_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.addr_points, 1,
        "synthetic fixture has one address node"
    );
    assert_eq!(
        stats.street_ways, 1,
        "synthetic fixture has one named street way"
    );
    assert_eq!(
        stats.interp_ways, 0,
        "synthetic fixture has no interpolation ways"
    );
    assert_eq!(
        stats.admin_polygons, 0,
        "synthetic fixture has no admin relations"
    );
    assert_eq!(
        stats.smoke_test,
        pbfhogg::geocode_index::builder::SmokeOutcome::Passed
    );

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    assert_invalid_queries_are_rejected(&reader);

    let result = reader.query(55.70005, 12.5005).expect("valid query");
    let addr = result
        .address
        .as_ref()
        .expect("query should find the address");
    assert_eq!(addr.house_number, "10");
    assert_eq!(addr.street, Some("Main Street"));
    assert_eq!(addr.postcode, Some("1234"));
    let street = result
        .street
        .as_ref()
        .expect("query should find the street");
    assert_eq!(street.name, "Main Street");
    assert!(
        result.interpolation.is_none(),
        "fixture has no interpolation data"
    );
    assert!(result.admin.is_empty(), "fixture has no admin polygons");

    let via_candidates = reader
        .candidates(55.70005, 12.5005)
        .expect("valid query")
        .into_result();
    let cand_addr = via_candidates
        .address
        .as_ref()
        .expect("candidates should find the address");
    assert_eq!(cand_addr.house_number, "10");
    assert_eq!(cand_addr.street, Some("Main Street"));
    assert_eq!(cand_addr.postcode, Some("1234"));
    let cand_street = via_candidates
        .street
        .as_ref()
        .expect("candidates should find the street");
    assert_eq!(cand_street.name, "Main Street");
    assert!(
        via_candidates.interpolation.is_none(),
        "fixture has no interpolation data"
    );
    assert!(
        via_candidates.admin.is_empty(),
        "fixture has no admin polygons"
    );

    let far = reader.query(0.0, 0.0).expect("valid query");
    assert!(
        far.address.is_none(),
        "far-away query must not invent an address"
    );
    assert!(
        far.street.is_none(),
        "far-away query must not invent a street"
    );
    assert!(
        far.interpolation.is_none(),
        "far-away query must not invent interpolation"
    );
    assert!(far.admin.is_empty(), "far-away query must not invent admin");
}

/// PBF strings are length-delimited and may hold a NUL byte. The index stores
/// every value whole, so an answer is the tag value itself, not the prefix
/// before its first NUL.
#[test]
fn tag_values_holding_a_nul_are_answered_whole() {
    let node = |id, lat, lon, tags| TestNode {
        id,
        lat,
        lon,
        tags,
        meta: None,
    };
    let nodes = [
        node(1, 557_000_000, 125_000_000, vec![]),
        node(2, 557_000_000, 125_010_000, vec![]),
        node(
            3,
            557_000_500,
            125_005_000,
            vec![
                ("addr:housenumber", "10\0a"),
                ("addr:street", "Main\0Street"),
                ("addr:postcode", "12\x0034"),
            ],
        ),
    ];
    let ways = [TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![("highway", "residential"), ("name", "Main\0Street")],
        meta: None,
    }];
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &ways);

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let result = reader.query(55.70005, 12.5005).expect("valid query");
    let addr = result.address.as_ref().expect("the address is indexed");
    assert_eq!(addr.house_number, "10\0a");
    assert_eq!(addr.street, Some("Main\0Street"));
    assert_eq!(addr.postcode, Some("12\x0034"));
    let street = result.street.as_ref().expect("the street is indexed");
    assert_eq!(street.name, "Main\0Street");
}

#[test]
fn null_island_street_vertex_is_not_treated_as_absent() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_test_pbf_sorted(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 0,
                lon: 0,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 0,
                lon: 10_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "residential"), ("name", "Null Island Road")],
            meta: None,
        }],
        &[],
    );
    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("Null Island is a real coordinate");
    assert_eq!(stats.street_ways, 1);
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("open index");
    let result = reader.query(0.0, 0.0).expect("valid query");
    assert_eq!(
        result.street.expect("street at Null Island").name,
        "Null Island Road"
    );
}

/// A node ID far enough above the others to land in a different 4 MB
/// `IdSet` chunk (2^25 IDs each), which is what made Pass 1.5's
/// `set_atomic` panic when its pre-allocation bound understated it.
const HIGH_NODE_ID: i64 = 50_000_000;

fn street_nodes(ids: &[i64]) -> Vec<TestNode<'static>> {
    ids.iter()
        .zip(0i32..)
        .map(|(&id, i)| TestNode {
            id,
            lat: 557_000_000,
            lon: 125_000_000 + i * 5_000,
            tags: vec![],
            meta: None,
        })
        .collect()
}

fn street_way(refs: Vec<i64>) -> TestWay<'static> {
    TestWay {
        id: 10,
        refs,
        tags: vec![("highway", "residential"), ("name", "Main Street")],
        meta: None,
    }
}

/// Vertices written for all street ways of the index in `index_dir`.
fn street_vertex_count(index_dir: &Path) -> u64 {
    use pbfhogg::geocode_index::format::{FILE_STREET_NODES, NodeCoord};
    let len = std::fs::metadata(index_dir.join(FILE_STREET_NODES))
        .expect("stat street nodes")
        .len();
    len / u64::try_from(NodeCoord::SIZE).expect("record size fits u64")
}

fn build_into(
    input: &Path,
    index_dir: &Path,
    force: bool,
) -> pbfhogg::geocode_index::builder::BuildStats {
    build_index(
        input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: force,
            ..Default::default()
        },
        index_dir,
        force,
        &crate::common::test_host(),
    )
    .expect("build must succeed")
}

/// Indexdata whose node `max_id` understates the blob's real IDs. Pass 1.5
/// sized its referenced-node set from that claim, so a way ref to the
/// node above it used to panic inside the scan's `thread::scope` and take
/// the library down with it. It has to be a reported error naming the
/// metadata, not a panic and not a silently shortened street.
#[test]
fn understated_node_max_id_is_an_error_not_a_panic() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");
    write_test_pbf_sorted(
        &honest,
        &street_nodes(&[1, 2, HIGH_NODE_ID]),
        &[street_way(vec![1, 2, HIGH_NODE_ID])],
        &[],
    );

    // Non-regression first: the honest file builds, so the failure below is
    // about the forged claim and not the fixture shape.
    let honest_index = dir.path().join("honest-index");
    let stats = build_into(&honest, &honest_index, false);
    assert_eq!(stats.street_ways, 1);
    assert_eq!(street_vertex_count(&honest_index), 3);

    // Blob 1 is the node blob (blob 0 is the OsmHeader). Claim its last node
    // is 2 while the payload still holds HIGH_NODE_ID.
    let bytes = std::fs::read(&honest).expect("read fixture");
    let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |ix| {
        assert_eq!(ix.len(), 42, "fixture blob must carry a v3 index");
        ix[10..18].copy_from_slice(&2i64.to_le_bytes());
    });
    std::fs::write(&lying, forged).expect("write forged");

    let err = build_index(
        &lying,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &dir.path().join("lying-index"),
        false,
        &crate::common::test_host(),
    )
    .expect_err("an understated node max_id must fail the build");
    let msg = err.to_string();
    assert!(
        msg.contains(&format!("node {HIGH_NODE_ID} exceeds the node-ID bound 2")),
        "error should name the node and the understated bound; got: {msg}"
    );
}

/// An all-negative file: the boundary `r-30` over the negative way `w-20`,
/// whose ring runs over negative nodes, beside a street `w-21` holding a
/// dangling ref `-50` below every node present (inside the ring it would
/// leave the boundary incomplete and withhold the relation). It answers
/// like its positive counterpart, and an
/// understated negative `max_id` claim is refused at Pass 2a as a positive
/// one is (the bound is the numeric maximum, not floored at zero).
#[test]
fn negative_admin_way_over_negative_nodes_answers_and_bounds_hold() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let ring = [
        (-10, 556_990_000, 124_990_000),
        (-11, 556_990_000, 125_020_000),
        (-12, 557_010_000, 125_020_000),
        (-13, 557_010_000, 124_990_000),
    ];
    let nodes: Vec<TestNode<'_>> = ring
        .iter()
        .map(|&(id, lat, lon)| TestNode {
            id,
            lat,
            lon,
            tags: vec![],
            meta: None,
        })
        .collect();
    write_test_pbf_sorted(
        &input,
        &nodes,
        &[
            TestWay {
                id: -21,
                refs: vec![-10, -11, -50],
                tags: vec![("highway", "residential"), ("name", "Negative Road")],
                meta: None,
            },
            TestWay {
                id: -20,
                refs: vec![-10, -11, -12, -13, -10],
                tags: vec![],
                meta: None,
            },
        ],
        &[TestRelation {
            id: -30,
            members: vec![TestMember {
                id: MemberId::Way(-20),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Negativeland"),
            ],
            meta: None,
        }],
    );
    let index_dir = dir.path().join("index");
    let stats = build_into(&input, &index_dir, false);
    assert_eq!(stats.admin_polygons, 1);
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("open");
    let inside = reader.query(55.7000, 12.5005).expect("valid query");
    assert_eq!(
        inside
            .admin
            .iter()
            .map(|a| (a.admin_level, a.name))
            .collect::<Vec<_>>(),
        vec![(2, "Negativeland")]
    );
    let outside = reader.query(55.7020, 12.5005).expect("valid query");
    assert!(outside.admin.is_empty());

    // Blob 1 is the node blob. Claim its last node is -12 while the
    // payload still holds -10.
    let bytes = std::fs::read(&input).expect("read fixture");
    let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |ix| {
        assert_eq!(ix.len(), 42, "fixture blob must carry a v3 index");
        ix[10..18].copy_from_slice(&(-12i64).to_le_bytes());
    });
    let lying = dir.path().join("lying.osm.pbf");
    std::fs::write(&lying, forged).expect("write forged");
    let err = build_index(
        &lying,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &dir.path().join("lying-index"),
        false,
        &crate::common::test_host(),
    )
    .expect_err("an understated negative node max_id must fail the build");
    let msg = err.to_string();
    assert!(
        // -10 and -11 are both above the forged bound; either may be met
        // first.
        msg.contains("node -10 exceeds the node-ID bound -12")
            || msg.contains("node -11 exceeds the node-ID bound -12"),
        "error should name the node and the understated bound; got: {msg}"
    );
}

/// A way ref above every node in the file is a dangling ref (a simple
/// extract keeps ways whose nodes it cut away), not an error: the street
/// keeps the vertices it has. This used to panic in Pass 1.5 for the same
/// reason as the understated-indexdata case.
#[test]
fn dangling_ref_above_every_node_id_is_dropped_not_fatal() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_test_pbf_sorted(
        &input,
        &street_nodes(&[1, 2]),
        &[street_way(vec![1, 2, HIGH_NODE_ID])],
        &[],
    );
    let stats = build_into(&input, &index_dir, false);
    assert_eq!(stats.street_ways, 1);
    assert_eq!(
        street_vertex_count(&index_dir),
        2,
        "the street keeps exactly its two present nodes"
    );
}

/// A node missing from the middle of a way never joins its neighbours:
/// refs `1, 2, missing, 3, 4` give the street the segments `1-2` and `3-4`,
/// as two records, and no `2-3` chord a query could land on at zero
/// distance. A building whose footprint lacks a node has no mean of its
/// nodes and gives no address point.
#[test]
fn a_missing_mid_way_node_splits_the_street_and_refuses_the_building() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    let node = |id, lon| TestNode {
        id,
        lat: 557_000_000,
        lon,
        tags: vec![],
        meta: None,
    };
    let nodes = vec![
        node(1, 125_000_000),
        node(2, 125_001_000),
        node(3, 125_030_000),
        node(4, 125_031_000),
    ];
    write_test_pbf_sorted(
        &input,
        &nodes,
        &[
            street_way(vec![1, 2, 99, 3, 4]),
            TestWay {
                id: 11,
                refs: vec![1, 2, 99, 1],
                tags: vec![
                    ("building", "yes"),
                    ("addr:housenumber", "7"),
                    ("addr:street", "Main Street"),
                ],
                meta: None,
            },
        ],
        &[],
    );
    let stats = build_into(&input, &index_dir, false);
    assert_eq!(stats.street_ways, 2, "one street record per resolved run");
    assert_eq!(street_vertex_count(&index_dir), 4);
    assert_eq!(stats.addr_points, 0, "an incomplete footprint has no mean");

    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("open");
    // On the would-be chord, about 90 m from node 2 and 940 m from node 3.
    let result = reader.query(55.7, 12.5015).expect("valid query");
    let street = result.street.expect("the real segment 1-2 is in range");
    assert_eq!(street.name, "Main Street");
    assert!(
        street.distance_m > 50.0,
        "no segment may span the missing node: {street:?}"
    );
}

/// A building across the antimeridian is placed beside it, on the short arc,
/// and no stray point lands near longitude 0 at its latitude.
#[test]
fn a_building_across_the_antimeridian_is_placed_beside_it() {
    let node = |id, lat, lon| TestNode {
        id,
        lat,
        lon,
        tags: vec![],
        meta: None,
    };
    let nodes = vec![
        node(1, -170_000_000, 1_799_999_000),
        node(2, -170_000_000, -1_799_999_000),
        node(3, -170_001_000, -1_799_999_000),
        node(4, -170_001_000, 1_799_999_000),
    ];
    let ways = vec![TestWay {
        id: 11,
        refs: vec![1, 2, 3, 4, 1],
        tags: vec![
            ("building", "yes"),
            ("addr:housenumber", "7"),
            ("addr:street", "Dateline Street"),
        ],
        meta: None,
    }];
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &ways);
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("open");

    let beside = reader.query(-17.00004, 179.99998).expect("valid query");
    let addr = beside
        .address
        .expect("the building answers beside the seam");
    assert_eq!(addr.house_number, "7");
    let greenwich = reader.query(-17.00004, 0.0).expect("valid query");
    assert!(
        greenwich.address.is_none(),
        "no address point near longitude 0: {:?}",
        greenwich.address
    );
}

/// A boundary ring with a node missing from its middle is not closed over the
/// gap into a smaller ring: the relation contributes no area, and a query
/// inside the shortcut ring answers no admin level.
#[test]
fn a_boundary_with_a_missing_ring_node_contributes_no_area() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    let node = |id, lat, lon| TestNode {
        id,
        lat,
        lon,
        tags: vec![],
        meta: None,
    };
    let nodes = vec![
        node(10, 556_990_000, 124_990_000),
        node(11, 556_990_000, 125_020_000),
        node(12, 557_010_000, 125_020_000),
        node(13, 557_010_000, 124_990_000),
    ];
    write_test_pbf_sorted(
        &input,
        &nodes,
        &[
            street_way(vec![10, 11]),
            TestWay {
                id: 20,
                refs: vec![10, 11, 12, 50, 13, 10],
                tags: vec![],
                meta: None,
            },
        ],
        &[TestRelation {
            id: 30,
            members: vec![TestMember {
                id: MemberId::Way(20),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Shortcutland"),
            ],
            meta: None,
        }],
    );
    let stats = build_into(&input, &index_dir, false);
    assert_eq!(stats.admin_polygons, 0);
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("open");
    let inside = reader.query(55.7000, 12.5005).expect("valid query");
    assert!(inside.admin.is_empty(), "{:?}", inside.admin);
}

/// One way of [`write_located_input`]: ID, tags, refs and its inline
/// coordinates in decimicrodegrees (empty for a way without coordinate
/// arrays).
type LocatedTestWay<'a> = (i64, &'a [(&'a str, &'a str)], &'a [i64], &'a [(i32, i32)]);

/// One node of [`write_located_input`]: ID, latitude, longitude, tags.
type LocatedTestNode<'a> = (i64, i32, i32, &'a [(&'a str, &'a str)]);

type LocatedWriter = pbfhogg::writer::PbfWriter<std::io::BufWriter<std::fs::File>>;

/// A writer of a sorted input, its header written, declaring
/// `LocationsOnWays` when `declare` is set.
fn located_writer(path: &Path, declare: bool) -> LocatedWriter {
    use pbfhogg::block_builder::HeaderBuilder;
    let mut writer = pbfhogg::writer::PbfWriter::new(
        std::io::BufWriter::new(std::fs::File::create(path).expect("create input")),
        pbfhogg::writer::Compression::None,
    );
    let mut header = HeaderBuilder::new().sorted();
    if declare {
        header = header.optional_feature("LocationsOnWays");
    }
    writer
        .write_header(&header.build().expect("header"))
        .expect("write header");
    writer
}

/// Write the ways (ID, tags, refs, inline coordinates) as one indexed block.
fn write_way_block(writer: &mut LocatedWriter, ways: &[LocatedTestWay<'_>]) {
    let mut block = pbfhogg::block_builder::BlockBuilder::new();
    for &(id, tags, refs, locations) in ways {
        if locations.is_empty() {
            block.add_way(id, tags.iter().copied(), refs, None);
        } else {
            block.add_way_with_locations(id, tags.iter().copied(), refs, locations, None);
        }
    }
    let bytes = block.take().expect("way block").expect("ways");
    writer.write_primitive_block(bytes).expect("write ways");
}

/// Write one admin level 2 boundary named `name` over the outer `ways`.
fn write_boundary_block(
    writer: &mut LocatedWriter,
    id: i64,
    name: &str,
    ways: &[i64],
    indexed: bool,
) {
    use pbfhogg::block_builder::{BlockBuilder, MemberData};
    let members: Vec<MemberData> = ways
        .iter()
        .map(|&way| MemberData {
            id: MemberId::Way(way),
            role: "outer",
        })
        .collect();
    let mut block = BlockBuilder::new();
    block.add_relation(
        id,
        [
            ("type", "boundary"),
            ("boundary", "administrative"),
            ("admin_level", "2"),
            ("name", name),
        ],
        &members,
        None,
    );
    let bytes = block.take().expect("relation block").expect("relation");
    if indexed {
        writer.write_primitive_block(bytes).expect("write relation");
    } else {
        writer
            .write_primitive_block_no_indexdata(bytes)
            .expect("write relation");
    }
}

/// A sorted, indexed input declaring `LocationsOnWays`, as add-locations-to-
/// ways writes it: `nodes` (ID, latitude, longitude, tags) in one block,
/// then any `raw_node_blocks` as they are, then the ways, then one boundary
/// relation per entry of `boundaries` (ID, name, outer way IDs).
fn write_located_input(
    path: &Path,
    nodes: &[LocatedTestNode<'_>],
    raw_node_blocks: &[Vec<u8>],
    ways: &[LocatedTestWay<'_>],
    boundaries: &[(i64, &str, &[i64])],
) {
    use pbfhogg::block_builder::{BlockBuilder, MemberData};

    let mut writer = located_writer(path, true);
    let mut block = BlockBuilder::new();
    for &(id, lat, lon, tags) in nodes {
        block.add_node(id, lat, lon, tags.iter().copied(), None);
    }
    if let Some(bytes) = block.take().expect("node block") {
        writer.write_primitive_block(bytes).expect("write nodes");
    }
    for bytes in raw_node_blocks {
        writer
            .write_primitive_block(bytes)
            .expect("write raw nodes");
    }
    for &(id, tags, refs, locations) in ways {
        if locations.is_empty() {
            block.add_way(id, tags.iter().copied(), refs, None);
        } else {
            block.add_way_with_locations(id, tags.iter().copied(), refs, locations, None);
        }
    }
    if let Some(bytes) = block.take().expect("way block") {
        writer.write_primitive_block(bytes).expect("write ways");
    }
    for &(id, name, outers) in boundaries {
        let members: Vec<MemberData> = outers
            .iter()
            .map(|&way| MemberData {
                id: MemberId::Way(way),
                role: "outer",
            })
            .collect();
        block.add_relation(
            id,
            [
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", name),
            ],
            &members,
            None,
        );
    }
    if let Some(bytes) = block.take().expect("relation block") {
        writer
            .write_primitive_block(bytes)
            .expect("write relations");
    }
    writer.flush().expect("flush input");
}

const MAIN_STREET: &[(&str, &str)] = &[("highway", "residential"), ("name", "Main Street")];
/// A street, a building address and a boundary ring around them, in
/// decimicrodegrees near (55.7, 12.5).
const STREET_COORDS: [(i32, i32); 3] = [
    (557_000_000, 125_000_000),
    (557_000_000, 125_005_000),
    (557_000_000, 125_010_000),
];
const BUILDING_COORDS: [(i32, i32); 5] = [
    (557_000_500, 125_004_000),
    (557_000_500, 125_006_000),
    (557_000_800, 125_006_000),
    (557_000_800, 125_004_000),
    (557_000_500, 125_004_000),
];
const RING_COORDS: [(i32, i32); 5] = [
    (556_990_000, 124_990_000),
    (556_990_000, 125_020_000),
    (557_010_000, 125_020_000),
    (557_010_000, 124_990_000),
    (556_990_000, 124_990_000),
];

/// The street, building and boundary of the located fixtures, every
/// coordinate inline.
fn located_ways() -> Vec<LocatedTestWay<'static>> {
    const BUILDING: &[(&str, &str)] = &[
        ("building", "yes"),
        ("addr:housenumber", "7"),
        ("addr:street", "Main Street"),
    ];
    vec![
        (10, MAIN_STREET, &[1, 2, 3], &STREET_COORDS),
        (11, BUILDING, &[4, 5, 6, 7, 4], &BUILDING_COORDS),
        (20, &[], &[10, 11, 12, 13, 10], &RING_COORDS),
    ]
}

fn build_located(
    dir: &Path,
    name: &str,
) -> pbfhogg::Result<pbfhogg::geocode_index::builder::BuildStats> {
    build_index(
        &dir.join(format!("{name}.osm.pbf")),
        &pbfhogg::geocode_index::builder::BuildConfig::default(),
        &dir.join(format!("{name}-index")),
        false,
        &crate::common::test_host(),
    )
}

/// add-locations-to-ways keeps only tagged nodes by default, so a way's node
/// coordinates are often in the way alone. A file that declares
/// `LocationsOnWays` builds the whole index from them, node records or not,
/// and the same file with every node record builds the same index.
#[test]
fn a_located_input_builds_from_its_way_coordinates_without_node_records() {
    let dir = crate::common::test_scratch();
    let ways = located_ways();
    write_located_input(
        &dir.path().join("bare.osm.pbf"),
        &[],
        &[],
        &ways,
        &[(30, "Inlineland", &[20])],
    );
    let bare = build_located(dir.path(), "bare").expect("a located input builds");
    assert_eq!(
        (bare.street_ways, bare.addr_points, bare.admin_polygons),
        (1, 1, 1),
        "{bare:?}"
    );
    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&dir.path().join("bare-index")).expect("open");
    let answer = reader.query(55.70006, 12.5005).expect("valid query");
    assert_eq!(answer.street.expect("street").name, "Main Street");
    assert_eq!(answer.address.expect("building address").house_number, "7");
    assert_eq!(answer.admin.first().map(|a| a.name), Some("Inlineland"));

    // The same file holding every node record, at the coordinates its ways
    // carry, as add-locations-to-ways writes under --keep-untagged-nodes.
    let mut nodes: Vec<LocatedTestNode<'_>> = Vec::new();
    for &(_, _, refs, coords) in &ways {
        for (&id, &(lat, lon)) in refs.iter().zip(coords) {
            if !nodes.iter().any(|&(n, ..)| n == id) {
                nodes.push((id, lat, lon, &[][..]));
            }
        }
    }
    nodes.sort_unstable_by_key(|n| n.0);
    write_located_input(
        &dir.path().join("full.osm.pbf"),
        &nodes,
        &[],
        &ways,
        &[(30, "Inlineland", &[20])],
    );
    let full = build_located(dir.path(), "full").expect("agreeing sources build");
    assert_eq!(
        (full.street_ways, full.addr_points, full.admin_polygons),
        (bare.street_ways, bare.addr_points, bare.admin_polygons)
    );
}

/// Two ways carrying different coordinates for one node the input holds no
/// record of: the ring graph would keep whichever it met first, so the
/// build refuses.
#[test]
fn ways_disagreeing_on_a_shared_node_refuse_the_build() {
    let dir = crate::common::test_scratch();
    let moved = [(557_000_000, 125_000_000), (557_000_100, 125_005_000)];
    write_located_input(
        &dir.path().join("split.osm.pbf"),
        &[],
        &[],
        &[
            (10, MAIN_STREET, &[1, 2, 3], &STREET_COORDS),
            (12, MAIN_STREET, &[1, 2], &moved),
        ],
        &[],
    );
    let err = build_located(dir.path(), "split").expect_err("a disagreement refuses");
    let text = err.to_string();
    assert!(
        text.contains("node 2 has conflicting coordinates"),
        "{text}"
    );
}

/// A way whose inline copy of a node differs from that node's own record.
#[test]
fn an_inline_coordinate_disagreeing_with_its_node_record_refuses_the_build() {
    let dir = crate::common::test_scratch();
    write_located_input(
        &dir.path().join("stale.osm.pbf"),
        &[(2, 557_000_100, 125_005_000, &[])],
        &[],
        &[(10, MAIN_STREET, &[1, 2, 3], &STREET_COORDS)],
        &[],
    );
    let err = build_located(dir.path(), "stale").expect_err("a stale copy refuses");
    let text = err.to_string();
    assert!(
        text.contains("node 2 has conflicting coordinates"),
        "{text}"
    );
}

/// An inline coordinate of exactly 0,0 for a node with no record there
/// cannot be told from the placeholder written for an unlocated node, and
/// refuses. A node record that truncates to 0,0 (99 nanodegrees north)
/// witnesses it: add-locations-to-ways writes that node's copy as 0,0.
#[test]
fn an_inline_zero_needs_a_node_record_there() {
    let dir = crate::common::test_scratch();
    let ways: [LocatedTestWay<'_>; 1] = [(10, MAIN_STREET, &[1, 2], &[(0, 0), (0, 10_000)])];
    write_located_input(&dir.path().join("zero.osm.pbf"), &[], &[], &ways, &[]);
    let err = build_located(dir.path(), "zero").expect_err("an unwitnessed zero refuses");
    let text = err.to_string();
    assert!(text.contains("node 1 at exactly 0,0"), "{text}");

    let witness = crate::common::groups::framed_node_block(1, false, 99, Some(1), 0);
    write_located_input(
        &dir.path().join("witnessed.osm.pbf"),
        &[],
        &[witness],
        &ways,
        &[],
    );
    let stats = build_located(dir.path(), "witnessed").expect("a witnessed zero builds");
    assert_eq!(stats.street_ways, 1);
}

/// A street without coordinate arrays in a located file resolves each ref
/// from the one agreed coordinate of its node, wherever that came from: node
/// 2 has no record, and another kept way carries it.
#[test]
fn a_way_without_arrays_takes_a_coordinate_another_way_carries() {
    let dir = crate::common::test_scratch();
    let [first, middle, last] = STREET_COORDS;
    write_located_input(
        &dir.path().join("mixed.osm.pbf"),
        &[(1, first.0, first.1, &[]), (3, last.0, last.1, &[])],
        &[],
        &[
            (10, MAIN_STREET, &[1, 2, 3], &[]),
            (
                12,
                MAIN_STREET,
                &[2, 5],
                &[middle, (557_000_000, 125_020_000)],
            ),
        ],
        &[],
    );
    let stats = build_located(dir.path(), "mixed").expect("a mixed file builds");
    assert_eq!(stats.street_ways, 2);
    assert_eq!(
        street_vertex_count(&dir.path().join("mixed-index")),
        5,
        "the street without arrays is whole, not split at node 2"
    );
}

/// Two refs of one way naming the same node at different coordinates.
#[test]
fn a_way_repeating_a_node_at_another_coordinate_refuses_the_build() {
    let dir = crate::common::test_scratch();
    let [first, middle, _] = STREET_COORDS;
    write_located_input(
        &dir.path().join("repeat.osm.pbf"),
        &[],
        &[],
        &[(
            10,
            MAIN_STREET,
            &[1, 2, 1],
            &[first, middle, (first.0 + 1, first.1)],
        )],
        &[],
    );
    let err = build_located(dir.path(), "repeat").expect_err("a disagreement refuses");
    let text = err.to_string();
    assert!(
        text.contains("node 1 has conflicting coordinates"),
        "{text}"
    );
}

/// Two occurrences of one admin way in separate blobs, disagreeing on a
/// node: the later occurrence is the one the ring uses, but every selected
/// occurrence is a source, so the superseded one still refuses the build.
#[test]
fn a_superseded_admin_way_occurrence_still_has_to_agree() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("twice.osm.pbf");
    let mut writer = located_writer(&path, true);
    let mut moved = RING_COORDS;
    moved[2].0 += 50;
    write_way_block(&mut writer, &[(20, &[], &[10, 11, 12, 13, 10], &moved)]);
    write_way_block(
        &mut writer,
        &[
            (10, MAIN_STREET, &[1, 2, 3], &STREET_COORDS),
            (20, &[], &[10, 11, 12, 13, 10], &RING_COORDS),
        ],
    );
    write_boundary_block(&mut writer, 30, "Twiceland", &[20], true);
    writer.flush().expect("flush input");
    drop(writer);
    let err = build_located(dir.path(), "twice").expect_err("a disagreement refuses");
    let text = err.to_string();
    assert!(
        text.contains("node 12 has conflicting coordinates"),
        "{text}"
    );
}

/// A way the index does not use is no source of coordinates: its copy of a
/// node, however it disagrees, is neither read nor checked.
#[test]
fn a_way_the_index_does_not_use_is_not_a_source() {
    let dir = crate::common::test_scratch();
    write_located_input(
        &dir.path().join("unused.osm.pbf"),
        &[],
        &[],
        &[
            (10, MAIN_STREET, &[1, 2, 3], &STREET_COORDS),
            (
                50,
                &[("barrier", "fence")],
                &[2, 3],
                &[(100_000_000, 100_000_000), (100_000_010, 100_000_000)],
            ),
        ],
        &[],
    );
    let stats = build_located(dir.path(), "unused").expect("an unused way is ignored");
    assert_eq!(stats.street_ways, 1);
    assert_eq!(street_vertex_count(&dir.path().join("unused-index")), 3);
}

/// Without the `LocationsOnWays` declaration, inline arrays are not read: a
/// street with no node records indexes nothing, beside one that has them.
#[test]
fn inline_arrays_are_read_only_under_the_header_declaration() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("undeclared.osm.pbf");
    let mut writer = located_writer(&path, false);
    let mut nodes = pbfhogg::block_builder::BlockBuilder::new();
    for (id, &(lat, lon)) in (1..).zip(&STREET_COORDS) {
        nodes.add_node(id, lat, lon, [], None);
    }
    writer
        .write_primitive_block(nodes.take().expect("node block").expect("nodes"))
        .expect("write nodes");
    write_way_block(
        &mut writer,
        &[
            (10, MAIN_STREET, &[1, 2, 3], &[]),
            (
                12,
                MAIN_STREET,
                &[7, 8],
                &[(557_000_000, 125_030_000), (557_000_000, 125_040_000)],
            ),
        ],
    );
    writer.flush().expect("flush input");
    drop(writer);
    let stats = build_located(dir.path(), "undeclared").expect("build");
    assert_eq!(stats.street_ways, 1, "only the node-backed street");
    assert_eq!(street_vertex_count(&dir.path().join("undeclared-index")), 3);
}

/// Inline coordinates are scaled by their own block's framing (granularity
/// 1000, offsets 7 and -3 nanodegrees here), in an unindexed blob mixing a
/// dense node with the ways, over negative node IDs; a value outside the
/// domain under that framing refuses the build.
#[test]
fn inline_coordinates_take_their_blocks_framing() {
    let dir = crate::common::test_scratch();
    let refs = [-10, -11, -12, -13, -10];
    let raw: Vec<(i64, i64)> = RING_COORDS
        .iter()
        .map(|&(lat, lon)| (i64::from(lat) / 10, i64::from(lon) / 10))
        .collect();
    let write = |name: &str, raw: &[(i64, i64)]| {
        let path = dir.path().join(format!("{name}.osm.pbf"));
        let mut writer = located_writer(&path, true);
        writer
            .write_primitive_block_no_indexdata(&crate::common::groups::located_ways_block(
                &[&[(20, &refs, raw, None)]],
                false,
            ))
            .expect("write ways");
        write_boundary_block(&mut writer, 30, "Framedland", &[20], false);
        writer.flush().expect("flush input");
    };
    let build = |name: &str| {
        build_index(
            &dir.path().join(format!("{name}.osm.pbf")),
            &pbfhogg::geocode_index::builder::BuildConfig {
                allow_unindexed: true,
                ..Default::default()
            },
            &dir.path().join(format!("{name}-index")),
            false,
            &crate::common::test_host(),
        )
    };
    write("framed", &raw);
    let stats = build("framed").expect("a framed ring builds");
    assert_eq!(stats.admin_polygons, 1);
    let reader = pbfhogg::geocode_index::reader::Reader::open(&dir.path().join("framed-index"))
        .expect("open");
    let answer = reader.query(55.7, 12.5005).expect("valid query");
    assert_eq!(answer.admin.first().map(|a| a.name), Some("Framedland"));

    let mut outside = raw.clone();
    outside[1].0 = 90_000_000;
    write("outside", &outside);
    let err = build("outside").expect_err("an out-of-domain coordinate refuses");
    let text = err.to_string();
    assert!(
        text.contains("way 20 carries a coordinate for node -11 outside the geographic domain"),
        "{text}"
    );
}

/// Only a node record witnesses an inline exact 0,0: an earlier inline value
/// of the same node that comes to 0,0 at 1e-7 degrees does not.
#[test]
fn an_inline_value_near_zero_does_not_witness_an_exact_zero() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("near.osm.pbf");
    let mut writer = located_writer(&path, true);
    // Granularity 1000 with offsets 7 and -3: raw (0, 0) is (7, -3)
    // nanodegrees, which comes to 0,0, on way 40, a boundary member so the
    // index uses it; then street 10 puts node 5 at exactly 0,0 under the
    // default framing. Node 5 has no record. The block's leading dense node
    // is node 1, which no way names.
    writer
        .write_primitive_block_no_indexdata(&crate::common::groups::located_ways_block(
            &[&[(40, &[5, 6], &[(0, 0), (0, 10)], None)]],
            false,
        ))
        .expect("write framed ways");
    let mut street = pbfhogg::block_builder::BlockBuilder::new();
    street.add_way_with_locations(
        10,
        MAIN_STREET.iter().copied(),
        &[5, 6],
        &[(0, 0), (0, 10_000)],
        None,
    );
    writer
        .write_primitive_block_no_indexdata(street.take().expect("way block").expect("way"))
        .expect("write street");
    write_boundary_block(&mut writer, 31, "Nearland", &[40], false);
    writer.flush().expect("flush input");
    drop(writer);
    let err = build_index(
        &path,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            ..Default::default()
        },
        &dir.path().join("near-index"),
        false,
        &crate::common::test_host(),
    )
    .expect_err("no record witnesses the zero");
    let text = err.to_string();
    assert!(text.contains("node 5 at exactly 0,0"), "{text}");
}

/// End to end: a node-backed file, then default add-locations-to-ways
/// output from it, which keeps only the tagged nodes, answer every query
/// alike.
#[cfg(feature = "commands")] // uses pbfhogg::altw
#[test]
fn default_add_locations_output_answers_as_its_source_does() {
    let dir = crate::common::test_scratch();
    let source = dir.path().join("source.osm.pbf");
    let mut nodes: Vec<TestNode> = Vec::new();
    for &(_, _, refs, coords) in &located_ways() {
        for (&id, &(lat, lon)) in refs.iter().zip(coords) {
            if !nodes.iter().any(|n| n.id == id) {
                nodes.push(TestNode {
                    id,
                    lat,
                    lon,
                    tags: vec![],
                    meta: None,
                });
            }
        }
    }
    nodes.push(TestNode {
        id: 100,
        lat: 557_001_000,
        lon: 125_008_000,
        tags: vec![("addr:housenumber", "9"), ("addr:street", "Main Street")],
        meta: None,
    });
    nodes.sort_unstable_by_key(|n| n.id);
    let ways: Vec<TestWay> = located_ways()
        .iter()
        .map(|&(id, tags, refs, _)| TestWay {
            id,
            refs: refs.to_vec(),
            tags: tags.to_vec(),
            meta: None,
        })
        .collect();
    write_test_pbf_sorted(
        &source,
        &nodes,
        &ways,
        &[TestRelation {
            id: 30,
            members: vec![TestMember {
                id: MemberId::Way(20),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Inlineland"),
            ],
            meta: None,
        }],
    );
    let located = dir.path().join("located.osm.pbf");
    pbfhogg::altw::add_locations_to_ways(
        &source,
        crate::common::out(&located),
        &pbfhogg::altw::AltwOptions {
            keep_untagged_nodes: false,
            write: pbfhogg::write::WriteOptions::default(),
            index_type: pbfhogg::altw::IndexType::Sparse,
            inject_prepass: false,
            ignore_missing_nodes: false,
        },
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
        crate::common::scratch_in(dir.path()),
    )
    .expect("add locations");
    let kept = crate::common::node_ids_id_only(&crate::common::read_all_elements_id_only(&located));
    assert_eq!(kept, [100], "default output keeps only the tagged node");

    let source_stats = build_located(dir.path(), "source").expect("source builds");
    let located_stats = build_located(dir.path(), "located").expect("located output builds");
    assert_eq!(
        (
            located_stats.street_ways,
            located_stats.addr_points,
            located_stats.admin_polygons
        ),
        (
            source_stats.street_ways,
            source_stats.addr_points,
            source_stats.admin_polygons
        )
    );
    let open = |name: &str| {
        pbfhogg::geocode_index::reader::Reader::open(&dir.path().join(format!("{name}-index")))
            .expect("open index")
    };
    let (from_source, from_located) = (open("source"), open("located"));
    for (lat, lon) in [
        (55.70006, 12.5005),
        (55.70009, 12.5008),
        (55.7, 12.5),
        (55.6995, 12.5015),
    ] {
        let a = from_source.query(lat, lon).expect("query source");
        let b = from_located.query(lat, lon).expect("query located");
        assert_eq!(format!("{a:?}"), format!("{b:?}"), "at {lat}, {lon}");
    }
}

/// `--force` on input without indexdata: there is no `max_id` to read, so
/// the builder must learn the node-ID range from the blobs themselves. It
/// used to take 0 as the bound and panic on the first ref past the first
/// `IdSet` chunk.
#[test]
fn force_without_indexdata_bounds_node_ids_from_the_blobs() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    crate::common::write_test_pbf_non_indexed(
        &input,
        &street_nodes(&[1, 2, HIGH_NODE_ID]),
        &[street_way(vec![1, 2, HIGH_NODE_ID])],
        &[],
    );
    crate::common::assert_non_indexed(&input);
    let stats = build_into(&input, &index_dir, true);
    assert_eq!(stats.street_ways, 1);
    assert_eq!(
        street_vertex_count(&index_dir),
        3,
        "HIGH_NODE_ID's coordinate must be resolved, not dropped"
    );
}

#[test]
fn legal_non_dense_nodes_build_a_queryable_index() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("non-dense.osm.pbf");
    let index_dir = dir.path().join("index");
    crate::common::groups::write_unindexed_blocks(
        &input,
        &[crate::common::groups::plain_geocode_block()],
    );
    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            ..Default::default()
        },
        &index_dir,
        true,
        &crate::common::test_host(),
    )
    .expect("legal non-dense Node messages must be indexed");
    assert_eq!(stats.addr_points, 1);
    assert_eq!(stats.street_ways, 1);
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("open index");
    let result = reader.query(55.70005, 12.5005).expect("valid query");
    assert!(
        result.address.is_some(),
        "non-dense address node must be queryable"
    );
    assert!(
        result.street.is_some(),
        "way coordinates from non-dense nodes must be queryable"
    );
}

/// Pass 2a judges every node's geographic domain on its exact nanodegree
/// position, before any narrowing or truncation. A latitude whose framing
/// puts it past the `i32` decimicrodegree range used to wrap to latitude 0
/// and be indexed there (raw 4_294_967_296 at the default framing, or a
/// lat_offset of 429_496_729_600 on raw 0), and 90.000000001 degrees used
/// to truncate into the domain; a scaling past `i64` wrapped the exact
/// nanodegree value itself. Each is refused, dense or plain; exactly
/// 90 degrees builds.
#[test]
fn out_of_domain_nodes_are_judged_before_narrowing() {
    let cases: [(&str, i64, Option<i32>, i64, bool); 5] = [
        ("wraps to zero", 4_294_967_296, None, 0, false),
        // 4 * 2^62 is 2^64 nanodegrees: the wrapping i64 scaling gives 0.
        ("scaling wraps to zero", 1 << 62, Some(4), 0, false),
        ("offset wraps to zero", 0, None, 429_496_729_600, false),
        (
            "truncates into the domain",
            90_000_000_001,
            Some(1),
            0,
            false,
        ),
        ("exactly the pole", 90_000_000_000, Some(1), 0, true),
    ];
    for (case, raw_lat, granularity, lat_offset, builds) in cases {
        for plain in [false, true] {
            let dir = crate::common::test_scratch();
            let input = dir.path().join("input.osm.pbf");
            let index_dir = dir.path().join("index");
            crate::common::groups::write_unindexed_blocks(
                &input,
                &[
                    crate::common::groups::framed_node_block(
                        4,
                        plain,
                        raw_lat,
                        granularity,
                        lat_offset,
                    ),
                    crate::common::groups::plain_geocode_block(),
                ],
            );
            let result = build_index(
                &input,
                &pbfhogg::geocode_index::builder::BuildConfig {
                    allow_unindexed: true,
                    ..Default::default()
                },
                &index_dir,
                true,
                &crate::common::test_host(),
            );
            if builds {
                result.unwrap_or_else(|e| panic!("{case}, plain {plain}: {e}"));
            } else {
                let err = result
                    .err()
                    .unwrap_or_else(|| panic!("{case}, plain {plain}: built"));
                assert!(
                    err.to_string().contains("outside the geographic domain"),
                    "{case}, plain {plain}: {err}"
                );
                assert!(!index_dir.exists(), "{case}, plain {plain}: published");
            }
        }
    }
}

#[test]
fn geocode_reports_first_node_error_in_blob() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    let nodes = [1, 2].map(|id| TestNode {
        id,
        lat: 900_000_001,
        lon: 0,
        tags: vec![],
        meta: None,
    });
    // The fixture writer puts both invalid nodes in one dense node blob.
    write_test_pbf_sorted(&input, &nodes, &[], &[]);
    let error = build_index(
        &input,
        &Default::default(),
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("invalid nodes must fail the build");
    assert!(
        error
            .to_string()
            .contains("node 1 has coordinates outside the geographic domain"),
        "{error}"
    );
    assert!(!index_dir.exists());
}

#[test]
fn builder_refuses_a_truly_empty_index() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_test_pbf_sorted(
        &input,
        &[TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![],
            meta: None,
        }],
        &[],
        &[],
    );
    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("a build with no queryable records must fail");
    assert!(
        err.to_string()
            .contains("refusing to publish an empty index"),
        "unexpected error: {err}"
    );
}

/// An input whose only content is an `addr:interpolation` way between two
/// untagged nodes stages an interpolation way, but with no address points
/// it has no sections that can answer. The build is
/// refused as empty and publishes nothing.
#[test]
fn builder_refuses_an_index_whose_only_content_is_unresolvable_interpolation() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    let node = |id, lat| TestNode {
        id,
        lat,
        lon: 125_000_000,
        tags: vec![],
        meta: None,
    };
    write_test_pbf_sorted(
        &input,
        &[node(1, 557_000_000), node(2, 557_001_000)],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("addr:interpolation", "all")],
            meta: None,
        }],
        &[],
    );
    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("an index with only unresolvable interpolation must be refused");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidData { .. }),
        "{err}"
    );
    assert!(
        err.to_string()
            .contains("refusing to publish an empty index"),
        "unexpected error: {err}"
    );
    assert!(!index_dir.exists(), "an empty index was published");
}

/// One input that populates every record kind at once: address points,
/// street ways, interpolation ways and admin polygons for builder contracts.
fn write_all_record_kinds_input(path: &Path) {
    write_test_pbf_sorted(
        path,
        &all_record_kinds_nodes(),
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2],
                tags: vec![("highway", "residential"), ("name", "Main Street")],
                meta: None,
            },
            TestWay {
                id: 20,
                refs: vec![10, 11, 12, 13, 10],
                tags: vec![],
                meta: None,
            },
            TestWay {
                id: 200,
                refs: vec![100, 101],
                tags: vec![
                    ("addr:interpolation", "even"),
                    ("addr:street", "Interp Street"),
                ],
                meta: None,
            },
        ],
        &[TestRelation {
            id: 30,
            members: vec![TestMember {
                id: MemberId::Way(20),
                role: "outer",
            }],
            tags: vec![
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Syntheticland"),
                ("ISO3166-1:alpha2", "SL"),
            ],
            meta: None,
        }],
    );
}

fn all_record_kinds_nodes() -> Vec<TestNode<'static>> {
    vec![
        TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 2,
            lat: 557_000_000,
            lon: 125_010_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 3,
            lat: 557_000_500,
            lon: 125_005_000,
            tags: vec![
                ("addr:housenumber", "10"),
                ("addr:street", "Main Street"),
                ("addr:postcode", "1234"),
            ],
            meta: None,
        },
        TestNode {
            id: 10,
            lat: 556_990_000,
            lon: 124_990_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 11,
            lat: 556_990_000,
            lon: 125_020_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 12,
            lat: 557_010_000,
            lon: 125_020_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 13,
            lat: 557_010_000,
            lon: 124_990_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 100,
            lat: 557_002_000,
            lon: 125_000_000,
            tags: vec![("addr:housenumber", "10"), ("addr:street", "Interp Street")],
            meta: None,
        },
        TestNode {
            id: 101,
            lat: 557_002_000,
            lon: 125_006_000,
            tags: vec![("addr:housenumber", "30"), ("addr:street", "Interp Street")],
            meta: None,
        },
    ]
}

#[test]
fn force_with_bad_input_leaves_the_existing_index_intact() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("initial build");
    let before = std::fs::read(index_dir.join("geocode_header.bin")).expect("header exists");

    let err = build_index(
        &dir.path().join("missing.pbf"),
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            ..Default::default()
        },
        &index_dir,
        true,
        &crate::common::test_host(),
    )
    .expect_err("a forced rebuild from a nonexistent input must fail");

    let after = std::fs::read(index_dir.join("geocode_header.bin")).unwrap_or_else(|e| {
        panic!(
            "a failed force rebuild must not remove the existing header ({e}); build error: {err}"
        )
    });
    assert_eq!(
        before, after,
        "a failed force rebuild must leave the header byte-identical"
    );
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir)
        .expect("the surviving index must still open and answer queries");
    assert!(
        reader
            .query(55.70005, 12.5005)
            .expect("valid query")
            .address
            .is_some(),
        "the surviving index must still resolve what it resolved before"
    );
}

/// A failed build after input validation preserves the entire old generation.
#[test]
fn force_preserves_the_index_when_pass_two_fails() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("initial build");

    // A second input that passes every read-only check but yields nothing
    // indexable, so the staged build fails after Pass 2.
    let empty = dir.path().join("empty.osm.pbf");
    write_test_pbf_sorted(
        &empty,
        &[TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![],
            meta: None,
        }],
        &[],
        &[],
    );
    let err = build_index(
        &empty,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            ..Default::default()
        },
        &index_dir,
        true,
        &crate::common::test_host(),
    )
    .expect_err("a build with no queryable records must fail");
    assert!(
        index_dir.join("geocode_header.bin").exists(),
        "failed staged build must retain the old header: {err}"
    );
    let reader = pbfhogg::geocode_index::reader::Reader::open(&index_dir)
        .expect("the original generation must remain readable");
    assert!(
        reader
            .query(55.70005, 12.5005)
            .expect("query")
            .address
            .is_some()
    );
}

/// Overwrite permission (on the output) and `allow_unindexed` (on the
/// config) grant one permission each; the CLI's legacy `--force` grants
/// both. Each refusal must leave the existing index byte-identical.
#[test]
fn overwrite_and_allow_unindexed_are_independent_permissions() {
    let dir = crate::common::test_scratch();
    let indexed = dir.path().join("indexed.osm.pbf");
    let unindexed = dir.path().join("unindexed.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&indexed);
    crate::common::write_test_pbf_non_indexed(
        &unindexed,
        &street_nodes(&[1, 2, 3]),
        &[street_way(vec![1, 2, 3])],
        &[],
    );
    crate::common::assert_non_indexed(&unindexed);
    let build = |overwrite: bool, allow_unindexed: bool| {
        build_index(
            &unindexed,
            &pbfhogg::geocode_index::builder::BuildConfig {
                allow_unindexed,
                ..Default::default()
            },
            &index_dir,
            overwrite,
            &crate::common::test_host(),
        )
    };
    build_index(
        &indexed,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("initial build");
    let before = std::fs::read(index_dir.join("geocode_header.bin")).expect("header exists");

    let err = build(true, false).expect_err("overwrite alone must not waive indexdata");
    assert!(
        err.to_string().contains("no blob-level indexdata"),
        "unexpected error: {err}"
    );
    let err = build(false, true).expect_err("allow_unindexed alone must not overwrite");
    assert!(
        matches!(
            err.kind(),
            pbfhogg::ErrorKind::Output(pbfhogg::OutputError::Exists { .. })
        ),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read(index_dir.join("geocode_header.bin")).expect("header survives"),
        before,
        "refused builds must leave the existing index untouched"
    );

    let stats = build(true, true).expect("both permissions together must rebuild");
    assert_eq!(stats.street_ways, 1);
}

/// Overwrite replaces an index, recognised by its header file: a regular
/// file, never a symlink, a header long and starting with the format magic,
/// whatever version follows it. A directory with anything else under the
/// header's name is not an index, and is left as it was.
#[cfg(unix)]
#[test]
fn replacement_recognises_an_index_by_its_header() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_synthetic_indexed_input(&input);
    let config = pbfhogg::geocode_index::builder::BuildConfig::default();
    let host = crate::common::test_host();
    let real = dir.path().join("real");
    build_index(&input, &config, &real, false, &host).expect("initial build");
    let index_dir = dir.path().join("index");
    let header = index_dir.join("geocode_header.bin");
    let as_dir = || std::fs::create_dir(&header).expect("plant");
    let empty = || std::fs::write(&header, b"").expect("plant");
    let short = || std::fs::write(&header, b"GIDX").expect("plant");
    let other = || std::fs::write(&header, [7_u8; 128]).expect("plant");
    let symlink = || {
        std::os::unix::fs::symlink(real.join("geocode_header.bin"), &header).expect("plant");
    };
    let plant: [(&str, &dyn Fn()); 5] = [
        ("a directory", &as_dir),
        ("an empty file", &empty),
        ("a short GIDX file", &short),
        ("other bytes", &other),
        ("a symlink to a real header", &symlink),
    ];
    for (what, plant) in &plant {
        std::fs::create_dir(&index_dir).expect("index dir");
        plant();
        std::fs::write(index_dir.join("keep.txt"), b"mine").expect("plant");
        let err = build_index(&input, &config, &index_dir, true, &host)
            .expect_err("not an index, so not replaced");
        assert!(
            err.to_string().contains("not a geocode index directory"),
            "{what}: {err}"
        );
        assert_eq!(
            std::fs::read(index_dir.join("keep.txt")).expect("kept"),
            b"mine",
            "{what}"
        );
        std::fs::remove_dir_all(&index_dir).expect("reset");
    }

    // An index of an older format, recognised by its magic alone.
    std::fs::create_dir(&index_dir).expect("index dir");
    let mut old = crate::common::index_header_placeholder(b"");
    old[4..8].copy_from_slice(&1_u32.to_le_bytes());
    std::fs::write(&header, old).expect("plant");
    std::fs::write(index_dir.join("geo_cells.bin"), b"old").expect("plant");
    build_index(&input, &config, &index_dir, true, &host).expect("an older index is replaced");
    assert_ne!(
        std::fs::read(index_dir.join("geo_cells.bin")).expect("rebuilt"),
        b"old"
    );
}

/// Publication deletes the index it replaces, so an input inside it would
/// go too: the library refuses that itself, not only the CLI. A hard link
/// inside to an input named outside costs only that link, so the rebuild
/// proceeds, and the backup holding the link is kept rather than removed.
#[cfg(unix)]
#[test]
fn an_input_inside_the_replaced_index_is_never_deleted() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_synthetic_indexed_input(&input);
    let config = pbfhogg::geocode_index::builder::BuildConfig::default();
    let host = crate::common::test_host();
    let index_dir = dir.path().join("index");
    build_index(&input, &config, &index_dir, false, &host).expect("initial build");

    let inside = index_dir.join("source.osm.pbf");
    std::fs::copy(&input, &inside).expect("copy input inside");
    let err = build_index(&inside, &config, &index_dir, true, &host)
        .expect_err("an input inside the index is refused");
    assert!(
        matches!(
            err.kind(),
            pbfhogg::ErrorKind::Output(pbfhogg::OutputError::HoldsInput { .. })
        ),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read(&inside).expect("input survives"),
        std::fs::read(&input).expect("read")
    );
    std::fs::remove_file(&inside).expect("reset");

    let hard = index_dir.join("hard.osm.pbf");
    std::fs::hard_link(&input, &hard).expect("hard link");
    build_index(&input, &config, &index_dir, true, &host).expect("outside name survives");
    assert!(input.exists());
    let kept: Vec<_> = std::fs::read_dir(dir.path())
        .expect("list")
        .map(|e| e.expect("entry").path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".pbfhogg-backup-"))
        })
        .collect();
    assert_eq!(
        kept.len(),
        1,
        "the backup holding the link is kept: {kept:?}"
    );
}

/// Publication renames the output path itself, so a symlinked output
/// directory would be replaced by a real directory. It is refused before any
/// input is read, and the link and its target are left alone.
#[cfg(unix)]
#[test]
fn symlinked_output_dir_is_refused_before_the_build() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let target = dir.path().join("real-index");
    let link = dir.path().join("index-link");
    write_synthetic_indexed_input(&input);
    std::fs::create_dir(&target).expect("create link target");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            ..Default::default()
        },
        &link,
        true,
        &crate::common::test_host(),
    )
    .expect_err("a symlinked output directory must be refused");
    assert!(
        err.to_string().contains("is a symlink"),
        "unexpected error: {err}"
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("link survives")
            .file_type()
            .is_symlink(),
        "the link must not be replaced"
    );
    assert!(
        std::fs::read_dir(&target)
            .expect("target survives")
            .next()
            .is_none(),
        "nothing may be written through the link"
    );
}

/// The segment sampling budget is enforced at config validation, before any
/// input is read, because that is the only place the work can be bounded
/// without ever discarding coverage. This asserts the bound is enforced, not
/// that a typical segment happens to be cheap.
#[test]
fn levels_past_the_sampling_budget_are_refused_before_reading_input() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    let cases: [(&str, u8, u8); 2] = [("street", 20, 14), ("coarse", 21, 20)];
    for (name, street, coarse) in cases {
        let err = build_index(
            &input,
            &pbfhogg::geocode_index::builder::BuildConfig {
                allow_unindexed: true,
                street_level: street,
                coarse_level: coarse,
                ..Default::default()
            },
            &index_dir,
            true,
            &crate::common::test_host(),
        )
        .expect_err("a level past the sampling budget must be refused");
        assert!(
            err.to_string().contains("S2 level must be in 0..=19"),
            "{name}: unexpected error: {err}"
        );
        assert!(
            !index_dir.exists(),
            "{name}: rejection must happen before any output directory is created"
        );
    }

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            admin_level: 11,
            ..Default::default()
        },
        &index_dir,
        true,
        &crate::common::test_host(),
    )
    .expect_err("an admin level over the flood-fill budget must be refused");
    assert!(
        err.to_string().contains("admin S2 level must be in 0..=10"),
        "unexpected admin level error: {err}"
    );
    assert!(
        !index_dir.exists(),
        "admin level rejection must happen before any output directory is created"
    );

    // Level 19 remains accepted for the segment-sampled street index while
    // admin indexing uses its separate, lower flood-fill budget.
    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            street_level: 19,
            coarse_level: 14,
            admin_level: 10,
            ..Default::default()
        },
        &index_dir,
        true,
        &crate::common::test_host(),
    )
    .expect("the highest accepted level must build");
}

#[test]
fn fallback_recovers_hits_outside_fine_radius() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let no_fallback_dir = dir.path().join("index_no_fallback");
    let coarse_fallback_dir = dir.path().join("index_with_fallback");

    write_synthetic_indexed_input(&input);

    for (output_dir, coarse_search_radius_m) in [
        (&no_fallback_dir, 1.0_f32),
        (&coarse_fallback_dir, 100.0_f32),
    ] {
        build_index(
            &input,
            &pbfhogg::geocode_index::builder::BuildConfig {
                fine_search_radius_m: 1.0,
                coarse_search_radius_m,
                ..Default::default()
            },
            output_dir,
            false,
            &crate::common::test_host(),
        )
        .expect("build should succeed");
    }

    let query_lat = 55.7002;
    let query_lon = 12.5005;

    let no_fallback =
        pbfhogg::geocode_index::reader::Reader::open(&no_fallback_dir).expect("reader should open");
    let no_fallback_result = no_fallback
        .query(query_lat, query_lon)
        .expect("valid query");
    assert!(
        no_fallback_result.address.is_none(),
        "1m fine radius should miss the address"
    );
    assert!(
        no_fallback_result.street.is_none(),
        "1m fine radius should miss the street"
    );

    let with_fallback = pbfhogg::geocode_index::reader::Reader::open(&coarse_fallback_dir)
        .expect("reader should open");
    let with_fallback_result = with_fallback
        .query(query_lat, query_lon)
        .expect("valid query");
    let addr = with_fallback_result
        .address
        .as_ref()
        .expect("coarse fallback should recover the nearby address");
    assert_eq!(addr.house_number, "10");
    assert_eq!(addr.street, Some("Main Street"));
    let street = with_fallback_result
        .street
        .as_ref()
        .expect("coarse fallback should recover the nearby street");
    assert_eq!(street.name, "Main Street");
    assert!(
        with_fallback_result.admin.is_empty(),
        "fixture has no admin polygons"
    );
}

#[test]
fn fallback_fills_address_when_fine_street_exists() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            fine_search_radius_m: 2.0,
            coarse_search_radius_m: 100.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let result = reader.query(55.7, 12.5005).expect("valid query");
    assert!(result.street.is_some(), "fine search must find the street");
    assert_eq!(
        result.address.as_ref().map(|address| address.postcode),
        Some(Some("1234")),
        "coarse search must independently fill the missing address and postcode"
    );

    let candidates = reader.candidates(55.7, 12.5005).expect("valid query");
    assert!(
        !candidates.streets.is_empty(),
        "fine candidates keep the street"
    );
    assert!(
        !candidates.addresses.is_empty(),
        "coarse fill must add the address"
    );
    let ranked = candidates.into_result();
    assert_eq!(
        ranked.address.and_then(|address| address.postcode),
        Some("1234")
    );
}

#[test]
fn synthetic_admin_polygon_query_returns_country_match() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_admin_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.addr_points, 0,
        "admin-only fixture has no address points"
    );
    assert_eq!(
        stats.smoke_test,
        pbfhogg::geocode_index::builder::SmokeOutcome::SkippedNoAddressPoints
    );
    assert_eq!(
        stats.street_ways, 0,
        "admin-only fixture has no street ways"
    );
    assert_eq!(stats.admin_polygons, 1, "fixture has one admin boundary");

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let inside = reader.query(55.7000, 12.5005).expect("valid query");
    assert!(
        inside.address.is_none(),
        "admin-only fixture has no addresses"
    );
    assert!(inside.street.is_none(), "admin-only fixture has no streets");
    assert!(
        inside.interpolation.is_none(),
        "admin-only fixture has no interpolation"
    );
    let country = inside
        .admin
        .iter()
        .find(|admin| admin.admin_level == 2)
        .expect("query inside the polygon should return the country boundary");
    assert_eq!(country.name, "Syntheticland");
    assert_eq!(country.country_code, Some("SL"));

    let outside = reader.query(55.7020, 12.5005).expect("valid query");
    assert!(
        outside.admin.is_empty(),
        "query outside the polygon must not match the country boundary"
    );
}

#[test]
fn nested_same_level_admin_prefers_smallest_polygon() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_nested_admin_same_level_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.admin_polygons, 2,
        "fixture has two admin polygons at the same level"
    );

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let query_lat = 55.7000;
    let query_lon = 12.5005;

    let raw_candidates = reader
        .candidates(query_lat, query_lon)
        .expect("valid query");
    let raw_level8: Vec<_> = raw_candidates
        .admin
        .iter()
        .filter(|admin| admin.admin_level == 8)
        .map(|admin| admin.name)
        .collect();
    assert_eq!(
        raw_level8.len(),
        2,
        "raw candidates should expose both containing polygons"
    );
    assert!(raw_level8.contains(&"Bigshire"));
    assert!(raw_level8.contains(&"Smallshire"));

    let collapsed = reader.query(query_lat, query_lon).expect("valid query");
    let collapsed_level8: Vec<_> = collapsed
        .admin
        .iter()
        .filter(|admin| admin.admin_level == 8)
        .collect();
    assert_eq!(
        collapsed_level8.len(),
        1,
        "query() should collapse same-level admin matches"
    );
    assert_eq!(collapsed_level8[0].name, "Smallshire");

    let via_into_result = reader
        .candidates(query_lat, query_lon)
        .expect("valid query")
        .into_result();
    let into_result_level8: Vec<_> = via_into_result
        .admin
        .iter()
        .filter(|admin| admin.admin_level == 8)
        .collect();
    assert_eq!(
        into_result_level8.len(),
        1,
        "candidates().into_result() should also collapse same-level admin matches"
    );
    assert_eq!(into_result_level8[0].name, "Smallshire");
}

#[test]
fn admin_polygon_hole_excludes_queries_inside_the_hole() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_admin_with_hole_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.admin_polygons, 1,
        "fixture has one admin polygon with one hole"
    );

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let shell = reader.query(55.6992, 12.4992).expect("valid query");
    let shell_admin = shell
        .admin
        .iter()
        .find(|admin| admin.admin_level == 6)
        .expect("query inside the shell should match the admin polygon");
    assert_eq!(shell_admin.name, "Holeland");

    let hole = reader.query(55.7000, 12.5005).expect("valid query");
    assert!(
        hole.admin.iter().all(|admin| admin.admin_level != 6),
        "query inside the inner ring must not match the polygon"
    );

    let raw_hole = reader.candidates(55.7000, 12.5005).expect("valid query");
    assert!(
        raw_hole.admin.iter().all(|admin| admin.admin_level != 6),
        "candidates() must also respect admin holes"
    );
}

/// Walk admin_cells.bin + admin_entries.bin and map every admin S2 cell id to
/// whether it carries an entry with the interior high bit set. On-disk layout
/// (see `crates/lib/src/geocode_index/format.rs`): admin_cells.bin is fixed 16-byte
/// records (cell_id u64, entries_offset u64); admin_entries.bin holds, at
/// each cell's entries_offset, a u16 count followed by that many u32 entries
/// whose top bit (`INTERIOR_FLAG`) marks an interior entry. Keyed by cell id
/// (rather than a single yes/anywhere bool) so callers can ask "is *this*
/// cell interior-flagged" instead of "is some cell somewhere interior
/// flagged" - the latter proves nothing about any particular query.
fn admin_cell_interior_flags(index_dir: &Path) -> std::collections::HashMap<u64, bool> {
    use pbfhogg::geocode_index::format::{FILE_ADMIN_CELLS, FILE_ADMIN_ENTRIES};

    // Written out rather than taken from the format module: this decoder is
    // independent of the reader's codec on purpose.
    const ADMIN_CELL_SIZE: usize = 16;
    const INTERIOR_FLAG: u32 = 0x8000_0000;

    let cells = std::fs::read(index_dir.join(FILE_ADMIN_CELLS)).expect("read admin_cells.bin");
    let entries =
        std::fs::read(index_dir.join(FILE_ADMIN_ENTRIES)).expect("read admin_entries.bin");

    let cell_count = cells.len() / ADMIN_CELL_SIZE;
    let mut flags = std::collections::HashMap::with_capacity(cell_count);
    for i in 0..cell_count {
        let base = i * ADMIN_CELL_SIZE;
        let cell_id = u64::from_le_bytes(cells[base..base + 8].try_into().expect("8 bytes"));
        let entries_offset = usize::try_from(u64::from_le_bytes(
            cells[base + 8..base + 16].try_into().expect("8 bytes"),
        ))
        .expect("test platform must address the entries file");

        let mut has_interior = false;
        if entries_offset + 2 <= entries.len() {
            let count = u16::from_le_bytes([entries[entries_offset], entries[entries_offset + 1]]);
            let mut pos = entries_offset + 2;
            for _ in 0..count {
                if pos + 4 > entries.len() {
                    break;
                }
                let raw = u32::from_le_bytes([
                    entries[pos],
                    entries[pos + 1],
                    entries[pos + 2],
                    entries[pos + 3],
                ]);
                if raw & INTERIOR_FLAG != 0 {
                    has_interior = true;
                }
                pos += 4;
            }
        }
        flags.insert(cell_id, has_interior);
    }
    flags
}

/// Returns a query point's own admin S2 cell id and its neighbor cell ids at
/// `level`, mirroring the reader's private `cell_neighborhood` helper (the
/// point's cell plus up to 8 S2 neighbors), the block the street searches
/// read first; admin search reads only the own cell.
fn admin_cell_neighborhood(lat: f64, lon: f64, level: u8) -> (u64, Vec<u64>) {
    let cell =
        s2::cellid::CellID::from(s2::latlng::LatLng::from_degrees(lat, lon)).parent(level as u64);
    let neighbors = cell
        .all_neighbors(level as u64)
        .iter()
        .map(|n| n.0)
        .collect();
    (cell.0, neighbors)
}

/// The admin interior flag decides containment only for queries in the cell
/// it is stored on. An earlier reader read the query's 9-cell neighborhood
/// and accepted a candidate whenever ANY of those cells carried an
/// interior-flagged entry for the polygon, so a point just outside the
/// boundary but adjacent to a genuinely interior cell was attributed to the
/// polygon. The reader now reads only the query's own cell, where a flag
/// holds for every query the cell is assigned (format `AdminEntry`), and
/// skips the point-in-polygon test there; this pins both halves.
#[test]
fn admin_interior_flag_decides_only_its_own_cell() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_large_admin_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");
    assert_eq!(stats.admin_polygons, 1, "fixture has one admin boundary");

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let admin_level = reader.admin_cell_level();
    // Fixture has exactly one admin polygon (asserted above), so poly_index 0
    // is always Bigland - any interior-flagged entry found below belongs to it.
    let interior_flags = admin_cell_interior_flags(&index_dir);

    // Sanity: a point well inside the polygon resolves to the boundary.
    let inside = reader.query(55.5, 11.5).expect("valid query");
    let inside_admin = inside
        .admin
        .iter()
        .find(|admin| admin.admin_level == 2)
        .expect("query inside the polygon should return the boundary");
    assert_eq!(inside_admin.name, "Bigland");
    // That point's own cell is interior-flagged, so the flag answers it
    // without a containment test.
    let (inside_cell, _) = admin_cell_neighborhood(55.5, 11.5, admin_level);
    assert_eq!(
        interior_flags.get(&inside_cell).copied(),
        Some(true),
        "fixture must put the inside point in an interior-flagged cell"
    );
    #[cfg(pbfhogg_test_hooks)]
    {
        reader.reset_admin_pip_calls();
        let raw = reader.candidates(55.5, 11.5).expect("valid query");
        assert!(raw.admin.iter().any(|admin| admin.name == "Bigland"));
        assert_eq!(
            reader.admin_pip_calls(),
            0,
            "an interior-flagged own cell answers without a containment test"
        );
        let ranked = reader.query(55.5, 11.5).expect("valid query");
        assert!(ranked.admin.iter().any(|admin| admin.name == "Bigland"));
        assert_eq!(
            reader.admin_pip_calls(),
            0,
            "the ranked path also answers a flagged own cell without a test"
        );
    }

    // Regression: several points just NORTH of the top edge (latitude 57.0).
    // Every point is unambiguously outside (latitude > 57.0), yet each sits
    // within one admin-cell width of the boundary, so its 9-cell neighborhood
    // may include interior-flagged cells one step inside. Pre-fix, the
    // interior bypass attributed these to "Bigland"; now the reader reads
    // only the own cell, unflagged, and tests it. Both the ranked query() and the
    // raw candidates() paths must reject.
    //
    // Non-vacuity guard, made query-local (not "some cell somewhere is
    // interior-flagged", which a future fixture/builder change could satisfy
    // without any tested query having an interior-flagged neighbor): for
    // every tested point, assert its OWN admin cell carries no interior flag
    // - a flagged own-cell here would mean a *different* bug (a
    // false-interior cell, i.e. the builder flagging a cell whose center
    // reads outside the polygon), not the neighbor-cell bypass this test
    // targets. Separately, track whether at least one tested point's
    // 8-neighbor S2 neighborhood contains an interior-flagged cell; that is
    // what actually exercises the neighbor-cell bypass the fix removed, and
    // is asserted after the loop so the test fails loudly (not silently
    // vacuously) if no tested query ever reaches an interior-flagged
    // neighbor.
    let mut exercised_neighbor_bypass = false;
    for lon in [10.5_f64, 11.0, 11.5, 12.0, 12.5] {
        let outside_lat = 57.02;

        let (own_cell, neighbors) = admin_cell_neighborhood(outside_lat, lon, admin_level);
        let own_flagged = interior_flags.get(&own_cell).copied().unwrap_or(false);
        assert!(
            !own_flagged,
            "query ({outside_lat}, {lon}) is outside Bigland, but its own admin \
             cell carries the interior flag - that is a false-interior-cell bug \
             in the builder, distinct from the neighbor-cell bypass this test \
             targets"
        );
        if neighbors
            .iter()
            .any(|cell_id| interior_flags.get(cell_id).copied().unwrap_or(false))
        {
            exercised_neighbor_bypass = true;
        }

        let ranked = reader.query(outside_lat, lon).expect("valid query");
        assert!(
            ranked.admin.iter().all(|admin| admin.name != "Bigland"),
            "query() at ({outside_lat}, {lon}) is outside the polygon and must \
             not be attributed to Bigland via an interior-flagged neighbor cell"
        );
        #[cfg(pbfhogg_test_hooks)]
        reader.reset_admin_pip_calls();
        let raw = reader.candidates(outside_lat, lon).expect("valid query");
        #[cfg(pbfhogg_test_hooks)]
        assert!(
            reader.admin_pip_calls() <= 1,
            "only the query's own cell is read, and it lists a polygon at most once"
        );
        assert!(
            raw.admin.iter().all(|admin| admin.name != "Bigland"),
            "candidates() at ({outside_lat}, {lon}) is outside the polygon and \
             must not be attributed to Bigland via an interior-flagged neighbor cell"
        );
    }
    assert!(
        exercised_neighbor_bypass,
        "none of the tested outside queries had an interior-flagged neighbor \
         cell for Bigland (with their own cell unflagged); the fixture/level \
         no longer exercises the neighbor-cell flag this test \
         guards against, so the assertions above would pass vacuously"
    );
}

#[test]
fn synthetic_interpolation_query_resolves_even_house_number() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_interpolation_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            coarse_search_radius_m: 1.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.addr_points, 2,
        "fixture has two endpoint address nodes"
    );
    assert_eq!(stats.street_ways, 0, "fixture has no named street way");
    assert_eq!(stats.interp_ways, 1, "fixture has one interpolation way");

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let query_lat = 55.7000;
    let query_lon = 12.5030;
    let result = reader.query(query_lat, query_lon).expect("valid query");
    assert!(
        result.address.is_none(),
        "midpoint query should stay outside the fine address radius"
    );
    assert!(result.street.is_none(), "fixture has no street geometry");
    let interp = result
        .interpolation
        .as_ref()
        .expect("query should resolve the interpolation");
    assert_eq!(interp.street, Some("Interp Street"));
    assert_eq!(
        interp.house_number, 20,
        "midpoint on the interpolation should resolve to 20"
    );
    assert!(result.admin.is_empty(), "fixture has no admin polygons");

    let candidates = reader
        .candidates(query_lat, query_lon)
        .expect("valid query");
    assert!(
        !candidates.interpolations.is_empty(),
        "candidates should expose the raw interpolation hit"
    );
    let via_candidates = reader
        .candidates(query_lat, query_lon)
        .expect("valid query")
        .into_result();
    let cand_interp = via_candidates
        .interpolation
        .as_ref()
        .expect("candidates().into_result() should resolve the interpolation");
    assert_eq!(cand_interp.street, Some("Interp Street"));
    assert_eq!(cand_interp.house_number, 20);
}

/// The OSM convention: the way carries only `addr:interpolation`, the street
/// and numbers sit on its address nodes, and an interior address node splits
/// the range. 10 at the start, 50 after two thirds of the length, 60 at the
/// end: the middle of the first section is 30, where one range over the whole
/// way would say 26.
#[test]
fn a_streetless_interpolation_way_takes_its_street_and_sections_from_its_nodes() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    let node = |id, lon, hn| TestNode {
        id,
        lat: 557_000_000,
        lon,
        tags: vec![("addr:housenumber", hn), ("addr:street", "Interp Street")],
        meta: None,
    };
    write_test_pbf_sorted(
        &input,
        &[
            node(100, 125_000_000, "10"),
            node(101, 125_040_000, "50"),
            node(102, 125_060_000, "60"),
        ],
        &[TestWay {
            id: 200,
            refs: vec![100, 101, 102],
            tags: vec![("addr:interpolation", "even")],
            meta: None,
        }],
        &[],
    );

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            coarse_search_radius_m: 1.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");
    assert_eq!(stats.interp_ways, 2, "one record per section");

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let result = reader.query(55.7000, 12.5020).expect("valid query");
    let interp = result
        .interpolation
        .as_ref()
        .expect("query should resolve the interpolation");
    assert_eq!(interp.street, Some("Interp Street"));
    assert_eq!(interp.house_number, 30);
}

/// Builders before the parity check could write an `even` range with an odd
/// end (the old resolver borrowed the nearest same-street number). Stepping
/// by two from the start then runs past the end: `even` 10..13 answers 14
/// at the far end. The reader refuses such a range where its searches admit
/// a hit, so the range neither answers nor shadows the coarse fallback.
#[test]
fn wrong_parity_interpolation_neither_answers_nor_shadows_the_fallback() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_shadowed_interpolation_input(&input, Some("30"));
    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            fine_search_radius_m: 30.0,
            coarse_search_radius_m: 300.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");
    let (lat, lon) = (55.7, 12.503);
    let query = |index_dir: &Path| {
        let reader =
            pbfhogg::geocode_index::reader::Reader::open(index_dir).expect("reader should open");
        let answer = reader
            .query(lat, lon)
            .expect("valid query")
            .interpolation
            .map(|i| (i.street.map(str::to_owned), i.house_number));
        let candidates: Vec<Option<String>> = reader
            .candidates(lat, lon)
            .expect("valid query")
            .interpolations
            .iter()
            .map(|c| c.street().map(str::to_owned))
            .collect();
        (answer, candidates)
    };
    let (built, _) = query(&index_dir);
    assert_eq!(
        built,
        Some((Some("Near Street".to_owned()), 20)),
        "as built, the near all 10..30 way answers"
    );

    // Rewrite the near way (record 0, the `all` one; the far way is `even`)
    // as `even` 10..13: end_number is bytes 16..20 of an interpolation record and
    // the mode is byte 22 (format.rs pins the field offsets).
    let path = index_dir.join("interp_ways.bin");
    let mut bytes = std::fs::read(&path).expect("read interp_ways.bin");
    let record_size = pbfhogg::geocode_index::format::InterpWay::SIZE;
    assert_eq!(bytes.len(), 2 * record_size, "two interpolation records");
    assert_eq!(
        (bytes[22], bytes[record_size + 22]),
        (0, 1),
        "near is all, far is even"
    );
    bytes[16..20].copy_from_slice(&13u32.to_le_bytes());
    bytes[22] = 1;
    std::fs::write(&path, &bytes).expect("rewrite interp_ways.bin");

    let (answer, candidates) = query(&index_dir);
    assert_eq!(
        answer,
        Some((Some("Far Street".to_owned()), 20)),
        "the wrong-parity near way must not answer or suppress the coarse fallback"
    );
    // A segment listed under several cells can appear more than once.
    assert!(
        !candidates.is_empty()
            && candidates
                .iter()
                .all(|street| street.as_deref() == Some("Far Street")),
        "only the far way is a candidate: {candidates:?}"
    );
}

/// `addr:interpolation=alphabetic` (or a step outside 1 to 9) is not a mode
/// the index steps; reading it as `all` would interpolate 10..30 as
/// integers.
#[test]
fn an_unsupported_interpolation_mode_does_not_answer() {
    for mode in ["alphabetic", "0", "10"] {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("input.osm.pbf");
        let index_dir = dir.path().join("index");
        let address = |id: i64, lon: i32, number: &'static str| TestNode {
            id,
            lat: 557_000_000,
            lon,
            tags: vec![
                ("addr:housenumber", number),
                ("addr:street", "Interp Street"),
            ],
            meta: None,
        };
        write_test_pbf_sorted(
            &input,
            &[
                address(100, 125_000_000, "10"),
                address(101, 125_060_000, "30"),
            ],
            &[TestWay {
                id: 200,
                refs: vec![100, 101],
                tags: vec![
                    ("addr:interpolation", mode),
                    ("addr:street", "Interp Street"),
                ],
                meta: None,
            }],
            &[],
        );
        let stats = build_index(
            &input,
            &pbfhogg::geocode_index::builder::BuildConfig {
                coarse_search_radius_m: 1.0,
                ..Default::default()
            },
            &index_dir,
            false,
            &crate::common::test_host(),
        )
        .expect("build should succeed");
        assert_eq!(stats.interp_ways, 0, "{mode}: omit the unsupported way");
        let reader =
            pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
        assert!(
            reader
                .query(55.7000, 12.5030)
                .expect("valid query")
                .interpolation
                .is_none(),
            "{mode}: an unsupported mode must not answer"
        );
    }
}

/// Build an index from `nodes` and `ways` with a 1 m coarse radius, the
/// way the interpolation tests here build theirs.
fn build_small_index(
    nodes: &[TestNode],
    ways: &[TestWay],
) -> (
    pbfhogg_test_scratch::TestScratch,
    pbfhogg::geocode_index::builder::BuildStats,
    pbfhogg::geocode_index::reader::Reader,
) {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_test_pbf_sorted(&input, nodes, ways, &[]);
    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            coarse_search_radius_m: 1.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");
    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    (dir, stats, reader)
}

#[test]
fn interpolation_later_segment_uses_its_section_prefix() {
    let node = |id, lon, tags| TestNode {
        id,
        lat: 557_000_000,
        lon,
        tags,
        meta: None,
    };
    let nodes = [
        node(
            100,
            125_000_000,
            vec![("addr:housenumber", "10"), ("addr:street", "Main")],
        ),
        node(101, 125_060_000, vec![]),
        node(
            102,
            125_080_000,
            vec![("addr:housenumber", "50"), ("addr:street", "Main")],
        ),
    ];
    let ways = [TestWay {
        id: 200,
        refs: vec![100, 101, 102],
        tags: vec![("addr:interpolation", "all")],
        meta: None,
    }];
    let (_dir, stats, reader) = build_small_index(&nodes, &ways);
    assert_eq!(stats.interp_ways, 1);
    let result = reader.query(55.7, 12.507).expect("valid query");
    assert_eq!(
        result.interpolation.expect("interpolation").house_number,
        45
    );
    let result = reader
        .candidates(55.7, 12.507)
        .expect("valid query")
        .into_result();
    assert_eq!(
        result.interpolation.expect("interpolation").house_number,
        45
    );
}

#[test]
fn dense_address_uses_the_last_value_for_each_matching_key() {
    let nodes = [TestNode {
        id: 100,
        lat: 557_000_000,
        lon: 125_000_000,
        tags: vec![
            ("addr:housenumber", "10"),
            ("addr:street", "First"),
            ("addr:suburb", "Ignore"),
            ("addr:place", "Village"),
            ("addr:postcode", "1234"),
            ("addr:street", "Main"),
            ("addr:housenumber", "20"),
        ],
        meta: None,
    }];
    let (_dir, stats, reader) = build_small_index(&nodes, &[]);
    assert_eq!(stats.addr_points, 1);
    let result = reader.query(55.7, 12.5).expect("valid query");
    let address = result.address.expect("dense address");
    assert_eq!(address.house_number, "20");
    assert_eq!(address.street, Some("Main"));
    assert_eq!(address.place, Some("Village"));
    assert_eq!(address.postcode, Some("1234"));
}

/// `addr:interpolation=4` steps by four from the lower anchor, whichever
/// way the geometry runs.
#[test]
fn a_numeric_interpolation_step_answers_on_its_grid() {
    for refs in [vec![100, 101], vec![101, 100]] {
        let address = |id: i64, lon: i32, number: &'static str| TestNode {
            id,
            lat: 557_000_000,
            lon,
            tags: vec![
                ("addr:housenumber", number),
                ("addr:street", "Interp Street"),
            ],
            meta: None,
        };
        let (_dir, _stats, reader) = build_small_index(
            &[
                address(100, 125_000_000, "10"),
                address(101, 125_060_000, "30"),
            ],
            &[TestWay {
                id: 200,
                refs: refs.clone(),
                tags: vec![("addr:interpolation", "4")],
                meta: None,
            }],
        );
        let interp = reader
            .query(55.7000, 12.5036)
            .expect("valid query")
            .interpolation
            .expect("a stepped range answers");
        assert_eq!(interp.house_number, 22, "refs {refs:?}");
        assert_eq!(interp.street, Some("Interp Street"));
    }
}

/// An address that belongs to a place (`addr:place`, no street) is an
/// address point answering its place, and an interpolation way between
/// two of them numbers along the place.
#[test]
fn place_addresses_are_indexed_and_interpolated() {
    let address = |id: i64, lon: i32, number: &'static str| TestNode {
        id,
        lat: 557_000_000,
        lon,
        tags: vec![("addr:housenumber", number), ("addr:place", "Lhota")],
        meta: None,
    };
    let (_dir, stats, reader) = build_small_index(
        &[
            address(100, 125_000_000, "10"),
            address(101, 125_060_000, "30"),
            // Empty names are no names: not an address point.
            TestNode {
                id: 102,
                lat: 557_010_000,
                lon: 125_030_000,
                tags: vec![
                    ("addr:housenumber", "5"),
                    ("addr:street", ""),
                    ("addr:place", ""),
                ],
                meta: None,
            },
        ],
        &[TestWay {
            id: 200,
            refs: vec![100, 101],
            tags: vec![("addr:interpolation", "even")],
            meta: None,
        }],
    );
    assert_eq!(stats.addr_points, 2);
    let result = reader.query(55.7000, 12.5000).expect("valid query");
    let address = result.address.expect("the place address answers");
    assert_eq!(
        (address.house_number, address.street, address.place),
        ("10", None, Some("Lhota"))
    );
    let interp = reader
        .query(55.7000, 12.5030)
        .expect("valid query")
        .interpolation
        .expect("the place range answers");
    assert_eq!(
        (interp.street, interp.place, interp.house_number),
        (None, Some("Lhota"), 20)
    );
}

#[test]
fn unresolved_interpolation_is_omitted() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_unresolved_interpolation_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            coarse_search_radius_m: 1.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.addr_points, 1,
        "fixture has only one matching endpoint address"
    );
    assert_eq!(
        stats.interp_ways, 0,
        "the unresolved way emits no interpolation record"
    );

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let query_lat = 55.7000;
    let query_lon = 12.5030;
    let result = reader.query(query_lat, query_lon).expect("valid query");
    assert!(
        result.address.is_none(),
        "midpoint query should not hit the lone endpoint address"
    );
    assert!(
        result.interpolation.is_none(),
        "an unresolved way must not surface as an interpolation result"
    );

    // candidates() must NOT expose a segment it cannot resolve. Its emptiness
    // is the coarse-fallback gate, so a candidate that yields no house number
    // would silently suppress a coarse hit that would have. This assertion was
    // previously the other way round - it pinned exactly that bug as correct.
    let candidates = reader
        .candidates(query_lat, query_lon)
        .expect("valid query");
    assert!(
        candidates.interpolations.is_empty(),
        "an unresolved way must not be offered as a candidate"
    );
    assert!(
        reader
            .candidates(query_lat, query_lon)
            .expect("valid query")
            .into_result()
            .interpolation
            .is_none(),
        "candidates().into_result() should also hide unresolved interpolation"
    );
}

#[test]
fn fallback_recovers_interpolation_outside_fine_radius() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let no_fallback_dir = dir.path().join("index_no_fallback");
    let coarse_fallback_dir = dir.path().join("index_with_fallback");

    write_synthetic_interpolation_input(&input);

    for (output_dir, coarse_search_radius_m) in [
        (&no_fallback_dir, 1.0_f32),
        (&coarse_fallback_dir, 100.0_f32),
    ] {
        build_index(
            &input,
            &pbfhogg::geocode_index::builder::BuildConfig {
                fine_search_radius_m: 1.0,
                coarse_search_radius_m,
                ..Default::default()
            },
            output_dir,
            false,
            &crate::common::test_host(),
        )
        .expect("build should succeed");
    }

    let query_lat = 55.7002;
    let query_lon = 12.5030;

    let no_fallback =
        pbfhogg::geocode_index::reader::Reader::open(&no_fallback_dir).expect("reader should open");
    let no_fallback_result = no_fallback
        .query(query_lat, query_lon)
        .expect("valid query");
    assert!(
        no_fallback_result.address.is_none(),
        "fine-only lookup should miss the endpoint addresses"
    );
    assert!(
        no_fallback_result.street.is_none(),
        "fixture has no street geometry"
    );
    assert!(
        no_fallback_result.interpolation.is_none(),
        "1m fine radius should miss the interpolation segment"
    );

    let with_fallback = pbfhogg::geocode_index::reader::Reader::open(&coarse_fallback_dir)
        .expect("reader should open");
    let with_fallback_result = with_fallback
        .query(query_lat, query_lon)
        .expect("valid query");
    assert!(
        with_fallback_result.address.is_none(),
        "coarse interpolation fallback should not invent an endpoint address"
    );
    assert!(
        with_fallback_result.street.is_none(),
        "fixture has no street geometry"
    );
    let interp = with_fallback_result
        .interpolation
        .as_ref()
        .expect("coarse fallback should recover the interpolation");
    assert_eq!(interp.street, Some("Interp Street"));
    assert_eq!(interp.house_number, 20);

    let candidates = with_fallback
        .candidates(query_lat, query_lon)
        .expect("valid query");
    assert!(
        !candidates.interpolations.is_empty(),
        "coarse candidates should expose the raw interpolation hit"
    );
}

/// `point_to_segment_distance_sq` computes `t` in a longitude frame unwrapped
/// around the segment start, so the snap point has to be interpolated in that
/// same frame. Interpolating the raw E7 values instead put the midpoint of a
/// 179.9E -> 179.9W segment at longitude 0 rather than 180 - a snap point on
/// the far side of the planet, which the interpolation path then measured as a
/// ~180 degree partial length against a 0.2 degree total. Numbering now
/// measures by the projection parameter, not the snap, but the snap and the
/// number must still agree on the short arc. The assertion that bites is
/// therefore the HOUSE NUMBER, not
/// the snap coordinate: a snap-point check alone would not show how wrong the
/// user-visible answer got.
#[test]
fn antimeridian_interpolation_snaps_on_the_short_arc() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_antimeridian_interpolation_input(&input);

    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    // Exactly on the segment, at its midpoint.
    let result = reader.query(0.0, 180.0).expect("valid query");
    let interp = result
        .interpolation
        .as_ref()
        .expect("the query point lies on the interpolation segment");
    assert_eq!(interp.street, Some("Dateline Street"));
    assert_eq!(
        interp.house_number, 20,
        "midpoint of a 10..30 even interpolation is 20; a long-arc snap point \
         drives the accumulated length far past the way length and produces a \
         wildly wrong number"
    );

    // The snap point itself must also stay on the short arc. +/-180 are the
    // same meridian, so accept either sign, but nothing near 0.
    let candidate = reader
        .candidates(0.0, 180.0)
        .expect("valid query")
        .interpolations
        .into_iter()
        .next()
        .expect("segment should be a raw candidate too");
    let snap_lon_deg = f64::from(candidate.snap_lon_e7()) * 1e-7;
    assert!(
        snap_lon_deg.abs() > 179.0,
        "snap longitude {snap_lon_deg} should sit on the antimeridian, not at 0"
    );
}

/// Coarse fallback eligibility must depend on whether a fine hit RESOLVES,
/// not on whether a fine segment exists. A nearby interpolation way whose
/// endpoint numbers are unusable used to both produce no house number and
/// suppress the coarse interpolation that would have produced one.
#[test]
fn unresolvable_fine_interpolation_does_not_shadow_the_fallback() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_shadowed_interpolation_input(&input, None);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            fine_search_radius_m: 30.0,
            coarse_search_radius_m: 300.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");
    assert_eq!(
        stats.interp_ways, 1,
        "only the resolvable far way is indexed"
    );

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let (lat, lon) = (55.7, 12.503);
    let result = reader.query(lat, lon).expect("valid query");
    let interp = result
        .interpolation
        .as_ref()
        .expect("the unresolvable near way must not suppress the coarse fallback");
    assert_eq!(interp.street, Some("Far Street"));
    assert_eq!(interp.house_number, 20);

    // candidates() gates its fallback the same way, and into_result() ranks
    // what candidates() collected - all three surfaces must agree.
    let candidates = reader.candidates(lat, lon).expect("valid query");
    assert!(
        candidates
            .interpolations
            .iter()
            .all(|c| c.house_number().is_some()),
        "candidates() must not emit an interpolation it cannot resolve, or its \
         emptiness gate means something different from query()'s"
    );
    assert!(
        candidates
            .interpolations
            .iter()
            .any(|c| c.street() == Some("Far Street")),
        "coarse fallback should have run for candidates() too"
    );
    let ranked = reader
        .candidates(lat, lon)
        .expect("valid query")
        .into_result();
    let ranked_interp = ranked
        .interpolation
        .as_ref()
        .expect("into_result() must agree with query()");
    assert_eq!(ranked_interp.street, interp.street);
    assert_eq!(ranked_interp.house_number, interp.house_number);
}

#[test]
fn synthetic_postal_boundary_query_returns_level_11_match() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_synthetic_postal_boundary_input(&input);

    let stats = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");

    assert_eq!(
        stats.admin_polygons, 1,
        "fixture has one postal boundary polygon"
    );

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");

    let inside = reader.query(55.7000, 12.5005).expect("valid query");
    let postal = inside
        .admin
        .iter()
        .find(|admin| admin.admin_level == 11)
        .expect("query inside the polygon should return the postal-code boundary");
    assert_eq!(postal.name, "4242");
    assert_eq!(
        postal.country_code, None,
        "postal-code boundaries should not fabricate a country code"
    );

    let outside = reader.query(55.7020, 12.5005).expect("valid query");
    assert!(
        outside.admin.iter().all(|admin| admin.admin_level != 11),
        "query outside the polygon must not match the postal boundary"
    );
}

#[test]
fn build_rejects_street_way_coord_count_over_u16_max() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_oversized_street_input(&input);

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("builder should hard-error on street node_count overflow");

    let msg = err.to_string();
    assert!(
        msg.contains("street way: 65536 coords exceeds u16::MAX"),
        "unexpected error: {msg}"
    );
}

#[test]
fn build_rejects_interpolation_way_coord_count_over_u16_max() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_oversized_interpolation_input(&input);

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("builder should hard-error on interpolation node_count overflow");

    let msg = err.to_string();
    assert!(
        msg.contains("interp way: 65536 coords exceeds u16::MAX"),
        "unexpected error: {msg}"
    );
}

#[test]
fn build_rejects_addr_entry_count_over_u16_max_for_one_cell() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_addr_cell_overflow_input(&input);

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("builder should hard-error on per-cell addr entry overflow");

    let msg = err.to_string();
    assert!(
        msg.contains("has 65536 addr entries, exceeds u16::MAX"),
        "unexpected error: {msg}"
    );
    assert!(
        msg.contains("geocode Stage B: cell"),
        "unexpected error: {msg}"
    );
}

/// Tier B5b: per-cell street u16 entry cap.
/// `encode_list` in `crates/lib/src/geocode_index/builder/pass3.rs`. Distinct from the
/// pre-batch per-WAY node_count cap test
/// (`build_rejects_street_way_coord_count_over_u16_max`) - that one
/// pins the cap on a single oversized way; this one pins the cap
/// on aggregation across many small ways landing in the same S2
/// cell.
#[test]
fn build_rejects_street_entry_count_over_u16_max_for_one_cell() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_street_cell_overflow_input(&input);

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("builder should hard-error on per-cell street entry overflow");

    let msg = err.to_string();
    assert!(
        msg.contains("street entries, exceeds u16::MAX"),
        "unexpected error: {msg}"
    );
    assert!(
        msg.contains("geocode Stage B: cell"),
        "unexpected error: {msg}"
    );
}

/// Tier B5b: per-cell interp u16 entry cap.
/// `encode_list` in `crates/lib/src/geocode_index/builder/pass3.rs`. Distinct from the
/// pre-batch per-WAY node_count cap test
/// (`build_rejects_interpolation_way_coord_count_over_u16_max`).
#[test]
fn build_rejects_interp_entry_count_over_u16_max_for_one_cell() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_interp_cell_overflow_input(&input);

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("builder should hard-error on per-cell interp entry overflow");

    let msg = err.to_string();
    assert!(
        msg.contains("interp entries, exceeds u16::MAX"),
        "unexpected error: {msg}"
    );
    assert!(
        msg.contains("geocode Stage B: cell"),
        "unexpected error: {msg}"
    );
}

/// Tier B5: per-cell admin u16 cap. Pre-batch tests covered the
/// street, interpolation, and addr u16 caps; the admin cell cap at
/// `write_admin_index` in `crates/lib/src/geocode_index/builder/admin.rs` was unpinned. The
/// fixture creates 65 536 admin relations all sharing the same
/// outer ring (so every polygon's bbox lands in the same S2 cell).
#[test]
fn build_rejects_admin_entry_count_over_u16_max_for_one_cell() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");

    write_admin_cell_overflow_input(&input);

    let err = build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            // The fixture ring is a centimetre across: any positive
            // tolerance collapses it, and no polygon would reach the cell.
            admin_tolerance_m: 0.0,
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("builder should hard-error on per-cell admin entry overflow");

    let msg = err.to_string();
    assert!(
        msg.contains("entries, exceeds u16::MAX"),
        "unexpected error: {msg}"
    );
    assert!(
        msg.contains("admin"),
        "error must mention the admin cell context: {msg}"
    );
}

/// A node still present in the shared node file must not extend a way whose
/// declared geometry ends before it. Exercise both fine/coarse query consumers.
#[test]
fn segment_distance_respects_the_owning_way_node_count() {
    use pbfhogg::geocode_index::{
        builder,
        reader::{QueryError, Reader},
    };

    for interpolation in [false, true] {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("input.osm.pbf");
        let index_dir = dir.path().join("index");
        if interpolation {
            write_synthetic_interpolation_input(&input);
        } else {
            write_synthetic_indexed_input(&input);
        }
        build_index(
            &input,
            &builder::BuildConfig {
                ..Default::default()
            },
            &index_dir,
            false,
            &crate::common::test_host(),
        )
        .expect("build fixture");
        let lon = if interpolation { 12.5030 } else { 12.5005 };
        let reader = Reader::open(&index_dir).expect("open baseline");
        let baseline = reader.candidates(55.7, lon).expect("valid query");
        assert!(if interpolation {
            !baseline.interpolations.is_empty()
        } else {
            !baseline.streets.is_empty()
        });
        drop(baseline);
        drop(reader);

        let (file, count_offset) = if interpolation {
            ("interp_ways.bin", 20)
        } else {
            ("street_ways.bin", 12)
        };
        let path = index_dir.join(file);
        let original = std::fs::read(&path).expect("read way");
        let count = u16::from_le_bytes([original[count_offset], original[count_offset + 1]]);
        assert!(count >= 2);
        let (nodes_file, entries_files) = if interpolation {
            (
                "interp_nodes.bin",
                ["interp_entries.bin", "coarse_interp_entries.bin"],
            )
        } else {
            (
                "street_nodes.bin",
                ["street_entries.bin", "coarse_street_entries.bin"],
            )
        };
        // Keep the owning way intact and append another way's readable nodes.
        // The invalid last-node segment can now produce a plausible distance
        // unless the query checks the owning way's count.
        let nodes_path = index_dir.join(nodes_file);
        let mut nodes = std::fs::read(&nodes_path).expect("read nodes");
        let extra = nodes.clone();
        nodes.extend_from_slice(&extra);
        std::fs::write(nodes_path, nodes).expect("append adjacent geometry");
        for entries_file in entries_files {
            let entries_path = index_dir.join(entries_file);
            let mut entries = std::fs::read(&entries_path).expect("read entries");
            let mut offset = 0;
            while offset < entries.len() {
                let len = usize::from(u16::from_le_bytes([entries[offset], entries[offset + 1]]));
                offset += 2;
                for _ in 0..len {
                    entries[offset + 4..offset + 6].copy_from_slice(&(count - 1).to_le_bytes());
                    offset += 6;
                }
            }
            std::fs::write(entries_path, entries).expect("set last-node segment");
        }
        // Open certifies spans, not entry contents, so the corrupt entries
        // are refused by the lookups that read them, never skipped into a
        // shorter answer nor answered from the next way's nodes.
        let reader = Reader::open(&index_dir).expect("spans remain in bounds");
        let dangling = |err: QueryError| {
            matches!(
                err,
                QueryError::DanglingSegment { segment_index, node_count, .. }
                    if segment_index == count - 1 && node_count == count
            )
        };
        let err = reader
            .candidates(55.7, lon)
            .map(drop)
            .expect_err("candidates refuses the entry");
        assert!(dangling(err), "{err}");
        let err = reader
            .query(55.7, lon)
            .map(drop)
            .expect_err("query refuses the entry");
        assert!(dangling(err), "{err}");
    }
}

#[test]
fn force_rebuild_preserves_open_reader_mappings() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    let config = pbfhogg::geocode_index::builder::BuildConfig::default();
    build_index(
        &input,
        &config,
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("initial build");
    let old = pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("old reader");
    let before = old.query(55.70005, 12.5005).expect("before");
    assert!(before.address.is_some());
    #[cfg(unix)]
    let old_inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(index_dir.join("strings.bin"))
            .expect("old strings")
            .ino()
    };
    build_index(
        &input,
        &config,
        &index_dir,
        true,
        &crate::common::test_host(),
    )
    .expect("refresh");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let new_inode = std::fs::metadata(index_dir.join("strings.bin"))
            .expect("new strings")
            .ino();
        assert_ne!(old_inode, new_inode, "refresh must replace mapped inodes");
    }
    let after = old
        .query(55.70005, 12.5005)
        .expect("old reader after refresh");
    assert_eq!(
        before.address.as_ref().map(|a| a.house_number),
        after.address.as_ref().map(|a| a.house_number)
    );
    pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("new reader");
}

/// An open through a directory handle reads the directory the handle names,
/// whatever its path names now: moved aside and replaced by a broken index,
/// the pinned build still opens and answers, and removing one of its files
/// fails the open rather than reading the file from elsewhere.
#[cfg(unix)]
#[test]
fn open_dir_reads_the_pinned_directory_only() {
    use pbfhogg::geocode_index::reader::Reader;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    let config = pbfhogg::geocode_index::builder::BuildConfig::default();
    build_index(
        &input,
        &config,
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build");
    let pin = std::fs::File::open(&index_dir).expect("open index directory");
    let aside = dir.path().join("aside");
    std::fs::rename(&index_dir, &aside).expect("move aside");
    std::fs::create_dir(&index_dir).expect("replacement directory");
    std::fs::write(index_dir.join("geocode_header.bin"), b"broken").expect("broken header");
    let err = Reader::open(&index_dir)
        .err()
        .expect("the path names the broken index");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidData { .. })
            && err.to_string().contains("geocode header too short"),
        "{err}"
    );
    let pinned = Reader::open_dir(&pin).expect("pinned build opens");
    assert!(
        pinned
            .query(55.70005, 12.5005)
            .expect("query")
            .address
            .is_some()
    );
    std::fs::remove_file(aside.join("strings.bin")).expect("remove a pinned file");
    let Err(err) = Reader::open_dir(&pin) else {
        panic!("a removed file fails the open");
    };
    assert!(err.to_string().contains("strings.bin"), "{err}");
}

/// A symlink naming the index directory is followed; an index file that is a
/// symlink is refused, so no file resolves outside the directory.
#[cfg(unix)]
#[test]
fn reader_refuses_symlinked_index_files() {
    use pbfhogg::geocode_index::reader::Reader;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let index_dir = dir.path().join("index");
    write_synthetic_indexed_input(&input);
    let config = pbfhogg::geocode_index::builder::BuildConfig::default();
    build_index(
        &input,
        &config,
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&index_dir, &link).expect("directory symlink");
    Reader::open(&link).expect("a symlinked directory opens");
    let moved = dir.path().join("strings.bin");
    std::fs::rename(index_dir.join("strings.bin"), &moved).expect("move strings");
    std::os::unix::fs::symlink(&moved, index_dir.join("strings.bin")).expect("file symlink");
    let Err(err) = Reader::open(&index_dir) else {
        panic!("a symlinked index file is refused");
    };
    assert!(err.to_string().contains("strings.bin"), "{err}");
}

#[test]
fn repeated_multiblob_geocode_builds_have_identical_files() {
    use pbfhogg::block_builder::{BlockBuilder, HeaderBuilder};
    use pbfhogg::geocode_index::builder;
    use pbfhogg::writer::{Compression, PbfWriter};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let mut writer = PbfWriter::new(
        std::io::BufWriter::new(std::fs::File::create(&input).expect("create input")),
        Compression::None,
    );
    writer
        .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
        .expect("write header");
    // Cross the admission boundary in both phases, with distinct strings to
    // expose any completion-order interning or record numbering.
    for id in 1..=260 {
        let mut block = BlockBuilder::new();
        let number = id.to_string();
        block.add_node(
            id,
            557_000_000,
            125_000_000 + i32::try_from(id).expect("small fixture ID"),
            [
                ("addr:housenumber", number.as_str()),
                ("addr:street", "Batch Street"),
            ],
            None,
        );
        writer
            .write_primitive_block(block.take().expect("block").expect("node"))
            .expect("write node");
    }
    for id in 1..=260 {
        let mut block = BlockBuilder::new();
        let name = format!("Street {id}");
        block.add_way(
            id,
            [("highway", "residential"), ("name", name.as_str())],
            &[1, 260],
            None,
        );
        writer
            .write_primitive_block(block.take().expect("block").expect("way"))
            .expect("write way");
    }
    writer.flush().expect("flush input");
    drop(writer);
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    for output_dir in [&a, &b] {
        build_index(
            &input,
            &builder::BuildConfig {
                ..Default::default()
            },
            output_dir,
            false,
            &crate::common::test_host(),
        )
        .expect("build fixture");
    }
    let mut compared = 0;
    for entry in std::fs::read_dir(&a).expect("list output") {
        let entry = entry.expect("directory entry");
        assert!(entry.file_type().expect("type").is_file());
        assert_eq!(
            std::fs::read(entry.path()).expect("first build"),
            std::fs::read(b.join(entry.file_name())).expect("second build"),
            "different output: {:?}",
            entry.file_name(),
        );
        compared += 1;
    }
    assert!(compared > 0);
    assert_eq!(
        compared,
        std::fs::read_dir(&b).expect("list second build").count()
    );
}

/// The all-record-kinds fixture with blob `blob`'s indexdata kind byte
/// forged from `honest_kind` to `to` (0 node, 1 way, 2 relation), a lie no
/// producer writes. Blob 0 is the header; the fixture's nodes, ways and
/// relations are one blob each, in that order.
fn forged_kind_claim(dir: &Path, blob: usize, honest_kind: u8, to: u8) -> std::path::PathBuf {
    let honest = dir.join("honest.osm.pbf");
    write_all_record_kinds_input(&honest);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let lying = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, blob, |index| {
        assert_eq!(
            index[1], honest_kind,
            "blob {blob} claims the expected kind"
        );
        index[1] = to;
    });
    let path = dir.join(format!("blob-{blob}-claims-{to}.osm.pbf"));
    std::fs::write(&path, lying).expect("write forged");
    path
}

/// Build `input` and assert the refusal: an `IndexdataMismatch` carrying
/// the contradiction, and no index published.
fn assert_claim_refused(
    input: &Path,
    dir: &Path,
    claimed: pbfhogg::ElementKind,
    found: pbfhogg::ElementKind,
) {
    let index_dir = dir.join("refused-index");
    let err = build_index(
        input,
        &pbfhogg::geocode_index::builder::BuildConfig::default(),
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect_err("a lying kind claim must refuse the build");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
        "expected IndexdataMismatch, got: {err}"
    );
    assert_eq!(
        err.kind_contradiction(),
        Some(pbfhogg::KindContradiction { claimed, found }),
        "{err}"
    );
    assert!(
        !index_dir.join("geocode_header.bin").exists(),
        "a refused build must publish no index"
    );
}

/// The honest fixture builds, so the refusals below are about the forged
/// claim and not the fixture shape.
#[test]
fn honest_kind_claims_build_the_all_record_kinds_index() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("honest.osm.pbf");
    write_all_record_kinds_input(&input);
    let stats = build_into(&input, &dir.path().join("index"), false);
    assert!(stats.street_ways >= 1);
}

/// Pass 1 decodes relation-claimed blobs only: a way blob claiming
/// relations reaches its pipelined reader.
#[test]
fn pass_one_refuses_a_way_blob_claiming_relations() {
    let dir = crate::common::test_scratch();
    let input = forged_kind_claim(dir.path(), 2, 1, 2);
    assert_claim_refused(
        &input,
        dir.path(),
        pbfhogg::ElementKind::Relation,
        pbfhogg::ElementKind::Way,
    );
}

/// Pass 1 skips a relation blob claiming ways, so the pass 1.5 raw scan
/// is the one that reads it and must refuse.
#[test]
fn pass_one_five_refuses_a_relation_blob_claiming_ways() {
    let dir = crate::common::test_scratch();
    let input = forged_kind_claim(dir.path(), 3, 2, 1);
    assert_claim_refused(
        &input,
        dir.path(),
        pbfhogg::ElementKind::Way,
        pbfhogg::ElementKind::Relation,
    );
}

/// Same raw scan, with nodes held by a blob claiming ways.
#[test]
fn pass_one_five_refuses_a_node_blob_claiming_ways() {
    let dir = crate::common::test_scratch();
    let input = forged_kind_claim(dir.path(), 1, 0, 1);
    assert_claim_refused(
        &input,
        dir.path(),
        pbfhogg::ElementKind::Way,
        pbfhogg::ElementKind::Node,
    );
}

/// A way blob claiming nodes is invisible to passes 1 and 1.5 and is
/// first decoded by pass 2a, whose pool must refuse it.
#[test]
fn pass_two_a_refuses_a_way_blob_claiming_nodes() {
    let dir = crate::common::test_scratch();
    let input = forged_kind_claim(dir.path(), 2, 1, 0);
    assert_claim_refused(
        &input,
        dir.path(),
        pbfhogg::ElementKind::Node,
        pbfhogg::ElementKind::Way,
    );
}

// ---------------------------------------------------------------------------
// The search radius is searched in full
//
// The reader used to read only the query's cell and its eight neighbours, at
// each level. Those nine cells reach about one smallest cell width from the
// query (some 46 m at the default street level, 367 m at the default coarse
// level), less than the default radii, so a street or address inside the
// radius but outside the nine cells was passed over: for a farther one inside
// them, or for nothing. The fixtures below place a record just there, found
// by asking s2 which cells the query reads first.
// ---------------------------------------------------------------------------

/// The query's cell at `level` and its neighbours: the 3x3 block a query
/// reads first.
fn query_block(lat: f64, lon: f64, level: u8) -> Vec<u64> {
    let (cell, mut cells) = admin_cell_neighborhood(lat, lon, level);
    cells.push(cell);
    cells
}

fn cell_at(lat: f64, lon: f64, level: u8) -> u64 {
    s2::cellid::CellID::from(s2::latlng::LatLng::from_degrees(lat, lon))
        .parent(u64::from(level))
        .0
}

/// The point `metres` from `(lat, lon)` toward bearing `theta` (radians from
/// north), in the reader's distance (latitude, and longitude scaled by the
/// cosine of the query's latitude).
fn toward(lat: f64, lon: f64, metres: f64, theta: f64) -> (f64, f64) {
    let d = metres / pbfhogg::geo::EARTH_RADIUS_M;
    (
        lat + (d * theta.cos()).to_degrees(),
        lon + (d * theta.sin() / lat.to_radians().cos()).to_degrees(),
    )
}

fn to_e7(degrees: f64) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    let e7 = (degrees * 1e7).round() as i32;
    e7
}

/// A short straight way crossing bearing `theta` at right angles, `metres`
/// from the query, `half` metres to each side: its nearest point to the
/// query is its middle, at `metres`. Returned as E7 endpoints.
fn crossing(lat: f64, lon: f64, metres: f64, theta: f64, half: f64) -> [(i32, i32); 2] {
    let (mid_lat, mid_lon) = toward(lat, lon, metres, theta);
    let side = theta + std::f64::consts::FRAC_PI_2;
    let ends = [half, -half].map(|h| {
        let (dlat, dlon) = toward(lat, lon, h, side);
        (to_e7(mid_lat + dlat - lat), to_e7(mid_lon + dlon - lon))
    });
    [ends[0], ends[1]]
}

/// Whether every sampled point of the way between `ends` lies in `cells`
/// (`inside`), or none does (`!inside`).
fn way_cells_all(ends: [(i32, i32); 2], level: u8, cells: &[u64], inside: bool) -> bool {
    (0..=64).all(|k| {
        let t = f64::from(k) / 64.0;
        let lat = (f64::from(ends[0].0) + t * f64::from(ends[1].0 - ends[0].0)) / 1e7;
        let lon = (f64::from(ends[0].1) + t * f64::from(ends[1].1 - ends[0].1)) / 1e7;
        cells.contains(&cell_at(lat, lon, level)) == inside
    })
}

/// A way's two ends, `(lat, lon)` in E7.
type WayEnds = [(i32, i32); 2];

/// A query near (35, 44) and a bearing from it along which a way crossing at
/// `metres` lies wholly outside the query's 3x3 block at `level`, with, when
/// `inside_metres` is given, a second bearing along which a way crossing at
/// that distance lies wholly inside it. Near (35.26, 45), a corner of the S2
/// cube, cells are near their smallest, so the block reaches least there.
fn outside_block_geometry(
    level: u8,
    metres: f64,
    half: f64,
    inside_metres: Option<f64>,
) -> (f64, f64, WayEnds, Option<WayEnds>) {
    for step in 0..400 {
        let lat = 35.0 + f64::from(step) * 0.000_13;
        let lon = 44.0 + f64::from(step) * 0.000_07;
        let block = query_block(lat, lon, level);
        let bearings = (0..180).map(|k| f64::from(k) * std::f64::consts::TAU / 180.0);
        let Some(outside) = bearings
            .clone()
            .map(|theta| crossing(lat, lon, metres, theta, half))
            .find(|&ends| way_cells_all(ends, level, &block, false))
        else {
            continue;
        };
        let Some(inside_metres) = inside_metres else {
            return (lat, lon, outside, None);
        };
        if let Some(inside) = bearings
            .map(|theta| crossing(lat, lon, inside_metres, theta, half))
            .find(|&ends| way_cells_all(ends, level, &block, true))
        {
            return (lat, lon, outside, Some(inside));
        }
    }
    panic!("no query near (35, 44) has the geometry the test needs");
}

/// Nodes and a named residential way between `ends`, IDs from `id`.
fn named_way(
    id: i64,
    ends: [(i32, i32); 2],
    name: &'static str,
) -> (Vec<TestNode<'static>>, TestWay<'static>) {
    let nodes = ends
        .iter()
        .zip(id..)
        .map(|(&(lat, lon), node)| TestNode {
            id: node,
            lat,
            lon,
            tags: vec![],
            meta: None,
        })
        .collect();
    let way = TestWay {
        id,
        refs: vec![id, id + 1],
        tags: vec![("highway", "residential"), ("name", name)],
        meta: None,
    };
    (nodes, way)
}

fn build_default_index(dir: &Path, nodes: &[TestNode], ways: &[TestWay]) -> std::path::PathBuf {
    let input = dir.join("input.osm.pbf");
    let index_dir = dir.join("index");
    write_test_pbf_sorted(&input, nodes, ways, &[]);
    build_index(
        &input,
        &pbfhogg::geocode_index::builder::BuildConfig {
            ..Default::default()
        },
        &index_dir,
        false,
        &crate::common::test_host(),
    )
    .expect("build should succeed");
    index_dir
}

/// A street 60 m away, outside the query's street-level neighbourhood, is
/// nearer than one 70 m away inside it; both are within the default 75 m
/// radius. The query must answer the nearer, not the one the neighbourhood
/// happens to hold.
#[test]
fn fine_search_finds_the_nearer_street_outside_the_query_neighbourhood() {
    let level = 17;
    let (lat, lon, near, far) = outside_block_geometry(level, 60.0, 4.0, Some(70.0));
    let far = far.expect("a far street inside the block");
    let (mut nodes, near_way) = named_way(10, near, "Near Street");
    let (far_nodes, far_way) = named_way(20, far, "Far Street");
    nodes.extend(far_nodes);
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &[near_way, far_way]);

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let street = reader
        .query(lat, lon)
        .expect("valid query")
        .street
        .expect("a street within the radius");
    assert_eq!(street.name, "Near Street", "{street:?}");
    assert!((street.distance_m - 60.0).abs() < 0.5, "{street:?}");

    let names: Vec<&str> = reader
        .candidates(lat, lon)
        .expect("valid query")
        .streets
        .iter()
        .map(|street| street.name)
        .collect();
    assert!(
        names.contains(&"Near Street") && names.contains(&"Far Street"),
        "every street within the radius is a candidate: {names:?}"
    );
}

/// With nothing within the fine radius, the coarse search answers. A street
/// 800 m away and outside the query's coarse-level neighbourhood is within
/// the default 1000 m coarse radius, and must be found.
#[test]
fn coarse_search_finds_a_street_outside_the_query_neighbourhood() {
    let level = 14;
    let (lat, lon, ends, _) = outside_block_geometry(level, 800.0, 20.0, None);
    let (nodes, way) = named_way(10, ends, "Distant Street");
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &[way]);

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let street = reader
        .query(lat, lon)
        .expect("valid query")
        .street
        .expect("a street within the coarse radius");
    assert_eq!(street.name, "Distant Street");
    assert!((street.distance_m - 800.0).abs() < 2.0, "{street:?}");
    let streets = reader.candidates(lat, lon).expect("valid query").streets;
    assert!(
        !streets.is_empty() && streets.iter().all(|street| street.name == "Distant Street"),
        "the coarse candidates hold the street: {streets:?}"
    );
}

/// A named highway that also carries `addr:interpolation` is a street: the
/// street rule is a named, non-excluded highway, whatever else the way is.
/// Its interpolation role (here unusable: no address on its ends) must not
/// drop it from the street set.
#[test]
fn a_named_highway_tagged_as_interpolation_is_still_a_street() {
    let nodes = vec![
        TestNode {
            id: 1,
            lat: 550_000_000,
            lon: 120_000_000,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 2,
            lat: 550_000_000,
            lon: 120_010_000,
            tags: vec![],
            meta: None,
        },
    ];
    let way = TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![
            ("highway", "residential"),
            ("name", "Example Road"),
            ("addr:interpolation", "all"),
        ],
        meta: None,
    };
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &[way]);
    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let result = reader.query(55.0, 12.0005).expect("valid query");
    let street = result.street.expect("the highway answers as a street");
    assert_eq!(street.name, "Example Road", "{street:?}");
    assert!(street.distance_m < 0.5, "{street:?}");
    assert!(result.interpolation.is_none(), "{:?}", result.interpolation);
}

/// Interpolation ways are rare, and a query skips the coarse search for them
/// where no coarse cell near it lists one. An interpolation way 800 m away,
/// outside the coarse neighbourhood, is near enough to be found.
#[test]
fn coarse_search_finds_an_interpolation_way_outside_the_query_neighbourhood() {
    let level = 14;
    let (lat, lon, ends, _) = outside_block_geometry(level, 800.0, 20.0, None);
    let nodes: Vec<TestNode> = ends
        .iter()
        .zip([("10", 100), ("30", 101)])
        .map(|(&(lat, lon), (number, id))| TestNode {
            id,
            lat,
            lon,
            tags: vec![("addr:housenumber", number), ("addr:street", "Far Interp")],
            meta: None,
        })
        .collect();
    let way = TestWay {
        id: 200,
        refs: vec![100, 101],
        tags: vec![
            ("addr:interpolation", "even"),
            ("addr:street", "Far Interp"),
        ],
        meta: None,
    };
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &[way]);

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let interpolation = reader
        .query(lat, lon)
        .expect("valid query")
        .interpolation
        .expect("an interpolation way within the coarse radius");
    assert_eq!(interpolation.street, Some("Far Interp"));
    assert!(
        (interpolation.distance_m - 800.0).abs() < 2.0,
        "{interpolation:?}"
    );
}

/// Next to a pole longitude costs little, so the nearest point of a street
/// can be the end the query reaches across the antimeridian side: at 89.99 S
/// a query at longitude -170 is about 388 m from the end at 170 of a street
/// from longitude 0 to 170, and over 3 km from its start.
#[test]
fn polar_street_is_measured_to_its_nearest_end() {
    let lat = -89.99;
    let (nodes, way) = named_way(
        10,
        [(to_e7(lat), 0), (to_e7(lat), to_e7(170.0))],
        "Polar Street",
    );
    let dir = crate::common::test_scratch();
    let index_dir = build_default_index(dir.path(), &nodes, &[way]);

    let reader =
        pbfhogg::geocode_index::reader::Reader::open(&index_dir).expect("reader should open");
    let street = reader
        .query(lat, -170.0)
        .expect("valid query")
        .street
        .expect("the street's end is within the coarse radius");
    assert_eq!(street.name, "Polar Street");
    let expected = 20f64.to_radians() * lat.to_radians().cos() * pbfhogg::geo::EARTH_RADIUS_M;
    assert!(
        (street.distance_m - expected).abs() < 1.0,
        "{street:?}, expected {expected}"
    );
}
