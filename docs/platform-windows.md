# EbbTop agent on Windows (x86_64)

> **Status: in development.** This page describes the Windows agent as it
> exists today: it cross-compiles, it implements the fail-closed gate and the
> Windows state directory, and it reports honest nulls for what it cannot
> measure. **There is no Windows installer, no release archive and no Windows
> service yet**, and no check on this page has run on a live Windows host.
> Those pieces are issues #126b–d. Nothing here is a supported install path
> until a release asset exists and the README says so.

This is the Windows counterpart of [the macOS page](platform-macos.md). Where
macOS support ships as a per-user LaunchAgent, Windows is being built toward a
per-user scheduled task or a real service — a decision that belongs to the
packaged installer (#126b), not to this slice.

## What this slice (#126a) is

- `cargo check --locked -p ebbtop-agent --target x86_64-pc-windows-gnu` is
  green with the default feature set and with `--no-default-features`. This is
  a **compile check only**; it does not link and does not run anything.
- `platform::resolve_gate` and `platform::default_state_dir` take a
  `Platform::{Linux, MacOs, Windows}` value instead of an `is_macos` bool, so
  one Linux test run proves all three rows.
- The Windows build fails closed exactly like the macOS build, defaults its
  state directory to `%LOCALAPPDATA%\ebbtop-agent`, and reports `null`/empty
  for the metrics it cannot honestly provide.
- `kill:` is refused on Windows with `kill unsupported on this platform`
  (`ERR_PLATFORM`). Windows is **read-only** in this release: there is no
  verified signal path and none of the `/proc` checks the Linux path relies on
  (uid, start time, kernel thread) exist there.

## Where things live

| Path | What |
|---|---|
| `%LOCALAPPDATA%\ebbtop-agent` | the agent's state directory: pairing code (`pairing.json`), issued clients (`clients.json`), and — once #126b lands — `agent.env` and the token file |
| `%USERPROFILE%\AppData\Local\ebbtop-agent` | the fallback used only when `LOCALAPPDATA` is unset or empty (the documented default location of that variable) |
| `%LOCALAPPDATA%\ebbtop-agent\pairing.json`, `clients.json` | created by `--pair` / `POST /pair`; no installer creates them yet |

Resolution order is `EBBTOP_STATE_DIR` first, then the platform default. On
Windows the profile comes from `USERPROFILE` (falling back to `HOME` for a
Git-Bash/MSYS shell), and `LOCALAPPDATA` is read **only** on Windows, so a
stray variable on a unix host can never move unix state.

The directory is a *contract* with the packaged installer (#126b): it must be
the directory the installer creates and the one `--uninstall --purge` deletes,
so pairing state can never land outside the purge target. A redirected
`LOCALAPPDATA` (another drive, a roaming profile) wins over the profile
default for exactly that reason. The rule is unit-tested on Linux in
`platform::tests::windows_state_dir_is_localappdata`.

## Security behaviour on Windows

The Windows build **fails closed**, and that is not configurable:

- a **nonempty token is required**. The historical Linux behaviour ("no
  `EBBTOP_TOKEN` configured means no authentication required") is deliberately
  not available here: a Windows laptop joins untrusted Wi-Fi exactly like a
  Mac does, and an agent that answers without a credential there is the
  failure this gate exists to prevent. `EBBTOP_AGENT_REQUIRE_AUTH` is
  **ignored** on Windows;
- the **bind address must be loopback or private** — `127.0.0.1`, `10/8`,
  `172.16/12`, `192.168/16`, `169.254/16`, `100.64/10` (Tailscale/CGNAT),
  `fc00::/7`, `fe80::/10`. `0.0.0.0`, `::` and any public address are refused
  at startup;
- **broadcast discovery is off** by default. The UDP responder is
  unauthenticated by design; an explicit `EBBTOP_AGENT_DISCOVERY=1` turns it
  on for an operator who wants it.

The token will live in `agent.env` (restricted ACL), never on the process
argument list — #126b owns the ACL and the file layout. Until then, the agent
reads the token from the environment exactly as the Linux binary does.

A Windows host on a public network is the case this gate is for: pairing and
the read-only scope do not make an unauthenticated listener acceptable.

## Metrics: what is reported and what is not

| Metric | Windows behaviour in this slice |
|---|---|
| CPU total / per core | reported (sysinfo) |
| Memory total / used, swap | reported |
| Load average (1/5/15) | reported by sysinfo's Windows counter; unverified on a live host |
| Uptime | reported |
| Network throughput per interface | reported |
| Disk capacity per volume | reported (sysinfo); partition rows use the name heuristic because Windows has no `/sys/block` |
| CPU model | reported from sysinfo's processor brand string; **not yet checked on a live Windows host** |
| Process list: CPU, memory, state | reported |
| Process list: user, start time | **not populated** on Windows in this slice: `user` is empty and `start_time_ms` is `0` (the documented "unknown" sentinel) |
| Process detail: cwd, executable, parent, thread count | reported from sysinfo |
| Process detail: per-thread list | **unavailable** — empty, Linux-only in this release |
| Process detail: uid/gid | **not available**: reported as `0` (Windows identifies processes by SID, which the wire field cannot carry) |
| Process detail: user/system CPU split | **not available**: `0/0` on Windows |
| Process detail: read/write bytes | **unavailable** — `null`, not sysinfo's counters: no live Windows host has verified them |
| Per-disk throughput (`disk_io`) | **unavailable** — empty, Linux-only in this release |
| CPU / disk temperature | **unavailable** — `null`. The Windows sensor list is one WMI thermal zone labelled `Computer`, not a CPU sensor |
| GPU utilisation / VRAM | **unavailable** — the `gpu` feature is off for Windows (see below) |
| Per-process GPU (`GPU%` / `VRAM` columns) | **unavailable** — the columns are NVIDIA-only (NVML); Windows reports no per-process GPU samples, so the process table shows no GPU columns there |
| cgroups | **unavailable** — no cgroups on Windows; the field is empty |
| Process logs (journald) | **unsupported**: an explicit "not available on this host" notice, not an error |
| Terminate a process (`kill`) | **refused**: "kill unsupported on this platform" |

Reported-as-unavailable is a deliberate choice over a guess: a client that
sees `null` or an empty list knows the platform cannot answer, while a
plausible-looking wrong number is worse than no number. Everything in this
table that reads "reported" comes from sysinfo's generic path and is still
awaiting live-host verification; the "unavailable" rows are deliberate
decisions, not missing wiring.

## The `gpu` feature is OFF for Windows

**Decision: do not build the `gpu` feature for the Windows agent in #126a.**

Rationale:

- the collectors in `gpu.rs` are Linux-only by construction: they read sysfs
  (`/sys/module/nvidia/version`) and versioned `libnvidia-ml.so*` paths, and
  the fallback is `gfxinfo`'s AMD sysfs/NVML detection;
- `gfxinfo` and `nvml-wrapper` are declared only under
  `[target.'cfg(target_os = "linux")'.dependencies]`, so enabling `gpu` on
  Windows (or macOS) compiles no GPU code and collects nothing. `gpu.rs` gates
  its worker on `all(feature = "gpu", target_os = "linux")`, and the
  non-Linux `collect_all_gpus` returns `None`;
- no live Windows GPU or driver has been exercised, so shipping a code path
  that calls `nvml.dll` would be an assumption, not support.

`gpu` stays a named feature so a build line can keep naming it
unconditionally; on Windows it is an inert no-op. Revisit only with a live
Windows host, a driver, and a verified collector — that is out of scope for
this slice.

## Verification status

| Check | Where | Status |
|---|---|---|
| Windows code compiles for `x86_64-pc-windows-gnu`, default features | Linux, `cargo check --locked -p ebbtop-agent --target x86_64-pc-windows-gnu` | run in this repository's CI (`windows-agent-cross-check`) and locally |
| Same, `--no-default-features` (GPU/container extras off) | same job | run in this repository's CI and locally |
| Gate and state-directory rules for Windows | Linux unit tests via `Platform` (`platform::tests`) | green on Linux |
| Live Windows metrics/process/disk collection | a real Windows 11 x64 host | **not run** — owner-side, pending |
| Install, upgrade, rollback, service lifetime, uninstall/purge | #126b–d | not built yet |
| GPU on Windows | — | deliberately not attempted |

A Linux compile check is **not** evidence that a Windows host reports correct
numbers. The "reported" rows above stay unverified until someone runs the
agent on a live Windows box and compares the output with Task Manager,
`Get-Counter` and a known workload. Do not describe Windows as supported, and
do not add it to the README support matrix, before that run and a release
asset exist.

## Known gaps in this slice

- **No installer and no release asset.** There is no `ebbtop-agent-install.ps1`
  or packaged archive yet; #126b–d own those.
- **No service or scheduled task.** What starts the agent at logon, and what
  happens at logoff, is #126b's stated decision.
- **No live-host verification** of any metric, the gate under a real network,
  or the state directory on a redirected profile.
- **Read-only only.** `kill:` is refused; there is no Windows signal path.
- **Process identity is coarse.** No SID, no per-process read/write bytes,
  no per-thread list, and no user/system CPU split.
- **No signing story yet.** How a Windows agent binary is signed and how
  endpoint security will treat it is a #126d decision; this page does not
  pretend the question away.
