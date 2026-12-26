//! Checks of a PBF: its IDs ([`verify_ids`]), its references ([`refs`]), both
//! over one read ([`pair`]), its blob indexes ([`index`]) and the locations its
//! ways carry ([`locations`]). `crate::inspect` is their public path.
//!
//! The command line runs the first two by default. The other two are opt-in
//! there, because each decompresses the whole file, and because the last
//! applies only to a file with locations on its ways.

pub(crate) mod index;
pub(crate) mod locations;
pub(crate) mod pair;
pub(crate) mod refs;
pub(crate) mod verify_ids;

use crate::ByteOffset;

/// How a check ended, when it did not fail with an error.
///
/// A check that returns `Ok` has an answer, and the answer can be that the file
/// is wrong. [`passed`](CheckOutcome::passed) tells.
// `--refs`, `--ids` and `--locations` route blobs by their claimed kind, so
// a contradiction invalidates the partition every later finding would be
// computed from: a stopped check carries the reason and nothing else, no
// counts and no earlier findings, which may already be false (a node hidden
// in a blob claiming relations makes a way's reference to it look missing
// before the relation phase finds the lie). The file fails the check (exit
// 1): a false claim is a definite answer to "is this file right?", the one
// `check --index` gives for the same file.
//
// A partially indexed file stops these checks too, rather than being
// refused as other command inputs refuse it: their walks still compute
// nothing over the mixture (the command input contract, ruled 2026-10-26,
// stands), but `check` answers "is this file right?", and a file the
// commands refuse is a definite negative answer. It is a policy verdict,
// not a proof that a claim is false: even a blob no index can describe
// (empty, or mixed kinds) must not lack indexdata among indexed ones.
// `check --index` reports that mixture as a coverage violation.
// Stopping instead of refusing is what lets
// the other selected checks, `--index` included, still run and report.
#[must_use = "a file that fails a check is not an error"]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome<R> {
    /// The check was made to its end. The report has what it found, faults
    /// included.
    Complete(R),
    /// The check stopped at a blob, because what it would have found from there
    /// on could be false. The file did not pass, and there is no report: what
    /// had been found until then could be false too.
    Stopped(StoppedCheck),
}

impl<R> CheckOutcome<R> {
    /// The report, or `None` if the check stopped.
    #[must_use]
    pub fn report(&self) -> Option<&R> {
        match self {
            Self::Complete(report) => Some(report),
            Self::Stopped(_) => None,
        }
    }

    /// The report by value, or `None` if the check stopped.
    #[must_use]
    pub fn into_report(self) -> Option<R> {
        match self {
            Self::Complete(report) => Some(report),
            Self::Stopped(_) => None,
        }
    }

    /// `result` as an outcome: an error carrying a decoded kind
    /// contradiction, or the partial-index refusal, becomes
    /// [`CheckOutcome::Stopped`]; every other error stays an error.
    pub(crate) fn stop_on_finding(result: crate::Result<R>) -> crate::Result<Self> {
        match result {
            Ok(report) => Ok(Self::Complete(report)),
            Err(error) => match StoppedCheck::from_error(&error) {
                Some(stopped) => Ok(Self::Stopped(stopped)),
                None => Err(error),
            },
        }
    }
}

/// Why a check stopped.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// A blob holds another kind of element than its indexdata claims.
    KindContradiction(crate::KindContradiction),
    /// Some of the blobs have indexdata that can be read, and this one has
    /// none. That is no proof of a false claim, but most operations of pbfhogg
    /// refuse such a file.
    PartiallyIndexed,
}

/// Where a check stopped, and why.
///
/// As text it is one sentence, such as `blob 7 at byte offset 1234 claims way
/// elements but holds node elements; its claimed-kind partition is invalid`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedCheck {
    /// What stopped it.
    pub reason: StopReason,
    /// Which blob of the file it is about, where known. The header is blob 0.
    ///
    /// With [`PartiallyIndexed`](StopReason::PartiallyIndexed), it is the first
    /// one without indexdata that can be read. With several false claims in a
    /// file, which one is named can differ from run to run.
    pub blob: Option<u64>,
    /// Where the blob starts in the file, where known.
    pub offset: Option<ByteOffset>,
}

