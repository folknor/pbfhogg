//! pbfhogg's integration tests, as one test binary.
//!
//! One binary rather than one per file: every harness links the whole
//! library again, each check sweep links every harness, and a focused
//! `brokkr test NAME` lists every harness one at a time to find one test.
//! `crates/lib/Cargo.toml` sets `autotests = false`, so a file in `crates/lib/tests/`
//! that is not declared here (or as its own `[[test]]` target) is never
//! compiled; the test-module audit in `crates/source-policy` reports such a
//! file.
//!
//! Nothing here drives the `pbfhogg` binary: those tests are the CLI
//! package's (`crates/cli/tests/all.rs`), where cargo builds the binary with the
//! test build's features and hands its path.
//!
//! A test's full libtest name is now `<file module>::<path inside the file>`
//! (`host_contract::direct_read::...`). The tier submodules (`tier2`,
//! `tier3`, `serial`) keep matching brokkr's substring filters because
//! the module prefix only prepends.
//!
//! Every module here shares one process with every other, concurrently. The
//! process-wide state they share: `RLIMIT_NOFILE`, raised to the hard
//! limit once before `main` by `process_setup`, and the real descriptors
//! every test holds, of which only descriptor-heavy scenarios' are gated
//! (`common::fd_gate`); and the global rayon pool, which
//! a test reaches only by choosing `Executor::Ambient` (`common::test_host()`
//! gives each host a pool of its own). A test that needs
//! any of this state to itself gets its own `[[test]]` target in
//! `Cargo.toml` with the reason beside it.
//!
//! Fault tests live here too: the library's fault hooks
//! (`pbfhogg::test_hooks`) ride the token each run is handed, so an armed
//! fault reaches only the run that armed it. They exist only under the
//! compiler cfg `pbfhogg_test_hooks`.

// `allow-expect-in-tests` (clippy.toml) exempts only `#[test]` functions and
// `#[cfg(test)]` modules, not the helpers of an integration-test crate, which
// is test code throughout.
#![allow(
    clippy::expect_used,
    reason = "an integration-test crate; a failed expect is a test failure"
)]

mod common;
// Shared helpers kept out of `common/mod.rs`, which pbfhogg-cli also mounts
// and which must not grow its users' dependencies. Each is declared once
// here, so its code and unit tests exist once in this binary; the harness
// package mounts `fifo_capture` by path on its own.
// Its users: `host_contract`, and `seal` in hook builds.
#[cfg(all(feature = "transform", any(feature = "changes", pbfhogg_test_hooks)))]
#[path = "common/fifo_capture.rs"]
mod fifo_capture;
#[cfg(pbfhogg_test_hooks)]
#[path = "common/pinned_cell.rs"]
mod pinned_cell;
#[cfg(pbfhogg_test_hooks)]
#[path = "common/reopen_cell.rs"]
mod reopen_cell;

// A module is gated on the features its tests drive, never on `commands`, so
// that the sweep building one feature alone runs that feature's tests. A
// module that compares commands of several groups needs them all; one that
// tests the core beside a few commands is mounted always and gates those items
// itself. `cancel` is the exception: it is the inventory of every operation. The
// `features` rule in `crates/source-policy` refuses any other gate on
// `commands`; that a gate names no feature too many is for review.
#[cfg(feature = "commands")]
mod cancel;
#[cfg(feature = "inspect")]
mod check;
#[cfg(feature = "inspect")]
mod check_locations;
#[cfg(feature = "subset")]
mod extract_validation;
#[cfg(feature = "geocode-builder")]
mod geocode_index;
#[cfg(feature = "geocode-reader")]
mod geocode_reader;
#[cfg(feature = "geojson")]
mod geojson;
#[cfg(feature = "inspect")]
mod inspect;

