#!/usr/bin/env python3
"""Hold this host at a chosen PID population for the #106 cost measurement.

Issue #106 asks for the served pass cost at the ~900-PID population the #95
baseline used, and a host that does not carry 900 processes on its own has to
be given them. This script supplies them as idle same-user `sleep`s, records
every pid it starts, and reaps exactly those:

  # start 470 idle sleepers and record them
  python3 io_rates_population.py --spawn 470 --pidfile /tmp/io-pids

  # keep the total inside [905, 940] for a 200 s measurement run
  python3 io_rates_population.py --hold 905:940 --seconds 200 --pidfile /tmp/io-pids

  # kill and verify every recorded pid afterwards
  python3 io_rates_population.py --reap --pidfile /tmp/io-pids

`--hold` follows the host rather than freezing it: build jobs ending can drop
the population by hundreds mid-run, so it tops up when the count falls below
the floor and removes its own newest sleepers when it rises above the ceiling.
It never kills a process it did not start. The first run without a holder
started at 915 PIDs and drifted to ~710; that is why the holder exists.

Standard library only, like the rest of this directory.
"""
import argparse
import os
import signal
import subprocess
import sys
import time


def population():
    """Numeric entries in /proc: the same count `numeric_pids` walks."""
    return sum(1 for d in os.listdir("/proc") if d.isdigit())


def spawn(n, pidfile):
    started = []
    with open(pidfile, "a") as f:
        for _ in range(n):
            p = subprocess.Popen(
                ["sleep", "3600"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                # Its own session, so it outlives this script (and the shell
                # that ran it) until --reap names the pid.
                start_new_session=True,
            )
            started.append(p.pid)
            f.write("%d\n" % p.pid)
    return started


def alive(pid):
    return os.path.exists("/proc/%d" % pid)


def reap(pidfile):
    pids = [int(x) for x in open(pidfile).read().split()]
    killed = 0
    for pid in pids:
        if not alive(pid):
            continue
        try:
            os.kill(pid, signal.SIGKILL)
            killed += 1
        except ProcessLookupError:
            pass
    # Give the reaper a moment, then verify: this is the claim that matters.
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        still = [p for p in pids if alive(p)]
        if not still:
            print("reaped=%d recorded=%d still_alive=0" % (killed, len(pids)))
            return 0
        time.sleep(0.1)
    still = [p for p in pids if alive(p)]
    print("reaped=%d recorded=%d still_alive=%d %s" % (killed, len(pids), len(still), still[:5]))
    return 1


def hold(low, high, seconds, pidfile):
    mine = []
    spawned = 0
    last = population()
    start = time.monotonic()
    while time.monotonic() - start < seconds:
        now = population()
        if now < low:
            with open(pidfile, "a") as f:
                for _ in range(low - now):
                    p = subprocess.Popen(
                        ["sleep", "3600"],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        start_new_session=True,
                    )
                    mine.append(p.pid)
                    f.write("%d\n" % p.pid)
            spawned += low - now
            last = population()
        elif now > high and mine:
            for _ in range(min(now - high, len(mine))):
                pid = mine.pop()
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            last = population()
        time.sleep(2)
    print("hold done: population=%d spawned_total=%d" % (last, spawned))
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--spawn", type=int, metavar="N")
    ap.add_argument("--hold", metavar="MIN:MAX")
    ap.add_argument("--seconds", type=float)
    ap.add_argument("--reap", action="store_true")
    ap.add_argument("--pidfile", required=True)
    args = ap.parse_args()

    if args.spawn is not None:
        print("spawned=%d" % len(spawn(args.spawn, args.pidfile)))
        return 0
    if args.reap:
        return reap(args.pidfile)
    if args.hold:
        low, _, high = args.hold.partition(":")
        if not args.seconds:
            ap.error("--hold needs --seconds")
        return hold(int(low), int(high), args.seconds, args.pidfile)
    ap.error("one of --spawn, --hold or --reap is required")


if __name__ == "__main__":
    sys.exit(main())
