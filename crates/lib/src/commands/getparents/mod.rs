//! Reverse lookup: find ways/relations referencing given IDs. Equivalent to `osmium getparents`.
//!
//! One pipelined read of the whole file that decides every data blob by its
//! header and fetches only the blob kinds whose bodies can contribute
//! matches. Decode workers scan and frame the output; the reorder buffer
//! delivers it to the writer in file order.
//!
//! Node blobs are read only for `--add-self`, and then only those whose
//! claimed ID range holds a queried node, so the ~75 % of planet bytes that
//! nodes occupy stay unread. Way blobs are all read when a node is queried
//! (any way may ref it), otherwise only for `--add-self` of a way whose ID
//! the blob's claimed range holds; relation blobs when the query is
//! non-empty. `Selection` is that rule.

use super::getid::{ElementIds, SelectedEncoder};
use crate::ElementKind;
use crate::block_builder::{BlockBuilder, OwnedBlock};
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{flush_local, writer_from_header_bytes};
use crate::read::block::{Selection as RecordSelection, SelectionRefs};
use crate::read::input::{InputSource, PinnedInput};
use crate::write::OutputBackend;
use crate::write::compression::Compression;
use crate::{ElementReader, MemberId};

use super::Result;

/// Options of [`select_parents`].
#[derive(Clone, Debug, Default)]
pub struct SelectParentsOptions {
    /// Also take the named elements themselves, those that the input has.
    pub add_self: bool,
    /// Compression of the blobs, all of which are encoded.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Read the input with `O_DIRECT`, every read of it. Needs the
    /// `linux-direct-io` feature.
    pub direct_reads: bool,
    /// Header fields to write instead of the ones [`select_parents`] carries
    /// over.
    pub header: HeaderOverrides,
}

/// What [`select_parents`] wrote, in records: an ID that is written more than
/// once counts each time.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectParentsStats {
    /// Nodes written. There are none without
    /// [`add_self`](SelectParentsOptions::add_self).
    pub nodes_written: u64,
    /// Ways written.
    pub ways_written: u64,
    /// Relations written.
    pub relations_written: u64,
}

impl SelectParentsStats {
    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        super::getid::write_counts(
            w,
            self.nodes_written,
            self.ways_written,
            self.relations_written,
        )
    }
}

/// Write the ways and relations that refer to the given elements to a new PBF.
///
/// A way refers to its nodes, a relation to its members.
///
/// - Only direct references count: the relation that has a way as a member is
///   not taken for a node of that way.
/// - The named elements need not be in the input. What refers to them is
///   taken all the same.
/// - Of an ID the input holds more than once, as in a file with history, only
///   the records are taken that have such a reference themselves. With
///   [`add_self`](SelectParentsOptions::add_self), a named element is taken
///   with all its records.
/// - Without any IDs the output has a header and no elements.
///
/// # Input
///
/// The input can be in any order, and the output keeps it. It is pinned for
/// the run: see [`InputSource::pin`](crate::InputSource::pin).
///
/// Without indexdata the whole input is decoded. With it, only the blobs of
/// relations are (none if there are no IDs), those of ways if a node is named,
/// and with [`add_self`](SelectParentsOptions::add_self) those that can hold a
/// named element. Indexdata is trusted: where it is wrong, elements can be missing
/// without an error. Nor is what the selection has no use for checked, so
/// that it succeeds does not mean that the input is sound.
///
/// # Output
///
/// The output has a header of its own. It carries over whether the input is
/// sorted and has history, the source, the replication state and the bounding
/// box. If the input declares `LocationsOnWays`, so does the output, and its
/// ways keep their locations. [`header`](SelectParentsOptions::header) comes last.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::subset#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): only some of
///   the blobs of the input have indexdata.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded
///   blob holds another kind of element than its indexdata claims.
/// - [`UnlocatedWay`](crate::ErrorKind::UnlocatedWay): the input declares
///   `LocationsOnWays`, but a way to be written lacks locations for its
///   nodes.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not
///   a regular file, or this build lacks the feature that the output backend
///   needs.
/// - [`BlobTooLarge`](crate::ErrorKind::BlobTooLarge): an element, or the
///   header with the fields set through
///   [`header`](SelectParentsOptions::header), does not fit a PBF blob on its
///   own.
///
/// # Example
///
/// See what uses a node before it is moved.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::subset::{ElementIds, SelectParentsOptions, select_parents};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = select_parents(
///     Path::new("denmark.osm.pbf"),
///     Output::new(Path::new("users.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &ElementIds::from_iter(["n1379677448".parse()?]),
///     &SelectParentsOptions::default(),
///     host,
/// )?;
/// println!("{} ways, {} relations", stats.ways_written, stats.relations_written);
/// # Ok(())
/// # }
/// ```
pub fn select_parents<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    ids: &ElementIds,
    options: &SelectParentsOptions,
    host: &crate::host::Host,
) -> Result<SelectParentsStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = select_parents_to(input, &output, ids, options, host)?;
    output.publish_with(result)
}

