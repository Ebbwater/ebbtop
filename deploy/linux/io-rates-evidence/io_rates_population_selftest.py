#!/usr/bin/env python3
"""Controls for io_rates_population.py's cleanup identity (issue #106, U3-03).

The helper records `<pid> <starttime>` per sleeper and refuses to signal a
number it can no longer prove it started, and it delivers SIGKILL only through
a pidfd. These controls pin that behaviour down:

  default (mocked)  a fake /proc, a fake pidfd table and a signal log. Nothing
                    is started and no signal leaves the process, so the
                    recycled-pid case can be constructed exactly: the recorded
                    sleeper is gone and an unrelated process owns its number.
                    This is the mocked form of the reviewer's stale-ledger
                    fixture. The mocked controls also cover the missing-sender
                    case: with every fd-bound sender layer removed, reap, hold
                    trim and `--hold` itself must send nothing, report
                    `refused=`, exit nonzero and count zero reaped, and a
                    sender that fails at delivery time must not be counted as
                    reaped either. A C library whose `syscall` lookup raises
                    AttributeError (no such symbol), and a kernel that answers
                    the syscall probe with ENOSYS, must produce the same
                    refusal and close the pidfd they opened, rather than
                    raise. The selftest's own teardown is on the same race: a
                    row that exits before its SIGKILL comes back gone with its
                    pin still open, after an earlier row's send was accepted,
                    and the accepted row must still be waited on while every
                    returned pin is closed.

  --live            real `sleep` children of this host: `--spawn` through the
                    CLI, one sleeper killed out from under the ledger, one
                    ledger line pointing at a live unrelated control process
                    with a stale start time, then `--reap`. The control must
                    still be running afterwards, the helper's own sleepers must
                    be gone, and the recycled line must be reported as
                    recycled rather than reaped. `--live` also trims two real
                    sleepers through hold's trim path, reports which fd-bound
                    sender this interpreter uses, delivers through the raw
                    syscall with the stdlib and libc wrappers removed, shows
                    that a refused sleeper really is left alive with its pin
                    closed, and runs the missing-`syscall`-symbol case through
                    both CLI entry points in a child process (nonzero exit, no
                    traceback, no leaked pidfd).

Run:  python3 io_rates_population_selftest.py          # mocked, no processes
      python3 io_rates_population_selftest.py --live   # real sleepers + control

Both exit non-zero on the first failed assertion.
"""
import argparse
import contextlib
import ctypes
import errno
import importlib.util
import io
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
HELPER = HERE / "io_rates_population.py"

spec = importlib.util.spec_from_file_location("io_rates_population", HELPER)
assert spec and spec.loader
population = importlib.util.module_from_spec(spec)
spec.loader.exec_module(population)

SIGKILL = signal.SIGKILL

# Child process that runs one helper entry point with the stdlib and libc
# senders removed and a C library that exports no `syscall` symbol — the
# failure that raised AttributeError before. It records every pidfd the helper
# opens and reports, after main() returns, how many are still open, so the CLI
# control can assert the refusal closed every pin (and did not raise).
MISSING_SYMBOL_CLI = '''\
"""Run one io_rates_population entry point with no fd-bound sender."""
import importlib.util
import os
import signal
import sys

spec = importlib.util.spec_from_file_location("io_rates_population_cli", __HELPER__)
population = importlib.util.module_from_spec(spec)
spec.loader.exec_module(population)

mode, ledger = sys.argv[1], sys.argv[2]

signal.pidfd_send_signal = None


def absent_libc():
    raise population.SenderUnavailable("mocked: libc sender absent")


population._libc_sender = absent_libc


class NoSyscallSymbol:
    def __getattr__(self, name):
        raise AttributeError("%s: undefined symbol (simulated)" % name)


population.ctypes.CDLL = lambda *args, **kwargs: NoSyscallSymbol()
population._noted_refusals = set()

opened = []
real_pin = population.pin


def recording_pin(pid):
    fd = real_pin(pid)
    opened.append(fd)
    return fd


population.pin = recording_pin

if mode == "hold":
    readings = iter([0, 0, 4000, 4000, 4000])
    population.population = lambda: next(readings, 4000)
    tick = {"t": 0.0}

    def monotonic():
        tick["t"] += 1.0
        return tick["t"]

    population.time.monotonic = monotonic
    population.time.sleep = lambda seconds: None
    argv = ["--hold", "2:1", "--seconds", "5", "--pidfile", ledger]
else:
    argv = ["--reap", "--pidfile", ledger]

sys.argv = ["io_rates_population.py"] + argv
rc = population.main()

closed = 0
for fd in opened:
    try:
        os.fstat(fd)
    except OSError:
        closed += 1
    else:
        os.close(fd)
sys.stdout.write("pidfds_opened=%d pidfds_closed=%d" % (len(opened), closed))
sys.stdout.write(chr(10))
sys.exit(rc if closed == len(opened) else 3)
'''


# --------------------------------------------------------------------------
# Mocked kernel: a /proc, a pidfd table and a signal log, no real processes.
# --------------------------------------------------------------------------
class Proc:
    def __init__(self, pid, starttime, name, alive=True):
        self.pid = pid
        self.starttime = starttime
        self.name = name
        self.alive = alive
        self.signals = []


