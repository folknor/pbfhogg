//! The lifecycle's signal mask and subreaper belong to a fresh process per case.
#![allow(clippy::unwrap_used)]
// Mount the worker just as the library verifier does, so the test-module
// audit includes its source graph. Its main is invoked only as a binary.
mod worker;
use worker::{
    argv, checks, counts, diff_summary, error, extract_config, fake_pbf, harness, opl_compare, osc,
    output, pbf_frames, process, producer, reference, reference_cache, run, stream, test_support,
    tunables, verify_change_listing, verify_diff_detail, verify_diff_opl, verify_element_diff,
    verify_extract_simple, verify_extsort, verify_fileinfo, verify_getid_refs, verify_input_order,
    verify_opl, verify_polygon, verify_reencode, verify_signs,
};

const EXE: &str = env!("CARGO_BIN_EXE_pbfhogg-verify-test-worker");

#[test]
fn verifier_snapshots_peer_launch_plan() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "verifier peer launcher snapshot",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("peer-snapshot", scratch.path());
}

#[test]
fn verifier_lifecycle() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "verifier process lifecycle",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    for role in [
        "cache",
        "orphan",
        "chain",
        "interrupt",
        "overflow",
        "armed",
        "wrong-parent",
        "parent-death",
        "group=rendezvous-write,rendezvous-read",
        "group=orphan,parked",
        "group=overflow,parked",
        "stream=stdout-and-exit",
        "stream=stdout-orphan",
        "stream=interrupt",
        "stream=overflow",
    ] {
        let dir = scratch.cell();
        run_worker(role, &dir);
    }
}

fn run_worker(role: &str, dir: &std::path::Path) -> std::process::Output {
    let mut cmd = std::process::Command::new(EXE);
    cmd.env_clear()
        .arg("driver")
        .arg(role)
        .arg(dir)
        .current_dir(dir);
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{role}: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn verifier_shared_readers() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "referenced-object verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("refs", scratch.path());
}

#[test]
fn verifier_read_checks() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "read verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("read", scratch.path());
}

#[test]
fn verifier_cat_dedupe() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "cat --dedupe verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("dedupe", scratch.path());
}

#[test]
fn verifier_getid_removeid() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "getid-removeid verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("getid", scratch.path());
}

#[test]
fn verifier_geocode_check() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "geocode verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("geocode", scratch.path());
}

#[test]
fn verifier_inspect_tags_check() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "inspect-tags verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("inspect-tags", scratch.path());
}

#[test]
fn verifier_getparents_check() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "getparents verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("getparents", scratch.path());
}

#[test]
fn verifier_extract_checks() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "extract verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("extract", scratch.path());
}

#[test]
fn verifier_repeated_id_extract_routes() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "repeated-ID extract verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("history", scratch.path());
}

#[test]
fn verifier_encoding_checks() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "encoding verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("encoding", scratch.path());
}

fn summary_worker(check: &str) -> String {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        &format!("{check} verifier summaries"),
    );
    let scratch = pbfhogg_test_scratch::scratch();
    let output = run_worker(&format!("summaries={check}"), scratch.path());
    String::from_utf8(output.stdout).unwrap()
}

fn phase<'a>(detail: &'a str, name: &str) -> &'a str {
    detail
        .split_once(&format!("=== summary fixture {name} ===\n"))
        .unwrap_or_else(|| panic!("missing {name}:\n{detail}"))
        .1
        .split("=== summary fixture ")
        .next()
        .unwrap()
}

