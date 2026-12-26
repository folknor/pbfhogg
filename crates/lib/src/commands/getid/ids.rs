//! The set of element IDs a selection by ID takes, and where it is read from.

use std::path::Path;

use crate::commands::Result;
use crate::error::Error;
use crate::idset::IdSet;
use crate::read::input::InputSource;
use crate::{ElementId, ElementKind};

/// A set of element IDs, of all three kinds.
///
/// Build one from [`ElementId`]s, or with [`from_pbf`](Self::from_pbf) from
/// all the elements of a file. It is compact for large numbers of IDs.
///
/// ```rust
/// use pbfhogg::ElementId;
/// use pbfhogg::subset::ElementIds;
///
/// let mut ids: ElementIds = ["r2", "w1", "n-7"]
///     .into_iter()
///     .map(str::parse::<ElementId>)
///     .collect::<pbfhogg::Result<_>>()?;
/// assert!(!ids.insert("way/1".parse()?));
/// assert!(!ids.contains("n7".parse()?));
/// # Ok::<(), pbfhogg::Error>(())
/// ```
#[derive(Default)]
pub struct ElementIds {
    pub(in crate::commands) node_ids: IdSet,
    pub(in crate::commands) way_ids: IdSet,
    pub(in crate::commands) relation_ids: IdSet,
}

impl std::fmt::Debug for ElementIds {
    /// The number of IDs of each kind: a set can hold billions.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElementIds")
            .field("nodes", &self.node_ids.len())
            .field("ways", &self.way_ids.len())
            .field("relations", &self.relation_ids.len())
            .finish()
    }
}

impl ElementIds {
    /// An empty set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The ID of every element in a PBF.
    ///
    /// Only the elements themselves count, not the nodes and members they
    /// refer to. An ID the file holds more than once is in the set once.
    /// The file can have indexdata or none, but not on only some of its
    /// blobs.
    ///
    /// The file is [pinned](InputSource::pin), then read once.
    ///
    /// # Errors
    ///
    /// The [errors every operation shares](crate::subset#errors) that come
    /// from reading, and by [`ErrorKind`](crate::ErrorKind):
    ///
    /// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is
    ///   not a regular file.
    /// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): only some
    ///   of the blobs have indexdata.
    /// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a blob
    ///   holds another kind of element than its indexdata claims.
    pub fn from_pbf<'a>(
        input: impl Into<InputSource<'a>>,
        host: &crate::host::Host,
    ) -> Result<Self> {
        read_ids_from_pbf(input, false, host)
    }

    /// Whether the set holds no ID.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.node_ids.has_any() && !self.way_ids.has_any() && !self.relation_ids.has_any()
    }

    /// How many IDs the set holds.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.node_ids.len() + self.way_ids.len() + self.relation_ids.len()
    }

    /// Whether the set holds `id`.
    #[must_use]
    pub fn contains(&self, id: ElementId) -> bool {
        self.of(id.kind).get(id.id)
    }

    /// Add `id`. Returns whether it was not in the set before.
    pub fn insert(&mut self, id: ElementId) -> bool {
        self.of_mut(id.kind).insert_if_new(id.id)
    }

    /// Add every ID of `other`.
    pub fn merge(&mut self, other: &Self) {
        for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
            self.of_mut(kind).merge_from(other.of(kind));
        }
    }

    /// The IDs, in the order a sorted PBF has its elements: nodes, ways, then
    /// relations, and within a kind 0, the negative IDs from -1 down, and the
    /// positive ones from 1 up.
    pub fn iter(&self) -> impl Iterator<Item = ElementId> + '_ {
        [ElementKind::Node, ElementKind::Way, ElementKind::Relation]
            .into_iter()
            .flat_map(|kind| {
                self.of(kind)
                    .iter_canonical()
                    .map(move |id| ElementId { kind, id })
            })
    }

    /// The set of one kind.
    pub(in crate::commands) fn of(&self, kind: ElementKind) -> &IdSet {
        match kind {
            ElementKind::Node => &self.node_ids,
            ElementKind::Way => &self.way_ids,
            ElementKind::Relation => &self.relation_ids,
        }
    }

    fn of_mut(&mut self, kind: ElementKind) -> &mut IdSet {
        match kind {
            ElementKind::Node => &mut self.node_ids,
            ElementKind::Way => &mut self.way_ids,
            ElementKind::Relation => &mut self.relation_ids,
        }
    }
}

