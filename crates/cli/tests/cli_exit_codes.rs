//! CLI-driven tests for the exit-status contract and for the argument
//! combinations `inspect` used to accept and silently discard.
//!
//! Exit statuses are a user-visible interface: scripts branch on them
//! and `brokkr` shells out to this binary. The contract is
//!
//!   0 - success
//!   1 - the command ran and its answer is negative (differences found,
//!       no indexdata, integrity violations, element not found)
//!   2 - the command failed
//!   3 - a requested platform I/O feature is unavailable at setup
//!  64 - the command line was refused (clap, or the CLI's own option
//!       validation), printed by clap
//!
//! Before this split every one of those outcomes was `1`, so a caller
//! could not tell "the files differ" from "the file does not exist".
//! `1` deliberately kept its meaning, so existing callers that branch
//! on the semantic answer are unaffected.
//!
//! No imports from the command modules - a rewrite of `crates/lib/src/commands/`
//! cannot break these tests by type changes alone.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use crate::common::{TestNode, write_test_pbf_sorted};
use crate::invoker::{CliInvoker, EXIT_ANSWER_NEGATIVE, EXIT_FAILED, EXIT_USAGE};

const EXIT_SUCCESS: i32 = 0;

fn write_two_nodes(path: &Path, second_lat: i32) {
    write_test_pbf_sorted(
        path,
        &[
            TestNode {
                id: 1,
                lat: 100_000_000,
                lon: 200_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: second_lat,
                lon: 210_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[],
        &[],
    );
}

fn code(out: &crate::invoker::CliOutput) -> i32 {
    out.status.code().expect("child exited with a code")
}

/// The three bands, on one command. `diff` is the case the split exists
/// for: identical files, differing files, and a missing input must land
/// on three different codes.
#[test]
fn diff_separates_identical_differing_and_failure() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let a = dir.path().join("a.osm.pbf");
    let b = dir.path().join("b.osm.pbf");
    let c = dir.path().join("c.osm.pbf");
    write_two_nodes(&a, 110_000_000);
    write_two_nodes(&b, 110_000_000);
    write_two_nodes(&c, 999_000_000);

    let same = CliInvoker::new(&invocation_scratch)
        .arg("diff")
        .arg("-q")
        .arg(a.as_os_str())
        .arg(b.as_os_str())
        .run();
    assert_eq!(code(&same), EXIT_SUCCESS, "identical files must exit 0");

    let differ = CliInvoker::new(&invocation_scratch)
        .arg("diff")
        .arg("-q")
        .arg(a.as_os_str())
        .arg(c.as_os_str())
        .run();
    assert_eq!(
        code(&differ),
        EXIT_ANSWER_NEGATIVE,
        "differences found is the semantic answer and stays 1; stderr:\n{}",
        differ.stderr_str(),
    );

    let missing = dir.path().join("does-not-exist.osm.pbf");
    let failed = CliInvoker::new(&invocation_scratch)
        .arg("diff")
        .arg("-q")
        .arg(a.as_os_str())
        .arg(missing.as_os_str())
        .run();
    assert_eq!(
        code(&failed),
        EXIT_FAILED,
        "a command that could not run must not share a code with 'files differ'; stderr:\n{}",
        failed.stderr_str(),
    );
}

/// A closed stderr (`pbfhogg sort ... 2>&1 | head`) stops the diagnostics and
/// nothing else. `eprintln!` used to panic on the broken pipe and abort the
/// command with 101 halfway through; `sort` writes progress lines to stderr
/// before and while it writes its output, so it is the case that used to die.
#[test]
fn a_closed_stderr_does_not_kill_the_run() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("sorted.osm.pbf");
    let nodes = crate::common::generate_nodes(50, 1);
    crate::common::write_indexed_pbf(&input, &nodes, &[], &[]);

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_closed()
        .arg("sort")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();
    assert_eq!(
        code(&out),
        EXIT_SUCCESS,
        "a closed stderr must not fail sort"
    );
    let read = crate::common::read_all_elements_with_coords(&output);
    assert_eq!(read.nodes.len(), nodes.len(), "the output must be complete");
}

