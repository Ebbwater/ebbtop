#!/usr/bin/env python3
"""Controls for io_rates_population.py's cleanup identity (issue #106, U3-03).

The helper records `<pid> <starttime>` per sleeper and refuses to signal a
number it can no longer prove it started. These controls pin that behaviour
down in the two ways that matter:

  default (mocked)  a fake /proc, a fake pidfd table and a signal log. Nothing
                    is started and no signal leaves the process, so the
                    recycled-pid case can be constructed exactly: the recorded
                    sleeper is gone and an unrelated process owns its number.
                    This is the mocked form of the reviewer's stale-ledger
                    fixture.

  --live            real `sleep` children of this host: `--spawn` through the
                    CLI, one sleeper killed out from under the ledger, one
                    ledger line pointing at a live unrelated control process
                    with a stale start time, then `--reap`. The control must
                    still be running afterwards, the helper's own sleepers must
                    be gone, and the recycled line must be reported as
                    recycled rather than reaped. `--live` also trims two real
                    sleepers through hold's trim path.

Run:  python3 io_rates_population_selftest.py          # mocked, no processes
      python3 io_rates_population_selftest.py --live   # real sleepers + control

Both exit non-zero on the first failed assertion.
"""
import argparse
import contextlib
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
def fake_kernel(kernel):
    with (
        mock.patch.object(population, "pin", kernel.pin),
        mock.patch.object(population, "proc_starttime", kernel.proc_starttime),
        mock.patch.object(population, "is_sleeper", kernel.is_sleeper),
        mock.patch.object(population, "send_owned", kernel.send_owned),
        mock.patch.object(population, "exited", kernel.exited),
    ):
        yield kernel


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

    check("recycled successor gets no signal", recycled)
    check("own live sleeper reaped", owned)
    check("legacy bare-pid ledger untouched", legacy)
    check("missing pid reported gone", missing)
    check("non-sleeper identity refused", not_a_sleeper)
    check("no pidfd means no signal", unpinnable)
    check("hold trim keeps identity discipline", trim)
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
        victim = pids[0]
        os.kill(victim, SIGKILL)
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
            assert "unverified=0" in text, text
            assert "still_alive=0" in text, text
            return text

        check("--reap reaps own sleepers, refuses the stale line", reap_them)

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
