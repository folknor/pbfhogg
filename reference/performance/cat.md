# Cat

## Streamed all-kind cleanup on planet had no body read-ahead, since fixed (bygg, 2026-12-09)

```sh
brokkr bench --rounds 2 --commit 4f23e216~1 --commit 4f23e216 copy-pbf --dataset planet --clean yes
```

Prompted by the 2026-12-09 README campaign's `cat --clean version`, 140
to 147 s against November. `99b31fdb` against `4f23e216`, the commit of
"Streaming all-kind cleanup" below, matched (invocation `fe484447`):
140.4 and 140.4 s against 147.5 and 148.7 s, the streamed arm slower 2
of 2. The scheduled parent spends about 14.7 s in
`fadvise_willneed_wait_ns` (`3be9476a`); the streamed arm has no
WILLNEED counter (`d72b3091`). The streamed classify passes then ran with no
body read-ahead; check.md, "Streamed check passes lost their body
read-ahead on planet", has the mechanism, and time-filter is the same.
The Germany pair below was cold on a file the header walk's prefetch
episodes still covered then; planet was not run. Fixed by the streamed
body adviser: 142.5 to 136 s matched (check.md, "Streamed passes advise
their bodies").

## Read-ahead inside the passthrough copy (bygg, 2026-12-07, against `046547d3`)

`cat --dedupe` pass 2's passthrough copy reads ahead of itself (`sort.md`, same
heading, has the mechanism), and the pass 1 walk lost the read-ahead grant
below. Matched `dedupe-pair --dataset denmark --with one-relation --rounds 4`
against `046547d3`; each row names the code it measured, all of them amends no
ref holds, `a5da65b2` being the final code, which the landing commit ("Every
buffered range reader shares one read-ahead adviser") carries unchanged:

| Output, cache | Base | Variant | Paired | Code | Invocation |
|---|---:|---:|---|---|---|
| buffered, cold | 334 ms | 255 ms | -78 ms, faster 4 of 4 | `a0d7c7f7` | `d82eb80c` |
| buffered, cold | 344 ms | 286 ms | -58 ms, faster 4 of 4 | `a5da65b2` | `16a9fc6d` |
| buffered, warm | 187 ms | 189 ms | +2.6 ms, slower 4 of 4 | `a5da65b2` | `46af01fa` |
| io_uring, cold, no advice on the ring | 191 ms | 203 ms | +9 ms, slower 4 of 4 | `67528886` | `42006988` |
| io_uring, cold, advice on the ring thread | 196 ms | 199 ms | +5 ms, slower 4 of 4 | `46a1ab3f` | `e7d44257` |
| io_uring, cold | 198 ms | 195 ms | +1 ms, faster 2 of 4, level | `a5da65b2` | `34683c54` |

The pair's copy is one coalesced range of the 487 MB base. The warm cost (1.4 %)
is the advice calls over pages already cached. On io_uring the grant's warming
overlapped pass 1, where the copy's advice can start only with pass 2: a cell
on `46a1ab3f` (`6d519fa8` against `dba0fb0f`) had pass 1 23 ms faster and the
copy 26 ms slower. Advice that starts before the copy is left to an
operation-owned adviser. `dedupe-self` never reaches passthrough and was not
re-run.

## Dedupe pass 1 keeps its read-ahead (bygg, 2026-12-07, against `087cadf9`)

Superseded the same day by "Read-ahead inside the passthrough copy" above.

With no dense windows or advice in its pass 1 header walk, `cat --dedupe` of
two inputs got slower, because pass 2's passthrough copy had been reading
bodies the walk warmed. Matched `dedupe-pair --dataset denmark --with
one-relation --cache cold --rounds 4`: 335 ms to 433 ms, slower in 4 of 4
(invocation `7e5ac9e3`). The self-merge (`dedupe-self`, Germany), which never
reaches passthrough, was level (`9fd165e3`). The pass 1 walk is therefore
granted the old windows and advice, which brings `dedupe-pair` back to 321 ms
against 325 ms (`dbd064ac`) and `dedupe-self` to 8,141 ms against 8,166 ms
(`d7c0b5d1`). See `read-pipeline.md`, "Header windows off beside the helpers".

## Direct type-filtered cat reads ahead (bygg, 2026-12-01, against `4a3df15d`)

`cat --type way --direct-io` walks raw frames over a direct `FileReader`
and skips every rejected body. A is `4a3df15d` (`--commit HEAD`), one
synchronous 256 KiB read at a time; B the working tree, where the direct
`FileReader` is a copying stream that reads ahead in whole 8 MiB extents
on two threads once past its first 256 KiB, and a skip reads and discards.
Interleaved `brokkr bench --iterations 1 copy-pbf --dataset germany --type
way --direct-io yes`:

| Arm | Run | Wall (ms) | Peak RSS |
|---|---|---:|---:|
| A | `ac99c107` | 1,895.1 | |
| B | `970727bb` | 1,090.7 | |
| A | `4167a9ee` | 1,671.2 | 10 MB |
| B | `3f467108` | 1,069.9 | 82 MB |

-36 to -42%. The cells do not separate the discarding skip from the
read-ahead. The old skip refilled 256 KiB from below every unaligned
target, so with Germany's blob sizes it also read most skipped bytes; the
bytes it fetched were not counted.

## Direct passthrough with whole-extent read-ahead (bygg, 2026-11-30, against `826fc69b`)

Plain `cat --direct-io` reads through the leased direct source, which
now reads ahead in whole 8 MiB extents on two threads (the probe and the
mechanism are in check.md, "Whole-extent read-ahead"). A is `826fc69b`
(`--commit`), B the working tree; interleaved `brokkr bench --iterations 1
copy-pbf --dataset germany --direct-io yes`, the io_uring arm adding
`--io-uring yes`:

| Output | A runs (ms) | B runs (ms) |
|---|---|---|
| direct | `2b04c8da` 2,314.3, `422aa9e4` 2,460.7 | `557022bf` 1,810.9, `9399a239` 1,608.8 |
| io_uring | `68989b64` 2,173.9, `8bd65a1b` 2,123.4 | `b78a1b59` 1,563.5, `5ed1bb3e` 1,547.2 |

Direct output fell 22-35%, io_uring output 27-28%; the phase split puts
it all in `CAT_SCAN`. B copied 88 MB of spanning bodies (1.9%), handed
over never, and peaked at 93 MB RSS against 34 MB (extent high water
92 MB).

## Bounded way range dedupe (bygg, 2026-11-30, against `361ff996`)

```sh
brokkr bench --iterations 1 --commit HEAD dedupe-pair --dataset denmark --base grow-9001 \
  --base_variant indexed --with grow-10007 --with_variant indexed --cache warm
brokkr bench --iterations 1 dedupe-pair --dataset denmark --base grow-9001 \
  --base_variant indexed --with grow-10007 --with_variant indexed --cache warm
```

A used `361ff996`. B used the working tree on that revision. Brokkr
confirmed both inputs were fully resident at all four launches. Timings
below use the measured child's wall and the sidecar's marker pairs.

| Order | Arm | Run | Child wall | Write loop | Way prepare / plan / merge | Final flush | Peak anon |
|---:|---|---|---:|---:|---:|---:|---:|---:|
| 1 | A | `5efabc05b10c41798d1bc11f54dbc4f4` | 8.037 s | 7.967 s | n/a | 56 ms | 125.5 MiB |
| 2 | B | `2664ed25c91741fbac0d7b87f315a135` | 2.159 s | 2.131 s | 228 / 25 / 233 ms | 17 ms | 245.0 MiB |
| 3 | A | `d4f08ed43cd24566bd522e23dd7795e8` | 7.930 s | 7.858 s | n/a | 59 ms | 133.8 MiB |
| 4 | B | `7599a1a2b4684f8799afd06110a5ba12` | 2.503 s | 2.141 s | 233 / 25 / 232 ms | 349 ms | 244.8 MiB |

Keep the way range merge. The paired wall savings were 73.1% and 68.4%.
The write loop in both B cells took about 2.14 s. The longer final
flush accounts for most of the wall difference between the two B cells.
A spent 6.46-6.52 s in the write loop after node merge at about one busy
core. That interval included way and relation work and spill teardown.
Both B cells showed the way prepare and merge spans at about 25-28 busy
cores, with zero sampled reads and major faults in those spans.

Each B cell admitted one way component with 1,398 frames and 13,233,052
input records. It used 730,245,012 bytes of way scratch and merged 52
ranges. The node spill was 4,181,726,588 bytes and 656 ranges in all cells.
The two spills were sequential, with the same 4 GiB cap and peak scratch
as A. The extra scratch traffic was 730 MB written and mapped for the
way merge. After that merge the B write loop spent 121-126 ms on spill
teardown and the relation sweep.

All four cells rewrote 12,487 frames, emitted 6,616,526 ways, removed
59,152,282 duplicates across all kinds and wrote 496,150,723 bytes.
The 25 ms key-only planning pass counts survivors and places range cuts
at whole-ID boundaries that coincide with the sweep's output block
boundaries. The ranged path copies canonical packed refs when dropping
locations and normalizes nonminimal varints before spilling.

`brokkr check` passed with 18,483 tests across the configured tier1
sweeps. The range fixture matches sweep bytes with and without declared
locations. It covers a history ID spanning an output block boundary,
conflicting duplicate copies, nonminimal refs and a losing way missing
its declared locations.

The indexed Denmark cat-dedupe verifier passed all six merges
(`1796006488-294-50bca409b1367315`). The indexed Denmark `unsorted`
sort verifier also passed (`1796006522-209-d2d81f176254783a`).

A direct `cmp` of A and B on the timed inputs passed. Both files had
SHA-256 `5a4c71cfd4d9a359bee7a2c442c5c4b02edca3f296101ba824b84bfee6d856bc`.
An independent `osmium merge` on the same inputs and the B output both
decoded to the OPL SHA-256
`0b3fa0c60fbdd4d3ef014d04c8e77576336bb38e8cefa526663cb86d7038b9ae`.

## Streaming type-selected cleanup (bygg, 2026-11-30, against `79284838`)

```sh
brokkr bench --iterations 1 --commit HEAD copy-pbf --dataset germany --type way --clean yes
brokkr bench --iterations 1 copy-pbf --dataset germany --type way --clean yes
```

A is HEAD at `79284838`, which built a completed schedule pruned by the
type's blob filter. B applies the same filter in the streaming walk with
the partial-index exemption kept. Before each cold cell
`scripts/evict_page_cache.py` applied file-scoped `POSIX_FADV_DONTNEED` to
indexed Germany.

| Order | Arm | Wall | Run |
|---|---|---:|---|
| 1 | A | 4.309 s | `510c60ce` |
| 2 | B | 3.693 s | `27f03e1e` |
| 3 | A | 4.289 s | `797fc7f5` |
| 4 | B | 3.702 s | `700edeb8` |

Keep. Cold wall fell 14.3% and 13.7%. `--type` without `--clean` takes
the passthrough scan and is not this route.

## Streaming all-kind cleanup (bygg, 2026-11-29, against `99b31fdb`)

```sh
brokkr bench --iterations 1 --commit HEAD copy-pbf --dataset germany --clean yes
brokkr bench --iterations 1 copy-pbf --dataset germany --clean yes
```

A is HEAD at `99b31fdb`. B streams bounded batches of descriptors to
the ordered pool and keeps the 64-result window. Before each cold cell,
Python opened the indexed Germany input read-only and called
`os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)`. Before each warm
cell, a sequential read to `/dev/null` filled the cache and `fincore`
confirmed full residency. A1 also served as the ranking cell. The other
discovery probes ran between A1 and B1.

| Order | Cache | Arm | Child wall | `SCHEDULE_SCAN_LOOP` | `CAT_FILTERED` | Run |
|---|---|---|---:|---:|---:|---|
| 1 | Cold | A | 11.842 s | 1.266 s | 10.021 s | `5ee728ae` |
| 2 | Cold | B | 10.734 s | 9.755 s | 10.194 s | `89ca9b2e` |
| 3 | Cold | A | 11.853 s | 1.257 s | 10.072 s | `1a288496` |
| 4 | Cold | B | 10.660 s | 9.724 s | 10.161 s | `9b025f4d` |
| 5 | Warm | A | 10.932 s | 32 ms | 10.045 s | `624655ba` |
| 6 | Warm | B | 10.491 s | 9.540 s | 9.993 s | `a5440abd` |

Keep the streaming route. Cold wall fell 9.4% and 10.1%. The scan
span in B includes time spent waiting for descriptor queue space while
the workers decode and the consumer writes. The scan and ordered pass
together saved 1.09 s and 1.17 s before the final writer flush. In the
first cold pair, the baseline's scan used 0.2 cores and the main node
output span averaged 30 busy cores in both arms. The warm pair spent
about 84 ms less before flush, with about 358 ms of the wall difference
after the ordered pass. Each cold cell opened 77 header prefetch episodes
and each warm cell recorded zero header cache misses. All six cells
processed 62,461 input blobs and wrote 499,677,776 elements in
6,839,413,587 output bytes.

Both routes accept partially indexed inputs. A regression test exercises
an unindexed tail beyond the queue, and a truncated tail taking
precedence over a malformed earlier payload after the writer has staged
a frame. `brokkr check` passed with 18,433 tests. The Denmark cat verifier
passed in `1795987448-209-12ef1e7b0d554a1f` with `--pbfhogg` set to the
release artifact, after the copied peer launcher lost its launch plan.
The all-kind clean outputs from HEAD and B on indexed Denmark were
byte-identical at 722,383,734 bytes. B passed `check --ids --index`, and
its complete OPL stream matched `osmium cat --clean version` over
59,152,282 elements.
[Pipeline contract](../pipeline.md#cat---clean).

## Connected overlap between two indexed inputs (bygg, 2026-11-29, `7476cd59`)

```sh
brokkr bench --iterations 1 dedupe-pair --dataset denmark --base grow-9001 \
  --base_variant indexed --with grow-10007 --with_variant indexed --cache warm
brokkr results 1304aa6c
brokkr sidecar 1304aa6c --durations --human
brokkr sidecar 1304aa6c --human
brokkr sidecar 1304aa6c --counters --human
```

The two repacks use different blob boundaries. A header census found
strictly disjoint ranges within each source and one connected component
per kind across the two sources.

| Kind | Input frames | Claimed input records |
|---|---:|---:|
| Node | 11,078 | 104,979,306 |
| Way | 1,398 | 13,233,052 |
| Relation | 11 | 92,206 |

The warm run `1304aa6c` took 19.429 s. The header-only index and plan
took 7 ms, the write loop 19.277 s at 1.0 busy core, and the final flush
140 ms. The sweep rebuilt all 12,487 frames with zero passthrough,
removed 59,152,282 duplicates, and wrote 495,850,755 bytes. Compression
alone took 7.807 worker-seconds. There were no cursor demotions, the
largest pinned-data charge was 2,905,858 bytes, and sampled anonymous
RSS peaked at 43,896 KiB during the write loop.

The overlap is a CPU scheduling bound on these inputs. The sweep reads
each contributing frame once after the header walk. The small pinned
charge makes a direct port of sort's full-component spill a substantial
scratch trade for this shape. A bounded first slice can target the node
component, which accounts for 88.7% of input records, and needs to price
the spill against the measured memory and time. The bench has no hotpath
build configured, so this run gives a wall and compression split without
per-function attribution of ordinary-way or relation reconstruction.

### Bounded node range dedupe (same host and baseline)

```sh
brokkr bench --iterations 1 --commit HEAD dedupe-pair --dataset denmark --base grow-9001 \
  --base_variant indexed --with grow-10007 --with_variant indexed --cache warm
brokkr bench --iterations 1 dedupe-pair --dataset denmark --base grow-9001 \
  --base_variant indexed --with grow-10007 --with_variant indexed --cache warm
```

Both commands ran twice in A/B order. A used `7476cd59` and B used
the uncommitted range change on that revision. Both inputs were fully
resident at launch in all four cells.

| Order | Arm | Run | Child wall | Write loop | Peak anon |
|---|---|---|---:|---:|---:|
| 1 | A | `73e87054` | 19.365 s | 19.214 s | 42.9 MiB |
| 2 | B | `f7f9fb3a` | 8.215 s | 8.112 s | 156.7 MiB |
| 3 | A | `79fdba60` | 19.350 s | 19.199 s | 42.9 MiB |
| 4 | B | `49df7808` | 8.165 s | 8.095 s | 162.6 MiB |

Keep the bounded node slice. Wall fell 57.6% and 57.8%. In each B cell
the node component spilled 4,181,726,588 bytes and merged 656 ranges.
Preparation took 845-853 ms, and the parallel merge took 538-543 ms.
Sampled total RSS peaked near 3.18 GiB, including mapped spill pages.
After the node ranges completed, the remaining way and relation work
and spill teardown occupied 6.69-6.71 s at about one busy core.
This gives a bound on that remaining phase without pricing dictionary
translation or ordinary-element wire retention on its own.

Every cell emitted 59,152,282 records and removed 59,152,282 duplicates.
B wrote 496,150,723 bytes against A's 495,850,755 bytes. The extra block
cuts added about 0.06% to the output. The fast path is limited to two
distinct indexed inputs with strictly separated positive node ranges
within each source. It falls back to the sweep before emitting a range
when the spill exceeds its 4 GiB budget. The unit test checks this
fallback and compares the range output with the serial sweep for repeated
versions and conflicting copies.

`brokkr check` passed all seven sweeps. The indexed Denmark cat-dedupe
verifier (`1795942986-78-cb19768f95a73607`) and indexed Denmark `unsorted`
sort verifier (`1795943024-78-35d34da1152ba385`) passed. Both used
`brokkr run pbfhogg-verify -- --pbfhogg PATH` with the snapshot from
`brokkr build --features linux-direct-io,linux-io-uring pbfhogg`.
The standard `--with` invocation handed the verifier a launcher whose
companion plan did not survive the verifier's executable copy.

An independent merge of the exact timed inputs also matched all decoded
records. The actual and oracle OPL streams both had SHA-256
`0b3fa0c60fbdd4d3ef014d04c8e77576336bb38e8cefa526663cb86d7038b9ae`.

```sh
work=$(mktemp -d data/bench-tmp/dedupe-ranges.XXXXXX)
a=data/denmark-grow-9001-with-indexdata.osm.pbf
b=data/denmark-grow-10007-with-indexdata.osm.pbf
brokkr run --features linux-direct-io,linux-io-uring pbfhogg -- cat "$a" "$b" --dedupe -o "$work/actual.osm.pbf"
osmium merge "$a" "$b" -o "$work/oracle.osm.pbf"
osmium cat "$work/actual.osm.pbf" -f opl | sha256sum
osmium cat "$work/oracle.osm.pbf" -f opl | sha256sum
```

### Ordinary way reconstruction after node range dedupe (bygg, 2026-11-29, `29ff24a1`)

The warm Denmark grow pair uses the command above. Its timer probe
`1a505c6c` took 8.444 s and wrote the same 496,150,723 bytes. The probe
ran with the node range change at HEAD. The ordinary way sweep took
6.665 s and encoded 6,616,526 borrowed ways. No way cursor demotions
changed that count. The probe sampled every 127th operation, subtracted
one empty timer sample per measured call and scaled up. The timers
below are approximate, especially for the brief interning calls.

| Work | Sampled estimate | Inclusive of |
|---|---:|---|
| Rebuild each winner's partial metadata | 136 ms | Read, timestamp and user conversion |
| Prepare way refs | 308 ms | Decode and append absolute refs to scratch |
| Encode the prepared way | 663 ms | Tags, metadata, refs and protobuf wrappers |
| Intern strings in the way sweep, 29.47 million calls | 175 ms | Destination dictionary lookup, insertion and growth |

Interning is part of encoding. Its full estimated cost is 2.1% of
command wall. A source-to-output SID map would still need lookups and
initial translations. Keep the existing dictionary path for this pair.
Ref preparation alone cost 3.6% of wall before the encoder re-packed the
same deltas. This is a serial sweep. The earlier parallel clean-cat and
shrink-repack profiles had a smaller ref-copy wall budget.
[Parallel rewrite measurements](write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634).

The trial skips decoding and re-packing refs for a borrowed way when the
sweep drops inline locations and the validated source varints are already
minimal. Nonminimal spellings still normalize to the same output bytes.
The unit test covers both forms, repeated refs, tags, metadata and
dropping embedded locations. `brokkr check` passed 18,328 tests across seven
sweeps. Denmark cat-dedupe (`1795946515-78-66b3955f4086bb37`) and indexed
unsorted sort (`1795946549-78-fea7e30c0487e672`) passed with artifact
`9363badbf0d0aa7821f4ada7cac0393f`.

| Arm | Run | Child wall | Post-node write loop | Flush |
|---|---|---:|---:|---:|
| A1, HEAD | `5526c440` | 8.254 s | 6.741 s | 103 ms |
| B1, packed refs | `d61500a2` | 8.185 s | 6.575 s | 168 ms |
| A2, HEAD | `db597276` | 8.219 s | 6.765 s | 21 ms |
| B2, packed refs | `4453fda3` | 8.176 s | 6.577 s | 154 ms |

Every cell spilled the same 4,181,726,588 bytes for the node range pass
and removed 59,152,282 duplicates. The post-node write loop stayed at
one busy core and shortened by 166-188 ms. Whole-command wall fell 0.8%
and 0.5% and peak anonymous memory was comparable. The trial was shelved
under the wall-time threshold used for that decision.

### Packed way refs in the overlap sweep (bygg, 2026-11-29, against `78edb35b`)

Re-ran the same warm Denmark grow pair using the A/B commands above.
A used `--commit HEAD` at `78edb35b` (artifact
`180784e4a2b1c151ef875f1a55606671`). B used the packed-ref patch applied
directly to that revision (artifact `efa313809b7544e8db534a18434e00e6`).
Brokkr verified all 494,540,173 bytes of `grow-9001` and 493,213,681 bytes
of `grow-10007` resident at each launch. The kernel and performance
governor matched across all eight cells.

| Order | Arm | Run | Child wall | Node prepare | Node merge | Post-node write loop | Flush |
|---:|---|---|---:|---:|---:|---:|---:|
| 1 | A1 | `81b615ae` | 8.285 s | 852 ms | 542 ms | 6.796 s | 72 ms |
| 2 | B1 | `1ec1ec28` | 7.958 s | 851 ms | 535 ms | 6.505 s | 41 ms |
| 3 | A2 | `4923e3a2` | 8.303 s | 848 ms | 557 ms | 6.807 s | 67 ms |
| 4 | B2 | `c3e7ce00` | 7.987 s | 843 ms | 539 ms | 6.554 s | 22 ms |
| 5 | A3 | `bb054521` | 8.320 s | 835 ms | 538 ms | 6.757 s | 164 ms |
| 6 | B3 | `923cd883` | 8.104 s | 848 ms | 540 ms | 6.555 s | 137 ms |
| 7 | A4 | `6c581aca` | 8.201 s | 849 ms | 548 ms | 6.761 s | 21 ms |
| 8 | B4 | `dd4c4c2e` | 8.087 s | 841 ms | 560 ms | 6.548 s | 113 ms |

Keep the packed-ref path. All four pairs won, by 114-327 ms (1.4-3.9%),
with a median paired wall saving of 266 ms (3.2%). Even the slowest B
finished 97 ms ahead of the fastest A. From `DEDUPE_RANGE_MERGE_END` to
`MERGEPBF_WRITE_LOOP_END`, the way-dominated write interval shortened by
202-291 ms in every pair. That interval includes the relation sweep and
spill teardown. It averaged about one user core, with zero disk reads and
major faults in all cells. Sampled process CPU fell by 180-300 ms in that
interval. Pair 4 still won with a 93 ms longer flush in B.

Every cell merged 656 node ranges, spilled 4,181,726,588 bytes, rewrote
12,487 input blobs with zero passthrough, removed 59,152,282 duplicates,
and emitted 6,616,526 ways and 496,150,723 bytes. No cursors were demoted.
Observed peak anonymous RSS was 159-164 MiB.

One branch in the borrowed-way sweep selects the packed path when it drops
locations and the validated ref bytes are canonical. The builder shares
the same way framing, tag and metadata encoder across both ref forms.
The byte-parity fixture covers canonical refs, normalization of overlong
refs, repeated refs, tags, metadata and discarded locations.

`brokkr check` passed all seven sweeps (18,381 tests). The indexed Denmark
cat-dedupe verifier passed all six cat runs (`1795962994-78-5da290f1a5817fa1`)
with B's artifact passed via `--pbfhogg`. The initial `--with` launcher
lost its companion plan when copied by the verifier.

## Whole-frame reuse across separate dedupe inputs (bygg, 2026-11-29, `c2ad5979`)

```sh
brokkr bench --iterations 1 dedupe-pair --dataset denmark --base base \
  --base_variant indexed --with twin --with_variant indexed --cache warm
brokkr bench --iterations 1 dedupe-pair --dataset denmark --base base \
  --base_variant indexed --with dedupe-probe-copy --with_variant indexed --cache warm
brokkr sidecar c5ffeda0 --durations --human
brokkr sidecar c5ffeda0 --counters --human
brokkr sidecar 2112643e --counters --grep dedupe_probe --human
brokkr sidecar cab20fb2 --counters --grep dedupe_probe --human
```

The registered `twin` run `13751201` was refused before planning.
That fixture concatenates Denmark with itself for sort and lacks the
`Sort.Type_then_ID` header that `cat --dedupe` requires. For the second
command, `dedupe-probe-copy` temporarily pointed to `cp --reflink=auto`
of the indexed base. The files had separate inodes and the same input
digest (`55760485369644887ae34df411b8034e`), so the sweep used distinct
sources even though each input frame had an exact peer. Both inputs
were fully resident at launch.

Clean run `c5ffeda0` took 1.195 s. The index and plan took 6 ms, the
write loop 1.040 s at 28.8 busy cores, and flush 143 ms. The sweep put
14,792 input frames into 7,396 overlap runs, with zero passthrough or
copy ranges. It removed 59,152,282 duplicates and wrote 495,850,755 bytes.
Compression of the output took 11.07 worker-seconds.

In probe run `2112643e` (1.330 s), all 7,396 runs had a single input
range and byte-identical frame contents across both files. The probe
independently decoded the representative and checked its kind, strict
canonical ID order, uniqueness and count. The normal sweep checked the
range and verified both copies. Each run emitted the first copy's
entire record set and one rebuilt output frame. Of those 7,396 frames,
6,385 (86.3%) had exactly the same uncompressed `PrimitiveBlock` bytes
and zero had the same complete frame bytes.

Probe `cab20fb2` (1.337 s) split the comparison into framing layers.
Zero `BlobHeader`s, zero `Blob` envelopes and zero codec streams matched.
The codec comparison checks the payload field's encoding and bytes
independently of the framing fields. Both probes wrote the same total
bytes as the clean cell. Close broader whole-frame reuse for this input
shape. Copying the compressed stream under a regenerated header also has
zero coverage under the sweep's current output encoding. Keep the
existing raw dense-node proof and treat changed encoding as a separate
proposal. The probes and temporary snapshot were removed.

## Self-dedupe shares pinned inputs (bygg, baseline `d64b3548`)

Repeated pinned files, including hard links, are indexed once. Alias frames
share a decoded block while retaining multiplicity and argument precedence.
An isolated raw dense-node frame can pass through when IDs are strictly
ordered and unique, tags and metadata are absent, and the framing matches
what the sweep would write. Such frames are rare in real inputs.

Warm-cache `dedupe-self --dataset germany --cache warm`, `--iterations 1`,
on bygg. A is HEAD `d64b3548` and B is the working tree on `d64b3548`.

| Arm | Wall | Run |
|---|---:|---|
| A | 9.9 s | `787297cc` |
| B | 8.1 s | `e6dc11c4` |
| A | 9.9 s | `16d7f81c` |
| B | 8.1 s | `82765628` |

Wall time fell 18 % in both pairs. Denmark `verify cat-dedupe` passed on B.

### Indexed self-dedupe reframe coverage (bygg, 2026-11-29, `8c5100a1`)

`brokkr bench --iterations 1 --hotpath copy-pbf --dataset germany --variant
indexed --dedupe yes` took 8.157 s (`fdc0f836`). The planner sent all
124,922 logical frame entries to 62,461 overlap runs and counted zero
passthrough frames. Aliases saved 62,461 decodes. The writer received
62,463 sweep chunks and zero single raw frames or copy ranges. The
reframed passthrough handoff handled zero frames and zero bytes.
Forced raw sort exercises that branch.
[Shared reframe handoff measurements](sort.md#reframed-passthrough-handoff-bygg-2026-11-29-8c5100a1).

## Dedupe winner relations without a member vector (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Denmark `copy-pbf --dedupe yes`, `--iterations 1` interleaved: `1361533e`
1.2 s `3806bf9d`, 1.1 s `14a0fb04`; `da1f1a55` 1.2 s `83b51430`, 1.2 s
`8788f3aa`. Neutral at this resolution.

## Type-filtered cat skips rejected bodies (bygg, working tree on `c0ec89ca`)

Type-filtered cat uses readable indexdata in the blob header to select
frames. It checks the declared extent of rejected frames and skips their
bodies without allocating them. It buffers kept frames and decodes
unindexed blobs to select elements. On refusal it discards the staged
writer, so nothing is published.

On bygg, A is HEAD `c0ec89ca` and B is the working tree on `c0ec89ca`
for the variant under test. Cells are interleaved, each with `--iterations 1`,
with one fstrim at the head of the planet suite.

Final `copy-pbf --dataset planet` with header skipping and buffered kept
frames:

| Workload | Arm | Wall | Run |
|---|---|---:|---|
| `--type way` | B | 29.8 s | `7a1dc8db` |
| `--type way` | A | 32.4 s | `544afb63` |
| Plain | B | 42.4 s | `d3b89dd3` |
| Plain | A | 54.4 s | `a9225b83` |

Filtered wall time fell about 8 %, consistent with the earlier bounded
range pairs. Plain passthrough is neutral. Its copy path is unchanged from
HEAD and its cells vary by about 10 s on this host. Denmark `verify cat`
passed on the final B.

### Rejected range-copy experiment

On bygg, earlier `copy-pbf --dataset planet` cells compared HEAD
`c0ec89ca` (A) with the working tree at that revision (B). B skipped
rejected bodies and submitted kept frames as source ranges.

| Range submission | Workload | Arm | Wall | Run |
|---|---|---|---:|---|
| Unbounded | `--type way` | A | 33.2 s | `8fa9c0f8` |
| Unbounded | `--type way` | B | 37.2 s | `61b84fcf` |
| Unbounded | `--type way` | A | 28.6 s | `7c2dc85d` |
| Unbounded | `--type way` | B | 30.0 s | `c0113a7e` |
| 16 MiB | `--type way` | B | 29.6 s | `48b40018` |
| 16 MiB | `--type way` | A | 31.5 s | `873d47a2` |
| 16 MiB | `--type way` | B | 28.3 s | `8840e914` |
| 16 MiB | `--type way` | A | 31.5 s | `52983ab5` |
| 16 MiB | Plain | A | 43.5 s | `118d9659` |
| 16 MiB | Plain | B | 64 s | `e0cc5b4f` |
| 16 MiB | Plain | A | 54.1 s | `16d20848` |
| 16 MiB | Plain | B | 65 s | `de159370` |

Buffered cat range copy was removed. Unbounded ranges lost on filtered
cat. Submitting at 16 MiB recovered the filtered gain, but plain passthrough
was substantially slower in both pairs. The likely cause is that the
buffered backend executes `copy_file_range` serially on its writer thread,
while buffered frame transfer overlaps producer reads with writer writes.
Revisit with a backend that executes independent ranges in parallel.
The existing parallel writer can do that for separate submissions,
while each submitted range remains a single job. These cells measured
the serial buffered sink.

## Cat passthrough (indexdata generation)

No `--type` filter. Decompresses each blob to scan IDs/tags, reframes BlobHeader
with indexdata+tagdata, preserves original compressed bytes. No re-compression,
except a block no single index describes, which is re-encoded.

| Dataset | Size | Time | Notes |
|---------|------|------|-------|
| Denmark | 461 MB | **2.8s** | commit `69a127f`, buffered |
| Europe | 32.4 GB | 112s | commit `69a127f`, `--direct-io`, `--type node,way,relation` (filtered path, +3.8% size) |
| Planet | 87 GB | **86.5s** | commit `aee7727`, buffered, UUID `5d90623f`, `--bench 1` |

### Raw cat reframe cost (bygg, 2026-11-28, `e3646ded`)

`brokkr bench --iterations 1 --hotpath copy-pbf --dataset germany --variant
raw` ran twice with temporary timers around the frame body read, index
scan and reframe. Both runs opened and reframed all 62,461 data blobs.

| Run | Wall | Body reads | Inflate | ID and tag scan | Reframe | Writer flush |
|---|---:|---:|---:|---:|---:|---:|
| `64ff4ba2`, cold input | 2.262 s | 1.53 s | 14.00 s | 10.22 s | 0.284 s | 0.516 s |
| `d0fa6af7`, warm input | 1.687 s | 0.493 s | 14.62 s | 11.21 s | 0.306 s | 0.592 s |

Body reads are serialized. The inflate, scan and reframe columns are
summed across calls, with the work after the first frame on the frame
pool. Reframe includes header construction, allocation and the extra body
copy. It accounts for about 1.2% of the measured inflate, scan and reframe
time in each cell. The cold cell issued 4.42 GB of sampled input reads
and the warm cell issued none. Both output files were 4,878,750,591 bytes.

Verdict: close the cat-only reframe copy. Its worker cost is small, and
the input body is still needed for inflation before the new index can be
written. The diagnostic timers were removed.

### Raw cat keeps the other blob header fields (bygg, 2026-12-26, against `e61126a1`)

Plain cat now builds the new `BlobHeader` from the old one, field by field, and
no longer from the index and tag keys alone. `brokkr bench --rounds 8 copy-pbf
--dataset germany --variant raw`, invocation `b4af5dcc`: the change was faster
in 7 of 8 rounds, median 1.274 s against 1.378 s, median paired difference
-51 ms. The first five rounds took 1.2 to 1.4 s on both arms. From the sixth
on both took 4 to 12 s, but for one cell of the change at 1.4 s (`bcf831e0`),
so those rounds say little. Verdict: no cost. That it is faster is not claimed.

### Unindexed blobs on the frame pool (bygg, 2026-11-26, against `131e68ea`)

Plain cat now copies an input's indexed prefix on the walk, processes the
first blob without indexdata on the calling thread, and hands the rest of
the walk to the frame pool (`read/frame_pool.rs`), whose workers
decompress, scan and reframe while the calling thread writes the results in
input order. Germany raw (`brokkr bench --iterations 1
copy-pbf --dataset germany --variant raw`), interleaved: baseline 20.4 s
(`d1f31fc3`) and 20.7 s (`de1da92e`); variant 2.3 s (`a7c4e8ba`, dirty) and
1.7 s (`d1232b35`, dirty; `CAT_SCAN` at 16.4 cores, 110 MB peak anon). The
indexed input takes the unchanged walk: germany indexed 1.4 s variant
against 1.2 s baseline (`0c821154`, `4566b0a0`; a first variant cell at
2.4 s, `0bbfda2c`, followed the raw cells cold). No planet cell: the
germany split already shows the serial scan gone.

Passthrough honours `--direct-io` on its reads and writes (the I/O
capability matrix in `docs/cli/commands.md`); the cells above are buffered.

The follow-up on bygg at `ded4bf80` timed the same buffered raw workload
with hotpath and fold probes. Folding took 40.9 ms cold (`e43591e0`)
and 30.2 ms warm (`4c55b156`), under 2% of wall. The fold stays on the
frame reader. [Read and fold measurements](read-pipeline.md#frame-pool-reads-and-ordered-folds-bygg-2026-11-29-ded4bf80).

The warm raw allocation profile on bygg at `a937217a` (`81ea921f`)
spent 14.3 ms creating and dropping the per-frame result channels,
under 1% of wall. [Channel measurements](read-pipeline.md#per-task-result-channels-bygg-2026-11-29-against-a937217a).

In Germany cat clean on bygg at `d877f634`, the way-ref decode and
pack estimate was 6.14 summed worker-seconds in `851014ba`. Removing
the entire slice would be worth about 2% of wall at the observed
worker rate. [Ordinary-field measurements](write-pipeline.md#packed-refs-and-member-columns-in-ordinary-rewrites-bygg-2026-11-29-d877f634).

The `--clean` path measured below ran `parallel_classify_phase` once per
kind with framed output streamed via `ReorderBuffer` (commits `6184602` +
`b347c0a`, 2026-04-27). Planet `cat --clean version`: **5m34s wall, 750 MB
peak anon** (UUID `f2315551` at `4fc8e35`, 2026-04-27 overnight; previously
`7c4e03eb` 5m48s/835 MB at `b347c0a` re-bench - 14 s wall, 10 % anon
improvement attributable to single-shot variance). The path has since become
one `parallel_classify_phase_ordered` pass per input (every scheduled blob
decoded once, output in input order), so these figures describe the per-kind
one; the one-pass shape is measured in "cat --clean's peak against the README
row".

Sidecar phases across the two shapes: the per-kind shape's `CAT_NODES_*`,
`CAT_WAYS_*` and `CAT_RELATIONS_*` pairs bracketed execution barriers. The
one-pass shape at `8da26b23` replaced them with a single `CAT_FILTERED_*`
pair; a later change (2026-10-26) brought the per-kind names back inside it,
as write-side kind transitions (`KindPhase` in `crates/lib/src/commands/cat/mod.rs`).
Decode of the next kind overlaps a row by up to the pool's admission window
of tasks, and the wait for the first next-kind result lands in the row
before, with no time bound the code enforces. So a per-kind row compared
against this baseline is approximate, the short relation row least of all;
the wall is the exact comparison, and `CAT_FILTERED_*` the exact ordered-pass
total (it excludes the schedule walk and the final flush). Runs from
`8da26b23` until that change carry no per-kind rows.

### The clean-version zero-claim escape is within noise on cat --clean (plantasjen, 2026-11-23, against `fa235757`)

`--clean version` on a versioned dense node now marks its kept columns
explicit and writes the node plain where one holds a value a versionless
slot reads as padding (a 0 timestamp, a changeset or uid of 0 or below, an
empty user); every dense add tests a column mask where it tested a bool.
`copy-pbf --dataset planet --clean yes`, `--iterations 1`, interleaved
A B A B, A at `fa235757` via `--commit`, B the uncommitted change:

| A, `fa235757` | B, explicit-claims escape |
|---|---|
| 285 s (`12a67ef6`), 284.7 s (`2f38de1d`) | 289 s (`c223ff8c`), 288.0 s (`7374c51c`) |

B is about 1.2 % slower in both pairs, under the 2-3 % rule; the sidecar
puts the difference in `CAT_NODES` (+2 %, 173.4 s against 177.2 s), the
other phases level. Output grows from 97,412,026,991 to 97,413,975,050
bytes (+1.9 MB), so planet does carry versioned nodes with a kept zero
field that now go plain. Neutral; no further cells.

### Fallible timestamp conversion and the plain escape cost nothing on cat --clean (plantasjen, 2026-11-21, against `53b1b54d`)

The re-encode metadata conversions became fallible (a `Result` timestamp,
an out-of-line rescale for non-default `date_granularity`) and every dense
add checks one `zero_timestamp_claim` flag (now the `explicit` column mask), in the commit after
`53b1b54d`. `copy-pbf --dataset planet --clean yes`, `--iterations 1`,
interleaved A B A B, A at `53b1b54d` via `--commit`, B the uncommitted
change:

| A, `53b1b54d` | B, fallible conversion |
|---|---|
| 284 s (`0159dc53`), 304 s (`47c4b9a3`) | 304 s (`6e99afb6`), 295 s (`432a6d27`) |

Medians 294 and 299.5 s, pair signs disagree (+20 s, -9 s), and A itself
moved 20 s between its cells: drift, not the change. Neutral by the 2-3 %
rule; every other re-encoder runs the same per-node conversion, so no
further cells were run.

### Exact node coordinate accessors cost nothing on cat --clean (plantasjen, 2026-11-20, against `5cd381d2`)

The re-encoders' node coordinate conversion became exact and fallible
(checked `i64` scaling and checked `i32` narrowing, refusing a wrapped
value) in the commit after `5cd381d2`. `copy-pbf --dataset planet --clean
yes`, `--iterations 1`, interleaved A B A B, A at `5cd381d2` via
`--commit`, B the uncommitted change:

| A, `5cd381d2` | B, exact accessors |
|---|---|
| 284 s (`dbffbc8f`), 285 s (`161e83ab`) | 284 s (`46a98815`), 286 s (`6921c5de`) |

Neutral. Every other re-encoder runs the same per-node conversion, and the
extract and geocode cells of the same checked conversion (see extract.md
and geocode.md) were neutral too, so no further cells were run.

### cat --repair leaves the hot paths alone (bygg, 2026-11-10, `9bb34208` against `1d982110`)

Guard cells for the repair route: plain and clean cat must not move.
After a trim, `--iterations 1`, both arms `--commit`, A B B A, planet:

| Cell | A, `1d982110` | B, `9bb34208` |
|---|---|---|
| copy-pbf | 42.4, 53.5 s (`81b09e34`, `4e6d523f`) | 42.4, 41.0 s (`46a017b2`, `15d2e5f4`) |
| copy-pbf `--clean yes` | 147, 148 s (`12395af3`, `2b2fd2bb`) | 143, 142 s (`80656be4`, `3861ee68`) |

Plain cat is unchanged; A's 53.5 s cell is the fourth after a trim and
reads as drive state, the other three matching. Clean is neutral to
slightly faster. Kept.

### cat --clean's peak against the README row (bygg, 2026-11-03, at `1f93e674`)

Planet `cat --clean version`, stored cell `6f9896db`, `--bench 1`, 30
workers: 146 s, 766 MB peak anon. The peak rises through the run and is set
in the `CAT_RELATIONS` segment, the last (segment peaks 289 MB in the pool's
first 112 ms, then 627, 720 and 766 MB). The README's 750 MB is `f2315551`
(plantasjen, `4fc8e35`, the per-kind phases under the two-arena cap, 25
threads at peak against this cell's 33, so 22 workers against 30); this cell
is 2 % above it with 36 % more workers, inside the noise floor. The
encode-storage cells above (824 and 838 MB) ran before the string table
moved into the encode buffer and the worker decode buffers took the pool
limit; which of those moved it was not measured.

The ordered pool's 64-task window does not hold it. Stall counters:
`ordered_pool_result_recv_wait_ns` 130.4 s (89 % of the wall, the consumer
idle for want of a result), `ordered_pool_window_wait_ns` and
`ordered_pool_result_send_wait_ns` 0. The consumer only writes raw frames,
so results in flight stay near one per worker and the window binds only
behind a slow head. Zero window wait says the admission window did not bind
in this run; consumer receive wait is not worker idle time, so it does not
prove no result ever waited behind a slow head. The peak is the workers' own
working sets: decode, read and encode buffers and frames of the blob in
hand.

### cat --clean across the single ordered pass (bygg, 2026-11-09, `a05b3d25` vs `8da26b23`)

Planet `cat --clean version` on `planet-20260223-reindexed`, the parent
(three per-kind phases, a `ReorderBuffer` each) against the commit that made
it one ordered pass with a private 64-slot credit window. Both arms built as
`--commit` worktrees (brokkr#105 cancels), `--bench 1`, A B B A, untrimmed:

| Cell | Commit | Wall | Peak anon | Avg anon |
|---|---|---|---|---|
| `8b442cca` | `a05b3d25` | 229.3 s | 1,043 MB | 941 MB |
| `5cba4939` | `8da26b23` | 231.4 s | 1,104 MB | 902 MB |
| `91b5ebba` | `8da26b23` | 233.3 s | 1,097 MB | 871 MB |
| `c726040f` | `a05b3d25` | 228.7 s | 1,077 MB | 959 MB |

The one pass is 0.9 % and 2.0 % slower in the two pairs, below the noise
floor: no measurable net cost. Peak anon is 2-6 % higher and average anon
4-9 % lower, the per-kind phases' tails replaced by one steady pool. Phase
split (`8b442cca` vs `5cba4939`): schedule walk 6.2 vs 5.4 s, the work 223.1 s
across the three kind phases vs 226.0 s in `CAT_FILTERED`, both at 26-27
cores. Writer stalls match: `writer_recv` 88.5 % of the wall on both,
`writer_pipeline_send` 12.8 vs 12.3 s. Both arms predate `25172fc3`, so both
ran under the two-arena malloc cap; that is why they sit near 230 s against
the 146 s at `1f93e674` above.

Not answered: whether the 64-slot window stalled workers behind a slow head
at `8da26b23`. Its credit gate parks the dispatcher on a condvar and counts
nothing (`ordered_pool_*_wait_ns` arrive with the engine in `c2409c45`), and
a net-neutral wall does not rule out a stall offset by savings elsewhere.
With no regression to attribute, the historical gate was not instrumented.

## Plain cat across the one frame decoder (bygg, 2026-11-09, `2c12a955` vs `307982d7`)

`307982d7` moved the raw-frame walks from a zeroed `vec!` plus
`read_exact` to a capacity-sized `Vec` filled by a bounded `read_to_end`.
`FileReader` implements only `read`, so std's default `read_buf` still
zeroes every payload byte, and a zeroing reader keeps `read_to_end` at
8 KiB-and-doubling read sizes. Plain `brokkr cat --dataset planet --bench
1`, `planet-20260223-reindexed`, both arms `--commit` worktrees, buffered,
order A B B A, untrimmed:

| Arm | Wall | utime | read syscalls | minflt | peak RSS |
|---|---:|---:|---:|---:|---:|
| `2c12a955` (`e304c6b0`) | 42.7 s | 2.32 s | 101,646 | 435k | 80 MB |
| `307982d7` (`451494a3`) | 50.4 s | 2.95 s | 351,017 | 148k | 43 MB |
| `307982d7` (`a124a95e`) | 78.5 s | 3.17 s | 351,017 | 181k | 52 MB |
| `2c12a955` (`8b78f088`) | 84.6 s | 2.55 s | 101,646 | 583k | 79 MB |

The walls climb with every back-to-back 92 GB write and the pair deltas
change sign: no wall difference is detectable. The run is I/O bound
(0.2-0.4 cores, stime flat at about 15 s); the new walk costs about 4.9
more read syscalls and 12 us more user CPU per blob (0.6 s in all) on a
reader thread that is not saturated. Both arms zero the payload, so the
pair does not measure what removing the zeroing would gain.
`FileReader::read_buf` is not writable on stable Rust, and `resize` plus
`read_exact` keeps the zeroing. The pair covers neither
cat's descriptor admission (`56f8d9a9`, an ancestor of both arms, a
per-run cost) nor the reframe's `MAX_BLOB_DATASIZE` compare (`f9625b94`,
in neither arm, and plain cat on indexed input never reframes). Not to be
re-measured without a change to the walk's read path.

The zero-free append that followed (next section) is such a change and was
measured there.

### Leased direct passthrough (bygg, 2026-11-30)

Indexed Germany, one iteration per cell of
`brokkr bench copy-pbf --dataset germany --direct-io yes`. Baseline
`8687f7ad` is the leased-source snapshot `d236550f` (based on
`84e0160a`) with the same CLI io_uring option enabled and the original
whole-frame reader. Candidate is leased passthrough over `84e0160a-dirty`. Within each cache state the
first pair ran baseline then candidate, the second in reverse order.
`fincore` showed zero resident input pages before eviction-prepared
cells and all 1,159,361 pages before warm-prepared cells. The body reads
use O_DIRECT in both cases.

| Preparation | Baseline wall (run) | Leased wall (run) | Delta |
|---|---:|---:|---:|
| Evicted, A/B | 2293.2 ms (`18eda196`) | 2228.1 ms (`411c679e`) | -2.8% |
| Evicted, B/A | 2028.6 ms (`a6469f7d`) | 2111.3 ms (`540f41b5`) | +4.1% |
| Warm, A/B | 2269.5 ms (`4d2101d1`) | 2272.7 ms (`3da4a1e2`) | +0.1% |
| Warm, B/A | 2256.9 ms (`65e13601`) | 2232.5 ms (`8500eab7`) | -1.1% |

The cold deltas reverse sign and the warm deltas are within 1.1%. The
phase comparison puts each difference in `CAT_SCAN`; the cold baseline
varies by 265 ms while its candidate pair varies by 117 ms. The scans
used about 0.1 mean cores in the candidate and 0.2-0.3 in the baseline.
Every candidate leased 4,745,928,916 body bytes, copied zero body bytes,
moved 30,836,482 bytes at extent switches, and reported a 16 MiB pool
high water. Peak RSS across scan samples was 25,096 KiB candidate and
11,912 KiB baseline. All completed runs wrote 4,748,739,686 bytes and
reported 62,461 blobs passed through.

The eviction-prepared io_uring output arms (`--io-uring yes` with
direct input; baseline `afc2f092`, candidate `5036e315`) both exited 3:
`platform feature io-uring unavailable: io_uring creation failed: Operation not permitted (os error 1)`.
The session memlock limit was unlimited. No io_uring wall comparison
was available.

## History

### Cat passthrough (planet 497s → 86.5s arc)

The historical planet row (497s / 8m17s buffered at `69a127f`) measured a
combined cost: sequential decompress+reframe plus the `has_indexdata` /
`check_sorted_and_indexed` O(N) all-blobs-scan regression that was live
through `4ce7e93..c0ae9a7`. The seek-raw fix (`aa3147c`, buffer-preserving
`BlobReaderSource` header walk) and the short-circuit fix (`ca6711e`)
together drop the planet run from 497s to 86.5s - a 5.8× improvement at
the same output shape. Passthrough remains buffered-only; `--direct-io`
adds alignment overhead without the concurrent read/write pattern that
makes it faster for merge.

---

