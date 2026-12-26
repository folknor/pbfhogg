//! `digest` reads its input in one pass through one open, checking the blob
//! envelope and the indexdata claims while it decodes: a blob of unknown
//! type and a partially indexed file are refused there, located at the blob
//! that shows the fault, and a stream is digested like the file it carries.

use std::path::Path;

use pbfhogg::ErrorKind;
use pbfhogg::inspect::{Digest, DigestOptions};

use crate::common::adversarial::{locate_blobs, mutate_blob_header_indexdata};
use crate::common::{TestNode, write_multi_block_test_pbf};

/// Header blob, then one data blob per node: blobs 1 to 4.
const DATA_BLOBS: usize = 4;

fn write_fixture(path: &Path) {
    let nodes: Vec<TestNode> = (1..=4)
        .map(|id| TestNode {
            id,
            lat: 10 * i32::try_from(id).expect("small id"),
            lon: 20,
            tags: vec![("name", "x")],
            meta: None,
        })
        .collect();
    write_multi_block_test_pbf(path, &nodes, &[], &[], 1);
}

fn digest(path: &Path) -> pbfhogg::Result<Digest> {
    pbfhogg::inspect::digest(path, &DigestOptions::default(), &crate::common::test_host())
}

/// The fixture with the indexdata of `stripped` blobs made unreadable (an
/// empty field, which every reader treats as absent).
fn stripped(bytes: &[u8], stripped: &[usize]) -> Vec<u8> {
    stripped.iter().fold(bytes.to_vec(), |acc, &blob| {
        mutate_blob_header_indexdata(&acc, blob, Vec::clear)
    })
}

/// A complete frame of a blob whose type no reader knows, carrying a small
/// raw payload.
fn unknown_frame() -> Vec<u8> {
    let body = [0x0A, 0x01, b'x']; // Blob.raw = "x"
    let mut header = vec![0x0A, 6]; // BlobHeader.type
    header.extend_from_slice(b"OSMFoo");
    header.extend_from_slice(&[0x18, u8::try_from(body.len()).expect("small body")]); // datasize
    let mut frame = u32::try_from(header.len())
        .expect("small header")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&body);
    frame
}

/// The refusal names the first data blob without indexdata, whether it
/// comes before or after the first indexed one, with the input and the
/// blob's frame start; a wholly unindexed file is digested, and equals the
/// indexed one.
#[test]
fn a_partially_indexed_file_is_refused_at_its_first_unindexed_blob() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let bytes = std::fs::read(&input).expect("read fixture");
    let indexed = digest(&input).expect("the indexed fixture");

    let path = dir.path().join("partial.osm.pbf");
    for (strip, first) in [
        (&[3][..], 3),
        (&[4][..], 4),
        (&[1][..], 1),
        (&[1, 2, 3][..], 1),
        (&[2, 4][..], 2),
    ] {
        let partial = stripped(&bytes, strip);
        std::fs::write(&path, &partial).expect("write partial");
        let err = digest(&path)
            .err()
            .unwrap_or_else(|| panic!("{strip:?}: a partially indexed file must be refused"));
        assert!(
            matches!(
                err.kind(),
                ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "{strip:?}: {err:?}"
        );
        assert_eq!(err.blob_index(), Some(first as u64), "{strip:?}: {err:?}");
        let frames = locate_blobs(&partial);
        assert_eq!(
            err.byte_offset().map(|o| o.0),
            Some(frames[first].frame_start as u64),
            "{strip:?}: {err:?}"
        );
        assert_eq!(err.source_path(), Some(path.as_path()), "{strip:?}");
    }

    let all: Vec<usize> = (1..=DATA_BLOBS).collect();
    std::fs::write(&path, stripped(&bytes, &all)).expect("write unindexed");
    assert_eq!(
        digest(&path).expect("a wholly unindexed file is digested"),
        indexed,
        "indexdata presence does not change the digest"
    );
}