class FakeKernel:
    def __init__(self):
        self.procs = {}
        self.fds = {}
        self.signals = []  # (pid, signum) attempts, by any route

    def add(self, pid, starttime, name="sleep", alive=True):
        self.procs[pid] = Proc(pid, starttime, name, alive)
        return self.procs[pid]

    def pin(self, pid):
        p = self.procs.get(pid)
        if p is None or not p.alive:
            raise ProcessLookupError(errno.ESRCH, "no such process")
        fd = os.open(os.devnull, os.O_RDONLY)
        self.fds[fd] = pid
        return fd

    def proc_starttime(self, pid):
        p = self.procs.get(pid)
        if p is None or not p.alive:
            return None
        return p.starttime

    def is_sleeper(self, pid):
        p = self.procs.get(pid)
        return bool(p and p.alive and p.name == "sleep")

    def send_owned(self, pidfd, pid):
        assert self.fds[pidfd] == pid, (self.fds[pidfd], pid)
        self.signals.append((pid, SIGKILL))
        p = self.procs[pid]
        if not p.alive:
            raise ProcessLookupError(errno.ESRCH, "gone")
        p.signals.append(SIGKILL)
        p.alive = False

    def exited(self, pidfd):
        return not self.procs[self.fds[pidfd]].alive


@contextlib.contextmanager
def fake_kernel(kernel, real_sender=False):
    """Fake the kernel around the helper.

    `real_sender=False` fakes signal delivery too (the ordinary mocked
    controls). `real_sender=True` leaves the helper's own sender chain in
    place, so a control can remove the sender layers and prove that nothing is
    sent — the reviewer's missing-sender probe.
    """
    patches = [
        mock.patch.object(population, "pin", kernel.pin),
        mock.patch.object(population, "proc_starttime", kernel.proc_starttime),
        mock.patch.object(population, "is_sleeper", kernel.is_sleeper),
        mock.patch.object(population, "exited", kernel.exited),
    ]
    if not real_sender:
        patches.append(mock.patch.object(population, "send_owned", kernel.send_owned))
    with contextlib.ExitStack() as stack:
        for patch in patches:
            stack.enter_context(patch)
        yield kernel


def sender_unavailable():
    """The shape of a missing sender layer, for mock.patch."""
    raise population.SenderUnavailable("mocked: this sender layer is absent")


@contextlib.contextmanager
def all_senders_gone():
    """Every fd-bound sender unavailable, and os.kill trapped."""
    numeric_kill = "numeric kill attempted"
    with contextlib.ExitStack() as stack:
        stack.enter_context(mock.patch.object(signal, "pidfd_send_signal", None))
        stack.enter_context(
            mock.patch.object(population, "_libc_sender", sender_unavailable)
        )
        stack.enter_context(
            mock.patch.object(population, "_syscall_sender", sender_unavailable)
        )
        numeric = stack.enter_context(
            mock.patch.object(os, "kill", side_effect=AssertionError(numeric_kill))
        )
        stack.enter_context(mock.patch.object(population, "_noted_refusals", set()))
        yield numeric


@contextlib.contextmanager
def missing_syscall_symbol():
    """The libc has no `syscall` symbol; the stdlib and libc senders are gone.

    A C library that does not export `syscall` fails the attribute lookup on
    CDLL(None) with AttributeError, not OSError. The failure is injected at
    the lookup itself, so the helper's own resolver runs and the real
    send_owned() refusal path is what the controls exercise. os.kill is
    trapped, so a numeric fallback would fail the control.
    """

    class NoSyscallSymbol:
        def __getattr__(self, name):
            raise AttributeError("%s: undefined symbol (simulated)" % name)

    with contextlib.ExitStack() as stack:
        stack.enter_context(mock.patch.object(signal, "pidfd_send_signal", None))
        stack.enter_context(
            mock.patch.object(population, "_libc_sender", sender_unavailable)
        )
        stack.enter_context(
            mock.patch.object(
                population.ctypes, "CDLL", lambda *a, **k: NoSyscallSymbol()
            )
        )
        stack.enter_context(
            mock.patch.object(
                os, "kill", side_effect=AssertionError("numeric kill attempted")
            )
        )
        stack.enter_context(mock.patch.object(population, "_noted_refusals", set()))
        yield


@contextlib.contextmanager
def enosys_kernel_probe():
    """The `syscall` wrapper exists but the kernel answers ENOSYS.

    This is the round-3 control, kept as a committed one: the number is known
    and the symbol resolves, but the probe gets ENOSYS, so the syscall layer
    must refuse instead of delivering.
    """

    def enosys_syscall(_number, _pidfd, _signum, _info, _flags):
        ctypes.set_errno(errno.ENOSYS)
        return -1

    class EnosysLib:
        def __getattr__(self, name):
            if name == "syscall":
                return enosys_syscall
            raise AttributeError("%s: undefined symbol (simulated)" % name)

    with contextlib.ExitStack() as stack:
        stack.enter_context(mock.patch.object(signal, "pidfd_send_signal", None))
        stack.enter_context(
            mock.patch.object(population, "_libc_sender", sender_unavailable)
        )
        stack.enter_context(
            mock.patch.object(population.ctypes, "CDLL", lambda *a, **k: EnosysLib())
        )
        stack.enter_context(
            mock.patch.object(
                os, "kill", side_effect=AssertionError("numeric kill attempted")
            )
        )
        stack.enter_context(mock.patch.object(population, "_noted_refusals", set()))
        yield


def assert_closed(fd):
    """The fd is no longer open (a refusal must not hand it away or leak it)."""
    try:
        os.fstat(fd)
    except OSError as exc:
        assert exc.errno == errno.EBADF, exc
    else:
        raise AssertionError("fd %d is still open after the refusal" % fd)


def recording_pin(kernel, opened):
    """The fake kernel's pin, recording every fd it hands out."""
    real = kernel.pin

    def pin(pid):
        fd = real(pid)
        opened.append(fd)
        return fd

    return pin


@contextlib.contextmanager
def frozen_deadline():
    """A clock whose second reading is already past every deadline.

    reap() waits up to 5 s for its survivors to disappear. A control that
    expects survivors should not spend those 5 s waiting for them, so the
    clock jumps a hundred seconds per reading and the wait ends at once.
    """
    tick = {"t": 0.0}

    def monotonic():
        tick["t"] += 100.0
        return tick["t"]

    with mock.patch.object(population.time, "monotonic", monotonic):
        yield


