//! What `pbfhogg::changes` promises across its operations: which output
//! `apply_changes` refuses for the base it reads, what a claimed element count
//! too large to add up does to a run, that a filter loses no deletion, and that
//! a comparison compares something.

use std::path::{Path, PathBuf};

use pbfhogg::ErrorKind;
use pbfhogg::PinnedInput;
use pbfhogg::changes::{
    ApplyChangesOptions, ApplyChangesStats, CompareOptions, DiffOptions, FilterChangesOptions,
    apply_changes, diff, diff_stats, filter_changes,
};

use crate::common::adversarial::forge_indexdata_range;
use crate::common::{self, generate_nodes, write_multi_block_test_pbf};

/// An OSC file with these sections.
fn write_osc(path: &Path, sections: &str) {
    std::fs::write(
        path,
        format!("<osmChange version=\"0.6\">{sections}</osmChange>"),
    )
    .expect("write osc");
}

/// A pinned base whose name can be changed under the pin.
struct PinnedBase {
    dir: pbfhogg_test_scratch::TestScratch,
    host: pbfhogg::host::Host,
    osc: PathBuf,
    /// The name the base was pinned by.
    a: PathBuf,
    /// Another name in the same directory, not there yet.
    b: PathBuf,
    pin: PinnedInput,
    bytes: Vec<u8>,
}

impl PinnedBase {
    fn new() -> Self {
        let dir = common::test_scratch();
        let host = common::test_host();
        let (a, b) = (dir.path().join("a.osm.pbf"), dir.path().join("b.osm.pbf"));
        let osc = dir.path().join("changes.osc");
        write_multi_block_test_pbf(&a, &generate_nodes(10, 1), &[], &[], 5);
        write_osc(&osc, "<delete><node id=\"1\"/></delete>");
        let bytes = std::fs::read(&a).expect("read base");
        let pin = PinnedInput::pin(&a, &host).expect("pin");
        Self {
            dir,
            host,
            osc,
            a,
            b,
            pin,
            bytes,
        }
    }

    /// The run reopens the base through a link of the test's own, on every
    /// host.
    #[cfg(pbfhogg_test_hooks)]
    fn reopened_by_a_link() -> Self {
        let mut base = Self::new();
        let link = base.dir.path().join("link.osm.pbf");
        std::fs::hard_link(&base.a, &link).expect("link");
        base.pin =
            PinnedInput::pin_with_reopen_path(&base.a, Some(&link), &base.host).expect("pin");
        base
    }

    fn apply(&self, output: pbfhogg::Output) -> pbfhogg::Result<ApplyChangesStats> {
        let options = ApplyChangesOptions::default();
        apply_changes(&self.pin, &self.osc, output, &options, &self.host)
    }

    /// The run was refused, and `name` still holds the base.
    fn assert_refused(&self, run: pbfhogg::Result<ApplyChangesStats>, name: &Path, case: &str) {
        let err = run.expect_err(case);
        assert!(
            matches!(err.kind(), ErrorKind::InvalidArgument { .. }),
            "{case}: {err:?}"
        );
        assert!(err.to_string().contains("aliases input"), "{case}: {err}");
        assert!(
            std::fs::read(name).expect("the base survives") == self.bytes,
            "{case}: the base was replaced"
        );
        assert!(
            common::snapshot_dir(self.dir.path())
                .iter()
                .all(|path| !path.to_string_lossy().contains(".pbfhogg-")),
            "{case}: something was left behind"
        );
    }
}

/// The base is the file that was pinned, under whatever name it has now. Its
/// old name says nothing: publishing over its new one would delete the file.
#[test]
fn apply_changes_refuses_the_pinned_base_under_another_name() {
    let base = PinnedBase::new();
    std::fs::rename(&base.a, &base.b).expect("rename");
    let run = base.apply(common::out_replace(&base.b));
    base.assert_refused(run, &base.b, "renamed");

    let base = PinnedBase::new();
    std::fs::rename(&base.a, &base.b).expect("rename");
    std::fs::write(&base.a, b"another file").expect("write");
    let run = base.apply(common::out_replace(&base.b));
    base.assert_refused(run, &base.b, "renamed, its old name taken");

    let base = PinnedBase::new();
    std::fs::hard_link(&base.a, &base.b).expect("link");
    let run = base.apply(common::out_replace(&base.b));
    base.assert_refused(run, &base.b, "a second link");
}