/// Indexdata that disagrees with its blob is `IndexdataMismatch`, as in every
/// operation that decodes a blob it claims something about, whichever part of
/// the claim it is, on a blob without elements too, in the full and the content
/// form. Only a blob holding another kind than it claims is a kind contradiction.
#[test]
fn a_false_claim_is_an_indexdata_mismatch() {
    use crate::common::adversarial::mutate_blob_payload;
    use pbfhogg::ElementKind::{Node, Way};
    use pbfhogg::inspect::DigestForm;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let bytes = std::fs::read(&input).expect("read fixture");
    let claim =
        |at: usize, value: u8| mutate_blob_header_indexdata(&bytes, 2, |index| index[at] = value);
    let ids = |only: u8| {
        mutate_blob_header_indexdata(&bytes, 2, |index| {
            index[2] = only;
            index[10] = only;
        })
    };
    // Blob 2 holds node 2 alone. An empty table and no group is a blob
    // without elements.
    let forged = [
        ("kind", claim(1, 1)),
        ("lower ID", ids(1)),
        ("higher ID", ids(3)),
        ("count", claim(18, 2)),
        (
            "empty",
            mutate_blob_payload(&bytes, 2, |payload| {
                *payload = vec![0x0a, 0x02, 0x0a, 0x00];
            }),
        ),
        (
            "mixed kinds",
            mutate_blob_payload(&bytes, 2, |payload| {
                use crate::common::groups::{Field, block};
                *payload = block(&[&[Field::Dense(&[2])], &[Field::Ways(&[2])]]);
            }),
        ),
    ];
    let path = dir.path().join("forged.osm.pbf");
    for (what, forged) in forged {
        std::fs::write(&path, forged).expect("write");
        for form in [DigestForm::Full, DigestForm::Content] {
            let options = DigestOptions {
                form,
                ..DigestOptions::default()
            };
            let result = pbfhogg::inspect::digest(&path, &options, &crate::common::test_host());
            let err = result
                .err()
                .unwrap_or_else(|| panic!("{what}: must be refused"));
            assert!(
                matches!(err.kind(), ErrorKind::IndexdataMismatch { .. }),
                "{what}: {err:?}"
            );
            let contradiction = match what {
                "kind" => Some((Way, Node)),
                "mixed kinds" => Some((Node, Way)),
                _ => None,
            };
            assert_eq!(
                err.kind_contradiction().map(|c| (c.claimed, c.found)),
                contradiction,
                "{what}"
            );
            assert_eq!(err.blob_index(), Some(2), "{what}: {err:?}");
            assert_eq!(err.source_path(), Some(path.as_path()), "{what}");
        }
    }
}

/// A digest is kept to compare with later, so the one of a given file changes
/// only together with the version of its form.
#[test]
fn a_digest_changes_only_with_its_version() {
    use pbfhogg::inspect::DigestForm;
    let dir = crate::common::test_scratch();
    let path = dir.path().join("fixed.osm.pbf");
    let header = pbfhogg::write::HeaderBuilder::new()
        .sorted()
        .writing_program("fixed")
        .build()
        .expect("header");
    let mut writer = pbfhogg::write::PbfWriter::new(Vec::new(), pbfhogg::Compression::None);
    writer.write_header(&header).expect("write the header");
    let mut block = pbfhogg::write::BlockBuilder::new();
    let meta = pbfhogg::write::Metadata {
        version: 3,
        timestamp: 1_700_000_000,
        changeset: 21,
        uid: 7,
        user: "Alice",
        visible: true,
    };
    block.add_node(1, 550_000_000, 120_000_000, [("name", "x")], Some(&meta));
    writer
        .write_primitive_block(block.take().expect("build").expect("nodes"))
        .expect("write the nodes");
    block.add_way(10, [("highway", "primary")], &[1], Some(&meta));
    writer
        .write_primitive_block(block.take().expect("build").expect("ways"))
        .expect("write the ways");
    std::fs::write(&path, writer.into_inner().expect("bytes")).expect("write the fixture");
    for (form, version, all) in [
        (
            DigestForm::Full,
            5,
            0xd69c_ead5_40a4_6b9a_6f0e_5ac0_aac0_9bea_u128,
        ),
        (
            DigestForm::Content,
            1,
            0xec19_fbc8_5beb_3edb_cc3f_d046_e5bf_47a5_u128,
        ),
    ] {
        let options = DigestOptions {
            form,
            ..DigestOptions::default()
        };
        let digest = pbfhogg::inspect::digest(&path, &options, &crate::common::test_host())
            .expect("the fixed file");
        assert_eq!(form.version(), version);
        assert_eq!(
            digest.all, all,
            "{form:?}: {:#034x}; a changed digest needs a new version",
            digest.all
        );
    }
}

