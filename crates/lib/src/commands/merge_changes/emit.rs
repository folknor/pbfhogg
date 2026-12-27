//! The streaming merge's worker sink: a batch's recorded callbacks checked
//! by the same parsers [`super::OwnedSink`] runs, in the same order, and
//! written as the same XML bytes the owned writers produce, without
//! building an owned element.
//!
//! Per element it keeps the parsed values in reused buffers: id,
//! coordinates and metadata, the structural children (`nd` / `member`) and
//! the tags as read. The owned writers put every structural child before
//! every tag whatever their source order, so the children are kept apart
//! and rendered at the element's end, structural first; validation still
//! runs in callback order, so the first refusal is the one the owned sink
//! would report. Rendering and output happen only at the end of an element
//! the sink keeps, where the driver attributes a failure to the output, not
//! the input. A filtering sink therefore formats only its survivors: on a
//! selective tags-filter run that cut process CPU by about a fifth (measured
//! when the reader still tokenized and bounded the wall; it now only frames,
//! and the tokenizing is the workers').
//!
//! The byte contract is the owned writers': `id`, then `lat` and `lon` for
//! a node that has them (`node_coords` then `format_coord`; always a visible
//! created or modified node, a deleted or hidden one when its input gave
//! both), then the metadata in `OwnedMetadata::push_attrs` order
//! and escaping; a deleted object keeps the body its input gave, written
//! as a live one's; an element with no retained child is self-closing. The differential tests hold the sink to the owned
//! path byte for byte.

use quick_xml::events::{BytesEnd, BytesStart, Event};

use super::{Action, OscWriter, action_tag};
use crate::ElementKind;
use crate::coord_fmt::{format_coord, from_decimicro};
use crate::osc::write::{
    OwnedMetadata, append_attr, append_attr_escaped, append_int_attr, in_element,
};
use crate::osc::xml_parse::{
    DeleteChildren, OscSink, append_tag, node_coords, parse_i64_attr, parse_member_into, parse_nd,
    scan_owned_metadata_into,
};

/// A structural child as parsed, in source order.
#[derive(Clone, Copy)]
enum Structural {
    Nd(i64),
    /// Member type, ref, and the role's range in `ElementBuf::roles`.
    Member(ElementKind, i64, usize, usize),
}

/// One element's start tag and children, checked as they are read and kept
/// as parsed values in reused buffers: the part every re-emitting OSC byte
/// sink shares. Rendering waits for [`ElementBuf::write`], so an element a
/// filtering sink drops is checked but never formatted. Every input refusal
/// happens in the callbacks; the only check rendering adds is the writer's
/// own XML 1.0 character check, which OSC input cannot reach because the
/// shared reader refuses those characters first.
pub(crate) struct ElementBuf {
    owner: &'static str,
    id: i64,
    /// The current element: its action and kind, when one is open.
    current: Option<(Action, ElementKind)>,
    coords: Option<(i32, i32)>,
    has_meta: bool,
    structural: Vec<Structural>,
    roles: String,
    /// Each tag's key and value as read (unescaped).
    tag_text: String,
    tag_pairs: Vec<(usize, usize, usize)>,
    meta: OwnedMetadata,
    /// One start tag's content at a time, while writing.
    content: String,
    coord: String,
}

impl ElementBuf {
    /// `owner` names the operation in the internal error for a child with no
    /// open object.
    pub(crate) fn new(owner: &'static str) -> Self {
        Self {
            owner,
            id: 0,
            current: None,
            coords: None,
            has_meta: false,
            structural: Vec::new(),
            roles: String::new(),
            tag_text: String::new(),
            tag_pairs: Vec::new(),
            meta: OwnedMetadata {
                version: None,
                timestamp: String::new(),
                changeset: String::new(),
                uid: String::new(),
                user: String::new(),
                visible: String::new(),
                present: 0,
            },
            content: String::new(),
            coord: String::new(),
        }
    }

    fn open(&self) -> crate::Result<ElementKind> {
        self.current.map(|(_, kind)| kind).ok_or_else(|| {
            crate::Error::internal(format!(
                "{}: an object child with no current object",
                self.owner
            ))
        })
    }

    pub(crate) fn id(&self) -> i64 {
        self.id
    }

