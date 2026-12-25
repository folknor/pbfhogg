//! One OSC document, three consumers, one answer.
//!
//! The change-stream hunt's headline finding was that the OSC XML state
//! machine had been copied three times - the compact overlay behind
//! `apply-changes`, the owned-element sink behind `merge-changes`, and a
//! third inside `tags-filter --input-kind osc` that the hunt only found
//! by accident - and that the copies had drifted apart. One of them
//! decoded gzip unconditionally, so a plain `.osc` was a "invalid gzip
//! header" error there and ordinary input everywhere else. One folded a
//! missing coordinate into 0/0. One accepted a relation member type its
//! own writer then refused. Every case was "one input, several answers".
//!
//! The copies are gone: all three now drive `osc::xml_parse::drive_osc`
//! behind an `OscSink`. But "they share a function" is a claim about the
//! code, and the property that actually matters is a claim about
//! behaviour, which only a test that feeds the *same bytes* to all three
//! can hold. Every case below is a divergence that was real; each is
//! asserted against all three consumers together, so a future sink that
//! re-implements any part of the framing has to disagree with two
//! others, loudly, here.
//!
//! Deliberately at the library layer rather than through `CliInvoker`:
//! the three sinks are three library entry points, and going through the
//! CLI would add three different output-guard and argument surfaces to a
//! test whose whole subject is the parser underneath them.

#![allow(clippy::unwrap_used)]

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;

fn write_gz(path: &Path, xml: &str) {
    let file = File::create(path).unwrap();
    let mut enc = GzEncoder::new(file, Compression::fast());
    enc.write_all(xml.as_bytes()).unwrap();
    enc.finish().unwrap();
}

fn read_gz(path: &Path) -> String {
    use std::io::Read;
    let file = File::open(path).unwrap();
    let mut dec = flate2::read::MultiGzDecoder::new(file);
    let mut xml = String::new();
    dec.read_to_string(&mut xml).unwrap();
    xml
}

/// The outcome each consumer reached for one input: `Ok(())`, or the
/// error text.
type Verdict = Result<(), String>;