/// The command's own answer survives a closed stderr: differences found is
/// still 1.
///
/// Deliberately without `-q`: quiet mode writes nothing to stderr, so it
/// would pass whether or not a closed stderr is survivable. Without it the
/// summary goes to the closed stderr after the diff itself went to stdout.
#[test]
fn a_closed_stderr_keeps_the_differences_status() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let a = dir.path().join("a.osm.pbf");
    let c = dir.path().join("c.osm.pbf");
    write_two_nodes(&a, 110_000_000);
    write_two_nodes(&c, 999_000_000);

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_closed()
        .arg("diff")
        .arg(a.as_os_str())
        .arg(c.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_ANSWER_NEGATIVE);
}

/// A verdict reached before the last stdout write survives a stdout reader
/// that already left: the whole report fits in the stdout buffer, so the
/// closed pipe is met at the final flush, after the differences were found.
#[test]
fn a_closed_stdout_keeps_a_decided_differences_status() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let a = dir.path().join("a.osm.pbf");
    let c = dir.path().join("c.osm.pbf");
    write_two_nodes(&a, 110_000_000);
    write_two_nodes(&c, 999_000_000);

    let out = CliInvoker::new(&invocation_scratch)
        .stdout_closed()
        .arg("diff")
        .arg(a.as_os_str())
        .arg(c.as_os_str())
        .run();
    assert_eq!(
        code(&out),
        EXIT_ANSWER_NEGATIVE,
        "stderr:\n{}",
        out.stderr_str()
    );
    assert!(!out.stderr_str().contains("Error:"), "{}", out.stderr_str());
}

/// A failure is still a failure when nobody can read its message.
#[test]
fn a_closed_stderr_keeps_the_failure_status() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let missing = dir.path().join("does-not-exist.osm.pbf");
    let output = dir.path().join("out.osm.pbf");

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_closed()
        .arg("sort")
        .arg(missing.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_FAILED);
}

/// A stderr write that fails other than by its reader going away
/// (`2>/dev/full`) is an I/O error: a completed run exits 2, not 0, and never
/// 101, the defect status a panic on the write used to give. The output the
/// run published stays.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_stderr_fails_a_completed_run() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("sorted.osm.pbf");
    let nodes = crate::common::generate_nodes(50, 1);
    crate::common::write_indexed_pbf(&input, &nodes, &[], &[]);

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_full()
        .arg("sort")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_FAILED);
    let read = crate::common::read_all_elements_with_coords(&output);
    assert_eq!(read.nodes.len(), nodes.len(), "the output must be complete");
}

/// A negative answer whose diagnostics were lost to an I/O error is 2 as
/// well: `1` promises a run that completed, and this one could not deliver
/// its summary.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_stderr_fails_a_negative_answer() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let a = dir.path().join("a.osm.pbf");
    let c = dir.path().join("c.osm.pbf");
    write_two_nodes(&a, 110_000_000);
    write_two_nodes(&c, 999_000_000);

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_full()
        .arg("diff")
        .arg(a.as_os_str())
        .arg(c.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_FAILED);
}

/// Differences that fit in the stdout buffer meet a failing stdout only at the
/// final flush. They were not delivered, so the run is a failure, 2, and not
/// the negative answer, 1.
#[cfg(target_os = "linux")]
#[test]
fn a_diff_whose_final_flush_fails_is_a_failure() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let a = dir.path().join("a.osm.pbf");
    let c = dir.path().join("c.osm.pbf");
    write_two_nodes(&a, 110_000_000);
    write_two_nodes(&c, 999_000_000);

    let out = CliInvoker::new(&invocation_scratch)
        .stdout_full()
        .arg("diff")
        .arg(a.as_os_str())
        .arg(c.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_FAILED);
}

/// A failure keeps its status when its `Error:` line cannot be written, and
/// does not become a panic.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_stderr_keeps_the_failure_status() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let missing = dir.path().join("does-not-exist.osm.pbf");
    let output = dir.path().join("out.osm.pbf");

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_full()
        .arg("sort")
        .arg(missing.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_FAILED);
}