    /// The element's `version` claim, `None` when it carried none.
    pub(crate) fn version(&self) -> Option<i32> {
        self.meta.version
    }

    /// Whether the element says `visible="false"`. In a create or modify that
    /// is the object's deleted state.
    pub(crate) fn hidden(&self) -> bool {
        self.has_meta && self.meta.hidden()
    }

    /// The element's tags as read, key then value.
    pub(crate) fn tag_pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.tag_pairs
            .iter()
            .map(|&(k, v, e)| (&self.tag_text[k..v], &self.tag_text[v..e]))
    }

    /// End the open element, returning its action and kind; its buffers
    /// stay readable until the next `begin`.
    pub(crate) fn finish(&mut self) -> Option<(Action, ElementKind)> {
        self.current.take()
    }

    /// Write the element just finished as the owned writers write it.
    pub(crate) fn write<W: std::io::Write>(
        &mut self,
        writer: &mut quick_xml::Writer<W>,
        kind: ElementKind,
    ) -> crate::Result<()> {
        let (id, ctx) = (self.id, || in_element(kind, self.id));
        let name = kind.as_str();
        let content = &mut self.content;
        content.clear();
        content.push_str(name);
        append_int_attr(content, "id", id);
        if let Some((lat, lon)) = self.coords {
            format_coord(&mut self.coord, from_decimicro(lat));
            append_attr(content, "lat", &self.coord);
            format_coord(&mut self.coord, from_decimicro(lon));
            append_attr(content, "lon", &self.coord);
        }
        if self.has_meta {
            self.meta.append_attrs(content).map_err(ctx())?;
        }
        let head = BytesStart::from_content(content.as_str(), name.len());
        if self.structural.is_empty() && self.tag_pairs.is_empty() {
            writer.write_event(Event::Empty(head))?;
            return Ok(());
        }
        writer.write_event(Event::Start(head))?;
        for &child in &self.structural {
            content.clear();
            let child_len = match child {
                Structural::Nd(ref_id) => {
                    content.push_str("nd");
                    append_int_attr(content, "ref", ref_id);
                    2
                }
                Structural::Member(member_kind, ref_id, start, end) => {
                    content.push_str("member");
                    append_attr(content, "type", member_kind.as_str());
                    append_int_attr(content, "ref", ref_id);
                    append_attr_escaped(content, "role", &self.roles[start..end]).map_err(ctx())?;
                    6
                }
            };
            writer.write_event(Event::Empty(BytesStart::from_content(
                content.as_str(),
                child_len,
            )))?;
        }
        for &(k, v, e) in &self.tag_pairs {
            content.clear();
            content.push_str("tag");
            append_attr_escaped(content, "k", &self.tag_text[k..v]).map_err(ctx())?;
            append_attr_escaped(content, "v", &self.tag_text[v..e]).map_err(ctx())?;
            writer.write_event(Event::Empty(BytesStart::from_content(content.as_str(), 3)))?;
        }
        writer.write_event(Event::End(BytesEnd::new(name)))?;
        Ok(())
    }

    pub(crate) fn begin(
        &mut self,
        action: Action,
        kind: ElementKind,
        e: &BytesStart<'_>,
    ) -> crate::Result<()> {
        // The owned sink's order: id, metadata, then a node's lat and lon
        // (required of a visible live node, optional on a delete or a
        // hidden create or modify).
        let id = parse_i64_attr(e, "id")?;
        let has_meta = scan_owned_metadata_into(e, &mut self.meta)?;
        let coords = if kind == ElementKind::Node {
            let optional = action == Action::Delete || (has_meta && self.meta.hidden());
            node_coords(e, id, optional)?
        } else {
            None
        };

        self.coords = coords;
        self.has_meta = has_meta;
        self.structural.clear();
        self.roles.clear();
        self.tag_text.clear();
        self.tag_pairs.clear();
        self.id = id;
        self.current = Some((action, kind));
        Ok(())
    }

    pub(crate) fn tag(&mut self, e: &BytesStart<'_>) -> crate::Result<()> {
        self.open()?;
        // k then v, by the reader `parse_tag` shares.
        let k = self.tag_text.len();
        let v = append_tag(e, &mut self.tag_text)?;
        self.tag_pairs.push((k, v, self.tag_text.len()));
        Ok(())
    }

    pub(crate) fn nd(&mut self, e: &BytesStart<'_>) -> crate::Result<()> {
        self.open()?;
        self.structural.push(Structural::Nd(parse_nd(e)?));
        Ok(())
    }

    pub(crate) fn member(&mut self, e: &BytesStart<'_>) -> crate::Result<()> {
        self.open()?;
        let start = self.roles.len();
        let (kind, ref_id) = parse_member_into(e, &mut self.coord, &mut self.roles)?;
        self.structural
            .push(Structural::Member(kind, ref_id, start, self.roles.len()));
        Ok(())
    }
}

