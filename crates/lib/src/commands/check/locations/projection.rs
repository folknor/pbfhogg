//! The up-front pass's node projection: each node blob's records as the
//! store build needs them, `(ID, join word)` in record order, kept so the
//! build joins them without reading, inflating and decoding the blob again.
//!
//! IDs are zigzag varints of the wrapping difference from the previous
//! record's ID (from 0 at the start of each blob), which round-trips any
//! sequence of `i64`, sign changes and extremes included; on a sorted blob
//! most take one byte. Join words are what the record itself would join
//! ([`NodeWord`]), so a projected record and a replayed one reach the same
//! slot state, and invalid-record details still come from the up-front pass,
//! which sees the exact nanodegrees.
//!
//! Projections are best effort. A blob is projected only when its records
//! fit the per-worker scratch bound and its bytes fit the run's projection
//! credit; any other blob is replayed from the file as before. Which blobs
//! get credit depends on the order workers finish, which changes the cost
//! figures (`blob_decodes`) but not the answer, since the join is order
//! independent.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::store::NodeWord;
use crate::tunables::CHECK_LOCATIONS_PROJECTION_BLOB_RECORDS;

/// One node blob's records, in the order the up-front pass met them.
pub(super) struct Projection {
    ids: Box<[u8]>,
    words: Box<[NodeWord]>,
}

impl Projection {
    /// Bytes the projection holds, the figure charged to the credit.
    pub(super) fn bytes(&self) -> u64 {
        (self.ids.len() + std::mem::size_of_val(&*self.words)) as u64
    }

    /// Every record, in order.
    pub(super) fn for_each(&self, mut f: impl FnMut(i64, NodeWord)) {
        let mut id = 0_i64;
        let mut at = 0;
        for &word in &*self.words {
            let mut zz = 0_u64;
            let mut shift = 0;
            loop {
                // The encoder wrote one complete varint per word.
                let byte = self.ids[at];
                at += 1;
                zz |= u64::from(byte & 0x7F) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            id = id.wrapping_add(unzigzag(zz));
            f(id, word);
        }
    }
}

#[allow(clippy::cast_sign_loss)]
fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[allow(clippy::cast_possible_wrap)]
fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// The projections the key passes retain, and what they may hold.
///
/// With a derived budget the projections share one ceiling with the key
/// set's growth, and the key set wins: every key chunk is charged at its
/// largest payload ([`IdSet::MAX_CHUNK_PAYLOAD_BYTES`]) before its first
/// insertion, and a charge that crosses the ceiling evicts retained
/// projections there and then, on the inserting worker. A chunk that later
/// promotes from sparse to dense was charged for it already, so key payload
/// plus retained projections stay within the larger of the key charge and
/// the ceiling. Beyond that bound are the projections of results not yet
/// retained (charged when admitted, evicted first as they merge), each
/// worker's scratch, the directories, and the old sparse buffer a
/// promotion holds briefly beside its new bit array.
///
/// With an explicit budget only the projections are capped, and the caller
/// takes the key set's memory on trust, as with a pinned store budget.
///
/// [`IdSet::MAX_CHUNK_PAYLOAD_BYTES`]: crate::idset::IdSet::MAX_CHUNK_PAYLOAD_BYTES
pub(super) struct Credit {
    /// Projection bytes the run may hold.
    cap: u64,
    /// Bytes key chunks and projections may hold together, with a derived
    /// budget.
    ceiling: Option<u64>,
    /// Key chunk charges plus projection bytes currently held.
    total: AtomicU64,
    /// Projection bytes currently held.
    projected: AtomicU64,
    /// Projection bytes ever admitted, for the counters.
    admitted: AtomicU64,
    retained: Mutex<Retained>,
}

/// Retained projections by up-front pass position, and the positions in the
/// order they were retained, latest evicted first.
#[derive(Default)]
struct Retained {
    by_pos: Vec<Option<Projection>>,
    order: Vec<usize>,
}

impl Credit {
    /// A derived budget: projections and key chunks share `share`.
    pub(super) fn shared(share: u64) -> Self {
        Self::new(share, Some(share))
    }

    /// A caller's budget: projections alone are capped at `cap`.
    pub(super) fn capped(cap: u64) -> Self {
        Self::new(cap, None)
    }

    fn new(cap: u64, ceiling: Option<u64>) -> Self {
        Self {
            cap,
            ceiling,
            total: AtomicU64::new(0),
            projected: AtomicU64::new(0),
            admitted: AtomicU64::new(0),
            retained: Mutex::new(Retained::default()),
        }
    }

