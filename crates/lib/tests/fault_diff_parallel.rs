//! The block-pair diff's work units under the fault plan on the run's token
//! (see `pbfhogg::test_hooks`): a panicking unit worker (`diff_unit_panic`),
//! and the answer at every unit size (`diff_unit_target_bytes`), element
//! cut (`diff_unit_lone_elements`) and text chunk and overflow allowance
//! (`diff_text_chunk_bytes`, `diff_text_overflow_bytes`), so small fixtures
//! run every cut and every hand-over path. One test in `tier3` runs the
//! production thresholds at a size they act on.

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::Ordering;

use crate::common::{
    TestNode, TestWay, generate_nodes, generate_nodes_with_negatives, generate_ways, snapshot_dir,
    write_multi_block_test_pbf,
};

/// Old and new fixtures with blob boundaries that never line up (old cut
/// every `old_block` elements, new every `new_block`), so cuts land inside
/// the other side's blobs: deleted, created and modified nodes, and ways.
fn write_pair(
    dir: &Path,
    negatives: bool,
    old_block: usize,
    new_block: usize,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let old = dir.join(format!("old-{negatives}.osm.pbf"));
    let new = dir.join(format!("new-{negatives}.osm.pbf"));
    let nodes = |n: usize| -> Vec<TestNode<'static>> {
        if negatives {
            generate_nodes_with_negatives(n / 4, n - n / 4)
        } else {
            generate_nodes(n, 1)
        }
    };
    let old_nodes: Vec<TestNode> = nodes(120)
        .into_iter()
        .enumerate()
        // Every 9th node exists only in the new file (created there).
        .filter(|(i, _)| i % 9 != 4)
        .map(|(_, n)| n)
        .collect();
    let new_nodes: Vec<TestNode> = nodes(120)
        .into_iter()
        .enumerate()
        // Every 11th node exists only in the old file (deleted).
        .filter(|(i, _)| i % 11 != 7)
        .map(|(i, mut n)| {
            if i % 5 == 0 {
                n.lat = n.lat.saturating_add(1_000);
            }
            n
        })
        .collect();
    let old_ways: Vec<TestWay> = generate_ways(30, 1_000, 3, 1);
    let new_ways: Vec<TestWay> = generate_ways(30, 1_000, 3, 1)
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i % 7 != 3)
        .map(|(i, mut w)| {
            if i % 4 == 0 {
                w.refs.reverse();
            }
            w
        })
        .collect();
    write_multi_block_test_pbf(&old, &old_nodes, &old_ways, &[], old_block);
    write_multi_block_test_pbf(&new, &new_nodes, &new_ways, &[], new_block);
    (old, new)
}

/// The text and counts of one diff at `jobs` workers and `unit_bytes`
/// (0 keeps the default target).
fn diff_text(old: &Path, new: &Path, jobs: usize, unit_bytes: usize, verbose: bool) -> String {
    let host = crate::common::test_host();
    host.invocation
        .faults()
        .diff_unit_target_bytes
        .store(unit_bytes, Ordering::Relaxed);
    let options = pbfhogg::changes::DiffOptions {
        compare: pbfhogg::changes::CompareOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            ..pbfhogg::changes::CompareOptions::default()
        },
        verbose,
        ..pbfhogg::changes::DiffOptions::default()
    };
    let mut out = Vec::new();
    let stats = pbfhogg::changes::diff(old, new, &mut out, &options, &host)
        .unwrap_or_else(|e| panic!("jobs {jobs}, unit {unit_bytes}: {}", e.report()));
    format!("{}{stats:?}", String::from_utf8_lossy(&out))
}

/// Cutting every unit at the first boundary the planner allows (a one-byte
/// target), or never within a kind (the default target), gives the same
/// text at every worker count, with negative IDs as with positive ones.
#[test]
fn the_answer_does_not_depend_on_the_cuts() {
    let dir = crate::common::test_scratch();
    for negatives in [false, true] {
        for (old_block, new_block) in [(5, 7), (7, 5), (3, 11)] {
            let (old, new) = write_pair(dir.path(), negatives, old_block, new_block);
            for verbose in [false, true] {
                let reference = diff_text(&old, &new, 1, 0, verbose);
                assert!(reference.contains("created: "), "{reference}");
                for jobs in [1, 3] {
                    for unit_bytes in [1, 200, 0] {
                        assert_eq!(
                            diff_text(&old, &new, jobs, unit_bytes, verbose),
                            reference,
                            "negatives {negatives}, blocks {old_block}/{new_block}, verbose \
                             {verbose}, jobs {jobs}, unit {unit_bytes}"
                        );
                    }
                }
            }
        }
    }
}

