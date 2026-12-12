#!/usr/bin/env python3
"""Hold this host at a chosen PID population for the #106 cost measurement.

Issue #106 asks for the served pass cost at the ~900-PID population the #95
baseline used, and a host that does not carry 900 processes on its own has to
be given them. This script supplies them as idle same-user `sleep`s, records
every sleeper it starts together with the kernel's start time for that pid,
and reaps exactly those:

  # start 470 idle sleepers and record them
  python3 io_rates_population.py --spawn 470 --pidfile /tmp/io-pids

  # keep the total inside [905, 940] for a 200 s measurement run
  python3 io_rates_population.py --hold 905:940 --seconds 200 --pidfile /tmp/io-pids

  # kill and verify every recorded sleeper afterwards
  python3 io_rates_population.py --reap --pidfile /tmp/io-pids

`--hold` follows the host rather than freezing it: build jobs ending can drop
the population by hundreds mid-run, so it tops up when the count falls below
the floor and removes its own newest sleepers when it rises above the ceiling.
It never kills a process it did not start. The first run without a holder
started at 915 PIDs and drifted to ~710; that is why the holder exists.

Every pid in the ledger is written as `<pid> <starttime>`, where starttime is
field 22 of `/proc/<pid>/stat` as read immediately after the fork. Cleanup
never signals a number on trust:

  1. it opens a pidfd for the recorded pid (`os.pidfd_open`), which pins that
     pid number for the life of the descriptor, so the kernel cannot hand the
     number to a new process while the fd is open, so `/proc/<pid>` can only
     describe the pinned process or be absent;
  2. it re-reads the start time of the pinned process and compares it with the
     recorded one (and checks the command line is still a `sleep`);
  3. only when both match does it send SIGKILL, and it sends it through the
     pidfd, so the signal can only reach the process the fd pins.

A recorded sleeper that exited and whose number now belongs to an unrelated
process therefore receives no signal at all: its start time does not match,
the run reports it as `recycled=` and does not count it as reaped. The same
check guards `--hold`'s trimming, which is the other place this script signals
a recorded pid. A ledger written by an older version (bare pids, no start
time) is never signalled either: it is reported as `unverified=`, because
nothing in it can be proved to be ours.

Standard library only, like the rest of this directory.
"""
import argparse
import os
import select
import signal
import subprocess
import sys
import time
from typing import NamedTuple, Optional

SLEEPER_ARGV = ("sleep", "3600")

# Exit statuses signal_owned() reports. Only REAPED delivers a signal.
REAPED = "reaped"
GONE = "gone"
RECYCLED = "recycled"
UNVERIFIED = "unverified"
STATUSES = (REAPED, GONE, RECYCLED, UNVERIFIED)


class Sleeper(NamedTuple):
    """A pid this script started, with the identity that makes it ours."""

    pid: int
    starttime: Optional[int]

    def ledger_line(self):
        if self.starttime is None:
            return "%d -\n" % self.pid
        return "%d %d\n" % (self.pid, self.starttime)


class Spawned(NamedTuple):
    """A live sleeper plus the Popen handle that can wait it out."""

    popen: object
    sleeper: Sleeper


def population():
    """Numeric entries in /proc: the same count `numeric_pids` walks."""
    return sum(1 for d in os.listdir("/proc") if d.isdigit())


def proc_starttime(pid):
    """Kernel start time of `pid` (field 22 of /proc/<pid>/stat), or None.

    The value is set at fork and never changes for that process, so it
    distinguishes the process we spawned from a later process that inherited
    the same numeric pid.
    """
    try:
        with open("/proc/%d/stat" % pid, "rb") as f:
            stat = f.read()
    except OSError:
        return None
    close = stat.rfind(b")")
    if close < 0:
        return None
    # Field 3 (state) is the first field after "comm)"; starttime is field 22.
    fields = stat[close + 1:].split()
    if len(fields) < 20:
        return None
    try:
        return int(fields[19])
    except ValueError:
        return None


def is_sleeper(pid):
    """True when `pid`'s command line is still the `sleep 3600` we start."""
    try:
        with open("/proc/%d/cmdline" % pid, "rb") as f:
            argv0 = f.read().split(b"\0")[0]
    except OSError:
        return False
    if not argv0:
        return False
    return os.path.basename(os.fsdecode(argv0)) == SLEEPER_ARGV[0]


def pin(pid):
    """Open a pidfd for `pid`, pinning that number until the fd is closed."""
    return os.pidfd_open(pid)


def send_owned(pidfd, pid):
    """SIGKILL through the pidfd, never through a bare number."""
    sender = getattr(signal, "pidfd_send_signal", None)
    if sender is not None:
        sender(pidfd, signal.SIGKILL)
    else:
        # Python < 3.12 has no pidfd_send_signal, but the pidfd is already
        # open here, so the number cannot have been reused and os.kill can
        # only reach the process the fd pins.
        os.kill(pid, signal.SIGKILL)


def exited(pidfd):
    """True once the process behind `pidfd` has exited (zombie counts)."""
    return bool(select.select([pidfd], [], [], 0)[0])