/// What the pinned name leads to now is no reason to refuse an output.
#[test]
fn apply_changes_accepts_an_output_that_only_has_the_old_name_of_the_base() {
    let survivors =
        |path: &Path| common::node_ids_id_only(&common::read_all_elements_id_only(path));

    let check = |new: fn() -> PinnedBase| {
        let base = new();
        std::fs::rename(&base.a, &base.b).expect("rename");
        std::fs::write(&base.a, b"another file").expect("write");
        base.apply(common::out_replace(&base.a))
            .expect("the output is not the base");
        assert_eq!(survivors(&base.a), (2..=10).collect::<Vec<i64>>());
        assert!(std::fs::read(&base.b).expect("read") == base.bytes);

        // A name that cannot be resolved at all.
        let base = new();
        std::fs::rename(&base.a, &base.b).expect("rename");
        std::os::unix::fs::symlink(&base.a, &base.a).expect("symlink loop");
        let out = base.dir.path().join("out.osm.pbf");
        std::fs::write(&out, b"replaced").expect("write");
        base.apply(common::out_replace(&out))
            .expect("the pin works");
        assert_eq!(survivors(&out), (2..=10).collect::<Vec<i64>>());
    };
    // Without procfs a run cannot read a base that has lost its name.
    if PinnedBase::new().pin.reopens_through_procfs() {
        check(PinnedBase::new);
    }
    #[cfg(pbfhogg_test_hooks)]
    check(PinnedBase::reopened_by_a_link);
}

/// A base that is moved to the destination while the run works is found before
/// publication, which looks again.
#[test]
fn apply_changes_refuses_a_base_moved_to_the_output_during_the_run() {
    let base = PinnedBase::new();
    let (a, b) = (base.a.clone(), base.b.clone());
    let output = common::out_replace(&base.b)
        .before_publish(move || std::fs::rename(&a, &b).expect("rename"));
    let run = base.apply(output);
    base.assert_refused(run, &base.b, "moved before publication");
}

/// The last look comes after the new output has been synced, which can take long.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn apply_changes_refuses_a_base_moved_to_the_output_during_the_sync() {
    let base = PinnedBase::new();
    let (a, b) = (base.a.clone(), base.b.clone());
    base.host.invocation.faults().on_publish_step(move |step| {
        if step == pbfhogg::test_hooks::PublishStep::StagedSynced {
            std::fs::rename(&a, &b).expect("rename");
        }
    });
    let run = base.apply(common::out_replace(&base.b));
    base.assert_refused(run, &base.b, "moved during the sync");
}

/// A PBF with two node blobs that claim to hold so many nodes, on IDs 1 to 5 and
/// 6 to 10.
fn write_claims(path: &Path, counts: [u64; 2]) {
    write_multi_block_test_pbf(path, &generate_nodes(10, 1), &[], &[], 5);
    let mut bytes = std::fs::read(path).expect("read");
    bytes = forge_indexdata_range(&bytes, 1, 1, 5, Some(counts[0]));
    bytes = forge_indexdata_range(&bytes, 2, 6, 10, Some(counts[1]));
    std::fs::write(path, bytes).expect("write");
}

/// What the indexdata of a copied blob claims is not added to what was counted.
#[test]
fn apply_changes_counts_no_claim() {
    let dir = common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let osc = dir.path().join("changes.osc");
    let out = dir.path().join("out.osm.pbf");
    write_claims(&base, [20_000_000, 5]);
    write_osc(&osc, "<delete><node id=\"6\"/></delete>");
    let host = common::test_host();
    let options = ApplyChangesOptions::default();
    let stats = apply_changes(&base, &osc, common::out(&out), &options, &host).expect("apply");
    assert_eq!((stats.base_nodes, stats.deleted), (4, 1));
}

