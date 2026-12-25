#!/usr/bin/env python3
"""Fail if hotpath could start a process at run time in a locked workspace build.

The CLI promises it starts no helper process (docs/cli/commands.md, "Names
pbfhogg leaves behind"); brokkr's lease cleanup relies on it. The hotpath
crate starts one under each of its features in FORBIDDEN. No pbfhogg feature
names them, but a dependency added later could enable one through feature
unification, which no manifest text shows.

So this reads the resolved graph: `cargo metadata --all-features --locked`.
Features only ever add, so a feature absent with every workspace feature on is
absent from every workspace feature combination, including the
`hotpath` / `hotpath-alloc` builds brokkr makes for `--hotpath` / `--alloc`.
No `--filter-platform`, so every target and dev-dependency counts. The
profiling features themselves must be on in that graph, or it is not the one
to judge.

FORBIDDEN is only as good as the source it was read from: a later release
could start a process elsewhere, or move one of these behind another feature.
So the graph must hold exactly the release named in AUDITED, from crates.io.
On a bump, search the new release's three crates for anything that starts a
process (`Command`, `spawn`, `fork`, `exec`), check which feature gates
each site, update FORBIDDEN, then AUDITED.

This certifies the resolution in Cargo.lock, with Cargo's source configuration
trusted. A fresh resolution of a published crate can pick a later compatible
hotpath, and a build that enables hotpath features of its own is its own.

Prints the sentinel last, and only when every assertion held; brokkr's
script_check ignores the exit code.
"""
import json
import subprocess
import sys

SENTINEL = "hotpath starts no process"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
AUDITED = "0.34.0"
HOTPATH_CRATES = ("hotpath", "hotpath-macros", "hotpath-drain")
FORBIDDEN = {
    "hotpath-cpu": "a detached hotpath-samply (src/lib_on/functions/cpu/autospawn.rs)",
    "hotpath-cloud": "git (src/lib_on/git_info.rs)",
}
PROFILING = ("hotpath", "hotpath-alloc")


def fail(msg):
    print(f"check_hotpath_processes: {msg}")
    sys.exit(1)


def judge(package, features):
    """What is wrong with one resolved hotpath crate."""
    name, version, source = (package.get(k) for k in ("name", "version", "source"))
    if version != AUDITED or source != REGISTRY:
        yield (
            f"{name} {version} from {source}: only {AUDITED} from crates.io is audited; "
            "see the bump steps in this script's documentation"
        )
    if not isinstance(features, list):
        yield f"{name}: resolved node has no feature list"
        return
    # hotpath-macros has a hotpath-cpu feature of its own, which starts nothing.
    if name == "hotpath":
        for feature, starts in FORBIDDEN.items():
            if feature in features:
                yield (
                    f"{name} {version}: {feature} is enabled; it starts {starts} and "
                    "the CLI promises it starts no process"
                )
        for feature in PROFILING:
            if feature not in features:
                yield f"{name} {version}: {feature} is off with every workspace feature on"


def main():
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--all-features", "--locked"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        fail("audit could not run: cargo metadata failed\n" + proc.stderr)
    try:
        meta = json.loads(proc.stdout)
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    except (ValueError, KeyError, TypeError) as e:
        fail(f"audit could not run: unexpected cargo metadata shape: {e!r}")

    problems = []
    for name in HOTPATH_CRATES:
        ids = [pid for pid, p in packages.items() if p.get("name") == name and pid in nodes]
        if not ids:
            problems.append(f"{name}: not in the resolved graph")
        for pid in ids:
            problems.extend(judge(packages[pid], nodes[pid].get("features")))
    if problems:
        fail("\n".join(problems))
    print(SENTINEL)


if __name__ == "__main__":
    main()
