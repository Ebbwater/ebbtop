# EbbTop known-gaps closure plan (coordinator tracker)

Plan keeper: coordinator session on l-server, started 2026-12-13.
Source of gaps: `plan.md` § "Known gaps" (9 bullets) + Remaining acceptance step 7.
Method: 10 read-only subagents (one per workstream) report evidence-backed
designs; coordinator synthesizes, sequences, and tracks implementation.
No subagent edits code in round 1 — reports first, diffs after review.

## Workstreams

| # | Workstream | Gap (plan.md bullet) | Agent | Session | Status |
|---|---|---|---|---|---|
| 1 | NVML drift auto-discovery + re-probe + installer preflight | 1 | explore | ses_d8fb21de0ffe81pD8E80qgDCMP | ✅ R2 merged 8c86f64 (+c78f3e4 clippy) |
| 2 | Multi-GPU enumerate-all + wire `index` + history key fix | 2 | explore | ses_d8fb21dd2fferElRcNahpzTHUd | ✅ R2 client merged a66438f (agent side = WS1) |
| 3 | VRAM-used definition: GUI label/hover + wontfix wording | 3 | explore | ses_d8fb21dd1ffezWDis6L4E4IBZO | ✅ R2 merged 916a5ab (DeepSeek-confirmed) |
| 4 | Token carrier: query → handshake header (Tier A compat plan) | 4 | explore | ses_d8fb21dbeffeMZR98JfiWbe3Hk | ✅ R2 merged 754cf2a |
| 5 | TLS transport decision research + #60 pilot plan (Tier C) | 4 (+ #60) | general | ses_d8fb21dbdffeaeDIj6WI310xQj | ✅ R2 merged (f3a36d9, a5ec4c1) |
| 6 | Signed manifest design (Ed25519, key custody, installer verify) | 5 | general | ses_d8fb21d8affeJHhBz7XvH8Tq7k | ✅ R2 merged 63f40cd; ceremony done 2026-12-13 |
| 7 | Discovery unicast + Tailscale-peer targets (client-only) | 6, 9 | explore | ses_d8fb21d89ffemLlhlZkXPUNlDM | ✅ R2 merged 8cfe23f (+3b8101d, 88309b0) |
| 8 | /pair per-source lockout (enrollment DoS) | 7 | explore | ses_d8fb21d37ffe2TcZG274z3ciIs | ✅ R2 merged 4beac93 |
| 9 | Explicit EBBTOP_STATE_DIR + uninstall semantics | 8 | explore | ses_d8fb21d36ffeUUmh5E0y1KDdRa | ✅ R2 merged b24aa29 |
| 10 | Acceptance step 7 procedure + verification-harness inventory | step 7 + all | explore | ses_d8fb21d35ffehAAepx22I54t3n | ✅ R2 merged (feb0920 via e0d2484) |

## Provisional sequencing (revised against reports so far)

- **Phase 0 — no decisions needed:** #3 VRAM hover label (~2 h, WS3 ready),
  #1 NVML auto-discover/re-probe, #8 per-source /pair lockout, #9 state-dir
  pin + purge resolution + startup line (~1 day, macOS template exists),
  #2 multi-GPU (~1–1.5 days; only decision is accepting gpu.rs probe reorder).
  Note: WS1 and WS2 both touch `crates/ebbtop-agent/src/gpu.rs` — sequence
  them as one coordinated diff or back-to-back branches, not parallel edits.
- **Phase 1 — next release:** #7 discovery targets,
  #4 token→header carrier (one-release query fallback).
- **Phase 2 — owner decisions:** #5 TLS (#60 pilot), #6 signing-key custody
  (code design complete; key holder + flow-break are the gates).
- **Operational:** step 7 overnight log check (workstream 10 drafts procedure).

## Closure criteria (per gap)

A bullet in `plan.md` closes only with: merged diff + named test/harness
evidence recorded in `plan.md`, **or** an explicit wontfix-with-rationale
entry (candidates: VRAM definition #3 — hover label + wontfix, WS3;
discovery information content #9; plain-uninstall retention WS9/C-doc).

## Subagent findings (round 1)

### WS7 — Discovery (gaps 6+9), report received

- **Agent needs no change.** Responder is destination-agnostic, answers
  unicast from private/CGNAT sources incl. Tailscale 100.64/10
  (`crates/ebbtop-agent/src/discovery.rs:102-122,223-243`); integration
  harness already proves unicast (`tests/discovery.rs:46-85`).
- **Limit is purely client targets:** `default_targets()` = broadcast +
  loopback (`crates/ebbtop-gui/src/discovery.rs:33-41`); scan bounds in
  core `pairing.rs:141-152` (1400 ms / 3 probes / 24 hosts).
- **Recommended scope, client-only (~3.5–5.5 dev-days):**
  (a) Typed unicast host/IP/CIDR targets in Add-source UI — pure parser in
  core, cap 64 expanded targets, CIDR prefix ≥/26, private-only expansion,
  2 rounds ≥1100 ms apart for unicast (window ~2.4 s only with extras).
  **Required robustness fix:** swallow ICMP `ConnectionReset` recv errors
  when unicast targets are present (today any such error aborts the scan,
  `discovery.rs:97-101` — Windows port-unreachable case).
  (b) Tailscale peers via `tailscale status --json` subprocess on the scan
  thread (2 s timeout, silent fallback, no peer data logged) feeding the
  same capped pool; Windows `CREATE_NO_WINDOW` precedent exists in
  `update.rs:780-793`.
  (c) mDNS/DNS-SD: **rejected** — link-local multicast closes neither gap,
  two-sided change + new dep, macOS agent defaults discovery off anyway.
- Pairing downstream unchanged (`pair_url`, `exchange_blocking` host-agnostic).
- Residuals: routed discovery with no known address = wontfix by design
  (no directory/rendezvous, by design); UDP 45978 firewall; IPv6/ULA
  tailnet peers deferred (IPv4-only scan socket); optional nonce-collapse
  dedupe for same agent via LAN+tailnet IPs.
- Tests: parser/cap unit tests, full parse→scan vs loopback fake responder,
  Tailscale JSON fixture parser, ICMP-swallow test, screenshot fixtures.

### WS2 — Multi-GPU (gap 2), report received

- **Key finding: enumerating NVML alone would be inert on most hosts.**
  `probe()` tries gfxinfo *first* (`gpu.rs:67-70`) and gfxinfo 0.1.2
  hard-codes device 0 (no enumeration API). Fix requires reordering probe:
  direct NVML first (`libnvidia-ml.so.1`, env pin, then default `Nvml::init()`
  for unversioned/DLL coverage), gfxinfo as fallback. Highest-risk item in
  the diff; mitigated by the default-init attempt + gfxinfo fallback retained.
- Plumbing already Vec-shaped end-to-end (`collect_all_gpus() -> Option<Vec<..>>`,
  wire `Option<Vec<GpuMetrics>>`); GUI `gpu_box` already loops with `G{i}` labels.
- **Silent bug to fix with it:** history rings keyed by GPU *name*
  (`history.rs:178-181,385-395`) — two identical cards interleave into one
  ring. Key by `index:name`; both `seen` builders (`history.rs:410-422`) must
  change in lockstep or `bound_names` deletes live rings.
- Change set (~1–1.5 days): agent `gpu.rs` (`index: u32` field, `device_count()`
  loop with per-device skip, probe reorder, factored testable helper);
  core wire `#[serde(default)] index` + `history_key()` helper; history keys;
  GUI lookup keys + `G{index}` label (no renumbering on skipped device).
  Old clients ignore the new field (no `deny_unknown_fields`); old agents
  decode as index 0. Correct degradation both ways.
- Residual wording drafted: NVML enumerates all; gfxinfo fallback (macOS
  Apple GPU — currently reported unavailable — Windows non-NVIDIA WMI,
  AMD/Intel-if-enabled) remains first-GPU-only; AMD needs the off libdrm path.
- No multi-GPU proof host exists in the fleet (GTX 1650, RTX 5080 single);
  evidence = new unit/render tests + single-GPU regression; smoke script
  count≥2 is the gate when hardware appears.
- **Coordinator decision needed:** accept probe reorder (NVML-first) — no
  owner/product decision, but it is the regression-risk item. Recommendation:
  accept, with default-init attempt included.

### WS9 — State dir + uninstall (gap 8), report received

- **Two premise corrections:** `--pair` *already* prints the state directory
  (`main.rs:133`); only the daemon startup line is missing. And **macOS
  already pins** `EBBTOP_STATE_DIR` in fresh `agent.env`
  (`deploy/macos/install-agent.sh:508-517`) — Linux is the gap, so this is
  parity work with a template, not new design.
- Verified latent bug: `--purge` resolves the pairing dir from the
  *installer's shell env only* (`install-agent.sh:917`,
  `ebbtop-install.sh:998`) — a pin present only in `agent.env` makes purge
  report success while elsewhere files survive uncounted. Existing tests
  always re-supply the var to the uninstaller, masking this.
