//! Pass 1.5: way extraction and referenced-node collection.
//!
//! The one read of the way blobs. Each is structurally validated and its
//! geocode-relevant ways (streets, building addresses,
//! interpolation, admin members) are written to the way store
//! (`super::way_store`), which Pass 2b resolves from, and the node IDs they
//! reference are collected. The coordinate store in pass 2 only holds
//! entries for these nodes, so its size follows the referenced subset
//! rather than every node in the file.

use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::Result;
use crate::error::Error;
use crate::read::input::{InputFile, PinnedInput};
use crate::read::project_ids::Span;
use crate::scan::classify::ScheduledBlob;

use crate::tunables::{NODE_PREALLOC_IDS_PER_BYTE, OVERFLOW_COMPACT_MIN};

/// Record one accepted node ref: atomically when the pre-allocated range
/// covers it, otherwise (above that range, or negative, which
/// `pre_allocate` never covers) onto this worker's overflow list.
#[inline]
fn record_referenced_node(
    referenced_nodes: &crate::idset::IdSet,
    overflow: &mut Vec<i64>,
    prealloc_max: i64,
    node_id: i64,
) {
    if node_id > prealloc_max || !referenced_nodes.try_insert_atomic(node_id) {
        overflow.push(node_id);
    }
}

/// Publish a bounded batch and release its allocation. The ordered set
/// deduplicates across workers without copying the accumulated IDs on each flush.
fn fold_overflow_nodes(shared: &Mutex<BTreeSet<i64>>, batch: &mut Vec<i64>) {
    if batch.is_empty() {
        return;
    }
    batch.sort_unstable();
    batch.dedup();
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(std::mem::take(batch));
}

/// Record the accepted refs of one geocode-relevant way.
fn record_way_refs(
    referenced: &crate::idset::IdSet,
    overflow_nodes: &mut Vec<i64>,
    overflow: &Mutex<BTreeSet<i64>>,
    prealloc_max: i64,
    ref_bound: i64,
    refs: &[i64],
) {
    for &r in refs {
        // Without inline coordinates, `ref_bound` is `max_node_id`, the
        // numeric maximum over every node: only refs up to it can name a
        // node Phase 2a will see, and refs of either sign below it are
        // collected. A ref above the bound is a dangling ref on honest
        // input (a simple-strategy extract keeps ways whose nodes lie
        // outside it, with IDs that can exceed every node present): no
        // coordinate can ever be written for it, so dropping it here
        // changes nothing downstream. That holds only while the bound is
        // true, which is why Phase 2a errors on any decoded node above it.
        // On an input whose ways carry their coordinates, a node above every
        // node record can still have a coordinate, so nothing is cut
        // (`ref_bound` is `i64::MAX`). Accepted refs the size-bounded dense
        // range does not cover go to this worker's overflow list instead of
        // extending `pre_allocate`.
        if r > ref_bound {
            continue;
        }
        record_referenced_node(referenced, overflow_nodes, prealloc_max, r);
        if overflow_nodes.len() == OVERFLOW_COMPACT_MIN {
            fold_overflow_nodes(overflow, overflow_nodes);
        }
    }
}

/// Whether any worker has already reported an error.
///
/// Workers call this before every claim from the shared way-blob counter,
/// so it locks the first-error mutex once per way blob. The altw external
/// stage 2 and stage 3 bucket pools do the same once per bucket.
fn has_first_err(slot: &Mutex<Option<Error>>) -> bool {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
}

/// Keep the first error any worker reports.
fn store_first_err(slot: &Mutex<Option<Error>>, e: Error) {
    let mut slot = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(e);
    }
}

// ---------------------------------------------------------------------------
// Way extraction: classification and record encoding
// ---------------------------------------------------------------------------

/// What a way is to the geocode index, from its tags. Admin membership is
/// by way ID and is tested beside it.
struct WayGeocodeFlags {
    is_street: bool,
    is_building_addr: bool,
    is_interp: bool,
}

impl WayGeocodeFlags {
    /// From the presence of each key and whether the highway value is one
    /// of `GEOCODE_EXCLUDED_HIGHWAYS`.
    ///
    /// An interpolation way needs only `addr:interpolation`: OSM puts the
    /// street and numbers on its end nodes, and the way "doesn't take
    /// addr:street=*" (wiki, Addresses, Interpolation), so requiring the
    /// street on the way would drop exactly the conforming ways. A way that
    /// also carries `addr:housenumber` is an addressed object, not a range
    /// (Nominatim excludes it the same way), and is classified as a building
    /// address when it qualifies as one.
    ///
    /// A building address names an `addr:street` or an `addr:place` (OSM's
    /// tag for an address that belongs to a place, not a street). This is
    /// presence only: Pass 2b then drops one whose names are all empty, so
    /// Pass 1.5 collects at most a few refs more than Pass 2b uses.
    #[allow(clippy::fn_params_excessive_bools, clippy::too_many_arguments)]
    fn classify(
        highway: bool,
        name: bool,
        excluded: bool,
        building: bool,
        housenumber: bool,
        street: bool,
        place: bool,
        interpolation: bool,
    ) -> Self {
        Self {
            is_street: highway && name && !excluded,
            is_building_addr: building && housenumber && (street || place),
            is_interp: interpolation && !housenumber,
        }
    }
}

/// A way's ID and the positions of its tag and ref arrays, recorded by the
/// validator's way hook and read back only once the blob is accepted
/// (`read::project_ids` states the convention).
struct WayTags {
    id: i64,
    keys: Span,
    vals: Span,
    refs: Span,
    /// The inline coordinate arrays, which the validator holds both absent
    /// or both parallel to `refs`.
    lat: Span,
    lon: Span,
}

/// The projection riding on the block validator: every way's spans, in the
/// validator's way order (the element walk's).
struct WayTagSpans<'s> {
    ways: &'s mut Vec<WayTags>,
}

impl crate::read::block::GroupProjection for WayTagSpans<'_> {
    fn way(
        &mut self,
        way: &crate::read::wire::WireWay<'_>,
        _info: Option<&crate::read::wire::WireInfo>,
        _: usize,
    ) {
        self.ways.push(WayTags {
            id: way.id,
            keys: Span::of(way.keys_data),
            vals: Span::of(way.vals_data),
            refs: Span::of(way.refs_data),
            lat: Span::of(way.lat_data),
            lon: Span::of(way.lon_data),
        });
    }
}

