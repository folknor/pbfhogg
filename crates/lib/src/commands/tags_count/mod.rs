//! Count the tags of a PBF, by the rule of `osmium tags-count`.

mod table;
mod tally;

use super::tag_select::{TagPredicates, blob_filter_from_expressions};
use crate::ElementKind;
use crate::owned::TypeFilter;
use crate::read::input::{InputSource, PinnedInput};
use crate::read::probe::require_indexdata;
use crate::scan::classify::{self, KindClaims};
use crate::tag_expr::TagExpression;

use super::Result;

/// A key with its count, or a pair of key and value with its count.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagCount {
    /// The key.
    pub key: String,
    /// `None` in a row for a key, with whatever value. In a row for a pair,
    /// the value, which can be empty.
    pub value: Option<String>,
    /// How often it occurs.
    pub count: u64,
}

/// What [`count_tags`] found.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagCounts {
    /// The rows within [`min_count`](CountTagsOptions::min_count) and
    /// [`max_count`](CountTagsOptions::max_count), in
    /// [`order`](CountTagsOptions::order).
    pub rows: Vec<TagCount>,
    /// How many rows for a key there were before those two limits. If every
    /// expression has a `=`, there are none, however many keys the pairs have.
    pub key_rows: u64,
    /// How many rows for a pair there were before those two limits.
    pub pair_rows: u64,
}

/// The run's expressions, `None` for every key: see
/// [`CountTagsOptions::restriction`].
struct Selection<'a>(TagPredicates<'a>);

impl<'a> Selection<'a> {
    fn new(expressions: Option<&'a [TagExpression]>) -> Self {
        Self(expressions.map_or_else(TagPredicates::all_keys, TagPredicates::new))
    }
}

/// What a run skips blobs on, derived once from the options: the library
/// gate and [`CountTagsOptions::requires_indexdata`] read the same values the
/// schedule walk uses.
struct Plan {
    tf: TypeFilter,
    /// The schedule's kind filter: set only when exactly one kind is
    /// selected, since a two-kind filter still has to visit both kinds'
    /// blobs. A two-kind mask that also skips the third kind's blobs was
    /// proposed and declined (2026-11-26): the CLI accepts one kind only,
    /// so only a library caller could reach it, and gating on it would make
    /// such a caller's raw input, accepted today, need indexdata or
    /// permission.
    kind_filter: Option<ElementKind>,
    /// The same blob-level filter `filter_by_tags` uses. `highway=*` counts
    /// only tags matching an expression, so a blob whose
    /// tag index carries none of the required keys cannot contribute a
    /// count, and skipping it means never decompressing it. It has to come
    /// from `blob_filter_from_expressions`, not be rebuilt here: that helper
    /// clears the entire key set when any expression carries a key matcher
    /// it cannot express as key-set membership, because the filter's
    /// semantics are a union and a partial clear would silently skip blobs
    /// the unconstrained expression could still match.
    blob_filter: Option<crate::blob_meta::BlobFilter>,
    /// Whether a decoded blob holding a kind its indexdata does not claim
    /// is refused.
    claims: KindClaims,
}

impl Plan {
    fn new(options: &CountTagsOptions) -> Self {
        let tf = options.type_filter;
        if options.distrust_blob_indexes {
            // Every blob is decoded, and a false claim is no error: the
            // caller has said that the claims are not to be believed.
            return Self {
                tf,
                kind_filter: None,
                blob_filter: None,
                claims: KindClaims::Unchecked,
            };
        }
        Self {
            tf,
            kind_filter: tf.single_kind(),
            blob_filter: options.restriction().and_then(blob_filter_from_expressions),
            claims: KindClaims::Refuse,
        }
    }

    /// Whether the run skips blobs on their indexdata: a single-kind filter,
    /// or expressions that leave some kind out (their union). Tag-key
    /// skipping reads tagdata, not indexdata, so it does not count.
    fn requires_indexdata(&self) -> bool {
        self.kind_filter.is_some()
            || self
                .blob_filter
                .as_ref()
                .is_some_and(crate::blob_meta::BlobFilter::uses_index)
    }
}

