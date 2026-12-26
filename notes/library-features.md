# Library features for 0.8.0

Goal: someone can say in `Cargo.toml` what their application does and get that,
without unrelated parts. A feature is a job a consumer comes to do, not a
command, and not a piece of our internals.

In 0.7, turning the default `commands` off still compiles most commands. PR 5
(KnorpelSenf) made it a real gate, and is now on local main with `osc`,
`geocode-reader` and `commands`; `geocode-builder` and the command groups
followed. The entry points of all five groups are documented, in
`pbfhogg::changes`, `subset`, `transform`, `inspect` and `geojson`.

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
`commands`, and the five command groups got their gates. Then every
feature `commands` sums got a sweep that builds and tests the library with it alone, the test modules
moved from `commands` to the groups they drive, and the `features` rule in
`crates/source-policy` holds that no feature brings another unannounced, that
`commands` is only their sum, and that a build without features has no
optional crate. Partial builds now allow dead code on shared leaves.
Where a shared module has children of its own, only the individual items
get the allowance so new children and single-group code stay checked.
The OSC writer, sorted overlay and batch replay compile with `changes`,
sharing the metadata scan with `osc`. ADR-0031 supersedes ADR-0011 and
ADR-0012 now ties entry point documentation to shipping each group.
These were steps 1 to 6 and 8 to 10. Of step 7, the entry points of all groups
are designed and documented, in the shape that ADR-0012 has. `degrade` has no
documented function (ADR-0012).

Still to do:

7. Make `commands` private to the crate. All five groups have their public modules,
   and only the timestamp parser below still has a caller through `pbfhogg::commands`. It
   needs a hidden home. What there is:
   - `parse_rfc3339_utc` and `TimestampError`, re-exported by `commands/mod.rs`
     from the private `timestamp.rs`. The CLI's `parse_timestamp` is the one caller
     through `pbfhogg::commands`;
   - `has_indexdata`, `has_indexdata_in` and `has_tagdata`, which `commands/mod.rs`
     also re-exports. They have hidden paths at the crate root, from `read::probe`,
     and nothing needs the second;
   - comments and test fixtures that spell the path: the module docs of
     `cli_degrade` and `cli_repack`, and the parser path in
     `crates/source-policy/src/rules/test_imports.rs`.

   `cancel.rs` in the library's tests reads the declarations in
   `commands/mod.rs`, public ones and `pub(crate)` ones, as its inventory. None
   is `pub` any more. If the search for public ones goes, the inventory still has to
   notice one that is added, or refuse it. `mod commands` in `lib.rs` keeps its gate on the
   five groups, and loses `#[doc(hidden)]`.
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