/// [`select_parents`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn select_parents_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    options: &SelectParentsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<SelectParentsStats> {
    // Taken before any open of the input, so every open the read makes
    // reaches the pinned file (`PinnedInput` says how); a caller's pin is
    // used as it is.
    let pin = input.into().pin(host)?;
    scan_parents(&pin, output, ids, options, host)
}

/// Which data blobs can contribute a match, judged from each blob's
/// indexdata claim, from the header, before a rejected blob's payload is
/// fetched.
///
/// - node blob: only a queried node itself (`--add-self`), so only when the
///   claimed ID range holds a queried node ID;
/// - way blob: any way may reference a queried node, whatever its own ID,
///   so every way blob when a node is queried; otherwise only a queried way
///   itself (`--add-self`), so only when the claimed range holds a queried
///   way ID;
/// - relation blob: any relation may reference a queried ID, so every
///   relation blob when anything is queried (a relation's own ID range says
///   nothing about its members, which is why `--add-self` of a relation
///   adds no range test here).
///
/// An unindexed blob is kept: its kind and range are unknown. The kind and
/// range claims are believed (`reference/indexdata-trust.md`): a node or way
/// blob whose range understates its IDs is skipped with the queried element
/// in it, as `getid` skips one. A blob that is read still has its kind claim
/// refused at decode.
///
/// Reading every way blob for a node query, and every relation blob for any
/// query, is structural: a parent is found through its refs and members,
/// which no indexdata claim describes. Only a reverse index from referenced
/// IDs to blobs, bound to the exact file, would narrow it, and that pays
/// only for repeated queries against one file. On a regular file the blobs
/// this rule rejects are not read at all
/// (`read::positional_source`), so the wall is the read of the selected
/// kinds' bytes: for a node query, the way and relation sections.
struct Selection<'q> {
    ids: &'q ElementIds,
    add_self: bool,
    any_nodes: bool,
    any_query: bool,
}

impl<'q> Selection<'q> {
    fn new(ids: &'q ElementIds, add_self: bool) -> Self {
        let any_nodes = ids.node_ids.has_any();
        Self {
            ids,
            add_self,
            any_nodes,
            any_query: any_nodes || ids.way_ids.has_any() || ids.relation_ids.has_any(),
        }
    }

    fn wants(&self, index: Option<&crate::blob_meta::BlobIndex>) -> bool {
        let Some(index) = index else {
            return true;
        };
        let (min, max) = (index.min_id, index.max_id);
        match index.kind {
            ElementKind::Node => self.add_self && self.ids.node_ids.any_in_numeric_range(min, max),
            ElementKind::Way => {
                self.any_nodes || (self.add_self && self.ids.way_ids.any_in_numeric_range(min, max))
            }
            ElementKind::Relation => self.any_query,
        }
    }
}

/// The read's transform: a data blob [`Selection`] refuses is passed over by
/// its header, before anything of it is fetched (`DecodeTransform::wants`);
/// every other data blob goes through [`parents_in`], and its output is
/// framed on the worker. A blob it keeps without indexdata gets the
/// unindexed-input note (`DecodeTransform::notes_unindexed`): the selection
/// prunes indexed blobs for every query, by kind or by claimed ID range for
/// `--add-self`, so a kept unindexed blob is always worth it.
struct SelectedParents<'q, 'l> {
    selection: Selection<'q>,
    coords: crate::owned::WayCoords,
    limits: &'l crate::commands::split::Limits,
    metrics: &'l crate::write::metrics::WriterMetrics,
    /// Data blobs this read passed over by the selection.
    skipped: &'l std::sync::atomic::AtomicU64,
}

impl crate::read::pipeline::DecodeTransform for SelectedParents<'_, '_> {
    type Out = (Vec<crate::writer::EncodedFrame>, (u64, u64, u64));
    const PARSE_INDEXDATA: bool = true;

    fn selects(&self) -> bool {
        true
    }

