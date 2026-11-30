# Write Pipeline

## Packed dense columns re-judgment (bygg, 2026-11-29, against `254a57ae`)

A is HEAD `254a57ae`. B ports the dense-node portion of the earlier
[packed-column prototype](#packed-column-encoder-neutral-bygg-baseline-b25180b3).
It appends varints as nodes arrive and emits the packed columns at flush.
The trial keeps the current way and relation builders and the snapshot
path that supplies an already packed dense body. An optional dense run
can compute its exact wrapped length from the column lengths before
choosing between its dense form and the plain shadow.

```sh
brokkr bench --iterations 1 --commit HEAD copy-pbf --dataset germany --variant indexed --clean yes
brokkr bench --iterations 1 copy-pbf --dataset germany --variant indexed --clean yes
brokkr bench --iterations 1 --commit HEAD reencode-pbf --dataset germany --variant indexed --elements-per-blob 4000
brokkr bench --iterations 1 reencode-pbf --dataset germany --variant indexed --elements-per-blob 4000
```

The Germany pairs ran A then B with a sequential read of the indexed
input before each cell. From B1 onward, `fincore` confirmed full residency
before launch. Cat reported at most 116 KiB of sampled process disk reads
and zero new major faults. Every cat cell wrote 6,839,413,587 bytes.

Times are in ms. Wall is the child time. Nodes and ways use the matching
START and END markers. Flush is the `writer_flush_ns` counter.

| Cat pair | A run | B run | Wall A / B | Nodes A / B | Ways A / B | Flush A / B |
|---|---|---|---:|---:|---:|---:|
| 1 | `a25c1e8b` | `e6050f14` | 10577.787 / 10533.527 | 6788 / 6793 | 3154 / 3113 | 531 / 521 |
| 2 | `5b330d05` | `5db907e4` | 10538.630 / 10562.062 | 6794 / 6813 | 3151 / 3120 | 492 / 522 |
| 3 | `fc7d3942` | `b433dd86` | 10759.540 / 10496.366 | 6807 / 6782 | 3150 / 3120 | 690 / 491 |
| 4 | `c5b4502f` | `bcfcae00` | 10531.726 / 10520.352 | 6783 / 6806 | 3148 / 3119 | 492 / 489 |

The median paired wall saving was 0.26%. The node phase rose 0.18%
at the paired median and was longer in three pairs, with about 30 user
cores in both arms. The largest wall saving was 263 ms, including 198 ms
from the final writer flush. The way phase was 29 to 41 ms shorter in B
in all four pairs. In pair 3, sampled device write wait during the flush
averaged 8.24 ms per request in A and 5.34 ms in B.

| Repack pair | A run | B run | Wall A / B | Nodes A / B | Ways A / B | Flush A / B |
|---|---|---|---:|---:|---:|---:|
| 1 | `3bb36a2e` | `8a4bd4ce` | 7264.944 / 7322.686 | 3447 / 3321 | 3094 / 3095 | 529 / 713 |
| 2, cold B | `5887a57d` | `a16fda84` | 7313.777 / 8189.514 | 3434 / 3434 | 3096 / 3139 | 589 / 202 |
| 3 | `ac917b2e` | `7533f3aa` | 7278.925 / 7176.105 | 3438 / 3321 | 3098 / 3097 | 543 / 570 |

All repack cells wrote 5,119,431,693 bytes. B2 waited for the brokkr lock
after its residency check and recorded 4,244,276 KiB of process disk
reads. The other five cells recorded zero. The two warm pairs saved
117 to 126 ms in the node span (3.4 to 3.7%) with about 29.8 user cores
in both arms. The final flush took 184 ms longer in B1 and 26 ms longer
in B3. Wall was 0.8% longer and 1.4% shorter, respectively.

### Cold-cache planet cat

```sh
brokkr bench --iterations 1 --commit HEAD copy-pbf --dataset planet --variant indexed --clean yes
brokkr bench --iterations 1 copy-pbf --dataset planet --variant indexed --clean yes
```

Germany cat's node span was flat, so the original planet workload was
checked at the same baseline. The order was A1, B1, B2, A2. Before each cell,
`dd iflag=nocache count=0` evicted only the indexed planet input and
`fincore` found zero resident pages. All four cells reported zero
writeback at preparation, read 85.43 to 85.75 GiB from disk in the sidecar
samples and wrote 97,412,460,881 bytes. Times are in seconds.

| Pair | A run | B run | Wall A / B | Nodes A / B | Ways A / B | Flush A / B | Peak RSS A / B (MiB) |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | `aac65b34` | `ce0b1a09` | 147.272 / 143.566 | 86.665 / 84.721 | 51.101 / 50.518 | 0.997 / 0.408 | 840 / 776 |
| 2 | `1f8c8ec9` | `b9a43ce8` | 147.288 / 146.205 | 87.651 / 85.634 | 50.915 / 51.126 | 0.764 / 1.350 | 814 / 786 |

Wall fell 2.52% and 0.74%. The node span saved 1.943 s and 2.017 s
(2.24% and 2.30%) at a similar core rate, with under 0.1% difference in
paired node-phase disk reads. Ways and flush moved in opposite directions
in the two pairs. Together they added 1.17 s to the first pair's apparent
saving and took away 0.80 s in the reverse pair.

### Dense encoding profile

The Germany clean-cat hotpath run `3e7e7627` (10.651 s) captured no dense
probe rows. A second run, `5b8834c0` (10.536 s), used counters and
confirmed zero calls to the sampled mandatory dense add and flush
paths. The sampled Germany input blobs have explicit zero changesets
and UIDs. Cleaning version requires plain nodes to preserve those
claims. The sampled planet blobs have positive values in those columns,
and the planet run exercised the dense path.

```sh
brokkr bench --iterations 1 --hotpath copy-pbf --dataset planet --variant indexed --clean yes --stop CAT_NODES
brokkr bench --iterations 1 --hotpath reencode-pbf --dataset germany --variant indexed --elements-per-blob 4000
```

Both source versions carried the same temporary timing probes. The
add probe sampled one call per 127 node slots, subtracted the empty
timer measurement and scaled the sum by 127. The flush probe timed
every final mandatory dense group. Totals sum elapsed time across
workers and exclude compression. The planet profiles stopped at
`CAT_NODES_END`.

| Profile | Arm | Run | Child wall (s) | Estimated adds (worker-s) | Flush (worker-s) | Sum (worker-s) |
|---|---|---|---:|---:|---:|---:|
| Planet nodes | A | `c96e78e4` | 93.902 | 337.669 | 169.605 | 507.274 |
| Planet nodes | B | `210755ec` | 92.702 | 525.743 | 2.466 | 528.209 |
| Germany shrink repack | A | `a4090923` | 8.584 | 14.522 | 6.828 | 21.350 |
| Germany shrink repack, retry | A | `8d245826` | 8.134 | 15.286 | 6.883 | 22.169 |
| Germany shrink repack | B | `9213e287` | 8.264 | 24.314 | 0.107 | 24.420 |

The planet arms each sampled 82,275,612 adds and timed 1,305,963
flushes. Repack sampled 3,326,528 adds and timed 107,308 flushes in
each cell. The repack profile baselines lost residency in the queue,
and the B input was prepared cold. Sidecar disk reads were 3.70, 5.93
and 5.58 GiB, respectively, so the repack profile walls are excluded
from the warm throughput comparison.

The flush cost fell by roughly 98% on both workloads. The separate
per-node samples estimated higher combined work, even though the
profiled planet node span fell from 86.009 to 85.123 s. A follow-up
planet pair used `CLOCK_THREAD_CPUTIME_ID` around
`BlockBuilder::encode_block` for each node block lent to compression.
That span includes string-table and tagdata encoding and excludes
compression and node adds. The walk probe selected input blobs that
produced a single output frame and captured zero calls. Planet's large
input blobs produce multiple output frames.

| Whole block serialization profile | A run | B run | Child wall A / B (s) | Node span A / B (s) | Serialization A / B (CPU-s) |
|---|---|---|---:|---:|---:|
| Planet nodes, B then A, stopped at `CAT_NODES_END` | `8f85b8d2` | `97432a47` | 94.702 / 91.902 | 86.385 / 83.782 | 180.425 / 13.460 |

Both arms serialized 1,305,968 node blocks. Serialization CPU fell
92.5%. Sidecar disk reads were within 0.08 GiB and the node phase used
about 30 cores in both arms. Near-exit process CPU fell from 2,610.9 s
to 2,531.4 s. The per-node add samples and exact block serialization
span cover different parts of the work. The profiles establish the
serialization saving, and the full paired runs establish the net
planet throughput gain.

### Correctness

`brokkr check` passed on the port with 18,393 tests and 16 ignored.
The indexed Denmark cat and repack verifiers passed in
`1795968245-211-c2891b7027a7d953` and
`1795968245-456-56cf197ebdfb0f5c`. Both used `--pbfhogg` with the
brokkr-built trial executable after the default cat launcher lost its
launch plan in `1795968237-296-aa985f23c579b867`.

### Verdict

Keep the dense-only port. The node gain repeated with the planet pair
order reversed and similar disk reads, and the exact serialization CPU
profile locates work removed from the encoder. The two warm repack pairs
saved node time with split wall results. Germany clean cat exercised
the plain route for the sampled metadata and showed a flat node span.
The packed run owns its byte buffers and delta state, and optional runs
can compare their wrapped lengths without staging a dense candidate.
All profiling probes were removed.

## Packed refs and member columns in ordinary rewrites (bygg, 2026-11-29, `d877f634`)

```sh
brokkr bench --iterations 1 --hotpath copy-pbf --dataset germany --variant indexed --clean yes
brokkr bench --iterations 1 --hotpath reencode-pbf --dataset germany --variant indexed --elements-per-blob 4000
```

The temporary probe timed semantic reconstruction after input
validation, subtracting framing from that span. It sampled every
127th call per thread for each individual ref or member operation,
subtracted the measured empty timer cost and scaled up. These are
summed worker-seconds.

| Work | Cat clean `851014ba` | Repack shrink `56504ac7` |
|---|---:|---:|
| Node reconstruction | 47.70 s | 42.90 s |
| Way reconstruction | 23.51 s | 23.45 s |
| Way ref decode into scratch | 3.12 s | 3.17 s |
| Way ref packing and field emission | 3.02 s | 3.03 s |
| Relation reconstruction | 0.96 s | 0.91 s |
| Relation member collection, including role resolution | 0.26 s | 0.24 s |
| Relation ID and type packing and field emission | 0.14 s | 0.14 s |
| Way framing, including compression | 54.99 s | 55.67 s |
| Compression across all kinds | 205.10 s | 109.80 s |

Both way probes covered all 8,696 input way blobs. The shrink
path handled 110 of 111 relation blobs, with one going through grow.
Each way ref operation had 547,776 samples, and each member operation
had 6,946. The way phases averaged 30.1 busy cores.

| Run | Wall | Ways | Final writer flush |
|---|---:|---:|---:|
| Cat baseline `3e398083` | 10.573 s | 3.131 s | 536 ms |
| Repeat cat control `4cd1d7e3` | 10.565 s | 3.149 s | 518 ms |
| Cat probes `851014ba` | 10.674 s | 3.162 s | 519 ms |
| Repack baseline `5503ff62` | 7.294 s | 3.098 s | 533 ms |
| Repack probes `56504ac7` | 7.572 s | 3.119 s | 731 ms |

The repeat cat control ran before the timers were attached. All cat
cells wrote 6,839,413,587 bytes, and both repack cells wrote
5,119,431,693 bytes. Most of the repack wall difference sat in final
flush. Baseline compression totaled 201.76 s on cat and 109.01 s on
repack.

At the observed way-phase rate, eliminating all measured ref work
would be worth about 2% of cat wall and 2.8% of repack wall. Copying
packed refs still emits the field, and input validation still scans
its packed values. The relation slice is smaller and role resolution
and interning still run for the destination dictionary. Keep the
ordinary ref and member paths. A broader attempt would need to remove
other reconstruction work, such as dictionary lookups or metadata
rebuilding. All probes were removed.

### Partial-node sizing in shrink repack (bygg, 2026-11-29, `29ff24a1`)

The temporary hotpath probes on `push_optional_node` and
`resolve_optional_run` recorded no calls in `5bc1a883`:

```sh
brokkr bench --iterations 1 --hotpath reencode-pbf --dataset germany --variant indexed --elements-per-blob 4000
brokkr results 5bc1a883 --top 100
brokkr sidecar 5bc1a883 --durations --human
```

The indexed Germany input produced 124,921 output blocks for 499,677,776
elements. The cell took 8.480 s, with 1.261 s in the discovery walk,
3.419 s in nodes, 3.097 s in ways, 162 ms in relations and 528 ms in
writer flush. Framing totaled 108.36 worker-seconds across 124,922 calls.
The two-form partial-node candidate did no work on this run. The builder
fixtures cover sparse metadata and both forms chosen by the size rule.
Defer changing the rule until a real input takes that branch often enough.

## Uncompressed bodies carried to the backend (bygg, 2026-11-30, against `84e0160a`)

Under `Compression::None` the payload is the encoded block itself, so the
writer's framing jobs and repack's workers now send the block as the
frame's body segment behind a small envelope, and each backend gathers
the two into its own slabs (direct aligned buffer, io_uring registered
slab, `pwritev` for the pool and buffered files). Compressed output
keeps the contiguous frame. Single-iteration cells, interleaved, on the
uncompressed Germany indexed input; the base is `84e0160a` built by
`--commit`, the candidate the working tree (the leased direct
input and segmented output work; repack and add-locations-to-ways read no
leased input, so only this change reaches them).

```sh
brokkr bench --iterations 1 [--commit 84e0160a] reencode-pbf --dataset germany --variant indexed --compression none --direct-io yes
brokkr bench --iterations 1 [--commit 84e0160a] reencode-pbf --dataset germany --variant indexed --compression none --io-uring yes
brokkr bench --iterations 1 [--commit 84e0160a] embed-locations --dataset germany --compression none --direct-io yes
```

| Command and output | Base | Candidate |
|---|---|---|
| repack, direct | `7ea4bfa5` 3,148 ms, `a0bbb03b` 3,154 ms | `abd85688` 3,148 ms, `b070db28` 3,162 ms |
| repack, io_uring | `8c9f7538` 3,172 ms, `6e12de12` 3,103 ms | `c947cb24` 3,109 ms, `3df6e3bc` 3,089 ms |
| add-locations-to-ways, direct | `7182942b` 4,167 ms, `3b171f2e` 4,354 ms | `d0d1fe7a` 3,908 ms, `a547dba6` 3,855 ms |

Repack's summed framing time fell from 605 ms (`4fdffc1e`) to 18 ms
(`abd85688`), and add-locations-to-ways' from 2,235 ms (`3b171f2e`) to
28 ms (`a547dba6`). Add-locations-to-ways also cut its direct writer
handoff from 2.74 s to 2.39 s and its framing permit wait from 1.58 s to
0.87 s, so its wall fell 6 to 11 %. Repack is neutral on both outputs:
under direct the writer is the bound (handoff 2.89 s either way), and
under io_uring the writer already waits about 2 s for input while the
workers' framing copy was 0.6 of roughly 85 core-seconds. A later pair
(`3aa9e161` 4,251 ms, `33ab8b5d` 7,469 ms) lost most worker cores in
both arms to host contention and is excluded.

io_uring writer thread, measured with the new `writer_uring_pack_ns` and
`writer_uring_range_read_ns`: uncompressed repack packed 11.0 GB into
registered slabs in 345 ms (`3df6e3bc`) and waited 685 ms on
completions; a range-heavy Germany apply-diff (`1ace29dd`, 7,375 copy
ranges, 3.16 GB) spent 61 ms packing and 537 ms in range reads,
completion waits included, while the writer waited 1.58 s of its 2.49 s
wall for input. Neither packing nor range reads leave headroom for
scheduling them away from the writer thread. That verdict is a warm one:
with the base evicted, and above all under `--direct-io`, the synchronous
range reads bound the writer, and they now run asynchronously on its ring
([apply-changes.md](apply-changes.md#asynchronous-io_uring-range-reads-bygg-2026-11-30-against-e0ed11f5)).

## Uncompressed repack assembly and packing (bygg, 2026-11-29, `accfa1bb`)

```sh
brokkr bench --iterations 1 --hotpath reencode-pbf --dataset germany --variant indexed --compression none --direct-io yes
brokkr bench --iterations 1 reencode-pbf --dataset germany --variant indexed --compression none --direct-io yes
brokkr bench --iterations 1 reencode-pbf --dataset germany --variant indexed --compression none --direct-io no
```

All cells wrote 11,045,331,943 bytes. The first command ran once clean
and once with temporary inner timing probes.

| Run | Output | Wall | Writer handoff | Writer input wait | Writer flush |
|---|---|---:|---:|---:|---:|
| `fa049088` | direct, hotpath | 3.379 s | 2,980 ms | 368 ms | 29 ms |
| `6acbccd6` | direct, clean | 3.354 s | 2,970 ms | 369 ms | 24 ms |
| `1dcfe0e4` | buffered, clean | 3.697 s | 1,608 ms | 1,563 ms | 516 ms |
| `87e29028` | direct, hotpath with probes | 3.376 s | 2,998 ms | 360 ms | 23 ms |

In `87e29028`, allocating and filling the contiguous frames took
600 ms of summed call time on the framing workers. The whole framing
call took 628 ms summed across 62,462 calls. The 28 ms outside the
concatenation includes protobuf envelope construction and scratch
bookkeeping. With no compression the payload is borrowed directly
from the builder's reusable encode buffer. Sending that allocation
would trade away the reuse and would also need prefix space or a
writer that can accept separate headers and payloads. The 600 ms
includes allocating the output frames and is a bound on current worker
time, with overlap across workers and the writer. The clean direct
writer was waiting for input for 369 ms in total.

On the direct writer thread, copying into the aligned buffer took
282 ms (8.4% of wall). The 42,135 aligned writes took 2.69 s inside
`flush_buf`, including the syscall loop and buffer reset. The padded
tail and truncation took 0.21 ms. The clean buffered run spent more time
waiting for frames, finished the data phases about 150 ms sooner, then
spent roughly half a second in final flush. Publication syncs took
around 1 ms on either backend. Comparing buffered and direct wall
would therefore mix packing, the write path and the final drain.

Keep the current local framing and packing. Revisit ownership transfer
with a segmented output representation, and aligned packing with
destination extents. The direct alignment stays a property of the
destination byte stream, where frame boundaries can fall inside an
aligned write. The direct and buffered repack cells exercise neither
the positional queue pool nor io_uring.

## Private positional writer queues (bygg, 2026-11-29, `accfa1bb`)

`brokkr bench --iterations 1 --hotpath apply-diff --dataset germany
--variant indexed --osc 4705` exercised the positional writer with
16 queues of eight slots. The counter probe in `d67e9fef` observed 583
full-queue attempts. The following blocking sends took 531 ms total
and at most 5.33 ms each, out of a 3.042 s wall. Another queue had
room at every initial sample. Sends with an entirely idle peer at
the sample point totaled 152 ms. Those samples classify the sends
by the peer state near the start, with no measurement of how long
that state lasted. The dispatcher also spent 1.616 s waiting for
pipeline input and 519 ms in writer flush. The workload submitted
7,375 copy ranges and wrote 4,816,422,673 bytes.

The trial scanned existing queues in round-robin order before blocking.
It preserved queue capacities and surfaced disconnected workers as
failures. `brokkr check` passed with a regression test for full and
disconnected queues. The Denmark apply verifier passed.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- apply-changes --dataset denmark --variant indexed
brokkr bench --iterations 1 --commit HEAD apply-diff --dataset germany --variant indexed --osc 4705
brokkr bench --iterations 1 apply-diff --dataset germany --variant indexed --osc 4705
```

| Run | Wall | Writer handoff | Writer input wait | Writer flush | Pool writes (summed) |
|---|---:|---:|---:|---:|---:|
| A1 `d751e8f3` | 3.303 s | 122 ms | 2,391 ms | 554 ms | 7.23 s |
| B1 `fd0aebbd` | 3.018 s | 463 ms | 1,791 ms | 540 ms | 8.28 s |
| A2 `b77e4e18` | 3.061 s | 631 ms | 1,671 ms | 534 ms | 6.13 s |
| B2 `900b624a` | 2.964 s | 562 ms | 1,701 ms | 475 ms | 8.06 s |
| A3 `cd15d46d` | 2.939 s | 589 ms | 1,669 ms | 449 ms | 5.49 s |
| B3 `405821b4` | 2.989 s | 468 ms | 1,787 ms | 510 ms | 8.51 s |

A was HEAD and B was the trial. All six cells wrote the same 4,816,422,673
bytes. A1 read about 3.2 GB from the device during merge, while B1 and
the later pairs showed no device reads in those spans. A3/B3 replaced
the cache-confounded first pair. In the two warm pairs, handoff fell
by 69 and 121 ms while the sum of time inside pool writes grew by
1.93 and 3.03 s. The warm wall deltas were 3.2% faster and 1.7% slower,
with flush moving 59 ms and 61 ms in opposite directions. The median
gain was 0.8%. Keep round-robin dispatch for this workload. Revisit
scheduling with a workload that has sustained skew from longer
operations and room for a gain beyond the final drain variance.
All temporary probes were removed.

## Private positional writer queue scan with staged writeback (bygg, 2026-11-29, against `6df179e2`)

The queue scan was remeasured with staged writeback from `7476cd59`.
The trial tries each private queue once in round-robin order. If all
are full, it blocks on the starting queue. It advances from the queue
that accepted the operation and surfaces a disconnect immediately.
The bounded scan uses the existing channels and preserves increasing
offsets within each worker's queue, which the writeback helper uses
to bound the completed prefix.

```sh
brokkr bench --iterations 1 --commit HEAD apply-diff --dataset germany --variant indexed --osc 4705
brokkr bench --iterations 1 apply-diff --dataset germany --variant indexed --osc 4705
```

A is HEAD `6df179e2`. B is the adapted trial. Cells alternated A and B
on the same ext4 NVMe mount. Before each cell both inputs were read
sequentially to `/dev/null`, and `fincore` confirmed full residency.
Host writeback was zero at every cell start. The sidecar recorded 16 KiB
of process disk reads in A1, 156 KiB in B1 and zero sampled reads in the
other cells. All cells submitted 7,375 copy ranges and wrote
4,816,422,673 bytes.

A1 and B1 built their binaries before timing. Read-only A1 sidecar and
results lookups overlapped the B1 build and finished before B1's timed
child started.

Wall is the child time. Streaming uses the `MERGE_STREAMING` marker
pair. Handoff, input wait and flush are the `writer_handoff_ns`,
`writer_recv_wait_ns` and `writer_flush_ns` counters. Pool writes sum
elapsed time across workers. Writeback counts successful submissions
of 128 MiB ranges.

| Pair | A run | B run | Wall A / B (ms) | Streaming A / B (ms) | Handoff A / B (ms) | Input wait A / B (ms) | Pool writes A / B (s) | Flush A / B (ms) | Writeback ranges A / B |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| 1 | `17a8db9c` | `e811279a` | 2569.911 / 2625.392 | 2258 / 2302 | 561 / 518 | 1696 / 1783 | 5.66 / 9.20 | 89 / 105 | 33 / 32 |
| 2 | `d03fe6e6` | `b5741da3` | 2564.957 / 2634.537 | 2262 / 2293 | 559 / 547 | 1702 / 1744 | 5.59 / 8.92 | 80 / 118 | 33 / 31 |
| 3 | `4a75cce9` | `6f6447e6` | 2572.193 / 2594.402 | 2298 / 2292 | 614 / 549 | 1682 / 1741 | 6.28 / 9.01 | 55 / 79 | 34 / 33 |
| 4 | `65f0d814` | `0622d44b` | 2667.410 / 2557.950 | 2303 / 2253 | 602 / 501 | 1699 / 1750 | 6.13 / 7.87 | 142 / 80 | 31 / 33 |
| 5 | `b1f68b4e` | `673b3ddd` | 2569.322 / 2545.396 | 2295 / 2254 | 613 / 510 | 1680 / 1742 | 6.23 / 7.97 | 52 / 72 | 34 / 33 |
| 6 | `d40ff1d7` | `e376a8c6` | 2566.135 / 2732.034 | 2302 / 2295 | 574 / 526 | 1725 / 1767 | 6.06 / 9.00 | 48 / 220 | 34 / 28 |
| 7 | `c4f21b6a` | `2e3d4428` | 2831.734 / 2693.099 | 2275 / 2235 | 579 / 513 | 1694 / 1720 | 6.02 / 7.98 | 339 / 239 | 23 / 27 |
| 8 | `8a71ec99` | `df267ccc` | 2730.987 / 2594.884 | 2285 / 2288 | 567 / 548 | 1716 / 1738 | 5.99 / 9.20 | 227 / 81 | 27 / 33 |

The handoff savings repeated in all eight pairs, from 12 to 103 ms
with a paired median of 57 ms. Pipeline send wait fell in seven pairs
with a paired median saving of 53 ms. Input wait rose by 22 to 87 ms
and summed time in pool writes rose by 1.74 to 3.54 worker-seconds in
every pair. Streaming had a median paired saving of 6.5 ms.

The patch won four pairs. The median paired wall saving was 0.9 ms,
and the per-arm medians were 2.571 s for A and 2.610 s for B. The three
largest wins saved 63 to 146 ms in flush. B8 streamed 3 ms slower and
flushed 146 ms faster, with six more ranges submitted during the run.
B6 lost 166 ms on wall with a 171 ms longer flush and six fewer ranges
submitted. Its peak host dirty memory was 1,115 MiB against 253 MiB in
A6. The phase split ties the largest wall swings to the output drain
despite matched input residency.

`brokkr check` passed with 18,381 tests, including the full-queue and
disconnect regression. Indexed Denmark `apply-changes` verification
passed in `1795961083-209-31110015936f7bc5` using `--pbfhogg` with
Brokkr's release artifact after the copied launcher lost its plan.

Keep round-robin dispatch. The scan is small and preserves queue
capacity, failure handling and the writeback invariant. It saves
measurable time at handoff, with end-to-end results within the
variation of the output drain.

## Ext4 delayed allocation at writer close (bygg, 2026-11-29, `1c39f5c9`)

The staging file is created empty, and publication retains a descriptor
opened before the writer. The ordinary buffered and parallel writers open
it again with `O_TRUNC`. On bygg's ext4 mount (`delalloc`, `auto_da_alloc`,
`data=ordered`), truncating to zero sets `EXT4_STATE_DA_ALLOC_CLOSE`.
Closing the writer's file description triggers extent allocation and starts
writeback of the dirty data via `ext4_release_file` and `filemap_flush`.
[Linux ext4 mount options](https://docs.kernel.org/admin-guide/ext4.html),
[Linux extent allocation and truncate code](https://linux.googlesource.com/linux/kernel/git/torvalds/linux/%2B/aaed66fadba2d2de8fe0daa0aa3eac827d2076b9/fs/ext4/inode.c),
[Linux file release code](https://github.com/torvalds/linux/blob/master/fs/ext4/file.c).

```sh
mkdir -p .brokkr/close-probe
strace -f -qq -tt -T -yy -e trace=openat,close,fsync,fdatasync,sync_file_range,fallocate,ftruncate,truncate,munmap,rename,renameat,renameat2 -o .brokkr/close-probe/apply.trace brokkr bench --iterations 1 apply-diff --dataset germany --variant indexed --osc 4705
strace -f -qq -tt -T -yy -e trace=openat,close,fsync,fdatasync,sync_file_range,fallocate,ftruncate,truncate,munmap,rename,renameat,renameat2 -o .brokkr/close-probe/cat.trace brokkr bench --iterations 1 copy-pbf --dataset germany --variant indexed
```

| Trace | Run | Writer descriptor close | Staged file fsync | Parent fsync |
|---|---|---:|---:|---:|
| Daily apply, parallel pwrite | `42e7e92b` | 524.1 ms | 6.3 ms | 0.4 ms |
| Indexed cat, buffered | `eb7ee736` | 641.6 ms | 4.7 ms | 0.4 ms |

The trace put the wait inside `close(2)` before the publication syncs and
rename. The stage reopen itself took about 10 microseconds. Both backends
used buffered file descriptors, and there were no staged-file truncation
or preallocation calls after the open, or explicit writeback calls.

A separate 2.5 GiB file probe on the same mount retained its reservation
descriptor, wrote the same bytes, closed the writer, synced through the
reservation descriptor, and published. `EXT4_IOC_GETSTATE` showed the
allocate-on-close flag set from the truncating reopen to the writer close.
The flag stayed clear without `O_TRUNC`.

| Writer reopen | Write | Close | File fsync |
|---|---:|---:|---:|
| With `O_TRUNC` | 244 ms | 590 ms | 3 ms |
| Without `O_TRUNC` | 245 ms | <0.1 ms | 504 ms |
| Without `O_TRUNC` | 252 ms | <0.1 ms | 467 ms |
| With `O_TRUNC` | 223 ms | 459 ms | 9 ms |

The parallel writer trial reopened its stage without truncation, then
truncated explicitly only if the file was nonempty. The public durable
writer still opened its path as before. The trial left publication's
reserved descriptor, file sync, rename and directory sync in place.

```sh
brokkr bench --iterations 1 --commit HEAD apply-diff --dataset germany --variant indexed --osc 4705
brokkr bench --iterations 1 apply-diff --dataset germany --variant indexed --osc 4705
```

| Run | Wall | Writer flush | Publication syncs |
|---|---:|---:|---:|
| A1 `bc59cd75` | 3.012 s | 546 ms | 3.5 ms |
| B1 `2d9f2628` | 2.994 s | 0.85 ms | 536 ms |
| A2 `cbcd7dd6` | 3.021 s | 547 ms | 4.4 ms |
| B2 `825cee0e` | 2.978 s | 0.68 ms | 517 ms |

A is HEAD `1c39f5c9`, B the diagnostic working tree. All four cells
reported 4,816,422,673 output bytes and two publication sync calls.
The sampled device writes moved from the tail of the merge to
`PUBLISH`. End-to-end wall fell 0.6% and 1.4%, within noise. The
parallel writer trial was removed. Reducing the overall tail would
require overlapping more of the writes with work earlier in the run.

## Staged parallel writeback during streaming (bygg, 2026-11-29, against `0111fd6f`)

Indexed Germany daily apply (OSC 4705) writes 4,816,422,673 bytes. Same
ext4 mount as the close trace, with delayed allocation. Both trials keep
each worker's last completed offset. The smallest of those offsets
bounds the contiguous prefix because each worker consumes increasing
offsets in order. At each 128 MiB dispatch checkpoint, a completed
128 MiB range is eligible for Linux `sync_file_range(WRITE)`. The range
call requests data writeback. Both final publication syncs still run.

```sh
brokkr bench --dry-run apply-diff --dataset germany --variant indexed --osc 4705
brokkr bench --iterations 1 --commit HEAD apply-diff --dataset germany --variant indexed --osc 4705
brokkr bench --iterations 1 apply-diff --dataset germany --variant indexed --osc 4705
```

The first two interleaved pairs submitted writeback from the dispatcher,
outside the timed handoff. Measurements below separate that submission
time from the handoff and sum writer flush and publish syncs for the
tail. Writer flush includes the pool join and the descriptor close.

| Pair / arm | Run | Child wall | Streaming | Handoff | Writeback calls / time | Flush + publish syncs |
|---|---|---:|---:|---:|---:|---:|
| 1 A | `f259c667` | 3.375 s | 2.644 s | 135 ms | 0 | 505 ms |
| 1 B | `e9ff625b` | 2.941 s | 2.679 s | 526 ms | 34 / 827 ms | 44 ms |
| 2 A | `51530a72` | 3.065 s | 2.289 s | 533 ms | 0 | 554 ms |
| 2 B | `38ca18a0` | 2.995 s | 2.704 s | 433 ms | 34 / 814 ms | 68 ms |

The dispatcher submitted 4,563,402,752 bytes in both B cells. The tail
shrank in both pairs, and the second streaming span grew by 415 ms.
Whole-command savings were 12.9% and 2.3%. Reject synchronous dispatcher
submission at this range size. The calls occupied the dispatcher for
over 0.8 s, enough to lose most of the second tail reduction.

### Scoped writeback helper

The next two pairs used the same commands. The helper submits requests
from a one-slot queue. The dispatcher skips the checkpoint if the queue
is full and can retry the same range later. The helper and pool workers
join before the writer returns.

| Pair / arm | Run | Child wall | Streaming | Handoff | Writeback calls / time | Flush + publish syncs |
|---|---|---:|---:|---:|---:|---:|
| 1 A | `06e92012` | 3.042 s | 2.334 s | 603 ms | 0 | 488 ms |
| 1 B | `278cb0ab` | 2.646 s | 2.339 s | 625 ms | 33 / 767 ms | 88 ms |
| 2 A | `be5535bc` | 3.023 s | 2.264 s | 552 ms | 0 | 535 ms |
| 2 B | `3dbcc078` | 2.632 s | 2.346 s | 682 ms | 34 / 790 ms | 65 ms |

The helper passed 4.43 GB and 4.56 GB of completed ranges to the
kernel. The nonblocking dispatcher found the queue full once in the
first cell and zero times in the second. Streaming took 5 ms and 82 ms
longer, while total wall fell 13.0% in both pairs. All four runs wrote
4,816,422,673 bytes and made two publication syncs.

Host samples from `brokkr sidecar RUN` show device write deltas summed
over sampled segments within `MERGE_STREAMING` and from its end
through `PUBLISH_END`. The deltas omit gaps across segment boundaries.
Dirty peaks are host-wide observations. Short candidate tails
provided at most one reading per segment, leaving their device deltas
unavailable.

| Run | Streaming writes | Streaming peak dirty | Tail writes | Tail peak dirty |
|---|---:|---:|---:|---:|
| `06e92012` | 1.70 GiB | 2.71 GiB | 2.04 GiB | 2.21 GiB |
| `278cb0ab` | 3.89 GiB | 410 MiB | unavailable | 230 MiB |
| `be5535bc` | 1.74 GiB | 2.74 GiB | 2.51 GiB | 2.61 GiB |
| `3dbcc078` | 4.00 GiB | 300 MiB | unavailable | 135 MiB |

The dispatcher trial likewise brought streaming device writes from
1.59-1.77 GiB to 4.05-4.13 GiB and peak dirty from 2.75-2.79 GiB to
255-275 MiB. Submitting those writes off the dispatcher makes the
overlap a repeatable wall win.

One matched control covered the other command that defaults to the
parallel writer. Sparse ALTW on indexed Germany with untagged nodes
kept wrote 7,507,933,640 bytes in both arms.

```sh
brokkr bench --iterations 1 --commit HEAD embed-locations --dataset germany --variant indexed --index-type sparse --keep-untagged-nodes yes
brokkr bench --iterations 1 embed-locations --dataset germany --variant indexed --index-type sparse --keep-untagged-nodes yes
```

| Arm | Run | Child wall | Pass 2 | Handoff | Writeback calls / time | Flush + publish syncs |
|---|---|---:|---:|---:|---:|---:|
| A | `9dea613e` | 6.976 s | 5.869 s | 352 ms | 0 | 429 ms |
| B | `bcc4a8a7` | 6.460 s | 5.331 s | 329 ms | 54 / 1,562 ms | 106 ms |

Keep the scoped helper for staged parallel output on 64-bit Linux.
The publication descriptor still checks the file before install and
the existing directory sync follows install.

`brokkr check` passed all seven sweeps, including queue saturation,
incomplete-stream and spawn-refusal cases. The helper propagates a
refused spawn through the writer pool's first-failure path. The final
Denmark apply output matched HEAD byte for byte with SHA-256
`a1ceab1fb944dc4f8a549ec929e3ec25e927ab16c96ee621b43cea49a27632f4`.
The Denmark apply verifier passed (`1795941035-78-bba0925349037f15`).
Both Denmark ALTW engines matched osmium inline positions and each
other's full element records (`1795941055-78-d6d3f5da45fb3560`).

```sh
mkdir -p data/bench-tmp/writeback-088
writeback_base=data/denmark-20260220-seq4704-with-indexdata.osm.pbf
writeback_osc=data/denmark-20260221-seq4705.osc.gz
brokkr run --features linux-direct-io,linux-io-uring pbfhogg -- apply-changes "$writeback_base" "$writeback_osc" -o data/bench-tmp/writeback-088/helper.osm.pbf
brokkr run --commit HEAD --features linux-direct-io,linux-io-uring pbfhogg -- apply-changes "$writeback_base" "$writeback_osc" -o data/bench-tmp/writeback-088/head.osm.pbf
cmp data/bench-tmp/writeback-088/head.osm.pbf data/bench-tmp/writeback-088/helper.osm.pbf
brokkr run pbfhogg-verify -- apply-changes --dataset denmark --variant indexed --osc-seq 4705 --pbfhogg "$PWD/target/release/pbfhogg"
brokkr run pbfhogg-verify -- add-locations-to-ways --dataset denmark --variant indexed --mode all --pbfhogg "$PWD/target/release/pbfhogg"
```

## Staged single buffered writeback (bygg, 2026-11-29, against `42be8325`)

Indexed Germany `copy-pbf` passed through 62,461 blobs and wrote
4,748,739,686 bytes in every cell. The single buffered writer uses the
parallel writer's scoped helper on 64-bit Linux. It counts the header and
successful writes, vectored groups and cursor copies, then subtracts bytes
still in its buffer to find the completed prefix. The helper borrows a
duplicate of the writer's descriptor and submits completed 128 MiB ranges
through the same one-slot queue. The writer joins it before reporting
completion. Publication recorded two sync calls in every cell.

```sh
brokkr bench --iterations 1 --commit HEAD copy-pbf --dataset germany --variant indexed
brokkr bench --iterations 1 copy-pbf --dataset germany --variant indexed
```

Pairs ran in AB, BA, AB, BA order. A is HEAD and B is the working tree.
Read, write and timing data are from the child sidecar. Pre-flush scan is
the `CAT_SCAN` span minus `writer_flush_ns`, which includes the final writer
join and close. Dirty peak is host-wide during `CAT_SCAN`, including flush.

| Cell | Run | Child wall | Pre-flush scan | Writer flush | Publish syncs | Peak dirty | Writeback calls / full queue |
|---|---|---:|---:|---:|---:|---:|---:|
| 1 A | `b4f70d5a` | 2.224 s | 1675 ms | 544 ms | 2.5 ms | 2898 MiB | 0 / 0 |
| 1 B | `e923ff2b` | 2.158 s | 2148 ms | 4 ms | 4.2 ms | 157 MiB | 35 / 0 |
| 2 B | `01e21fe7` | 0.932 s | 549 ms | 378 ms | 4.9 ms | 1784 MiB | 22 / 13 |
| 2 A | `e57c1251` | 1.242 s | 502 ms | 735 ms | 2.6 ms | 3790 MiB | 0 / 0 |
| 3 A | `3c114bcd` | 1.332 s | 633 ms | 695 ms | 2.5 ms | 3515 MiB | 0 / 0 |
| 3 B | `5cfb0791` | 0.937 s | 560 ms | 372 ms | 3.6 ms | 1674 MiB | 22 / 13 |
| 4 B | `78109b5f` | 1.302 s | 592 ms | 703 ms | 4.5 ms | 3754 MiB | 8 / 27 |
| 4 A | `5c5bbfe5` | 1.457 s | 516 ms | 938 ms | 1.5 ms | 4217 MiB | 0 / 0 |

Host dirty pages started at 1 to 36 MiB and host writeback started at 0
to 0.1 MiB. Pair 1 read 4.42 GiB and 4.36 GiB from disk. The helper
submitted all 35 full ranges in 845 ms. The pre-flush scan grew 473 ms
as writes moved into it, and the child finished 3.0% sooner. The other
pairs read at most 8 KiB from disk and saved 24.9%, 29.7% and 10.7%.
The warm writer advanced faster than the helper. In pair 4 the helper
submitted only 1 GiB in 622 ms, with host device write wait at 6.9 ms
per request during the scan. The queue left more work for close, while
the combined flush and publication syncs still fell from 939 to 708 ms.
Keep the shared helper for the single buffered writer.

The first candidate launch (`d438d437`) failed Brokkr's fresh-artifact
probe during the build and produced no timing. The retry yielded cell 1 B.

`brokkr check` passed all seven sweeps, including a test for writeback
eligibility after a buffered drain, a vectored group and a cursor copy.
Indexed Denmark cat passed all three osmium comparisons in verifier run
`1795993200-78-1caa4b6fdd0dfd02`. The copied launcher lost its plan, so
the verifier used Brokkr's release artifact.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- cat --dataset denmark --variant indexed
brokkr run pbfhogg-verify -- cat --dataset denmark --variant indexed --pbfhogg "$PWD/target/release/pbfhogg"
```

### Tag-key set as a bitset (bygg, 2026-11-26, against `c3621ccb`)

`BlockBuilder` tracks the tag keys behind each block's tagdata in a
string-index bitset plus a first-seen member list (`KeySet`,
`write/encode.rs`) instead of an `FxHashSet<u32>`: an insert is a word test,
a clear touches only the members' words. Output is byte-identical (tagdata
keys are sorted by content as before). Germany `copy-pbf --clean yes`,
interleaved `--iterations 1` cells, variant uncommitted:

| Pair | Variant | Baseline `c3621ccb` |
|------|---------|---------------------|
| 1 | 10.6 s (`017e695d`) | 11.7 s (`73eec6c1`, first cell, cold) |
| 2 | 10.4 s (`681713f3`) | 10.5 s (`a8b1d586`) |
| 3 | 10.5 s (`c3bba737`) | 10.5 s (`cd6366ba`) |

Verdict: no difference beyond noise; adopted for the simpler primitive, not
for a claimed win. Planet not measured: the per-tag hash insert was never
a measured cost.

### Element ids and bodies always written (bygg, 2026-11-11, against `4f95b255`)

Way and relation encoders write `id` unconditionally and wrap every element
body with the always-written field writer, so an all-default id-0 element is
no longer dropped. Output is byte-identical for every other element. Planet
`copy-pbf --clean yes`, interleaved `--iterations 1` cells, variant
uncommitted on `4f95b255`:

| Pair | Variant | Baseline `4f95b255` |
|------|---------|---------------------|
| 1 | 2m24s (`4332710c`) | 2m26s (`865df00a`) |
| 2 | 2m25s (`df7cce2a`) | 2m25s (`cf7b2bee`) |

Verdict: no difference beyond noise; adopted.

### Encode storage kept across blocks (bygg, 2026-11-01, against `5789830e`)

The change cells ran as uncommitted edits on `5789830e`; the change
landed unaltered as the commit after it.

The change: one string table per builder over a byte arena (no
allocation per string, where the old table made an `Rc<str>` per unique
string and freed them all at every block end); ordered-pool workers of
`cat --clean`, the time-filter snapshot path, repack and degrade keep one
`BlockBuilder` for the run and frame each block from its buffer; framing
hands out one exactly sized frame instead of swapped-out header and body
parts that the writer flattened; `take_owned` leaves a capped reservation
for the next block. Outputs of cat `--clean`, repack (cap 8000 and 3000),
degrade and time-filter on germany are byte-identical to `5789830e`.

Arena cap (MALLOC_ARENA_MAX=2) on germany cat `--clean`: `5789830e` 16.9 s
(`42a26ca1`) against 7.4 s uncapped; the change without its string table
15.2 s (8.49 M futex calls at `5789830e` against 7.07 M); with it 7.4 s,
the uncapped wall. The per-blob vectors were a tenth of the cap's cost;
the string table's per-string allocations were the rest.

Planet, interleaved `--bench 1` pairs, clean `5789830e` cells (stored)
against the uncommitted tree (`--force`, not stored); walls in s, peak anon
in MB:

| command | `5789830e` wall | change wall | `5789830e` peak | change peak |
|---|---:|---:|---:|---:|
| cat `--clean version` | 151.1, 153.3 (`f687bd33`, `870e72f6`) | 154.0, 155.3 | 913, 898 | 838, 824 |
| repack | 172.8, 170.6 (`f078a43a`, `43c3f0fc`) | 170.2, 169.0 | 1,934, 1,896 | 1,790, 1,804 |
| degrade `--strip-locations` | 170.5, 171.9 (`e39f176d`, `32b0d647`) | 170.7, 171.3 | 1,914, 1,920 | 1,797, 1,775 |
| time-filter | 134.3, 133.8 (`35a53690`, `ed16f718`) | 132.3, 131.8 | 766, 778 | 720, 719 |
| getparents | 17.4, 15.6 (`a77c851b`, `4ca09dc3`) | 17.4, 15.7 | 283 | 277, 286 |
| apply-changes (4913, `zstd:1`) | 129.5, 128.0, 126 (`86cd89b7`, `3e2ebea2`, `c6312436`) | 106.8, 106.5, 103.3 | 2,435, 2,304, 2,399 | 2,663, 3,270, 3,187 |
| tags-filter (two-pass) | 76.6, 73.2 (`5513882e`, `c9788558`) | 74.2, 73.1 | 2,548 | 2,553, 2,550 |
| multi-extract `--simple` (5 regions) | 128.0, 127.4 (`5d0090fc`, `58f8c8e1`) | 128.6, 127.1 | 9,989 | 9,914, 9,853 |
| cat `--dedupe` | 217.1, 217.7 (`74c1a641`, `c072eb75`) | 215.6, 216.4 | 1,088, 1,086 | 1,131, 1,121 |
| renumber | 131.6, 129.1 (`e785cfa9`, `6091aff9`) | 123.8, 133.2 | 3,314 | 3,331, 3,316 |

Under MALLOC_ARENA_MAX=2 at planet: cat `--clean` 234.5 s (`f38d9391`)
against 153.0 s, repack 266.9 s (`377506c5`) against 173.2 s - the
change's capped walls equal its uncapped ones.

Walls are flat within noise except apply-changes, 17 % faster: an
apply-changes cell of the change with the old `Rc<str>` table ran 124.6 s
and peaked at 2,508 MB, so the wall comes from the arena table. Peaks fall
5 to 8 % on the four commands whose workers now keep a builder; cat
`--dedupe` is about 3.5 % higher. apply-changes' peak rises 0.3 to 0.9 GB,
in a step at the node-to-way transition (51 to 83 threads in both builds)
that stays resident to the end. The table does not hold it: the step is
allocator free memory left by a transient burst there, and the arena table
changes only how much of the burst the arenas' existing free memory
absorbs. "apply-changes' memory step at the node-to-way transition" below
attributes it.

### Dense-node direct encoding, refused (plantasjen, 2026-11-05, against `9ebcfa97`)

`BlockBuilder` stages each dense packed field in a scratch buffer, the
DenseInfo submessage in `elem_scratch` and the DenseNodes body in
`group_buf`, then copies the body once into the encode buffer. The variant
measured every packed body first (a varint-width pass over each dense
vector, checked sums), reserved the whole block once (string table plus
group) and wrote every field straight into the encode buffer. A unit test
against the staged path and a germany `cat --clean version` byte compare
(62,461 blobs, `cmp` clean) showed identical output.

Planet `cat --clean version`, `--bench 1`, interleaved H V V H, after
`fstrim`. H is stored (`41ca4be3`, `f9b8146d`); V ran `--force`, sidecars
`046eceb9` and `095013e5`.

| Cell | Wall | `CAT_NODES` | `CAT_WAYS` |
|---|---|---|---|
| H `41ca4be3` | 296.4 s | 179.2 s | 107.1 s |
| V `046eceb9` | 311.0 s | 190.4 s | 109.6 s |
| V `095013e5` | 312.2 s | 192.0 s | 109.3 s |
| H `f9b8146d` | 304.4 s | 183.7 s | 110.1 s |

The node phase, the only one the change touches, is 5-6 % slower in both
pairs; the way phase is flat. Node-phase peak RSS fell 25-40 MB, inside the
noise floor. About 180 us per 8000-node block across the workers: computing
a width per value costs more than bulk-copying bytes that are already
encoded. Not adopted. The later
[packed-column trial](#packed-column-encoder-neutral-bygg-baseline-b25180b3)
measured accumulating packed bytes as values are added.

## Pipelined writer delivery window (bygg, 2026-10-31)

The pipelined writer admits each item against a delivery window
(`PIPELINE_DELIVERY_WINDOW`, 512 items, returned at ordered handoff).
Before it, finished items behind a slow head were limited only by the
reorder buffer's failure ceiling. Planet, interleaved `--bench 1`, no
fstrim beforehand. Baseline cells are `8aff105a`; variant cells are the
same commit plus the uncommitted change, run with `--force`, so they have
no UUID.

| Command | Cell | Wall | Window wait | Reorder span / filled |
|---|---|---:|---:|---:|
| apply-changes 4913 zstd:1 | `b9c4df3a` base | 126.6 s | | |
| | variant | 128.9 s | 0.06 s | 112 / 112 |
| | `aeaf92e5` base | 141.3 s | | |
| | variant | 128.5 s | | |
| altw external | `115c9b21` base | 437.7 s | | |
| | variant | 455.8 s | 0.012 s | 204 / 181 |
| | `361e31e7` base | 460.5 s | | |
| | variant | 458.5 s | 0.010 s | |

The deltas change sign between pairs, and the producer waited on the
window for a total of 10 to 60 ms per run, so the window costs nothing
measurable on normal input. Raw-send-only commands (cat --clean,
time-filter, getparents) have a reorder span of 1 and cannot reach it.
It does not shrink these runs' peaks: their pile-ups (a reorder span in
the low hundreds, about 25 MB of 146 KB raw items on apply-changes and
about 270 MB of 1.3 MB frames on altw external) sit below the window. It
replaces the unbounded worst case behind a slow head with backpressure.

### Reorder buffer bytes (bygg, 2026-11-04)

`writer_reorder_bytes_high_water` reports the peak output-buffer capacity
held in the pipelined writer's occupied reorder slots, sampled with the
span and filled peaks (definition in `crates/lib/src/write/metrics.rs`). Planet,
interleaved `--bench 1` after `fstrim`. Baseline cells are `184fe3d6`;
variant cells are that commit plus the uncommitted counter, run with
`--force`, so they have no UUID.

| Command | Cell | Wall | Reorder span / filled | Reorder bytes |
|---|---|---:|---:|---:|
| cat --clean | variant | 144.6 s | 1 / 1 | 2.1 MB |
| | `612ed3eb` base | 145.9 s | | |
| altw external | variant | 327.7 s | 231 / 231 | 466 MB |
| | `467a50a9` base | 343.8 s | | |

The variant is not slower in either pair; the altw delta sits in stage 1's
relation scan, before the writer receives anything, so it is drive and
cache state, not the counter. The byte peak is about 2.0 MB per slot,
above the 1.3 MB mean frame, so the earlier slots-times-mean estimate of
about 270 MB undercounted what altw external holds there. cat --clean and
apply-changes now send pre-framed raw items in order from the producer
(`writer_payload_framed_items` 0), so their reorder buffer holds one item
at a time and the counter reads the largest single item.

## `--direct-io` impact summary

| Workload | Bottleneck | `--direct-io` effect |
|----------|------------|---------------------|
| Merge (NA, 18.8 GB) | I/O (concurrent read+write) | **-20%** (uring+none) |
| Merge (Germany, 4.5 GB) | Mixed | Neutral |
| Cat passthrough (planet) | Sequential I/O | +5% slower |
| ALTW (europe) | Memory latency (mmap faults) | +2% slower |
| `cat --dedupe` self-merge (planet) | CPU (sweep), every frame read twice | +16% slower with a direct pass 2 (see below) |

`cat --dedupe` direct pass 2 (bygg, planet self-merge, 2026-10-30, change
on top of `83c3cce1`). With `--direct-io`, HEAD (pass 2 buffered) cell
`ef8f68ee` 265.6 s against an uncommitted direct-pass-2 cell 306.9 s: the
write loop reads 175.7 GB from the device instead of 86.5 GB, because the
self-merge reads each frame once per argument and a direct read gets no
page-cache reuse; average cores 28.1 vs 27.5. The cost is the requested
transport on a doubled-input benchmark shape. The buffered default path
(one branch per frame read) was checked with interleaved `--bench 1`
cells: HEAD `d83a5389` 304.9 s and `1afa4e81` 297.7 s against uncommitted
261.1 s and 259.4 s, identical device reads (86.6 vs 86.5 GB in the write
loop) and pass 1; the gap sits in the CPU-bound write loop and the later
HEAD direct-io cell `ef8f68ee` ran that same buffered pass 2 in 251.7 s,
so it is drift between cells, not the change, and is not claimed.

Fail-stop `DirectWriter` (bygg, planet, 2026-11-23, `d111f84d` against
`3c10e070`). The commit gives the `O_DIRECT` writer an Open, Finished,
Failed state, counts only accepted bytes and takes at most one buffer
flush per `write` call. Cell: `brokkr bench --iterations 1 copy-pbf
--dataset planet --type way --direct-io yes`, a filtered raw passthrough
that writes 29.46 GB through `DirectWriter` (`writer_direct_write_bytes`,
`writer_buffered_write_calls` 0), both arms `--commit` worktrees, after
`sudo fstrim -av`, order A B B A: `3c10e070` 37.8 s (`7b6bb83f`),
`d111f84d` 37.7 s (`923ed05f`), `d111f84d` 36.7 s (`5f98bffa`),
`3c10e070` 40.2 s (`ad3c182c`). Medians 39.0 s against 37.2 s; the
commit arm is not slower in either pair. Writer-thread time
(`writer_handoff_ns`) is 6.38 and 7.29 s at the parent against 6.48 and
7.13 s at the commit, and the run is read-bound at 0.1 avg cores in
`CAT_SCAN`. Within noise. `writer_direct_write_calls` reads 17530 at the
parent and 129906 at the commit for the same bytes. It counts
`FileWriter` `write` calls, and since `d111f84d` a `DirectWriter::write`
accepts at most one 256 KiB buffer's worth, so `write_all` splits each
frame (1.68 MB mean here) into about seven calls instead of one. The
counter does not compare across `d111f84d`, and those extra calls cost
nothing measurable on this cell.

`sort --direct-io --io-uring` with direct pass-2 copies (bygg, planet,
sorted input, 2026-11-04, change on top of `bc075247`). The copied-through
frames are now read `O_DIRECT` in aligned chunks into the uring writer's
buffers instead of through a second, buffered descriptor. Three
interleaved `--bench 1` pairs, HEAD stored, change `--force`: HEAD
`b9d61181` 45.0 s then change 53.6 s; HEAD `8ed88f79` 57.2 s then change
58.5 s; change 60.6 s then HEAD `fb083b98` 57.1 s. The first pair is the
first cell after a long rest and does not compare. The other two put the
change 2-6 % behind, a sign held across both orders. Pass 1 matches
(6.86 s each) and both write loops read 87.6 GB from the device, so the gap
is the read pattern of the write loop, not more bytes: synchronous direct
chunks get no kernel readahead. Inside the noise band for a single pair,
and the transport is the one `--direct-io` asks for.

`sort --io-uring` against the buffered default (bygg, planet, sorted
input, `bc075247`, 2026-11-04), interleaved stored `--bench 1` cells:
buffered `d18ccf43` 52.1 s, uring `4b51c917` 47.5 s, uring `ac69de9f`
55.8 s, buffered `15393169` 51.5 s. A tie on the median (51.7 s against
51.8 s), with the uring arm's spread wider. Sorted planet is a pure copy of
about 87 GB, and both write loops read it from the device at about
1.8 GB/s with well under one core busy (0.4 buffered, 0.1 uring), so the
drive bounds both arms and the write backend cannot move the wall.

`sort` across the blob-merge engine move, `dd312160` (old) against
`79d2e923` (new) (bygg, planet sorted reindexed input, kernel 7.2.14,
2026-11-08, both arms `--commit` worktrees, buffered, no fstrim: it was
refused in the session). Sequence after a discarded warm-up cell
`ee055efc` (new, 51.8 s, pass 2 44.9 s): old `4f654ece` 75.3 s, new
`b9f304ca` 88.4 s, new `e51b3f6a` 80.2 s, old `fdc99aeb` 78.8 s. Pass 1
(cold header walk) is 6.06-6.08 s in all four. Pass 2 is all of
`writer_write_ns`: old 69.2 / 72.7 s, new 82.3 / 74.2 s, so new minus old is
+13.1 s and +1.5 s in the two adjacent pairs. Counters match on both arms:
50816 blobs, 0 overlap runs, 0 rewritten, one copy-range item of
92010514684 bytes coalescing 50815 frames, 0 userspace-fallback ranges.
Both engines submit the same bulk copy through the same copy loop; the
timing is inconclusive, because every cell after the warm-up ran 50-80 %
slower than it under untrimmed back-to-back 92 GB writes, and the two pair
deltas differ ninefold. Not re-measure-worthy without a trimmed suite and a
reason in the code to expect a pass-2 difference.

## Writer cluster across six commits (bygg, 2026-11-09, `307982d7` vs `52690f1e`)

`307982d7..52690f1e` is six linear commits: one per-block dispatch
(`write_osm_data` over `BlobMeta`, one `reserve`, one `send_raw`), one
`WritePipeline` spawn, one checked frame header encoder
(`encode_frame_header`), writer counters that mean one thing on every
backend, one ordered-delivery loop (`deliver_in_order`) and the OSC gzip
writer reordering with `ReorderBuffer`. No single command reaches all of
it: repack and cat `--clean` frame on their own threads and send
`write_raw_owned`, so they never call `write_osm_data`. Three commands,
both arms `--commit` worktrees, order A B B A, `--bench 1`, untrimmed:

| Command | `307982d7` | `52690f1e` | `52690f1e` | `307982d7` |
|---|---:|---:|---:|---:|
| europe `repack` (raw send, framing, counters, loop) | 151.9 s (`5f0a1965`) | 141.0 s (`8de80460`) | 140.4 s (`99ce34ff`) | 140.9 s (`05e546f7`) |
| germany `extract --simple -b 5.8,47.2,15.1,55.1` (per-block dispatch) | 14.5 s (`2368455a`) | 13.0 s (`9e94ace5`) | 8.68 s (`ce19a942`) | 8.60 s (`ad0ae918`) |
| planet `diff-snapshots --format osc -j 16` (`ParallelGzipWriter`) | 257.4 s (`d673ef92`) | 256.0 s (`a5dd0067`) | 255.8 s (`2d9b1b50`) | 255.5 s (`d17d94db`) |

The germany extract walls fall as the cache warms; one more warm pair,
B then A, gave 8.70 s (`c8f486f7`) and 8.64 s (`5f34dc1a`), so warm B
is about 0.8 % slower: noise. Repack's first cell is the suite's first
and stands apart from the other three. The planet OSC assembly span
(`DERIVECHANGES_WRITE`, the `ParallelGzipWriter` stage) is 8.50 s at A
and 8.23 s at B (`d17d94db` against `2d9b1b50`). Verdict: no detected net
regression for these workloads on the buffered backend. It is a
regression screen, not a per-commit bound: a cost in one commit could
cancel a gain in another. Uncovered: the `pwrite` pool and io_uring
backends (io_uring was not measured in this screen) and the borrowed `BlobMeta::Scan`
and `Bare` branches. Repack at both arms runs under the CLI's two-arena
malloc cap (removed in `25172fc3`); extract and diff never asked for it.

Whole-Europe extract `--simple` is not a usable cell at either arm: both
panic with `reorder buffer window exceeded: seq 65536 is 65536 ahead of
0 (max 65536)`, and the Germany box on Europe panics the same way at
seq 117597, with blob 0 never delivered. Both arms fail identically, so
it is not the writer cluster. HEAD runs the same extract (`dfe4ec94`);
`56a50e0d`, which put every ordered blob pool on one bounded engine, is
the likely fix but was not bisected. Not to be re-measured without a code reason.

`--direct-io` only helps when page cache is a bottleneck (concurrent I/O on
files exceeding available RAM). Sequential reads and memory-bound workloads
are better served by buffered I/O with kernel readahead.

## History

### Packed-column encoder, neutral (bygg, baseline `b25180b3`)

The prototype appends dense deltas as varints as nodes are added. It encodes
way and relation fields into reusable buffers, records their spans, and
copies each span once at flush.

On bygg, A is HEAD `b25180b3` and B is the working tree on
`b25180b3`. The planet cells ran interleaved with `--iterations 1`, with
one `fstrim` at the head of the planet suite. The workload was `copy-pbf --dataset planet --clean yes`.

| Cell | Run | Wall |
|---|---|---|
| A | `9ce027f6` | 2m24s |
| B | `4c380a20` | 2m17s |
| A | `850e6afe` | 2m18s |
| B | `6095327d` | 2m17s |

The roughly 3 % wall difference is at the noise floor. Re-encoding is
likely compression-bound. The prototype did not land. The packed-column
trial and the earlier refused eager width-prepass trial have now tested
two encoder shapes at planet scale without a repeatable wall gain. The
[width-prepass trial](#dense-node-direct-encoding-refused-plantasjen-2026-11-05-against-9ebcfa97)
ran on plantasjen against `9ebcfa97` and slowed the node phase. A third
shape needs a profile showing encode time first.
The later [dense-only port](#packed-dense-columns-re-judgment-bygg-2026-11-29-against-254a57ae)
was kept after matched planet runs and a serialization CPU profile.

#### Write throughput (commit `d387301`)

Decode all elements then write through BlockBuilder + PbfWriter to `/dev/null`.

| Dataset | Size | sync-none | sync-zlib:6 | sync-zstd:3 | pipelined-none | pipelined-zlib:6 | pipelined-zstd:3 |
|---------|------|-----------|-------------|-------------|----------------|------------------|------------------|
| Malta | 9 MB | 136 ms | 282 ms | 172 ms | 123 ms | 130 ms | 128 ms |
| Denmark | 487 MB | 8.1s | 16.8s | 10.0s | 7.3s | 7.4s | 7.3s |
| Norway | 1.4 GB | 21.3s | 44.0s | 25.7s | 18.9s | 19.2s | 18.9s |
| Japan | 2.4 GB | 38.5s | 79.2s | 47.0s | 34.8s | 35.0s | 34.4s |
| Germany | 4.7 GB | 81.3s | - | - | 71.7s | - | - |

With pipelined writes, all compression modes converge to the decode + wire-format
serialization floor. Sync zlib:6 is 2.3x slower; pipelined hides the cost.

North America (18.8 GB, 2.58B elements, commit `a6ebbfe`):
pipelined zlib 4m27s, pipelined none/zstd ~4m20s, sync zlib 14m34s.

---