- Retention on plain `--uninstall` is **intentional and documented**
  (reinstall reuse; byte-identical assertions in tests). Recommendation:
  document-as-intended (C-doc), defer a `--clients` flag (4-surface parity
  cost; `--purge` already is the revoke operation).
- Recommended diff (~1 day total): (A) Linux fresh installs pin
  `EBBTOP_STATE_DIR=$SVC` at the 3 guarded printf sites
  (`install-agent.sh:669,835,1046` — upgrade byte-identical guarantee
  untouched); (A′) purge/bootstrap resolve pin with precedence
  shell env > `agent.env` pin (last-wins, plain lines only, never `eval`,
  delete only the 2 known files outside `$SVC`) > `$SVC`; (B) one daemon
  startup line `ebbtop-agent: state directory: …` after `AppState::new()`
  (`main.rs:308`) + `pair_cli` assert + fix stale doc `pairing.rs:3-5`;
  (C-doc) replacement wording for `plan.md:85` + `deploy/linux/README.md`.
- envfile `ALLOWED_KEYS` including `EBBTOP_STATE_DIR` (`envfile.rs:36`) is
  the macOS `--env-file` gate (launchd has no EnvironmentFile); systemd
  reads the same file directly on Linux.

### WS5 — TLS transport decision (gap 4 Tier C / #60), report received

- **#60 bullet 1 (wording) is implemented app-side** (single `network_note()`
  site, all credential surfaces, en/zh-CN/zh-TW, pinned by tests); the W2
  site reflection is the only bullet-1 remainder (handoff documented in
  `docs/issue-60-network-guidance.md:129-146`).
- Options compared (A operator-managed TLS / B TOFU device-CA pin /
  C Caddy sidecar / D HMAC-only):
  - A fails current installs structurally: certs are FQDN-bound
    (`tailscale cert` = Let's Encrypt for `*.ts.net`, 90-day manual file
    renewal), while installs bind/connect by 100.x IP; no public cert exists
    for private names/IPs (shared-LAN case bullet 2 exists for).
  - C still needs client TLS in ebbtop-core, adds a per-host daemon, and
    degrades `/pair` per-source-IP rate limiting behind the sidecar IP.
    Viable only as documented tailnet interim.
  - D (HMAC challenge-response) rejected as sole mechanism: no payload
    confidentiality/integrity, relayable — defense-in-depth inside TLS only.
  - **Recommendation: pilot B** (device CA generated by agent, leaf rotation
    free, fingerprint printed next to the existing `--pair` code = identity
    verified *before* credentials, root-store pinning into per-source
    `RootCertStore` — NOT a dangerous custom verifier), sharing A's
    axum-server `tls-rustls` plumbing. Effort ~3–5 weeks + ~1 week pilot.
- Cross-cutting constraints for any option: new `agent.env` TLS keys must
  join `envfile.rs` ALLOWED_KEYS, and *old* agents refuse the whole file on
  unknown keys (migration messaging); token-out-of-URL carrier change is
  needed under every option (WS4); hand-written plain-TCP `--probe`
  (`probe.rs`) needs an explicit update-or-drop decision; flipping client
  TLS means deliberately replacing the `wss_is_not_supported_by_this_build`
  tripwire test and guidance strings.
- **Owner decision gate** (no transport code before Q1–Q3): 1) shared-LAN
  priority after U1? (if no, bullets 2–3 close as tailnet-only documented);
  2) legacy `ws://` fallback policy; 3) carrier choice. Plus 7 further
  questions enumerated in the report (address universe, expiry appetite,
  CT-log privacy, version floor, revocation authority, sidecar support,
  W2 site text approval). Q10 (W2 text) can proceed independently.

### WS6 — Signed manifests (gap 5), report received

- **Sign the release-level `SHA256SUMS`, not per-archive manifests:** one
  detached Ed25519 `SHA256SUMS.sig` (15th asset) after `assemble.sh:283-288`
  freezes sums; zero member-set churn vs per-archive sigs (which would break
  exact-member-set checks in bootstrap/packagers/upgrade path); one signature
  binds all 12 hashed assets. Inner archive `SHA256SUMS` notably does *not*
  cover `install-agent.sh` itself; release-level does.
- **Verifier: `ssh-keygen -Y verify`** (OpenSSH ≥8.0; stock on Debian 11+/
  Ubuntu 20.04+ floor and macOS). OpenSSL rejected: stock macOS LibreSSL
  lacks Ed25519. GitHub attestations and cosign rejected for the installer
  (verifier binary `gh`/`cosign` not stock on fresh hosts — bootstrap
  problem); minisign rejected (not preinstalled either platform).
- Installer sequence: download signed `SHA256SUMS` + `.sig`, verify with
  key pinned in `ebbtop-install.sh` (allowed-signers, namespace-scoped),
  extract asset line, **cross-check equals API digest** (kills both
  release-entry forgery and old-sig replay), then existing checks unchanged.
  Missing verifier/sig = fail-closed refusal; `--archive` stays offline
  with louder warning + optional `--archive-sums/--archive-sig` signed mode
  + possible `EBBTOP_REQUIRE_SIGNED=1`.
- **Key custody is the decision:** offline maintainer key (recommended;
  authenticates maintainer, but breaks tag-only approval flow — needs
  assemble→sign→publish pause/resume) vs CI secret in `release` environment
  (zero flow change; authenticates CI, not maintainer — weaker claim).
  Rotation via allowed-signers `valid-before` windows; new key rides new
  installer pin. `curl|bash` TOFU stated honestly (installer copy itself is
  the anchor; two-step verified install documented).
- Tests: fixture keypair pubkey `sed`-substituted into a *copy* of the
  installer (never commit fixture private key; no env override — downgrade
  hole); cases for wrong-sig, sig/digest mismatch, missing sig, missing
  verifier, signed `--archive`; both harnesses + Bash 3.2 macOS path.
- Effort: code 2–3 focused days; key ceremony ~½ day initial, ~10 min/release.
  Owner decisions: holder/custody, flow break, rollout strictness +
  `MIN_SIGNED_TAG` legacy gate, `--archive` policy, identity strings.

### WS3 — VRAM definition (gap 3), report received

