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


## FMT-042 - Other ID projection workers retain outlier lists

Reported by: ID-file scratch retention implementer (lateral).

The reusable `IdScratch` in `commands/check/verify_ids.rs`,
`commands/check/refs.rs`, `commands/check/pair.rs`, and
`geocode_index/builder/pass1_5.rs` clears its runs and copied IDs on the
next projection without releasing oversized capacity. Use the scratch
lending scope around projection and replay. The cursor in
`osc/merge_join.rs` also reuses `IdScratch` but keeps the projection for
later replay, so its release belongs at the end of that blob's use.
Found by reading, not measured.
