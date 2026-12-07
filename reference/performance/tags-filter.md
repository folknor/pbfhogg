# Tags Filter

## Current baselines

### A sparse filter's walk probes beside its helpers (bygg, 2026-12-07, against `087cadf9`)

`tag-select --filter r/type=multipolygon --dataset germany --cache cold`,
matched `--rounds 4`: 2,588 ms to 2,466 ms, paired median -118 ms, faster in 4
of 4 (invocation `c94cc05e`). The schedule walk no longer reads dense windows
or advises ahead. See `read-pipeline.md`, "Header windows off beside the
helpers".

### Two-pass pass 1 on the header walk's stream (bygg, 2026-12-01, variant uncommitted against `c605f280`)

```sh
python3 scripts/evict_page_cache.py <input>   # cold cells only, before each
brokkr bench --iterations 1 --commit HEAD tag-select --dataset germany
brokkr bench --iterations 1 tag-select --dataset germany
```

A is `c605f280`: the run's one header walk completes, building the
catalog and pass 1's schedule, before pass 1 reads anything. B reads pass
1's blobs as the walk publishes them (`stream_catalog`), the catalog kept
on the walk's thread and the way-ref sets reserved from the file's size.
Indexed Germany, `w/highway=primary`: pass 1 reads only the 8,696 way
blobs (`tagsfilter_single_pass_schedule_blobs`), all after the node blobs.

| Order | Arm | Cache | Run | Wall |
|---|---|---|---|---:|
| 1 | A | cold | `d509bd7f` | 3169.1 ms |
| 2 | B | cold | `10db52f1` | 2745.2 ms |
| 3 | B | cold | `e4c90b1e` | 2727.7 ms |
| 4 | A | cold | `ba7a0ffd` | 3172.0 ms |
| 5 | A | warm | `1fa117b8` | 1929.8 ms |
| 6 | B | warm | `7c5566f8` | 1891.2 ms |
| 7 | A | warm | `529506a4` | 1900.3 ms |
| 8 | B | warm | `c4b40303` | 1891.8 ms |

Cold, B is 14% faster, although pass 1 reads no node blob: on a cold
file the walk over the way and relation tail is about a third of the
walk, and pass 1 fits behind it. Warm, within 2% (B ahead). Landed.

### Pass-2 dense replay without metadata for discarded rows (bygg, 2026-11-30, against `f48ba9a6`)

```sh
brokkr bench --iterations 1 --commit f48ba9a6 tag-select --dataset germany
brokkr bench --iterations 1 tag-select --dataset germany
```

The selective visitor replays a dense group through its last retained
node. It used to decode every row's `DenseInfo` on the way. It now reads
the rows without metadata and folds the group's metadata columns forward
only to the rows it keeps, without building the discarded ones. The same
visitor serves the extract write pass, getid and getparents.
Two-pass indexed Germany, `w/highway=primary`, interleaved, page cache
warm:

| Pair | `f48ba9a6` | Variant | Delta |
|---|---:|---:|---:|
| 1 | `0d85f5f9` 1,933 ms | `1d6cd924` 1,891 ms | -2.2% |
| 2 | `5ab94b85` 1,939 ms | `02ffcccb` 1,905 ms | -1.8% |
| 3 | `60f1d9f1` 1,948 ms | `c3fe3f40` 1,903 ms | -2.3% |

Median -1.9%, every pair faster. Kept. The tags-filter, extract,
multi-extract, getid-removeid and getparents verifiers passed on Denmark.

### Single-pass rejected dense rows keep their metadata (bygg, 2026-11-30, against `f48ba9a6`)

On `w/highway=primary`, single-pass filtering never iterates a dense node:
the dense loop runs only for node-admitting expressions or `-i`. On
`n/amenity`, a variant read dense rows without metadata and folded it
into kept rows only.

```sh
brokkr bench --iterations 1 tag-select --dataset germany --omit-referenced yes --filter n/amenity
```

| Pair | `f48ba9a6` | Variant | Delta |
|---|---:|---:|---:|
| 1 | `e710b0c6` 1,994 ms | `d25f90c8` 1,981 ms | -0.6% |
| 2 | `39e2086a` 1,974 ms | `785b202c` 1,873 ms | -5.1% |
| 3 | `deed23c2` 1,926 ms | `0dacccb1` 1,932 ms | +0.3% |

The pairs disagree in sign. The scan span averaged 17.1 cores in A and
16.4 in B, reading 4.25 GB: less CPU, no repeatable wall gain. Not kept.
Unpriced: the tag predicate needs neither coordinate, and the variant still
advanced latitude and longitude across rejected rows.

### Shorter dense-node search with `--remove-tags` (bygg, 2026-11-29, against `286336a8`)

Indexed Germany (`a5499f39`), `--iterations 1`. Each pair ran A then B.
A is clean HEAD `286336a8` and B is the patched working tree on that commit.

```sh
brokkr bench --iterations 1 --commit HEAD tag-select --dataset germany --input-kind pbf --input indexed --filter 'w/highway=primary' --remove-tags yes
brokkr bench --iterations 1 tag-select --dataset germany --input-kind pbf --input indexed --filter 'w/highway=primary' --remove-tags yes
```