/// Writes a batch's changes straight into `writer`, framing the action
/// sections as `emit_change` does.
pub(super) struct ByteSink<'w> {
    writer: &'w mut OscWriter,
    open_action: &'w mut Option<Action>,
    count: &'w mut u64,
    /// When set, every written element's identity, version claim and byte
    /// range in the writer's buffer (see [`Element`]).
    index: Option<&'w mut Vec<Element>>,
    /// When set, decides per checked change whether it is written.
    keep: Option<KeepFn<'w>>,
    element: ElementBuf,
}

/// A [`ByteSink`]'s write predicate, given each change after it is checked.
type KeepFn<'w> = &'w mut dyn FnMut(Action, ElementKind, &ElementBuf) -> bool;

impl<'w> ByteSink<'w> {
    pub(super) fn new(
        writer: &'w mut OscWriter,
        open_action: &'w mut Option<Action>,
        count: &'w mut u64,
    ) -> Self {
        Self {
            writer,
            open_action,
            count,
            index: None,
            keep: None,
            element: ElementBuf::new("merging changes"),
        }
    }

    /// A sink that writes only the changes `keep` admits, in input order;
    /// every change is checked first. `owner` names the operation in refusals.
    pub(super) fn filtered(
        writer: &'w mut OscWriter,
        open_action: &'w mut Option<Action>,
        count: &'w mut u64,
        owner: &'static str,
        keep: KeepFn<'w>,
    ) -> Self {
        Self {
            writer,
            open_action,
            count,
            index: None,
            keep: Some(keep),
            element: ElementBuf::new(owner),
        }
    }

    /// A sink that also records each element it writes into `index`. Only
    /// for a plain (not gzip) writer, whose buffer the ranges point into.
    pub(super) fn with_index(
        writer: &'w mut OscWriter,
        open_action: &'w mut Option<Action>,
        count: &'w mut u64,
        index: &'w mut Vec<Element>,
    ) -> Self {
        let mut sink = Self::new(writer, open_action, count);
        sink.index = Some(index);
        sink
    }
}

impl OscSink for ByteSink<'_> {
    const DELETE_CHILDREN: DeleteChildren = DeleteChildren::Route;
    const END_ELEMENT_EMITS: bool = true;

    fn begin_element(
        &mut self,
        action: Action,
        kind: ElementKind,
        e: &BytesStart<'_>,
    ) -> crate::Result<()> {
        self.element.begin(action, kind, e)
    }

    fn tag(&mut self, e: &BytesStart<'_>) -> crate::Result<()> {
        self.element.tag(e)
    }

    fn nd(&mut self, e: &BytesStart<'_>) -> crate::Result<()> {
        self.element.nd(e)
    }

    fn member(&mut self, e: &BytesStart<'_>) -> crate::Result<()> {
        self.element.member(e)
    }

    fn end_element(&mut self) -> crate::Result<()> {
        let Some((action, kind)) = self.element.finish() else {
            return Ok(());
        };
        if let Some(keep) = self.keep.as_deref_mut()
            && !keep(action, kind, &self.element)
        {
            return Ok(());
        }
        if *self.open_action != Some(action) {
            if let Some(prev) = self.open_action.take() {
                self.writer
                    .write_event(Event::End(BytesEnd::new(action_tag(prev))))?;
            }
            self.writer
                .write_event(Event::Start(BytesStart::new(action_tag(action))))?;
            *self.open_action = Some(action);
        }
        // After the action section is open, so the range holds the element
        // alone, its leading line break and indent included.
        let start = self.writer.len();
        self.element.write(&mut self.writer.writer, kind)?;
        if let Some(index) = self.index.as_deref_mut() {
            index.push(Element {
                kind,
                action,
                id: self.element.id(),
                version: self.element.version(),
                start,
                end: self.writer.len(),
            });
        }
        *self.count += 1;
        Ok(())
    }
}

