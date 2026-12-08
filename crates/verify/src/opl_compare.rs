//! The element comparison every check that once asked `pbfhogg diff` uses:
//! osmium decodes each side to OPL (`osmium cat -f opl,...`), and the
//! verifier merges the two record streams itself.
//!
//! The merge reads both OPL files once, line by line, keyed by kind and ID
//! in osmium's object order (kind, then ID zero, negative IDs by magnitude,
//! positive IDs by magnitude). [`compare`] requires each stream to ascend
//! strictly in that order, so the pass also certifies, as osmium decodes
//! them, that neither side repeats an object or is out of order: an
//! identical duplicate cannot hide as common. [`compare_sequence`] walks the
//! two streams the same way without that requirement, as osmium diff walks
//! its inputs. A record is the whole OPL line, compared byte for byte. Every identity in only one stream, or in both with unequal
//! lines, is handed to the caller as a [`Group`] and written to a listing
//! (`-` first, `+` second), so classification is the caller's.
//!
//! This judges osmium-decoded records under a [`Policy`], not wire fields:
//! libosmium fills absent metadata with its defaults on both sides,
//! timestamps are whole seconds, coordinates are at 1e-7 degrees, and its
//! OPL writer stops a string at an embedded NUL. OPL escapes the separators
//! (`=`, `,`, space, `@`, `%`), so tag boundaries are part of what is
//! compared, unlike osmium diff's checksum. With `metadata` off the OPL
//! carries no version, timestamp, changeset, user or visibility, which is
//! sound only for non-history files of visible objects; with `locations`
//! off it carries no inline way coordinate.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::error::Error;
use crate::harness::Harness;
use crate::pbf_frames::Origin;
use crate::reference::ToolRun;
use crate::reference_cache::{Key, Summary};
// Decoding identity includes the input stamp and reader suffix. A digest
// alone could coalesce distinct artifacts in name-sensitive fixtures.
use crate::run::Source;

#[path = "opl_compare/derive_roundtrips.rs"]
mod derive_roundtrips;
pub(crate) use derive_roundtrips::DeriveRoundtrips;

/// A file osmium decodes and who wrote it, which decides how a failed
/// decode is judged ([`crate::reference::RunArg::Input`]).
pub(crate) type Operand<'a> = (&'a Path, Origin);

/// What a comparison reads from each object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    /// Version, timestamp, changeset, user and visibility.
    pub metadata: bool,
    /// Inline way-node coordinates (`locations_on_ways=true`).
    pub locations: bool,
}

impl Policy {
    /// Every field osmium decodes.
    pub(crate) const FULL: Self = Self {
        metadata: true,
        locations: true,
    };
    /// Metadata, no inline coordinates.
    pub(crate) const NO_LOCATIONS: Self = Self {
        metadata: true,
        locations: false,
    };
    /// Element content only: tags, coordinates of nodes, refs and members.
    pub(crate) const CONTENT: Self = Self {
        metadata: false,
        locations: false,
    };

    /// The `osmium cat -f` value that decodes under this policy.
    pub(crate) fn format(self) -> String {
        let mut format = String::from("opl");
        if !self.metadata {
            format.push_str(",add_metadata=false");
        }
        if self.locations {
            format.push_str(",locations_on_ways=true");
        }
        format
    }

    /// The comparison of two files: inline coordinates are read when both
    /// headers declare `LocationsOnWays`. A command may drop the declaration
    /// with its coordinates (a re-encode warns `header.way_metadata_loss`),
    /// and a reference tool may write none; where coordinates are a
    /// command's promise, the check holds the declaration itself. Deciding
    /// from the input's declaration instead would fail every documented
    /// drop (sort rewriting a way blob re-encodes it without coordinates),
    /// so a lost declaration is caught by `Harness::judge_way_locations`,
    /// which holds each output's declaration to its command's header rule.
    /// Each file comes with its origin, which decides what a header the
    /// verifier's reader refuses says ([`crate::pbf_frames::Origin`]).
    pub(crate) fn between(
        a: (&Path, crate::pbf_frames::Origin),
        b: (&Path, crate::pbf_frames::Origin),
    ) -> Result<Self, Error> {
        let declares = |(p, origin): (&Path, crate::pbf_frames::Origin)| -> Result<bool, Error> {
            Ok(crate::pbf_frames::header(p, origin)?.optional_feature("LocationsOnWays"))
        };
        Ok(if declares(a)? && declares(b)? {
            Self::FULL
        } else {
            Self::NO_LOCATIONS
        })
    }
}

/// How an identity differs between the two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    FirstOnly,
    SecondOnly,
    Differs,
}

/// One identity the two sides do not hold alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Group {
    pub class: Class,
    /// Node 0, way 1, relation 2.
    pub kind: usize,
    pub id: i64,
}

/// One identity both sides hold, alike or not, with both encoded records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pair<'a> {
    /// Node 0, way 1, relation 2.
    pub kind: usize,
    pub id: i64,
    pub first: &'a [u8],
    pub second: &'a [u8],
}

/// What a merge counted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Merged {
    /// Objects per kind on each side.
    pub first: [u64; 3],
    pub second: [u64; 3],
    pub same: u64,
    pub first_only: u64,
    pub second_only: u64,
    pub differs: u64,
}

impl Merged {
    pub(crate) fn identical(&self) -> bool {
        self.first_only == 0 && self.second_only == 0 && self.differs == 0
    }
}

/// The step label of every merge walk, timed apart from the decodes it reads.
const MERGE_STEP: &str = "opl merge";

struct Entry {
    source: Source,
    policy: Policy,
    path: PathBuf,
    bytes: u64,
    /// Calls currently reading it; a pinned entry is never evicted.
    pins: u32,
    used: u64,
    /// Read by a call that failed: the error names this file, so it is
    /// never evicted or discarded and stays in the kept run directory.
    kept: bool,
    /// The persistent summary key this decoding was made under: planned
    /// before its launch and observed again, unchanged, once the group
    /// settled. `None` when no identity bound it; such a decoding serves
    /// merges but never a stored summary.
    key: Option<Key>,
}

impl Entry {
    fn idle(&self) -> bool {
        self.pins == 0 && !self.kept
    }
}

/// The run's OPL decodings, reused across calls and checks while their
/// source's stamp holds, plus each source's order and counts once some
/// decoding of it was read whole for its keys. Every policy writes the
/// object key (kind and ID) the same, so a scan read under one policy
/// answers order and counts under any. The field-policies check can reuse a
/// FULL decoding for a narrower merge after proving the projection against
/// literal osmium output. Retention is bounded: idle (unpinned) decodings are
/// evicted least recently used down to `tunables::DECODING_BUDGET` bytes
/// after every release, and before every new decode down to the budget less
/// that decode's estimate (all idle ones when the estimate alone exceeds
/// it). The budget bounds retained idle bytes, not the filesystem's
/// headroom for the decode in flight or for other work.
#[derive(Default)]
pub(crate) struct Decodings {
    entries: Vec<Entry>,
    scans: Vec<(Source, Scan)>,
    retained: Vec<Source>,
    tick: u64,
    made: u64,
}

impl Decodings {
    fn idle(&self, entry: &Entry) -> bool {
        entry.idle() && !self.retained.contains(&entry.source)
    }

    fn idle_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|e| self.idle(e))
            .map(|e| e.bytes)
            .sum()
    }

    /// Evict idle entries, least recently used first, until the idle bytes
    /// are at most `limit`.
    fn trim(&mut self, limit: u64) -> Result<(), Error> {
        while self.idle_bytes() > limit {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| self.idle(e))
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.evict(oldest)?;
        }
        Ok(())
    }

    fn evict(&mut self, index: usize) -> Result<(), Error> {
        // Unlinked first: an entry whose file stays is still accounted.
        std::fs::remove_file(&self.entries[index].path)?;
        self.entries.swap_remove(index);
        Ok(())
    }

    fn retire_sequential(&mut self, source: &Source) -> Result<(), Error> {
        if let Some(index) = self.retained.iter().rposition(|s| s == source) {
            self.retained.remove(index);
            while let Some(index) = self
                .entries
                .iter()
                .position(|e| &e.source == source && self.idle(e))
            {
                self.evict(index)?;
            }
        }
        Ok(())
    }

    /// Unpin `paths`, marking them kept when `keep`. An entry larger than
    /// the budget goes as soon as it is idle, before the least recently used
    /// trim, so it never flushes smaller entries only to be evicted itself.
    fn release(&mut self, paths: &[PathBuf], keep: bool) -> Result<(), Error> {
        for path in paths {
            if let Some(e) = self.entries.iter_mut().find(|e| &e.path == path) {
                e.pins = e.pins.saturating_sub(1);
                e.kept |= keep;
            }
        }
        while let Some(i) = self
            .entries
            .iter()
            .position(|e| self.idle(e) && e.bytes > crate::tunables::DECODING_BUDGET)
        {
            self.evict(i)?;
        }
        self.trim(crate::tunables::DECODING_BUDGET)
    }

    /// Record `scan` as the order and counts of `source`.
    fn record(&mut self, source: Source, scan: Scan) {
        if !self.scans.iter().any(|(s, _)| *s == source) {
            self.scans.push((source, scan));
        }
    }

    /// The persistent key of the decoding at `path`, if it has one.
    fn key_of(&self, path: &Path) -> Option<Key> {
        self.entries
            .iter()
            .find(|e| e.path == path)
            .and_then(|e| e.key.clone())
    }

    /// Record `scan` as the order and counts of the source `path` decodes.
    fn publish(&mut self, path: &Path, scan: Scan) {
        let Some(source) = self
            .entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.source.clone())
        else {
            return;
        };
        if !self.scans.iter().any(|(s, _)| *s == source) {
            self.scans.push((source, scan));
        }
    }

    /// Remove every retained decoding at the end of the run, except those a
    /// failed call kept as evidence.
    pub(crate) fn discard(&mut self) {
        for entry in self.entries.drain(..).filter(|e| !e.kept) {
            if let Err(e) = std::fs::remove_file(&entry.path) {
                crate::output::error(&format!(
                    "cannot remove the decoding {}: {e}",
                    entry.path.display()
                ));
            }
        }
    }
}

/// Retain a sequential operand that multi-extract will read more than once.
/// Registration does not decode anything, so each pass keeps its tool and
/// verdict order, including the summary shortcuts.
pub(super) fn retain_sequential(harness: &mut Harness, pbf: &Path) -> Result<Source, Error> {
    harness.run.watch(pbf)?;
    let source = Source::of(pbf)?;
    harness.run.decodings.retained.push(source.clone());
    Ok(source)
}

/// Retire an operand after its final comparison. Other registered aliases
/// can still read its decodings, and pins and failure evidence survive.
/// Dropping the protection alone brought Germany's cold peak from 16.22 GB
/// to 15.91 GB. Removing the completed decodings brought it to 13.59 GB.
pub(super) fn retire_sequential(harness: &mut Harness, source: &Source) -> Result<(), Error> {
    harness.run.decodings.retire_sequential(source)
}

/// Unregister the strategy's remaining operands on success, error or interruption.
pub(super) fn with_sequential_decodings<T>(
    harness: &mut Harness,
    work: impl FnOnce(&mut Harness) -> Result<T, Error>,
) -> Result<T, Error> {
    let retained = harness.run.decodings.retained.len();
    let result = work(harness);
    harness.run.decodings.retained.truncate(retained);
    let released = harness.run.decodings.release(&[], false);
    match (result, released) {
        (Err(error), Err(cleanup)) => {
            harness.msg(&format!("  decoding cleanup failed: {cleanup}"));
            Err(error)
        }
        (result, released) => released.and(result),
    }
}

/// The pinned retained decoding of `pbf` under `policy`, if any. A reuse is
/// still an observation of `pbf`: it is watched, every watched input
/// revalidated and the lifecycle checkpointed, as a launch would, and all
/// of that happens before the pin is taken, so a failed validation leaves
/// no pin behind.
fn acquire_hit(
    harness: &mut Harness,
    pbf: &Path,
    policy: Policy,
) -> Result<Option<PathBuf>, Error> {
    // Watched before the stat that picks the entry: a replacement between
    // the two fails the revalidation below instead of being blessed.
    harness.run.watch(pbf)?;
    let source = Source::of(pbf)?;
    let Some(path) = harness
        .run
        .decodings
        .entries
        .iter()
        .find(|e| e.source == source && e.policy == policy)
        .map(|e| e.path.clone())
    else {
        return Ok(None);
    };
    harness.run.revalidate()?;
    harness.checkpoint()?;
    harness.run.decodings.tick += 1;
    let tick = harness.run.decodings.tick;
    if let Some(e) = harness
        .run
        .decodings
        .entries
        .iter_mut()
        .find(|e| e.path == path)
    {
        e.pins += 1;
        e.used = tick;
    }
    harness.msg(&format!(
        "  {}: reusing the run's OPL decoding {}",
        pbf.display(),
        path.display()
    ));
    Ok(Some(path))
}

