//! `inspect::count_tags`: what is counted, the order of the rows, the options,
//! and what false indexdata and tag key lists do. The test that skips by an
//! honest tag key list, which needs the binary, is the CLI package's
//! crates/cli/tests/cli_tags_count.rs.

use crate::common::{generate_nodes, generate_ways, write_multi_block_test_pbf};
use pbfhogg::inspect::{CountTagsOptions, TagCount, TagCountOrder, count_tags};
use pbfhogg::{TagExpression, TypeFilter};

/// Rows by name, one worker, and permission for input without indexdata.
fn by_name() -> CountTagsOptions {
    CountTagsOptions {
        order: TagCountOrder::NameAsc,
        allow_unindexed: true,
        parallelism: pbfhogg::Parallelism::from_jobs(1),
        ..CountTagsOptions::default()
    }
}

fn parsed(texts: &[&str]) -> Vec<TagExpression> {
    texts
        .iter()
        .map(|text| text.parse().expect("expression"))
        .collect()
}

const NODES_ONLY: TypeFilter = TypeFilter {
    nodes: true,
    ways: false,
    relations: false,
};
const WAYS_ONLY: TypeFilter = TypeFilter {
    nodes: false,
    ways: true,
    relations: false,
};

/// `(key, value, count)` of every row, `None` for a key row, in the order
/// the run returned them.
fn listed(rows: Vec<TagCount>) -> Vec<(String, Option<String>, u64)> {
    rows.into_iter()
        .map(|t| (t.key, t.value, t.count))
        .collect()
}

fn key(k: &str, n: u64) -> (String, Option<String>, u64) {
    (k.to_string(), None, n)
}

fn pair(k: &str, v: &str, n: u64) -> (String, Option<String>, u64) {
    (k.to_string(), Some(v.to_string()), n)
}

#[test]
fn tag_counts_refuse_a_late_partial_index_after_workers_start() {
    use pbfhogg::block_builder::BlockBuilder;
    use pbfhogg::writer::{Compression, PbfWriter};
    use pbfhogg::{ByteOffset, ErrorKind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct PoolRan(AtomicBool);
    impl pbfhogg::debug::InstrumentSink for PoolRan {
        fn marker(&self, _: &str) {}

        fn counter(&self, name: &str, _: i64) {
            if name == "classify_unordered_dispatch_send_wait_ns" {
                self.0.store(true, Ordering::Relaxed);
            }
        }
    }

    let dir = crate::common::test_scratch();
    let input = dir.path().join("late-index.osm.pbf");
    let opts = CountTagsOptions {
        allow_unindexed: false,
        ..by_name()
    };
    // The tail lies beyond the producer batches and the dispatch queue.
    const NODE_BLOBS: usize = 2_048;
    crate::common::write_many_block_pbf(&input, NODE_BLOBS);
    let clean = count_tags(&input, &opts, &crate::common::test_host()).expect("count indexed tags");
    assert_eq!(
        listed(clean.rows),
        [
            key("building", 1),
            key("highway", 1),
            key("name", NODE_BLOBS as u64 * 3),
            key("type", 1)
        ]
    );

    let indexed = std::fs::read(&input).expect("read indexed fixture");
    let broken = crate::common::adversarial::mutate_blob_payload(&indexed, 2, |payload| {
        *payload = vec![0xff];
    });
    let run = |bytes: &[u8]| {
        std::fs::write(&input, bytes).expect("write fixture");
        let ran = Arc::new(PoolRan::default());
        let host = pbfhogg::host::Host {
            invocation: pbfhogg::host::Invocation::with_sink(Arc::clone(&ran) as Arc<_>),
            ..crate::common::test_host()
        };
        let Err(error) = count_tags(&input, &opts, &host) else {
            panic!("counted tags in a malformed fixture");
        };
        assert!(ran.0.load(Ordering::Relaxed));
        error
    };
    assert_eq!(run(&broken).blob_index(), Some(2));

    let tail_offset = broken.len() as u64;
    let mut writer = PbfWriter::new(broken, Compression::None);
    let mut tail = BlockBuilder::new();
    tail.add_node(1, 0, 0, [("tail", "yes")], None);
    writer
        .write_primitive_block_no_indexdata(tail.take().expect("build tail").expect("node block"))
        .expect("write unindexed tail");
    let error = run(&writer.into_inner().expect("mixed fixture"));
    assert!(matches!(
        error.kind(),
        ErrorKind::MissingIndexdata { partial: true, .. }
    ));
    assert_eq!(error.source_path(), Some(input.as_path()));
    assert_eq!(error.blob_index(), Some(NODE_BLOBS as u64 + 3));
    assert_eq!(error.byte_offset(), Some(ByteOffset(tail_offset)));
}

/// amenity=cafe 3 and shop=bakery 2 on nodes; highway=primary 3 and
/// highway=secondary 1 on ways, one of the primary ways also `amenity`
/// with the empty value.
fn write_basic(input: &std::path::Path) {
    let mut nodes = generate_nodes(5, 1);
    for (i, n) in nodes.iter_mut().enumerate() {
        n.tags = if i < 3 {
            vec![("amenity", "cafe")]
        } else {
            vec![("shop", "bakery")]
        };
    }
    let mut ways = generate_ways(4, 1_000, 2, 1);
    for (i, w) in ways.iter_mut().enumerate() {
        w.tags = match i {
            0 => vec![("highway", "primary"), ("amenity", "")],
            3 => vec![("highway", "secondary")],
            _ => vec![("highway", "primary")],
        };
    }
    write_multi_block_test_pbf(input, &nodes, &ways, &[], 100);
}

/// osmium's rule: no expression and a key expression count keys; an
/// expression with `=` counts pairs; a tag both select counts in both rows.
/// `NameAsc` puts a key row before its pairs, and the empty value is a pair
/// of its own.
#[test]
fn keys_and_pairs_follow_the_expressions() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_basic(&input);
    let host = crate::common::test_host();
    let run = |exprs: &[&str]| {
        let mut opts = by_name();
        opts.expressions = parsed(exprs);
        listed(count_tags(&input, &opts, &host).expect("count_tags").rows)
    };

    assert_eq!(
        run(&[]),
        vec![key("amenity", 4), key("highway", 4), key("shop", 2)]
    );
    assert_eq!(run(&["highway"]), vec![key("highway", 4)]);
    assert_eq!(
        run(&["highway=*"]),
        vec![
            pair("highway", "primary", 3),
            pair("highway", "secondary", 1)
        ]
    );
    assert_eq!(
        run(&["highway=primary"]),
        vec![pair("highway", "primary", 3)]
    );
    assert_eq!(
        run(&["amenity", "amenity=*", "w/highway"]),
        vec![
            key("amenity", 4),
            pair("amenity", "", 1),
            pair("amenity", "cafe", 3),
            key("highway", 4),
        ]
    );
    assert_eq!(
        run(&["n/amenity", "w/amenity=*"]),
        vec![key("amenity", 3), pair("amenity", "", 1)],
        "each route's type prefix applies to its own rows"
    );
}

