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

  1. it opens a pidfd for the recorded pid (`os.pidfd_open`). The fd is a
     handle on that one process: it remains a safe target for signalling and
     for the exit check after the process has exited and after the kernel has
     reused its number. It does not reserve the number — `free_pid()` returns
     the number to the allocator as soon as the process is reaped, fd or no
     fd — so the fd is only as good as the identity check made after opening
     it;
  2. it re-reads the start time of the process behind that fd and compares it
     with the recorded one (and checks the command line is still a `sleep`);
  3. only when both match does it send SIGKILL, and it sends it through the
     fd, so the signal can only reach the process the fd refers to. Nothing
     in this file signals anything by number.

The signal goes out through `signal.pidfd_send_signal` when the interpreter
has it (CPython 3.9 and later), then through the C library's
`pidfd_send_signal` symbol, then through the `pidfd_send_signal` syscall
itself, whose number is looked up per architecture and probed before it is
trusted. A missing wrapper, a C library that exports neither
`pidfd_send_signal` nor the `syscall` entry point, an architecture without a
known number, and a kernel that answers the probe with ENOSYS all mean the
same thing: no fd-bound sender. When none of the three layers resolves, or
the send itself fails, the helper fails closed: it sends nothing, closes the
pidfd it opened, reports those lines as `refused=`, leaves the sleeper alive
and exits nonzero without a traceback. There is deliberately no numeric
`os.kill` fallback, because an open pidfd does not stop the kernel from
handing the number to another process, so a bare-number kill can reach a
process this run never started.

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
import ctypes
import errno
import os
import select
import signal
import subprocess
import sys
import time
from typing import NamedTuple, Optional

SLEEPER_ARGV = ("sleep", "3600")

# Exit statuses signal_owned() reports. Only REAPED has delivered a signal.
REAPED = "reaped"
GONE = "gone"
RECYCLED = "recycled"
REFUSED = "refused"
UNVERIFIED = "unverified"
STATUSES = (REAPED, GONE, RECYCLED, REFUSED, UNVERIFIED)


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
    """Open a pidfd for `pid`: a handle on the process that number had then.

    The descriptor keeps identifying that one process — for signalling and for
    the exit check — after it exits and after the kernel hands its number to
    somebody else. It does not reserve the number (`free_pid()` recycles it on
    reap, fd or no fd), so the identity is re-read after the pin and before
    any signal; the fd narrows where the signal can land, it does not make the
    number ours.
    """
    opener = getattr(os, "pidfd_open", None)
    if opener is None:
        # CPython before 3.9 has no pidfd_open. Without a pin nothing can be
        # bound to the process, so the caller refuses instead of signalling a
        # bare number.
        raise SenderUnavailable("os.pidfd_open is not available")
    return opener(pid)


class SenderUnavailable(RuntimeError):
    """No identity-bound way to deliver a signal here, so nothing is sent."""


# pidfd_send_signal(pidfd, sig, info, flags). The number is only published in
# the kernel headers, so it is looked up by architecture and then probed
# before anything is signalled with it; a machine that is not listed gets no
# number, and no signal, rather than a guess.
SYS_PIDFD_SEND_SIGNAL = {
    # Kernels on the asm-generic table (asm-generic/unistd.h: 424).
    "x86_64": 424,
    "aarch64": 424,
    "arm64": 424,
    "riscv64": 424,
    "ppc64": 424,
    "ppc64le": 424,
    "s390x": 424,
    "loongarch64": 424,
}

# Refusals are stated once per distinct reason, not once per sleeper.
_noted_refusals = set()


def note_refusal(reason):
    """Say why nothing is being signalled, once per distinct reason."""
    if reason in _noted_refusals:
        return
    _noted_refusals.add(reason)
    sys.stderr.write("refusing to signal: %s\n" % reason)


def _stdlib_sender():
    """CPython's wrapper (3.9+): send_owned's first choice."""
    native = getattr(signal, "pidfd_send_signal", None)
    if not callable(native):
        raise SenderUnavailable("signal.pidfd_send_signal is not available")

    def send(pidfd, signum):
        native(pidfd, signum)

    return "signal.pidfd_send_signal", send


def _libc_sender():
    """The C library's pidfd_send_signal (glibc 2.36+), found by symbol.

    The symbol is the wrapper, so no syscall number has to be known here.
    """
    try:
        fn = ctypes.CDLL(None, use_errno=True).pidfd_send_signal
    except (OSError, AttributeError) as exc:
        raise SenderUnavailable("libc has no pidfd_send_signal symbol (%s)" % exc)
    fn.restype = ctypes.c_int
    fn.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_void_p, ctypes.c_uint)

    def send(pidfd, signum):
        ctypes.set_errno(0)
        if fn(pidfd, signum, None, 0) != 0:
            err = ctypes.get_errno()
            raise OSError(err, os.strerror(err))

    return "libc pidfd_send_signal", send


