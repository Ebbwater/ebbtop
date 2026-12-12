# Issue #106 (U3): per-process IO rates on the wire

What the agent serves, what the client renders, and the measurements behind
both. Issue #106 is the wire slice of #57: #57's prototype answer (the `io_rate`
tracker and the `--io-sample` diagnostic) is what this slice serves, at a 5s
cadence, on process rows.

Measured on `k-server`, Linux x86_64, 12 cores, 2026-12-12 02:00-03:10 PST,
load average 4-50. This host's own population is ~420-620 pids and swings by
hundreds as build jobs finish, so the cost measurement holds it at ~908 pids
with idle same-user sleepers — the ~900 the #95 baseline used. The earlier
418-467-pid run is kept as the comparison point rather than scaled.

## What is on the wire

- `Process.io_read_bps` (proto field 9) and `Process.io_write_bps` (field 10),
  `optional uint64`, additive. `Processes` still uses fields 1-3, so field 4
  stays free and nothing was renumbered or reused.
- An agent that predates the fields sends nothing. The client decodes `None`,
  renders an em dash and sums only reported rows into the workload roll-up: no
  decode failure, no session drop, no zero. `unpatched_agent_processes_decode_with_defaults`
  and `io_zero_rate_and_unavailable_rate_are_different_wire_values` pin both
  halves of that (an older agent's rows carry `None`; a readable counter that
  did not move is `Some(0)` and renders `0 B/s`, which is a different claim).
- Both fields are `None` — not zero — for a first sample, a counter that moved
  backwards, a counter the kernel refused, a partially-parsable `io` file, and a
  recycled pid. `io_rate`'s module doc is the authority on why.
- Cadence: at most one collection pass per 5s (`metrics::IO_INTERVAL`), gated on
  the 1s process collect. Between passes the rates from the last due pass are
  re-stamped onto every collect from `AppState::io_rates`, and a due pass
  replaces that held set wholesale. Measured spacing on this host was 5-6s per
  pass, because the pass lands on the first collect after 5s have elapsed; the
  rate divides by the window it actually observed, so a 5.6s window still
  produces a correct bytes-per-second figure.
- Workload roll-ups sum the readable rows only. `group_by_workload_sums_io_rates_when_present`
  pins it (a group whose second member reports no write rate sums the one that
  does), and the roll-up's IO headers say so on hover
  (`Key::HoverWorkloadIo`) in all three locales, so a permission gap reads as a
  floor rather than a total. The process table's IO headers carry the
  block-layer explanation (`Key::IoRateHover`) in all three locales.

## What the client renders

- Both columns exist in the process table and in the workload roll-up: headers
  `Key::ColIoRead` / `Key::ColIoWrite` in en-US, zh-CN and zh-TW, listed in
  `docs/l10n-scope.md`.
- They are gated on the agent as well as on the window. An agent that predates
  fields 9/10 (older than 0.5.0) gets neither IO column, in either table,
  instead of two permanently empty ones: `client::agent_lacks_io_rates`, next
  to the 0.4.1 container-label gate and sharing its strict parse. A version
  this build cannot read — absent, `dev`, a two-part string — is *unknown*,
  never "older": the columns stay and the em dash carries the absence, because
  a current agent must not lose a populated column to an unparseable version.
  Narrow windows still drop the columns for every agent; the gate only ever
  removes them.
- Sortable like CPU and MEM: the header is the sort control, the direction glyph
  is appended to the same string, and both keys default high-first
  (`default_desc`, `default_desc_workload`). Unavailable rates sort as zero so
  the order stays deterministic — the cell still shows an em dash
  (`sort_processes_by_io_rate_treats_unavailable_as_zero`).
- Filterable to exactly the same depth as every other numeric column: the table
  has one text filter, matched against name, user and pid; nothing filters on
  the CPU, MEM or IO numbers. The IO columns behave like their neighbours
  because they are neighbours.