#[test]
fn verifier_strict_summary_decisions() {
    let detail = summary_worker("sort");
    let cold = phase(&detail, "sort cold");
    let two = phase(&detail, "sort two hits");
    let one = phase(&detail, "sort one hit");
    let mismatch = phase(&detail, "sort mismatch");
    let equal = ": decided by equal decoding summaries";
    // Even the first sort has one summary by comparison time: it scans
    // the input to prove it can use it directly as the reference, so its
    // output is already a streamed one-hit side.
    assert!(
        cold.contains("opl order scan")
            && cold.contains("osmium cat streamed")
            && !cold.contains("opl summary scan"),
        "{cold}"
    );
    for pass in [cold, two, one] {
        assert!(
            pass.contains(equal) && !pass.contains("OPL merge "),
            "{pass}"
        );
    }
    assert!(
        !two.contains("osmium cat") && !two.contains("opl summary scan"),
        "{two}"
    );
    // The changed output is read once, as a stream, and leaves no OPL file:
    // nothing later in the check reads its records.
    assert!(
        !one.contains("opl summary scan") && !one.contains("reusing the run's OPL decoding"),
        "{one}"
    );
    let steps: Vec<&str> = one
        .lines()
        .find_map(|line| line.strip_prefix("sort: PASS ("))
        .unwrap_or_else(|| panic!("no result line:\n{one}"))
        .split([';', ','])
        .map(str::trim)
        .collect();
    let streamed = steps
        .iter()
        .find(|step| step.starts_with("osmium cat streamed "))
        .unwrap_or_else(|| panic!("the changed output was not streamed:\n{one}"));
    assert!(!streamed.contains("runs)"), "{one}");
    assert!(
        !steps.iter().any(|step| step.starts_with("osmium cat ")
            && !step.starts_with("osmium cat streamed ")
            && !step.starts_with("osmium cat cached ")),
        "the changed output was also decoded to a file:\n{one}"
    );
    // A streamed summary that does not decide is forgotten: the file-backed
    // scan and merge decode again and own the verdict and listing.
    assert!(
        mismatch.contains("osmium cat streamed")
            && mismatch.contains("opl summary scan")
            && mismatch.contains("OPL merge ")
            && mismatch.contains("same=3 first-only=0 second-only=0 differs=1")
            && mismatch.contains("diff: FAIL (differences found)")
            && !mismatch.contains(equal),
        "{mismatch}"
    );
}

#[test]
fn verifier_renumber_canonical_summaries() {
    let detail = summary_worker("renumber");
    let cold = phase(&detail, "renumber cold");
    let warm = phase(&detail, "renumber two hits");
    let one = phase(&detail, "renumber one hit");
    let seeded = phase(&detail, "renumber seeded hit");
    let mismatch = phase(&detail, "renumber mismatch");
    assert!(
        cold.contains("PASS (every difference is an orphan name"),
        "{cold}"
    );
    for pass in [warm, seeded] {
        assert!(
            pass.contains("PASS (decided by canonical readings)")
                && pass.contains("distinct orphans referenced: nodes 1, ways 0, relations 0")
                && !pass.contains("osmium cat")
                && !pass.contains("OPL merge "),
            "{pass}"
        );
    }
    let cat = one
        .lines()
        .find(|line| line.starts_with("renumber: PASS ("))
        .and_then(|result| result.split(", ").find(|step| step.contains("osmium cat")))
        .unwrap_or_else(|| panic!("the changed output was not decoded:\n{one}"));
    assert!(
        !cat.contains("runs)")
            && one.contains("matched a fresh reading to a stored reading")
            && one.contains("opl canonical scan")
            && !one.contains("OPL merge "),
        "{one}"
    );
    assert!(
        mismatch.contains("opl canonical scan")
            && mismatch.contains("OPL merge ")
            && mismatch.contains("renumber: node 1 differs")
            && !mismatch.contains("PASS (decided by canonical readings)"),
        "{mismatch}"
    );
}

fn predicted(detail: &str, stem: &str) -> bool {
    detail.contains(&format!(
        "/{stem}.diff.opl: decided by the predicted stream's digest"
    ))
}

#[test]
fn verifier_encoding_summary_predictions() {
    let detail = summary_worker("encoding");
    let cold = phase(&detail, "repack cold");
    assert!(
        cold.contains("/default-cap.diff.opl: decided by the fresh streamed decoding summary")
            && !cold.contains("OPL merge "),
        "{cold}"
    );
    let repack = phase(&detail, "repack predicted");
    for stem in ["default-cap", "cap-3000", "cap-64000", "unindexed---force"] {
        assert!(predicted(repack, stem), "{stem}:\n{repack}");
    }
    let cold = phase(&detail, "degrade cold");
    assert!(
        cold.contains("osmium cat streamed")
            && cold.contains("/drop-a.diff.opl: same=3 first-only=1 second-only=0 differs=0")
            && cold.contains("/unsort-intra.diff.opl: same=3 first-only=1 second-only=1 differs=0")
            && !cold.contains("opl merge"),
        "{cold}"
    );
    let degrade = phase(&detail, "degrade predicted");
    for stem in [
        "strip-locations",
        "drop-a",
        "drop-b",
        "unsort",
        "unsort-intra",
    ] {
        assert!(predicted(degrade, stem), "{stem}:\n{degrade}");
    }

    for warm in [repack, degrade] {
        assert!(
            !warm.contains("OPL merge ") && !warm.contains("opl merge"),
            "{warm}"
        );
    }

    let mismatch = phase(&detail, "degrade stored mismatch");
    assert!(
        predicted(mismatch, "drop-a") && !predicted(mismatch, "unsort-intra"),
        "{mismatch}"
    );
    let (_, fallback) = mismatch
        .split_once("/unsort-intra.diff.opl: predicted stream differs from the output's stored decoding summary")
        .unwrap_or_else(|| panic!("missing stored prediction rejection:\n{mismatch}"));
    assert!(
        fallback.contains("OPL merge ")
            && fallback
                .contains("/unsort-intra.diff.opl: same=4 first-only=0 second-only=0 differs=0")
            && fallback
                .contains("degrade --unsort-intra: the comparison finds 0 and 0 out of place")
            && fallback.contains("degrade: FAIL"),
        "{fallback}"
    );
    assert!(fallback.contains("decoding kept:"), "{fallback}");
}