/// A quiet run that wrote nothing to the failing stderr lost nothing, so it
/// succeeds: the status follows a failed write, not the stream's state.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_stderr_nobody_wrote_to_is_not_a_failure() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("sorted.osm.pbf");
    let nodes = crate::common::generate_nodes(50, 1);
    crate::common::write_indexed_pbf(&input, &nodes, &[], &[]);

    let out = CliInvoker::new(&invocation_scratch)
        .stderr_full()
        .arg("-q")
        .arg("sort")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();
    assert_eq!(code(&out), EXIT_SUCCESS);
}

/// Help and version that cannot be written (`--help >/dev/full`) are an I/O
/// error, 2; a usage refusal stays 64 whether or not its text was written.
#[cfg(target_os = "linux")]
#[test]
fn help_and_usage_into_a_failed_stream() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    for args in [&["--help"][..], &["--version"], &["sort", "--help"]] {
        let out = CliInvoker::new(&invocation_scratch)
            .stdout_full()
            .args(args)
            .run();
        assert_eq!(code(&out), EXIT_FAILED, "{args:?}");
    }
    let out = CliInvoker::new(&invocation_scratch)
        .stdout_closed()
        .arg("--help")
        .run();
    assert_eq!(code(&out), EXIT_SUCCESS, "help into a closed pipe");
    let out = CliInvoker::new(&invocation_scratch)
        .stderr_full()
        .arg("--no-such-flag")
        .run();
    assert_eq!(code(&out), EXIT_USAGE);
}

/// `inspect --indexed` answers a yes/no question. "No" is 1; a broken
/// invocation is 2.
#[test]
fn inspect_indexed_answer_and_failure_differ() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);

    let indexed = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg("--indexed")
        .arg(input.as_os_str())
        .run();
    assert_eq!(code(&indexed), EXIT_SUCCESS);

    let missing = dir.path().join("nope.osm.pbf");
    let failed = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg("--indexed")
        .arg(missing.as_os_str())
        .run();
    assert_eq!(
        code(&failed),
        EXIT_FAILED,
        "a missing input is a failure, not a 'not indexed' answer; stderr:\n{}",
        failed.stderr_str(),
    );
}

/// `inspect --show` on an element that is not in the file is the
/// negative answer, not a failure.
#[test]
fn inspect_show_missing_element_is_the_negative_answer() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);

    let found = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg(input.as_os_str())
        .arg("--show")
        .arg("n1")
        .run();
    assert_eq!(code(&found), EXIT_SUCCESS);

    let absent = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg(input.as_os_str())
        .arg("--show")
        .arg("n404")
        .run();
    assert_eq!(
        code(&absent),
        EXIT_ANSWER_NEGATIVE,
        "element not found is the answer, not an error; stderr:\n{}",
        absent.stderr_str(),
    );
    assert!(
        absent.stderr.is_empty(),
        "a negative answer must not emit diagnostics; stderr:\n{}",
        absent.stderr_str(),
    );

    let malformed = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg(input.as_os_str())
        .arg("--show")
        .arg("zzz")
        .run();
    assert_eq!(
        code(&malformed),
        EXIT_USAGE,
        "an unparseable element spec is a usage error; stderr:\n{}",
        malformed.stderr_str(),
    );
}