/// The same for a pair of blobs that a comparison skips.
#[test]
fn a_comparison_counts_no_claim() {
    let dir = common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    write_claims(&old, [20_000_000, 5]);
    let host = common::test_host();
    let stats = diff_stats(&old, &old, &CompareOptions::default(), &host).expect("diff");
    assert_eq!(stats.common, 0);
}

/// A claim that no blob can be true to is no claim, so a file with one is
/// partially indexed: nothing is copied or skipped on its word without a number
/// that says so.
#[test]
fn an_impossible_claim_is_no_indexdata() {
    let dir = common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let osc = dir.path().join("changes.osc");
    let out = dir.path().join("out.osm.pbf");
    write_osc(&osc, "");
    let host = common::test_host();
    write_multi_block_test_pbf(&base, &generate_nodes(10, 1), &[], &[], 5);
    let honest = std::fs::read(&base).expect("read");
    let most = pbfhogg::MAX_BLOB_MESSAGE_SIZE;
    for (first, last, count) in [(6, 10, 0), (6, 10, 1), (6, 10, most + 1), (6, 10, u64::MAX)] {
        let bytes = forge_indexdata_range(&honest, 2, first, last, Some(count));
        std::fs::write(&base, bytes).expect("write");
        let options = ApplyChangesOptions::default();
        let applied = apply_changes(&base, &osc, common::out(&out), &options, &host);
        let compared = diff_stats(&base, &base, &CompareOptions::default(), &host);
        for result in [applied.map(drop), compared.map(drop)] {
            let err = result.expect_err("the claim is false");
            assert!(
                matches!(
                    err.kind(),
                    ErrorKind::MissingIndexdata { partial: true, .. }
                ),
                "{count}: {err:?}"
            );
            assert_eq!(err.source_path(), Some(base.as_path()), "{err}");
            assert_eq!(err.blob_index(), Some(2), "{err}");
        }
        assert!(!out.exists());
    }

    // The largest claim that is taken for one is copied, and shows.
    let bytes = forge_indexdata_range(&honest, 2, 6, 10, Some(most));
    std::fs::write(&base, bytes).expect("write");
    let options = ApplyChangesOptions::default();
    let stats = apply_changes(&base, &osc, common::out(&out), &options, &host).expect("apply");
    assert_eq!(stats.nodes_copied_claimed, 5 + most);
}

/// Claims are added up by kind of element, apart from what was counted.
#[test]
fn apply_changes_adds_up_claims_by_kind() {
    let dir = common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let osc = dir.path().join("changes.osc");
    let out = dir.path().join("out.osm.pbf");
    let run_on = |host: &pbfhogg::host::Host| {
        let options = ApplyChangesOptions::default();
        apply_changes(&base, &osc, common::out_replace(&out), &options, host)
    };
    let check = |new_host: &dyn Fn() -> pbfhogg::host::Host| {
        write_osc(&osc, "");
        write_claims(&base, [20_000_000, 7]);
        let stats = run_on(&new_host()).expect("apply");
        assert_eq!(stats.nodes_copied_claimed, 20_000_007);
        assert_eq!(stats.base_nodes, 0);

        // The first blob is copied and the second one rewritten.
        write_osc(
            &osc,
            "<create><node id=\"20\" lat=\"1\" lon=\"1\"/></create>\
             <delete><node id=\"6\"/></delete>",
        );
        write_claims(&base, [20_000_000, 5]);
        let stats = run_on(&new_host()).expect("counted elements are apart");
        assert_eq!(stats.nodes_copied_claimed, 20_000_000);
        assert_eq!((stats.base_nodes, stats.diff_nodes), (4, 1));
        let mut summary = Vec::new();
        stats.write_summary(&mut summary).expect("summary");
        let summary = String::from_utf8(summary).expect("utf-8");
        assert!(
            summary.starts_with(
                "Merge complete: 5 counted elements written\n  \
                 plus 20000000 nodes, 0 ways and 0 relations in blobs copied \
                 without decoding, per their indexdata (unverified)\n"
            ),
            "{summary}"
        );

        // Another kind has a figure of its own.
        write_osc(&osc, "");
        let ways = common::generate_ways(2, 1, 2, 1);
        write_multi_block_test_pbf(&base, &generate_nodes(5, 1), &ways, &[], 5);
        let bytes = std::fs::read(&base).expect("read");
        let bytes = forge_indexdata_range(&bytes, 1, 1, 5, Some(20_000_000));
        std::fs::write(&base, bytes).expect("write");
        let stats = run_on(&new_host()).expect("each kind fits");
        assert_eq!(
            (stats.nodes_copied_claimed, stats.ways_copied_claimed),
            (20_000_000, 2)
        );
    };
    check(&common::test_host);
    // The route that reads the copied blobs itself.
    #[cfg(pbfhogg_test_hooks)]
    check(&|| {
        let host = common::test_host();
        let owned = &host.invocation.faults().apply_changes_force_owned_route;
        owned.store(true, std::sync::atomic::Ordering::Relaxed);
        host
    });
}

