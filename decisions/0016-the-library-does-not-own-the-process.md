# ADR-0016: The library does not own the process

Date: 2026-10-21 (revised 2026-11-01)
Status: Accepted

## Decision

Leave process state and shared-host policy to the caller so concurrent runs
can coexist. The caller controls signals (including handler installation),
allocator settings, descriptor limits,
input page-cache eviction, the global Rayon pool, framing panic handling,
environment access, warnings and stderr. Each invocation gets an explicit
`Host` for resources, diagnostics, execution, page-cache policy and process
actions. The library consults it at the point in the run that needs the
answer, and the CLI's `Host` carries the CLI's own policy: raise the
descriptor limit, evict consumed input pages, print to stderr. Allocator
settings have no hook: a caller that wants them sets them at process start.

`Host` has no default, so a caller chooses its process actions and resources
explicitly. Its fields stay public and exhaustive even though adding a field
before 1.0 breaks struct literals. Fixed pool sizes and byte budgets remain
constants. The caller chooses scratch placement and the library manages
eviction of scratch pages.

## Alternatives considered

- **Grant flags.** These would leave policy decisions inside the library.
- **Apply CLI policy before the call.** Only the library knows which path
  the input header will select.
- **Use a global logging facade.** It cannot isolate concurrent runs.
- **Catch framing panics with `catch_unwind`.** This would take panic
  handling away from the pool owner.
- **Count each scratch allocation.** A token per operation avoids that work.
- **Request allocator changes through hooks.** glibc settings apply to the
  whole process and the arena limit latches, so no point the library could
  name is better than process start. The library had such a hook, and the
  two-arena cap the CLI applied through it slowed allocation-heavy commands
  without bounding memory, so both were removed
  ([memory.md](../reference/performance/memory.md), "The CLI no longer caps
  malloc arenas").