/// The count orders break ties by name, a key row before its pairs; the
/// name orders reverse it whole.
#[test]
fn rows_sort_as_osmium_names_do() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_basic(&input);
    let host = crate::common::test_host();
    let run = |order| {
        let mut opts = by_name();
        opts.expressions = parsed(&["amenity", "amenity=*", "highway"]);
        opts.order = order;
        listed(count_tags(&input, &opts, &host).expect("count_tags").rows)
    };
    let (k_amenity, empty, cafe, k_highway) = (
        key("amenity", 4),
        pair("amenity", "", 1),
        pair("amenity", "cafe", 3),
        key("highway", 4),
    );
    assert_eq!(
        run(TagCountOrder::CountDesc),
        vec![
            k_amenity.clone(),
            k_highway.clone(),
            cafe.clone(),
            empty.clone()
        ]
    );
    assert_eq!(
        run(TagCountOrder::CountAsc),
        vec![
            empty.clone(),
            cafe.clone(),
            k_amenity.clone(),
            k_highway.clone()
        ]
    );
    assert_eq!(
        run(TagCountOrder::NameDesc),
        vec![k_highway, cafe, empty, k_amenity]
    );
}

/// The run's figures: each kind of row the run selected, whatever the
/// count thresholds keep, and only the type filter and expressions narrow
/// them.
#[test]
fn row_totals_are_from_before_the_thresholds() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_basic(&input);
    let host = crate::common::test_host();

    let run = |opts: &CountTagsOptions| {
        let counts = count_tags(&input, opts, &host).expect("count_tags");
        (counts.key_rows, counts.pair_rows, counts.rows.len())
    };

    // Every threshold sees the same three keys: amenity 4, highway 4, shop 2.
    let mut opts = by_name();
    assert_eq!(run(&opts), (3, 0, 3));
    opts.min_count = 3;
    assert_eq!(run(&opts), (3, 0, 2));
    opts.min_count = 5;
    assert_eq!(run(&opts), (3, 0, 0), "keys counted, none passed");
    opts.min_count = 0;
    opts.max_count = Some(2);
    assert_eq!(run(&opts), (3, 0, 1));
    opts.min_count = 3;
    assert_eq!(run(&opts), (3, 0, 0), "no count is within both limits");

    // The type filter and the expressions narrow what is counted; the
    // thresholds apply to both kinds of row.
    let mut opts = by_name();
    opts.type_filter = NODES_ONLY;
    assert_eq!(run(&opts), (2, 0, 2));
    opts.type_filter = TypeFilter::none();
    assert_eq!(run(&opts), (0, 0, 0));
    let mut opts = by_name();
    opts.expressions = parsed(&["highway", "*=*"]);
    assert_eq!(run(&opts), (1, 5, 6));
    opts.min_count = 3;
    assert_eq!(
        run(&opts),
        (1, 5, 3),
        "highway, amenity=cafe, highway=primary"
    );
}