    pub(super) fn cap(&self) -> u64 {
        self.cap
    }

    /// Projection bytes admitted over the passes, evicted ones included.
    pub(super) fn admitted(&self) -> u64 {
        self.admitted.load(Relaxed)
    }

    /// Key chunk charges so far.
    pub(super) fn key_charge(&self) -> u64 {
        self.total
            .load(Relaxed)
            .saturating_sub(self.projected.load(Relaxed))
    }

    /// Whether projecting is worth starting at all.
    pub(super) fn enabled(&self) -> bool {
        self.cap > 0
    }

    fn try_reserve(&self, bytes: u64) -> bool {
        let fits = |held: &AtomicU64, limit: u64| {
            held.try_update(Relaxed, Relaxed, |held| {
                held.checked_add(bytes).filter(|&next| next <= limit)
            })
            .is_ok()
        };
        let reserved = match self.ceiling {
            // A ceiling equals the cap (`Self::shared`), and
            // `projected <= total`.
            Some(ceiling) => fits(&self.total, ceiling),
            None => fits(&self.projected, self.cap),
        };
        if reserved {
            match self.ceiling {
                Some(_) => self.projected.fetch_add(bytes, Relaxed),
                None => self.total.fetch_add(bytes, Relaxed),
            };
            self.admitted.fetch_add(bytes, Relaxed);
        }
        reserved
    }

    /// Charge one key chunk before its first insertion, evicting retained
    /// projections while keys and projections exceed the ceiling.
    pub(super) fn charge_key_chunk(&self) {
        let charge = crate::idset::IdSet::MAX_CHUNK_PAYLOAD_BYTES;
        let total = self.total.fetch_add(charge, Relaxed) + charge;
        if self.ceiling.is_some_and(|ceiling| total > ceiling) {
            let mut retained = self
                .retained
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.reclaim(&mut retained);
        }
    }

    /// Keep the projection of the blob at `pos`, unless the ceiling has
    /// been crossed since it was admitted. Every position is recorded, so
    /// [`Self::into_projections`] covers each merged blob.
    pub(super) fn retain(&self, pos: usize, projection: Option<Projection>) {
        let mut retained = self
            .retained
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if retained.by_pos.len() <= pos {
            retained.by_pos.resize_with(pos + 1, || None);
        }
        if projection.is_some() {
            retained.by_pos[pos] = projection;
            retained.order.push(pos);
            self.reclaim(&mut retained);
        }
    }

    /// Evict the latest retained projections until keys and projections fit
    /// the ceiling or nothing retained is left.
    fn reclaim(&self, retained: &mut Retained) {
        let Some(ceiling) = self.ceiling else {
            return;
        };
        // loop-ends: never waits; each pass evicts one retained projection
        // and the loop stops once the charge fits or none is left.
        while self.total.load(Relaxed) > ceiling {
            let Some(pos) = retained.order.pop() else {
                return;
            };
            if let Some(projection) = retained.by_pos[pos].take() {
                let bytes = projection.bytes();
                drop(projection);
                self.projected.fetch_sub(bytes, Relaxed);
                self.total.fetch_sub(bytes, Relaxed);
            }
        }
    }

    /// The retained projections by up-front pass position, `len` of them.
    pub(super) fn into_projections(self, len: usize) -> Vec<Option<Projection>> {
        let mut by_pos = self
            .retained
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_pos;
        by_pos.resize_with(len, || None);
        by_pos
    }
}

/// A worker's projection of the blob it is scanning. The scratch keeps its
/// capacity across blobs and its payload is bounded by
/// `CHECK_LOCATIONS_PROJECTION_BLOB_RECORDS`: a blob with more records stops
/// projecting and is replayed.
#[derive(Default)]
pub(super) struct Projector {
    ids: Vec<u8>,
    words: Vec<NodeWord>,
    prev: i64,
    active: bool,
}

impl Projector {
    /// Start a blob; `enabled` false makes every push a no-op.
    pub(super) fn start(&mut self, enabled: bool) {
        self.ids.clear();
        self.words.clear();
        self.prev = 0;
        self.active = enabled;
    }

    pub(super) fn push(&mut self, id: i64, word: NodeWord) {
        if !self.active {
            return;
        }
        if self.words.len() >= CHECK_LOCATIONS_PROJECTION_BLOB_RECORDS {
            self.active = false;
            self.ids.clear();
            self.words.clear();
            return;
        }
        let mut zz = zigzag(id.wrapping_sub(self.prev));
        self.prev = id;
        while zz >= 0x80 {
            #[allow(clippy::cast_possible_truncation)]
            self.ids.push((zz as u8) | 0x80);
            zz >>= 7;
        }
        #[allow(clippy::cast_possible_truncation)]
        self.ids.push(zz as u8);
        self.words.push(word);
    }

