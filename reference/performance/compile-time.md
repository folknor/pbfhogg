# Downstream compilation

## Procedure (b45fc944a3cf, 2026-12-22)

Base commit `aff74a9f`, Intel Core i5-12500H, 16 logical CPUs on AC,
Rust 1.99.0. Standalone edition 2024 applications with an empty
`[workspace]` and one path dependency on `crates/lib`. Every measurement
ran alone. A monotonic timer covered an offline Cargo release build with
16 jobs and timings enabled. Brokkr was unavailable. Unless specified,
each build used an empty target directory, optimization level 3, thin LTO
and one codegen unit. Dependencies were already downloaded. Times are
seconds. Library duration and its frontend and codegen sections come from
Cargo's timing report. The app includes final linking. Cargo can overlap
work, so the columns need not sum to elapsed time.

The first consumer calls `cat::cat` on a single input with default options
and no filtering. The second uses `ElementReader::into_blocks_pipelined`,
`BlockBuilder` and a synchronous `PbfWriter` to rewrite the fixture's nodes,
ways and relations without metadata. Each executable ran on the doc fixture
outside the timer. These are build measurements only.

The variants were measured as the commits of pull request 5, before they
were rebased onto main, so the hashes below other than `aff74a9f` are the
pull request's. Those commits gave `cat` a feature of its own, which was
folded into `commands` before any release. The rows and figures that name
`cat` alone record that intermediate layout, which can no longer be built:
a consumer that calls `cat` now enables `commands`. The core reader/writer
rows, without any feature, still describe a configuration that exists.

### Baseline and compiler options

Each row changes one setting unless specified. The two rebuilds reused
the default target after touching only the indicated source file. The
release check produces no executable. Single runs screen for large effects.

| Configuration | Wall | Library | Frontend | Codegen | App |
|---|---:|---:|---:|---:|---:|
| Default | 123.05 | 107.12 | 11.94 | 95.18 | 7.03 |
| App rebuild | 7.42 | - | - | - | 7.38 |
| Library rebuild | 115.20 | 108.08 | 12.37 | 95.71 | 7.08 |
| No default features | 80.68 | 66.03 | 8.66 | 57.37 | 6.70 |
| Release check | 15.32 | 6.94 | 6.89 | 0.05 | 0.03 |
| 16 codegen units | 33.06 | 21.21 | 12.39 | 8.82 | 3.05 |
| Optimization 0 | 18.27 | 12.74 | 8.82 | 3.92 | 2.26 |
| Optimization 2 | 122.49 | 107.00 | 12.21 | 94.79 | 7.67 |
| Library only, 16 units and optimization 2 | 31.77 | 20.69 | 11.93 | 8.76 | 2.76 |
| LTO off | 148.96 | 140.00 | 12.07 | 127.93 | 0.22 |
| Library only, 16 units | 32.05 | 20.33 | 12.01 | 8.32 | 2.87 |

The consumer can set `codegen-units = 16` under
`[profile.release.package.pbfhogg]` without changing the optimization
level. This was the largest profile improvement. Disabling LTO moved
work to the library and made this build slower. Recheck runtime and
binary size before adopting a profile change.

### Compiler profile

A separate instrumented build on the same base used the installed Rust
1.99 compiler with unstable diagnostics enabled for pbfhogg alone.
`-Ztime-passes -Zself-profile -Zllvm-time-trace -Zdump-mono-stats`
cost 138.98 s wall, including 7.26 s writing the LLVM trace. LLVM passes
took 99.31 s. Inlining took 16.48 s, instruction combining 13.10 s and
global value numbering 7.28 s. Pass timings can nest. The compiler
reported 249 instantiations of `Scope::spawn_registered`, 201 of
`std::thread::scope` and 43 of `validate_groups`.

Using the toolchain's LLVM library to walk the optimized bitcode in
the rlib gave 2,007,027 instructions in 10,794 functions by default.
Without defaults there were still 1,332,539 instructions in 7,389
functions, including 924,972 instructions in functions whose demangled
name mentioned `::commands::`. These counts include generic arguments.
They guide experiments and do not assign compiler time to modules.

### Command selection

Base `aff74a9f` versus the change gating commands other than `cat` on
`commands`. Both consumers called the same `cat` API with default features
disabled. The first baseline came from the profile sweep above. The
next three builds ran in variant, variant, baseline order.

| Build | Wall | Library | Frontend | Codegen | App |
|---|---:|---:|---:|---:|---:|
| Base | 80.68 | 66.03 | 8.66 | 57.37 | 6.70 |
| Variant | 31.46 | 18.23 | 4.07 | 14.16 | 5.03 |
| Variant | 31.15 | 18.19 | 4.06 | 14.13 | 4.93 |
| Base | 80.18 | 65.50 | 8.56 | 56.94 | 6.55 |

Keep the feature boundary. Median elapsed time fell from 80.43 s to
31.31 s (61.1%), mostly in code generation. All four outputs matched
byte for byte.

