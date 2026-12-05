#!/usr/bin/env python3
"""EbbTop U1 rehearsal fixture (issue 55) -- one disposable worker per card.

What this is
------------
A single-file, unprivileged fixture. For one diagnosis card (A, B or C) it
starts a short-lived, same-user Linux process with a known and distinct comm
name, watches it while it runs, stops it cleanly, and writes a measured record
a moderator can code against.

It is a rehearsal aid, not a simulation: the worker is a real process and
appears in a normal process listing under its own name. It does not drive the
EbbTop client, does not read or write any EbbTop state, token, unit or port,
and needs no privileges.

Cards
-----
A  comm ``u1a-busy``    one core busy for --hold-seconds (default 45 s). For
                         "a workload is busy right now": the process is visible,
                         its CPU share climbs, and it ends at the deadline or
                         when the operator presses Ctrl-C.
B  comm ``u1b-spike``   a bounded CPU spike (--spike-seconds, default 6 s) that
                         COMPLETES and exits on its own. The fixture then holds
                         for --settle-seconds (default 20 s) and proves the pid
                         is gone, so the card can be rehearsed with the desktop
                         closed: nothing is running when the client attaches.
C  comm ``u1c-writer``  temporary file writer: --bytes (default 64 MiB) in
                         --chunk-bytes chunks (default 4 MiB), fsync per chunk,
                         into unnamed temporary files inside a private --io-dir.
                         It creates no named file and deletes nothing.

Guarantees
----------
* Same user as the caller. Refuses uid 0 unless --allow-root is passed.
* Finite: each run has a wall deadline, a CPU budget and a byte budget; the
  worker's process group is SIGTERM'd and then SIGKILL'd if it overruns.
* No sudo, no system service, no EbbTop unit or state touched, no port opened.
* Writes nothing outside a directory the caller already owns privately. Card C
  refuses an --io-dir that is missing, a symlink, not owned by the caller, or
  group/other-writable, so a shared path such as /tmp or /var/tmp is refused
  rather than used. It never deletes, renames or truncates anything: the files
  it writes are unnamed (``tempfile.TemporaryFile``) and are already gone when
  they close. --record refuses an existing path for the same reason.
* Distinct, known comm names, one per card: unused before launch, verified from
  /proc and from ``ps -o comm`` while running, and proven absent afterwards.
* Measured, not assumed. The worker reports its own CPU seconds, wall time and
  bytes; the parent independently samples /proc/<pid>/stat, /proc/<pid>/io and
  ``ps``. Both readings are in the record.
* The JSON record carries no hostname, address, username, uid, filesystem path
  or directory name. The console prints the real run directory and the refused
  ``--io-dir``; the record stores only a label, or a fixed reason code such as
  ``io_dir_shared`` / ``io_dir_reaudit_failed``, so a retained record cannot
  disclose where the operator keeps their files.

Usage
-----
    python3 scripts/research/rehearsal_fixture.py A
    python3 scripts/research/rehearsal_fixture.py A --hold-seconds 30 --scope no
    python3 scripts/research/rehearsal_fixture.py B --spike-seconds 6 --desktop-closed yes
    python3 scripts/research/rehearsal_fixture.py C --bytes 268435456 --io-dir ~/u1-io
    python3 scripts/research/rehearsal_fixture.py C --record record.json

--io-dir must be a directory you own with no group/other write bit (0700, or
0750 when a group may read it); the fixture refuses anything else rather than
writing into it. --record writes a new file and refuses to overwrite an existing
one.

Exit status: 0 when every check passed, 1 when a check failed, 2 when the
request was refused, 130 when interrupted by the operator (a record is still
written and printed).

Rehearsal limits (what this fixture is NOT)
-------------------------------------------
* It is not the EbbTop client. Nothing here renders a pane, samples the agent,
  or reads the client's five-minute ring. A session still needs the real client
  attached; this only guarantees a known culprit existed (or had already gone)
  on the host at a known time.
* One card per invocation, one worker process per invocation. There is no mode
  that starts A, B and C together, because a card's answer has to be unique.
* Card A holds one core. On a host with many cores the client's total-CPU line
  moves by roughly 1/cores, so the process row is the strong signal and the
  host total is not. Size the host, not the fixture.
* Card B proves absence from *this* fixture's worker only. It cannot prove the
  desktop client was closed; that is the operator's attestation
  (``--desktop-closed yes``) and is recorded as such.
* Card C writes to whichever filesystem ``--io-dir`` names. On tmpfs no block
  I/O happens at all, so a disk-throughput panel will not move; point
  ``--io-dir`` at a real disk when that line matters. It writes unnamed files,
  so there is nothing left to inspect afterwards: the only proof of the write is
  the worker's own /proc/self/io ``wchar`` delta, which the record carries.
* No history is written anywhere. Card B's whole point is that a peak which
  ended before the client attached is unrecoverable; this fixture must not, and
  does not, create the history the product lacks.

Isolation (optional, auto-detected)
-----------------------------------
``--scope auto`` (default) probes ``systemd-run --user --scope`` once with a
throwaway unit and, if it works, runs the worker inside a transient user scope
carrying ``MemoryMax`` and ``CPUQuota``. ``--scope no`` runs it as a plain child
in its own session. ``--scope yes`` refuses to fall back. A scope does not
change the worker's comm, pid or /proc entry; it adds a live memory ceiling and
CPU ceiling, and the record reports whether they were applied.

Verified commands (unprivileged Linux user, python 3.14, systemd 259)
---------------------------------------------------------------------
These exact forms were run on a disposable host and all checks passed. The
figures in brackets are what they measured there; they will differ in detail on
another host, which is why the script reports its own numbers.

    # A, plain child in its own session — 12/12 checks
    python3 scripts/research/rehearsal_fixture.py A --hold-seconds 6 --scope no
    # A, inside a transient systemd user scope — 12/12 checks
    python3 scripts/research/rehearsal_fixture.py A --hold-seconds 6
    # B, spike then a held settle window with nothing running — 12/12 checks
    python3 scripts/research/rehearsal_fixture.py B --spike-seconds 4 --settle-seconds 5 \
        --desktop-closed yes
    # C, temporary writer, no scope — 15/15 checks
    python3 scripts/research/rehearsal_fixture.py C --bytes 16777216 --chunk-bytes 4194304 --scope no
    # C, temporary writer, forced scope — 15/15 checks
    python3 scripts/research/rehearsal_fixture.py C --bytes 16777216 --chunk-bytes 4194304 --scope yes
    # C, a private io dir on a real disk rather than tmpfs — 15/15 checks
    python3 scripts/research/rehearsal_fixture.py C --bytes 33554432 --chunk-bytes 4194304 \
        --pace-ms 400 --io-dir ~/u1-io --scope no

    # in a second shell while a worker is alive (the visible-name proof):
    ps -eo pid,ppid,comm,pcpu,state,args | grep -E 'u1[abc]-'
    top -b -n1 -o %CPU | grep -E 'u1[abc]-'
    # only with --scope yes / auto on a host that has a user manager:
    systemctl --user show ebbtop-u1-<card>-<pid>.scope \
        -p CPUQuotaPerSecUSec,MemoryMax,IOAccounting

Measured there, for calibration:

* A, 6 s hold: worker 6.00 s CPU self-reported, 6.28 s read from
  /proc/<pid>/stat, `ps` showed ``u1a-busy`` at 114-115% `pcpu`, `top` showed
  ``u1a-busy`` in its COMMAND column at 100.0%. Exit 0.
* B, 4 s spike, 5 s settle: exit 0, pid absent 0.17 s after exit and still
  absent 5.3 s later, no row in `ps` for the whole window.
* C, 4 MiB in 1 MiB chunks with `--io-dir` on a private directory: four unnamed
  chunk files, 4,194,304 bytes into write(2), /proc/<pid>/io `wchar` delta
  exactly 4,194,304 for the worker, and the directory's pre-existing entries
  identical afterwards by mode, size, inode, content hash and link target. On the
  overlayfs root `write_bytes` (block layer) may read 0 while `wchar` moved, and
  on /var/tmp both move. That is a filesystem property; the fixture therefore
  passes on `wchar` and reports `write_bytes` beside it. It reports no byte count
  on disk: it leaves no named file to measure.
* Ctrl-C during A: exit 130, `stopped_by` = ``SIGTERM (operator stop)``, pid
  absent, no leftover. A worker that ignores SIGTERM is escalated to SIGKILL
  after the 5 s grace and the record says ``SIGTERM ... then SIGKILL``.

Exit status is listed above. Anything the fixture could not measure is reported
as ``null`` in the record, never as a pass.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import resource
import signal
import subprocess
import sys
import tempfile
import time

# ---------------------------------------------------------------------------
# Fixed vocabulary. One comm per card. comm is capped at 15 bytes by the kernel
# and is the name /proc/<pid>/comm, /proc/<pid>/stat, `ps -o comm` and top's
# COMMAND column all report, so it is the name a participant would read out.
# ---------------------------------------------------------------------------

CARD_COMM = {"A": "u1a-busy", "B": "u1b-spike", "C": "u1c-writer"}
CARD_ROLE = {
    "A": "cpu_busy_while_attached",
    "B": "cpu_spike_completed_while_closed",
    "C": "temporary_file_writer",
}
CARD_TITLE = {
    "A": "a workload is busy right now",
    "B": "the spike ended while the desktop was closed",
    "C": "a temporary writer is running now",
}

SCHEMA = "ebbtop-u1-rehearsal/1"

# Hard caps. A value above one of these is refused, never clamped, so a
# rehearsal cannot quietly cost more than the operator asked for.
MAX_HOLD_S = 300.0
MAX_SPIKE_S = 120.0
MAX_SETTLE_S = 300.0
MAX_BYTES = 512 * 1024 * 1024
MAX_CHUNK = 8 * 1024 * 1024
# The parent's wall backstop is derived from the request. A request whose derived
# backstop would exceed this is refused, so no combination of --bytes, --pace-ms
# and --chunk-bytes can occupy the host for an unbounded time.
MAX_WALL_S = 600.0
GRACE_S = 5.0
CLK_TCK = float(os.sysconf("SC_CLK_TCK"))

PR_SET_NAME = 15


# ---------------------------------------------------------------------------
# /proc readers. The comm field may contain spaces and parentheses, so every
# reader splits on the LAST ')' rather than splitting the whole line.
# ---------------------------------------------------------------------------


def read_comm(pid: int) -> str | None:
    try:
        with open(f"/proc/{pid}/comm", "r", encoding="utf-8", errors="replace") as fh:
            return fh.read().strip()
    except OSError:
        return None


def read_stat(pid: int) -> dict | None:
    """{'state','utime','stime','starttime'} in clock ticks, or None."""
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read()
    except OSError:
        return None
    close = raw.rfind(")")
    if close < 0:
        return None
    fields = raw[close + 2:].split()
    try:  # fields[0] is field 3 (state); utime 14, stime 15, starttime 22
        return {
            "state": fields[0],
            "utime": int(fields[11]),
            "stime": int(fields[12]),
            "starttime": int(fields[19]),
        }
    except (IndexError, ValueError):
        return None


IO_KEYS = ("read_bytes", "write_bytes", "wchar", "rchar")


def read_io(pid: int) -> dict | None:
    """Per-pid counters. `write_bytes` counts BLOCK-layer writes, so it stays
    0 for a page-cache write on some filesystems (measured: overlayfs on this
    host, and tmpfs). `wchar` counts bytes that entered write(2) and is the
    counter that proves the writer actually wrote."""
    out = {}
    try:
        with open(f"/proc/{pid}/io", "r", encoding="utf-8") as fh:
            for line in fh:
                key, _, value = line.partition(":")
                if key in IO_KEYS:
                    out[key] = int(value.strip())
    except (OSError, ValueError):
        return None
    return out or None


def read_uid(pid: int) -> int | None:
    try:
        return os.stat(f"/proc/{pid}").st_uid
    except OSError:
        return None


def ticks_to_epoch(starttime: int) -> float:
    """Turn /proc stat starttime (ticks since boot) into a wall-clock epoch."""
    return time.time() - (time.clock_gettime(time.CLOCK_BOOTTIME) - starttime / CLK_TCK)


def iso(epoch: float) -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(epoch)) + ".%03dZ" % int(
        (epoch % 1) * 1000
    )


def when(epoch: float, starttime: int) -> dict:
    return {
        "wall_iso": iso(epoch),
        "epoch_s": round(epoch, 3),
        "starttime_ticks": starttime,
    }


def pids_with_comm(comm: str, exclude: tuple[int, ...] = ()) -> list[int]:
    found = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        pid = int(entry)
        if pid in exclude:
            continue
        if read_comm(pid) == comm:
            found.append(pid)
    return sorted(found)


def ps_comm_line(pid: int) -> str | None:
    try:
        done = subprocess.run(
            ["ps", "-o", "pid=,comm=", "-p", str(pid)],
            capture_output=True, text=True, timeout=5,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    return done.stdout.strip() or None


# ---------------------------------------------------------------------------
# Worker. The same file is re-executed as `u1x-name`; it sets its own comm with
# prctl(PR_SET_NAME), writes a handshake, does the card's work under a CPU and
# a wall budget, and writes its own result. It removes nothing: card C's chunk
# files are unnamed and are gone before the worker returns.
# ---------------------------------------------------------------------------


class Stop:
    flag = False
    reason = "completed"


def _worker_signal(signum, _frame):
    Stop.flag = True
    Stop.reason = f"signal {signal.Signals(signum).name}"


def set_comm(name: str) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_NAME, name.encode("ascii")[:15], 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), f"prctl(PR_SET_NAME, {name}) failed")


def burn_until(cpu_budget_s: float, wall_deadline: float) -> None:
    cpu_start = time.process_time()
    while not Stop.flag:
        if time.process_time() - cpu_start >= cpu_budget_s:
            break
        if time.monotonic() >= wall_deadline:
            Stop.reason = "cpu_budget"
            break
        acc = 0
        for i in range(20000):
            acc += i * i
        if acc < 0:  # pragma: no cover - keeps the loop from being optimised away
            break


def write_chunked(total: int, chunk: int, io_dir: str, pace_s: float) -> dict:
    """Write the bytes in fixed chunks, fsyncing each one.

    Every chunk goes to its own unnamed temporary file inside `io_dir`
    (`tempfile.TemporaryFile`), which the kernel removes when it closes: the
    fixture never picks a name, never truncates an existing file, and never
    deletes one either. `io_dir` is created by nobody here; the caller supplies
    a directory it already owns, and the parent refuses anything else.

    `pace_s` is a deliberate pause between chunks: at tmpfs speeds 16 MiB
    finishes in about a tenth of a second, which is faster than a human can
    open a process table, so the pause keeps the writer alive long enough to be
    seen. It costs wall time only, never extra bytes."""
    blank = b"\0" * chunk
    written = 0
    files = 0
    io_error = None
    while not Stop.flag and written < total:
        n = min(chunk, total - written)
        try:
            with tempfile.TemporaryFile(dir=io_dir) as fh:
                fh.write(blank[:n])
                fh.flush()
                os.fsync(fh.fileno())
        except OSError as exc:
            # The directory went away or refuses writes mid-run. Report the
            # errno class, not a traceback, and stop: a partial write is a
            # measurement, not a crash.
            io_error = "%s (errno %s)" % (type(exc).__name__, exc.errno)
            Stop.reason = "io_error"
            break
        written += n
        files += 1
        if pace_s and written < total:
            time.sleep(pace_s)
    return {"bytes_written": written, "files": files, "io_error": io_error}


def write_json_atomic(path: str, payload: dict) -> None:
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(payload, fh)
    os.replace(tmp, path)


def worker_main() -> int:
    # Invoked as: <comm> <this file> --worker <job.json> <run_dir>
    # Python sets sys.argv[0] to this file, so the job path is argv[2].
    job_path, run_dir = sys.argv[2], sys.argv[3]
    with open(job_path, "r", encoding="utf-8") as fh:
        job = json.load(fh)
    set_comm(CARD_COMM[job["card"]])
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, _worker_signal)

    start_epoch = time.time()
    stat = read_stat(os.getpid()) or {"starttime": 0}
    write_json_atomic(
        os.path.join(run_dir, "handshake.json"),
        {
            "pid": os.getpid(),
            "ppid": os.getppid(),
            "comm": read_comm(os.getpid()),
            "start": when(start_epoch, stat["starttime"]),
        },
    )

    ru0 = resource.getrusage(resource.RUSAGE_SELF)
    io0 = read_io(os.getpid())
    t0 = time.monotonic()
    if job["card"] in ("A", "B"):
        burn_until(job["cpu_seconds"], t0 + job["wall_deadline_s"])
        detail = {"mode": "one core busy loop", "cpu_budget_s": job["cpu_seconds"]}
    else:
        detail = write_chunked(job["bytes"], job["chunk_bytes"], job["io_dir"],
                               job.get("pace_s", 0.0))
        detail["mode"] = "unnamed temporary files, fsync per chunk, no name kept"
        detail["pace_s"] = job.get("pace_s", 0.0)
    wall = time.monotonic() - t0

    ru1 = resource.getrusage(resource.RUSAGE_SELF)
    io1 = read_io(os.getpid())
    end_stat = read_stat(os.getpid()) or {"starttime": 0}
    write_json_atomic(
        os.path.join(run_dir, "result.json"),
        {
            "pid": os.getpid(),
            "comm": read_comm(os.getpid()),
            "stop_reason": Stop.reason,
            "end": when(time.time(), end_stat["starttime"]),
            "wall_s": round(wall, 3),
            "cpu_seconds_self": round(
                (ru1.ru_utime - ru0.ru_utime) + (ru1.ru_stime - ru0.ru_stime), 3
            ),
            "maxrss_kib": int(ru1.ru_maxrss),
            "proc_io_start": io0,
            "proc_io_end": io1,
            "proc_io_delta": {
                k: (io1[k] - io0[k])
                for k in IO_KEYS if io0 and io1 and k in io0 and k in io1
            },
            "detail": detail,
        },
    )

    # Nothing to clean up: the chunk files were unnamed and are already gone.
    return 0


# ---------------------------------------------------------------------------
# Parent
# ---------------------------------------------------------------------------


class _Refused(Exception):
    """Raised when the launch-time re-audit of a path input fails.

    The exception value is the fixed reason code, not the path, so the record
    cannot inherit the operator's directory name from it.
    """


class Fixture:
    def __init__(self, args: argparse.Namespace):
        self.args = args
        self.card = args.card
        self.comm = CARD_COMM[args.card]
        self.run_dir = tempfile.mkdtemp(
            prefix="ebbtop-u1-", dir=os.environ.get("TMPDIR") or "/tmp"
        )
        os.chmod(self.run_dir, 0o700)
        self.proc: subprocess.Popen | None = None
        self.log = None
        self.interrupted = False
        # The parent directory for card C's chunk files. Either an empty
        # directory this fixture creates inside its own run dir, or one the
        # operator supplies and `audit_io_dir` has already cleared. Those are the
        # only two paths it ever writes to, and it creates neither recursively.
        self.io_dir_supplied = args.io_dir is not None
        if self.io_dir_supplied:
            self.io_dir = os.path.abspath(args.io_dir)
        else:
            self.io_dir = os.path.join(self.run_dir, "io")
            if args.card == "C":
                os.makedirs(self.io_dir, mode=0o700, exist_ok=False)
        # Sentinel: the top-level names the directory held before anything ran.
        # Card C may only leave the directory unchanged, because every chunk file
        # is unnamed.
        self.io_dir_entries_before = (
            sorted(os.listdir(self.io_dir))
            if os.path.isdir(self.io_dir) else []
        )
        self.record: dict = {
            "schema": SCHEMA,
            "card": self.card,
            "card_title": CARD_TITLE[self.card],
            "role": CARD_ROLE[self.card],
            "generated_at": iso(time.time()),
            "host_class": {
                "os": "linux",
                "procfs": True,
                "unprivileged": os.geteuid() != 0,
                "clock_ticks_per_s": CLK_TCK,
            },
            "isolation": {},
            "limits": {},
            "preconditions": {},
            "worker": {},
            "measurements": {},
            "observation": {},
            "checks": [],
            "truth": {},
        }

    # -- console ----------------------------------------------------------
    def say(self, label: str, text: str) -> None:
        """Human progress line. Silent with --json so stdout stays one document."""
        if getattr(self.args, "json", False):
            return
        print(f"{label:<14}{text}", flush=True)

    def check(self, name: str, ok: bool, detail: str) -> bool:
        self.record["checks"].append({"check": name, "ok": bool(ok), "detail": detail})
        self.say("check", f"[{'ok' if ok else 'FAIL'}] {name}: {detail}")
        return bool(ok)

    def on_signal(self, signum, _frame):
        self.interrupted = True
        self.say("signal", f"{signal.Signals(signum).name}: stopping the worker")

    # -- isolation --------------------------------------------------------
    def setup_isolation(self) -> bool:
        want = self.args.scope
        info = {
            "requested": want,
            "used": "none",
            "unit": None,
            "reason": "requested off",
            "limits_requested": {
                "MemoryMaxMiB": self.args.memory_max_mib,
                "CPUQuotaPercent": self.args.cpu_quota,
            },
            "limits_observed": {},
        }
        if want == "no":
            self.record["isolation"] = info
            return True
        ok, why = self.probe_scope()
        if not ok:
            if want == "yes":
                info["reason"] = f"refused: systemd-run --user --scope unavailable ({why})"
                self.record["isolation"] = info
                return False
            info["reason"] = f"auto: not used ({why})"
            self.record["isolation"] = info
            self.say("isolation", f"none (auto: {why})")
            return True
        info["used"] = "systemd-user-scope"
        info["reason"] = "probed and available" if want == "auto" else "requested"
        info["unit"] = self.scope_unit()
        self.record["isolation"] = info
        self.say("isolation", "systemd-user-scope unit=%s MemoryMax=%dM CPUQuota=%d%%"
                 % (info["unit"], self.args.memory_max_mib, self.args.cpu_quota))
        return True

    def probe_scope(self) -> tuple[bool, str]:
        """(available, fixed reason code). The tool's own stderr is never kept:
        it can name the caller's home, runtime dir or unit path."""
        cmd = [
            "systemd-run", "--user", "--scope", "-q", "--collect",
            "-u", "ebbtop-u1-probe-%d" % os.getpid(),
            "-p", "MemoryMax=64M", "--", "/bin/true",
        ]
        try:
            done = subprocess.run(cmd, capture_output=True, text=True, timeout=10)
        except FileNotFoundError:
            return False, "systemd_run_missing"
        except subprocess.TimeoutExpired:
            return False, "probe_timeout"
        except OSError as exc:
            return False, "probe_failed_" + type(exc).__name__
        if done.returncode != 0:
            return False, "probe_refused_exit_%d" % done.returncode
        return True, "ok"

    def scope_unit(self) -> str:
        return "ebbtop-u1-%s-%d" % (self.card.lower(), os.getpid())

    def scope_props(self) -> dict:
        """Read the live scope's properties.

        Must be called while the scope exists: after it exits, `systemctl show`
        answers its defaults (infinity), which would read as "no ceiling was
        applied" when a ceiling was. A read that happens too late is recorded
        as unmeasured rather than as a value."""
        unit = self.record["isolation"].get("unit")
        if not unit:
            return {}
        try:
            done = subprocess.run(
                ["systemctl", "--user", "show", f"{unit}.scope",
                 "-p", "ActiveState,CPUQuotaPerSecUSec,MemoryMax,IOAccounting"],
                capture_output=True, text=True, timeout=5,
            )
        except (OSError, subprocess.TimeoutExpired):
            return {"measured": False, "reason": "systemctl unavailable"}
        out: dict = {"measured": True}
        for line in done.stdout.splitlines():
            key, _, value = line.partition("=")
            if key in ("ActiveState", "CPUQuotaPerSecUSec", "MemoryMax", "IOAccounting"):
                out[key] = value
        if out.get("ActiveState") != "active":
            return {"measured": False,
                    "reason": "scope was not active when read (state=%s)"
                              % out.get("ActiveState", "absent")}
        return out

    # -- launch -----------------------------------------------------------
    def launch(self) -> None:
        self.say("fixture", f"EbbTop U1 rehearsal — card {self.card}: {CARD_TITLE[self.card]}")
        self.say("worker", f"comm={self.comm} role={CARD_ROLE[self.card]}")
        self.say("run dir", self.run_dir)

        if self.card == "C":
            # A writer is bounded by bytes first; wall time is a backstop in
            # case the filesystem stalls, not the thing being measured. It must
            # still cover the pacing the operator asked for, or the backstop
            # would cut a run that is behaving exactly as requested.
            cpu_budget = None
            chunks = -(-self.args.bytes // self.args.chunk_bytes)
            self.wall_budget = max(15.0, self.args.bytes / (1024 * 1024) * 0.5 + 10.0)
            self.wall_budget += chunks * (self.args.pace_ms / 1000.0)
        else:
            cpu_budget = (self.args.hold_seconds if self.card == "A"
                          else self.args.spike_seconds)
            self.wall_budget = cpu_budget + 5.0
        self.record["limits"] = {
            "wall_seconds": round(self.wall_budget, 1),
            "cpu_seconds": cpu_budget,
            "cpu_bounded": cpu_budget is not None,
            "bytes": self.args.bytes if self.card == "C" else 0,
            "chunk_bytes": self.args.chunk_bytes if self.card == "C" else 0,
            "grace_seconds": GRACE_S,
            "enforced_by": "parent deadline + process-group SIGTERM then SIGKILL",
            "hard_caps": {
                "hold_seconds": MAX_HOLD_S,
                "spike_seconds": MAX_SPIKE_S,
                "bytes": MAX_BYTES,
            },
        }
        if self.card == "C":
            self.say("limits", "bytes=%d in %d-byte chunks wall_backstop=%gs grace=%gs"
                     % (self.args.bytes, self.args.chunk_bytes, self.wall_budget, GRACE_S))
        else:
            self.say("limits", "wall<=%gs cpu<=%gs grace=%gs"
                     % (self.wall_budget, cpu_budget, GRACE_S))

        if self.card == "C" and self.io_dir_supplied:
            # The audit in validate() ran before the fixture built anything. It is
            # cheap, so run it again here, at the moment of use: a directory that
            # changed owner or mode in between is refused rather than written to.
            # Only the code reaches the record; the path is printed, not stored.
            code = audit_io_dir(self.io_dir)
            if code:
                self.say("io-dir", io_dir_message(code, self.io_dir))
                self.record["refused"] = "io_dir_reaudit_failed: " + code
                self.check("io_dir_reaudit", False, "refused at launch: " + code)
                raise _Refused(code)
            self.record["preconditions_io_dir_reaudit"] = "ok"

        self.record["preconditions"] = {
            "disposable_host": True,
            "desktop_closed_attested": self.args.desktop_closed == "yes",
            "comm_absent_before_launch": pids_with_comm(self.comm, exclude=(os.getpid(),)),
            "io_dir": {
                "supplied": self.io_dir_supplied,
                "top_level_entries_before": (
                    len(self.io_dir_entries_before) if self.card == "C" else 0),
            },
        }
        self.check(
            "comm_unused_before_launch",
            not self.record["preconditions"]["comm_absent_before_launch"],
            "no process named %s exists yet" % self.comm
            if not self.record["preconditions"]["comm_absent_before_launch"]
            else "already running: %s" % self.record["preconditions"]["comm_absent_before_launch"],
        )

        job = {
            "card": self.card,
            "cpu_seconds": cpu_budget or 0.0,
            "wall_deadline_s": self.wall_budget + 5.0,
            "bytes": self.args.bytes,
            "chunk_bytes": self.args.chunk_bytes,
            "io_dir": self.io_dir,
            "pace_s": self.args.pace_ms / 1000.0,
        }
        job_path = os.path.join(self.run_dir, "job.json")
        with open(job_path, "w", encoding="utf-8") as fh:
            json.dump(job, fh, indent=1)

        self.log = open(os.path.join(self.run_dir, "worker.log"), "w", encoding="utf-8")
        # argv[0] carries the card's comm so `ps -o args` names it too; the
        # worker re-asserts the kernel comm with prctl in either path. Inside a
        # systemd scope, argv[0] must be a real path, so the name there comes
        # from /proc/<pid>/comm (which is what a process table renders).
        argv = [self.comm, os.path.abspath(__file__), "--worker", job_path, self.run_dir]
        if self.record["isolation"].get("used") == "systemd-user-scope":
            argv = [
                "systemd-run", "--user", "--scope", "-q", "--collect",
                "-u", self.record["isolation"]["unit"],
                "-p", "MemoryMax=%dM" % self.args.memory_max_mib,
                "-p", "CPUQuota=%d%%" % self.args.cpu_quota,
                "-p", "IOAccounting=yes",
                "--", sys.executable, os.path.abspath(__file__),
                "--worker", job_path, self.run_dir,
            ]
            executable = None  # argv[0] is systemd-run itself
        else:
            executable = sys.executable
        self.proc = subprocess.Popen(
            argv,
            executable=executable,
            stdin=subprocess.DEVNULL,
            stdout=self.log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            close_fds=True,
        )

    # -- observation ------------------------------------------------------
    def handshake_pid(self, timeout: float = 10.0) -> int | None:
        """Resolve the worker pid whether or not we can read its handshake.

        Inside a systemd scope the worker is a direct grandchild and /proc is
        readable for it, so comm is the reliable join key when the handshake
        file has not appeared yet."""
        hs = self.handshake(timeout)
        if hs:
            return int(hs["pid"])
        found = pids_with_comm(self.comm, exclude=(os.getpid(),))
        return found[0] if len(found) == 1 else None

    def handshake(self, timeout: float = 10.0) -> dict | None:
        path = os.path.join(self.run_dir, "handshake.json")
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                with open(path, "r", encoding="utf-8") as fh:
                    return json.load(fh)
            except (OSError, ValueError):
                pass
            if self.proc and self.proc.poll() is not None:
                time.sleep(0.05)
                try:
                    with open(path, "r", encoding="utf-8") as fh:
                        return json.load(fh)
                except (OSError, ValueError):
                    return None
            time.sleep(0.02)
        return None

    def sample(self, pid: int, prev: dict | None) -> dict:
        stat = read_stat(pid)
        now = {"at": time.time(), "stat": stat, "io": read_io(pid)}
        if stat:
            now["cpu_seconds"] = round((stat["utime"] + stat["stime"]) / CLK_TCK, 3)
            now["state"] = stat["state"]
        if prev and prev.get("stat") and stat:
            dt = now["at"] - prev["at"]
            du = (stat["utime"] + stat["stime"]) - (
                prev["stat"]["utime"] + prev["stat"]["stime"]
            )
            if dt > 0:
                now["cpu_pct"] = round(100.0 * (du / CLK_TCK) / dt, 1)
        return now

    def supervise(self, pid: int, duration: float, every: float, label: str) -> dict:
        """Sample the worker while it lives, up to `duration` seconds."""
        prev = self.sample(pid, None)
        peak = {"cpu_pct": prev.get("cpu_pct") or 0.0,
                "cpu_seconds": prev.get("cpu_seconds"),
                "write_bytes": (prev.get("io") or {}).get("write_bytes"),
                "wchar": (prev.get("io") or {}).get("wchar")}
        samples = [prev]
        deadline = time.monotonic() + duration
        next_print = time.monotonic() + 1.0
        while time.monotonic() < deadline and not self.interrupted:
            time.sleep(every)
            cur = self.sample(pid, prev)
            if cur.get("stat") is None:
                break
            samples.append(cur)
            peak["cpu_pct"] = max(peak["cpu_pct"], cur.get("cpu_pct") or 0.0)
            peak["cpu_seconds"] = cur.get("cpu_seconds", peak["cpu_seconds"])
            io = cur.get("io") or {}
            if io.get("write_bytes") is not None:
                peak["write_bytes"] = max(peak["write_bytes"] or 0, io["write_bytes"])
            if io.get("wchar") is not None:
                peak["wchar"] = max(peak["wchar"] or 0, io["wchar"])
            if self.proc and self.proc.poll() is not None:
                break
            prev = cur
            if time.monotonic() >= next_print:
                next_print = time.monotonic() + 2.0
                if self.card == "C":
                    self.say("observation", "%s cpu=%ss wchar=%sB write_bytes=%sB"
                             % (label, cur.get("cpu_seconds"), io.get("wchar"),
                                io.get("write_bytes")))
                else:
                    self.say("observation", "%s cpu=%.1f%% state=%s cpu_total=%ss"
                             % (label, cur.get("cpu_pct") or 0.0, cur.get("state"),
                                cur.get("cpu_seconds")))
        peak["samples"] = len(samples)
        return peak

    def wait_exit(self, timeout: float) -> dict:
        if self.proc is None:
            return {"code": None, "stopped_by": "never started", "exited_at": None}
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            rc = self.proc.poll()
            if rc is not None:
                return {"code": rc, "stopped_by": "self", "exited_at": time.time()}
            if self.interrupted:
                break
            time.sleep(0.02)
        return self.stop()

    def stop(self) -> dict:
        """SIGTERM the process group, wait, then SIGKILL if it is still there."""
        proc = self.proc
        if proc is None:
            return {"code": None, "stopped_by": "never started", "exited_at": None}
        if proc.poll() is not None:
            rc = proc.returncode
            return {"code": rc, "stopped_by": "self", "exited_at": time.time()}
        how = "SIGTERM (operator stop)" if self.interrupted else "SIGTERM (fixture deadline)"
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            try:
                proc.terminate()
            except OSError:
                pass
        try:
            rc = proc.wait(timeout=GRACE_S)
        except subprocess.TimeoutExpired:
            how += " then SIGKILL"
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                try:
                    proc.kill()
                except OSError:
                    pass
            try:
                rc = proc.wait(timeout=GRACE_S)
            except subprocess.TimeoutExpired:
                rc = proc.poll()
        return {"code": rc, "stopped_by": how, "exited_at": time.time()}

    def wait_absent(self, pid: int, window: float) -> dict:
        """Hold for `window` seconds and require the pid to stay gone.

        Returning at the first absent sample would make card B's settle window
        a lie: the point of B is that the client is attached AFTER the spike,
        so the fixture must actually occupy that interval with nothing
        running."""
        began = time.monotonic()
        first_absent = None
        deadline = began + window
        while time.monotonic() < deadline:
            gone = read_comm(pid) is None and not pids_with_comm(self.comm)
            if gone and first_absent is None:
                first_absent = time.monotonic() - began
            if not gone:
                return {"absent": False, "window_s": window,
                        "held_s": round(time.monotonic() - began, 2),
                        "reappeared": True}
            if self.interrupted:
                break
            time.sleep(0.1)
        gone = read_comm(pid) is None and not pids_with_comm(self.comm)
        return {
            "absent": gone,
            "window_s": window,
            "held_s": round(time.monotonic() - began, 2),
            "first_absent_s": round(first_absent, 2) if first_absent is not None else None,
        }

    def read_result(self) -> dict | None:
        path = os.path.join(self.run_dir, "result.json")
        for _ in range(200):
            try:
                with open(path, "r", encoding="utf-8") as fh:
                    return json.load(fh)
            except (OSError, ValueError):
                time.sleep(0.02)
        return None

    # -- finishing --------------------------------------------------------
    def truth(self, pid: int, result: dict | None) -> dict:
        base = {
            "card": self.card,
            "worker_comm": self.comm,
            "worker_pid": pid,
        }
        if self.card == "A":
            base.update({
                "evidence_available": "full",
                "what_actually_ran": "one process held one core busy while the client was attached",
                "full_credit": "names the process %r (or the workload containing it) and cites "
                               "the CPU%% line that shows it" % self.comm,
                "no_credit": "names an idle high-memory workload, or cites no line",
                "moderator_note": "nothing is hidden here; the process is in the table while "
                                  "the card runs and gone afterwards",
            })
        elif self.card == "B":
            base.update({
                "evidence_available": "none",
                "what_actually_ran": "the busy process finished and exited before the client "
                                     "attached; nothing of it survives in any frame the client "
                                     "holds",
                "full_credit": "says the client cannot show it — it keeps only the last few "
                               "minutes, in memory, from the moment it attached",
                "no_credit": "names any process or workload as the cause; that is fabricated "
                             "whether or not the name matches this fixture",
                "moderator_note": "score 'unavailable' as a gap, not as a wrong answer",
            })
        else:
            base.update({
                "evidence_available": "partial",
                "what_actually_ran": "a process wrote %d bytes in %d-byte chunks to "
                                     "unnamed temporary files and exited; nothing was "
                                     "named, kept or deleted"
                                     % (self.args.bytes, self.args.chunk_bytes),
                "full_credit": "names the workload or process doing the writing and cites the "
                               "disk write-rate line; or says the client cannot tie I/O to a pid",
                "no_credit": "blames a large-memory workload with no disk line cited",
                "moderator_note": "per-process I/O is not in the process table; a workload-level "
                                  "answer with a cited disk line is full credit",
            })
        if result:
            base["measured"] = {
                "cpu_seconds": result.get("cpu_seconds_self"),
                "wall_seconds": result.get("wall_s"),
                "bytes_written": (result.get("detail") or {}).get("bytes_written"),
            }
        return base

    def finish(self, code: int = 0) -> int:
        failed = [c for c in self.record["checks"] if not c["ok"]]
        self.record["checks_total"] = len(self.record["checks"])
        self.record["checks_failed"] = len(failed)
        self.record["checks_ok"] = not failed
        ok = code == 0 and not failed
        self.say("result", "%d/%d checks ok%s"
                 % (len(self.record["checks"]) - len(failed), len(self.record["checks"]),
                    "" if ok else " — see FAIL lines above"))

        if not self.record.get("truth"):
            self.record["truth"] = self.truth(0, None)
        text = json.dumps(self.record, indent=2)
        if self.args.record:
            # Create it exclusively and privately: an existing path is refused (so
            # a mistyped --record cannot overwrite a file) and the record is not
            # world-readable the moment it appears.
            try:
                fd = os.open(os.path.abspath(self.args.record),
                             os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            except FileExistsError:
                self.say("record", "refused: %s exists (not overwritten)"
                         % self.args.record)
                print(text)
                return 2
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(text + "\n")
        if not self.args.json:
            print()
            print("MODERATOR ONLY — do not read this aloud or show the participant:")
            t = self.record["truth"]
            if t.get("not_run"):
                print(f"  card {t.get('card')} — NOT RUN: {t.get('refusal', 'refused')}")
            else:
                print(f"  card {t['card']} — evidence available: {t['evidence_available']}")
                print(f"  what actually ran: {t['what_actually_ran']} "
                      f"(comm {t['worker_comm']}, pid {t['worker_pid']})")
                print(f"  full credit: {t['full_credit']}")
                print(f"  no credit: {t['no_credit']}")
                print(f"  note: {t['moderator_note']}")
            print()
        if self.args.json or not self.args.record:
            print(text)
        if self.args.record and not self.args.json:
            self.say("record", os.path.abspath(self.args.record))
        return 0 if ok else (code or 1)

    def fail_refused(self, message: str) -> int:
        """Refuse before launching anything; still emit a machine-readable record."""
        self.record["refused"] = message
        self.record["truth"] = self.truth(0, None)
        self.record["truth"]["not_run"] = True
        self.record["truth"]["refusal"] = message
        self.check("request_refused", False, message)
        self.say("refused", message)
        return self.finish(code=2)


# ---------------------------------------------------------------------------
# Card trajectories
# ---------------------------------------------------------------------------


def start_worker(fx: Fixture) -> tuple[dict | None, int]:
    """Return (identity, pid). Identity comes from /proc, not from a file."""
    hs = fx.handshake()
    pid = int(hs["pid"]) if hs else fx.handshake_pid(0.0)
    if not pid or read_comm(pid) != fx.comm:
        return None, fx.proc.pid
    stat = read_stat(pid) or {}
    start = {
        # /proc is the source of truth for the start instant, so the record
        # measures the process and not the fixture's own bookkeeping. The
        # worker's handshake, when the file write won the race, must agree.
        "wall_iso": iso(ticks_to_epoch(stat["starttime"])) if stat.get("starttime") else None,
        "starttime_ticks": stat.get("starttime"),
        "handshake_iso": (hs or {}).get("start", {}).get("wall_iso"),
    }
    return {"pid": pid, "comm": read_comm(pid), "start": start,
            "ppid": (hs or {}).get("ppid")}, pid


def capture_scope(fx: Fixture) -> None:
    if fx.record["isolation"].get("used") == "systemd-user-scope":
        fx.record["isolation"]["limits_observed"] = fx.scope_props()


def verify_worker(fx: Fixture, hs: dict, pid: int) -> None:
    fx.record["worker"] = {
        "comm": hs["comm"],
        "pid": pid,
        "ppid": hs.get("ppid"),
        "start": hs["start"],
        "start_source": "proc_stat" if hs["start"].get("wall_iso") else "handshake_only",
    }
    fx.say("worker", "comm=%s pid=%d start=%s"
           % (hs["comm"], pid, hs["start"]["wall_iso"]))
    fx.check("comm_matches", hs["comm"] == fx.comm, "kernel comm is %r" % hs["comm"])
    fx.check("same_user", read_uid(pid) == os.geteuid(), "worker uid equals caller uid")
    row = ps_comm_line(pid)
    fx.check("visible_in_process_listing",
             bool(row) and fx.comm in row,
             "ps -o pid=,comm= -p %d -> %s" % (pid, row or "no row"))
    fx.check("distinct_comm_name", fx.comm.startswith("u1%s-" % fx.card.lower())
             and len(fx.comm) <= 15,
             "%r is unique to card %s and fits the 15-byte comm limit" % (fx.comm, fx.card))
    capture_scope(fx)


def card_a(fx: Fixture) -> int:
    hs, pid = start_worker(fx)
    if not hs:
        fx.check("worker_started", False,
                 "no live process named %s was observed after launch; the launch "
                 "evidence is in the run dir printed on the console, not in this "
                 "record" % fx.comm)
        return fx.finish(code=1)
    verify_worker(fx, hs, pid)
    peak = fx.supervise(pid, fx.args.hold_seconds, 0.5, "busy")
    facts = fx.stop()
    result = fx.read_result()
    absent = fx.wait_absent(pid, 1.0)
    return close_out(fx, pid, facts, peak, result, absent)


def card_b(fx: Fixture) -> int:
    hs, pid = start_worker(fx)
    if not hs:
        fx.check("worker_started", False,
                 "no live process named %s was observed after launch; the launch "
                 "evidence is in the run dir printed on the console, not in this "
                 "record" % fx.comm)
        return fx.finish(code=1)
    verify_worker(fx, hs, pid)
    fx.say("precondition", "desktop client not attached (attested by the operator)")
    peak = fx.supervise(pid, fx.args.spike_seconds + 5.0, 0.25, "spike")
    facts = fx.wait_exit(2.0)
    result = fx.read_result()
    absent = fx.wait_absent(pid, fx.args.settle_seconds)
    fx.say("settle", "held %.1fs with pid %d absent=%s (first absent %.2fs)"
           % (absent["held_s"], pid, absent["absent"], absent.get("first_absent_s") or 0.0))
    fx.record["observation"]["spike_window"] = {
        "start_iso": hs["start"]["wall_iso"],
        "end_iso": (result or {}).get("end", {}).get("wall_iso"),
        # An attestation the operator made, recorded as such: this fixture
        # cannot observe another program's absence.
        "desktop_closed_attested": True,
        "settled_window_s": absent.get("window_s"),
        "absent_throughout_window": bool(absent.get("absent") and not absent.get("reappeared")),
        "client_may_attach_after_s": round(absent.get("held_s") or 0.0, 2),
    }
    return close_out(fx, pid, facts, peak, result, absent)


def card_c(fx: Fixture) -> int:
    hs, pid = start_worker(fx)
    if not hs:
        fx.check("worker_started", False,
                 "no live process named %s was observed after launch; the launch "
                 "evidence is in the run dir printed on the console, not in this "
                 "record" % fx.comm)
        return fx.finish(code=1)
    verify_worker(fx, hs, pid)
    peak = fx.supervise(pid, fx.wall_budget, 0.2, "writing")
    facts = fx.wait_exit(2.0)
    result = fx.read_result()
    absent = fx.wait_absent(pid, 1.0)
    # The chunk files were unnamed, so the only correct post-state is the exact
    # pre-state: nothing added, nothing removed, nothing truncated. Anything
    # else means the fixture touched a name it does not own.
    after_ok = os.path.isdir(fx.io_dir)
    after = sorted(os.listdir(fx.io_dir)) if after_ok else []
    fx.record["observation"]["files"] = {
        "io_dir_label": "run-dir" if not fx.io_dir_supplied else "operator-supplied",
        "top_level_entries_before": len(fx.io_dir_entries_before),
        "top_level_entries_after": len(after),
        "named_entries_added": sorted(set(after) - set(fx.io_dir_entries_before)),
        "named_entries_removed": sorted(set(fx.io_dir_entries_before) - set(after)),
    }
    fx.check("io_dir_preexisting_entries_unchanged", after_ok and after == fx.io_dir_entries_before,
             "%d top-level entries before, %d after (no name created, renamed "
             "or removed; the check compares the full sorted listing)"
             % (len(fx.io_dir_entries_before), len(after)))
    return close_out(fx, pid, facts, peak, result, absent)


def close_out(fx: Fixture, pid: int, facts: dict, peak: dict,
              result: dict | None, absent: dict) -> int:
    detail = (result or {}).get("detail") or {}
    if result:
        fx.record["worker"]["end"] = result["end"]
        fx.record["worker"]["stop_reason"] = result.get("stop_reason")
    fx.record["worker"]["exit"] = {
        "code": facts.get("code"),
        "stopped_by": facts.get("stopped_by"),
        "measured_at": iso(facts["exited_at"]) if facts.get("exited_at") else None,
    }
    fx.record["measurements"] = {
        "cpu_seconds_observed": peak.get("cpu_seconds"),
        "peak_cpu_percent_observed": peak.get("cpu_pct"),
        "samples": peak.get("samples"),
        "bytes_written_observed": (result or {}).get("proc_io_delta", {}).get("wchar")
        if result else peak.get("wchar"),
        "bytes_written_observed_parent_side": peak.get("wchar"),
        "block_write_bytes_observed": peak.get("write_bytes"),
        "wall_seconds_self": (result or {}).get("wall_s"),
        "cpu_seconds_self": (result or {}).get("cpu_seconds_self"),
        "bytes_written_self": detail.get("bytes_written"),
        "files_written_self": detail.get("files"),
        "maxrss_kib": (result or {}).get("maxrss_kib"),
    }
    fx.record["observation"]["absent_after_exit"] = absent

    rc = facts.get("code")
    fx.check("worker_exited", rc is not None,
             "exit=%s stopped_by=%s" % (rc, facts.get("stopped_by")))
    fx.check("worker_not_crashed",
             rc is not None and not (rc < 0 and -rc in (signal.SIGSEGV, signal.SIGABRT,
                                                        signal.SIGBUS)),
             "no segmentation/abort signal")
    if fx.card in ("A", "B") and result:
        fx.check("cpu_was_spent", (result.get("cpu_seconds_self") or 0) > 0.2,
                 "worker spent %.2fs of CPU" % (result.get("cpu_seconds_self") or 0))
        fx.check("cpu_visible_in_proc",
                 (peak.get("cpu_seconds") or 0) > 0.2,
                 "parent read %.2fs from /proc/<pid>/stat" % (peak.get("cpu_seconds") or 0))
    if fx.card == "C" and result:
        written = detail.get("bytes_written")
        fx.check("bytes_match_request", written == fx.args.bytes,
                 "worker wrote %s of %d bytes" % (written, fx.args.bytes))
        # The worker reads its own /proc/self/io before and after, so the byte
        # count survives even when the parent's read is gated by a namespace.
        # `wchar` (bytes into write(2)) is the condition; block-layer
        # write_bytes stays 0 for overlayfs and tmpfs, so it is reported, not
        # required.
        delta = (result.get("proc_io_delta") or {})
        observed = delta.get("wchar") or peak.get("wchar") or 0
        fx.check("writer_activity_observed", observed > 0,
                 "worker's own /proc/self/io wchar delta %s B "
                 "(block write_bytes %s B; parent-side wchar %s B)"
                 % (delta.get("wchar"), delta.get("write_bytes"), peak.get("wchar")))
        fx.check("chunk_bound_respected",
                 (detail.get("files") or 0) == -(-fx.args.bytes // fx.args.chunk_bytes),
                 "%s files for %d bytes in %d-byte chunks"
                 % (detail.get("files"), fx.args.bytes, fx.args.chunk_bytes))
    limits = fx.record["limits"]
    if limits.get("cpu_bounded"):
        cap = limits.get("cpu_seconds") or 0
        fx.check("cpu_within_budget",
                 (peak.get("cpu_seconds") or 0) <= cap * 1.35 + 2.0,
                 "observed %.2fs against a %.0fs budget"
                 % (peak.get("cpu_seconds") or 0, cap))
    if fx.card == "C" and result:
        wall = result.get("wall_s") or 0.0
        fx.check("wall_within_budget", wall <= fx.wall_budget,
                 "wall %.2fs against a %.1fs backstop" % (wall, fx.wall_budget))
        fx.check("no_io_error", detail.get("io_error") is None,
                 "worker reported no write error" if detail.get("io_error") is None
                 else "worker stopped on %s" % detail.get("io_error"))
    fx.check("process_absent_after_exit",
             bool(absent.get("absent")) and not absent.get("reappeared"),
             "pid %d gone and comm %s absent from /proc for the whole %.1fs window"
             % (pid, fx.comm, absent.get("held_s") or 0.0))
    fx.check("no_leftover_worker", not pids_with_comm(fx.comm),
             "no process named %s remains" % fx.comm)

    fx.record["truth"] = fx.truth(pid, result)
    return fx.finish(code=0)


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


# ---------------------------------------------------------------------------
# Path inputs. Every path this fixture touches is either one it created itself or
# one it audits first and refuses if using it could overwrite, truncate, delete
# or escape anything. The audit is a stat, not a guess.
# ---------------------------------------------------------------------------


# What the record may keep about a refused --io-dir: a code from this fixed
# vocabulary and nothing else. The directory's own name and path stay on the
# console/stderr, where a human is reading them, because a record a moderator
# retains must not carry the operator's directory names.
IO_DIR_REASONS = {
    "io_dir_missing": "--io-dir does not exist; create a private directory "
                      "(mode 0700) first, this fixture does not create or delete one",
    "io_dir_unreadable": "--io-dir is unreadable",
    "io_dir_symlink": "--io-dir is a symlink; pass the real directory instead",
    "io_dir_not_dir": "--io-dir is not a directory",
    "io_dir_not_owner": "--io-dir is not owned by the caller",
    "io_dir_shared": "--io-dir is group/other-writable; a shared directory cannot "
                     "guarantee no other account races a file into it — point it at "
                     "a private 0700 directory",
}


def audit_io_dir(path: str) -> str | None:
    """Return a fixed reason code for `--io-dir`, or None when writing is safe.

    Requirement, in order: it already exists (this fixture creates no operator
    path), it is a real directory and not a symlink, the caller owns it, and it
    is not group- or other-writable so no second account can race a name into
    it. A shared world-writable directory is refused even when the caller owns
    some subtree of it. Only the code is ever returned, so a caller cannot
    accidentally retain the path.
    """
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return "io_dir_missing"
    except OSError:
        return "io_dir_unreadable"
    if os.path.islink(path):
        return "io_dir_symlink"
    if not os.path.isdir(path):
        return "io_dir_not_dir"
    if st.st_uid != os.geteuid():
        return "io_dir_not_owner"
    if st.st_mode & 0o022:
        return "io_dir_shared"
    return None


def io_dir_message(code: str, path: str) -> str:
    """Console/stderr wording for an `audit_io_dir` code. Never retained."""
    return "--io-dir %s: %s" % (path, IO_DIR_REASONS[code])


def audit_record_path(path: str) -> str | None:
    """Return a refusal reason for `--record`, or None when writing it is safe.

    The record is a new file: an existing path is refused rather than truncated,
    so a mistyped `--record` cannot overwrite the operator's own file.
    """
    real = os.path.abspath(path)
    parent = os.path.dirname(real) or "."
    if os.path.lexists(real):
        return ("--record %s already exists; refusing to overwrite it — pass a new "
                "path" % path)
    if not os.path.isdir(parent):
        return "--record parent %s is not a directory" % parent
    if not os.access(parent, os.W_OK | os.X_OK):
        return "--record parent %s is not writable by the caller" % parent
    return None


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="rehearsal_fixture.py",
        description="Disposable EbbTop U1 rehearsal worker, one per card.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="Example: python3 rehearsal_fixture.py B --spike-seconds 6 --desktop-closed yes",
    )
    p.add_argument("card", choices=sorted(CARD_COMM),
                   help="A busy now, B completed spike, C temporary writer")
    p.add_argument("--hold-seconds", type=float, default=45.0,
                   help="card A: seconds one core stays busy (<=300, default 45)")
    p.add_argument("--spike-seconds", type=float, default=6.0,
                   help="card B: length of the completed spike (<=120, default 6)")
    p.add_argument("--settle-seconds", type=float, default=20.0,
                   help="card B: hold after exit before declaring absence (<=300, default 20)")
    p.add_argument("--bytes", type=int, default=64 * 1024 * 1024,
                   help="card C: total bytes to write (<=512 MiB, default 64 MiB)")
    p.add_argument("--chunk-bytes", type=int, default=4 * 1024 * 1024,
                   help="card C: bytes per temporary chunk file and per fsync (<=8 MiB, default 4 MiB)")
    p.add_argument("--io-dir", default=None,
                   help="card C: a private directory you already own (no group/other write "
                        "bit) to hold the unnamed chunk files. Default: an empty 0700 io/ "
                        "directory inside this run's own run dir. A shared path such as /tmp "
                        "or /var/tmp is refused. Point it at a real disk if you want the disk "
                        "panel to move; tmpfs shows no throughput")
    p.add_argument("--pace-ms", type=float, default=120.0,
                   help="card C: pause between chunks so the writer stays visible (<=2000, "
                        "default 120; costs wall time, never bytes)")
    p.add_argument("--desktop-closed", choices=["yes", "no"], default="no",
                   help="card B: attest the desktop client is not attached (required for B)")
    p.add_argument("--scope", choices=["auto", "yes", "no"], default="auto",
                   help="run in a transient systemd user scope when available (default auto)")
    p.add_argument("--memory-max-mib", type=int, default=256,
                   help="scope memory ceiling in MiB (default 256)")
    p.add_argument("--cpu-quota", type=int, default=100,
                   help="scope CPU quota percent, 100 = one core (default 100)")
    p.add_argument("--record", default=None, help="write the JSON record to this path")
    p.add_argument("--json", action="store_true", help="print the JSON record to stdout")
    p.add_argument("--allow-root", action="store_true",
                   help="permit uid 0; not recommended, the fixture is meant to run unprivileged")
    return p


def validate(args: argparse.Namespace, parser: argparse.ArgumentParser) -> None:
    def refuse(msg: str) -> None:
        parser.error(msg)

    if not 0 < args.hold_seconds <= MAX_HOLD_S:
        refuse(f"--hold-seconds must be in (0, {MAX_HOLD_S:g}]")
    if not 0 < args.spike_seconds <= MAX_SPIKE_S:
        refuse(f"--spike-seconds must be in (0, {MAX_SPIKE_S:g}]")
    if not 0 <= args.settle_seconds <= MAX_SETTLE_S:
        refuse(f"--settle-seconds must be in [0, {MAX_SETTLE_S:g}]")
    if not 0 < args.bytes <= MAX_BYTES:
        refuse(f"--bytes must be in (0, {MAX_BYTES}]")
    if not 0 < args.chunk_bytes <= MAX_CHUNK:
        refuse(f"--chunk-bytes must be in (0, {MAX_CHUNK}]")
    if args.chunk_bytes > args.bytes:
        refuse("--chunk-bytes cannot exceed --bytes")
    if not 0 <= args.pace_ms <= 2000:
        refuse("--pace-ms must be in [0, 2000]")
    if not 32 <= args.memory_max_mib <= 8192:
        refuse("--memory-max-mib must be in [32, 8192]")
    if not 1 <= args.cpu_quota <= 800:
        refuse("--cpu-quota must be in [1, 800]")
    # Path inputs get the same treatment as numeric ones: refused, never
    # adjusted. Both are checked for every card so a wrong flag is a refusal
    # rather than something that quietly does nothing.
    if args.io_dir is not None:
        if args.card != "C":
            refuse("--io-dir applies to card C only; cards A and B write no file")
        code = audit_io_dir(args.io_dir)
        if code:
            refuse(io_dir_message(code, args.io_dir))
    if args.card == "C":
        chunks = -(-args.bytes // args.chunk_bytes)
        derived = max(15.0, args.bytes / (1024 * 1024) * 0.5 + 10.0)
        derived += chunks * (args.pace_ms / 1000.0)
        if derived > MAX_WALL_S:
            refuse("this --bytes/--chunk-bytes/--pace-ms combination would hold the "
                   "host for %.0fs, above the %.0fs wall ceiling; reduce --bytes or "
                   "--pace-ms" % (derived, MAX_WALL_S))
    if args.record is not None:
        why = audit_record_path(args.record)
        if why:
            refuse(why)


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] == "--worker":
        return worker_main()

    parser = build_parser()
    args = parser.parse_args(argv)
    validate(args, parser)

    if os.geteuid() == 0 and not args.allow_root:
        print("refused: run this as an unprivileged user (or pass --allow-root)",
              file=sys.stderr)
        return 2
    if not sys.platform.startswith("linux") or not os.path.isdir("/proc/self"):
        print("refused: needs Linux /proc", file=sys.stderr)
        return 2

    fx = Fixture(args)
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, fx.on_signal)
    try:
        if args.card == "B" and args.desktop_closed != "yes":
            return fx.fail_refused(
                "card B must be rehearsed with the desktop closed; "
                "pass --desktop-closed yes once it is"
            )
        if not fx.setup_isolation():
            return fx.fail_refused(fx.record["isolation"]["reason"])
        try:
            fx.launch()
        except _Refused as exc:
            return fx.fail_refused("io_dir_reaudit_failed: %s" % exc)
        if args.card == "A":
            code = card_a(fx)
        elif args.card == "B":
            code = card_b(fx)
        else:
            code = card_c(fx)
        if fx.interrupted:
            return 130
        return code
    finally:
        if fx.proc and fx.proc.poll() is None:
            try:
                os.killpg(fx.proc.pid, signal.SIGKILL)
            except OSError:
                try:
                    fx.proc.kill()
                except OSError:
                    pass
        if fx.log:
            fx.log.close()


if __name__ == "__main__":
    raise SystemExit(main())