/// One apply fault in both location modes, in a child and a scratch of its
/// own under its own bound.
fn apply_fault(fault: &str) {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        &format!("apply verifier, fault {fault:?}"),
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker(&format!("apply={fault}"), scratch.path());
}

macro_rules! apply_tests {
    ($($test:ident $fault:literal $expected:literal,)*) => {
        $(
            #[test]
            fn $test() {
                apply_fault($fault);
            }
        )*
    };
}
worker::apply_fixture::apply_faults!(apply_tests);

#[test]
fn verifier_change_checks() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "OSC verifier",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("change", scratch.path());
}

#[test]
fn verifier_diff_family() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "diff verifier behaviour",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    run_worker("diff-family", scratch.path());
}

const VERIFIER: &str = env!("CARGO_BIN_EXE_pbfhogg-verify");

fn boundary_command(dir: &std::path::Path, mode: &str) -> std::process::Command {
    std::fs::create_dir_all(dir).unwrap();
    std::os::unix::fs::symlink(EXE, dir.join("osmium")).unwrap();
    // A valid header-only PBF: the sort check reads the input's header
    // before any tool runs, and the boundary tool keys on the marker.
    fake_pbf::write(&dir.join("input.pbf"), &[], mode);
    std::fs::write(
        dir.join("brokkr.toml"),
        "[host.fixture]\nscratch = 'scratch'\n",
    )
    .unwrap();
    let mut cmd = std::process::Command::new(VERIFIER);
    cmd.env_clear()
        .env("PATH", dir)
        .current_dir(dir)
        .arg("--host")
        .arg("fixture")
        .arg("--pbfhogg")
        .arg(EXE)
        .arg("sort")
        .arg("--input")
        .arg(dir.join("input.pbf"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd
}

#[test]
fn verifier_command_exit_boundaries() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        tunables::TEST_HANG_BOUND,
        tunables::TEST_REPORT_GRACE,
        "verifier command boundary",
    );
    let scratch = pbfhogg_test_scratch::scratch();
    let fail = scratch.cell().join("boundary-fixture");
    // The reference fails reading only the dataset input (as libosmium does
    // on zstd blobs): no pbfhogg byte was read, so a verifier error, never a
    // pbfhogg verdict.
    let output = boundary_command(&fail, "fail").output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("sort: ERROR") && stdout.contains("read no pbfhogg output"),
        "{output:?}"
    );
    let bad = scratch.cell().join("boundary-fixture");
    let mut cmd = boundary_command(&bad, "fail");
    std::fs::remove_file(bad.join("input.pbf")).unwrap();
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    // A history input is outside the sort check's domain: a verifier error,
    // raised before any tool runs, never a pbfhogg verdict.
    let history = scratch.cell().join("boundary-fixture");
    let mut cmd = boundary_command(&history, "fail");
    fake_pbf::write_with(
        &history.join("input.pbf"),
        &["HistoricalInformation"],
        &[],
        "fail",
    );
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("sort: ERROR") && stdout.contains("HistoricalInformation"),
        "{output:?}"
    );
    let stop = scratch.cell().join("boundary-fixture");
    let mut cmd = boundary_command(&stop, "interrupt");
    use std::os::unix::ffi::OsStrExt;
    let ready = stop.join("input.ready");
    let path = std::ffi::CString::new(ready.as_os_str().as_bytes()).unwrap();
    // SAFETY: path is NUL terminated; this private FIFO is owned by the test.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let child = cmd.spawn().unwrap();
    // wait-deliberate: FIFO open wakes on the child's writer; HangBound contains a regression.
    let _connection = std::fs::File::open(ready).unwrap();
    // SAFETY: child is live and owned here; SIGTERM is the signal brokkr kill forwards.
    assert_eq!(
        unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM) },
        0
    );
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("sort: INTERRUPTED"),
        "{output:?}"
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("all done"));
}