The variant emitted 394,395 instructions in 2,769 functions. In the
default build's LLVM function pass traces, names mentioning commands
accounted for 54.07 s and names mentioning the library thread wrappers
for 17.62 s. These sets overlap and include code inlined from callers
and callees. Despite 43 instantiations, functions still named
`validate_groups` accounted for just 0.29 s. Leave that element loop alone.

### OSC parsing

The low-level PBF consumer on `25650c27` with defaults disabled, then
the same consumer with the OSC feature boundary and defaults disabled.

| Build | Wall | Library | Frontend | Codegen | App |
|---|---:|---:|---:|---:|---:|
| Base | 30.14 | 18.24 | 4.09 | 14.15 | 4.07 |
| Variant | 28.52 | 16.79 | 3.79 | 13.00 | 4.14 |
| Variant | 28.82 | 16.71 | 3.74 | 12.97 | 4.05 |
| Base | 31.07 | 18.72 | 4.07 | 14.65 | 4.11 |

Keep OSC optional. Median wall fell from 30.61 s to 28.67 s (6.3%),
with 359,313 LLVM instructions in 2,438 functions. Both pairs improved.

### Cat and core PBF I/O

The low-level consumer compared `c99e2e2a` with the change making
`cat` optional. The first control is the second OSC variant build above.
The last three rows are separate probes with different consumers.

| Build | Wall | Library | Frontend | Codegen | App |
|---|---:|---:|---:|---:|---:|
| Base | 28.82 | 16.71 | 3.74 | 12.97 | 4.05 |
| Core | 19.66 | 8.30 | 2.82 | 5.48 | 3.78 |
| Core | 19.61 | 8.33 | 2.84 | 5.49 | 3.78 |
| Base | 28.83 | 16.79 | 3.76 | 13.03 | 4.05 |
| Reader surface only | 17.82 | 8.14 | 2.82 | 5.32 | 1.80 |
| Writer surface only | 18.25 | 8.17 | 2.80 | 5.37 | 2.05 |
| Original copy app with only cat | 29.38 | 16.85 | 3.79 | 13.06 | 4.91 |

Keep the command layer out of the core build. That build took 19.64 s versus 28.83 s
(31.9% less). Its output matched the other low-level consumers.
The reader and writer prototypes made the other surface private,
retaining shared internals. Reading used `ElementReader::for_each`.
Writing emitted one tagged node. The library itself saved under 0.2 s
in each case. The applications did less work, so their smaller link
times do not justify splitting the public I/O features.

The core emitted 170,818 LLVM instructions in 1,462 functions. No
demangled function name in its optimized bitcode mentioned the command
module. Compared with 359,313 instructions before this step, removing
the merge machinery more than halved the remaining instruction count.

### Worker startup and scope cleanup

Base `7785aa1d`, default features, original copy application. The
variant uses a single implementation of scoped worker startup and a
single implementation of the scope's join and panic paths. The caller
still provides a typed closure and receives its typed result.

| Build | Wall | Library | Frontend | Codegen | App |
|---|---:|---:|---:|---:|---:|
| Base | 125.37 | 109.48 | 12.49 | 96.99 | 7.12 |
| Variant | 101.38 | 85.12 | 11.93 | 73.19 | 7.23 |
| Variant | 99.16 | 83.24 | 11.80 | 71.44 | 7.19 |
| Base | 122.07 | 106.21 | 11.88 | 94.33 | 6.97 |

Keep this boundary. Median elapsed time fell from 123.72 s to 100.27 s
(19.0%). LLVM instructions fell from 2,007,027 to 1,874,350. The task
box costs one allocation per worker. The scope callback borrows the
opening thread's stack. Neither dispatch happens per element.

A runtime smoke test copied one header and 10,000 repetitions of the
doc fixture's data frames, 3,230,098 bytes total, with the first binary
from each arm. In order, elapsed milliseconds were base 47.3, variant
46.6, variant 44.2, base 49.3, base 56.2, variant 46.9, variant 43.7,
base 43.3. All eight outputs were identical. These short runs check
for obvious overhead on this copy workload only.

After the rebase, `7e0e8d6e` (the change) against its parent `7785aa1d`, on
bygg, 2026-12-25, script benches in `--rounds`. Medians in milliseconds:

| Bench | Rounds | Base | Variant | First cells, base and variant |
|---|---:|---:|---:|---|
| `library-scenario` decode-pipelined, greater-london | 6 | 222.8 | 220.9 | `d09831ff`, `4f066a4a` |
| `copy-pbf --clean yes --compression none`, greater-london | 6 | 148.2 | 142.2 | `b8293510`, `f660212d` |
| `apply-diff --osc 4705`, denmark | 6 | 218.8 | 240.0 | `e25a38ce`, `919af40f` |
| the same | 20 | 236.1 | 230.2 | `c593d4a4`, `d22bc36d` |
| the same | 4 | 257.1 | 273.9 | `aa061914`, `5cc3df6c` |