/// The usage-error status is its own: every way the command line is refused
/// exits 64 in clap's rendering (`runtime_failures_stay_2` is the other
/// side). brokkr reads the usage status from `SUB --hel --help` and the
/// flag-support probes from `SUB --FLAG --help`, so those shapes are pinned
/// too.
#[test]
#[allow(clippy::too_many_lines)]
fn usage_errors_exit_64() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);
    let input = input.as_os_str();
    let fresh = dir.path().join("fresh.osm.pbf");
    let fresh = fresh.as_os_str();

    // (argv, why) - refused as usage errors.
    let usage: &[(&[&std::ffi::OsStr], &str)] = &[
        (&[], "no subcommand: clap prints help on stderr"),
        (
            &[
                std::ffi::OsStr::new("sort"),
                std::ffi::OsStr::new("--no-such-flag"),
            ],
            "unknown flag",
        ),
        (
            &[
                std::ffi::OsStr::new("sort"),
                std::ffi::OsStr::new("--hel"),
                std::ffi::OsStr::new("--help"),
            ],
            "brokkr's control probe",
        ),
        (
            &[
                std::ffi::OsStr::new("inspect"),
                std::ffi::OsStr::new("--overwrite"),
                std::ffi::OsStr::new("--help"),
            ],
            "a flag the subcommand lacks",
        ),
        (
            &[std::ffi::OsStr::new("sort"), input],
            "a missing required argument",
        ),
        (
            &[
                std::ffi::OsStr::new("inspect"),
                input,
                std::ffi::OsStr::new("--show"),
                std::ffi::OsStr::new("zzz"),
            ],
            "a malformed value",
        ),
        (
            &[
                std::ffi::OsStr::new("export"),
                input,
                std::ffi::OsStr::new("-O"),
            ],
            "a flag rule clap expresses (-O needs -o)",
        ),
        (
            &[
                std::ffi::OsStr::new("degrade"),
                input,
                std::ffi::OsStr::new("-o"),
                fresh,
                std::ffi::OsStr::new("--unsort-intra"),
                std::ffi::OsStr::new("--elements-per-blob"),
                std::ffi::OsStr::new("1"),
            ],
            "a flag rule the CLI checks before dispatch",
        ),
        (
            &[
                std::ffi::OsStr::new("cat"),
                input,
                input,
                std::ffi::OsStr::new("-o"),
                fresh,
                std::ffi::OsStr::new("--reindex"),
            ],
            "a rule a dispatch arm checks",
        ),
        (
            &[
                std::ffi::OsStr::new("inspect"),
                std::ffi::OsStr::new("tags"),
                input,
                std::ffi::OsStr::new("=primary"),
            ],
            "an invalid expression, checked in the arm",
        ),
    ];
    for (args, why) in usage {
        let out = CliInvoker::new(&invocation_scratch).args(*args).run();
        let stderr = out.stderr_str();
        assert_eq!(
            code(&out),
            EXIT_USAGE,
            "{why}: {args:?} must exit {EXIT_USAGE}; stderr:\n{stderr}"
        );
        assert!(
            !stderr.contains("Error: "),
            "{why}: a usage error is printed by clap, not as Error:; stderr:\n{stderr}"
        );
        assert!(
            out.stdout.is_empty(),
            "{why}: a usage error prints nothing on stdout"
        );
    }
    assert!(
        !std::path::Path::new(fresh).exists(),
        "a usage error must not create an output"
    );

    // Help asked for, and a flag the subcommand has, exit 0.
    for args in [
        &["--help"][..],
        &["--version"],
        &["sort", "--help"],
        &["sort", "--overwrite", "--help"],
        &["sort", "--staging-dir=.", "--help"],
    ] {
        let out = CliInvoker::new(&invocation_scratch).args(args).run();
        assert_eq!(code(&out), EXIT_SUCCESS, "{args:?}: {}", out.stderr_str());
    }
}