/// The order of the rows of [`TagCounts`].
///
/// Names compare byte by byte. In [`NameAsc`](Self::NameAsc) order, a key goes
/// before the pairs with that key, and those go by value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TagCountOrder {
    /// The most frequent first. Rows with the same count are in
    /// [`NameAsc`](Self::NameAsc) order.
    #[default]
    CountDesc,
    /// The least frequent first. Rows with the same count are in
    /// [`NameAsc`](Self::NameAsc) order.
    CountAsc,
    /// By key, then by value.
    NameAsc,
    /// The reverse of [`NameAsc`](Self::NameAsc), so a key comes after its
    /// pairs.
    NameDesc,
}

/// Options of [`count_tags`].
#[derive(Clone, Debug)]
pub struct CountTagsOptions {
    /// Which tags to count, and how. An expression without `=` counts the
    /// keys it matches, with whatever value. One with `=` counts the pairs of
    /// key and value it matches. Without any expression, every key is counted.
    ///
    /// A kind prefix limits an expression to tags on that kind of element,
    /// of those that [`type_filter`](Self::type_filter) takes.
    pub expressions: Vec<TagExpression>,
    /// Count only the tags on these kinds of element, by default on all.
    pub type_filter: TypeFilter,
    /// Leave out the rows with a lower count. The default, 0, leaves out none.
    /// With a minimum above the maximum there are no rows, but the numbers
    /// beside them in [`TagCounts`] are still right.
    pub min_count: u64,
    /// Leave out the rows with a higher count. `None`, the default, is no
    /// limit.
    pub max_count: Option<u64>,
    /// The order of the rows. The default is the most frequent first.
    pub order: TagCountOrder,
    /// How many threads decode and count. `Auto` derives it from
    /// [`Host::resources`](crate::host::Host::resources). The counts do not
    /// depend on it. If several blobs fail, which error you get can vary.
    pub parallelism: crate::Parallelism,
    /// Decode every blob, instead of trusting what its indexdata and its list
    /// of tag keys say it holds.
    ///
    /// pbfhogg can store both with the blobs it writes, and the count can skip
    /// a blob that by them has nothing to be counted. Where they are wrong,
    /// counts can be too low without an error. This option costs the time
    /// that skipping saves. Input without indexdata then needs no
    /// [`allow_unindexed`](Self::allow_unindexed). Such input can still have
    /// lists of tag keys, and `allow_unindexed` alone goes on trusting them.
    pub distrust_blob_indexes: bool,
    /// Accept input without indexdata, at the cost of decoding more blobs.
    /// [`requires_indexdata`](Self::requires_indexdata) says when it is
    /// needed. Input with indexdata on only some of its blobs is refused all
    /// the same.
    pub allow_unindexed: bool,
    /// Reads no element data: only the probe for indexdata is direct.
    #[doc(hidden)]
    pub direct_reads: bool,
}

impl Default for CountTagsOptions {
    fn default() -> Self {
        Self {
            expressions: Vec::new(),
            type_filter: TypeFilter::all(),
            min_count: 0,
            max_count: None,
            order: TagCountOrder::default(),
            parallelism: crate::Parallelism::Auto,
            distrust_blob_indexes: false,
            allow_unindexed: false,
            direct_reads: false,
        }
    }
}

impl CountTagsOptions {
    /// Whether [`count_tags`] with these options refuses input without any
    /// indexdata unless [`allow_unindexed`](Self::allow_unindexed) is on.
    ///
    /// It does when [`type_filter`](Self::type_filter) takes a single kind of
    /// element, or when there are expressions and together they leave out a
    /// kind: then indexdata lets it skip blobs. A `type_filter` of two kinds
    /// by itself skips none, and needs no indexdata. It does not refuse with
    /// [`distrust_blob_indexes`](Self::distrust_blob_indexes). That it does
    /// not refuse such input does not mean that it decodes every blob: it can
    /// still skip by the lists of tag keys.
    #[must_use]
    pub fn requires_indexdata(&self) -> bool {
        Plan::new(self).requires_indexdata()
    }

    /// The expressions, or `None` for every key. The one place that gives an
    /// empty list its meaning: as a list, it would match nothing.
    fn restriction(&self) -> Option<&[TagExpression]> {
        (!self.expressions.is_empty()).then_some(self.expressions.as_slice())
    }
}

