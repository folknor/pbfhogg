# Getid

## `--add-referenced` on input without indexdata (bygg, 2026-12-07, `d53dfc4c` against `e532f89a`)

On a forced unindexed file every reference read and pass 2 read the whole
file: no blob claims a range to select by. Now the first read (the relation
read, or the way read when no relation is requested) reads every blob and
observes each one's ID extent of every kind it holds, and the later reads
select by those extents as an indexed file's select by claims; the way read
also encodes the selected ways of a blob that holds only ways, as on
indexed input. Germany `--variant raw --force yes --add-referenced yes`,
the configured six IDs, `--cache cold`, matched `--rounds 4`, faster in every
round:

| Arm | Measured call | Invocation |
|---|---:|---|
| `e532f89a` | 3.0 s | `0ad34498` |
| `d53dfc4c` | 1.4 s | `0ad34498` |

The figures are the measured call; each cell's wall, with the cache
preparation, was about 3.2 and 1.6 s. In a cell of the first variant
(`1b8ab356`) the way read took 18 blobs and pass 2 144, where the base
read 62,461 each (`e23c8370`). The relation read, the one full read left, is
the remaining cost.

## Ways kept between the reference read and the output (bygg, 2026-12-04, against `334163bf`)

Question (pbfhogg#109): `getid --add-referenced` read and inflated the selected way
blobs twice, once for their node references and once to write them. What does
encoding them on the first read save? The query is every ID of the Denmark file
against planet: 17,487 of planet's 17,529 way blobs, 7.6 million ways written. Cold
page cache, host kernel Linux 7.3.7 (xanmod):

```sh
brokkr bench --rounds 4 --commit 334163bf --commit VARIANT id-select --dataset planet --add-referenced yes --ids-dataset denmark --id-osm-file indexed --cache cold
```

| Arm | Rounds | Median |
|---|---|---:|
| `334163bf` | 38.7, 38.1, 38.7, 38.7 s | 38.7 s |
| ways kept | 32.1, 32.2, 31.6, 32.2 s | 32.2 s |

Faster in 4 of 4, median paired difference -6.5 s (invocation `31f78147`). The variant
is `36019b9c`, an earlier state of the landing commit. The way phase took 7.2 s
instead of 6.7 and the output pass 16.6 s instead of 23.6. Every way blob was kept.

Sampled peak resident memory was 4.51 to 4.55 GB against 4.22 to 4.38. The kept frames
held 298 MB in a prototype (`2e7d13c1`). That prototype walked each block twice, for
the references and then to encode, and saved only 2.4 s, so the two share one walk. A query naming a few ways has nothing to
gain: its way phase reads a handful of blobs. The landing code writes kept output from
a different hook of the pool and was timed once, at 31.9 s (brokkr run `ef844127`).

Past the budget the change is neutral. Every ID of the Germany file out of planet, two
matched rounds, cold: 50.0 and 49.5 s before, 49.8 and 49.7 s after (invocation
`b1f7f659`, `334163bf` against `cad6d0a3`). 1,162 of 17,526 way blobs fit in the 384 MiB.

## Removal from indexed input reads whole frames (bygg, 2026-12-03, against `4aabc0de`)

`getid --invert` on indexed planet, cold, single cells: 85.9 to 30.6 s, and 99.8 to 41.6 s on the
planet of 1.45 million small blobs. The cells and the mechanism are in
read-pipeline.md, "Read-ahead for whole-file walks outside the pipelined read".

## Single-pass getid on the pipelined reader (bygg, 2026-12-03, against `3b0c1391`)

Question (pbfhogg#112): what do the walks that start no speculative helpers
cost? Nine fixed IDs (six on Germany), `id-select`, single cold cells with the
input's page cache evicted first (`--cache cold`), and best of three with the
headers cached by the run before. Host kernel Linux 7.2.14 (xanmod). The old
code read one header per device latency (peak one request in flight, no CPU) on
planet, and decoded every blob on one thread on unindexed input.

| Input | Blobs | Cold, old | Cold, new | Cached, old | Cached, new |
|---|---:|---:|---:|---:|---:|
| planet `indexed` | 50,816 | 7.1 s (`1371a45a`) | 0.42 s (`f2078e8c`) | 81 ms (`2f45d7a4`) | 83 ms (`042bff12`) |
| planet `altw` | 197,585 | 19.3 s (`59f6504c`) | 0.94 s (`552132de`) | 186 ms (`63b3b36a`) | 172 ms (`c1b9ac08`) |
| planet snapshot `8k` | 1.45 M | 124 s (`9b8898d3`) | 5.1 s (`34f9fae9`) | 700 ms (`079375f5`) | 813 ms (`344a1438`) |
| Germany `raw`, `--force yes` | 62,461 | 20.6 s (`08399da7`) | 1.1 s (`d4abeff6`) | - | - |

The new cells are of the final code. The old ones are earlier runs, not matched
rounds. A cold planet query also leaves the pages its warmers searched for frame
starts in the page cache: 327 MB of reads counted (`58e0112f`,
`pipeline_positional_seed_search_bytes`). A repeated query searches much of the
same.

Output is compressed and framed on the decode workers, so that the writer needs
no pool of its own after the read's helpers exist. The case that writes most,
`--invert yes --force yes` on Germany `raw`, cold, three iterations each: 7.4 s
framing on the writer's pool (`38d44eb3`), 7.4 to 7.5 s on the decode workers
(`34cc53c1`). No difference.

Positional reads used to evict the whole consumed prefix after every frame,
skipped ones included, and so dropped the header pages: repeated `altw` queries then
took 0.3, 1.1 and 1.0 s (`ffbe8daf`). The cells compare whole designs; they do
not separate what the helpers, the routing and the eviction each gave.

Verdict: one scan for every input; the blob-count dispatch is gone from getid
(ADR-0006). The 0.11 s on a cached 1.45 M blob file is accepted. The old `8k`
cell was 28 s on 2026-11-10 (below), when the arm streamed; reading by position
without helpers (`76b125ab`) is the likely cause of the 124 s, not isolated.
Not run: matched rounds, `--direct-io`, broad queries, slower storage.

## Streaming a PBF ID list (bygg, 2026-11-29, against `60a723ad`)

```sh
brokkr bench --iterations 1 --commit HEAD id-select --dataset denmark --ids-dataset germany --id-osm-file indexed
brokkr bench --iterations 1 id-select --dataset denmark --ids-dataset germany --id-osm-file indexed
```

A is local HEAD at `60a723ad`. Indexed Germany supplied the ID list and
indexed Denmark was the selection target. Before each cold cell a
sequential read warmed the Denmark file, then Python opened the Germany
file read-only and applied file-scoped `POSIX_FADV_DONTNEED`. The valid
warm pair added `--warm-inputs yes` to both commands, so Brokkr prepared
and verified residency under the lock before each child. Walls exclude
cache preparation.

| Cache | Arm | Child wall | ID-list `SCHEDULE_SCAN_LOOP` | `GETID_SCAN_START` from launch | Denmark `GETID_SCAN` | Run |
|---|---|---:|---:|---:|---:|---|
| Cold 1 | A | 4.832 s | 1.262 s | 3.055 s | 1.769 s | `4263fe4d` |
| Cold 1 | B | 4.124 s | 2.131 s | 2.305 s | 1.797 s | `16f88213` |
| Cold 2 | A | 4.877 s | 1.244 s | 3.104 s | 1.766 s | `f95a3e11` |
| Cold 2 | B | 4.206 s | 2.162 s | 2.397 s | 1.780 s | `59344e0a` |
| Warm | A | 3.844 s | 35 ms | 2.048 s | 1.769 s | `b2492944` |
| Warm | B | 3.803 s | 1.615 s | 1.977 s | 1.796 s | `66a789c2` |

Keep streaming. Cold wall fell 14.7% and 13.8%, with 750 and 708 ms
saved before the Denmark scan. The streaming walk includes time waiting
for descriptor queue space while workers decode and the consumer merges
ID batches. In the first cold pair, discovery averaged 0.2 busy cores
in A and 10.4 in B. Each cold German walk opened 77 prefetch episodes.
Both inputs had zero header cache misses in the valid warm pair, which
was within 1.1% wall. The Denmark target walk also had zero misses in all
four cold cells. Every matched cell scheduled 62,461 Germany blobs and
wrote 68,627 Denmark elements.

The first shell-warmed A (`88dcb547`, 3.651 s) had zero header misses.
B (`591287a7`, 4.890 s) waited for the lock and then had misses and
sampled device reads on both files. The next B (`9cee7503`, 4.254 s)
also had misses on both files and `fincore` had already shown partial
residency at launch. Those cells were replaced by the matched
`--warm-inputs yes` pair above.

The 16-descriptor and 32-result queues keep the per-blob merge bounded.
The partial-index regression puts an unindexed tail beyond the queues
and a corrupt payload earlier in the file. The framing refusal wins
after workers have run. `brokkr check` passed with 18,443 tests.

On indexed Denmark, `getid -I` using that file as both the ID list and
the selection target produced a byte-identical 495,850,755-byte PBF
against HEAD. The candidate passed `check --ids --index`, and its full
OPL stream matched `osmium getid -I` across 59,152,282 elements.
The Denmark `getid-removeid` and `getparents` verifies passed in
`1795989887-937-92b7bf985df8474d` and `1795989889-1663-47d2d004aeffcd47`.
[Pipeline contract](../pipeline.md#getid--getparents).

## Cold discovery for a PBF ID list (bygg, 2026-11-29, `99b31fdb`)

The `--id-osm-file` reader scheduled every indexed Germany data blob
before projecting IDs. A temporary bench passed the same file as the ID
list and stopped at `SCHEDULE_SCAN_LOOP_END`. The framing span was
1.259 s (`fb9a3783`) after file-scoped `POSIX_FADV_DONTNEED`. The
ID-list reader used a completed schedule and the unordered pool with
a serial ID-set merge.
[Dense consumer comparison](read-pipeline.md#cold-header-walks-by-dense-consumer-bygg-2026-11-29-99b31fdb).

## getid scopes validation to selection and retained output

The PBF ID-list read and dependency discovery use selective projection
and checked-span replay. The include and invert paths check retained
fields before re-encoding, including metadata on referenced objects
whose tags are stripped. See
[DEVIATIONS.md](../../DEVIATIONS.md#id-and-reference-commands-validation-follows-the-fields-used).

On bygg, A is HEAD `aa824014` and B is the working tree on that commit.
Planet `id-select` used nine fixed IDs, with `--iterations 1` per cell.

| Arm | Wall | Run |
|---|---:|---|
| A | 6.2 s | `77f7575c` |
| A (repeat) | 104 ms | `fcdd6b69` |
| B | 86 ms | `2f481a24` |
| B | 89 ms | `d902010f` |

The first A cell paid 6.14 s in `GETID_SCAN` for a cold header-index
read. The query skipped the same 50,813 blobs and returned the same
nine elements. Verdict for this tiny-wall workload is neutral based on
the warm cells. `getid-removeid` passed on germany.

## getid --add-referenced selects blobs by claimed ID range (bygg, 2026-11-26, against `50865b13`)

The one header walk keeps each blob's claim; the way read, the second
relation read and pass 2 read only the blobs whose claimed range holds an
ID they need, and pass 2 runs on the ordered pread pool instead of the
fused pipelined reader. The first relation read still reads every
relation blob. Baseline `--commit 50865b13`, variant the uncommitted
change, `--iterations 1` cells in B V B V B V order unless noted.

Germany (`getid_ids`, each kind's extreme IDs; 62,461 data blobs): baseline
2.9, 1.7, 1.6 s, variant 1.3, 1.3, 1.3 s. That order is unbalanced: the
baseline's pass 2 reads the whole file through the pipelined reader,
which evicts what it read, so every variant cell followed a cold file and
paid a cold header walk (`SCHEDULE_SCAN_LOOP` 1242 ms in `f3ca2c71`
against 31 ms in the baseline `66a20e70`). With each arm following
itself, `--iterations 3`: variant 83, 84, 82 ms (`587a8c5f`), baseline
1.6, 2.9, 2.9 s (`b03b7ffb`). Phase split, baseline `66a20e70` against
variant `f3ca2c71`: `GETID_WAYS` 490 ms to 3 ms (18 of 8,696 way blobs,
`getid_way_phase_blobs`), `GETID_PASS2` 1076 ms to 14 ms (144 blobs,
`getid_pass2_blobs`), `GETID_RELATIONS` 31 against 36 ms. Same output:
814 nodes, 21 ways, 2 relations.

Planet (built-in Denmark IDs), after `brokkr fstrim`: baseline 42.1 s
(`50bccd86`), 35.0 s (`fc5def65`); variant 7.0 s (`205ed997`), 6.9 s
(`40b7e4d3`). Baseline `fc5def65`: walk 63 ms (warm, after a variant
cell), `GETID_WAYS` 7.5 s, `GETID_PASS2` 27.2 s. Variant `40b7e4d3`: walk
6.5 s (cold, after a baseline cell), `GETID_RELATIONS` 276 ms,
`GETID_WAYS` 19 ms, `GETID_PASS2` 81 ms; 490 elements written on both. A
narrow planet `-r` query is now the header walk.

## Signed getid and getparents queries (bygg, 2026-11-18, against `f88235d2`)

getid stopped refusing negative text IDs and stopped dropping negative
`-I` IDs, way refs, relation members and relation edges (the guards went;
every insert is a plain signed `IdSet::insert`). Germany,
`id-select --add-referenced yes`, `--iterations 1` cells in A B B A B A
A B order, baseline `--commit f88235d2`, variant the uncommitted change.
Baseline 2737.6 (first cell, after its build), 2854.7, 2891.3, 2868.7 ms,
median 2861.7; variant 2898.6, 2930.4, 2899.1, 2881.9 ms, median 2898.9:
+1.3 %, noise. The phase split of the second pair puts the difference in
`GETID_PASS2`, whose code the change does not touch; the relation and way
phases, where the guards were, are level. Verdict: neutral. No
`parent-select` cell: getparents' scan, probe and writer did not change,
only the shared text parser, which runs once per query ID.

## getid's full scan skips rejected payloads (bygg, 2026-11-10, `04bacd00` against `93be495d`)

The full-scan arm prescreens each blob's indexdata from its header and
skips a rejected payload instead of copying it. Planet `8k` snapshot,
where dispatch takes the full scan, `--iterations 1` interleaved pairs,
both arms `--commit`: 28.2 s (`afbfa6ad`) against 28.1 s (`3dcce726`),
27.9 s (`01b438b4`) against 26.7 s (`168f1b05`). `GETID_SCAN` reads
92.5 GB on both arms at 0.2 cores: the scan is bound on disk read, and a
skipped payload is still read through the buffered reader, so the change
saves only the copy. Within noise to slightly faster; kept, as it does
less work. The low-density control on the walker arm was not run, since
that arm's code did not change.

## getid --add-referenced follows relation members (bygg, 2026-11-03, against `7bdd2813`)

`getid --add-referenced` gained osmium's relation closure: one split
header walk serves a relation read (`GETID_RELATIONS`: the requested
relations' members and every relation-in-relation edge), a second
relation read only when the closure reaches a relation not requested, and
the way read (`GETID_WAYS`) over the requested and pulled-in ways. The
bench ID set requests three relations, so the variant cell does more work
than the base: its relations pull in 9 more ways and about 400 more nodes
(`getid_dep_way_ids` 12, `getid_dep_node_ids` 472 against 76), and no
relation in a relation is reached, so the second read does not run.

Planet `planet-20260223-with-indexdata`, `--bench 1`, base `7bdd2813`
(stored, `4f9572e9`) against the working tree (`--force`, not stored):

| Cell | Wall | `GETID_RELATIONS` | `GETID_WAYS` (base: pass 1 after the walk) | Pass 2 | Peak anon |
|---|---:|---:|---:|---:|---:|
| base | 40.9 s | | 8.8 s | 25.2 s | 402 MB |
| edges in a `Vec`, dropped after the closure | 41.1, 41.2 s | 0.29, 0.30 s | 8.7, 8.6 s | 25.2, 25.4 s | 572, 591 MB |
| edges in their own anonymous mapping | 41.2 s | 0.31 s | 8.7 s | 25.3 s | 412 MB |
| control: no relation requested | 40.9 s | | 8.8 s | 25.3 s | 391 MB |

The relation read finds about 1.04 million relation-in-relation edges
(`getid_relation_edges`, 16 bytes each). Holding them in a `Vec` and
freeing it after the closure cost 170-190 MB of peak memory, none of it
live: `mallinfo2` after the way read showed a 541 MB arena with 0.2 MB in
use, against 35 MB in the control. Freeing a large mmapped block raises
glibc's dynamic mmap threshold, so the way read's and pass 2's decompress
buffers came from the arenas instead of mmap and stayed resident once
freed; leaking the `Vec` instead brought the arena back to 128 MB and the
peak to 445 MB. The store now lives in its own anonymous mapping
(`EdgeStore`), grown by remapping and unmapped after the closure, so it
never passes through `free`: wall and peak are within noise of the base.

