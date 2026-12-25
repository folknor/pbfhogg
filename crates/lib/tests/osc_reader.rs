//! Reading change files through the public API, with the `osc` feature and
//! nothing else: what an application that only consumes diffs can open, look
//! up and be refused. `osc_parser_parity` holds the commands to the same
//! parser; this file must keep running without them.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use pbfhogg::osc::{CompactDiffOverlay, load_all_diffs, parse_osc_file};
use pbfhogg::{ElementKind, ErrorKind, MemberType};

const DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<osmChange version="0.6">
  <create>
    <node id="1" lat="1.5" lon="-2.25" version="1" changeset="7" uid="3" user="Ann &amp; Bo" timestamp="1970-01-01T00:01:40Z"><tag k="amenity" v="cafe"/></node>
  </create>
  <modify>
    <way id="20" version="4"><nd ref="1"/><nd ref="-5"/><tag k="highway" v="service"/></way>
    <relation id="30" version="2"><member type="way" ref="20" role="outer"/><member type="node" ref="1" role=""/></relation>
  </modify>
  <delete>
    <node id="2" version="9"/>
    <way id="21" version="3"/>
  </delete>
</osmChange>"#;

fn gzip(xml: &str) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(xml.as_bytes()).expect("compress");
    encoder.finish().expect("finish gzip")
}

fn write(path: &Path, bytes: &[u8]) {
    File::create(path)
        .and_then(|mut file| file.write_all(bytes))
        .expect("write fixture");
}

fn assert_document(overlay: &CompactDiffOverlay, form: &str) {
    assert_eq!(
        (
            overlay.node_count(),
            overlay.way_count(),
            overlay.relation_count()
        ),
        (1, 1, 1),
        "{form}"
    );

    let node = overlay.get_node(1).expect("node 1");
    assert_eq!(node.decimicro_lat(), 15_000_000, "{form}");
    assert_eq!(node.decimicro_lon(), -22_500_000, "{form}");
    assert_eq!(node.tags().collect::<Vec<_>>(), [("amenity", "cafe")]);
    let meta = node.metadata().expect("node metadata");
    assert_eq!(meta.version, Some(1), "{form}");
    assert_eq!(meta.changeset, Some(7), "{form}");
    assert_eq!(meta.uid, Some(3), "{form}");
    assert_eq!(meta.user, Some("Ann & Bo"), "{form}");
    assert_eq!(meta.timestamp, Some(100), "{form}");

    let way = overlay.get_way(20).expect("way 20");
    assert_eq!(way.refs().collect::<Vec<_>>(), [1, -5], "{form}");
    assert_eq!(way.tags().collect::<Vec<_>>(), [("highway", "service")]);

    let relation = overlay.get_relation(30).expect("relation 30");
    assert_eq!(
        relation.members().collect::<Vec<_>>(),
        [(MemberType::Way, 20, "outer"), (MemberType::Node, 1, "")],
        "{form}"
    );

    // A delete carries no coordinates and leaves nothing to look up.
    let deleted = |kind| {
        let mut ids: Vec<i64> = overlay.deleted_ids(kind).iter().copied().collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(deleted(ElementKind::Node), [2], "{form}");
    assert_eq!(deleted(ElementKind::Way), [21], "{form}");
    assert!(deleted(ElementKind::Relation).is_empty(), "{form}");
    assert!(overlay.get_node(2).is_none(), "{form}");
}

#[test]
fn plain_and_gzip_documents_read_the_same_whatever_their_names() {
    let dir = crate::common::test_scratch();
    let gz = gzip(DOCUMENT);
    for (name, bytes) in [
        ("plain.osc", DOCUMENT.as_bytes()),
        ("gzip.osc.gz", gz.as_slice()),
        ("plain-inside.osc.gz", DOCUMENT.as_bytes()),
        ("gzip-inside.osc", gz.as_slice()),
    ] {
        let path = dir.path().join(name);
        write(&path, bytes);
        assert_document(&parse_osc_file(&path).expect(name), name);
    }
}

/// Sequence 10 follows sequence 2, though its name sorts before it, and what
/// only sequence 2 holds is kept.
#[test]
fn a_directory_of_diffs_loads_in_sequence_order() {
    let dir = crate::common::test_scratch();
    let node = |lat: &str, more: &str| {
        format!(
            r#"<osmChange version="0.6"><modify><node id="1" version="1" lat="{lat}" lon="0"/>{more}</modify></osmChange>"#
        )
    };
    let only_first = r#"<node id="8" version="1" lat="3" lon="0"/>"#;
    write(&dir.path().join("10.osc.gz"), &gzip(&node("10", "")));
    write(&dir.path().join("2.osc"), node("2", only_first).as_bytes());
    let overlay = load_all_diffs(dir.path(), &pbfhogg::host::Diagnostics::discard())
        .expect("load both diffs");
    let latest = overlay.get_node(1).expect("node 1");
    assert_eq!(latest.decimicro_lat(), 100_000_000);
    let first = overlay.get_node(8).expect("node 8");
    assert_eq!(first.decimicro_lat(), 30_000_000);
}

#[test]
fn malformed_documents_are_refused_as_invalid_data() {
    let dir = crate::common::test_scratch();
    let unclosed = DOCUMENT
        .strip_suffix("</osmChange>")
        .expect("closing element");
    let unclosed_gz = gzip(unclosed);
    let no_lat = r#"<osmChange version="0.6"><create><node id="1" lon="1"/></create></osmChange>"#;
    let bad_id = r#"<osmChange version="0.6"><delete><way id="one"/></delete></osmChange>"#;
    for (case, bytes, needle) in [
        ("unclosed", unclosed.as_bytes(), "closing </osmChange>"),
        (
            "unclosed, gzip",
            unclosed_gz.as_slice(),
            "closing </osmChange>",
        ),
        ("node without latitude", no_lat.as_bytes(), "'lat'"),
        ("way ID not a number", bad_id.as_bytes(), "one"),
    ] {
        let path = dir.path().join("in.osc");
        write(&path, bytes);
        let Err(error) = parse_osc_file(&path) else {
            panic!("{case}: accepted");
        };
        assert!(
            matches!(error.kind(), ErrorKind::InvalidData { .. }),
            "{case}: {error:?}"
        );
        let report = error.report();
        assert!(report.contains(needle), "{case}: {report}");
    }
}

/// The document inside is whole; the compressed stream is not. That is a
/// failed read, not invalid XML, and it must not pass as a shorter diff.
#[test]
fn a_gzip_stream_cut_short_is_a_read_failure() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("cut.osc.gz");
    let whole = gzip(DOCUMENT);
    // The last four bytes of a member are its length field.
    write(&path, &whole[..whole.len() - 4]);
    let Err(error) = parse_osc_file(&path) else {
        panic!("a gzip member without its trailer was accepted");
    };
    let ErrorKind::Io(io) = error.kind() else {
        panic!("not a read failure: {error:?}");
    };
    assert_eq!(io.kind(), std::io::ErrorKind::UnexpectedEof, "{error:?}");
    let report = error.report();
    assert!(report.contains("cut.osc.gz"), "{report}");
}
