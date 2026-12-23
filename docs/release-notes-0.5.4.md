# EbbTop 0.5.4

0.5.4 builds on 0.5.3; the pushed agent upgrade and signed-manifest
machinery described there are unchanged and are not repeated here. This
release completes the token-carrier migration: the agent stops accepting
`?token=` on the WebSocket handshake, after the one-release overlap that
0.5.3 shipped. It also adds the opt-in Dev update channel, spike
observations (agent recorder and GUI read path), the first Windows agent
platform slice, the dashboard modules UI, and per-process GPU samples on
the wire and in the process table.

- **Token carrier: the agent removes its `?token=` arm (breaking for
  pre-0.5.3 clients only).** The WebSocket gate now accepts only the
  `Authorization: Bearer` handshake header. A query-only client is
  refused with the existing disposition: the upgrade completes, then the
  connection closes with Policy code 1008 and reason `token refused`; the
  refusal is journalled under the distinct query carrier kind so stale
  clients are visible in `journalctl`. A malformed header, or header and
  query that disagree, remains refused with no try-both; a tokenless
  agent still short-circuits to read-only; equal header and query values
  still accept so a client sending both is not broken. The agent
  `--probe` keeps its legacy retry for pre-0.5.3 agents, and the core
  client keeps its legacy fallback for the same purpose. Covered by
  `carrier_resolution_prefers_the_header_and_never_tries_both` in
  `crates/ebbtop-agent/src/state.rs`,
  `query_only_is_refused_after_the_overlap_release` in
  `crates/ebbtop-agent/tests/pairing_http.rs`, and the agent/ws tests
  moved to the header carrier.

- **Carrier-compat safeguards (`f389b02`).** The client tries the header
  first and falls back once to `?token=` against a pre-0.5.3 agent that
  closes before replying, remembering the legacy use per config and
  announcing it to the GUI (which nags to upgrade the agent and nags from
  evidence rather than a guessed version). Sources persist the last
  readable agent version, so a DOWN host after restart still shows its
  remembered build and the behind-agent notice can still fire. The updater
  gains a `min_agent_for_client` preflight table (soft warning, never a
  hard block) naming the first fully-compatible agent for a client build;
  unknown or malformed versions are never assumed old. Close-before-reply
  is reported honestly instead of "(wrong token?)" in core and GUI
  (en/zh-CN/zh-TW), and the release gate
  (`docs/release-compatibility.md`, `deploy/release/test_compat_gate.py`,
  `ebbtop-core/tests/cross_version_compat.rs`) pins the dual-support
  overlap rule.

## Compatibility

- **Minimum peer versions.** A 0.5.4 agent requires a client of **0.5.3 or
  later** (the header carrier). A 0.5.4 client still works with older
  agents, including pre-0.5.3 agents, via the client-side legacy fallback.
- **Preferred rollout order.** Upgrade agents first, then clients. This is
  preferred practice, not a correctness requirement: a 0.5.4 agent refuses
  pre-0.5.3 query-only clients with an upgrade-then-close, and those old
  clients cannot name the real cause, so confirm no pre-0.5.3 client is in
  use against hosts you upgrade (a pre-0.5.3 client must be upgraded to
  0.5.3 or later to connect to a 0.5.4 agent).
- **Fallback expiry.** Agent-side `?token=` acceptance was removed in
  0.5.4. The client-side legacy fallback (sending `?token=` only after a
  header attempt is closed before replying) is **removed no earlier than
  v0.5.5**, at least one full release after the agent stopped accepting
  it. `min_agent_for_client` still maps 0.5.3+ clients to agent 0.5.3
  (the first agent with the native header carrier).

- **Opt-in Dev update channel (#132).** Settings > Updates (desktop builds
  only) gains a Stable | Dev picker. A Dev check fetches the fixed
  plain-text version asset rather than the releases API, verifies the dev
  tag's `SHA256SUMS`, and offers newer dev stamps; a dev build whose base
  the newest stable has reached is offered that stable instead, and
  installing the migration build never silently switches the channel.
  Downgrade protection and the 24 h cadence are shared with stable. The
  nightly `dev-build` workflow publishes the `dev` prerelease.