Reading and copying showed no slowdown. `apply-diff` was inconclusive: over 20
rounds the variant had the lower median and each arm was faster in ten, while the
two short invocations favoured the base. All three had very slow first cells, in
both arms. There is no consistent sign of a slowdown that would call for looking at
the thread change again.

The same change as it landed, `752ab565` against `6dedd05c`, `apply-diff`
germany `--osc 4705`, bygg, 10 rounds, 2026-12-26, invocation
`6daacfa3d09a4238ab7ceb8902941fe4`: inconclusive too. From round 6 on the drive
slowed both arms from about 2.7 s to between 4.8 and 10.3 s. In the five clean
rounds before that the walls lie between 2.6 and 3.0 s on both arms and the
change is faster in 3 of 5. No sign of a slowdown beyond noise, and not worth
another run: the command is bound by the drive here.

### Workspace prototypes

These local prototypes used `7785aa1d` before the worker change, with
default features, one codegen unit **per crate** and the original copy
consumer. The repository already has a workspace. Here the library itself
became a facade over a shared engine plus either one or six command
packages. The engine retained `cat`, `diff`, geocoding and common support.
The six groups divided the commands as follows.

- altw, extract, export
- apply-changes, digest
- getid, getparents, check
- merge-changes, tags-filter, tags-count
- sort, repack, renumber
- inspect, degrade, time-filter

The coarse prototype put all six groups in one package. The prototypes
widened internal visibility, exported internal macros and relaxed
non-exhaustive matching in the private workspace. They screen for
potential savings and are unsuitable for publishing as-is. The output
matched the single-package build in every run.

| Implementation | Clean | Library source touched | App touched |
|---|---:|---:|---:|
| Single package, original baseline `aff74a9f` | 123.05 | 115.20 | 7.42 |
| Engine and one command package | 87.20 | 72.71 | 5.52 |
| Engine and six command packages | 49.86 | 10.67 | 5.56 |

One run per cell. The single-package rebuild touched the library root.
The splits touched only `renumber`, so the engine was reusable and the
six-way split recompiled only the sort, repack and renumber group, the
facade and the app. A change to the shared engine can invalidate all
groups. On a clean build the six command packages started at 14.01 s,
before the engine finished at 43.62 s. The slowest group finished at
44.27 s. The single command package alone took 67.85 s.

Keep a single published library. Splitting would require another two
or seven versioned packages with the facade retained. The consumer's
16-unit package override built faster here and requires no new package.

### Private command helpers in the core build

Compare `7e0e8d6e` with the change gating the ID sets, ID projections,
dense column decoding, region grid and direct memmap2 dependency. Same
low-level reader/writer and no default features. The last four rows are
individual probes, outside the two comparison pairs.

| Build | Wall | Library | Frontend | Codegen | App |
|---|---:|---:|---:|---:|---:|
| Base | 19.33 | 7.91 | 2.75 | 5.16 | 3.63 |
| Variant | 18.45 | 7.38 | 2.56 | 4.82 | 3.56 |
| Variant | 18.50 | 7.37 | 2.56 | 4.81 | 3.52 |
| Base | 19.30 | 7.86 | 2.73 | 5.13 | 3.54 |
| Base without inline hints | 19.15 | 7.87 | 2.74 | 5.13 | 3.53 |
| Variant, 16 units for pbfhogg | 14.36 | 3.15 | 2.56 | 0.59 | 3.24 |
| Base, cat only, original app | 26.68 | 14.48 | 3.61 | 10.87 | 4.89 |
| Base, default features, original app, 16 units for pbfhogg | 29.26 | 18.02 | 11.30 | 6.72 | 2.56 |

Keep the narrower helper boundary. Median wall fell from 19.32 s to
18.48 s (4.4%) and library duration from 7.89 s to 7.38 s. Replacing
all explicit inline and inline(always) attributes with the compiler
defaults gave essentially the same library duration, so keep the hints.
The 16-unit override cut codegen further. At 3.15 s for the library,
the 2.56 s frontend alone exceeds a one-second target. Dependencies,
including the native zstd build, used another 7.96 s before the library
started, and the final application needed 3.24 s.

The helper change reduced optimized LLVM instructions from 169,928 to
160,841. To compare the same consumers end to end on b45fc944a3cf:

- The original `aff74a9f` low-level application with defaults disabled
  built in 77.49 s (library 63.90 s, frontend 8.20 s, codegen 55.70 s,
  app 5.72 s). The final minimal median of 18.48 s saves 76.2%.
- The original `cat` application on the final source with just `cat`
  enabled built in 27.02 s (library 14.12 s, frontend 3.47 s, codegen
  10.65 s, app 4.93 s). Compare 80.43 s without default features or
  123.05 s with defaults on `aff74a9f`. The two additional end-to-end
  checks are single builds. Both outputs matched their own baseline
  byte for byte.
