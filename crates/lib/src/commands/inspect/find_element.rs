//! Look up one element by its kind and ID, and print it for the command line.

use std::io::{self, Write};
use std::path::Path;

use super::super::Result;
use crate::read::claims::MetaClaims;
use crate::read::input::InputSource;
use crate::text_quote::{MemberLabel, Quoted};
use crate::{Element, ElementId, ElementKind, PrimitiveBlock};

/// Options of [`find_element`].
#[derive(Clone, Copy, Debug, Default)]
pub struct FindElementOptions {
    /// Do not trust what the indexdata of a blob says it holds: decode every
    /// blob up to the one with the element, or to the end of the file.
    ///
    /// By default the search passes over a blob whose indexdata says that it
    /// cannot hold the element. [`find_element`] says what that can cost where
    /// the indexdata is wrong.
    pub distrust_blob_indexes: bool,
    /// Read the input with `O_DIRECT`. Needs the `linux-direct-io` feature.
    ///
    /// This covers every read. Whether the system accepts it depends on the
    /// input: it does not for a pipe.
    pub direct_reads: bool,
}

/// An element that [`find_element`] found.
///
/// It is independent of the file and of the [`Host`](crate::host::Host). It
/// keeps the whole blob that the element was in, decompressed, and that can be
/// many megabytes. To keep many elements, take what you need from each and
/// drop this.
// Its block must stay a plain allocation, without a decompression pool: a
// pooled one would hold a recording permit, and the caller could not seal the
// invocation while it keeps the answer. It has no census ticket either, since a
// ticket names who holds a permit.
pub struct FoundElement {
    block: PrimitiveBlock,
    target: ElementId,
}

impl FoundElement {
    /// The element, as [`PrimitiveBlock::elements`] gives it.
    ///
    /// Every call looks for it in the blob again, so keep what this returns
    /// rather than calling it for each field.
    ///
    /// # Panics
    ///
    /// Only at a defect in pbfhogg.
    #[must_use]
    pub fn element(&self) -> Element<'_> {
        #[expect(
            clippy::expect_used,
            reason = "the search built this only after the same function found the target in the same immutable block"
        )]
        first_match(&self.block, self.target).expect("the block holds the element found in it")
    }

    /// The command line's text for the element. Does not flush `out`.
    #[doc(hidden)]
    pub fn write_report(&self, out: &mut impl Write) -> io::Result<()> {
        write_element(out, self.target.id, &self.element())
    }
}

impl std::fmt::Debug for FoundElement {
    /// The ID, and a summary of the blob. An [`Element`] would print the bytes of
    /// the whole blob.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoundElement")
            .field("target", &self.target)
            .field("block", &self.block)
            .finish()
    }
}

/// Find an element by its kind and ID.
///
/// Returns the first with both, of the blobs that are looked at and in the order
/// of [`PrimitiveBlock::elements`], or `None` if there is none in these blobs.
/// By default they are all that, by their indexdata, can hold it.
///
/// This is for a look at one element. It reads the file from the start, so
/// to find several, use `pbfhogg::subset::select_by_id`, which writes a file
/// with all of them, or read the file with an
/// [`ElementReader`](crate::ElementReader).
///
/// # Input
///
/// The input can be in any order, and need not be a regular file. It is read in
/// one pass.
///
/// The search ends at the first match. A file with history can
/// have several versions, and this returns the one that comes first, whether or
/// not it is the last version, and even if it says that the object is deleted.
/// It does not say whether there are more.
///
/// Indexdata makes it faster and is not needed, also not on every blob. Of a
/// blob that by its indexdata cannot hold the element, nothing is decoded, and
/// in a regular file it is passed over without a read of its own. That is trusted unless
/// [`distrust_blob_indexes`](FindElementOptions::distrust_blob_indexes) is on.
/// Where it is wrong, this can return `None` for an element that is there, or
/// a later occurrence than the first. Of a blob that is decoded, only the kind is
/// checked against its indexdata.
///
/// That the header declares the input sorted is not relied on. So where the
/// element is missing, the file is read to its end.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded blob
///   holds another kind of element than its indexdata claims, and
///   [`distrust_blob_indexes`](FindElementOptions::distrust_blob_indexes) is
///   off.
///
/// Only a blob that is decoded can be an error for what it holds. So the same
/// damaged file can give an error for one element, and none for another that
/// comes before the damage or for which the blob is passed over.
///
/// # Example
///
/// Print the tags of a way. [`Host`](crate::host::Host#example) shows how to
/// build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::Element;
/// use pbfhogg::inspect::{FindElementOptions, find_element};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let found = find_element(
///     Path::new("denmark.osm.pbf"),
///     "w123".parse()?,
///     &FindElementOptions::default(),
///     host,
/// )?;
/// match found.as_ref().map(|found| found.element()) {
///     Some(Element::Way(way)) => {
///         for (key, value) in way.tags() {
///             println!("{key} = {value}");
///         }
///     }
///     _ => println!("there is no way 123"),
/// }
/// # Ok(())
/// # }
/// ```
// One open, which a pin or a pipe serves alike, so no pin is taken here.
pub fn find_element<'a>(
    input: impl Into<InputSource<'a>>,
    element: ElementId,
    options: &FindElementOptions,
    host: &crate::host::Host,
) -> Result<Option<FoundElement>> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation
        .decided(|| find_element_inner(input, element, options, host))
}

