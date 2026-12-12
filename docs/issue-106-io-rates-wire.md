# Issue #106 (U3): per-process IO rates on the wire

What the agent serves, what the client renders, and the measurements behind
both. Issue #106 is the wire slice of #57: #57's prototype answer (the `io_rate`
tracker and the `--io-sample` diagnostic) is what this slice serves, at a 5s
cadence, on process rows.

Measured on `k-server`, Linux x86_64, 12 cores, 2026-12-12 02:00-02:30 PST,
load average 30-33, 418-467 pids per pass (this host does not carry 900 pids;
the #95 baseline did, so both are quoted where they differ).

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
  peer as a real zero and pid 1 as a real gap in the same frame.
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

## Collector cost on the served path

Three independent measurements, in the order they were run. The first is what
the doc quotes; the others are cross-checks with their limitations stated.

### 1. The due pass timed inside the served path

Temporary, **not committed**, patch to `metrics::merge_io_rates` — it turns the
pass result into a log line so the duration comes from the code that serves the
frame:

```rust
let pass = crate::io_sample::one_pass(&mut tracker, true);
if let Some(p) = std::env::var_os("EBBTOP_U3_PASS_LOG") {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} {} {} {}", pass.pass_us, pass.pids,
                         pass.io_readable, pass.io_unreadable);
    }
}
pass.rates
```

25 served passes in 150 s of 1s polling:

| | p50 | min | max | mean |
|---|---|---|---|---|
| pass duration | **13.3 ms** | 9.2 ms | 26.1 ms | 15.2 ms |
| pids in the pass | 427 | 418 | 467 | 430 |

0.27% of one core at a 5s cadence (13.3 ms / 5000 ms). The later, slower passes
in that run are the ones where the pid count grew to 445-467 (the run's own
probe and writer processes plus unrelated build jobs).

### 2. The same pass function, off the wire (`--io-sample`), same directives

| run | pids | io pass p50 | baseline walk p50 (same walk, no `io` open) | marginal per pass |
|---|---|---|---|---|
| 2026-12-12 02:20 | 421-435 | 13.1 ms (9.7-16.3) | 6.8 ms (6.0-10.5) | 6.3 ms (~15 µs/pid) |
| 2026-12-12 01:55 | 446-452 | 40.1 ms (39.3-54.6) | 27.7 ms (26.1-42.7) | 12.4 ms (~28 µs/pid) |

`readable/unreadable` per pass: 139-144 / 283-291. The 3x spread between the two
runs is page-cache and host-load state, not cadence: the same binary, the same
pid population, the same directives. Quoting the pessimistic end, 40 ms per
pass is 0.80% of one core at 5s; that same 40 ms scaled linearly to 900 pids is
80 ms, 1.6%. Neither is close to a whole core, and the 5s gate is what keeps it
there: the #95 prototype measured 270-510 ms per pass at a **1s** cadence, which
at 5s is 5.4-10% — still a fraction, but five times the share.

This host does not reproduce #95's per-pass cost: 270-510 ms over ~900 pids is
0.30-0.57 ms/pid, while the same code here measures 0.03-0.09 ms/pid. I did not
track that discrepancy down; the pass reads `/proc/<pid>/stat`, `/comm` and
`/io` either way. The conclusion the card holds me to does not depend on which
figure is right, because both are a small fraction of one core at 5s.

### 3. Cross-checks, and why neither is the quoted number

- **Two binaries, 60 s each, alternating** (shipping binary vs the same tree
  with the whole `merge_io_rates` body gated off): 6.42 / 6.38 CPU s versus
  5.99 / 6.27 CPU s, i.e. Δ 0.27 s per 60 s. Over ~11 due passes that is ~24 ms
  per pass, the same order as measurement 1 — but arm B's own spread (0.28 s)
  equals the delta, so this design cannot resolve the effect on a host at load
  30. Recorded, not used.
- **One process, 30 s windows with the collector toggled on and off** (a gate
  file read by a temporary patch): the per-window CPU fell from 3.3 s to 1.0 s
  over the run as `/proc` went warm, so the ON−OFF differences spanned +0.04 s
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

Test coverage of the semantics (all green at this branch's head):

```sh
cargo test --workspace --locked
```
