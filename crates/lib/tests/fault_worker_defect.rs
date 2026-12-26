//! A defect in pbfhogg that a worker meets is the run's error, whatever the
//! file is refused for at the same time.
//!
//! `FaultPlan::worker_defect_at_blob` makes the worker of one blob return an
//! internal error. The header walk runs beside the workers and finds its refusal
//! at the end of the file. Which of the two comes first does not matter: the walk
//! has handed on a full batch of blobs by then, and the run compares both.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

use pbfhogg::ErrorKind;
use pbfhogg::host::Host;
use pbfhogg::inspect::{
    CheckIdsOptions, CheckOutcome, CheckReferencesOptions, StopReason, check_ids,
    check_ids_and_references, check_references, count_tags, measure_node_coordinates,
};
use pbfhogg::subset::{ElementIds, filter_by_tags};
use pbfhogg::test_hooks::INJECTED_WORKER_DEFECT;
use pbfhogg::transform::{RenumberOptions, renumber, repack};

use crate::common::{self, TestNode, encode_fixture_blocks, generate_nodes};

/// More blobs than the walk hands on at a time (256), so that the workers get
/// the first ones although the walk ends in a refusal.
const INDEXED: usize = 600;

/// The blob whose worker fails: the first after the header.
const FAILS: u64 = 1;

/// What the file, or pbfhogg, is found at fault for, and at which blob. A check
/// stops at a partial index, while any other operation fails.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Fine,
    StoppedPartial(Option<u64>),
    RefusedPartial(Option<u64>),
    IdRange,
    Defect(Option<u64>),
    Other(String),
}

fn judged(result: pbfhogg::Result<()>) -> Verdict {
    match result {
        Ok(()) => Verdict::Fine,
        Err(e) => match e.kind() {
            ErrorKind::MissingIndexdata { partial: true, .. } => {
                Verdict::RefusedPartial(e.blob_index())
            }
            ErrorKind::InvalidData { msg, .. } if msg.contains("runs past the 64-bit id range") => {
                Verdict::IdRange
            }
            ErrorKind::Internal { .. } if e.report().contains(INJECTED_WORKER_DEFECT) => {
                Verdict::Defect(e.blob_index())
            }
            _ => Verdict::Other(e.report()),
        },
    }
}

fn checked<R>(result: pbfhogg::Result<CheckOutcome<R>>) -> Verdict {
    match result {
        Ok(CheckOutcome::Stopped(stopped)) if stopped.reason == StopReason::PartiallyIndexed => {
            Verdict::StoppedPartial(stopped.blob)
        }
        Ok(CheckOutcome::Stopped(stopped)) => Verdict::Other(stopped.to_string()),
        other => judged(other.map(drop)),
    }
}

/// `count` node blobs of one tagged node each. The last lacks indexdata if
/// `partial`.
fn write_nodes(path: &Path, count: usize, partial: bool) {
    let nodes: Vec<TestNode<'_>> = generate_nodes(count, 1)
        .into_iter()
        .map(|node| TestNode {
            tags: vec![("amenity", "cafe")],
            ..node
        })
        .collect();
    let blocks = encode_fixture_blocks(&nodes, &[], &[], Some(1));
    let file = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    let mut writer = pbfhogg::write::PbfWriter::new(file, pbfhogg::Compression::None);
    let header = pbfhogg::write::HeaderBuilder::new()
        .sorted()
        .build()
        .expect("header");
    writer.write_header(&header).expect("header");
    let (last, rest) = blocks.split_last().expect("a block");
    for block in rest {
        writer.write_primitive_block(block).expect("block");
    }
    if partial {
        writer
            .write_primitive_block_no_indexdata(last)
            .expect("block");
    } else {
        writer.write_primitive_block(last).expect("block");
    }
    writer.flush().expect("flush");
}

/// The default checks, but the ID check reads only ways. The reference check
/// reads the nodes alone then, and its failure ends neither the read nor the ID
/// check, so the pair has to look for a defect before it lets the walk's
/// refusal stand for both.
fn pair_with_ids_of_ways(input: &Path, host: &Host) -> Verdict {
    let outcomes = check_ids_and_references(
        input,
        &CheckIdsOptions {
            type_filter: "way".parse().expect("filter"),
            ..CheckIdsOptions::default()
        },
        &CheckReferencesOptions::default(),
        host,
    );
    match outcomes {
        Ok(outcomes) => {
            let (ids, references) = (checked(outcomes.ids), checked(outcomes.references));
            assert_eq!(ids, references);
            match ids {
                Verdict::Defect(_) => Verdict::Other("a defect as each check's own".to_owned()),
                ids => ids,
            }
        }
        Err(e) => judged(Err(e)),
    }
}

