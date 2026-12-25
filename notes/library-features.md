# Library features for 0.8.0

Goal: someone can say in `Cargo.toml` what their application does and get that,
without unrelated parts. A feature is a job a consumer comes to do, not a
command, and not a piece of our internals.

In 0.7, turning the default `commands` off still compiles most commands. PR 5
(KnorpelSenf) made it a real gate, and is now on local main with `osc`,
`geocode-reader` and `commands`; `geocode-builder` and the command groups
followed. The entry points of `changes` and `subset` are documented, in
`pbfhogg::changes` and `pbfhogg::subset`, and those of cat, sort and renumber in
`pbfhogg::transform`. The others are not yet.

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
These were steps 1 to 6 and 8 to 10. Of step 7, `changes`, `subset` and the
first half of `transform` are done.

Still to do:

7. Design and document the entry points of repack, degrade and
   add-locations-to-ways, then of `inspect` and `geojson`, one group at a time.
   ADR-0012 has the shape they share, and `crates/lib/src/changes.rs`,
   `subset.rs` and `transform.rs` are the examples to follow. The first three
   go into `pbfhogg::transform`, which has cat (as `concatenate`, `merge` and
   `reindex`), `sort` and `renumber`: add them to its table, and look over what
   it says about all operations, such as that `direct_reads` can be refused.
   `degrade` makes files for tests; whether a library documents that at all is
   part of the design. For each group:
   - add the public module named after the feature, make the group's modules
     in `commands` private to the crate, and drop their re-exports from the
     crate root; the last group makes `commands` itself private and finds a
     hidden home for what the CLI still takes from it (the parsers of
     extract's config file and of ID arguments and files are hidden
     re-exports of `subset`);
   - mark result structs `#[non_exhaustive]` and keep in them nothing that
     only a printer needs; options structs are not marked, so that
     `..Default::default()` works;
   - put `HeaderOverrides` into the options of each operation that writes a
     PBF and can change its header, as a field `header`;
   - replace `WriteOptions` by the fields ADR-0012 names, each operation taking
     only those it gives an effect: `compression`, `backend`, `direct_reads`
     and `allow_unindexed` (now `force`). `ApplyChangesOptions` is the example.
     The last group
     that writes a PBF deletes `WriteOptions`, which the join shared by
     add-locations-to-ways and export (`JoinOptions`) holds too;
   - use the same names where nothing is written: `inspect`'s `direct_io` and
     `force` become `direct_reads` and `allow_unindexed`. `distrust_metadata`
     of `inspect` becomes `distrust_blob_indexes`, as in
     `FilterByTagsOptions`;
   - take one element as an `ElementId`: `inspect` can show one, and takes a
     kind and a number;
   - document `direct_reads` only where element data is read directly on some
     route, and say which reads are not. By a first reading, not checked route
     by route, repack has no such route. Elsewhere the field stays, hidden
     from the docs, since `--direct-io` needs it and later passes will take
     it. The I/O capability matrix (`crates/cli/src/io_reach.rs`) is by
     command, not by operation;
   - take `TagExpression`s where an operation takes expressions as text. The
     type documents the syntax; the operation says what an empty list means;
   - hide summary printers and argument parsing from the docs, and take the
     names of commands and flags out of the public text.

   The gate runs the examples with each feature alone, so one that leans on
   another group fails there and only there.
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