class FakePopen:
    """Stand-in for the Popen handle trim() waits on; records the wait."""

    def __init__(self, waits_are_unexpected=False):
        self.waits = 0
        self.waits_are_unexpected = waits_are_unexpected

    def wait(self, timeout=None):
        if self.waits_are_unexpected:
            raise AssertionError("waited on a process this run did not signal")
        self.waits += 1
        return 0


def ledger_in(tmp, text):
    path = Path(tmp) / "ledger"
    path.write_text(text)
    return str(path)


def run_mocked():
    tmp = tempfile.mkdtemp(prefix="io-rates-selftest-")
    failures = []

    def check(name, fn):
        out = io.StringIO()
        try:
            fn(out)
        except AssertionError as e:
            failures.append("%s: %s" % (name, e))
            print("FAIL %s: %s" % (name, e))
        else:
            print("ok   %s: %s" % (name, out.getvalue().strip() or "(no output)"))

    # (a) The recorded sleeper exited; an unrelated process now owns the
    # number. No signal may reach the successor and it is not called reaped.
    def recycled(out):
        kernel = FakeKernel()
        successor = kernel.add(12345, starttime=987654, name="build-job")
        ledger = ledger_in(tmp, "12345 111111\n")
        with fake_kernel(kernel), contextlib.redirect_stdout(out):
            rc = population.reap(ledger)
        assert kernel.signals == [], "signal attempted: %r" % (kernel.signals,)
        assert successor.alive and successor.signals == [], "successor signalled"
        assert rc == 0, "exit=%d" % rc
        text = out.getvalue()
        assert "recycled=1" in text, text
        assert "reaped=0" in text, text
        assert "still_alive=0" in text, text

    # (b) Own sleeper still alive: it is signalled through the pinned fd and
    # counted as reaped.
    def owned(out):
        kernel = FakeKernel()
        mine = kernel.add(12346, starttime=555)
        ledger = ledger_in(tmp, "12346 555\n")
        with fake_kernel(kernel), contextlib.redirect_stdout(out):
            rc = population.reap(ledger)
        assert kernel.signals == [(12346, SIGKILL)], kernel.signals
        assert not mine.alive, "own sleeper survived"
        assert rc == 0, "exit=%d" % rc
        text = out.getvalue()
        assert "reaped=1" in text and "recycled=0" in text, text
        assert "still_alive=0" in text, text

    # An old-format ledger (bare pid, no start time) is never signalled even
    # when a live process holds the number, and the run says so.
    def legacy(out):
        kernel = FakeKernel()
        stranger = kernel.add(12347, starttime=700, name="sleep")
        ledger = ledger_in(tmp, "12347\n")
        with fake_kernel(kernel), contextlib.redirect_stdout(out):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert stranger.alive, "stranger signalled"
        assert rc == 1, "unverified leftovers must not exit 0: exit=%d" % rc
        assert "unverified=1" in out.getvalue(), out.getvalue()

    # The recorded pid is simply gone.
    def missing(out):
        kernel = FakeKernel()
        ledger = ledger_in(tmp, "12348 5\n")
        with fake_kernel(kernel), contextlib.redirect_stdout(out):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert rc == 0, "exit=%d" % rc
        assert "gone=1" in out.getvalue(), out.getvalue()

    # A start time match is not enough on its own: the command line must still
    # be our sleeper.
    def not_a_sleeper(out):
        kernel = FakeKernel()
        kernel.add(12349, starttime=800, name="bash")
        ledger = ledger_in(tmp, "12349 800\n")
        with fake_kernel(kernel), contextlib.redirect_stdout(out):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert rc == 1, "exit=%d" % rc
        assert "unverified=1" in out.getvalue(), out.getvalue()

    # No pidfd means no way to pin the number: never fall back to a bare kill.
    def unpinnable(out):
        kernel = FakeKernel()
        kernel.add(12350, starttime=42)

        def refuse(pid):
            raise OSError(errno.ENOSYS, "pidfd_open unavailable")

        ledger = ledger_in(tmp, "12350 42\n")
        with fake_kernel(kernel), mock.patch.object(population, "pin", refuse), \
                contextlib.redirect_stdout(out):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert rc == 1, "exit=%d" % rc
        assert "unverified=1" in out.getvalue(), out.getvalue()

    # Hold's trim path uses the same discipline: the newest sleeper that is
    # still ours dies, the recycled number is left alone and not waited on.
    def trim(out):
        kernel = FakeKernel()
        kept = kernel.add(12351, starttime=900)
        successor = kernel.add(12352, starttime=777, name="build-job")
        own = [
            population.Spawned(FakePopen(), population.Sleeper(12351, 900)),
            population.Spawned(
                FakePopen(waits_are_unexpected=True),
                population.Sleeper(12352, 111),
            ),
        ]
        with fake_kernel(kernel):
            tally = population.trim(own, 2)
        assert tally["reaped"] == 1 and tally["recycled"] == 1, tally
        assert kernel.signals == [(12351, SIGKILL)], kernel.signals
        assert not kept.alive and successor.alive, "wrong process trimmed"
        out.write("tally=%s" % tally)

    # Missing sender, reap path: the pidfd opens and the identity matches, but
    # no fd-bound sender exists. Nothing may be sent, the line is refused,
    # nothing is counted as reaped, the sleeper is left alive and the run
    # exits nonzero. os.kill is trapped, so a numeric fallback fails the test.
    def no_sender_reap(out):
        kernel = FakeKernel()
        mine = kernel.add(12353, starttime=31337)
        ledger = ledger_in(tmp, "12353 31337\n")
        err = io.StringIO()
        with fake_kernel(kernel, real_sender=True), all_senders_gone(), \
                frozen_deadline(), contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(err):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert mine.alive and mine.signals == [], "sleeper signalled without a sender"
        assert rc == 1, "a refusal must not exit 0: exit=%d" % rc
        text = out.getvalue()
        assert "refused=1" in text, text
        assert "reaped=0" in text, text
        assert "unverified=0" in text, text
        assert "sender=unavailable" in text, text
        assert "still_alive=1" in text, text
        assert "refusing to signal" in err.getvalue(), err.getvalue()

    # Missing sender, trim path: same discipline, and the popen is never
    # waited on, because nothing was signalled.
    def no_sender_trim(out):
        kernel = FakeKernel()
        mine = kernel.add(12354, starttime=4040)
        own = [
            population.Spawned(
                FakePopen(waits_are_unexpected=True),
                population.Sleeper(12354, 4040),
            )
        ]
        with fake_kernel(kernel, real_sender=True), all_senders_gone(), \
                contextlib.redirect_stderr(io.StringIO()):
            tally = population.trim(own, 1)
        assert kernel.signals == [], kernel.signals
        assert mine.alive, "trim signalled without a sender"
        assert tally["refused"] == 1 and tally["reaped"] == 0, tally
        out.write("tally=%s" % tally)

    # The hold entry point must report the same refusal as a nonzero exit,
    # since its trim is the other place a recorded pid is signalled.
    def no_sender_hold(out):
        kernel = FakeKernel()
        kernel.add(12401, starttime=11)
        kernel.add(12402, starttime=12)
        pending = [population.Sleeper(12401, 11), population.Sleeper(12402, 12)]
        readings = iter([0, 0, 0])
        hold_ledger = str(Path(tmp) / "hold-ledger")

        def fake_population():
            return next(readings, 1000)

        def fake_start(_ledger):
            sleeper = pending.pop(0)
            return population.Spawned(FakePopen(waits_are_unexpected=True), sleeper)

        with fake_kernel(kernel, real_sender=True), all_senders_gone(), \
                mock.patch.object(population, "population", fake_population), \
                mock.patch.object(population, "start_sleeper", fake_start), \
                mock.patch.object(population.time, "sleep", lambda _s: None), \
                contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(io.StringIO()):
            rc = population.hold(2, 1, 0.01, hold_ledger)
        assert kernel.signals == [], kernel.signals
        assert all(p.alive for p in kernel.procs.values()), "hold trim signalled"
        assert rc == 1, "hold must exit nonzero when its trim refuses: exit=%d" % rc
        text = out.getvalue()
        assert "trim_refused=2" in text, text
        assert "trimmed=0" in text, text

    # A sender that exists but fails at delivery is not a delivery: the line
    # is refused, the count stays at zero and the run exits nonzero.
    def send_failed(out):
        kernel = FakeKernel()
        mine = kernel.add(12355, starttime=505)
        ledger = ledger_in(tmp, "12355 505\n")
        err = io.StringIO()

        def refused_send(_pidfd, _signum):
            raise OSError(errno.EPERM, "Operation not permitted")

        with fake_kernel(kernel, real_sender=True), \
                mock.patch.object(
                    population, "sender", lambda: ("mocked", refused_send)
                ), \
                mock.patch.object(population, "_noted_refusals", set()), \
                frozen_deadline(), contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(err):
            rc = population.reap(ledger)
        assert mine.alive and mine.signals == [], "failed send reported as delivered"
        assert rc == 1, "an undelivered signal must not exit 0: exit=%d" % rc
        text = out.getvalue()
        assert "reaped=0" in text and "refused=1" in text, text
        assert "Operation not permitted" in err.getvalue(), err.getvalue()

    # The C library exports no `syscall` symbol: the lookup raises
    # AttributeError, which must be the same structured refusal as any other
    # missing sender. Reap path: nothing sent, refused=, zero reaped, nonzero
    # exit, and the pidfd the identity check opened is closed again.
    def missing_symbol_reap(out):
        kernel = FakeKernel()
        mine = kernel.add(12356, starttime=313131)
        ledger = ledger_in(tmp, "12356 313131\n")
        opened = []
        err = io.StringIO()
        with fake_kernel(kernel, real_sender=True), \
                mock.patch.object(population, "pin", recording_pin(kernel, opened)), \
                missing_syscall_symbol(), frozen_deadline(), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert mine.alive and mine.signals == [], "sleeper signalled with no syscall symbol"
        assert rc == 1, "a refusal must not exit 0: exit=%d" % rc
        assert len(opened) == 1, opened
        assert_closed(opened[0])
        text = out.getvalue()
        assert "refused=1" in text and "reaped=0" in text, text
        assert "sender=unavailable" in text, text
        assert "still_alive=1" in text, text
        assert "no syscall entry point" in err.getvalue(), err.getvalue()
        assert "was not signalled" in err.getvalue(), err.getvalue()
        assert "Traceback" not in err.getvalue(), err.getvalue()

    # Same missing symbol through hold's trim path: refused, zero reaped, no
    # wait on a process nothing was sent to, and the pin closed.
    def missing_symbol_trim(out):
        kernel = FakeKernel()
        mine = kernel.add(12357, starttime=414141)
        own = [
            population.Spawned(
                FakePopen(waits_are_unexpected=True),
                population.Sleeper(12357, 414141),
            )
        ]
        opened = []
        err = io.StringIO()
        with fake_kernel(kernel, real_sender=True), \
                mock.patch.object(population, "pin", recording_pin(kernel, opened)), \
                missing_syscall_symbol(), contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(err):
            tally = population.trim(own, 1)
        assert kernel.signals == [], kernel.signals
        assert mine.alive, "trim signalled with no syscall symbol"
        assert tally["refused"] == 1 and tally["reaped"] == 0, tally
        assert len(opened) == 1, opened
        assert_closed(opened[0])
        assert "no syscall entry point" in err.getvalue(), err.getvalue()
        out.write("tally=%s" % tally)

    # And through --hold, the other CLI entry point: nonzero exit with the
    # normal refusal summary, no traceback.
    def missing_symbol_hold(out):
        kernel = FakeKernel()
        kernel.add(12403, starttime=21)
        kernel.add(12404, starttime=22)
        pending = [population.Sleeper(12403, 21), population.Sleeper(12404, 22)]
        readings = iter([0, 0, 0])
        hold_ledger = str(Path(tmp) / "missing-symbol-hold-ledger")
        opened = []

        def fake_population():
            return next(readings, 1000)

        def fake_start(_ledger):
            sleeper = pending.pop(0)
            return population.Spawned(FakePopen(waits_are_unexpected=True), sleeper)

        def fake_pin(pid):
            fd = kernel.pin(pid)
            opened.append(fd)
            return fd

        err = io.StringIO()
        with fake_kernel(kernel, real_sender=True), \
                mock.patch.object(population, "pin", fake_pin), \
                missing_syscall_symbol(), \
                mock.patch.object(population, "population", fake_population), \
                mock.patch.object(population, "start_sleeper", fake_start), \
                mock.patch.object(population.time, "sleep", lambda _s: None), \
                contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(err):
            rc = population.hold(2, 1, 0.01, hold_ledger)
        assert kernel.signals == [], kernel.signals
        assert all(p.alive for p in kernel.procs.values()), "hold trim signalled"
        assert rc == 1, "hold must exit nonzero when the symbol is missing: exit=%d" % rc
        text = out.getvalue()
        assert "trim_refused=2" in text, text
        assert "trimmed=0" in text, text
        assert len(opened) == 2, opened
        for fd in opened:
            assert_closed(fd)
        assert "no syscall entry point" in err.getvalue(), err.getvalue()
        assert "Traceback" not in err.getvalue(), err.getvalue()

    # Round 3's kernel control, committed: the number is known and the
    # `syscall` symbol resolves, but the probe answers ENOSYS. Still a
    # structured refusal, still nothing sent, still zero reaped, pin closed.
    def enosys_probe_refuses(out):
        kernel = FakeKernel()
        mine = kernel.add(12359, starttime=515151)
        ledger = ledger_in(tmp, "12359 515151\n")
        opened = []
        err = io.StringIO()
        with fake_kernel(kernel, real_sender=True), \
                mock.patch.object(population, "pin", recording_pin(kernel, opened)), \
                enosys_kernel_probe(), frozen_deadline(), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = population.reap(ledger)
        assert kernel.signals == [], kernel.signals
        assert mine.alive and mine.signals == [], "sleeper signalled after ENOSYS probe"
        assert rc == 1, "a refusal must not exit 0: exit=%d" % rc
        assert len(opened) == 1, opened
        assert_closed(opened[0])
        text = out.getvalue()
        assert "refused=1" in text and "reaped=0" in text, text
        assert "is not implemented on this kernel" in err.getvalue(), err.getvalue()
        out.write("refused=1 reaped=0, ENOSYS probe refused")

    # An interpreter without os.pidfd_open cannot pin at all: refuse, do not
    # fall back to a number, and do not raise at the lookup.
    def no_pidfd_open(out):
        err = io.StringIO()
        with mock.patch.object(os, "pidfd_open", None), \
                mock.patch.object(population, "_noted_refusals", set()), \
                contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(err):
            status, pidfd = population.signal_owned(population.Sleeper(12358, 8))
        assert (status, pidfd) == (population.UNVERIFIED, None), (status, pidfd)
        assert "os.pidfd_open is not available" in err.getvalue(), err.getvalue()
        out.write("status=%s" % status)

    # The chain itself: the interpreter's own wrapper wins, the fallback is a
    # wrapper or the raw syscall, and nothing resolves to a numeric kill.
    def sender_chain(out):
        name, _send = population.sender()
        if callable(getattr(signal, "pidfd_send_signal", None)):
            assert name == "signal.pidfd_send_signal", name
        with mock.patch.object(signal, "pidfd_send_signal", None):
            fallback, _send = population.sender()
        assert fallback == "libc pidfd_send_signal" or fallback.startswith(
            "pidfd_send_signal syscall"
        ), fallback
        out.write("stdlib=%s; without it=%s" % (name, fallback))

    # The syscall number is resolved by architecture and probed: an unknown
    # machine gets no number, and a number that does not answer EBADF to a
    # negative descriptor is not this syscall.
    def syscall_number(out):
        name, _send = population._syscall_sender()
        assert name.startswith("pidfd_send_signal syscall"), name
        machine = os.uname().machine
        with mock.patch.dict(population.SYS_PIDFD_SEND_SIGNAL, {}, clear=True):
            try:
                population._syscall_sender()
            except population.SenderUnavailable as exc:
                assert "refusing to guess" in str(exc), exc
            else:
                raise AssertionError("an unlisted machine got a number")
        if machine == "x86_64":
            # 425 is io_uring_setup here and answers EFAULT, not EBADF.
            with mock.patch.dict(
                population.SYS_PIDFD_SEND_SIGNAL, {machine: 425}, clear=False
            ):
                try:
                    population._syscall_sender()
                except population.SenderUnavailable as exc:
                    assert "does not behave" in str(exc), exc
                else:
                    raise AssertionError("a foreign syscall number was trusted")
        out.write("%s; unlisted machine refused; wrong number refused" % name)

    # The selftest's own teardown, on the race the reviewer built: the helper
    # hands back an open pidfd for a later row that exits between its identity
    # check and the SIGKILL (gone), after an earlier row's send was accepted
    # (reaped). Every returned pin is the teardown's to close, and the accepted
    # row's exit check must still run before the refused row is asserted. The
    # send hook is the race itself: the later row's process dies at the send,
    # exactly where the kernel would report it gone.
    def teardown_refusal_finishes_waits(out):
        kernel = FakeKernel()
        first = kernel.add(12360, starttime=606060)
        exiting = kernel.add(12361, starttime=616161)
        opened = []
        waited = []
        polled = set()
        real_send = kernel.send_owned
        real_exited = kernel.exited

        def exit_at_send(pidfd, pid):
            if pid == exiting.pid:
                kernel.procs[pid].alive = False
                raise ProcessLookupError(errno.ESRCH, "gone before the send")
            return real_send(pidfd, pid)

        def wait(pidfd):
            # The accepted row reports "not exited yet" once, so a teardown that
            # skipped its wait loop cannot pass this control.
            waited.append(pidfd)
            if pidfd in polled:
                return real_exited(pidfd)
            polled.add(pidfd)
            return False

        rows = [(first.pid, 606060), (exiting.pid, 616161)]
        with fake_kernel(kernel), \
                mock.patch.object(population, "pin", recording_pin(kernel, opened)), \
                mock.patch.object(population, "send_owned", exit_at_send), \
                mock.patch.object(population, "exited", wait), \
                mock.patch.object(
                    os, "kill", side_effect=AssertionError("numeric kill attempted")
                ):
            try:
                teardown_owned_sleepers(rows)
            except AssertionError as error:
                message = str(error)
            else:
                raise AssertionError("a gone row slipped through the teardown")
        assert "gone at pid %d" % exiting.pid in message, message
        assert len(opened) == 2, opened
        for fd in opened:
            assert_closed(fd)
        assert waited == [opened[0], opened[0]], (waited, opened)
        assert first.signals == [SIGKILL] and not first.alive, first.signals
        assert not exiting.alive and exiting.signals == [], exiting.signals
        assert kernel.signals == [(first.pid, SIGKILL)], kernel.signals
        out.write(
            "gone row refused after %d poll(s); both pins closed; earlier row reaped"
            % (len(waited),)
        )

    check("recycled successor gets no signal", recycled)
    check("own live sleeper reaped", owned)
    check("legacy bare-pid ledger untouched", legacy)
    check("missing pid reported gone", missing)
    check("non-sleeper identity refused", not_a_sleeper)
    check("no pidfd means no signal", unpinnable)
    check("hold trim keeps identity discipline", trim)
    check("missing sender refuses reap", no_sender_reap)
    check("missing sender refuses trim", no_sender_trim)
    check("missing sender fails --hold closed", no_sender_hold)
    check("failed send is not a reap", send_failed)
    check("missing syscall symbol refuses reap", missing_symbol_reap)
    check("missing syscall symbol refuses trim", missing_symbol_trim)
    check("missing syscall symbol fails --hold closed", missing_symbol_hold)
    check("ENOSYS probe refuses the syscall layer", enosys_probe_refuses)
    check("no pidfd_open refuses without a lookup error", no_pidfd_open)
    check("sender chain has no numeric fallback", sender_chain)
    check("syscall number resolved and probed", syscall_number)
    check(
        "teardown finishes waits and closes every returned pin",
        teardown_refusal_finishes_waits,
    )
    shutil.rmtree(tmp, ignore_errors=True)
    if failures:
        print("\n%d mocked control(s) FAILED" % len(failures))
        return 1
    print("\nall mocked controls passed")
    return 0