impl std::fmt::Display for StoppedCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("blob")?;
        if let Some(blob) = self.blob {
            write!(f, " {blob}")?;
        }
        if let Some(ByteOffset(offset)) = self.offset {
            write!(f, " at byte offset {offset}")?;
        }
        match self.reason {
            StopReason::KindContradiction(contradiction) => write!(
                f,
                " claims {} elements but holds {} elements; its claimed-kind partition is \
                 invalid",
                contradiction.claimed, contradiction.found
            ),
            StopReason::PartiallyIndexed => write!(
                f,
                " has no readable indexdata, but other data blobs do; the file is partially \
                 indexed, which this check does not accept"
            ),
        }
    }
}

impl StoppedCheck {
    fn from_error(error: &crate::Error) -> Option<Self> {
        let reason = match (error.kind_contradiction(), error.kind()) {
            (Some(contradiction), _) => StopReason::KindContradiction(contradiction),
            (None, crate::ErrorKind::MissingIndexdata { partial: true, .. }) => {
                StopReason::PartiallyIndexed
            }
            _ => return None,
        };
        Some(Self {
            reason,
            blob: error.blob_index(),
            offset: error.byte_offset(),
        })
    }

    /// The JSON form a stopped check reports in place of its report: the
    /// reason under `kind_contradiction` or `partially_indexed`.
    #[doc(hidden)]
    pub fn to_json_value(&self, file_name: &str) -> serde_json::Value {
        let offset = self.offset.map(|offset| offset.0);
        match self.reason {
            StopReason::KindContradiction(contradiction) => serde_json::json!({
                "file": file_name,
                "complete": false,
                "passed": false,
                "kind_contradiction": {
                    "claimed": contradiction.claimed.as_str(),
                    "found": contradiction.found.as_str(),
                    "blob": self.blob,
                    "offset": offset,
                },
            }),
            StopReason::PartiallyIndexed => serde_json::json!({
                "file": file_name,
                "complete": false,
                "passed": false,
                "partially_indexed": {
                    "blob": self.blob,
                    "offset": offset,
                },
            }),
        }
    }
}

/// Whether a list of `len` details takes one more under `limit`, `None` being
/// no limit.
pub(super) fn has_room(len: usize, limit: Option<usize>) -> bool {
    limit.is_none_or(|limit| len < limit)
}

/// How a check that can be told to distrust indexdata treats the claims.
pub(super) fn kind_claims(distrust: bool) -> crate::scan::classify::KindClaims {
    if distrust {
        crate::scan::classify::KindClaims::Ignored
    } else {
        crate::scan::classify::KindClaims::Refuse
    }
}

// ---------------------------------------------------------------------------
// ID-space allocation floors
// ---------------------------------------------------------------------------
//
// Both check modes populate an `IdSet` whose atomic coverage cannot grow once
// the parallel phase starts, so its reservation has to be chosen up front.
// These are *floors*, not ceilings: the reservation is the larger of the
// file-size bound and the kind's floor, so it tracks the file while keeping
// the live-OSM range for small files.

use crate::tunables::CHECK_IDS_PER_BYTE;