| Pair | A run | B run | Wall A / B | Pass 1 A / B | Pass 2 A / B | Wall saving |
|---|---|---|---:|---:|---:|---:|
| 1 | `0f66ae39` | `8d84eba8` | 1.921 / 1.881 s | 620 / 627 ms | 1,282 / 1,234 ms | 2.1 % |
| 2 | `f1883740` | `114f21b9` | 1.929 / 1.873 s | 623 / 625 ms | 1,288 / 1,229 ms | 2.9 % |
| 3 | `9feb13b3` | `71653b64` | 1.949 / 1.858 s | 621 / 625 ms | 1,290 / 1,208 ms | 4.6 % |
| 4 (unequal cache) | `bb00ec57` | `f4041dc5` | 3.229 / 2.216 s | 1,838 / 960 ms | 1,368 / 1,227 ms | 31.4 % |
| 5 | `c2e5c962` | `13423b1a` | 2.451 / 2.394 s | 1,135 / 1,143 ms | 1,289 / 1,223 ms | 2.3 % |

Walls come from `brokkr results`, pass spans from `brokkr sidecar --durations`
and disk readings from `brokkr sidecar --compare A B --human`. The pass-1
schedule scan in pair 4 read 2,080 MB on A and 1,011 MB on B. The unequal
cache explains most of that wall delta, so the estimate uses pairs 1, 2, 3
and 5. Their median paired wall saving was 57 ms (2.6 % median paired
percentage). Pass 2 shortened by 48 to 83 ms in those four pairs while
pass 1 ran 2 to 8 ms longer. Pass 2 recorded zero process disk reads in the
first three pairs and 8 / 7 MB in pair 5. Every cell reported the same
1,080,188 dependent nodes, 240,728 matched ways and zero direct node matches.

Repeating the workload with `--hotpath` on both arms isolated the selection
work. The visitor ran 62,350 times in each arm.

| Arm | Run | Wall | Pass 1 | Pass 2 | Visitor worker-seconds |
|---|---|---:|---:|---:|---:|
| A | `6e2e0bcd` | 2.039 s | 714 ms | 1,296 ms | 20.85 s |
| B | `9f691e62` | 2.042 s | 780 ms | 1,233 ms | 19.00 s |

`SelectionBlock::visit` saved 1.85 summed worker-seconds (8.9 %), in line
with the earlier probe's 1.94 worker-seconds spent on the extra ID lookups.
The profiled pass 2 was 62 ms shorter by the paired markers even though B
read 157 MB from disk against A's 10 MB in that span. B's longer pass 1
offset the pass-2 saving in the profile's total wall.

Keep the change. When pass 1 finds zero direct node matches, one flag lets
pass 2 stop the initial search at the first stripped dependent. The fixture
covers a later direct match and malformed stripped tag framing.
`brokkr check` passed, and the indexed Denmark `tags-filter` verifier
passed all seven osmium cases using `--pbfhogg` with the Brokkr-built artifact.

### Encode-to-writer handoff (bygg, 2026-11-29, `d9961909`)

```sh
brokkr bench --iterations 1 --hotpath tag-select --dataset germany --input indexed --filter 'w/highway=primary' --omit-referenced yes
brokkr bench --iterations 1 --hotpath tag-select --dataset germany --input indexed --filter 'w/highway=primary'
```

| Route | Run | Wall | Ordered result wait | Writer permit and delivery wait | Writer reorder peak capacity | Compression across workers |
|---|---|---:|---:|---:|---:|---:|
| One pass | `608fccc0` | 1.021 s | 841 ms | 1.5 ms | 0.33 MB | 0.634 s |
| Two passes | `ac67e626` | 3.187 s | 1.094 s | 17.9 ms | 0.63 MB | 1.445 s |

The ordered result wait is the one-pass decoded pipeline receive or the
two-pass output pool receive. Two-pass output took 1.290 s and framed
58,671 blocks. The one-pass route framed 8,678. Writer submission
totaled 114 and 119 ms respectively, including the waits in the table
and work a raw submission would still do. The writer's reorder buffer
held up to 22 or 218 frames, but the frames were small. For these
selections, keeping the compression dispatch after the ordered
transform keeps both writer credit cost and queued output bytes small.

### Compact dictionaries for sparse one-pass selections (bygg, 2026-11-29, `ec55aa9f`)

```sh
brokkr bench --iterations 1 --hotpath tag-select --dataset germany --input indexed --filter 'w/highway=primary' --omit-referenced yes
```

Clean run `15108337` took 1.043 s. Inflation and validation took 7.54
and 7.27 summed worker-seconds, respectively. Framing the output took
0.65 worker-seconds. A temporary probe on the same commit (`13cffd97`,
1.441 s with the extra work) timed selected-way reconstruction at 0.219
worker-seconds, including clock overhead. At 24.9 busy cores in the
clean scan, that is about 9 ms or 0.9% of command wall. Of 69.57 million
ways walked, 240,728 survived in 131,760 contiguous runs within the
input groups. 82,102 runs contained a single way.

The probe also framed a second copy of each output block at the same codec
and with the same element counts and block boundaries. The second builder
pre-seeded every source slot, then used the same semantic encoder. The
8,678 compact blocks contained 15.56 MB of uncompressed string-table fields
and made 30.44 MB of compressed data frames. Full source tables made
340.28 MB of string-table fields and 200.29 MB of compressed frames
(6.58 times the compact output). Both frame totals exclude the file
header. Keep compact tables for this sparse one-pass selection.

### Default two-pass PBF filtering validates the fields each pass uses (bygg)

The baseline hotpath profile at HEAD `67510574` on bygg took 49.7 s
(`4b67e7e7`). Across 67,893 validations, `decompress_blob_raw` used
417 core-s and `validate_block` used 283 core-s, including 264 in
`validate_groups` and 18 in `validate_stringtable_utf8`.