def _syscall_sender():
    """The raw syscall, for an interpreter and C library without a wrapper."""
    machine = os.uname().machine
    number = SYS_PIDFD_SEND_SIGNAL.get(machine)
    if number is None:
        raise SenderUnavailable(
            "no pidfd_send_signal number known for %r; refusing to guess one"
            % (machine,)
        )
    try:
        syscall = ctypes.CDLL(None, use_errno=True).syscall
    except (OSError, AttributeError) as exc:
        # A libc that does not export the `syscall` wrapper fails the
        # attribute lookup with AttributeError rather than OSError; both mean
        # this layer is unavailable, never that the number may be signalled
        # some other way.
        raise SenderUnavailable("libc has no syscall entry point (%s)" % exc)
    syscall.restype = ctypes.c_long

    def call(pidfd, signum, flags=0):
        ctypes.set_errno(0)
        rc = syscall(
            ctypes.c_long(number),
            ctypes.c_int(pidfd),
            ctypes.c_int(signum),
            None,
            ctypes.c_uint(flags),
        )
        if rc < 0:
            err = ctypes.get_errno()
            raise OSError(err, os.strerror(err))
        return rc

    # Probe the number before trusting it. pidfd_send_signal answers a
    # negative descriptor with EBADF and signals nothing; the syscalls around
    # it answer differently (425, io_uring_setup, says EFAULT). A number that
    # does not answer EBADF is not this syscall.
    try:
        call(-1, signal.SIGKILL)
    except OSError as exc:
        if exc.errno == errno.ENOSYS:
            raise SenderUnavailable(
                "syscall %d is not implemented on this kernel" % number
            )
        if exc.errno != errno.EBADF:
            raise SenderUnavailable(
                "syscall %d on %s does not behave like pidfd_send_signal (%s)"
                % (number, machine, exc)
            )
    else:
        raise SenderUnavailable(
            "syscall %d on %s accepted a negative descriptor" % (number, machine)
        )

    def send(pidfd, signum):
        call(pidfd, signum)

    return "pidfd_send_signal syscall %d" % number, send


def sender():
    """Resolve the identity-bound sender as (name, send), or raise.

    Every layer signals through the pidfd and nothing else. There is no
    numeric fallback: an open pidfd does not keep the number out of the
    allocator, so `os.kill(pid, SIGKILL)` can reach a process this run never
    started.
    """
    missing = []
    for layer in (_stdlib_sender, _libc_sender, _syscall_sender):
        try:
            return layer()
        except SenderUnavailable as exc:
            # Keep each layer's own reason: "all unavailable" on its own does
            # not say whether the wrapper, the symbol or the kernel was the
            # blocker.
            missing.append(str(exc))
    raise SenderUnavailable(
        "no fd-bound sender (%s)" % "; ".join(missing)
    )


def sender_name():
    """The mechanism a send would use here, for the run's report."""
    try:
        return sender()[0]
    except SenderUnavailable:
        return "unavailable"


def send_owned(pidfd, pid):
    """SIGKILL the process behind `pidfd`, and only that process.

    Returns once the kernel has accepted the signal for the process the fd
    refers to. Raises SenderUnavailable when there is no fd-bound sender and
    OSError when the send itself failed; in either case nothing was delivered
    and the caller must not report the sleeper as reaped. `pid` is carried
    for the refusal message only — it is never used to signal.
    """
    try:
        _name, send = sender()
    except SenderUnavailable as exc:
        raise SenderUnavailable("%s; pid %d was not signalled" % (exc, pid))
    send(pidfd, signal.SIGKILL)


def exited(pidfd):
    """True once the process behind `pidfd` has exited (zombie counts)."""
    return bool(select.select([pidfd], [], [], 0)[0])


