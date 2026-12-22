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
//! fault reaches only the run that armed it. The `fault_*` modules exist only
//! under `test-hooks`.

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
#[cfg(any(feature = "commands", all(pbfhogg_test_hooks, unix, feature = "cat")))]
#[path = "common/fifo_capture.rs"]
mod fifo_capture;
#[cfg(pbfhogg_test_hooks)]
#[path = "common/pinned_cell.rs"]
mod pinned_cell;
#[cfg(pbfhogg_test_hooks)]
#[path = "common/reopen_cell.rs"]
mod reopen_cell;

// Match command tests to the features of the library under test.
#[cfg(feature = "commands")]
mod cancel;
#[cfg(feature = "commands")]
mod check;
#[cfg(feature = "commands")]
mod check_locations;
#[cfg(feature = "commands")]
mod extract_validation;
#[cfg(feature = "commands")]
mod geocode_index;
#[cfg(feature = "geocode-reader")]
mod geocode_reader;
#[cfg(feature = "commands")]
mod inspect;

#[cfg(feature = "commands")]
mod apply_changes_create_runs;
#[cfg(feature = "commands")]
mod apply_changes_overflow;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod capabilities;
mod corrupt_input;
#[cfg(feature = "commands")]
mod degrade;
#[cfg(feature = "commands")]
mod digest_input;
mod edge_cases;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_altw_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_altw_stage3;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_altw_stage4;
#[cfg(feature = "commands")]
mod fault_apply_changes;
#[cfg(all(pbfhogg_test_hooks, feature = "cat"))]
mod fault_cat_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_check_ids_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_degrade_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_derive_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_derive_parallel;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_diff_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_diff_parallel;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_digest_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_extract_grid;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_extract_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_geocode_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_geocode_pass3;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_geocode_smoke;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_getid_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_getparents_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_inspect_input;
#[cfg(pbfhogg_test_hooks)]
mod fault_library_pools;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_parallel_writer;
#[cfg(pbfhogg_test_hooks)]
mod fault_pipelined_writer;
#[cfg(pbfhogg_test_hooks)]
mod fault_read_pipeline;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_renumber_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_repack_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_sort_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_tags_count_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_tags_filter_input;
#[cfg(all(pbfhogg_test_hooks, feature = "commands"))]
mod fault_time_filter_input;
#[cfg(all(pbfhogg_test_hooks, feature = "linux-io-uring"))]
mod fault_uring_writer;
#[cfg(feature = "commands")]
mod fd_pool;
mod fixture_helpers;
#[cfg(feature = "commands")]
mod getid;
#[cfg(feature = "commands")]
mod getparents;
#[cfg(feature = "cat")]
mod merge_pbf;
#[cfg(feature = "commands")]
mod non_indexed_parity;
mod oracle_model;
#[cfg(feature = "commands")]
mod osc_parser_parity;
#[cfg(feature = "commands")]
mod oversize_location;
#[cfg(target_os = "linux")]
mod process_setup;
mod proptests;
mod publication;
mod read_paths;
#[cfg(feature = "commands")]
mod renumber_external;
mod roundtrip;
#[cfg(feature = "commands")]
mod roundtrip_invariants;
#[cfg(all(pbfhogg_test_hooks, unix, feature = "cat"))]
mod seal;
#[cfg(feature = "commands")]
mod tags_count;
#[cfg(feature = "commands")]
mod tags_filter_osc;
#[cfg(feature = "commands")]
mod time_filter;

#[cfg(feature = "commands")]
mod host_contract;