`tag-select --dataset planet --filter w/highway=primary` (default
two-pass PBF mode), `--iterations 1`, interleaved on bygg.
A is HEAD `67510574` and B is the working tree on `67510574`.

| Arm | Wall | Run |
|---|---:|---|
| A | 49.3 s | `78948ecd` |
| B | 34.9 s | `f01623d9` |
| A | 42.4 s | `0d7470ff` |
| B | 34.4 s | `6f0b1efc` |

B was faster in both pairs. The first A cell likely had a colder cache.
Wall time fell about 19 % in the warm pair (42.4 s to 34.4 s).

Both passes check framing, packed-array consistency where countable,
string-table UTF-8 and enforced kind claims. Pass 1 validates tags for
kinds with predicates and skips metadata. Pass 2 validates retained
fields before re-encoding, checking each shared dense column as a group
when any retained node needs it. Member-way dependency scans now use the
scoped ID and reference validator described below. Relation closure and
public `PrimitiveBlock` construction use full validation.

The two passes can now accept malformed inner framing in unread metadata,
including malformed DenseInfo varints and duplicate or length-mismatched
DenseInfo columns. They can also accept out-of-range indices in unread
tags and malformed unread dense tag runs. Those fields supply neither
selection values nor output values. The writer re-encodes retained
fields and copies no input payload bytes.
[DEVIATIONS.md](../../DEVIATIONS.md#tags-filter-pbf-validation-follows-the-fields-used-by-each-pass)

Verification passed on the working tree. Tier 1 passed, `pbfhogg-verify all`
on denmark passed 25 of 25 checks, and `pbfhogg-verify tags-filter` on
germany passed.

## History

### Offset tables and stripped dense tags in pass 2 (bygg, 2026-11-28, against `74eafb5a`)

Run `2141c332` at HEAD `74eafb5a` and probe `604d4a0a` on its working
tree profiled the same indexed Germany input.

```sh
brokkr bench --iterations 1 --hotpath tag-select --dataset germany --input-kind pbf --input indexed --filter 'w/highway=primary' --remove-tags yes
```

The baseline took 1.930 s, with 623 ms in pass 1 and 1.285 s in pass 2.
Pass 2 averaged 31.1 cores and recorded zero disk reads. Across the
whole command, inflation used 21.62 summed worker-seconds and the
62,350 pass-2 visits used 20.98. Both runs reported 1,080,188 referenced
nodes, 240,728 matched ways and zero direct node matches.

The table probe timed only `WireBlock::inline_tables`, including its
reservation, and classified each pass-2 blob by whether it produced an
output block. The dense probe counted and timed the initial selection
lookups after the first `StripTags` in a group with a tag column. The
later replay of the coordinates, metadata and selected records is outside
that timer. Each timer sums elapsed time across workers.

| Probe | Count | Appended bytes | Worker time |
|---|---:|---:|---:|
| All table appends | 62,350 | 406,090,184 | 49.42 ms |
| Table appends on zero-output blobs | 3,679 | 11,837,224 | 2.54 ms |
| Extra dense ID lookups | 302,348,615 | | 1.940 s |

The extra lookups occurred in 49,992 of 53,654 dense groups. Even if
zero-output appends were serial, removing them could reclaim only 0.13 %
of command time on this input. A separate no-output route would still
owe structural validation and kind-claim checking. Keep the existing
table build. [Earlier append measurements](read-pipeline.md#cost-of-appending-the-offset-tables-to-the-payload-bygg-2026-11-01).

Read the two profiles with `brokkr results`, the paired spans with
`brokkr sidecar 2141c332 --durations --human` and `brokkr sidecar
604d4a0a --durations --human`, and the independent counters with
`brokkr sidecar 604d4a0a --counters --grep probe_`. Core and disk figures
come from `brokkr sidecar 2141c332 --human`.

The trial used pass 1's direct node count to stop the initial dense ID
search at the first stripped dependent when no nodes matched directly.
It kept the packed tag framing check, coordinate and metadata replay,
and the search for later direct matches on mixed queries. The new
fixture covered both selection shapes and refused a malformed packed
tag stream. `brokkr check` and `brokkr run --with pbfhogg pbfhogg-verify
-- tags-filter --dataset denmark --variant indexed` passed.

Two interleaved pairs used A at `--commit HEAD` (`74eafb5a`) and B on
the working tree on `74eafb5a`.

```sh
brokkr bench --iterations 1 --commit HEAD tag-select --dataset germany --input-kind pbf --input indexed --filter 'w/highway=primary' --remove-tags yes
brokkr bench --iterations 1 tag-select --dataset germany --input-kind pbf --input indexed --filter 'w/highway=primary' --remove-tags yes
```

| Arm | Run | Wall | Pass 1 | Pass 2 |
|---|---|---:|---:|---:|
| A | `2e6b2a5d` | 1.941 s | 625 ms | 1.296 s |
| B | `aa4ea92d` | 1.877 s | 621 ms | 1.236 s |
| A | `ccba113d` | 1.933 s | 622 ms | 1.292 s |
| B | `c4165baa` | 1.920 s | 632 ms | 1.269 s |

The trial saved 60 ms and 23 ms in the pass-2 spans. All four cells
reported the same output counts and recorded zero disk reads in pass 2.
The median command wall saving was 2.0 %, with 3.3 % in the first pair
and 0.7 % in the second, so the change was initially shelved under the
then-current threshold. The later [retest](#shorter-dense-node-search-with---remove-tags-bygg-2026-11-29-against-286336a8)
kept it. Phase timing came from `brokkr sidecar --durations --human`, with
core and disk readings from `brokkr sidecar --human` and
`brokkr sidecar --compare A B --human`.

### Validation in indexed relation dependency scans (bygg, 2026-11-28, against `0ab584e8`)

The Germany indexed route-master workload exercises both reads of relation
closure and scans the way blobs for the referenced ways. Run `18f20ea6` at
HEAD `0ab584e8` and diagnostic run `445e74eb` on its working tree used the same
command.

```sh
brokkr bench --iterations 1 --hotpath tag-select --dataset germany --input-kind pbf --input indexed --filter 'r/type=route_master'
```

In `18f20ea6`, the child took 2.573 s. The matched spans were 56 ms for
pass 1, 152 ms for relation closure, 704 ms for member-way dependencies,
and 1.619 s for pass 2. The member-way scan averaged 26.8 cores and
recorded zero disk reads. The write pass visited 62,461 blobs and the
command emitted 9,546,662 elements, including 1,348,102 member ways and
8,126,609 nodes reached through relations and their ways.

The probe ran full and scoped validation on each of the same decompressed
blocks, alternating which check went first by schedule position. Both
timings include framing, packed-array checks and string-table UTF-8. They
exclude inflation, projection and traversal, and the original validation
still ran before collecting anything. Values are summed worker elapsed
time. The diagnostic wall includes the two extra checks per block.

| Scan | Blobs | Full | Scoped | Difference |
|---|---:|---:|---:|---:|
| Seed relation members and edges | 111 | 166 ms | 139 ms | 27 ms |
| Reached relation members | 111 | 144 ms | 124 ms | 20 ms |
| Member-way dependencies | 8,696 | 7.474 s | 5.537 s | 1.937 s |

Read `brokkr results 18f20ea6`, `brokkr sidecar 18f20ea6 --human` and
`brokkr sidecar 18f20ea6 --durations --human`. The probe totals are in
`brokkr sidecar 445e74eb --counters --grep probe_`, and `brokkr results
445e74eb` confirms both runs reported the same output counts.

The relation reads saved only 47 ms summed across workers. That is too
little wall-time headroom to change which blocks closure refuses. The
member-way trial uses the scoped ID and ref validator. Its projection
records selected ref spans during validation, eliminating the later way
message parse. An earlier full-validation projection alone was within
noise on a planet workload. [Earlier projection measurements](inspect.md#inspect---nodes-reads-through-a-projection-bygg-2026-11-02-against-5ec5eefc).

Two interleaved pairs on the same Germany input used `--commit HEAD`
(`0ab584e8`) for A and the working tree on `0ab584e8` for B.

```sh
brokkr bench --iterations 1 --commit HEAD tag-select --dataset germany --input-kind pbf --input indexed --filter 'r/type=route_master'
brokkr bench --iterations 1 tag-select --dataset germany --input-kind pbf --input indexed --filter 'r/type=route_master'
```

| Arm | Run | Wall | Closure | Member ways | Pass 2 |
|---|---|---:|---:|---:|---:|
| A | `1099f02e` | 2.545 s | 149 ms | 701 ms | 1.604 s |
| B | `e920fdc0` | 2.437 s | 151 ms | 557 ms | 1.635 s |
| A | `af19e779` | 2.525 s | 152 ms | 697 ms | 1.585 s |
| B | `9a24e10c` | 2.419 s | 154 ms | 558 ms | 1.606 s |

Keep the member-way projection. Wall fell 4.2 % in both pairs and the
member-way span fell 20-21 %. That span recorded no disk reads and its
peak anonymous memory fell from about 2.41 to 2.23 GiB. Peak anonymous
memory across the command was about 2.51 GiB in every cell. Pass 2 still
accounted for most of the wall, and all four cells gave the same element
counts. Checked each with `brokkr results`, `brokkr sidecar --human`
and `brokkr sidecar --durations --human`, then compared each pair with
`brokkr sidecar --compare A B --human`.

The projection keeps structural checks and enforced kind claims. The
write pass validates metadata and tag values on the records that need
them. An indexed fixture exercises a member-way scan that encounters
malformed Info on an unselected way. `brokkr check` and `brokkr run --with
pbfhogg pbfhogg-verify -- tags-filter --dataset denmark --variant indexed`
passed. [Validation contract](../../DEVIATIONS.md#tags-filter-pbf-validation-follows-the-fields-used-by-each-pass).

### Single-pass filtering skips rejected payloads on the reader (bygg, baseline `d64b3548`)

The reader filters from the frame header before allocating the body. It still
validates rejected blob envelopes. Seekable inputs seek past opaque payload
bytes and streams drain them into one reused buffer. Refusal order is
preserved, including declared-length truncation. A storage read error
confined to bytes skipped by seeking is no longer observed.

`tag-select --dataset planet --omit-referenced yes`, `--iterations 1`, on
bygg. A is HEAD `d64b3548` and B is the working tree on `d64b3548`.

| Arm | Wall | Run |
|---|---:|---|
| A | 31.0 s | `7f0fbc78` |
| B | 27.1 s | `4651a102` |
| A | 30.0 s | `2fe55bfd` |
| B | 27.3 s | `b1f2c891` |

Wall time fell about 10 % with the same direction in both pairs.
`copy-pbf --type way` still reads rejected bodies through cat's own
raw-frame loop.

### Block-local SID masks for tag predicates (bygg, 2026-11-27)

PBF selection checks raw SID pairs using lazy, block-local predicate masks.
Tag counting uses the same masks and tallies only accepted key and pair rows.
OSC filtering stays string-based because OSC has no string table.

Single-iteration cells on bygg, interleaved baseline first within each workload:

| Bench and dataset | `0d1e05fb` | working tree on 0d1e05fb | Verdict |
|---|---|---|---|
| `tag-select --omit-referenced yes`, germany | 1.7 s `31907690`, 1.7 s `780fe9f6` | 1.6 s `f74802fe`, 1.6 s `5c724b7e` | Too short to resolve. |
| `tag-select --omit-referenced yes`, planet | 31.7 s `d04198bd`, 30.6 s `86db79ed` | 30.0 s `8fdf4abd`, 30.0 s `d6db19b6` | About 3 % faster on the working tree on 0d1e05fb versus baseline `0d1e05fb` on bygg, with the same direction in both pairs and at the noise floor. |
| `file-info --mode tags`, planet | 24.9 s `038a984b`, 24.0 s `9a564bf9` | 24.5 s `13dc7350`, 24.7 s `f8772b1f` | Neutral. Unfiltered key counting barely uses the predicate path. |

Denmark verifies passed for `tags-filter` and `inspect-tags` on the working
tree on 0d1e05fb on bygg.

### Pass 1 inserts way refs on the workers (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Pass 1 and the relation-member way walk used to send `(id, Vec<refs>)`
to one consumer that inserted each ref; workers now insert word-batched
and atomically into a reservation sized from the header walk's node
`max_id`, with negative and above-bound refs in a signed spill set.
Planet `tag-select --filter w/highway=primary --invert-match yes`,
`--iterations 1` cells interleaved baseline first:

| Arm | Cells |
|---|---|
| `1361533e` | 4m44s `ac445483`, 4m46s `196f918d` |
| `da1f1a55` | 3m03s `7f6e7720`, 3m04s `16aff743` |

About 36 % faster: invert-match pass 1 was consumer-bound, as the
7.5-core reading at `185cdb38` suggested. Pass 1 now also emits consumer
busy and worker send-wait counters.

### OSC reader frames spans, workers tokenize (bygg, 2026-11-26, `a1d7434a` + change)

Before the change, `perf record` of `tag-select --input-kind osc --input
4920` on planet (1.33 s wall) put the one reader thread at about 1.19 s busy:
quick-xml tokenizing (`read_event_impl`, `memchr3`, `ElementParser::feed`,
buffer refills, `emit_start`) about 55 %, `from_utf8` 13 %, the `Char`
check 12 %, recording the transcript (`LexBatch::push` and its copy) about
7 %, hierarchy dispatch 4 %. Copying less of the transcript could never
have moved the wall. The reader now only frames regular files into spans,
and the workers run the full driver on them (`reference/pipeline.md`,
merge-changes). `w/highway=primary`, `--iterations 1`, interleaved against
`--commit a1d7434a`:

| baseline | variant |
|---|---|
| `6d5cc937` 1.3 s, `90cb0e03` 1.3 s | `7477e33b` 693 ms, `ca6cbf30` 691 ms |

About -48 %. The variant runs at 7.7 average cores, against 4.0 before;
its inflate thread spends 375 ms in decoder reads (`ca6cbf30`) of the
687 ms command, so the serial single-member inflate is now the largest
single cost of a one-input read, though not yet all of its wall.

### OSC tags-filter renders only kept changes (bygg, 2026-11-26, `1a2ca6bf` + change)

The OSC byte sink now keeps each element as parsed values and formats it
only when written, so a create or modify the filter drops is checked but
never rendered. `tag-select --input-kind osc --input 4920` on planet,
`w/highway=primary` (7045 of 3.53 M creates and modifies kept),
`--iterations 1`, interleaved against `--commit HEAD`:

| cell | baseline | variant |
|---|---|---|
| default `-j` | `3e1ec10c` 1376, `99dbcd06` 1333 ms, 4.0 cores | `3f133414` 1331, `763c8dab` 1337 ms, 3.2 cores |
| `--jobs 2` | `d12af046` 1874, `24a71467` 1844 ms | `bf55ed61` 1617, `380083bd` 1610 ms |

Default wall is unchanged: the one framing reader bounds it, not the
workers (`-j 4` already 1382 ms at HEAD, `15453d76`). Process CPU drops by
about a fifth (4.0 to 3.2 average cores), and with two workers the wall
drops 13 %. An upper bound with every append removed (`79a9aa2b`, `-j 1`
2333 against 3331 ms at HEAD, `b7686892`) put rendering at about a third
of worker time. The all-render path is neutral: `merge-diffs --osc
4914..4920` planet, `e644e593` 2905 / `884a32bf` 2875 ms against
`561daf74` 2891 / `fbabfd30` 2883 ms.

### OSC gzip inflated ahead of the tokenizer (bygg, 2026-11-26, `1b3dfe61` + change)

The one OSC reader now inflates a regular gzip file on a thread of its own
(see the merge-changes record of the same change). `tag-select
--input-kind osc --input 4920` on planet, `--iterations 1`, interleaved,
baseline on `--commit HEAD`: `a7724d81` 1809 / `8d28dfb8` 1732 ms against
`9de5cbf9` 1363 / `c0131071` 1349 ms, medians 1770 against 1356 ms,
-23 %. One input has no other reader to hide its inflate behind, so the
overlap is worth more here than in a 7-input merge.

### Single-pass builder kept per decode worker: not kept (bygg, 2026-11-26, variant against `908626e7`)

The `-R` single pass builds a `BlockBuilder` (8000-element preallocation)
per decoded blob. A variant kept one per decode worker in a worker-local
slot, taken and put back around each blob. Germany `tag-select
--omit-referenced yes --filter w/highway`, `--iterations 1`, interleaved:
HEAD 2,377.1 ms (`90a8ccfd`), 2,374.6 ms (`7e8e92ac`); variant 2,373.7 ms
(`c2d949e3`), 2,395.6 ms (`1d9522a6`); the variant also carried the
read-side changes in `read-pipeline.md` of the same date. No difference; the per-blob
preallocation is lost in the decode. Not kept, so `DecodeTransform` gets
no worker-local state surface; the closure carries the ruling.

### Substring keys prune on tagdata; pass 2 skips node blobs with no node included (bygg, 2026-11-25, `c5898bd3` + change)

A non-empty substring key (`*foo`, `*foo*`) now skips a blob whose stored
key set holds no key containing it, instead of disabling tag pruning; pass 2
reads node blobs only when some node is included. Planet
`w/*wikipedia`, `--iterations 1`, one matched pair:

| Arm | UUID | Wall | Pass-1 tag-index skips |
|---|---|---|---|
| `c5898bd3` | `dbd451f9` | 51.17 s | 0 of 17,529 |
| change | `6b6e20bb` | 51.22 s | 17 of 17,529 |

Neutral, identical counts: `wikipedia` is a substring of some key in almost
every way blob. The gain is for rarer substrings; common queries
(`w/highway=primary`, `r/type=route`) take neither new skip and their cost
is one extra `Option` test per blob header. The node-blob skip fires only on
queries whose matches and dependencies include no node, so no planet cell
was run for it.

### Relation closure in two reads (bygg, 2026-11-24, `2a367d6a` + change)

Default tags-filter's relation closure moved from a fixed point (every
relation blob decoded once per nesting level) to getid's shape: one read
collecting the direct matches' members and every relation-to-relation
edge, an in-memory worklist, and a second read for the reached
non-direct relations only. `tag-select --dataset planet`, `--iterations
1`, baseline a `--commit 2a367d6a` worktree, variant uncommitted,
interleaved.

| Filter | Baseline | Variant | Closure span |
|---|---|---|---|
| `r/type=route` | 58.9 s (`018fe041`), 58.7 s (`72a2076f`) | 55.6 s (`34f26d78`), 55.7 s (`7e541a82`) | 3885 to 937 ms |
| `r/route=bus` | 53.9 s (`860d83f9`) | 52.8 s (`a920b0d4`) | 1664 to 667 ms |

`r/type=route` is about 5 % faster, sign consistent over both pairs;
the other phases are equal and the summary line is identical. On
`r/route=bus` the wall delta is noise; the closure span and the RSS at
its end (2.22 to 1.87 GB) fell. Invert-match was not measured.

### OSC XML lexical checks (bygg, 2026-11-24, `b13a2c8d` + change)

`tag-select --input-kind osc --input 4920` (planet, `w/highway=primary`),
`--iterations 1`, baseline a `--commit HEAD` worktree, variant
uncommitted, five interleaved pairs: baseline 1716 (`b79059c8`), 1727
(`61436c68`), 1742 (`bbb6a56d`), 1716 (`17adc23d`), 1720 ms (`d0d5bead`);
variant 1806 (`ed506525`), 1840 (`20676552`), 1717 (`4797032d`), 1719
(`bb62f088`), 1745 ms (`b0a889be`). Medians 1720 against 1745 ms, +1.5 %.
The two slow variant cells were the first two; the last three sit on the
baseline. Noise; the change landed. Merge-changes cells are in
merge-changes.md.

### OSC hidden node may omit coordinates (bygg, 2026-11-23, `c37ad061` against `0b353eba`)

`c37ad061` adds, per node, a hidden test on the decoded metadata and
routes the location through one `node_coords` helper. `brokkr bench
--iterations 1 tag-select --dataset planet --input-kind osc --input 4920`
(default filter), both arms `--commit` worktrees, order A B B A:
`0b353eba` 1703.6 ms (`b637319d`), `c37ad061` 1696.0 ms (`95b7a1d3`),
`c37ad061` 1770.0 ms (`0919671b`), `0b353eba` 1709.7 ms (`b476849f`).
Medians 1707 against 1733 ms (+1.5 %), pair signs mixed (-0.4 %,
+3.5 %), both arms at 3.1 avg cores in `TAGSFILTEROSC`. Within noise.
The merge-changes cells of the same commit are in merge-changes.md.

### OSC child attribute lists checked to the end (plantasjen, 2026-11-23, `68629f07` + change)

`tag-select --input-kind osc --input 4913` (planet, the bench's default filter),
`--iterations 1`, `--commit 68629f07` baseline interleaved. A generic
one-pass reader (every attribute slotted into an array, then interpreted)
on all three child kinds cost about 4 %, sign-consistent over four pairs:
baseline 2343, 2349, 2383, 2346 ms (`df80555e`, `e8ccb51c`, `9e650f7e`,
`a83f378b`), variant 2473, 2438, 2454, 2459 ms (`e5ad6599`, `50459dfb`,
`aebe0608`, `96b4ef43`). Clean HEAD built in the main target, 2412 and
2359 ms (`4e6c46a7`, `a192c383`), ruled out the binary's build location.
`nd`, the most numerous child, then got its own loop (read `ref`, then
drain the rest of the checked iterator): variant 2359, 2324 ms
(`e0815056`, `48df5aa0`) against baseline 2296 ms (`46037260`), in the
noise. That is the landed form.

### OSC tags-filter streams in input order (bygg, 2026-11-19, against `50a00440`)

The change: OSC mode runs on merge-changes' ordered streaming drain
instead of collecting nine (action, kind) groups and writing them through
one serial gzip encoder. Kept changes stay in input order, each batch is
its own gzip member deflated on the workers, and nothing of the output is
retained.

Planet OSC 4913, `tag-select --input-kind osc --input 4913` (default
`w/highway=primary`), `--iterations 1`, after `fstrim`. Baseline built with
`--commit HEAD` at `50a00440`, variant measured uncommitted. Order A B A B A B.

| arm | UUID | wall (ms) |
|---|---|---|
| baseline | `79f32ae0` | 1723.7 |
| streamed | `1f27e1f3` | 1599.0 |
| baseline | `34d508f8` | 1836.2 |
| streamed | `25f49e08` | 1722.7 |
| baseline | `4f28c8df` | 1730.5 |
| streamed | `5219f691` | 1607.8 |

Streamed median 1607.8 ms against 1730.5 ms, -7 %, faster in every pair.
Peak RSS in the `TAGSFILTEROSC` span (sidecar compare `4f28c8df` against
`5219f691`): 161460 kB to 21304 kB.

### Signed reference inclusion (bygg, 2026-11-18, against `d4e78733`)

The change: the two-pass path inserts every matched ID, way ref and
relation member into its signed `IdSet` with no sign guard, so negative
IDs are selected exactly. On positive input the negative bitmaps are never
allocated.

Germany (`germany-20260224-seq4704-with-indexdata`), `tag-select --filter
r/type=route`, `--iterations 1`, baseline built with `--commit d4e78733`,
variant measured uncommitted. Order A B B A A; the first A ran on a cold
page cache (4935 ms, `57c5de01`) and is excluded.

| arm | UUID | wall (ms) |
|---|---|---|
| baseline | `b20f31ed` | 3692 |
| baseline | `04e98232` | 3654 |
| signed | `6f8b9ac3` | 3715 |
| signed | `dbff80db` | 3715 |

Signed median 3715 ms against 3673 ms, +1.1 %: neutral. Both arms write
the same 27,326,791 elements with identical counters.

### tags-filter checks stored tagdata is canonical (bygg, 2026-11-03, against `ebe69342`)

The change: `TagIndex::deserialize`, which runs once per blob header on a
tag-filtered read, refuses a key not greater than the one before it (one
slice compare per key in the loop that already copies each key), a key
count the bytes cannot hold, and bytes after the last key.

Planet (`planet-20260223-with-indexdata`), the default `w/highway=primary`
expression, which skips most blobs on their tagdata, `--bench 1`, both arms
built in the main tree, no trim of its own. Run order variant, HEAD.

| arm | wall (s) |
|---|---|
| `ebe69342` (`53d5f705`) | 77.7 |
| variant (`--force`, sidecar `24f24eb9`) | 77.2 |

Neutral: the variant is inside a single cell's noise.

### Earlier two-pass baselines

Two-pass architecture: pass 1 classifies blobs in parallel (parallel
classification + lightweight scanner), closure + way dep scans also
parallelized via `parallel_classify_phase`, pass 2 writes matching
elements.

### Planet axes (commit `16e3694`, plantasjen, `--bench 1`, `w/highway=primary`)

| Axis | Wall | UUID | Notes |
|---|---:|---|---|
| default (transitive two-pass) | **108.2 s** | `7e4301f9` | reproducible against the post-`01c67da` 119.9 s row |
| `-R` (single-pass, keep referenced) | 51.8 s | `cf116a6b` | flat vs `f262f068` baseline |
| `--invert-match` | 461.2 s (7m41s) | `6665605a` | first stored measurement; ~1 % of ways match `highway=primary`, so invert touches ~99 % of ways |
| `--remove-tags` (`-t`) | 111.8 s | `44d96d0a` | first stored measurement; two-pass with tag-stripping in pass 2 |
| `--input-kind osc` (osc 4913, 1-OSC) | 6.2 s | `37f360d2` | OSC parse + filter only; no PBF read |

`--invert-match` is the headline outlier: 4.3× the match path. The
asymmetry is workload-shape: keeping primary highways drops ~99 % of
ways (and most of their referenced nodes) so the writer's pass-2
output is small; inverting keeps ~99 % and the writer becomes the
ceiling.

### Planet `-j N` sweep (default two-pass, `w/highway=primary`, commit `16e3694`)

`-j` only affects the two-pass parallel path; the single-pass `-R`
path ignores it (CLI rejects the combination).

| `-j` | Wall | UUID |
|---:|---:|---|
| 4 | 184.0 s | `46d83578` |
| 8 | 123.3 s | `2a8fe06e` |
| 16 | 112.2 s | `b1d0c53d` |
| 24 | 111.1 s | `cffa644a` |

Saturates at `j16`; `j24` is within single-shot noise. Default
auto-detect on this 24-thread host lands the same workload at
108.2 s (`7e4301f9`), inside the noise band.

### Direct and member ways kept apart (bygg, 2026-11-08, against `0973c352`)

The included-ways set held every direct match a second time; it now holds
only the ways the relation closure pulled in that are not direct matches,
and the way-dependency walk, which only those ways need, is skipped when
there are none (every expression without a matched relation). Planet
(`planet-20260223-reindexed`), `w/highway=primary`, `--bench 1` main-tree
cells in the order A B B A; baseline = `0973c352` stored, variant =
uncommitted, `--force` (dirty sidecar rows):

| Arm | Wall | Peak anon | UUID |
|-----|-----:|----------:|------|
| baseline | 69.05 s | 2.49 GB | `f60408df` |
| variant | 55.93 s | 2.27 GB | `0b19b3c4` |
| variant | 56.67 s | 2.31 GB | `6e9a4f10` |
| baseline | 71.37 s | 2.44 GB | `097ae97a` |

The wall gain is the removed walk (its schedule scan plus about 9.6 s of way
blobs read for nothing); the peak gain is the duplicate way set. Relation
expressions still walk the way blobs, and their peak moves by the size of
their direct-way set only.

### Single pass across the fused engine's transform seam (bygg, 2026-11-09, `2529f73f` vs `c0f67d9e`)

`c0f67d9e` gave the fused engine a transform trait so digest could see each
blob before its decode: the decode-worker closure now hands the transform a
decode closure, and the per-thread string-table and group scratch borrows
end before the transform runs rather than around it. `tags-filter -R` goes
through that engine at both commits (block-only adapter, indexdata parsing
unchanged). Planet (`planet-20260223-reindexed`), `-R w/highway=primary`,
`--bench 1`, both arms as `--commit` worktrees, order A B B A:

| Arm | Wall | UUID |
|-----|-----:|------|
| `2529f73f` | 31.58 s | `4c2ea16c` |
| `c0f67d9e` | 31.54 s | `ff665e30` |
| `c0f67d9e` | 31.52 s | `ab6ceb19` |
| `2529f73f` | 31.60 s | `c44ad99a` |

Medians 31.59 s against 31.53 s (-0.2 %), both pairs the same sign; the one
scan phase runs about 11 cores in both arms. The filter skips 33,287 data
blobs on tagdata, so this screens the seam on the blobs the expression
decodes, not on every fused workload. A regression screen, not a bound;
no re-measure without a change to the decode-worker closure.

### One header walk for every two-pass schedule (bygg, 2026-11-10, `e802ffd4` against `61c19154`)

Pass 1's walk now records every data blob with its kind and the
closure, way-dependency and pass-2 schedules are cut from it. Before,
each later walk was cold on planet: pass 1 reads 28 GB of payload in
between, so each re-read about 500 MB of headers at near zero cores,
4.6 to 4.9 s apiece (sidecars `f60408df`, `0b19b3c4`).

After a trim, `--iterations 1`, both arms `--commit`, A B B A, planet:

| Filter | A, `61c19154` | B, `e802ffd4` |
|---|---|---|
| `w/highway=primary` (pass-2 walk saved) | 55.4, 56.6 s (`7532c026`, `c98653d3`) | 50.0, 50.2 s (`2c63baf3`, `51cfd441`) |
| `r/type=route` (closure and pass-2 walks saved) | 62, 62 s (`04a68224`, `25c97213`) | 56.2, 56.2 s (`2b16eb38`, `2b84bbf0`) |

About 10 % faster on both filters, every cell. Kept.

### OSC tags-filter takes -j (bygg, 2026-11-02)

`tags_filter_osc` takes a `Parallelism`: `Fixed(n)` runs the batch workers
on a pool of `n` built for the call, `Auto` on the host executor as before,
so the default path is the same code. Planet 4913 `w/highway=primary`,
`--bench 1 --force` cells, both arms built in the main tree on `befcab8e`
(baseline: the two changed source files checked out from HEAD). Baseline
2.440, 2.429, 2.435, 2.418 s; variant 2.599, 2.514, 2.411, 2.419 s. The
two slow variant cells were each the first after a rebuild, as was the
baseline's 2.440 s; warm cells agree within 1 %. Variant peak anon 135 MB,
2.6 cores. Output at `-j 1`, `-j 8` and the default is byte-identical
(sha256). brokkr refuses `-j` on this shape, so no `-j` sweep was measured.

### Ways written under the input's coordinate policy (2026-11-25, bygg)

Both writers now encode ways through `owned::WayScratch` under a
`WayCoords` policy read from the input header (one branch per written way
on undeclared input). Matched `--iterations 1` cells of `tag-select`
(default mode) on the indexed planet, interleaved, baseline at `c3cb52a5`
against the uncommitted change: pair 1 48.5 s (`dabef763`) against 50.8 s
(`9d58187c`), pair 2 49.9 s (`3fdc7ba6`) against 49.9 s (`71d1d5a8`).
Medians 49.2 s and 50.35 s, a 2.3 % gap carried by one cell and absent from
the second pair: noise, no cost.

### Pass-2 blob-level raw passthrough disproved (commit `a5c6854`, 2026-04-18, plantasjen)

A shadow counter ran the full ID-set classification per pass-2 blob without
copying anything raw. Planet `w/highway=primary`, UUID `8c786794`: 0 of
50,364 pass-2 blobs would have qualified (17,529 way blobs at a 0.34 %
per-element match rate, 32,835 node blobs at 0.40 %). Verdict: dropped,
shadow removed in `0ef4107`. The pin comment in
`crates/lib/src/commands/tags_filter/mod.rs` carries the reasoning.

### From sequential to parallel two-pass filtering

Two-pass architecture: pass 1 classifies blobs in parallel (parallel
classification + lightweight scanner), closure + way dep scans also
parallelized via `parallel_classify_phase`, pass 2 writes matching
elements.

| Dataset | Sequential (old) | Two-pass (pass 1 only) | Two-pass (all parallel) |
|---------|-----------------|------------------------|------------------------|
| Europe (33.6 GB) | 363s | 158s | **107.5s** (-70%) |

Previously OOM with pipelined reader. Sequential fix (commit `2a8a649`)
brought it to 363s. Parallel classification for pass 1 brought it to
158s. Parallelizing closure + way dep scans brings the total to 107.5s.
Full journey: 366.7s → 107.5s (3.4x total improvement).

---

