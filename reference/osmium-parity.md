# Migrating from osmium-tool to pbfhogg

This guide maps osmium-tool commands and flags to their pbfhogg equivalents.
If you're already familiar with osmium, you should feel at home - most commands
have the same names and flags, with a few consolidations that reduce the total
command count.

## Quick reference

The table maps each osmium command to its pbfhogg counterpart and notes
what to expect when migrating. An empty note does not mean identical
behaviour: deliberate behavioural differences, for these commands too, are
recorded in [DEVIATIONS.md](../DEVIATIONS.md).

| osmium | pbfhogg | Migration notes |
|--------|---------|--------------|
| `cat` | `cat` | |
| `sort` | `sort` | |
| `extract` | `extract` | `--strategy` replaced by `--simple` / `--smart` flags; membership per strategy in [DEVIATIONS](../DEVIATIONS.md#extract-per-strategy-membership-against-osmium) |
| `tags-filter` | `tags-filter` | Also handles OSC input (see below) |
| `getid` | `getid` | pbfhogg also accepts named type/ID forms; bare IDs need `--default-type`. Use `inspect --show <TYPE_ID>` to display one element by ID. |
| `getparents` | `getparents` | Bare IDs need `--default-type` in pbfhogg |
| `renumber` | `renumber` | |
| `add-locations-to-ways` | `add-locations-to-ways` | |
| `time-filter` | `time-filter` | One cutoff required. Osmium also accepts no timestamp (now) or two (a range) |
| `diff` | `diff` | Content equality instead of version ordering (see [DEVIATIONS](../DEVIATIONS.md#diff-content-equality-vs-version-ordering)) |
| `apply-changes` | `apply-changes` | |
| `merge-changes` | `merge-changes` | Delete locations ([DEVIATIONS](../DEVIATIONS.md#merge-changes-and-tags-filter-osc-a-deleted-nodes-location-is-both-coordinates-or-neither)) and empty metadata attributes ([DEVIATIONS](../DEVIATIONS.md#merge-changes-and-tags-filter-osc-an-explicit-empty-metadata-attribute-is-written-back)) are written differently; OSC input is read more strictly ([OSC input entries](../DEVIATIONS.md#osc-input-the-root-level-is-stricter-than-libosmium) and the other "OSC input" entries) |
| `export` | `export` | Fixed area rule and property model, not osmium's configurable export rules - see `export: area detection and property model` below |
| `fileinfo` | `inspect` | Different name, more capabilities |
| `check-refs` | `check --refs` | Consolidated into `check` |
| `merge` | `cat --dedupe` | Consolidated into `cat` |
| `derive-changes` | `diff --format osc` | Consolidated into `diff` |
| `removeid` | `getid --invert` | Consolidated into `getid` |
| `tags-count` | `inspect tags` | Consolidated into `inspect` |

## export: area detection and property model

osmium's `export` reads a user-supplied JSON config that can override
per-element geometry type, property inclusion, and area classification.
pbfhogg's `export` has no config file - the rules are fixed:

- **Area detection** (`is_area_tags` in
  `crates/lib/src/commands/export/geometry.rs`): a way becomes a `Polygon`
  only if it is closed (`first ref == last ref`, at least 4 refs) AND its tags pass the area
  heuristic - `area=no` always disqualifies; otherwise `area=yes` or the
  presence of any of `building`, `landuse`, `natural`, `leisure`,
  `amenity`, `boundary`, `waterway` (`AREA_KEYS`) qualifies. Every other
  way (open, or closed but untagged for area) becomes a `LineString`.
  Area classification is by node refs; the serialized ring is closed
  geometrically, gaining a closing position when the first and last
  node locations differ. Polygon exterior rings are re-wound
  counterclockwise (`way_shape`'s signed-area check, computed
  exactly on the emitted seven-decimal coordinates). A ring whose
  signed area at emitted precision is zero (collinear, collapsed by
  rounding, or a self-intersecting ring whose lobes cancel exactly) is
  skipped and counted as an invalid way, not emitted as a degenerate
  polygon. Self-intersection is not otherwise checked.
- **Coordinate domain** (`Positions::push` in `geometry.rs`): a node or way
  with any emitted position outside longitude -180..=180 or latitude
  -90..=90 is skipped and counted (invalid nodes, invalid ways), judged on
  the seven-decimal text written. osmium likewise drops and counts an
  element whose `Location::lon()`/`lat()` throws `invalid_location`;
  osmium judges the stored int32 decimicrodegree, pbfhogg the emitted
  rounding of the exact value, which agree except within half a
  decimicrodegree of an edge.
- **Property model** (`crates/lib/src/commands/export/properties.rs::write_properties`):
  every feature gets `@id` and `@type`. `--metadata` adds `@version`,
  `@timestamp` (an RFC 3339 UTC string where osmium writes integer seconds), `@changeset`, `@uid`, `@user`, `@visible`
  when present on the source element. Remaining OSM tags are emitted as
  properties in source order, first-occurrence-wins on a duplicate key,
  filtered by `--properties` (whitelist) when given, and skipped
  entirely if the key is a reserved name (the tag is dropped, not renamed
  or errored): `@id` and `@type` always, and the six metadata names under
  `--metadata` whether or not the element carries the field. Other
  `@`-prefixed keys are not reserved. osmium likewise drops, on every
  object, a tag named like any attribute property it is configured to
  write.

There is no equivalent to osmium's config-driven per-element overrides;
every input is classified by the same fixed rule.

## Consolidated commands

pbfhogg merges several osmium commands that do closely related things. The
underlying functionality is identical - only the CLI entrypoint changed.

### check-refs is now `check`

pbfhogg's `check` command validates both ID integrity and referential integrity
in a single pass by default.

```
# osmium
osmium check-refs input.pbf
osmium check-refs -r input.pbf

# pbfhogg
pbfhogg check input.pbf                          # runs both ID + ref checks
pbfhogg check input.pbf --refs                   # ref check only (same as osmium check-refs)
pbfhogg check input.pbf --refs --check-relations # same as osmium check-refs -r
pbfhogg check input.pbf --refs --show-ids        # show missing refs (n123 in w456)
pbfhogg check input.pbf --ids                    # ID uniqueness/ordering only
pbfhogg check input.pbf --json                   # machine-readable output
```

**Counting difference:** For missing node refs in ways and missing
relation-to-relation members, osmium reports the number of broken references
(occurrences), while pbfhogg reports unique missing IDs with the occurrence
count in parentheses when they differ: `Missing node refs in ways: 1 (2
references)`, `Missing relation members: 706 (777 references)`. Both tools
find the same set of missing IDs.

### removeid is now `getid --invert`

```
# osmium
osmium removeid -o out.pbf input.pbf n123 w456

# pbfhogg
pbfhogg getid --invert -o out.pbf input.pbf n123 w456
```

All ID source flags (`-i`, `-I`, `--default-type`) work in both normal and
inverted mode. The getid-only flags (`-r`, `-t`, `-v, --verbose`) are not
available with `--invert`.

### derive-changes is now `diff --format osc`

```
# osmium
osmium derive-changes old.pbf new.pbf -o changes.osc

# pbfhogg
pbfhogg diff --format osc old.pbf new.pbf -o changes.osc
pbfhogg diff --format osc old.pbf new.pbf -o changes.osc --increment-version
pbfhogg diff --format osc old.pbf new.pbf -o changes.osc --update-timestamp
```

Text diff (the default `--format text`) and OSC diff have separate flag sets.
Text-only flags (`-c`, `-v`, `-s`, `-t`) are rejected with `--format osc`,
and vice versa for `--increment-version` / `--update-timestamp`. The global
`-q` works with both: a quiet text diff answers by exit code alone, a quiet
OSC diff still writes its `-o`.

**Changes by content:** pbfhogg's `diff --format osc` decides what changed by
content, not by version and timestamp as osmium's `derive-changes` does, and
roundtrips content - applying the derived OSC to the old PBF gives a file
`diff` finds identical to the new PBF (metadata, which `diff` ignores, is
outside that check). Both tools write a delete for every object only the old
file holds (see [DEVIATIONS](../DEVIATIONS.md#derive-changes-changes-are-decided-by-content-not-version)).

### merge is now `cat --dedupe`

osmium's `merge` (sorted k-way merge with dedup) is `cat --dedupe` in pbfhogg.
Plain `cat` remains concatenation without dedup, just like osmium's `cat`.
Among copies of one type, ID and version, pbfhogg keeps the earliest input's
and never reads the timestamp, where osmium keeps the later timestamp; and
pbfhogg does not refuse a repeated ID and version inside one input.

```
# osmium
osmium merge -o merged.pbf a.pbf b.pbf c.pbf

# pbfhogg
pbfhogg cat --dedupe -o merged.pbf a.pbf b.pbf c.pbf
```

All inputs must be sorted. Unsorted input is a hard error - run `pbfhogg sort`
first if needed.

### tags-count is now `inspect tags`

```
# osmium
osmium tags-count input.pbf highway
osmium tags-count -t way -s count-desc --min-count 100 input.pbf

# pbfhogg
pbfhogg inspect tags input.pbf highway
pbfhogg inspect tags input.pbf -t way --sort count-desc --min-count 100
```

pbfhogg gives each short flag one meaning across all subcommands (see
`docs/cli/commands.md`, "Short flags"), so several of osmium's
per-command shorts are long-only here and refuse naming the long flag:
`tags-count -s` is `--sort`, `tags-filter -i` / `-t` are `--invert-match` /
`--remove-tags`, `getid -t` is `--remove-tags`, `getparents -s` is
`--add-self`, `renumber -s` is `--start-id`, `extract -c` is `--config`,
`cat -c` is `--clean`, and `fileinfo -e` (pbfhogg `inspect`) is `--extended`.

The rows are osmium's: no expression and an expression without `=` count
keys, an expression with `=` counts key=value pairs, a tag both select counts
in both rows, and the counts, thresholds and row order match. What differs is
the quoting of the text (JSON string literals, where osmium doubles quotes),
`-e FILE` with no positional expression (osmium adds every key; pbfhogg counts
only the file's expressions), and the order of keys holding a NUL byte
(DEVIATIONS.md, "tags-filter and inspect tags: expression-syntax edge cases").

### tags-filter-osc is now `tags-filter --input-kind osc`

pbfhogg auto-detects OSC vs PBF input by content sniffing and file extension,
so in most cases you don't need to specify `--input-kind` at all.

```
# osmium (separate command)
osmium tags-filter -o out.osc changes.osc.gz highway=primary

# pbfhogg (same command, auto-detected)
pbfhogg tags-filter -o out.osc changes.osc.gz highway=primary

# explicit override if needed
pbfhogg tags-filter --input-kind osc -o out.osc changes.osc.gz highway=primary
```

OSC mode always preserves deletions: every delete, and every create or modify
with `visible="false"`. PBF-only flags (`-R`, `-i`, `-t`) are rejected in OSC
mode.

### fileinfo is now `inspect`

```
# osmium
osmium fileinfo input.pbf
osmium fileinfo -e input.pbf
osmium fileinfo -g header.boxes input.pbf
osmium fileinfo -j input.pbf

# pbfhogg
pbfhogg inspect input.pbf
pbfhogg inspect --extended input.pbf
pbfhogg inspect -g header.bbox input.pbf
pbfhogg inspect --json input.pbf
```

pbfhogg's `inspect` also includes capabilities not in osmium:

- `--indexed` - check if a PBF has blob-level indexdata (exit code 0/1)
- `--nodes` - coordinate statistics for compression analysis
- `--anomalies` - highlight unusual blocks

## Flag differences

Most flags are identical between osmium and pbfhogg. Here are the differences
worth knowing about.

### Different flag names

| osmium | pbfhogg | Commands |
|--------|---------|----------|
| `-t, --object-type` | `-t, --type` | cat, diff, inspect tags, check |
| `--strategy simple\|complete_ways\|smart` | `--simple` / `--smart` (default: complete) | extract |
| `-O, --overwrite` | `-O, --overwrite`, as in osmium: an existing output is refused without it. Unlike osmium a symlink is refused even with it | every command with an output |
| `-p, --polygon` (accepts `.poly`, GeoJSON, or OSM file) | `-p, --polygon` (GeoJSON only: bare Polygon/MultiPolygon geometry, Feature, or FeatureCollection - every feature, unioned, where osmium takes the first; Osmosis `.poly` files are not accepted. Each ring needs at least three positions and a non-zero area, and each coordinate must lie in the WGS84 domain before rounding; an open ring is closed implicitly; a polygon may cross the antimeridian. Membership is osmium's integer rule; see [DEVIATIONS](../DEVIATIONS.md#extract-polygon-input-beyond-osmium)) | extract |

### Flags pbfhogg doesn't have

These osmium flags have no pbfhogg equivalent:

| Flag | Reason |
|------|--------|
| `-F, --input-format` | pbfhogg is PBF-only by design |
| `-f, --output-format` | PBF output only (except `diff --format osc` and `merge-changes`) |
| `-v, --verbose` | No general verbose flag. `getid -v` reports IDs and `diff -v` shows change details |
| `--progress` / `--no-progress` | No progress bars |
| `--fsync` | Always enabled (no flag needed) |
| `-H, --with-history` | No such switch. `time-filter` reads history files |
| `--buffer-data` | Pipelined writer handles buffering internally |
| `extract -S, --option` | Strategy options are fixed: complete-ways always includes parent relations (osmium's `relations=true`), smart completes `multipolygon` and `boundary` (osmium's `types=multipolygon,boundary`), with no `complete-partial-relations` or `tags` filter. See [DEVIATIONS](../DEVIATIONS.md#extract-per-strategy-membership-against-osmium) |
| `--index-type` | `auto` (default; runtime routing between the other two, see [add-locations-to-ways](pipeline.md#add-locations-to-ways)), `sparse`, `external` (bounded-memory join with sequential I/O). Different valid values from osmium's `-i, --index-type`. |

### Flags only pbfhogg has

| Flag | Commands | Purpose |
|------|----------|---------|
| `--force` | Most commands | Run without indexdata (slower fallback) |
| `--direct-io` | Most commands | Bypass page cache via O_DIRECT |
| `--io-uring` | apply-changes, cat (plain passthrough and --dedupe), sort, repack, degrade | io_uring output I/O |
| `--compression` | Most write commands | `none`, `zlib` (default), `zstd`, with optional level (`zlib:9`) |
| `--generator` | Most write commands | Set writing program name in output header |
| `--output-header` | Most write commands | Set replication header fields |
| `--json` | inspect, check | Machine-readable output |
| `--index-type` | add-locations-to-ways | `auto` (default), `sparse`, `external` (different values from osmium's `-i`) |

## Commands pbfhogg doesn't have

| osmium command | Status |
|----------------|--------|
| `changeset-filter` | Not planned. Changeset processing is a niche use case. |
| `create-locations-index` / `query-locations-index` | Not needed. pbfhogg builds indexes in-memory via anonymous mmap. |
| `show` | No equivalent. Osmium pages through the file in a text format. |

## apply-changes: permissive missing-element semantics (parity)

Both tools silently tolerate the missing-element edge cases in
`apply-changes` - with one deliberate exception: under
`--locations-on-ways`, an unresolvable node reference of a way the OSC
creates or modifies is a hard error in pbfhogg (last table row; see
`DEVIATIONS.md`). The other rows are
positive parity - users migrating from osmium can rely on the same
behaviour, no flag required in either tool.

| OSC op | Element state in base | Outcome (both tools) |
|---|---|---|
| `<create>` on existing ID | present | Silent overwrite (treated as modify). Base record is replaced with the OSC record. |
| `<modify>` on absent ID | absent | Silent insert (treated as create). OSC record is written. |
| `<delete>` on absent ID | absent | Silent no-op. |
| node ref of a way the OSC creates or modifies, to an absent node | absent from base AND from OSC | pbfhogg under `--locations-on-ways`: fails without publishing output; `--ignore-missing-nodes` explicitly writes the `(0, 0)` placeholder instead. Without `--locations-on-ways`, the ref is written bare. osmium with `--locations-on-ways` keeps the location the OSC `<nd>` carried, normally libosmium's undefined location (decodes to `2147483647` on each axis), without warning. A base way the OSC does not modify cannot fail this way in either tool: a ref given no new location keeps its inline one. Relation members carry no locations and are never resolved. |

**Rationale (applies to both projects).** The motivating workload is
incremental-extract - region-extracted base PBF plus a full-planet
daily OSC, then re-extract by bbox. Such pipelines routinely
reference OSC elements (nodes outside the region, ways whose refs
extend outside the region) that are not in the base. That is why the
upsert / delete rows tolerate silently in both tools, and why osmium
also tolerates the missing-location case.

For the missing-location row pbfhogg's default differs deliberately:
`(0, 0)` is a real coordinate and cannot safely encode absence, so the
run fails instead. See `DEVIATIONS.md`.
`--ignore-missing-nodes` lets incomplete regional change streams through,
like osmium, but with a different placeholder: `(0, 0)`, where osmium
writes its undefined location.

**pbfhogg implementation anchors:**

- Upsert semantics: `crates/lib/src/commands/apply_changes/rewrite_block.rs`
  (the walker treats `diff.get_node/way/relation(id)` hits as
  replacements regardless of whether the ID was in base).
- Delete no-ops: arise naturally - the `deleted_nodes` /
  `deleted_ways` / `deleted_relations` sets are only consulted while
  walking base elements, so a delete of an absent ID has nothing to
  skip.
- `(0, 0)` fallback under `--locations-on-ways`:
  `crates/lib/src/commands/apply_changes/element_writes.rs` (search
  `unwrap_or((0, 0))`).
- `loc_missing` counter: defined in
  `crates/lib/src/commands/apply_changes/stats.rs`, computed in
  `crates/lib/src/commands/apply_changes/rewrite.rs` as the required-id total minus
  the merged coordinate map's unique key count
  (`barrier_loc_map_size`), and reported in the summary line by
  `ApplyChangesStats::write_summary`. Unique keys, not extracted-tuple counts:
  a duplicate base record must not pay for a genuinely absent id.

**osmium implementation anchors:**

- Without `--locations-on-ways`, `osmium apply-changes` runs
  `copy_first_with_id` plus `std::set_union` over reverse-version-sorted
  inputs to dedup by ID and merge, gated on `obj.visible()`. With it,
  `apply_changes_and_write` does the same merge in its own loop: it
  writes a change object only if it is visible and a base object only
  if no change object has its type and ID.
- `<delete>` entries arrive from the XML input format with
  `visible=false`, so both paths skip them on absent IDs with no error
  path.
- Under `--locations-on-ways`, `update_nodes_if_way` looks up coordinates via
  `location_index.get_noexcept(...)` followed by an
  `if (location.is_defined()) set_location(...)` guard, so a missing
  node falls through silently and the reference keeps the location it
  already had (for an OSC `<nd>`, normally the undefined location).

No `throw`, `std::cerr` warning, or validation is raised on any of
the four scenarios in the osmium apply-changes code path.

**Test coverage (pbfhogg):** `crates/cli/tests/cli_apply_changes_invariants.rs`
pins the three non-ALTW scenarios as regression anchors:
`modify_on_missing_id_silently_inserts`,
`delete_on_missing_id_is_noop`,
`create_on_existing_id_overwrites_base`. The refusal and the `(0, 0)`
fallback are pinned by
`merge_locations_on_ways_rejects_missing_node_unless_explicitly_ignored`
in `crates/cli/tests/cli_apply_changes.rs`. The fallback cannot match osmium
byte for byte, since osmium writes its undefined location there.

## Indexdata

pbfhogg can embed blob-level indexdata into PBF files, enabling fast
passthrough for commands like `apply-changes`, `sort`, and `extract`. This
has no osmium equivalent.

To create an indexed PBF:

```
pbfhogg cat input.osm.pbf -o indexed.osm.pbf
```

Commands that benefit from indexdata will error if it's missing. Use `--force`
to run anyway (slower). Check if a file is indexed:

```
pbfhogg inspect --indexed input.pbf    # exit code 0 = indexed, 1 = not
```