/// Nodes in the order given, every node of one ID identical, cut every
/// `block` elements.
fn write_ids(path: &Path, ids: &[i64], block: usize) {
    let nodes: Vec<TestNode> = ids
        .iter()
        .map(|&id| TestNode {
            id,
            lat: 100_000_000 + i32::try_from(id).unwrap(),
            lon: 200_000_000,
            tags: Vec::new(),
            meta: None,
        })
        .collect();
    write_multi_block_test_pbf(path, &nodes, &[], &[], block);
}

/// Repeated IDs pair in the order they occur whatever the unit cuts and
/// blob boundaries: the same stream with `n2` three times, cut into blobs of
/// two on one side and three on the other, is identical at every cut,
/// including cuts that carry a frame holding the repeats into the next unit.
#[test]
fn repeated_ids_pair_in_order_at_every_cut() {
    let dir = crate::common::test_scratch();
    let ids = [1, 2, 2, 2, 3, 4, 4, 5];
    let old = dir.path().join("old.osm.pbf");
    let new = dir.path().join("new.osm.pbf");
    write_ids(&old, &ids, 2);
    write_ids(&new, &ids, 3);
    for jobs in [1, 3] {
        for unit_bytes in [1, 200, 0] {
            let text = diff_text(&old, &new, jobs, unit_bytes, false);
            assert!(
                !text
                    .lines()
                    .any(|l| l.starts_with('+') || l.starts_with('-')),
                "jobs {jobs}, unit {unit_bytes}: nothing created or deleted; got:\n{text}"
            );
            assert_eq!(
                text.lines().filter(|l| l.starts_with(' ')).count(),
                ids.len(),
                "jobs {jobs}, unit {unit_bytes}: every occurrence common; got:\n{text}"
            );
        }
    }
}

/// A block whose elements are out of order behind an exact claim is refused
/// as unsorted when it is decoded, before any cut clips it: `[2, 1, 3]`
/// clipped at a cut at 3 would end at `n1`, leaving both sides of the pair
/// holding `n2` past a boundary of 1, a pair that could never progress.
#[test]
fn a_block_out_of_order_is_refused_at_decode() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("disordered.osm.pbf");
    write_ids(&path, &[2, 1, 3, 3], 3);
    for unit_bytes in [1, 0] {
        let host = crate::common::test_host();
        host.invocation
            .faults()
            .diff_unit_target_bytes
            .store(unit_bytes, Ordering::Relaxed);
        let options = pbfhogg::changes::DiffOptions {
            compare: pbfhogg::changes::CompareOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(1),
                ..pbfhogg::changes::CompareOptions::default()
            },
            ..pbfhogg::changes::DiffOptions::default()
        };
        let mut out = Vec::new();
        let err = pbfhogg::changes::diff(&path, &path, &mut out, &options, &host)
            .expect_err("a block out of order must be refused");
        assert!(
            matches!(err.kind(), pbfhogg::ErrorKind::Unsorted { .. }),
            "unit {unit_bytes}: {}",
            err.report()
        );
        assert!(
            err.report()
                .contains("out of the order its header declares"),
            "unit {unit_bytes}: {}",
            err.report()
        );
    }
}