    fn notes_unindexed(&self) -> bool {
        true
    }

    fn wants(&self, header: &crate::blob::WireBlobHeader) -> bool {
        self.selection.wants(header.index().as_ref())
    }

    fn passed_over(&self) {
        self.skipped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn apply(
        &self,
        _blob: crate::read::pipeline::DataBlob<'_>,
        decode: crate::read::pipeline::Decoder<'_>,
    ) -> Option<crate::Result<Self::Out>> {
        let (ids, add_self) = (self.selection.ids, self.selection.add_self);
        let selected =
            decode.buffer(|buffer| parents_in(buffer, ids, add_self, self.coords, self.limits));
        // Framed once the blob's buffer is back in the pool.
        Some(selected.and_then(|(blocks, counts)| {
            let frames = crate::commands::split::frame_fitted(blocks, self.limits, self.metrics)?;
            Ok((frames, counts))
        }))
    }
}

/// The read itself, over a pinned input.
fn scan_parents(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    options: &SelectParentsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<SelectParentsStats> {
    // No `BlobFilter`: the selection needs the query's ID sets, which a
    // filter cannot borrow, so the transform carries it
    // (`DecodeTransform::wants`) and the pipeline applies it to each header,
    // as it applies a filter: a rejected payload is never fetched. A frame
    // of unknown type is passed over by its extent, its body never parsed,
    // as by every element reader.
    let reader = ElementReader::open_in(input, options.direct_reads, host)?.refusing_kind_claims();
    let coords = crate::owned::WayCoords::of_input(reader.header());
    let header_bytes = super::output_header::build_one(
        reader.header(),
        &super::output_header::OutputFacts::carry(coords.rewritten()),
        &options.header,
        host,
    )?
    .bytes;
    let mut writer = writer_from_header_bytes(
        output,
        options.compression,
        &header_bytes,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;
    let mut stats = SelectParentsStats::default();

    host.invocation.marker("GETPARENTS_DECODE_START");
    let limits = crate::commands::split::Limits::new(writer.compression());
    let skipped = std::sync::atomic::AtomicU64::new(0);
    let transform = SelectedParents {
        selection: Selection::new(ids, options.add_self),
        coords,
        limits: &limits,
        metrics: &host.invocation.metrics().writer,
        skipped: &skipped,
    };
    reader.for_each_fused_blob(transform, |(frames, (nodes, ways, relations))| {
        for frame in frames {
            writer.write_encoded_frame(frame)?;
        }
        stats.nodes_written += nodes;
        stats.ways_written += ways;
        stats.relations_written += relations;
        Ok(())
    })?;
    writer.flush()?;
    host.invocation.counter(
        "getparents_blobs_skipped",
        skipped.load(std::sync::atomic::Ordering::Relaxed),
    );
    host.invocation.marker("GETPARENTS_DECODE_END");
    Ok(stats)
}

/// Re-encode matching records in element order. A
/// relation or way is matched by its own refs, since another version of the
/// same ID can have different refs. Builders are allocated only on a hit.
fn parents_in(
    buffer: crate::read::block::BlockBuffer<'_>,
    ids: &ElementIds,
    add_self: bool,
    coords: crate::owned::WayCoords,
    limits: &crate::commands::split::Limits,
) -> Result<(Vec<OwnedBlock>, (u64, u64, u64))> {
    let block = buffer.for_selection()?;
    let mut output = Vec::new();
    let mut bb = None;
    let mut encoder = SelectedEncoder::new(coords);
    let mut counts = [0; 3];
    let any_nodes = ids.node_ids.has_any();
    block.visit_matching(
        add_self && any_nodes,
        |kind, id| {
            if add_self && ids.of(kind).get(id) {
                RecordSelection::KeepTags
            } else {
                RecordSelection::Discard
            }
        },
        Some(&|refs| match refs {
            SelectionRefs::Way(mut refs) => any_nodes && refs.any(|id| ids.node_ids.get(id)),
            SelectionRefs::Relation(mut members) => members.any(|member| match member {
                MemberId::Node(id) => ids.node_ids.get(id),
                MemberId::Way(id) => ids.way_ids.get(id),
                MemberId::Relation(id) => ids.relation_ids.get(id),
                MemberId::Unknown(..) => false,
            }),
        }),
        |element, keep_tags| {
            let kind = element.kind();
            encoder.write(
                bb.get_or_insert_with(BlockBuilder::new),
                &mut output,
                &element,
                keep_tags,
            )?;
            counts[usize::from(kind.ordinal())] += 1;
            Ok(())
        },
    )?;
    if let Some(mut bb) = bb {
        flush_local(&mut bb, &mut output)?;
        // Cut a rebuilt block the writer would refuse as too large.
        crate::commands::split::fit_blocks(&mut output, limits)?;
    }
    let [nodes, ways, relations] = counts;
    Ok((output, (nodes, ways, relations)))
}

#[cfg(test)]
mod tests {
    // Each scope owns its host. A run and the publication of its output
    // share that host's invocation (publication refuses another), so a run
    // and its bind take the same local host.
    use super::{SelectParentsOptions, scan_parents};
    use crate::block_builder::{BlockBuilder, MemberData};
    use crate::commands::getid::ElementIds;
    use crate::write::HeaderBuilder;
    use crate::writer::{Compression, PbfWriter};
    use crate::{Element, ElementKind, ElementReader, MemberId};

    fn parse_ids(specs: &[String]) -> crate::Result<ElementIds> {
        crate::commands::getid::parse_ids(specs, None)
    }

    /// Compare the scoped selection with the full walk wherever block
    /// construction accepts the fixture or mutation.
    #[test]
    fn scoped_getparents_matches_the_full_element_walk() {
        use crate::read::wire_fixtures::{mutations, projection_fixtures};

        let queries: Vec<(Vec<&str>, bool)> = vec![
            (vec!["n8"], false),
            (vec!["n1"], false),
            (vec!["n99"], false),
            (vec!["n9", "w21"], false),
            (vec!["w21"], false),
            (vec!["r30"], false),
            (vec!["n3"], true),
            (vec!["n2"], true),
            (vec!["w20"], true),
            (vec!["r31"], true),
            (vec!["n12345"], true),
        ];
        let queries: Vec<_> = queries
            .into_iter()
            .map(|(specs, add_self)| {
                let specs: Vec<String> = specs.into_iter().map(str::to_owned).collect();
                (parse_ids(&specs).expect("ids"), add_self)
            })
            .collect();

        // The answer as comparable text: the encoded blocks and counts, or
        // the error message.
        let encoded =
            |r: crate::Result<(Vec<crate::block_builder::OwnedBlock>, (u64, u64, u64))>| match r {
                Ok((blocks, counts)) => {
                    let bytes: Vec<Vec<u8>> = blocks.iter().map(|b| b.bytes.clone()).collect();
                    format!("ok {bytes:?} {counts:?}")
                }
                Err(e) => format!("error {e}"),
            };

        for (what, bytes) in projection_fixtures() {
            let cases =
                std::iter::once(("as built".to_owned(), bytes.clone())).chain(mutations(&bytes));
            for (how, input) in cases {
                let Ok(block) = crate::PrimitiveBlock::from_vec(input.clone()) else {
                    continue;
                };
                for (ids, add_self) in &queries {
                    let (mut st, mut gr) = (Vec::new(), Vec::new());
                    let buffer = crate::read::block::BlockBuffer::new(
                        input.clone(),
                        None,
                        &mut st,
                        &mut gr,
                        None,
                    );
                    let actual = encoded(super::parents_in(
                        buffer,
                        ids,
                        *add_self,
                        crate::owned::WayCoords::Drop,
                        &crate::commands::split::Limits::new(
                            crate::write::compression::Compression::None,
                        ),
                    ));
                    let expected = encoded((|| {
                        let mut bb = BlockBuilder::new();
                        let mut output = Vec::new();
                        let mut counts = [0; 3];
                        let mut encoder =
                            super::SelectedEncoder::new(crate::owned::WayCoords::Drop);
                        for element in block.elements() {
                            let (kind, id) = element.kind_id();
                            let parent = match &element {
                                Element::Way(way) => way.refs().any(|id| ids.node_ids.get(id)),
                                Element::Relation(rel) => {
                                    rel.members().any(|member| match member.id {
                                        MemberId::Node(id) => ids.node_ids.get(id),
                                        MemberId::Way(id) => ids.way_ids.get(id),
                                        MemberId::Relation(id) => ids.relation_ids.get(id),
                                        MemberId::Unknown(..) => false,
                                    })
                                }
                                _ => false,
                            };
                            if parent || (*add_self && ids.of(kind).get(id)) {
                                encoder.write(&mut bb, &mut output, &element, true)?;
                                counts[usize::from(kind.ordinal())] += 1;
                            }
                        }
                        super::flush_local(&mut bb, &mut output)?;
                        let [nodes, ways, relations] = counts;
                        Ok((output, (nodes, ways, relations)))
                    })());
                    assert_eq!(actual, expected, "{what}, {how}, add_self {add_self}");
                }
            }
        }
    }

    type EncodedBlob = (Vec<Vec<u8>>, (u64, u64, u64));

    fn run_blob(bytes: Vec<u8>) -> crate::Result<EncodedBlob> {
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let buffer =
            crate::read::block::BlockBuffer::new(bytes, None, &mut strings, &mut groups, None);
        let ids = parse_ids(&["n1".to_owned()])?;
        let (blocks, counts) = super::parents_in(
            buffer,
            &ids,
            true,
            crate::owned::WayCoords::Drop,
            &crate::commands::split::Limits::new(Compression::None),
        )?;
        Ok((blocks.into_iter().map(|b| b.bytes).collect(), counts))
    }

    #[test]
    fn getparents_uses_the_references_of_each_version() {
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, relation, way};

        let input = |discarded_tag, discarded_info: &[u8], discarded_dense: &[u8]| {
            let mut earlier = way(10, &[2], (1, discarded_tag));
            field_bytes(&mut earlier, 4, discarded_info);
            let mut unselected_relation = relation(20, &[(0, 2, 0)]);
            field_bytes(&mut unselected_relation, 4, discarded_info);
            let mut dense = dense(&[(3, 0, 0)], &[1, discarded_tag, 0]);
            field_bytes(&mut dense, 5, discarded_dense);
            block(
                &["", "k", "v"],
                &[Group {
                    dense: Some(dense),
                    ways: vec![earlier, way(10, &[1], (1, 2))],
                    relations: vec![unselected_relation, relation(20, &[(0, 1, 0)])],
                    ..Group::default()
                }],
            )
        };
        let good = input(2, &[], &[]);
        let bad = input(127, &[0x08], &[0x0a, 2]);
        let full = crate::PrimitiveBlock::from_vec(bad.clone())
            .expect_err("full validation rejects the truncated way Info");
        assert!(
            matches!(
                full.kind(),
                crate::ErrorKind::WireFormat {
                    msg: "truncated varint"
                }
            ),
            "{full}"
        );
        let expected = run_blob(good).expect("well-formed versions");
        assert_eq!(expected.1, (0, 1, 1));
        assert_eq!(run_blob(bad).expect("unselected versions"), expected);
    }

    #[test]
    fn getparents_checks_selection_and_output_fields() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, relation, way};

        let mut broken_refs = way(10, &[], (1, 2));
        field_bytes(&mut broken_refs, 8, &[0x80]);
        let mut broken_members = relation(20, &[]);
        field_bytes(&mut broken_members, 9, &[0]);
        field_bytes(&mut broken_members, 10, &[0]);
        field_bytes(&mut broken_members, 8, &[0x80]);
        let mut broken_types = relation(20, &[]);
        field_bytes(&mut broken_types, 8, &[0]);
        field_bytes(&mut broken_types, 9, &[2]);
        field_bytes(&mut broken_types, 10, &[0x80]);
        let mut bad_info = way(10, &[1], (1, 2));
        field_bytes(&mut bad_info, 4, &[0x08]);
        for group in [
            Group {
                ways: vec![broken_refs],
                ..Group::default()
            },
            Group {
                ways: vec![bad_info],
                ..Group::default()
            },
            Group {
                ways: vec![way(10, &[1], (1, 127))],
                ..Group::default()
            },
            Group {
                relations: vec![broken_members],
                ..Group::default()
            },
            Group {
                relations: vec![broken_types],
                ..Group::default()
            },
            Group {
                relations: vec![relation(20, &[(127, 1, 0)])],
                ..Group::default()
            },
        ] {
            let input = block(&["", "k", "v"], &[group]);
            let full = crate::PrimitiveBlock::from_vec(input.clone())
                .and_then(|block| {
                    if let Some(Element::Relation(rel)) = block.elements().next() {
                        rel.members_into(&mut Vec::new())?;
                    }
                    Ok(())
                })
                .expect_err("full walk must refuse");
            let scoped = run_blob(input).expect_err("scoped walk must refuse");
            assert_eq!(scoped.to_string(), full.to_string());
        }
    }