#[cfg(feature = "changes")]
mod apply_changes_create_runs;
#[cfg(feature = "changes")]
mod apply_changes_overflow;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod capabilities;
#[cfg(feature = "changes")]
mod changes;
mod corrupt_input;
#[cfg(feature = "transform")]
mod degrade;
#[cfg(feature = "inspect")]
mod digest_input;
mod edge_cases;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_altw_input;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_altw_stage3;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_altw_stage4;
#[cfg(feature = "changes")]
mod fault_apply_changes;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_cat_input;
#[cfg(all(pbfhogg_test_hooks, feature = "inspect"))]
mod fault_check_ids_input;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_degrade_input;
#[cfg(all(pbfhogg_test_hooks, feature = "changes"))]
mod fault_derive_input;
#[cfg(all(pbfhogg_test_hooks, feature = "changes"))]
mod fault_derive_parallel;
#[cfg(all(pbfhogg_test_hooks, feature = "changes"))]
mod fault_diff_input;
#[cfg(all(pbfhogg_test_hooks, feature = "changes"))]
mod fault_diff_parallel;
#[cfg(all(pbfhogg_test_hooks, feature = "inspect"))]
mod fault_digest_input;
#[cfg(all(pbfhogg_test_hooks, feature = "subset"))]
mod fault_extract_grid;
#[cfg(all(pbfhogg_test_hooks, feature = "subset"))]
mod fault_extract_input;
#[cfg(all(pbfhogg_test_hooks, feature = "geocode-builder"))]
mod fault_geocode_input;
#[cfg(all(pbfhogg_test_hooks, feature = "geocode-builder"))]
mod fault_geocode_pass3;
#[cfg(all(pbfhogg_test_hooks, feature = "geocode-builder"))]
mod fault_geocode_smoke;
#[cfg(all(pbfhogg_test_hooks, feature = "subset"))]
mod fault_getid_input;
#[cfg(all(pbfhogg_test_hooks, feature = "subset"))]
mod fault_getparents_input;
#[cfg(all(pbfhogg_test_hooks, feature = "inspect", feature = "geojson"))]
mod fault_inspect_input;
#[cfg(pbfhogg_test_hooks)]
mod fault_library_pools;
#[cfg(all(pbfhogg_test_hooks, feature = "changes"))]
mod fault_parallel_writer;
#[cfg(pbfhogg_test_hooks)]
mod fault_pipelined_writer;
#[cfg(pbfhogg_test_hooks)]
mod fault_read_pipeline;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_renumber_input;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_repack_input;
#[cfg(all(pbfhogg_test_hooks, feature = "transform"))]
mod fault_sort_input;
#[cfg(all(pbfhogg_test_hooks, feature = "inspect"))]
mod fault_tags_count_input;
#[cfg(all(pbfhogg_test_hooks, feature = "subset"))]
mod fault_tags_filter_input;
#[cfg(all(pbfhogg_test_hooks, feature = "subset"))]
mod fault_time_filter_input;
#[cfg(all(pbfhogg_test_hooks, feature = "linux-io-uring"))]
mod fault_uring_writer;
#[cfg(all(
    pbfhogg_test_hooks,
    feature = "subset",
    feature = "transform",
    feature = "inspect"
))]
mod fault_worker_defect;
#[cfg(feature = "transform")]
mod fd_pool;
mod fixture_helpers;
#[cfg(feature = "subset")]
mod getid;
#[cfg(feature = "subset")]
mod getparents;
#[cfg(all(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "inspect",
    feature = "geojson"
))]
mod header_requirements;
mod host_methods;
#[cfg(feature = "transform")]
mod merge_pbf;
#[cfg(all(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "inspect"
))]
mod non_indexed_parity;
mod oracle_model;
#[cfg(feature = "changes")]
mod osc_parser_parity;
#[cfg(feature = "osc")]
mod osc_reader;
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
mod output_backend;
#[cfg(feature = "subset")]
mod oversize_location;
#[cfg(target_os = "linux")]
mod process_setup;
mod proptests;
mod publication;
mod read_paths;
#[cfg(feature = "transform")]
mod renumber_external;
#[cfg(any(feature = "subset", feature = "transform"))]
mod reread_errors;
mod roundtrip;
#[cfg(all(feature = "changes", feature = "subset", feature = "transform"))]
mod roundtrip_invariants;
#[cfg(all(pbfhogg_test_hooks, unix, feature = "transform"))]
mod seal;
#[cfg(feature = "inspect")]
mod tags_count;
#[cfg(feature = "changes")]
mod tags_filter_osc;
#[cfg(feature = "subset")]
mod time_filter;
#[cfg(feature = "transform")]
mod transform;

#[cfg(all(feature = "changes", feature = "transform"))]
mod host_contract;
