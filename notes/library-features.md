# Library features for 0.8.0

Goal: someone can say in `Cargo.toml` what their application does and get that,
without unrelated parts. A feature is a job a consumer comes to do, not a
command, and not a piece of our internals.

In 0.7, turning the default `commands` off still compiles most commands. PR 5
(KnorpelSenf) made it a real gate, and is now on local main with `osc`,
`geocode-reader` and `commands`; `geocode-builder` and the command groups
followed. Their entry points are not documented yet.

## Layout

| Feature | The job | Contains | Includes |
|---|---|---|---|
| none | read and write PBF | reader, writer, headers, output handling, indexdata probes | |
| `osc` | read change files | OSC parser and overlay | |
| `changes` | make, combine, filter and apply changes | apply-changes, merge-changes, diff and derive, OSC tags-filter | `osc` |
| `subset` | take part of a file | extract, PBF tags-filter, getid, getparents, time-filter | |
| `transform` | rewrite a file | cat, sort, renumber, repack, degrade, add-locations-to-ways | |
| `inspect` | look at or check a file | inspect, check, tags-count, digest | |
| `geojson` | turn a file into GeoJSON | export | |
| `geocode-reader` | look up addresses | index reader | |
| `geocode-builder` | build the lookup index | index builder | `geocode-reader` |
| `commands` | everything | | all of the above |

The default stays `commands`. The I/O and profiling features stay as they are,
and `commands` never includes them.

What our own projects would name with defaults off:

- elivagar: nothing for its library, `transform` for its datasets tool
- nidhogg: `changes` and `geocode-reader` for the server, plus
  `geocode-builder` for its tests; `osc` for the updater

## Why this way

- **No `cat` feature.** It was what PR 5's test app needed. Its own code is
  small; most of what it pulls in is machinery all commands share, and it
  shares the merge engine with `sort`.
- **No feature per command.** Commands that write a PBF share one engine, so
  single commands save little. Groups do.
- **All of diff is in `changes`.** Splitting off derive would make one output
  format of one command depend on a second feature.
- **`geojson` does not include `transform`.** Both need the code that resolves
  way locations, so both compile it. Sharing code internally is no reason to
  tie the features together in public.
- **The default stays.** With it, only people who turned defaults off and
  still use the gated parts have to act. An empty default would also break
  everyone who never chose. The argument for changing it is that one
  dependency that leaves defaults on turns everything on for a whole
  application. Look again before 1.0.

## Documented APIs come with it

The command functions are hidden from the docs (ADR-0012). Someone who enables
`subset` and cannot find extract in the documentation has been given nothing.
So 0.8.0 also documents the main entry points of each group, with their
options, results, errors and an example each. CLI plumbing stays hidden, and
the signatures may still change before 1.0.

This is the real design work here. The feature gates are mostly moving code. A
group ships when its entry points are documented, so one that is not ready
waits without holding up the others.

## Work

Done, on local main: KnorpelSenf's five commits from PR 5 with their author
kept, `cat` folded into `commands` (`e1afe723`), and tests for when a scope
drops its result and its body's captures (`ca4f10cf`). Then the helpers that
groups share moved to homes of their own, `geocode-builder` was split out of
`commands`, and the five command groups got their gates. Steps 1 to 6 were
these; the numbering below continues from them.

Still to do:

7. Design and document the entry points of each group.
8. Check every feature alone, scoped to the library: any crate that asks for
   `commands` hides the problem. Each group, and `osc`, passed clippy, rustdoc
   and its tests alone when it was gated, but only by hand: no sweep holds the
   five groups, and `osc` alone is only linted, at the gate. Settled with the
   spar partner (session `01a2ae22-baac-7f03-b26d-508eca01d76c`):
   - One tested `[[check]]` sweep each for `osc`, `changes`, `subset`,
     `transform`, `inspect` and `geojson`: library only, no hook cfg, at the
     gate only, and named in the gate profile's sweep list too. Library-only
     lint sweeps for `hotpath` and `hotpath-alloc`, which have none.
   - Combinations as lint sweeps: `changes` with `geocode-reader`, `subset`
     with `geojson`, `transform` with `geojson`.
   - No sweep for `commands` alone (`[member_check]` builds that) nor for all
     eight without it. That they are the same build rests on `commands` having
     no privileges, so hold that instead: a source-policy test that `default`
     is `commands` alone and `commands` is exactly the features, with no
     dependency of its own, and a rule that no gate in the library's source
     names `commands` or `default` outside the dead-code allowance.
   - Library test modules still sit on `commands`. Gate each on exactly the
     groups it drives, so that single-group files run in the single-group
     sweeps. Files of several groups need all of theirs; keep the narrower
     gates inside `corrupt_input`, `edge_cases`, `geocode_index` and
     `publication` (one cat test, so `transform`); `cancel`
     stays on `commands`, as it is the whole inventory (its
     `not(feature = "commands")` stubs cannot compile). `stale_way_blobs`
     needs `osc`, `process_nofile` needs `transform`, `fault_geocode_*` need
     `geocode-builder`.
   - A small integration test of `osc` alone: plain, gzip and malformed input.
     `osc_parser_parity` drives merge-changes too, so it is `changes`.
   - A `[[dependency_rule]]` with `sweep = "minimal"` over normal and build
     edges that forbids every optional crate, and a source-policy test that
     its list equals the manifest's optional dependencies.
9. Narrow the crate-wide `allow(dead_code)` for builds without `commands`.
   Without it, a build with no features reports several hundred items, nearly
   all in modules that several jobs share, so gating each is not the way.
   Settled: drop the crate-wide line and put the same `cfg_attr` on the
   declarations of the shared leaf modules (in `lib.rs`, `read/mod.rs`,
   `write/mod.rs`, `scan/mod.rs`, `commands/mod.rs`), so that a module of one
   job, and any new one, is checked in every build. Not on `read` or `write`
   themselves: an allowance reaches every child, `read/pipeline/pair.rs`
   inside `pipeline` among them. The `osc` module needs work first: under
   `osc` alone its writer, `sorted` and what only they use are dead, and
   belong to `changes` (`osc/xml_parse.rs` names `osc::write::OwnedMetadata`;
   keep one metadata scan). The per-item allowances in `read/blob.rs` and
   `read/frame.rs` go or move the same way.
10. Replace ADR-0011 and revise ADR-0012. Settled: a new ADR supersedes 0011
    (a feature is a consumer's job, `commands` is their sum, no feature per
    command). 0012 keeps `doc(hidden)` for plumbing, says that it hides from
    the documentation and is no visibility boundary, and reverses two rulings:
    that the 1.0 API freeze triggers documenting the entry points, and that a
    separate commands crate is the eventual shape.
11. Docs: LIBRARY.md with the read and write declaration beside the default
    one, the install guide, AGENTS.md, `reference/pipeline.md` (stale on both
    consumers), and docs.rs settings so gated public APIs render.
12. Changelog: the features, and what to add if a build with defaults off
    breaks. No compile time figures.

## Left out

- Separate read and write features.
- A public OSC writer. Ours is internal, and `osc` promises reading only.
- Several published crates.

## Known so far

- PR 5's thread change showed no slowdown in reading, copying or applying a
  diff (greater-london and denmark, bygg, `7785aa1d` against `7e0e8d6e`,
  2026-12-25).
- Reading PR 5 turned up no bugs, and neither did the gate. Two of the five
  commits, `6dedd05c` and `752ab565`, fail `brokkr check` on their own with an
  unused `memmap2`; `db18a9f1` fixes it. That matters only when bisecting.
- We know of no library user for `subset`, `inspect` or `geojson` yet. Many
  projects run osmium for what `subset` does.