// Per-string classes, cached per blob by string-table index. Zero is
// "not yet classified"; the low nibble is the key, `CLASS_EXCLUDED_HIGHWAY`
// marks a value that excludes a highway from the street set.
const CLASS_UNSEEN: u8 = 0;
const CLASS_OTHER: u8 = 1;
const CLASS_HIGHWAY: u8 = 2;
const CLASS_NAME: u8 = 3;
const CLASS_HOUSENUMBER: u8 = 4;
const CLASS_STREET: u8 = 5;
const CLASS_PLACE: u8 = 6;
const CLASS_POSTCODE: u8 = 7;
const CLASS_BUILDING: u8 = 8;
const CLASS_INTERPOLATION: u8 = 9;
const CLASS_KEY_MASK: u8 = 0x0f;
const CLASS_EXCLUDED_HIGHWAY: u8 = 0x10;

fn way_key(key: &[u8]) -> u8 {
    match key {
        b"highway" => CLASS_HIGHWAY,
        b"name" => CLASS_NAME,
        b"addr:housenumber" => CLASS_HOUSENUMBER,
        b"addr:street" => CLASS_STREET,
        b"addr:place" => CLASS_PLACE,
        b"addr:postcode" => CLASS_POSTCODE,
        b"building" => CLASS_BUILDING,
        b"addr:interpolation" => CLASS_INTERPOLATION,
        _ => CLASS_OTHER,
    }
}

fn uses_tag(key: &[u8]) -> bool {
    way_key(key) != CLASS_OTHER
}

/// One accepted blob's string table, read as bytes (its UTF-8 was checked
/// by the validator before these are read).
struct BlobStrings<'b> {
    bytes: &'b [u8],
    table: &'b [(u32, u32)],
}

impl<'b> BlobStrings<'b> {
    fn get(&self, index: u32) -> Result<&'b [u8]> {
        let &(offset, len) = self
            .table
            .get(index as usize)
            .ok_or_else(string_index_err)?;
        let start = offset as usize;
        self.bytes
            .get(start..start + len as usize)
            .ok_or_else(|| Error::internal("validated string table entry lies outside its blob"))
    }

    /// The class of string `index`, by byte equality: every duplicate of a
    /// literal in the table classifies as the literal, as the decoded tags
    /// compare.
    fn class(&self, classes: &mut [u8], index: u32) -> Result<u8> {
        let slot = classes
            .get_mut(index as usize)
            .ok_or_else(string_index_err)?;
        if *slot != CLASS_UNSEEN {
            return Ok(*slot);
        }
        let s = self.get(index)?;
        let key = way_key(s);
        let excluded = if crate::tunables::GEOCODE_EXCLUDED_HIGHWAYS.contains(&s) {
            CLASS_EXCLUDED_HIGHWAY
        } else {
            0
        };
        *slot = key | excluded;
        Ok(*slot)
    }
}

/// A tag string index past the block's string table. Refused: the decoded
/// tag iterator would end the way's tags there, silently dropping the rest.
#[cold]
#[inline(never)]
fn string_index_err() -> Error {
    crate::error::new_wire_error("way tag string index lies past the block's string table")
}

/// Per-worker state of the way extraction.
struct ExtractWorker {
    spans: Vec<WayTags>,
    /// The accepted blob's granularity and offsets, which scale its ways'
    /// inline coordinates.
    framing: Option<crate::read::wire::BlockFields>,
    matches: Vec<bool>,
    classes: Vec<u8>,
    refs_buf: Vec<i64>,
    segment: Vec<u8>,
    overflow_nodes: Vec<i64>,
}

/// State shared by all way extraction workers.
struct ExtractShared<'a> {
    referenced: &'a crate::idset::IdSet,
    overflow: Mutex<BTreeSet<i64>>,
    needed_admin_ways: &'a crate::idset::IdSet,
    prealloc_max: i64,
    /// The largest ref recorded (see `record_way_refs`).
    ref_bound: i64,
    /// The input declares `LocationsOnWays`: keep each way's inline
    /// coordinates in the store.
    located: bool,
    /// Running [`AdminWayTotals`] over every admin way occurrence.
    admin_ref_bytes: AtomicU64,
    admin_refs: AtomicU64,
}

/// What every admin member way occurrence in the way store holds, summed:
/// its packed ref bytes and its refs. Phase 2b stores at most this much
/// admin way geometry (only fully located occurrences, superseded ones
/// included), so `admin::WayGeometryMap` is sized from it once.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AdminWayTotals {
    pub(super) ref_bytes: u64,
    pub(super) refs: u64,
}