def signal_owned(sleeper):
    """Signal `sleeper` only if this run still owns its identity.

    Returns (status, pidfd). The pidfd is returned open only when the caller
    still needs the exit check (REAPED, GONE); it is None whenever nothing was
    pinned or the pin was closed at a refusal — a refused sleeper is left
    alive by design, so no caller holds (or can leak) an fd for it.
    Only REAPED has delivered a signal:

      REAPED     the pinned process matched the recorded identity and the
                 kernel accepted SIGKILL for it through the fd
      GONE       the pid was already unused, or the process behind the pin
                 exited before the identity read
      RECYCLED   the number now belongs to a process this run did not start
      REFUSED    the identity matched but no fd-bound sender exists, or the
                 send failed: nothing was delivered, nothing is counted, the
                 pin is closed here, and the sleeper is left alive
      UNVERIFIED the ledger carries no identity to check (old format), the
                 kernel refused a pidfd, or the command line is not ours, so
                 nothing can be proved and nothing is sent
    """
    try:
        pidfd = pin(sleeper.pid)
    except ProcessLookupError:
        return GONE, None
    except SenderUnavailable as exc:
        # No pidfd_open at all (CPython < 3.9): nothing can be pinned, so
        # nothing can be signalled.
        note_refusal(str(exc))
        return UNVERIFIED, None
    except OSError:
        # Without a pidfd there is no way to bind the signal to a process, and
        # signalling a bare pid is exactly the reuse race this check exists to
        # close.
        return UNVERIFIED, None
    if sleeper.starttime is None:
        os.close(pidfd)
        return UNVERIFIED, None
    seen = proc_starttime(sleeper.pid)
    if seen is None:
        # The pinned process exited between the pin and this read; the number
        # may already be someone else's, but the fd still names our sleeper
        # and it is already gone.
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
        # The process behind the fd is gone: the signal reached nothing.
        return GONE, pidfd
    except (SenderUnavailable, OSError) as exc:
        # Fail closed and hold nothing: the line is refused and its pin is
        # closed here, so an embedding caller cannot leak it even if it wraps
        # this call in try/except.
        try:
            note_refusal(str(exc))
        finally:
            os.close(pidfd)
        return REFUSED, None
    except BaseException:
        # An unexpected failure must not leak the pin on its way out.
        os.close(pidfd)
        raise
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
    refused = []
    for sleeper in sleepers:
        status, pidfd = signal_owned(sleeper)
        counts[status] += 1
        if status == REFUSED:
            # A refusal leaves the sleeper alive on purpose; it is still a
            # survivor of the run even though its pin was closed at refusal.
            refused.append(sleeper)
        if pidfd is not None:
            pinned.append((sleeper, pidfd))
    # Verify against the pidfds, not against /proc/<pid> for a bare number:
    # each fd still names the process it was opened for. A pidfd only becomes
    # select-readable once the process behind it has exited, so an fd that
    # has not become readable is a sleeper of ours that is still alive, and a
    # recycled number is never mistaken for one.
    deadline = time.monotonic() + 5.0
    survivors = [s for s, fd in pinned if not exited(fd)]
    while survivors and time.monotonic() < deadline:
        time.sleep(0.1)
        survivors = [s for s, fd in pinned if not exited(fd)]
    for _, fd in pinned:
        os.close(fd)
    alive = survivors + refused
    print(
        "reaped=%d gone=%d recycled=%d refused=%d unverified=%d recorded=%d "
        "still_alive=%d sender=%s %s"
        % (
            counts[REAPED],
            counts[GONE],
            counts[RECYCLED],
            counts[REFUSED],
            counts[UNVERIFIED],
            len(sleepers),
            len(alive),
            sender_name(),
            [s.pid for s in alive][:5],
        )
    )
    if survivors:
        return 1
    # An entry we could not identify may still be a sleeper of ours, and a
    # refusal leaves one alive by design: neither is a clean reap.
    return 1 if (counts[UNVERIFIED] or counts[REFUSED]) else 0


def trim(own, excess):
    """Drop up to `excess` of our newest sleepers, each identity-checked.

    Returns the signal_owned() tally, so the caller can tell how many were
    really reaped and how many were left alone because the number no longer
    proved to be ours or because nothing could be sent. Only a REAPED sleeper
    is waited on: the wait is the confirmation that the delivered signal took
    effect, and waiting on a process this run never signalled would count an
    undelivered line as reaped.
    """
    tally = dict.fromkeys(STATUSES, 0)
    for _ in range(excess):
        spawned = own.pop()
        status, pidfd = signal_owned(spawned.sleeper)
        if pidfd is not None:
            try:
                if status == REAPED:
                    spawned.popen.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                status = UNVERIFIED
            finally:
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
        "trim_recycled=%d trim_refused=%d trim_unverified=%d sender=%s"
        % (
            last,
            spawned,
            totals[REAPED],
            totals[GONE],
            totals[RECYCLED],
            totals[REFUSED],
            totals[UNVERIFIED],
            sender_name(),
        )
    )
    # A trim that sent nothing, or could not prove what it was trimming, has
    # left sleepers behind: the hold did not finish its own cleanup.
    return 1 if (totals[REFUSED] or totals[UNVERIFIED]) else 0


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