/// jobs=1 and jobs=4 must produce identical per-blob classification +
/// per-tag count merges. Multi-blob fixture forces the sharding path
/// to actually split work across workers.
#[test]
fn tags_count_parallel_classify_parity() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    // 40 nodes, each alternating between two keys; block_size=10 -> 4
    // node blobs. Each blob gets a representative mix so no worker sees
    // a trivially-empty blob.
    let mut nodes = generate_nodes(40, 1);
    for (i, n) in nodes.iter_mut().enumerate() {
        n.tags = if i % 2 == 0 {
            vec![("amenity", "cafe")]
        } else {
            vec![("amenity", "bar"), ("outdoor_seating", "yes")]
        };
    }
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 10);

    // Keys alone, pairs alone, and both routes at once.
    let selections: [&[&str]; 3] = [&[], &["*=*"], &["amenity", "outdoor_seating=*"]];
    for exprs in selections {
        let mut opts = by_name();
        opts.expressions = parsed(exprs);
        opts.parallelism = pbfhogg::Parallelism::from_jobs(1);
        let seq = count_tags(&input, &opts, &crate::common::test_host())
            .expect("count_tags seq")
            .rows;
        opts.parallelism = pbfhogg::Parallelism::from_jobs(4);
        let par = count_tags(&input, &opts, &crate::common::test_host())
            .expect("count_tags par")
            .rows;
        // NameAsc orders both runs the same way, since names are unique.
        let (seq, par) = (listed(seq), listed(par));
        assert_eq!(seq, par, "{exprs:?}: counts diverge under -j 4");
        // Sanity: we actually have some counts to compare.
        assert!(!seq.is_empty(), "{exprs:?}: fixture must produce a count");
    }
}

/// The blob filter must fall back to decoding everything when an expression's
/// key matcher cannot be expressed as key-set membership.
///
/// `*=yes` has an `Always` key matcher, which constrains no key at all. If the
/// filter kept the keys contributed by the *other* expression it would skip
/// blobs the unconstrained one still matches - the filter is a union.
#[test]
fn an_unconstrainable_key_matcher_does_not_skip_blobs() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    let mut nodes = generate_nodes(40, 1);
    for (i, n) in nodes.iter_mut().enumerate() {
        n.tags = if i < 20 {
            vec![("amenity", "cafe")]
        } else {
            vec![("building", "yes")]
        };
    }
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 10);

    let mut opts = by_name();
    opts.expressions = parsed(&["amenity=cafe", "*=yes"]);
    let got = listed(
        count_tags(&input, &opts, &crate::common::test_host())
            .expect("count_tags")
            .rows,
    );

    assert_eq!(
        got,
        vec![pair("amenity", "cafe", 20), pair("building", "yes", 20)],
        "the `building=yes` blobs carry no `amenity` key, so a filter that \
         kept `amenity` from the first expression would skip them and lose \
         every `*=yes` match in them"
    );
}

/// Frame ordinals of the claim fixture: header, nodes, ways.
const NODE_BLOB: usize = 1;
const WAY_BLOB: usize = 2;

/// The fixture with frame `blob`'s indexdata kind byte set to `kind`
/// (0 node, 1 way): a lie no producer writes. `None` leaves it honest.
fn claim_fixture(dir: &std::path::Path, forge: Option<(usize, u8)>) -> std::path::PathBuf {
    let honest = dir.join("honest.osm.pbf");
    let node = |id| crate::common::TestNode {
        id,
        lat: 0,
        lon: 0,
        tags: vec![("amenity", "cafe")],
        meta: None,
    };
    let way = crate::common::TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![("highway", "primary")],
        meta: None,
    };
    crate::common::write_test_pbf_sorted(&honest, &[node(1), node(2)], &[way], &[]);
    let Some((blob, kind)) = forge else {
        return honest;
    };
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, blob, |index| {
        index[1] = kind;
    });
    let path = dir.join(format!("blob-{blob}-claims-{kind}.osm.pbf"));
    std::fs::write(&path, lying).expect("write the forged file");
    path
}