    /// `path` pinned, for driving the read directly.
    fn pinned(path: &std::path::Path) -> crate::read::input::PinnedInput {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        crate::read::input::PinnedInput::pin(path, &host).expect("pin input")
    }

    /// Write a node block, then optionally a way block, which can be written
    /// without indexdata to model a partially indexed input.
    fn write_blocks(
        path: &std::path::Path,
        node_ids: &[i64],
        way: Option<(i64, &[i64])>,
        index_way_blob: bool,
    ) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        let mut block = BlockBuilder::new();
        for &id in node_ids {
            block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
        }
        writer
            .write_primitive_block(block.take().expect("node block").expect("nodes"))
            .expect("write nodes");
        if let Some((way_id, refs)) = way {
            block.add_way(way_id, std::iter::empty::<(&str, &str)>(), refs, None);
            let bytes = block.take().expect("way block").expect("ways");
            if index_way_blob {
                writer.write_primitive_block(bytes).expect("write ways");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write ways");
            }
        }
        writer.flush().expect("flush fixture");
    }

    fn fixture(path: &std::path::Path) {
        write_blocks(path, &[1, 2], Some((10, &[1, 2])), true);
    }

    /// The (sorted) IDs a query writes.
    fn parent_ids(input: &std::path::Path, query: &[&str], add_self: bool) -> Vec<i64> {
        let run = run(input, query, add_self).expect("getparents");
        let mut ids: Vec<i64> = run.elements.iter().map(|&(_, id)| id).collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn getparents_writes_parents_and_the_queried_element_on_add_self() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input);
        // Plain parent query: the referencing way, not the queried node.
        assert_eq!(parent_ids(&input, &["n1"], false), vec![10]);
        // --add-self additionally emits the queried node.
        assert_eq!(parent_ids(&input, &["n1"], true), vec![1, 10]);
    }

    #[test]
    fn an_unmatched_query_writes_nothing() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input);
        assert!(parent_ids(&input, &["n999"], true).is_empty());
    }

    #[test]
    fn a_single_data_blob_file_is_read() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2], None, true);
        assert_eq!(parent_ids(&input, &["n1"], true), vec![1]);
    }

    /// Fixture exercising cross-kind blob skipping. Each kind lands in its
    /// own indexed blob so the `Selection` skip applies per
    /// kind, and the relation-of-relation pins single-level parent semantics:
    ///   node blob:     nodes 1, 2
    ///   way blob:      way 10 -> refs [1, 2]
    ///   relation blob: rel 100 -> [node 1, way 10]; rel 101 -> [rel 100]
    fn write_rich_fixture(path: &std::path::Path) {
        write_rich_fixture_indexed(path, [true; 3]);
    }

    /// [`write_rich_fixture`] with indexdata on the node, way and relation
    /// blob only where `indexed` says so, to model a partially indexed input.
    fn write_rich_fixture_indexed(path: &std::path::Path, indexed: [bool; 3]) {
        fn write(
            writer: &mut PbfWriter<std::io::BufWriter<std::fs::File>>,
            bytes: &[u8],
            indexed: bool,
        ) {
            if indexed {
                writer.write_primitive_block(bytes).expect("write block");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write block");
            }
        }
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        // Populated metadata, so a byte comparison of outputs covers it too.
        let meta = crate::block_builder::Metadata {
            version: 3,
            timestamp: 1_600_000_000,
            changeset: 42,
            uid: 7,
            user: "u",
            visible: true,
        };
        let meta = Some(&meta);
        let mut block = BlockBuilder::new();
        for id in [1i64, 2] {
            block.add_node(id, 0, 0, [("amenity", "cafe")], meta);
        }
        write(
            &mut writer,
            block.take().expect("node block").expect("nodes"),
            indexed[0],
        );
        block.add_way(10, [("highway", "path")], &[1, 2], meta);
        write(
            &mut writer,
            block.take().expect("way block").expect("way"),
            indexed[1],
        );
        let rel100 = [
            MemberData {
                id: MemberId::Node(1),
                role: "",
            },
            MemberData {
                id: MemberId::Way(10),
                role: "",
            },
        ];
        block.add_relation(100, [("type", "route")], &rel100, meta);
        let rel101 = [MemberData {
            id: MemberId::Relation(100),
            role: "",
        }];
        block.add_relation(101, std::iter::empty::<(&str, &str)>(), &rel101, meta);
        write(
            &mut writer,
            block.take().expect("relation block").expect("relations"),
            indexed[2],
        );
        writer.flush().expect("flush fixture");
    }

    /// The output's elements as (kind, id), in file order.
    fn ordered(path: &std::path::Path) -> Vec<(char, i64)> {
        let mut out = Vec::new();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        ElementReader::open_in(path, false, &host)
            .expect("read output")
            .for_each(|element| match element {
                Element::DenseNode(node) => out.push(('n', node.id())),
                Element::Node(node) => out.push(('n', node.id())),
                Element::Way(way) => out.push(('w', way.id())),
                Element::Relation(relation) => out.push(('r', relation.id())),
            })
            .expect("iterate output");
        out
    }

    /// One run: ordered elements and stats.
    struct Run {
        elements: Vec<(char, i64)>,
        stats: (u64, u64, u64),
    }

    /// A query, whether `--add-self` is set, and the expected output.
    struct Case {
        query: &'static [&'static str],
        add_self: bool,
        expected: &'static [(char, i64)],
    }

    #[expect(
        clippy::unwrap_in_result,
        reason = "test helper: the command's result is what is under test, the fixture I/O \
                  around it is not"
    )]
    fn run(input: &std::path::Path, query: &[&str], add_self: bool) -> crate::Result<Run> {
        let dir = crate::path_guard::tests::scratch();
        let query: Vec<String> = query.iter().map(|s| (*s).to_owned()).collect();
        let query = parse_ids(&query).expect("ids");
        let output = dir.path().join("out.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .expect("stage output");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let staged = staged.bind(&host.invocation).expect("open");
        let stats = scan_parents(
            &pinned(input),
            &staged,
            &query,
            &SelectParentsOptions {
                add_self,
                ..SelectParentsOptions::default()
            },
            &host,
        )?;
        staged.publish().expect("publish");
        Ok(Run {
            elements: ordered(&output),
            stats: (
                stats.nodes_written,
                stats.ways_written,
                stats.relations_written,
            ),
        })
    }

    /// Two node blobs, two way blobs and a relation blob, each indexed:
    ///   node blobs:    nodes 1, 2 | nodes 50, 51
    ///   way blobs:     way 10 -> [1, 2] | way 60 -> [50, 51]
    ///   relation blob: rel 100 -> [node 1, way 10]
    fn write_ranged_fixture(path: &std::path::Path) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        let mut block = BlockBuilder::new();
        for ids in [[1i64, 2], [50, 51]] {
            for id in ids {
                block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            }
            writer
                .write_primitive_block(block.take().expect("node block").expect("nodes"))
                .expect("write nodes");
        }
        for (id, refs) in [(10i64, [1i64, 2]), (60, [50, 51])] {
            block.add_way(id, std::iter::empty::<(&str, &str)>(), &refs, None);
            writer
                .write_primitive_block(block.take().expect("way block").expect("ways"))
                .expect("write ways");
        }
        let members = [
            MemberData {
                id: MemberId::Node(1),
                role: "",
            },
            MemberData {
                id: MemberId::Way(10),
                role: "",
            },
        ];
        block.add_relation(100, std::iter::empty::<(&str, &str)>(), &members, None);
        writer
            .write_primitive_block(block.take().expect("relation block").expect("relations"))
            .expect("write relations");
        writer.flush().expect("flush fixture");
    }

    /// The selection rule on claims: node and way blobs by claimed range
    /// under `--add-self` (ways only when no node is queried), relation
    /// blobs whenever anything is queried, an unindexed blob always.
    #[test]
    fn selection_reads_node_and_way_blobs_by_claimed_range() {
        let claim = |kind, min_id, max_id| crate::blob_meta::BlobIndex {
            kind,
            min_id,
            max_id,
            count: 1,
            bbox: None,
        };
        let (node, way, rel) = (ElementKind::Node, ElementKind::Way, ElementKind::Relation);
        let wants = |query: &[&str], add_self: bool, index: Option<crate::blob_meta::BlobIndex>| {
            let query: Vec<String> = query.iter().map(|s| (*s).to_owned()).collect();
            let ids = parse_ids(&query).expect("ids");
            super::Selection::new(&ids, add_self).wants(index.as_ref())
        };
        assert!(wants(&["n5"], true, Some(claim(node, 1, 9))));
        assert!(!wants(&["n5"], true, Some(claim(node, 10, 19))));
        assert!(!wants(&["n5"], false, Some(claim(node, 1, 9))));
        assert!(wants(&["n5"], false, Some(claim(way, 100, 199))));
        assert!(wants(&["w5"], true, Some(claim(way, 1, 9))));
        assert!(!wants(&["w5"], true, Some(claim(way, 10, 19))));
        assert!(wants(&["n1", "w5"], true, Some(claim(way, 10, 19))));
        assert!(!wants(&["w5"], false, Some(claim(way, 1, 9))));
        assert!(wants(&["r5"], true, Some(claim(rel, 10, 19))));
        assert!(!wants(&["r5"], true, Some(claim(node, 1, 9))));
        // A negative queried ID against a range spanning zero.
        assert!(wants(&["n-3"], true, Some(claim(node, -5, 5))));
        assert!(wants(&["n5"], true, None));
    }

    /// The read matches the hand-computed answer across two node and two
    /// way blobs: a way blob is still read whole whenever a node is
    /// queried, so a parent way outside the queried ways' ranges survives.
    /// (That a range-missed blob is not read at all is pinned in the
    /// library's `getparents` integration tests with a forged range.)
    #[test]
    fn add_self_over_several_ranged_blobs() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("ranged.pbf");
        write_ranged_fixture(&input);
        let case = |query: &'static [&'static str], expected: &'static [(char, i64)]| Case {
            query,
            add_self: true,
            expected,
        };
        let cases = [
            case(&["n1"], &[('n', 1), ('w', 10), ('r', 100)]),
            case(&["w60"], &[('w', 60)]),
            case(
                &["n50", "w10"],
                &[('n', 50), ('w', 10), ('w', 60), ('r', 100)],
            ),
            case(&["w999"], &[]),
        ];
        for case in &cases {
            let run = run(&input, case.query, case.add_self).expect("getparents");
            assert_eq!(run.elements, case.expected, "{:?}", case.query);
        }
    }

    /// Every parent kind, in file order, with matching stats: the queried
    /// node itself (`--add-self`), a way parent, a relation parent, a
    /// relation-of-relation parent. (A partially indexed input is refused
    /// mid-write, which this crate's test builds assert on as a writer
    /// dropped unflushed; the CLI input-contract table pins that refusal, in
    /// both orders.)
    #[test]
    fn every_parent_kind_is_written_in_file_order() {
        let dir = crate::path_guard::tests::scratch();
        let whole = dir.path().join("whole.pbf");
        write_rich_fixture_indexed(&whole, [true; 3]);
        let cases = [
            Case {
                query: &["n1"],
                add_self: false,
                expected: &[('w', 10), ('r', 100)],
            },
            Case {
                query: &["n1"],
                add_self: true,
                expected: &[('n', 1), ('w', 10), ('r', 100)],
            },
            Case {
                query: &["w10"],
                add_self: false,
                expected: &[('r', 100)],
            },
            Case {
                query: &["r100"],
                add_self: false,
                expected: &[('r', 101)],
            },
        ];
        for case in &cases {
            let run = run(&whole, case.query, case.add_self).expect("getparents");
            let what = format!("{:?}, add_self {}", case.query, case.add_self);
            assert_eq!(run.elements, case.expected, "{what}");
            let count = |kind| {
                let n = case.expected.iter().filter(|(k, _)| *k == kind).count();
                u64::try_from(n).expect("count fits")
            };
            assert_eq!(
                run.stats,
                (count('n'), count('w'), count('r')),
                "stats: {what}"
            );
        }
    }

    // The four tests below assert against hand-computed parent sets: the
    // expected literals are the oracle.

    /// A node query must scan relation blobs: relations can hold a node member
    /// directly. Confirms node blobs are skipped without dropping the relation
    /// parent, and that single-level semantics exclude rel 101 (which only
    /// references rel 100, not the queried node).
    #[test]
    fn node_query_scans_relation_blobs_for_relation_parents() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(parent_ids(&input, &["n1"], false), vec![10, 100]);
    }

    /// A way query skips way blobs (nothing references a way from a way) but
    /// must still scan relation blobs for the relation that holds way 10 as a
    /// member. Without --add-self the queried way itself is not emitted.
    #[test]
    fn way_query_skips_way_blobs_but_finds_relation_parents() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(parent_ids(&input, &["w10"], false), vec![100]);
    }

    /// A relation query skips node and way blobs (neither can reference a
    /// relation) and finds only the relation-of-relation parent.
    #[test]
    fn relation_query_scans_relation_blobs_only() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(parent_ids(&input, &["r100"], false), vec![101]);
    }

    /// --add-self on a node query flips node blobs back on: the queried node
    /// appears alongside its way and relation parents from the other blobs.
    #[test]
    fn add_self_node_query_emits_node_and_all_parent_kinds() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(parent_ids(&input, &["n1"], true), vec![1, 10, 100]);
    }
}