/// Classify every way of an accepted blob, record the refs of the relevant
/// ones and append their records to `w.segment`.
///
/// Classification is that of the decoded tags (`Way::tags`): the last
/// occurrence of a key decides its value, presence is presence (an empty
/// value is present), and `WayGeocodeFlags::classify` combines them.
fn extract_blob_ways(
    bytes: &[u8],
    strings: &BlobStrings<'_>,
    w: &mut ExtractWorker,
    shared: &ExtractShared<'_>,
) -> Result<()> {
    use super::way_store::{
        ROLE_ADMIN, ROLE_BUILDING_ADDR, ROLE_INTERP, ROLE_STREET, VALUE_HOUSENUMBER,
        VALUE_INTERPOLATION, VALUE_NAME, VALUE_PLACE, VALUE_POSTCODE, VALUE_SLOTS, VALUE_STREET,
    };
    use crate::read::wire::Cursor;

    w.classes.clear();
    w.classes.resize(strings.table.len(), CLASS_UNSEEN);
    w.segment.clear();
    for way in &w.spans {
        let mut keys = Cursor::new(way.keys.in_blob(bytes)?);
        let mut vals = Cursor::new(way.vals.in_blob(bytes)?);
        // Value string index per key, last occurrence winning.
        let mut highway: Option<u32> = None;
        let mut building = false;
        let mut slots: [Option<u32>; VALUE_SLOTS] = [None; VALUE_SLOTS];
        // The validator holds keys and vals to one length.
        while !keys.is_empty() {
            let key = keys.read_varint_u32()?;
            let class = strings.class(&mut w.classes, key)? & CLASS_KEY_MASK;
            if class == CLASS_OTHER {
                vals.skip_field(crate::read::wire::WIRE_VARINT)?;
                continue;
            }
            let val = vals.read_varint_u32()?;
            match class {
                CLASS_HIGHWAY => highway = Some(val),
                CLASS_NAME => slots[VALUE_NAME] = Some(val),
                CLASS_HOUSENUMBER => slots[VALUE_HOUSENUMBER] = Some(val),
                CLASS_STREET => slots[VALUE_STREET] = Some(val),
                CLASS_PLACE => slots[VALUE_PLACE] = Some(val),
                CLASS_POSTCODE => slots[VALUE_POSTCODE] = Some(val),
                CLASS_BUILDING => building = true,
                CLASS_INTERPOLATION => slots[VALUE_INTERPOLATION] = Some(val),
                _ => {}
            }
        }
        let excluded = match highway {
            Some(v) => strings.class(&mut w.classes, v)? & CLASS_EXCLUDED_HIGHWAY != 0,
            None => false,
        };
        let flags = WayGeocodeFlags::classify(
            highway.is_some(),
            slots[VALUE_NAME].is_some(),
            excluded,
            building,
            slots[VALUE_HOUSENUMBER].is_some(),
            slots[VALUE_STREET].is_some(),
            slots[VALUE_PLACE].is_some(),
            slots[VALUE_INTERPOLATION].is_some(),
        );
        let mut roles = 0_u8;
        if flags.is_street {
            roles |= ROLE_STREET;
        }
        if flags.is_building_addr {
            roles |= ROLE_BUILDING_ADDR;
        }
        if flags.is_interp {
            roles |= ROLE_INTERP;
        }
        if shared.needed_admin_ways.get(way.id) {
            roles |= ROLE_ADMIN;
        }
        if roles == 0 {
            continue;
        }
        let refs = way.refs.in_blob(bytes)?;
        w.refs_buf.clear();
        w.refs_buf
            .extend(crate::read::elements::WayRefIter::delta_decoded(refs));
        record_way_refs(
            shared.referenced,
            &mut w.overflow_nodes,
            &shared.overflow,
            shared.prealloc_max,
            shared.ref_bound,
            &w.refs_buf,
        );
        if roles & ROLE_ADMIN != 0 {
            shared
                .admin_ref_bytes
                .fetch_add(refs.len() as u64, Ordering::Relaxed);
            shared
                .admin_refs
                .fetch_add(w.refs_buf.len() as u64, Ordering::Relaxed);
        }
        let mut values: [Option<&[u8]>; VALUE_SLOTS] = [None; VALUE_SLOTS];
        for (value, slot) in values.iter_mut().zip(slots) {
            if let Some(index) = slot {
                *value = Some(strings.get(index)?);
            }
        }
        let locations = inline_locations(way, bytes, w.framing, shared.located)?;
        super::way_store::encode(&mut w.segment, way.id, roles, &values, refs, locations);
    }
    Ok(())
}

/// The inline coordinates a kept way carries, on an input that declares
/// them; `None` for a way without them, which the validator allows.
fn inline_locations<'b>(
    way: &WayTags,
    bytes: &'b [u8],
    framing: Option<crate::read::wire::BlockFields>,
    located: bool,
) -> Result<Option<super::way_store::InlineLocations<'b>>> {
    let Some(f) = framing.filter(|_| located) else {
        return Ok(None);
    };
    let lat = way.lat.in_blob(bytes)?;
    if lat.is_empty() {
        return Ok(None);
    }
    Ok(Some(super::way_store::InlineLocations {
        granularity: f.granularity,
        lat_offset: f.lat_offset,
        lon_offset: f.lon_offset,
        lat,
        lon: way.lon.in_blob(bytes)?,
    }))
}

fn project_way_blob(
    validation: super::InputValidation,
    bytes: &[u8],
    st: &mut Vec<(u32, u32)>,
    groups: &mut Vec<(u32, u32)>,
    claim: Option<crate::ElementKind>,
    w: &mut ExtractWorker,
) -> Result<()> {
    w.spans.clear();
    w.framing = None;
    let (spans, framing) = (&mut w.spans, &mut w.framing);
    let make = move |fields: &crate::read::wire::BlockFields, _: &[(u32, u32)]| {
        *framing = Some(*fields);
        let ways = spans;
        WayTagSpans { ways }
    };
    match validation {
        super::InputValidation::Scoped => crate::read::block::validate_selected_tags_in_place(
            bytes,
            st,
            groups,
            claim,
            (crate::ElementKind::Way, uses_tag, &mut w.matches),
            make,
        ),
        #[cfg(test)]
        super::InputValidation::Full => {
            crate::read::block::validate_in_place(bytes, st, groups, claim, make).map(drop)
        }
    }
}