/// A frame is carried into later units only while its claimed last reaches
/// them, and each unit clips it to its window, so the elements past an
/// understated claim once belonged to no unit and vanished before any check
/// saw them. Against old `[1, 2] | [3, 4] | [5, 6]` cut at every blob, a new
/// blob holding nodes 1 to 6 while claiming 1 to 4 is carried past the cut
/// at 3 and dropped at the cut at 5, which hid 5 and 6 and reported them
/// deleted. It is now refused when it is decoded, at every cut.
#[test]
fn an_understated_claim_cannot_hide_elements_behind_a_cut() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let honest = dir.path().join("honest.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");
    let ids: Vec<i64> = (1..=6).collect();
    write_ids(&old, &ids, 2);
    write_ids(&honest, &ids, 6);
    let bytes = std::fs::read(&honest).unwrap();
    // Frames: the header, then the one node blob.
    std::fs::write(
        &lying,
        crate::common::adversarial::forge_indexdata_range(&bytes, 1, 1, 4, None),
    )
    .unwrap();
    for jobs in [1, 3] {
        for unit_bytes in [1, 200, 0] {
            let text = diff_text(&old, &honest, jobs, unit_bytes, false);
            assert_eq!(
                text.lines().filter(|l| l.starts_with(' ')).count(),
                6,
                "jobs {jobs}, unit {unit_bytes}: honest claims compare equal; got:\n{text}"
            );
            let host = crate::common::test_host();
            host.invocation
                .faults()
                .diff_unit_target_bytes
                .store(unit_bytes, Ordering::Relaxed);
            let options = pbfhogg::changes::DiffOptions {
                compare: pbfhogg::changes::CompareOptions {
                    parallelism: pbfhogg::Parallelism::from_jobs(jobs),
                    ..pbfhogg::changes::CompareOptions::default()
                },
                ..pbfhogg::changes::DiffOptions::default()
            };
            let mut out = Vec::new();
            let err = pbfhogg::changes::diff(&old, &lying, &mut out, &options, &host)
                .expect_err("an understated claim must be refused");
            assert!(
                matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
                "jobs {jobs}, unit {unit_bytes}: {}",
                err.report()
            );
        }
    }
}

/// The three answers on a pair of one file with itself, whose node blob
/// `corrupt` has its payload replaced by bytes no decoder accepts, its frame
/// and claims intact: `-c` (may skip an equal pair), derive (may too), and a
/// plain diff (prints every common element, so decodes every pair).
fn equal_pair_answers(
    dir: &Path,
    path: &Path,
    corrupt: usize,
    jobs: usize,
    unit_bytes: usize,
) -> [Result<(), pbfhogg::Error>; 3] {
    let bytes = std::fs::read(path).unwrap();
    let mangled = crate::common::adversarial::mutate_blob_payload(&bytes, corrupt, |payload| {
        *payload = vec![0xff; 16];
    });
    let target = dir.join(format!("corrupt-{corrupt}-{jobs}-{unit_bytes}.osm.pbf"));
    std::fs::write(&target, mangled).unwrap();
    let host = crate::common::test_host();
    host.invocation
        .faults()
        .diff_unit_target_bytes
        .store(unit_bytes, Ordering::Relaxed);
    let run = |suppress_common| {
        let options = pbfhogg::changes::DiffOptions {
            compare: pbfhogg::changes::CompareOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(jobs),
                ..pbfhogg::changes::CompareOptions::default()
            },
            suppress_common,
            ..pbfhogg::changes::DiffOptions::default()
        };
        pbfhogg::changes::diff(&target, &target, &mut Vec::new(), &options, &host).map(|_| ())
    };
    let osc = dir.join(format!("corrupt-{corrupt}-{jobs}-{unit_bytes}.osc"));
    let derived = pbfhogg::changes::derive_changes(
        &target,
        &target,
        crate::common::out(&osc),
        crate::common::scratch_in(dir),
        &pbfhogg::changes::DeriveChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            ..pbfhogg::changes::DeriveChangesOptions::default()
        },
        &host,
    )
    .map(|_| ());
    [run(true), derived, run(false)]
}

/// Whether `result` is the decode refusal of blob `index`, not merely an
/// error (a unit worker's panic also comes back as an error).
fn refused_at(result: &Result<(), pbfhogg::Error>, index: u64) -> bool {
    match result {
        Err(e) => {
            matches!(
                e.kind(),
                pbfhogg::ErrorKind::WireFormat {
                    msg: "varint overflows u64"
                }
            ) && e.blob_index() == Some(index)
        }
        Ok(()) => false,
    }
}

