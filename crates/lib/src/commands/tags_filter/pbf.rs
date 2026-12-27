//! Filter the elements of a PBF by tag expressions.

mod classify;

use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{
    ensure_node_capacity_local, ensure_relation_capacity_local, ensure_way_capacity_local,
    flush_local, writer_from_header,
};
use crate::commands::relation_closure::References;
use crate::commands::tag_select::{MaskScratch, TagPredicates, blob_filter_from_expressions};
use crate::idset::IdSet;
use crate::owned::{dense_node_metadata, element_metadata};
use crate::read::block::{BlockBuffer, Selection};
use crate::read::input::{InputSource, PinnedInput};
use crate::read::probe::require_indexdata;
use crate::tag_expr::TagExpression;
use crate::write::OutputBackend;
use crate::write::compression::Compression;
use crate::{BlobFilter, Element, ElementReader, PrimitiveBlock};

use crate::error::Result;

/// The blob filter to run with, or `None` to decode every blob.
///
/// Two reasons to decline blob-level filtering: `invert` (we want the blobs
/// the filter would reject), and `distrust_metadata` (the caller has said the
/// file's own claims about its blobs are not to be believed - see
/// [`FilterByTagsOptions::distrust_blob_indexes`]).
fn trusted_blob_filter(
    expressions: &[TagExpression],
    invert: bool,
    distrust_metadata: bool,
) -> Option<BlobFilter> {
    if invert || distrust_metadata {
        return None;
    }
    blob_filter_from_expressions(expressions)
}

/// Whether decoding refuses a blob holding a kind its indexdata does not
/// claim. Every path that decodes a blob on the strength of its claim, and
/// every path that merely decodes under an indexed file, refuses a lying
/// claim; `--distrust-metadata` has said the claims are not to be believed,
/// so it does not turn a false claim into an error.
fn kind_claims(distrust_metadata: bool) -> crate::scan::classify::KindClaims {
    if distrust_metadata {
        crate::scan::classify::KindClaims::Unchecked
    } else {
        crate::scan::classify::KindClaims::Refuse
    }
}

