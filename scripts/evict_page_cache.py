#!/usr/bin/env python3
"""Drop the named files from the page cache with file-scoped
POSIX_FADV_DONTNEED, for cold bench cells. Check residency afterwards
with `fincore`."""

import os
import sys


def main():
    for path in sys.argv[1:]:
        fd = os.open(path, os.O_RDONLY)
        try:
            os.fsync(fd)
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        finally:
            os.close(fd)
        print(f"{path}: evicted")


if __name__ == "__main__":
    main()
