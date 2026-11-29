#!/usr/bin/env python3
"""Emit canonical OPL for the scattered-ID ALTW pass 0 fixture."""

import sys


IDS_PER_CHUNK = 1 << 25
IDS_PER_PAGE = 1 << 19
NODES_PER_PAGE = 80
TOUCHED_PAGES_PER_CHUNK = 16
POSITIONS = NODES_PER_PAGE * TOUCHED_PAGES_PER_CHUNK
SPILL_CHUNKS_PER_SIGN = 32
WAYS = 16_384
REFS_PER_WAY = 1_024


def node_ids(chunk):
    return [
        chunk * IDS_PER_CHUNK + (i // NODES_PER_PAGE) * 4 * IDS_PER_PAGE
        + (i % NODES_PER_PAGE) * 4093 + 1
        for i in range(POSITIONS)
    ]


def main():
    spill_chunks = range(128, 128 + 4 * SPILL_CHUNKS_PER_SIGN, 4)
    negative = [[-key - 1 for key in node_ids(chunk)] for chunk in spill_chunks]
    covered = node_ids(0)
    high = [node_ids(chunk) for chunk in spill_chunks]
    write = sys.stdout.write
    for chunk_index, ids in enumerate([*negative, covered, *high]):
        for position, node in enumerate(ids):
            write(f"n{node} x12.{position:07d} y55.{chunk_index:07d}\n")

    spill = [*negative, *high]
    for way in range(WAYS):
        refs = []
        for slot in range(REFS_PER_WAY):
            if slot % 4 == 0:
                node = covered[(way * 17 + slot * 73) % POSITIONS]
            else:
                ordinal = way * (REFS_PER_WAY * 3 // 4) + slot - slot // 4 - 1
                cycle, chunk_index = divmod(ordinal, len(spill))
                node = spill[chunk_index][(cycle * 73 + chunk_index * 11) % POSITIONS]
            refs.append(f"n{node}")
        write(f"w{way + 1} N{','.join(refs)}\n")


if __name__ == "__main__":
    main()
