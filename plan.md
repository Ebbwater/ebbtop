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

Done on the Windows desktop: steps 1–6 pass (reboot launch, stacked layout, LIVE in 1 s, p95 1138 ms, btop match, no-SSH LIVE, reboot reconnect with no token prompt). Step 7 (overnight log) is still pending.

## Acceptance (brief steps 1 to 7)

1. Reboot desktop, click `EbbTop` on the Desktop.
2. Snap to half screen. The stacked layout applies below 1100 px.
3. Within 10 s: `LIVE`. Hover age for `interval_p95`; pass is under 2000 ms (1 s design target).
4. Accuracy: compare with btop on the agent host (its default CPU% is share of the whole machine, like EbbTop). Or run `deploy/acceptance-agent.sh 30`, but note `top` shows per-process %CPU per core: divide by the host's thread count to compare. Pass: total CPU and memory % within 5 points, same top name/PID with EbbTop sorted by CPU%.
5. No SSH windows open; still `LIVE`.
6. Reboot, one click, reconnects with no token prompt.
7. Overnight: next morning check `%LOCALAPPDATA%\ebbtop\ebbtop.log`. Each minute line has `gaps=`, `reconnects=`, `interval_p95=`. A `disconnected` line during sleep followed by recovery is expected.

## Remaining acceptance

Only step 3 is evidenced so far (LIVE after launch, see Evidence). Steps 1, 2,
4, 5, 6, 7 are not yet recorded. Run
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
| 7. Overnight log check | Not recorded | Next morning run the helper above (or `deploy/parse-ebbtop-log.sh <log>` on a copied log). Paste the VERDICT plus `gaps`/`reconnects`/`interval_p95` maxima. A `disconnected` line during sleep with recovery is expected |

NVML pin note (resolved 2026-11-09): the host rebooted onto 595.99.02,
the pin was deleted from `agent.env`, and the agent reports the GPU through
the normal `libnvidia-ml.so.1` soname (`gpu: NVIDIA GeForce GTX 1650 ...
temp=58C` over the tailnet probe).

## Known gaps

- If the host's loaded NVIDIA module ever drifts from its installed libs (`nvidia-smi` reports a driver/library mismatch), the normal `libnvidia-ml.so.1` lookup fails; pin a known-good library via `EBBTOP_AGENT_NVML_LIB` in `agent.env` until the next reboot, then delete the pin.
- Only `device_by_index(0)` is queried; a multi-GPU host would show the first GPU only.
- GPU VRAM "used" comes from NVML v1, which includes the driver-reserved pool (about 379 MiB idle on this 4 GiB card). `nvidia-smi`'s "Used" excludes it; btop uses the same v1 call, so the panel matches btop.
- Transport confidentiality (gap 4 tier C; issue #60 bullets 2–3): **closed 2026-12-13 by owner decision, not implemented.** Shared-LAN deployment is not a priority; the posture is tailnet-only — plain `ws://` inside a private network by design with a constant-time token compare, acceptable inside the tailnet. No TLS listener, peer identity, or pilot exists or shipped; the app-managed peer-identity (option B) pilot design is preserved in `docs/research/transport-decision.md` for revival only on a new owner decision reversing the tailnet-only posture. Credential carrier: the WS4 Tier A header-carrier lane (separate change) moves the token out of the URL; that changes the carrier only — the transport remains plain `ws://`, not TLS.
- `deploy/bootstrap/ebbtop-install.sh` binds the agent archive to the digest the GitHub release reports over HTTPS. That is stronger than the archive's own `SHA256SUMS`, which travels inside the archive it describes, but it is still not a publisher signature: a compromised release entry would serve a matching digest. Signed manifests remain open; see [Linux agent distribution](deploy/linux/README.md#integrity-is-not-authenticity--known-gap).
- The client's discovery scan is IPv4 limited broadcast, so it finds only agents on the client's own L2 segment, and it lists an agent once per (source address, per-boot nonce). A tailnet-only or firewalled host needs its address typed; the manual token path stays available for agents older than the pairing endpoint. `/pair` is plain HTTP on the private network, the same transport posture as the ws token, and the six-digit code is the only secret in that exchange.
- A paired client token is read-only (detail, journal and `kill:` are refused by the agent). Pairing a second client means minting a second code; a code is single use and dies after five wrong guesses, which an attacker on the segment can trigger (enrollment denial of service, not credential theft — the operator re-mints).
- `pairing.json` and `clients.json` are agent state in `~/services/ebbtop-agent`, beside `agent.env`, but they are not in the unit's `EnvironmentFile`. `install-agent.sh --purge` deletes them with the token and the unit; a plain uninstall leaves them in place.
- Discovery cannot cross a broadcast boundary (see "Why discovery is UDP broadcast"), and it reports the hostname the agent already serves over ws, so it adds reachability, not information.

## Phase 2 kill: implemented

- Request, on demand only (never per-tick): `kill:<pid>:<start_time_ms>:<TERM|INT>`, nothing else. The agent refuses any other `kill…` text with an error reply and a journal line.
- Agent checks, in order (token auth is the existing ws upgrade; unchanged transport, token compared in constant time, token in query string): pid is not 1, not the agent's own pid, not a kernel thread (ppid 0); process uid equals the agent's own uid, so root-owned processes are refused; `start_time_ms` matches the process's current start time (PID-reuse guard; the process table carries it as protobuf field 7, computed from `btime` + `/proc/<pid>/stat` starttime). The checks then run a *second* time against the pinned process: `pidfd_open` pins the pid first, `/proc/<pid>` is re-read and the same checks re-run, and only then is the signal sent with `pidfd_send_signal` (raw `syscall` instruction, no new deps), so a pid recycled between the first read and the pin is refused, not signalled. Non-Linux returns `kill unsupported on this platform`.
- Reply: small JSON text frame `{"ok":bool,"pid":n,"signal":"TERM|INT","error":null|"reason"}`. Stable reasons: `bad request grammar`, `no such process`, `pid 1`, `agent itself`, `kernel thread`, `uid mismatch`, `stale start_time`, plus `pidfd_open: …` / `pidfd_send_signal: …` on syscall failure.
- Journal: every request and its result is written to journald over the native journal socket (`/run/systemd/journal/socket`, priority 6; stderr fallback), one line per event: `ebbtop kill request pid=… start_time_ms=… signal=…`, `ebbtop kill result pid=… signal=… ok=true|false err="…"`, and `ebbtop kill request raw="…" ok=false err="…"` for malformed requests **and for kill attempts from read-only (paired) clients** — the attempt never reaches the checks, but the audit trail still shows it. Query with `journalctl --no-pager -g "ebbtop kill"`. The token never appears in any log.
- Client: the GUI queues the job on a channel and the client sends it between ticks on the same connection (one request in flight; a kill reply timeout drops the connection, reconnecting to re-establish frame alignment). The Kill button is disabled for root-owned rows and for rows with no reported start time (unpatched agent). The confirm dialog names the process, pid and host (`Send SIGTERM to "…"?`, buttons Send TERM / Send INT / Cancel); the result shows in the status bar (`kill <pid> TERM sent` / `kill <pid> refused: <reason>`) and in `%LOCALAPPDATA%\ebbtop\ebbtop.log`. Tailnet-only; no new public exposure.