/// A blob of unknown type is refused wherever it sits, in an indexed or an
/// unindexed file, located at that blob.
#[test]
fn a_blob_of_unknown_type_is_refused_at_that_blob() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let indexed = std::fs::read(&input).expect("read fixture");
    let all: Vec<usize> = (1..=DATA_BLOBS).collect();
    let unindexed = stripped(&indexed, &all);
    let path = dir.path().join("unknown.osm.pbf");
    for (label, bytes) in [("indexed", &indexed), ("unindexed", &unindexed)] {
        let frames = locate_blobs(bytes);
        // Before the first data blob, between two, and after the last.
        for at in [1, 3, frames.len()] {
            let offset = frames.get(at).map_or(bytes.len(), |f| f.frame_start);
            let with = [&bytes[..offset], &unknown_frame(), &bytes[offset..]].concat();
            std::fs::write(&path, with).expect("write");
            let err = digest(&path)
                .err()
                .unwrap_or_else(|| panic!("{label}, at {at}: must be refused"));
            assert!(
                err.to_string().contains("unknown type"),
                "{label}, at {at}: {err}"
            );
            assert_eq!(
                err.blob_index(),
                Some(at as u64),
                "{label}, at {at}: {err:?}"
            );
            assert_eq!(
                err.byte_offset().map(|o| o.0),
                Some(offset as u64),
                "{label}, at {at}: {err:?}"
            );
        }
    }
}

/// A frame of unknown type is refused at its header, its body never
/// demanded: one whose body is not a `Blob` message, or is cut short by the
/// end of the file, is the unknown-type refusal at that frame, not an
/// envelope or truncation error.
#[test]
fn a_blob_of_unknown_type_is_refused_by_its_header() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let bytes = std::fs::read(&input).expect("read fixture");
    let offset = locate_blobs(&bytes)[1].frame_start;
    let opaque = crate::common::adversarial::raw_frame("x-vendor", &[0xff; 64]);
    let path = dir.path().join("unknown.osm.pbf");
    let shapes = [
        (
            "not a Blob",
            [&bytes[..offset], &opaque, &bytes[offset..]].concat(),
        ),
        (
            "cut short",
            [&bytes[..offset], &opaque[..opaque.len() - 8]].concat(),
        ),
    ];
    for (label, with) in shapes {
        std::fs::write(&path, with).expect("write");
        let err = digest(&path)
            .err()
            .unwrap_or_else(|| panic!("{label}: must be refused"));
        assert!(err.to_string().contains("unknown type"), "{label}: {err}");
        assert_eq!(err.blob_index(), Some(1), "{label}: {err:?}");
        assert_eq!(
            err.byte_offset().map(|o| o.0),
            Some(offset as u64),
            "{label}: {err:?}"
        );
    }
}

/// One open, read front to back: a FIFO carrying the file gets the file's
/// digest, and a FIFO carrying a partially indexed file is refused, as the
/// file is.
#[cfg(unix)]
#[test]
fn a_stream_is_digested_like_the_file_it_carries() {
    // Declared first: a digest that opens the FIFO and stops reading would
    // block the feeder's write, which the feeder's join then waits on.
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "digesting a FIFO did not end",
    );
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let bytes = std::fs::read(&input).expect("read fixture");
    let expected = digest(&input).expect("the file");

    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    for (label, payload, accepted) in [
        ("whole", bytes.clone(), true),
        ("partial", stripped(&bytes, &[2]), false),
    ] {
        let feeder = crate::common::FifoFeeder::start(&fifo, payload);
        let result = digest(&fifo);
        // A refusal may close the read end before every byte is taken, so
        // the write's own outcome is not checked; that a transfer to the
        // digest began is.
        assert!(
            matches!(feeder.finish(), crate::common::Fed::Wrote(_)),
            "{label}: no transfer to the digest began"
        );
        if accepted {
            assert_eq!(
                result.unwrap_or_else(|e| panic!("{label}: {e}")),
                expected,
                "{label}"
            );
        } else {
            let err = result
                .err()
                .unwrap_or_else(|| panic!("{label}: must be refused"));
            assert!(
                matches!(
                    err.kind(),
                    ErrorKind::MissingIndexdata { partial: true, .. }
                ),
                "{label}: {err:?}"
            );
            assert_eq!(err.blob_index(), Some(2), "{label}: {err:?}");
        }
    }
}
