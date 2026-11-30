//! Real check entry points with a persistent cache and a byte-keyed fake osmium.
use crate::{checks, fake_pbf, harness, process, reference, reference_cache, run};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

const SORTED: &[&str] = &["Sort.Type_then_ID"];
const NODES: &[i64] = &[1, 2, 3, 4];
const SWAPPED: &[i64] = &[2, 1, 3, 4];

pub fn driver(life: process::Lifecycle, exe: &Path, dir: &Path, check: &str) {
    let dir = dir.join("summary-fixture");
    fs::create_dir(&dir).unwrap();
    let input = dir.join("input.osm.pbf");
    write_pbf(&input, "input", NODES, true, true, None);
    let original = fs::read(&input).unwrap();
    let mut h = harness::Harness::new(
        life,
        run::Run::create(&dir, exe, true).unwrap(),
        reference::Tools { osmium: exe.into() },
        true,
        reference_cache::ReferenceCache::new(&dir, "summaries".into(), false).unwrap(),
    );

    match check {
        "sort" => sort(&mut h, exe, &dir, &input),
        "renumber" => renumber(&mut h, exe, &dir, &input),
        "encoding" => encoding(&mut h, exe, &dir, &input),
        _ => panic!("unknown summary check {check}"),
    }
    assert_eq!(fs::read(input).unwrap(), original);
}

fn start(h: &mut harness::Harness, exe: &Path, dir: &Path, input: &Path, phase: &str) {
    println!("=== summary fixture {phase} ===");
    // The cache and osmium identity persist. Per-run decodings and scans do
    // not, and every producer writes to a fresh directory.
    h.run = run::Run::create(dir, exe, true).unwrap();
    h.run.watch(input).unwrap();
}

fn sort(h: &mut harness::Harness, exe: &Path, dir: &Path, input: &Path) {
    let mut previous = Vec::new();
    for (phase, variant) in [
        ("sort cold", "sort-original"),
        ("sort two hits", "sort-original"),
        ("sort one hit", "sort-reencoded"),
        ("sort mismatch", "sort-mismatch"),
    ] {
        fs::write(dir.join("variant"), variant).unwrap();
        start(h, exe, dir, input, phase);
        let judged = super::judge(h, "sort", |h| checks::sort::run(h, input, false));
        let mismatch = variant == "sort-mismatch";
        assert_eq!(
            judged.failed,
            if mismatch {
                vec!["pbfhogg vs osmium elements"]
            } else {
                vec![]
            }
        );
        assert_eq!(judged.error, None);
        assert_eq!(judged.status == harness::CheckStatus::Passed, !mismatch);

        let output = h.run.dir.join("checks/sort/pbfhogg.osm.pbf");
        let bytes = fs::read(&output).unwrap();
        assert_ne!(bytes, fs::read(input).unwrap(), "independent summary keys");
        assert_eq!(bytes == previous, phase == "sort two hits");
        previous = bytes;
        assert_eq!(
            fs::read(harness::listing_beside(&output)).unwrap(),
            if mismatch {
                b"-n1 v2 dV\n+n1 v1 dV\n".as_slice()
            } else {
                b""
            }
        );
    }
}

fn renumber(h: &mut harness::Harness, exe: &Path, dir: &Path, input: &Path) {
    let mut previous: Option<[Vec<u8>; 2]> = None;
    for (phase, variant) in [
        ("renumber cold", "renumber-original"),
        ("renumber two hits", "renumber-original"),
        ("renumber one hit", "renumber-reencoded"),
        ("renumber seeded hit", "renumber-reencoded"),
        ("renumber mismatch", "renumber-mismatch"),
    ] {
        fs::write(dir.join("variant"), variant).unwrap();
        start(h, exe, dir, input, phase);
        let judged = super::judge(h, "renumber", |h| {
            checks::renumber::run(h, input, "fixture", None, true, false)
        });
        let mismatch = variant == "renumber-mismatch";
        assert_eq!(
            judged.status == harness::CheckStatus::Passed,
            !mismatch,
            "{judged:?}"
        );

        let out = h.run.dir.join("checks/renumber");
        let bytes = ["osmium", "pbfhogg"]
            .map(|tool| fs::read(out.join(format!("{tool}-renumber-fixture.osm.pbf"))).unwrap());
        assert_ne!(bytes[0], bytes[1]);
        if let Some([reference, ours]) = previous.as_ref() {
            assert_eq!(&bytes[0], reference);
            assert_eq!(
                &bytes[1] == ours,
                matches!(phase, "renumber two hits" | "renumber seeded hit")
            );
        }
        previous = Some(bytes);

        let listing = out.join("verify-renumber-fixture-diff.txt");
        match phase {
            "renumber cold" => assert_eq!(
                fs::read(listing).unwrap(),
                b"-w1 v1 Nn1,n5\n+w1 v1 Nn1,n99\n"
            ),
            "renumber mismatch" => {
                assert!(judged.error.as_deref().unwrap().contains("node 1 differs"));
                assert_eq!(
                    fs::read(listing).unwrap(),
                    b"-n1 v1 dV\n+n1 v2 dV\n-w1 v1 Nn1,n5\n+w1 v1 Nn1,n99\n"
                );
            }
            _ => assert!(!listing.exists(), "canonical verdict writes no listing"),
        }
    }
}

