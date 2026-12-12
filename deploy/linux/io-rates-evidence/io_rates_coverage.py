#!/usr/bin/env python3
"""How much of /proc/<pid>/io can this process set read? (issue #106 evidence)

Runs inside whatever sandbox/systemd unit invokes it, so the number it prints is
that unit's visibility, not a plain shell's. Counts every numeric pid the same
way the agent's io pass does (stat start time, then the io file).
"""
import json
import os
import sys


def main():
    pids = [int(p) for p in os.listdir("/proc") if p.isdigit()]
    stat_ok = 0
    io_ok = 0
    io_refused = 0
    io_partial = 0
    denied_errno = {}
    for pid in pids:
        try:
            with open(f"/proc/{pid}/stat", "rb") as f:
                if not f.read(4096):
                    continue
            stat_ok += 1
        except OSError:
            continue
        try:
            with open(f"/proc/{pid}/io", "rb") as f:
                raw = f.read(8192).decode("utf-8", "replace")
        except OSError as e:
            io_refused += 1
            denied_errno[e.errno] = denied_errno.get(e.errno, 0) + 1
            continue
        keys = {"read_bytes:", "write_bytes:", "rchar:", "wchar:"}
        if all(any(line.startswith(k) for line in raw.splitlines()) for k in keys):
            io_ok += 1
        else:
            io_partial += 1
    print(json.dumps({
        "pid_entries": len(pids),
        "stat_readable": stat_ok,
        "io_readable": io_ok,
        "io_refused": io_refused,
        "io_partial": io_partial,
        "errno": {str(k): v for k, v in denied_errno.items()},
        "uid": os.getuid(),
        "pid": os.getpid(),
        "sandbox": os.environ.get("EBBTOP_U3_SANDBOX", "unspecified"),
    }))
    return 0


if __name__ == "__main__":
    sys.exit(main())