/// Pass 1.5: validate the fields the way scan uses and build the geocode-relevant way store
/// (`super::way_store`) while filling the referenced-node set.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn run_pass1_5(
    way_schedule: &[ScheduledBlob],
    max_node_id: i64,
    located: bool,
    input: &InputFile,
    needed_admin_ways: &crate::idset::IdSet,
    scratch: &crate::scratch::RunScratch,
    host: &crate::host::Entered<'_>,
    validation: super::InputValidation,
) -> Result<(
    crate::idset::IdSet,
    super::way_store::WayStore,
    AdminWayTotals,
)> {
    let shared_file = input.file();
    let file_len = shared_file.metadata()?.len();
    // A located input records refs above every node record too, and may hold
    // few node records at all, so its bound comes from the file alone: the
    // lazy reservation materialises a chunk only where a ref lands.
    let prealloc_max = if located {
        crate::idset::IdSet::lazy_file_bound(file_len, NODE_PREALLOC_IDS_PER_BYTE)
    } else {
        crate::idset::IdSet::file_bounded_max_id(max_node_id, file_len, NODE_PREALLOC_IDS_PER_BYTE)
    };

    // One shared pre-allocated IdSet; workers write concurrently via
    // `set_atomic`. Replaces the previous per-worker `IdSet`
    // accumulation that grew to ~20 GB anon on Germany (~29.5 GB at planet)
    // because each worker allocated independent chunks across the full
    // planet ID range. Pattern follows `renumber_external/pass1.rs`.
    //
    // `max_node_id` can come from indexdata for indexed blobs. Bound the
    // eager bitmap by input size; workers keep accepted references above
    // that bound in local ID lists, inserted after the scan.
    let mut referenced_nodes = crate::idset::IdSet::new();
    referenced_nodes.pre_allocate(prealloc_max);

    // Custom worker pool that builds no PrimitiveBlock. Workers pread the
    // blob bytes, decompress, and validate them in place with the block
    // validator (including its kind claim), recording each way's spans.
    // They classify ways from the accepted string table and append the relevant ones
    // to the worker's way-store file. This is the only decode of the way
    // blobs: Pass 2b resolves from the store.
    host.invocation.marker("GEOCODE_PASS1_5_SCAN_START");
    let decode_threads = crate::host::sized_workers(
        &*host.resources,
        crate::tunables::DECODE_WORKERS_RESERVED,
        crate::tunables::DECODE_WORKERS_MIN,
        crate::tunables::DECODE_WORKERS_FALLBACK,
    );
    let mut store_paths = Vec::with_capacity(decode_threads);
    let mut store_files = Vec::with_capacity(decode_threads);
    for worker in 0..decode_threads {
        let path = scratch.file(&format!("geocode-ways-{worker}.bin"))?;
        store_files.push(crate::scratch::create_file(&path)?);
        store_paths.push(path);
    }
    let segments: Mutex<Vec<Option<super::way_store::Segment>>> =
        Mutex::new(vec![None; way_schedule.len()]);
    let admin_totals;
    {
        let shared = ExtractShared {
            referenced: &referenced_nodes,
            overflow: Mutex::default(),
            needed_admin_ways,
            prealloc_max,
            ref_bound: if located { i64::MAX } else { max_node_id },
            located,
            admin_ref_bytes: AtomicU64::new(0),
            admin_refs: AtomicU64::new(0),
        };
        let shared_ref = &shared;
        let segments_ref = &segments;

        // Work-stealing dispatch over way blobs via AtomicUsize::fetch_add:
        // a hand-built claim-counter pool, deliberately not on
        // `crate::ordered_pool` or the classify pools. It has no consumer and
        // no order to keep, and every worker writes the one shared atomic
        // `IdSet` and folds bounded overflow batches into a shared set. The
        // first recorded error (not the lowest blob) stops the others at
        // their next claim, and work in flight finishes; cancellation is
        // checked per claimed blob.
        let next_idx = AtomicUsize::new(0);
        let next_ref = &next_idx;
        // First error observed across all workers. Workers drain until
        // the schedule is empty or the shared slot is populated.
        let first_err: Mutex<Option<Error>> = Mutex::new(None);
        let first_err_ref = &first_err;

        crate::threads::scope(&host.invocation, |scope| {
            for (worker, store_file) in store_files.into_iter().enumerate() {
                let file = std::sync::Arc::clone(shared_file);
                let spawned = scope.spawn(move || {
                    let mut read_buf = crate::read::read_buf::ReadBuf::default();
                    let mut decompress_buf: Vec<u8> = Vec::new();
                    let mut parse = crate::read::parse_scratch::ParseScratch::default();
                    let mut out = std::io::BufWriter::with_capacity(
                        crate::tunables::GEOCODE_DATA_FILE_BUFFER_BYTES,
                        store_file,
                    );
                    let mut out_offset = 0_u64;
                    let mut my_segments: Vec<(usize, super::way_store::Segment)> = Vec::new();
                    let mut w = ExtractWorker {
                        spans: Vec::new(),
                        framing: None,
                        matches: Vec::new(),
                        classes: Vec::new(),
                        refs_buf: Vec::new(),
                        segment: Vec::new(),
                        overflow_nodes: Vec::new(),
                    };

                    loop {
                        // Exit early if another worker has reported an error.
                        if has_first_err(first_err_ref) {
                            return;
                        }

                        let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                        if idx >= way_schedule.len() {
                            break;
                        }
                        let entry = &way_schedule[idx];

                        let result = (|| -> Result<()> {
                            // Per way blob; a cancellation leaves through the
                            // first-error slot like any blob failure (this
                            // pool has no consumer, and no sequence to keep).
                            host.invocation.check()?;
                            let raw = read_buf.read_exact_at(
                                &*file,
                                entry.data_offset(),
                                entry.data_size(),
                            )?;
                            let payload =
                                crate::blob::decompress_blob_raw(raw, &mut decompress_buf)?;
                            let bytes = payload.as_bytes();
                            // A blob claiming ways but holding other kinds is
                            // refused by the validator's claim check.
                            // The string table is read until extraction ends,
                            // so both share one lending scope; an outlier
                            // block's lists are released when it closes.
                            parse.lend(|st, groups| -> Result<()> {
                                project_way_blob(
                                    validation,
                                    bytes,
                                    st,
                                    groups,
                                    entry.claim(),
                                    &mut w,
                                )?;
                                let strings = BlobStrings {
                                    bytes,
                                    table: &st[..],
                                };
                                extract_blob_ways(bytes, &strings, &mut w, shared_ref)
                            })?;
                            if !w.segment.is_empty() {
                                out.write_all(&w.segment)?;
                                let len = w.segment.len() as u64;
                                my_segments.push((
                                    idx,
                                    super::way_store::Segment {
                                        file: worker,
                                        offset: out_offset,
                                        len,
                                    },
                                ));
                                out_offset += len;
                            }
                            Ok(())
                        })();
                        read_buf.release_outlier(&host.invocation);
                        crate::blob::release_decode_outlier(&mut decompress_buf, &host.invocation);

                        if let Err(e) = result {
                            store_first_err(first_err_ref, input.locate_blob(entry, e));
                            return;
                        }
                    }

                    // The segments are published only once every byte of the
                    // worker's file is written.
                    if let Err(e) = out.flush() {
                        store_first_err(
                            first_err_ref,
                            Error::from(e).context("failed to write the geocode way store"),
                        );
                        return;
                    }
                    drop(out);
                    {
                        let mut slots = segments_ref
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        for (position, segment) in my_segments {
                            if let Some(slot) = slots.get_mut(position) {
                                *slot = Some(segment);
                            }
                        }
                    }
                    fold_overflow_nodes(&shared_ref.overflow, &mut w.overflow_nodes);
                });
                // A refusal is recorded in the first-error slot, so the
                // workers already born stop at their next claim instead of
                // scanning the rest of the schedule before the join.
                if let Err(e) = spawned {
                    store_first_err(
                        first_err_ref,
                        Error::from(e).context(format!("spawn geocode pass 1.5 worker {worker}")),
                    );
                    break;
                }
            }
        });

        if let Some(e) = first_err
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return Err(e);
        }
        admin_totals = AdminWayTotals {
            ref_bytes: shared.admin_ref_bytes.load(Ordering::Relaxed),
            refs: shared.admin_refs.load(Ordering::Relaxed),
        };

        for node_id in shared
            .overflow
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            referenced_nodes.insert(node_id);
        }
    }
    host.invocation.marker("GEOCODE_PASS1_5_SCAN_END");
    let store = super::way_store::WayStore::open(
        store_paths,
        segments
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )?;
    host.invocation
        .counter("geocode_way_store_bytes", store.bytes());
    Ok((referenced_nodes, store, admin_totals))
}