/// An equal pair a cut leaves whole is still skipped undecoded: eight node
/// blobs cut into a unit each, the corrupt pair in a later unit, compare
/// clean under `-c` and derive, and a plain diff refuses that blob.
#[test]
fn an_equal_pair_in_a_later_unit_is_still_skipped() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("clean.osm.pbf");
    let ids: Vec<i64> = (1..=40).collect();
    write_ids(&path, &ids, 5);
    // The cuts are real: the clean file at a one-byte target runs a unit
    // per node blob.
    let (_, counters) = diff_run(
        &path,
        &path,
        1,
        Knobs {
            unit_bytes: 1,
            ..Knobs::default()
        },
        false,
        true,
    );
    assert!(node_units(&counters) > 1, "{counters:?}");
    for jobs in [1, 3] {
        // Blob 0 is the header; blob 5 is the fifth node blob.
        let [skip, derive, plain] = equal_pair_answers(dir.path(), &path, 5, jobs, 1);
        assert!(skip.is_ok(), "-j {jobs} -c: {skip:?}");
        assert!(derive.is_ok(), "-j {jobs} derive: {derive:?}");
        assert!(refused_at(&plain, 5), "-j {jobs}: {plain:?}");
    }
}

/// A cut inside an equal pair's claimed range makes it ineligible for the
/// skip: `[1, 2, 3] | [3, 4]`, its first node blob corrupt, compares clean
/// as one unit, but cut at the repeated 3 the first pair is clipped by its
/// window and decoded, and every answer refuses it.
#[test]
fn an_equal_pair_a_cut_clips_is_decoded() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("clean.osm.pbf");
    write_ids(&path, &[1, 2, 3, 3, 4], 3);
    let (_, counters) = diff_run(
        &path,
        &path,
        1,
        Knobs {
            unit_bytes: 1,
            ..Knobs::default()
        },
        false,
        true,
    );
    assert!(node_units(&counters) > 1, "{counters:?}");
    for jobs in [1, 3] {
        let [skip, derive, plain] = equal_pair_answers(dir.path(), &path, 1, jobs, 0);
        assert!(skip.is_ok(), "-j {jobs} -c, one unit: {skip:?}");
        assert!(derive.is_ok(), "-j {jobs} derive, one unit: {derive:?}");
        assert!(refused_at(&plain, 1), "-j {jobs}, one unit: {plain:?}");
        for (label, answer) in ["-c", "derive", "plain"]
            .into_iter()
            .zip(equal_pair_answers(dir.path(), &path, 1, jobs, 1))
        {
            assert!(refused_at(&answer, 1), "-j {jobs} {label}, cut: {answer:?}");
        }
    }
}

/// The fault plan's planner and text settings for one run; zero keeps the
/// production value.
#[derive(Clone, Copy, Default)]
struct Knobs {
    unit_bytes: usize,
    lone_elements: u64,
    chunk_bytes: usize,
    overflow_bytes: usize,
}

/// Records every counter a run emits.
#[derive(Default)]
struct Counters(std::sync::Mutex<Vec<(String, i64)>>);
impl pbfhogg::debug::InstrumentSink for Counters {
    fn marker(&self, _name: &str) {}
    fn counter(&self, name: &str, value: i64) {
        self.0.lock().unwrap().push((name.to_owned(), value));
    }
}

/// One text diff under `knobs`: its text followed by its counts, and the
/// last value of each counter it emitted.
fn diff_run(
    old: &Path,
    new: &Path,
    jobs: usize,
    knobs: Knobs,
    verbose: bool,
    suppress_common: bool,
) -> (String, std::collections::BTreeMap<String, i64>) {
    let counters = std::sync::Arc::new(Counters::default());
    let mut host = crate::common::test_host();
    host.invocation = pbfhogg::host::Invocation::with_sink(
        std::sync::Arc::clone(&counters) as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>
    );
    let faults = host.invocation.faults();
    faults
        .diff_unit_target_bytes
        .store(knobs.unit_bytes, Ordering::Relaxed);
    faults
        .diff_unit_lone_elements
        .store(knobs.lone_elements, Ordering::Relaxed);
    faults
        .diff_text_chunk_bytes
        .store(knobs.chunk_bytes, Ordering::Relaxed);
    faults
        .diff_text_overflow_bytes
        .store(knobs.overflow_bytes, Ordering::Relaxed);
    let options = pbfhogg::changes::DiffOptions {
        compare: pbfhogg::changes::CompareOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            ..pbfhogg::changes::CompareOptions::default()
        },
        suppress_common,
        verbose,
    };
    let mut out = Vec::new();
    let stats = pbfhogg::changes::diff(old, new, &mut out, &options, &host).unwrap_or_else(|e| {
        panic!(
            "jobs {jobs}, unit {}, lone {}, chunk {}, overflow {}: {}",
            knobs.unit_bytes,
            knobs.lone_elements,
            knobs.chunk_bytes,
            knobs.overflow_bytes,
            e.report()
        )
    });
    let counters = counters.0.lock().unwrap().iter().cloned().collect();
    (
        format!("{}{stats:?}", String::from_utf8_lossy(&out)),
        counters,
    )
}

