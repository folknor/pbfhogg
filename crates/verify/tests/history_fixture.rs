//! Generated repeated-ID extract protocols: extract's history route and
//! multi-extract's sequence comparison, the route test that picks them, and
//! the history-only suite. No datasets, network or installed tools.
//!
//! A fixture PBF here is a header-only file whose marker carries its OPL
//! records, so a header claim and the records it describes can disagree as
//! a real file's can. The fake osmium answers from those records with
//! osmium's own rules where the verifier depends on them: fileinfo's order
//! and repeat reading, as text only (the `-j` writer refuses a file holding
//! no located node, so a `-j` run fails here as it does there), a sort by
//! kind, ID and version, and `extract -H -s complete_ways` (every record of
//! each node ID located in the region and of each way ID one of whose
//! records references such a node, plus every record of every node any
//! record of a matched way references). The fake pbfhogg writes that same
//! selection for complete-ways and smart (no fixture holds a relation, so
//! smart selects as complete-ways does) and the per-record selection for
//! simple, in the input's record order, keeping the input's header
//! features; a fault alters what it writes.
use super::all;
use crate::verify_fileinfo::{FileInfo, render};
use crate::{checks, fake_pbf, harness, process, reference, reference_cache, run};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;

const ROOT: &str = "history-fixture";
const SORTED: &str = "Sort.Type_then_ID";
const HISTORY: &str = "HistoricalInformation";
/// What a fixture's marker starts with; its records follow, `;`-separated.
const RECORDS: &str = "records;";

/// Two states of a way: version 1 references n1 and n2, version 2 n1 and
/// n3, and n3 lies outside the box. On the box both records match through
/// n1; on the probe the route derives around n2 only version 1 does, and
/// the every-record rule writes n3 there, which the per-record rule would
/// not.
const HISTORY_RECORDS: [&str; 5] = [
    "n1 v1 dV c1 t i1 u T x0.5 y0.5",
    "n2 v1 dV c1 t i1 u T x0.6 y0.6",
    "n3 v1 dV c1 t i1 u T x5 y5",
    "w10 v1 dV c1 t i1 u T Nn1,n2",
    "w10 v2 dV c2 t i1 u T Nn1,n3",
];

pub fn driver(life: process::Lifecycle, exe: &Path, dir: &Path) {
    let dir = dir.join(ROOT);
    std::fs::create_dir(&dir).unwrap();
    let input = dir.join("input.pbf");
    let bbox = pbfhogg_devkit::Bbox::parse("0,0,1,1").unwrap();
    let run = run::Run::create(&dir, exe, true).unwrap();
    let cache = reference_cache::ReferenceCache::new(&dir, ROOT.into(), false).unwrap();
    let mut h = harness::Harness::new(
        life,
        run,
        reference::Tools { osmium: exe.into() },
        false,
        cache,
    );
    let mut fixture = Fixture {
        h: &mut h,
        exe,
        dir: &dir,
        input: &input,
        bbox: &bbox,
    };
    fixture.declared_history();
    fixture.undeclared_repeats();
    fixture.false_claims();
    fixture.node_less();
    fixture.suite();
}

struct Fixture<'a> {
    h: &'a mut harness::Harness,
    exe: &'a Path,
    dir: &'a Path,
    input: &'a Path,
    bbox: &'a pbfhogg_devkit::Bbox,
}