- **Spike observations: recorder + GUI read path (#137).** The agent gains
  an opt-in, default-off in-server recorder (`EBBTOP_AGENT_SPIKE_RECORD=1`)
  that keeps up to one hour / 16 MiB of per-process samples keyed by boot,
  pid and start time, with an exact-8-field privacy allowlist (no
  arguments, environment or paths), restart restore, and host-local
  deletion (`ebbtop-agent --spike-record-clear`). The read query
  `get_spike_observations` is operator-only; paired read-only tokens are
  refused with a stable reason and one journalled line per class, and a
  pre-#137 agent is never asked (version-gated). The GUI adds a **Spikes**
  window (hidden in the narrow header) reporting the recording switch,
  both retention caps, coverage gaps, truncation/unreadable counts,
  per-incarnation rows (a recycled PID stays two rows), and an explicit
  "cannot establish a culprit" state where the data cannot name one. See
  `docs/spike-observations.md`.

- **Windows agent platform slice (#126a, read-only).** The agent now
  cross-compiles for `x86_64-pc-windows-gnu` and carries an explicit
  platform gate: Windows fails closed like macOS (nonzero token,
  loopback-or-private bind, discovery off), uses
  `%LOCALAPPDATA%\ebbtop-agent`, reports honest nulls/empty for metrics no
  live Windows host has verified, refuses `kill:` with `ERR_PLATFORM`,
  and builds with GPU collection disabled (NVML/gfxinfo are Linux-only).
  No Windows installer or release asset exists yet; see
  `docs/platform-windows.md` and the `windows-agent-cross-check` CI job.

- **Dashboard modules (#138, #139, #140).** The resource zone is now a
  persisted list of module instances instead of five fixed panels: add,
  remove, reorder, duplicate, per-instance network/disk/GPU targets and
  presets, a Settings > Modules pane, stacked/wide layouts, and legacy
  config migration. Unknown module kinds drop with one log line,
  out-of-range columns clamp, duplicate/zero ids renumber, and a target
  the host does not report shows the module's note instead of falling back.
  The 13 Store listing screenshots were re-rendered for the modules UI.

- **Per-process GPU samples on the wire (#141, #142, #143).** `Process`
  gains repeated `ProcessGpu` (proto field 11) with per-device SM % and
  memory-controller % (mean over NVML samples since the last query) and
  per-pid VRAM (`usedGpuMemory`, absent if null, never additive to device
  used). The GUI adds GPU% and VRAM columns after IO write and before
  Workload, behind three gates: non-narrow layout, agent version 0.6.0+
  (`GPU_PROC_SINCE`, unknown is never old), and a host that reports a GPU.
  The S0 spike on k-server established NVML viability before the wire/UI
  work; the columns stay hidden for 0.5.4 agents (the wire field is
  additive and forward-compatible).

## Limits

- **Windows agent is not installable yet.** #126a is the platform and
  cross-build slice; the packaged Windows installer, service decision,
  bootstraps and release asset remain open under #126 and need a live
  Windows host for acceptance.
- **Per-process GPU is NVIDIA/Linux-only.** The driver returns at most one
  sample per pid per query (no backfill), Windows/macOS report no
  per-process GPU data, and VRAM "used" on the device panel remains the
  NVML v1 value including the driver-reserved pool.
- **Query-only clients are refused by 0.5.4 agents.** Upgrade any
  pre-0.5.3 desktop client to 0.5.3 or later before pointing it at a
  0.5.4 agent; the client-side fallback itself is removed no earlier than
  v0.5.5.
- **Transport remains tailnet/VPN-only plain `ws://`.** No TLS listener;
  see `docs/research/transport-decision.md` (#60).