/// What the command refuses or fails at, once the command line was accepted,
/// keeps the runtime status and is printed as `Error:`, a value the library
/// itself refuses included.
#[test]
fn runtime_failures_stay_2() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);
    let input = input.as_os_str();
    let existing = dir.path().join("existing.osm.pbf");
    std::fs::write(&existing, b"occupied").unwrap();
    let existing = existing.as_os_str();
    let missing = dir.path().join("missing.osm.pbf");
    let missing = missing.as_os_str();
    let fresh = dir.path().join("fresh.osm.pbf");
    let fresh = fresh.as_os_str();

    // (argv, why) - refused or failed by the command: the runtime status.
    let runtime: &[(&[&std::ffi::OsStr], &str)] = &[
        (
            &[
                std::ffi::OsStr::new("sort"),
                missing,
                std::ffi::OsStr::new("-o"),
                fresh,
            ],
            "a missing input",
        ),
        (
            &[
                std::ffi::OsStr::new("sort"),
                input,
                std::ffi::OsStr::new("-o"),
                existing,
            ],
            "an existing output",
        ),
        (
            &[
                std::ffi::OsStr::new("sort"),
                input,
                std::ffi::OsStr::new("-o"),
                input,
                std::ffi::OsStr::new("-O"),
            ],
            "an output aliasing its input",
        ),
        (
            &[
                std::ffi::OsStr::new("renumber"),
                input,
                std::ffi::OsStr::new("-o"),
                fresh,
                std::ffi::OsStr::new("--start-id"),
                // Two nodes from the largest ID run past the 64-bit range.
                std::ffi::OsStr::new("9223372036854775807"),
            ],
            "a value the library refuses",
        ),
    ];
    for (args, why) in runtime {
        let out = CliInvoker::new(&invocation_scratch).args(*args).run();
        let stderr = out.stderr_str();
        assert_eq!(
            code(&out),
            EXIT_FAILED,
            "{why}: {args:?} must exit {EXIT_FAILED}; stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("Error: "),
            "{why}: a runtime failure is printed as Error:; stderr:\n{stderr}"
        );
    }
}

// ---------------------------------------------------------------------------
// inspect flag combinations that used to be silently discarded
// ---------------------------------------------------------------------------

/// `inspect --show` refuses a blob that holds another kind than it claims,
/// and says how to look in spite of the claims; `--distrust-metadata` does.
#[test]
fn inspect_show_looks_in_every_blob_when_told_to_distrust_the_metadata() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_two_nodes(&honest, 110_000_000);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let input = dir.path().join("in.osm.pbf");
    let claiming_ways =
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |index| index[1] = 1);
    std::fs::write(&input, claiming_ways).expect("write fixture");
    let show = |id: &str, extra: &[&str]| {
        CliInvoker::new(&invocation_scratch)
            .arg("inspect")
            .arg(input.as_os_str())
            .arg("--show")
            .arg(id)
            .args(extra)
            .run()
    };
    assert_eq!(code(&show("n1", &[])), EXIT_ANSWER_NEGATIVE);
    let found = show("n1", &["--distrust-metadata"]);
    assert_eq!(code(&found), EXIT_SUCCESS, "{}", found.stderr_str());
    assert!(found.stdout_str().starts_with("node/1\n"));

    let refused = show("w1", &[]);
    assert_eq!(code(&refused), EXIT_FAILED, "{}", refused.stderr_str());
    assert!(
        refused.stderr_str().contains("--distrust-metadata"),
        "{}",
        refused.stderr_str()
    );
    assert_eq!(
        code(&show("w1", &["--distrust-metadata"])),
        EXIT_ANSWER_NEGATIVE
    );
}

/// `--show` returned early before any other flag was examined, so
/// `inspect --show n1 --json --blocks --extended` looked the element up and
/// threw the rest away without a word. Each of these must now be
/// rejected, and the message must name the offending flag so the user
/// can act on it.
#[test]
fn inspect_show_rejects_every_other_mode_flag() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);

    for extra in [
        vec!["--json"],
        vec!["--blocks"],
        vec!["--extended"],
        vec!["--id-ranges"],
        vec!["--locations"],
        vec!["--anomalies"],
        vec!["--indexed"],
        vec!["--nodes"],
        vec!["--get", "header.bbox"],
        vec!["-j", "2"],
        vec!["--force"],
    ] {
        let out = CliInvoker::new(&invocation_scratch)
            .arg("inspect")
            .arg(input.as_os_str())
            .arg("--show")
            .arg("n1")
            .args(&extra)
            .run();
        assert_eq!(
            out.status.code(),
            Some(EXIT_USAGE),
            "inspect --show {extra:?} must be rejected, not silently ignored; \
             stdout:\n{}\nstderr:\n{}",
            out.stdout_str(),
            out.stderr_str(),
        );
        let stderr = out.stderr_str();
        assert!(
            stderr.contains(extra[0]),
            "the rejection must name {:?}; stderr:\n{stderr}",
            extra[0],
        );
    }
}