/// Single header pass that produces everything Pass 1, Pass 1.5 and Pass 2a
/// need to start: the relation-blob schedule (Pass 1), the way-blob schedule
/// (Pass 1.5), the node-blob schedule (Pass 2a), the node-ID bound (used for
/// Pass 1.5's size-bounded `IdSet` pre-allocation and verified by Phase 2a),
/// and a single shared file handle reused across every phase's `pread_at`
/// workers.
///
/// It runs before Pass 1 so Pass 1 reads only the relation blobs. Pass 1
/// used to stream the whole file through a kind-filtered sequential reader,
/// whose filter skips the decode but not the read: on planet that was a
/// read of the entire file (about 90 GB) to reach the relation blobs at its
/// tail.
///
/// The walk completes before Pass 1 rather than feeding it as it goes. On a
/// sorted file the relation blobs Pass 1 reads are the file's tail, so a
/// streamed Pass 1 could start only as the walk ends; the streamed ports
/// whose selection was relation blobs measured neutral for that reason.
///
/// Consolidates two previously-separate header walks (Pass 1.5's
/// `build_way_schedule_and_max_node_id` and Pass 2a's
/// `build_classify_schedule(Node)`). At Europe the consolidated walk
/// costs ~16-17 s once, vs 16.6 s + 26.5 s = 43 s for the two-walk
/// shape - measured 2026-04-18 on `bf8f2038`.
///
/// Each schedule is in file order and its `seq` is local to that schedule
/// (node and way are separate `0..n` ranges).
///
/// The node-ID bound is the largest indexdata `max_id` over node blobs,
/// widened by the real maximum of every blob that carries no indexdata.
/// `require_indexdata` at the `build_geocode_index` entry rejects
/// non-indexed input unless `--force` is set; with `--force`, each
/// unindexed blob is decoded once here (in parallel) to learn which kinds
/// it holds and its largest node ID. Indexdata claims still supply the upper
/// bound checked against decoded nodes in Phase 2a; Pass 1.5 separately caps
/// dense `IdSet` pre-allocation by input file size.
#[allow(clippy::type_complexity)]
pub(super) fn build_schedules(
    input: &PinnedInput,
    host: &crate::host::Entered<'_>,
    validation: super::InputValidation,
) -> Result<Schedules> {
    let mut walker = crate::read::header_walker::HeaderWalker::open(input, host)?;
    let _ = walker
        .next_header()?
        .ok_or_else(|| crate::error::new_missing_header(input.path()))?;

    // Each schedule is put into file order once both are complete (see
    // `into_file_order` below).
    let mut node_schedule: Vec<ScheduledBlob> = Vec::new();
    let mut way_schedule: Vec<ScheduledBlob> = Vec::new();
    let mut relation_schedule: Vec<ScheduledBlob> = Vec::new();
    // OsmData blobs without indexdata (a `--force` run). Their kinds and
    // node-ID range are established by decoding them, below.
    let mut unindexed: Vec<ScheduledBlob> = Vec::new();
    // The numeric maximum over every node, of either sign. Seeded below
    // every ID, not at zero: a zero floor would let an understated
    // negative claim through Phase 2a's check, and a file without nodes
    // keeps no ref (none can resolve).
    let mut max_node_id: i64 = i64::MIN;
    // Helpers read the headers ahead of the walk, which on a cold file of
    // large frames would wait on the device once per frame. They are joined here,
    // before the classification below and the passes start their workers.
    walker.with_header_helpers(&host.invocation, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
                continue;
            }
            let entry = ScheduledBlob::from_meta(&meta, crate::scan::classify::KindClaims::Refuse)?;
            let Some(idx) = meta.index.as_ref() else {
                unindexed.push(entry);
                continue;
            };
            // Scheduled on the indexdata kind, believed without a decode: a
            // node in a blob labelled way or relation is never seen by Phase
            // 2a, so its coordinates are missing from the index and the bound
            // check there cannot see it either (reference/indexdata-trust.md).
            match idx.kind {
                crate::ElementKind::Node => {
                    if idx.max_id > max_node_id {
                        max_node_id = idx.max_id;
                    }
                    node_schedule.push(entry);
                }
                crate::ElementKind::Way => way_schedule.push(entry),
                crate::ElementKind::Relation => relation_schedule.push(entry),
            }
        }
        Ok(())
    })?;

    let (shared_file, file_size) = (walker.input(), walker.file_size());
    drop(walker);

    // `max_node_id` must bound every node ID Phase 2a will see: Pass 1.5
    // drops refs above it as dangling, and Phase 2a turns a node above it
    // into an error. For a blob with no indexdata there is no claim to read,
    // so decode it and take the real answer - which also says exactly which
    // phases need the blob, instead of feeding every unindexed blob to both.
    // A blob holding both nodes and ways (legal, never indexed by pbfhogg)
    // goes into both schedules; Phase 2a completes before Phase 2b starts,
    // so the in-blob order of the two kinds does not matter.
    //
    // This walk only needs node IDs and the kinds present in each blob.
    if !unindexed.is_empty() {
        let mut found: Vec<Option<UnindexedBlobKinds>> = vec![None; unindexed.len()];
        crate::scan::classify::parallel_project_phase(
            &shared_file,
            &unindexed,
            None,
            crate::read::project_ids::IdScratch::default,
            |_, buffer, ids| classify_unindexed(buffer, ids, validation),
            |position, kinds| {
                if let Some(slot) = found.get_mut(position) {
                    *slot = Some(kinds);
                }
            },
            host,
        )?;
        for (entry, kinds) in unindexed.iter().zip(found) {
            let kinds = kinds.ok_or_else(|| {
                Error::internal(format!(
                    "unindexed blob at offset {} was never decoded",
                    entry.frame_start()
                ))
            })?;
            if kinds.has_nodes {
                max_node_id = max_node_id.max(kinds.max_node_id);
                node_schedule.push(*entry);
            }
            if kinds.has_ways {
                way_schedule.push(*entry);
            }
            if kinds.has_relations {
                relation_schedule.push(*entry);
            }
        }
    }
    into_file_order(&mut node_schedule);
    into_file_order(&mut way_schedule);
    into_file_order(&mut relation_schedule);

    host.invocation
        .counter("pass2_node_blobs", node_schedule.len());
    host.invocation
        .counter("pass2_way_blobs", way_schedule.len());
    host.invocation.counter("pass2_max_node_id", max_node_id);

    Ok(Schedules {
        relations: relation_schedule,
        nodes: node_schedule,
        ways: way_schedule,
        max_node_id,
        file: shared_file,
        file_size,
    })
}