/// The node units a run emitted (`diffpar_node_units`).
fn node_units(counters: &std::collections::BTreeMap<String, i64>) -> i64 {
    counters["diffpar_node_units"]
}

/// Old nodes `1..=count` cut every `old_block`, and the same nodes each
/// moved north cut every `new_block`: every node is modified, so a verbose
/// diff prints a line and a coordinate change for each.
fn write_moved(
    dir: &Path,
    name: &str,
    count: usize,
    old_block: usize,
    new_block: usize,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let old = dir.join(format!("{name}-old.osm.pbf"));
    let new = dir.join(format!("{name}-new.osm.pbf"));
    write_multi_block_test_pbf(&old, &generate_nodes(count, 1), &[], &[], old_block);
    let moved: Vec<TestNode> = generate_nodes(count, 1)
        .into_iter()
        .map(|mut n| {
            n.lat = n.lat.saturating_add(7);
            n
        })
        .collect();
    write_multi_block_test_pbf(&new, &moved, &[], &[], new_block);
    (old, new)
}

/// Text handed over in many small chunks, with units holding pieces past a
/// full channel against an allowance that is spent at once, partly, or
/// never: the text is the same, whole and in order, in every case. The
/// verbose text (about half a megabyte) is far past the partial allowance,
/// so the three allowances stay distinct, and even the largest chunk makes
/// over a hundred per run against a channel of a few.
#[test]
fn held_text_chunks_keep_the_answer() {
    let dir = crate::common::test_scratch();
    let (old, new) = write_moved(dir.path(), "held", 8_000, 400, 300);
    let (reference, _) = diff_run(&old, &new, 1, Knobs::default(), true, false);
    assert!(
        reference.len() > 256 << 10,
        "the text must pass the partial allowance well: {} bytes",
        reference.len()
    );
    for chunk_bytes in [7, 977, 4096] {
        for overflow_bytes in [1, 64 << 10, usize::MAX / 2] {
            for (jobs, unit_bytes) in [(1, 0), (3, 0), (4, 2_000)] {
                let knobs = Knobs {
                    unit_bytes,
                    chunk_bytes,
                    overflow_bytes,
                    ..Knobs::default()
                };
                let (text, counters) = diff_run(&old, &new, jobs, knobs, true, false);
                let label = format!(
                    "chunk {chunk_bytes}, overflow {overflow_bytes}, jobs {jobs}, unit {unit_bytes}"
                );
                assert_eq!(text, reference, "{label}");
                // What is held never exceeds the text there is.
                let peak = counters["diff_text_overflow_peak_bytes"];
                assert!(
                    usize::try_from(peak).unwrap() <= reference.len(),
                    "{label}: peak {peak}"
                );
            }
        }
    }
}

