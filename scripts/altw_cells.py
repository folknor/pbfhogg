"""Tabulate altw external phase durations and worker counters for brokkr cells.

Usage: python3 scripts/altw_cells.py UUID [UUID ...]

Times are in seconds. A leading ~ marks a historical total that truncated
each sample to milliseconds before adding it.
"""
import json
import subprocess
import sys

PHASES = ["EXTJOIN_S1_PASS_A", "EXTJOIN_STAGE2", "EXTJOIN_STREAMING"]
COUNTERS = [
    "s1a_scan_way_refs_ns",
    "s1a_id_shard_write_ms",
    "s2_node_extract_ns",
    "s2_node_walk_ns",
    "s2_node_pread_ns",
    "s3_read_ns",
    "s4_nonway_assemble_ns",
    "s4_way_reframe_ns",
    "s4_coord_payload_pread_ns",
    "s4_decompress_ns",
    "s4_pread_ns",
]


def sidecar(uuid, *args):
    out = subprocess.run(
        ["brokkr", "sidecar", uuid, *args], capture_output=True, text=True, check=True
    ).stdout
    return [json.loads(line) for line in out.splitlines() if line.startswith("{")]


def main():
    rows = []
    for uuid in sys.argv[1:]:
        durations = {
            r["name"]: r["duration_ms"]
            for r in sidecar(uuid, "--durations")
            if r.get("type") == "phase" and r["name"] in PHASES
        }
        counters = {r["name"]: r["value"] for r in sidecar(uuid, "--counters")}
        # Every segment, repeated names (the WAIT_* pairs) included: keying
        # them by name dropped all but the last of each.
        write_kb = sum(
            r.get("disk_write_kb", 0) or 0
            for r in sidecar(uuid)
            if r.get("type") == "phase"
        )
        rows.append((uuid, durations, counters, write_kb))
    header = ["cell"] + PHASES + [c[:-3] + "_s" for c in COUNTERS] + ["disk_write_GB"]
    print("\t".join(header))
    for uuid, durations, counters, write_kb in rows:
        line = [uuid]
        line += [f"{durations.get(p, 0) / 1000:.1f}" for p in PHASES]
        for c in COUNTERS:
            legacy = c[:-3] + "_ms"
            if c in counters:
                scale = 1e9 if c.endswith("_ns") else 1e3
                line.append(f"{counters[c] / scale:.1f}")
            elif legacy in counters:
                line.append(f"~{counters[legacy] / 1e3:.1f}")
            else:
                line.append("-")
        line.append(f"{write_kb / 1e6:.1f}")
        print("\t".join(line))


main()