def signal_owned(sleeper):
    """Signal `sleeper` only if this run still owns its identity.

    Returns (status, pidfd). The pidfd is returned open for the caller's exit
    check and must be closed; it is None whenever nothing was pinned.
    Only REAPED has delivered a signal:

      REAPED     the pinned process matched the recorded identity, got SIGKILL
      GONE       the pid was already unused, or the pinned process exited first
      RECYCLED   the number now belongs to a process this run did not start
      UNVERIFIED the ledger carries no identity to check (old format) or the
                 kernel refused a pidfd, so nothing can be proved and nothing
                 is sent
    """
    try:
        pidfd = pin(sleeper.pid)
    except ProcessLookupError:
        return GONE, None
    except OSError:
        # Without a pidfd there is no way to pin the number, and signalling a
        # bare pid is exactly the reuse race this check exists to close.
        return UNVERIFIED, None
    if sleeper.starttime is None:
        os.close(pidfd)
        return UNVERIFIED, None
    seen = proc_starttime(sleeper.pid)
    if seen is None:
        # The pinned process exited between the pin and this read; the number
        # is still pinned, so this is our sleeper and it is already gone.
        return GONE, pidfd
    if seen != sleeper.starttime:
        os.close(pidfd)
        return RECYCLED, None
    if not is_sleeper(sleeper.pid):
        os.close(pidfd)
        return UNVERIFIED, None
    try:
        send_owned(pidfd, sleeper.pid)
    except ProcessLookupError:
        return GONE, pidfd
    return REAPED, pidfd


def start_sleeper(ledger):
    """Start one idle sleeper, record its identity, return it."""
    p = subprocess.Popen(
        list(SLEEPER_ARGV),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        # Its own session, so it outlives this script (and the shell that ran
        # it) until --reap names the pid.
        start_new_session=True,
    )
    sleeper = Sleeper(p.pid, proc_starttime(p.pid))
    if sleeper.starttime is None:
        sys.stderr.write(
            "warning: pid %d start time unreadable; it is recorded without an "
            "identity and will never be signalled\n" % p.pid
        )
    ledger.write(sleeper.ledger_line())
    ledger.flush()
    return Spawned(p, sleeper)


def spawn(n, pidfile):
    started = []
    with open(pidfile, "a") as ledger:
        for _ in range(n):
            started.append(start_sleeper(ledger).sleeper)
    return started


def read_ledger(pidfile):
    """Read `<pid> <starttime>` lines; a bare pid yields an unverifiable entry."""
    sleepers = []
    with open(pidfile) as f:
        for line in f:
            parts = line.split()
            if not parts:
                continue
            pid = int(parts[0])
            start = None
            if len(parts) > 1 and parts[1] != "-":
                start = int(parts[1])
            sleepers.append(Sleeper(pid, start))
    return sleepers


def reap(pidfile):
    sleepers = read_ledger(pidfile)
    counts = dict.fromkeys(STATUSES, 0)
    pinned = []
    for sleeper in sleepers:
        status, pidfd = signal_owned(sleeper)
        counts[status] += 1
        if pidfd is not None:
            pinned.append((sleeper, pidfd))
    # Verify against the pidfds, not against /proc/<pid> for a bare number:
    # the fds keep our numbers pinned, so each one still readable is a sleeper
    # of ours that survived, and a recycled number is never mistaken for one.
    deadline = time.monotonic() + 5.0
    survivors = [s for s, fd in pinned if not exited(fd)]
    while survivors and time.monotonic() < deadline:
        time.sleep(0.1)
        survivors = [s for s, fd in pinned if not exited(fd)]
    for _, fd in pinned:
        os.close(fd)
    print(
        "reaped=%d gone=%d recycled=%d unverified=%d recorded=%d still_alive=%d %s"
        % (
            counts[REAPED],
            counts[GONE],
            counts[RECYCLED],
            counts[UNVERIFIED],
            len(sleepers),
            len(survivors),
            [s.pid for s in survivors][:5],
        )
    )
    if survivors:
        return 1
    # An entry we could not identify may still be a sleeper of ours, so a run
    # that leaves one behind is not a clean reap.
    return 1 if counts[UNVERIFIED] else 0


def trim(own, excess):
    """Drop up to `excess` of our newest sleepers, each identity-checked.

    Returns the signal_owned() tally, so the caller can tell how many were
    really reaped and how many were left alone because the number no longer
    proved to be ours.
    """
    tally = dict.fromkeys(STATUSES, 0)
    for _ in range(excess):
        spawned = own.pop()
        status, pidfd = signal_owned(spawned.sleeper)
        if pidfd is not None:
            try:
                spawned.popen.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                status = UNVERIFIED
            os.close(pidfd)
        tally[status] += 1
    return tally


def hold(low, high, seconds, pidfile):
    mine = []
    spawned = 0
    last = population()
    totals = dict.fromkeys(STATUSES, 0)
    start = time.monotonic()
    with open(pidfile, "a") as ledger:
        while time.monotonic() - start < seconds:
            now = population()
            if now < low:
                for _ in range(low - now):
                    mine.append(start_sleeper(ledger))
                    spawned += 1
                last = population()
            elif now > high and mine:
                tally = trim(mine, min(now - high, len(mine)))
                for status in STATUSES:
                    totals[status] += tally[status]
                last = population()
            time.sleep(2)
    print(
        "hold done: population=%d spawned_total=%d trimmed=%d trim_gone=%d "
        "trim_recycled=%d trim_unverified=%d"
        % (
            last,
            spawned,
            totals[REAPED],
            totals[GONE],
            totals[RECYCLED],
            totals[UNVERIFIED],
        )
    )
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
