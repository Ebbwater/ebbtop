# Per-process IO rate evidence (issue #106)

Three read-only scripts and one runner that produce the numbers quoted in
[`docs/issue-106-io-rates-wire.md`](../../../docs/issue-106-io-rates-wire.md).
Nothing here installs, upgrades, restarts or reconfigures an agent: the runner
starts its own instance on an alternate port with its own state directory, and
prints the installed unit's `MainPID`/`NRestarts` before and after so the two
cannot be confused.

No third-party Python packages: the WebSocket client and the protobuf decoder
in `io_rates_wire_probe.py` are standard library only, because the point is to
read the served frames without linking the client crate that is under test.

| file | what it does |
|---|---|
| `io_rates_wire_probe.py` | Speaks `get_processes` over the agent's WebSocket, one request in flight, and prints one JSON line per frame: rows, rows carrying read/write rates, the watched pids' rates and their rank in the IO write column, and a summary line. `--out` keeps the frames. |
| `io_rates_writer.py` | A controlled block-layer writer with a stable pid: O_DIRECT 1 MiB blocks throttled to a target MiB/s, so `write_bytes` moves as the process submits IO. Prints only its pid. |
| `io_rates_coverage.py` | Counts how many `/proc/<pid>/io` files the calling context can open, the same way the agent's pass does. Run it inside the packaged directive set to see that unit's visibility, not a shell's. |
| `run.sh` | The whole run: coverage in three contexts, writer + idle peer + pid 1 controls, scratch agent under the packaged directives, 45 wire frames, then `--io-sample` in `io` and `baseline` mode for the pass duration. |
| `io_rates_population.py` | Gives this host a chosen PID population for the cost measurement: `--spawn N`, `--hold MIN:MAX --seconds N` (tops up as the host's own processes finish, removes only its own sleepers), `--reap` (kills the recorded sleepers and verifies none survived). Each sleeper is recorded as `pid starttime`; `--reap` and `--hold`'s trimming open a pidfd for the recorded pid, re-read that start time and the command line, and only then signal through the fd. The fd identifies the process for the signal and for the exit check — it does **not** reserve the number, since Linux recycles a reaped pid whether or not a pidfd is open — so the identity re-read is what makes the target ours, and a number the host has recycled is reported as `recycled=` and never signalled. SIGKILL goes out through `signal.pidfd_send_signal`, else the C library's `pidfd_send_signal`, else the `pidfd_send_signal` syscall resolved for this architecture and probed; there is no numeric `os.kill` fallback. A layer that cannot be resolved — no stdlib wrapper, no `pidfd_send_signal` symbol, a libc without the `syscall` entry point, an unknown architecture, or a kernel that answers the probe with ENOSYS — is reported with its own reason, and with no fd-bound sender at all the helper sends nothing, closes the pidfd it opened, reports `refused=`, leaves the sleeper alive and exits nonzero without a traceback. The summary line names the sender it used (`sender=`). |
| `io_rates_population_selftest.py` | Controls for that identity rule: mocked by default (no process started, no signal sent) and `--live` (real sleepers, one ledger line whose pid now belongs to a live unrelated process that must survive both `--reap` and hold trimming, delivery through the raw syscall, and a refused sleeper left alive). The mocked set removes every sender layer, and separately makes the C library's `syscall` lookup raise `AttributeError`, and proves that reap, hold trim and `--hold` itself send nothing, report `refused=`, count zero reaped, close the pidfd they opened and exit nonzero — with `os.kill` trapped so a numeric fallback fails the control. `--live` runs the missing-symbol case through both CLI entry points in a child process and asserts the same refusal with no traceback and no leaked pidfd. |

```sh
cargo build --release -p ebbtop-agent
BIN=target/release/ebbtop-agent deploy/linux/io-rates-evidence/run.sh
```

The agent's own IO cadence needs two due passes before it can report anything:
the first pass primes the per-pid baseline, the second divides by the elapsed
time. Expect the first frames to carry no rates at all — that is the
first-sample rule, not a fault.

The collector's cost on a loaded host is measured by alternating windows with
the collector on and off inside one agent process; that needs the temporary gate
described in the doc and is not part of this runner.

The cost figure #106 quotes is taken at the ~900-PID population the #95 baseline
used, which this host does not carry on its own. `io_rates_population.py --hold
905:940 --seconds 170` keeps it there for the run and `--reap` removes the pool
afterwards; the pass duration itself still comes from the temporary in-path
timer quoted in the doc, because the claim is about the pass that serves the
frame, not about `--io-sample`.