/// A header field that the file does not have fails `--get` the same way whether the
/// header alone is read or the file is scanned as well, and prints nothing.
#[test]
fn inspect_get_of_a_missing_header_field_says_so_on_every_route() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);

    for scan in [&[][..], &["--extended"], &["--locations"]] {
        let out = CliInvoker::new(&invocation_scratch)
            .arg("inspect")
            .arg(input.as_os_str())
            .args(["--get", "header.replication.url"])
            .args(scan)
            .run();
        let stderr = out.stderr_str();
        assert_eq!(out.status.code(), Some(2), "{scan:?}: {stderr}");
        assert_eq!(out.stdout_str(), "", "{scan:?}");
        assert!(
            stderr.contains("key header.replication.url has no value in this file"),
            "{scan:?}: {stderr}"
        );
    }
}

/// `--force` and `-j/--jobs` are wired only into the `--nodes` scan.
/// Passing them to any other inspect mode did nothing and said nothing.
#[test]
fn inspect_force_and_jobs_require_nodes() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);

    for extra in [vec!["--force"], vec!["-j", "2"]] {
        let out = CliInvoker::new(&invocation_scratch)
            .arg("inspect")
            .arg(input.as_os_str())
            .arg("--blocks")
            .args(&extra)
            .run();
        assert_eq!(
            out.status.code(),
            Some(EXIT_USAGE),
            "inspect --blocks {extra:?} must be rejected: the flag reaches only \
             the --nodes scan; stdout:\n{}\nstderr:\n{}",
            out.stdout_str(),
            out.stderr_str(),
        );
    }

    // ... and both stay valid where they actually do something.
    CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg(input.as_os_str())
        .arg("--nodes")
        .arg("--force")
        .arg("-j")
        .arg("2")
        .assert_success();
}

/// A `--blocks` limit whose doubling overflows usize must list every block,
/// not wrap to a zero product and panic slicing past the block list.
#[test]
fn inspect_huge_blocks_limit_lists_all_blocks() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_two_nodes(&input, 110_000_000);

    let out = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg(input.as_os_str())
        .arg("--blocks")
        .arg("9223372036854775808")
        .run();
    assert!(
        out.status.success(),
        "inspect --blocks with a huge limit must succeed; stderr:\n{}",
        out.stderr_str(),
    );
    assert!(
        !out.stdout_str().contains("blocks omitted"),
        "a limit past the block count must not truncate; stdout:\n{}",
        out.stdout_str(),
    );
}

/// SIGINT and SIGTERM at the last checkpoint of `inspect --show` leave stdout
/// empty: the element that has been found is printed only once the run can no
/// longer be cancelled.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn an_interrupted_show_prints_no_element() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    // Node 1 is in the first data blob, so the search ends before the walk has a
    // second one to read ahead, and every run passes the same checkpoints.
    crate::common::write_base_pbf(&input);
    let scratch = pbfhogg_test_scratch::scratch();
    let show = || {
        CliInvoker::new(&scratch)
            .arg("inspect")
            .arg(input.as_os_str())
            .arg("--show")
            .arg("n1")
    };
    let count_file = dir.path().join("count");
    let out = show().cancel_count(&count_file).run();
    assert_eq!(code(&out), EXIT_SUCCESS, "{}", out.stderr_str());
    assert!(out.stdout_str().starts_with("node/1\n"));
    let last: u64 = std::fs::read_to_string(&count_file)
        .expect("the count")
        .trim()
        .parse()
        .expect("a number");
    let checkpoint = std::num::NonZeroU64::new(last).expect("a checkpoint");
    for (signal, expected) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let mut child = show().cancel_pause(checkpoint, false).spawn();
        child
            .wait_announcement(&crate::invoker::Announcement::Paused(last))
            .expect("the last checkpoint is reached");
        child.signal(signal);
        let out = child.wait();
        assert_eq!(out.status.code(), Some(expected), "{}", out.stderr_str());
        assert!(out.stdout_str().is_empty(), "{}", out.stdout_str());
    }
}