/// String-based oracle for the element predicate.
#[cfg(test)]
fn element_matches(
    expressions: &[TagExpression],
    tags: &[(&str, &str)],
    kind: crate::ElementKind,
) -> bool {
    for expr in expressions {
        if !expr.type_filter.admits(kind) {
            continue;
        }
        for &(key, value) in tags {
            if crate::tag_expr::tag_matches(&expr.matcher, key, value) {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Options and stats
// ---------------------------------------------------------------------------

/// What [`filter_by_tags`] wrote.
///
/// The numbers count records written, each once: as matched if its element
/// was, or by what refers to it. Of several reasons a matched way goes before
/// a relation. With [`invert`](FilterByTagsOptions::invert), "matched" means
/// not matching the expressions.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilterByTagsStats {
    /// Nodes that matched.
    pub nodes_matched: u64,
    /// Nodes added for matched ways.
    pub nodes_from_ways: u64,
    /// Nodes added for relations: members, and the nodes of the ways in
    /// [`ways_from_relations`](Self::ways_from_relations).
    pub nodes_from_relations: u64,
    /// Ways that matched.
    pub ways_matched: u64,
    /// Ways added as members of relations.
    pub ways_from_relations: u64,
    /// Relations that matched.
    pub relations_matched: u64,
    /// Relations added as members of relations.
    pub relations_from_relations: u64,
}

impl FilterByTagsStats {
    /// All nodes written.
    #[must_use]
    pub fn total_nodes(&self) -> u64 {
        self.nodes_matched + self.nodes_from_ways + self.nodes_from_relations
    }

    /// All ways written.
    #[must_use]
    pub fn total_ways(&self) -> u64 {
        self.ways_matched + self.ways_from_relations
    }

    /// All relations written.
    #[must_use]
    pub fn total_relations(&self) -> u64 {
        self.relations_matched + self.relations_from_relations
    }

    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let (nodes, ways, relations) = (
            self.total_nodes(),
            self.total_ways(),
            self.total_relations(),
        );
        writeln!(
            w,
            "Wrote {} elements: {nodes} nodes ({} direct + {} from ways + {} from relations), \
             {ways} ways ({} direct + {} from relations), {relations} relations ({} direct + {} from relations)",
            nodes + ways + relations,
            self.nodes_matched,
            self.nodes_from_ways,
            self.nodes_from_relations,
            self.ways_matched,
            self.ways_from_relations,
            self.relations_matched,
            self.relations_from_relations,
        )
    }
}

/// Options of [`filter_by_tags`].
#[derive(Clone, Debug)]
pub struct FilterByTagsOptions {
    /// Whether to add the elements that the matched ones refer to. The
    /// default is [`Include`](References::Include).
    pub references: References,
    /// Match the elements that no expression matches, instead of those that
    /// one does. That takes in elements without tags, and those of a kind
    /// that no expression is for.
    ///
    /// References are added after that. Leaving out `w/highway` keeps a
    /// relation that has a highway as a member, and with
    /// [`references`](Self::references) included the highway comes back.
    pub invert: bool,
    /// How many threads decode and match. `Auto` derives it from
    /// [`Host::resources`](crate::host::Host::resources). The reading and
    /// writing beside them are not counted. The output does not depend on
    /// it.
    pub parallelism: crate::Parallelism,
    /// Decode every blob, instead of trusting what its indexdata and its list
    /// of tag keys say it holds.
    ///
    /// pbfhogg can store both with the blobs it writes, and the filter can skip
    /// a blob that by them has nothing it needs. Where they are wrong,
    /// elements can be missing without an error. This option costs the time
    /// that skipping saves. Input without indexdata then needs no
    /// [`allow_unindexed`](Self::allow_unindexed). Such input can still have
    /// lists of tag keys, and `allow_unindexed` alone goes on trusting them.
    pub distrust_blob_indexes: bool,
    /// Compression of the blobs, all of which are encoded.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Read the input with `O_DIRECT`. Needs the `linux-direct-io` feature.
    ///
    /// This covers every read if [`references`](Self::references) is
    /// [`Omit`](References::Omit). Otherwise it covers only small reads of
    /// the header and of the first blobs, which can still be what the system
    /// refuses; the elements are read through the page cache.
    pub direct_reads: bool,
    /// Accept input without indexdata, at the cost of decoding more blobs,
    /// some of them more than once.
    /// [`requires_indexdata`](Self::requires_indexdata) says when it is
    /// needed. Input with indexdata on only some of its blobs is refused all
    /// the same.
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`filter_by_tags`] carries
    /// over.
    pub header: HeaderOverrides,
}

impl Default for FilterByTagsOptions {
    fn default() -> Self {
        Self {
            references: References::Include,
            invert: false,
            parallelism: crate::Parallelism::Auto,
            distrust_blob_indexes: false,
            compression: Compression::default(),
            backend: None,
            direct_reads: false,
            allow_unindexed: false,
            header: HeaderOverrides::default(),
        }
    }
}

impl FilterByTagsOptions {
    /// Whether [`filter_by_tags`] with these options and these expressions,
    /// of which there must be some, refuses input without any indexdata
    /// unless [`allow_unindexed`](Self::allow_unindexed) is on.
    ///
    /// It does where indexdata would spare it work: when references are
    /// included, or when the expressions together leave out a kind of
    /// element. It does not with [`invert`](Self::invert) or
    /// [`distrust_blob_indexes`](Self::distrust_blob_indexes). That it does
    /// not refuse such input does not mean that it trusts no indexdata.
    // Tag-key skipping reads tagdata, not indexdata, so it does not count.
    #[must_use]
    pub fn requires_indexdata(&self, expressions: &[TagExpression]) -> bool {
        if self.invert || self.distrust_blob_indexes {
            return false;
        }
        self.references != References::Omit
            || blob_filter_from_expressions(expressions).is_some_and(|filter| filter.uses_index())
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Write the elements of a PBF that have certain tags to a new one.
///
/// An element matches when any of its tags matches any of the expressions,
/// or with [`FilterByTagsOptions::invert`], when none does. Unless
/// [`FilterByTagsOptions::references`] says otherwise, what the matched
/// elements refer to is added: see [`References`] for the rule.
///
/// # Several records of an element
///
/// With [`References::Omit`], each record is judged by itself, so in a file
/// with history those versions are written that match.
///
/// Otherwise elements are taken by ID. Such a filter refuses a file that says
/// it has history, and one that holds an ID more than once where some records
/// match and others do not. To filter history with references, make a
/// [snapshot](crate::subset::snapshot_at) of it first.
///
/// # Input
///
/// The input can be in any order, and the output keeps it. The input is read
/// in several passes, or in one with [`References::Omit`], and pinned for the
/// run: see [`InputSource::pin`](crate::InputSource::pin).
///
/// The filter can skip blobs that by their indexdata or their list of tag keys
/// hold nothing it needs. Both are trusted unless
/// [`distrust_blob_indexes`](FilterByTagsOptions::distrust_blob_indexes) is
/// on: where they are wrong, elements can be missing without an error. That
/// the filter succeeds does not mean that the input is sound.
///
/// # Output
///
/// The output has a header of its own. It carries over whether the input is
/// sorted and has history, the source, the replication state and the bounding
/// box. If the input declares `LocationsOnWays`, so does the output, and its
/// ways keep their locations. [`header`](FilterByTagsOptions::header) comes last.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::subset#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): `expressions` is
///   empty, the input is not a regular file, or this build lacks the feature
///   that the output backend needs.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the input has
///   no indexdata, the filter
///   [requires it](FilterByTagsOptions::requires_indexdata) and
///   [`allow_unindexed`](FilterByTagsOptions::allow_unindexed) is off, or only
///   some of the blobs have it, whatever the options.
/// - [`HistoryNotAccepted`](crate::ErrorKind::HistoryNotAccepted): references
///   are to be included, and the input declares history. Leave them out, or
///   filter a snapshot, which [`snapshot_at`](crate::subset::snapshot_at) makes.
/// - [`InvalidData`](crate::ErrorKind::InvalidData): references are to be
///   included, and the input has records of one ID of which some
///   match and others do not.
/// - [`UnlocatedWay`](crate::ErrorKind::UnlocatedWay): the input declares
///   `LocationsOnWays`, but a way to be written lacks locations for its
///   nodes.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded
///   blob holds another kind of element than its indexdata claims, and
///   [`distrust_blob_indexes`](FilterByTagsOptions::distrust_blob_indexes) is
///   off.
/// - [`BlobTooLarge`](crate::ErrorKind::BlobTooLarge): an element, or the
///   header with the fields set through
///   [`header`](FilterByTagsOptions::header), does not fit a PBF blob on its
///   own.
///
/// # Example
///
/// Take the roads, road routes and their nodes.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::subset::{FilterByTagsOptions, filter_by_tags};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = filter_by_tags(
///     Path::new("denmark.osm.pbf"),
///     Output::new(Path::new("roads.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &["w/highway".parse()?, "r/route=road".parse()?],
///     &FilterByTagsOptions::default(),
///     host,
/// )?;
/// println!("{} ways, {} nodes", stats.total_ways(), stats.total_nodes());
/// # Ok(())
/// # }
/// ```
pub fn filter_by_tags<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    expressions: &[TagExpression],
    options: &FilterByTagsOptions,
    host: &crate::host::Host,
) -> Result<FilterByTagsStats> {
    if expressions.is_empty() {
        return Err(crate::Error::invalid_argument(
            "at least one tag expression is required",
        ));
    }
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = filter_by_tags_to(input, &output, expressions, options, host)?;
    output.publish_with(result)
}

/// [`filter_by_tags`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn filter_by_tags_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    expressions: &[TagExpression],
    options: &FilterByTagsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<FilterByTagsStats> {
    // The run opens the input several times, each through its own open file
    // description (the indexdata probe, the header reads, the two-pass
    // path's one schedule walk whose descriptor serves every worker pool,
    // `-R`'s reader), and each is derived from this one pin, so a file renamed over the input mid-run
    // cannot be read partly from each: where `/proc/self/fd` reopens the pin
    // every open reaches the pinned file, otherwise on Unix a replaced input
    // fails the run (`PinnedInput` says what it does off Unix). Taken before
    // any other open of it, and in every mode: `-R` with `invert` or
    // `distrust_metadata` opens the input once, but one input contract for
    // the command beats one that depends on the options.
    let pin = input.into().pin(host)?;
    let input = &pin;

    // Indexdata is demanded only where the run would skip blobs on it
    // (`FilterByTagsOptions::requires_indexdata`): never in invert mode (we
    // want non-matching blobs) or under `--distrust-metadata` (which declines
    // to use it), and in `-R`'s single pass only when the expressions
    // restrict the element kinds. Demanding indexdata the run will not
    // consult would be a refusal with no slower path behind it.
    //
    // A partially indexed file (some data blobs with indexdata, some without,
    // in either order) is refused on every path, `--invert-match` and
    // `--distrust-metadata` included: `-R`'s pipelined reader and pass 1's
    // schedule walk (the first read of the file on each path) refuse it once
    // both kinds of blob have been seen, as every command-input read does
    // (`Frames::refuse_partial_index`). Those two modes could cope (the
    // inverted one uses indexdata only to pick the blobs of its dependency
    // scans), but the refusal is the command's input contract, not a
    // question of whether a path could cope; distrusting the claims is not
    // waiving it. reference/indexdata-trust.md, "Missing and partial
    // indexdata".
    // The reason names only kind skipping: tag-key skipping reads tagdata,
    // which an unindexed file may still carry, and every element is still
    // matched against the expressions on a forced run.
    if options.requires_indexdata(expressions) {
        require_indexdata(
            input,
            options.direct_reads,
            options.allow_unindexed,
            "input PBF has no blob-level indexdata. Without it, blobs cannot be skipped by \
             element type, so blobs of types a pass does not need are decompressed too.",
            host,
        )?;
    }

    if let Some(n) = options.parallelism.fixed_threads() {
        host.invocation.counter("tagsfilter_worker_count", n);
    }
    if options.references != References::Omit {
        let result = tags_filter_two_pass(input, output, expressions, options, host)?;
        host.invocation
            .counter("tagsfilter_matched_nodes", result.nodes_matched);
        host.invocation
            .counter("tagsfilter_matched_ways", result.ways_matched);
        host.invocation
            .counter("tagsfilter_matched_relations", result.relations_matched);
        host.invocation
            .counter("tagsfilter_nodes_from_ways", result.nodes_from_ways);
        host.invocation.counter(
            "tagsfilter_nodes_from_relations",
            result.nodes_from_relations,
        );
        host.invocation
            .counter("tagsfilter_ways_from_relations", result.ways_from_relations);
        host.invocation.counter(
            "tagsfilter_relations_from_relations",
            result.relations_from_relations,
        );
        Ok(result)
    } else {
        let result = tags_filter_single_pass(input, output, expressions, options, host)?;
        host.invocation
            .counter("tagsfilter_matched_nodes", result.nodes_matched);
        host.invocation
            .counter("tagsfilter_matched_ways", result.ways_matched);
        host.invocation
            .counter("tagsfilter_matched_relations", result.relations_matched);
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// Single-pass filter (-R mode)
// ---------------------------------------------------------------------------

// For Germany's sparse primary-highway selection, rebuilding all selected
// ways used about 9 ms at the scan's worker rate. Seeding full source string
// tables grew the compressed data frames from 30 MB to 200 MB. Keep the
// builder's compact table. See reference/performance/tags-filter.md.
/// Process a single block through tag-filter expressions on a rayon thread.
/// Returns per-block stats.
fn filter_block_parallel(
    block: &PrimitiveBlock,
    predicates: &TagPredicates<'_>,
    invert: bool,
    coords: crate::owned::WayCoords,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
) -> crate::Result<FilterByTagsStats> {
    let mut stats = FilterByTagsStats::default();
    let mut scratch = MaskScratch::default();
    let mut masks = scratch.block(predicates, |sid| block.string_table_entry(sid as usize));
    let mut way = crate::owned::WayScratch::default();
    let mut members_buf: Vec<MemberData<'_>> = Vec::new();

    use crate::ElementKind::{Node, Relation, Way};
    let [nodes, ways, relations] = [Node, Way, Relation].map(|kind| predicates.admits(kind));
    // Match the block iterator's order, including mixed primitive groups.
    for group in block.groups() {
        // Rejected dense rows still decode their metadata here. Folding
        // metadata only into kept rows was tried on single-pass indexed
        // Germany `n/amenity` (bygg, 2026-11-30, against f48ba9a6): about
        // 0.7 fewer busy cores at an average of 17, with no repeatable
        // wall gain. A `w/` filter never enters this loop. See
        // reference/performance/tags-filter.md.
        for dn in (nodes || invert)
            .then(|| group.dense_nodes())
            .into_iter()
            .flatten()
        {
            let raw = dn.raw_tags().map(|(key, value)| {
                // Dense tag SIDs were validated as nonnegative int32s.
                (key.cast_unsigned(), value.cast_unsigned())
            });
            if (nodes && masks.matches(Node, raw)?) != invert {
                ensure_node_capacity_local(bb, output)?;
                let meta = dense_node_metadata(&dn)?;
                bb.add_node_dense(
                    dn.id(),
                    dn.decimicro_lat()?,
                    dn.decimicro_lon()?,
                    dn.tags(),
                    meta.as_ref(),
                );
                stats.nodes_matched += 1;
            }
        }
        for n in (nodes || invert)
            .then(|| group.nodes())
            .into_iter()
            .flatten()
        {
            if (nodes && masks.matches(Node, n.raw_tags())?) != invert {
                ensure_node_capacity_local(bb, output)?;
                let meta = element_metadata(Node, n.id(), &n.info())?;
                bb.add_node_partial(
                    n.id(),
                    n.decimicro_lat()?,
                    n.decimicro_lon()?,
                    n.tags(),
                    meta.as_ref(),
                );
                stats.nodes_matched += 1;
            }
        }
        for w in (ways || invert).then(|| group.ways()).into_iter().flatten() {
            if (ways && masks.matches(Way, w.raw_tags())?) != invert {
                ensure_way_capacity_local(bb, output)?;
                way.prepare(&w, coords)?;
                let meta = element_metadata(Way, w.id(), &w.info())?;
                way.write(bb, w.tags(), meta.as_ref());
                stats.ways_matched += 1;
            }
        }
        for r in (relations || invert)
            .then(|| group.relations())
            .into_iter()
            .flatten()
        {
            if (relations && masks.matches(Relation, r.raw_tags())?) != invert {
                ensure_relation_capacity_local(bb, output)?;
                r.members_into(&mut members_buf)?;
                let meta = element_metadata(Relation, r.id(), &r.info())?;
                bb.add_relation_partial(r.id(), r.tags(), &members_buf, meta.as_ref());
                stats.relations_matched += 1;
            }
        }
    }
    Ok(stats)
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn tags_filter_single_pass(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    expressions: &[TagExpression],
    options: &FilterByTagsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<FilterByTagsStats> {
    let &FilterByTagsOptions {
        invert,
        distrust_blob_indexes: distrust_metadata,
        ..
    } = options;
    host.invocation.marker("TAGSFILTER_SCAN_START");
    let reader = ElementReader::open_in(input, options.direct_reads, host)?;
    // `Auto` keeps the reader's own sizing of its decode pool.
    let reader = match options.parallelism.fixed_threads() {
        Some(threads) => reader.decode_threads(threads),
        None => reader,
    };
    // A decoded block holding a kind its blob's indexdata does not claim is
    // refused; `--distrust-metadata` does not believe the claims.
    let reader = if distrust_metadata {
        reader
    } else {
        reader.refusing_kind_claims()
    };
    // Blob-level filtering can't help in invert mode - we want non-matching blobs.
    let reader = match trusted_blob_filter(expressions, invert, distrust_metadata) {
        Some(filter) => reader.with_blob_filter(filter),
        None => reader,
    };
    let coords = crate::owned::WayCoords::of_input(reader.header());
    let mut writer = writer_from_header(
        output,
        options.compression,
        reader.header(),
        &crate::commands::output_header::OutputFacts::carry(coords.rewritten()),
        &options.header,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;
    let mut stats = FilterByTagsStats::default();

    let limits = crate::commands::split::Limits::new(writer.compression());
    let predicates = TagPredicates::new(expressions);
    // The Germany primary-highway one-pass consumer spent 841 ms waiting
    // for decoded results and 1.5 ms on writer credits. Its writer reorder
    // capacity peaked at 0.33 MB. Keep compression after the ordered fold
    // for this route. See reference/performance/tags-filter.md.
    reader.for_each_fused_block(
        |block| {
            // A builder per blob, deliberately. Keeping one per decode worker
            // across blobs (a worker-local slot, taken and put back) was
            // measured on germany `-R w/highway` (bygg, 2026-11-26, against
            // 908626e7): 2374 and 2396 ms against 2377 and 2375 ms, no
            // difference; the per-blob preallocation is lost in the decode.
            // `DecodeTransform` therefore gets no worker-local state surface.
            let mut bb = BlockBuilder::new();
            let mut output = Vec::new();
            let block_stats =
                filter_block_parallel(&block, &predicates, invert, coords, &mut bb, &mut output)?;
            flush_local(&mut bb, &mut output)?;
            crate::commands::split::fit_blocks(&mut output, &limits)?;
            Ok((output, block_stats))
        },
        |(blocks, block_stats)| {
            for block in blocks {
                writer.write_primitive_block_owned(block)?;
            }
            stats.nodes_matched += block_stats.nodes_matched;
            stats.ways_matched += block_stats.ways_matched;
            stats.relations_matched += block_stats.relations_matched;
            Ok(())
        },
    )?;

    writer.flush()?;
    host.invocation.marker("TAGSFILTER_SCAN_END");
    Ok(stats)
}

// ---------------------------------------------------------------------------
// Two-pass filter: Pass 2 parallel helpers
// ---------------------------------------------------------------------------

/// Read-only ID sets for Pass 2, shared across rayon threads.
struct Pass2IdSets<'a> {
    matched_node_ids: &'a IdSet,
    direct_way_ids: &'a IdSet,
    /// Ways the relation closure pulled in that are not direct matches;
    /// disjoint from `direct_way_ids`, the included ways are their union.
    member_way_ids: &'a IdSet,
    direct_relation_ids: &'a IdSet,
    included_relation_ids: &'a IdSet,
    way_dep_node_ids: &'a IdSet,
    relation_dep_node_ids: &'a IdSet,
}

impl Pass2IdSets<'_> {
    fn select(&self, kind: crate::ElementKind, id: i64, remove_tags: bool) -> Selection {
        use crate::ElementKind::{Node, Relation, Way};

        let (direct, included) = match kind {
            Node => (
                self.matched_node_ids.get(id),
                self.way_dep_node_ids.get(id) || self.relation_dep_node_ids.get(id),
            ),
            Way => (self.direct_way_ids.get(id), self.member_way_ids.get(id)),
            Relation => {
                if !self.included_relation_ids.get(id) {
                    return Selection::Discard;
                }
                (self.direct_relation_ids.get(id), true)
            }
        };
        if direct || included {
            Selection::retain(!remove_tags || direct)
        } else {
            Selection::Discard
        }
    }
}

/// Process a single block in Pass 2: write elements whose IDs were collected in Pass 1.
fn filter_block_pass2(
    buffer: BlockBuffer<'_>,
    ids: &Pass2IdSets<'_>,
    remove_tags: bool,
    may_keep_dense_tags: bool,
    coords: crate::owned::WayCoords,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
) -> Result<FilterByTagsStats> {
    let mut stats = FilterByTagsStats::default();
    let mut way = crate::owned::WayScratch::default();
    let block = buffer.for_selection()?;
    let mut members = Vec::new();
    block.visit(
        may_keep_dense_tags,
        |kind, id| ids.select(kind, id, remove_tags),
        |element, keep_tags| {
            match element {
                Element::DenseNode(n) => {
                    ensure_node_capacity_local(bb, output)?;
                    let tags = keep_tags.then(|| n.tags()).into_iter().flatten();
                    let meta = dense_node_metadata(&n)?;
                    bb.add_node_dense(
                        n.id(),
                        n.decimicro_lat()?,
                        n.decimicro_lon()?,
                        tags,
                        meta.as_ref(),
                    );
                    count_output_node(&mut stats, ids, n.id());
                }
                Element::Node(n) => {
                    ensure_node_capacity_local(bb, output)?;
                    let tags = keep_tags.then(|| n.tags()).into_iter().flatten();
                    let meta = element_metadata(crate::ElementKind::Node, n.id(), &n.info())?;
                    bb.add_node_partial(
                        n.id(),
                        n.decimicro_lat()?,
                        n.decimicro_lon()?,
                        tags,
                        meta.as_ref(),
                    );
                    count_output_node(&mut stats, ids, n.id());
                }
                Element::Way(w) => {
                    ensure_way_capacity_local(bb, output)?;
                    let tags = keep_tags.then(|| w.tags()).into_iter().flatten();
                    way.prepare(&w, coords)?;
                    let meta = element_metadata(crate::ElementKind::Way, w.id(), &w.info())?;
                    way.write(bb, tags, meta.as_ref());
                    if ids.direct_way_ids.get(w.id()) {
                        stats.ways_matched += 1;
                    } else {
                        stats.ways_from_relations += 1;
                    }
                }
                Element::Relation(r) => {
                    ensure_relation_capacity_local(bb, output)?;
                    r.members_into(&mut members)?;
                    let tags = keep_tags.then(|| r.tags()).into_iter().flatten();
                    let meta = element_metadata(crate::ElementKind::Relation, r.id(), &r.info())?;
                    bb.add_relation_partial(r.id(), tags, &members, meta.as_ref());
                    if ids.direct_relation_ids.get(r.id()) {
                        stats.relations_matched += 1;
                    } else {
                        stats.relations_from_relations += 1;
                    }
                }
            }
            Ok(())
        },
    )?;
    Ok(stats)
}

fn count_output_node(stats: &mut FilterByTagsStats, ids: &Pass2IdSets<'_>, id: i64) {
    if ids.matched_node_ids.get(id) {
        stats.nodes_matched += 1;
    } else if ids.way_dep_node_ids.get(id) {
        stats.nodes_from_ways += 1;
    } else {
        stats.nodes_from_relations += 1;
    }
}

// ---------------------------------------------------------------------------
// Two-pass filter (default mode, include references)
// ---------------------------------------------------------------------------

#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_lines)]
fn tags_filter_two_pass(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    expressions: &[TagExpression],
    options: &FilterByTagsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<FilterByTagsStats> {
    let &FilterByTagsOptions {
        invert,
        distrust_blob_indexes: distrust_metadata,
        parallelism,
        direct_reads: direct_io,
        ..
    } = options;
    let remove_tags = options.references == References::IncludeWithoutTags;
    let jobs = parallelism.fixed_threads();
    let mut stats = FilterByTagsStats::default();

    // --- Pass 1: Collect match results and way dependencies ---
    host.invocation.marker("TAGSFILTER_PASS1_START");
    //
    // IdSet: O(1) set/get, memory bounded by the distinct IDs per chunk.
    // No sort/dedup step needed between passes (bitset deduplicates inherently).
    //
    // The included ways are `direct_way_ids` plus `member_way_ids`, kept
    // disjoint: an included-ways set holding the direct matches again was a
    // second copy of a set that spans the way ID space (dense chunks at
    // planet for a common tag), and every reader tests the direct set first
    // anyway. The relation pair stays direct plus included: relation IDs fill
    // one or two chunks, so splitting them saves nothing.
    let mut matched_node_ids = IdSet::new();
    let mut direct_way_ids = IdSet::new();
    let mut member_way_ids = IdSet::new();
    let mut direct_relation_ids = IdSet::new();
    let mut included_relation_ids = IdSet::new();
    let mut way_dep_node_ids = IdSet::new();
    let mut relation_dep_node_ids = IdSet::new();
    let mut has_included_way = false;
    let mut has_included_relation = false;
    // Matching records per kind (node, way, relation), counted before the
    // sets deduplicate them; pass 2 must count exactly as many direct
    // records, see the check after it.
    let mut matched_records = [0_u64; 3];

    // Pass 1: parallel classification via pread-from-workers.
    // Workers read, decompress and validate each blob, then match its tags
    // and send compact results. The consumer merges
    // matching IDs into the IdSet collections.
    //
    // Pass 1's header walk is the run's only one: it also keeps a catalog
    // of every OsmData blob, from which the closure, way-dependency and
    // pass-2 schedules are cut in memory. Separate walks were each cold at
    // planet (pass 1's payload reads evict the headers, about 500 MB and
    // 4.6 s per walk on bygg), so each later walk cost a full cold read.
    // Pass 1 reads the blobs the walk selects as it publishes them, so the
    // walk overlaps the reads; the walk's file serves every pool after it.
    // The header is read, and refused if it cannot be, before pass 1. (The
    // output header, and its warning about undeclared enrichment, is built
    // from it before pass 2.)
    let header =
        crate::commands::input_front::InputFront::open(input, direct_io, host)?.into_header()?;
    let (mut noted_unindexed, input_file, catalog, reservation) = {
        // Default mode selects by ID: a matched ID includes every record of
        // it, and only the matching records' references are collected. On a
        // history file the versions of one object routinely disagree about
        // the expression, so the answer would hold non-matching versions as
        // direct matches with dangling references. `-R` decides per record
        // and is exact on history; osmium documents the same restriction
        // but does not enforce it.
        if header.has_historical_information() {
            return Err(crate::error::new_history_not_accepted(
                "objects are selected by ID to include what they refer to, and the input \
                 PBF declares HistoricalInformation: the versions of one object can disagree \
                 about the expressions",
            )
            .locate(crate::error::Location::in_file(input.path())));
        }

        // Pass 1 on the header walk's stream: the walk keeps every data
        // blob in the catalog and publishes the ones the tag index does not
        // rule out, which the pool reads as they come; header-only, so it
        // pulls no body of a blob the tag index skips into the page cache.
        // The walk refuses a partially indexed file (see `filter_by_tags_to`),
        // and its refusals outrank every pass-1 error but a defect in
        // pbfhogg. The way-ref set is
        // reserved from the file's size (`way_ref_reservation`) inside the
        // stream, before the first worker, since no node claim is complete
        // until the walk ends.
        host.invocation
            .marker("TAGSFILTER_SINGLE_PASS_SCHEDULE_SCAN_START");
        let expr_filter = trusted_blob_filter(expressions, invert, distrust_metadata);
        let mut catalog: Vec<CatalogEntry> = Vec::new();
        let mut scheduled: u64 = 0;
        let mut consumer_busy_ns = 0_u64;
        // The shared pool already measures blocking sends. Read its cumulative
        // counter on either side of this phase to attribute pass 1 in a CLI
        // invocation. Concurrent users of the same invocation share it.
        let send_wait_before = classify_result_send_wait_ns(host);
        let predicates = TagPredicates::new(expressions);
        let way_dep_node_ids = &mut way_dep_node_ids;
        let streamed = crate::scan::classify::stream_catalog(
            input.into(),
            crate::scan::classify::StreamFilter {
                blob: expr_filter.as_ref(),
                ..crate::scan::classify::StreamFilter::ALL
            },
            crate::scan::classify::StreamIndex::RefusePartial(kind_claims(distrust_metadata)),
            |entry, index, selected| {
                catalog.push(CatalogEntry {
                    blob: *entry,
                    kind: index.map(|i| i.kind),
                });
                scheduled += u64::from(selected);
                true
            },
            |file, size, entries, ready| {
                let reservation = way_ref_reservation(size);
                reserve_way_refs(way_dep_node_ids, reservation);
                // Workers insert the reserved range directly in word
                // batches. The consumer unions just the uncovered refs.
                let reserved = &*way_dep_node_ids;
                let mut spill = IdSet::new();
                crate::scan::classify::run_stream_unordered(
                    file,
                    entries,
                    jobs,
                    classify::ClassifyScratch::default,
                    |buffer, scratch| {
                        let mut result = scratch.classify(buffer, &predicates, invert)?;
                        result.spilled_refs =
                            publish_way_refs(reserved, reservation, &scratch.refs);
                        Ok(result)
                    },
                    |_, _, cr| {
                        let watch = crate::counters::Stopwatch::start();
                        // Every set is signed: a negative ID is selected
                        // exactly, never folded onto its magnitude twin as
                        // osmium does.
                        matched_records[0] += cr.matched_nodes.len() as u64;
                        matched_records[1] += cr.matched_ways.len() as u64;
                        matched_records[2] += cr.matched_relations.len() as u64;
                        for id in cr.matched_nodes {
                            matched_node_ids.insert(id);
                        }
                        for way_id in cr.matched_ways {
                            direct_way_ids.insert(way_id);
                            has_included_way = true;
                        }
                        for id in cr.spilled_refs {
                            spill.insert(id);
                        }
                        for id in cr.matched_relations {
                            direct_relation_ids.insert(id);
                            if included_relation_ids.insert_if_new(id) {
                                has_included_relation = true;
                            }
                        }
                        consumer_busy_ns = consumer_busy_ns.saturating_add(watch.elapsed_ns());
                    },
                    host,
                    Some(ready),
                )?;
                Ok((file.clone(), reservation, spill))
            },
            host,
        )?;
        // A clean walk reports what it skipped before a pass-1 failure ends
        // the run, as when the walk completed before the pass.
        let blobs_skipped_by_tag = streamed.tag_skipped;
        if blobs_skipped_by_tag > 0 {
            crate::host::diag!(
                host.diagnostics,
                Note,
                "tags_filter.blobs_skipped_by_tag",
                "{blobs_skipped_by_tag} blobs skipped by tag index"
            );
        }
        host.invocation
            .marker("TAGSFILTER_SINGLE_PASS_SCHEDULE_SCAN_END");
        host.invocation
            .counter("tagsfilter_single_pass_schedule_blobs", scheduled);
        host.invocation.counter(
            "tagsfilter_single_pass_tagidx_skipped_blobs",
            blobs_skipped_by_tag,
        );
        let (shared_file, reservation, spill) = streamed.work?;

        let watch = crate::counters::Stopwatch::start();
        way_dep_node_ids.merge(spill);
        host.invocation.counter(
            "tagsfilter_pass1_consumer_busy_ns",
            consumer_busy_ns.saturating_add(watch.elapsed_ns()),
        );
        host.invocation.counter(
            "tagsfilter_pass1_result_send_wait_ns",
            classify_result_send_wait_ns(host).saturating_sub(send_wait_before),
        );
        // The walk noted a blob without indexdata where the expression
        // filter is index-backed; a later phase's kind pruning notes it
        // otherwise, once (`note_unindexed`).
        let noted = expr_filter.as_ref().is_some_and(BlobFilter::uses_index)
            && catalog.iter().any(|e| e.kind.is_none());
        (noted, shared_file, catalog, reservation)
    };
    // The file is wholly indexed or wholly unindexed (the walk refused a
    // partial one), so one unindexed entry means kind pruning cannot skip.
    let has_unindexed = catalog.iter().any(|e| e.kind.is_none());

    host.invocation.marker("TAGSFILTER_PASS1_END");

    // Expand relation-member closure (skip if no relations matched):
    // - matched relation -> include member nodes/ways/relations
    // - member relations recurse transitively (cycle-safe via set membership)
    host.invocation.marker("TAGSFILTER_CLOSURE_START");
    if has_included_relation {
        if !distrust_metadata && has_unindexed {
            note_unindexed(&mut noted_unindexed, host);
        }
        collect_relation_member_closure(
            &input_file,
            &kind_schedule(&catalog, crate::ElementKind::Relation, distrust_metadata),
            &direct_relation_ids,
            &mut included_relation_ids,
            &direct_way_ids,
            &mut member_way_ids,
            &mut relation_dep_node_ids,
            jobs,
            host,
        )?;
        has_included_way |= !member_way_ids.is_empty();
    }
    host.invocation.marker("TAGSFILTER_CLOSURE_END");

    // A direct match's node refs entered `way_dep_node_ids` in pass 1, so only
    // the ways the closure pulled in still need theirs. With none (every
    // expression without a matched relation, and closures that reach no new
    // way) there is nothing to collect, and the way-blob walk is skipped.
    // Every included way is direct or in `member_way_ids`; that is the
    // whole argument.
    host.invocation.marker("TAGSFILTER_WAYDEPS_START");
    if !member_way_ids.is_empty() {
        if !distrust_metadata && has_unindexed {
            note_unindexed(&mut noted_unindexed, host);
        }
        collect_way_node_dependencies(
            &input_file,
            &kind_schedule(&catalog, crate::ElementKind::Way, distrust_metadata),
            &member_way_ids,
            &mut relation_dep_node_ids,
            reservation,
            jobs,
            host,
        )?;
    }
    host.invocation.marker("TAGSFILTER_WAYDEPS_END");

    // --- Pass 2: Write matching elements via pread-from-workers ---
    // Every scheduled blob is decoded and its included elements re-encoded by
    // parallel workers; there is no raw passthrough (see the pin below).
    //
    // When the way-dependency walk above ran, pass 2 decodes every way blob
    // a second time. That double decode is a deliberate trade, not an
    // oversight. Nodes are written before ways, so emitting the selected
    // ways during the walk would mean holding them until node selection is
    // complete: either a spool of the re-encoded ways (on disk at planet
    // scale under --invert-match, which would give tags-filter a scratch
    // requirement it does not have), or writing ways before nodes into the
    // output staging file and rotating the two byte ranges in place (a
    // writer change that rereads and rewrites the node output). The gain is
    // bounded by the walk itself, a few seconds of a planet relation query,
    // and peak memory is already modest, so neither shape was taken.
    host.invocation.marker("TAGSFILTER_PASS2_START");

    let coords = crate::owned::WayCoords::of_input(&header);
    let mut writer = writer_from_header(
        output,
        options.compression,
        &header,
        &crate::commands::output_header::OutputFacts::carry(coords.rewritten()),
        &options.header,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    // Build pass 2 schedule. Skip blob types not needed (type filter only -
    // no tag index filtering because elements can be included via relation
    // closure without having the matching tag key).
    // `distrust_metadata` drops this filter too: its element-kind decision
    // comes from each blob's indexdata, so a blob whose indexdata mislabels
    // its kind would be skipped with its contents unexamined.
    let blob_filter: Option<BlobFilter> = if invert || distrust_metadata {
        None
    } else {
        // Node blobs are read only when some node is included, as osmium's
        // `get_needed_types` does: a query whose matches and dependencies
        // hold no node (no match at all, or relations without node members
        // or member ways) skips every node blob instead of decoding it to
        // write nothing.
        let has_included_node = !(matched_node_ids.is_empty()
            && way_dep_node_ids.is_empty()
            && relation_dep_node_ids.is_empty());
        Some(BlobFilter::new(
            has_included_node,
            has_included_way,
            has_included_relation,
        ))
    };

    host.invocation
        .marker("TAGSFILTER_PASS2_SCHEDULE_SCAN_START");
    let mut schedule: Vec<crate::scan::classify::ScheduledBlob> = Vec::new();
    let mut blobs_skipped: u64 = 0;
    for entry in &catalog {
        // Type-only filter: skip blob types not needed (no tag index filtering
        // in pass 2 - elements can be included via relation closure without
        // having the matching tag key).
        //
        // The `if let Some(kind) = entry.kind` gate means a blob
        // without indexdata falls through unskipped and decodes fully in
        // pass 2 when the whole file lacks indexdata (`--force`; a partially
        // indexed file never gets here, pass 1's walk refused it). That costs a
        // decode and nothing else: `filter_block_pass2` writes an element
        // only when its ID is in the set for its actual kind, so a blob of a
        // kind the filter would have skipped contributes nothing.
        if entry.kind.is_none() && blob_filter.as_ref().is_some_and(BlobFilter::uses_index) {
            note_unindexed(&mut noted_unindexed, host);
        }
        if let Some(ref filter) = blob_filter
            && let Some(kind) = entry.kind
            && !filter.wants(kind)
        {
            blobs_skipped += 1;
            continue;
        }

        schedule.push(entry.blob);
    }
    drop(catalog);
    host.invocation.marker("TAGSFILTER_PASS2_SCHEDULE_SCAN_END");

    host.invocation
        .counter("tagsfilter_pass2_schedule_blobs", schedule.len());
    host.invocation
        .counter("tagsfilter_pass2_skipped_blobs", blobs_skipped);

    if blobs_skipped > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "tags_filter.pass2_blobs_skipped",
            "pass 2: {blobs_skipped} blobs skipped by element kind"
        );
    }

    let id_sets = Pass2IdSets {
        matched_node_ids: &matched_node_ids,
        direct_way_ids: &direct_way_ids,
        member_way_ids: &member_way_ids,
        direct_relation_ids: &direct_relation_ids,
        included_relation_ids: &included_relation_ids,
        way_dep_node_ids: &way_dep_node_ids,
        relation_dep_node_ids: &relation_dep_node_ids,
    };
    // With tags stripped from dependencies, only a direct node match can
    // require dense tags. Pass 1 already counted every direct match.
    // With no direct match the dense search can stop on its first
    // retained dependent. Retained coordinate and metadata checks
    // still run before re-encoding.
    let may_keep_dense_tags = !remove_tags || matched_records[0] != 0;

    // pread-from-workers: parallel decode + filter, written in schedule order.
    //
    // DO NOT add blob-level raw passthrough here (wire-format ID scanner,
    // "all elements in this blob are in the include set -> write blob raw").
    //
    // Measured end-to-end on 2026-04-18 via a shadow counter that did the
    // full ID-set classification per blob without actually passing anything
    // through raw. Commit `a5c6854` (shadow added) reverted in `0ef4107`
    // (shadow removed), UUID `8c786794`, `w/highway=primary` on planet:
    //
    //   0 / 50,364 pass-2 blobs would have qualified. Zero. Across
    //   17,529 way blobs (0.34 % per-element match rate) and 32,835
    //   node blobs (0.40 % per-element match rate).
    //
    // The math is hostile in general, not just for highway=primary:
    // ~8,000 elements per blob, any realistic per-element match rate
    // (highway=primary at 0.34 %, building=* hypothetically ~10 %),
    // P(all elements match in a blob) is vanishingly small when matches
    // are scattered through the file. Blob filters can rule out matches
    // but cannot prove every element matches. Pass 2 prunes by kind alone
    // to keep referenced elements.
    //
    // The stricter `all_direct` gate (required when `remove_tags` is set,
    // since raw passthrough cannot strip tags off non-direct matches) is
    // tighter than `all_included` and also measured 0 at planet.
    //
    // So: no ID scanner here. No per-group scanner either. This comment
    // is the pin that keeps the door shut. Pread workers are kept for
    // planet safety (no cross-thread PrimitiveBlock retention), not for
    // passthrough.
    {
        let limits = crate::commands::split::Limits::new(writer.compression());
        // A fixed parallelism caps this pool too, not only the classify
        // passes; `Auto` keeps the decode pool's host-derived sizing.
        let decode_threads = parallelism.resolve(|| {
            crate::host::sized_workers(
                &*host.resources,
                crate::tunables::DECODE_WORKERS_RESERVED,
                crate::tunables::DECODE_WORKERS_MIN,
                crate::tunables::DECODE_WORKERS_FALLBACK,
            )
        });

        // The ordered classify pool: results in schedule order, bounded by
        // its window, a failed blob located with the input, its ordinal and
        // its frame offset. Each worker keeps one BlockBuilder and output
        // vector across blobs, built on its own thread.
        // Germany primary-highway pass 2 spent 1.09 s waiting for decoded
        // results and 18 ms on writer credits. The writer reordered up to
        // 0.63 MB of frames. See reference/performance/tags-filter.md.
        crate::scan::classify::parallel_project_phase_ordered(
            &input_file,
            &schedule,
            Some(decode_threads),
            None,
            || (BlockBuilder::new(), Vec::<OwnedBlock>::new()),
            |buffer, (bb, output_blocks): &mut (BlockBuilder, Vec<OwnedBlock>)| {
                output_blocks.clear();
                let block_stats = filter_block_pass2(
                    buffer,
                    &id_sets,
                    remove_tags,
                    may_keep_dense_tags,
                    coords,
                    bb,
                    output_blocks,
                )?;
                flush_local(bb, output_blocks)?;
                crate::commands::split::fit_blocks(output_blocks, &limits)?;
                Ok((std::mem::take(output_blocks), block_stats))
            },
            |_position, (blocks, block_stats): (Vec<OwnedBlock>, FilterByTagsStats)| {
                stats.nodes_matched += block_stats.nodes_matched;
                stats.nodes_from_ways += block_stats.nodes_from_ways;
                stats.nodes_from_relations += block_stats.nodes_from_relations;
                stats.ways_matched += block_stats.ways_matched;
                stats.ways_from_relations += block_stats.ways_from_relations;
                stats.relations_matched += block_stats.relations_matched;
                stats.relations_from_relations += block_stats.relations_from_relations;
                for block in blocks {
                    writer.write_primitive_block_owned(block)?;
                }
                Ok(())
            },
            host,
        )?;
    }

    writer.flush()?;
    host.invocation.marker("TAGSFILTER_PASS2_END");

    // Pass 2 calls a record direct by its ID alone. Every record pass 1
    // matched is in a blob pass 2 reads and is counted direct there, so the
    // totals agree unless the input holds another record of a matched ID
    // (a repeated ID without the HistoricalInformation declaration, refused
    // above). If that record matches too, both counts include it and the
    // run stands: every included record's references were collected. If it
    // does not match, pass 2 counted it as a direct match, so pass 2's
    // total is higher. Then the answer would contain a non-matching record
    // as a match, with its tags kept under remove_tags, and as a way,
    // with refs that were never collected. That run is refused, and the
    // staged output is not published. Three additions per pass-1 blob, in
    // place of re-matching every written record's tags in pass 2.
    let direct = [
        stats.nodes_matched,
        stats.ways_matched,
        stats.relations_matched,
    ];
    if direct != matched_records {
        return Err(crate::Error::invalid_data(format!(
            "objects are selected by ID to include what they refer to, and the input repeats \
             an ID whose records disagree about the expressions: {} node, {} way and {} \
             relation records match, but {}, {} and {} records carry a matched ID. Leave out \
             what they refer to, so that each record is judged alone, or remove the repeats \
             first.",
            matched_records[0],
            matched_records[1],
            matched_records[2],
            direct[0],
            direct[1],
            direct[2],
        )));
    }
    Ok(stats)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Expand relation membership transitively for default tags-filter mode:
/// every relation reachable from a direct match through relation members
/// joins `included_relation_ids` (which holds the direct matches on entry),
/// and the node and way members of every included relation are collected.
///
/// At most two reads of the relation blobs, whatever the nesting depth
/// (see [`crate::commands::relation_closure`]). The first collects the direct
/// matches' members and every other relation's relation-to-relation edges;
/// only `direct_relation_ids`, which nobody mutates during the read,
/// decides which records are collected. The closure is then walked in
/// memory with an explicit worklist, an ID entering `reached` when it is
/// queued, so a cycle, a self-loop or a shared descendant is expanded once,
/// and a direct match reached again is not (the first read took all its
/// members). The second read runs only when the walk reached a relation
/// that is not direct, and collects the node and way members of exactly
/// those. Every record of a collected ID is expanded, so a repeated
/// relation ID contributes the members of each of its records. A reached
/// ID the file does not hold contributes nothing.
///
/// The second read scans every relation blob. Replaying only the blobs that
/// hold reached IDs (positions recorded in read 1, every record of a
/// repeated ID kept) was not built: the whole closure, both reads and the
/// walk, measured 0.9 s of a 55.5 s planet `r/type=route` run (bygg,
/// 2026-11-24), so even a free replay sits under the 2-3 % noise floor on
/// that workload.
///
/// Provenance stays with pass 2: a direct match keeps its direct
/// attribution however it was reached, a way already in `direct_way_ids`
/// never becomes a member way (its refs were collected in pass 1), and
/// every relation member node lands in `relation_dep_node_ids`.
///
/// The fixed point this replaced decoded every relation blob once per
/// nesting level and held each worker's member vectors for a whole
/// iteration; this streams per-blob vectors to the consumer.
///
/// `schedule` comes from [`kind_schedule`], which widens it to every OsmData
/// blob under `--distrust-metadata`.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn collect_relation_member_closure(
    shared_file: &crate::read::input::InputFile,
    schedule: &[crate::scan::classify::ScheduledBlob],
    direct_relation_ids: &IdSet,
    included_relation_ids: &mut IdSet,
    direct_way_ids: &IdSet,
    member_way_ids: &mut IdSet,
    relation_dep_node_ids: &mut IdSet,
    jobs: Option<usize>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    use crate::commands::relation_closure::{EdgeStore, RelationRefs, relation_phase};

    // Non-direct relations reached by the walk: the second read's set.
    let mut reached = IdSet::new();
    let mut worklist: Vec<i64> = Vec::new();
    let mut edges = EdgeStore::default();
    let mut store_failed: Option<crate::Error> = None;
    let mut merge_members = |refs: &RelationRefs| {
        for &id in &refs.nodes {
            relation_dep_node_ids.insert(id);
        }
        for &id in &refs.ways {
            if !direct_way_ids.get(id) {
                member_way_ids.insert(id);
            }
        }
    };
    relation_phase(
        shared_file,
        schedule,
        None,
        direct_relation_ids,
        true,
        jobs,
        |refs| {
            // After a store failure the run fails; drain without growing.
            if store_failed.is_some() {
                return;
            }
            merge_members(&refs);
            for &id in &refs.relations {
                if !direct_relation_ids.get(id) && reached.insert_if_new(id) {
                    worklist.push(id);
                }
            }
            if let Err(e) = edges.extend(&refs.edges) {
                store_failed = Some(e);
            }
        },
        host,
    )?;
    if let Some(e) = store_failed {
        return Err(e);
    }
    host.invocation
        .counter("tagsfilter_relation_edges", edges.len());

    if worklist.is_empty() {
        return Ok(());
    }
    edges.walk(worklist, &host.invocation, |id| {
        !direct_relation_ids.get(id) && reached.insert_if_new(id)
    })?;

    relation_phase(
        shared_file,
        schedule,
        None,
        &reached,
        false,
        jobs,
        |refs| merge_members(&refs),
        host,
    )?;
    included_relation_ids.merge(reached);
    Ok(())
}

/// One OsmData blob from pass 1's header walk: its schedule entry (with the
/// kind claim `kind_claims` chose) and the kind its indexdata declares,
/// `None` for an unindexed blob. Positions are not kept: each phase's
/// schedule is cut from the catalog in file order and its pool numbers it
/// from zero, while the entry keeps the blob's file ordinal and offsets.
///
/// The indexdata `min_id` / `max_id` are not kept, so no schedule is pruned
/// by `IdSet::any_in_numeric_range` as getid's is. Not pursued on a
/// hypothesis, not a measurement: at planet `r/type=route` (bygg,
/// 2026-11-24) the closure pulls in 22.7 M member ways and 258 M nodes,
/// about 1,300 member ways per way blob on average, scattered by ID, so few
/// if any way or node blobs are expected to hold none. Range pruning would
/// also add a trust dependency on the range claim, covering every blob a
/// repeated ID may occupy. Count zero-hit blobs per kind before revisiting.
#[derive(Clone, Copy)]
struct CatalogEntry {
    blob: crate::scan::classify::ScheduledBlob,
    kind: Option<crate::ElementKind>,
}

/// The schedule of a reference-expansion scan over blobs of `kind`, cut
/// from the pass-1 catalog: the blobs claiming `kind` and every unindexed
/// one (its kind is known only once decoded), or every blob under
/// `--distrust-metadata`.
///
/// A per-kind schedule selects blobs on the kind their *indexdata* declares,
/// which is exactly the claim `--distrust-metadata` says it will not believe.
/// Leaving these two scans narrowed was the flag's second layer: the initial
/// pass switched off blob filtering for the direct-match pass and for pass 2,
/// so a mislabelled way or relation blob had its matches found and written,
/// but its *referenced members* were never collected - the output silently
/// omitted required dependencies while the flag promised an answer that
/// depends only on element data. Under `--distrust-metadata` the schedule is
/// every OsmData blob and the per-element `if let Element::Way(_)` /
/// `Element::Relation(_)` match inside each scan does the kind selection from
/// decoded data instead.
fn kind_schedule(
    catalog: &[CatalogEntry],
    kind: crate::ElementKind,
    distrust_metadata: bool,
) -> Vec<crate::scan::classify::ScheduledBlob> {
    catalog
        .iter()
        .filter(|e| distrust_metadata || e.kind.is_none_or(|k| k == kind))
        .map(|e| e.blob)
        .collect()
}

fn classify_result_send_wait_ns(host: &crate::host::Entered<'_>) -> u64 {
    let mut wait = 0;
    host.invocation.metrics().unordered.for_each(|name, value| {
        if name == "classify_unordered_result_send_wait_ns" {
            wait = value;
        }
    });
    wait
}

/// The way-ref sets' reservation, from the size the header walker captured
/// (`file_len`) alone: pass 1's workers start before the walk has claimed
/// any node maximum. Below the direct directory's edge a reservation is
/// vacant cells, and a 4 MiB chunk materialises when a ref first lands in
/// it, so on an honest file the only refs this covers beyond what the node
/// claim covered are those above the file's highest node (dangling refs),
/// each materialising its chunk densely instead of spilling. Per set the
/// bitmaps stay within `TAGS_FILTER_PREALLOC_IDS_PER_BYTE / 8` times the
/// input's size, plus a chunk of rounding; the way-dependency scan's set is
/// a second such set. An unindexed file is reserved the same way, so its
/// refs no longer all go through the consumer's serial union.
fn way_ref_reservation(file_len: u64) -> i64 {
    IdSet::lazy_file_bound(file_len, crate::tunables::TAGS_FILTER_PREALLOC_IDS_PER_BYTE)
}

/// Report, once across the run's phases, that a blob without indexdata
/// keeps kind pruning from skipping it: the walk already did when the
/// expression filter is index-backed (`noted`).
fn note_unindexed(noted: &mut bool, host: &crate::host::Entered<'_>) {
    if !*noted {
        *noted = true;
        crate::read::header_walker::note_filter_without_indexdata(
            &host.diagnostics,
            &host.invocation,
        );
    }
}

fn reserve_way_refs(set: &mut IdSet, reservation: i64) {
    set.pre_allocate(reservation);
}

/// Publish only after the validated blob has been classified. The worker
/// keeps its ref buffer while the consumer receives only uncovered IDs.
fn publish_way_refs(set: &IdSet, max: i64, refs: &[i64]) -> Vec<i64> {
    let mut spill = Vec::new();
    let mut batch = crate::idset::AtomicWordBatch::new(set);
    for &id in refs {
        if id < 0 || id > max || !batch.insert(id) {
            spill.push(id);
        }
    }
    spill
}

/// Scan all way blobs and add the node refs of the closure's member ways
/// (direct matches collected theirs in pass 1). Like getid's dependency scans
/// it checks the IDs and references only; the write pass checks the rest of
/// what it writes.
///
/// `schedule` comes from [`kind_schedule`], which widens it to every OsmData
/// blob under `--distrust-metadata`.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn collect_way_node_dependencies(
    shared_file: &crate::read::input::InputFile,
    schedule: &[crate::scan::classify::ScheduledBlob],
    member_way_ids: &IdSet,
    relation_dep_node_ids: &mut IdSet,
    reservation: i64,
    jobs: Option<usize>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    use crate::read::project_spans::WaySpans;

    let mut reserved = IdSet::new();
    reserve_way_refs(&mut reserved, reservation);
    // A shared bitmap keeps memory independent of the worker count. The
    // existing relation-node set also serves as the consumer's spill set.
    // Record only the selected ways' ref spans during validation. The write
    // pass checks metadata and tag values when it needs them for output.
    crate::scan::classify::parallel_project_phase(
        shared_file,
        schedule,
        jobs,
        || (Vec::new(), Vec::new()),
        |_, buffer, (ways, node_ids)| {
            node_ids.clear();
            let (WaySpans { .. }, accepted) =
                buffer.project_ids_and_refs(|_, _| WaySpans::new(Some(member_way_ids), ways))?;
            for way in ways.iter() {
                node_ids.extend(way.refs(&accepted)?);
            }
            Ok(publish_way_refs(&reserved, reservation, node_ids))
        },
        |_seq, node_ids| {
            for id in node_ids {
                relation_dep_node_ids.insert(id);
            }
        },
        host,
    )?;

    relation_dep_node_ids.merge(reserved);
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// Tests use `unwrap()` throughout because panicking is the correct failure mode
// for unit tests -- it immediately fails the test with a clear backtrace pointing
// to the exact call site. Propagating Results via `-> Result<()>` in tests would
// lose the backtrace and produce less actionable error messages. The crate-wide
// `unwrap_used = "deny"` lint is designed for production code where panics are
// unacceptable; test code is exempt via this module-level allow.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::owned::TypeFilter;
    use crate::writer::PbfWriter;
    use crate::{ElementKind, MemberId};
    use std::path::Path;

    #[test]
    fn single_pass_filters_matching_elements() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        let file = std::fs::File::create(&input).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&crate::write::HeaderBuilder::new().build().unwrap())
            .unwrap();
        let mut block = BlockBuilder::new();
        block.add_node(1, 0, 0, [("amenity", "bench")], None);
        block.add_node(2, 0, 0, [("name", "untagged-match")], None);
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();

        let expressions = ["amenity".parse().unwrap()];
        let output = dir.path().join("output.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let staged = staged.bind(&host.invocation).unwrap();
        tags_filter_single_pass(
            &PinnedInput::pin(&input, &host).unwrap(),
            &staged,
            &expressions,
            &FilterByTagsOptions {
                references: References::Omit,
                ..FilterByTagsOptions::default()
            },
            &host,
        )
        .unwrap();
        staged.publish().unwrap();
        let mut ids = Vec::new();
        ElementReader::open_in(&output, false, &host)
            .unwrap()
            .for_each(|element| match element {
                Element::DenseNode(node) => ids.push(node.id()),
                Element::Node(node) => ids.push(node.id()),
                Element::Way(way) => ids.push(way.id()),
                Element::Relation(relation) => ids.push(relation.id()),
            })
            .unwrap();
        assert_eq!(ids, vec![1]);
    }

    /// Three blobs, one per kind, each carrying indexdata only where `indexed`
    /// says so, to model a partially indexed input:
    ///   node blob:     nodes 1..=4, node 1 tagged `amenity=cafe`
    ///   way blob:      way 10 `highway=primary` refs [1, 2];
    ///                  way 11 `building=yes` refs [3, 4]
    ///   relation blob: rel 100 `type=route` -> [rel 101];
    ///                  rel 101 untagged -> [way 11, node 4]
    /// Reaching way 11 and nodes 3 and 4 from rel 100 takes a second closure
    /// iteration and then the way-dependency scan.
    fn write_partial_fixture(path: &Path, indexed: [bool; 3]) {
        fn write(writer: &mut PbfWriter<std::io::BufWriter<std::fs::File>>, b: &[u8], idx: bool) {
            if idx {
                writer.write_primitive_block(b).unwrap();
            } else {
                writer.write_primitive_block_no_indexdata(b).unwrap();
            }
        }
        let file = std::fs::File::create(path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&crate::write::HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let meta = crate::block_builder::Metadata {
            version: 2,
            timestamp: 1_600_000_000,
            changeset: 7,
            uid: 3,
            user: "u",
            visible: true,
        };
        let meta = Some(&meta);
        let none = std::iter::empty::<(&str, &str)>;
        let mut block = BlockBuilder::new();
        block.add_node(1, 10, 10, [("amenity", "cafe")], meta);
        for id in 2..=4_i64 {
            block.add_node(id, 10, 10, none(), meta);
        }
        write(&mut writer, block.take().unwrap().unwrap(), indexed[0]);
        block.add_way(10, [("highway", "primary")], &[1, 2], meta);
        block.add_way(11, [("building", "yes")], &[3, 4], meta);
        write(&mut writer, block.take().unwrap().unwrap(), indexed[1]);
        let rel100 = [MemberData {
            id: MemberId::Relation(101),
            role: "",
        }];
        block.add_relation(100, [("type", "route")], &rel100, meta);
        let rel101 = [
            MemberData {
                id: MemberId::Way(11),
                role: "outer",
            },
            MemberData {
                id: MemberId::Node(4),
                role: "label",
            },
        ];
        block.add_relation(101, none(), &rel101, meta);
        write(&mut writer, block.take().unwrap().unwrap(), indexed[2]);
        writer.flush().unwrap();
    }

    /// What one run gave: output bytes, (kind, id) in file order, the stats.
    type FilterRun = (Vec<u8>, Vec<(char, i64)>, [u64; 7]);

    /// One run, or the library's refusal of it.
    #[expect(
        clippy::unwrap_in_result,
        reason = "test helper: the command's result is what is under test, the fixture I/O \
                  around it is not"
    )]
    fn run_filter(
        input: &Path,
        expression: &str,
        mode: &str,
        force: bool,
    ) -> crate::Result<FilterRun> {
        let dir = crate::path_guard::tests::scratch();
        let options = FilterByTagsOptions {
            references: match mode {
                "omit-referenced" => References::Omit,
                "remove-tags" => References::IncludeWithoutTags,
                _ => References::Include,
            },
            invert: mode == "invert",
            distrust_blob_indexes: mode == "distrust-metadata",
            allow_unindexed: force,
            ..FilterByTagsOptions::default()
        };
        let output = dir.path().join("out.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let s = filter_by_tags(
            input,
            staged,
            &[expression.parse().unwrap()],
            &options,
            &host,
        )?;
        let mut elements = Vec::new();
        ElementReader::open_in(&output, false, &host)
            .unwrap()
            .for_each(|element| match element {
                Element::DenseNode(n) => elements.push(('n', n.id())),
                Element::Node(n) => elements.push(('n', n.id())),
                Element::Way(w) => elements.push(('w', w.id())),
                Element::Relation(r) => elements.push(('r', r.id())),
            })
            .unwrap();
        let stats = [
            s.nodes_matched,
            s.nodes_from_ways,
            s.nodes_from_relations,
            s.ways_matched,
            s.ways_from_relations,
            s.relations_matched,
            s.relations_from_relations,
        ];
        Ok((std::fs::read(&output).unwrap(), elements, stats))
    }

    /// A partially indexed input, in either order, is refused on every
    /// two-pass path, `--invert-match` and `--distrust-metadata` included,
    /// with the typed partial missing-indexdata error located at the first
    /// unindexed data blob. An unindexed head is refused by the first-blob gate first where
    /// a mode has one, and by the partial refusal under `--force`. The wholly
    /// indexed file runs every case, so the fixture itself is sound.
    #[test]
    fn partial_index_in_either_order_is_refused_on_every_path() {
        let dir = crate::path_guard::tests::scratch();
        let whole = dir.path().join("whole.pbf");
        write_partial_fixture(&whole, [true; 3]);
        let route: &[(char, i64)] = &[('n', 3), ('n', 4), ('w', 11), ('r', 100), ('r', 101)];
        /// An expression, a mode, and the expected output.
        type Case<'a> = (&'a str, &'a str, &'a [(char, i64)]);
        let cases: [Case<'_>; 7] = [
            ("r/type=route", "two-pass", route),
            ("r/type=route", "remove-tags", route),
            ("r/type=route", "distrust-metadata", route),
            (
                "w/highway=primary",
                "two-pass",
                &[('n', 1), ('n', 2), ('w', 10)],
            ),
            (
                "r/type=route",
                "invert",
                &[
                    ('n', 1),
                    ('n', 2),
                    ('n', 3),
                    ('n', 4),
                    ('w', 10),
                    ('w', 11),
                    ('r', 101),
                ],
            ),
            ("r/type=route", "omit-referenced", &[('r', 100)]),
            ("amenity", "omit-referenced", &[('n', 1)]),
        ];
        for (expression, mode, expected) in cases {
            let reference = run_filter(&whole, expression, mode, false).unwrap();
            assert_eq!(reference.1, expected, "reference: {expression}, {mode}");
        }
        // (name, mask, ordinal of the first unindexed data blob; the header
        // is 0).
        for (name, mask, first_unindexed) in [
            ("indexed head", [true, false, false], 2_u64),
            ("unindexed head", [false, true, true], 1),
        ] {
            let partial = dir.path().join(format!("{name}.pbf"));
            write_partial_fixture(&partial, mask);
            // `-R` refuses mid-write, which this crate's test builds assert
            // on (a writer dropped unflushed); the CLI input-contract table
            // pins it, in both orders.
            for &(expression, mode, _) in cases.iter().filter(|c| c.1 != "omit-referenced") {
                for force in [false, true] {
                    let what = format!("{name}, {expression}, {mode}, force {force}");
                    let err = run_filter(&partial, expression, mode, force)
                        .expect_err(&format!("{what}: a partially indexed input ran"));
                    let crate::error::ErrorKind::MissingIndexdata { partial, .. } = err.kind()
                    else {
                        panic!("{what}: {err:?}");
                    };
                    // Only an unindexed head meets a first-blob gate, and only
                    // in a mode that has one and without --force.
                    let gated =
                        !mask[0] && !force && !matches!(mode, "invert" | "distrust-metadata");
                    assert_eq!(*partial, !gated, "{what}: {err:?}");
                    if *partial {
                        assert_eq!(err.blob_index(), Some(first_unindexed), "{what}");
                    }
                }
            }
        }
    }

    /// Two-pass pass 1 reads the blobs the walk publishes before the walk
    /// reaches an unindexed blob far past them; the walk's partial-index
    /// refusal still decides the run, located at that blob.
    #[test]
    fn two_pass_refuses_a_late_partial_index_after_workers_start() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("late-unindexed.pbf");
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::None);
        writer
            .write_header(&crate::write::HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut nodes = BlockBuilder::new();
        nodes.add_node(1, 0, 0, [("amenity", "bench")], None);
        let node = nodes.take().unwrap().unwrap();
        // The tail lies beyond the scanner queue and the pool's channels.
        for _ in 0..2_048 {
            writer.write_primitive_block(node).unwrap();
        }
        let mut ways = BlockBuilder::new();
        ways.add_way(10, [("highway", "primary")], &[1], None);
        writer
            .write_primitive_block_no_indexdata(ways.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
        drop(writer);

        for expression in ["amenity", "w/highway=primary"] {
            let err = run_filter(&path, expression, "two-pass", false)
                .expect_err("a late partial index refuses the run");
            assert!(
                matches!(
                    err.kind(),
                    crate::error::ErrorKind::MissingIndexdata { partial: true, .. }
                ),
                "{expression}: {err:?}"
            );
            assert_eq!(err.blob_index(), Some(2_049), "{expression}");
        }
    }

    /// A mixed-sign graph whose every negative element has an untagged
    /// positive magnitude twin, so a fold onto `|id|` shows as an extra twin
    /// and a drop as a missing negative:
    ///   nodes -3..=-6 and 3..=6; n-6 `amenity=bench`, n6 untagged
    ///   way -8 `highway=primary` refs [-4, 6]; way -9 untagged refs [-4, -5];
    ///   ways 8 and 9 the untagged twins
    ///   rel -1 `type=route` -> [rel -2]; rel -2 `name=x` -> [rel -1, node -3,
    ///   way -9]; rels 1 and 2 the twins, untagged
    /// The route closure reaches n-3 only as a relation member and n-5 only
    /// through the member way w-9, and closes the r-1/r-2 cycle.
    fn write_signed_fixture(path: &Path) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&crate::write::HeaderBuilder::new().build().unwrap())
            .unwrap();
        let none = std::iter::empty::<(&str, &str)>;
        let mut block = BlockBuilder::new();
        for id in [-3_i64, -4, -5] {
            block.add_node(id, 10, 10, none(), None);
        }
        block.add_node(-6, 10, 10, [("amenity", "bench")], None);
        for id in 3..=6_i64 {
            block.add_node(id, 10, 10, none(), None);
        }
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        block.add_way(-8, [("highway", "primary")], &[-4, 6], None);
        block.add_way(-9, none(), &[-4, -5], None);
        block.add_way(8, none(), &[4, 6], None);
        block.add_way(9, none(), &[4, 5], None);
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        for sign in [-1_i64, 1] {
            let to_partner = [MemberData {
                id: MemberId::Relation(2 * sign),
                role: "",
            }];
            let back = [
                MemberData {
                    id: MemberId::Relation(sign),
                    role: "",
                },
                MemberData {
                    id: MemberId::Node(3 * sign),
                    role: "",
                },
                MemberData {
                    id: MemberId::Way(9 * sign),
                    role: "",
                },
            ];
            if sign < 0 {
                block.add_relation(sign, [("type", "route")], &to_partner, None);
                block.add_relation(2 * sign, [("name", "x")], &back, None);
            } else {
                block.add_relation(sign, none(), &to_partner, None);
                block.add_relation(2 * sign, none(), &back, None);
            }
        }
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
    }

    /// Every set of the two-pass path is signed: a negative direct match,
    /// way dependency, relation member, member way and nested relation is
    /// selected exactly, the cycle through negative relations terminates,
    /// no positive twin is folded in, and the direct and referenced
    /// counters (which read the direct sets) count the negatives.
    #[test]
    fn two_pass_selects_negative_ids_exactly() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("signed.pbf");
        write_signed_fixture(&input);
        let route: &[(char, i64)] = &[
            ('n', -5),
            ('n', -4),
            ('n', -3),
            ('r', -2),
            ('r', -1),
            ('w', -9),
        ];
        // nodes matched, from ways, from relations; ways matched, from
        // relations; relations matched, from relations.
        let route_stats = [0, 0, 3, 0, 1, 1, 1];
        type Case<'a> = (&'a str, &'a str, &'a [(char, i64)], [u64; 7]);
        let cases: [Case<'_>; 5] = [
            ("r/type=route", "two-pass", route, route_stats),
            ("r/type=route", "remove-tags", route, route_stats),
            ("r/type=route", "distrust-metadata", route, route_stats),
            (
                "w/highway=primary",
                "two-pass",
                &[('n', -4), ('n', 6), ('w', -8)],
                [0, 2, 0, 1, 0, 0, 0],
            ),
            (
                "n/amenity=bench",
                "two-pass",
                &[('n', -6)],
                [1, 0, 0, 0, 0, 0, 0],
            ),
        ];
        for (expression, mode, expected, stats) in cases {
            let (_, mut elements, got) = run_filter(&input, expression, mode, false).unwrap();
            elements.sort_unstable();
            assert_eq!(elements, expected, "{expression}, {mode}");
            assert_eq!(got, stats, "{expression}, {mode}: counters");
        }
    }

    #[test]
    fn way_refs_spill_past_the_reservation_and_keep_their_sign() {
        let mut set = IdSet::new();
        reserve_way_refs(&mut set, 5);
        let refs = vec![3, 5, 6, -3, i64::MAX, 3];
        let uncovered = publish_way_refs(&set, 5, &refs);
        assert_eq!(uncovered, [6, -3, i64::MAX]);
        assert!(set.get(3));
        assert!(set.get(5));
        assert!(!set.get(6)); // A rounded-up atomic word can hold it.
        assert!(!set.get(-3));

        let mut spill = IdSet::new();
        for id in uncovered {
            spill.insert(id);
        }
        set.merge(spill);
        assert_eq!(
            set.iter_numeric_from(i64::MIN).collect::<Vec<_>>(),
            [-3, 3, 5, 6, i64::MAX],
        );
    }

    #[test]
    fn indexed_atomic_way_dependencies_match_the_unindexed_path() {
        let dir = crate::path_guard::tests::scratch();
        let indexed = dir.path().join("indexed.pbf");
        let unindexed = dir.path().join("unindexed.pbf");
        write_partial_fixture(&indexed, [true; 3]);
        write_partial_fixture(&unindexed, [false; 3]);
        for expression in ["w/highway=primary", "r/type=route"] {
            assert_eq!(
                run_filter(&indexed, expression, "two-pass", true).unwrap(),
                run_filter(&unindexed, expression, "two-pass", true).unwrap(),
            );
        }
    }

    #[test]
    fn member_way_scan_skips_info_on_unselected_ways() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, way};

        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("member-way.pbf");
        let mut writer = PbfWriter::new(std::fs::File::create(&input).unwrap(), Compression::None);
        writer
            .write_header(&crate::write::HeaderBuilder::new().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 0, 0, [], None);
        writer
            .write_primitive_block(builder.take().unwrap().unwrap())
            .unwrap();
        let mut broken = way(11, &[1], (1, 2));
        field_bytes(&mut broken, 4, &[0x08]);
        let ways = block(
            &["", "highway", "primary"],
            &[Group {
                ways: vec![way(10, &[1], (1, 2)), broken],
                ..Group::default()
            }],
        );
        writer.write_primitive_block(&ways).unwrap();
        let err = PrimitiveBlock::from_vec(ways).unwrap_err();
        assert!(
            matches!(
                err.kind(),
                crate::error::ErrorKind::WireFormat {
                    msg: "truncated varint"
                }
            ),
            "{err}"
        );
        builder.add_relation(
            20,
            [("type", "route")],
            &[MemberData {
                id: MemberId::Way(10),
                role: "",
            }],
            None,
        );
        writer
            .write_primitive_block(builder.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();

        let (_, elements, _) = run_filter(&input, "r/type=route", "two-pass", false).unwrap();
        assert_eq!(elements, [('n', 1), ('w', 10), ('r', 20)]);
    }

    fn parse(texts: &[&str]) -> Vec<TagExpression> {
        texts.iter().map(|text| text.parse().unwrap()).collect()
    }

    #[test]
    fn requires_indexdata_where_kinds_are_skipped() {
        let all_kinds = parse(&["highway"]);
        let ways = parse(&["w/highway"]);
        let together_all = parse(&["nw/name", "r/type"]);
        let direct = FilterByTagsOptions {
            references: References::Omit,
            ..FilterByTagsOptions::default()
        };
        assert!(!direct.requires_indexdata(&all_kinds));
        assert!(!direct.requires_indexdata(&together_all));
        assert!(direct.requires_indexdata(&ways));
        let default = FilterByTagsOptions::default();
        assert!(default.requires_indexdata(&all_kinds));
        for never in [
            FilterByTagsOptions {
                invert: true,
                ..FilterByTagsOptions::default()
            },
            FilterByTagsOptions {
                distrust_blob_indexes: true,
                ..FilterByTagsOptions::default()
            },
        ] {
            assert!(!never.requires_indexdata(&ways));
        }
    }

    /// No expressions is refused in every mode, before the input is looked
    /// for: inverted it would otherwise take the whole file.
    #[test]
    fn an_empty_list_of_expressions_is_refused() {
        let dir = crate::path_guard::tests::scratch();
        let host = crate::host::Host::for_tests();
        for invert in [false, true] {
            let output = crate::output::Output::new(
                dir.path().join("out.pbf"),
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap();
            crate::test_support::assert_err_kind!(
                filter_by_tags(
                    &dir.path().join("missing.pbf"),
                    output,
                    &[],
                    &FilterByTagsOptions {
                        invert,
                        ..FilterByTagsOptions::default()
                    },
                    &host,
                ),
                crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("tag expression"),
            );
        }
        assert!(!dir.path().join("out.pbf").exists());
    }

    /// A fixed count sizes the decode pool of the single pass too: a second
    /// worker in it fails to start here, so only a run that wants one
    /// succeeds. (The other route's workers are not in such a pool; the test
    /// after this one counts them.)
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_fixed_parallelism_sizes_the_single_pass() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_partial_fixture(&input, [true; 3]);
        let host = crate::host::Host::for_tests();
        host.invocation
            .faults()
            .built_pool_spawn_fail_at
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let output = crate::output::Output::new(
            dir.path().join("output.pbf"),
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .unwrap();
        let options = FilterByTagsOptions {
            references: References::Omit,
            parallelism: crate::Parallelism::from_jobs(1),
            ..FilterByTagsOptions::default()
        };
        let stats =
            filter_by_tags(&input, output, &parse(&["w/highway"]), &options, &host).unwrap();
        assert_eq!((stats.total_nodes(), stats.total_ways()), (0, 1));
    }

    /// A fixed count is the number of workers in every pool of the route that
    /// follows references: pass 1, the two reads of relations, the way
    /// dependencies and pass 2.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_fixed_parallelism_sizes_every_pool_of_the_reference_route() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_partial_fixture(&input, [true; 3]);
        for jobs in 1..=3 {
            let host = crate::host::Host::for_tests();
            let output = crate::output::Output::new(
                dir.path().join(format!("{jobs}.pbf")),
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap();
            let options = FilterByTagsOptions {
                parallelism: crate::Parallelism::from_jobs(jobs),
                ..FilterByTagsOptions::default()
            };
            let stats =
                filter_by_tags(&input, output, &parse(&["r/type=route"]), &options, &host).unwrap();
            assert_eq!(
                (stats.relations_from_relations, stats.ways_from_relations),
                (1, 1),
                "the closure ran"
            );
            assert_eq!(
                stats.nodes_from_relations, 2,
                "one is a member, the other only a node of the way"
            );
            let started = host.invocation.faults().pool_workers.lock().unwrap();
            assert_eq!(*started, [jobs; 5], "{jobs} jobs");
        }
    }

    type Tags<'a> = &'a [(&'a str, &'a str)];

    /// Writes `n1` twice (tags per record), `n2`, and `w10` twice (tags and
    /// refs per record), under a header that declares history or not.
    fn write_repeat_fixture(
        path: &Path,
        historical: bool,
        nodes: [Tags<'_>; 2],
        ways: [(Tags<'_>, &[i64]); 2],
    ) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        let mut header = crate::write::HeaderBuilder::new();
        if historical {
            header = header.historical();
        }
        writer.write_header(&header.build().unwrap()).unwrap();
        let mut block = BlockBuilder::new();
        for tags in nodes {
            block.add_node(1, 10, 10, tags.iter().copied(), None);
        }
        block.add_node(2, 10, 10, std::iter::empty::<(&str, &str)>(), None);
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        for (tags, refs) in ways {
            block.add_way(10, tags.iter().copied(), refs, None);
        }
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
    }

    /// Default mode selects by ID, so a repeated ID whose records disagree
    /// about the expression is refused (a non-matching record would be
    /// written as a match, a non-matching way with refs never collected),
    /// and so is any input declaring history. Repeats that agree run, every
    /// record counted; `-R` decides per record and runs on all of them.
    #[test]
    fn two_pass_refuses_repeated_ids_whose_records_disagree() {
        let dir = crate::path_guard::tests::scratch();
        let cafe: &[(&str, &str)] = &[("amenity", "cafe")];
        let school: &[(&str, &str)] = &[("amenity", "school")];
        let primary: &[(&str, &str)] = &[("highway", "primary")];
        let track: &[(&str, &str)] = &[("highway", "track")];
        let path = dir.path().join("repeat.pbf");
        let refusal = |expression: &str, mode: &str| {
            let err = run_filter(&path, expression, mode, false)
                .expect_err(&format!("{expression}, {mode}: ran"));
            assert!(
                matches!(err.kind(), crate::error::ErrorKind::InvalidData { .. }),
                "{err:?}"
            );
            err.to_string()
        };

        write_repeat_fixture(
            &path,
            false,
            [cafe, school],
            [(primary, &[1]), (track, &[2])],
        );
        for mode in ["two-pass", "remove-tags"] {
            assert!(refusal("n/amenity=cafe", mode).contains("repeats an ID"));
            assert!(refusal("w/highway=primary", mode).contains("repeats an ID"));
        }
        assert!(refusal("n/amenity=school", "invert").contains("repeats an ID"));
        let (_, elements, _) =
            run_filter(&path, "w/highway=primary", "omit-referenced", false).unwrap();
        assert_eq!(elements, [('w', 10)]);

        write_repeat_fixture(
            &path,
            false,
            [cafe, cafe],
            [(primary, &[1]), (primary, &[2])],
        );
        let (_, elements, stats) = run_filter(&path, "n/amenity=cafe", "two-pass", false).unwrap();
        assert_eq!(elements, [('n', 1), ('n', 1)]);
        assert_eq!(stats, [2, 0, 0, 0, 0, 0, 0]);
        let (_, elements, stats) =
            run_filter(&path, "w/highway=primary", "two-pass", false).unwrap();
        assert_eq!(
            elements,
            [('n', 1), ('n', 1), ('n', 2), ('w', 10), ('w', 10)]
        );
        assert_eq!(stats, [0, 3, 0, 2, 0, 0, 0]);

        write_repeat_fixture(
            &path,
            true,
            [cafe, cafe],
            [(primary, &[1]), (primary, &[1])],
        );
        let err = run_filter(&path, "n/amenity=cafe", "two-pass", false)
            .expect_err("a declared history ran");
        assert!(
            matches!(
                err.kind(),
                crate::error::ErrorKind::HistoryNotAccepted { .. }
            ),
            "{err:?}"
        );
        let (_, elements, _) =
            run_filter(&path, "n/amenity=cafe", "omit-referenced", false).unwrap();
        assert_eq!(elements, [('n', 1), ('n', 1)]);
    }

    #[test]
    fn element_matches_respects_type_filter() {
        let expr = TagExpression {
            type_filter: TypeFilter {
                nodes: false,
                ways: true,
                relations: false,
            },
            matcher: crate::tag_expr::parse_expression("highway")
                .expect("parse")
                .matcher,
        };
        let tags = [("highway", "primary")];
        let one = std::slice::from_ref(&expr);
        assert!(!element_matches(one, &tags, ElementKind::Node));
        assert!(element_matches(one, &tags, ElementKind::Way));
        assert!(!element_matches(one, &tags, ElementKind::Relation));
    }

    #[test]
    fn element_matches_or_semantics() {
        let exprs = vec![
            TagExpression {
                type_filter: TypeFilter::all(),
                matcher: crate::tag_expr::parse_expression("amenity")
                    .expect("parse")
                    .matcher,
            },
            TagExpression {
                type_filter: TypeFilter::all(),
                matcher: crate::tag_expr::parse_expression("highway=primary")
                    .expect("parse")
                    .matcher,
            },
        ];
        assert!(element_matches(
            &exprs,
            &[("amenity", "bench")],
            ElementKind::Node
        ));
        assert!(element_matches(
            &exprs,
            &[("highway", "primary")],
            ElementKind::Way
        ));
        assert!(!element_matches(
            &exprs,
            &[("name", "foo")],
            ElementKind::Node
        ));
    }
}