/// One written element of an indexed [`ByteSink`]: what the simplify dedupe
/// keys and gates on, and where its bytes are. Written after its action
/// section is open (indent depth 1, line break pending), an element's bytes
/// do not depend on what precedes them in the section, so they can be
/// spliced into any section of the same action.
#[derive(Clone, Copy)]
pub(super) struct Element {
    pub(super) kind: ElementKind,
    pub(super) action: Action,
    pub(super) id: i64,
    /// The `version` claim, `None` when the element carried none.
    pub(super) version: Option<i32>,
    /// Byte range in the batch buffer. Not narrowed: one element's escaped
    /// text alone can exceed 4 GiB, and the batch target cuts only between
    /// elements.
    pub(super) start: usize,
    pub(super) end: usize,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::unwrap_in_result)]
mod tests {
    use super::ByteSink;
    use crate::commands::merge_changes::{Action, OscWriter, OwnedSink, WriterDest, action_tag};
    use crate::osc::xml_parse::{LexBatch, LexSink, parse_osc_path};
    use quick_xml::events::{BytesEnd, Event};

    /// The batches the streaming reader records for `xml`, or its refusal.
    fn batches(dir: &std::path::Path, xml: &str) -> crate::Result<Vec<LexBatch>> {
        let path = dir.join("in.osc");
        std::fs::write(&path, xml).unwrap();
        let mut out = Vec::new();
        {
            let mut sink = LexSink::new(
                64,
                |batch: LexBatch| {
                    out.push(batch);
                    Ok(())
                },
                || false,
            );
            parse_osc_path(
                &path,
                &mut sink,
                &crate::host::Host::for_tests().entered().invocation,
            )?;
            sink.finish()?;
        }
        Ok(out)
    }

    /// One batch replayed into one sink, plain XML: the text and change
    /// count, or the refusal's message (compared as text: the two sinks must
    /// refuse with the same words).
    fn encode(batch: &LexBatch, owned: bool) -> Result<(String, u64), String> {
        let path = std::path::Path::new("in.osc");
        let mut writer = OscWriter::new_buf(false);
        let mut open_action: Option<Action> = None;
        let mut count = 0u64;
        let replayed = if owned {
            let mut sink = OwnedSink::new(WriterDest {
                writer: &mut writer,
                open_action: &mut open_action,
                count: &mut count,
            });
            batch.replay(&mut sink, path)
        } else {
            let mut sink = ByteSink::new(&mut writer, &mut open_action, &mut count);
            batch.replay(&mut sink, path)
        };
        if let Err(e) = replayed {
            return Err(e.report());
        }
        if let Some(prev) = open_action {
            writer
                .write_event(Event::End(BytesEnd::new(action_tag(prev))))
                .unwrap();
        }
        let bytes = writer.into_inner().unwrap();
        Ok((String::from_utf8(bytes).unwrap(), count))
    }

    fn assert_same(dir: &std::path::Path, xml: &str, what: &str) {
        let Ok(batches) = batches(dir, xml) else {
            // The reader refused it; no worker sees it.
            return;
        };
        for batch in &batches {
            assert_eq!(encode(batch, false), encode(batch, true), "{what}");
        }
    }

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<osmChange version="0.6">
<create>
  <node id="1" lat="55.1000000" lon="-0.0" version="1" timestamp="2026-01-01T00:00:00Z" changeset="9" uid="3" user="a &amp; b&#10;c" visible="true">
    <tag k="na&quot;me" v="x&#9;y"/>
    <tag k="lit" v="with
newline"/>
  </node>
  <node id="2" lat="1e-3" lon="179.99999995" unknown="ignored"/>
  <way id="10" user="" uid="0" version="0"><tag k="a" v="b"/><nd ref="1"/><tag k="c" v="d"/><nd ref="2"/><bounds minlat="0"/></way>
  <relation id="20" timestamp="t"><tag k="type" v="route"/><member type="way" ref="10" role="&lt;outer&gt;"/><member type="node" ref="1"/></relation>
</create>
<modify>
  <way id="11" changeset="5"/>
  <relation id="21"></relation>
</modify>
<delete>
  <node id="3" version="4" lat="55.5" lon="-0.0"><tag k="amenity" v="bench"/></node>
  <node id="4" version="2"/>
  <way id="12" visible="false"><tag k="k" v="v"/><nd ref="1"/><bounds minlat="0"/></way>
  <relation id="22"><member type="node" ref="3" role="a&amp;b"/></relation>
</delete>
</osmChange>
"#;