/// Count the tags in a PBF.
///
/// By default, this counts how often each key occurs.
/// [`expressions`](CountTagsOptions::expressions) can choose keys, or count
/// pairs of key and value. Both can be asked for at once: `highway` with
/// `highway=*` gives the total of the key and a count for each value.
///
/// It counts tags, not elements: a key that an element has twice counts twice.
/// It can count both in the row of its key and in the row of its pair, but in
/// each only once, however many expressions match it.
///
/// # Input
///
/// The input must be a regular file, in any order. In a file with history,
/// every version counts. The input is pinned for the run: see
/// [`InputSource::pin`](crate::InputSource::pin).
///
/// The count can skip blobs that by their indexdata or their list of tag keys
/// hold nothing to be counted. Both are trusted unless
/// [`distrust_blob_indexes`](CountTagsOptions::distrust_blob_indexes) is on:
/// where they are wrong, counts can be too low without an error.
///
/// # Memory
///
/// Every row is held in memory until the end, with its text, so what is needed
/// depends on how many different keys or pairs are counted, and how long they
/// are. With `*=*` on a large file that can be very much: each
/// different name is a pair of its own. The expressions and
/// [`type_filter`](CountTagsOptions::type_filter) limit it.
/// [`min_count`](CountTagsOptions::min_count) and
/// [`max_count`](CountTagsOptions::max_count) only make the result smaller.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not
///   a regular file.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the first data
///   blob lacks indexdata, the count
///   [requires it](CountTagsOptions::requires_indexdata) and
///   [`allow_unindexed`](CountTagsOptions::allow_unindexed) is off. This can
///   fail before any later indexed blob is seen (`partial: false`). Seeing
///   both indexed and unindexed data blobs fails with `partial: true`
///   whatever the options.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded
///   blob holds another kind of element than its indexdata claims, and
///   [`distrust_blob_indexes`](CountTagsOptions::distrust_blob_indexes) is off.
///
/// # Example
///
/// Print the values of `highway` that occur at least 100 times on ways.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{CountTagsOptions, count_tags};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let counts = count_tags(
///     Path::new("denmark.osm.pbf"),
///     &CountTagsOptions {
///         expressions: vec!["w/highway=*".parse()?],
///         min_count: 100,
///         ..CountTagsOptions::default()
///     },
///     host,
/// )?;
/// for row in &counts.rows {
///     println!("{} {}", row.count, row.value.as_deref().unwrap_or_default());
/// }
/// # Ok(())
/// # }
/// ```
// Parallel pread workers: each worker reads a blob through a validator
// projection (`tally`), counts its tags by string table index, and merges the
// blob's distinct rows into one table shared by every worker, sharded by row
// hash with a mutex per shard (`table`). No per-blob map crosses a channel and
// no single thread does the merging: a lone consumer merging per-blob maps was
// the whole wall at planet, with the workers parked behind it. Per-worker
// whole-file maps are not kept either (that shape held roughly the global
// cardinality once per worker). Transient per-worker storage includes the
// block-local predicate cache and the blob's distinct selected index pairs and
// keys.
//
// The table is not bounded independently of input: for D distinct selected
// key/value pairs whose value bytes total S, and K distinct keys of total
// length L, it needs O(D + S) for the pairs plus at most O(K + L) per shard
// for the keys (a key is interned once in each shard holding a pair or the
// row of it), plus hash-table capacity overhead. A run counting keys only
// holds no pairs. Early eviction can lose a later threshold crossing, and a
// sketch would change the exact-count contract.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn count_tags<'a>(
    input: impl Into<InputSource<'a>>,
    options: &CountTagsOptions,
    host: &crate::host::Host,
) -> Result<TagCounts> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation
        .decided(|| count_tags_inner(input, options, host))
}

