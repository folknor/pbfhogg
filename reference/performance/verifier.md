# pbfhogg-verify

## Release suite on Germany and Denmark (bygg, 2026-12-10, at `5e2295c6`)

`brokkr run verify all` on the release build (pbfhogg artifact
`d084888a`), sequential with nothing else running. Denmark ran with its
reference cache warm, so its wall is almost all pbfhogg: 3m26s, 25 of 25
passed (`1796909891-3902438-71903adc57fe7f8d`).

Germany (`--osc-seq 4705`, which Germany needs because it has several
OSC entries) had no cached references, so osmium decoded everything. The
run took 1h16m and passed the first 24 checks
(`1796910109-3924674-e4191a5f9930a90d`). Renumber, the last check, then
stopped on a full disk: the kept run directories of earlier failed runs
had grown to about 770 GB, and this run's own directory was 396 GB when
osmium's decoding hit the limit. After the old directories were removed,
renumber alone passed in 3m8s (`1796915045-3951648-52a87633886f1426`).
So Germany `all` needs well over an hour and roughly 400 GB of scratch.

| Check | Germany | Largest step |
|---|---:|---|
| field-policies | 11.2 s | osmium getid 11.0 s |
| sort | 1m52s | osmium cat 42.2 s |
| cat | 3m19s | osmium cat 1m23s |
| cat --dedupe | 9m28s | pbfhogg cat 2m47s |
| extract | 1m55s | osmium extract 1m9s |
| multi-extract | 1m4s | pbfhogg extract 51.9 s |
| tags-filter | 5m27s | osmium tags-filter 1m39s |
| inspect-tags | 50.2 s | inspect tags projection 32.2 s |
| getid-removeid | 5m14s | osmium cat 1m23s |
| getparents | 21.9 s | osmium getparents 16.9 s |
| add-locations-to-ways | 2m58s | osmium add-locations-to-ways 1m25s |
| geocode | 2m20s | osmium tags-filter 44.0 s |
| geocode-seam | 0.5 s | fixture only |
| check-refs | 9.4 s | osmium check-refs 6.8 s |
| check-ids | 1m17s | pbfhogg degrade 47.5 s |
| repack | 4m35s | osmium cat streamed 2m0s |
| degrade | 5m36s | osmium cat streamed 3m27s |
| apply-changes | 3m20s | osmium cat 1m22s |
| diff | 4m28s | pbfhogg diff 2m1s |
| diff --format osc | 6m46s | osmium apply-changes 2m9s |
| degrade -l | 8m14s | pbfhogg degrade 1m28s |
| apply-changes -l | 4m31s | osmium cat 1m40s |
| merge-changes | 7.9 s | pbfhogg merge-changes 2.6 s |
| tags-filter --input-kind osc | 2.4 s | pbfhogg tags-filter 1.1 s |
| renumber, separate run | 3m8s | opl merge 2m5s |

Most of the cold wall is osmium decoding to OPL and the verifier reading
it back; pbfhogg's own runs are a small share except in cat --dedupe,
diff and the degrade checks.

## Streamed one-hit strict summaries (bygg, 2026-11-30, against `1ceebec3`)

Census first. A one-hit comparison is one where the reference side's
decoding summary is stored but pbfhogg's changed output has none. This
is the usual state after a pbfhogg change that alters output bytes. To
produce it, every cell below built pbfhogg with the library's default
`writingprogram` given a fresh suffix, so every pbfhogg-written header
was new while the reference cache stayed warm. The suffix was never
committed.

Steady state, at `1ceebec3` with unchanged outputs
(`1796060191-3056058-1cc28f22d2765ef2`, all 25 passed), no single-use
equality judge decoded anything. The remaining OPL decodes were the
shared input (repack, degrade -l), apply-changes' model inputs, and
diff's old and new record merge. In the one-hit state at `1ceebec3`
(`1796060546-3086998-1985ac925c4a9574`, all passed), the strict
comparisons' one-hit side decoded each changed output to a file and
scanned it whole:

| Check | osmium cat to file | opl summary scan |
|---|---:|---:|
| cat --dedupe | 18.4 s (4) | 6.7 s (4) |
| getid-removeid | 9.1 s (7) | 3.3 s (4) |
| tags-filter | 4.7 s (6) | 1.7 s (6) |
| sort | 4.6 s (1) | 1.6 s (1) |
| extract | 4.0 s (25) | 0.9 s (15) |
| add-locations-to-ways | 1.1 s (1) | 0.6 s (1) |

These decodes all go through one path. The next largest single-use
judge was renumber's canonical scan, with a 4.6 s decode and a 3.3 s
scan. B streams the one-hit side of a strict comparison into its summary
when the caller declares that nothing later in the run reads that
operand's records. A stream that does not decide is forgotten, and the
file-backed scan runs as before. Extract and diff stay file-backed,
because they normally pass with differences.

Matched cells on cat --dedupe. Each cell got its own suffix, and every
arm ran the same explicitly passed pbfhogg build (`--pbfhogg`). A used
`brokkr run --commit 1ceebec3`, B the working tree. All passed.

| Order | Arm | Run | Wall | Decode | Scan |
|---|---|---|---:|---:|---:|
| 1 | A | `1796061912-10251-d7c355186c8b1efb` | 55.3 s | osmium cat 18.2 s (4) | 6.6 s (4) |
| 2 | B | `1796062136-29211-3972b01f7454949d` | 48.5 s | osmium cat streamed 18.4 s (4) | 0 |
| 3 | B | `1796062296-34197-3315d7017209e5db` | 48.7 s | osmium cat streamed 18.4 s (4) | 0 |
| 4 | A | `1796062533-53907-5cfa0cb8cfb11a12` | 55.5 s | osmium cat 18.1 s (4) | 6.7 s (4) |

Keep. The wall fell 12.3% in both pairs. The streamed decode costs what the
file decode did, so the scan pass and four whole-Denmark OPL writes
and reads (about 23 GB) are what went away. A one-hit `verify all` on the
final tree passed all 25 checks (`1796062702-55008-e4cec716eabeaad1`).
Against the unpaired HEAD census run: sort 6.4 to 4.7 s, tags-filter
9.4 to 7.5 s and getid-removeid 13.6 to 10.1 s. Add-locations stayed
at 6.4 s, because engine parity reads its outputs again and they stay
file-backed.

## Shared cold derive roundtrip read (bygg, 2026-11-30, against `e07f1b30`)

A is `e07f1b30`. B checks exact equality of the four settled CONTENT
decodings in one read, parsing their common records with a strict OPL
cursor. The original pair loop handles summary hits, discrepancies and
diagnostics. Both arms used pbfhogg artifact XXH3-128
`afb3c25990a12eacf52e0aa17c2b2ebb` and the same indexed Denmark input and
OSC. Cold bypassed the verifier reference cache. The kernel page cache was
left in place. The first baseline ran before any edits. Later baselines
passed `--commit e07f1b30` to Brokkr. The check wall excludes builds and
Brokkr's outer launcher setup.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant indexed --format osc --fresh-reference --verbose --keep
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant indexed --format osc --verbose --keep
```

| Cell in execution order | Run ID | Check wall | Comparison | OPL decode |
|---|---|---:|---:|---:|
| A1 cold | `1796008431-210-59aad9758dac96c1` | 37.1 s | 12.2 s (4 walks) | 4.5 s (4) |
| B1 cold, first trial | `1796008697-248-3bea2ee71f5d198c` | 26.8 s | 1.8 s (shared) | 4.6 s (4) |
| A2 cold | `1796008797-1627-8142571a1277db69` | 36.9 s | 12.1 s (4 walks) | 4.5 s (4) |
| B2 cold, ordered diagnostic replay | `1796008964-260-08fc3bda6e31624b` | 26.9 s | 2.0 s (shared) | 4.4 s (4) |
| A3 cold | `1796009009-248-2199c4f0843744cc` | 36.9 s | 12.0 s (4 walks) | 4.5 s (4) |
| B3 cold, final | `1796009153-258-fefbfffc37e010d6` | 27.1 s | 2.0 s (shared) | 4.6 s (4) |
| A warm | `1796009195-247-d1f158017b49ce43` | 10.6 s | 4 summary hits | 0 |
| B warm | `1796009241-209-39d74e171db5a5e4` | 10.4 s | 4 summary hits | 0 |

Keep the shared read. Median cold wall fell from 36.9 s to 26.9 s (27.1%).
The comparison fell from 12.0-12.2 s to 1.8-2.0 s. The four OPL files
were 3,604,323,037 bytes each. The shared path reads 14,417,292,148
logical bytes, half the 28,834,584,296 bytes from four pair walks. The
sampled OPL peak was the same in A3, B2 and B3 at 14.42 GB. Logical file
bytes under the run directory, counting each inode once, peaked at
17.34 GB in all three. All cold cells agreed on the four empty listings,
59,156,628 common objects per pair, the first pair's order verdicts and
indexed/unindexed OSC parity. The omission model was idle.
[Derive comparison contract](../verify.md#checks).

The diff fixture checked that a later osmium decode refusal preserves
the first pair's listing. An earlier disorder still takes precedence,
records the first pair's order finding and retains both raw decodings
and the prefix listing. The shared-reader test covers signed order,
different bytes across a buffer boundary, malformed records and
mismatched EOF. `brokkr check` passed tier1 with 18,505 tests.

## OSC listing scratch (bygg, 2026-11-30, against `f90e58a6`)

A is `f90e58a6` with verifier step timers. B adds reusable scratch for
XML tag text and listing records, borrows literal attribute values during
decoding, reuses the parsed attribute list to detect duplicates, and
projects the owned expected record in place during comparison. Both arms
used pbfhogg artifact XXH3-128 `afb3c25990a12eacf52e0aa17c2b2ebb`.

The first Germany run passed in 54.4 s. `osmium cat` took 16.2 s,
`pbfhogg merge-changes` 13.1 s, `osc listing` 11.1 s, and `osmium
merge-changes` 7.6 s. The independent models took 2.9 s, listing
comparisons 1.6 s, and exact decompressed default parity 1.2 s. Osmium
OPL comparisons took 151 ms and input-listing concatenation 108 ms.
Listing construction was the largest verifier-owned step. An earlier
probe put reading and inflating the XML at 2.23 s, the ceiling for
eliminating the verifier's copy of that work before transport costs.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- merge-changes --dataset germany --osc-range 4705..4712 --fresh-reference --verbose --keep
brokkr run --with pbfhogg pbfhogg-verify -- merge-changes --dataset denmark --fresh-reference --verbose
```

Cold bypassed the verifier reference cache. Warm Denmark omitted
`--fresh-reference` and hit all 23 cat and six merge reference results in
each arm. The kernel page cache followed normal operation. Germany pair
2 queued for Brokkr's lock in both arms. Pre-queue samples showed the
compressed inputs nonresident and dirty memory of 15 MiB for A and
2.5 GiB for B. The PASS clock starts after queueing and builds.