type Operation = fn(&Path, PathBuf, &Host) -> Verdict;

const OPERATIONS: [(&str, Operation); 9] = [
    ("check_ids", |input, _, host| {
        checked(check_ids(input, &CheckIdsOptions::default(), host))
    }),
    ("check_references", |input, _, host| {
        checked(check_references(
            input,
            &CheckReferencesOptions::default(),
            host,
        ))
    }),
    ("check_ids_and_references", |input, _, host| {
        pair_with_ids_of_ways(input, host)
    }),
    ("count_tags", |input, _, host| {
        judged(count_tags(input, &Default::default(), host).map(drop))
    }),
    ("measure_node_coordinates", |input, _, host| {
        judged(measure_node_coordinates(input, &Default::default(), host).map(drop))
    }),
    ("ElementIds::from_pbf", |input, _, host| {
        judged(ElementIds::from_pbf(input, host).map(drop))
    }),
    ("filter_by_tags", |input, out, host| {
        let expressions = ["n/amenity".parse().expect("expression")];
        let output = common::out(out);
        judged(filter_by_tags(input, output, &expressions, &Default::default(), host).map(drop))
    }),
    ("renumber", |input, out, host| {
        judged(renumber(input, common::out(out), &RenumberOptions::default(), host).map(drop))
    }),
    ("repack", |input, out, host| {
        judged(repack(input, common::out(out), &Default::default(), host).map(drop))
    }),
];

/// Run `operation`, with the worker of [`FAILS`] failing if `defect`.
fn run(operation: Operation, input: &Path, out: &Path, defect: bool) -> Verdict {
    let host = common::test_host();
    let faults = host.invocation.faults();
    if defect {
        faults.worker_defect_at_blob.store(FAILS, Relaxed);
    }
    let verdict = operation(input, out.to_path_buf(), &host);
    if defect {
        assert!(faults.worker_defects.load(Relaxed) > 0, "no worker failed");
    }
    assert!(
        verdict == Verdict::Fine || !out.exists(),
        "a failed run published"
    );
    verdict
}

#[test]
fn a_worker_defect_outranks_a_partial_index() {
    let dir = common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let out = dir.path().join("out.osm.pbf");
    write_nodes(&input, INDEXED + 1, true);
    let last = u64::try_from(INDEXED).expect("fits") + 1;
    for (name, operation) in OPERATIONS {
        let partial = if name.starts_with("check_") {
            Verdict::StoppedPartial(Some(last))
        } else {
            Verdict::RefusedPartial(Some(last))
        };
        assert_eq!(
            run(operation, &input, &out, false),
            partial,
            "{name}: without a defect"
        );
        assert_eq!(
            run(operation, &input, &out, true),
            Verdict::Defect(Some(FAILS)),
            "{name}"
        );
    }
}

/// `renumber` keeps a refusal of its own until the walk is over: that the new
/// IDs do not fit 64 bits. The first node still gets the last ID there is, and
/// its worker's defect comes before the refusal.
#[test]
fn a_worker_defect_outranks_new_ids_that_do_not_fit() {
    let dir = common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let out = dir.path().join("out.osm.pbf");
    write_nodes(&input, 2, false);
    let last_id: Operation = |input, out, host| {
        let options = RenumberOptions {
            start_node_id: i64::MAX,
            ..RenumberOptions::default()
        };
        judged(renumber(input, common::out(out), &options, host).map(drop))
    };
    assert_eq!(run(last_id, &input, &out, false), Verdict::IdRange);
    assert_eq!(
        run(last_id, &input, &out, true),
        Verdict::Defect(Some(FAILS))
    );
}

/// A file without any indexdata is read once for both checks, after the walk. A
/// defect of that read is neither check's own.
#[test]
fn a_worker_defect_ends_both_checks_of_an_unindexed_file() {
    let dir = common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    common::write_base_pbf_non_indexed(&input);
    for ids_of in ["node,way,relation", "way"] {
        let host = common::test_host();
        let faults = host.invocation.faults();
        faults.worker_defect_at_blob.store(FAILS, Relaxed);
        let ids = CheckIdsOptions {
            type_filter: ids_of.parse().expect("filter"),
            ..CheckIdsOptions::default()
        };
        let outcomes =
            check_ids_and_references(&input, &ids, &CheckReferencesOptions::default(), &host);
        assert_eq!(
            judged(outcomes.map(drop)),
            Verdict::Defect(Some(FAILS)),
            "{ids_of}"
        );
    }
}