- Both agent branches converge on NVML v1 `used` (gfxinfo `used_vram()` and
  direct `memory_info().used` are the same call); `nvml-wrapper` 0.10 safe
  API exposes only free/total/used — v2 (`nvmlDeviceGetMemoryInfo_v2` with
  `reserved`) exists only as unwrapped sys bindings, no `Device` handle
  getter, and v2 `used` semantics are disputed (includes vs excludes reserved).
- Only GUI text surface is the VRAM meter (`app.rs:2234-2244`, key `MeterVram`
  "VRAM"/"显存"/"視訊記憶體", `l10n.rs:622`); `meter()` today cannot carry hover
  text (returns `()`, response unused except AccessKit id — `widgets.rs:280-315`).
- **Recommended closure (~2 h): hover-only, value/wire/agent/label unchanged.**
  New `HoverVram` key ×3 locales (drafts in report; macro makes missing-locale
  a compile error; parity tests iterate `Key::ALL` automatically);
  `meter_with_hover` plumbing mirroring `panel_with_note`; pass hover only on
  VRAM meter. New AccessKit-description test modeled on
  `workload_rss_tooltip_explains_the_sum_on_hover`. `plan.md:80` becomes
  wontfix-with-rationale (revisit trigger: wrapper wraps v2 + revalidation
  vs nvidia-smi on GTX 1650 host); README GPU line gets one clause.
- Rejected: v2 subtraction (unsafe FFI dep, unreachable via gfxinfo branch,
  disputed semantics, breaks btop parity, ≥1–2 days); per-process memory sum
  (partial APIs, ~0 at idle — wrong in opposite direction); longer visible
  label (squeezes meter at 640 px, screenshot churn). `ebbtop-probe` line
  unchanged (diagnostic; definition now documented).
- Only external gate: native confirmation of zh-Hans/zh-Hant drafts
  (`docs/l10n-scope.md` glossary process).

### WS10 — Step 7 procedure + harness inventory, report received