| Dataset and cache | Order | A run | B run | Check wall A / B | Listing build A / B |
|---|---|---|---|---:|---:|
| Germany cold 1 | A, B | `1795999139-334-d4499ba4bb9e5e61` | `1795999285-248-d0c60dd39f152ee2` | 54.4 / 50.3 s | 11.1 / 7.2 s |
| Germany cold 2 | B, A | `1795999554-254-8d3a3b6d7def8d16` | `1795999430-212-239c9732f46ac54c` | 54.2 / 50.6 s | 11.0 / 7.3 s |
| Denmark cold | A, B | `1795999623-209-1da5c411fcdb88fc` | `1795999673-210-c1b1d4e80d0bd545` | 615 / 565 ms | 88 / 58 ms |
| Denmark warm | A, B | `1795999630-211-fc3c050b9525c505` | `1795999664-251-def090ac11342fd2` | 317 / 286 ms | 82 / 54 ms |

Keep the listing changes. Germany wall fell by 7.1% at the two medians.
Listing construction saved 3.7 to 3.9 s per pair. The 29 osmium cat
launches took 16.1 to 16.3 s across all four cells. Denmark saved about a
third of the listing time with both cold and warm references.

Both Germany pairs retained 49 `.changes` files per arm, including the
independent expectations and the fixture probes. `cmp` matched all
2,801,622,960 listing bytes in each pair. Both strict replay modes in
each arm refused node 18305474 at version 3 below 4, the permissive replay
matched the positional model, and the check counted 96,470 bodied input
deletes. The fixed first-regression fixture also refused node 9 at
version 1 below 2.
[Change listing contract](../verify.md#checks).

The final B tree passed cold Germany in 50.3 s with 7.4 s of listing
construction (`1795999906-248-42f5f07ba0721d81`). Its 49 listings matched
A1 byte for byte. Warm Denmark passed in 305 ms with 62 ms of listing
construction (`1795999965-210-7aa94ba2df204926`). The positional-join
fixture passed, and `brokkr check` passed tier1 with 18,465 tests.

## Streamed drop and unsort decodes (bygg, 2026-11-30, against `186c13c4`)

A is `186c13c4`. B adds the streamed merge to that revision's working tree.
Both arms used the same live pbfhogg build through Brokkr's default peer
launcher, which reported XXH3-128 `afb3c25990a12eacf52e0aa17c2b2ebb`.
Every cell used indexed Denmark and passed. Cold bypassed the reference
cache with `--fresh-reference`. Warm omitted that flag. The filesystem
page cache was left in place.

```sh
brokkr run --commit 186c13c4 --with pbfhogg pbfhogg-verify -- degrade --dataset denmark --variant indexed --fresh-reference --verbose
brokkr run --with pbfhogg pbfhogg-verify -- degrade --dataset denmark --variant indexed --fresh-reference --verbose
```

Check wall is from the verifier's PASS line. Decode and compare sums
`osmium cat`, `osmium cat streamed` and `opl merge`. A1 ran from the
live tree before editing. A2 and A3 used the pinned worktree. B1 and B2
preceded the empty-pipe preflight, and B3 used the final implementation.

| Cache | Order | A run | B run | Check wall A / B (s) | Decode and compare A / B (s) |
|---|---|---|---|---:|---:|
| Cold 1 | A, B | `1795997117-209-70389763072fa3a2` | `1795997352-248-f9c25a174deeb691` | ~60 / 50.3 | 41.3 / 30.4 |
| Cold 2 | B, A | `1795997505-1627-5c5231f4a618004d` | `1795997415-209-d33cc0df0e0ca4e5` | ~80 / 50.5 | 60.2 / 30.5 |
| Cold 3 | A, B | `1795997693-249-4aba059ef78c1486` | `1795997791-250-0ad84add5f6ef0d5` | ~60 / 47.4 | 41.0 / 28.6 |
| Warm | B, A | `1795997936-247-a9a64e2e1ae86fa6` | `1795997896-209-9d543bd2595f30f8` | 31.0 / 31.5 | 4.5 / 4.6 |

Keep the streamed merge. Cold median wall fell from about 60 s to
50.3 s (16%). A2's four merges took 32.7 s, versus 13.7 s and 13.4 s in
the other baselines, while its osmium and pbfhogg times stayed close to
the other A cells. Even the two faster baselines took about 10 to 13 s
longer than their paired B cells. The pre-command samples for pair 3
found the indexed PBF fully resident and zero writeback, with 913 MiB
dirty for A and 407 MiB for B. A3 queued after that sample.

The four output streams avoided about 23.4 GB of temporary OPL writes
and the subsequent reads. B still decoded the shared input to a file.
The verbose comparison counts, removal breakdowns, seed repeatability,
layout verdicts and swap positions agreed across all cold cells.
Both warm runs used stored summaries for all five output comparisons.
[Verifier process contract](../verify.md#processes).

`brokkr check` passed tier1 on retry with 18,461 tests. The first run
timed out in `musl-all`'s `descriptor_limit_scenarios` test.

## Streamed one-use equality decodes (bygg, 2026-11-30, against `eaedf60f`)

A is `eaedf60f`. B streams each new nonempty whole-sequence equality output
through the existing OPL summary reader. [Verifier process contract](../verify.md#processes).

Both arms used the same Brokkr-built pbfhogg artifact, XXH3-128
`93998d84bedd7e5202abe4b50bda7c9f`, passed explicitly with `--pbfhogg`.
Every cell used indexed Denmark and passed. Cold means `--fresh-reference`.
Warm used the normal reference cache. The filesystem page cache was left
in place. Pre-command samples for the scripted cold pairs found the Denmark
PBF fully resident and less than 8 MiB dirty plus writeback.

```sh
brokkr run --commit eaedf60f pbfhogg-verify -- repack --dataset denmark --pbfhogg "$cli" --fresh-reference --verbose
brokkr run pbfhogg-verify -- repack --dataset denmark --pbfhogg "$cli" --fresh-reference --verbose
```

| Check and reference cache | Order | A run | B run | Check wall A / B (s) | OPL decode and summary scan A / B (s) |
|---|---|---|---|---:|---:|
| Repack cold | A, B | `1795995449-1498-8ad12bd434c34b0d` | `1795995534-122-cdd9d1bca3c53335` | 42.3 / 35.9 | 29.3 / 23.1 |
| Repack cold | B, A | `1795995681-1088-2159029ce1fea263` | `1795995623-123-b9c06a160d2260c1` | 42.0 / 35.5 | 29.2 / 22.6 |
| Degrade cold, initial | A, B | `1795994949-295-dbf700d58fa50b2a` | `1795995333-118-6e4fd6c10e813e08` | ~62 / 59.8 | 29.7 / 27.5 |
| Degrade cold | B, A | `1795995874-1643-810e1f145cb1549d` | `1795995798-86-f432665b023ae906` | ~61 / 59.1 | 29.2 / 27.7 |
| Repack warm | A, B | `1795996201-119-595e972aad630240` | `1795996217-877-de55263e93a21908` | 15.3 / 15.4 | 4.5 / 4.5 |
| Degrade warm | B, A | `1795996267-2988-6eb39742bd448817` | `1795996233-1635-3774f5fc5d8796af` | 34.5 / 33.9 | 4.5 / 4.5 |

Repack saved 6.4 and 6.5 s (15.3% by the two medians). Four streamed
outputs matched the expected digest and counts. This avoided about
23.4 GB of OPL writes and subsequent reads per check, using the measured
5.86 GB expected stream below. The shared input still needs its records
to build the expected stream.

Degrade removed one 5.86 GB OPL write and read for `--strip-locations`.
The decode and summary phase saved 2.2 s in the initial comparison and
1.5 s in the reverse order. The four drop and unsort merges accounted for
12.4 to 13.3 s across the cells. The earlier 82 s cold run had spent 33 s
in those merges. The initial degrade cells had no matched residency and
dirty samples, and B in the reverse pair waited for the Brokkr lock.
Keep the slice on the repeated phase savings and the avoided OPL I/O.

In every warm cell, stored summaries decided the output comparisons
and only the shared input was decoded. An unpaired early B degrade run
also passed at 36.4 s with one input decode at 4.4 s
(`1795995191-248-0b6aa64d60e6783a`). The warm runs give no reason to
persist the OPL bytes. The compressed replay cost below still needs at
least five hits to repay encoding.

`brokkr check` passed tier1 with 18,459 tests. The verifier fixtures
exercised the missing and partial OPL diagnostics, retained evidence on
mismatch, and a stdout pipe held open by an adopted descendant.

## Tags-filter reference subsets re-judgment (bygg, 2026-11-29, against `ef8a0794`)

A is HEAD `ef8a0794`. B is the same revision with the two way-only
osmium filters reading earlier oracle outputs. Both arms used the same
CLI artifact built from HEAD with `linux-direct-io,linux-io-uring`.
Passing it explicitly gives the verifier an executable it can snapshot.

```sh
cli="$PWD/.brokkr/artifacts/4404ef524d337a79840224488949644d/pbfhogg"
brokkr run --commit HEAD pbfhogg-verify -- tags-filter --dataset denmark --variant indexed --fresh-reference --keep --pbfhogg "$cli"
brokkr run pbfhogg-verify -- tags-filter --dataset denmark --variant indexed --fresh-reference --keep --pbfhogg "$cli"
```

The commands alternated A/B. The 486,842,708-byte input was read
sequentially before each command, and `fincore` confirmed full residency.
Pairs 5 and 6 also had full residency at the verifier's run directory
banner. All accepted cells had zero sampled writeback and at most 22 MiB
of dirty memory at the recorded start checks. `--fresh-reference` forced
all seven osmium filters in each cell. `--keep` retained their outputs.

| Pair | A run | B run | Check wall A / B (s) | Osmium filter A / B (s) | Osmium cat A / B (s) | OPL merge A / B (s) | Process wall A / B (s) |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | `1795975530-116-40ceda3152118056` | `1795975578-81-8aab2a26021fb016` | 34.2 / 33.0 | 12.3 / 10.8 | 9.3 / 9.3 | 3.3 / 3.4 | 34.8 / 33.5 |
| 2 | `1795975626-120-e0b3d55d6c169913` | `1795975677-81-ed6d683872defe52` | 34.2 / 33.2 | 12.2 / 10.9 | 9.2 / 9.3 | 3.3 / 3.4 | 34.7 / 33.7 |
| 3 (excluded) | `1795975722-116-475e5a3cc3e4180d` | `1795975770-81-b0f4eb65478e6428` | 34.4 / 33.2 | 12.4 / 11.1 | 9.2 / 9.4 | 3.3 / 3.4 | 34.9 / 33.7 |
| 4 (excluded) | `1795975824-116-f480ca0ca7436da8` | `1795975894-82-98922b9794b3d1d5` | 34.2 / 32.8 | 12.3 / 10.9 | 9.2 / 9.2 | 3.3 / 3.4 | 34.7 / 33.3 |
| 5 | `1795975935-119-f008bac65870ae18` | `1795975988-84-d772569f89dc2c9b` | 34.6 / 32.9 | 12.4 / 11.0 | 9.3 / 9.1 | 3.4 / 3.4 | 35.1 / 33.4 |
| 6 | `1795976032-119-a6431be018cde2a9` | `1795976071-84-7d1b735049b79d91` | 34.2 / 33.0 | 12.4 / 11.0 | 9.0 / 9.1 | 3.3 / 3.4 | 34.7 / 33.5 |

All cells passed. B3 waited for the brokkr lock, and an early sample
after launch found only 569,344 resident bytes of the input. Pair 4 had
1,532,984 KiB of dirty memory before A and 272 KiB before B. The timing
estimate uses pairs 1, 2, 5 and 6. Median check wall fell from 34.20 to
33.00 s (3.5%), with a win of 1.0 to 1.7 s in every accepted pair. Osmium
filtering saved 1.3 to 1.5 s per pair while osmium cat varied by at most
0.2 s. The phase change agrees with the earlier trial on the same host.

In B, the way-only `-R` and `-t` filters read 447,730 and 910,355 bytes,
respectively. `cmp` confirmed all seven oracle PBFs were byte-identical
within each of the six pairs, including the two changed outputs at
447,730 and 886,845 bytes. Both way-only cases still run their own osmium
expression and flag and compare a separate output against pbfhogg's
selection from the original input.

Kept the patch. The two dependencies are explicit in the case table and
share the existing run loop. The read fixture checks the chosen input,
expression and flag for both derived oracles. `brokkr check` passed all
seven tier1 sweeps with 18,393 tests. Denmark `altw-keep-untagged` with
`--fresh-reference` passed in 36.7 s (`1795976123-121-da965a77f0d2463e`).

## Tags-filter reference subsets (bygg, 2026-11-29, `1462b002`)

```sh
brokkr run --with pbfhogg pbfhogg-verify -- tags-filter --dataset denmark --variant indexed --fresh-reference
brokkr run --with pbfhogg pbfhogg-verify -- tags-filter --dataset germany --input-kind osc --osc-seq 4705 --fresh-reference
```

The clean Denmark PBF run `1795927401-90-f11df3f7a38c232a` passed in
34.4 s, including 12.6 s of osmium tags-filter, 9.3 s of osmium cat,
3.3 s of OPL merge and 2.9 s of pbfhogg tags-filter. The clean Germany
OSC run `1795927508-90-69927fd3899b3c54` passed in 2.0 s, including 856 ms
of pbfhogg, 504 ms of osmium cat and 260 ms of osmium tags-filter.
Cold refers to the verifier reference cache. The kernel page cache followed
its normal behavior.

The same commands with temporary per-case timers passed in 34.2 s
(PBF, `1795927576-129-74a473b7e829636b`) and 1.9 s (OSC,
`1795927616-90-71e63345e76c2b12`). Times include the reference invocation
and its harness overhead. Output sizes are bytes.

| PBF expression and flag | Osmium time | Output |
|---|---:|---:|
| `highway=primary -R` | 834 ms | 447,730 |
| `amenity=restaurant -R` | 798 ms | 284,904 |
| `w/highway=primary -R` | 372 ms | 447,730 |
| `highway=primary` | 1.674 s | 910,355 |
| `r/type=route_master` | 1.659 s | 3,928,084 |
| `w/highway=primary -t` | 1.241 s | 886,845 |
| `highway=primary -i` | 5.803 s | 483,040,756 |

The two way-only oracle scans cost 1.61 s together. Every way that
matches the typed `-R` expression is in the untyped `-R` output. The
untyped default output keeps all matching ways and their node dependencies
with their tags, so the typed `-t` invocation can compute its own closure
and prune tags there. The restaurant, route-master and complement requests
each need the full reference input for their membership decisions.

| OSC expression | Osmium time | Ordered replay | Output OPL |
|---|---:|---:|---:|
| `highway=primary` | 76.7 ms | 17.7 ms | 83,667 |
| `amenity=restaurant` | 68.2 ms | 18.1 ms | 35,061 |
| `w/highway=primary` | 50.4 ms | 18.5 ms | 83,667 |
| `n/amenity r/type=route` | 67.8 ms | 19.7 ms | 5,218,039 |

The OSC input OPL was 23,724,017 bytes. The typed call cost 50.4 ms.
Reusing the untyped match set would still require a typed invocation on
the smaller OPL. Eliminating three entire replays could save 54 to 56 ms
before accounting for each case's expected output writes and delete and
match decisions. Those bounds put the individual changes below 3% on
this workload. The OSC cases use literal scans and per-case replay. Both
runs kept 44,296 deletes across the four cases, including 99 matching
deletes, and passed the serial parity checks. Shared replay needs a
larger change listing where input scanning and parsing alone cost enough
to justify retaining the distinct outputs in one walk.

### Match the cold PBF oracle scans

```sh
brokkr test -p pbfhogg-verify verifier_read_checks --sweep all
brokkr check
brokkr run --with pbfhogg pbfhogg-verify -- tags-filter --dataset denmark --variant altw-keep-untagged --fresh-reference
brokkr run --commit HEAD --with pbfhogg pbfhogg-verify -- tags-filter --dataset denmark --variant indexed --fresh-reference
brokkr run --with pbfhogg pbfhogg-verify -- tags-filter --dataset denmark --variant indexed --fresh-reference
```

The targeted test passed (`1795927671035-2`), including the literal
expressions and flags, the original pbfhogg inputs and the subset
oracle paths. The tier1 check passed all seven sweeps
(`1795927707466-2`). The Denmark LocationsOnWays check passed in 37.2 s
(`1795927799-129-aa4889aee1295a22`).

The last two commands alternated A/B/A/B, with `--keep` on the first
pair to retain the PBFs. A is HEAD `1462b002`, B is the subset trial,
and all cells used pbfhogg CLI artifact
`16f25db7f248f030393b3394cb6f5836`.

| Cell | Verify run | Check wall | Osmium tags-filter | Osmium cat | OPL merge |
|---|---|---:|---:|---:|---:|
| A1 | `1795927879-1499-0f3fc11c23365bd4` | 34.5 s | 12.6 s | 9.4 s | 3.3 s |
| B1 | `1795927920-90-93d4e8082e02dac0` | 33.4 s | 11.2 s | 9.1 s | 3.6 s |
| A2 | `1795927970-122-3cec7e2b21c8fcc8` | 34.4 s | 12.7 s | 9.3 s | 3.3 s |
| B2 | `1795928014-90-740532361b024a31` | 33.6 s | 11.2 s | 9.4 s | 3.5 s |

The first pair's way-only `-R` and `-t` oracle files matched byte for
byte across A and B at 447,730 and 886,845 bytes. In A1 the untyped
and way-only `-R` files also matched byte for byte.

Restored the full-input oracle calls. The median check wall moved from
34.45 s to 33.50 s (2.8%). The filter phase saved 1.4 to 1.5 s, with
the rest of the check dominated by OPL decoding and comparison. Whole
process walls, which include verifier setup and cleanup, were 35.1 and
34.9 s for A and 33.8 and 34.0 s for B. The second pair was within 3%
on both clocks. The restored tree with the site comments passed all
seven tier1 sweeps (`1795928145941-2`).

## Getparents parent subsets (bygg, 2026-11-29, `15de0883`)

```sh
brokkr run --with pbfhogg pbfhogg-verify -- getparents --dataset denmark --variant indexed --fresh-reference --verbose
brokkr run --with pbfhogg pbfhogg-verify -- getparents --dataset denmark --variant indexed
```

Cold reference run `1795926761-129-071e12a242930041` passed in 4.8 s.
Osmium getparents took 2.6 s over eight calls, pbfhogg getparents took
1.1 s over eight calls, and osmium fileinfo and cat took 688 ms and
285 ms. The normal-cache run `1795926799-90-ff5c507aa7d8c981` passed in
325 ms. Pbfhogg getparents took 278 ms and the eight osmium getparents
cache hits took about 1 ms together. Cold refers to the verifier reference
cache, with normal kernel page-cache behavior in both runs.

The first ref of the first requested way in osmium's way add-self output
was node `571329`. The node and mixed requests included it. Each request
had different kind coverage or witnesses. In probe
`1795926874-131-f4769a50112d7398` the cold run again took 4.8 s. Outer
elapsed time around individual launches was:

| Request | Pbfhogg plain | Pbfhogg add-self | Osmium plain | Osmium add-self |
|---|---:|---:|---:|---:|
| Way | 116 ms | 119 ms | 199 ms | 290 ms |
| Relation | 124 ms | 119 ms | 200 ms | 200 ms |
| Node | 174 ms | 176 ms | 304 ms | 602 ms |
| Mixed | 174 ms | 180 ms | 308 ms | 597 ms |

The four literal plain scans cost 1.01 s on the full input. Osmium's
add-self branch adds matching objects and otherwise applies the plain
predicate against each object's own refs or members. Its result therefore
contains every plain parent in input order. Running the same plain request
against this subset retains a requested object that independently qualifies
as a parent, including a relation or way. The additional read/write uses
osmium's own PBF encoding, with coordinates requested wherever the original
input declares them. Both pbfhogg modes still run independently, with their
own output checks, on the original input. The probe timers were removed.

### Match the cold oracle scans

```sh
brokkr test -p pbfhogg-verify verifier_getparents_check --sweep all
brokkr check
brokkr run --with pbfhogg pbfhogg-verify -- getparents --dataset denmark --variant altw-keep-untagged --fresh-reference
brokkr run --commit HEAD --with pbfhogg pbfhogg-verify -- getparents --dataset denmark --variant indexed --fresh-reference --verbose
brokkr run --with pbfhogg pbfhogg-verify -- getparents --dataset denmark --variant indexed --fresh-reference --verbose
```

`verifier_getparents_check` passed. The fixture witnesses each plain
oracle selecting from its corresponding add-self PBF and the first
way ref introducing a new node ID into N and M. `brokkr check` passed
all sweeps (`1795927066074-2`). The LocationsOnWays input passed all
comparisons (`1795927159-129-9a414361c900e3e2`, 4.3 s).

The last two commands alternated A/B/A/B. A is HEAD `15de0883`, B is
its working tree, and both used the same pbfhogg CLI artifact
`16f25db7f248f030393b3394cb6f5836`.

| Cell | Verify run | Check wall | Osmium getparents | Pbfhogg getparents |
|---|---|---:|---:|---:|
| A1 | `1795927201-1501-0adf68c1df0d7643` | 4.7 s | 2.6 s | 1.1 s |
| B1 | `1795927211-92-457cada6bb9269b2` | 3.5 s | 1.7 s | 850 ms |
| A2 | `1795927219-124-38dbdcb511600bb6` | 4.7 s | 2.6 s | 1.1 s |
| B2 | `1795927228-92-f73f20001eab874d` | 3.4 s | 1.7 s | 847 ms |

Kept. Cold wall fell about 26%, with about 0.9 s saved in the osmium
stage. The pbfhogg stage still made eight calls with the same arguments
and file. All the modes passed and `571329` still entered both dependent
requests in each cell. The normal-cache B run `1795927234-90-4812dfeb7551b798`
passed in 337 ms, with eight cached getparents references. The 325 ms
normal-cache baseline and this control are single observations.

## Cross-file frame payload reuse in cold degrade (bygg, 2026-11-29, `60315294`)

```sh
brokkr run --with pbfhogg pbfhogg-verify -- degrade --dataset denmark --variant indexed --fresh-reference
brokkr run --with pbfhogg pbfhogg-verify -- degrade --dataset denmark --variant indexed --fresh-reference --keep
```

The clean run `1795926383-175-d0e9ec508cc001d2` passed in about 70 s.
Six osmium `cat` decodes took 27.4 s, four OPL merges 14.9 s, and six
pbfhogg producers 16.2 s. The second command ran with temporary frame
timers and retained its files for byte comparison. It also passed, in
about 68 s (`1795926515-129-4986c15ecc483fea`). Its osmium `cat` took
27.6 s and OPL merges 13.6 s. Both runs bypassed the verifier reference
cache and left the kernel page cache alone.

The probe timed each audit's framing, result receives and fold, including
worker join. It timed each worker reading the body, inflating it and
scanning IDs separately. After the verifier passed, an offline pass used
the recorded body extents. It grouped compressed streams by codec, size
and digest, then checked the actual stream and complete `Blob` bytes
against earlier audited files. Each repeated occurrence is counted once,
independent of its header. The byte-identical repeat of the first drop
seed already shares its whole verdict, so it made no audit in either run.

| Audited file | Audit wall | Exact repeats | Repeated compressed bytes | Ideal batch saving |
|---|---:|---:|---:|---:|
| Indexed input | 824 ms | 0 | 0 | 0 |
| `strip-locations` | 716 ms | 0 | 0 | 0 |
| `drop-a` | 681 ms | 1,894 | 122,745,457 | 25 ms |
| `drop-b` | 697 ms | 1,944 | 125,382,266 | 29 ms |
| `unsort` | 696 ms | 7,390 | 486,666,006 | 563 ms |
| `unsort-intra` | 682 ms | 7,393 | 487,643,715 | 553 ms |
| Total | 4.296 s | 18,621 of 44,376 | 1,222,437,444 of 2,932,107,927 | 1.170 s |

Every repeated compressed stream also matched at the complete `Blob`
level, including `raw_size`. The verifier spent 1.31 worker-seconds
reading, 10.31 inflating, and 2.08 scanning the 44,376 payloads. The
repeats accounted for 5.12 worker-seconds of inflate and scan combined.
The ideal batch estimate holds the existing four-slot dispatch and
read times fixed, removes the decode and scan times on hits, and
compares the longest worker time in each batch before and after. A cache
would also need lookup and byte-proof work. Most savings fall in the
two almost-entirely repeated unsort walks. Misses in mixed drop batches
still set the longest worker time.

Close cross-file decode reuse for this workload. Even the idealized
1.17 s is about 1.7% of the clean verify wall. File-identity audit reuse
continues to serve repeated judges. A payload cache would still need to
check each occurrence's framing and apply its own indexdata verdict.
The probes and retained outputs were removed.

### Cold single-use decode and persistent OPL budget (bygg, 2026-11-29, `29ff24a1`)

Both indexed Denmark degrade checks passed with the HEAD pbfhogg
artifact `9b546f9a2b2d85359dbc0ae6f3b66923`, built by Brokkr.
The kernel page cache was left alone. The first run used
`--fresh-reference --keep --verbose`, the second `--verbose` with the
normal cache. The first flag bypasses summary reads and publication.

| Run | Check wall | Osmium cat | OPL merge | Fresh summary scan |
|---|---:|---:|---:|---:|
| `1795947661-78-d1b579bc46a3d8bf`, fresh | 82 s | 27.9 s (6) | 33.0 s (4) | 1.6 s |
| `1795947803-78-592854a9ded01dba`, normal | 31.5 s | 4.5 s (1) | 0 | 0 |

In the fresh check, `--strip-locations` skipped its merge on a matching
fresh summary. The four drop and unsort judgments needed their actual OPL
listings. Osmium time matched the earlier cold profile closely. The four
merges took more than twice the earlier 14.9 s, so these walls also include
material differences in merge and scratch state. In the normal check the
existing summaries avoided all output decodes. Its one `osmium cat` was
the shared input for the expected file.

The retained expected stream was 5,855,492,058 bytes. Its summary matched
the `--strip-locations` decode. A standalone `zstd -1 -T1` compression of
the expected file took 7.74 s and wrote 978,000,722 bytes. `zstd -dc` to
`/dev/null` took 2.70 s, and an independent decompressed `cmp` passed.
The codec probe used the page cache and measured neither verifier artifact
publication nor promotion into the reference budget.

For the shared input decode the ideal hot replay saving is 1.8 s per hit
and takes at least five hits to repay the compression before key checks,
artifact reads, synchronization or eviction. Publishing the raw OPL would
consume 5.86 GB of the shared budget. Defer the persistent bytes, and keep
using warm summaries for output equality. The cold strip-locations decode
still offers one approximately 5.86 GB temporary file to remove through a
streaming consumer. Its pipe must handle errors and cancellation under
the same lifecycle as file-backed decodes. Retained trial files were removed.

## Extract decoding lifetimes and policies (bygg, 2026-11-28, against `b866c948`)

Germany multi-extract used indexed input, five Berlin strips and the
configured concave polygon. The cold cells bypassed the verifier's
reference cache. The normal-cache cell found all 33 comparison pairs in
the existing summary store.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- multi-extract --dataset germany --variant indexed --regions 5 --fresh-reference --verbose
brokkr run --with pbfhogg pbfhogg-verify -- multi-extract --dataset germany --variant indexed --regions 5 --verbose
```

| Policy | Run ID | PASS wall | Osmium cat | OPL merge | Peak OPL bytes |
|---|---|---:|---:|---:|---:|
| Strategy retention, cold | `1795904264-132-2fa5b701d7f8bc39` | 1m16s | 11.2 s (51) | 6.7 s (33) | 16,221,766,973 |
| Strategy retention, normal cache | `1795904359-93-e6361013aaab7ef7` | 59.1 s | 0 | 0 | 0 |
| Return completed operands to idle LRU, cold | `1795904520-132-06da9ac8f91b7a09` | 1m16s | 11.1 s (51) | 6.4 s (33) | 15,911,496,916 |
| Remove completed sequential decodings, cold | `1795904726-132-020c8b20ea5ccf14` | 1m16s | 11.0 s (51) | 6.4 s (33) | 13,588,157,074 |
| Kept code, cold, no probes | `1795905164-132-af593db238f791a3` | 1m16s | 11.1 s (51) | 6.5 s (33) | - |

In each strategy the five sequential strip decodings were built in the
strips-only comparison and last read in their corresponding mixed
comparison. The sequential polygon was read once, in the mixed config.
The three strategies protected 1.35, 1.36 and 1.40 GB respectively, with
15 reuse hits overall. The original store peaked in the final smart
polygon comparison with 1.40 GB of protected strips, 1.80 GB of pinned
polygon operands and 13.02 GB of idle decodings. These three values are
disjoint at that peak. The pre-decode estimate caused six older files to
be evicted before the pair was launched.

Returning each completed strip to the idle LRU lowers the peak by only
0.31 GB. Removing its successful, unpinned decodings immediately
saves 2.63 GB at peak (16%). The same 51 decodes and 15 hits served the
same 33 comparisons, with the same rounded wall time. A replay of the
acquire, last-use and eviction order reproduced all three cold peaks.
Keep the last-use removal and retain aliases that still have a reader,
pins and failure evidence. The retirement test and all seven sweeps of
`brokkr check` passed. The separate in-flight scratch headroom issue
still needs a workload for which the idle LRU leaves a material peak.

### Located present members

```sh
brokkr run --with pbfhogg pbfhogg-verify -- extract --dataset denmark --variant altw-keep-untagged --fresh-reference --verbose
brokkr run --with pbfhogg pbfhogg-verify -- extract --dataset denmark --variant altw-keep-untagged --verbose --keep
```

The cold run `1795904445-93-f1c2e1e10fea964b` passed in 21.0 s (osmium
extract 10.3 s, pbfhogg extract 3.4 s, osmium cat 3.1 s, merge 1.6 s).
The two dedicated no-locations cats wrote 325,816,734 and 233,666,645
bytes in 241 ms and 177 ms for the bbox and concave polygon respectively.
Each ran alone in its launch group after the located comparisons. The
present-member listings held 20,468 and 15,633 deletions.
The normal-cache run `1795904618-93-838a2bf553ac0dda` passed in 7.4 s
with six cached osmium extracts, three one-hit scans and 13 osmium cats.

The matched warm cells used six cached osmium extracts and four two-hit
comparisons each. The candidate reused the located simple decoding and
removed inline coordinates from the selected way lines when writing the
present-member listing, using the cat view's existing OPL projection.

| Path | Run ID | PASS wall | Osmium cat | OPL merge |
|---|---|---:|---:|---:|
| Explicit no-locations A1 | `1795904846-132-d79de8f4e4d49b3e` | 4.5 s | 1.0 s (8) | 929 ms (4) |
| Projected B1 | `1795904873-93-0477d086dada142e` | 4.4 s | 958 ms (6) | 938 ms (4) |
| Explicit no-locations A2 | `1795904905-93-4a90acc8464633a5` | 4.5 s | 1.0 s (8) | 926 ms (4) |
| Projected B2 | `1795904929-93-a533b721d0b07eef` | 4.5 s | 982 ms (6) | 941 ms (4) |
| Kept code, normal cache, no probes | `1795905246-93-4f6c6ef3a2c8e85f` | 4.6 s | 1.0 s (8) | 950 ms (4) |

All ten diff listings matched byte for byte in each pair. The two extra
no-locations decodes wrote 559 MB per run. On the warm path they run in
parallel with the required complete_ways decodes, so their cold solo
walls are larger than the warm saving. Wall was within noise, and peak
OPL fell from 2.58 GB to 2.02 GB. Retention on this path was already well
below the idle budget. Keep the independent decode; the projection trial
was shelved, not landed.
The relation-count diagnostic names the complete_ways OPL comparison,
which supplies the count used to check the generated relation listing.
The final run omitted `--keep`.

## Merge-changes XML scans and parity (bygg, 2026-11-28, against `337f2de9`)

Eight Germany OSCs, sequences 4705 through 4712, checked once, twice
over, and alongside the four fixed fixtures. All cells passed. The
reference cache was bypassed for every run. After a breakdown with the
original scanner, the two scanners ran alternately from the same
instrumented build with a warm input page cache.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- merge-changes --dataset germany --osc-range 4705..4712 --fresh-reference --verbose --keep
```

| Scanner | Run ID | PASS wall | Listing build | XML scan excluding visitor | Osmium cat | pbfhogg merge |
|---|---|---:|---:|---:|---:|---:|
| Original breakdown | `1795903279-132-69cd3491f36cb86a` | 58.8 s | 16.1 s | 12.33 s | 16.0 s | 12.8 s |
| Original A1 | `1795903458-136-91c40f3b33627d3b` | 59.3 s | 16.7 s | 13.02 s | 16.0 s | 13.0 s |
| Bulk spans B1 | `1795903521-91-af12b844c670d6d8` | 54.2 s | 11.3 s | 7.56 s | 16.2 s | 13.0 s |
| Original A2 | `1795903585-91-ecc58034907f57b0` | 59.6 s | 16.8 s | 13.08 s | 16.1 s | 12.9 s |
| Bulk spans B2 | `1795903649-91-d956bd15d193a507` | 54.0 s | 11.3 s | 7.57 s | 15.9 s | 12.9 s |
| Kept code, no probes | `1795903989-132-dae263ea08e5c36a` | 53.6 s | - | - | 16.1 s | 12.8 s |

Keep the bulk text and ordinary tag spans. End-to-end wall fell by
8.6% and 9.4%. All 49 retained `.changes` listings in A2 and B2 matched
byte for byte. The regression test covers both quote styles, a raw `>`
inside quotes, a multibyte UTF-8 value, and refusal of raw `<` inside
either quote at every read split. The breakdown scanned 2,912,252,514
decompressed XML bytes over 29 listing builds. Reading and inflating
took 2.23 s, UTF-8 validation including the chunk copy took 82 ms, and
the listing visitor took 1.52 s within the scanner. In-place UTF-8
validation has too little wall to recover. The model took 2.8 s over
six cases, listing comparisons took 1.6 s, and exact default jobs=1
parity took 1.2 s. The final run omitted `--keep`. The split-boundary
test and `brokkr check` passed with the kept scanner.

| Producer and judge | Inputs once | Inputs twice |
|---|---:|---:|
| Input-model changes | 1,248,179 | 2,496,358 |
| Concatenated listing bytes | 241,187,179 | 482,374,358 |
| Model | 1.279 s | 1.602 s |
| Default auto / jobs=1 | 0.205 / 1.819 s | 0.357 / 3.610 s |
| Decompressed default parity | 0.420 s | 0.839 s |
| Strict simplify auto / jobs=1 | 0.314 / 2.212 s | 0.286 / 3.553 s |

The original breakdown measured 78 us for all four fixture witness
models and 58 us for the copies built by the normal judge. Each set
visits 22 records in 1,966 listing bytes. Keep the property gate ahead
of its production verdict and close model reuse for these fixtures.

Both successful simplify outputs on the inputs passed the independent
model and differed in decompressed bytes. The precedence fixture also
differed. Production simplify chooses its section boundaries with the
worker count, so close the direct byte comparison proposal. The serial
simplify output on the inputs took 2.07 s in osmium cat and 2.15 s in
listing construction on the original scanner. Defer any normalized
parity shortcut until it can prove the existing listing equality for
each accepted output. The replay refused in both strict arms with exit
2, no publication, and the same first regression, node 18305474 at
version 3 below 4. Permissive replay still matched the positional model.

Overlapping only auto and jobs=1 within each mode has an ideal ceiling
of 1.16 s across the two real cases, about 2% of the original wall.
Close that local grouping proposal. Across-mode overlap would have an
ideal ceiling of about 7 s of pbfhogg child wall across those cases.
Defer it pending bounded scratch and producer admission with the same
verdict order. The measured split also gives a bound for a larger
design to share XML inflation and occurrence storage with the
independent osmium decode and replay model.

### Eight-diff verifier at HEAD (bygg, 2026-11-29, `29ff24a1`)

Germany OSC 4705 through 4712 with `--fresh-reference --verbose`, run
`1795948992-78-c589a8f44a152372`, passed in 54.1 s. This used the HEAD
pbfhogg artifact `9b546f9a2b2d85359dbc0ae6f3b66923`, built by Brokkr.
The 29 `osmium cat` launches took 16.2 s, the 28 pbfhogg merge launches
13.1 s, and six osmium merge launches 7.6 s. Those are close to the
kept scanner's earlier wall and decoder split. The prior probes isolate
11.3 s of listing construction and about 2.9 s of model work. This
run used the uninstrumented verifier and did not retime those internals.

The real input had 1,248,179 changes for 1,236,321 objects. Running it
twice had 2,496,358 occurrences. Both strict arms still refused node
18305474's version 3 below version 4, and the permissive oracle still
matched by position. The check also held 96,470 bodied input deletes to
their bodies. The previous 1.602 s replay-model timing alone is about
3% of current wall before any occurrence reuse costs. Defer that local
reuse. Sharing XML inflation with the independent body decoder needs an
occurrence join, bounded ownership and the same malformed-input verdicts
before any listing or model can be replaced.

## Verbose text listing judge (bygg, 2026-11-28, `4d840380`)

Indexed Denmark and its daily OSC 4705, with scoped timing added to the
verifier for this run.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant indexed --format text --fresh-reference --verbose
```

Run `1795903006-132-e9f278c860932c99` passed in 17.9 s. The verifier judged
10,321 changes in 13.62 ms, including the timing probes. The whole-input
OPL decodes took 5.1 s and the merge 3.3 s. The four pbfhogg diff
invocations took 9.1 s of launch-group wall.

| Work within the listing judge | Calls | Input units | Time |
|---|---:|---:|---:|
| Way ref spelling and script check | 1,146 | 34,510 refs | 2.29 ms |
| Relation member spelling and script check | 28 | 12,186 members | 1.03 ms |
| Tag detail, including unique-key checks | 3,489 | 14,411 tags | 1.20 ms |
| Keyed tag lines, included in tag detail | 3,489 | 14,411 tags | 0.60 ms |
| OPL ref parsing | 2,959 | 482,908 bytes | 0.85 ms |
| OPL member parsing | 71 | 172,345 bytes | 0.34 ms |
| OPL tag parsing | 13,838 | 299,955 bytes | 1.27 ms |

The detail timers include formatting and script validation. Input units
sum the old and new lists for detail, and count field bytes for parsing.
The three detail spans and three parse spans total 6.97 ms. Even removing
the entire instrumented judge would recover under 0.08% of check wall.
Close the typed-sequence and tag-key indexing proposals for this workload.
The run exercised ref and member scripts and ordinary tag changes. It
did not exercise tag reorder, duplicate-key scripts or replacement
detail. The timing probes were removed.

## One-hit summaries and cold diff comparisons (bygg, 2026-11-28, against `6ad04cc0`)

All cells used indexed Denmark. The reference cache was warm for sort
and renumber. Two repeat invocations of each established the two-hit
baseline. The one-hit probe changed only the pbfhogg output's generator
to a fresh label on every cell. It asserted that only the unchanged
reference reading hit, then measured the paired and single-side paths.
The OsmHeader fields other than the writing program matched across each
command's one-hit cells, and the OSMData suffixes were byte-identical.
The verifier used the same tool binding and reference in each pair.
All cells passed.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- sort --dataset denmark --variant indexed --verbose
brokkr run --with pbfhogg pbfhogg-verify -- renumber --dataset denmark --variant indexed --verbose
```

The one-hit cells also used `--keep` to inspect the generated outputs.
Times are the verifier's PASS line, and decode time is launch-group
wall rather than summed child times.

| Command and path | Run ID | Wall | OPL decode | OPL comparison |
|---|---|---:|---:|---:|
| Sort, two hits | `1795902175-131-f9a6320869ec9901` | 264 ms | 0 | 0 |
| Sort, two hits | `1795902176-275-7ebfd4209724b3cd` | 249 ms | 0 | 0 |
| Sort, forced pair | `1795902312-132-2d087345061f5a17` | 8.7 s | 5.1 s (2) | 3.2 s merge |
| Sort, one hit | `1795902322-344-eef25e39774738df` | 6.2 s | 4.5 s (1) | 1.4 s scan |
| Sort, forced pair | `1795902328-522-050c82b6be0a0a49` | 8.5 s | 5.0 s (2) | 3.2 s merge |
| Sort, one hit | `1795902338-734-f2b58e0909cf23c5` | 6.2 s | 4.5 s (1) | 1.4 s scan |
| Renumber, two hits | `1795902176-419-bc10deec2a6b71dc` | 672 ms | 0 | 0 |
| Renumber, two hits | `1795902177-631-5c094b3ba90d2589` | 593 ms | 0 | 0 |
| Renumber, baseline one hit | `1795902344-912-013e76a506f5bb6b` | 14.0 s | 5.0 s (2) | 8.3 s merge |
| Renumber, baseline one hit | `1795902359-1192-45c94d932345e5e5` | 14.1 s | 5.0 s (2) | 8.4 s merge |
| Renumber, paired A1 | `1795902474-131-c75313ae8b261790` | 14.3 s | 5.0 s (2) | 8.4 s merge |
| Renumber, scan B1 | `1795902489-411-fcefd630c48f80fd` | 8.3 s | 4.4 s (1) | 3.2 s scan |
| Renumber, paired A2 | `1795902498-657-49abcdc7a034e3a3` | 14.2 s | 5.0 s (2) | 8.5 s merge |
| Renumber, scan B2 | `1795902513-937-8f65d8f3945e65a0` | 8.6 s | 4.7 s (1) | 3.2 s scan |

Sort's existing shortcut saved 27-29% wall. It decoded and read
5,733,827,928 OPL bytes against 11,467,655,856 on the paired path.
Renumber's kept path saved 39-42%. It decoded and read 5,456,473,190
bytes against 10,912,826,150 on the paired path. One canonical reading
came from a strict scan of the changed output, under the same sealed
key as its planned decode. Its match skips the paired walk and publishes
the new reading. The fixture tests the one-hit decision, reuse of the
new reading, and the paired diagnostic and listing when a node's version
differs. The two one-hit implementations still decode the changed output
to a complete file.

### Cold derive and text comparison

```sh
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant indexed --format osc --fresh-reference --verbose --keep
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant indexed --format osc --verbose --keep
brokkr run --with pbfhogg pbfhogg-verify -- diff --dataset denmark --variant indexed --format text --fresh-reference --verbose --keep
```

| Path | Run ID | PASS wall | OPL decode wall | OPL merge wall | Listing judge |
|---|---|---:|---:|---:|---:|
| OSC cold | `1795902374-1472-54808e6fcf163fbd` | 35.1 s | 4.5 s (4) | 11.8 s (4) | - |
| OSC warm | `1795902409-1951-651a98dc8ea5f991` | 9.1 s | 0 | 0 | - |
| Text cold | `1795902419-2186-7dfc82d26e51220e` | 17.9 s | 5.2 s (2) | 3.3 s | 12 ms |

The four cold roundtrip pairs read 28.83 GB of OPL in the merge.
Each of the four distinct 3.60 GB decodings was made once, for 14.42 GB
total. A single read per file would halve the merge bytes. The 11.8 s
includes pair judgement as well as reads, so it is a ceiling on any
merge-only saving. Warm, each ordinary pair passed from summaries.
The expected-OPL omission model never ran in either OSC cell. Cold
reference apply took 8.9 s and pbfhogg's derives took 7.8 s across their
launch group. The later bounded exact read has its own matched cells.
[Shared cold derive roundtrip read](#shared-cold-derive-roundtrip-read-bygg-2026-11-30-against-e07f1b30).

The two cold text inputs generated 11.47 GB of OPL. The merge listing
was 1,919,157 bytes and the pbfhogg verbose listing was 506,244 bytes.
The judge checked 10,321 records in 12 ms. Listing and summary parity
took under 1 ms, and pbfhogg's four producer runs took 9.1 s. Close the
streaming-listing proposal for the measured daily change. A different
change-set size would need to show material listing cost.

## Cross-dataset reference cache retention (bygg, 2026-11-28, `2c5dfc74`)

Ran these commands sequentially against the existing cache at the default
20 GiB budget. The order was Denmark seed, Denmark warm, Germany, and
two Denmark returns. Germany has multiple OSCs, so its command names the
successor to the indexed base.

```sh
brokkr run --with pbfhogg pbfhogg-verify -- all --dataset denmark --variant indexed
brokkr run --with pbfhogg pbfhogg-verify -- all --dataset germany --variant indexed --osc-seq 4705
```

All five runs passed all 25 checks. Wall is the verifier's suite time.
Hits and misses count cached artifact placements and publications, not
uncached OPL decodes or decoding summary lookups. Each suite touched
110 distinct artifact keys.

| Run | Run ID | Wall | Hits / misses | Logical GB touched | Logical GB retained |
|---|---|---:|---:|---:|---:|
| Denmark seed | `1795896987-217-228249769d4171e2` | 3m57s | 112 / 5 | 6.74 | 21.13 |
| Denmark warm | `1795897231-94-5f2e8fcd5088fa99` | 3m30s | 117 / 0 | 6.74 | 21.13 |
| Germany | `1795897446-92-0d879d8cf0eedd7a` | 66m20s | 67 / 50 | 68.30 | 21.47 |
| Denmark return 1 | `1795901435-93-183dc78dc493b9c0` | 4m29s | 100 / 17 | 6.74 | 21.11 |
| Denmark return 2 | `1795901712-94-56b0d37ab0f059c6` | 3m25s | 117 / 0 | 6.74 | 21.11 |

The observer read the manifests and watched cache staging, publication,
`used` writes and eviction with inotify. The per-key intervals below run
from staging creation through publication on a miss and through staging
removal on a hit. They include identity and publication/placement work,
and agree with the verifier's rounded per-tool step totals. Artifact
sizes are the summed manifest sizes.

Germany evicted 26 keys and 53.57 GB in total, including 17 keys and 6.61 GB
from the warm Denmark suite. The first return published exactly those 17
keys again in 65.18 s, versus 54 ms for their corresponding warm hits and
59 s of extra suite wall. All were hits on the second return. Two Germany
artifacts totaling 6.98 GB were evicted when the first return finished.

| Evicted Denmark artifact | Key prefix | Logical bytes | Warm hit (ms) | Recompute (s) |
|---|---|---:|---:|---:|
| renumber | `565738fa4a` | 461802860 | 0.37 | 7.62 |
| add-locations-to-ways | `42995af5d0` | 504419643 | 0.13 | 7.57 |
| apply-changes -l | `8af239d54e` | 760410518 | 0.55 | 5.73 |
| tags-filter | `07692e4799` | 483040756 | 0.15 | 5.68 |
| cat-dedupe complement | `b6ec6ca434` | 476087854 | 0.08 | 4.60 |
| derive osmium roundtrip | `bc3ddcef62` | 483176812 | 1.08 | 4.58 |
| apply-changes | `6f356d68e0` | 483176812 | 0.54 | 4.49 |
| derive cross-roundtrip | `f4db0f8e28` | 483176773 | 0.52 | 4.47 |
| removeid | `75479ab417` | 483129902 | 0.32 | 4.43 |
| removeid | `e4a4ef577e` | 483129066 | 0.32 | 4.36 |
| geocode tags-filter | `d2e3530462` | 139578193 | 0.29 | 3.01 |
| extract | `ab6bfdf1bb` | 30354550 | 0.18 | 2.05 |
| extract | `b7ecf2ff36` | 29489833 | 0.26 | 1.73 |
| extract | `96da8f6be3` | 21703599 | 0.17 | 1.70 |
| geocode add-locations-to-ways | `21eaa743f1` | 1236560848 | 48.62 | 1.26 |
| extract | `6038767110` | 29268977 | 0.34 | 0.99 |
| extract | `68d6050a19` | 21396922 | 0.24 | 0.92 |

Geocode went from 5.8 s to 9.9 s and back to 5.8 s. Two of its four
references missed, costing 4.27 s. The crossover does not explain the
historical multi-minute spread. Germany's sort and cat spent 2m32s
decoding OPL, and its repack and degrade also spent minutes decoding or
walking OPL. Artifact retention affects none of those reads. The 20 GiB
budget is applied after the references are used, so changing the ranking
would not address Germany's in-run peak.

### Policy replay

Replayed the observed accesses and logical sizes from the initial
manifests. The recency replay reproduced all five measured retention sets.
Counterfactuals used the same requests and end-of-suite budget. They
ranked by duration per byte, learning the duration when a miss with an
observed price occurred. Entries with unknown costs received zero cost
credit and recency broke ties. Unpriced misses are shown separately.
Reported costs are the sum of priced miss durations less observed hit
durations, not measured suite walls.

| Replay policy | Germany additional misses vs recency | Denmark return 1 priced cost | Denmark return 1 unpriced misses | Denmark return 2 misses |
|---|---:|---:|---:|---:|
| Recency | 0 | 65.18 s | 0 | 0 |
| GreedyDual-Size, evict lowest credit to fit | 23 unpriced | 52.96 s | 92 | 93 |
| Cost density with access decay, half-life 128 accesses | 0 | 33.77 s | 0 | 0 |
| Cost density with wall decay, half-life 5 min | 0 | 54.62 s | 1 | 0 |
| Cost density with wall decay, half-life 15 min | 0 | 54.62 s | 1 | 1 |
| Cost density with wall decay, half-life 30 min | 0 | 49.95 s | 2 | 1 |
| Cost density with wall decay, half-life 60 min | 0 | 33.77 s | 0 | 0 |

Access decay kept the current newest-first fill rule with score replacing
recency as the primary order. Half-lives of 64, 128 and 256 accesses gave
the same first-return estimate. Giving GreedyDual-Size the later Denmark
miss prices in advance saved 35.9 s of known first-return cost, but still
lost Germany hits when bootstrapping from the existing cache. Changing the
fallback price changed which warm Denmark hits it lost.

A synthetic next Germany and Denmark cycle reused the recorded requests.
The 128-access policy had 365.6 s and 26.4 s of priced misses versus
425.2 s and 65.2 s for LRU. It also had one unpriced miss on each run.
The 60 min wall-clock policy agreed on Germany's priced cost, but the
next Denmark replay had 11 unpriced misses. The synthetic repeats reuse
the original run's request times and omit costs for keys never rebuilt
in the measurement. They do not establish a repeatable wall-time gain.

**Deferred.** The crossover demonstrates an expensive eviction and the
access-aged replay supplies a candidate. The verifier currently persists
mtime, with neither recompute cost nor an access sequence. Choose a
migration and price the displaced warm keys on repeated cross-dataset
traces before replacing recency. Wall-clock decay alone was sensitive to
the half-life and to the duration of checks unrelated to retention.

## Field-policy projection on warm Denmark (bygg, 2026-11-29, against `29bf38f4`)

The `field-policies` check compares each one-field edit under FULL,
NO_LOCATIONS, CONTENT and the policy chosen from the two headers. Reduced
decodes are on its critical path: the next comparison waits for the prior
one to finish, and the FULL comparison has already decoded both operands.
The registered bench times the whole verifier child, using cached slice
inputs and the same indexed Denmark input in both arms.

```sh
verifier_head=$(brokkr build --commit HEAD pbfhogg-verify)
verifier_worktree=$(brokkr build pbfhogg-verify)
policy_pbf=/home/folk/Programs/pbfhogg/.brokkr/artifacts/c67c796799acf320a3551fff976ce91d/pbfhogg
brokkr bench --dry-run field-policies --dataset denmark --verifier "$verifier_head" --pbfhogg "$policy_pbf"
brokkr bench --iterations 1 --commit HEAD field-policies --dataset denmark --verifier "$verifier_head" --pbfhogg "$policy_pbf"
brokkr bench --iterations 1 field-policies --dataset denmark --verifier "$verifier_worktree" --pbfhogg "$policy_pbf"
```

Run the last two commands twice in A/B order. Brokkr pins the actual
verifier as an external program. Standalone verifier builds avoid the
host's pbfhogg I/O features, which a direct bench target would inherit.
The check receives the same pbfhogg artifact for its executable
binding in each cell. Its controls run osmium and the verifier itself.

| Pair / arm | Brokkr run | Verifier run | Child wall | Osmium cats | Projections |
|---|---|---|---:|---:|---:|
| 1 A | `f291fa72` | `1795938133-1613-5c196b309660b304` | 270 ms | 77 | 0 |
| 1 B | `b4b67c8e` | `1795938359-73-81238c82233482b2` | 213 ms | 55 | 30, 3 ms |
| 2 A | `46ffb92f` | `1795938369-88-0f0ef4daaeef1bb8` | 263 ms | 77 | 0 |
| 2 B | `efe946ac` | `1795938374-73-a515192252edbec2` | 209 ms | 55 | 30, 3 ms |

All four cells passed. The four slice-building reference calls hit cache.
The second pair measured 172 to 128 ms in osmium cat, 60 merges per arm,
and 36 to 35 ms in cached getid. B replaces 30 literal launches with
projections, then spends eight literal launches on the independent oracle.
Measured child wall fell 21.1% and 20.5%. Keep projection for the
field-policies merge when every missing operand already has a successful
FULL decode. Keep the literal launch group on other verifier paths.

Both projections matched the exact literal bytes for the real located
slice and a small OPL fixture covering escaped separators, sparse metadata,
mixed way locations, missing node coordinates, deletion, repetition and
disorder. FULL refused an invalid inline longitude that the two reduced
writers could omit successfully. On this libosmium, a bare `n0` input
reference with no location renders as `n0xy` under FULL. The reader
rejects that rendered token as an invalid location when it is fed back
to FULL. The initial candidate cell `437b077b` caught that fixture
mistake. The setup cell `24b87fa6` failed at build when the script tried
to target `pbfhogg-verify` directly with inherited I/O features.

The dry run and `brokkr check` passed (18,310 tests). Denmark
`field-policies` passed on the full matrix and the new literal oracle
(`1795938575-90-962c8725616435b9`). Cold `cat` on the located variant
passed all three kinds and spent 5.1 s in the kind-view walk that uses
the shared way-location helper (`1795938597-78-99c4b791681e3373`).

```sh
brokkr run --with pbfhogg --with-features linux-direct-io,linux-io-uring pbfhogg-verify -- field-policies --dataset denmark --variant indexed --verbose
brokkr run pbfhogg-verify -- cat --dataset denmark --variant altw-keep-untagged --fresh-reference --pbfhogg /home/folk/Programs/pbfhogg/.brokkr/artifacts/bd85b8bfb9f103976b3aefe18bb4a69e/pbfhogg
```

The first cat invocation used the companion executable from `--with`.
The verifier's executable snapshot could not start that launcher peer
because the adjacent brokkr plan was missing
(`1795938589-209-acaed133b63fb6ca`). The passing retry used the
absolute pbfhogg artifact explicitly.

## Field-policies comparison reuse (bygg, 2026-11-28, against `fe9a7199`)

**Shelved under the old rule.** The grouped warm measurements fell below
its threshold.

Two `field-policies --dataset denmark --variant indexed` runs on HEAD
`fe9a7199`, followed by two on the working tree with scoped base decode
retention and one merge per ordered pair and policy. Both getid derivations,
sort and add-locations-to-ways were reference-cache hits in every run.

| Tree | Run ID | PASS wall | `osmium cat` | `opl merge` | Cached `osmium getid` |
|---|---|---:|---:|---:|---:|
| HEAD | `1795883564-90-a58d954999d2162e` | 248 ms | 174 ms (77) | 12 ms (60) | 29 ms (2) |
| HEAD | `1795883570-90-4d9b68aded543270` | 245 ms | 175 ms (77) | 13 ms (60) | 25 ms (2) |
| Working tree | `1795883684-129-d0734416103ab4a6` | 241 ms | 175 ms (77) | 11 ms (45) | 24 ms (2) |
| Working tree | `1795883686-90-3b2405cce9aa389b` | 240 ms | 175 ms (77) | 11 ms (45) | 24 ms (2) |

The 15 saved merges are one repeated FULL walk for each of the 13
one-field edits and one repeated NO_LOCATIONS walk in each declaration
direction. The existing idle store already held the slice's decodings on
this workload, so explicit retention saved zero launches. The 77 launches
include the fixture writes and independent literal decodes. The warm wall
difference was about 2.4 %. The warm check took about 0.25 s. On a cold
reference cache, slice acquisition requires two whole-input `osmium getid`
runs whose results are cached across invocations.

## Field-policies merge reuse after projection (bygg, 2026-11-29, against `a069e494`)

Commit `1129fda0` replaced reduced-policy decodes with projections from
retained FULL decodings. The duplicate merge walks remained. This port
reuses completed comparisons within each ordered fixture pair and uses
the current decoding store.

```sh
verifier_head=$(brokkr build --commit HEAD pbfhogg-verify)
verifier_trial=$(brokkr build pbfhogg-verify)
policy_pbf=$(brokkr build pbfhogg)
brokkr bench --iterations 1 --commit HEAD field-policies --dataset denmark --variant indexed --verifier "$verifier_head" --pbfhogg "$policy_pbf"
brokkr bench --iterations 1 field-policies --dataset denmark --variant indexed --verifier "$verifier_trial" --pbfhogg "$policy_pbf"
```

A is HEAD and B is the working tree. The last two commands alternated
for twelve pairs. All cells used the same indexed Denmark input and
pbfhogg artifact `aeb7afef01e13b8d51f95257ce83000b`. All 118,859 input
pages were resident before each cell, and the two getid calls, sort and
add-locations-to-ways all hit the reference cache. A1 and B1 built the
bench target before timing. Child walls come from `brokkr results`.
PASS walls and phase times come from the verifier's millisecond report.

| Pair | Brokkr runs A / B | Verifier runs A / B | Child wall (ms) | PASS wall (ms) | Osmium cat (ms) | Cached getid (ms) | OPL merge (ms) |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | `99dfa309` / `1412c5c1` | `1795961995-1691-196552dadfcab318` / `1795962114-228-c71ab05f0a1b367f` | 201.259 / 203.964 | 191 / 194 | 128 / 134 | 27 / 25 | 7 / 6 |
| 2 | `a955ba24` / `e89920cf` | `1795962119-166-41576589383e9cb6` / `1795962123-143-6571199559d914fe` | 202.404 / 201.055 | 193 / 191 | 129 / 129 | 27 / 27 | 8 / 6 |
| 3 | `4bcfb2ba` / `5346115f` | `1795962127-166-acdb48984d8d4c74` / `1795962132-143-1492e507a33c7059` | 200.190 / 203.119 | 190 / 193 | 127 / 129 | 26 / 28 | 8 / 7 |
| 4 | `a171d059` / `16cd4db4` | `1795962136-166-44ddeeee48bd4d7f` / `1795962140-143-fc15169f24ef8d70` | 204.956 / 203.797 | 195 / 194 | 130 / 131 | 27 / 28 | 8 / 7 |
| 5 | `d7469999` / `8bee8296` | `1795962147-166-6d43d4b82c15d16d` / `1795962151-143-d6ee0cf2a6c900d3` | 202.426 / 196.148 | 193 / 186 | 129 / 124 | 27 / 27 | 8 / 6 |
| 6 | `605fafd7` / `6bb9b886` | `1795962154-166-2abc85d7cf1effb2` / `1795962158-143-37d3c35e380c43ee` | 201.409 / 197.168 | 192 / 187 | 126 / 126 | 27 / 27 | 8 / 6 |
| 7 | `aa7ac281` / `eeb54499` | `1795962162-166-5af6d2d403949ba7` / `1795962165-143-b5e7d9b3eac60157` | 203.901 / 199.084 | 194 / 190 | 130 / 128 | 27 / 27 | 8 / 6 |
| 8 | `51760b32` / `186dcfe1` | `1795962169-166-3164bd4a29254af6` / `1795962173-143-6139294517dbac0d` | 204.106 / 200.897 | 194 / 191 | 129 / 128 | 28 / 27 | 8 / 6 |
| 9 | `fdf3ceab` / `e20c1c24` | `1795962184-166-f1c1bd0ced953f15` / `1795962188-143-7436174ee47297e7` | 201.089 / 200.763 | 191 / 191 | 126 / 129 | 28 / 28 | 8 / 6 |
| 10 | `4b36648f` / `7424f031` | `1795962192-166-971c0456034eb0cd` / `1795962196-143-a46236bbb26016c2` | 201.794 / 197.916 | 192 / 188 | 129 / 127 | 27 / 27 | 8 / 6 |
| 11 | `d3cc97dc` / `6219314a` | `1795962200-166-b288ab6a9145d7b0` / `1795962204-143-5be9de30b4e0b287` | 197.177 / 196.299 | 188 / 187 | 127 / 128 | 26 / 26 | 7 / 6 |
| 12 | `babc7729` / `10ee2500` | `1795962208-166-4608d13c866d6623` / `1795962211-143-61b0bb5ca2b7a425` | 195.964 / 199.795 | 187 / 190 | 125 / 129 | 25 / 27 | 8 / 6 |

All cells passed. Every A cell ran 60 merges and every B cell ran 45.
Both arms ran 55 osmium cat launches and 30 policy projections per cell.
B won nine pairs, with a median paired child-wall saving of 1.254 ms
(0.6%). The per-arm medians were 201.602 ms for A and 200.279 ms for B.
Merge time fell in every pair by 1 to 2 ms at the verifier's reporting
precision. The check time after subtracting the reported cat and cached
getid times also fell in every pair, by a median of 2 ms.

Osmium cat was 6 ms slower in B1 and 5 ms faster in B5, which accounts
for much of those wall swings. Its median paired time was 0.5 ms higher
in B. Whole-child sidecars sampled 188 to 212 KiB of process disk reads
per cell except for B2 at 376 KiB. All sampled host writeback was zero.
The fixed reduction in merge walks and the repeatable savings in their
phase support a small gain on the matched warm workload.

**Kept.** The reuse is scoped to one ordered pair, and every distinct
policy still goes through the strict merge. Each reused result gets a
listing and a verdict for its label. Reuse revalidates watched inputs
and checks for interruption.

`brokkr check` passed the tier1 profile (18,375 tests, seven sweeps,
Brokkr history row `85567`). Indexed Denmark `field-policies` verification
passed with the default companion launcher in
`1795961824-296-773b39a8cf72f088`.

## Ordered sort, shared cat views and selection checks (bygg, working tree on `5973bfc4`)

- Sort uses the verifier's decoding of the input as the expected sequence
  after proving strict kind and ID order and that the plain PBF roundtrip
  preserves the compared fields. Disorder, repeated IDs, `visible=false`
  records and dense regroupings that could overflow an ID delta go through
  osmium multipass sort. Osmium's plain PBF writer omits `visible=false`
  records.
- Cat derives the node, way and relation views from one scan and still uses
  an osmium-written PBF to check the header. Reencode already partitioned
  the kinds in one scan. The change there strengthens the test.
- Getid counts invert results during the comparison pass and derives the
  `-t` expectation from one osmium closure. Check-refs takes the ways-only
  count from the `-r` report when usable and runs the ways-only reference
  otherwise. Inspect-tags counts both scopes in one XML scan. Check-ids
  shares one ID projection per case between plain and `--full`. The stripped
  case reuses the base projection when header features and payload bytes
  match.
- Getparents retains separate requests because the node request depends on
  the selected way and each request has its own add-self semantics.
  Tags-filter retains separate scans because a shared scan would have to
  preserve membership, dependency closure and pruning for each expression.

Denmark `verify all`:

| Check | Cold derivations on `5973bfc4` working tree (bygg, run `1795791061`) | Warm on `5973bfc4` working tree (bygg, run `1795791304`) |
|---|---|---|
| Suite | 3m54s, 25 of 25 PASS | 3m39s, 25 of 25 PASS |
| `cat` | 4.1 s | 0.2 s |
| `inspect-tags` | 4.7 s | 0.2 s |
| `sort` | 6.8 s | 0.2 s |

Warm verdict: neutral. The previous warm run on the `5a8af88b` working tree
(bygg, run `1795788522`) also took 3m39s. The cold path avoids the osmium
multipass sort and kind-filtered cats on this input, and skips the fifth
getid decode. The cold wall-time saving against the old code is unmeasured.

## Shared producers and extract comparison reuse (bygg, `5a8af88b` working trees)

The run-local single-flight memo keys shared pbfhogg producers by executable
digest, canonical argv with input identities, and I/O mode. The harness
replays the read-only artifact, exit status and exact stderr. Buffered and
direct I/O runs have separate keys, and check-ids builds the fixture it
mutates privately. The suite groups check-ids, repack, degrade, apply-changes,
diff and diff --format osc so they can reuse shared prerequisites.

One ordered walk over pbfhogg simple, osmium simple and osmium complete-ways
settles simple relations and collects present members. This removes the
`osmium removeid` and relation-only `osmium cat` runs. Multi-extract reuses its
sequential decodings across the order check and config comparisons.

Denmark `verify all` on bygg, with a warm reference cache and one run per arm.
The previous tree was `5a8af88b` plus the round-six experiments. The new arm
was the working tree on `5a8af88b` with both verifier changes.

| Check | Previous tree on `5a8af88b` (bygg, run `1795782681`) | New tree on `5a8af88b` (bygg, run `1795788522`) |
|---|---|---|
| Suite | 4m06s, 25 of 25 PASS | 3m39s, 25 of 25 PASS |
| `getid-removeid` | 10.2 s | 0.8 s |
| `diff --format osc` | 21.5 s | 11.7 s |
| `extract` | 2.4 s | 2.1 s |
| `sort` | 8.1 s | 0.4 s |

The previous run had an uncached osmium sort. Reference cache reuse accounts
for the sort difference. The suite walls include that cache effect and the
pair does not isolate the effect of either verifier change.

## Frame audit reuse and cold equality scans (bygg, 2026-11-26, `876d9dd7` against `6808a7c1`)

Frame audits are reused per file identity within a run, and a cold
whole-stream equality case decides from the decoding summary, merging
only on mismatch. Denmark, the same pbfhogg binary on both arms; cold
arms pass `--fresh-reference` (verifier cache bypassed, page cache left
alone):

| Check | `876d9dd7` | `6808a7c1` |
|---|---|---|
| `degrade` cold | 1m12s (osmium cat 27.8 s, merge 15.5 s) | 1m11s (merge 12.5 s, summary scan 1.5 s) |
| `repack` cold | 54.8 s (merge 12.4 s) | 48.4 s (summary scan 6.1 s, no merge) |
| `degrade` warm | 41.5 s | 41.6 s |

Repack cold about 12 % faster; degrade's drop and unsort cases still
merge, so its cold wall barely moves. Cold runs are now dominated by
osmium `cat` itself (27.8 s of degrade's 71 s). Warm is unchanged, as
expected: warm runs were already decided from stored summaries.

## Shared expected file and the pooled frame reader (bygg, 2026-11-26, `1361533e` against `da1f1a55`)

Degrade and repack share one expected file per run and reuse input
claims, warm drop cases inflate once, and the frame reader uses one open
file with pooled inflation. Denmark, warm cache, the same pbfhogg binary
on both arms (`brokkr run --commit 1361533e` builds only the verifier):

| Check | `1361533e` | `da1f1a55` |
|---|---|---|
| `degrade` | 56.4 s | 40.4 s, 41.9 s |
| `repack` | 32.5 s | 22.2 s, 22.2 s |

About 27 % and 32 % faster. A full denmark `verify all` on `da1f1a55`
ran 6m24s, 25 of 25 PASS; its step walls put osmium `cat` and the OPL
merge as the largest costs of the slowest checks (cold degrade: osmium
cat 18.4 s, merge 16.3 s of 59.5 s).

Wall time of the real-data cross-validation checks (`brokkr run --with
pbfhogg pbfhogg-verify -- CHECK --dataset denmark`), read from each check's
PASS line: the check wall and its step walls. All cells below are denmark on
plantasjen, one run per cell, interleaved, the tree switched only while no
brokkr command was queued.

## Current baselines

### apply-changes: expected stream projected, never written

A = cb4fd54d, B = the change that stopped writing `expected.opl`, decides
the comparison from the output's stored decoding summary, decodes a cold
order check under the comparison's policy and drops the informational
`osmium fileinfo`. Warm summaries (one B warm-up, 12.9 s, not counted),
order B, A, A, B:

- Check wall B 12.8 / A 25.1 / A 24.7 / B 12.8 s, about -49 % in both pairs.
- B: `opl expected projection` 5.8-5.9 s, `osmium cat` 5.8-5.9 s (2 runs,
  the OSC and osmium's output), no merge. A: `osmium cat` 11.5-11.8 s
  (3 runs, pbfhogg's output decoded too), `opl merge` 5.5-5.7 s, the
  untimed `expected.opl` write in the remainder, `osmium fileinfo` cached
  0.4 s.
- Verdict: pays. A changed or cold output still decodes and merges, against
  a second pass over the pinned osmium decoding.
- B under `--fresh-reference` (no summaries, every reference run made, one
  cell, not paired): PASS 42.6 s, `osmium cat` 12.0 s (3 runs: the order
  check's decode of pbfhogg's output under the comparison's policy is the
  one the merge reuses), `opl merge` 12.5 s, `opl expected projection`
  5.9 s, `opl order scan` 2.9 s, `osmium apply-changes` 7.1 s. The merge
  reads the projection through a reader that re-splits its records, which
  likely accounts for the merge being slower than A's file merge; the cold
  path was not A/B-measured.

### diff --format osc: both derives in one launch group

A = cefb81c6, B = cefb81c6 plus the change that strips both inputs as one
group, then runs the indexed and unindexed `diff --format osc` together,
holding the strips' and the unindexed derive's outcome to the parity
verdict, and drops the informational `osmium fileinfo`. Warm summaries
(one B warm-up, 17.6 s, not counted), order B, A, A, B:

- Check wall B 17.5 / A 18.3 / A 18.3 / B 17.3 s, -4.4 and -5.5 %.
- `pbfhogg diff` (2 runs) 15.3-15.5 s against 16.2-16.3 s: the unindexed
  derive is most of it, so the overlap hides only the indexed derive's
  second or two. The earlier estimate of "up to about 8 s" assumed the
  two derives took about equal time; they do not.
- A first shape, grouping the strips with the indexed derive and the
  unindexed derive with pbfhogg's roundtrip apply (under 1 s), measured
  B 18.2 / A 19.4 / A 18.3 s against the same A: within noise, not landed.
- Verdict: pays, modestly.

### degrade: drop and unsort cases decided from predicted streams

A = bdf10df4, B = bdf10df4 plus the change that holds a warm drop or
unsort output's stored summary to a predicted stream (the expected file
with the documented swap, or less the records the output's blobs do not
hold), on plantasjen, denmark, warm summaries, order B, A, B (B measured
uncommitted):

- Check wall B 1m17s / A 1m55s / B 1m13s, about -35 %.
- A: `opl merge` 33.0 s (4 runs), `osmium cat` 29.9 s (5 runs). B: no
  merge, `osmium cat` 6.3 / 5.8 s (the input only). `pbfhogg degrade`
  19.7-22.2 s on both arms is now most of the check.
- `verify repack` on B (its cases take the unchanged prediction): 46.8 s,
  in line with the 43-45 s recorded when its summaries landed.
- Verdict: pays. A cold run still decodes and merges every case.

### renumber: paired walk decided from canonical readings

A = 8cf241db, B = 8cf241db plus the change that stores each output's
canonical reading after a passing walk and decides a later run from two
of them, on plantasjen, denmark, warm plain summaries, B measured
uncommitted:

- Where the time went before: with the attribution closure replaced by
  a no-op, A's `opl merge` was 10.3 s against 8.7 s with it, so the
  record-by-record proof costs nothing measurable; the merge is the pair
  loop over two OPL decodings of about 59 million records each.
- Cold readings (removed before each B cell), order B, A, A, B: check
  wall 27.0 / 22.0 / 22.4 / 27.0 s; `opl merge` 18.5 / 13.6 / 13.8 /
  18.4 s. On that implementation building both readings costs about 4.8 s
  whenever a reading is missing, including after an output's bytes change.
- Warm readings: B 1.5 / 1.7 s, against A's 22.0-22.4 s: no decode, no
  merge; `pbfhogg renumber` (1.2-1.3 s) is the check. pbfhogg's denmark
  output is byte-stable across runs, so its keys repeat.
- The stored readings counted 441 node, 32943 way and 706 relation
  orphans, the walk's own figures.
- Verdict: pays.

### add-locations-to-ways: reference order read under the comparison's policy

A = 6ced6dd4, B = 6ced6dd4 plus the change that decodes the reference
for its order verdict under the policy its comparison reads (inline
coordinates when the reference declares them), on bygg, denmark, B
measured uncommitted, one cell per arm:

- Stored summaries removed before each cell, ordinary run: A 9.3 s
  (`osmium cat` 2.4 s, 3 runs; `opl merge` 1.1 s), B 8.4 s (`osmium cat`
  2.2 s, 2 runs; no merge: the reference summary the order scan publishes
  lets each engine comparison decide from one scanned side).
- `--fresh-reference` (summaries off): 20.4 s on both arms. One decode
  fewer, but the sparse decode no longer shares a launch group with the
  reference's, so the wall does not move.
- Warm summaries: 5.0-5.1 s on both, no decode.
- Verdict: pays on the cold-summary path; neutral elsewhere. Engine
  parity by transitivity was not built: with summaries live the parity
  is already decided from the engines' summaries.

### geocode: one launch group for both builds, borrowed model parse

A = 6ced6dd4 with step labels added, B = A plus the build group and the
borrowed-line OPL parse, on bygg, denmark, warm reference cache, B
measured uncommitted:

- A 5.2 s: `geocode model` 2.7 s (parse and finish of a 1.24 GB OPL),
  `pbfhogg build-geocode-index` 1.6 s (2 runs), `geocode-query` 0.29 s,
  `admin model` 0.27 s, `query draw` 0.086 s, `admin judge` 0.086 s
  (both bands).
- B 4.3-4.4 s: `geocode model` 2.4 s (2.1 s parse and 0.33 s
  interpolation resolve, timed apart in one cell), builds 1.0 s; the rest
  unchanged; the same 1727 queries.
- Cold reference (`--fresh-reference`, A): 11.3 s, adding `osmium
  tags-filter` 4.6 s and `osmium add-locations-to-ways` 1.1 s.
- Verdict: pays. The witness loop and admin polygon scan cost under a
  tenth of a second each and were left alone.

## History

### Launch groups (2026-11-21)

Concurrent child launches, built in two steps.

Step 1, barrier-settled launch groups and concurrent OPL decodes in one
comparison (16e70d27). A = 4f484d00, B = 16e70d27:

- `sort`, order BA, AB, BA: B 13.1 / A 18.1, A 18.1 / B 13.0,
  B 13.0 / A 17.9 s, -27 to -28 % in every pair. `osmium cat` (2 runs)
  7.0-7.1 s against 11.7-11.9 s; `opl merge`, `pbfhogg sort` and the cached
  `osmium sort` unchanged.
- `cat-dedupe`, order A, B, A, B: totals 2m55 / 2m50 / 2m50 / 2m44, with
  `osmium cat` (11 runs) 45.1-45.4 s against 40.7-40.8 s. Its one two-miss
  comparison is a small share of its decodes, so this is a mixed workload,
  not evidence either way; the third cell's arm was inferred, not proven.

Step 2, pbfhogg runs as launch groups (cb4fd54d), at most
`tunables::PBFHOGG_GROUP` members. A = e6207da8, B = cb4fd54d uncommitted,
warm summaries, order B, A, A, B:

- `diff`: B 32.9 / A 47.5 / A 47.5 / B 32.8 s, about -31 %. `pbfhogg diff`
  (4 runs) 19.1 s against 33.4-33.5 s.
- `cat --dedupe`: B 41.3 / A 1m21 / A 1m21 / B 41.5 s, about -49 %.
  `pbfhogg cat` (6 runs) 23.5 s against 1m3s.

Refused, no saving to win:

- Grouping cached reference runs: each cached run takes under 0.6 s
  (denmark `verify all` at 0e07dcd6), so overlapping them saves nothing
  measurable.
- A per-launch subreaper shim, so that one launch's result can be consumed
  while an unrelated sibling still runs: only geocode's chains need that,
  and its whole check is short (the denmark cells under Current baselines,
  "geocode: one launch group for both builds", run 4.3-5.2 s warm and
  11.3 s with a cold reference).
- pbfhogg groups in getparents, check-ids, extract, tags-filter,
  inspect-tags and check-refs: each run takes a second or two at most.