/// The decode a persistent summary key describes: `osmium cat` of `pbf`
/// under `policy`, its output named `decoding.opl`. The launch writes a
/// numbered name in the run's store instead; osmium picks the OPL writer
/// from `-f`, never from the output's name, so both decode the same bytes.
/// It is never launched and the origin is not keyed, so the origin it
/// declares judges nothing.
fn key_run(pbf: &Path, policy: Policy) -> ToolRun {
    decode_run((pbf, Origin::Other), policy)
        .output(Path::new("decoding.opl"))
        .arg("--overwrite")
}

fn decode_run((pbf, origin): Operand<'_>, policy: Policy) -> ToolRun {
    ToolRun::osmium("opl-compare.1")
        .arg("cat")
        .input(pbf, origin)
        .args(&["-f", &policy.format(), "-o"])
        .uncached()
}

/// Give each settled decoding at `opls` its planned key when the identity,
/// observed again without a reprobe, still gives the same full key text.
fn seal_keys(
    harness: &mut Harness,
    planned: Option<Vec<Key>>,
    key_runs: &[ToolRun],
    opls: &[&Path],
) -> Result<(), Error> {
    let Some(planned) = planned else {
        return Ok(());
    };
    let Some(again) = harness.summary_keys(key_runs, false)? else {
        return Ok(());
    };
    for ((planned, again), opl) in planned.into_iter().zip(again).zip(opls) {
        if planned == again
            && let Some(e) = harness
                .run
                .decodings
                .entries
                .iter_mut()
                .find(|e| e.path == *opl)
        {
            e.key = Some(planned);
        }
    }
    Ok(())
}

/// Publish `summary` for the decoding at `decoding`, under the key its
/// bytes were made under; a decoding with no key publishes nothing.
fn publish_summary(harness: &mut Harness, decoding: &Path, summary: &Summary) -> Result<(), Error> {
    match harness.run.decodings.key_of(decoding) {
        Some(key) => harness.publish_summary(&key, summary),
        None => Ok(()),
    }
}

/// The summary of the decoding of `pbf` under `policy`, made (or reused
/// from the run's store) and scanned whole, when its key is `key`: the key
/// the caller looked up under, so both summaries of a comparison name one
/// tool binding. `None` when the decoding has another key or none, or when
/// the scan meets a read or parse error; the full merge then reports it.
fn scanned(
    harness: &mut Harness,
    pbf: Operand<'_>,
    policy: Policy,
    key: &Key,
) -> Result<Option<Summary>, Error> {
    decoded(harness, pbf, policy, |harness, path| {
        if harness.run.decodings.key_of(path).as_ref() != Some(key) {
            return Ok(None);
        }
        let Ok((ordered, counts, summary)) = harness.timed("opl summary scan", || scan_order(path))
        else {
            return Ok(None);
        };
        harness
            .run
            .decodings
            .publish(path, Scan { ordered, counts });
        publish_summary(harness, path, &summary)?;
        Ok(Some(summary))
    })
}

/// Whether anything later in the run reads a comparison operand's OPL
/// records. Only the caller knows: a [`Use::Last`] operand may be decided
/// from a streamed decode that leaves no file behind, a [`Use::Shared`] one
/// keeps the file-backed decode a later merge, projection or evidence
/// read can reuse.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Use {
    /// No later reader needs this operand's records once the comparison
    /// passes; its order and counts stay recorded for the run.
    Last,
    /// A later comparison, projection or aliasing operand may read the
    /// decoding, or the comparison normally passes with differences.
    Shared,
}

/// The summary of the missing side of a one-hit strict comparison whose
/// stored side is `other`: streamed first when the side is [`Use::Last`],
/// else (and whenever the stream does not decide) [`scanned`].
fn one_hit(
    harness: &mut Harness,
    side: Operand<'_>,
    policy: Policy,
    key: &Key,
    (other, usage): (&Summary, Use),
) -> Result<Option<Summary>, Error> {
    if usage == Use::Last
        && let Some(summary) = streamed_match(harness, side, policy, key, other)?
    {
        return Ok(Some(summary));
    }
    scanned(harness, side, policy, key)
}

/// Decode `pbf` under `policy` to osmium's stdout and summarize the pipe,
/// returning the summary only when it decides the comparison: complete,
/// nonempty, strictly ordered and equal to `other`, with `key`, the key the
/// caller looked `other` up beside, observed again once the child settled.
/// Only then is it published under `key`. Any other outcome is forgotten,
/// with nothing published or recorded, so [`scanned`] makes and owns the
/// file-backed reading, its evidence and the run's scan exactly as without
/// the stream. A settled refusal is raised as the file-backed decode would
/// raise it. A side with a decoding in the store, or a source multi-extract
/// retains, never streams; an empty `other` would make a silent exit look
/// like a valid empty stream, so it never streams either.
fn streamed_match(
    harness: &mut Harness,
    (pbf, origin): Operand<'_>,
    policy: Policy,
    key: &Key,
    other: &Summary,
) -> Result<Option<Summary>, Error> {
    if other.counts == [0; 3] {
        return Ok(None);
    }
    harness.run.watch(pbf)?;
    let source = Source::of(pbf)?;
    let store = &harness.run.decodings;
    if store.retained.contains(&source)
        || store
            .entries
            .iter()
            .any(|e| e.source == source && e.policy == policy)
    {
        return Ok(None);
    }
    let Some(summary) = stream_decode(harness, (pbf, origin), policy, Some(key), |second| {
        let mut second = second;
        if second.reader.fill_buf().ok()?.is_empty() {
            return None;
        }
        summarize(second).ok()
    })?
    else {
        return Ok(None);
    };
    if !(summary.ordered && summary == *other) {
        return Ok(None);
    }
    harness.publish_summary(key, &summary)?;
    Ok(Some(summary))
}

/// A strict comparison of `first` and `second` under `policy` decided from
/// their decodings' stored summaries, without a merge: both summaries under
/// one tool binding, both strictly ordered, with equal counts and equal
/// whole-stream digests. With one summary stored, the other side alone is
/// decoded ([`one_hit`]): streamed when `uses` says nothing later reads its
/// records, else to a file and scanned. In the Denmark one-hit trial the
/// saved decode and paired read outweighed the fresh scan. Any other outcome
/// is `None` and the merge reports differences, disorder or decoding errors.
/// A pass writes an empty `listing`.
fn by_summaries(
    harness: &mut Harness,
    first_side: Operand<'_>,
    second_side: Operand<'_>,
    listing: &Path,
    policy: Policy,
    uses: [Use; 2],
) -> Result<Option<Merged>, Error> {
    let (first, second) = (first_side.0, second_side.0);
    harness.run.watch(first)?;
    harness.run.watch(second)?;
    let runs = [key_run(first, policy), key_run(second, policy)];
    let Some(keys) = harness.summary_keys(&runs, true)? else {
        return Ok(None);
    };
    let (a, b) = match (harness.summary(&keys[0]), harness.summary(&keys[1])) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) if a.ordered => {
            match one_hit(harness, second_side, policy, &keys[1], (&a, uses[1]))? {
                Some(b) => (a, b),
                None => return Ok(None),
            }
        }
        (None, Some(b)) if b.ordered => {
            match one_hit(harness, first_side, policy, &keys[0], (&b, uses[0]))? {
                Some(a) => (a, b),
                None => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    if !(a.ordered && b.ordered && a == b) {
        return Ok(None);
    }
    harness.run.revalidate()?;
    harness.checkpoint()?;
    File::create(listing)?;
    for (pbf, s) in [(first, &a), (second, &b)] {
        let source = Source::of(pbf)?;
        harness.run.decodings.record(
            source,
            Scan {
                ordered: true,
                counts: s.counts,
            },
        );
    }
    let merged = Merged {
        first: a.counts,
        second: b.counts,
        same: a.counts.iter().sum(),
        ..Merged::default()
    };
    harness.msg(&format!(
        "  OPL comparison {}: decided by equal decoding summaries (xxh3-128 {}), same={}",
        listing.display(),
        a.digest,
        merged.same
    ));
    Ok(Some(merged))
}

type PendingDecode<'a> = (Source, Policy, Operand<'a>, Vec<usize>);