fn encoding(h: &mut harness::Harness, exe: &Path, dir: &Path, input: &Path) {
    for phase in ["repack cold", "repack predicted"] {
        start(h, exe, dir, input, phase);
        let judged = super::judge(h, "repack", |h| checks::repack::run(h, input, false));
        assert_eq!(judged.status, harness::CheckStatus::Passed, "{judged:?}");
        assert_eq!(
            fs::read_dir(h.run.dir.join("decodings")).unwrap().count(),
            1,
            "{phase}: only the shared input needs an OPL file"
        );
        for stem in ["default-cap", "cap-3000", "cap-64000", "unindexed---force"] {
            let listing = h
                .run
                .dir
                .join("checks/repack")
                .join(format!("{stem}.diff.opl"));
            assert_eq!(fs::read(listing).unwrap(), b"");
        }
    }

    let mut previous = None;
    for (phase, wrong_swap) in [
        ("degrade cold", false),
        ("degrade predicted", false),
        ("degrade changed swap", true),
        ("degrade stored mismatch", true),
    ] {
        fs::write(
            dir.join("variant"),
            if wrong_swap { "no-swap" } else { "swap" },
        )
        .unwrap();
        start(h, exe, dir, input, phase);
        let judged = super::judge(h, "degrade", |h| checks::degrade::run(h, input, false));
        let why = "degrade --unsort-intra: the comparison finds 0 and 0 out of place, 4 same and 0 changed, where exactly 1 objects must be moved and nothing else changed";
        assert_eq!(judged.failed, if wrong_swap { vec![why] } else { vec![] });
        assert_eq!(judged.error, None);
        assert_eq!(judged.status == harness::CheckStatus::Passed, !wrong_swap);

        let decodings = h.run.dir.join("decodings");
        assert_eq!(
            fs::read_dir(&decodings).unwrap().count(),
            if wrong_swap { 2 } else { 1 },
            "{phase}: only the input and a failing output need raw OPL files"
        );
        if wrong_swap {
            h.run.decodings.discard();
            assert_eq!(
                fs::read(decodings.join("2.opl")).unwrap(),
                b"n1 v1 dV\nn2 v1 dV\nn3 v1 dV\nn4 v1 dV\n"
            );
        }
        let out = h.run.dir.join("checks/degrade");
        let stems = [
            "strip-locations",
            "drop-a",
            "drop-a-again",
            "drop-b",
            "unsort",
            "unsort-intra",
        ];
        let bytes =
            stems.map(|stem| fs::read(out.join(format!("degrade-{stem}.osm.pbf"))).unwrap());
        if let Some(previous) = previous {
            let changed: Vec<_> = stems
                .into_iter()
                .zip(bytes.iter().zip(&previous))
                .filter_map(|(stem, (a, b))| (a != b).then_some(stem))
                .collect();
            assert_eq!(
                changed,
                if phase == "degrade changed swap" {
                    vec!["unsort-intra"]
                } else {
                    vec![]
                }
            );
        }
        previous = Some(bytes);
        for (stem, listing) in [
            ("drop-a", "-n2 v1 dV\n"),
            ("drop-b", "-n3 v1 dV\n"),
            (
                "unsort-intra",
                if wrong_swap {
                    ""
                } else {
                    "-n1 v1 dV\n+n1 v1 dV\n"
                },
            ),
        ] {
            assert_eq!(
                fs::read_to_string(out.join(format!("{stem}.diff.opl"))).unwrap(),
                listing
            );
            assert!(!out.join(format!("{stem}.diff.opl.predicted")).exists());
            assert!(!out.join(format!("{stem}.diff.opl.streaming")).exists());
        }
    }
}