fn find_element_inner(
    input: InputSource<'_>,
    target: ElementId,
    options: &FindElementOptions,
    host: &crate::host::Entered<'_>,
) -> Result<Option<FoundElement>> {
    let path = input.path();
    // Exempt from the command-input refusal of a partially indexed file: each
    // blob is passed over on its own indexdata, and one without any is decoded
    // and searched like the rest.
    // Positional: a payload the indexdata rules out is passed over by its
    // declared extent and never read (`read::positional_source`).
    let mut reader = crate::blob::BlobReader::open_in(input, options.direct_reads, host)?
        .accepting_partial_index()
        .positional();
    reader.set_parse_indexdata(true);
    let query = Query {
        target,
        distrust: options.distrust_blob_indexes,
    };
    let Some(seed) = reader.speculation_seed() else {
        return search(&mut reader, path, query, &mut || {});
    };
    // Speculative helpers read ahead of the walk (`read::positional`), the
    // headers and the bodies whose claim can hold the target. Started once
    // the first data blob has missed, so a hit there pays for none of them;
    // stopped and joined when the walk ends, at a hit too.
    let could_hold =
        |header: &crate::blob::WireBlobHeader| !query.excludes(header.index().as_ref());
    crate::threads::scope(&host.invocation, |scope| {
        let mut seed = Some(seed);
        let mut helpers = None;
        let found = search(&mut reader, path, query, &mut || {
            if let Some(seed) = seed.take() {
                helpers = Some(crate::read::positional::speculate(
                    scope,
                    seed,
                    Some(&could_hold),
                    &host.invocation,
                ));
            }
        });
        drop(helpers);
        found
    })
}

/// The element looked up, and whether to believe indexdata about it.
#[derive(Clone, Copy)]
struct Query {
    target: ElementId,
    distrust: bool,
}

impl Query {
    /// Whether a blob is passed over: its readable indexdata, `index`, claims
    /// another kind, or a range without the target (a signed numeric compare,
    /// exact for IDs of either sign). The one rule for the walk and the helpers
    /// that read ahead of it.
    fn excludes(self, index: Option<&crate::blob_meta::BlobIndex>) -> bool {
        !self.distrust
            && index.is_some_and(|idx| {
                idx.kind != self.target.kind
                    || self.target.id < idx.min_id
                    || self.target.id > idx.max_id
            })
    }
}

/// The first element of `block` with the kind and ID of `target`, in the order
/// of [`PrimitiveBlock::elements`]. Nodes that do not match are not built.
fn first_match(block: &PrimitiveBlock, target: ElementId) -> Option<Element<'_>> {
    if target.kind != ElementKind::Node {
        return block
            .kind_elements(target.kind)
            .find(|element| element.id() == target.id);
    }
    // The walk also builds ways and relations, so a block without nodes is not
    // walked.
    if !block.element_kinds().has(ElementKind::Node) {
        return None;
    }
    let mut found = None;
    // An error is how a visitor ends the walk early, here at the match. The
    // element is too large to be the error.
    let walk = block.visit_elements(
        true,
        |row| Ok(row.id == target.id),
        |element| match element {
            Element::Way(_) | Element::Relation(_) => Ok(()),
            node => {
                found = Some(node);
                Err(())
            }
        },
    );
    walk.err().and(found)
}