impl Extend<ElementId> for ElementIds {
    fn extend<I: IntoIterator<Item = ElementId>>(&mut self, ids: I) {
        for id in ids {
            self.insert(id);
        }
    }
}

impl FromIterator<ElementId> for ElementIds {
    fn from_iter<I: IntoIterator<Item = ElementId>>(ids: I) -> Self {
        let mut set = Self::new();
        set.extend(ids);
        set
    }
}

/// Parse an ID spec like "n123", "w456", "r-789".
///
/// Any `i64` is accepted, negative ones and both extremes included: getid
/// and getparents select by the exact signed ID. osmium refuses a negative
/// text ID (and `LLONG_MIN`/`LLONG_MAX` as illegal) while matching every
/// other ID by its absolute value; pbfhogg is exact instead.
// The messages show the bad input value, which is more helpful for CLI users
// than the underlying ParseIntError.
fn parse_id_spec(spec: &str, default_type: Option<ElementKind>) -> Result<ElementId> {
    // The optional default is deliberate: unlike osmium's implicit node
    // default, pbfhogg requires an explicit --default-type for bare numbers.
    let bare = |kind| {
        let id = spec.parse().map_err(|_| {
            Error::invalid_argument(format!("invalid ID spec: {spec:?} (bad number)"))
        })?;
        Ok(ElementId { kind, id })
    };
    if spec.len() < 2 {
        return default_type.map_or_else(
            || {
                Err(Error::invalid_argument(format!(
                    "invalid ID spec: {spec:?} (expected n/w/r prefix + number)"
                )))
            },
            bare,
        );
    }
    if matches!(spec.as_bytes()[0], b'n' | b'w' | b'r') {
        return spec
            .parse()
            .map_err(|error: Error| error.context(format!("invalid ID spec: {spec:?}")));
    }
    default_type.map_or_else(
        || {
            Err(Error::invalid_argument(format!(
                "invalid ID spec: {spec:?} (expected prefix 'n', 'w', or 'r')"
            )))
        },
        bare,
    )
}

/// The command line's ID arguments, with the kind of a bare number, if it
/// has one.
pub fn parse_ids(specs: &[String], default_type: Option<ElementKind>) -> Result<ElementIds> {
    specs
        .iter()
        .map(|spec| parse_id_spec(spec, default_type))
        .collect()
}

/// The command line's ID file, with the kind of a bare number, if it has one.
///
/// Each line is read the way osmium's `read_id_file` (`id_file.cpp`, shared
/// by `getid` and `removeid`) reads it: spaces - only spaces - are stripped
/// from both ends, then everything from the first space or `#` onward is
/// dropped, and an empty remainder is skipped. So `n123 # note` and
/// `n123 anything` both mean `n123`, and a tab is part of the token, which
/// makes `\tn123` an error in both tools.
///
/// This is deliberately not the `--expressions` reader's rule: osmium cuts
/// expressions at `#` alone and strips nothing at line level (see
/// `tag_expr::read_expressions_file`), because a space is meaningful inside
/// an expression and never inside an id.
///
/// One deliberate difference: a single trailing `\r` is removed first, so a
/// CRLF file reads like an LF one. osmium keeps it, which rejects `n123\r`
/// and `n123#c\r` as illegal ids while accepting `n123 #c\r` (the space cut
/// removes the `\r`); a line ending should not decide that.
pub fn read_id_file(path: &Path, default_type: Option<ElementKind>) -> Result<ElementIds> {
    let contents = crate::read::input::read_to_string(path)?;
    contents
        .split('\n')
        .filter_map(id_file_token)
        .map(|token| parse_id_spec(token, default_type))
        .collect::<Result<_>>()
        // A bad id in a file is malformed input content, not a bad request:
        // the spec parser's `InvalidArgument` is reclassified here, kept as
        // the cause.
        .map_err(|error| {
            Error::invalid_data_with(format!("invalid id file {}", path.display()), error)
        })
}

/// The id token on one raw line of an id file, or `None` to skip the line.
/// See [`read_id_file`] for the rules.
fn id_file_token(raw: &str) -> Option<&str> {
    let line = raw.strip_suffix('\r').unwrap_or(raw).trim_matches(' ');
    let token = match line.find([' ', '#']) {
        Some(pos) => &line[..pos],
        None => line,
    };
    (!token.is_empty()).then_some(token)
}