fn count_tags_inner(
    input: InputSource<'_>,
    options: &CountTagsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<TagCounts> {
    // `TagExpression` is deliberately filter_by_tags' grammar, including its
    // n/w/r type prefixes. osmium tags-count treats these strings as tag
    // matchers only, so `w/highway` has different meaning between the tools.
    // The optional indexdata probe and the schedule walk each open their own
    // file description. The classify pool preads through the walker's
    // descriptor. Both opens use this one pin, so a file
    // renamed over the input between them cannot be probed as one file and
    // counted as the other: where `/proc/self/fd` reopens the pin both opens
    // reach the pinned file, otherwise on Unix a replaced input fails the run
    // (`PinnedInput` says what it does off Unix). Taken before any other open
    // of the input.
    let pin = input.pin(host)?;

    let plan = Plan::new(options);
    let selection = Selection::new(options.restriction());

    // Indexdata is demanded only where the run skips blobs on it, so never
    // when its claims are distrusted. With no single-kind filter and no
    // kind-restricting expression no blob is skipped on indexdata (one can
    // still be on its tag keys, which an unindexed file may carry), so an
    // unindexed input costs nothing and there is no slower path to permit. A
    // permitted run still selects every element by its decoded kind; only the
    // blob skipping is lost. A partially indexed file is refused by the
    // schedule walk either way.
    if plan.requires_indexdata() {
        require_indexdata(
            &pin,
            options.direct_reads,
            options.allow_unindexed,
            "input PBF has no blob-level indexdata. Without it, blobs cannot be skipped by \
             element type, so blobs of unselected types are decompressed too.",
            host,
        )?;
    }

    host.invocation.marker("TAGSCOUNT_START");

    let table = count_blobs(
        &pin,
        &plan,
        &selection,
        options.parallelism.fixed_threads(),
        host,
    )?;

    host.invocation.marker("TAGSCOUNT_DRAIN_START");
    let mut counts = table.into_counts(
        |count| count >= options.min_count && options.max_count.is_none_or(|max| count <= max),
        &host.invocation,
    )?;

    // Names compare as (key, value) with a key row's `None` first, osmium's
    // order (it compares `key` against `key NUL value`) for every key without
    // a NUL byte. Rows are unique by name, so the name orders need no count
    // tie-break; it is kept only to make the order total on its face.
    counts.rows.sort_by(|a, b| match options.order {
        TagCountOrder::CountDesc => b
            .count
            .cmp(&a.count)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.value.cmp(&b.value)),
        TagCountOrder::CountAsc => a
            .count
            .cmp(&b.count)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.value.cmp(&b.value)),
        TagCountOrder::NameAsc => a
            .key
            .cmp(&b.key)
            .then_with(|| a.value.cmp(&b.value))
            .then_with(|| b.count.cmp(&a.count)),
        TagCountOrder::NameDesc => b
            .key
            .cmp(&a.key)
            .then_with(|| b.value.cmp(&a.value))
            .then_with(|| b.count.cmp(&a.count)),
    });

    host.invocation.marker("TAGSCOUNT_DRAIN_END");
    host.invocation.marker("TAGSCOUNT_END");
    Ok(counts)
}

fn count_blobs(
    pin: &PinnedInput,
    plan: &Plan,
    selection: &Selection<'_>,
    thread_override: Option<usize>,
    host: &crate::host::Entered<'_>,
) -> Result<table::CountTable> {
    let table = table::CountTable::new();
    // Distinct per worker, so the workers start their shard walks apart.
    let seeds = std::sync::atomic::AtomicUsize::new(0);

    // Each worker merges its own blobs into the shared table (see `table`),
    // so the accumulate pool's per-worker state is only scratch and nothing
    // is handed back at the end.
    let init = || tally::BlobTally::new(seeds.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let tally_blob = |buffer: crate::read::block::BlockBuffer<'_>, tally: &mut tally::BlobTally| {
        tally.add_blob(buffer, plan.tf, selection, &table, &host.invocation)
    };
    // The pool counts each blob as the header walk selects it; kind and tag
    // blob filters prune in the walk by the completed schedule's rule.
    let streamed = classify::stream_project_accumulate(
        pin.into(),
        classify::StreamFilter {
            kind: plan.kind_filter,
            blob: plan.blob_filter.as_ref(),
            ..classify::StreamFilter::ALL
        },
        plan.claims,
        thread_override,
        init,
        tally_blob,
        drop,
        host,
    )?;
    // A clean walk reports its skips whatever the workers did, as the
    // completed schedule did before they ran.
    let blobs_skipped_by_tag = streamed.tag_skipped;
    if blobs_skipped_by_tag > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "tags_count.blobs_skipped_by_tag",
            "{blobs_skipped_by_tag} blobs skipped by tag index"
        );
    }
    streamed.work?;

    Ok(table)
}