fn overlay_verdict(input: &Path) -> Verdict {
    pbfhogg::osc::parse_osc_file(input)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn merge_verdict(input: &Path, out: &Path) -> Verdict {
    pbfhogg::changes::merge_changes(
        &[input],
        crate::common::out_replace(out),
        None,
        &pbfhogg::changes::MergeChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        &crate::common::test_host(),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn simplify_verdict(input: &Path, out: &Path) -> Verdict {
    pbfhogg::changes::simplify_changes(
        &[input],
        crate::common::out_replace(out),
        &pbfhogg::changes::SimplifyChangesOptions {
            allow_version_regression: false,
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        &crate::common::test_host(),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn tags_filter_verdict(input: &Path, out: &Path) -> Verdict {
    let primary: pbfhogg::TagExpression = "highway=primary"
        .parse()
        .map_err(|e: pbfhogg::Error| e.to_string())?;
    pbfhogg::changes::filter_changes(
        input,
        crate::common::out_replace(out),
        &[primary],
        &pbfhogg::changes::FilterChangesOptions::default(),
        &crate::common::test_host(),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Run one input through every consumer. Returns `(name, verdict)` per
/// consumer so a failure message can name which one dissented.
fn all_verdicts(dir: &Path, input: &Path) -> Vec<(&'static str, Verdict)> {
    let out = |n: &str| -> PathBuf { dir.join(format!("out-{n}.osc.gz")) };
    vec![
        ("apply-changes overlay", overlay_verdict(input)),
        ("merge-changes streaming", merge_verdict(input, &out("m"))),
        ("merge-changes simplify", simplify_verdict(input, &out("s"))),
        ("tags-filter osc", tags_filter_verdict(input, &out("t"))),
    ]
}

/// Assert every consumer refused, and that each error text mentions
/// `needle` - so "they all failed" cannot be satisfied by three
/// unrelated failures.
fn assert_all_refuse(dir: &Path, input: &Path, needle: &str, case: &str) {
    for (name, verdict) in all_verdicts(dir, input) {
        let err = match verdict {
            Ok(()) => panic!("{case}: {name} accepted input the others refuse"),
            Err(e) => e,
        };
        assert!(
            err.contains(needle),
            "{case}: {name} refused for the wrong reason; wanted {needle:?}, got: {err}"
        );
    }
}

/// Assert every consumer accepted.
fn assert_all_accept(dir: &Path, input: &Path, case: &str) {
    for (name, verdict) in all_verdicts(dir, input) {
        if let Err(e) = verdict {
            panic!("{case}: {name} refused input the others accept: {e}");
        }
    }
}

/// The divergence that was real: `tags-filter --input-kind osc` wrapped
/// every input in a `MultiGzDecoder` whatever its bytes said, so a plain
/// uncompressed `.osc` - which the other two read fine - failed there
/// with a raw "invalid gzip header". Compression is sniffed from the
/// leading bytes now, and the file name is not consulted at all, so the
/// same document must read identically under either encoding and under
/// either extension.
#[test]
fn every_consumer_reads_plain_and_gzipped_osc() {
    let dir = crate::common::test_scratch();
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<osmChange version="0.6">
  <create>
    <node id="1" lat="1.0" lon="2.0" version="1"><tag k="highway" v="primary"/></node>
  </create>
</osmChange>"#;

    let gz = dir.path().join("in.osc.gz");
    write_gz(&gz, xml);
    assert_all_accept(dir.path(), &gz, "gzipped");

    let plain = dir.path().join("in.osc");
    std::fs::write(&plain, xml).unwrap();
    assert_all_accept(dir.path(), &plain, "plain");

    // The name lies in both directions: gzip bytes under a `.osc` name,
    // and plain bytes under a `.osc.gz` name. Sniffing means neither
    // matters.
    let lying_plain = dir.path().join("lies-plain.osc.gz");
    std::fs::write(&lying_plain, xml).unwrap();
    assert_all_accept(dir.path(), &lying_plain, "plain bytes named .gz");

    let lying_gz = dir.path().join("lies-gz.osc");
    write_gz(&lying_gz, xml);
    assert_all_accept(dir.path(), &lying_gz, "gzip bytes named .osc");
}

/// Every consumer reads its OSC front to back once, so a stream serves it:
/// the format sniff replays the bytes it took instead of seeking back over
/// them, which on a FIFO used to block, consume the head and then fail the
/// seek. Plain input carries a UTF-8 BOM, which the replayed prefix has to
/// keep whole for the XML reader.
#[cfg(unix)]
#[test]
fn every_consumer_reads_osc_from_a_fifo() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "an OSC FIFO run or its feeder did not end",
    );
    let dir = crate::common::test_scratch();
    let xml = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<osmChange version=\"0.6\">
  <create>
    <node id=\"1\" lat=\"1.0\" lon=\"2.0\" version=\"1\"><tag k=\"highway\" v=\"primary\"/></node>
  </create>
</osmChange>";
    let gz_file = dir.path().join("in.osc.gz");
    write_gz(&gz_file, xml);
    let gzip = std::fs::read(&gz_file).unwrap();
    let out = |n: &str| -> PathBuf { dir.path().join(format!("out-{n}.osc.gz")) };
    for (form, bytes) in [("plain", xml.as_bytes().to_vec()), ("gzip", gzip)] {
        type Run<'a> = &'a dyn Fn(&Path) -> Verdict;
        let runs: [(&str, Run<'_>); 4] = [
            ("apply-changes overlay", &|p| {
                let overlay = pbfhogg::osc::parse_osc_file(p).map_err(|e| e.to_string())?;
                assert!(overlay.get_node(1).is_some(), "{form}: node 1 missing");
                Ok(())
            }),
            ("merge-changes streaming", &|p| merge_verdict(p, &out("m"))),
            ("merge-changes simplify", &|p| {
                simplify_verdict(p, &out("s"))
            }),
            ("tags-filter osc", &|p| tags_filter_verdict(p, &out("t"))),
        ];
        for (i, (name, run)) in runs.into_iter().enumerate() {
            let fifo = crate::common::make_fifo(dir.path(), &format!("{form}-{i}.fifo"));
            let feeder = crate::common::FifoFeeder::start(&fifo, bytes.clone());
            let verdict = run(&fifo);
            match feeder.finish() {
                crate::common::Fed::Wrote(written) => {
                    written.unwrap_or_else(|e| panic!("{form}: {name} left bytes unread: {e}"));
                }
                crate::common::Fed::Unfed => panic!("{form}: {name} never opened the FIFO"),
                crate::common::Fed::OpenFailed(e) => panic!("{form}: feeder open failed: {e}"),
            }
            verdict.unwrap_or_else(|e| panic!("{form}: {name} refused a FIFO: {e}"));
        }
    }
}

/// `visible` is compared decoded, as the re-emitters write it: an
/// entity-spelled `false` is hidden when applied directly and when applied
/// after passing through merge-changes, rather than visible in one and
/// hidden in the other.
#[test]
fn visibility_survives_re_emission() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osc");
    std::fs::write(
        &input,
        r#"<osmChange version="0.6"><create>
<node id="1" lat="1.0" lon="2.0" version="1" visible="&#102;alse"/>
<node id="2" lat="1.0" lon="2.0" version="1" visible="False"/>
<node id="3" lat="1.0" lon="2.0" version="1" visible="false"/>
</create></osmChange>"#,
    )
    .unwrap();
    let re_emitted = dir.path().join("re.osc.gz");
    merge_verdict(&input, &re_emitted).unwrap();
    let visible = |path: &Path| -> Vec<Option<bool>> {
        let overlay = pbfhogg::osc::parse_osc_file(path).unwrap();
        (1..=3)
            .map(|id| overlay.get_node(id).unwrap().metadata().unwrap().visible)
            .collect()
    };
    let expected = vec![Some(false), Some(true), Some(false)];
    assert_eq!(visible(&input), expected, "applied directly");
    assert_eq!(
        visible(&re_emitted),
        expected,
        "applied after merge-changes"
    );
}

/// An empty `visible` is the attribute absent on both routes: applied
/// directly it used to claim `visible` true, while merge-changes writes it as
/// absent, so the re-emitted change claimed nothing. An element whose only
/// metadata it is has no metadata at all on either route. A duplicate is
/// still refused.
#[test]
fn an_empty_visible_is_absent_applied_directly_and_after_re_emission() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osc");
    std::fs::write(
        &input,
        r#"<osmChange version="0.6"><create>
<node id="1" lat="1.0" lon="2.0" visible=""/>
<node id="2" lat="1.0" lon="2.0" version="1" visible=""/>
<node id="3" lat="1.0" lon="2.0" uid="42" visible=""/>
</create></osmChange>"#,
    )
    .unwrap();
    let re_emitted = dir.path().join("re.osc.gz");
    merge_verdict(&input, &re_emitted).unwrap();
    // Version, uid and visible claims, absent where the element has none.
    type Claims = Option<(Option<i32>, Option<i32>, Option<bool>)>;
    let claims = |path: &Path| -> Vec<Claims> {
        let overlay = pbfhogg::osc::parse_osc_file(path).unwrap();
        (1..=3)
            .map(|id| {
                overlay
                    .get_node(id)
                    .unwrap()
                    .metadata()
                    .map(|m| (m.version, m.uid, m.visible))
            })
            .collect()
    };
    let expected = vec![
        None,
        Some((Some(1), None, None)),
        Some((None, Some(42), None)),
    ];
    assert_eq!(claims(&input), expected, "applied directly");
    assert_eq!(claims(&re_emitted), expected, "applied after merge-changes");

    let duplicate = dir.path().join("dup.osc");
    std::fs::write(
        &duplicate,
        r#"<osmChange version="0.6"><create>
<node id="1" lat="1.0" lon="2.0" visible="" visible="false"/>
</create></osmChange>"#,
    )
    .unwrap();
    let err = pbfhogg::osc::parse_osc_file(&duplicate)
        .err()
        .expect("a duplicated visible attribute must still be refused");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidData { .. })
            && err.report().contains("duplicated attribute"),
        "{}",
        err.report()
    );
}

/// An exactly empty `user`, `uid`, `changeset` or `timestamp` is present,
/// and each re-emitter writes it, so applying the re-emitted change reads
/// what applying the original reads. The re-emitters used to write an empty
/// attribute as absent: a blank-user claim became no user, and a change apply
/// refuses for its `uid=""` (a delete, say) applied cleanly once re-emitted.
#[test]
fn explicit_empty_metadata_survives_re_emission() {
    let dir = crate::common::test_scratch();
    let tag = r#"<tag k="highway" v="primary"/>"#;
    let user_input = dir.path().join("user.osc");
    std::fs::write(
        &user_input,
        format!(
            r#"<osmChange version="0.6"><create>
<node id="1" lat="1.0" lon="2.0" version="1" uid="7" user="">{tag}</node>
<node id="2" lat="1.0" lon="2.0" version="1" uid="7">{tag}</node>
</create></osmChange>"#
        ),
    )
    .unwrap();
    let users = |path: &Path| -> Vec<Option<String>> {
        let overlay = pbfhogg::osc::parse_osc_file(path).unwrap();
        (1..=2)
            .map(|id| {
                let node = overlay.get_node(id).unwrap();
                node.metadata().unwrap().user.map(str::to_owned)
            })
            .collect()
    };
    let expected = vec![Some(String::new()), None];
    assert_eq!(users(&user_input), expected, "applied directly");
    let out = |n: &str| -> PathBuf { dir.path().join(format!("re-{n}.osc.gz")) };
    type ReEmit<'a> = &'a dyn Fn(&Path, &Path) -> Verdict;
    let re_emitters: [(&str, ReEmit<'_>); 3] = [
        ("merge-changes streaming", &merge_verdict),
        ("merge-changes simplify", &simplify_verdict),
        ("tags-filter osc", &tags_filter_verdict),
    ];
    for (name, run) in re_emitters {
        let re = out(&format!("user-{}", name.len()));
        run(&user_input, &re).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(users(&re), expected, "applied after {name}");
    }

    for field in ["uid", "changeset", "timestamp"] {
        let input = dir.path().join(format!("{field}.osc"));
        std::fs::write(
            &input,
            format!(
                r#"<osmChange version="0.6"><delete>
<way id="1" version="7" {field}=""/>
</delete></osmChange>"#
            ),
        )
        .unwrap();
        let needle = format!("'{field}'");
        let direct = overlay_verdict(&input).expect_err("apply refuses it directly");
        assert!(direct.contains(&needle), "{field}: {direct}");
        for (name, run) in re_emitters {
            let re = out(&format!("{field}-{}", name.len()));
            run(&input, &re).unwrap_or_else(|e| panic!("{field}: {name}: {e}"));
            let after = overlay_verdict(&re)
                .expect_err("apply refuses it after re-emission as it does directly");
            assert!(after.contains(&needle), "{field} after {name}: {after}");
        }
    }
}

/// A typed attribute is read after XML attribute-value normalization, as
/// every XML reader (libosmium's expat included) hands it over: a character
/// reference in an ID, a ref, a coordinate or a numeric or timestamp
/// metadata value names the digit it spells. These were parsed from the raw
/// text and refused. An unresolvable reference is malformed XML.
#[test]
fn typed_attributes_read_character_references() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osc");
    std::fs::write(
        &input,
        r#"<osmChange version="0.6"><create>
<node id="&#49;" lat="&#49;.5" lon="&#x32;" version="&#51;" changeset="&#52;" uid="&#53;" timestamp="&#50;026-01-02T03:04:05Z"><tag k="highway" v="primary"/></node>
<node id="2" lat="1.0" lon="2.0" version="1"/>
<way id="&#55;" version="1"><nd ref="&#49;"/><nd ref="&#50;"/><tag k="highway" v="primary"/></way>
<relation id="&#56;" version="1"><member type="way" ref="&#55;" role=""/></relation>
</create></osmChange>"#,
    )
    .unwrap();
    assert_all_accept(dir.path(), &input, "character references in typed values");
    let overlay = pbfhogg::osc::parse_osc_file(&input).unwrap();
    let node = overlay.get_node(1).expect("id=&#49; reads as node 1");
    assert_eq!(
        (node.decimicro_lat(), node.decimicro_lon()),
        (15_000_000, 20_000_000)
    );
    let meta = node.metadata().unwrap();
    assert_eq!(
        (meta.version, meta.changeset, meta.uid, meta.timestamp),
        (Some(3), Some(4), Some(5), Some(1_767_323_045))
    );
    let way = overlay.get_way(7).expect("id=&#55; reads as way 7");
    assert_eq!(way.refs().collect::<Vec<_>>(), vec![1, 2]);

    let bogus = dir.path().join("bogus.osc");
    std::fs::write(
        &bogus,
        r#"<osmChange version="0.6"><create>
<node id="1" lat="1.0" lon="2.0" version="&bogus;"/>
</create></osmChange>"#,
    )
    .unwrap();
    assert_all_refuse(
        dir.path(),
        &bogus,
        "malformed OSC XML",
        "unresolvable reference",
    );
}

/// The re-emitters carry `timestamp`, `changeset`, `uid` and `visible` as
/// their decoded text. A referenced newline, carriage return or tab is a
/// real character in it, and was written back literally, so the next reader
/// normalized it to a space and the value changed. Each must read back as it
/// was decoded, as `user` already did.
#[test]
fn referenced_whitespace_in_metadata_survives_re_emission() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osc");
    std::fs::write(
        &input,
        r#"<osmChange version="0.6"><modify>
<node id="1" lat="1.0" lon="2.0" version="1" timestamp="a&#10;b" changeset="c&#13;d" uid="e&#9;f" user="g&#10;h" visible="i&#10;j"><tag k="highway" v="primary"/></node>
</modify></osmChange>"#,
    )
    .unwrap();
    let expected = [
        ("timestamp", "a\nb"),
        ("changeset", "c\rd"),
        ("uid", "e\tf"),
        ("user", "g\nh"),
        ("visible", "i\nj"),
    ];
    let decoded = |xml: &str| -> Vec<(String, String)> {
        let mut reader = quick_xml::Reader::from_str(xml);
        loop {
            match reader.read_event().unwrap() {
                quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e)
                    if e.name().as_ref() == "node" =>
                {
                    return e
                        .attributes()
                        .map(|a| {
                            let a = a.unwrap();
                            let key = a.key.as_ref().to_owned();
                            let value = a
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .unwrap()
                                .into_owned();
                            (key, value)
                        })
                        .filter(|(k, _)| expected.iter().any(|(e, _)| e == k))
                        .collect();
                }
                quick_xml::events::Event::Eof => panic!("no node in {xml}"),
                _ => {}
            }
        }
    };
    let want: Vec<(String, String)> = expected
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let out = |n: &str| -> PathBuf { dir.path().join(format!("re-{n}.osc.gz")) };
    type ReEmit<'a> = &'a dyn Fn(&Path, &Path) -> Verdict;
    let re_emitters: [(&str, ReEmit<'_>); 3] = [
        ("merge-changes streaming", &merge_verdict),
        ("merge-changes simplify", &simplify_verdict),
        ("tags-filter osc", &tags_filter_verdict),
    ];
    for (i, (name, run)) in re_emitters.into_iter().enumerate() {
        let re = out(&i.to_string());
        run(&input, &re).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(decoded(&read_gz(&re)), want, "re-read after {name}");
    }
}

/// The driver tracked one section and one open object, not the hierarchy:
/// a node nested in a way replaced the sink's current element, a section
/// nested anywhere overwrote the action, an unknown wrapper's `<nd>` was
/// routed into the enclosing way, and any root name passed. Each is a
/// silent wrong answer, so every consumer refuses each the same way.
#[test]
fn every_consumer_refuses_a_misplaced_element() {
    let dir = crate::common::test_scratch();
    let wrap = |body: &str| {
        format!("<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">{body}</osmChange>")
    };
    let node = r#"<node id="1" lat="1.0" lon="2.0" version="1"/>"#;
    let cases = [
        (
            "object in object",
            wrap(&format!(
                r#"<create><way id="2" version="1"><nd ref="1"/>{node}</way></create>"#
            )),
        ),
        (
            "section in section",
            wrap(&format!("<modify><create>{node}</create></modify>")),
        ),
        (
            "section in object",
            wrap(
                r#"<modify><node id="1" lat="1.0" lon="2.0" version="1"><delete/></node></modify>"#,
            ),
        ),
        (
            "unknown in section",
            wrap(&format!("<create><note/>{node}</create>")),
        ),
        (
            "unknown in object",
            wrap(r#"<create><way id="2" version="1"><ext><nd ref="1"/></ext></way></create>"#),
        ),
        (
            "nd in node",
            wrap(
                r#"<create><node id="1" lat="1.0" lon="2.0" version="1"><nd ref="3"/></node></create>"#,
            ),
        ),
        (
            "child of leaf",
            wrap(
                r#"<create><way id="2" version="1"><tag k="a" v="b"><nd ref="1"/></tag></way></create>"#,
            ),
        ),
        (
            "child of root-level unknown",
            wrap(&format!("<ext><create>{node}</create></ext>")),
        ),
        ("nested root", wrap("<osmChange/>")),
        (
            "wrong root",
            format!(
                "<?xml version=\"1.0\"?>\n<osm version=\"0.6\"><create>{node}</create><osmChange/></osm>"
            ),
        ),
        ("element after root", format!("{}<create/>", wrap(""))),
    ];
    for (case, xml) in cases {
        let input = dir.path().join("misplaced.osc");
        std::fs::write(&input, xml).unwrap();
        assert_all_refuse(dir.path(), &input, "is not allowed", case);
    }
}

/// What the hierarchy still admits: libosmium's `bbox` / `bounds` in ways
/// and relations, an unrecognised leaf under the root, self-closing
/// sections, and an empty document.
#[test]
fn every_consumer_admits_the_tolerated_hierarchy() {
    let dir = crate::common::test_scratch();
    let xml = r#"<?xml version="1.0"?>
<osmChange version="0.6">
  <bounds minlat="0" minlon="0" maxlat="1" maxlon="1"/>
  <note>text</note>
  <create/>
  <create>
    <node id="1" lat="1.0" lon="2.0" version="1"/>
    <way id="2" version="1"><bbox/><nd ref="1"/><tag k="a" v="b"></tag></way>
  </create>
</osmChange>"#;
    let input = dir.path().join("tolerated.osc");
    std::fs::write(&input, xml).unwrap();
    assert_all_accept(dir.path(), &input, "tolerated");

    let empty = dir.path().join("empty.osc");
    std::fs::write(&empty, "<osmChange version=\"0.6\"/>").unwrap();
    assert_all_accept(dir.path(), &empty, "empty");
}

/// A complete gzip member with no closing `</osmChange>` is a truncated
/// download, and treating it as a whole document silently drops every
/// change after the cut while reporting success. Two of the three
/// copies had no truncation check at all.
#[test]
fn every_consumer_refuses_a_truncated_osc() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("cut.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <node id=\"1\" lat=\"1.0\" lon=\"2.0\" version=\"1\"/>\n  </create>\n",
    );
    assert_all_refuse(dir.path(), &input, "closing </osmChange>", "truncated");
}

/// XML 1.0's `Char` production holds for the whole document, as
/// libosmium's Expat holds it: a forbidden scalar, literal or referenced,
/// is refused by every route wherever it sits - in an attribute a sink
/// reads, one nothing reads, text, a comment, or a change the tags-filter
/// predicate or simplify would discard. Reference-looking text that is not
/// a reference stays legal.
#[test]
fn every_consumer_refuses_a_character_xml_forbids() {
    let dir = crate::common::test_scratch();
    let doc = chars_doc;
    let dropped = chars_dropped;
    let refused = [
        (
            "referenced U+0001 in a tag",
            doc("", &dropped("&#1;"), ""),
            "U+0001",
        ),
        (
            "referenced U+FFFE in a tag",
            doc("", &dropped("&#xFFFE;"), ""),
            "U+FFFE",
        ),
        (
            "literal U+0001 in a tag",
            doc("", &dropped("a\u{1}b"), ""),
            "U+0001",
        ),
        (
            "literal U+FFFF in a tag",
            doc("", &dropped("\u{FFFF}"), ""),
            "U+FFFF",
        ),
        // Payload offset 16 + 7: the three bytes straddle a word boundary.
        (
            "literal U+FFFF across a word",
            doc("", &dropped("abcdefg\u{FFFF}"), ""),
            "U+FFFF",
        ),
        (
            "a change simplify supersedes",
            doc(
                "",
                &format!(
                    "{}<node id=\"2\" lat=\"1.0\" lon=\"2.0\" version=\"2\"/>",
                    dropped("&#1;")
                ),
                "",
            ),
            "U+0001",
        ),
        (
            "uppercase X reference",
            doc("", &dropped("&#X41;"), ""),
            "malformed character reference",
        ),
        (
            "root attribute",
            doc(r#" generator="&#1;""#, "", ""),
            "U+0001",
        ),
        (
            "unread object attribute",
            doc("", r#"<node id="3" lat="1" lon="2" x="&#x1F;"/>"#, ""),
            "U+001F",
        ),
        ("text reference", doc("", "", "<note>&#2;</note>"), "U+0002"),
        (
            "literal in a comment",
            doc("", "", "<!-- \u{7} -->"),
            "U+0007",
        ),
        (
            "overflowing reference",
            doc("", &dropped("&#99999999999;"), ""),
            "exceeds U+10FFFF",
        ),
        (
            "malformed reference",
            doc("", &dropped("&#xZZ;"), ""),
            "malformed character reference",
        ),
        (
            "internal DTD subset",
            format!(
                "<!DOCTYPE osmChange [<!ATTLIST osmChange x CDATA \"&#1;\">]>{}",
                doc("", "", "")
            ),
            "internal subset",
        ),
    ];
    for (case, xml, needle) in refused {
        let input = dir.path().join("chars.osc.gz");
        write_gz(&input, &xml);
        assert_all_refuse(dir.path(), &input, needle, case);
    }
}

/// A document holding one kept change (so tags-filter keeps something),
/// optional root attributes, extra root-level content, and `body` in the
/// same `<create>`.
fn chars_doc(root_attr: &str, body: &str, extra: &str) -> String {
    let kept =
        r#"<node id="1" lat="1.0" lon="2.0" version="1"><tag k="highway" v="primary"/></node>"#;
    format!(
        "<osmChange version=\"0.6\"{root_attr}>{extra}\
         <create>{kept}{body}</create></osmChange>"
    )
}

/// A change the tags-filter predicate drops, carrying `v` as a tag value.
fn chars_dropped(v: &str) -> String {
    format!(r#"<node id="2" lat="1.0" lon="2.0" version="1"><tag k="name" v="{v}"/></node>"#)
}

/// The counterpart: what only looks like a forbidden character, and the
/// legal neighbours of the forbidden ranges, pass every route.
#[test]
fn every_consumer_admits_what_xml_allows() {
    let dir = crate::common::test_scratch();
    let doc = chars_doc;
    let dropped = chars_dropped;
    let accepted = [
        ("escaped reference text", doc("", &dropped("&amp;#1;"), "")),
        (
            "legal neighbours",
            doc(
                "",
                &dropped("&#9;&#xFFFD;&#x10000;&#x10FFFF;\u{FEFF}\u{85}\u{FF01}"),
                "",
            ),
        ),
        (
            "references in a comment and CDATA",
            doc("", "", "<!-- &#1; --><note><![CDATA[&#1;]]></note>"),
        ),
        (
            "external DTD identifier",
            format!(
                "<!DOCTYPE osmChange SYSTEM \"https://[::1]/osm.dtd\">{}",
                doc("", "", "")
            ),
        ),
    ];
    for (case, xml) in accepted {
        let input = dir.path().join("chars-ok.osc.gz");
        write_gz(&input, &xml);
        assert_all_accept(dir.path(), &input, case);
    }
}

/// The lexical rules quick-xml leaves unchecked and Expat enforces, held by
/// every route wherever they sit: references to undeclared entities, a bare
/// `&` or a literal `<` in any attribute, attributes run together or with a
/// name that is not a `Name`, a DOCTYPE out of place or malformed, a
/// declaration that is not first, content outside the root, `--` in a
/// comment, `]]>` in text and a processing instruction targeting `xml`.
#[test]
fn every_consumer_refuses_what_xml_lexically_forbids() {
    let dir = crate::common::test_scratch();
    let doc = chars_doc;
    let dropped = chars_dropped;
    let tag_on_dropped =
        |tag: &str| format!(r#"<node id="2" lat="1.0" lon="2.0" version="1">{tag}</node>"#);
    let refused = [
        (
            "undeclared entity in an unread root attribute",
            doc(r#" x="&x;""#, "", ""),
            "undeclared entity &x;",
        ),
        (
            "undeclared entity in root text",
            doc("", "", "&x;"),
            "undeclared entity &x;",
        ),
        (
            "undeclared entity in a tag value",
            doc("", &dropped("&nbsp;"), ""),
            "undeclared entity &nbsp;",
        ),
        (
            "predefined name in the wrong case",
            doc("", &dropped("&AMP;"), ""),
            "undeclared entity &AMP;",
        ),
        (
            "bare ampersand in an unread attribute",
            doc("", r#"<node id="3" lat="1" lon="2" x="a & b"/>"#, ""),
            "begins no reference",
        ),
        (
            "literal < in an unread attribute",
            doc(r#" x="<""#, "", ""),
            "literal '<'",
        ),
        (
            "attributes run together on a tag",
            doc("", &tag_on_dropped(r#"<tag k="a"v="b"/>"#), ""),
            "malformed attribute on <tag>",
        ),
        (
            "attributes run together on a node",
            doc("", r#"<node id="3"lat="1" lon="2"/>"#, ""),
            "malformed attribute on <node>",
        ),
        (
            "malformed attribute before the way ID",
            doc("", r#"<way broken=unquoted id="3"/>"#, ""),
            "malformed attribute on <way>",
        ),
        (
            "malformed attribute after the relation ID",
            doc("", r#"<relation id="3" broken=unquoted/>"#, ""),
            "malformed attribute on <relation>",
        ),
        (
            "attributes run together on an nd",
            doc(
                "",
                r#"<way id="3" version="1"><nd ref="1"x="2"/></way>"#,
                "",
            ),
            "malformed attribute on <nd>",
        ),
        (
            "attribute name that is not a Name",
            doc("", &tag_on_dropped(r#"<tag k="a" v="b" 1x="c"/>"#), ""),
            "malformed attribute on <tag>",
        ),
        (
            "unread root attribute name that is not a Name",
            doc(r#" a,b="c""#, "", ""),
            "malformed attribute on <osmChange>",
        ),
        (
            "unrecognised root element name that is not a Name",
            doc("", "", "<1bad/>"),
            "not an XML element name",
        ),
    ];
    for (case, xml, needle) in refused {
        let input = dir.path().join("lexical.osc.gz");
        write_gz(&input, &xml);
        assert_all_refuse(dir.path(), &input, needle, case);
    }
}

/// The document-level half of the lexical refusals: DOCTYPE, declaration,
/// content outside the root, comments, character data and processing
/// instructions.
#[test]
fn every_consumer_refuses_a_root_version_other_than_0_6() {
    let dir = crate::common::test_scratch();
    let body = r#"<create><node id="1" lat="1.0" lon="2.0" version="1"><tag k="highway" v="primary"/></node></create>"#;
    let refused = [
        ("no version", "<osmChange>", "missing attribute 'version'"),
        (
            "empty version",
            "<osmChange version=\"\">",
            "unsupported <osmChange> version ''",
        ),
        (
            "other version",
            "<osmChange version=\"0.7\">",
            "unsupported <osmChange> version '0.7'",
        ),
    ];
    for (case, root, needle) in refused {
        let input = dir.path().join("version.osc.gz");
        write_gz(&input, &format!("{root}{body}</osmChange>"));
        assert_all_refuse(dir.path(), &input, needle, case);
    }
    // A character reference reads as the character it names.
    let input = dir.path().join("version.osc.gz");
    write_gz(
        &input,
        &format!("<osmChange generator=\"x\" version=\"0&#46;6\">{body}</osmChange>"),
    );
    assert_all_accept(dir.path(), &input, "version by reference");
}

#[test]
fn every_consumer_refuses_what_xml_forbids_around_the_root() {
    let dir = crate::common::test_scratch();
    let doc = chars_doc;
    let refused = [
        (
            "DOCTYPE after the root",
            format!("{}<!DOCTYPE osmChange>", doc("", "", "")),
            "DOCTYPE after the root",
        ),
        (
            "second DOCTYPE",
            format!(
                "<!DOCTYPE osmChange><!DOCTYPE osmChange>{}",
                doc("", "", "")
            ),
            "second DOCTYPE",
        ),
        (
            "DOCTYPE with no system literal",
            format!("<!DOCTYPE osmChange SYSTEM>{}", doc("", "", "")),
            "malformed DOCTYPE",
        ),
        (
            "DOCTYPE with a bad public identifier",
            format!(
                "<!DOCTYPE osmChange PUBLIC \"a{{b\" \"x\">{}",
                doc("", "", "")
            ),
            "malformed DOCTYPE",
        ),
        (
            "lowercase doctype keyword",
            format!("<!doctype osmChange>{}", doc("", "", "")),
            "spelled '<!DOCTYPE'",
        ),
        (
            "declaration after a comment",
            format!("<!-- c --><?xml version=\"1.0\"?>{}", doc("", "", "")),
            "not at the very start",
        ),
        (
            "declaration after whitespace",
            format!(" <?xml version=\"1.0\"?>{}", doc("", "", "")),
            "not at the very start",
        ),
        (
            "text before the root",
            format!("junk{}", doc("", "", "")),
            "text outside the <osmChange> root",
        ),
        (
            "text after the root",
            format!("{}junk", doc("", "", "")),
            "text outside the <osmChange> root",
        ),
        (
            "CDATA after the root",
            format!("{}<![CDATA[]]>", doc("", "", "")),
            "CDATA outside",
        ),
        (
            "reference after the root",
            format!("{} &#32;", doc("", "", "")),
            "reference outside",
        ),
        (
            "double hyphen in a comment",
            doc("", "", "<!-- a -- b -->"),
            "malformed OSC XML",
        ),
        ("]]> in text", doc("", "", "<note>a]]>b</note>"), "']]>'"),
        (
            "processing instruction targeting xml",
            doc("", "", "<?XML x?>"),
            "processing instruction",
        ),
    ];
    for (case, xml, needle) in refused {
        let input = dir.path().join("lexical.osc.gz");
        write_gz(&input, &xml);
        assert_all_refuse(dir.path(), &input, needle, case);
    }
}

/// The XML declaration's body, held to XML 1.0's `XMLDecl` as Expat holds
/// it, except that every encoding label but UTF-8 is refused: input is read
/// as UTF-8 only (DEVIATIONS.md).
#[test]
fn every_consumer_refuses_a_malformed_xml_declaration() {
    let dir = crate::common::test_scratch();
    let doc = chars_doc;
    let refused = [
        (
            "declaration with no pseudo-attributes",
            format!("<?xml?>{}", doc("", "", "")),
            "does not begin with 'version'",
        ),
        (
            "declaration without a version",
            format!("<?xml encoding=\"UTF-8\"?>{}", doc("", "", "")),
            "does not begin with 'version'",
        ),
        (
            "declaration with misordered pseudo-attributes",
            format!(
                "<?xml version=\"1.0\" standalone=\"yes\" encoding=\"UTF-8\"?>{}",
                doc("", "", "")
            ),
            "in that order",
        ),
        (
            "declaration with an unknown pseudo-attribute",
            format!("<?xml version=\"1.0\" foo=\"1\"?>{}", doc("", "", "")),
            "in that order",
        ),
        (
            "declaration with standalone maybe",
            format!(
                "<?xml version=\"1.0\" standalone=\"maybe\"?>{}",
                doc("", "", "")
            ),
            "standalone value",
        ),
        (
            "declaration with version 2.0",
            format!("<?xml version=\"2.0\"?>{}", doc("", "", "")),
            "'1.' followed by digits",
        ),
        (
            "declaration with no space between pseudo-attributes",
            format!(
                "<?xml version=\"1.0\"encoding=\"UTF-8\"?>{}",
                doc("", "", "")
            ),
            "lacks whitespace",
        ),
        (
            "declaration naming Latin-1",
            format!(
                "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>{}",
                doc("", "", "")
            ),
            "other than UTF-8",
        ),
        (
            "declaration naming US-ASCII",
            format!(
                "<?xml version=\"1.0\" encoding=\"US-ASCII\"?>{}",
                doc("", "", "")
            ),
            "other than UTF-8",
        ),
    ];
    for (case, xml, needle) in refused {
        let input = dir.path().join("declaration.osc.gz");
        write_gz(&input, &xml);
        assert_all_refuse(dir.path(), &input, needle, case);
    }
}

/// The counterpart: the legal spellings next to each lexical refusal.
#[test]
fn every_consumer_admits_what_xml_lexically_allows() {
    let dir = crate::common::test_scratch();
    let doc = chars_doc;
    let dropped = chars_dropped;
    let accepted = [
        (
            "the five predefined entities",
            doc(
                r#" x="&lt;&gt;&amp;&apos;&quot;""#,
                &dropped("&amp;x;&lt;"),
                "<note>&amp;&lt;]]&gt;</note>",
            ),
        ),
        (
            "a literal > and the other quote in values",
            doc(r#" x="a>b'c""#, &dropped("'>"), ""),
        ),
        (
            "attributes separated by tab and newline",
            doc(" x=\"1\"\ty=\"2\"\nz=\"3\"", "", ""),
        ),
        (
            "names with colon, hyphen, dot and non-ASCII",
            doc(r#" xmlns:o="u" a-b.c="1" æ="2""#, "", "<o:note/>"),
        ),
        (
            "declaration first after a BOM",
            format!("\u{FEFF}<?xml version=\"1.0\"?>{}", doc("", "", "")),
        ),
        (
            "full declaration with single quotes, spaces around = and a trailing space",
            format!(
                "<?xml version = '1.1'\tencoding='utf-8' standalone=\"no\" ?>{}",
                doc("", "", "")
            ),
        ),
        (
            "public identifier and whitespace around the DOCTYPE",
            format!(
                "<?xml version=\"1.0\"?>\n<!DOCTYPE osmChange PUBLIC \"-//OSM//x 'q'\" 'https://e/[x]' >\n{}\n",
                doc("", "", "")
            ),
        ),
        (
            "DOCTYPE naming another root",
            format!("<!DOCTYPE other>{}", doc("", "", "")),
        ),
        (
            "comments and processing instructions around the root",
            format!(
                "<!-- a - b --><?pi data & <?>{}<?xml-stylesheet x?><!-- c -->",
                doc("", "", "")
            ),
        ),
    ];
    for (case, xml) in accepted {
        let input = dir.path().join("lexical-ok.osc.gz");
        write_gz(&input, &xml);
        assert_all_accept(dir.path(), &input, case);
    }
}

/// A created or modified node without usable coordinates. Two copies
/// did `unwrap_or(0.0)` followed by a saturating `as i32`, which puts
/// the node at 0/0 - the Gulf of Guinea, a real place - and clamps
/// `lat="1e30"` to the pole. Absent, empty, unparsable, NaN,
/// unrepresentable and out-of-range are one rule now, in one function.
#[test]
fn every_consumer_refuses_an_unusable_coordinate() {
    let dir = crate::common::test_scratch();
    for (case, attrs) in [
        ("absent", r#"id="1" version="1""#),
        ("empty", r#"id="1" lat="" lon="2.0" version="1""#),
        ("unparsable", r#"id="1" lat="abc" lon="2.0" version="1""#),
        ("nan", r#"id="1" lat="NaN" lon="2.0" version="1""#),
        (
            "unrepresentable",
            r#"id="1" lat="1e30" lon="2.0" version="1""#,
        ),
        ("out of range", r#"id="1" lat="91.0" lon="2.0" version="1""#),
    ] {
        let input = dir.path().join("coord.osc.gz");
        write_gz(
            &input,
            &format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
                 <node {attrs}/>\n  </create>\n</osmChange>"
            ),
        );
        assert_all_refuse(dir.path(), &input, "OSC node 1", case);
    }

    // The counterpart, so the rule is not "refuse every node": a delete
    // carries no coordinates by design, and the extremes of the valid
    // range are valid.
    let input = dir.path().join("ok.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <node id=\"1\" lat=\"-90.0\" lon=\"180.0\" version=\"1\"/>\n  </create>\n  \
         <delete>\n    <node id=\"2\" version=\"1\"/>\n  </delete>\n</osmChange>",
    );
    assert_all_accept(dir.path(), &input, "valid extremes and a bare delete");
}

/// A created or modified node that says `visible="false"` is the object's
/// deleted state: apply-changes records it as a delete and needs no
/// coordinates on it, and OSM's deleted versions carry none. The
/// re-emitters used to require coordinates on it, so such a change applied
/// directly but was refused once routed through merge-changes or OSC
/// tags-filter. They now hold it to the delete-section rule (both or
/// neither) and keep its section and `visible`. `False` is visible on every
/// route and still needs coordinates. The public overlay (`parse_osc_file`,
/// not apply-changes, which records the hidden upsert as a delete) stages a
/// hidden upsert with its location, so it alone still requires one. The
/// apply-changes round trip is held in the CLI time-filter test.
#[test]
fn re_emitters_accept_a_hidden_node_without_coordinates() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("hidden.osc");
    std::fs::write(
        &input,
        r#"<osmChange version="0.6"><create>
<node id="1" version="1" visible="false"><tag k="highway" v="primary"/></node>
</create><modify>
<node id="2" version="3" visible="&#102;alse"/>
</modify></osmChange>"#,
    )
    .unwrap();
    let out = |n: &str| dir.path().join(format!("hidden-{n}.osc.gz"));
    merge_verdict(&input, &out("m")).unwrap();
    simplify_verdict(&input, &out("s")).unwrap();
    tags_filter_verdict(&input, &out("t")).unwrap();
    for n in ["m", "s", "t"] {
        let xml = read_gz(&out(n));
        assert!(
            !xml.contains("lat=") && !xml.contains("lon="),
            "{n}: invented a location: {xml}"
        );
        assert!(
            !xml.contains("<delete>"),
            "{n}: moved a record to delete: {xml}"
        );
        if n == "t" {
            assert!(
                !xml.contains(r#"id="2""#),
                "t: kept the untagged node: {xml}"
            );
        }
        let create = xml.find("<create>").unwrap();
        let one = xml
            .find(r#"<node id="1" version="1" visible="false""#)
            .unwrap();
        assert!(create < one, "{n}: node 1 left create: {xml}");
        // tags-filter drops the untagged node 2 by its predicate.
        if n != "t" {
            let modify = xml.find("<modify>").unwrap();
            let two = xml
                .find(r#"<node id="2" version="3" visible="false""#)
                .unwrap();
            assert!(
                one < modify && modify < two,
                "{n}: node 2 left modify: {xml}"
            );
        }
    }
    // The public overlay stages the hidden upsert, location included.
    assert!(overlay_verdict(&input).unwrap_err().contains("OSC node 1"));

    for (case, attrs) in [
        ("capitalised False", r#"id="1" version="1" visible="False""#),
        (
            "half a location",
            r#"id="1" lat="1.0" version="1" visible="false""#,
        ),
        (
            "bad location",
            r#"id="1" lat="abc" lon="2.0" version="1" visible="false""#,
        ),
    ] {
        let input = dir.path().join("refused.osc");
        std::fs::write(
            &input,
            format!("<osmChange version=\"0.6\"><create><node {attrs}/></create></osmChange>"),
        )
        .unwrap();
        assert_all_refuse(dir.path(), &input, "node 1", case);
    }
}

/// A relation member whose `type` is not node, way or relation. The
/// overlay's writer refused to emit such a member, but two sinks
/// accepted it at parse time and one writer mapped it to "node" - which
/// produces a well-formed OSC pointing at a completely different object.
/// Refused at parse now, in the one shared member parser, so no sink can
/// inherit half the rule.
#[test]
fn every_consumer_refuses_an_exotic_member_type() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("member.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <relation id=\"1\" version=\"1\">\n      \
         <member type=\"changeset\" ref=\"5\" role=\"\"/>\n    </relation>\n  \
         </create>\n</osmChange>",
    );
    assert_all_refuse(dir.path(), &input, "member type", "exotic member type");

    // The counterpart: the three legal types all survive everywhere.
    let input = dir.path().join("member-ok.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <relation id=\"1\" version=\"1\">\n      \
         <member type=\"node\" ref=\"5\" role=\"a\"/>\n      \
         <member type=\"way\" ref=\"6\" role=\"b\"/>\n      \
         <member type=\"relation\" ref=\"7\" role=\"c\"/>\n    </relation>\n  \
         </create>\n</osmChange>",
    );
    assert_all_accept(dir.path(), &input, "the three legal member types");
}

/// A member role whose text cannot be read. The apply-changes overlay
/// used to write it as an empty role while the owned sinks refused it,
/// so one file was silently altered by one command and refused by the
/// others. Every sink refuses it in a create and in a modify, and the
/// counterpart keeps a missing and an explicitly empty role valid, so
/// the rule cannot pass by making roles mandatory. The unreadable role is
/// an undeclared entity, which the shared driver now refuses before any
/// sink reads the role.
#[test]
fn every_consumer_refuses_a_malformed_member_role() {
    let dir = crate::common::test_scratch();
    for section in ["create", "modify"] {
        let input = dir.path().join("role.osc.gz");
        write_gz(
            &input,
            &format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <{section}>\n    \
                 <relation id=\"1\" version=\"1\">\n      \
                 <member type=\"node\" ref=\"5\" role=\"&bogus;\"/>\n    </relation>\n  \
                 </{section}>\n</osmChange>"
            ),
        );
        assert_all_refuse(dir.path(), &input, "undeclared entity &bogus;", section);
    }

    let input = dir.path().join("role-ok.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <relation id=\"1\" version=\"1\">\n      \
         <member type=\"node\" ref=\"5\"/>\n      \
         <member type=\"way\" ref=\"6\" role=\"\"/>\n    </relation>\n  \
         </create>\n</osmChange>",
    );
    assert_all_accept(dir.path(), &input, "missing and empty roles");
}

/// quick-xml checks attributes lazily, one per step of the iterator, so a
/// reader that stopped at the attribute it wanted used to accept a
/// malformed or duplicated one after it, and the re-emitters then dropped
/// the tail. Every admitted start tag is now walked to its end, whether a
/// sink reads it (`tag`, `nd`, `member`, in live and deleted objects) or
/// not (the root, a section, `<bbox>` inside a way, an unrecognised
/// root-level element), as libosmium's Expat checks every start tag.
#[test]
fn every_consumer_refuses_a_malformed_trailing_attribute() {
    let dir = crate::common::test_scratch();
    let children: [(&str, &str); 6] = [
        (
            "<relation id=\"1\" version=\"2\">\
             <member type=\"node\" ref=\"1\" role=\"outer\" role=broken/></relation>",
            "member",
        ),
        (
            "<relation id=\"1\" version=\"2\">\
             <member type=\"node\" ref=\"1\" ref=\"2\"/></relation>",
            "member",
        ),
        (
            "<way id=\"1\" version=\"2\"><nd ref=\"1\" broken/></way>",
            "nd",
        ),
        (
            "<node id=\"1\" version=\"2\" lat=\"1\" lon=\"1\">\
             <tag k=\"a\" v=\"b\" v=\"c\"/></node>",
            "tag",
        ),
        (
            "<node id=\"1\" version=\"2\" lat=\"1\" lon=\"1\">\
             <tag k=\"a\" v=\"b\" x=y/></node>",
            "tag",
        ),
        (
            "<way id=\"1\" version=\"2\"><nd ref=\"1\"/><bbox minlat=0/></way>",
            "bbox",
        ),
    ];
    for section in ["create", "delete"] {
        for (object, element) in children {
            let input = dir.path().join("trailing.osc.gz");
            write_gz(
                &input,
                &format!(
                    "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <{section}>\n    \
                     {object}\n  </{section}>\n</osmChange>"
                ),
            );
            let needle = format!("malformed attribute on <{element}>");
            assert_all_refuse(dir.path(), &input, &needle, &format!("{section} {object}"));
        }
    }
    let unread: [(&str, &str); 3] = [
        (
            "<osmChange version=\"0.6\" broken>\n  <create/>\n</osmChange>",
            "osmChange",
        ),
        (
            "<osmChange version=\"0.6\">\n  <create x=\"1\" x=\"2\"/>\n</osmChange>",
            "create",
        ),
        (
            "<osmChange version=\"0.6\">\n  <bounds minlat=0/>\n</osmChange>",
            "bounds",
        ),
    ];
    for (doc, element) in unread {
        let input = dir.path().join("unread.osc.gz");
        write_gz(&input, &format!("<?xml version=\"1.0\"?>\n{doc}"));
        let needle = format!("malformed attribute on <{element}>");
        assert_all_refuse(dir.path(), &input, &needle, doc);
    }
}

/// Each sink used to decide on its own which children of an object in
/// `<delete>` to parse: the overlay skipped tags and members but parsed
/// `nd`, tags-filter skipped only tags, merge-changes parsed everything. So
/// a malformed child of a deleted object was refused by some commands and
/// accepted by others. Every child is now interpreted with the parsers live
/// children get, whether the sink keeps it (merge-changes, tags-filter) or
/// drops it (apply-changes' overlay), so every consumer refuses each the
/// same way. libosmium refuses the member cases too, but reads a `tag`
/// without `k` or `v` as empty and an `nd` without `ref` as reference 0;
/// pbfhogg refuses those (DEVIATIONS.md).
#[test]
fn every_consumer_refuses_a_malformed_child_of_a_deleted_object() {
    let dir = crate::common::test_scratch();
    let cases: [(&str, &str, &str); 4] = [
        (
            "tag without k",
            "<node id=\"1\" version=\"2\"><tag v=\"x\"/></node>",
            "missing attribute 'k'",
        ),
        (
            "nd without ref",
            "<way id=\"1\" version=\"2\"><nd/></way>",
            "missing attribute 'ref'",
        ),
        (
            "member with an exotic type",
            "<relation id=\"1\" version=\"2\"><member type=\"changeset\" ref=\"5\"/></relation>",
            "member type",
        ),
        (
            "member without ref",
            "<relation id=\"1\" version=\"2\"><member type=\"node\" role=\"r\"/></relation>",
            "missing attribute 'ref'",
        ),
    ];
    for (case, object, needle) in cases {
        let input = dir.path().join("delete-child.osc.gz");
        write_gz(
            &input,
            &format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <delete>\n    \
                 {object}\n  </delete>\n</osmChange>"
            ),
        );
        assert_all_refuse(dir.path(), &input, needle, case);
    }
}

/// The counterpart: well-formed children of deleted objects are accepted
/// everywhere, and a re-emitted delete keeps the body and location its
/// input gave, as osmium's does (a Geofabrik diff gives every delete the
/// object's last state).
#[test]
fn every_consumer_accepts_and_re_emitters_keep_delete_bodies() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("delete-children.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <delete>\n    \
         <node id=\"1\" version=\"2\" lat=\"55.25\" lon=\"12.5\">\
         <tag k=\"highway\" v=\"primary\"/></node>\n    \
         <node id=\"4\" version=\"2\"/>\n    \
         <way id=\"2\" version=\"3\"><nd ref=\"1\"/><tag k=\"highway\" v=\"primary\"/></way>\n    \
         <relation id=\"3\" version=\"4\">\
         <member type=\"way\" ref=\"2\" role=\"outer\"/></relation>\n  \
         </delete>\n</osmChange>",
    );
    assert_all_accept(dir.path(), &input, "well-formed delete children");

    for name in ["streaming", "simplify"] {
        let out = dir.path().join(format!("delete-children-{name}.osc"));
        let output = crate::common::out_replace(&out);
        let host = crate::common::test_host();
        let parallelism = pbfhogg::Parallelism::from_jobs(1);
        if name == "simplify" {
            let options = pbfhogg::changes::SimplifyChangesOptions {
                parallelism,
                ..pbfhogg::changes::SimplifyChangesOptions::default()
            };
            pbfhogg::changes::simplify_changes(&[&input], output, &options, &host).unwrap();
        } else {
            let options = pbfhogg::changes::MergeChangesOptions { parallelism };
            pbfhogg::changes::merge_changes(&[&input], output, None, &options, &host).unwrap();
        }
        let xml = std::fs::read_to_string(&out).unwrap();
        assert_delete_bodies_kept(&format!("merge-changes {name}"), &xml);
    }

    let out = dir.path().join("delete-children-tags-filter.osc");
    pbfhogg::changes::filter_changes(
        &input,
        crate::common::out_replace(&out),
        &["nothing=matches".parse().unwrap()],
        &pbfhogg::changes::FilterChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        &crate::common::test_host(),
    )
    .unwrap();
    let xml = std::fs::read_to_string(&out).unwrap();
    assert_delete_bodies_kept("tags-filter OSC", &xml);
}

/// The bytes a re-emitted copy of the delete-children document must hold.
fn assert_delete_bodies_kept(what: &str, xml: &str) {
    for needle in [
        r#"<node id="1" lat="55.25" lon="12.5" version="2">"#,
        r#"<tag k="highway" v="primary"/>"#,
        r#"<node id="4" version="2"/>"#,
        r#"<way id="2" version="3">"#,
        r#"<nd ref="1"/>"#,
        r#"<relation id="3" version="4">"#,
        r#"<member type="way" ref="2" role="outer"/>"#,
    ] {
        assert!(xml.contains(needle), "{what} lost {needle}:\n{xml}");
    }
}

/// Metadata leniency is PRESENCE, not version-gating, in every sink: an
/// element carrying `timestamp` but no `version` still has metadata.
/// `merge-changes` used to return `None` for any element without a
/// `version`, discarding timestamp, changeset, uid, user and visible
/// along with it - so the same file kept its metadata under
/// `apply-changes` and lost it under `merge-changes`.
///
/// And a metadata attribute that is present but unparsable is an error
/// everywhere, never a silent zero: `version="abc"` folding into 0 is
/// what would make every later version look like an advance to the
/// version-precedence gate.
#[test]
fn every_consumer_agrees_on_metadata_leniency() {
    let dir = crate::common::test_scratch();

    let input = dir.path().join("meta.osc.gz");
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <node id=\"1\" lat=\"1.0\" lon=\"2.0\" timestamp=\"1970-01-02T00:00:00Z\" \
         changeset=\"7\" uid=\"9\" user=\"m\"><tag k=\"highway\" v=\"primary\"/>\
         </node>\n  </create>\n</osmChange>",
    );
    assert_all_accept(dir.path(), &input, "metadata without a version");

    // The metadata really does survive BOTH re-emit paths, and no sink
    // invents a version the producer never claimed. tags-filter is
    // asserted on its own emitted bytes, not just its exit verdict:
    // "metadata: None on every kept element" was a real bug there, and
    // a verdict-only parity check would have stayed green through it.
    let merge_out = dir.path().join("meta-out.osc");
    pbfhogg::changes::merge_changes(
        &[&input],
        crate::common::out_replace(&merge_out),
        None,
        &pbfhogg::changes::MergeChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        &crate::common::test_host(),
    )
    .unwrap();
    let filter_out = dir.path().join("meta-out-filter.osc.gz");
    pbfhogg::changes::filter_changes(
        &input,
        crate::common::out_replace(&filter_out),
        &["highway=primary".parse().unwrap()],
        &pbfhogg::changes::FilterChangesOptions {
            parallelism: pbfhogg::Parallelism::Auto,
        },
        &crate::common::test_host(),
    )
    .unwrap();
    for (name, xml) in [
        (
            "merge-changes",
            std::fs::read_to_string(&merge_out).unwrap(),
        ),
        ("tags-filter", read_gz(&filter_out)),
    ] {
        assert!(
            xml.contains("timestamp=") && xml.contains("uid=") && xml.contains("user="),
            "{name}: metadata must survive an absent version; output was:\n{xml}"
        );
        assert!(
            !xml.contains("version=\"0\""),
            "{name}: no sink may invent version 0 for an element that claimed none; \
             output was:\n{xml}"
        );
    }

    // `version` is the one metadata attribute every sink interprets -
    // the version-precedence gate compares it - so an unparsable one is
    // an error in all of them. Folding `version="abc"` into 0, as the
    // old parsers did, is what would make every later version look like
    // an advance.
    for attrs in [
        r#"id="1" lat="1.0" lon="2.0" version="abc""#,
        r#"id="1" lat="1.0" lon="2.0" version="""#,
    ] {
        let input = dir.path().join("bad-version.osc.gz");
        write_gz(
            &input,
            &format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
                 <node {attrs}/>\n  </create>\n</osmChange>"
            ),
        );
        assert_all_refuse(dir.path(), &input, "unparsable value", attrs);
    }
}

/// The one metadata divergence that is deliberate, pinned here so it
/// stays deliberate.
///
/// `changeset`, `uid` and `timestamp` are refused when unparsable by the
/// overlay and accepted verbatim by the two re-emit sinks. That is not
/// drift: the overlay decodes them into fixed-width arena fields, so an
/// unparsable value has no representation there except a lie - the
/// absent-versus-zero collapse this hunt spent a round undoing.
/// `merge-changes` and `tags-filter` never interpret those three: the
/// bytes the producer wrote are copied to the bytes we write, so there
/// is nothing to misrepresent, and refusing would mean rejecting a file
/// we can process losslessly.
///
/// `version` is the exception in both directions because it is the only
/// metadata attribute the re-emit sinks *do* interpret - the
/// version-precedence gate compares it - which is why the test above
/// requires unanimity for that one and this one does not.
#[test]
fn only_the_overlay_interprets_changeset_uid_and_timestamp() {
    let dir = crate::common::test_scratch();
    for attrs in [
        r#"id="1" lat="1.0" lon="2.0" version="1" changeset="not-a-number""#,
        r#"id="1" lat="1.0" lon="2.0" version="1" uid="x""#,
        r#"id="1" lat="1.0" lon="2.0" version="1" timestamp="yesterday""#,
    ] {
        let input = dir.path().join("verbatim.osc.gz");
        write_gz(
            &input,
            &format!(
                "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
                 <node {attrs}><tag k=\"highway\" v=\"primary\"/></node>\n  \
                 </create>\n</osmChange>"
            ),
        );
        let err = overlay_verdict(&input).expect_err("the overlay must refuse to store a lie");
        assert!(
            err.contains("unparsable value"),
            "overlay must name the unparsable value; got: {err}"
        );

        let merge_out = dir.path().join("verbatim-out.osc");
        pbfhogg::changes::merge_changes(
            &[&input],
            crate::common::out_replace(&merge_out),
            None,
            &pbfhogg::changes::MergeChangesOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(1),
            },
            &crate::common::test_host(),
        )
        .expect("a re-emit path never interprets these, so it has nothing to refuse");
        let filter_out = dir.path().join("verbatim-out-filter.osc.gz");
        pbfhogg::changes::filter_changes(
            &input,
            crate::common::out_replace(&filter_out),
            &["highway=primary".parse().unwrap()],
            &pbfhogg::changes::FilterChangesOptions {
                parallelism: pbfhogg::Parallelism::Auto,
            },
            &crate::common::test_host(),
        )
        .expect("tags-filter is the other re-emit path and must agree");
        let (name, value) = attrs
            .rsplit_once('=')
            .map(|(head, v)| (head.rsplit(' ').next().unwrap_or(head), v.trim_matches('"')))
            .unwrap();
        for (consumer, xml) in [
            (
                "merge-changes",
                std::fs::read_to_string(&merge_out).unwrap(),
            ),
            ("tags-filter", read_gz(&filter_out)),
        ] {
            assert!(
                xml.contains(&format!("{name}=\"{value}\"")),
                "{consumer} must copy {name} through byte for byte; output was:\n{xml}"
            );
        }
    }
}

/// The re-emit sinks escape OSM user data identically, asserted on the
/// bytes each one emits. tags-filter used to push tag keys, tag values
/// and member roles as raw attributes, so a value containing a quote or
/// an ampersand produced malformed XML there and well-formed XML from
/// `merge-changes` for the same input - a payload divergence that a
/// verdict-only parity check cannot see, since both commands exit 0.
#[test]
fn re_emit_sinks_escape_user_data_identically() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("escape.osc.gz");
    // Raw `&amp;` / `&quot;` / `&#10;` in the source decode to `&`, `"`
    // and a newline in the parsed value; the writers must re-escape all
    // three on the way out.
    write_gz(
        &input,
        "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  <create>\n    \
         <node id=\"1\" lat=\"1.0\" lon=\"2.0\" version=\"1\">\
         <tag k=\"name\" v=\"a &quot;b&quot; &amp; c&#10;line2\"/>\
         <tag k=\"highway\" v=\"primary\"/></node>\n  </create>\n</osmChange>",
    );

    let merge_out = dir.path().join("escape-out.osc");
    pbfhogg::changes::merge_changes(
        &[&input],
        crate::common::out_replace(&merge_out),
        None,
        &pbfhogg::changes::MergeChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        &crate::common::test_host(),
    )
    .unwrap();
    let filter_out = dir.path().join("escape-out-filter.osc.gz");
    pbfhogg::changes::filter_changes(
        &input,
        crate::common::out_replace(&filter_out),
        &["highway=primary".parse().unwrap()],
        &pbfhogg::changes::FilterChangesOptions {
            parallelism: pbfhogg::Parallelism::Auto,
        },
        &crate::common::test_host(),
    )
    .unwrap();

    for (consumer, xml) in [
        (
            "merge-changes",
            std::fs::read_to_string(&merge_out).unwrap(),
        ),
        ("tags-filter", read_gz(&filter_out)),
    ] {
        assert!(
            xml.contains("&quot;") && xml.contains("&amp;") && xml.contains("&#10;"),
            "{consumer} must escape quote, ampersand and newline in a tag value; \
             output was:\n{xml}"
        );
        // No raw quote may survive inside the attribute value: the value
        // written must parse back to the same bytes, which an unescaped
        // quote makes impossible.
        assert!(
            !xml.contains("v=\"a \"b\""),
            "{consumer} emitted an unescaped quote inside an attribute; output was:\n{xml}"
        );
    }
}

// ---------------------------------------------------------------------------
// Version precedence
// ---------------------------------------------------------------------------

/// Write one OSC file per body, in order, and return their paths.
fn write_sequence(dir: &Path, case: &str, bodies: &[&str]) -> Vec<PathBuf> {
    bodies
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let path = dir.join(format!("{case}-{i:03}.osc.gz"));
            write_gz(
                &path,
                &format!(
                    "<?xml version=\"1.0\"?>\n<osmChange version=\"0.6\">\n  {body}\n</osmChange>"
                ),
            );
            path
        })
        .collect()
}

/// apply-changes' side: every file accumulated into one overlay, in
/// order, the way `load_all_diffs` and repeated `parse_osc_file_into`
/// calls build it.
fn overlay_sequence_verdict(inputs: &[PathBuf]) -> Verdict {
    let mut overlay = pbfhogg::osc::CompactDiffOverlay::new();
    for input in inputs {
        pbfhogg::osc::parse_osc_file_into(input, &mut overlay).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn simplify_sequence_verdict(inputs: &[PathBuf], out: &Path) -> Verdict {
    let refs: Vec<&Path> = inputs.iter().map(PathBuf::as_path).collect();
    pbfhogg::changes::simplify_changes(
        &refs,
        crate::common::out_replace(out),
        &pbfhogg::changes::SimplifyChangesOptions {
            allow_version_regression: false,
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        &crate::common::test_host(),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The part of a version refusal that states the rule: everything after
/// the refusing consumer's name and the object, and before that
/// consumer's own opt-out advice. Anchored on the text rather than on a
/// separator, so a caller that wraps the error with file context does
/// not shift it.
fn refusal_core(err: &str) -> &str {
    let start = err.find("carries version").unwrap_or(0);
    let end = err
        .find("order and provenance")
        .map_or(err.len(), |i| i + "order and provenance".len());
    &err[start..end]
}

const UNVERSIONED_NODE: &str = r#"<modify><node id="1" lat="5.0" lon="5.0"/></modify>"#;

/// Sequences both gates must refuse: case name, one OSC body per file in
/// input order, and the floor the stale claim fails to advance past.
const REFUSED: &[(&str, &[&str], i32)] = &[
    (
        "bug017-delete-unversioned-stale",
        &[
            r#"<delete><node id="1" version="9"/></delete>"#,
            UNVERSIONED_NODE,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        ],
        9,
    ),
    (
        "later-delete-raises-the-floor",
        &[
            r#"<modify><node id="1" lat="5.0" lon="5.0" version="5"/></modify>"#,
            r#"<delete><node id="1" version="9"/></delete>"#,
            UNVERSIONED_NODE,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        ],
        9,
    ),
    (
        "unversioned-overwrite-of-a-live-claim",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            UNVERSIONED_NODE,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        ],
        9,
    ),
    (
        "unversioned-overwrite-above-an-old-delete",
        &[
            r#"<delete><node id="1" version="4"/></delete>"#,
            r#"<create><node id="1" lat="9.0" lon="9.0" version="9"/></create>"#,
            UNVERSIONED_NODE,
            r#"<delete><node id="1" version="8"/></delete>"#,
        ],
        9,
    ),
    (
        "unversioned-overwrite-of-a-live-way",
        &[
            r#"<modify><way id="7" version="4"><nd ref="1"/></way></modify>"#,
            r#"<modify><way id="7"><nd ref="1"/></way></modify>"#,
            r#"<modify><way id="7" version="3"><nd ref="1"/></way></modify>"#,
        ],
        4,
    ),
    (
        "unversioned-overwrite-of-a-live-relation",
        &[
            r#"<modify><relation id="7" version="4"><member type="node" ref="1" role=""/></relation></modify>"#,
            r#"<modify><relation id="7"><member type="node" ref="1" role=""/></relation></modify>"#,
            r#"<modify><relation id="7" version="3"><member type="node" ref="1" role=""/></relation></modify>"#,
        ],
        4,
    ),
    (
        "two-unversioned-overwrites",
        &[
            r#"<create><node id="1" lat="9.0" lon="9.0" version="9"/></create>"#,
            UNVERSIONED_NODE,
            UNVERSIONED_NODE,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        ],
        9,
    ),
    (
        "later-modify-raises-the-floor",
        &[
            r#"<modify><node id="1" lat="5.0" lon="5.0" version="5"/></modify>"#,
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        ],
        9,
    ),
    (
        "bug017-in-one-file",
        &[concat!(
            r#"<delete><node id="1" version="9"/></delete>"#,
            r#"<modify><node id="1" lat="5.0" lon="5.0"/></modify>"#,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        )],
        9,
    ),
    (
        "bug017-unversioned-delete-between",
        &[
            r#"<delete><node id="1" version="9"/></delete>"#,
            r#"<delete><node id="1"/></delete>"#,
            r#"<delete><node id="1" version="8"/></delete>"#,
        ],
        9,
    ),
    (
        "bug017-way",
        &[
            r#"<delete><way id="7" version="4"/></delete>"#,
            r#"<modify><way id="7"><nd ref="1"/></way></modify>"#,
            r#"<modify><way id="7" version="3"><nd ref="1"/></way></modify>"#,
        ],
        4,
    ),
    (
        "bug017-relation",
        &[
            r#"<delete><relation id="7" version="4"/></delete>"#,
            r#"<modify><relation id="7"><member type="node" ref="1" role=""/></relation></modify>"#,
            r#"<modify><relation id="7" version="3"><member type="node" ref="1" role=""/></relation></modify>"#,
        ],
        4,
    ),
    (
        "lower-after-equal-claims",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            r#"<delete><node id="1" version="9"/></delete>"#,
            r#"<create><node id="1" lat="9.0" lon="9.0" version="9"/></create>"#,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="8"/></modify>"#,
        ],
        9,
    ),
];

/// apply-changes and `merge-changes --simplify` both keep the last change
/// per object by position, so both gate version precedence, and they must
/// gate it by the same rule: an incoming version claim may not be lower
/// than the highest version ever claimed for the object, deletes
/// included, and a change that claims no version neither raises nor
/// resets that floor.
///
/// The divergence that was real: `--simplify` compared only against the
/// previous change, so `delete v9`, an unversioned `modify`, then
/// `modify v8` was refused by apply-changes (whose versioned tombstone
/// still held 9) and accepted by merge-changes (whose previous change
/// claimed nothing). Each case is fed, as the same files in the same
/// order, through both, and the refusals must agree on the explanation,
/// not just on failing.
///
/// The mirror divergence was real too, in the overlay: an unversioned
/// create or modify overwrote the live record and took its version with
/// it, so `modify v9`, an unversioned `modify`, then `modify v8` was
/// accepted there, and refused by merge-changes once it kept the highest
/// claim.
#[test]
fn both_version_gates_refuse_a_claim_below_the_highest_ever_made() {
    let dir = crate::common::test_scratch();
    let out = dir.path().join("simplify-out.osc.gz");
    for &(case, bodies, floor) in REFUSED {
        let inputs = write_sequence(dir.path(), case, bodies);
        let Err(overlay) = overlay_sequence_verdict(&inputs) else {
            panic!("{case}: apply-changes overlay accepted a stale claim");
        };
        let Err(simplify) = simplify_sequence_verdict(&inputs, &out) else {
            panic!("{case}: merge-changes --simplify accepted a stale claim");
        };
        let needle = format!("is lower than version {floor}");
        for (name, err) in [
            ("overlay", overlay.as_str()),
            ("simplify", simplify.as_str()),
        ] {
            assert!(
                err.contains(&needle),
                "{case}: {name} refused for the wrong reason; wanted {needle:?}, got: {err}"
            );
        }
        assert_eq!(
            refusal_core(overlay.as_str()),
            refusal_core(simplify.as_str()),
            "{case}: the two refusals must state the rule identically"
        );
    }
}

/// The counterparts, so the agreement above is not satisfied by both
/// gates refusing everything after an unversioned change.
const ACCEPTED: &[(&str, &[&str])] = &[
    (
        "advance-past-the-delete-floor",
        &[
            r#"<delete><node id="1" version="9"/></delete>"#,
            UNVERSIONED_NODE,
            r#"<create><node id="1" lat="8.0" lon="8.0" version="10"/></create>"#,
        ],
    ),
    (
        "advance-past-an-overwritten-live-claim",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            UNVERSIONED_NODE,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="10"/></modify>"#,
        ],
    ),
    (
        "in-sequence",
        &[
            r#"<create><node id="1" lat="1.0" lon="1.0" version="1"/></create>"#,
            r#"<modify><node id="1" lat="2.0" lon="2.0" version="2"/></modify>"#,
            r#"<delete><node id="1" version="3"/></delete>"#,
        ],
    ),
    (
        "unversioned-only",
        &[
            r#"<create><node id="1" lat="1.0" lon="1.0"/></create>"#,
            UNVERSIONED_NODE,
            r#"<delete><node id="1"/></delete>"#,
        ],
    ),
    (
        "first-claim-after-unversioned",
        &[
            UNVERSIONED_NODE,
            r#"<modify><node id="1" lat="2.0" lon="2.0" version="0"/></modify>"#,
        ],
    ),
    // Equal claims: admitted, the later change wins by position.
    // Overlapping replication diffs repeat boundary changes verbatim.
    (
        "repeated-claim",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
        ],
    ),
    // The germany seq 4705/4706 shape: a regional extract deletes an
    // object leaving the region at the version it already had.
    (
        "regional-delete-at-the-held-version",
        &[
            r#"<modify><node id="1" lat="50.6575433" lon="9.511884" version="12" timestamp="2026-02-24T21:21:17Z"/></modify>"#,
            r#"<delete><node id="1" lat="50.6575433" lon="9.511884" version="12" timestamp="2026-02-24T21:21:17Z"/></delete>"#,
        ],
    ),
    // ... and `diff --format osc` without `--increment-version` emits that
    // delete carrying the version alone.
    (
        "regional-delete-version-only",
        &[
            r#"<modify><way id="7" version="4" timestamp="2026-02-24T21:21:17Z" uid="3" user="m"><nd ref="1"/></way></modify>"#,
            r#"<delete><way id="7" version="4"/></delete>"#,
        ],
    ),
    (
        "repeated-delete-and-unchanged-reentry",
        &[
            r#"<delete><relation id="7" version="4"/></delete>"#,
            r#"<delete><relation id="7" version="4"/></delete>"#,
            r#"<create><relation id="7" version="4"><member type="node" ref="1" role=""/></relation></create>"#,
        ],
    ),
    (
        "equal-claim-different-content",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="9"/></modify>"#,
        ],
    ),
    (
        "equal-claim-after-delete-floor",
        &[
            r#"<delete><node id="1" version="9"/></delete>"#,
            UNVERSIONED_NODE,
            r#"<create><node id="1" lat="8.0" lon="8.0" version="9"/></create>"#,
        ],
    ),
];

#[test]
fn both_version_gates_admit_a_claim_above_the_highest_ever_made() {
    let dir = crate::common::test_scratch();
    let out = dir.path().join("simplify-out.osc.gz");
    for &(case, bodies) in ACCEPTED {
        let inputs = write_sequence(dir.path(), case, bodies);
        if let Err(e) = overlay_sequence_verdict(&inputs) {
            panic!("{case}: apply-changes overlay refused an advancing sequence: {e}");
        }
        if let Err(e) = simplify_sequence_verdict(&inputs, &out) {
            panic!("{case}: merge-changes --simplify refused an advancing sequence: {e}");
        }
    }
}

/// Admitting an equal claim is not enough: both consumers must also keep
/// the same winner, the later change by position. Checked on what each
/// one holds afterwards - the overlay's live record or delete, and the
/// change `--simplify` emits.
#[test]
fn both_version_gates_let_the_later_equal_claim_win() {
    let dir = crate::common::test_scratch();
    let out = dir.path().join("simplify-out.osc.gz");

    let inputs = write_sequence(
        dir.path(),
        "equal-content-wins",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="9"/></modify>"#,
            r#"<modify><node id="1" lat="8.0" lon="8.0" version="9"/></modify>"#,
        ],
    );
    let mut overlay = pbfhogg::osc::CompactDiffOverlay::new();
    for input in &inputs {
        pbfhogg::osc::parse_osc_file_into(input, &mut overlay).unwrap();
    }
    assert_eq!(overlay.get_node(1).unwrap().decimicro_lat(), 80_000_000);
    simplify_sequence_verdict(&inputs, &out).unwrap();
    let xml = read_gz(&out);
    assert!(
        xml.contains(r#"lat="8""#) && !xml.contains(r#"lat="9""#),
        "simplify must keep the later equal claim; output was:\n{xml}"
    );

    let inputs = write_sequence(
        dir.path(),
        "equal-delete-wins",
        &[
            r#"<modify><node id="1" lat="9.0" lon="9.0" version="12"/></modify>"#,
            r#"<delete><node id="1" version="12"/></delete>"#,
        ],
    );
    let mut overlay = pbfhogg::osc::CompactDiffOverlay::new();
    for input in &inputs {
        pbfhogg::osc::parse_osc_file_into(input, &mut overlay).unwrap();
    }
    assert!(!overlay.has_node(1));
    assert!(overlay.is_deleted(pbfhogg::ElementKind::Node, 1));
    simplify_sequence_verdict(&inputs, &out).unwrap();
    let xml = read_gz(&out);
    assert!(
        xml.contains("<delete>") && !xml.contains("<modify>"),
        "simplify must keep the later equal-version delete; output was:\n{xml}"
    );
}