- `None` renders as an em dash (`view::io_rate`), `Some(0)` renders `0 B/s`. The
  two are never conflated, which is what lets the walkthrough above use the idle
  peer as a real zero and pid 1 as a real gap in the same frame. The header
  hover (`Key::IoRateHover`) says the em dash means the rate is *unavailable* —
  the counter could not be read, the process was not yet sampled, or the
  counter reset — because attributing every gap to a permission denial is wrong
  on a current agent in its first window.
- The explanations are not just keys in a table: `io_headers_carry_their_explanations_in_every_locale`
  renders the window in all three locales and asserts, from the AccessKit
  descriptions a screen reader announces, that both roll-up IO headers carry
  `HoverWorkloadIo` and both process-table IO headers carry `IoRateHover`.

## Coverage, and what hardening does to it

`deploy/linux/io-rates-evidence/io_rates_coverage.py` opens `/proc/<pid>/io` the
way the agent's pass does, in three contexts:

| context | stat-readable pids | `/proc/<pid>/io` readable | refused |
|---|---|---|---|
| plain shell (uid 1000) | 430 | 137 | 293 (EACCES) |
| packaged directive set (`NoNewPrivileges`, `MemoryDenyWriteExecute`, `RestrictSUIDSGID`, `RestrictRealtime`) | 431 | 138 | 293 (EACCES) |
| the same set **plus** `ProtectHostname=yes` | 431 | 1 | 430 (EACCES) |

The packaged unit deliberately does not set `ProtectHostname`, and its comment
records why; the kernel's per-pid `io` check is namespace-wide, so that one
directive costs every pid but the agent's own. Nothing here changes the unit:
on a host where an operator has hardened it, the columns go sparse and say
"unavailable", which is the honest rendering.

Two thirds of this host's processes belong to other uids, so about a third of
the process rows carry a rate. That is the expected shape, and it is why the
wire frame's row count and its rate count differ (below).

## Live proof through the served wire path

Scratch agent, its own state directory and token, port 45990, started with
`systemd-run --user` under the packaged directives above; the installed
`ebbtop-agent.service` was never touched (`MainPID=2748744 NRestarts=0` before
and after every run). The agent's process cache TTL was set to the value the
installer writes (500 ms), so each 1s request is a fresh collect.

Controls owned by the same uid as the agent:

- **writer** — `io_rates_writer.py`, O_DIRECT 1 MiB blocks throttled to 20 MiB/s;
- **idle peer** — `sleep 300`, which is readable and does no IO;
- **pid 1** — a row whose counter the agent cannot read.

45 wire frames at 1s (`io_rates_wire_probe.py`, standard library WebSocket and
protobuf decoder, so the client crate under test is not in the loop):

- **rows:** 425-440 per frame; **rows carrying both rates:** 0 for the first 11
  frames, then 130-139. The first due pass only primes the per-pid baseline, so
  the first sample is absent rather than zero — visible on the wire, not just in
  a unit test.
- **writer:** 20.81-21.00 MB/s, **rank 1 of 129-139 in every frame that carried
  any rate at all**.
- **idle peer:** `0` B/s (`Some(0)`, rendered `0 B/s`) and tied at the bottom of
  the ranking (position 129-131 of the 129-139 rows carrying a value) in the
  same frames. It is never absent: the counter was readable and it really did no
  IO.
- **pid 1:** `None` in every frame — the permission gap renders as an em dash,
  never as zero.
- **retained between passes:** the writer's cell holds one value for the five
  frames between passes (e.g. frames 12-17 all read 20814102 B/s), then changes
  on the pass (18: 20940109). That is the wholesale replacement of the held set,
  observed from outside.
- **collect round-trip:** p50 25.8 ms, p95 40.8 ms, max 55.5 ms on this host —
  dominated by the existing process collect, not by the IO pass.

## Pre-I/O agents, on a served connection

The gate is about a real session, not a fixture, so it was run against one.
`v0.4.4` (tag `b911b73`, the release before fields 9/10) is built from a
detached worktree and started as a scratch instance on port 45991, its own
state directory and token, under the same packaged directive set. The wide
client (1200x1000) is then driven from the state a real `App` session filled
over that socket (`live_wide_layout_follows_the_served_agent`, an ignored test
that needs a served agent and says so when it is not given one):