# --------------------------------------------------------------------------
# Live smoke: real sleepers, one real control process, no PID reuse required.
# --------------------------------------------------------------------------
def read_stat(pid):
    try:
        stat = Path("/proc/%d/stat" % pid).read_bytes()
    except OSError:
        return None
    return stat


def starttime_of(pid):
    stat = read_stat(pid)
    if stat is None:
        return None
    return int(stat[stat.rfind(b")") + 1:].split()[19])


def cmdline_of(pid):
    try:
        return Path("/proc/%d/cmdline" % pid).read_bytes()
    except OSError:
        return b""


def wait_gone(pids, timeout=5.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        left = [p for p in pids if Path("/proc/%d" % p).exists()]
        if not left:
            return []
        time.sleep(0.05)
    return [p for p in pids if Path("/proc/%d" % p).exists()]


def stat_state(pid):
    """Kernel state letter from /proc/<pid>/stat, or None."""
    stat = read_stat(pid)
    if stat is None:
        return None
    return stat[stat.rfind(b")") + 1:].split()[0]


def teardown_owned_sleepers(rows, timeout=5.0):
    """SIGKILL ledger sleepers through pins taken before their identity check.

    `rows` are the `(pid, starttime)` pairs the helper wrote to its ledger.
    Each goes through the helper's own signal_owned(), which opens the pidfd
    first and only then re-reads the recorded start time and command line: a
    sleeper that exits between that check and the signal is merely found gone,
    its number is never signalled, and every signal is bound to the pinned
    process.

    A pidfd the helper hands back belongs to this teardown from the moment it
    arrives, whatever the status: it is registered before any assertion can
    fire and closed on every exit path. Statuses are collected first, then the
    accepted sends are waited on for exit — a readable pidfd means the process
    behind it exited, which a later owner of the number cannot fake — and only
    then is a row asserted. A refused row therefore cannot abort the exit
    check of an earlier accepted one, and cannot leak its own pin either.
    Returns nothing; raises AssertionError unless every sleeper was killed and
    is gone.
    """
    held = []  # (pid, start, status, pidfd) for every row the helper answered
    try:
        for pid, start in rows:
            sleeper = population.Sleeper(pid, start)
            status, pidfd = population.signal_owned(sleeper)
            # Owned or not, a pin handed back is closed here: register it
            # before any assertion below can abort this teardown.
            held.append((pid, start, status, pidfd))

        pending = [
            row for row in held if row[2] == population.REAPED and row[3] is not None
        ]
        deadline = time.monotonic() + timeout
        while pending and time.monotonic() < deadline:
            pending = [row for row in pending if not population.exited(row[3])]
            if pending:
                time.sleep(0.05)

        problems = []
        for pid, start, status, pidfd in held:
            if status != population.REAPED:
                problems.append(
                    "teardown refused a row it still owned: %s at pid %d"
                    % (status, pid)
                )
            elif pidfd is None:
                problems.append("no pin handed back for pid %d" % pid)
        if pending:
            problems.append(
                "teardown left sleepers running: %r"
                % ([(pid, start) for pid, start, _status, _fd in pending],)
            )
        assert not problems, "; ".join(problems)
    finally:
        for _pid, _start, _status, pidfd in held:
            if pidfd is not None:
                os.close(pidfd)
    for pid, start, _status, _pidfd in held:
        seen = starttime_of(pid)
        # No entry, or a different start time: the number is unused now or
        # belongs to somebody else. A zombie keeps both, but the pidfd above is
        # how we know it exited, and a corpse is no successor to signal.
        if seen == start:
            assert stat_state(pid) == b"Z", (
                "recorded identity %d %d is live" % (pid, start)
            )


def helper(*args):
    return subprocess.run(
        [sys.executable, str(HELPER)] + list(args),
        capture_output=True,
        text=True,
    )


def run_live():
    tmp = tempfile.mkdtemp(prefix="io-rates-live-")
    ledger = str(Path(tmp) / "ledger")
    control = subprocess.Popen(
        ["sleep", "600"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    failures = []

    def check(name, fn):
        try:
            detail = fn()
        except AssertionError as e:
            failures.append(name)
            print("FAIL %s: %s" % (name, e))
        else:
            print("ok   %s: %s" % (name, detail))

    try:
        control_start = starttime_of(control.pid)
        assert control_start is not None, "control did not start"

        def spawn_cli():
            res = helper("--spawn", "8", "--pidfile", ledger)
            assert res.returncode == 0, res.stderr
            assert "spawned=8" in res.stdout, res.stdout
            rows = [ln.split() for ln in Path(ledger).read_text().splitlines()]
            assert len(rows) == 8, rows
            for pid, start in rows:
                assert starttime_of(int(pid)) == int(start), (
                    "ledger start time does not match /proc for %s" % pid
                )
            return "8 sleepers, ledger carries pid + start time"

        check("spawn through the CLI records identity", spawn_cli)

        rows = [ln.split() for ln in Path(ledger).read_text().splitlines()]
        pids = [int(r[0]) for r in rows]

        # One sleeper exits on its own before --reap: the classic stale entry.
        # Its number is signalled only through a pin, never by number alone.
        victim = pids[0]
        teardown_owned_sleepers([(victim, int(rows[0][1]))])
        assert wait_gone([victim]) == [], "victim did not exit"

        # A live unrelated control process, with a ledger line whose start
        # time is stale: exactly the shape of a reused pid, without waiting
        # for the kernel to hand one out.
        with Path(ledger).open("a") as f:
            f.write("%d %d\n" % (control.pid, control_start - 1))

        state = {}

        def reap_them():
            res = helper("--reap", "--pidfile", ledger)
            state["rc"] = res.returncode
            state["out"] = res.stdout.strip()
            assert res.returncode == 0, (res.returncode, res.stdout, res.stderr)
            text = res.stdout
            assert "reaped=7" in text, text
            assert "gone=1" in text, text
            assert "recycled=1" in text, text
            assert "refused=0" in text, text
            assert "unverified=0" in text, text
            assert "still_alive=0" in text, text
            assert "sender=" in text and "unavailable" not in text, text
            return text

        check("--reap reaps own sleepers, refuses the stale line", reap_them)

        def mechanism():
            name = population.sender_name()
            assert "pidfd_send_signal" in name, name
            assert ("sender=%s" % name) in state["out"], (state["out"], name)
            return "delivery here goes through %s" % name

        check("run reports the fd-bound sender it used", mechanism)

        def sleepers_gone():
            left = wait_gone(pids)
            assert left == [], "sleepers survived: %r" % (left,)
            return "all 8 helper pids gone from /proc"

        check("own sleepers are gone", sleepers_gone)

        def control_untouched():
            assert control.poll() is None, "control process was signalled"
            assert starttime_of(control.pid) == control_start, "control identity moved"
            assert cmdline_of(control.pid) == b"sleep\x00600\x00", (
                cmdline_of(control.pid)
            )
            return "unrelated control pid %d alive, same start time, cmdline intact" % (
                control.pid,
            )

        check("unrelated control process untouched", control_untouched)

        # Live hold-trim path: two real sleepers, one real stale line.
        def live_trim():
            trim_ledger = str(Path(tmp) / "trim-ledger")
            with open(trim_ledger, "a") as f:
                a = population.start_sleeper(f)
                b = population.start_sleeper(f)
            stale = population.Spawned(
                FakePopen(waits_are_unexpected=True),
                population.Sleeper(control.pid, control_start - 1),
            )
            tally = population.trim([stale, a, b], 3)
            assert tally["reaped"] == 2, tally
            assert tally["recycled"] == 1, tally
            assert wait_gone([a.sleeper.pid, b.sleeper.pid]) == [], "trim survivors"
            assert control.poll() is None, "trim signalled the control"
            return "trim reaped 2 real sleepers, refused the control: %s" % tally

        check("hold trim kills only real sleepers", live_trim)

        # The fallback that replaced the numeric kill, live: with the stdlib
        # and libc wrappers removed, a real sleeper still dies through the raw
        # syscall — and no numeric kill is available to reach anything else.
        def forced_syscall():
            path = str(Path(tmp) / "syscall-ledger")
            with open(path, "a") as f:
                born = population.start_sleeper(f)

            def absent():
                raise population.SenderUnavailable("forced absent")

            ctypes_libc = mock.patch.object(population, "_libc_sender", absent)
            stdlib = mock.patch.object(signal, "pidfd_send_signal", None)
            numeric = mock.patch.object(
                os, "kill", side_effect=AssertionError("numeric kill attempted")
            )
            with ctypes_libc, stdlib, numeric:
                kind = population.sender_name()
                status, pidfd = population.signal_owned(born.sleeper)
            assert status == population.REAPED, status
            assert kind.startswith("pidfd_send_signal syscall"), kind
            assert pidfd is not None, "no fd returned for the exit check"
            os.close(pidfd)
            rc = born.popen.wait(timeout=5)
            assert rc == -SIGKILL, rc
            assert wait_gone([born.sleeper.pid]) == [], "syscall target survived"
            return "%s delivered; child exited %d" % (kind, rc)

        check("raw syscall delivers SIGKILL to a real owned sleeper", forced_syscall)

        # Fail closed, live: the same real sleeper, with no sender at all.
        def live_refusal():
            path = str(Path(tmp) / "refusal-ledger")
            with open(path, "a") as f:
                born = population.start_sleeper(f)
            opened = []
            with mock.patch.object(
                population, "pin", recording_pin(population, opened)
            ), all_senders_gone():
                status, pidfd = population.signal_owned(born.sleeper)
            # The process behind the fd is still our live sleeper, and the
            # refusal closed the pin instead of handing it back.
            assert status == population.REFUSED, status
            assert pidfd is None, "a refusal handed back its pin: %r" % (pidfd,)
            assert len(opened) == 1, opened
            assert_closed(opened[0])
            assert born.popen.poll() is None, "a refused sleeper died anyway"
            born.popen.kill()
            assert born.popen.wait(timeout=5) == -SIGKILL
            return "%s with no sender; pin closed, sleeper left alive" % (status,)

        check("missing sender leaves a real sleeper alive", live_refusal)

        # The missing-syscall-symbol path through both CLI entry points, in a
        # child process (the libc lookup is injected there): nonzero exit, the
        # normal refusal summary, no traceback, and every opened pidfd closed.
        def missing_symbol_cli():
            probe = Path(tmp) / "missing_symbol_cli.py"
            probe.write_text(
                MISSING_SYMBOL_CLI.replace("__HELPER__", repr(str(HELPER)))
            )

            reap_ledger = str(Path(tmp) / "cli-reap-ledger")
            with open(reap_ledger, "a") as f:
                born = population.start_sleeper(f)
            res = subprocess.run(
                [sys.executable, str(probe), "reap", reap_ledger],
                capture_output=True,
                text=True,
            )
            assert res.returncode == 1, (res.returncode, res.stdout, res.stderr)
            assert "Traceback" not in res.stderr, res.stderr
            assert "refused=1" in res.stdout and "reaped=0" in res.stdout, res.stdout
            assert "still_alive=1" in res.stdout, res.stdout
            assert "sender=unavailable" in res.stdout, res.stdout
            assert "no syscall entry point" in res.stderr, res.stderr
            assert "pidfds_opened=1 pidfds_closed=1" in res.stdout, res.stdout
            assert born.popen.poll() is None, "a refused sleeper died anyway"
            born.popen.kill()
            assert born.popen.wait(timeout=5) == -SIGKILL

            hold_ledger = str(Path(tmp) / "cli-hold-ledger")
            res = subprocess.run(
                [sys.executable, str(probe), "hold", hold_ledger],
                capture_output=True,
                text=True,
            )
            assert res.returncode == 1, (res.returncode, res.stdout, res.stderr)
            assert "Traceback" not in res.stderr, res.stderr
            assert "trim_refused=2" in res.stdout, res.stdout
            assert "trimmed=0" in res.stdout, res.stdout
            assert "spawned_total=2" in res.stdout, res.stdout
            assert "sender=unavailable" in res.stdout, res.stdout
            assert "pidfds_opened=2 pidfds_closed=2" in res.stdout, res.stdout
            left = []
            pairs = []
            for line in Path(hold_ledger).read_text().splitlines():
                parts = line.split()
                assert len(parts) == 2, line
                pid, start = int(parts[0]), int(parts[1])
                assert starttime_of(pid) == start, "not our spawned sleeper: %s" % line
                pairs.append((pid, start))
                left.append(pid)
            assert len(left) == 2, left
            assert wait_gone(left, timeout=0.0) == left, "refused sleepers vanished"
            # Teardown keeps the helper's identity discipline: each pidfd is
            # taken before the start time is re-read and the SIGKILL goes
            # through it, so a sleeper that exits in between cannot hand its
            # number to a successor this run would then signal.
            teardown_owned_sleepers(pairs)
            return "reap refused=1 reaped=0 exit=1; hold trim_refused=2 exit=1; pins closed"

        check("missing syscall symbol fails both CLI paths closed", missing_symbol_cli)
    finally:
        if control.poll() is None:
            control.kill()
            control.wait(timeout=5)
        shutil.rmtree(tmp, ignore_errors=True)

    if failures:
        print("\n%d live control(s) FAILED: %s" % (len(failures), ", ".join(failures)))
        return 1
    print("\nall live controls passed")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--live", action="store_true")
    args = ap.parse_args()
    return run_live() if args.live else run_mocked()


if __name__ == "__main__":
    sys.exit(main())
