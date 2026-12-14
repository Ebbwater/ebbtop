# EbbTop plan and acceptance

Moved from README to keep the front page short.

## Evidence

| Check | Result | How |
|---|---|---|
| Agent tests | 25 passed (includes proc parsers) | `cd crates/ebbtop-agent && cargo test --release --locked --no-default-features` |
| Client tests | 17 core + 4 GUI passed | `cargo test --workspace` |
| Agent killed 10 s, restarted | 1 reconnect, data back 2.5 s after the agent returned (12.5 s gap), no token prompt | 60 s `ebbtop-probe` on loopback |
| Agent frozen 15 s (SIGSTOP) | `no reply within 3000 ms`, then `connect timed out` retries, recovered on SIGCONT (17.5 s gap) | 45 s `ebbtop-probe` on loopback |
| Process freshness at TTL 500 ms | process interval p50 1000 / p95 1091 ms, 0 repeats | same runs |
| Loopback 15 s probe, patched agent | metrics interval p50 1000 / p95 1093 ms, lag p95 1 ms, 0 gaps, 0 repeats; wrong token rejected; token absent from agent and probe logs | `ebbtop-probe` against `127.0.0.1:45977` (TTL 900 ms in that run) |
| Real render | PNGs at 960x1040, 1920x1080, 640x520 reviewed; fixed meter text overlap, header truncation, a picker with no accessible name, and an unusable table at small heights | `EBBTOP_SHOT_DIR=... cargo test -p ebbtop-gui screenshot -- --ignored` (egui_kittest + wgpu, software Vulkan) |
| Frame cost | 0.69 ms p50, 1.04 ms p95 CPU per frame, 400 processes, 960x1040 | `cargo test --release -p ebbtop-gui frame_cost -- --ignored --nocapture` |
| Windows target | `cargo check --target x86_64-pc-windows-gnu` clean | type-check only; not linked here |
| Mac target | `cargo check --target aarch64-apple-darwin` clean | type-check only; runtime proof in the `macos-agent` workflow |
| Linux exe size | 12.3 MB stripped | `target/release/ebbtop` |
| Agent service live | `ebbtop-agent.service` active, listening on the tailnet/LAN address only; loopback refused; wrong token rejected; `agent.env` and `ebbtop.token` mode 600 | `deploy/install-agent.sh`, 2026-11-07 |
| Private-network probe, 30 s, agent host to its own address | metrics interval p50 1000 / p95 1097 / max 1106 ms; process interval p95 1101 ms; 0 gaps, 0 repeats, 0 reconnects | `deploy/acceptance-agent.sh 30` |
| 15 min soak, live agent over tailnet, metrics TTL 100 ms | 900 frames, max interval 1487 ms, 0 gaps over 2000 ms, 0 repeats, 0 disconnects; agent RSS about 8 MB, 27 s CPU (about 3% of one core) | `ebbtop-probe --seconds 900`, 2026-11-07 10:38-10:53 |
| Windows exe | `ebbtop.exe` 8.97 MB (GUI subsystem), `ebbtop-probe.exe` 1.38 MB; imports only system DLLs | `deploy/cross-build-windows.sh`; hashes in `dist/SHA256SUMS` |
| First run on the Windows desktop | window LIVE, data matches the agent host. Agent side: one established connection from the desktop to :45976. First build had no clipboard (paste into Token did nothing); fixed in `621eba8` (eframe `clipboard` feature) | operator report, `ss -tn state established sport = :45976`, 2026-11-07 |
| GPU path | Agent builds with `--features gpu` and no libdrm; agent tests 25 passed; core 19 + GUI 5 passed; synthetic renders at 960x1040, 1920x1080 and 640x520 show the panel. Live before reboot: cached 595.91.07 NVML pinned, `gpu: NVIDIA GeForce GTX 1650 util=0% vram=381 MiB/4.0 GiB temp=54C` over the private network. Panel visually confirmed on the desktop after installing `ebbtop.exe` `e6a13225…` | `cargo build/test` above; `LD_LIBRARY_PATH=.../nvml-595.91.07 nvidia-smi`; `ebbtop-probe --seconds 5`; operator report, 2026-11-08 |
| Phase 2 kill | Agent test incl. real SIGTERM to an owned `sleep` child (stale-start refusal first, child alive until correct start_time); journal lines verified via `journalctl -g "ebbtop kill"`; core 22 + GUI 11 passed (kill grammar/decode, dialog text, status-bar result); frame cost 0.59/0.62 ms p50/p95; Windows check clean. No live agent was restarted and nothing was deployed | `cargo test --workspace`; `cd crates/ebbtop-agent && cargo test --release --locked --no-default-features`; `cargo test --release -p ebbtop-gui frame_cost -- --ignored --nocapture`; `cargo check --target x86_64-pc-windows-gnu`, 2026-11-08 |