/// What the one header walk gives the passes: a file-order schedule per
/// kind, the node-ID bound and the shared file description they all read.
pub(super) struct Schedules {
    /// Pass 1.
    pub(super) relations: Vec<ScheduledBlob>,
    /// Phase 2a.
    pub(super) nodes: Vec<ScheduledBlob>,
    /// Pass 1.5 (and, through the way store, Phase 2b).
    pub(super) ways: Vec<ScheduledBlob>,
    pub(super) max_node_id: i64,
    pub(super) file: InputFile,
    /// The input's size as the walk framed it.
    pub(super) file_size: u64,
}

fn classify_unindexed(
    buffer: crate::read::block::BlockBuffer<'_>,
    ids: &mut crate::read::project_ids::IdScratch,
    validation: super::InputValidation,
) -> Result<UnindexedBlobKinds> {
    use crate::ElementKind;
    use crate::read::project_ids::KindIds;

    let mut kinds = UnindexedBlobKinds::default();
    match validation {
        super::InputValidation::Scoped => ids.lend(|ids| {
            let (_, block) =
                buffer.project_ids_and_refs(|_, _| KindIds::of(ElementKind::Node, ids))?;
            let present = block.kinds();
            kinds.has_nodes = present.has(ElementKind::Node);
            kinds.has_ways = present.has(ElementKind::Way);
            kinds.has_relations = present.has(ElementKind::Relation);
            ids.each(&block, |_, id| {
                kinds.max_node_id = kinds.max_node_id.max(id);
                Ok(())
            })
        })?,
        #[cfg(test)]
        super::InputValidation::Full => {
            let block = buffer.block()?;
            for element in block.elements_skip_metadata() {
                let id = match element {
                    crate::Element::Node(node) => node.id(),
                    crate::Element::DenseNode(node) => node.id(),
                    crate::Element::Way(_) => {
                        kinds.has_ways = true;
                        continue;
                    }
                    crate::Element::Relation(_) => {
                        kinds.has_relations = true;
                        continue;
                    }
                };
                kinds.has_nodes = true;
                kinds.max_node_id = kinds.max_node_id.max(id);
            }
        }
    }
    Ok(kinds)
}

/// What decoding an unindexed blob says about it: which passes need it,
/// and the largest node ID it holds (`i64::MIN` while it holds none).
#[derive(Clone, Copy)]
struct UnindexedBlobKinds {
    has_nodes: bool,
    has_ways: bool,
    has_relations: bool,
    max_node_id: i64,
}

impl Default for UnindexedBlobKinds {
    fn default() -> Self {
        Self {
            has_nodes: false,
            has_ways: false,
            has_relations: false,
            max_node_id: i64::MIN,
        }
    }
}

/// Put a schedule into file order; its positions are then its order.
fn into_file_order(schedule: &mut [ScheduledBlob]) {
    schedule.sort_unstable_by_key(ScheduledBlob::frame_start);
}

#[cfg(test)]
mod tests {
    use super::{
        Mutex, NODE_PREALLOC_IDS_PER_BYTE, OVERFLOW_COMPACT_MIN, fold_overflow_nodes,
        record_referenced_node, record_way_refs,
    };

    /// Extract one uncompressed block, returning each record as
    /// `(way_id, roles, values, refs)` and the referenced-node set.
    #[allow(clippy::type_complexity)]
    fn extract(
        blob: &[u8],
        admin: &crate::idset::IdSet,
    ) -> (
        Vec<(i64, u8, Vec<Option<String>>, Vec<i64>)>,
        crate::idset::IdSet,
    ) {
        let mut st = Vec::new();
        let mut groups = Vec::new();
        let mut referenced = crate::idset::IdSet::new();
        referenced.pre_allocate(1000);
        let mut w = super::ExtractWorker {
            spans: Vec::new(),
            framing: None,
            matches: Vec::new(),
            classes: Vec::new(),
            refs_buf: Vec::new(),
            segment: Vec::new(),
            overflow_nodes: Vec::new(),
        };
        super::project_way_blob(
            super::super::InputValidation::Scoped,
            blob,
            &mut st,
            &mut groups,
            None,
            &mut w,
        )
        .expect("valid scoped block");
        let shared = super::ExtractShared {
            referenced: &referenced,
            overflow: Mutex::default(),
            needed_admin_ways: admin,
            prealloc_max: 1000,
            ref_bound: 1000,
            located: false,
            admin_ref_bytes: std::sync::atomic::AtomicU64::new(0),
            admin_refs: std::sync::atomic::AtomicU64::new(0),
        };
        super::extract_blob_ways(
            blob,
            &super::BlobStrings {
                bytes: blob,
                table: &st,
            },
            &mut w,
            &shared,
        )
        .expect("extract");
        let mut out = Vec::new();
        let mut records = super::super::way_store::SegmentRecords::new(&w.segment);
        while let Some(way) = records.next_way().expect("record") {
            out.push((
                way.way_id,
                way.roles,
                way.values.iter().map(|v| v.map(str::to_owned)).collect(),
                crate::read::elements::WayRefIter::delta_decoded(way.refs).collect(),
            ));
        }
        fold_overflow_nodes(&shared.overflow, &mut w.overflow_nodes);
        for id in shared.overflow.into_inner().expect("overflow") {
            referenced.insert(id);
        }
        (out, referenced)
    }