    /// The blob's projection, if it is complete and the credit takes it.
    pub(super) fn finish(&mut self, credit: &Credit) -> Option<Projection> {
        if !std::mem::take(&mut self.active) || self.words.is_empty() {
            return None;
        }
        let bytes = (self.ids.len() + std::mem::size_of_val(&*self.words)) as u64;
        if !credit.try_reserve(bytes) {
            return None;
        }
        Some(Projection {
            ids: self.ids.as_slice().into(),
            words: self.words.as_slice().into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Credit, Projector};
    use crate::commands::check::locations::scan::Coord;
    use crate::commands::check::locations::store::NodeWord;

    fn word(lat: i32) -> NodeWord {
        NodeWord::of(Coord::Valid { lat, lon: 0 })
    }

    /// Any ID sequence round-trips: duplicates, unsorted, sign changes and
    /// both extremes.
    #[test]
    fn ids_and_words_round_trip_in_record_order() {
        let ids = [
            5,
            5,
            -3,
            i64::MAX,
            i64::MIN,
            0,
            i64::MIN,
            i64::MAX,
            1 << 40,
            -(1 << 40),
        ];
        let mut p = Projector::default();
        p.start(true);
        for (i, &id) in ids.iter().enumerate() {
            p.push(id, word(i32::try_from(i).unwrap_or(0)));
        }
        let proj = p
            .finish(&Credit::capped(u64::MAX))
            .expect("credit is unlimited");
        let mut seen = Vec::new();
        proj.for_each(|id, w| seen.push((id, w)));
        let want: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, word(i32::try_from(i).unwrap_or(0))))
            .collect();
        assert_eq!(seen, want);
    }

    #[test]
    fn a_blob_beyond_the_credit_or_disabled_is_not_projected() {
        let mut p = Projector::default();
        let credit = Credit::capped(10);
        p.start(true);
        p.push(1, word(1));
        // 1 ID byte + 8 word bytes fits once, not twice.
        assert!(p.finish(&credit).is_some());
        p.start(true);
        p.push(1, word(1));
        assert!(p.finish(&credit).is_none());
        p.start(false);
        p.push(1, word(1));
        assert!(p.finish(&Credit::capped(u64::MAX)).is_none());
    }

    fn nine_bytes(p: &mut Projector, credit: &Credit) -> Option<super::Projection> {
        p.start(true);
        p.push(1, word(1));
        p.finish(credit)
    }

    /// Under a ceiling, a key chunk is charged before it is filled, a
    /// projection is admitted only into what keys leave, and a key charge
    /// that crosses the ceiling evicts what is retained.
    #[test]
    fn key_chunks_reclaim_retained_projections_under_a_ceiling() {
        let chunk = crate::idset::IdSet::MAX_CHUNK_PAYLOAD_BYTES;
        let ceiling = chunk + 10;
        let credit = Credit::shared(ceiling);
        let mut p = Projector::default();
        let first = nine_bytes(&mut p, &credit);
        assert!(first.is_some());
        credit.retain(0, first);
        credit.charge_key_chunk();
        // Keys and the retained 9 bytes fit; another 9 do not.
        assert!(nine_bytes(&mut p, &credit).is_none());
        credit.retain(1, None);
        credit.charge_key_chunk();
        assert_eq!(credit.key_charge(), 2 * chunk);
        assert_eq!(credit.admitted(), 9);
        let kept = credit.into_projections(3);
        assert_eq!(kept.len(), 3);
        assert!(kept.iter().all(Option::is_none));
    }

    /// A projection admitted before keys crossed the ceiling, and merged
    /// after, is evicted as it is retained.
    #[test]
    fn a_projection_merged_after_keys_crossed_the_ceiling_is_dropped() {
        let chunk = crate::idset::IdSet::MAX_CHUNK_PAYLOAD_BYTES;
        // Nine bytes fit alone; with one key chunk they cross the ceiling.
        let credit = Credit::shared(chunk + 5);
        let mut p = Projector::default();
        let late = nine_bytes(&mut p, &credit);
        assert!(late.is_some());
        credit.charge_key_chunk();
        credit.retain(0, late);
        assert_eq!(credit.key_charge(), chunk);
        assert!(credit.into_projections(1)[0].is_none());
    }
}