/// The same for a comparison, which skips pairs of equal blobs. Kinds of elements
/// are compared one by one, and their claims have one sum.
#[test]
fn a_comparison_adds_up_claims_of_all_kinds() {
    let dir = common::test_scratch();
    let (old, new) = (
        dir.path().join("old.osm.pbf"),
        dir.path().join("new.osm.pbf"),
    );
    let run = |old: &Path, new: &Path, jobs| {
        let compare = CompareOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            ..CompareOptions::default()
        };
        let options = DiffOptions {
            compare,
            suppress_common: true,
            verbose: false,
        };
        let host = common::test_host();
        let counted = diff_stats(old, new, &compare, &host);
        let written = diff(old, new, &mut Vec::new(), &options, &host);
        [counted, written]
    };
    for jobs in [1, 2] {
        write_claims(&old, [20_000_000, 7]);
        for stats in run(&old, &old, jobs) {
            let stats = stats.expect("diff");
            assert_eq!((stats.common, stats.common_claimed), (0, 20_000_007));
        }

        // One equal pair by its claim, then nodes that are counted.
        write_claims(&old, [20_000_000, 5]);
        let mut nodes = generate_nodes(10, 1);
        nodes[9].lat += 1;
        write_multi_block_test_pbf(&new, &nodes, &[], &[], 5);
        let bytes = std::fs::read(&new).expect("read");
        let bytes = forge_indexdata_range(&bytes, 1, 1, 5, Some(20_000_000));
        std::fs::write(&new, bytes).expect("write");
        for stats in run(&old, &new, jobs) {
            let stats = stats.expect("counted elements are apart");
            assert_eq!((stats.common, stats.common_claimed), (4, 20_000_000));
            assert_eq!((stats.created, stats.modified, stats.deleted), (0, 1, 0));
            stats.write_summary(&mut Vec::new()).expect("summary");
            stats
                .write_osmium_summary(&mut Vec::new())
                .expect("summary");
        }

        let ways = common::generate_ways(1, 1, 2, 1);
        write_multi_block_test_pbf(&old, &generate_nodes(5, 1), &ways, &[], 5);
        let bytes = std::fs::read(&old).expect("read");
        let bytes = forge_indexdata_range(&bytes, 1, 1, 5, Some(20_000_000));
        std::fs::write(&old, bytes).expect("write");
        for stats in run(&old, &old, jobs) {
            let stats = stats.expect("diff");
            assert_eq!((stats.common, stats.common_claimed), (0, 20_000_001));
        }
    }
}

