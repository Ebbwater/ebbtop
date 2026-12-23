# EbbTop

Find the process that is using the CPU, on your Linux hosts and Apple Silicon
Macs, from one desktop window.

EbbTop is one small agent on each host you want to watch, plus one desktop app
that connects to all of them: CPU, memory, network, disk, a sortable and
filterable process table, and a per-process detail view. It samples once a
second over a plain WebSocket on a private network, with no SSH and no cloud
relay. The token authenticates the client and is the only gate; the connection
has no TLS, so the network it rides on is what protects it. One window holds
many hosts, with one token per host in the OS credential store.

## Pick your route

Install the agent on each host you want to watch, then the desktop app on the
machine you watch them from. Linux is an agent host only: there is no Linux
build of the desktop app.

| What you install | Where it comes from | Signing | Check it worked |
|---|---|---|---|
| Desktop app, Windows, Store route | Microsoft Store, product ID [`9PJJXH1SBQ23`](https://apps.microsoft.com/detail/9PJJXH1SBQ23) | Microsoft re-signs the MSIX, so a Store install carries a Microsoft signature | `Get-AppxPackage -Name Ebbwater.EbbTop` lists the package and its `SignatureKind` reads `Store` |
| Desktop app, Windows, ZIP route (no Store, offline) | `EbbTop-Windows-x64.zip` and the individual files on the [Releases page](https://github.com/Ebbwater/ebbtop/releases) | unsigned, so the hash is the check: `Get-FileHash -Algorithm SHA256 <file>` must equal the release `SHA256SUMS` before you run it | the hash matches, then launch `EbbTop` |
| Desktop app, Apple Silicon Mac | `EbbTop.app.zip` on the [Releases page](https://github.com/Ebbwater/ebbtop/releases) | ad-hoc signed only: not Developer ID signed and not notarized, so the first launch may need **System Settings > Privacy & Security > Open Anyway** | the app launches and reads `LIVE` once a host connects |
| Agent, Linux x86-64 | `ebbtop-install.sh`, the one-liner below | the archive is checked against the sha256 the release reports, then against its own `SHA256SUMS` | `systemctl --user status ebbtop-agent` shows the service running and an authenticated probe prints `probe: ok` |
| Agent, Apple Silicon Mac | the same `ebbtop-install.sh` | the same checks; the macOS agent fails closed, so a token is always required and the bind must be loopback or private | `launchctl print gui/$(id -u)/com.ebbwater.ebbtop-agent` shows the job and an authenticated probe prints `probe: ok` |

The product page is **https://www.ebbwater.net/ebbtop/**. EbbTop is published by
Ebbwater LLC.

There is no account and no sign-in, and nothing about you is sent to Ebbwater:
no analytics, no crash reports, no usage counters. Two network reads happen on
their own. The desktop app asks the public GitHub releases API once a day
whether a newer release exists, and it asks before it downloads anything; the
Store build has no updater at all, because the Store delivers updates. An
upgrade of the Linux agent (`--update`) also adds a weekly systemd user timer
that reads the same public API and writes one journal line if the agent is
behind; a fresh install does not add it. Both are plain reads of a public
release list, with no identifier and no usage data.

### Update channels (GitHub build only)

**Settings > Updates** carries a channel setting: **Stable** (the default, the
newest tagged release) or **Dev**. Dev is an explicitly unstable, opt-in
channel for operators who would patch `main` anyway: it offers rolling `main`
builds, which may break and may be replaced at any time. A Dev build is
stamped `<next-stable>-dev.<build number>` (the `dev-build` workflow's run
number) with its full commit in the release's `BUILD` asset; the Dev check
reads a small plain-text version asset under the fixed `dev` prerelease, so
it costs no API quota and a failed check is quiet. When the newest stable
release reaches a Dev build's base version, the Dev check surfaces that
stable release as the update — switching back to Stable stays your choice in
Settings, never a forced switch — and the updater never installs a build
older than the running one on either channel. There is no Store equivalent
(the Store build has no updater and no channel setting), and Dev assets are
unsigned like the GitHub release assets. **Beta** is not a synonym for Dev:
that word stays reserved for a future soaked release candidate on its way to
Stable, which would be a separate channel with a fixed candidate tag.

**Ask your agent.** Paste:
```text
Install the EbbTop agent on this host from https://github.com/Ebbwater/ebbtop.
Read README.md and agents.md first. Use the published ebbtop-install.sh with
EBBTOP_ADDR=<this host's tailnet or LAN IP> and --yes; on a host that already
runs the agent use --update instead. Do not print, copy or store the token, and
do not rewrite agent.env. Verify with the check for this platform:
  Linux: systemctl --user status ebbtop-agent, then
    ~/services/ebbtop-agent/bin/ebbtop-agent --probe <bind-ip>:45976 --token-file ~/services/ebbtop-agent/ebbtop.token
  macOS: launchctl print gui/$(id -u)/com.ebbwater.ebbtop-agent, then
    "$HOME/Library/Application Support/ebbtop-agent/bin/ebbtop-agent" --probe <bind-ip>:45976 --token-file "$HOME/Library/Application Support/ebbtop-agent/ebbtop.token"
A working install answers "probe: ok". Report that line and the service state.
```
For agent-readable steps see [agents.md](agents.md).

**Not supported:** there is no Linux build of the EbbTop desktop app, no Intel
Mac build, no native Windows on ARM64 build, no Linux agent for ARM hosts, and
no 32-bit Windows build. On a Linux machine you install the agent only, and you
open the desktop app on Windows or macOS to watch it. A Windows **agent** is in
development: it cross-compiles and implements the fail-closed gate, but has no
installer or release asset yet — see [docs/platform-windows.md](docs/platform-windows.md).

## Start Here

1. **Install the agent** on each host to watch: Linux x86-64 with a systemd user
   session (glibc 2.31 or newer), or an Apple Silicon Mac.
   ```sh
   curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | env EBBTOP_ADDR=192.168.1.20 bash -s -- --yes
   ```
   `EBBTOP_ADDR` is this host's tailnet or LAN address; substitute the address
   of the host you are on. A fresh install with `--yes` and no address it can
   detect stops and tells you to set `EBBTOP_ADDR` rather than guessing. On a
   host that already runs the agent use `... | bash -s -- --update`, which keeps
   `agent.env` byte for byte. Flags, no-network install, uninstall and upgrade
   details: [Agent host](#agent-host-linux-or-macos),
   [Upgrading the agent](#upgrading-the-agent).

   Check it, using the platform you installed on. Linux:
   ```sh
   systemctl --user status ebbtop-agent
   ~/services/ebbtop-agent/bin/ebbtop-agent --probe 192.168.1.20:45976 \
     --token-file ~/services/ebbtop-agent/ebbtop.token
   ```
   macOS:
   ```sh
   launchctl print gui/$(id -u)/com.ebbwater.ebbtop-agent
   "$HOME/Library/Application Support/ebbtop-agent/bin/ebbtop-agent" \
     --probe 192.168.1.20:45976 \
     --token-file "$HOME/Library/Application Support/ebbtop-agent/ebbtop.token"
   ```
   `probe: ok` means the agent answered and accepted the token; `probe: denied`
   means the token did not match. Neither check prints the token. The installer
   prints `ws://<host>:45976/ws` and the token file path for the client.
2. **Install the desktop app** on Windows or an Apple Silicon Mac: Store, ZIP,
   or `EbbTop.app.zip` as in [Pick your route](#pick-your-route).
   [Releases](https://github.com/Ebbwater/ebbtop/releases),
   [Windows](#windows-client), [macOS](#macos-client).
3. **Connect.** Click **Find agents on this network**, pick a host, type the
   6-digit `ebbtop-agent --pair` code, **Test**, **Save and connect**, wait for
   **LIVE**. Manual: address + token from `~/services/ebbtop-agent/ebbtop.token`.
   More hosts: **Settings -> Sources** — Name, URL and Token in one row group,
   **Add** stores the token with the host, so a host added there needs no trip
   to the Connection tab.
4. **Pick the right private network.** The agent speaks plain `ws://` with the
   token in the `Authorization` handshake header and has no TLS listener, and the client is compiled
   without a TLS feature, so **the monitor cannot connect over `wss://` at all**
   (`TLS support not compiled in`). The transport is therefore protected by the
   network it rides on, not by a certificate: a VPN or tailnet tunnel encrypts
   it, while a shared LAN (an office, hotel or cafe network) does not, and
   anyone on that segment can read the token and the pairing code as they cross
   it. Pairing is the one hop that does speak TLS — a `wss://` address is
   exchanged over `https://` — but the monitor that follows needs a plain
   `ws://` address. Every screen that takes a credential — the wizard and
   Settings > Sources and Connection — says this beside the address field, and
   swaps the shared-LAN line for an "unsupported for monitoring" line when the
   address is `wss://`.

## Parts

| Part | Where | What |
|---|---|---|
| `crates/ebbtop-agent` | monitored Linux host | Owned agent. Same WebSocket wire protocol; `SOCKTOP_*` env names still accepted as fallback for `EBBTOP_*`. |
| `crates/ebbtop-core` | any OS | Wire decode, reconnecting poll loop, history and tick stats, view helpers, `ebbtop-probe`. No GUI types; a Tauri or TUI front end can reuse it. |
| `crates/ebbtop-gui` | Windows and Mac | `ebbtop` exe, egui 0.37 / eframe (glow). |
| `deploy/` | | Agent user unit and install script, the one-line `bootstrap/ebbtop-install.sh` installer for prebuilt agents (Linux systemd and macOS LaunchAgent), install/uninstall wizards (`agent-wizard.sh`, `windows/setup.ps1`, `mac/setup.sh`), agent-host acceptance script, Windows/macOS build scripts, log parsers. |

### Agent extensions (marked `ebbtop` in source)

1. `EBBTOP_BIND` / `--bind` (`SOCKTOP_BIND` still works): listen address.
2. `Processes.sampled_at_ms` (proto field 3): each process list carries its sample time.
3. `Process.user` (5) and `Process.state` (6) for the table.
4. Metrics JSON gains `load_avg`, `uptime_s` and `disk_io` (per whole disk, cumulative bytes from `/proc/diskstats`; loop, ram, zram and dm-* skipped so LVM is not double-counted).
5. GPU collection enabled (`--features gpu`) with gfxinfo's AMD/libdrm path off. NVML tries the versioned `libnvidia-ml.so.1` soname, then an optional explicit `EBBTOP_AGENT_NVML_LIB` path, then auto-discovered version-matched `libnvidia-ml.so.*` libraries on disk, then the default init path, with gfxinfo as fallback; every NVML device is enumerated. `GpuMetrics` gains additive `temperature_c` (null when unavailable) and `index` (0 from single-GPU paths) fields.
6. Phase 2 kill (see below): `Process.start_time_ms` (proto field 7) and a `kill:<pid>:<start_time_ms>:<TERM|INT>` request handler with journal audit.
7. `Process.cgroup` (proto field 8): the process's cgroup path, unified v2 `0::` path or the v1 `name=systemd` path, with the `0::` prefix stripped so both hierarchies look the same. Read once per pid and cached until the pid exits. `ebbtop-core` turns it into a workload with `view::workload_key`, which prefers the nearest systemd `.service` unit (a container's own unit on a quadlet host), then a `libpod-<id>` scope, then a `.scope`, else the host. `view::container_id` pulls the id out of a podman scope so a client can label it with a name and image; `view::group_by_workload` sums pids, CPU and RSS per workload. The path is data, not policy: grouping stays in the client so one agent serves every view.
8. **P3a discovery (UDP, unauthenticated, read-only).** The agent answers one exact datagram — `EBBTOP-DISCOVER/1` — on `udp://<agent-host>:45978` (`EBBTOP_DISCOVERY_PORT`) with one JSON object: `{"ebbtop_discovery":1,"name":"<hostname>","agent_version":"<what --version prints>","nonce":"<32 hex per boot>","port":45976}`. `agent_version` is the agent crate's build version, the same string `ebbtop-agent --version` prints; it is not the release tag, so quote it from the binary rather than assuming they match. Nothing else is reachable through it: no token, no request syntax beyond the literal, no process or host inventory, so the only thing a probe can learn is "an ebbtop agent is at this address". Replies are limited to one per source address per second and 20 per second overall, and only private/loopback/link-local/CGNAT sources are answered at all. `EBBTOP_AGENT_DISCOVERY=0` (`false`/`no`/`off` too) disables it and binds no socket. Client decoder: `ebbtop_core::pairing`.
9. **P3a pairing enrollment (HTTP, code-gated).** `POST /pair` on the agent's existing port takes `{"code":"123456","label":"optional"}` in the body and returns `{"token","host","agent_version","nonce","scope":"read_only"}`. The code is minted on the agent host by `ebbtop-agent --pair` (six digits, 5 min TTL, single use, five wrong guesses from one source address lock only that address), written to `<state>/pairing.json` (mode 600) and printed once on stdout — never journalled, never accepted from a query string, never echoed in a response. The issued token goes into the same credential store the manual token lives beside (`<state>/clients.json`, mode 600, newest 64 kept) and authenticates the ws gate the same way, but its scope is **read-only**: `get_metrics`, `get_processes`, `get_disks`. `kill:`, per-process detail (`get_process_metrics:<pid>`), journal (`get_journal_entries:<pid>`) and spike observations (`get_spike_observations`) are refused with `read-only token scope`, because detail and journal carry command lines and log text, and observations carry retrospective process names/workload keys. The first refusal of each request class on a connection is journalled once (the reply is still per request), so a monitoring session cannot flood the agent's journal; `kill:` attempts stay journalled one per attempt, because each is a deliberate action rather than a loop. `<state>` is `EBBTOP_STATE_DIR`, default `~/services/ebbtop-agent`. The operator's manual token path is untouched.
10. Metrics JSON gains `agent_version` and `boot_nonce` (the same nonce the discovery responder reports). Both are optional: a frame from an older agent decodes with `None`, so a client shows "version unknown" rather than guessing.
11. **`get_container_labels` (JSON control-plane, read-only).** Turns a `libpod-<id>` workload key into a container name, its image and its creation time, so a rootless container that runs with no unit of its own is named rather than shown as an id. Two read-only sources, in order: `podman ps -a --format json` in a background task, then — because a unit that sets `ProtectHostname=yes` makes rootless `podman ps` fail with `cannot re-exec process to join the existing user namespace` on a nested-namespace host, and the packaged unit no longer sets that directive — podman's own `containers/storage/db.sql` opened read-only (`mode=ro` plus `PRAGMA query_only`, one `SELECT` over `ContainerConfig`). Neither opens an engine socket nor runs a lifecycle verb; the result is cached 30 s, the exec is bounded at 2 s, and neither is on the sampling path. Only `{"labels":{<full-id>:{"name","image","created"}},"cached_at":<unix s>,"source":"podman"|"db"}` leaves the agent — command lines, environment and container labels are dropped at parse time. A host with no rootless storage tree answers an empty map and does no work at all. Read-only paired tokens may call it, like `get_disks`. Every label field is optional and defaults, so an older client decodes the reply. An agent older than 0.4.1 does not know the call and sends no reply at all, so a 0.4.1 client does not ask an agent that reports an older `agent_version`, and treats silence from an agent with no readable version as "not supported": after one unanswered try it reconnects once (so a late reply can never be read as the next request's answer) and does not ask that agent again while the client runs; the workload keeps today's `libpod-<id>` label. The database reader is the `podman-db` cargo feature (bundled SQLite, default on); `--no-default-features` builds without it and the agent then uses `podman ps` alone.

12. **`Process.io_read_bps` / `io_write_bps` (proto fields 9 and 10, optional).** Per-process block-layer read/write bytes per second over the last IO window, served by the Linux agent at a 5s cadence and held between passes. Absent means unavailable (first sample, counter reset, unreadable counter, or an older agent), never zero; the client renders an em dash and sums only reported rows into workload roll-ups, and the roll-up's IO headers say so on hover (a permission gap therefore reads as a floor, not a total). An agent older than 0.5.0 sends neither field, so the client shows neither IO column for it rather than two permanently empty ones; a version the client cannot parse is treated as unknown, not old, and keeps the columns. These are block-layer bytes, not device throughput and not syscall bytes (the `io_rate` module doc states the difference). The same two column headers explain that distinction in the process table. Measurements and the wire-path proof for this slice: [`docs/issue-106-io-rates-wire.md`](docs/issue-106-io-rates-wire.md).

13. **Metrics `arch` (JSON, optional).** The host architecture the agent was built for (`std::env::consts::ARCH`, e.g. `x86_64`, `aarch64`). An agent older than 0.5.1 sends no field, so a client decodes `None` and does not guess; the pushed upgrade uses it to pick a per-platform agent package, and falls back to the notice without it.

14. **`POST /agent-upgrade` (HTTP, operator token only, opt-in).** The pushed agent upgrade. `EBBTOP_ALLOW_REMOTE_UPGRADE=1` in `agent.env` enables it; unset, empty, `0` and every other value keep it off with `403 remote upgrade disabled`, and fresh installs never write it. `Authorization: Bearer <operator token>` is compared in constant time against the token in `agent.env`/`ebbtop.token`, and the presented value must also be absent from `clients.json`: a credential deliberately configured in both stores is refused with `403 read-only token scope` rather than inheriting operator scope, and a pairing store that exists but cannot be read fails closed the same way. A bearer that matches nothing is `403 operator token required`. Headers `X-Ebbtop-Target-Version` (stable `MAJOR[.MINOR[.PATCH]]`, optional leading `v`) and `X-Ebbtop-Sha256` (64 hex). The body is the release tarball byte for byte, capped at 16 MiB; a body read error below the cap is `400`, more than the cap is `413`. The archive is verified from one owned buffer: member set exactly `BUILD SHA256SUMS ebbtop-agent ebbtop-agent.service install-agent.sh THIRD-PARTY-NOTICES`, names only (no path, link, directory, PAX/GNU extension or base-256 size), the end-of-archive record present with at most 64 KiB of zero padding and no trailing bytes, the archive's own `SHA256SUMS` covering exactly the four payload members, `BUILD` `version=` equal to the header, and the expanded size at most 64 MiB. Anything else is `422 archive refused: <member set | path member | inner sums | BUILD version | expanded size | framing | sha256 mismatch>`. A target that is not newer than the running agent is `409` before the body is written, and a second request is `409` while any upgrade unit is active or the supervisor state cannot be established; requests are refused, never queued. The staged package lives under `$EBBTOP_STATE_DIR/updates/staging-<version>-<sha256>/` (0700, owned by the agent's uid, every ancestor up to the state directory checked the same way) and the unit is started by the response body after the JSON chunk has been handed to the transport:
   `systemd-run --user --unit=ebbtop-agent-upgrade --collect <staging>/install-agent.sh --update --prebuilt`.
   The reply is `202 Accepted` with `{from_version,to_version,sha256,unit}`; the clean end of that body means the unit started, and an error end means it did not, which the client reads as the retryable failure disposition. An unsupported platform or a user manager that refuses transient units is `501`, an operational start failure is `500`. Every outcome journals one line built from fixed strings and an allowlisted diagnostic code; child output and the token never reach a line.

15. **`get_spike_observations` (JSON control-plane, operator token only, opt-in).** Past spike-recorder observations, so a client can recover the process behind a spike that ended before anyone looked. Recording is off unless `EBBTOP_AGENT_SPIKE_RECORD=1` (or `true`/`yes`/`on`) in the agent environment/`agent.env`; unset, empty, `0` and anything else keep it off, and off starts no task and creates no file. On, one background task samples at 1 Hz and writes `<state>/spike-observations.jsonl` (mode 0600) with exactly the #94 fields — `ts_ms`, `boot_id`, `pid`, `start_ticks`, `comm`, `workload`, `cpu_ticks`, `rss_kb` — for processes at ≥ 0.5 % CPU; arguments, environment, command lines and paths are never read. Bounds are 1 h **and** 16 MiB, oldest-first eviction; at the measured 4.1–5.5 MB/h the span cap binds first. The request is the literal text `get_spike_observations`; the reply is JSON with `schema` (`ebbtop.spike_observations/1`), `agent_version`, `recording` (`on`/`off`), `boot_id`, `bounds`, `coverage` (first/last, ticks, gaps > 2 s), per-identity `identities` (identity is `(boot_id, pid, start_ticks)`, so a recycled pid never inherits blame; peak delta + window), and a bounded `records` tail (`records_total`, `records_truncated`, `records_unreadable`). Every field is optional/defaulted, so old and new clients decode each other; an agent that predates the call sends no reply, so a client gates on `agent_version` and treats silence as unsupported. **Operator token only**: a paired read-only token is refused with `read-only token scope` (the reply carries process names and workload keys for processes that may have exited, the same class as detail and journal), and a tokenless agent has no operator credential. Deletion is host-local only — `ebbtop-agent --spike-record-clear [--state-dir DIR]`; there is no remote deletion surface, and a running recorder starts a fresh ring after a deletion. Full contract, privacy and limits: [`docs/spike-observations.md`](docs/spike-observations.md).

16. **`Process.gpu` (proto field 11, `ProcessGpu`).** Per-process GPU samples for NVIDIA Linux only: one entry per device reporting the pid, with `device_index` matching `GpuMetrics.index`, `sm_pct`/`mem_pct` (0..100, mean of the NVML samples returned since the last query) and `vram_bytes` (`usedGpuMemory` for the pid, absent if null). Absent fields mean unavailable, never zero; the client renders an em dash and sums only reported VRAM. The driver returns at most one sample per pid per query (no backfill), so the mean is over the samples returned in that query. An agent older than 0.6.0 sends no `gpu` entries, so the client hides the GPU columns for it (`agent_lacks_gpu_procs`, `GPU_PROC_SINCE = (0, 6, 0)`); a version the client cannot parse is treated as unknown, not old. Per-process VRAM is not additive to the device `used` (the driver-reserved pool is in the device total but in no process row).

P3a consumes **no protobuf tags**: both new channels are JSON control-plane traffic (discovery datagram, `/pair` request/response), which is where this repo puts host-level facts. `Processes` field 4 remains free for the next additive change.

### Known gaps (per-process GPU)

- Per-process GPU is **NVIDIA on Linux only**; AMD/Intel, macOS and Windows report no per-process GPU samples (empty `gpu`), never a guessed value.
- PIDs are host-namespace PIDs, so a containerised agent needs `--pid=host` to see host GPU processes.
- Samples are driver-buffered at ~1 s cadence; a query may return `NotFound` (no new sample yet) and the agent treats that as no-new-data.
- Per-process VRAM values are **not additive** across rows or to the device `used` (driver-reserved pool; see item 16).

New proto fields are additive. The client decodes a legacy agent too, with empty user/state/cgroup and no process timestamp.

### Contract

- Endpoint: `ws://<agent-host>:45976/ws` with `Authorization: Bearer <token>` (header carrier only from agent 0.5.4 on; `?token=` was accepted as a one-release 0.5.3 overlap fallback). Port 45976; check with `ss -tlnp`.
- Pushed upgrade (0.5.1): `POST http://<agent-host>:45976/agent-upgrade` with `Authorization: Bearer <operator token>`, `X-Ebbtop-Target-Version` and `X-Ebbtop-Sha256`, body = the release tarball. Off unless `EBBTOP_ALLOW_REMOTE_UPGRADE=1` on that host. Precedence: platform `501`, flag `403`, headers `400`, not-newer or busy `409`, archive `422`, operational start `500`, accepted `202` whose body completion carries the start result. Stable `vX.Y.Z` targets only. Full contract and refusal reasons: "Agent extensions" item 14.
- Token: 32 random bytes hex, in `~/services/ebbtop-agent/agent.env` and `ebbtop.token` (mode 600). Client keeps one token per host in the OS credential store (service `ebbtop`, user = source name). `EBBTOP_TOKEN` env overrides for tests. The compare is constant time; the token never reaches a log line.
- No token configured: the agent serves read-only only (never `kill:`), and refuses to start on any bind address except loopback — so a bare `cargo run` on `127.0.0.1` still works for a dev session, while a tokenless agent can never answer on a network. Every shipped install path mints a token, so installs are unaffected. (The binary's default port is upstream's 3000 and its in-binary cache TTL defaults differ from the values above; the packaged unit fixes the port and the installer's `agent.env` sets the TTLs the table documents — the contract above is what an installed agent speaks.)
- Request/response, one in flight: `get_metrics` gives JSON with `sampled_at_ms`; `get_processes` gives protobuf (each row carries `cgroup`, field 8, for client-side workload grouping, the optional `io_read_bps` / `io_write_bps` block-layer rates, proto fields 9 and 10, absent when the counter is unreadable, not yet derivable or the agent predates them, and the repeated `gpu` entries, field 11, with per-device SM/mem and VRAM on NVIDIA Linux); `get_disks` gives JSON; `get_container_labels` gives JSON for workloads whose cgroup fallback is a `libpod-<id>` scope (agent extension 11, cached 30 s agent-side and polled every 30 ticks); `get_spike_observations` gives JSON for opt-in past spike observations (agent extension 15, operator token only); Phase 2 `kill:<pid>:<start_time_ms>:<TERM|INT>` (on demand, queued between ticks on the same connection) gives a small JSON reply. Frames over 768 bytes are gzipped binary.
- Client tick: 1000 ms (`MissedTickBehavior::Skip`), disks every 5 ticks, 3 s reply deadline, reconnect backoff 0.5 s doubling to 4 s, forever.
- Agent metrics cache TTL: 100 ms (`SOCKTOP_AGENT_METRICS_TTL_MS`, upstream 250). In a 15 min soak at 250 ms, one delayed poll followed by a fast one got a cached repeat, giving one 2047 ms interval.
- Agent process cache TTL: 500 ms (`SOCKTOP_AGENT_PROCESSES_TTL_MS`). At 900 ms a 1 s poll sometimes got a cached repeat (process interval p95 2002 ms in the first smoke run), so 500 ms it is.
- Transport: plain `ws://` on a private network (tailnet, VPN, or LAN). The token travels in the `Authorization` handshake header, so do not expose the port to the open internet; the agent has no TLS listener and the client has no TLS feature, so a `wss://` monitor address fails with `TLS support not compiled in` rather than encrypting. Pairing is the exception: a `wss://` address is paired over `https://`. Supported posture (owner decision, 2026-12-13): tailnet/VPN-only — shared-LAN deployment is not a priority, the warning is the protection, and no encrypted-transport mode is planned under this posture.
- Discovery (P3a): `udp://<agent-host>:45978`, one datagram `EBBTOP-DISCOVER/1`, JSON reply `{ebbtop_discovery,name,agent_version,nonce,port}`. Unauthenticated, private sources only, one reply per source per second and 20/s overall, `EBBTOP_AGENT_DISCOVERY=0` disables it. Contains no token and accepts no command. The socket binds every IPv4 interface on that one port (a socket bound to a single address would never receive a broadcast); the reply rule, not the bind address, is what limits it.
- Pairing (P3a): `POST http://<agent-host>:45976/pair` with `{"code":"123456"}` in the body. The code comes from `ebbtop-agent --pair` on the agent host: six digits, 5 minutes, single use, five wrong guesses from one source address lock only that address. The reply carries one client token, scope `read_only`.
- Client pairing (P3b): the wizard and **Settings → Sources** send the discovery datagram to `udp://255.255.255.255:45978` and `udp://127.0.0.1:45978` for 1.4 s (three probes, 24 hosts at most, cancellable), plus any typed unicast host/IP/CIDR targets and Tailscale peers (cap 64 extra targets, ~2.4 s window when present), list what answered, and exchange the typed 6-digit code with `POST http://<host>:45976/pair` (body `{"code":"…","label":"<source name>"}`, 5 s deadline). The issued token goes straight to the OS credential store under the source name and never into a text field, a log line or a support summary; a wrong/expired/reused/locked-out code and an unreachable or non-agent host each render their own class, next action and scrubbed detail. `Test → Save and connect` is unchanged: pairing fills the credential, not the gate.
- Client scope (P3b): the `/pair` scope is stored with the source in `config.json` (`"scope":"read_only"`), not in the credential store, because it is not a secret and the client needs it before it connects. A read-only source never sends `get_process_metrics:<pid>` and never sends `kill:`, so it makes no request the agent has to refuse; its process detail pane says per-process detail is unavailable for a read-only paired token, and the Kill action is disabled with that reason. A source written before scopes existed has no `scope` key and keeps the full protocol, and a token that turns out to be read-only is downgraded for the rest of the session on its first refusal, so even an old config stops the once-a-second request.
- Credentials: the manual token (`agent.env` / `ebbtop.token`) keeps its original gate and full scope, including `kill:`. Tokens issued by `/pair` live in `~/services/ebbtop-agent/clients.json` (`EBBTOP_STATE_DIR` overrides the directory), are validated by the same `/ws` handshake-header gate (header only from 0.5.4 on), and are read-only: metrics, processes and disks only, with detail, journal and `kill:` refused. Both files are mode 600; `pairing.json` holds the pending code and is deleted on use. Command lines and journal entries are redacted at the agent and again at the client for secret-shaped values (`--password=`, `*_TOKEN=`, URL userinfo, `Authorization:`).

### Why discovery is UDP broadcast

A TCP hello on the existing port can only be sent to an address you already
know, so it confirms a host rather than finding one; "which address do I
type" is exactly the step onboarding needs to remove. One datagram to the
broadcast address reaches every agent on the segment without knowing any
address, and each reply carries the source address and the agent's ws port,
so a client can prefill a source from it.

The cost is reachability, and it is real:

- Broadcast stays inside one L2 segment: it does not cross routers, VLANs, or
  a Tailscale/WireGuard overlay (those are routed point-to-point, not
  broadcast domains). A tailnet-only agent is therefore invisible to
  discovery — the operator still enters host and token as today. That is a
  fallback, not a regression.
- A host firewall that drops inbound UDP 45978 hides the agent the same way.
- IPv4 broadcast only: no multicast, mDNS or SSDP.
- A unicast probe to the same port works from anywhere the ws port is
  reachable (that is the same exposure the agent already has), which is why
  the responder refuses non-private source addresses and never echoes
  anything but its own identity.
- Two agents on one host (a live one and a scratch candidate) would share
  port 45978; the second reports the bind failure and keeps serving its
  WebSocket. Set `EBBTOP_DISCOVERY_PORT` for the second instance.

## Install

Get desktop downloads from the [Releases page](https://github.com/Ebbwater/ebbtop/releases). Look for `EbbTop-Windows-x64.zip` or the individual Windows files, and for `EbbTop.app.zip` on macOS. On Linux, `ebbtop-install.sh` installs the prebuilt agent with no toolchain; `install-agent.sh` from a checkout still builds it with Rust/Cargo.

### Wizards (install and uninstall)

Three guided scripts sit on top of the same install paths described below. Each
one shows the state it found, prints the plan, asks once, acts, then verifies
the result and says what was kept. With no arguments the script opens a menu;
with an action it runs one step and exits.

| Surface | Wizard | Install | Uninstall |
|---|---|---|---|
| Agent host (Linux, local or over SSH) | `deploy/agent-wizard.sh` | builds or ships the agent, unit, token, probe | stops and disables the unit, removes the binary; `--purge` also deletes the token |
| Windows client | `deploy/windows/setup.ps1` | verifies `SHA256SUMS`, then runs `install.ps1` | removes exe, backup and shortcuts; `-Purge` also deletes config, logs and the stored credentials |
| macOS client | `deploy/mac/setup.sh` | installs `EbbTop.app` from `dist/`, `~/Downloads` or `--from` | removes the bundle; `--purge` also deletes config, log and the keychain tokens |

```
deploy/agent-wizard.sh                                    # menu (this host)
deploy/agent-wizard.sh install                            # this host, from this tree
deploy/agent-wizard.sh install --host user@otherhost       # remote host over SSH
deploy/agent-wizard.sh status
deploy/agent-wizard.sh uninstall --purge

powershell -ExecutionPolicy Bypass -File deploy\windows\setup.ps1          # menu
powershell -ExecutionPolicy Bypass -File setup.ps1 -Action install -Exe .\ebbtop.exe -Autostart
powershell -ExecutionPolicy Bypass -File setup.ps1 -Action uninstall -Purge

bash deploy/mac/setup.sh                                   # menu
bash deploy/mac/setup.sh install --from ~/Downloads/EbbTop.app.zip
bash deploy/mac/setup.sh uninstall --purge
```

`--yes` / `-Yes` takes every default (scripted installs), `--dry-run` /
`-WhatIf` prints the plan and changes nothing, `--help` lists the flags. The
agent wizard also accepts `--port` and `--bind`; the Windows wizard `-NoLaunch`;
the Mac wizard `--app-dir` and `--no-open`.

No wizard reads a token out. Uninstall counts the stored tokens and leaves them
alone unless `--purge` / `-Purge` is given; the token value is never printed in
any mode.


### Agent host (Linux or macOS)

One command installs the prebuilt agent (no Git, no Rust, no checkout) and prints what the client needs. The same published script serves both platforms: it selects the package from `uname -s` and `uname -m` **before** it touches the network.

```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash
```

| Host | Package it installs | Service |
|---|---|---|
| Linux x86_64, glibc ≥ 2.31, systemd user manager | `ebbtop-agent-linux-x86_64.tar.gz` | systemd user unit |
| macOS 13+, Apple Silicon | `ebbtop-agent-macos-arm64.tar.gz` | per-user LaunchAgent |

Anything else — an Intel Mac, a Rosetta shell, Windows, aarch64 Linux — is refused with one line and no network access. The macOS side, including the fail-closed token and bind rules and what metrics are unavailable there, is documented in [docs/platform-macos.md](docs/platform-macos.md).

To read it before running it:

```sh
curl -fsSL -o ebbtop-install.sh https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh
less ebbtop-install.sh && bash ebbtop-install.sh
```

| Flag | What it does |
|---|---|
| `--version v0.3.0` | pin a release tag: that tag is resolved, not `latest` |
| `--archive <path>` | install a local tarball for this platform: no API, no download |
| `--update` | named, idempotent upgrade: stage the new binary, check its version, probe it on loopback and probe the unit before swapping; restore the previous binary and unit on any failure |
| `--uninstall` | stop and remove the agent this script installed; keeps the state directory. Needs no network |
| `--uninstall --purge` | also delete the state directory — the token and enrolled clients go with it |
| `--yes`, `-y` | take the default answer, no prompt |
| `--dry-run`, `-n` | print the plan and change nothing |

Uninstalling is the same one-liner, no download:

```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --uninstall
```

It mirrors the packaged installer's `--uninstall` semantics (stop and disable the service, remove the unit file and the binary; `--purge` also deletes the token and the enrolled-client state) and works offline, so removing the agent never requires re-downloading anything.

#### Upgrading the agent

The desktop client updates itself. The agent is upgraded either by an operator
command or, from 0.5.1, by the client when the host opts in. Re-running
`ebbtop-install.sh` is the operator upgrade. Use the named `--update` form so the
release is staged and proved before anything is swapped:

```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update
```

From 0.5.1 the client can push the same upgrade to a Linux host: with
`EBBTOP_ALLOW_REMOTE_UPGRADE=1` in that host's `agent.env` and the operator
token stored for it, Settings > Connection offers `Upgrade agent`, and the
client downloads the release tarball for that host, verifies it against the
release `SHA256SUMS`, and posts it to `POST /agent-upgrade`. The agent verifies
the same bytes, stages them, and starts one transient user unit running the
packaged installer, so staging, probing, the swap and the rollback are the same
code an operator command runs. The client reports the new version, a restart on
the previous version, `unsupported` (endpoint missing, flag off, read-only token,
or a manager that refuses transient units) or a failure, and a `202` whose body
ends with an error is a failure. Until a host speaks the endpoint, the notice
and the pinned command below are the way to bring it up; a push is never sent to
a host that predates it. Only stable `vX.Y.Z` targets are admitted, both ends
refuse a prerelease, and a macOS host answers `501` and falls back to the
notice.

A desktop client upgraded from a build that wrote a single `url` into
`config.json` keeps that host as a source, but its saved token is no longer found, because
the credential was stored under the old default host's name and this build looks
under a different one (the old entry is left in place, not deleted). Select the
migrated connection and enter its existing token once in Settings > Connection;
do not pair again, which can add a duplicate source. See
`docs/release-notes-0.5.0.md`.

`--update` is idempotent: when the installed binary is already the verified
candidate it reports `already at version` and changes nothing. Add
`--version v0.3.3` to pin the release to upgrade to; `--archive <path>` works
offline. Every `--update` run ends with one machine-readable line on stdout:
`result=rejected-before-swap`, `result=installed version=<v>`,
`result=restored version=<v>` or `result=failed reason=<r>`; every post-swap
step restores the previous binary and unit when it fails, and a weekly reminder
that cannot be installed is reported as a warning rather than claimed. The
upgrade preserves `~/services/ebbtop-agent/agent.env` and the
token byte for byte, so the bind address, pairing state and enrolled clients
survive. An agent is never upgraded without either an operator running that
command or the host opting in to the pushed route: the client shows the
configured host's agent version in the status bar, on the source's row in
Settings > Sources, and in Settings > Connection, compares it with the newest
release it has seen, and raises a dismissible notice with the exact pinned
command when the host is behind. An agent that reports no version (an older
build) or a string this client cannot read shows as `unknown` and never raises
the notice.

##### Client/agent compatibility

Client and agent are installed independently, so a mixed pair must still
work: a 0.5.3-and-later client sends the token in the `Authorization`
header and, against a pre-0.5.3 agent that closes before replying, falls
back to the legacy `?token=` query and nags to upgrade the agent; a
pre-0.5.3 client still works against a 0.5.3 agent, which accepts the query
form during the overlap release. From agent 0.5.4 on the query arm is
removed: a pre-0.5.3 query-only client is refused (upgrade the client to
0.5.3 or later), while all 0.5.3-and-later clients keep working via the
header. The client-side legacy fallback is removed no earlier than v0.5.5.
Agents-first remains the preferred upgrade order, but it is no longer
required for correctness. See `docs/release-compatibility.md` for the full
matrix and the overlap rule every carrier change must follow.

The staged binary must report the version in the package's `BUILD` and answer
an authenticated loopback probe before the live binary is replaced. The
packaged unit is started under a temporary name first. If this host's systemd
user manager refuses a hardening directive, the previous working unit is kept
instead of restart-looping; a note in `~/services/ebbtop-agent/unit-fallback`
records why. After the swap the installer requires an active unit with a stable
`MainPID` and `NRestarts=0` across several samples, plus an authenticated probe
of the running service. A wrong version, a failed probe or an unstable service
restores the previous binary and unit and prints the journal line to read:

```sh
journalctl --user -u ebbtop-agent.service -n 40 --no-pager
```

A weekly, read-only systemd user timer (Linux only) asks the public GitHub
releases API which release is newest and logs one journal reminder when the
installed agent is behind it. It never downloads, installs or restarts anything.
It is installed by an upgrade, not by a fresh install: only the `--update` path
(`install-agent.sh`, `install_prebuilt_update`) writes and enables the
`ebbtop-agent-update-reminder.timer` unit, so a host that has only ever been
fresh-installed has no timer until it is upgraded once. The macOS installer does
not add a timer. On macOS the same one-liner re-runs the packaged LaunchAgent
install; the Store build of the client has no updater because the Store
delivers it.

`CapabilityBoundingSet=` and `ProtectClock=` are deliberately absent from the
packaged unit: a systemd user manager inside a nested namespace has only
`cap_wake_alarm` and cannot set a capability bounding set, so those two
directives make `exec` fail with `status=218/CAPABILITIES` before the agent
starts.

Before anything on this host changes it refuses: an unsupported OS or architecture, a glibc older than 2.31, no systemd user manager (Linux) or no logged-in launchd domain (macOS), an archive whose sha256 does not match the digest the release reports, an archive whose inner `SHA256SUMS` does not verify, or an archive carrying a member that is not one of the six packaged files. After that it hands the extracted directory to the packaged `install-agent.sh --prebuilt` and installs nothing itself, so the source-build and prebuilt paths cannot drift. `EBBTOP_ADDR` pre-answers the bind prompt with this host's tailnet/LAN IP; `EBBTOP_PORT` is ignored deliberately, because the packaged service definition fixes the port and the script reports the port it actually starts.

`ebbtop-install.sh` is attached to releases from v0.2.9 on. On an older release that URL is a 404, so install the archive from a checkout as before:

```
EBBTOP_ADDR=<this host's tailnet/LAN IP> ~/ebbtop/deploy/install-agent.sh          # build, install, enable, start; keeps an existing token
~/ebbtop/deploy/install-agent.sh --rollback
```

`EBBTOP_ADDR` is only needed for a fresh install (bind address for
`agent.env`). The unit is `~/.config/systemd/user/ebbtop-agent.service`:
`Restart=always`, `StartLimitIntervalSec=0`, so it rebinds when the address
appears after boot. Enable linger so it starts without a login
(`loginctl enable-linger $USER`).

A second host is one command (no Rust needed there — the binary ships from
your machine, x86_64 Linux targets only):

```
EBBTOP_SSH_OPTS="-i ~/.ssh/mykey" ~/ebbtop/deploy/install-agent-remote.sh user@host
```

It checks the arch, detects the tailnet bind address (or pass it explicitly),
installs and starts the user unit on port 45976, keeps an existing token,
and probes the agent before printing the client setup. Then add the host in
the client via Settings/source picker, one token per host
(`ssh user@host cat services/ebbtop-agent/ebbtop.token`).

### Windows client

For a release that includes `EbbTop-Windows-x64.zip`, download and extract the ZIP, then double-click `Install EbbTop.cmd`. Keep the extracted files together. The launcher opens the install wizard, which asks for confirmation before installing and launching EbbTop.

For releases with individual downloads, get `ebbtop.exe`, `ebbtop-probe.exe`, `install.ps1`, `setup.ps1` and `SHA256SUMS` from the [Releases page](https://github.com/Ebbwater/ebbtop/releases) and compare hashes. In PowerShell on the desktop:

```
mkdir $env:TEMP\ebbtop; cd $env:TEMP\ebbtop
# (place the five downloaded files here)
Get-FileHash ebbtop.exe -Algorithm SHA256      # compare with SHA256SUMS
powershell -ExecutionPolicy Bypass -File setup.ps1            # wizard: install, uninstall, status
powershell -ExecutionPolicy Bypass -File install.ps1 -Exe .\ebbtop.exe -Autostart   # or the plain install
```

`setup.ps1` checks the exe against `SHA256SUMS` first, then runs the same
`install.ps1`, so the result is identical; the wizard adds the prompts, the
uninstall path and `-Purge`. Uninstalling from a folder with only `install.ps1`
means removing the shortcuts, `%LOCALAPPDATA%\ebbtop` and `%APPDATA%\ebbtop`
by hand.

Or fetch the same files from the build host with
`scp "<user>@<agent-host>:ebbtop/dist/*" .` (same hashes as the release).
Fetch the agent token with
`ssh <user>@<agent-host> cat services/ebbtop-agent/ebbtop.token | Set-Clipboard`.

Then click `EbbTop` on the Desktop: the onboarding wizard takes the host
URL and token once (Test checks the connection before saving).

Only build from source if you are changing the client (about 1 GB toolchain, no Visual Studio, no C dependencies in the Windows graph):

```
winget install Rustlang.Rustup                       # once
git clone <your-fork-or-mirror-url>
cd ebbtop
powershell -ExecutionPolicy Bypass -File deploy\windows\build.ps1 -Install -Autostart
```

`install.ps1` copies the exe to `%LOCALAPPDATA%\ebbtop\ebbtop.exe`, keeps `.bak`, makes `Desktop\EbbTop.lnk` (one click) and, with `-Autostart`, a Startup shortcut. No admin. `setup.ps1 -Action uninstall` reverses all of it and leaves `%APPDATA%\ebbtop` alone unless `-Purge` is given.

Config: `%APPDATA%\ebbtop\config.json` (sources, graph window, interface, disk pin, dashboard modules and their order, layout). Log: `%LOCALAPPDATA%\ebbtop\ebbtop.log`, one stats line a minute plus every disconnect, rotated at 2 MiB.

### macOS client

Easiest: download `EbbTop.app.zip` from the [Releases page](https://github.com/Ebbwater/ebbtop/releases), then, from the repo, `bash deploy/mac/setup.sh install --from ~/Downloads/EbbTop.app.zip`. That unpacks it, installs to `/Applications` (or `~/Applications` when that is not writable), clears the quarantine flag and verifies the signature; without `--from` it uses `dist/`, and it offers a local build when neither exists. `bash deploy/mac/setup.sh uninstall` reverses it. Manual route: unzip and `open EbbTop.app`. The bundle is ad-hoc signed and not notarized: it is not Developer ID signed, Gatekeeper has no certificate to check, and the first launch may need **System Settings > Privacy & Security > Open Anyway** (macOS Sequoia removed the right-click > Open bypass). Then onboard with the host URL and token as below. This app is the desktop client; it is not the agent, which is a separate tarball and a separate install (see [macOS agent host](#macos-agent-host-apple-silicon)).

Or build from source. Same workspace, no VM and no exe change: `ebbtop` builds natively on Apple
Silicon (`aarch64-apple-darwin`). `ebbtop-core` has no
Windows-only APIs (tokio/tungstenite, prost, serde, flate2 only); the only
OS-specific code in `ebbtop-gui` is the `windows_subsystem` cfg (a no-op on
macOS) plus the `keyring` v4 crate, which already maps to the macOS Keychain
(service `ebbtop`, one entry per host), and `dirs` for `~/Library/Application
Support/ebbtop/` (config.json, ebbtop.log). `cargo check --target
aarch64-apple-darwin` is clean on this branch (type-check only, not linked).

On the Mac:

```
git clone <your-fork-or-mirror-url>
cd ebbtop
bash deploy/mac/check.sh        # rustup, cargo check (Mac target), cargo test, release build
```

That produces `target/release/ebbtop` (and `ebbtop-probe`). Fetch the token with
`ssh <user>@<agent-host> cat services/ebbtop-agent/ebbtop.token | pbcopy`, launch
`./target/release/ebbtop`, and the onboarding wizard takes it from there. No
`.dmg`; run the binary directly.

### macOS agent host (Apple Silicon)

The agent runs on Apple Silicon Macs too, installed by the same one-line
command as on Linux, and a Mac then appears in the client alongside the Linux
hosts:

```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash
```

Unlike the Linux install it **fails closed**: a nonempty token is required and
the bind address must be loopback or private, with broadcast discovery off by
default. Per-disk throughput, temperatures, Apple GPU metrics, cgroups and
process logs are reported as unavailable rather than guessed. The whole
picture — what is reported, what is not, where state lives, upgrade/rollback/
uninstall, and which checks run natively versus on Linux — is in
[docs/platform-macos.md](docs/platform-macos.md).

## Window

- Status bar: `LIVE` / `STALE` (no new sample for 2 s or more) / `CONNECTING` / `DOWN` with reason and retry time; agent sample time; age; tick p95; reconnect count. Hover age for lag and the full stats line.
- Staleness uses only the desktop clock (time since a *new* sample arrived), so clock drift between the machines cannot cause a false STALE. Lag (agent sample time to now) needs synced clocks and is shown as information only.
- Dashboard modules: one ordered `modules` list is the only source of order, visibility, collapse and target for the whole dashboard, in two zones whose membership is fixed by the module kind. The resource zone holds CPU, GPU, memory, network and disk instances; the process zone below it holds `process-detail`, `workloads` and `process-table` instances (the order they drew in before this list existed). **Add module** appends an instance of any of the eight kinds, and every module header carries an **Actions** menu (Move up, Move down, Remove) that is Tab-reachable and operable with Space/Enter; the header itself still collapses the module. A move reorders within its zone only — zone is a property of the kind, not of the arrangement — and only resource instances carry a column switch. Duplicates carry their own target (a second Disk module pins a second device, a second Network module a second interface, a second GPU module another adapter; a target the host does not report shows that module's own note and never falls back to another device) and the two row-producing kinds carry a persisted per-instance filter and sort preset: a second process table can hold a different filter and sort beside the first, and a second workload roll-up its own clicked workload filter and sort. Clicking a row still selects one process shared by every view; a second `process-detail` instance shows the same selected process and says so in one line, because the client polls one pid per second. CPU and memory describe the whole host, so every instance of them draws the same numbers. Settings → **Modules** lists both groups in one pane (`Resource modules` and `Process modules`) with the same per-row controls, the column switch, the layout choice (`Two columns` / `One column`) and **Reset to defaults** (the eight instances a new install shows, expanded and unpinned — the only action that discards a target and presets). `config.json` stores the list under `modules` (each entry `{"id","kind","column","collapsed","target"}` plus the optional `filter`, `sort` and `desc` presets), the next free id under `next_module_id` and the layout under `module_layout`; an unknown kind drops that one entry (one log line) and a bad id, column, target or preset is repaired on load, never a failed start. `show_cpu`…`show_disk`, the eight `collapsed_*` keys, `iface`, `disk` and the old resource-zone projection are no longer written: they are retired, and a config written by the previous build that still carries them beside `modules` loads with `modules` winning and the extra keys ignored. **Downgrading from this build to the previous one is unsupported** — the previous build has no code to read the process-zone module kinds or the per-instance presets, and the retired `show_*`, `collapsed_*`, `iface` and `disk` keys it expects are gone.
- CPU graph plus per-core meters, temperature, load average and uptime; memory and swap; network rx/tx rates per interface (busiest first, `lo` last); disk usage and per-disk read/write rates; 60 s or 5 min window.
- GPU panel when the agent reports a GPU: name, utilization history graph, load meter, VRAM used/total (NVML used, including the driver-reserved pool — higher than `nvidia-smi` at idle; the meter explains on hover) and edge temperature. Omitted entirely on hosts with no usable GPU.
- Processes: PID, name, user (root in amber), state letter, CPU%, MEM%, RSS. Click headers to sort; filter matches name, user or PID; Esc clears. CPU% is the share of the whole machine (btop's default, not per core). On a host with an NVIDIA GPU and an agent that serves per-process GPU samples (0.6.0+), the table adds two columns after IO write: `GPU%` (dominant-device SM utilization, one decimal) and `VRAM` (summed across devices). A dash means no GPU use was reported for that row in the last ~1 s NVML sample window, not zero use; values are sampled and are not additive across rows, and a forked process sharing a CUDA context can report the same VRAM as its parent. The columns are NVIDIA-only, and are hidden on agents, hosts or window sizes that do not report GPU samples.
- Pin a process: with a row selected, the **Pin** button in the proc header (or `P`) holds that row at the top of the table while everything else re-sorts underneath. The pin is anchored on PID **and** start time, so a recycled PID does not inherit it, and `P` stays inert while you are typing in the filter so the letter reaches the text field. A `pinned <pid>` chip next to the count names what is held and clears it on click; it reads `pinned <pid> (gone)` in amber when the process exits. The pin lasts for the session, not across a restart, and is not written to `config.json`.
- Graphs hatch their gaps: a sample interval longer than 2 s (an outage, a sleep, a dropped connection) is drawn as a shaded, hatched band instead of a straight line joining the samples either side, so a flat stretch is not mistaken for an idle host. This applies to CPU, memory, swap, network, disk and GPU graphs and to the detail pane's CPU and RSS graphs, and the state keeps the last 8 such intervals. A graph never invents the points it did not receive.
- The selected row is readable: the selection fill is `#2a6d8f` (3.09:1 against a panel, above the WCAG 1.4.11 3:1 component minimum) and every cell on it paints white at 5.70:1, because the semantic hues (`DIM`, `ACCENT`, `WARN`, `BAD`) do not reach AA on that fill. Hue is traded for legibility on the selected row only; the fill still marks which row is selected. Ratios and the retained test: `docs/accessibility-audit.md`.
- Accessibility scope: focus order, dialog focus and contrast are audited, and the gaps are recorded rather than claimed closed. Process-table rows are named so a screen reader announces them as rows, the painted gauges are exposed as labelled values, and the row pitch meets the 24 px WCAG 2.2 target size; see `docs/release-notes-0.5.0.md` for what changed and `docs/accessibility-audit.md` for the remaining gaps and the retained tests.
- Workloads: a roll-up pane above the process table groups the sample by the cgroup boundary that owns each process (the container's own systemd unit, a `libpod-<id>` scope for rootless containers with no unit, a transient scope, or the host) with PID count, CPU% and RSS summed, biggest memory first. The two memory columns are named `RSS` and `RSS%` (not `MEM`), and both they and the pane heading explain the number on hover: it is the summed resident set of the visible processes in that cgroup boundary, shared pages count once per process, and helper processes outside the boundary are not counted, so it can read higher or lower than the container runtime's own memory. Every column header sorts the pane (click to sort, click again to reverse, numbers high-first, names A-Z, `▲`/`▼` on the active column) and the default order stays memory-descending. A container that has no unit of its own is shown by its **container name** — the image and full id move to the hover text — so a rootless container is named rather than shown as an id; a container the agent could not resolve keeps the `libpod-<id>` label, marked with a hover that says the name is unresolved instead of inventing one. Sorting by name and the process table's Workload column order by the name that is drawn, so a resolved container sorts under its container name rather than under its id. Click a workload to filter the table to it; click it again, or the chip in the proc header, to clear — a header click sorts without touching the filter. The process table also carries a Workload column, sorted the same way, and the detail inspector names the workload its selected process belongs to. An agent without proto field 8 reports no cgroup, so everything lands in `(host)`; the pane is skipped when the window leaves less than 240 px for it so the table keeps its rows. The workloads and process tables scroll together as a group (like the resource boxes) while each keeps its own independent inner scroll, and hovering a row highlights the matching rows in the other table.
- Selecting a row opens the detail inspector: full command with Copy, CPU time, vmem/shared, start time, cwd, exe, children (click to jump), top threads, and CPU+RSS history graphs.
- Spike observations (opt-in on the host, `EBBTOP_AGENT_SPIKE_RECORD=1`): the **Spikes** button in the status bar opens a window listing what the host recorded over the last hour, strongest peak first, keyed per process incarnation (boot, pid, start time — a recycled PID stays two rows). It states the recording switch, both retention caps, coverage and every gap, truncation and unreadable counts, and says **cannot establish a culprit** when the data cannot name one (nothing at the 1 Hz sample rate, equal peaks). Host-local only: the operator token is required — a paired read-only token never sends the query — and deletion is a host command (`ebbtop-agent --spike-record-clear`), never remote. Contract and limits: [`docs/spike-observations.md`](docs/spike-observations.md).
- Connection guidance: every screen that takes a credential — the wizard, Settings > Sources and Settings > Connection — names the transport beside the address field. It states that the shipped path is plain `ws://` with the token in the `Authorization` handshake header, that a VPN or tailnet tunnel protects it, and that on a shared LAN anyone on that segment can read the token and the pairing code; a `wss://` address instead gets a line saying monitoring over `wss://` is unsupported in this build (the WebSocket client carries no TLS feature) and that pairing is the only TLS-capable hop. The app cannot observe which network it is on, so it names both cases rather than guessing, and it never claims the traffic is safe. This covers the pairing-code path and the manual-token path equally, because both send the same token the same way.
- Sources: the status-bar picker switches hosts (token per host); Settings manages sources, display, modules and connection. The Sources tab's add row takes Name, URL and Token and stores the credential with the host under its name, so one pane adds a host and its token together; the Connection tab's token field overwrites the active source's credential (or gives a source its first one, e.g. after adding a host with no token), and is disabled only while there is no source at all, with the reason drawn beside it. The disk graphs follow the busiest disk or a pinned one.
- Settings opens from the status-bar button or the standard chord: `Ctrl+,` on Windows and Linux, `⌘,` on macOS, and the button's hover text names the chord for the platform you are on. It works while a text field has the keyboard and does not type the comma; pressing it again with Settings already open does nothing, so an accidental chord never discards unsaved edits. The window's close button closes it.
- When a discovery scan finishes and nothing answered, the wizard says why instead of showing an empty list: the three real causes (another segment or tailnet, UDP 45978 blocked, no agent installed), the exact `ebbtop-agent --pair` command with a **Copy command** button, and a reminder that the manual address and token path below works without discovery. The command text stays verbatim in every interface language, like host data.
- Themes: Settings → Theme switches the palette between the built-in `dark` (the default, unchanged from previous releases), `light` and `contrast` (a high-contrast dark scheme). A pick repaints the window immediately and only the theme id is stored in `config.json`; a missing or unknown id resolves to `dark` and is never rewritten. A user theme is one JSON file per theme in the `themes` folder beside `config.json` (17 `#rrggbb` colour keys); the pane opens that folder, reloads it without a restart, and can write the active theme out as the worked example of the schema. A file named like a built-in theme replaces it. A file that fails to parse is reported by name and problem and the app stays on the default palette — never a half-applied one. The three shipped themes are contrast-gated per theme (`dark` keeps the previously audited numbers); user themes are not, and the pane says so. Schema and folder rules: `docs/themes.md`; numbers: `docs/accessibility-audit.md`.
- Language: Settings → Display switches the interface between English, Simplified Chinese (Mainland) and Traditional Chinese (Taiwan); the choice is stored in `config.json` and lasts across launches. Host data stays canonical (hostnames, process names, users, paths and every number are painted as the agent reports them), and the bundled Noto Sans SC/TC faces are compiled in so Chinese renders offline. A stored value the build does not know falls back to English. `docs/l10n-scope.md` lists exactly what is and is not translated, and Settings → Display → Fonts and license shows the bundled font's OFL notice.
- At under 1100 px wide the two columns narrow into two lanes: the graph panels (CPU, GPU) span the frame and memory, network and disk alternate between the lanes — the arrangement earlier releases used for the default set. The upper zone scrolls so the process table keeps about 45% of the height down to the 480x420 minimum, and Settings → Modules → `One column` stacks every module at any width instead.

## Development

### Continuous integration

`.github/workflows/ci.yml` runs its Rust job on a maintainer-operated
self-hosted runner (`runs-on: [self-hosted, Linux, ebbtop-ci]`), not on a
GitHub-hosted machine. That job is therefore not offered to forks or to
outside-contributor pull requests: a PR from outside the project shows no CI
result, and a change is checked locally before it is merged. Run the same steps
the workflow runs, in its order:

```sh
rustc --version && cargo --version
cargo test --locked -p ebbtop-core -p ebbtop-agent -p ebbtop-gui
rustup component add clippy && cargo clippy --locked --workspace --all-targets -- -D warnings
rustup component add rustfmt && cargo fmt --check
cargo build --release --locked -p ebbtop-agent   # host compile check only
```

The last one is a compile check, not the shipped artifact: the release agent is
built inside a pinned older-glibc image by
`deploy/linux/build-agent-glibc-floor.sh`, and a host build links this host's
glibc. The installer and bootstrap fixtures are not all wired into CI: only the
portable and macOS fixtures run, in the GitHub-hosted Apple Silicon job
(`macos-agent.yml`). The Linux update and install-latest fixtures and the
negative controls are run locally. All run offline. The portable and macOS
fixtures need `bash`, `shasum` and `python3`; the Linux ones need `bash` and
`sha256sum`:

```sh
bash deploy/bootstrap/test-install-portable.sh
bash deploy/linux/test-install-latest.sh
bash deploy/linux/test-agent-update.sh
bash deploy/macos/test-install-macos.sh
```

## Plan and acceptance

See [plan.md](plan.md).

## Code signing

**Windows downloads from GitHub are unsigned.** Integrity comes from the
published `SHA256SUMS` over HTTPS: compare the hash of what you downloaded
before you run it. This is not a temporary state — EbbTop applied to the
[SignPath Foundation](https://signpath.org) open source signing program and
SignPath declined the application for insufficient download reputation, so
there is no signing certificate and no pending application. If a SmartScreen
warning or a Defender `!ml` quarantine appears, it is a reputation false
positive, not a modified download: check the hash and decide whether to
exclude it yourself.

**The Microsoft Store is the signed channel.** EbbTop is packaged as an MSIX
for the Store, and Microsoft re-signs it with a Microsoft certificate during
publishing, so a Store install carries a trusted signature and no SmartScreen
reputation problem. The package is built and certified by the `store-package`
and `wack-gate` jobs. **The listing is live**:
[EbbTop in the Microsoft Store](https://apps.microsoft.com/detail/9PJJXH1SBQ23),
free, in en-US, zh-CN and zh-TW. The Store currently serves
`EbbTop-0.4.4-x64.msix` (`0.4.4.0`), published 2026-12-07 (public catalog
readback, 2026-12-10). The listing can
trail the GitHub release: the 0.4.4 notes record that the Store still served
0.4.1 when 0.4.4 was cut, so read the version the Store shows instead of
assuming it matches the latest GitHub release. See
[the Store listing pack](docs/store-listing.md) for the submission copy
and [docs/SIGNING.md](docs/SIGNING.md) for what each artifact carries.

**Automatic Store publishing is on.** A `v*` tag hands the
unsigned MSIX to Store product `9PJJXH1SBQ23`. The `store-publish`
environment carries the credential secrets and `STORE_PUBLISH_ENABLED=true`
is set; the automatic path published `0.4.4` on 2026-12-07. The same
workflow's mutating path also sets the listing What's new text and
re-uploads the listing images from this repository before committing the
submission (see [docs/SIGNING.md](docs/SIGNING.md)); the `v0.5.0` tag was
the first aimed at that path.

Publishing runs in its own workflow, `.github/workflows/store-publish.yml`,
triggered when `windows-build` finishes for a release tag, so a Store problem
can never make the build run red or block `deploy/release/assemble.sh`. Success
there means the submission was **accepted and committed into certification**,
not that the package is live: Microsoft's certification takes up to three
business days, so the job reads the status once and reports it rather than
waiting for `Published`. Rejected, failed, canceled and unreadable statuses
fail the publish job only. With `STORE_PUBLISH_ENABLED` unset the job is
skipped, and a missing secret ends it with a notice instead of a red run.
Prerequisites, the status table and rollback:
[docs/SIGNING.md](docs/SIGNING.md), "Automatic Store publishing".

Both Windows executables already carry the metadata a package needs
(`ProductName` EbbTop, file and product version from the crate version) and
the cross-build refuses to package an exe whose PE version block is missing or
wrong. The build jobs live in one workflow and the Store publish in another, so
neither the recipe nor the Store can drift:

- `.github/workflows/windows-build.yml` `windows-x64` builds the GitHub ZIP
  with `deploy/cross-build-windows.sh` on hosted `ubuntu-latest` with a pinned
  llvm-mingw toolchain.
- The same workflow's `store-package` job builds the MSIX from the same recipe
  with the `store` cargo feature (no in-app updater, since the Store delivers
  updates), and `wack-gate` runs Microsoft's Windows App Certification Kit
  against it on `windows-latest`, uploading the report as an artifact.

`windows-build.yml` triggers on `v*` tags or manual dispatch only, so it never
runs for an ordinary push. `store-publish.yml` triggers on that workflow's
completion (or a manual dispatch naming the tag-push run id), so a red Store run is
never a red build run.
