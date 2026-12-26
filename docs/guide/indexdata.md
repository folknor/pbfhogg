# Indexdata

## What is indexdata?

pbfhogg embeds additional metadata in BlobHeader fields that standard PBF readers silently skip (per protobuf wire format rules for unknown fields). This metadata enables commands to classify and filter blobs without decompressing them, which is the key to pbfhogg's performance on large files.

There are two types of embedded metadata:

### Indexdata (BlobHeader field 2)

A 42-byte fixed-size blob per BlobHeader containing:

- **Element type** (`ElementKind`) - whether the blob contains nodes, ways, or relations
- **ID range** - minimum and maximum element ID in the blob
- **Spatial bounding box** - min/max latitude and longitude in decimicrodegrees (`i32` coordinates)

The leading byte is a format version. All of these are read: v1 (`0x01`, 26 bytes, no
bbox), v2 (`0x02`, 42 bytes, "no bbox" spelled as four zero words) and v3
(`0x03`, 42 bytes, current). v3 differs from v2 only in how an absent bbox is
encoded - as an inverted, unconstructible box rather than as zeros, which are
also the exact bbox of a blob at (0, 0). New files are written as v3; existing
v1 and v2 files keep working unchanged. The reverse direction degrades
gracefully: a pbfhogg release older than the v3 bump does not recognise `0x03`
and treats a v3 file as unindexed - output stays correct, but on the slower
full-decode paths (or with `--force` where indexdata is required).

A fourth, v4 (`0x04`, 42 bytes), has the v3 layout and is written only for a
node blob of a history file whose bbox leaves out a deleted node's position.
A deleted node (`visible` false) has no location; osmium stores it at its
undefined location, 214.7 degrees on both axes, and a box stretched over that
would meet almost every region. A v4 box covers the blob's visible nodes, a v3
box every node, so files without deleted nodes are indexed exactly as before.
A pbfhogg release older than v4 cannot read such a blob's index. It treats a
file mixing v3 and v4 blobs as partially indexed, which its commands that rely
on indexdata refuse, `--force` or not, and a file whose data blobs are all v4
as unindexed.

This enables O(1) blob classification. For example, `apply-changes` determines which blobs are affected by a changeset by comparing ID ranges, passing through unaffected blobs as raw bytes without decompression.

### Tagdata (BlobHeader field 4)

A variable-length blob containing the set of unique tag key strings present in the blob. Wire format: version byte (`0x01`) + key count (`u16` LE) + repeated `[key_len (u16 LE) + key_bytes]`. The keys are strictly ascending by byte value (so each appears once) and the last one ends the field. That is the only encoding readers accept: tagdata out of order, with a repeated key, or with bytes after the last key is treated as absent and the blob is decoded, and `check --index` reports it as malformed.

This enables `tags-filter`, `inspect tags` and filtered reads to skip decompression of blobs that provably lack required tag keys. For example, `tags-filter highway=primary` skips all blobs without a `highway` key.

## Verifying indexdata