/// `apply_changes` takes a hidden create or modify for a deletion, so a filter
/// that keeps all deletions keeps it, whatever its tags. It stays in its section
/// and place.
#[test]
fn a_filter_keeps_every_deletion() {
    let dir = common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let osc = dir.path().join("changes.osc");
    let kept = dir.path().join("kept.osc");
    let out = dir.path().join("out.osm.pbf");
    write_multi_block_test_pbf(&base, &generate_nodes(4, 1), &[], &[], 4);
    write_osc(
        &osc,
        r#"<modify>
<node id="1" version="7" lat="1" lon="1"><tag k="amenity" v="cafe"/></node>
<node id="1" version="8" visible="false"/>
<node id="2" version="8" lat="1" lon="1"/>
<node id="3" version="8" visible="&#102;alse" lat="1" lon="1"><tag k="shop" v="x"/></node>
<node id="4" version="8" visible="False" lat="1" lon="1"/>
</modify><create>
<way id="7" version="1" visible="false"><nd ref="1"/><tag k="name" v="x"/></way>
<relation id="8" version="1" visible="false"/>
<node id="9" version="1" visible="false"/>
<node id="9" version="1" lat="1" lon="1"><tag k="amenity" v="cafe"/></node>
</create>"#,
    );
    let host = common::test_host();
    let stats = filter_changes(
        &osc,
        common::out(&kept),
        &["n/amenity".parse().expect("expression")],
        &FilterChangesOptions::default(),
        &host,
    )
    .expect("filter");
    assert_eq!((stats.modifies_in, stats.modifies_out), (5, 3));
    assert_eq!((stats.creates_in, stats.creates_out), (4, 4));
    assert_eq!((stats.deletes_in, stats.deletes_out), (0, 0));

    let xml = std::fs::read_to_string(&kept).expect("read");
    let expected = [
        "<modify>",
        r#"<node id="1" lat="1" lon="1" version="7""#,
        r#"<node id="1" version="8" visible="false"/>"#,
        r#"<node id="3" lat="1" lon="1" version="8" visible="false""#,
        r#"<tag k="shop" v="x"/>"#,
        "<create>",
        r#"<way id="7" version="1" visible="false""#,
        r#"<nd ref="1"/>"#,
        r#"<relation id="8" version="1" visible="false"/>"#,
        r#"<node id="9" version="1" visible="false"/>"#,
        r#"<node id="9" lat="1" lon="1" version="1""#,
    ];
    let mut rest = xml.as_str();
    for part in expected {
        let at = rest
            .find(part)
            .unwrap_or_else(|| panic!("{part} is missing or out of place: {xml}"));
        rest = &rest[at + part.len()..];
    }
    assert!(
        !xml.contains("<delete>") && !xml.contains(r#"id="2""#),
        "{xml}"
    );
    assert!(!xml.contains(r#"id="4""#), "`False` is visible: {xml}");

    let options = ApplyChangesOptions::default();
    apply_changes(&base, &kept, common::out(&out), &options, &host).expect("apply");
    let left = common::node_ids_id_only(&common::read_all_elements_id_only(&out));
    assert_eq!(left, [2, 4, 9]);
}

/// Comparing no kind of element finds no difference in any two files, so it is
/// refused, before the files are looked for.
#[test]
fn a_comparison_of_no_kind_is_refused() {
    let compare = CompareOptions {
        type_filter: pbfhogg::TypeFilter::none(),
        ..CompareOptions::default()
    };
    let dir = common::test_scratch();
    let (old, new) = (&dir.path().join("old"), &dir.path().join("new"));
    let host = common::test_host();
    let options = DiffOptions {
        compare,
        ..DiffOptions::default()
    };
    for refused in [
        compare.validate(),
        diff_stats(old, new, &compare, &host).map(drop),
        diff(old, new, &mut Vec::new(), &options, &host).map(drop),
    ] {
        let err = refused.expect_err("nothing to compare");
        assert!(
            matches!(err.kind(), ErrorKind::InvalidArgument { .. }),
            "{err:?}"
        );
    }
    CompareOptions::default().validate().expect("the default");
}