- **Step 7 closure is a 3-site `plan.md` edit** (operator runs
  `deploy\acceptance-desktop.ps1` next morning; §(a) output through VERDICT
  only). Also fix stale text: the paragraph at `plan.md:54-59` ("only step 3
  evidenced") contradicts the table (`:63-68`, steps 1–6 Pass 2026-11-09) and
  line 40 — closing step 7 must edit lines 40, 54–59, and row 69 together.
  Draft paste-in text (Evidence row + replacement paragraph + row 69) is in
  the report. PowerShell verdict is canonical; `parse-ebbtop-log.sh` differs
  slightly (recovery-line check vs gap-increase predicate) — use ps1 output.
  REVIEW ⇒ do not record pass; hand-inspect / run shell parser on copied log.
- **Canonical gate:** `cargo test --locked -p ebbtop-core -p ebbtop-agent
  -p ebbtop-gui` (CI `ci.yml:26`, self-hosted Linux; clippy `-D warnings`,
  fmt). Agent additionally: `--release --no-default-features` form (podman-db
  SQLite build guard). macOS CI (hosted `macos-15`) runs agent+core
  no-default-features, GUI tests, portable/macOS installer fixtures, live
  foreground probe. Ignored-by-default (never PR CI): screenshot producers,
  `frame_cost`, live-WS layout (needs served scratch agent).
- **Local-only evidence warning:** `test-prebuilt-install.sh`,
  `test-install-latest.sh`, `smoke-glibc-floor.sh` are **not in PR CI**
  (README:518-523) — coordinator must attach local runs for installer gaps.
  `release-verify.yml` is dispatch/schedule-only, zero PR evidence.
- **Gap→harness proof gaps to respect:** gap 1 has *no* mismatch-simulating
  harness (needs new injectable-probe seam or live-host drill; workspace-green
  alone insufficient); gap 5 needs new valid/bad/missing-sig cases in all
  three bootstrap harnesses; gap 7 needs a new two-source lockout test;
  gaps 2/3 proof = fake multi-entry decode/render tests + l10n parity.
- **Bookkeeping pattern (historical):** dated Evidence row (`plan.md:7-38`)
  + bullet disposition in place (resolved/wontfix one-liner, never silent
  delete/renumber — NVML resolved-note at `:71-74` is the model) + tracker
  status/log + mirror sweep (`deploy/linux/README.md`, README sections,
  `docs/platform-macos.md` known-gaps, `agents.md` **and** `claude.md`
  duplicates for state-dir semantics) + next release-notes bullet/Limits.
  No STATUS.md exists; mirrors are plan.md + this tracker + READMEs.

### WS8 — /pair enrollment DoS (gap 7), report received

- Confirmed by trace: `exchange()` (`pairing.rs:283-318`) takes no source IP;
  the 5-wrong counter is global and persisted, so any segment host deletes
  the pending code in ~5 guesses (~5 s single-IP, ~0.5 s distributed).
- **Recommended: Option A alone** — per-source attempt budget (5 wrong per
  source IP per code, 5th locks that source only, checked pre-compare so
  even the correct code is refused from a locked source), tracker inside
  `PairingStore` keyed `(source_ip, code_identity via expires_at_ms)`,
  in-memory (restart resets budgets but not the code/TTL — quantified:
  5(r+1) guesses per r restarts, hard-bounded by existing 100 ms global
  limiter ≤3,000/TTL = 0.3%; restarting needs local control, not a segment
  capability). Bonus: wrong guesses stop costing an fsync per guess.
  Single-IP security identical to today (5×10⁻⁶). No global invalidation
  ceiling (any finite G reintroduces the kill vector; price table in report).
- Rejected: B exponential backoff (weaker bounds, `pair_lock` hazards,
  worse UX); C multiple concurrent codes (attribution problem; defer unless
  concurrent enrollment becomes a product requirement, +2–4 d).
- Observability: transition-only journal line via existing
  `kill::journal_line` (`ebbtop pair lockout source=<ip> attempts=5`) —
  source IP OK, code/token never; per-request journaling avoided (flood).
- Client-visible: change `TooManyAttempts` reason to source-scoped text
  (re-mint advice is now misleading for locked source); keep 429. Core/GUI
  `LockedOut` next-action wording + l10n copy (`l10n.rs:833,845`) must be
  updated — polished scope 2–3 d vs agent-only 1–2 d. Note: global-limiter
  429 "slow down" is today misclassified as LockedOut by the client.
- Change surface is small: `exchange(source, …)` signature (only production
  caller `server.rs:153`, `ConnectInfo` already in scope), tracker mirroring
  `PairRateLimit` prune/cap, test rewrites at `pairing.rs:601-641` +
  `pairing_http.rs:203-229`, ~9 new unit tests (two-source proof is unit-level
  since loopback HTTP harness presents one source IP; optional 127.0.0.2/.3
  bind HTTP proof). Keep `attempts` field written as 0 to minimize churn.
- Residuals: IP-spray degrades to global-limiter bound (TCP ConnectInfo
  can't be spoofed); shared-NAT source lockout; global-slot contention
  (follow-up: check lockout before consuming global slot).

### WS1 — NVML drift (gap 1), report received

- **Root cause is two permanent latches, not one:** worker `probe_failed`
  (`gpu.rs:134-138`, never reset) *and* metrics-layer `gpu_checked/gpu_present`
  (`metrics.rs:420-437`, store-once, never re-asked). Either alone leaves the
  latch shut. Also: dead `Handle::Nvml` never self-heals (failure mode is
  `None` from collect, only the Gfx zeros path drops the handle today).
- **Auto-discovery design:** candidate roots = `/usr/lib{,64}`,
  `/usr/local/lib{,64}`, `/lib{,64}`, `/usr/lib/nvidia`, `/usr/local/cuda/lib64`,
  every immediate subdir of `/usr/lib*` (+ its `nvidia/` child); keep
  `libnvidia-ml.so.<dotted-version|1>`, exclude unversioned + `stubs/`;
  kernel-exact (`/sys/module/nvidia/version`) first, then version-descending
  (numeric tuple), dedupe by canonical path, cap 8 attempts. `init()` *is*
  the version check (`LibRmVersionMismatch`), so trial-init any order is safe.
  No `ldconfig -p` parsing (soname attempt already consults ld.so cache;
  versioned files are what it's for). Pure helpers outside the gpu-feature
  worker mod so they test under `--no-default-features`. On this host today
  only the soname target exists — discovery pays off exactly when a second
  versioned file survives.
- **Re-probe:** worker `probe_failed` → `next_probe_at` + failures counter,
  backoff `min(60s·2^(n-1), 300s)` pure fn; drop handle on `None` collect too.
  Metrics gate becomes time-aware (60 s; `gpu_present` stored unconditionally
  on due probes — current first-swap guard must go). Both tiers mandatory.
- **Journal line:** pure `journal_probe_line()` via existing
  `kill::journal_line`, basename-only + allowlisted `err_kind` (never
  libloading error text — can embed paths): emitted once per process +
  once on failure→success recovery. `tracing` rejected (not in shipped builds).
- **Installer preflight (warn, never refuse):** bootstrap `preflight_linux()`
  + packaged `gpu_note()` next to `journal_note()`, same wording, one line
  each (match / mismatch-with-lib-on-disk / mismatch-without-lib-reboot /
  no-module). Override seam `EBBTOP_NVML_SYS_VERSION_FILE` for fixtures
  (absolute `/sys` paths can't be PATH-stubbed). Bootstrap verify parses `gpu:`.
- **Precedence conflict with WS2 (coordinator reconciliation required):**
  WS1 preserves current order (gfxinfo → soname → pin → discovered);
  WS2 requires NVML-first or enumeration is inert where gfxinfo wins.
  Combined design: direct-NVML attempts (soname → pin → discovered →
  default-init) first, gfxinfo fallback second; WS1 ProbeInfo/journal
  reporting carries the source either way. WS1+WS2 land as one gpu.rs diff.
- Effort M (~1–2 days incl. real-host validation). Residual reboot case:
  no matching userspace lib on disk (apt purged old version etc.) — journal
  line now says so with both versions; re-probe picks up a later-extracted
  matching lib without restart. Env pin NOT in macOS envfile allowlist
  (Linux-systemd-only mechanism; any new knob needs both gpu.rs + allowlist).

### WS4 — Token carrier Tier A (gap 4), report received

- **Deploy order is the design:** agent first (accepts header *and* query
  fallback), then clients. New client → old agent fails as upgrade-then-close,
  indistinguishable on the wire from wrong-token (`probe_hint`/`AuthRefused`
  misdiagnosis — highest rollout risk, mitigated by order + optional
  "agent may predate header auth" wording clause). Retry-with-query rejected:
  reintroduces URL carrier on the failure path.
- **Client surface is tiny:** exactly 2 production connect sites in
  `ebbtop-core/src/client.rs` (`probe_once`, `session()`), GUI adds none.
  tungstenite 0.30 `Request` + `headers_mut().insert(Authorization)` verified
  in locked deps; no new dependency (`http` via tungstenite re-export).
  `connect_url(base, token)` signature retained one release but stops
  appending and *strips* any pasted `?token=` (else old addresses reintroduce
  the carrier / trip conflict rule). `wss_is_not_supported` test untouched.
- **Server:** axum 0.7 `WebSocketUpgrade` has no headers accessor — add a
  coexisting `HeaderMap` extractor (precedent: upgrade handler).
  Factor Bearer parse from `upgrade.rs:501-516` (reuse parse only; ws keeps
  `AppState::authenticate` operator-priority, NOT `authenticate_operator`).
  Conflict rule: malformed header ⇒ reject; header≠query ⇒ reject both ways
  (no try-both — scope confusion); equal ⇒ accept; header-only/query-only
  (fallback, one release)/neither ⇒ respective arms; tokenless agent
  shortcuts to ReadOnly before conflict logic. Refusal stays
  upgrade-then-close (no invented 401).
- **Agent `--probe`** (hand-written std-only): path becomes `/ws`, header
  line added, CRLF-in-token guard before write, pure builder for tests.
  Scripts (`smoke-glibc-floor.sh`, io-rates probe) migrate same release.
- **Scrubbing stays indefinitely** (`scrub`/`redact`): fallback release +
  adversarial pasted URLs + arbitrary error text; only the append branch
  dies now, server query arm dies at Step 7. Optional: extend `scrub()` to
  mask `Bearer …` form.
- **Cockpit-360:** drop-in at bump (public API untouched; no new crates ⇒
  no THIRD-PARTY churn), but **Step 7 fallback removal must sequence after
  the cockpit pin bump** — recorded as release-train constraint.
- Effort ~2–3 focused days; Step 7 ~0.5 d next release; cockpit bump ~0.5 d
  in its own repo. Non-goal wording drafted: carrier ≠ encryption, GUI
  "shared LAN can read token" line stays true and must not soften.

## Coordinator synthesis so far

- Implementation-ready (Phase 0): WS3 (~2 h), WS9 (~1 d), WS2 (~1–1.5 d,
  pending coordinator acceptance of probe reorder), WS7 client-only Phase 1.
- WS6 design complete; implementation gated only on owner key-custody decision.
- GPU file contention: WS1 + WS2 both edit `gpu.rs` — sequence, don't parallelize.
- TLS (WS5) depends on WS4 carrier decision; both gated on owner Q1–Q3.
- Phase 0 now fully scoped: WS3 (~2 h), WS9 (~1 d), WS8 Option A (1–3 d
  depending on client-copy polish), WS2 (~1–1.5 d), WS1 pending report.
- **All 10 reports received (2026-12-13).** Round-1 investigation complete.
- Final sequencing:
  - **Phase 0 (implement now, no owner decisions):** WS3 VRAM hover (~2 h) +
    WS9 state-dir pin/purge/startup (~1 d) as standalone diffs; WS1+WS2 as
    **one coordinated gpu.rs diff** (~1–2 d combined: NVML-first probe order
    per WS2 with WS1's soname→pin→discovered→default-init attempt list,
    enumerate-all, two-layer latch fix, journal line, installer preflight);
    WS8 Option A (1–2 d agent-only, +client copy polish to 2–3 d).
  - **Phase 1 (next release):** WS4 Tier A (~2–3 d, agent-first rollout,
    fallback removal Step 7 sequenced after cockpit-360 pin bump) +
    WS7 discovery targets (~3.5–5.5 d client-only).
  - **Phase 2 (owner-gated):** WS5 TLS pilot B (~3–5 wks; Q1–Q3 gate) and
    WS6 signed manifests (code 2–3 d; key-custody decision gate).
  - **Operational:** step 7 overnight run (WS10 procedure; needs Windows
    desktop evening+morning — owner action).
- Decisions taken by coordinator: WS2 probe reorder **accepted** (with
  default-init attempt + gfxinfo fallback); WS8 Option A adopted, B/C
  rejected/deferred; WS9 C-doc over `--clients` flag; WS7 mDNS rejected;
  WS3 wontfix+hover over v2 subtraction.
- Decisions reserved for owner: WS5 Q1–Q10 (shared-LAN priority first);
  WS6 key custody + flow break + rollout strictness; step-7 overnight run;
  native zh confirmation for WS3 HoverVram drafts.

## Log

- 2026-12-13: 10 subagents launched (read-only round 1). Awaiting reports.
- 2026-12-13: WS7 (discovery) report received and recorded above. 9 pending.
- 2026-12-13: WS2 (multi-GPU), WS9 (state-dir/uninstall), WS5 (TLS decision)
  reports received and recorded above. 6 pending (WS1, WS3, WS4, WS6, WS8, WS10).
- 2026-12-13: WS6 (signed manifests), WS3 (VRAM label) reports received and
  recorded above. 4 pending (WS1, WS4, WS8, WS10).
- 2026-12-13: WS10 (step 7 + harnesses), WS8 (/pair lockout) reports received
  and recorded above. 2 pending (WS1, WS4).
- 2026-12-13: WS1 (NVML drift), WS4 (token header) reports received.
  **10/10 round-1 reports in.** Synthesis finalized above; Phase 0 ready
  to implement. Awaiting owner decisions for Phase 2 + step-7 run.
- 2026-12-13: **Owner decisions recorded:** scope = Phase 0+1; TLS =
  tailnet-only (**no pilot** — WS5 docs-only closure, fallback policy n/a);
  signing = **offline maintainer key, fail-closed** (placeholder pin until
  key ceremony; no real key in repo); WS8 = polished scope; WS3 = **hold
  for native review** (branch prepared, not merged); step 7 = owner asks
  whether long-running kyler-desktop log suffices (WS10 runbook will settle:
  script is a read-only parser — fresh overnight only needed if existing
  log span doesn't cover a night).
- 2026-12-13: **Round 2 launched** — same 10 sessions as implementers, each
  in isolated worktree `/home/kyler/workspace/ebbtop-ws<N>-round2` on branch
  `impl/ws<N>-*`, declared file ownership, no push/merge (coordinator merges).
  WS1 owns all `gpu.rs`; WS2 owns wire/history/GUI keys; WS5 docs-only;
  WS10 baseline tests on main + step-7 runbook (no code).
- 2026-12-13: WS5 R2 branch merged (`07339c6` via `f3a36d9`, append-only docs,
  diff-check clean) + coordinator disposition commit `a5ec4c1` (plan.md gap-4
  tier-C bullet closed-by-decision text + README transport posture sentence;
  README `?token=` lines await WS4 merge). #60 closing comment drafted by WS5
  (in its report) — paste at close time; bullet-1 W2 remainder stays open.
  9 R2 branches pending.
- 2026-12-13: WS10 R2 merged (`feb0920` via `e0d2484`): step-7 runbook
  `docs/step7-overnight-runbook.md` (answer: existing long-running log
  suffices if printed span covers a night — helper is read-only parser,
  run anytime; fresh night only if span lacks overnight period, e.g. after
  2 MiB rotation). **Baseline on a6522e3:** canonical cargo run fails ONLY
  `a_broadcast_probe_reaches_an_all_interfaces_socket` (Elapsed — this host
  cannot route limited broadcast; same test macOS CI skips). Per-crate:
  core 136, gui 361 (+10 ignored), agent-skip-broadcast 243 (+1 ignored) —
  **740 passed, sole known failure = broadcast test**. Merge gate: any
  canonical failure other than that test is a regression. 8 R2 branches pending.
- 2026-12-13: WS3 R2 complete on held branch `impl/ws3-vram-hover` (`1153acf`,
  widgets meter_with_hover + HoverVram ×3 + AccessKit test; gui l10n 31 passed,
  new hover test 1 passed, fmt clean). **Not merged** per owner hold (zh drafts
  pending native confirmation; flagged in commit body, l10n comment, and
  docs/l10n-scope.md). Merge hotspot vs WS2 in app.rs gpu_box VRAM meter call —
  resolve by keeping meter_with_hover + HoverVram arg. 7 R2 branches pending merge.
- 2026-12-13: WS2 R2 merged (`2759496`+`cfd1960` via `a66438f`): wire `index`
  additive + `history_key()`, history keys/seen lockstep, GUI `G{index}` labels.
  Post-merge on main verified: ebbtop-core **139 passed**, gui gpu **3 passed**.
  WS1 agent side (enumerate-all + serialization) still pending — gap 2 closes
  only when WS1 lands. 6 R2 branches pending merge (+WS3 held).
- 2026-12-13: **Round 2 complete.** Merged: WS1 `b249c16` via `8c86f64`
  (+clippy fix `c78f3e4`), WS2 via `a66438f`, WS4 via `754cf2a` (one doc
  conflict resolved keeping WS5+WS4 sections), WS9 via `b24aa29`, WS8 via
  `4beac93`, WS7 via `8cfe23f` (+integration fixes `3b8101d`, `88309b0`:
  probe field Grid layout, scope-note wording, empty-galley test sweep),
  WS6 via `63f40cd` (placeholder pin; **key ceremony pending owner**).
  Coordinator docs pass `3a9e2ec` (18 asserted replacements: plan.md gap
  bullets 1/2/4-carrier/5/6/7/8/9, README carrier/NVML/discovery lines,
  core pairing comment). **Final gate on merged main:** fmt clean, clippy
  workspace `-D warnings` clean, core **148 passed**, gui **370 passed**
  (+10 ignored), agent skip-broadcast all green (lib 198-top-line run;
  pairing_http 25), agent release build OK, `test-install-latest.sh`
  **37/37** (WS1 NVML + WS6 signed + WS9 pin cases coexist),
  `test-install-portable.sh` 14 passed/6 bash32-skips, release-workflow
  unittests 62 OK, screenshot suite 4 passed + onboard eyeballed.
  Sole known failure remains the pre-existing broadcast-routing test on
  this host (also skipped in macOS CI). **Not pushed, not released, live
  agent untouched** (still v0.5.2). WS3 held branch `impl/ws3-vram-hover`
  @`1153acf` unmerged pending native zh confirmation. Remaining owner
  actions: key ceremony (WS6 commands in docs/SIGNING.md), step-7 run on
  kyler-desktop (runbook merged), WS3 native review, then push/PR/release
  decision + cockpit-360 pin bump before WS4 fallback removal.
- 2026-12-13: **Owner-directed follow-ups done:** (1) DeepSeek subagent
  (`opencode-go/deepseek-v4-pro`, ses_d8f8cdbd) confirmed both HoverVram zh
  drafts as-is, lifted hold flags (`b89113c`); WS3 merged via `916a5ab`
  (post-merge l10n 31 + hover 1 + gpu 3 green) + docs `c2b4ef4` (plan bullet 3
  wontfix text, README clause). (2) **Key ceremony executed:** offline
  Ed25519 key generated on l-server (`~/.ssh/ebbtop-release-signing`, mode
  600, passphrase-less — owner may add via `ssh-keygen -p`, pin unaffected),
  fingerprint `SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0` pinned in
  ebbtop-install.sh, `MIN_SIGNED_TAG=v0.5.3`, SIGNING.md updated; sign+verify
  smoke green; harness 37/37 with real pin. Committed `d9c9474` and **pushed
  ebbtop main** (`a6522e3..d9c9474`, prerequisite for the cockpit pin fetch).
  (4) **Cockpit-360 pin bump done:** rev `0bfde2a` (0.5.0) → `d9c9474` (0.5.2)
  on branch `feat/ebbtop-full-native`, commit `27998ee` (not pushed):
  cargo update changed only ebbtop-core, `cargo check -p cockpit-ui` green,
  feature unification re-verified unchanged, THIRD-PARTY-NOTICES regenerated
  (license-clean), `?token=` strings updated to header wording. Ebbtop main
  is ahead 4 locally (WS3 merge + docs, unpushed). Still owner-pending:
  step-7 run on kyler-desktop, push/release decision, cockpit push.
- 2026-12-13: **CI watch + macos-agent fix.** Pushed ebbtop main (through
  `f07a835`) and cockpit `feat/ebbtop-full-native` (`27998ee`) per owner.
  Ebbtop `ci` + `macos-gui` green on both pushes; `macos-agent` failed
  (runs 49140803784, 49141844278) solely on WS8's distinct-source HTTP test
  binding 127.0.0.2/.3 loopback aliases — refused on hosted macOS
  (`AddrNotAvailable`), allowed on Linux. Fixed in `ce55966` (probe-bind
  both aliases, skip with note where unavailable; unit tests carry the
  semantics) and pushed; re-ran all three workflows on `ce55966`:
  **ci ✓, macos-gui ✓, macos-agent ✓**. Cockpit push triggered no CI
  (`ci.yml` push is main-only + pull_request; verified locally via
  `cargo check -p cockpit-ui` instead) — CI evidence comes with its PR.
- 2026-12-13: **Round 3 launched (goal: close P0–P5 with 5 subagents).**
  SA1/P0 release-verify version-aware fix (worktree ebbtop-p0-round3);
  SA2/P1 cockpit PR #16 merge origin/main + push branch (in-place);
  SA3/P2+P4 step-7 SSH attempt to kyler-desktop (100.87.242.100 online) +
  #60 comment + W2 site search (no local site repo); SA4/P3 v0.5.3 notes +
  rehearsal + signing smoke (no tag/push/sig-commit — owner button remains);
  SA5/P5 implement #91 A-10/A-11 + backlog specs doc. Coordinator merges
  P0 (push + dispatch release-verify), P3 prep, P5; P1/P4 external actions
  by SA2/SA3. Newly found P0 evidence: daily release-verify run 49167166424
  failed — WS6 `define` emits SHA256SUMS.sig for v0.5.2 (15 vs published 14).
- 2026-12-13: SA3 (P2+P4) done. **P2 BLOCKED on owner:** kyler-desktop SSH
  denied for kyler + kylernunan (BatchMode, exit 255; scp same) — no verdict,
  no PASS recorded. Packet merged (`e412f95` via `7146979`):
  `docs/step7-owner-packet.md` with exact owner command + paste-ready
  plan.md edits. **P4 done modulo owner merges:** #60 disposition comment
  posted (issuecomment-7684958510, issue stays open for W2 remainder);
  W2 site edits on Ebbwater/ebbwater branch `w2-transport-wording`
  @`25a1365` (pushed, main untouched) with two correct deviations from the
  old draft (header carrier; ws pairing is plain http) — owner review +
  Privacy date bump before site merge; key fingerprint verified against
  pin, backup/passphrase commands in packet (owner executes).
- 2026-12-13: **Round 3 progress:** P0 merged (`d517f29` via merge) + pushed;
  manual release-verify on v0.5.2 = **success** (run 49195109432) — daily
  regression closed. P1: SA2 merged origin/main into PR #16 branch
  (`85ae464`, only CHANGELOG conflicted), coordinator fixed pin-bump fallout
  (`arch` fixture, `0d5382e`, cockpit-ui tests green) and pushed; PR checks:
  Linux/macOS/Windows/cross-build ✓, **MSIX ✗** — branch's `/releases/latest`
  literals trip main's store guard; SA2 follow-up dispatched to cfg-gate the
  ebbtop install runner out of `store` builds + push + watch. P3 prep merged
  (`6844e38` via `6eb31f7`: release-notes-0.5.3 + runbook; rehearsal 50/50,
  real-key signing smoke green on throwaway files), version bumped to 0.5.3
  (`c4855ce`: Cargo.toml/lock/AppxManifest), store-listing renewed
  (`c55e531`, measured 935/366/384, old blocks moved to Previous). Tag +
  sign-commit + publish remain the owner button per runbook. P5: #91 merged
  (`e25330b`+`0f954c8` via merge; a11y 25 + l10n 31 green on main) — A-11
  AccessKit language plugin done, A-10 was already resolved in-tree;
  `docs/backlog-next-specs.md` scopes #92/#132/#126/#93/#94/#54/parents.
- 2026-12-13: **Round 3 complete.** P1 closed pending PR-merge click:
  SA2 follow-up `a64ca1e` cfg-gates the EbbTop install/upgrade runner out
  of `store` builds (MSIX guard literals gone from store binary, verified
  via local strings proxy + both feature sets' check/clippy/test green);
  PR #16 verified MERGEABLE/CLEAN with all 6 checks SUCCESS incl. MSIX
  (run 49196846784) and WACK. Ebbtop CI on the P0/P3/P5 push (`25531a3`):
  ci ✓ macos-gui ✓ macos-agent ✓. Remaining owner buttons: merge PR #16,
  step-7 run (SSH blocked), tag v0.5.3 + sign + publish (runbook ready),
  site branch merge + key backup/passphrase, push of this tracker commit.
- 2026-12-14: **v0.5.3 signed release completed + remaining closures.**
  Cockpit PR #16 **merged** (merge commit `02ee98c`). Ebbtop v0.5.3 tagged
  at `0794230` and published per RELEASE-0.5.3-RUNBOOK: release run
  49198039678 (bind/assemble ✓, publish fail-closed ✓ first pass, rerun
  after signing ✓ success); SHA256SUMS signed offline (sums sha
  `69a436c3…` matched assemble manifest; independent verify fingerprint
  `SHA256:EEK4FQCel…`), sig committed `12ecda3`. Independent readback:
  15 assets verified, every URL 200. `release-verify` dispatched =
  success (catalog PENDING_CERTIFICATION expected). Store-publish run
  49199393486 = **success** ("certification is still pending" annotation;
  submission accepted, catalog not yet serving 0.5.3). §7 pilot on
  l-server: `result=installed version=0.5.3`, probe ok, journal shows new
  `state directory:` + `ebbtop gpu probe source=soname … result=ok` lines.
  P5 next slice: #94 live recorder proof merged (`bfddd36` via `516830e`;
  identification exact, cost ≈0.44% of one core, doc
  `docs/issue-94-recorder-live-proof.md` with draft #56 comment). P2
  step-7 remains **blocked on owner** (SSH/Tailscale-SSH both denied from
  l-server; packet on main). P4 site branch + key backup remain owner
  actions. Remaining backlog issues stay open with specs in
  `docs/backlog-next-specs.md` (#92 needs Windows/Narrator access, #126
  needs live Windows host, #132 is the next implementable slice).
- 2026-12-14: **Step 7 recorded (REVIEW, not PASS).** Owner ran the helper
  on kyler-desktop (user `offic` — explains prior SSH denials): span
  2026-12-11T09:28:53-0800..2026-12-13T19:24:05-0800, 5898 summaries,
  `interval_p95` max 4883 with 7/5898 lines ≥2000 ms — all clustered
  2026-12-11 18:18–18:24 PT (reconnects 10→22, gaps 16→39, worst sample
  10.4 s), then clean recovery and no further ≥2000 ms line in ~49 h.
  l-server journal corroborates: no agent restart 02:10–02:30 UTC, but
  tailscaled magicsock endpoint flapping/DERP at 02:11–02:16 — transport
  blip, not an EbbTop defect. `plan.md` Evidence row + summary + stale
  paragraph + row 7 updated accordingly. Also fixed en route:
  `acceptance-desktop.ps1` PS5.1 parse failure (UTF-8 em-dashes, no BOM)
  → ASCII-only (`9a2a536`).
- 2026-12-14: **Round 4 launched (continue):** next backlog slice #132
  (opt-in Dev update channel) dispatched to subagent `ses_d8d4fcc4` in
  worktree `ebbtop-dev132-round4` per `docs/backlog-next-specs.md` §#132
  (core compare pinning, config channel + Settings picker, dev check via
  fixed version asset + dev→stable migration, dev-build.yml manual+nightly
  with version-last publish, README/Beta-reservation docs). Coordinator
  merges + tests + decides on first manual dev dispatch after report.
  Still owner-pending from round 3: W2 site branch merge, key
  backup/passphrase, SIGNING.md stale store-trigger paragraphs (flagged
  by SA4 runbook §6; fix at next docs pass).
- 2026-12-14: **#132 Dev channel implemented, published, and closed.** The
  round-4 subagent died on a server error after 2 commits; coordinator
  verified its partial work (gate green: core update 14, gui update 50,
  l10n 31, store-feature check, fmt, clippy), finished the remaining
  workflow commit (`19ad166`) and README/Beta-reservation docs (`8860c70`),
  merged (`1aba192`), re-ran the full gate (core 149 / gui 382 / agent 271,
  fmt+clippy clean), pushed, and dispatched the first `dev-build`
  (run 49223835202: stamp ✓, workspace tests ✓, Windows ✓, macOS ✓,
  publish ✓). Public `dev` prerelease verified: version asset
  `0.5.4-dev.1`, 11 assets, sums cover all. Issue #132 closed with evidence
  (issuecomment-7689378856). Nightly schedule is now live (03:23 UTC).
  Remaining operator check: a real client opted into Dev being offered the
  build (the opt-in itself).
- 2026-12-14: **Backlog closure pass (coordinator-verified, then closed):**
  #91 closed (A-10 already resolved in-tree; A-11 tree-level language plugin,
  issuecomment-7689398668); #71 / #72 / #73 closed after verifying every
  acceptance item in the tree (presence test `a11y_painted_metrics_are_in_the_tree`,
  row role/name/bounds test, inverted `wcag_258_pointer_targets_meet_the_minimum`,
  audit Resolved sections, store-listing sentences removed); #74 closed (all
  seven findings Resolved in the audit; store-listing statement block verified
  byte-identical to the audit draft by script); #57 closed (prototype PR #68 +
  2026-12-06/08 measurements + wire slice #106 shipped in v0.5.2). Open
  issues: 9 → then 8 (#126, #94, #93, #92, #60, #56, #55, #54). Two round-5
  subagents in flight: same-PID reuse live proof for #94 (PID namespace
  forcing) and the U1 packet gap audit for #93/#55 (docs + draft #55 comment).
  Remaining after those: #92 (needs a human at Windows Narrator), #126
  (needs a live Windows host), #60 W2 (site-repo owner action), #56 (GUI
  read-path slice to be filed on ship), #55/#54 (owner/U1-gated).
- 2026-12-14: **#94 closed; GUI read-path slice filed as #137.** Round-5
  subagent forced live same-PID reuse (private PID namespace +
  `ns_last_pid`): pid 4000 held a 1-thread burner, was reaped, then a
  4-thread burner with another comm; the recorder file keeps two
  identities (`start_ticks=10901089 ebb94reuseA` / `10901693 ebb94reuseB`)
  matching live `/proc/4000/stat`, and a pid-keyed view would have
  fabricated a 94%-of-a-core cross-incarnation delta. Proof doc merged
  (`67a7e0b` via `b142866`), recorder tests 9 passed. Evidence posted on
  #56 (issuecomment-7689535074) and #94 (issuecomment-7689538420); #94
  closed with all four acceptance items met. Per #94's acceptance, the
  GUI read-path slice is filed as **#137** (agent in-server opt-in +
  version-gated query + retention/token/deletion policy; GUI gap/identity/
  uncertainty states; privacy copy; tests). Open issues now: #126, #137,
  #93, #92, #60, #56, #55, #54. U1 gap-audit subagent still in flight.
- 2026-12-14: **#93 closed (U1 packet gap audit).** Round-5 subagent audited
  the five packet files against every #55 checkbox (41 items: 16 satisfied,
  12 partial, 13 missing) and closed every gap by packet edit except the
  owner-gated ones; merged `25abc9e`+`92ac465` via `85f9427` (986→1200
  lines, diff-check clean, no identifiers). Key fixes: per-class timing
  fields (previously absent), per-class disposable-host kits, landing/help
  definitions, and removal of a guide instruction that kept the `POST /pair`
  reply (live read-only token + host name + nonce) with the sheet. Audit
  posted on #55 (issuecomment-7689639516); #93 closed
  (issuecomment-7689642428). #55 remains open on owner approval of
  recruitment channels + sessions. Open: #137, #126, #92, #60, #56, #55,
  #54 — of which only #137 and #126 are engineering-actionable now.
- 2026-12-14: **Round 6 dispatched (after a billing hiccup).** The first two
  round-6 subagents died instantly on "OpenCode Go balance empty" (paid
  provider) before doing any work; their worktrees/branches were created but
  clean at base 55c97a5. Re-dispatched both on the free DeepSeek model
  (`opencode/deepseek-v4.1-flash-free`, consistent with the owner's earlier
  explicit DeepSeek request): `ses_d8cbb9ab2` for #137 agent-side
  observations (in-server opt-in recording, operator-only ws query,
  host-local deletion, 1h/16MiB bounds) in worktree ebbtop-137a-round6;
  `ses_d8cbb9ab0` for #126a Windows agent (cross-compile check, platform
  enum, gpu decision, honest nulls, CI job) in worktree ebbtop-126a-round6.
  Paid-provider balance is a harness/billing issue, not a code blocker;
  free-model subagents proceed.
- 2026-12-14: **#137 agent side merged (`b0e03e4`, pushed).** The
  re-dispatched free-model subagent found uncommitted work from the
  billing-failed run and finished it: `observations.rs` (~1054 lines),
  `get_spike_observations` ws query (operator-only; read-only tokens refused
  with stable reason + one journal line per class), in-server opt-in
  recorder (default off, zero cost when off), 1 h/16 MiB bounds with span
  cap first-class, restart restore, `--spike-record-clear`, exact-8-field
  privacy, docs/spike-observations.md. Verified locally: 290 passed with
  the known broadcast test skipped, fmt+clippy clean. GUI read path
  dispatched (`ses_d8cb32e2`, free DeepSeek) in worktree
  ebbtop-137gui-round6 against the merged contract. #126a Windows subagent
  (`ses_d8cbb9ab0`) still running; merge #137 GUI first, then #126a
  (main.rs hotspots in the agent slice are localized per subagent report).
- 2026-12-14: **#126a merged (`aaa7a91`, pushed).** Free-model subagent
  finished the Windows-agent platform slice: `Platform { Linux, MacOs,
  Windows }` enum (Windows = fail-closed Enforce, `%LOCALAPPDATA%` state
  dir), GPU feature OFF on Windows (collectors Linux-only; deps under
  target cfg), honest nulls for unavailable metrics, kill stays
  `ERR_PLATFORM`, `docs/platform-windows.md`, and a
  `windows-agent-cross-check` CI job. Its branch (based on 55c97a5) was
  folded with main's #137 merge first (`3da0daa`, no conflicts), then
  verified: Windows cross-check green with default + `--no-default-features`,
  lib 220, fmt+clippy clean; post-merge main gate: agent 294 (skip
  broadcast), core 149. **#126 stays open** for 126b (packaged installer
  + service decision) / 126c (bootstraps) / 126d (packaging/CI/docs) and
  live Win11 verification — all owner-host-dependent. #137 GUI read-path
  subagent (`ses_d8cb32e2`) still running.