/// A long stretch only the new file holds (created nodes past the old
/// file's last ID, as in a later planet snapshot) is cut by its claimed
/// element count, with the byte target far away: several node units, and
/// the same text at every worker count and every byte target.
#[test]
fn a_single_sided_stretch_cuts_by_elements_with_the_same_answer() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("lone-old.osm.pbf");
    let new = dir.path().join("lone-new.osm.pbf");
    write_multi_block_test_pbf(&old, &generate_nodes(1_000, 1), &[], &[], 300);
    // 6,000 created nodes in 400-node blobs: six element cuts of 1,000.
    write_multi_block_test_pbf(&new, &generate_nodes(7_000, 1), &[], &[], 400);
    let lone = Knobs {
        lone_elements: 1_000,
        ..Knobs::default()
    };
    let (reference, _) = diff_run(&old, &new, 1, Knobs::default(), false, false);
    assert!(
        reference.contains("created: 6000"),
        "{}",
        &reference[reference.len().saturating_sub(200)..]
    );
    for (jobs, unit_bytes) in [(3, 0), (3, 1), (8, 0)] {
        let knobs = Knobs { unit_bytes, ..lone };
        let (text, counters) = diff_run(&old, &new, jobs, knobs, false, true);
        let (full, _) = diff_run(&old, &new, jobs, knobs, false, false);
        assert_eq!(full, reference, "jobs {jobs}, unit {unit_bytes}");
        if unit_bytes == 0 {
            // Under `-c` only the created stretch counts toward the cut,
            // and the default byte target is never reached.
            let units = node_units(&counters);
            assert!(units >= 4, "jobs {jobs}: {units} node units under -c");
        }
        assert!(text.contains("created: 6000"), "jobs {jobs}");
    }
    let (_, counters) = diff_run(&old, &new, 3, Knobs::default(), false, true);
    assert_eq!(node_units(&counters), 1, "the production element cut");
}

/// Equal elements in different framing, printed without `-c`: every element
/// is a common line, so the planner cuts by every frame's elements, not only
/// single-sided ones. The text is the same at every worker count and byte
/// target, and holds one common line per element. The cut itself makes
/// several units when common lines print and one under `-c`, which prints
/// none; the frames' unequal sizes carry frames across every cut.
#[test]
fn common_lines_cut_by_elements_with_the_same_answer() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("common-old.osm.pbf");
    let new = dir.path().join("common-new.osm.pbf");
    let count = 3_000;
    write_multi_block_test_pbf(&old, &generate_nodes(count, 1), &[], &[], 400);
    write_multi_block_test_pbf(&new, &generate_nodes(count, 1), &[], &[], 300);
    let lone = Knobs {
        lone_elements: 1_000,
        ..Knobs::default()
    };
    let (reference, _) = diff_run(&old, &new, 1, Knobs::default(), false, false);
    assert!(
        reference.ends_with(&format!(
            "DiffStats {{ common: {count}, common_claimed: 0, created: 0, modified: 0, deleted: 0 }}"
        )),
        "{}",
        &reference[reference.len().saturating_sub(200)..]
    );
    // One line per element, then the counts.
    assert_eq!(reference.lines().count(), count + 1);
    for (jobs, unit_bytes) in [(3, 0), (3, 1), (8, 0)] {
        let (text, _) = diff_run(&old, &new, jobs, Knobs { unit_bytes, ..lone }, false, false);
        assert_eq!(text, reference, "jobs {jobs}, unit {unit_bytes}");
    }
    // 6,000 claimed elements against a cut of 1,000.
    let (_, plain) = diff_run(&old, &new, 3, lone, false, false);
    let plain = node_units(&plain);
    assert!(plain >= 4, "printing common lines: {plain} node units");
    let (_, suppressed) = diff_run(&old, &new, 3, lone, false, true);
    assert_eq!(node_units(&suppressed), 1, "under -c");
}

/// The production configuration, at a size it acts on: tier 3, run by the
/// full profile and the gate.
mod tier3 {
    use super::*;

    /// A unit whose text passes the default output chunk size hands it over
    /// in several chunks, whole and in order, and the default element cut
    /// splits the stretch: 240,000 claimed elements printed one line each
    /// make at least two node units at the default thresholds.
    #[test]
    fn a_unit_output_larger_than_a_chunk_arrives_whole() {
        let dir = crate::common::test_scratch();
        let (old, new) = write_moved(dir.path(), "big", 120_000, 8_000, 6_000);
        let (reference, _) = diff_run(&old, &new, 1, Knobs::default(), true, false);
        assert!(
            reference.len() > 2 << 20,
            "the fixture must pass the 1 MiB chunk size well: {} bytes",
            reference.len()
        );
        for (jobs, unit_bytes) in [(3, 0), (3, 100_000)] {
            let knobs = Knobs {
                unit_bytes,
                ..Knobs::default()
            };
            let (text, counters) = diff_run(&old, &new, jobs, knobs, true, false);
            assert_eq!(text, reference, "jobs {jobs}, unit {unit_bytes}");
            if unit_bytes == 0 {
                let units = node_units(&counters);
                assert!(units >= 2, "the default element cut: {units} node units");
            }
        }
    }
}