/// Decode every operand of `sides` whose slot is still empty, as one launch
/// group: the osmium decodes run together, so a comparison's decode wall is
/// its slowest operand's, not their sum. Operands of one source and policy
/// (one file twice, or hard links of one inode) share a single decode, with
/// a pin per slot. Every operand's path is watched, aliases included, and
/// each must still have the stamp its decode was planned under once the
/// group has settled. Each decode is registered and its slot filled as soon
/// as it is judged, so an earlier operand's decoding is held, and kept as
/// evidence, when a later one fails.
fn acquire_missing(
    harness: &mut Harness,
    sides: &[(Operand<'_>, Policy)],
    slots: &mut [Option<PathBuf>],
    project: bool,
) -> Result<(), Error> {
    // Each unique missing (source, policy), with the slots it fills. One
    // source is one file, written by one producer, so its operands share
    // the origin the first of them names.
    let mut plan: Vec<PendingDecode<'_>> = Vec::new();
    // Each missing operand's own planned source. The watch comes first, so
    // a replacement between it and the stat makes the next revalidation
    // fail rather than bless the new file.
    let mut planned: Vec<(usize, Source)> = Vec::new();
    for (i, (((pbf, origin), policy), slot)) in sides.iter().zip(slots.iter()).enumerate() {
        if slot.is_some() {
            continue;
        }
        harness.run.watch(pbf)?;
        let source = Source::of(pbf)?;
        planned.push((i, source.clone()));
        match plan
            .iter_mut()
            .find(|(s, p, _, _)| *s == source && p == policy)
        {
            Some((_, _, _, fills)) => fills.push(i),
            None => plan.push((source, *policy, (pbf, *origin), vec![i])),
        }
    }
    if plan.is_empty() {
        return Ok(());
    }
    let estimate = plan.iter().fold(0_u64, |sum, (source, ..)| {
        sum.saturating_add(
            source
                .size_bytes()
                .saturating_mul(crate::tunables::OPL_EXPANSION),
        )
    });
    harness
        .run
        .decodings
        .trim(crate::tunables::DECODING_BUDGET.saturating_sub(estimate))?;
    if project && project_missing(harness, &plan, slots)? {
        return validate_planned(harness, sides, planned);
    }
    // Each decode's persistent key, planned before the launch under one
    // identity observation; it is kept below only if the same observation,
    // made again once the group settled, still gives it.
    let key_runs: Vec<ToolRun> = plan
        .iter()
        .map(|(_, policy, (pbf, _), _)| key_run(pbf, *policy))
        .collect();
    let planned_keys = harness.summary_keys(&key_runs, true)?;
    let dir = harness.run.dir.join("decodings");
    std::fs::create_dir_all(&dir)?;
    let mut runs = Vec::with_capacity(plan.len());
    for (_, policy, operand, _) in &plan {
        harness.run.decodings.made += 1;
        let opl = dir.join(format!("{}.opl", harness.run.decodings.made));
        let run = decode_run(*operand, *policy)
            .output(&opl)
            .arg("--overwrite");
        runs.push((run, opl.with_extension("stdout"), opl));
    }
    let group: Vec<(&ToolRun, &Path)> = runs
        .iter()
        .map(|(run, sink, _)| (run, sink.as_path()))
        .collect();
    let captured = harness.reference_group(&group)?;
    for ((source, policy, (pbf, _), fills), (captured, (_, sink, opl))) in
        plan.into_iter().zip(captured.into_iter().zip(runs.iter()))
    {
        let captured = captured?;
        harness.require_success(&captured, "osmium cat to OPL")?;
        // A successful decode's stdout is no evidence; a failed one's stays.
        std::fs::remove_file(sink)?;
        // The stamp the decode was keyed under must still be the file's.
        if Source::of(pbf)? != source {
            return Err(Error::Environment(format!(
                "{} changed while osmium decoded it",
                pbf.display()
            )));
        }
        pin_decoding(
            &mut harness.run.decodings,
            source,
            policy,
            opl,
            fills,
            slots,
        )?;
    }
    let opls: Vec<&Path> = runs.iter().map(|(_, _, opl)| opl.as_path()).collect();
    seal_keys(harness, planned_keys, &key_runs, &opls)?;
    validate_planned(harness, sides, planned)
}

fn pin_decoding(
    store: &mut Decodings,
    source: Source,
    policy: Policy,
    path: &Path,
    fills: Vec<usize>,
    slots: &mut [Option<PathBuf>],
) -> Result<(), Error> {
    let bytes = std::fs::metadata(path)?.len();
    let pins = u32::try_from(fills.len()).map_err(|e| Error::tool(e.to_string()))?;
    store.tick += 1;
    store.entries.push(Entry {
        source,
        policy,
        path: path.to_path_buf(),
        bytes,
        pins,
        used: store.tick,
        kept: false,
        key: None,
    });
    for i in fills {
        slots[i] = Some(path.to_path_buf());
    }
    Ok(())
}

fn validate_planned(
    harness: &Harness,
    sides: &[(Operand<'_>, Policy)],
    planned: Vec<(usize, Source)>,
) -> Result<(), Error> {
    // Aliases: every operand, not only the one osmium read, must still be
    // the source its slot's decoding was planned from.
    for (i, source) in planned {
        let pbf = sides[i].0.0;
        if Source::of(pbf)? != source {
            return Err(Error::Environment(format!(
                "{} changed while acquiring its OPL decoding",
                pbf.display()
            )));
        }
    }
    harness.run.revalidate()
}

/// Project only when every missing operand has a retained FULL decoding.
/// A mixed group keeps its concurrent literal launches. No projected file
/// is installed until all its siblings are ready, so an unsupported record
/// can fall back to the entire literal group in the original order.
fn project_missing(
    harness: &mut Harness,
    plan: &[PendingDecode<'_>],
    slots: &mut [Option<PathBuf>],
) -> Result<bool, Error> {
    let full: Option<Vec<_>> = plan
        .iter()
        .map(|(source, policy, _, _)| {
            (!policy.locations).then_some(())?;
            harness
                .run
                .decodings
                .entries
                .iter()
                .find(|entry| entry.source == *source && entry.policy == Policy::FULL)
                .map(|entry| entry.path.clone())
        })
        .collect();
    let Some(full) = full else {
        return Ok(false);
    };
    harness.run.revalidate()?;
    let dir = harness.run.dir.join("decodings");
    let mut paths = Vec::with_capacity(full.len());
    for (input, (_, policy, _, _)) in full.iter().zip(plan) {
        harness.checkpoint()?;
        harness.run.decodings.made += 1;
        let path = dir.join(format!("{}.opl", harness.run.decodings.made));
        let ok = harness.timed("opl policy projection", || {
            project_full(input, &path, *policy)
        })?;
        paths.push(path);
        if !ok {
            for path in paths {
                std::fs::remove_file(path)?;
            }
            return Ok(false);
        }
    }
    for ((source, policy, _, fills), path) in plan.iter().zip(paths) {
        pin_decoding(
            &mut harness.run.decodings,
            source.clone(),
            *policy,
            &path,
            fills.clone(),
            slots,
        )?;
    }
    Ok(true)
}

/// Run `work` over pinned decodings of `sides` (each a file and its
/// policy), releasing them after. Retained decodings are pinned first, in
/// side order, and only then are the missing ones made, together as one
/// launch group, so no operand is evicted to make room for another. When an acquire or `work` fails, each
/// decoding acquired is kept: never evicted or discarded, so the path an
/// error names stays in the kept run directory, and the failure stays the
/// one raised. `work` returns whether its outcome, though `Ok`, is a failure
/// whose decodings are kept too.
pub(super) fn with_decodings<T>(
    harness: &mut Harness,
    sides: &[(Operand<'_>, Policy)],
    work: impl FnOnce(&mut Harness, &[PathBuf]) -> Result<(T, bool), Error>,
) -> Result<T, Error> {
    with_decoding_mode(harness, sides, false, work)
}

fn with_decoding_mode<T>(
    harness: &mut Harness,
    sides: &[(Operand<'_>, Policy)],
    project: bool,
    work: impl FnOnce(&mut Harness, &[PathBuf]) -> Result<(T, bool), Error>,
) -> Result<T, Error> {
    let mut slots: Vec<Option<PathBuf>> = vec![None; sides.len()];
    let acquired = acquire_pins(harness, sides, &mut slots, project);
    let held: Vec<PathBuf> = slots.into_iter().flatten().collect();
    let outcome = acquired.and_then(|()| work(harness, &held));
    release_decodings(harness, &held, outcome)
}

fn acquire_pins(
    harness: &mut Harness,
    sides: &[(Operand<'_>, Policy)],
    slots: &mut [Option<PathBuf>],
    project: bool,
) -> Result<(), Error> {
    for (((path, _), policy), slot) in sides.iter().zip(slots.iter_mut()) {
        *slot = acquire_hit(harness, path, *policy)?;
    }
    acquire_missing(harness, sides, slots, project)?;
    // A stop during placement or staging cleanup is seen before the walk.
    harness.checkpoint()
}

fn release_decodings<T>(
    harness: &mut Harness,
    held: &[PathBuf],
    outcome: Result<(T, bool), Error>,
) -> Result<T, Error> {
    let keep = outcome.as_ref().map_or(true, |(_, failed)| *failed);
    if keep {
        for path in held {
            harness.msg(&format!("  decoding kept: {}", path.display()));
        }
    }
    let released = harness.run.decodings.release(held, keep);
    if let (Err(cleanup), Err(_) | Ok((_, true))) = (&released, &outcome) {
        // The comparison's failure stays the one raised.
        harness.msg(&format!("  decoding cleanup failed: {cleanup}"));
    }
    let (value, _) = outcome?;
    released?;
    Ok(value)
}

/// `read` over the OPL decoding of `pbf` under `policy`, from the run's
/// store; kept on failure.
pub(crate) fn decoded<T>(
    harness: &mut Harness,
    pbf: Operand<'_>,
    policy: Policy,
    read: impl FnOnce(&mut Harness, &Path) -> Result<T, Error>,
) -> Result<T, Error> {
    with_decodings(harness, &[(pbf, policy)], |h, held| {
        Ok((read(h, &held[0])?, false))
    })
}

/// Materialize or pin the raw decoding for a failed check's evidence.
pub(crate) fn keep_decoding(
    harness: &mut Harness,
    pbf: Operand<'_>,
    policy: Policy,
) -> Result<(), Error> {
    with_decodings(harness, &[(pbf, policy)], |_, _| Ok(((), true)))
}

/// Compare `first` with `second` under `policy`: both decoded to OPL beside
/// `listing`, merged, every [`Group`] handed to `each` in object order and
/// written to `listing`. The decodings are the run's ([`Decodings`]); on an
/// error both are kept in the run's store for diagnosis. A stream out of strict order, an ID that is not a
/// signed 64-bit decimal or a line that is not an object is an error naming
/// the file. `uses` says which operands a later reader still needs
/// ([`Use`]).
pub(crate) fn compare(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    (policy, uses): (Policy, [Use; 2]),
    each: impl FnMut(Group),
) -> Result<Merged, Error> {
    if let Some(merged) = by_summaries(harness, first, second, listing, policy, uses)? {
        return Ok(merged);
    }
    walk(harness, first, second, listing, policy, true, each, |_| {})
}

/// [`compare`] always by the full merge, never from stored summaries: for
/// a check whose subject is the merge itself (field-policies).
pub(crate) fn compare_merged(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    policy: Policy,
    each: impl FnMut(Group),
) -> Result<Merged, Error> {
    walk_keyed(
        harness,
        first,
        second,
        listing,
        policy,
        true,
        each,
        |_| {},
        None,
        true,
    )
}

/// [`compare`] for streams in any order: the merge walk advances the side
/// whose current key is lower and pairs equal keys, but no stream is held to
/// ascend. No first-only, second-only or differing record then means the two
/// record sequences are equal element by element, whatever their order (the
/// walk consumed one equal line from each side at every step); only
/// first-only records mean the second sequence is a subsequence of the
/// first. Neither holds for a key-ordered reading of the counts beyond that.
pub(crate) fn compare_sequence(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    policy: Policy,
    each: impl FnMut(Group),
) -> Result<Merged, Error> {
    compare_sequence_paired(harness, first, second, listing, policy, each, |_| {})
}

/// [`compare_sequence`], also handing every paired identity, alike or not,
/// to `paired` in walk order with both records.
pub(crate) fn compare_sequence_paired(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    policy: Policy,
    each: impl FnMut(Group),
    paired: impl FnMut(Pair<'_>),
) -> Result<Merged, Error> {
    walk(harness, first, second, listing, policy, false, each, paired)
}

/// [`compare`], also handing every paired identity, alike or not, to
/// `paired` in object order with both records. Never decided from plain
/// summaries: the caller's subject is the pairs. Also returns each side's
/// decoding key, when its decode was sealed under one (never under
/// `--fresh-reference`), so the caller may publish its own reading of the
/// decodings it walked ([`Harness::publish_summary_of`]).
pub(crate) fn compare_paired(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    policy: Policy,
    each: impl FnMut(Group),
    paired: impl FnMut(Pair<'_>),
) -> Result<(Merged, [Option<Key>; 2]), Error> {
    let mut keys = [None, None];
    let merged = walk_keyed(
        harness,
        first,
        second,
        listing,
        policy,
        true,
        each,
        paired,
        Some(&mut keys),
        false,
    )?;
    Ok((merged, keys))
}

/// The persistent keys the decodings of `files` under `policy` would be
/// sealed under, planned now under one tool-identity observation, each file
/// watched first: what a check looks its own stored readings up under before
/// deciding whether to decode at all. `None` under `--fresh-reference` or
/// when the identity is unavailable.
pub(crate) fn planned_keys(
    harness: &mut Harness,
    files: &[&Path],
    policy: Policy,
) -> Result<Option<Vec<Key>>, Error> {
    for file in files {
        harness.run.watch(file)?;
    }
    let runs: Vec<ToolRun> = files.iter().map(|f| key_run(f, policy)).collect();
    harness.summary_keys(&runs, true)
}

/// One side's order as a judged walk read it: whether its objects strictly
/// ascend in object order, and its object count per kind, both over the
/// whole stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scan {
    pub ordered: bool,
    pub counts: [u64; 3],
}

/// What a judged walk ([`compare_judged`]) found.
#[derive(Debug)]
pub(crate) struct Walked {
    /// Each side's order and counts. An `Err` is a read or parse error met
    /// while draining that side after the other stepped down: that side has
    /// no whole-stream judgment.
    pub scans: [Result<Scan, Error>; 2],
    /// The comparison, or on a step-down the error the strict walk raises at
    /// the cursor that stepped down, exactly as [`compare`] raises it. The
    /// listing is then a prefix and both OPL decodings are kept.
    pub merged: Result<Merged, Error>,
    /// A failure to flush the prefix listing after a step-down, for the
    /// detail; the cursor error stays the one raised.
    pub listing_note: Option<String>,
}

/// [`compare`], also judging each side's order from the same decodings, so
/// no caller pays a separate decode for an order verdict. A clean merge
/// gives both sides ordered with the merge's counts. At the first step-down
/// the walk saves the error [`compare`] would raise at that cursor, stops
/// pairing (no further `each`, no further listing lines), and drains each
/// side to its end for its order and counts. A read or parse error before
/// any step-down is raised as [`compare`] raises it, with no judgment.
pub(crate) fn compare_judged(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    (policy, uses): (Policy, [Use; 2]),
    each: impl FnMut(Group),
) -> Result<Walked, Error> {
    if let Some(merged) = by_summaries(harness, first, second, listing, policy, uses)? {
        return Ok(ordered_walk(merged));
    }
    let sides = [(first, policy), (second, policy)];
    with_decodings(harness, &sides, |harness, held| {
        let (a, b) = (&held[0], &held[1]);
        let (walked, summaries) =
            harness.timed(MERGE_STEP, || merge_judged(a, b, listing, each))?;
        for (path, scan) in [a, b].into_iter().zip(&walked.scans) {
            if let Ok(scan) = scan {
                harness.run.decodings.publish(path, *scan);
            }
        }
        for (path, summary) in [a, b].into_iter().zip(&summaries) {
            if let Some(summary) = summary {
                publish_summary(harness, path, summary)?;
            }
        }
        if let Ok(merged) = &walked.merged {
            log_merge(harness, listing, merged);
        }
        let failed = walked.merged.is_err();
        Ok((walked, failed))
    })
}

fn ordered_walk(merged: Merged) -> Walked {
    let scan = |counts| {
        Ok(Scan {
            ordered: true,
            counts,
        })
    };
    Walked {
        scans: [scan(merged.first), scan(merged.second)],
        merged: Ok(merged),
        listing_note: None,
    }
}

/// The judged strict merge with a verifier-written second operand. Only
/// the first side is an osmium decode whose summary can be published.
pub(crate) fn compare_judged_with_opl(
    harness: &mut Harness,
    first: Operand<'_>,
    listing: &Path,
    policy: Policy,
    basis: Option<(&Basis, Policy)>,
    expected: impl FnOnce(&mut Harness) -> Result<PathBuf, Error>,
) -> Result<Walked, Error> {
    if let Some((basis, source_policy)) = basis
        && let Some(merged) = sequence_by_summary(
            harness,
            basis,
            first.0,
            listing,
            (source_policy, policy),
            true,
            unchanged(basis),
        )?
    {
        return Ok(ordered_walk(merged));
    }
    let expected = expected(harness)?;
    with_decodings(harness, &[(first, policy)], |harness, held| {
        let a = &held[0];
        let (walked, [summary, _]) =
            harness.timed(MERGE_STEP, || merge_judged(a, &expected, listing, |_| {}))?;
        if let Ok(scan) = walked.scans[0] {
            harness.run.decodings.publish(a, scan);
        }
        if let Some(summary) = summary {
            publish_summary(harness, a, &summary)?;
        }
        if let Ok(merged) = &walked.merged {
            log_merge(harness, listing, merged);
        }
        let failed = walked.merged.is_err();
        Ok((walked, failed))
    })
}

pub(super) fn log_merge(harness: &mut Harness, listing: &Path, merged: &Merged) {
    harness.msg(&format!(
        "  OPL merge {}: same={} first-only={} second-only={} differs={}",
        listing.display(),
        merged.same,
        merged.first_only,
        merged.second_only,
        merged.differs
    ));
}

#[allow(clippy::too_many_arguments)]
fn walk(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    policy: Policy,
    strict: bool,
    each: impl FnMut(Group),
    paired: impl FnMut(Pair<'_>),
) -> Result<Merged, Error> {
    walk_keyed(
        harness, first, second, listing, policy, strict, each, paired, None, false,
    )
}

/// [`walk`], also filling `keys` with each decoding's sealed key.
#[allow(clippy::too_many_arguments)]
fn walk_keyed(
    harness: &mut Harness,
    first: Operand<'_>,
    second: Operand<'_>,
    listing: &Path,
    policy: Policy,
    strict: bool,
    each: impl FnMut(Group),
    paired: impl FnMut(Pair<'_>),
    keys: Option<&mut [Option<Key>; 2]>,
    project: bool,
) -> Result<Merged, Error> {
    let sides = [(first, policy), (second, policy)];
    // The listing holds every differing record from both sides, so a
    // completed merge keeps no decoding beside it, even when they differ.
    with_decoding_mode(harness, &sides, project, |harness, held| {
        let (a, b) = (&held[0], &held[1]);
        let (merged, summaries) =
            harness.timed(MERGE_STEP, || merge(a, b, listing, strict, each, paired))?;
        if let Some(keys) = keys {
            *keys = [
                harness.run.decodings.key_of(a),
                harness.run.decodings.key_of(b),
            ];
        }
        for (path, summary) in [a, b].into_iter().zip(&summaries) {
            publish_summary(harness, path, summary)?;
        }
        if strict {
            // A completed strict merge read both sides whole, ascending.
            for (path, counts) in [(a, merged.first), (b, merged.second)] {
                harness.run.decodings.publish(
                    path,
                    Scan {
                        ordered: true,
                        counts,
                    },
                );
            }
        }
        log_merge(harness, listing, &merged);
        Ok((merged, false))
    })
}

/// Whether `pbf`'s objects strictly ascend in osmium's object order as
/// osmium decodes them, and its object count per kind: the run's recorded
/// scan of `pbf` when some decoding of it was already read whole for its
/// keys (under any policy, since every policy writes the key alike), else a
/// key scan of a retained decoding under any policy, else of a new one with
/// no metadata and no inline coordinates; on failure that decoding is kept.
/// `osmium fileinfo -e` does not stand in: it would be a second whole-file
/// read beside the decoding the caller compares, judging order on its own
/// decoding rather than that one. (Its `-j` report also refuses any file
/// holding no located node; `crate::verify_fileinfo` reads the text report,
/// which does not.)
pub(crate) fn order(harness: &mut Harness, pbf: Operand<'_>) -> Result<(bool, [u64; 3]), Error> {
    order_as(harness, pbf, Policy::CONTENT)
}

/// [`order`], decoding under `cold` when no scan, stored summary or
/// retained decoding of `pbf` answers: for a caller that decodes `pbf` under
/// `cold` next, which then reuses the run's decoding while it is retained.
pub(crate) fn order_as(
    harness: &mut Harness,
    operand: Operand<'_>,
    cold: Policy,
) -> Result<(bool, [u64; 3]), Error> {
    let pbf = operand.0;
    // Watched before the stat that picks a scan: a replacement between the
    // two fails the revalidation instead of being blessed.
    harness.run.watch(pbf)?;
    let source = Source::of(pbf)?;
    if let Some(scan) = harness
        .run
        .decodings
        .scans
        .iter()
        .find(|(s, _)| *s == source)
        .map(|(_, scan)| *scan)
    {
        harness.run.revalidate()?;
        harness.checkpoint()?;
        harness.msg(&format!(
            "  {}: order and counts from the run's earlier reading of its decoding",
            pbf.display()
        ));
        return Ok((scan.ordered, scan.counts));
    }
    // A stored summary of any policy: every policy writes the object keys
    // alike, so a successful whole decoding under one answers order and
    // counts under all.
    let runs = [Policy::CONTENT, Policy::NO_LOCATIONS, Policy::FULL].map(|p| key_run(pbf, p));
    if let Some(keys) = harness.summary_keys(&runs, true)?
        && let Some(stored) = keys.iter().find_map(|k| harness.summary(k))
    {
        harness.run.revalidate()?;
        harness.checkpoint()?;
        let scan = Scan {
            ordered: stored.ordered,
            counts: stored.counts,
        };
        harness.run.decodings.record(source, scan);
        harness.msg(&format!(
            "  {}: order and counts from a stored summary of its decoding",
            pbf.display()
        ));
        return Ok((scan.ordered, scan.counts));
    }
    let policy = harness
        .run
        .decodings
        .entries
        .iter()
        .find(|e| e.source == source)
        .map_or(cold, |e| e.policy);
    decoded(harness, operand, policy, |harness, path| {
        let (ordered, counts, summary) = harness.timed("opl order scan", || scan_order(path))?;
        harness
            .run
            .decodings
            .publish(path, Scan { ordered, counts });
        publish_summary(harness, path, &summary)?;
        Ok((ordered, counts))
    })
}

/// The key scan of [`order`] over one OPL file, with its summary.
fn scan_order(opl: &Path) -> Result<(bool, [u64; 3], Summary), Error> {
    let summary = summarize(Stream::open(opl)?)?;
    Ok((summary.ordered, summary.counts, summary))
}

fn summarize(mut stream: Stream<impl std::io::Read>) -> Result<Summary, Error> {
    while stream.read_record()?.is_some() {}
    Ok(stream.summary())
}

/// Whether a record can stand in for its plain PBF roundtrip. The reader
/// has already normalized metadata and strings to libosmium's own types
/// and OPL uses the same NUL-terminated strings as the PBF writer. The
/// writer stores decoded node and requested way coordinates at the
/// reader's 1e-7 degree precision, including its undefined sentinel.
/// Plain PBF omits visibility, though: a deleted object decodes as visible.
/// Also defer to the writer if regrouping dense nodes can overflow an ID
/// delta. Checking every adjacency covers any block split the writer picks.
#[derive(Default)]
pub(crate) struct PlainPbf {
    last_node: i64,
}

impl PlainPbf {
    pub(crate) fn preserves(&mut self, (kind, id): (usize, i64), line: &[u8]) -> bool {
        let delta_fits = kind != 0
            || id
                .checked_sub(std::mem::replace(&mut self.last_node, id))
                .is_some();
        // With metadata enabled, the OPL writer emits ID, version and
        // visibility in that order, before free text or escaped fields.
        delta_fits && line.splitn(4, |&b| b == b' ').nth(2) == Some(b"dV")
    }
}

/// A strict key scan with the additional proof that a plain PBF write
/// preserves the visible record sequence under this comparison policy.
pub(crate) fn ordered_plain_pbf(
    harness: &mut Harness,
    pbf: Operand<'_>,
    policy: Policy,
) -> Result<bool, Error> {
    const OBSERVATION: &str = "ordered-plain-pbf 1";
    harness.run.watch(pbf.0)?;
    let source = Source::of(pbf.0)?;
    if harness
        .run
        .decodings
        .scans
        .iter()
        .any(|(seen, scan)| *seen == source && !scan.ordered)
    {
        harness.run.revalidate()?;
        harness.checkpoint()?;
        return Ok(false);
    }
    if let Some(keys) = planned_keys(harness, &[pbf.0], policy)? {
        if let Some(eligible) = harness.summary_of::<bool>(&keys[0].derived(OBSERVATION)) {
            harness.run.revalidate()?;
            harness.checkpoint()?;
            return Ok(eligible);
        }
        if harness
            .summary(&keys[0])
            .is_some_and(|summary| !summary.ordered)
        {
            harness.run.revalidate()?;
            harness.checkpoint()?;
            return Ok(false);
        }
    }
    decoded(harness, pbf, policy, |harness, path| {
        let (summary, eligible) = harness.timed("opl order scan", || scan_plain_pbf(path))?;
        observe_scan(harness, path, &summary)?;
        if let Some(key) = decoding_key(harness, path) {
            harness.publish_summary_of(&key.derived(OBSERVATION), &eligible)?;
        }
        Ok(eligible)
    })
}

fn scan_plain_pbf(path: &Path) -> Result<(Summary, bool), Error> {
    let mut stream = Stream::open(path)?;
    let mut plain = PlainPbf::default();
    let mut preserved = true;
    while let Some(key) = stream.read_record()? {
        preserved &= plain.preserves(key, stream.line());
    }
    let summary = stream.summary();
    let eligible = preserved && summary.ordered;
    Ok((summary, eligible))
}

/// Record a complete, unprojected reading of a retained decoding.
pub(crate) fn observe_scan(
    harness: &mut Harness,
    path: &Path,
    summary: &Summary,
) -> Result<(), Error> {
    harness.run.decodings.publish(
        path,
        Scan {
            ordered: summary.ordered,
            counts: summary.counts,
        },
    );
    publish_summary(harness, path, summary)
}

/// What `osmium derive-changes` from `old` to `new` gives once applied back
/// to `old`, under [`Policy::CONTENT`], written to `expected` as OPL: new's
/// records, except where osmium's derive writes nothing for a change, plus
/// every old record osmium writes no delete for. Its merge
/// (`command_derive_changes.cpp`) walks both inputs in libosmium's object
/// order, which compares kind, ID, version and then timestamp only when both
/// are valid (nonzero), and treats two records neither of which is below the
/// other as unchanged. So:
///
/// - An identity in both whose records tie (same version, timestamps equal
///   or not both valid) is written nowhere, so the roundtrip keeps old's
///   record whatever new's content: retained.
/// - An identity in both where new is above old is written as new's record.
/// - An identity in both where old is above new (a lower version, or an
///   earlier valid timestamp at the same version) is outside the domain:
///   new is osmium's own application of a change to old, and osmium's apply
///   keeps the base wherever it strictly beats the change. That is a
///   verifier error, not a guess at what osmium's apply makes of the
///   update-then-delete its derive writes there.
/// - An old-only identity's delete is skipped when the new stream's current
///   object has the same ID, comparing IDs without kinds, so it is retained,
///   unchanged, exactly when the next new identity in object order (paired
///   or new-only, a tie included, none at the end of new) has its ID and a
///   later kind. Every old-only identity before that new one is tested on
///   its own: old `n7 n8 w7` against a next new `r7` retains `n7` and `w7`
///   and deletes `n8`. Version and timestamp cannot move the cursor for an
///   old-only identity, since every new identity below it is consumed first
///   and every one above sorts after it whatever its version.
///
/// The branch is decided from decodings with metadata, the record written
/// from the content decodings, so the roundtrip is still compared without
/// metadata. Returns how many old records were retained; the decodings come
/// from the run's store and are kept there on failure. This model is used
/// only after the osmium roundtrip differs from new, so the extra decodings
/// and the cursor stay off the passing path.
pub(crate) fn osmium_derive_roundtrip(
    harness: &mut Harness,
    old: Operand<'_>,
    new: Operand<'_>,
    expected: &Path,
) -> Result<u64, Error> {
    let sides = [
        (old, Policy::CONTENT),
        (new, Policy::CONTENT),
        (old, Policy::NO_LOCATIONS),
        (new, Policy::NO_LOCATIONS),
    ];
    with_decodings(harness, &sides, |harness, held| {
        let retained = harness.timed("opl derive model", || {
            retained_by_osmium_derive([&held[0], &held[1]], [&held[2], &held[3]], expected)
        })?;
        Ok((retained, false))
    })
}

/// A content stream with its metadata decoding advanced in lockstep: both
/// must hold the same identities in the same strict order.
struct Paired {
    content: Stream,
    meta: Stream,
}

impl Paired {
    fn open(content: &Path, meta: &Path) -> Result<Self, Error> {
        Ok(Self {
            content: Stream::open(content)?,
            meta: Stream::open(meta)?,
        })
    }

    fn next(&mut self) -> Result<Option<(usize, i64)>, Error> {
        let key = self.content.next()?;
        if self.meta.next()? != key {
            return Err(Error::tool(format!(
                "the metadata decoding of {} does not hold the identities its content decoding \
                 holds",
                self.content.path.display()
            )));
        }
        Ok(key)
    }

    /// The version and timestamp osmium's object order compares, from the
    /// current metadata record: the version `0` when OPL prints none, the
    /// timestamp text (fixed-width ISO, so bytewise order is time order)
    /// `None` when OPL prints none, libosmium's invalid timestamp.
    fn stamp(&self) -> Result<(u64, Option<&[u8]>), Error> {
        let mut version = None;
        let mut timestamp = None;
        // Metadata fields precede the tags, whose spaces OPL escapes.
        for field in self.meta.line.split(|&b| b == b' ').skip(1) {
            match field.split_first() {
                Some((b'v', v)) if version.is_none() => version = Some(v),
                Some((b't', t)) if timestamp.is_none() => timestamp = Some(t),
                Some((b'T' | b'x' | b'y' | b'N' | b'M', _)) => break,
                _ => {}
            }
        }
        let version = match version {
            None => 0,
            Some(v) => std::str::from_utf8(v)
                .ok()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| {
                    Error::tool(format!(
                        "{}: a version that is not a decimal",
                        self.meta.path.display()
                    ))
                })?,
        };
        Ok((version, timestamp.filter(|t| !t.is_empty())))
    }
}

/// libosmium's `operator<` between two records of one identity: version,
/// then timestamp only when both are valid.
fn osmium_order(old: (u64, Option<&[u8]>), new: (u64, Option<&[u8]>)) -> std::cmp::Ordering {
    old.0.cmp(&new.0).then_with(|| match (old.1, new.1) {
        (Some(a), Some(b)) => a.cmp(b),
        _ => std::cmp::Ordering::Equal,
    })
}

/// The walk of [`osmium_derive_roundtrip`] over strictly ordered OPL files:
/// content decodings for the records written, metadata decodings of the
/// same files for the branch taken.
fn retained_by_osmium_derive(
    [old, new]: [&Path; 2],
    [old_meta, new_meta]: [&Path; 2],
    expected: &Path,
) -> Result<u64, Error> {
    let mut a = Paired::open(old, old_meta)?;
    let mut b = Paired::open(new, new_meta)?;
    let mut out = BufWriter::new(File::create(expected)?);
    // An old-only record is decided by the new record current beside it,
    // the next new one in object order, which is written after it.
    let mut retained = 0;
    let mut ka = a.next()?;
    let mut kb = b.next()?;
    loop {
        match (ka, kb) {
            (None, None) => break,
            (Some(x), y) if y.is_none_or(|y| rank(x) < rank(y)) => {
                if y.is_some_and(|y| y.1 == x.1) {
                    out.write_all(&a.content.line)?;
                    out.write_all(b"\n")?;
                    retained += 1;
                }
                ka = a.next()?;
            }
            (_, Some(y)) => {
                let mut line = &b.content.line;
                if ka == Some(y) {
                    match osmium_order(a.stamp()?, b.stamp()?) {
                        std::cmp::Ordering::Less => {}
                        // Retained only where it differs from new's: an
                        // unchanged tie is what any derive leaves alone.
                        std::cmp::Ordering::Equal if a.content.line != b.content.line => {
                            line = &a.content.line;
                            retained += 1;
                        }
                        std::cmp::Ordering::Equal => {}
                        std::cmp::Ordering::Greater => {
                            return Err(Error::tool(format!(
                                "{} holds {}{} below its record in {} (a lower version, or an \
                                 earlier valid timestamp at the same version): osmium's apply \
                                 keeps a base that strictly beats a change, so this new is \
                                 outside the derive model",
                                new.display(),
                                ["n", "w", "r"][y.0],
                                y.1,
                                old.display()
                            )));
                        }
                    }
                }
                out.write_all(line)?;
                out.write_all(b"\n")?;
                if ka == Some(y) {
                    ka = a.next()?;
                }
                kb = b.next()?;
            }
            (Some(_), None) => return Err(Error::tool("derive model lost its key")),
        }
    }
    out.flush()?;
    Ok(retained)
}

/// [`compare`] of `pbf`, decoded under `policy`, with an OPL file already
/// written (`expected`); the decoding is the run's, kept on failure.
pub(crate) fn compare_with_opl(
    harness: &mut Harness,
    pbf: Operand<'_>,
    expected: &Path,
    listing: &Path,
    policy: Policy,
) -> Result<Merged, Error> {
    compare_with_opl_each(harness, pbf, expected, listing, policy, |_| {})
}

/// [`compare_with_opl`], handing every [`Group`] to `each` in object order.
pub(crate) fn compare_with_opl_each(
    harness: &mut Harness,
    pbf: Operand<'_>,
    expected: &Path,
    listing: &Path,
    policy: Policy,
    each: impl FnMut(Group),
) -> Result<Merged, Error> {
    decoded(harness, pbf, policy, |harness, a| {
        let (merged, [summary, _]) = harness.timed(MERGE_STEP, || {
            merge(a, expected, listing, true, each, |_| {})
        })?;
        publish_summary(harness, a, &summary)?;
        harness.run.decodings.publish(
            a,
            Scan {
                ordered: true,
                counts: merged.first,
            },
        );
        log_merge(harness, listing, &merged);
        Ok(merged)
    })
}

/// The persistent summary key the run's retained decoding at `path` was
/// sealed under, if it has one.
pub(crate) fn decoding_key(harness: &Harness, path: &Path) -> Option<Key> {
    harness.run.decodings.key_of(path)
}

/// What a verifier-written expected OPL file was made from and holds: the
/// PBF whose decoding it projects, that decoding's sealed summary key (so
/// one tool binding names both sides of a summary decision), and the
/// written file's object counts per kind and XXH3-128 of its whole byte
/// stream, newlines included.
#[derive(Debug, Clone)]
pub(crate) struct Basis {
    pub source: PathBuf,
    pub key: Key,
    pub counts: [u64; 3],
    pub digest: String,
}

/// The OPL stream a caller predicts an output decodes to, made by walking
/// the expected file a [`Basis`] describes: its per-kind counts and
/// XXH3-128, and the merge's result had that stream been merged against
/// the expected file, whose listing the prediction wrote.
#[derive(Debug, Clone)]
pub(crate) struct Predicted {
    pub counts: [u64; 3],
    pub digest: String,
    pub merged: Merged,
}

/// The prediction that the output decodes to the expected file itself:
/// its counts and digest, every record paired equal, the listing empty.
pub(crate) fn unchanged(basis: &Basis) -> impl FnOnce(&Path) -> Result<Option<Predicted>, Error> {
    let (counts, digest) = (basis.counts, basis.digest.clone());
    move |listing| {
        File::create(listing)?;
        Ok(Some(Predicted {
            counts,
            digest,
            merged: Merged {
                first: counts,
                second: counts,
                same: counts.iter().sum(),
                ..Merged::default()
            },
        }))
    }
}

/// A sequence walk of the expected file `basis` describes against `pbf`
/// decided from `pbf`'s stored decoding summary, with no decode and no
/// merge: the source's key, observed again with the output's in one tool
/// binding, must still be the one the expected file was made under, and
/// the output's stored counts and digest must equal those of the stream
/// `predict` names. `predict` runs only once that summary is found; it
/// writes the listing the merge would write for its stream to the staged
/// path it is handed, which is renamed over `listing` only after a match,
/// the revalidation and the checkpoint (a miss removes it), and returns
/// `None` when it cannot predict. Byte-identical OPL streams merge to the
/// same result, so a matching prediction's [`Merged`] and listing are the
/// merge's; XXH3-128 equality stands for byte equality under the same
/// accepted assumption as [`by_summaries`]. Any other outcome is `None`
/// and the caller decodes and merges. With `strict` the output's stored
/// summary must also be ordered, so a summary that contradicts byte
/// equality with a strictly ascending expected stream goes to the strict
/// merge instead.
fn sequence_by_summary(
    harness: &mut Harness,
    basis: &Basis,
    pbf: &Path,
    listing: &Path,
    (source_policy, policy): (Policy, Policy),
    strict: bool,
    predict: impl FnOnce(&Path) -> Result<Option<Predicted>, Error>,
) -> Result<Option<Merged>, Error> {
    harness.run.watch(&basis.source)?;
    harness.run.watch(pbf)?;
    let runs = [key_run(&basis.source, source_policy), key_run(pbf, policy)];
    let Some(keys) = harness.summary_keys(&runs, true)? else {
        return Ok(None);
    };
    if keys[0] != basis.key {
        return Ok(None);
    }
    let Some(out) = harness.summary(&keys[1]) else {
        return Ok(None);
    };
    if strict && !out.ordered {
        return Ok(None);
    }
    let mut staged = listing.as_os_str().to_owned();
    staged.push(".predicted");
    let staged = PathBuf::from(staged);
    let predicted = match predict(&staged)? {
        Some(p) if p.counts == out.counts && p.digest == out.digest => p,
        rejected => {
            match std::fs::remove_file(&staged) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            if rejected.is_some() {
                harness.msg(&format!(
                    "  OPL comparison {}: predicted stream differs from the output's stored \
                     decoding summary, falling back to the decoding",
                    listing.display()
                ));
            }
            return Ok(None);
        }
    };
    harness.run.revalidate()?;
    harness.checkpoint()?;
    std::fs::rename(&staged, listing)?;
    harness.run.decodings.record(
        Source::of(pbf)?,
        Scan {
            ordered: out.ordered,
            counts: out.counts,
        },
    );
    let merged = predicted.merged;
    harness.msg(&format!(
        "  OPL comparison {}: decided by the predicted stream's digest and the output's stored \
         decoding summary (xxh3-128 {}), same={} first_only={} second_only={}",
        listing.display(),
        out.digest,
        merged.same,
        merged.first_only,
        merged.second_only
    ));
    Ok(Some(merged))
}

/// How to consume a single-use fresh decoding.
#[derive(Clone, Copy)]
pub(crate) enum SequenceFold<'a> {
    Equality(&'a Summary),
    Merge,
}

/// [`compare_sequence`] with the first side an OPL file already written
/// (`expected`) and the second `pbf` decoded under `policy`; the decoding is
/// the run's, kept on failure, and `expected` is kept. With `basis`, an
/// output whose stored summary matches the stream `predict` names is
/// decided without a decode ([`sequence_by_summary`]). A single-use output
/// can stream into the requested fold before falling back to a materialized
/// decode for diagnostics. The child settles before the fold can supply
/// a verdict. File-backed fallback preserves comparison order and evidence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compare_sequence_with_opl(
    harness: &mut Harness,
    expected: &Path,
    basis: Option<&Basis>,
    pbf: Operand<'_>,
    listing: &Path,
    policy: Policy,
    fold: Option<SequenceFold<'_>>,
    predict: impl FnOnce(&Path) -> Result<Option<Predicted>, Error>,
) -> Result<Merged, Error> {
    if let Some(basis) = basis
        && let Some(merged) = sequence_by_summary(
            harness,
            basis,
            pbf.0,
            listing,
            (policy, policy),
            false,
            predict,
        )?
    {
        return Ok(merged);
    }
    if let Some(fold) = fold
        && let Some(merged) = streamed_sequence(harness, expected, pbf, listing, policy, fold)?
    {
        return Ok(merged);
    }
    with_decodings(harness, &[(pbf, policy)], |harness, paths| {
        let b = &paths[0];
        if let Some(SequenceFold::Equality(want)) = fold
            && File::open(expected).is_ok()
            && let Ok((_, _, summary)) = harness.timed("opl summary scan", || scan_order(b))
            && let Some(merged) = equal_sequence(want, &summary, listing)?
        {
            publish_summary(harness, b, &summary)?;
            harness.msg(&format!(
                "  OPL comparison {}: decided by the fresh decoding summary (xxh3-128 {}), same={}",
                listing.display(),
                summary.digest,
                merged.same
            ));
            return Ok((merged, false));
        }
        let (merged, [_, summary]) = harness.timed(MERGE_STEP, || {
            merge(expected, b, listing, false, |_| {}, |_| {})
        })?;
        publish_summary(harness, b, &summary)?;
        log_merge(harness, listing, &merged);
        let keep = matches!(fold, Some(SequenceFold::Equality(_))) && !merged.identical();
        Ok((merged, keep))
    })
}

/// Place the worker's staged listing only after the child group and worker
/// settle and both input stamps and the summary binding are checked.
/// A failed fold leaves diagnostics to the file-backed walk.
fn streamed_sequence(
    harness: &mut Harness,
    expected: &Path,
    (pbf, origin): Operand<'_>,
    listing: &Path,
    policy: Policy,
    fold: SequenceFold<'_>,
) -> Result<Option<Merged>, Error> {
    // A silent exit and a valid empty stream look alike on a pipe. Keep
    // the file-backed check for a declared empty OPL artifact.
    if matches!(fold, SequenceFold::Equality(want) if want.counts == [0; 3]) {
        return Ok(None);
    }
    harness.run.watch(pbf)?;
    let source = Source::of(pbf)?;
    if harness
        .run
        .decodings
        .entries
        .iter()
        .any(|e| e.source == source && e.policy == policy)
    {
        return Ok(None);
    }
    // The file-backed walk names an expected file it cannot open.
    if harness.run.watch(expected).is_err() {
        return Ok(None);
    }
    let staged = listing.with_extension("opl.streaming");
    let result = fold_output(harness, expected, (pbf, origin), &staged, policy, fold);
    let (merged, summary, key) = match result {
        Ok(Some(value)) if std::fs::rename(&staged, listing).is_ok() => value,
        other => {
            let removed = std::fs::remove_file(&staged);
            other?;
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            return Ok(None);
        }
    };
    if let Some(key) = key {
        harness.publish_summary(&key, &summary)?;
    }
    harness.run.decodings.record(
        source,
        Scan {
            ordered: summary.ordered,
            counts: summary.counts,
        },
    );
    match fold {
        SequenceFold::Equality(_) => harness.msg(&format!(
            "  OPL comparison {}: decided by the fresh streamed decoding summary (xxh3-128 {}), same={}",
            listing.display(),
            summary.digest,
            merged.same
        )),
        SequenceFold::Merge => log_merge(harness, listing, &merged),
    }
    Ok(Some(merged))
}

fn fold_output(
    harness: &mut Harness,
    expected: &Path,
    (pbf, origin): Operand<'_>,
    staged: &Path,
    policy: Policy,
    fold: SequenceFold<'_>,
) -> Result<Option<(Merged, Summary, Option<Key>)>, Error> {
    let planned = harness
        .summary_keys(&[key_run(pbf, policy)], true)?
        .and_then(|keys| keys.into_iter().next());
    // The sequence contract gives a refused decode to the file-backed path,
    // which decodes again and owns the verdict.
    let folded = stream_decode(harness, (pbf, origin), policy, planned.as_ref(), |second| {
        match fold {
            SequenceFold::Equality(want) => {
                let summary = summarize(second).ok()?;
                File::open(expected).ok()?;
                let merged = equal_sequence(want, &summary, staged).ok().flatten()?;
                Some((merged, summary))
            }
            SequenceFold::Merge => {
                // An empty pipe needs the declared-output check. Test it
                // before a merge could list every expected record.
                let mut second = second;
                if second.reader.fill_buf().ok()?.is_empty() {
                    return None;
                }
                let first = Stream::open(expected).ok()?;
                let (merged, [_, summary]) =
                    merge_streams(first, second, staged, false, |_| {}, |_| {}).ok()?;
                Some((merged, summary))
            }
        }
    });
    match folded {
        Ok(Some((merged, summary))) => Ok(Some((merged, summary, planned))),
        Ok(None) | Err(Error::Failed(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// One uncached `osmium cat` of `pbf` under `policy` to stdout, drained by
/// `consume` in the launch's worker while its group of one runs. The value
/// is used only after the child and worker settle, the exit is accepted,
/// `planned` (when the caller has a summary key) is observed again unchanged
/// without a reprobe, every watched input revalidates and the lifecycle
/// checkpoints. `None` when `consume` gives up or the key moved; a settled
/// refusal is the error the harness classifies, for the caller to raise or
/// give to its file-backed path.
fn stream_decode<T: Send>(
    harness: &mut Harness,
    (pbf, origin): Operand<'_>,
    policy: Policy,
    planned: Option<&Key>,
    consume: impl FnOnce(Stream<&mut dyn std::io::Read>) -> Option<T> + Send,
) -> Result<Option<T>, Error> {
    let run = decode_run((pbf, origin), policy).args(&["-", "--overwrite"]);
    let Some(value) =
        harness.reference_stdout(&run, |reader| consume(Stream::from_reader(reader, pbf)))?
    else {
        return Ok(None);
    };
    if let Some(planned) = planned {
        let again = harness.summary_keys(&[key_run(pbf, policy)], false)?;
        if again.as_deref() != Some(std::slice::from_ref(planned)) {
            return Ok(None);
        }
    }
    harness.run.revalidate()?;
    harness.checkpoint()?;
    Ok(Some(value))
}

/// Only equality may bypass the merge. The merge owns all differences and
/// errors, including those a summary scan could not finish reading.
fn equal_sequence(want: &Summary, got: &Summary, listing: &Path) -> Result<Option<Merged>, Error> {
    if want != got {
        return Ok(None);
    }
    File::create(listing)?;
    Ok(Some(Merged {
        first: got.counts,
        second: got.counts,
        same: got.counts.iter().sum(),
        ..Merged::default()
    }))
}

/// A strict comparison of `pbf`, decoded under `policy`, with an expected
/// OPL stream that is never written: `projection` yields its bytes, and
/// `basis` describes them (counts and XXH3-128 of the whole stream, the
/// sealed key of the decoding it projects). The caller guarantees the
/// stream strictly ascends: then an output whose stored summary is ordered
/// and has the basis's counts and digest is byte-identical to it, so it is
/// decided without a decode ([`sequence_by_summary`], strict), and the
/// listing is written empty. Otherwise `pbf` is decoded and strictly merged
/// against `projection()`, `pbf` first; `name` labels the projected side in
/// errors and should name the evidence it is made from. The projection's
/// digest is never published as any summary.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compare_with_projection_each<R: std::io::Read>(
    harness: &mut Harness,
    pbf: Operand<'_>,
    basis: Option<&Basis>,
    name: &Path,
    projection: impl FnOnce() -> Result<R, Error>,
    listing: &Path,
    policy: Policy,
    each: impl FnMut(Group),
) -> Result<Merged, Error> {
    if let Some(basis) = basis
        && let Some(merged) = sequence_by_summary(
            harness,
            basis,
            pbf.0,
            listing,
            (policy, policy),
            true,
            unchanged(basis),
        )?
    {
        return Ok(merged);
    }
    decoded(harness, pbf, policy, |harness, a| {
        let first = Stream::open(a)?;
        let second = Stream::from_reader(projection()?, name);
        let (merged, [summary, _]) = harness.timed(MERGE_STEP, || {
            merge_streams(first, second, listing, true, each, |_| {})
        })?;
        publish_summary(harness, a, &summary)?;
        harness.run.decodings.publish(
            a,
            Scan {
                ordered: true,
                counts: merged.first,
            },
        );
        log_merge(harness, listing, &merged);
        Ok(merged)
    })
}

/// The file beneath a [`Stream`]'s buffer, digesting every byte as the
/// buffer fills: hashed in buffer-sized reads rather than per line, so a
/// stream read to its end has the digest of the whole file.
struct Hashing<R = File> {
    file: R,
    hasher: xxhash_rust::xxh3::Xxh3,
}

impl<R: std::io::Read> std::io::Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = std::io::Read::read(&mut self.file, buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

/// One OPL stream: its current record and the key it last held. Its bytes
/// come from a file, or from any reader that yields a whole OPL stream
/// (`path` then names what that reader projects, for messages).
pub(super) struct Stream<R = File> {
    path: PathBuf,
    reader: BufReader<Hashing<R>>,
    line: Vec<u8>,
    number: u64,
    key: Option<(usize, i64)>,
    counts: [u64; 3],
    /// The line of the first record at or below its predecessor, once a
    /// strict read has met one.
    stepped: Option<u64>,
    /// Whether any record so far was at or below its predecessor, whatever
    /// the read's strictness; with the reader's digest, a stream read to its
    /// end yields its [`Summary`].
    seen: Option<(usize, i64)>,
    disordered: bool,
}

impl Stream {
    pub(super) fn open(path: &Path) -> Result<Self, Error> {
        let file = File::open(path)
            .map_err(|e| Error::Failed(format!("cannot open {}: {e}", path.display())))?;
        Ok(Stream::from_reader(file, path))
    }
}

impl<R: std::io::Read> Stream<R> {
    fn from_reader(file: R, path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            reader: BufReader::with_capacity(
                crate::tunables::OPL_READ_BUFFER,
                Hashing {
                    file,
                    hasher: xxhash_rust::xxh3::Xxh3::new(),
                },
            ),
            line: Vec::new(),
            number: 0,
            key: None,
            counts: [0; 3],
            stepped: None,
            seen: None,
            disordered: false,
        }
    }

    /// The summary of a stream read to its end without error.
    pub(super) fn summary(&self) -> Summary {
        Summary {
            ordered: !self.disordered,
            counts: self.counts,
            digest: format!("{:032x}", self.reader.get_ref().hasher.digest128()),
        }
    }

    fn error(&self, why: &str) -> Error {
        Error::Failed(format!(
            "OPL {} line {}: {why}",
            self.path.display(),
            self.number
        ))
    }

    /// Advance to the next record, requiring strict order; `None` at the
    /// end.
    pub(super) fn next(&mut self) -> Result<Option<(usize, i64)>, Error> {
        let Some(key) = self.read_record()? else {
            return Ok(None);
        };
        if self.key.is_some_and(|last| rank(key) <= rank(last)) {
            self.stepped = Some(self.number);
            return Err(self.error(
                "an object at or below the previous one: the stream is not in strict kind and ID \
                 order",
            ));
        }
        self.key = Some(key);
        Ok(Some(key))
    }

    pub(super) fn line(&self) -> &[u8] {
        &self.line
    }

    /// Advance to the next record, in [`next`](Self::next)'s order when
    /// `strict`, else whatever its order.
    fn advance(&mut self, strict: bool) -> Result<Option<(usize, i64)>, Error> {
        if strict {
            self.next()
        } else {
            self.read_record()
        }
    }

    /// Read the rest of the stream after a step-down, for its order and
    /// counts: the first step-down is kept, later ones only confirm it.
    fn drain(&mut self) -> Result<Scan, Error> {
        while let Some(key) = self.read_record()? {
            if self.stepped.is_none() && self.key.is_some_and(|last| rank(key) <= rank(last)) {
                self.stepped = Some(self.number);
            }
            self.key = Some(key);
        }
        Ok(Scan {
            ordered: self.stepped.is_none(),
            counts: self.counts,
        })
    }

    /// Advance to the next record and count it, whatever its order.
    pub(super) fn read_record(&mut self) -> Result<Option<(usize, i64)>, Error> {
        self.line.clear();
        let read = self
            .reader
            .read_until(b'\n', &mut self.line)
            .map_err(|e| Error::Failed(format!("cannot read {}: {e}", self.path.display())))?;
        if read == 0 {
            return Ok(None);
        }
        self.number += 1;
        if self.line.pop() != Some(b'\n') {
            return Err(self.error("no terminating newline (truncated?)"));
        }
        let key = parse_key(&self.line).map_err(|why| self.error(why))?;
        self.counts[key.0] += 1;
        if self.seen.is_some_and(|last| rank(key) <= rank(last)) {
            self.disordered = true;
        }
        self.seen = Some(key);
        Ok(Some(key))
    }
}

/// osmium's object order of a kind and ID: kind, then ID zero, the
/// negative IDs by magnitude, the positive IDs by magnitude.
pub(crate) fn rank((kind, id): (usize, i64)) -> (usize, bool, u64) {
    (kind, id > 0, id.unsigned_abs())
}

/// The kind and signed ID an OPL object line opens with.
pub(crate) fn parse_key(line: &[u8]) -> Result<(usize, i64), &'static str> {
    let (&letter, rest) = line.split_first().ok_or("an empty line")?;
    let kind = match letter {
        b'n' => 0,
        b'w' => 1,
        b'r' => 2,
        _ => return Err("a line that is not a node, way or relation"),
    };
    let end = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());
    let digits = &rest[..end];
    let magnitude = digits.strip_prefix(b"-").unwrap_or(digits);
    if magnitude.is_empty() || !magnitude.iter().all(u8::is_ascii_digit) {
        return Err("an object ID that is not a decimal");
    }
    let id = std::str::from_utf8(digits)
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or("an object ID out of range")?;
    Ok((kind, id))
}

/// Project an osmium FULL decoding in its original record order. The
/// output always carries the original object, tags, node positions and
/// members, byte for byte. Only the metadata prefix and inline way-node
/// position suffixes can be dropped. An unfamiliar layout refuses the
/// projection so its caller can request another literal decoding.
pub(crate) fn project_full(input: &Path, output: &Path, target: Policy) -> Result<bool, Error> {
    let mut stream = Stream::open(input)?;
    let mut writer = BufWriter::new(File::create(output)?);
    let mut projected = Vec::new();
    while let Some((kind, _)) = stream.read_record()? {
        if !project_full_line(kind, stream.line(), target, &mut projected) {
            return Ok(false);
        }
        writer.write_all(&projected)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    Ok(true)
}

fn project_full_line(kind: usize, line: &[u8], target: Policy, out: &mut Vec<u8>) -> bool {
    let mut fields = line.splitn(8, |&b| b == b' ');
    let Some(object) = fields.next() else {
        return false;
    };
    for letter in b"vdctiu" {
        if fields.next().and_then(|field| field.first()) != Some(letter) {
            return false;
        }
    }
    let Some(content) = fields.next().filter(|tail| tail.starts_with(b"T")) else {
        return false;
    };
    out.clear();
    let prefix = if target.metadata {
        &line[..line.len() - content.len()]
    } else {
        out.extend_from_slice(object);
        b" "
    };
    out.extend_from_slice(prefix);
    if kind == 1 && !target.locations {
        append_way_without_locations(content, out)
    } else {
        out.extend_from_slice(content);
        true
    }
}

/// Append a way's OPL fields with inline node coordinates dropped. OPL
/// always places the node list last. Within it, each FULL item has either
/// `x<LON>y<LAT>` or the bare `xy` emitted for an undefined location.
pub(super) fn append_way_without_locations(line: &[u8], out: &mut Vec<u8>) -> bool {
    let Some(start) = memchr::memrchr(b' ', line) else {
        return false;
    };
    let Some(refs) = line[start + 1..].strip_prefix(b"N") else {
        return false;
    };
    out.extend_from_slice(&line[..start + 2]);
    if refs.is_empty() {
        return true;
    }
    for (i, node) in refs.split(|&b| b == b',').enumerate() {
        let Some(x) = memchr::memchr(b'x', node) else {
            return false;
        };
        if i != 0 {
            out.push(b',');
        }
        out.extend_from_slice(&node[..x]);
    }
    true
}

/// Merge two OPL files (see the module documentation), writing each
/// differing identity's lines to `listing` and handing every paired
/// identity to `paired`; `strict` holds each stream to strict order.
fn merge(
    first: &Path,
    second: &Path,
    listing: &Path,
    strict: bool,
    each: impl FnMut(Group),
    paired: impl FnMut(Pair<'_>),
) -> Result<(Merged, [Summary; 2]), Error> {
    merge_streams(
        Stream::open(first)?,
        Stream::open(second)?,
        listing,
        strict,
        each,
        paired,
    )
}

/// The non-strict sequence [`merge`] of two OPL files, for tests that hold
/// a prediction to what the merge itself writes and counts: the merge's
/// result and the second side's summary.
#[cfg(test)]
pub(crate) fn sequence_merge(
    first: &Path,
    second: &Path,
    listing: &Path,
) -> Result<(Merged, [u64; 3], String), Error> {
    let (merged, [_, summary]) = merge(first, second, listing, false, |_| {}, |_| {})?;
    Ok((merged, summary.counts, summary.digest))
}

/// [`merge`] over two open streams.
fn merge_streams<A: std::io::Read, B: std::io::Read>(
    a: Stream<A>,
    b: Stream<B>,
    listing: &Path,
    strict: bool,
    each: impl FnMut(Group),
    mut paired: impl FnMut(Pair<'_>),
) -> Result<(Merged, [Summary; 2]), Error> {
    merge_observed(a, b, listing, strict, each, |(kind, id), first, second| {
        if let (Some(first), Some(second)) = (first, second) {
            paired(Pair {
                kind,
                id,
                first,
                second,
            });
        }
        Ok(())
    })
}

/// The same merge with a visitor for every key, including unmatched records.
/// Extract advances its third cursor and reads candidate relations here.
pub(super) fn merge_observed<A: std::io::Read, B: std::io::Read>(
    mut a: Stream<A>,
    mut b: Stream<B>,
    listing: &Path,
    strict: bool,
    each: impl FnMut(Group),
    visit: impl FnMut((usize, i64), Option<&[u8]>, Option<&[u8]>) -> Result<(), Error>,
) -> Result<(Merged, [Summary; 2]), Error> {
    let mut out = BufWriter::new(File::create(listing)?);
    let mut merged = Merged::default();
    pair_streams(&mut a, &mut b, &mut out, strict, &mut merged, each, visit)?;
    out.flush()?;
    merged.first = a.counts;
    merged.second = b.counts;
    // A completed merge read both streams to their ends.
    Ok((merged, [a.summary(), b.summary()]))
}

/// Keep the same order and decoding summaries as a completed strict merge.
pub(super) fn publish_extract_merge(
    harness: &mut Harness,
    paths: [&Path; 3],
    summaries: &[Summary; 3],
) -> Result<(), Error> {
    for (path, summary) in paths.into_iter().zip(summaries) {
        publish_summary(harness, path, summary)?;
        harness.run.decodings.publish(
            path,
            Scan {
                ordered: summary.ordered,
                counts: summary.counts,
            },
        );
    }
    Ok(())
}

/// The strict [`merge`] of [`compare_judged`]: a step-down is a judgment of
/// both sides, its cursor error saved, rather than an early return.
pub(super) fn merge_judged(
    first: &Path,
    second: &Path,
    listing: &Path,
    each: impl FnMut(Group),
) -> Result<(Walked, [Option<Summary>; 2]), Error> {
    let mut a = Stream::open(first)?;
    let mut b = Stream::open(second)?;
    let mut out = BufWriter::new(File::create(listing)?);
    let mut merged = Merged::default();
    match pair_streams(
        &mut a,
        &mut b,
        &mut out,
        true,
        &mut merged,
        each,
        |_, _, _| Ok(()),
    ) {
        Ok(()) => {
            out.flush()?;
            merged.first = a.counts;
            merged.second = b.counts;
            let scan = |counts| {
                Ok(Scan {
                    ordered: true,
                    counts,
                })
            };
            Ok((
                Walked {
                    scans: [scan(a.counts), scan(b.counts)],
                    merged: Ok(merged),
                    listing_note: None,
                },
                [Some(a.summary()), Some(b.summary())],
            ))
        }
        // Only a strict read that stepped down sets `stepped`, and it
        // returns at once, so this error is that cursor's.
        Err(e) if a.stepped.is_some() || b.stepped.is_some() => {
            let listing_note = out.flush().err().map(|f| {
                format!(
                    "  the prefix listing {} could not be flushed: {f}",
                    listing.display()
                )
            });
            let scans = [a.drain(), b.drain()];
            // A side drained whole has a summary, disordered or not.
            let summaries = [
                scans[0].is_ok().then(|| a.summary()),
                scans[1].is_ok().then(|| b.summary()),
            ];
            Ok((
                Walked {
                    scans,
                    merged: Err(e),
                    listing_note,
                },
                summaries,
            ))
        }
        Err(e) => Err(e),
    }
}

/// The pairing loop of [`merge`] over two open streams.
fn pair_streams<A: std::io::Read, B: std::io::Read>(
    a: &mut Stream<A>,
    b: &mut Stream<B>,
    out: &mut BufWriter<File>,
    strict: bool,
    merged: &mut Merged,
    mut each: impl FnMut(Group),
    mut visit: impl FnMut((usize, i64), Option<&[u8]>, Option<&[u8]>) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut ka = a.advance(strict)?;
    let mut kb = b.advance(strict)?;
    loop {
        let (key, first, second) = match (ka, kb) {
            (None, None) => break,
            (Some(x), Some(y)) if x == y => (x, Some(a.line()), Some(b.line())),
            (Some(x), Some(y)) if rank(x) < rank(y) => (x, Some(a.line()), None),
            (Some(x), None) => (x, Some(a.line()), None),
            (_, Some(y)) => (y, None, Some(b.line())),
        };
        visit(key, first, second)?;
        let class = match (first, second) {
            (Some(a_line), Some(b_line)) if a_line == b_line => {
                merged.same += 1;
                ka = a.advance(strict)?;
                kb = b.advance(strict)?;
                continue;
            }
            (Some(_), Some(_)) => Class::Differs,
            (Some(_), None) => Class::FirstOnly,
            (None, _) => Class::SecondOnly,
        };
        if let Some(line) = first {
            out.write_all(b"-")?;
            out.write_all(line)?;
            out.write_all(b"\n")?;
        }
        if let Some(line) = second {
            out.write_all(b"+")?;
            out.write_all(line)?;
            out.write_all(b"\n")?;
        }
        let (kind, id) = key;
        each(Group { class, kind, id });
        match class {
            Class::FirstOnly => {
                merged.first_only += 1;
                ka = a.advance(strict)?;
            }
            Class::SecondOnly => {
                merged.second_only += 1;
                kb = b.advance(strict)?;
            }
            Class::Differs => {
                merged.differs += 1;
                ka = a.advance(strict)?;
                kb = b.advance(strict)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::unwrap_in_result)]
    use super::*;

    #[test]
    fn policy_projection_preserves_sequence_and_strict_failure() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("full.opl");
        let output = scratch.path().join("content.opl");
        std::fs::write(
            &input,
            b"w2 v2 dD c0 t i0 u Tname=n1x2y3 Nn0xy,n-2x1y2\n\
              n1 v0 dV c0 t i0 u T x y\n\
              n1 v1 dV c0 t i0 u T x0 y0\n",
        )
        .unwrap();
        assert!(project_full(&input, &output, Policy::CONTENT).unwrap());
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"w2 Tname=n1x2y3 Nn0,n-2\nn1 T x y\nn1 T x0 y0\n"
        );
        for path in [&input, &output] {
            let mut stream = Stream::open(path).unwrap();
            assert_eq!(stream.next().unwrap(), Some((1, 2)));
            crate::test_support::refused(stream.next(), "line 2: an object at or below");
        }
    }

    #[test]
    fn policy_projection_requires_full_fields_and_complete_records() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("full.opl");
        let output = scratch.path().join("reduced.opl");
        std::fs::write(&input, b"w2 v0 dV c0 t i0 q T Nn1xy\n").unwrap();
        assert!(!project_full(&input, &output, Policy::CONTENT).unwrap());
        std::fs::write(&input, b"w2 v0 dV c0 t i0 u T Nn1\n").unwrap();
        assert!(!project_full(&input, &output, Policy::NO_LOCATIONS).unwrap());
        std::fs::write(&input, b"w2 v0 dV c0 t i0 u T Nn1xy").unwrap();
        crate::test_support::refused(
            project_full(&input, &output, Policy::CONTENT),
            "no terminating newline",
        );
    }

    fn run(a: &str, b: &str) -> Result<(Merged, Vec<Group>, String), Error> {
        walk_test(a, b, true)
    }

    fn walk_test(a: &str, b: &str, strict: bool) -> Result<(Merged, Vec<Group>, String), Error> {
        let scratch = pbfhogg_test_scratch::scratch();
        let dir = scratch.path();
        let (pa, pb, pl) = (dir.join("a.opl"), dir.join("b.opl"), dir.join("l.txt"));
        std::fs::write(&pa, a).unwrap();
        std::fs::write(&pb, b).unwrap();
        let mut groups = Vec::new();
        let (merged, _) = merge(&pa, &pb, &pl, strict, |g| groups.push(g), |_| {})?;
        Ok((merged, groups, std::fs::read_to_string(&pl).unwrap()))
    }

    fn summaries(a: &str, b: &str, strict: bool) -> [Summary; 2] {
        let scratch = pbfhogg_test_scratch::scratch();
        let dir = scratch.path();
        let (pa, pb, pl) = (dir.join("a.opl"), dir.join("b.opl"), dir.join("l.txt"));
        std::fs::write(&pa, a).unwrap();
        std::fs::write(&pb, b).unwrap();
        merge(&pa, &pb, &pl, strict, |_| {}, |_| {}).unwrap().1
    }

    #[test]
    fn sequential_retirement_preserves_aliases_pins_and_evidence() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("sequential.osm.pbf");
        File::create(&input).unwrap();
        let source = Source::of(&input).unwrap();
        let mut decodings = Decodings {
            retained: vec![source.clone(), source.clone()],
            ..Decodings::default()
        };
        let [idle, pinned, kept] = ["idle", "pinned", "kept"].map(|name| scratch.path().join(name));
        for (path, policy, pins, is_kept) in [
            (&idle, Policy::FULL, 0, false),
            (&pinned, Policy::NO_LOCATIONS, 1, false),
            (&kept, Policy::CONTENT, 0, true),
        ] {
            std::fs::write(path, b"n1 T x0 y0\n").unwrap();
            decodings.entries.push(Entry {
                source: source.clone(),
                policy,
                path: path.clone(),
                bytes: std::fs::metadata(path).unwrap().len(),
                pins,
                used: 0,
                kept: is_kept,
                key: None,
            });
        }

        decodings.retire_sequential(&source).unwrap();
        assert_eq!(decodings.entries.len(), 3);
        assert!(idle.exists());
        decodings.retire_sequential(&source).unwrap();
        assert_eq!(decodings.entries.len(), 2);
        assert!(!idle.exists());
        assert!(pinned.exists());
        assert!(kept.exists());
    }

    #[test]
    fn ordered_visible_input_has_the_sorted_reference_sequence() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("input.opl");
        let records = [
            ((0, -1), "n-1 v9 dV T x0 y-0.0000001\n"),
            ((0, -2), "n-2 v1 dV T x1 y2\n"),
            ((0, 1), "n1 v4 dV T x1 y2\n"),
            ((1, -3), "w-3 v2 dV T Nn-1x0y-0.0000001,n99xy\n"),
            ((2, 7), "r7 v3 dV T Mw-3@outer\n"),
        ];
        let ordered: String = records.iter().map(|(_, line)| *line).collect();
        std::fs::write(&input, &ordered).unwrap();
        let (summary, eligible) = scan_plain_pbf(&input).unwrap();
        assert!(eligible);
        assert_eq!(summary.counts, [3, 1, 1]);

        let mut sorted = records;
        sorted.reverse();
        sorted.sort_by_key(|&((kind, id), _)| (kind, id > 0, i64::unsigned_abs(id)));
        let sorted: String = sorted.iter().map(|(_, line)| *line).collect();
        assert_eq!(std::fs::read_to_string(&input).unwrap(), sorted);
        assert_eq!(summaries(&ordered, &sorted, true)[1], summary);
    }

    #[test]
    fn disorder_repeats_and_visibility_keep_the_pbf_sort() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("input.opl");
        for (records, ordered) in [
            ("w2 v1 dV T N\nn1 v1 dV T x1 y1\n", false),
            ("w2 v1 dV T N\nw2 v2 dV T N\n", false),
            ("w2 v1 dD T N\n", true),
            (
                "n-9223372036854775808 v1 dV T x1 y1\nn1 v1 dV T x1 y1\n",
                true,
            ),
        ] {
            std::fs::write(&input, records).unwrap();
            let (summary, eligible) = scan_plain_pbf(&input).unwrap();
            assert_eq!(summary.ordered, ordered);
            assert!(!eligible);
        }
    }

    #[test]
    fn a_summary_digests_the_whole_stream_and_judges_its_order() {
        let text = "n1 v1 Ta=bc x1 y1\nw5 v1 T Nn1\n";
        let [a, b] = summaries(text, text, true);
        assert_eq!(a, b);
        assert!(a.ordered);
        assert_eq!(a.counts, [1, 1, 0]);
        assert_eq!(
            a.digest,
            format!("{:032x}", xxhash_rust::xxh3::xxh3_128(text.as_bytes()))
        );
        // Records the merge calls different give different digests.
        let [a, b] = summaries("n1 v1 Ta=bc x1 y1\n", "n1 v1 Tab=c x1 y1\n", true);
        assert!(a.digest != b.digest);
        // A sequence walk reads a disordered stream whole and says so.
        let [a, _] = summaries("n2 v1\nn1 v1\n", "n2 v1\nn1 v1\n", false);
        assert!(!a.ordered);
        assert_eq!(a.counts, [2, 0, 0]);
    }

    #[test]
    fn identical_streams_are_identical_and_counted() {
        let text = "n1 v1 Ta=b x1 y1\nn2 v1 T x1 y2\nw5 v1 T Nn1,n2\nr7 v1 T Mw5@\n";
        let (merged, groups, listing) = run(text, text).unwrap();
        assert!(merged.identical());
        assert_eq!(merged.same, 4);
        assert_eq!(merged.first, [2, 1, 1]);
        assert!(groups.is_empty());
        assert!(listing.is_empty());
    }

    #[test]
    fn a_shifted_tag_boundary_differs() {
        // osmium diff's checksum feeds tags without lengths, so these two
        // collide there; the OPL records do not.
        let (merged, groups, _) = run("n1 v1 Ta=bc x1 y1\n", "n1 v1 Tab=c x1 y1\n").unwrap();
        assert_eq!(merged.differs, 1);
        assert_eq!(
            groups,
            [Group {
                class: Class::Differs,
                kind: 0,
                id: 1
            }]
        );
    }

    #[test]
    fn one_sided_identities_are_classified_in_object_order() {
        let (merged, groups, listing) =
            run("n1 v1\nn3 v1\nw2 v1\n", "n2 v1\nn3 v1\nr1 v1\n").unwrap();
        assert_eq!(
            (merged.first_only, merged.second_only, merged.same),
            (2, 2, 1)
        );
        let classes: Vec<_> = groups.iter().map(|g| (g.class, g.kind, g.id)).collect();
        assert_eq!(
            classes,
            [
                (Class::FirstOnly, 0, 1),
                (Class::SecondOnly, 0, 2),
                (Class::FirstOnly, 1, 2),
                (Class::SecondOnly, 2, 1),
            ]
        );
        assert_eq!(listing, "-n1 v1\n+n2 v1\n-w2 v1\n+r1 v1\n");
    }

    #[test]
    fn repeats_disorder_and_garbage_are_errors() {
        let ok = "n1 v1\n";
        // An identical duplicate on both sides cannot pass as common.
        crate::test_support::refused(
            run("n1 v1\nn1 v1\n", "n1 v1\nn1 v1\n"),
            "a.opl line 2: an object at or below the previous one",
        );
        crate::test_support::refused(
            run("n2 v1\nn1 v1\n", ok),
            "a.opl line 2: an object at or below the previous one",
        );
        crate::test_support::refused(
            run("w1 v1\nn5 v1\n", ok),
            "a.opl line 2: an object at or below the previous one",
        );
        crate::test_support::refused(
            run(ok, "n- v1\n"),
            "b.opl line 1: an object ID that is not a decimal",
        );
        crate::test_support::refused(
            run(ok, "c1 k1\n"),
            "b.opl line 1: a line that is not a node, way or relation",
        );
        crate::test_support::refused(run(ok, "n1 v1"), "b.opl line 1: no terminating newline");
        assert!(
            run("n0 v1\nn1 v1\n", "n0 v1\nn1 v1\n")
                .unwrap()
                .0
                .identical()
        );
    }

    fn judged(a: &str, b: &str) -> Result<Walked, Error> {
        let scratch = pbfhogg_test_scratch::scratch();
        let dir = scratch.path();
        let (pa, pb, pl) = (dir.join("a.opl"), dir.join("b.opl"), dir.join("l.txt"));
        std::fs::write(&pa, a).unwrap();
        std::fs::write(&pb, b).unwrap();
        merge_judged(&pa, &pb, &pl, |_| {}).map(|(walked, _)| walked)
    }

    #[test]
    fn a_judged_walk_judges_both_sides_and_keeps_the_cursor_error() {
        let ordered = "n1 v1\nn2 v1\nw1 v1\n";
        let walked = judged(ordered, ordered).unwrap();
        let scan = Scan {
            ordered: true,
            counts: [2, 1, 0],
        };
        assert_eq!(walked.scans[0].as_ref().unwrap(), &scan);
        assert_eq!(walked.merged.unwrap().first, [2, 1, 0]);

        // The second side steps down at its line 3, before the first side's
        // line 3 is read: that cursor's error is the one raised, and both
        // sides are still judged whole.
        let walked = judged("n1 v1\nn10 v1\nn9 v1\nw1 v1\n", "n1 v1\nn3 v1\nn2 v1\n").unwrap();
        let err = walked.merged.unwrap_err().to_string();
        assert!(err.contains("b.opl line 3"), "{err}");
        let first = walked.scans[0].as_ref().unwrap();
        assert_eq!((first.ordered, first.counts), (false, [3, 1, 0]));
        let second = walked.scans[1].as_ref().unwrap();
        assert_eq!((second.ordered, second.counts), (false, [3, 0, 0]));

        // A repeat on one side; the other side is ordered, and a parse error
        // in a drained side is that side's alone.
        let walked = judged("n1 v1\nn1 v1\n", "n1 v1\nn2 v1\nx\n").unwrap();
        crate::test_support::refused(
            walked.merged,
            "a.opl line 2: an object at or below the previous one",
        );
        assert!(!walked.scans[0].as_ref().unwrap().ordered);
        crate::test_support::refused(
            walked.scans[1].as_ref(),
            "b.opl line 3: a line that is not a node, way or relation",
        );

        // A read error before any step-down is raised, not judged.
        crate::test_support::refused(
            judged("n1 v1", "n1 v1\n"),
            "a.opl line 1: no terminating newline",
        );
    }

    #[test]
    fn negative_ids_order_as_osmium_orders_them() {
        // Zero, then negatives by magnitude, then positives.
        let text = "n0 v1\nn-1 v1\nn-2 v1\nn1 v1\n";
        assert!(run(text, text).unwrap().0.identical());
        crate::test_support::refused(
            run("n-2 v1\nn-1 v1\n", "n-2 v1\n"),
            "a.opl line 2: an object at or below the previous one",
        );
        let (merged, _, listing) = run("n-1 v1\nn1 v1\n", "n-1 v2\nn1 v1\n").unwrap();
        assert_eq!(merged.differs, 1);
        assert_eq!(listing, "-n-1 v1\n+n-1 v2\n");
    }

    #[test]
    fn a_sequence_walk_takes_any_order_and_pairs_only_equal_sequences() {
        let text = "n3 v1\nn1 v1\nn2 v1\n";
        assert!(walk_test(text, text, false).unwrap().0.identical());
        // A within-kind reorder is not the same sequence.
        assert!(
            !walk_test(text, "n1 v1\nn3 v1\nn2 v1\n", false)
                .unwrap()
                .0
                .identical()
        );
        // A move as osmium diff reports it: one object out, then in.
        let (merged, groups, listing) =
            walk_test("n1 v1\nn2 v1\nn3 v1\n", "n2 v1\nn1 v1\nn3 v1\n", false).unwrap();
        assert_eq!(
            (merged.first_only, merged.second_only, merged.same),
            (1, 1, 2)
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(listing, "-n1 v1\n+n1 v1\n");
        // A shifted tag boundary differs here too.
        let (merged, _, _) = walk_test("n1 v1 Ta=bc\n", "n1 v1 Tab=c\n", false).unwrap();
        assert_eq!(merged.differs, 1);
    }

    /// The model over content OPL whose metadata decodings give every old
    /// record version 1 and every new one version 2, so a paired identity
    /// is a change osmium writes.
    fn derive_model(old: &str, new: &str) -> (u64, String) {
        let meta = |opl: &str, v: &str| -> String {
            opl.lines()
                .map(|l| format!("{} v{v}\n", l.split(' ').next().unwrap()))
                .collect()
        };
        derive_model_with(old, new, &meta(old, "1"), &meta(new, "2")).unwrap()
    }

    fn derive_model_with(
        old: &str,
        new: &str,
        old_meta: &str,
        new_meta: &str,
    ) -> Result<(u64, String), Error> {
        let scratch = pbfhogg_test_scratch::scratch();
        let dir = scratch.path();
        let p = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let (pa, pb) = (p("a.opl", old), p("b.opl", new));
        let (ma, mb) = (p("a-meta.opl", old_meta), p("b-meta.opl", new_meta));
        let pe = dir.join("e.opl");
        let retained = retained_by_osmium_derive([&pa, &pb], [&ma, &mb], &pe)?;
        Ok((retained, std::fs::read_to_string(&pe).unwrap()))
    }

    #[test]
    fn osmium_derive_keeps_the_old_record_of_a_tie_and_refuses_a_regression() {
        let ts = |t: &str| format!("t2020-01-01T00:00:0{t}Z");
        // Same version, equal timestamps: a tie, old's content retained.
        let tie = format!("n1 v3 {}\n", ts("1"));
        assert_eq!(
            derive_model_with("n1 Ta=1\n", "n1 Ta=2\n", &tie, &tie).unwrap(),
            (1, "n1 Ta=1\n".into())
        );
        // Same version, one timestamp invalid: still a tie.
        assert_eq!(
            derive_model_with("n1 Ta=1\n", "n1 Ta=2\n", "n1 v3 t\n", &tie).unwrap(),
            (1, "n1 Ta=1\n".into())
        );
        // A later valid timestamp at the same version: new written.
        assert_eq!(
            derive_model_with(
                "n1 Ta=1\n",
                "n1 Ta=2\n",
                &tie,
                &format!("n1 v3 {}\n", ts("2"))
            )
            .unwrap(),
            (0, "n1 Ta=2\n".into())
        );
        // A tie is still the cursor an old-only object is decided by.
        assert_eq!(
            derive_model_with("n7 x1\nw7 N\n", "w7 Nn1\n", "n7 v1\nw7 v1\n", "w7 v1\n").unwrap(),
            (2, "n7 x1\nw7 N\n".into())
        );
        // An unchanged tie is written as either side and not counted.
        assert_eq!(
            derive_model_with("n1 x1\n", "n1 x1\n", &tie, &tie).unwrap(),
            (0, "n1 x1\n".into())
        );
        // Old above new, by version or by valid timestamp: outside the model.
        for new_meta in ["n1 v2\n".to_owned(), format!("n1 v3 {}\n", ts("0"))] {
            let refused = derive_model_with("n1 Ta=1\n", "n1 Ta=2\n", &tie, &new_meta);
            assert!(matches!(refused, Err(Error::Tool(_))), "{new_meta}");
        }
        // Decodings that disagree on identities are the verifier's error.
        assert!(matches!(
            derive_model_with("n1 x1\n", "n2 x1\n", "n1 v1\n", "n3 v1\n"),
            Err(Error::Tool(_))
        ));
    }

    #[test]
    fn osmium_derive_retains_an_old_only_object_whose_id_the_next_new_object_holds() {
        // The kind-change pair itself.
        assert_eq!(
            derive_model("n1 x1\nn7 x2\n", "n1 x1\nw7 Nn1\n"),
            (1, "n1 x1\nn7 x2\nw7 Nn1\n".into())
        );
        // Every old-only record before the cursor is tested on its own.
        assert_eq!(
            derive_model("n7 x1\nn8 x1\nw7 N\n", "r7 M\n"),
            (2, "n7 x1\nw7 N\nr7 M\n".into())
        );
        // A different next ID, a paired cursor of another ID, or the end of
        // new: deleted.
        assert_eq!(
            derive_model("n5 x1\nn7 x1\n", "n7 x2\nw9 N\n"),
            (0, "n7 x2\nw9 N\n".into())
        );
        assert_eq!(
            derive_model("n1 x1\nw7 N\n", "n1 x1\n"),
            (0, "n1 x1\n".into())
        );
        // A paired cursor with the old-only ID also retains it.
        assert_eq!(
            derive_model("n7 x1\nw7 N\n", "w7 Nn1\n"),
            (1, "n7 x1\nw7 Nn1\n".into())
        );
    }

    #[test]
    fn the_policy_spells_osmiums_opl_options() {
        assert_eq!(Policy::FULL.format(), "opl,locations_on_ways=true");
        assert_eq!(Policy::NO_LOCATIONS.format(), "opl");
        assert_eq!(Policy::CONTENT.format(), "opl,add_metadata=false");
    }
}