- 2026-12-14: **Round 6 complete: #137 fully closed (`44ed978`, pushed).**
  The GUI-read-path subagent died on the free-plan quota after leaving ~1,620
  uncommitted lines plus one borrow error; the coordinator finished it by hand:
  fixed the egui `open` borrow (close through a flag), caught two real layout
  regressions the partial work introduced (a new top-bar control squeezed the
  480 px header and shifted the documented tab order), hid the control in the
  narrow header, updated the a11y pins **together with** the audit table (zoom
  census 169→170 visible runs at 100 %, Kill at tab index 14), added the README
  bullet, fixed a clippy doc-comment, committed `fd1748e`. Local gate: gui 382 /
  core 161 / agent 294 (broadcast skipped), fmt + clippy clean, Store feature
  clean. CI after push: **ci ✓, macos-gui ✓, macos-agent ✓**. Issue #137 closed
  with evidence (issuecomment-7690928213).
  Open issues: **6** — #126 (Windows agent; 126b–d need a live Windows host),
  #92 (Narrator pass; needs a person), #60 (W2 site branch merge), #56 (U2
  parent; live GUI run + adoption items), #55 (recruitment approval), #54
  (U1-gated decision). No engineering-actionable work remains that is not
  blocked on a person, a Windows host, or a site-repo merge.