/// An output that fails on its first write, once the planner is held.
struct FailsOnceHeld<'a>(&'a pbfhogg::test_hooks::FaultPlan);

impl std::io::Write for FailsOnceHeld<'_> {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        assert!(
            self.0
                .wait_for(|| self.0.diff_planner_held.load(Ordering::SeqCst)),
            "the planner never reached the armed way blob"
        );
        Err(std::io::ErrorKind::StorageFull.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An output that fails while the planner of a node-only diff still walks the
/// ways it leaves out: the planner stops at its next frame, and the caller
/// gets the output's own error.
#[test]
fn a_failed_output_stops_a_planner_still_walking() {
    let dir = crate::common::test_scratch();
    // Six node units: more than the pool's window at one job, so output
    // starts, and few enough that the planner queues them all and walks on.
    let write = |name: &str, moved: i32| {
        let path = dir.path().join(name);
        let nodes: Vec<TestNode> = generate_nodes(60, 1)
            .into_iter()
            .map(|mut n| {
                n.lat = n.lat.saturating_add(moved);
                n
            })
            .collect();
        write_multi_block_test_pbf(&path, &nodes, &generate_ways(30, 1_000, 3, 1), &[], 10);
        path
    };
    let (old, new) = (write("old.osm.pbf", 0), write("new.osm.pbf", 7));
    let host = crate::common::test_host();
    let faults = host.invocation.faults();
    faults.diff_unit_target_bytes.store(1, Ordering::Relaxed);
    // Each input's first way blob ends the node phase; the third one walked
    // is in the tail, after every unit was queued.
    faults.diff_planner_hold_way.store(3, Ordering::SeqCst);
    let options = pbfhogg::changes::DiffOptions {
        compare: pbfhogg::changes::CompareOptions {
            type_filter: pbfhogg::TypeFilter {
                nodes: true,
                ways: false,
                relations: false,
            },
            parallelism: pbfhogg::Parallelism::from_jobs(1),
            ..pbfhogg::changes::CompareOptions::default()
        },
        ..pbfhogg::changes::DiffOptions::default()
    };
    let err = pbfhogg::changes::diff(&old, &new, &mut FailsOnceHeld(faults), &options, &host)
        .expect_err("the output failed");
    let pbfhogg::ErrorKind::Io(source) = err.kind() else {
        panic!("{}", err.report());
    };
    assert_eq!(source.kind(), std::io::ErrorKind::StorageFull);
    assert!(!faults.diff_planner_hook_timed_out.load(Ordering::SeqCst));
    assert!(faults.diff_planner_stopped.load(Ordering::SeqCst));
}

/// The planner peeks both inputs before it reads a body, so a new-side peek
/// failure outranks an old-side body failure behind it: with the old
/// input's second way body armed to fail and the new input's second way
/// header truncated, the run fails at the new input's frame, located at its
/// input, ordinal and offset, and the old body is never read. With the new
/// input whole, the same armed body does fail the run, at the old input.
#[test]
fn a_new_side_peek_failure_outranks_an_old_side_body_failure() {
    use crate::common::adversarial::locate_blobs;

    let dir = crate::common::test_scratch();
    let way = |id: i64| TestWay {
        id,
        refs: vec![1, 2],
        tags: vec![],
        meta: None,
    };
    let old = dir.path().join("old.osm.pbf");
    let whole = dir.path().join("new-whole.osm.pbf");
    let truncated = dir.path().join("new-truncated.osm.pbf");
    // One way per blob: old ways 1 and 10, new ways 2 and 20, so the
    // planner takes old 1, then new 2, then peeks old 10 and new 20.
    write_multi_block_test_pbf(&old, &[], &[way(1), way(10)], &[], 1);
    write_multi_block_test_pbf(&whole, &[], &[way(2), way(20)], &[], 1);
    let bytes = std::fs::read(&whole).unwrap();
    let frames = locate_blobs(&bytes);
    assert_eq!(frames.len(), 3, "the header and two way blobs");
    let cut = frames[2].header_start + 2;
    std::fs::write(&truncated, &bytes[..cut]).unwrap();

    let run = |new: &Path| {
        let host = crate::common::test_host();
        let faults = host.invocation.faults();
        *faults.diff_body_read_fail_at.lock().unwrap() = Some((old.clone(), 2));
        let options = pbfhogg::changes::DiffOptions {
            compare: pbfhogg::changes::CompareOptions {
                // Ways only: the cursors read by position.
                type_filter: pbfhogg::TypeFilter {
                    nodes: false,
                    ways: true,
                    relations: false,
                },
                parallelism: pbfhogg::Parallelism::from_jobs(1),
                ..pbfhogg::changes::CompareOptions::default()
            },
            ..pbfhogg::changes::DiffOptions::default()
        };
        let err = pbfhogg::changes::diff(&old, new, &mut Vec::new(), &options, &host)
            .expect_err("an armed body or a truncated frame fails the run");
        (
            err,
            faults.diff_body_read_fail_reached.load(Ordering::SeqCst),
        )
    };

    let (err, reached) = run(&whole);
    assert_eq!(reached, 1, "the armed old body is read: {}", err.report());
    let pbfhogg::ErrorKind::Io(source) = err.kind() else {
        panic!("{}", err.report());
    };
    assert_eq!(source.raw_os_error(), Some(libc::EIO));
    assert_eq!(err.source_path(), Some(old.as_path()));
    assert_eq!(err.blob_index(), Some(2));
    let old_frames = locate_blobs(&std::fs::read(&old).unwrap());
    assert_eq!(
        err.byte_offset(),
        Some(pbfhogg::ByteOffset(old_frames[2].frame_start as u64))
    );

    let (err, reached) = run(&truncated);
    assert_eq!(reached, 0, "the old body is never read: {}", err.report());
    assert!(err.to_string().contains("truncated"), "{}", err.report());
    assert_eq!(err.source_path(), Some(truncated.as_path()));
    assert_eq!(err.blob_index(), Some(2));
    assert_eq!(
        err.byte_offset(),
        Some(pbfhogg::ByteOffset(frames[2].frame_start as u64))
    );
}

/// A panic in a unit worker surfaces as that unit's error, not an unwind,
/// and leaves nothing on disk; the count-only driver runs the same workers.
#[test]
fn fault_injection_diff_unit_panic_surfaces_as_an_error() {
    let dir = crate::common::test_scratch();
    let (old, new) = write_pair(dir.path(), false, 5, 7);
    let before = snapshot_dir(dir.path());

    let host = crate::common::test_host();
    let faults = host.invocation.faults();
    // A one-byte target makes a unit of nearly every blob, so unit 1 exists.
    faults.diff_unit_target_bytes.store(1, Ordering::Relaxed);
    faults.diff_unit_panic.store(1, Ordering::Relaxed);
    let options = pbfhogg::changes::DiffOptions {
        compare: pbfhogg::changes::CompareOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(3),
            ..pbfhogg::changes::CompareOptions::default()
        },
        ..pbfhogg::changes::DiffOptions::default()
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pbfhogg::changes::diff(&old, &new, &mut Vec::new(), &options, &host)
    }));
    let err = match result {
        Ok(Err(e)) => e.to_string(),
        Ok(Ok(_)) => panic!("diff with an armed unit panic must not return Ok"),
        Err(_) => panic!("diff must return a unit panic as an error, not unwind"),
    };
    assert!(
        err.contains("test-hooks: diff unit 1 panicking"),
        "the diff failed, but not at the armed unit: {err}"
    );

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pbfhogg::changes::diff_stats(
            &old,
            &new,
            &pbfhogg::changes::CompareOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(3),
                ..pbfhogg::changes::CompareOptions::default()
            },
            &host,
        )
    }));
    let err = match result {
        Ok(Err(e)) => e,
        other => panic!("diff_stats with an armed unit panic must return Err: {other:?}"),
    };
    assert!(err.to_string().contains("diff unit worker"), "{err}");
    assert_eq!(snapshot_dir(dir.path()), before);
}