| served agent | rows | `agent_version` | IO headers | cells |
|---|---|---|---|---|
| v0.4.4 | 431 | `0.4.4` | **0** | none painted |
| 0.5.2, filtered to pid 1 (`/proc/1/io` refused) | 617 | `0.5.2` | 4 | 2 em dashes |
| 0.5.2, filtered to a readable idle `sleep` | 617 | `0.5.2` | 4 | `0 B/s` |
| 0.5.2, unfiltered | 617 | `0.5.2` | 4 | 138 rated rows in the state |

Every row above is `conn=Connected` with a version-bearing metrics frame, so
"no IO column" is a healthy session, not a failed one. The filtered runs are
needed because the table sorts CPU-high: the row a claim is about has to be on
screen, so the filter selects it by pid.

The negative control is the same served v0.4.4 session with the gate
neutralised (floor `0.0.0` instead of `0.5.0`): 4 IO headers and 22 em-dash
cells appear — the reviewer's criterion-1 failure, reproduced — and both the
offline `a_pre_io_agent_gets_no_io_columns_in_the_wide_layout` test and the live
one fail on it. With the gate restored, both pass. The test is not vacuous.

## Collector cost on the served path

The number the card asks for is the due pass measured inside the code that
serves the frame, at the ~900-pid population #95 used. This host does not carry
900 pids on its own (418-467 early, ~420-620 later) and its population swings
by hundreds as build jobs end, so the population is synthetic: idle same-user
`sleep` processes, tracked by pid and reaped after the run, with a keeper that
held the total inside [905, 940] for the whole window. The first attempt
spawned once, started at 915 and drifted to ~710 as ~200 host processes exited
mid-run; that run is discarded rather than scaled.

### 1. The due pass timed inside the served path, ~908 pids

Temporary, **not committed**, patch to `metrics::merge_io_rates` — it turns the
pass result into a log line so the duration comes from the code that serves the
frame:

```rust
let (pass, cpu_ns) = {
    let mut tracker = state.io_tracker.lock().await;
    let cpu_start = process_cpu_ns();
    let pass = crate::io_sample::one_pass(&mut tracker, true);
    (pass, process_cpu_ns().saturating_sub(cpu_start))
};
if let Some(path) = std::env::var_os("EBBTOP_U3_PASS_LOG") {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {} {} {} {}", pass.pass_us, pass.pids,
                         pass.io_readable, pass.io_unreadable, cpu_ns);
    }
}
let rates = pass.rates;
```

`process_cpu_ns` sums field 1 of `/proc/self/task/*/schedstat`, so the CPU
figure covers the whole agent process in nanoseconds and does not inherit the
10 ms clock tick.

Scratch agent on port 45992, its own state directory and token, started with
`systemd-run --user` under the packaged directives (`NoNewPrivileges`,
`MemoryDenyWriteExecute`, `RestrictSUIDSGID`, `RestrictRealtime`;
`ProtectHostname` deliberately absent, see the coverage table). The installed
`ebbtop-agent.service` was never touched: `MainPID=2748744 NRestarts=0`, same
`InvocationID`, before and after the run.

28 served passes over 170 s of 1 s polling:

| | median | min | max | mean |
|---|---|---|---|---|
| pids in the pass | **908** | 905 | 911 | — |
| `/proc/<pid>/io` readable | 629 | 626 | 632 | — |
| refused (EACCES) | 278 | 276 | 279 | — |
| pass duration, wall | **26.16 ms** | 18.94 ms | 73.06 ms | 31.58 ms |
| pass duration, CPU (schedstat) | **26.44 ms** | 19.29 ms | 74.00 ms | 31.85 ms |

- **wall-time fraction at the 5 s cadence: 0.52%** of one core (26.16 ms /
  5000 ms).
- **CPU fraction at the same cadence, labelled separately: 0.53%** (26.44 ms /
  5000 ms). The two sit together because the pass is syscall-bound: it spends
  the time in `open`/`read`, not waiting.