/// Choose the `IdSet::pre_allocate` argument for one element kind's set,
/// from the size of the input file alone: no claimed `max_id` sizes a
/// check set, so a set can be reserved before the header walk that would
/// supply one has finished, and the reference check and the default pair
/// read their node blobs on the walk's stream.
///
/// `pre_allocate` below the direct directory's last ID only reserves vacant
/// directory cells; a 4 MiB chunk materialises when a decoded ID first
/// lands in it. So the reservation's cost is the cells, and what an honest
/// claim used to bound is only how many cells are reserved: every ID the
/// claim covered materialised its chunk then as now. The bound is
/// `IdSet::lazy_file_bound` (`file_len * CHECK_IDS_PER_BYTE`, capped at
/// the direct directory, so no input can make it allocate overflow-map
/// chunks eagerly), floored at the kind's live-OSM range: an extract keeps
/// global IDs, and renumber measured a country extract's highest node ID
/// at well over 8 per input byte, so the floor is what covers an honest
/// extract's IDs. A decoded ID the reservation covers materialises a dense
/// chunk, so per set the bitmaps stay within the larger of the floor's
/// range and `CHECK_IDS_PER_BYTE / 8` times the input's size, plus one
/// chunk of rounding; up to three sets coexist.
///
/// This is an allocation bound, not an input validity bound. Every caller
/// inserts observed IDs refused by atomic setters (above the bound, or
/// negative, which no pre-allocation covers) into a side set from the
/// phase's serial merge (`IdSet::insert`, or `insert_if_new`), and merges
/// it in after workers join. Unverified indexdata allocates nothing.
pub(super) fn id_alloc_bound(floor: i64, file_len: u64) -> i64 {
    crate::idset::IdSet::lazy_file_bound(file_len, CHECK_IDS_PER_BYTE).max(floor)
}

/// Insert the IDs one blob found outside its phase's pre-allocation (above
/// it, or negative) into `overflow`, a set the phase's workers never see, which the caller
/// merges into the phase's own set once the workers join.
///
/// Called from the phase's merge, which runs serially on the consumer thread,
/// so overflow costs set memory - bounded by the distinct IDs, one bit each
/// in a populated chunk - instead of 8 bytes per element retained until the
/// phase ends. A compressible file can carry billions of elements above the
/// allocation; collecting them in a `Vec` first cost tens of GB. The
/// pre-allocation is contiguous bit-array chunks, so every ID here lands in a
/// chunk the phase's set lacks and the merge moves chunks without copying.
/// Test builds count the IDs on the run's token.
pub(super) fn insert_overflow_ids(
    overflow: &mut crate::idset::IdSet,
    ids: Vec<i64>,
    host: &crate::host::Entered<'_>,
) {
    #[cfg(pbfhogg_test_hooks)]
    host.invocation
        .faults()
        .check_overflow_ids
        .fetch_add(ids.len() as u64, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(pbfhogg_test_hooks))]
    let _ = host;
    for id in ids {
        overflow.insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::id_alloc_bound;
    use crate::tunables::{NODE_ID_FLOOR, RELATION_ID_FLOOR, WAY_ID_FLOOR};

    #[test]
    fn a_small_file_gets_the_floor() {
        // Whatever its blobs claim, a 4 KB file reserves the kind's live-OSM
        // range and no more, so an honest extract's global IDs stay covered.
        assert_eq!(id_alloc_bound(NODE_ID_FLOOR, 4096), NODE_ID_FLOOR);
        assert_eq!(id_alloc_bound(WAY_ID_FLOOR, 4096), WAY_ID_FLOOR);
        assert_eq!(id_alloc_bound(RELATION_ID_FLOOR, 4096), RELATION_ID_FLOOR);
    }

    #[test]
    fn the_ceiling_scales_with_the_file_rather_than_being_fixed() {
        // Two file sizes: the larger file earns a larger reservation. This
        // is what distinguishes the policy from a constant, and it fails if
        // the ceiling stops depending on the file's size.
        assert_eq!(id_alloc_bound(0, 1_000_000), 8_000_000);
        assert_eq!(id_alloc_bound(0, 1_000_000_000), 8_000_000_000);
        // A planet-sized file reserves past every floor.
        let planet_bytes = 80_u64 * 1024 * 1024 * 1024;
        assert!(id_alloc_bound(NODE_ID_FLOOR, planet_bytes) > 600_000_000_000);
    }

    #[test]
    fn no_file_size_reaches_past_the_direct_directory() {
        // Past the direct directory a reservation would build every
        // overflow-map chunk eagerly; an absurd size stops at its edge.
        let edge = id_alloc_bound(0, u64::MAX);
        assert_eq!(edge, (1_i64 << 43) - 1);
        assert_eq!(id_alloc_bound(NODE_ID_FLOOR, u64::MAX), edge);
    }
}