impl Fixture<'_> {
    /// Write the input and the fault, then run one check on the box (two
    /// strips for multi-extract).
    fn run(
        &mut self,
        (required, optional, records): (&[&str], &[&str], &[&str]),
        fault: &str,
        multi: bool,
    ) -> super::Judged {
        write(self.input, required, optional, records);
        std::fs::write(self.dir.join("fault"), fault).unwrap();
        self.h.run = run::Run::create(self.dir, self.exe, true).unwrap();
        self.h.run.watch(self.input).unwrap();
        let (input, bbox) = (self.input, self.bbox);
        super::judge(self.h, "fixture", |h| {
            if multi {
                checks::multi_extract::run(h, input, Some(bbox), &[], 2, false)
            } else {
                checks::extract::run(h, input, Some(bbox), &[], false)
            }
        })
    }

    /// The verifier error one check ends in, before any verdict: what a
    /// suite stops on.
    fn refused(
        &mut self,
        (required, optional, records): (&[&str], &[&str], &[&str]),
        multi: bool,
    ) -> String {
        write(self.input, required, optional, records);
        std::fs::write(self.dir.join("fault"), "").unwrap();
        self.h.run = run::Run::create(self.dir, self.exe, true).unwrap();
        self.h.run.watch(self.input).unwrap();
        let result = if multi {
            checks::multi_extract::run(self.h, self.input, Some(self.bbox), &[], 2, false)
        } else {
            checks::extract::run(self.h, self.input, Some(self.bbox), &[], false)
        };
        assert!(self.h.failures().is_empty(), "{:?}", self.h.failures());
        match result {
            Err(crate::error::Error::Tool(why)) => why,
            other => panic!("multi={multi}: expected a refusal, got {other:?}"),
        }
    }

    /// A sorted history file: a correct output passes both checks, and a
    /// content, a same-ID order and a lost-header fault in pbfhogg's output
    /// each fail every arm that judges it, by name.
    fn declared_history(&mut self) {
        let input = (&[HISTORY][..], &[SORTED][..], &HISTORY_RECORDS[..]);
        for fault in ["", "content", "order", "lost-history"] {
            for multi in [false, true] {
                let judged = self.run(input, fault, multi);
                let case = format!("history, fault={fault}, multi={multi}: {judged:?}");
                assert_eq!(judged.error, None, "{case}");
                let expected: Vec<String> = match (fault, multi) {
                    ("", _) => Vec::new(),
                    ("lost-history", false) => EXTRACT_REGIONS
                        .iter()
                        .flat_map(|_| ["complete", "smart"])
                        .map(|s| format!("pbfhogg extract --{s} output declares {HISTORY}"))
                        .collect(),
                    ("lost-history", true) => multi_labels()
                        .map(|label| format!("{label} output drops {HISTORY}"))
                        .collect(),
                    (_, false) => extract_labels().collect(),
                    (_, true) => multi_labels()
                        .map(|l| format!("{l} element content differs from the sequential extract"))
                        .collect(),
                };
                let failed: Vec<String> = if multi || fault != "content" && fault != "order" {
                    judged.failed.clone()
                } else {
                    // The sequence verdict carries its account after the
                    // label, and the probe's label its box.
                    judged
                        .failed
                        .iter()
                        .map(|f| {
                            let label = f.split(" records differ from ").next().unwrap();
                            match label.split_once(" on probe box ") {
                                Some((head, _)) => format!("{head} on probe box"),
                                None => label.to_owned(),
                            }
                        })
                        .collect()
                };
                assert_eq!(failed, expected, "{case}");
                let status = if expected.is_empty() {
                    harness::CheckStatus::Passed
                } else {
                    harness::CheckStatus::Failed
                };
                assert_eq!(judged.status, status, "{case}");
            }
        }
        // The every-record rule is exercised, so an empty selection on both
        // sides cannot pass for a comparison.
        let claim = self.claim(input, false);
        assert!(
            claim.contains("around node 2 of way 10")
                && claim.contains(
                    "every-record rule exercised on 1 nodes for complete_ways, 1 for smart"
                ),
            "{claim}"
        );
    }

    /// The claim one check returns on a correct output: which route it took.
    fn claim(
        &mut self,
        (required, optional, records): (&[&str], &[&str], &[&str]),
        multi: bool,
    ) -> String {
        write(self.input, required, optional, records);
        std::fs::write(self.dir.join("fault"), "").unwrap();
        self.h.run = run::Run::create(self.dir, self.exe, true).unwrap();
        self.h.run.watch(self.input).unwrap();
        let (input, bbox) = (self.input, self.bbox);
        let mut claim = None;
        let judged = super::judge(self.h, "fixture", |h| {
            let result = if multi {
                checks::multi_extract::run(h, input, Some(bbox), &[], 2, false)
            } else {
                checks::extract::run(h, input, Some(bbox), &[], false)
            };
            claim = result.as_ref().ok().cloned().flatten();
            result
        });
        assert_eq!(judged.status, harness::CheckStatus::Passed, "{judged:?}");
        claim.unwrap()
    }

    /// Repeats without a history declaration: osmium reads them in an
    /// ordered input itself and, in an input it reads out of order, in its
    /// sorted copy. Extract compares the ordered one and refuses the other
    /// with that cause; multi-extract compares both by record sequence.
    fn undeclared_repeats(&mut self) {
        let ordered = (&[][..], &[][..], &HISTORY_RECORDS[..]);
        for multi in [false, true] {
            let judged = self.run(ordered, "", multi);
            assert_eq!(judged.status, harness::CheckStatus::Passed, "{judged:?}");
        }
        let unordered: [&str; 4] = [
            "n2 v1 dV c1 t i1 u T x0.6 y0.6",
            "n1 v1 dV c1 t i1 u T x0.5 y0.5",
            "n2 v1 dV c1 t i1 u T x0.6 y0.6",
            "w10 v1 dV c1 t i1 u T Nn1,n2",
        ];
        let unordered = (&[][..], &[][..], &unordered[..]);
        let error = self.refused(unordered, false);
        assert!(
            error.contains("repeats IDs but osmium does not read its objects in type-then-ID"),
            "{error}"
        );
        let claim = self.claim(unordered, true);
        assert!(claim.starts_with("on input repeating IDs"), "{claim}");
        // ... and a fault in its config output still fails by name.
        let judged = self.run(unordered, "content", true);
        assert_eq!(judged.status, harness::CheckStatus::Failed, "{judged:?}");
        assert_eq!(judged.error, None, "{judged:?}");
    }

    /// A sort claim over content osmium reads out of order is refused by
    /// both checks before any run, whether it repeats an ID or not.
    fn false_claims(&mut self) {
        let descending: [&str; 2] = [
            "n2 v1 dV c1 t i1 u T x0.6 y0.6",
            "n1 v1 dV c1 t i1 u T x0.5 y0.5",
        ];
        let split: [&str; 3] = [
            "n1 v1 dV c1 t i1 u T x0.5 y0.5",
            "n2 v1 dV c1 t i1 u T x0.6 y0.6",
            "n1 v2 dV c1 t i1 u T x0.5 y0.5",
        ];
        for records in [&descending[..], &split[..]] {
            for multi in [false, true] {
                let error = self.refused((&[], &[SORTED], records), multi);
                assert!(
                    error.contains("claims Sort.Type_then_ID but osmium reads its objects out"),
                    "{records:?}, multi={multi}: {error}"
                );
            }
        }
    }

    /// A sorted way-only file repeating a way: osmium fileinfo's text report
    /// reads it (its JSON writer would refuse it), so both checks take the
    /// repeated-ID route and compare.
    fn node_less(&mut self) {
        let ways = (&[][..], &[SORTED][..], &HISTORY_RECORDS[3..]);
        // Both take the repeated-ID route, not the ordinary one, which
        // would compare the empty regions just as well.
        let claim = self.claim(ways, true);
        assert!(claim.starts_with("on input repeating IDs"), "{claim}");
        // Extract reaches its comparisons: no node is located, so no
        // region and no probe exercises the every-record rule.
        let claim = self.claim(ways, false);
        assert!(claim.starts_with("on input repeating IDs"), "{claim}");
        assert!(
            claim.contains("bbox: every-record rule not exercised"),
            "{claim}"
        );
        assert!(claim.contains("no probe region"), "{claim}");
    }

    /// On a history file `verify all` runs the two extract checks and skips
    /// every other one, and refuses before any check without a region.
    fn suite(&mut self) {
        write(self.input, &[HISTORY], &[SORTED], &HISTORY_RECORDS);
        std::fs::write(self.dir.join("fault"), "").unwrap();
        self.h.run = run::Run::create(self.dir, self.exe, true).unwrap();
        self.h.run.watch(self.input).unwrap();
        let counts = all::run(
            self.h,
            self.input,
            false,
            Some(self.bbox),
            &[],
            None,
            Err("no locations base"),
            false,
        )
        .unwrap();
        assert_eq!(
            (counts.passed, counts.failed, counts.environment),
            (2, 0, 0)
        );
        // Every other entry is reported, and excluded for the history file
        // even where its own operand (an OSC, a locations base) is absent.
        let skips: Vec<(&str, &str)> = counts
            .skips
            .iter()
            .map(|(name, why)| (name.as_str(), why.as_str()))
            .collect();
        let expected: Vec<(&str, &str)> = SUITE_ENTRIES
            .iter()
            .filter(|name| !["extract", "multi-extract"].contains(name))
            .map(|name| (*name, all::EXCLUDED))
            .collect();
        assert_eq!(skips, expected);
        assert_eq!(counts.skipped as usize, expected.len());
        self.h.run = run::Run::create(self.dir, self.exe, true).unwrap();
        match all::run(
            self.h,
            self.input,
            false,
            None,
            &[],
            None,
            Err("none"),
            false,
        ) {
            Err(crate::error::Error::Tool(why)) => {
                assert!(why.contains("need a region"), "{why}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

/// Every entry of `verify all`, in suite order.
const SUITE_ENTRIES: [&str; 31] = [
    "field-policies",
    "sort",
    "cat",
    "cat --dedupe",
    "extract",
    "multi-extract",
    "tags-filter",
    "inspect-tags",
    "inspect",
    "digest",
    "getid-removeid",
    "getparents",
    "add-locations-to-ways",
    "add-locations-to-ways --force",
    "geocode",
    "geocode-seam",
    "check-refs",
    "check-ids",
    "repack",
    "degrade",
    "apply-changes",
    "diff",
    "diff --format osc",
    "degrade -l",
    "digest -l",
    "apply-changes -l",
    "merge-changes",
    "tags-filter --input-kind osc",
    "hidden-changes",
    "time-filter",
    "renumber",
];

/// The regions extract's history route judges here: the box, then the
/// probe its search derives.
const EXTRACT_REGIONS: [&str; 2] = ["", " on probe box"];

/// The labels of extract's sequence verdicts, region by region.
fn extract_labels() -> impl Iterator<Item = String> {
    EXTRACT_REGIONS.iter().flat_map(|region| {
        ["complete", "smart"]
            .into_iter()
            .map(move |s| format!("pbfhogg extract --{s}{region}"))
    })
}

/// The multi-extract region labels, strategy by strategy.
fn multi_labels() -> impl Iterator<Item = String> {
    ["simple", "complete", "smart"]
        .into_iter()
        .flat_map(|s| (0..2).map(move |i| format!("multi-extract {s} strip-{i}")))
}

fn write(path: &Path, required: &[&str], optional: &[&str], records: &[&str]) {
    let marker = format!("{RECORDS}{}", records.join(";"));
    fake_pbf::write_with(path, required, optional, &marker);
}

fn records(path: &Path) -> Vec<String> {
    let marker = fake_pbf::full_marker(path);
    let body = marker.strip_prefix(RECORDS).unwrap();
    body.split(';')
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Kind index, ID and version of an OPL record.
fn key(line: &str) -> (usize, i64, u32) {
    let mut fields = line.split(' ');
    let head = fields.next().unwrap();
    let kind = "nwr".find(&head[..1]).unwrap();
    let id = head[1..].parse().unwrap();
    let version = fields
        .find_map(|f| f.strip_prefix('v'))
        .map_or(1, |v| v.parse().unwrap());
    (kind, id, version)
}

fn located(line: &str) -> Option<(f64, f64)> {
    let value = |letter: char| {
        line.split(' ')
            .find_map(|f| f.strip_prefix(letter))
            .and_then(|v| v.parse().ok())
    };
    Some((value('x')?, value('y')?))
}

fn refs(line: &str) -> Vec<i64> {
    line.split(' ')
        .find_map(|f| f.strip_prefix('N'))
        .map(|items| {
            items
                .split(',')
                .filter(|i| !i.is_empty())
                .map(|i| i[1..].split('x').next().unwrap().parse().unwrap())
                .collect()
        })
        .unwrap_or_default()
}

fn info(records: &[String]) -> FileInfo {
    let mut info = FileInfo {
        ordered: true,
        multiple_versions: Some(false),
        counts: [0; 3],
        min_ids: [0; 3],
        max_ids: [0; 3],
    };
    let mut last: Option<(usize, i64)> = None;
    for record in records {
        let (kind, id, _) = key(record);
        if let Some(previous) = last {
            info.ordered &= previous <= (kind, id);
            if previous == (kind, id) {
                info.multiple_versions = Some(true);
            }
        }
        last = Some((kind, id));
        if info.counts[kind] == 0 {
            info.min_ids[kind] = id;
            info.max_ids[kind] = id;
        }
        info.min_ids[kind] = info.min_ids[kind].min(id);
        info.max_ids[kind] = info.max_ids[kind].max(id);
        info.counts[kind] += 1;
    }
    if !info.ordered {
        info.multiple_versions = None;
    }
    info
}

/// The records osmium's history complete-ways writes on `bbox`, in input
/// order; `every_record` false gives the per-record rule the fake pbfhogg's
/// simple takes instead.
fn select(records: &[String], bbox: [f64; 4], every_record: bool) -> Vec<String> {
    let inside = |(x, y): (f64, f64)| x >= bbox[0] && y >= bbox[1] && x <= bbox[2] && y <= bbox[3];
    let spatial: HashSet<i64> = records
        .iter()
        .filter(|r| key(r).0 == 0 && located(r).is_some_and(inside))
        .map(|r| key(r).1)
        .collect();
    let touches = |r: &String| refs(r).iter().any(|n| spatial.contains(n));
    let matched: HashSet<i64> = records
        .iter()
        .filter(|r| key(r).0 == 1 && touches(r))
        .map(|r| key(r).1)
        .collect();
    if !every_record {
        return records
            .iter()
            .filter(|r| match key(r).0 {
                0 => spatial.contains(&key(r).1),
                _ => touches(r),
            })
            .cloned()
            .collect();
    }
    let mut nodes = spatial.clone();
    for record in records {
        if key(record).0 == 1 && matched.contains(&key(record).1) {
            nodes.extend(refs(record));
        }
    }
    records
        .iter()
        .filter(|r| {
            let (kind, id, _) = key(r);
            (kind == 0 && nodes.contains(&id)) || (kind == 1 && matched.contains(&id))
        })
        .cloned()
        .collect()
}

fn bbox_of(text: &str) -> [f64; 4] {
    let v: Vec<f64> = text.split(',').map(|c| c.parse().unwrap()).collect();
    [v[0], v[1], v[2], v[3]]
}

/// Write `records` to `out`: as OPL projected by the `-f` in `args` when it
/// asks for OPL, else as a fixture PBF with `src`'s header features.
fn emit(args: &[&str], src: &Path, out_records: &[String], required: &[String]) {
    let out = args[args.iter().position(|a| *a == "-o").unwrap() + 1];
    let format = args.iter().position(|a| *a == "-f").map(|at| args[at + 1]);
    if format.is_some_and(|f| f.starts_with("opl")) {
        let text: String = out_records.iter().map(|r| format!("{r}\n")).collect();
        fake_pbf::write_opl(args, &fake_pbf::project(args, &text));
    } else {
        let optional = fake_pbf::features(src);
        let optional: Vec<&str> = optional.iter().map(String::as_str).collect();
        let required: Vec<&str> = required.iter().map(String::as_str).collect();
        let refs: Vec<&str> = out_records.iter().map(String::as_str).collect();
        write(Path::new(out), &required, &optional, &refs);
    }
}

fn required(path: &Path) -> Vec<String> {
    crate::pbf_frames::header(path, crate::pbf_frames::Origin::Other)
        .unwrap()
        .required
}

/// pbfhogg's output after `fault`: a tag on its first record, its first two
/// records of one ID swapped, or (by the caller) its history declaration
/// dropped.
fn faulted(mut out: Vec<String>, fault: &str) -> Vec<String> {
    match fault {
        "content" => {
            if let Some(first) = out.first_mut() {
                *first = first.replacen(" T", " Tfault=yes", 1);
            }
        }
        "order" => {
            let at = out
                .windows(2)
                .position(|w| key(&w[0]).0 == key(&w[1]).0 && key(&w[0]).1 == key(&w[1]).1)
                .unwrap();
            out.swap(at, at + 1);
        }
        _ => {}
    }
    out
}

#[allow(clippy::too_many_lines)]
pub fn tool(args: &[OsString]) -> i32 {
    let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap()).collect();
    let root = args
        .iter()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .find_map(|p| {
            p.ancestors()
                .find(|a| a.file_name().is_some_and(|n| n == ROOT))
        })
        .unwrap()
        .to_path_buf();
    let fault = std::fs::read_to_string(root.join("fault")).unwrap_or_default();
    let value = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
    let pbf = || {
        Path::new(
            *args
                .iter()
                .find(|a| a.ends_with(".pbf") && Path::new(a).is_absolute())
                .unwrap(),
        )
    };
    match args[0] {
        "fileinfo" => {
            assert!(!args.contains(&"-j"), "osmium -j refuses node-less files");
            print!("{}", render(&info(&records(pbf()))));
        }
        "sort" => {
            let src = Path::new(args[1]);
            let mut sorted = records(src);
            sorted.sort_by_key(|r| key(r));
            let refs: Vec<&str> = sorted.iter().map(String::as_str).collect();
            let required = required(src);
            let required: Vec<&str> = required.iter().map(String::as_str).collect();
            write(Path::new(value("-o")), &required, &[SORTED], &refs);
        }
        "cat" => {
            let src = Path::new(args[1]);
            let mut out = records(src);
            if args.contains(&"-t") {
                let kind = ["node", "way", "relation"]
                    .iter()
                    .position(|k| *k == value("-t"))
                    .unwrap();
                out.retain(|r| key(r).0 == kind);
            }
            let history = vec![HISTORY.to_owned()];
            emit(&args, src, &out, &history);
        }
        "getid" => {
            let src = pbf();
            let wanted: HashSet<String> = if args.contains(&"-i") {
                std::fs::read_to_string(value("-i"))
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            } else {
                args.iter()
                    .filter(|a| a.starts_with('n') && a[1..].parse::<i64>().is_ok())
                    .map(|a| (*a).to_owned())
                    .collect()
            };
            let out: Vec<String> = records(src)
                .into_iter()
                .filter(|r| wanted.contains(r.split(' ').next().unwrap()))
                .collect();
            emit(&args, src, &out, &required(src));
        }
        "extract" if args.contains(&"--config") => {
            let src = Path::new(args[1]);
            let doc: serde_json::Value =
                serde_json::from_slice(&std::fs::read(value("--config")).unwrap()).unwrap();
            let strategy = if args.contains(&"--simple") {
                "simple"
            } else if args.contains(&"--smart") {
                "smart"
            } else {
                "complete_ways"
            };
            let regions = doc["extracts"].as_array().unwrap();
            eprintln!(
                "[multi-extract] single-pass: {} regions, {strategy} strategy",
                regions.len()
            );
            for region in regions {
                let bbox: Vec<f64> = region["bbox"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_f64().unwrap())
                    .collect();
                let out = Path::new(doc["directory"].as_str().unwrap())
                    .join(region["output"].as_str().unwrap());
                pbfhogg_write(
                    src,
                    &out,
                    [bbox[0], bbox[1], bbox[2], bbox[3]],
                    strategy != "simple",
                    &fault,
                );
            }
        }
        "extract" if args.contains(&"--output") => {
            let src = Path::new(args[1]);
            let out = Path::new(value("--output"));
            let bbox = bbox_of(args.iter().find_map(|a| a.strip_prefix("-b=")).unwrap());
            // Multi-extract's sequential extracts are its reference: the
            // fault lands on the outputs judged, never on them.
            let reference = out
                .ancestors()
                .any(|a| a.file_name().is_some_and(|n| n == "sequential"));
            let fault = if reference { "" } else { fault.as_str() };
            pbfhogg_write(src, out, bbox, !args.contains(&"--simple"), fault);
        }
        "extract" => {
            assert_eq!(value("-s"), "complete_ways", "{args:?}");
            assert!(args.contains(&"-H"), "{args:?}");
            assert!(!args.contains(&"-p"), "{args:?}");
            let src = Path::new(args[1]);
            let out = select(&records(src), bbox_of(value("-b")), true);
            emit(&args, src, &out, &required(src));
        }
        _ => panic!("unexpected history fixture invocation: {args:?}"),
    }
    0
}

/// The fake pbfhogg's extract of `src` on `bbox` into `out`.
fn pbfhogg_write(src: &Path, out: &Path, bbox: [f64; 4], every_record: bool, fault: &str) {
    let selected = faulted(select(&records(src), bbox, every_record), fault);
    let mut required = required(src);
    if fault == "lost-history" {
        required.retain(|f| f != HISTORY);
    }
    let optional = fake_pbf::features(src);
    let optional: Vec<&str> = optional.iter().map(String::as_str).collect();
    let required: Vec<&str> = required.iter().map(String::as_str).collect();
    let refs: Vec<&str> = selected.iter().map(String::as_str).collect();
    write(out, &required, &optional, &refs);
}