- 2026-12-23: **Round 7 — v0.5.4 release train prep, carrier removal, nightly fix.**
  Starting from `main` at `c3a1241` (after #138/#139/#140 dashboard modules,
  #141 S0 spike PASS, #142 per-process GPU wire slice, #143 GPU% / VRAM
  columns), the coordinator executed the v0.5.4 release-train prep:
  - **Phase A — nightly Dev publish gate fixed.** `probe.rs`'s
    `fake_agent` drained each attempt's stream (bounded read-until-EOF)
    before dropping the socket so Linux sends a clean FIN instead of an RST
    when the probe's `get_metrics` frame is unread; the flaky
    legacy-carrier test passed 50/50 loop iterations.
  - **Phase B — agent `?token=` arm removed.** `AppState::authenticate_carriers`
    now refuses `Bearer::Absent` (query-only) with the existing
    upgrade-then-Policy-close (`1008`, reason `token refused`); the query is
    still read for the refusal journal carrier kind; malformed header and
    disagreeing header+query stay refused, tokenless stays read-only, equal
    carriers accept. `state.rs` unit tests inverted;
    `pairing_http.rs::query_only_is_refused_after_the_overlap_release`
    replaces the fallback test; `ws.rs` and `agent_upgrade_http.rs` tests use
    the header carrier. Core/fake-agent legacy fallback stays (removal no
    earlier than v0.5.5, per the notes).
  - **Docs + release prep.** `README.md` contract/credentials/compat sections
    updated; `docs/release-compatibility.md` matrix (pre-0.5.3 client vs
    0.5.4+ agent = refused) and removal table (agent removed 0.5.4, client
    no earlier than 0.5.5) updated; new `docs/release-notes-0.5.4.md` with
    the required compatibility section; `docs/store-listing.md` renewed for
    0.5.4 (measured en-US 787, zh-CN 264, zh-TW 269 chars; status records
    Store serving `EbbTop-0.5.3`); new `docs/RELEASE-0.5.4-RUNBOOK.md`;
    stale store-trigger paragraphs in `docs/SIGNING.md` corrected to the
    actual `release` workflow_run + receipt chain. Version bumped in
    `Cargo.toml`, the three `ebbtop-*` rows in `Cargo.lock`, and
    `AppxManifest.xml` (`Version="0.5.4.0"`).
  - **Gate evidence (local, 2026-12-23):** core 172 + cross_version 3 passed;
    agent 232 lib + 32 upgrade + 1 cache + 6 discovery (known l-server
    broadcast test skipped) + 3 pair_cli + 25 pairing_http + others passed;
    GUI 436 passed / 10 ignored; `cargo clippy --locked --workspace
    --all-targets -- -D warnings` clean; `cargo fmt --check` clean;
    `cargo build --release --locked -p ebbtop-agent` 0.5.4; release workflow
    suite 153 OK; compat gate 11 OK; `rehearse.py` 50/50 with a throwaway
    `/tmp` unzip shim (host lacks `unzip`); `test-install-latest.sh` 37
    passed; `test-install-portable.sh` 14 passed / 6 skipped (no Bash 3.2);
    floor agent built in pinned bullseye image (glibc floor GLIBC_2.30 <=
    2.31), packaged (sha256 `72bed676…`), and `test-prebuilt-install.sh` 16
    passed after fixing its source-parity diff to mask the deliberate WS1
    `gpu:` note (the pinned base script predates it; the extra line broke
    parity on every host).
  - **Issue #141 closed** after the S0 spike report and #142/#143 wire/UI
    slices shipped. Open issues remain the owner/host-blocked six (#126
    Windows 126b–d, #92 Narrator, #60 W2, #56, #55, #54).
  - **Owner-only Phase D not executed here:** pre-tag fleet check
    (kyler-desktop client ≥0.5.3), tag `v0.5.4` + push, offline signing of
    `SHA256SUMS` and committing `signatures/v0.5.4.sig`, `release-verify`,
    Store submission, and l-server post-release pilot (`--update --version
    v0.5.4` + query-only refusal proof). Full sequence in
    `docs/RELEASE-0.5.4-RUNBOOK.md`.
  - **Post-merge verification (2026-12-23):** `ci` on `009608c` green in all
    three jobs (`test`, `store-publisher-windows`,
    `windows-agent-cross-check`); `macos-agent` and `macos-gui` green;
    dispatched `dev-build` on `127f10e` green and published
    `0.5.4-dev.11` (Dev desktop asset set + `ebbtop-dev-version.txt`). The
    first Windows store-publish run exposed a `>` in the new English
    What's-new copy being parsed as `cmd.exe` redirection through the npm
    `.cmd` shim (readback 777 of 786 chars, first diff at 305); reworded
    the bullet without the metacharacter (787 chars, counts updated), and
    the Windows store suite plus CI are green.

- 2026-12-23: **v0.5.4 tag-day completed (owner-approved).** Owner decisions
  via question: proceed with tag/sign/verify/Store/pilot; defer #126, #92
  (past v0.5.4), and #55/#56/#54 (until after v0.5.4); send #60 W2 to
  k-server Hermes (kanban `t_90febb90`, assignee intake; #60 comment
  `issues/60#issuecomment-8011673818`).
  - **Tag and release:** `v0.5.4` -> `ed89693`; `windows-build`,
    `macos-agent`, `macos-gui` green; `release` run `51452485150`
    bind+assemble green and first publish fail-closed on the missing
    signature by design. Assemble artifact validated
    (`required_assets.py check --allow-missing-sig`: OK, 15 published + 6
    run artifacts; `SHA256SUMS` sha256 `3a0eecef…` matched the assemble
    manifest). Signed offline with the passphrase-protected key on
    k-server (fingerprint `SHA256:EEK4…z/0`), verified, committed only
    `deploy/release/signatures/v0.5.4.sig` (`629a0f5`), and reran the failed
    publish job = success.
  - **Verify + Store:** public readback verified 15 assets, every sha256
    matched, every URL 200 (including `SHA256SUMS.sig`). `release-verify`
    run `51455084124` = success: `GitHub VERIFIED, catalog
    PENDING_CERTIFICATION`. `store-publish` run `51455041024` = success:
    submission `9PJJXH1SBQ23` ACCEPTED `CommitStarted`; catalog still
    serves 0.5.3.0 (certification is Microsoft's to finish, up to three
    business days). Main CI/macos green on `629a0f5`.
  - **l-server pilot:** signed installer updated 0.5.3 -> 0.5.4, final line
    `result=installed version=0.5.4`; header-carrier probe `probe: ok
    frames=1`; query-only WebSocket probe got upgrade 101 then close `1008
    token refused`; journal `ebbtop-agent: ws token refused carrier=query`;
    no token material in the journal.
  - Open issues remain #126, #92, #60, #56, #55, #54 (deferred or handed to
    Hermes as decided above).
