//! Sizes and bounds of the verifier, with why each has its value.

use std::time::Duration;

/// Bytes of a child's stderr kept for the report. A child that writes more
/// is a capture failure, never a silently cut report.
pub(crate) const STDERR_LIMIT: usize = 1 << 20;

/// Read buffer for draining a child's stderr pipe.
pub(crate) const DRAIN_BUFFER: usize = 64 * 1024;

/// A best-effort larger pipe between osmium's OPL writer and the summary
/// scanner. Both can stay busy across a buffer refill on Linux hosts
/// that grant this capacity.
pub(crate) const STDOUT_PIPE_CAPACITY: i32 = 1 << 20;

/// How long killing and reaping a process tree may take before the verifier
/// gives up on establishing quiescence. Generous: a killed process only has
/// to be torn down by the kernel.
pub(crate) const SETTLE_DEADLINE: Duration = Duration::from_secs(30);

/// The longest single poll sleep while settling; readiness wakes it sooner.
pub(crate) const SETTLE_POLL: Duration = Duration::from_millis(50);

/// The longest poll sleep while a launch group of more than one member
/// runs: each wakeup scans for an adopted descendant, which aborts the
/// group. Adoption raises no descriptor, so only this bound finds one while
/// a long sibling still runs. A lone launch sleeps without a bound.
pub(crate) const GROUP_ADOPTION_POLL: Duration = Duration::from_millis(100);

/// The most pbfhogg runs a check starts as one launch group
/// (`Harness::pbfhogg_group`). Bounded by memory, not cores: every member
/// is a whole pbfhogg command with its own peak on the largest dataset
/// verified, and the members' peaks add. Four is the largest group a
/// converted check needs (diff's four indexed-side runs).
pub(crate) const PBFHOGG_GROUP: usize = 4;

/// Lines and bytes per line a listing preview replays into check detail.
pub(crate) const PREVIEW_LINES: usize = 50;
pub(crate) const PREVIEW_LINE_BYTES: usize = 240;

/// Read buffer for hashing the executable under test.
pub(crate) const DIGEST_BUFFER: usize = 1 << 20;

/// Read buffer for every sequential scan of an OPL file (a decoding, an
/// expected file, a listing): a full decoding is as large as its input, and
/// the default 8 KiB would cost one `read` per 8 KiB of it.
pub(crate) const OPL_READ_BUFFER: usize = 1 << 20;

/// Fail-stop bound for lifecycle tests, below brokkr's per-test watchdog.
#[cfg(test)]
#[allow(
    dead_code,
    reason = "used by the separately compiled lifecycle integration test"
)]
pub(crate) const TEST_HANG_BOUND: Duration = Duration::from_secs(15);
/// Allow the watchdog to report before aborting a stuck test.
#[cfg(test)]
#[allow(
    dead_code,
    reason = "used by the separately compiled lifecycle integration test"
)]
pub(crate) const TEST_REPORT_GRACE: Duration = Duration::from_millis(100);

/// Keep up to 20 GiB of completed reference artifacts by default.
pub(crate) const REFERENCE_BUDGET: u64 = 20 * 1024 * 1024 * 1024;

/// Decoding summaries the reference cache keeps, newest first. Each is a
/// few hundred bytes; a full verify publishes some dozens per dataset, so
/// this holds many commits' worth of every configured dataset.
pub(crate) const SUMMARY_RETAIN: usize = 4096;

/// Idle OPL decodings a run retains for reuse, in bytes, after each
/// release (`opl_compare::Decodings`). Sized to hold a few denmark-scale
/// decodings, so an input compared again and again is decoded once, while a
/// germany-scale decoding, whose estimate alone exceeds it, sheds every idle
/// one before it is made: retaining germany decodings once filled scratch.
pub(crate) const DECODING_BUDGET: u64 = 16 * 1024 * 1024 * 1024;

/// OPL bytes estimated per input byte before a decode, to make room ahead
/// of it. An eviction hint only: actual sizes are accounted once written.
/// With metadata, OPL text runs to roughly ten to twenty times its PBF.
pub(crate) const OPL_EXPANSION: u64 = 16;

/// Records buffered by the bounded external sorter before spilling.
pub(crate) const SORT_CHUNK: usize = 1 << 20;
/// Maximum run files opened by one merge pass.
pub(crate) const SORT_FAN_IN: usize = 32;
/// Smallest distinct IDs shown per element-difference class and kind.
pub(crate) const MAX_REPORTED_IDS: usize = 10;

/// Streaming XML chunks, large enough to amortize reads without retaining a document.
pub(crate) const OSC_READ_BUFFER: usize = 16 * 1024;
/// Unicode characters retained when showing a change-listing mismatch.
pub(crate) const CHANGE_PREVIEW_CHARS: usize = 400;