Neither field is signed or checked by the format, and every fast path above
believes them, as do the commands that require sorted input of the header's
`Sort.Type_then_ID` flag. A file whose claims are false is outside what
pbfhogg promises to handle: commands may produce wrong output from it and
report success. pbfhogg's own writer produces honest metadata, and `cat`
derives it from the payload for every blob it indexes (a blob that already
carries indexdata that a reader takes is passed through as it is). For a file from elsewhere,
`pbfhogg check --index --ids` is the admission test: `--index` decompresses
every blob and diffs what it finds against what the header claims, and
`--ids` checks ID and type order. Either exits `1` on a disagreement.
[`check --locations`](../cli/commands.md#inline-location-verification) checks
the `LocationsOnWays` declaration within its documented limits.
See [check](../cli/commands.md#check) and the
[indexdata trust model](https://github.com/folknor/pbfhogg/blob/main/reference/indexdata-trust.md)
for which command believes which claim, what a false one costs, and what no
check covers.

## Generating indexed PBFs

Use `pbfhogg cat` without a `--type` flag:

```sh
pbfhogg cat input.osm.pbf -o indexed.osm.pbf
```

The passthrough path adds indexdata via decompress+scan without re-compressing blobs. The added metadata increases the file size; the amount depends on the input's blob sizes and tag keys. Passthrough uses buffered I/O.

For recorded cat measurements and their workload details, see the
[performance records](https://github.com/folknor/pbfhogg/blob/main/reference/performance/cat.md).

When `cat` is invoked with a `--type` flag (e.g., `cat -t way`), an indexed blob of the selected kind is copied raw on the strength of its indexdata, one of another kind is skipped, and a blob without indexdata (under `--force`) is decoded and re-encoded with fresh indexdata.

## Which commands require indexdata?

These commands will error if the input PBF lacks indexdata:

- `apply-changes` - blob classification for merge
- `sort` - blob-level permutation for sorted inputs (not with `--distrust-metadata`, which decodes every blob)
- `add-locations-to-ways` - parallel node index building, blob passthrough
- `extract` (complete-ways and smart strategies) - spatial blob filtering
- `tags-filter` - skips blobs of element types a pass does not need (skipping blobs that lack the required tag keys reads tagdata, which works without indexdata)
- `getid` - skips blobs whose ID range has no intersection with requested IDs
- `cat --type` (with or without `--clean`) - skips non-matching blob types entirely (except `--type node,way,relation`, which skips nothing and does not refuse)
- `cat --dedupe` - blob-level overlap planning and merging
- `repack`, and `degrade` on its decode path (`--unsort`, `--unsort-intra`, `--strip-locations`, `--drop-ids`; its header-only flags never refuse) - per-kind blob schedules
- `inspect tags` with `--type`, or with expressions that together leave some element type out - skips blobs of the other types
- `inspect --nodes` - node coordinate analysis
- `build-geocode-index` - multi-pass pipeline with type filtering (escape differs, see below)
- `renumber` - per-blob kinds for routing, and node and way blob element counts for ID assignment (no escape, see below)

The escape, and whether a command refuses at all, is decided per command:

- `build-geocode-index` refuses unindexed input unless `--allow-unindexed` is
  passed. Its `--force` is a legacy shorthand that grants both
  `--allow-unindexed` and `--overwrite`.
- `renumber` has no escape. It routes each blob by its indexdata kind and
  reads each node and way blob's element count from indexdata to assign new
  IDs without a decode pass, so its header scan refuses the
  input if any data blob lacks indexdata.
- `getparents` and `check` do not refuse a wholly unindexed input:
  `getparents` uses indexdata only to pass over the blobs that cannot hold a
  match, reads every unindexed blob, and notes that it could not skip them;
  `check`
  (`--ids` and `--refs`) reads each unindexed blob once and judges every
  element kind it holds in that one read. `check --refs` reads a blob again
  only where a reference missed in that read: its target not yet read (an
  unsorted file), an ID above the range the check sized from the file, or
  a reference that is missing in fact.
- `tags-filter` asks for indexdata only when it would use it: not with
  `--invert-match` or `--distrust-metadata`, not with `-R` when its
  expressions together name every element type (that single pass then skips
  blobs on tagdata alone), nor on OSC input.
- `inspect tags` without `--type` and without a kind-restricting expression
  does not refuse: it schedules every blob whether or not it is indexed.
- `cat --clean` without `--type` does not refuse: it decodes every blob
  exactly once whether or not it is indexed, so indexdata would save it
  nothing.

The full per-command table, with the modes where `--force` itself is
refused, is in the
[CLI reference](../cli/commands.md#proceeding-without-indexdata).

Except for renumber's scan, the check reads only the first data blob's
header. It is not a whole-file validation: a file whose first data blob is
indexed passes it even if later blobs are not. Such a partially indexed file
(indexdata on some data blobs and not others, in either order) is refused by
every command except `cat`, `sort --distrust-metadata`, `check` and `inspect`, once its reads
have met both kinds of blob, with the missing-indexdata error located at the
first data blob without indexdata and this advice:

```sh
pbfhogg cat input.osm.pbf -o indexed.osm.pbf
```

`--force` does not lift that refusal, and it holds whether or not a command
would have used the indexdata: `getid`, `getparents`, `tags-filter` (with
`-R`, `--invert-match` and `--distrust-metadata` too), `time-filter` and
`export` refuse it like the rest. If the first data blob is the unindexed
one, a command that asks for indexdata refuses the file as unindexed first;
with `--force` it then stops at the partial refusal. `pbfhogg cat` indexes
every blob of such a file, and no `cat` mode refuses it for being indexed in
part alone: `--type`, `--clean` and `--dedupe` decode or scan each blob that lacks indexdata, so
they write the same elements as from the file fully indexed. What `cat` can still
refuse is a blob that no index can describe: under `--reindex` always, otherwise
if its ways would lose what the header declares about them. `sort --distrust-metadata`
takes that one. `--type` also refuses a blob without indexdata whose ways would
lose that, until plain `cat` has indexed the file. Indexdata that cannot be read, or that no blob can be true to
(such as a claim of no elements), counts as none in all of this. `check --index`
reports the file as a violation, and `inspect` describes it. `check`'s
other checks (`--ids`, `--refs`, `--locations`) do not run over it either,
but stop and fail the file (exit 1) instead of refusing it, so `check
--index --ids` still prints the index report beside the stopped ID check.

## The --force flag

For the other commands in the list above, pass `--force` to skip the indexdata
check and proceed with a raw (non-indexed) PBF:

```sh
pbfhogg sort raw-input.osm.pbf -o sorted.osm.pbf --force
```

Commands will work but use slower fallback paths: they decompress the blobs indexdata would have let them skip (by element type, ID range or node bounding box) or copy whole, and find out what each holds by decoding it. Every filter still applies to every decoded element; only the blob-level shortcuts are lost. `--force` is not a universal escape: see the exceptions above.

The recommended workflow is to generate an indexed PBF once with `pbfhogg cat`, then use it for all subsequent operations.

## How it works

The PBF format structures data as a sequence of blobs, each containing a `BlobHeader` followed by compressed data. pbfhogg writes two additional fields into the `BlobHeader`:

1. After writing a `PrimitiveBlock` to a blob, `PbfWriter` scans the serialized bytes to extract element type, ID range, and bounding box, then writes this summary as field 2 of the `BlobHeader`.
2. Tag keys are collected from the block's string table and written as field 4 of the `BlobHeader`.

On the read side, `BlobReader` parses these fields from the `BlobHeader` before touching the compressed blob data. Commands use this metadata to decide whether to decompress a blob, pass it through as raw bytes, or skip it entirely.

## Compatibility

Indexdata and tagdata are transparent extensions. The protobuf wire format specification requires parsers to silently skip unknown fields, so any standard PBF reader (osmium, osm2pgsql, Planetiler, etc.) can read indexed PBFs without modification. No `optional_features` header declaration is added.

PBFs from other tools (without indexdata) are fully supported by pbfhogg - they just don't benefit from the fast classification paths. Blobs without tagdata always pass tag filters (conservative behavior).

## Checking for indexdata

Use `inspect --indexed` to check whether a PBF has blob-level indexdata:

```sh
pbfhogg inspect --indexed denmark.osm.pbf
```

Exit code 0 means indexed, exit code 1 means not indexed. This is useful in scripts to decide whether to run `cat` first.

The answer comes from the first data blob only, the same probe the commands
above use: a file whose first data blob carries indexdata reports indexed even
if later blobs do not, and a file with no data blobs reports indexed (no blob
lacks indexdata). `check --index` reports a partially indexed file as a
violation when a blob with readable indexdata and a data blob with no
indexdata are both present, regardless of whether the unindexed blob is
empty, mixed-kind or indexable.