    #[test]
    fn extraction_skips_unused_values_and_info_after_structural_checks() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, field_varint, packed};

        let strings = ["", "unused", "highway", "residential", "name", "Main"];
        let mut way = Vec::new();
        field_varint(&mut way, 1, 7);
        field_bytes(&mut way, 2, &packed([1, 2, 4]));
        field_bytes(&mut way, 3, &packed([u64::MAX, 3, 5]));
        field_bytes(&mut way, 4, &[0xff]);
        field_bytes(&mut way, 8, &packed([2, 2]));
        let bytes = block(
            &strings,
            &[Group {
                ways: vec![way],
                ..Group::default()
            }],
        );
        crate::test_support::assert_err_kind!(
            crate::PrimitiveBlock::from_vec(bytes.clone()),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint",
            },
        );
        let (ways, refs) = extract(&bytes, &crate::idset::IdSet::new());
        assert_eq!(ways.len(), 1);
        assert_eq!(ways[0].0, 7);
        assert_eq!(ways[0].1, super::super::way_store::ROLE_STREET);
        assert_eq!(ways[0].3, [1, 2]);
        assert!(refs.get(1) && refs.get(2));
    }

    #[test]
    fn extraction_classifies_as_the_tag_policy_says() {
        use super::super::way_store::{ROLE_ADMIN, ROLE_BUILDING_ADDR, ROLE_INTERP, ROLE_STREET};
        use crate::tunables::GEOCODE_EXCLUDED_HIGHWAYS;
        // All presence combinations, all exclusions, and two admitted values,
        // through real blocks so string-table resolution is part of the check.
        for highway in GEOCODE_EXCLUDED_HIGHWAYS
            .into_iter()
            .chain([b"residential".as_slice(), b"".as_slice()])
        {
            let highway = std::str::from_utf8(highway).expect("ASCII policy");
            for bits in 0u8..128 {
                let fields = [
                    ("highway", highway),
                    ("name", ""),
                    ("building", "no"),
                    ("addr:housenumber", ""),
                    ("addr:street", ""),
                    ("addr:place", ""),
                    ("addr:interpolation", "even"),
                ];
                let tags: Vec<_> = fields
                    .into_iter()
                    .enumerate()
                    .filter(|(index, _)| bits & (1 << index) != 0)
                    .map(|(_, tag)| tag)
                    .collect();
                let mut builder = crate::block_builder::BlockBuilder::new();
                builder.add_way(1, tags.iter().copied(), &[7, 9], None);
                let blob = builder.take().expect("encode").expect("way");
                let has = |i: u8| bits & (1 << i) != 0;
                let street =
                    has(0) && has(1) && !GEOCODE_EXCLUDED_HIGHWAYS.contains(&highway.as_bytes());
                let building = has(2) && has(3) && (has(4) || has(5));
                let interp = has(6) && !has(3);
                let mut want = 0;
                if street {
                    want |= ROLE_STREET;
                }
                if building {
                    want |= ROLE_BUILDING_ADDR;
                }
                if interp {
                    want |= ROLE_INTERP;
                }
                for admin_way in [false, true] {
                    let mut admin = crate::idset::IdSet::new();
                    if admin_way {
                        admin.insert(1);
                    }
                    let want = if admin_way { want | ROLE_ADMIN } else { want };
                    let (records, referenced) = extract(blob, &admin);
                    if want == 0 {
                        assert!(records.is_empty(), "bits {bits:#b} {highway:?}");
                        assert!(!referenced.get(7));
                        continue;
                    }
                    assert_eq!(records.len(), 1, "bits {bits:#b} {highway:?}");
                    let (id, roles, _, refs) = &records[0];
                    assert_eq!((*id, *roles), (1, want), "bits {bits:#b} {highway:?}");
                    assert_eq!(refs, &[7, 9]);
                    assert!(referenced.get(7) && referenced.get(9));
                }
            }
        }
    }

    /// Strings that appear twice in one string table, built by hand
    /// because `BlockBuilder` interns. Index 1..=4 and 6..=9 hold the same
    /// texts; index 5 is the shared name value and 10 an unused key.
    const DUPLICATE_STRINGS: [&str; 11] = [
        "",
        "highway",
        "name",
        "residential",
        "footway",
        "Main",
        "highway",
        "name",
        "residential",
        "footway",
        "unused",
    ];

    fn hand_way(id: i64, keys: &[u64], vals: &[u64]) -> Vec<u8> {
        use crate::read::wire_fixtures::{deltas, field_bytes, field_varint, packed};
        let mut way = Vec::new();
        field_varint(&mut way, 1, u64::try_from(id).expect("positive id"));
        field_bytes(&mut way, 2, &packed(keys.iter().copied()));
        field_bytes(&mut way, 3, &packed(vals.iter().copied()));
        field_bytes(&mut way, 8, &deltas(&[10 + id, 20 + id]));
        way
    }

    /// Classification compares string bytes, never one resolved index per
    /// literal: a key or highway value referenced through a later duplicate
    /// in the string table classifies as through its first occurrence, as
    /// the decoded tags (and libosmium, which keeps duplicates at their own
    /// indices) read it.
    #[test]
    fn extraction_classifies_duplicate_string_table_entries_by_bytes() {
        use super::super::way_store::{ROLE_STREET, VALUE_NAME};
        use crate::read::wire_fixtures::{Group, block};
        let bytes = block(
            &DUPLICATE_STRINGS,
            &[Group {
                ways: vec![
                    hand_way(1, &[1, 2], &[3, 5]),
                    hand_way(2, &[6, 7], &[8, 5]),
                    hand_way(3, &[1, 2], &[4, 5]),
                    hand_way(4, &[6, 7], &[9, 5]),
                    hand_way(5, &[1, 7], &[8, 5]),
                    hand_way(6, &[6, 2], &[4, 5]),
                ],
                ..Group::default()
            }],
        );
        let (records, _) = extract(&bytes, &crate::idset::IdSet::new());
        let got: Vec<_> = records
            .iter()
            .map(|(id, roles, values, refs)| {
                (*id, *roles, values[VALUE_NAME].clone(), refs.clone())
            })
            .collect();
        let street = |id: i64| {
            (
                id,
                ROLE_STREET,
                Some("Main".to_owned()),
                vec![10 + id, 20 + id],
            )
        };
        // The footways (3, 4, 6) are excluded whichever index spells them.
        assert_eq!(got, [street(1), street(2), street(5)]);
    }

    /// The scoped validator selects which value indices it checks by the
    /// same per-index byte mask, so a value past the string table under a
    /// later duplicate of a used key is refused, while under an unused key
    /// it is skipped.
    #[test]
    fn scoped_validation_checks_values_under_duplicate_keys() {
        use crate::read::wire_fixtures::{Group, block};
        let project = |way: Vec<u8>| {
            let bytes = block(
                &DUPLICATE_STRINGS,
                &[Group {
                    ways: vec![way],
                    ..Group::default()
                }],
            );
            let mut w = super::ExtractWorker {
                spans: Vec::new(),
                framing: None,
                matches: Vec::new(),
                classes: Vec::new(),
                refs_buf: Vec::new(),
                segment: Vec::new(),
                overflow_nodes: Vec::new(),
            };
            super::project_way_blob(
                super::super::InputValidation::Scoped,
                &bytes,
                &mut Vec::new(),
                &mut Vec::new(),
                None,
                &mut w,
            )
        };
        project(hand_way(1, &[1, 10], &[3, 99])).expect("value under an unused key is skipped");
        // The out-of-range value sits under the later `name`, then under the
        // later `highway`.
        for (keys, vals) in [([1, 7], [3, 99]), ([6, 2], [99, 5])] {
            crate::test_support::assert_err_kind!(
                project(hand_way(1, &keys, &vals)),
                crate::ErrorKind::StringtableIndexOutOfBounds { index: 99 },
            );
        }
    }

    /// The last occurrence of a key decides its value, and only the values
    /// a role reads are stored; refs outside the collector's range stay in
    /// the record.
    #[test]
    fn extraction_keeps_last_values_and_every_ref() {
        use super::super::way_store::{VALUE_HOUSENUMBER, VALUE_NAME, VALUE_STREET};
        let mut builder = crate::block_builder::BlockBuilder::new();
        builder.add_way(
            5,
            [
                ("highway", "residential"),
                ("name", "Old"),
                ("name", "New"),
                ("addr:housenumber", "3"),
            ],
            &[-4, 2, 5000, 2],
            None,
        );
        let blob = builder.take().expect("encode").expect("way");
        let (records, referenced) = extract(blob, &crate::idset::IdSet::new());
        assert_eq!(records.len(), 1);
        let (_, _, values, refs) = &records[0];
        assert_eq!(values[VALUE_NAME].as_deref(), Some("New"));
        // A street reads no address values.
        assert_eq!(values[VALUE_HOUSENUMBER], None);
        assert_eq!(values[VALUE_STREET], None);
        assert_eq!(refs, &[-4, 2, 5000, 2]);
        assert!(referenced.get(2));
        assert!(referenced.get(-4), "a negative ref is collected");
        assert!(!referenced.get(4), "not as its magnitude twin");
        assert!(!referenced.get(5000), "above the node-ID bound");
    }

    #[test]
    fn negative_references_spill_and_survive_overflow_insertion() {
        let mut referenced = crate::idset::IdSet::new();
        referenced.pre_allocate(100);
        let mut overflow = Vec::new();
        for id in [-1, 5, i64::MIN, -1] {
            record_referenced_node(&referenced, &mut overflow, 100, id);
        }
        assert_eq!(overflow, vec![-1, i64::MIN, -1]);
        let shared = Mutex::default();
        fold_overflow_nodes(&shared, &mut overflow);
        for id in shared.into_inner().expect("overflow") {
            referenced.insert(id);
        }
        for id in [-1, 5, i64::MIN] {
            assert!(referenced.get(id), "{id}");
        }
        assert!(!referenced.get(1));
    }

    #[test]
    fn indexdata_node_bound_scales_with_input_size() {
        let bound = |claimed, file_len| {
            crate::idset::IdSet::file_bounded_max_id(claimed, file_len, NODE_PREALLOC_IDS_PER_BYTE)
        };
        assert_eq!(bound(i64::MAX, 4096), 4096 * 64);

        let planet_bytes = 80_u64 * 1024 * 1024 * 1024;
        assert_eq!(bound(60_000_000_000, planet_bytes), 60_000_000_000);
        assert_eq!(bound(i64::MAX, u64::MAX), i64::MAX);
    }

    #[test]
    fn references_above_the_dense_bound_survive_overflow_insertion() {
        let mut referenced = crate::idset::IdSet::new();
        referenced.pre_allocate(0);
        let mut overflow = Vec::new();
        let high_id = (1_i64 << 44) + 7;

        record_referenced_node(&referenced, &mut overflow, 0, 0);
        record_referenced_node(&referenced, &mut overflow, 0, high_id);
        record_referenced_node(&referenced, &mut overflow, 0, high_id);
        assert_eq!(overflow, vec![high_id, high_id]);
        let shared = Mutex::default();
        fold_overflow_nodes(&shared, &mut overflow);
        for id in shared.into_inner().expect("overflow") {
            referenced.insert(id);
        }

        assert!(referenced.get(0));
        assert!(referenced.get(high_id));
        // The pre-allocated chunk plus one chunk for the overflow ID.
        assert_eq!(referenced.allocated_chunk_count(), 2);
    }

    #[test]
    fn overflow_batches_release_capacity_and_deduplicate_across_workers() {
        let shared = Mutex::default();
        let referenced = crate::idset::IdSet::new();
        let mut first = Vec::new();
        let mut second = Vec::new();
        let refs = vec![-2; OVERFLOW_COMPACT_MIN];
        record_way_refs(&referenced, &mut first, &shared, 0, 100, &refs);
        assert_eq!(first.capacity(), 0);
        record_way_refs(&referenced, &mut second, &shared, 0, 100, &[3, -2, -3, 101]);
        fold_overflow_nodes(&shared, &mut second);
        assert_eq!(second.capacity(), 0);
        let ids: Vec<_> = shared.into_inner().expect("overflow").into_iter().collect();
        assert_eq!(ids, vec![-3, -2, 3]);
    }
}