/// The header-first walk of [`find_element_inner`]; `missed` runs after each
/// data blob that did not hold the target.
fn search(
    reader: &mut crate::blob::BlobReader<crate::file_reader::FileReader>,
    path: &Path,
    query: Query,
    missed: &mut dyn FnMut(),
) -> Result<Option<FoundElement>> {
    let mut parse = crate::read::parse_scratch::ParseScratch::default();

    // A header-first walk: each frame's indexdata (in its `BlobHeader`) can
    // rule that one blob out, and its payload is then skipped unread. Only
    // the end of the file rules the target out. There is deliberately no
    // early exit on a `Sort.Type_then_ID` header: the stamp is believed, not
    // checked, and a file whose blobs run out of order under it (honest
    // indexdata, node blobs `[2]` then `[1]`) would otherwise report a
    // present element absent. A miss costs a header walk, plus a decode of
    // every blob whose index cannot exclude the target. A skipped body's
    // `Blob` envelope is never parsed, so a malformed one there is not
    // refused; a truncated one still is, by the frame walk.
    let mut first = true;
    while let Some(frame) = reader.next_frame_header()? {
        let is_header = matches!(frame.header.blob_type, crate::blob::BlobKind::OsmHeader);
        let is_data = matches!(frame.header.blob_type, crate::blob::BlobKind::OsmData);
        // The header comes first or the file is not a PBF: a zero-byte or
        // header-less file gets the one missing-header error, not "not found"
        // (or a hit in data blobs the header never described).
        if first && !is_header {
            return Err(crate::error::new_missing_header(path));
        }
        if std::mem::replace(&mut first, false) {
            // The leading header is decoded, so a malformed one is refused.
            let blob = reader.read_frame_blob(frame)?;
            blob.to_headerblock()
                .map_err(|e| blob.locate_error(reader.source(), e))?;
            continue;
        }
        if !is_data {
            reader.skip_frame_payload()?;
            continue;
        }

        let index = frame.header.index();
        if query.excludes(index.as_ref()) {
            reader.skip_frame_payload()?;
            missed();
            continue;
        }

        // Searched because it claims the kind, so a foreign kind in it is
        // refused as the block is built. Its range and count are not held to
        // the claim: that would take a walk of the whole block.
        let claimed = index.filter(|_| !query.distrust).map(|index| index.kind);
        let blob = reader.read_frame_blob(frame)?;
        // A fresh buffer for each blob: the block takes it, and a hit keeps it.
        let mut bytes = Vec::new();
        let block = blob
            .decompress_into(&mut bytes)
            .and_then(|()| parse.block(bytes, None, claimed))
            .map_err(|e| blob.locate_error(reader.source(), e))?;
        if first_match(&block, query.target).is_some() {
            return Ok(Some(FoundElement {
                block,
                target: query.target,
            }));
        }
        missed();
    }

    if first {
        return Err(crate::error::new_missing_header(path));
    }
    Ok(None)
}

fn write_element(out: &mut impl Write, id: i64, element: &Element<'_>) -> io::Result<()> {
    match element {
        Element::DenseNode(dn) => {
            write_node_header(out, id, dn.nano_lat_exact(), dn.nano_lon_exact())?;
            write_dense_node_info(out, dn)?;
            write_tags(out, dn.tags())
        }
        Element::Node(n) => {
            write_node_header(out, id, n.nano_lat_exact(), n.nano_lon_exact())?;
            write_info(out, &n.info())?;
            write_tags(out, n.tags())
        }
        Element::Way(w) => {
            writeln!(out, "way/{id}")?;
            write_info(out, &w.info())?;
            write_tags(out, w.tags())?;
            write_way_refs(out, w)
        }
        Element::Relation(r) => {
            writeln!(out, "relation/{id}")?;
            write_info(out, &r.info())?;
            write_tags(out, r.tags())?;
            write_relation_members(out, r)
        }
    }
}

/// A node's coordinates as the file holds them, in nanodegrees. Nothing is cut
/// or rounded: nodes that `digest --form full` tells apart by their coordinates are
/// to look apart.
fn write_node_header(out: &mut impl Write, id: i64, lat: i128, lon: i128) -> io::Result<()> {
    writeln!(out, "node/{id}")?;
    writeln!(out, "  lat: {}", ExactDegrees(lat))?;
    writeln!(out, "  lon: {}", ExactDegrees(lon))
}

/// Nanodegrees as degrees: with 7 decimals if that is exact, as for all that
/// osmium writes, and with 9 if not.
struct ExactDegrees(i128);

impl std::fmt::Display for ExactDegrees {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let nano = self.0.unsigned_abs();
        let (whole, rest) = (nano / 1_000_000_000, nano % 1_000_000_000);
        if rest % 100 == 0 {
            write!(f, "{sign}{whole}.{:07}", rest / 100)
        } else {
            write!(f, "{sign}{whole}.{rest:09}")
        }
    }
}

fn write_dense_node_info(out: &mut impl Write, dn: &crate::DenseNode<'_>) -> io::Result<()> {
    // `claims` reads presence from the slot's values: a version of 0 or -1
    // is not a claim, and the padding slot of a node without metadata in a
    // block whose other nodes carry it claims nothing.
    if let Some(info) = dn.info() {
        write_meta(out, &info.claims())?;
    }
    Ok(())
}

fn write_info(out: &mut impl Write, info: &crate::Info<'_>) -> io::Result<()> {
    write_meta(out, &MetaClaims::from_info(info))
}