| EbbTop 0.2.0 suite (`ebbtop-distributable`) | core 36 + GUI 59 passed, 2 ignored; no warnings | `cargo test --workspace`, 2026-11-08 |
| EbbTop 0.2.0 targets | `cargo check --target x86_64-pc-windows-gnu` and `--target aarch64-apple-darwin` clean | type-check only, 2026-11-08 |
| EbbTop 0.2.0 renders | PNGs at 960x1040, 1920x1080, 640x520 plus detail, onboarding and settings shots reviewed; fixed a nameless password field, thread `?` states, and a hardcoded host fallback | `EBBTOP_SHOT_DIR=... cargo test -p ebbtop-gui screenshot -- --ignored`, 2026-11-08 |
| EbbTop 0.2.0 live probe | 15 s over tailnet: 1 s ticks, GPU line, process list, no errors | `ebbtop-probe --seconds 15`, 2026-11-08 |
| EbbTop 0.2.0 frame cost | 0.63 ms p50, 0.67 ms p95 CPU per frame, 400 processes, 960x1040 | `cargo test --release -p ebbtop-gui frame_cost -- --ignored --nocapture`, 2026-11-08 |
| EbbTop 0.2.0 Linux exes | `ebbtop` 15.8 MB, `ebbtop-probe` 1.6 MB, stripped, no warnings | `cargo build --release`, 2026-11-08 |
| EbbTop acceptance run, 30 s (on the agent host) | agent `active`, listening on its tailnet/LAN address only; 30/30 distinct samples, 0 repeats, 0 gaps, 0 reconnects; metrics interval p50 1000 / p95 1210 / max 1327 ms; GPU line present (`GTX 1650 ... temp=58C`) | `deploy/acceptance-agent.sh 30`, 2026-11-09 |
| EbbTop macOS native build (Apple Silicon, aarch64) | `deploy/mac/check.sh` clean; first launch: wizard took `ws://host-a.example:45976/ws` + token cleanly, `LIVE`, hovered `interval_p95` = 1004 ms, no visual glitches | operator report, 2026-11-09 |
| EbbTop macOS bundle + Keychain | `deploy/mac/package.sh` builds `dist/EbbTop.app` (new-mark Dock icon, launches with no terminal); quit-and-relaunch reconnects with no token prompt (Keychain save under service `ebbtop` confirmed by the one-time access prompt) | operator report, 2026-11-09 |
| EbbTop brand fold-in | pack vendored under `crates/ebbtop-gui/assets/brand/`; window icon bytes replaced (new rgba byte-identical to the pack's 64 px PNG decode; Pillow `tobytes` is straight alpha, matching `egui::IconData`); `build.rs` links the pack's 8-frame `ebbtop.ico` instead of generating a 64-only one; new `deploy/mac/package.sh` assembles `dist/EbbTop.app` (iconutil `.icns` from the hinted PNG ladder, ad-hoc sign fail-soft). Suite still green: core 36 + GUI 59, 2 ignored; Windows check clean (soft-fail warning path exercised) | `cargo test --workspace`, `cargo check --target x86_64-pc-windows-gnu`, 2026-11-09 |
| Owned ebbtop-agent cutover | `agent/socktop_agent` deleted; `crates/ebbtop-agent` live via `deploy/install-agent.sh`: unit `active`, listening on its tailnet/LAN address only. Agent tests 15 + 7 integration pass; loopback probe (existing client, unchanged) clean; token gate verified (right token data, wrong token no samples); 30 s tailnet acceptance 30/30 samples, metrics p50 1000 / p95 1002 ms, GPU line present (`GTX 1650 ... temp=48C`), top ground truth matches. Old `socktop_agent` binary kept at `$SVC/bin/` for `--rollback` only | `cargo test -p ebbtop-agent`, `deploy/install-agent.sh`, `deploy/acceptance-agent.sh 30`, 2026-11-09 |
| EbbTop acceptance step 7 (overnight log) | `VERDICT: REVIEW` (script) — span 2026-12-11T09:28:53-0800 .. 2026-12-13T19:24:05-0800, 5898 summaries; `interval_p95_ms: max=4883 last=1034 lines_ge_2000=7`; all 7 lines in one 2026-12-11 18:18–18:24 PT incident (reconnects 10→22, gaps 16→39, worst sample 10.4 s) with full recovery and no further ≥2000 ms line in the following ~49 h; l-server journal shows no agent restart in that window (tailscale magicsock endpoint flapping/DERP instead) — a transport blip, not an agent/client defect. Recorded as REVIEW, not PASS | `powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1`, 2026-12-14 (run on kyler-desktop) |

Done on the Windows desktop: steps 1–6 pass (reboot launch, stacked layout, LIVE in 1 s, p95 1138 ms, btop match, no-SSH LIVE, reboot reconnect with no token prompt, 2026-11-09); step 7 (overnight log) recorded 2026-12-14 as REVIEW with one explained transport incident and clean recovery (see Evidence).

## Acceptance (brief steps 1 to 7)

1. Reboot desktop, click `EbbTop` on the Desktop.
2. Snap to half screen. The stacked layout applies below 1100 px.
3. Within 10 s: `LIVE`. Hover age for `interval_p95`; pass is under 2000 ms (1 s design target).
4. Accuracy: compare with btop on the agent host (its default CPU% is share of the whole machine, like EbbTop). Or run `deploy/acceptance-agent.sh 30`, but note `top` shows per-process %CPU per core: divide by the host's thread count to compare. Pass: total CPU and memory % within 5 points, same top name/PID with EbbTop sorted by CPU%.
5. No SSH windows open; still `LIVE`.
6. Reboot, one click, reconnects with no token prompt.
7. Overnight: next morning check `%LOCALAPPDATA%\ebbtop\ebbtop.log`. Each minute line has `gaps=`, `reconnects=`, `interval_p95=`. A `disconnected` line during sleep followed by recovery is expected.

## Remaining acceptance

Steps 1–6 passed 2026-11-09 (see table and Evidence); step 7 was checked
2026-12-14 against the long-running desktop log and recorded as REVIEW
for one explained evening transport incident with recovery (see
Evidence). Run
`powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1` on the
desktop: it prints the step 7 log summary, the step 4 btop snippet, and this
checklist. Tailnet-only: it reads the local log, never prints the token, and
opens nothing.

| Step | Status | How to record it |
|---|---|---|
| 1. Reboot desktop, one-click launch | Pass (2026-11-09) | Reboot, click `EbbTop`. Note whether it launches with no dialog, date/time |
| 2. Snap to half screen | Pass (2026-11-09) | Snap under 1100 px; note the stacked layout applies |
| 3. LIVE within 10 s, `interval_p95 < 2000 ms` | Pass: LIVE in 1 s, p95 1138 ms (2026-11-09) | Hover age after step 1/6 and note the value |
| 4. btop accuracy | Pass (2026-11-09) | `btop` on the agent host side by side with EbbTop, or `deploy/acceptance-agent.sh 30`; `top` numbers are per-core, divide by the host's thread count. Record total CPU/mem deltas (pass within 5 points) and top name/PID match with EbbTop sorted by CPU% |
| 5. No SSH windows open, still LIVE | Pass (2026-11-09) | Close every SSH window first, then note LIVE |
| 6. Reboot, one-click reconnect, no token prompt | Pass (2026-11-09) | Reboot, one click; reconnected with no token prompt, or not |
| 7. Overnight log check | Recorded REVIEW (2026-12-14): span 2026-12-11T09:28:53-0800..2026-12-13T19:24:05-0800, interval_p95 max 4883 (7/5898 lines ≥2000 ms, all 2026-12-11 18:18–18:24 PT in one recovered transport incident), then clean ~49 h | Next morning run the helper above (or `deploy/parse-ebbtop-log.sh <log>` on a copied log). Paste the VERDICT plus `gaps`/`reconnects`/`interval_p95` maxima. A `disconnected` line during sleep with recovery is expected |

NVML pin note (resolved 2026-11-09): the host rebooted onto 595.99.02,
the pin was deleted from `agent.env`, and the agent reports the GPU through
the normal `libnvidia-ml.so.1` soname (`gpu: NVIDIA GeForce GTX 1650 ...
temp=58C` over the tailnet probe).

## Known gaps

- NVML driver/library mismatch: resolved 2026-12-13 (unreleased) — the agent auto-discovers a version-matched `libnvidia-ml.so.*` on disk (soname → `EBBTOP_AGENT_NVML_LIB` pin → discovered → default init → gfxinfo), re-probes with 60 s–300 s backoff instead of latching for the process lifetime, journals one probe line (`journalctl --user -u ebbtop-agent.service -g "ebbtop gpu"`), and the installers warn with both versions (never refuse). Residual: if no userspace library matching the loaded kernel module exists on disk, GPU metrics need a reboot or a matching package; the agent picks it up within one backoff interval once present, no restart needed.
- Multi-GPU: resolved for NVIDIA 2026-12-13 (unreleased) — NVML enumerates every device (`index` additive on the wire, GUI labels `G0`, `G1`, …, a separate history ring per index). Residual: the gfxinfo fallback (macOS Apple GPU, reported unavailable; Windows non-NVIDIA WMI; AMD/Intel where ever enabled) still reports the first/active GPU only, and AMD enumeration needs the currently-off libdrm path decision. No multi-GPU host is available yet for live proof (unit/render tests; the smoke script's device count is the gate).
- GPU VRAM "used" is NVML v1 `used`, which includes the driver-reserved pool (about 380 MiB idle on this 4 GiB GTX 1650), so it reads higher than `nvidia-smi`'s "Used", which excludes the reserved pool. Wontfix: `nvml-wrapper` 0.10's safe API exposes no reserved breakdown (the v2 call is unwrapped sys bindings only), and btop uses the same v1 call, so the panel matches btop; the GUI VRAM meter now says this on hover (zh strings confirmed 2026-12-13 via DeepSeek review proxy). Revisit only if nvml-wrapper wraps `nvmlDeviceGetMemoryInfo_v2` and the numbers are re-validated against `nvidia-smi` on this host.
- Transport confidentiality (gap 4 tier C; issue #60 bullets 2–3): **closed 2026-12-13 by owner decision, not implemented.** Shared-LAN deployment is not a priority; the posture is tailnet-only — plain `ws://` inside a private network by design with a constant-time token compare, acceptable inside the tailnet. No TLS listener, peer identity, or pilot exists or shipped; the app-managed peer-identity (option B) pilot design is preserved in `docs/research/transport-decision.md` for revival only on a new owner decision reversing the tailnet-only posture. Credential carrier: Tier A landed 2026-12-13 (unreleased) — the token now travels in the `Authorization: Bearer` handshake header (the agent accepts the query as a one-release fallback, removed next release after the cockpit-360 pin bump); that changes the carrier only — the transport remains plain `ws://`, not TLS.
- Signed manifests: code landed 2026-12-13 (unreleased) — `ebbtop-install.sh` verifies a detached Ed25519 signature over the release `SHA256SUMS` (`ssh-keygen -Y verify`, stock on Linux/macOS), cross-checked against the release-API digest, fail-closed; the maintainer signing tool is `deploy/release/sign-sums.sh` (offline-key model; posture in `docs/SIGNING.md`). **Key ceremony done 2026-12-13:** the offline maintainer key is pinned in the installer (fingerprint `SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0` in `docs/SIGNING.md`) and `MIN_SIGNED_TAG=v0.5.3`, so v0.5.3 onward must carry a valid signature (sign+verify smoke-tested at the ceremony; installer harness 37/37). `--archive` stays warn-only offline unless `--archive-sums`/`--archive-sig` are supplied; see the signing section of `deploy/linux/README.md`.
- Client discovery beyond the segment: resolved client-side 2026-12-13 (unreleased) — the scan now also probes typed unicast host/IP/CIDR targets (cap 64 expanded, private-only expansion) and Tailscale peers (`tailscale status`, silent fallback), agent unchanged; rows are keyed per (source address, per-boot nonce), collapsed by nonce when extra targets are probed. `/pair` remains plain HTTP under the tailnet-only posture, and the six-digit code is still the only secret in that exchange. Residual: see the next bullet.
- Paired-token enrollment DoS: resolved 2026-12-13 (unreleased) — the five-wrong-guess budget is now per source address (in-memory tracker, journalled once on lockout): a segment attacker locks only itself, the code survives for other sources, and wrong guesses no longer fsync `pairing.json`; client copy distinguishes lockout (429) from rate-limit slow-down. Residuals: IP-spray is bounded by the global 100 ms limiter (≤0.3% per code), a shared-NAT source shares one budget, and an agent restart resets budgets (code and TTL unchanged). Pairing a second client still means minting a second code; paired tokens stay read_only (detail, journal and `kill:` refused).
- `pairing.json` and `clients.json` live in the state directory pinned by `EBBTOP_STATE_DIR` in `agent.env` (fresh installs write the pin, so the unit, `--pair` and the daemon resolve the same directory; the daemon logs it at startup). A plain uninstall deliberately keeps them byte-identical with the token for reinstall; `--uninstall --purge` deletes the token, the pin-resolved pairing files, and the state directory. There is no clients-only deletion.
- Discovery without an address: wontfix by design — routed/multi-segment discovery with no typed address, no Tailscale peer list and no directory/rendezvous remains impossible (see "Why discovery is UDP broadcast"), and the discovery payload still reports only name/version/nonce/port by design. The manual address+token path remains the fallback.

## Phase 2 kill: implemented

- Request, on demand only (never per-tick): `kill:<pid>:<start_time_ms>:<TERM|INT>`, nothing else. The agent refuses any other `kill…` text with an error reply and a journal line.
- Agent checks, in order (token auth is the existing ws upgrade; unchanged transport, token compared in constant time, token in query string): pid is not 1, not the agent's own pid, not a kernel thread (ppid 0); process uid equals the agent's own uid, so root-owned processes are refused; `start_time_ms` matches the process's current start time (PID-reuse guard; the process table carries it as protobuf field 7, computed from `btime` + `/proc/<pid>/stat` starttime). The checks then run a *second* time against the pinned process: `pidfd_open` pins the pid first, `/proc/<pid>` is re-read and the same checks re-run, and only then is the signal sent with `pidfd_send_signal` (raw `syscall` instruction, no new deps), so a pid recycled between the first read and the pin is refused, not signalled. Non-Linux returns `kill unsupported on this platform`.
- Reply: small JSON text frame `{"ok":bool,"pid":n,"signal":"TERM|INT","error":null|"reason"}`. Stable reasons: `bad request grammar`, `no such process`, `pid 1`, `agent itself`, `kernel thread`, `uid mismatch`, `stale start_time`, plus `pidfd_open: …` / `pidfd_send_signal: …` on syscall failure.
- Journal: every request and its result is written to journald over the native journal socket (`/run/systemd/journal/socket`, priority 6; stderr fallback), one line per event: `ebbtop kill request pid=… start_time_ms=… signal=…`, `ebbtop kill result pid=… signal=… ok=true|false err="…"`, and `ebbtop kill request raw="…" ok=false err="…"` for malformed requests **and for kill attempts from read-only (paired) clients** — the attempt never reaches the checks, but the audit trail still shows it. Query with `journalctl --no-pager -g "ebbtop kill"`. The token never appears in any log.
- Client: the GUI queues the job on a channel and the client sends it between ticks on the same connection (one request in flight; a kill reply timeout drops the connection, reconnecting to re-establish frame alignment). The Kill button is disabled for root-owned rows and for rows with no reported start time (unpatched agent). The confirm dialog names the process, pid and host (`Send SIGTERM to "…"?`, buttons Send TERM / Send INT / Cancel); the result shows in the status bar (`kill <pid> TERM sent` / `kill <pid> refused: <reason>`) and in `%LOCALAPPDATA%\ebbtop\ebbtop.log`. Tailnet-only; no new public exposure.