The 73 ms outliers are the passes that coincided with the keeper spawning a
burst of sleepers (the served row count moved in the same window); the median
is what the cadence is sized against, and the range is quoted rather than
trimmed.

### 2. Cross-check: the same pass function, off the wire, same population

`--io-sample` under the same directives while the keeper held the population,
1 s ticks, ~110 s per mode. The earlier rows are the same harness on the same
host at the population it happened to carry then, kept because they are the
comparison point:

| run | pids (median) | io readable / refused | pass p50 | min | max |
|---|---|---|---|---|---|
| `io`, this run (107 passes) | 910 (906-927) | 634 / 275 | **26.81 ms** | 24.17 ms | 67.35 ms |
| `baseline`, same walk, no `io` open, this run (108 passes) | 927 (918-933) | — | **16.12 ms** | 13.00 ms | 50.45 ms |
| `io`, 02:20 run | 421-435 | 139-144 / 283-291 | 13.1 ms | 9.7 ms | 16.3 ms |
| `baseline`, 02:20 run | 421-435 | — | 6.8 ms | 6.0 ms | 10.5 ms |
| `io`, 01:55 run | 446-452 | 139-144 / 283-291 | 40.1 ms | 39.3 ms | 54.6 ms |
| `baseline`, 01:55 run | 446-452 | — | 27.7 ms | 26.1 ms | 42.7 ms |

Marginal cost of the `io` open set: ~10.7 ms per pass at ~910 pids, against
6.3 ms (~15 us/pid) at 421-435 pids and 12.4 ms (~28 us/pid) at 446-452. The
3x spread between those two earlier `io` runs is page-cache and host-load
state, not cadence: same binary, same population, same directives.

### 3. Against #95, and against the earlier 418-467-pid run here

| source | pids | I/O pass | baseline walk | share of one core at 5 s |
|---|---|---|---|---|
| #95 prototype | ~900 | 270-510 ms | 150-230 ms | 5.4-10% |
| this host, earlier run | 418-467 | 13.34 ms (median) | 6.8 ms (at 421-435) | 0.27% |
| this host, this run | **908** | **26.16 ms** | 16.12 ms | **0.52% wall, 0.53% CPU** |

Two things to read off it:

- Cost scales with the population, and linearly: 908/431 x 13.34 ms ~ 28 ms
  against 26.16 ms measured. No superlinear term appears between ~430 and ~910
  pids, which is the part a projection from the smaller run could not settle.
- This host does not reproduce #95's *per-pass* figure at any population:
  270-510 ms over ~900 pids is 0.30-0.57 ms/pid, while the same code here
  measures 0.029 ms/pid. The gap is not cadence (both are one pass) and not
  population (now measured at the same ~900); it is host and page-cache state.
  Both figures still say the same thing about the design: behind the 5 s gate
  the pass is a fraction of one core — 0.5% here, 5-10% even at #95's cost.

### 4. Cross-checks, and why neither is the quoted number

- **Two binaries, 60 s each, alternating** (shipping binary vs the same tree
  with the whole `merge_io_rates` body gated off): 6.42 / 6.38 CPU s versus
  5.99 / 6.27 CPU s, i.e. Delta 0.27 s per 60 s. Over ~11 due passes that is
  ~24 ms per pass, the same order as measurement 1 — but arm B's own spread
  (0.28 s) equals the delta, so this design cannot resolve the effect on a host
  at load 30. Recorded, not used.
- **One process, 30 s windows with the collector toggled on and off** (a gate
  file read by a temporary patch): the per-window CPU fell from 3.3 s to 1.0 s
  over the run as `/proc` went warm, so the ON-OFF differences spanned +0.04 s
  to +1.43 s. The drift swamps a ~0.07 s effect. Abandoned in favour of
  measurement 1.

## What these numbers are not

- Not device throughput. `read_bytes`/`write_bytes` are block-layer bytes the
  process caused: a write to a mirrored or dm-stacked device is charged once
  here and once per backing device below, and a write that the page cache
  absorbs and flushes later is charged to whoever dirtied the page, not to the
  flusher.