    /// Byte-identical output across the shapes the owned writers reorder,
    /// normalize or drop.
    #[test]
    fn writes_what_the_owned_path_writes() {
        let dir = crate::path_guard::tests::scratch();
        let recorded = batches(dir.path(), DOC).expect("the document reads");
        let mut changes = 0;
        for batch in &recorded {
            let (text, count) = encode(batch, false).expect("the byte sink accepts it");
            assert_eq!(Ok((text, count)), encode(batch, true));
            changes += count;
        }
        assert_eq!(changes, 10, "every element of the document was written");
    }

    /// A delete keeps the body its input gave, in both paths; asserted on
    /// the bytes, so two equally lossy writers cannot agree their way past
    /// it.
    #[test]
    fn a_delete_keeps_its_body() {
        let dir = crate::path_guard::tests::scratch();
        let recorded = batches(dir.path(), DOC).expect("the document reads");
        let text: String = recorded
            .iter()
            .map(|batch| encode(batch, false).expect("the byte sink accepts it").0)
            .collect();
        // Small batches: the deletes span several `<delete>` sections, all
        // after the last live change.
        let delete = &text[text.find("<delete>").expect("a delete section")..];
        for needle in [
            r#"<node id="3" lat="55.5" lon="0" version="4">"#,
            r#"<tag k="amenity" v="bench"/>"#,
            r#"<node id="4" version="2"/>"#,
            r#"<nd ref="1"/>"#,
            r#"<tag k="k" v="v"/>"#,
            r#"<member type="node" ref="3" role="a&amp;b"/>"#,
        ] {
            assert!(delete.contains(needle), "{needle} missing from:\n{delete}");
        }
    }

    /// An explicitly empty metadata attribute is present and is written;
    /// an empty `visible` is absent. The following element carries none of
    /// them, so a presence bit left set on the reused buffer would show.
    /// Asserted on the bytes, so two writers that both drop it cannot agree.
    #[test]
    fn explicit_empty_metadata_is_written_and_does_not_leak() {
        let dir = crate::path_guard::tests::scratch();
        let xml = r#"<?xml version="1.0"?>
<osmChange version="0.6"><delete>
<way id="1" version="7" timestamp="" changeset="" uid="" user="" visible=""/>
<way id="2" version="8"/>
</delete></osmChange>"#;
        let recorded = batches(dir.path(), xml).expect("the document reads");
        let text: String = recorded
            .iter()
            .map(|batch| encode(batch, false).expect("the byte sink accepts it").0)
            .collect();
        for needle in [
            r#"<way id="1" version="7" timestamp="" changeset="" uid="" user=""/>"#,
            r#"<way id="2" version="8"/>"#,
        ] {
            assert!(text.contains(needle), "{needle} missing from:\n{text}");
        }
        for batch in &recorded {
            assert_eq!(encode(batch, false), encode(batch, true));
        }
    }