fn assert_contradiction(
    err: &pbfhogg::Error,
    claimed: pbfhogg::ElementKind,
    found: pbfhogg::ElementKind,
    blob: usize,
) {
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
        "{err:?}"
    );
    assert_eq!(
        err.kind_contradiction(),
        Some(pbfhogg::KindContradiction { claimed, found })
    );
    assert_eq!(err.blob_index(), Some(blob as u64));
}

/// A blob decoded under a kind claim that holds another kind is refused,
/// whether or not a type filter narrowed the schedule; the honest file
/// counts both kinds.
#[test]
fn tags_count_refuses_a_blob_holding_another_kind_than_it_claims() {
    let dir = crate::common::test_scratch();
    let host = crate::common::test_host();

    let honest = claim_fixture(dir.path(), None);
    let counts = count_tags(&honest, &by_name(), &host)
        .expect("honest claims run")
        .rows;
    assert_eq!(counts.len(), 2, "the keys amenity and highway");

    // No filter: every blob is scheduled, the way blob claims nodes.
    let dir2 = crate::common::test_scratch();
    let forged = claim_fixture(dir2.path(), Some((WAY_BLOB, 0)));
    let Err(err) = count_tags(&forged, &by_name(), &host) else {
        panic!("a lying claim must be refused");
    };
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Node,
        pbfhogg::ElementKind::Way,
        WAY_BLOB,
    );

    // Ways only: the node blob claiming ways is scheduled and decoded.
    let dir3 = crate::common::test_scratch();
    let forged = claim_fixture(dir3.path(), Some((NODE_BLOB, 1)));
    let mut opts = by_name();
    opts.type_filter = WAYS_ONLY;
    let Err(err) = count_tags(&forged, &opts, &host) else {
        panic!("a lying claim must be refused");
    };
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Way,
        pbfhogg::ElementKind::Node,
        NODE_BLOB,
    );
}

/// The default options count every key, the most frequent first, on a file with
/// indexdata and on one without. An empty list of expressions is no list that
/// matches nothing.
#[test]
fn default_options_count_every_key() {
    let dir = crate::common::test_scratch();
    let indexed = dir.path().join("indexed.osm.pbf");
    write_basic(&indexed);
    let unindexed = dir.path().join("unindexed.osm.pbf");
    crate::common::write_multi_block_non_indexed_pbf(
        &unindexed,
        &generate_nodes(3, 1)
            .into_iter()
            .map(|mut n| {
                n.tags = vec![("shop", "bakery")];
                n
            })
            .collect::<Vec<_>>(),
        &[],
        &[],
        100,
    );
    let options = CountTagsOptions::default();
    assert!(!options.requires_indexdata());
    let host = crate::common::test_host();
    let counts = count_tags(&indexed, &options, &host).expect("indexed");
    assert_eq!((counts.key_rows, counts.pair_rows), (3, 0));
    assert_eq!(
        listed(counts.rows),
        [key("amenity", 4), key("highway", 4), key("shop", 2)]
    );
    let counts = count_tags(&unindexed, &options, &host).expect("unindexed");
    assert_eq!(listed(counts.rows), [key("shop", 3)]);
}