/// Every claimed field as claimed, zeros and an empty user included, and
/// nothing for a field the element does not claim, so an absent field and a
/// present zero print differently. The timestamp prints in whole epoch
/// seconds, floored like export and OSC. `visible` prints whenever claimed:
/// a deleted history object shows `visible: false`; a plain element without
/// the field prints no line.
fn write_meta(out: &mut impl Write, claims: &MetaClaims<'_>) -> io::Result<()> {
    if let Some(v) = claims.version {
        writeln!(out, "  version: {v}")?;
    }
    match &claims.milli_timestamp {
        // A scaling that overflows i64 milliseconds prints the marker, like
        // a bad user index, rather than the wrapped value.
        Some(Ok(ts)) => writeln!(out, "  timestamp: {}", ts.div_euclid(1000))?,
        Some(Err(_)) => writeln!(out, "  timestamp: <invalid>")?,
        None => {}
    }
    if let Some(cs) = claims.changeset {
        writeln!(out, "  changeset: {cs}")?;
    }
    if let Some(uid) = claims.uid {
        writeln!(out, "  uid: {uid}")?;
    }
    if let Some(user) = &claims.user {
        write_user(out, user.as_ref().ok().copied())?; // ok-deliberate: a bad index prints the invalid marker
    }
    if let Some(visible) = claims.visible {
        writeln!(out, "  visible: {visible}")?;
    }
    Ok(())
}

/// `  user: "name"` (an empty name as `""`), and a bare `<invalid>` for a
/// negative or out-of-range user string index, passed as `None` (a real name
/// is always quoted, so the sentinel cannot be mistaken for one).
fn write_user(out: &mut impl Write, user: Option<&str>) -> io::Result<()> {
    match user {
        Some(user) => writeln!(out, "  user: {}", Quoted(user)),
        None => writeln!(out, "  user: <invalid>"),
    }
}

fn write_tags<'a>(
    out: &mut impl Write,
    tags: impl Iterator<Item = (&'a str, &'a str)>,
) -> io::Result<()> {
    let mut has_tags = false;
    for (k, v) in tags {
        if !has_tags {
            writeln!(out, "  tags:")?;
            has_tags = true;
        }
        writeln!(out, "    {}={}", Quoted(k), Quoted(v))?;
    }
    Ok(())
}

fn write_way_refs(out: &mut impl Write, w: &crate::Way<'_>) -> io::Result<()> {
    let count = w.refs().count();
    if count > 0 {
        writeln!(out, "  refs: ({count} nodes)")?;
        for id in w.refs() {
            writeln!(out, "    {id}")?;
        }
    }
    Ok(())
}

fn write_relation_members(out: &mut impl Write, r: &crate::Relation<'_>) -> io::Result<()> {
    let count = r.members().count();
    if count > 0 {
        writeln!(out, "  members: ({count})")?;
        for m in r.members() {
            // A real role is always quoted, so the bare `<invalid>` sentinel
            // for a negative or out-of-range string index is unambiguous.
            match m.role() {
                Ok(role) => writeln!(out, "    {} {}", MemberLabel(m.id), Quoted(role))?,
                Err(_) => writeln!(out, "    {} <invalid>", MemberLabel(m.id))?,
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::first_match;
    use crate::read::wire_fixtures::{Group, block, dense, plain_node};
    use crate::{Element, ElementId, ElementKind, PrimitiveBlock};

    /// Of several nodes with the ID in one blob, the first in the order of
    /// `PrimitiveBlock::elements` is the match: packed nodes before plain ones
    /// in a group, although the message has the plain ones first.
    #[test]
    fn the_first_match_is_the_first_element() {
        let group = || Group {
            nodes: vec![
                plain_node(7, 30, 0, &[], None),
                plain_node(8, 40, 0, &[], None),
            ],
            dense: Some(dense(&[(6, 5, 0), (7, 10, 0), (7, 20, 0)], &[])),
            ..Group::default()
        };
        let block = PrimitiveBlock::from_vec(block(&[""], &[group(), group()])).unwrap();
        let find = |id| {
            let kind = ElementKind::Node;
            first_match(&block, ElementId { kind, id })
        };
        for id in [6, 7, 8] {
            let expected = block.elements().find(|e| e.id() == id).unwrap();
            let lat = |e: &Element<'_>| match e {
                Element::DenseNode(n) => (true, n.nano_lat().unwrap()),
                Element::Node(n) => (false, n.nano_lat().unwrap()),
                _ => panic!("nodes only"),
            };
            assert_eq!(lat(&find(id).unwrap()), lat(&expected), "node {id}");
        }
        assert!(matches!(find(7), Some(Element::DenseNode(n)) if n.nano_lat().unwrap() == 1000));
        assert!(find(9).is_none());
        let kind = ElementKind::Way;
        assert!(first_match(&block, ElementId { kind, id: 7 }).is_none());
    }
}