    /// A delete's location is both coordinates or neither: half of one,
    /// or an unusable one, is refused by both paths alike.
    #[test]
    fn refuses_an_unusable_delete_location() {
        let dir = crate::path_guard::tests::scratch();
        for case in [
            r#"<node id="1" lat="1"/>"#,
            r#"<node id="1" lon="1"/>"#,
            r#"<node id="1" lat="bad" lon="1"/>"#,
            r#"<node id="1" lat="" lon="1"/>"#,
            r#"<node id="1" lat="91" lon="1"/>"#,
        ] {
            let xml = format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\"><delete>{case}</delete></osmChange>"
            );
            let recorded = batches(dir.path(), &xml).expect("the reader frames it");
            for batch in &recorded {
                let byte = encode(batch, false);
                // any-error-deliberate: direct test-local String checker; the next line pins both paths to the same refusal text
                assert!(byte.is_err(), "{case} accepted: {byte:?}");
                assert_eq!(byte, encode(batch, true), "{case}");
            }
        }
    }

    /// The first refusal is the owned sink's when several attributes are
    /// bad, in the start tag and across children.
    #[test]
    fn refuses_what_the_owned_path_refuses() {
        let dir = crate::path_guard::tests::scratch();
        let cases = [
            r#"<node id="x" lat="bad" lon="1" version="v"/>"#,
            r#"<node id="1" lat="bad" lon="1" version="v"/>"#,
            r#"<node id="1" lat="91" lon="1"/>"#,
            r#"<way id="1"><tag v="v"/><nd ref="x"/></way>"#,
            r#"<way id="1"><nd ref="x"/><tag v="v"/></way>"#,
            r#"<relation id="1"><member type="changeset" ref="x" role="&bad;"/></relation>"#,
            r#"<relation id="1"><member type="way" role="r"/></relation>"#,
            r#"<relation id="1"><member type="way" ref="1" role="&bad;"/></relation>"#,
            r#"<node id="1" lat="1" lon="1" user="&bad;"/>"#,
        ];
        for case in cases {
            let xml = format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\"><modify>{case}</modify></osmChange>"
            );
            assert_same(dir.path(), &xml, case);
        }
    }

    /// A character XML 1.0 cannot carry, which quick-xml's normalization
    /// would decode from a reference, is refused by the shared reader in a
    /// tag key and value, user, timestamp and member role before any batch
    /// is recorded, so no re-emitter can write it out. Legal
    /// neighbours (U+FFFD, U+FEFF, a referenced tab, an escaped `&#1;`)
    /// still write.
    #[test]
    fn refuses_characters_xml_cannot_carry() {
        let dir = crate::path_guard::tests::scratch();
        for case in [
            r#"<node id="5" lat="1" lon="1"><tag k="a&#1;" v="b"/></node>"#,
            r#"<node id="5" lat="1" lon="1"><tag k="a" v="&#9;&#x1F;"/></node>"#,
            r#"<node id="5" lat="1" lon="1"><tag k="a" v="&#xFFFE;"/></node>"#,
            r#"<node id="5" lat="1" lon="1" user="&#xFFFF;"/>"#,
            r#"<node id="5" lat="1" lon="1" timestamp="&#2;"/>"#,
            r#"<relation id="5"><member type="way" ref="1" role="&#8;"/></relation>"#,
        ] {
            let xml = format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\"><modify>{case}</modify></osmChange>"
            );
            // The shared reader refuses the document before any batch is
            // recorded, so neither writer ever sees the value; their own
            // check (`check_xml_chars`) guards PBF-derived output.
            let Err(err) = batches(dir.path(), &xml) else {
                panic!("{case}: the reader accepted a character XML 1.0 forbids");
            };
            assert!(err.to_string().contains("XML 1.0 forbids"), "{case}: {err}");
        }
        let xml = "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\"><modify>\
                   <node id=\"5\" lat=\"1\" lon=\"1\"><tag k=\"a\" v=\"\u{FFFD}&#xFEFF;&#9;&amp;#1;\"/></node>\
                   </modify></osmChange>";
        let recorded = batches(dir.path(), xml).expect("the reader decodes it");
        let text: String = recorded
            .iter()
            .map(|batch| encode(batch, false).expect("legal characters write").0)
            .collect();
        assert!(
            text.contains("v=\"\u{FFFD}\u{FEFF}&#9;&amp;#1;\""),
            "got:\n{text}"
        );
    }

    /// Every single-byte change of the document: the same bytes or the
    /// same refusal.
    #[test]
    fn agrees_under_mutation() {
        let dir = crate::path_guard::tests::scratch();
        let bytes = DOC.as_bytes();
        for pos in 0..bytes.len() {
            for &value in b"\"&x0-<" {
                let mut mutated = bytes.to_vec();
                mutated[pos] = value;
                let Ok(xml) = String::from_utf8(mutated) else {
                    continue;
                };
                assert_same(dir.path(), &xml, &format!("byte {pos} = {}", value as char));
            }
        }
    }
}