- Not syscall bytes. `rchar`/`wchar` (cache hits, terminal traffic) are tracked
  in the tracker and reported by `--io-sample`, but they are not on the wire.
- Not per container. A container's writes are charged to the process that
  submitted them, which is why the roll-up sums processes rather than reading a
  container counter.
- Not every process. See the coverage table: ~32% of rows on this host carry a
  number, and the rest are absent by design.

## Shipped claims re-derived

Two pieces of already-published copy mention per-process IO. Both were re-read
against this slice rather than rewritten (they are records of what a release
said, not documentation of current behaviour):

- `docs/store-listing.md`, 0.5.0 "What's new": "Linux agents report per-process
  disk read and write rates in wide-window columns; an unreadable counter shows
  as unavailable, never zero." Still true of the shipped columns — wide-window
  only, em dash for a gap. The phrase "disk read and write rates" is loose
  enough to read as device throughput; the in-app header help now states the
  distinction, which is where a user meets the number.
- `docs/accessibility-audit.md`: "175 to 169 visible runs with the IO columns
  included" is a layout census, and the help text added here is hover-only, so
  it does not move it.

## Reproducing

```sh
cargo build --release -p ebbtop-agent
BIN=target/release/ebbtop-agent deploy/linux/io-rates-evidence/run.sh
```

That prints coverage in the three contexts, 45 wire frames with the writer,
idle peer and pid 1, and the `--io-sample` pass durations. The served-path timer
in measurement 1 needs the temporary patch above; it is not in the tree.

The ~900-pid population for measurement 1 comes from
`deploy/linux/io-rates-evidence/io_rates_population.py`: `--spawn N` starts idle
`sleep`s in their own sessions and records them, `--hold MIN:MAX --seconds N`
keeps the total in range for the run (it only ever removes its own sleepers),
and `--reap` kills and verifies every recorded sleeper. A ledger line is
`pid starttime`, where the start time is field 22 of `/proc/<pid>/stat` as read
right after the fork. Both cleanup paths — `--reap` and `--hold`'s trimming —
open a pidfd for the recorded pid, re-read that start time and the command
line, and only then send SIGKILL through the fd. The fd identifies that one
process for the signal and for the exit check; it does not reserve the number,
because Linux puts a reaped pid back in the allocator while the fd is still
open, so the identity re-read is what makes the target the run's own. A number
the host has recycled fails that check, is reported as `recycled=`, and is
never signalled, and a ledger written without start times is reported as
`unverified=` rather than signalled blind. SIGKILL is delivered through
`signal.pidfd_send_signal`, else the C library's `pidfd_send_signal`, else the
`pidfd_send_signal` syscall with the number resolved per architecture and
probed before use; there is no numeric-kill path. A sender layer that cannot
be resolved — no stdlib wrapper, no `pidfd_send_signal` symbol, a libc without
the `syscall` entry point, an unknown architecture, or a kernel that answers
the probe with ENOSYS — is reported with its own reason, and when no fd-bound
sender is available the helper fails closed: it sends nothing, closes the
pidfd it opened for the identity check (so no caller is left holding one),
reports `refused=`, leaves the sleeper alive and exits nonzero without a
traceback. The run's summary line names the sender it used (`sender=`).
`io_rates_population_selftest.py` is the control for both paths: mocked by
default, `--live` for real sleepers against a live unrelated process, with the
mocked set also proving that a missing sender and a missing libc `syscall`
symbol each send nothing through reap, trim or `--hold`, count zero reaped,
close their pidfd and exit nonzero, and the live set running the missing
symbol through both CLI entry points. The run
itself is the same scratch instance the section above describes, with
`EBBTOP_U3_PASS_LOG` set.

The served-connection proof of the client gate is
`live_wide_layout_follows_the_served_agent` in `ebbtop-gui`, ignored by default
because it needs an agent; its doc comment gives the four modes (`io`,
`io-zero`, `io-dash`, `no-io`) and the environment it reads.

Test coverage of the semantics (all green at this branch's head):

```sh
cargo test --workspace --locked
```