/// [`ElementIds::from_pbf`], as the command line calls it (osmium's
/// `--id-osm-file`).
///
/// The header walk feeds every data blob to workers that project its IDs
/// and enforce its kind claim. The consumer merges results into local sets.
/// The full walk's framing verdict takes precedence, including a late
/// partial index.
///
/// The input is opened once, and that one description serves the whole
/// read. It is pinned all the same, so that a FIFO is refused instead of
/// blocking the open.
///
/// `_direct_io` is accepted and not yet read: the schedule walk this reads
/// through has no O_DIRECT route. The parameter is kept on purpose, as
/// plumbing for the planned redesign of how `--direct-io` reaches each
/// read; do not remove it as dead.
pub fn read_ids_from_pbf<'a>(
    input: impl Into<InputSource<'a>>,
    _direct_io: bool,
    host: &crate::host::Host,
) -> Result<ElementIds> {
    struct IdBatch {
        node_ids: Vec<i64>,
        way_ids: Vec<i64>,
        relation_ids: Vec<i64>,
    }

    let host = &host.enter()?;
    host.invocation.decided(|| {
        let pin = input.into().pin(host)?;
        let mut set = ElementIds::new();

        // Every element's ID, read through the shared ID projection on the
        // scoped block validator. The three sets are independent unions, so
        // the order between kinds does not matter.
        let mut all_kinds = crate::element_kind::ElementKindSet::default();
        for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
            all_kinds.add(kind);
        }
        crate::scan::classify::stream_project_phase_unordered(
            InputSource::Pinned(&pin),
            crate::scan::classify::StreamFilter::ALL,
            crate::read::project_ids::IdScratch::default,
            |buffer, scratch| {
                scratch.lend(|scratch| {
                    let (crate::read::project_ids::KindIds { .. }, accepted) = buffer
                        .project_ids_and_refs(|_, _| {
                            crate::read::project_ids::KindIds::new(all_kinds, &mut *scratch)
                        })?;
                    let mut batch = IdBatch {
                        node_ids: Vec::new(),
                        way_ids: Vec::new(),
                        relation_ids: Vec::new(),
                    };
                    scratch.each(&accepted, |kind, id| {
                        match kind {
                            ElementKind::Node => batch.node_ids.push(id),
                            ElementKind::Way => batch.way_ids.push(id),
                            ElementKind::Relation => batch.relation_ids.push(id),
                        }
                        Ok(())
                    })?;
                    Ok(batch)
                })
            },
            |batch| {
                super::insert_all(&mut set.node_ids, batch.node_ids);
                super::insert_all(&mut set.way_ids, batch.way_ids);
                super::insert_all(&mut set.relation_ids, batch.relation_ids);
            },
            host,
        )?;

        Ok(set)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn id(text: &str) -> ElementId {
        text.parse().unwrap()
    }

    fn specs(texts: &[&str]) -> Vec<String> {
        texts.iter().map(ToString::to_string).collect()
    }

    /// The cancellation is noticed before the input is opened.
    #[test]
    fn a_tripped_token_comes_before_the_input() {
        let host = crate::host::Host::for_tests();
        host.invocation.cancel();
        let error = ElementIds::from_pbf(Path::new("no-such-file.osm.pbf"), &host).unwrap_err();
        assert!(error.is_cancelled(), "{error:?}");
    }

    #[test]
    fn a_set_holds_typed_signed_ids_once() {
        let mut set = ElementIds::new();
        assert!(set.is_empty());
        for text in ["r9", "n2", "w1", "n-1", "n0", "n-2", "n1"] {
            assert!(set.insert(id(text)), "{text}");
            assert!(!set.insert(id(text)), "{text} again");
        }
        assert_eq!(set.len(), 7);
        assert!(set.contains(id("n-2")) && set.contains(id("w1")));
        assert!(!set.contains(id("w2")) && !set.contains(id("r1")) && !set.contains(id("r-9")));
        // The order of a sorted PBF, whatever the order of insertion.
        let in_order = ["n0", "n-1", "n-2", "n1", "n2", "w1", "r9"].map(id);
        assert_eq!(set.iter().collect::<Vec<_>>(), in_order);
        assert_eq!(
            format!("{set:?}"),
            "ElementIds { nodes: 5, ways: 1, relations: 1 }"
        );

        let mut merged: ElementIds = [id("n2"), id("w-3")].into_iter().collect();
        merged.merge(&set);
        assert_eq!(merged.len(), 8);
        assert!(merged.contains(id("w-3")) && merged.contains(id("r9")));
        assert!(!set.contains(id("w-3")));
    }

    #[test]
    fn arguments_take_every_form_and_a_kind_for_bare_numbers() {
        use ElementKind::{Node, Relation, Way};
        for (text, default_type, kind, id) in [
            ("n123", None, Node, 123),
            ("w456", None, Way, 456),
            ("w-42", None, Way, -42),
            ("relation/-7", None, Relation, -7),
            ("n9876543210", None, Node, 9_876_543_210),
            ("42", Some(Node), Node, 42),
            ("7", Some(Way), Way, 7),
            ("-5", Some(Node), Node, -5),
            ("n10", Some(Way), Node, 10),
            ("n-9223372036854775808", None, Node, i64::MIN),
            ("w9223372036854775807", None, Way, i64::MAX),
        ] {
            assert_eq!(
                parse_id_spec(text, default_type).unwrap(),
                ElementId { kind, id }
            );
        }
        for (text, default_type, why) in [
            ("x123", None, "expected prefix"),
            ("123", None, "expected prefix"),
            ("n", None, "prefix + number"),
            ("", None, "prefix + number"),
            ("nabc", None, "is not an integer"),
            // One past either extreme is a bad number.
            ("n-9223372036854775809", None, "is not an integer"),
            ("-", Some(ElementKind::Node), "bad number"),
            ("x1", Some(ElementKind::Node), "bad number"),
        ] {
            crate::test_support::assert_err_kind!(
                parse_id_spec(text, default_type),
                crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains(why),
            );
        }
        let set = parse_ids(&specs(&["1", "node/1", "r100"]), Some(ElementKind::Way)).unwrap();
        assert_eq!(set.iter().collect::<Vec<_>>(), ["n1", "w1", "r100"].map(id));
        // A source holding only negative IDs is not an empty request.
        let negative = parse_ids(&specs(&["n-3"]), None).unwrap();
        assert!(!negative.is_empty());
        assert!(negative.node_ids.get(-3) && !negative.node_ids.get(3));
    }

    /// osmium's `read_id_file`: strip spaces, cut at the first space or `#`,
    /// skip empty.
    #[test]
    fn id_file_token_follows_the_osmium_reader() {
        assert_eq!(id_file_token("n123"), Some("n123"));
        assert_eq!(id_file_token("  n123  "), Some("n123"));
        assert_eq!(id_file_token("n123 # note"), Some("n123"));
        assert_eq!(id_file_token("n123#note"), Some("n123"));
        assert_eq!(id_file_token("n123 w456"), Some("n123"));
        assert_eq!(id_file_token("# comment"), None);
        assert_eq!(id_file_token("   # indented comment"), None);
        assert_eq!(id_file_token(""), None);
        assert_eq!(id_file_token("   "), None);
        // CRLF line endings: one trailing CR is a line ending, not id text.
        assert_eq!(id_file_token("n123\r"), Some("n123"));
        assert_eq!(id_file_token("n123#c\r"), Some("n123"));
        assert_eq!(id_file_token("\r"), None);
        // Tabs are not whitespace here, as in osmium: the token keeps them
        // and fails to parse.
        assert_eq!(id_file_token("\tn123"), Some("\tn123"));
        crate::test_support::assert_err_kind!(
            parse_id_spec("\tn123", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("expected prefix"),
        );
        crate::test_support::assert_err_kind!(
            parse_id_spec("n123\t", None),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("is not an integer"),
        );
    }

    #[test]
    fn id_file_inline_comments_and_crlf() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("ids.txt");
        std::fs::write(
            &path,
            "# header\r\nn1 # first\r\nw10#way\r\n\r\n  r7  extra\r\n",
        )
        .unwrap();
        let ids = read_id_file(&path, None).unwrap();
        assert_eq!(ids.iter().collect::<Vec<_>>(), ["n1", "w10", "r7"].map(id));

        std::fs::write(&path, "n1\n\tn2\n").unwrap();
        crate::test_support::assert_err_kind!(
            read_id_file(&path, None),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("invalid id file"),
            "a tab-led id is an illegal id, as in osmium"
        );
    }

    /// A directory stands for every input that is not a regular file: it is
    /// refused before it is opened for reading, as by the operations.
    #[test]
    fn ids_come_from_a_regular_file_only() {
        let dir = crate::path_guard::tests::scratch();
        crate::test_support::assert_err_kind!(
            ElementIds::from_pbf(dir.path(), &crate::host::Host::for_tests()),
            crate::ErrorKind::InvalidArgument { .. }
        );
    }
}
