# Read, write and infrastructure defects

```
1. An entry is removed entirely when completely resolved. No historical record
   stays here.
2. Stable IDs never change and are never reused; removal leaves a gap.
3. An entry adjudicated against, verified incorrect, or whose outcome is that no
   action is taken owes comments at the code sites it names - and, where the
   claim touches a documented contract, the relevant `reference/` or `docs/`
   page - before the entry is removed, so the finding is not hunted again.
4. Once all findings are resolved, the file gets deleted.
5. Finding IDs are never written into the code or other documents. They are
   stable only until this document is drained; the next hunt writes new ones,
   and they are never deduplicated through git history. Carry the context
   inline instead.
```

Defects from the 2026-11-17 defect hunt in the PBF read path, the write path,
direct and io_uring I/O, and the library's concurrency, filesystem and output
infrastructure. Every finding was made by one codex hunter per scope reading
source at `63d4ec1d`. None was built, run or reproduced. "Reported by" names
the scope or scopes, and the bracketed priority is the hunter's own label.
Findings that match an existing mechanism were added to `notes/bugs.md`
instead of being filed here. Entries are in no order of importance.

## FMT-036 - check --locations keeps its group-position list past the line

Reported by: spar on the parse-scratch retention fix (lateral).

`commands/check/locations/scan.rs` `block_top` fills the worker's
`Groups` (`Vec<(usize, usize)>`, `KeyWorker.groups` in `mod.rs`) with one
entry per primitive group, empty groups included, and nothing releases it.
A legal block near 32 MiB of mostly empty groups (two wire bytes each)
grows it to about 256 MiB on a 64-bit host, pinned on that worker for the
run. The parse tables beside it now follow the retention rule through
`ParseScratch`; this list does not. The scan is `check --locations`'s hot
path, where a stricter line already cost wall once, so a fix wants the
release at the scan boundary and a planet cell. Not measured.


## FMT-048 - A parallel planet read of the 8k snapshot was killed, never investigated

Reported by: the CMD-091 scout (2026-12-08), lateral; not rerun.

reference/blob-density.md ("New encoding-sensitive finding: `read`
parallel variant OOM") records that a 2026-07 `brokkr read --dataset planet
--snapshot 8k` run had its parallel variant killed by a signal while the
other variants completed, survived on primary planet, and is
"Uninvestigated", with per-blob memory at 28.6 times the blob count
suspected. No findings entry or ticket carried it. The legacy `brokkr read`
command is gone and the read path has been rewritten since, so the first
step is a current parallel read cell on the 8k snapshot (a timing control
whose sorted claim is false, which a plain read does not depend on); then
either attribute the peak or retire the paragraph.

## FMT-053 - Reference span projections retain outlier capacity

Reported by: check ID projection scratch implementer (lateral).

The reusable way and relation span vectors in
`crates/lib/src/commands/check/refs.rs` and
`crates/lib/src/commands/check/pair.rs` can retain oversized capacity for
the rest of a scan. Their projections clear the lists for reuse but do
not apply the byte-based scratch retention limit. Scope the lists through
the last ID or reference replay of each blob, then apply the existing
retention rule on success and error. This applies to the standalone
indexed reference phases and the combined indexed and unindexed workers.
Found by reading, not measured.