/// The label lets two files have different bytes while keeping their OPL
/// identical. The OPL itself is in the header marker of each operand.
fn write_pbf(
    path: &Path,
    label: &str,
    ids: &[i64],
    indexed: bool,
    sorted: bool,
    orphan: Option<i64>,
) {
    let mut marker = format!("{label}\n");
    for id in ids {
        let version = if matches!(label, "sort-mismatch" | "renumber-mismatch") && *id == 1 {
            2
        } else {
            1
        };
        writeln!(marker, "n{id} v{version} dV").unwrap();
    }
    let mut blobs = vec![fake_pbf::Data::of(0, ids, indexed)];
    if let Some(id) = orphan {
        writeln!(marker, "w1 v1 Nn1,n{id}").unwrap();
        blobs.push(fake_pbf::Data::of(1, &[1], indexed));
    }
    fake_pbf::write_blobs(path, if sorted { SORTED } else { &[] }, &marker, &blobs);
}

pub fn tool(args: &[OsString]) -> i32 {
    let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
    let arg = |flag| args.windows(2).find(|w| w[0] == flag).map(|w| w[1]);
    let output = || Path::new(arg("--output").unwrap());
    let variant = || {
        let root = output()
            .ancestors()
            .find(|p| p.file_name().is_some_and(|n| n == "summary-fixture"))
            .unwrap();
        fs::read_to_string(root.join("variant")).unwrap()
    };
    match args[0] {
        "cat" if fake_pbf::is_opl_cat(&args) => {
            let marker = fake_pbf::full_marker(Path::new(args[1]));
            let (_, opl) = marker.split_once('\n').unwrap();
            fake_pbf::write_opl(&args, &fake_pbf::project(&args, opl));
        }
        "sort" => write_pbf(output(), &variant(), NODES, true, true, None),
        "renumber" => {
            let (path, label, orphan) = if let Some(path) = arg("-o") {
                (Path::new(path), "renumber-reference".to_owned(), 5)
            } else {
                let label = variant();
                let orphan = if label == "renumber-reencoded" {
                    100
                } else {
                    99
                };
                (output(), label, orphan)
            };
            write_pbf(path, &label, NODES, true, true, Some(orphan));
        }
        "fileinfo" => println!("{}", fake_pbf::fileinfo(4, 0, 0)),
        "check" => println!(
            "{}",
            serde_json::json!({"index":{"blobs":1,"blobs_with_indexdata":1,"passed":true,"total_violations":0,"violations":[]}})
        ),
        "repack" => {
            let label = arg("--elements-per-blob").unwrap_or(if args.contains(&"--force") {
                "repack-stripped"
            } else {
                "repack-default"
            });
            write_pbf(output(), label, NODES, true, true, None);
        }
        "degrade" => {
            let (label, ids, indexed, sorted) = match args.as_slice() {
                a if a.contains(&"--strip-indexdata") => ("unindexed", NODES, false, true),
                a if a.contains(&"--strip-locations") => ("strip-locations", NODES, true, true),
                a if a.contains(&"--unsort") => ("unsort", NODES, true, false),
                a if a.contains(&"--unsort-intra") => {
                    let ids = if variant() == "no-swap" {
                        NODES
                    } else {
                        SWAPPED
                    };
                    ("unsort-intra", ids, true, false)
                }
                _ => match arg("--drop-ids").unwrap() {
                    "1:117" => ("drop-a", &[1, 3, 4][..], true, true),
                    "1:7117" => ("drop-b", &[1, 2, 4][..], true, true),
                    spec => panic!("unexpected drop {spec}"),
                },
            };
            write_pbf(output(), label, ids, indexed, sorted, None);
        }
        other => panic!("unexpected summary protocol {other}: {args:?}"),
    }
    0
}