/// IDs per kind the field-policies slice takes from each kind's first data
/// blob: enough for a tagged object, a way and a relation with members to be
/// among them on real data, few enough that the slice stays small.
pub(crate) const FIELD_POLICY_IDS: usize = 64;

/// Adjacent strips in the multi-extract check, matching the legacy verifier.
pub(crate) const MULTI_EXTRACT_REGIONS: usize = 5;

/// Maximum detailed text-diff mismatches retained before counting only.
pub(crate) const DIFF_SHOWN_MISMATCHES: usize = 20;

/// Geocode check: the fine and coarse search radii (meters) the index is
/// built with, passed explicitly so the model does not depend on the CLI's
/// defaults. Both are exact in `f32`, as the index header stores them.
pub(crate) const GEOCODE_FINE_RADIUS_M: f64 = 75.0;
pub(crate) const GEOCODE_COARSE_RADIUS_M: f64 = 1000.0;
/// Geocode check: queries drawn uniformly over the data's extent.
pub(crate) const GEOCODE_UNIFORM_QUERIES: usize = 1000;
/// Geocode check: witness queries kept per class and distance category
/// (within the fine radius, beyond it but within the coarse one, beyond both).
pub(crate) const GEOCODE_WITNESS_QUOTA: usize = 150;
/// Geocode check: candidate witness points drawn before the quotas are given up.
pub(crate) const GEOCODE_WITNESS_ATTEMPTS: usize = 40_000;
/// Geocode check: farthest a witness point is placed from its anchor (meters).
pub(crate) const GEOCODE_WITNESS_REACH_M: f64 = 1300.0;
/// Geocode check: distance agreement (meters) between the model and the
/// reader, and the band within which two candidates tie or a nearest
/// candidate sits on the coarse radius (and is not judged).
pub(crate) const GEOCODE_DISTANCE_TOLERANCE_M: f64 = 1e-4;
/// Geocode check: the model's grid cell, in decimicrodegrees.
pub(crate) const GEOCODE_GRID_E7: i32 = 100_000;
/// Geocode check: the seed of the query draw, fixed so a run is replayable.
pub(crate) const GEOCODE_SEED: u64 = 0x6765_6f63_6f64_6531;
/// Geocode check: the non-zero `--admin-tolerance` (meters) of the main
/// build, passed explicitly; a second build runs at 0. The model leaves a
/// query within this (plus 1 percent and 1 m) of a boundary unjudged.
pub(crate) const GEOCODE_ADMIN_TOLERANCE_M: f64 = 20.0;
/// Geocode check: the band (meters) round a boundary left unjudged at
/// `--admin-tolerance 0`, for the float crossing tests alone.
pub(crate) const GEOCODE_ADMIN_EXACT_BAND_M: f64 = 1e-3;
/// Geocode check: admin witness queries drawn near boundary vertices.
pub(crate) const GEOCODE_ADMIN_WITNESSES: usize = 600;
/// Geocode check: farthest an admin witness is placed from its vertex (meters).
pub(crate) const GEOCODE_ADMIN_WITNESS_REACH_M: f64 = 300.0;
/// Geocode check: same-level overlap witnesses kept, each a point the model
/// finds inside two areas of one level with one certified larger.
pub(crate) const GEOCODE_OVERLAP_WITNESSES: usize = 300;
/// Geocode check: candidate overlap witness points tried before giving up.
/// Each costs one admin expectation, a scan of every polygon's box.
pub(crate) const GEOCODE_OVERLAP_ATTEMPTS: usize = 6000;
/// Geocode check: seam witnesses kept, each a query across the antimeridian
/// from an address, street or interpolation node within the coarse radius
/// of it, kept only where every candidate the model permits in some class
/// is reached across the antimeridian. Real data is split at the meridian
/// by OSM convention, so without these the draw lands no such query.
pub(crate) const GEOCODE_SEAM_WITNESSES: usize = 150;
/// Geocode check: candidate seam witness points tried before giving up.
pub(crate) const GEOCODE_SEAM_ATTEMPTS: usize = 6000;
/// Geocode check: the seed of the seam witness draw, its own stream so its
/// budget never moves the queries drawn before it.
pub(crate) const GEOCODE_SEAM_SEED: u64 = 0x7365_616d_7769_746e;
/// Geocode check: total length (radians) under which the reader leaves an
/// interpolation range unusable, mirrored so the model expects no answer
/// from one (pbfhogg's `INTERP_MIN_TOTAL_LEN`; the verifier links no
/// pbfhogg code, so the value is restated here).
pub(crate) const GEOCODE_INTERP_MIN_TOTAL_LEN: f64 = 1e-15;

/// Independent frame decoders. One blob per worker bounds in-flight
/// buffers while letting zlib work overlap positional reads.
pub(crate) const FRAME_DECODE_WORKERS: usize = 4;
