#!/usr/bin/env python3
"""Read the named files whole through buffered I/O, so their pages are
resident, for warm bench cells (the counterpart of evict_page_cache.py).
Check residency afterwards with `fincore`."""

import os
import sys

CHUNK = 8 << 20


def main():
    for path in sys.argv[1:]:
        total = 0
        with open(path, "rb", buffering=0) as f:
            while True:
                chunk = f.read(CHUNK)
                if not chunk:
                    break
                total += len(chunk)
        print(f"{path}: read {total} bytes, size {os.path.getsize(path)}")


if __name__ == "__main__":
    main()