/// A false kind claim or list of tag keys that keeps a blob from being decoded
/// makes the count too low without an error. With `distrust_blob_indexes`
/// every blob is decoded, a false claim is no error, and the counts are those
/// of the elements.
#[test]
fn distrust_counts_what_false_indexes_hide() {
    let dir = crate::common::test_scratch();
    let host = crate::common::test_host();
    let run = |path: &std::path::Path, options: &CountTagsOptions| {
        listed(count_tags(path, options, &host).expect("count").rows)
    };
    let distrusting = |options: &CountTagsOptions| CountTagsOptions {
        distrust_blob_indexes: true,
        allow_unindexed: false,
        ..options.clone()
    };
    let highway = || CountTagsOptions {
        expressions: parsed(&["highway"]),
        ..by_name()
    };

    // The way blob claims to hold nodes.
    let lying = claim_fixture(dir.path(), Some((WAY_BLOB, 0)));
    for options in [
        CountTagsOptions {
            type_filter: WAYS_ONLY,
            ..by_name()
        },
        CountTagsOptions {
            expressions: parsed(&["w/highway"]),
            ..by_name()
        },
    ] {
        assert!(options.requires_indexdata());
        assert_eq!(run(&lying, &options), [], "{options:?}");
        let options = distrusting(&options);
        assert!(!options.requires_indexdata());
        assert_eq!(run(&lying, &options), [key("highway", 1)], "{options:?}");
    }
    let every_key = distrusting(&by_name());
    assert_eq!(
        run(&lying, &every_key),
        [key("amenity", 2), key("highway", 1)],
        "a decoded blob with a false claim is no error"
    );

    // The way blob's list of tag keys names another key.
    let honest = std::fs::read(claim_fixture(dir.path(), None)).expect("read");
    let wrong_keys = dir.path().join("wrong-keys.osm.pbf");
    let mut keys = crate::common::adversarial::blob_header_tagdata(&honest, WAY_BLOB)
        .expect("a list of tag keys");
    let at = keys
        .windows(7)
        .position(|w| w == b"highway")
        .expect("the key is listed");
    keys[at..at + 7].copy_from_slice(b"railway");
    std::fs::write(
        &wrong_keys,
        crate::common::adversarial::replace_blob_header_tagdata(&honest, WAY_BLOB, &keys),
    )
    .expect("write");
    assert!(!highway().requires_indexdata());
    assert_eq!(run(&wrong_keys, &highway()), []);
    assert_eq!(
        run(&wrong_keys, &distrusting(&highway())),
        [key("highway", 1)]
    );
}

/// Distrusting the indexdata does not waive the refusal of a file that has it
/// on only some of its blobs.
#[test]
fn distrust_still_refuses_a_partially_indexed_file() {
    use pbfhogg::block_builder::BlockBuilder;
    use pbfhogg::writer::{Compression, PbfWriter};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("partial.osm.pbf");
    write_basic(&input);
    let mut writer = PbfWriter::new(std::fs::read(&input).expect("read"), Compression::None);
    let mut tail = BlockBuilder::new();
    tail.add_way(9_000, [("tail", "yes")], &[1, 2], None);
    writer
        .write_primitive_block_no_indexdata(tail.take().expect("tail").expect("block"))
        .expect("write");
    std::fs::write(&input, writer.into_inner().expect("bytes")).expect("write");
    let options = CountTagsOptions {
        distrust_blob_indexes: true,
        ..by_name()
    };
    let error = count_tags(&input, &options, &crate::common::test_host())
        .expect_err("a partially indexed file is refused");
    assert!(
        matches!(
            error.kind(),
            pbfhogg::ErrorKind::MissingIndexdata { partial: true, .. }
        ),
        "{error:?}"
    );
}

/// Without any indexdata, a count of one kind needs permission or distrust,
/// and one of two kinds neither. Distrust decodes every blob but still counts
/// only what was asked for: `highway` is on nodes too.
#[test]
fn unindexed_input_is_admitted_by_what_the_count_would_skip() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("unindexed.osm.pbf");
    let mut nodes = generate_nodes(3, 1);
    for n in &mut nodes {
        n.tags = vec![("highway", "crossing")];
    }
    let mut ways = generate_ways(2, 1_000, 2, 1);
    for w in &mut ways {
        w.tags = vec![("highway", "primary")];
    }
    let relation = crate::common::TestRelation {
        id: 5,
        members: Vec::new(),
        tags: vec![("highway", "route")],
        meta: None,
    };
    crate::common::write_multi_block_non_indexed_pbf(&input, &nodes, &ways, &[relation], 100);
    let host = crate::common::test_host();
    let base = || CountTagsOptions {
        allow_unindexed: false,
        ..by_name()
    };
    let one_kind = [
        CountTagsOptions {
            type_filter: WAYS_ONLY,
            ..base()
        },
        CountTagsOptions {
            expressions: parsed(&["w/highway"]),
            ..base()
        },
    ];
    for mut options in one_kind {
        let error = count_tags(&input, &options, &host).expect_err("refused");
        assert!(
            matches!(
                error.kind(),
                pbfhogg::ErrorKind::MissingIndexdata { partial: false, .. }
            ),
            "{error:?}"
        );
        options.distrust_blob_indexes = true;
        let counts = count_tags(&input, &options, &host).expect("distrusted");
        assert_eq!(listed(counts.rows), [key("highway", 2)], "{options:?}");
    }
    let two_kinds = CountTagsOptions {
        type_filter: TypeFilter {
            nodes: true,
            ways: true,
            relations: false,
        },
        ..base()
    };
    assert!(!two_kinds.requires_indexdata());
    let counts = count_tags(&input, &two_kinds, &host).expect("two kinds");
    assert_eq!(listed(counts.rows), [key("highway", 5)]);
}
