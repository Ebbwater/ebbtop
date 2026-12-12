#!/usr/bin/env python3
"""A controlled block-layer writer with a stable pid (issue #106 evidence).

Writes 1 MiB blocks with O_DIRECT in a loop so the bytes land on the block
layer as the process submits them (no dirty-page delay), which is what
/proc/<pid>/io `write_bytes` counts. Throttled to roughly --mbps MiB/s so the
measurement adds a controlled load to a busy host instead of saturating it.
Runs until killed or until the duration elapses. Prints one line when it starts
so the caller knows the pid; never prints anything else.
"""
import mmap
import os
import sys
import time


def main():
    path = sys.argv[1]
    duration = float(sys.argv[2]) if len(sys.argv) > 2 else 90.0
    mbps = float(sys.argv[3]) if len(sys.argv) > 3 else 20.0
    blk = 1 << 20
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_DIRECT | os.O_TRUNC, 0o600)
        buf = mmap.mmap(-1, blk)
        buf[:] = b"\0" * blk
        direct = True
    except OSError:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        buf = b"\0" * blk
        direct = False
    print(f"writer pid={os.getpid()} direct={direct}", flush=True)
    nap = 1.0 / mbps if mbps > 0 else 0.0
    end = time.monotonic() + duration
    n = 0
    while time.monotonic() < end:
        t0 = time.monotonic()
        try:
            os.write(fd, buf)
        except OSError:
            time.sleep(0.001)
        n += 1
        if n % 32 == 0:
            os.lseek(fd, 0, os.SEEK_SET)
        left = nap - (time.monotonic() - t0)
        if left > 0:
            time.sleep(left)
    os.close(fd)
    return 0


if __name__ == "__main__":
    sys.exit(main())
