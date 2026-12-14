# EbbTop 0.5.3

0.5.3 builds on 0.5.2; the pushed agent upgrade described there is
unchanged and is not repeated here. This release closes the known-gaps
list: NVIDIA driver/library drift no longer hides a GPU for the life of
the process, multi-GPU hosts report every card, the pairing token
leaves the URL, a guessed pairing code locks out only the guesser,
discovery can reach a tailnet or routed agent, and the release
`SHA256SUMS` is signed. 0.5.3 is the first signed release.

- **NVML auto-discovery, re-probe with backoff, journal line (agent).**
  The GPU probe now tries direct NVML first — soname, the
  `EBBTOP_AGENT_NVML_LIB` pin, auto-discovered versioned `libnvidia-ml`
  libraries (kernel-driver version first, then newest, stubs and the
  unversioned name excluded, capped), then the default init path —
  with gfxinfo as fallback. A failed probe is re-tried with backoff
  (60 s doubling to a 300 s cap at both the worker and the metrics
  gate) instead of latching `gpu_present` off forever, and a dead
  handle is dropped so a later-matching library is picked up without
  a restart. One allowlisted journal line per process records the
  outcome (source, library basename, driver/library versions, error
  kind, retry delay); library paths and raw loader errors never reach
  it. Both installers warn, never refuse, on a driver/library
  mismatch. Covered by `discover_candidates_orders_and_filters`,
  `discover_candidates_caps_attempts`, `backoff_sequence_caps_at_300s`
  and `journal_line_is_basename_only_and_allowlisted` in
  `crates/ebbtop-agent/src/gpu.rs`, and the `gpu:` cases in
  `deploy/linux/test-install-latest.sh`.
- **Every GPU enumerated, indexed, history-separated.** The NVML arm
  enumerates all devices; `GpuMetrics.index` is additive on the wire
  (`#[serde(default)]`, so an older agent decodes as index 0 and an
  older client ignores the field). History rings are keyed
  `index:name` (was name alone, which merged two identical cards into
  one interleaved ring), and the GUI labels and graphs by the wire
  index (`G0`, `G1`, …), so a skipped device does not renumber the
  rest. Covered by `gpu_metrics_index_is_additive_and_keys_history`
  in `crates/ebbtop-core/src/wire.rs`,
  `gpu_history_separates_identical_models_by_index` and
  `fabricated_gpu_key_flood_is_bounded_and_keeps_current` in
  `crates/ebbtop-core/src/history.rs`, and
  `gpu_panel_shows_two_identical_gpus_by_index` in
  `crates/ebbtop-gui/src/app.rs`.
- **The ws token travels in the Authorization header (Tier A).** The
  client sends `Authorization: Bearer <token>` on the WebSocket
  handshake instead of `?token=`; `connect_url` keeps its signature,
  appends nothing, and strips a pasted query token. The agent accepts
  the header first and the query as a one-release fallback: a
  malformed header, or header and query that disagree, is refused —
  there is no try-both, and a tokenless agent still short-circuits to
  read-only before any carrier logic. The agent `--probe` and the
  deploy smoke/wire probes send the header and refuse CR/LF in a
  token. Rollout order matters: upgrade agents first, then clients,
  because a new client against an old agent fails as an
  upgrade-then-close, indistinguishable from a wrong token. The GUI
  transport note now names the header. Covered by
  `connect_request_carries_the_token_in_the_header_not_the_url` and
  `connect_url_strips_a_pasted_query_token` in
  `crates/ebbtop-core/src/client.rs`,
  `carrier_resolution_prefers_the_header_and_never_tries_both` and
  `carrier_resolution_tokenless_shortcut_precedes_conflict` in
  `crates/ebbtop-agent/src/state.rs`, and
  `header_manual_token_keeps_full_scope`,
  `query_fallback_still_authenticates_for_one_release` and
  `differing_header_and_query_carriers_are_rejected_both_ways` in
  `crates/ebbtop-agent/tests/pairing_http.rs`.
- **`/pair` locks out only the guessing source.** Five wrong guesses
  used to delete the pending code globally, so any host on the segment
  could kill a legitimate enrollment in about five seconds. Wrong
  guesses now count per source address against the pending code
  (in memory; the code identity changes on re-mint), the fifth locks
  only that source — checked before the code compare, so even the
  right code is refused from a locked source — and the transition is
  journalled once (`ebbtop pair lockout source=<ip> attempts=5`, never
  code material). Wrong guesses no longer fsync the pairing store per
  try. The client copy is source-scoped, and the rate limiter's fixed
  429 "slow down" is now its own `PairFailure::RateLimited` class
  (retry the same code shortly; do not re-mint), distinct from the
  lockout 429. Covered by
  `five_wrong_guesses_lock_only_the_attacker_source`,
  `victim_source_still_succeeds_after_attacker_lockout` and
  `lockout_journals_once_on_the_transition_and_never_carries_code_material`
  in `crates/ebbtop-agent/src/pairing.rs`,
  `an_attacker_source_cannot_spend_the_victim_sources_enrollment` in
  `crates/ebbtop-agent/tests/pairing_http.rs`, and
  `each_refusal_status_maps_to_its_own_class` in
  `crates/ebbtop-core/src/pairing.rs`.
- **Discovery beyond the segment: typed and Tailscale targets
  (client-only).** Broadcast still finds agents on the client's own
  segment, with no agent change. The Add-source probe field now also
  accepts typed hosts, IPs and small CIDRs (pure parser in core;
  /26-and-smaller, private-only expansion, 64-target expanded cap,
  single typed host may be any resolvable address), probed unicast in
  two rounds about 1.1 s apart. Online Tailscale peers are read from
  `tailscale status --json` on the scan thread (2 s timeout, silent
  fallback when unavailable, no peer data logged) and folded into the
  same capped pool, typed targets first. A closed extra UDP port
  (ICMP refused/reset) no longer aborts the scan. Covered by
  `probe_targets_parse_a_mix_of_hosts_ips_and_networks`,
  `probe_target_cidr_bounds_exclude_network_and_broadcast` and
  `probe_target_cap_dedupes_across_tokens` in
  `crates/ebbtop-core/src/pairing.rs`,
  `typed_target_parses_resolves_and_finds_the_fixture_responder`,
  `merge_extra_targets_prioritises_typed_dedupes_and_caps` and
  `icmp_refused_is_swallowed_only_on_an_extra_target_scan` in
  `crates/ebbtop-gui/src/discovery.rs`, and
  `fixture_yields_the_one_online_cgnat_peer` in
  `crates/ebbtop-gui/src/tailscale_peers.rs`.
- **State directory pinned, resolved at purge, logged at startup.**
  Fresh Linux installs now pin `EBBTOP_STATE_DIR=<state directory>`
  into `agent.env`, matching macOS, so the systemd unit, a plain-shell
  `--pair`, and the daemon resolve the same `pairing.json`/`clients.json`
  directory regardless of `HOME`; existing `agent.env` files are never
  rewritten. `--purge` (packaged Linux/macOS installers and the
  offline bootstrap) resolves the pairing directory as shell env, then
  the last plain `EBBTOP_STATE_DIR` line in `agent.env` (never
  evaluated), then the default — a pin present only in `agent.env`
  previously reported a successful purge while the files survived
  elsewhere, uncounted. Only the two pairing files outside the service
  directory are deleted, and the plan line names the resolved
  directory. Plain `--uninstall` keeps pairing state by design;
  `--purge` remains the removal operation. The daemon also logs
  `ebbtop-agent: state directory: …` at startup. Covered by
  `pair_prints_a_six_digit_code_and_writes_the_pending_file` in
  `crates/ebbtop-agent/tests/pair_cli.rs` and the
  EBBTOP_STATE_DIR cases in `deploy/linux/test-install-latest.sh` and
  `deploy/linux/test-prebuilt-install.sh`.
- **VRAM "used" definition: hover explains it, value unchanged
  (wontfix).** The number still comes from NVML v1, which includes the
  driver-reserved pool (about 379 MiB idle on a 4 GiB card), so it can
  read higher than `nvidia-smi`'s "Used"; that matches btop. The meter
  label, value, history, wire and agent are unchanged — the definition
  is now stated on VRAM meter hover (`HoverVram`, en/zh-CN/zh-TW; the
  zh drafts were confirmed by a reviewer-proxy pass recorded in
  `docs/l10n-scope.md`, not by a human native speaker). Covered by
  `vram_meter_hover_explains_the_definition_in_every_locale` in
  `crates/ebbtop-gui/src/app.rs`.
- **Per-process IO rates completed (#106).** The columns shipped in
  0.5.0; the client now hides both IO columns for a pre-IO agent
  instead of showing columns that can never carry a number, the
  column and workload-roll-up headers explain that the counters are
  block-layer bytes the process caused (not device throughput, not
  syscall bytes; an em dash means unavailable, never zero, and a
  roll-up over partially readable counters is a floor, not a total),
  and `Some(0)` stays distinct from unavailable on the wire. Covered
  by `a_pre_io_agent_gets_no_io_columns_in_the_wide_layout`,
  `current_agent_paints_zero_and_unavailable_io_rates_differently` and
  `io_headers_carry_their_explanations_in_every_locale` in
  `crates/ebbtop-gui/src/app.rs`, and
  `io_zero_rate_and_unavailable_rate_are_different_wire_values` in
  `crates/ebbtop-core/src/wire.rs`; measurements are recorded in
  `docs/issue-106-io-rates-wire.md`.
- **Signed release manifests: first signed tag.** The release
  `SHA256SUMS` now carries a detached Ed25519 signature
  (`SHA256SUMS.sig`, OpenSSH `ssh-keygen -Y sign`) made with an offline
  maintainer key that never enters CI. The code landed with a marked
  placeholder pin; the key ceremony on 2026-12-13 replaced it with the
  real public key (`SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0`,
  pinned as `RELEASE_SIGNERS` in `deploy/bootstrap/ebbtop-install.sh`)
  and set `MIN_SIGNED_TAG=v0.5.3`. From this tag, the bootstrap
  installer verifies the signature with the pinned key and refuses
  unless the signed digest agrees with both the GitHub API digest and
  the downloaded bytes — fail-closed if the signature is missing,
  invalid, or the verifier is absent. Releases before v0.5.3 predate
  signing and take the warned legacy path. Hashes alone prove
  integrity, not who published them; the signature closes that. The
  publish job merges the maintainer signature before its contract
  check and fails closed if it is absent (see
  `docs/RELEASE-0.5.3-RUNBOOK.md`). Covered by the signed-manifest
  cases in `deploy/linux/test-install-latest.sh` (valid signature,
  wrong signature, digest/signature disagreement refused) and
  `deploy/bootstrap/test-install-portable.sh`, the
  `assemble-real-output` case in `deploy/release/rehearse.py`, and
  `deploy/release/test_release_workflow.py`.
- **Hosted macOS pairing test (no shipped-code change).** The
  distinct-source `/pair` HTTP proof binds 127.0.0.2/.3 loopback
  aliases, which hosted macOS runners refuse; the test now probe-binds
  both aliases and skips with a note where they are unavailable. The
  per-source semantics stay proven by the `pairing.rs` unit tests and
  the HTTP proof still runs on Linux CI. Covered by the updated
  `an_attacker_source_cannot_spend_the_victim_sources_enrollment` in
  `crates/ebbtop-agent/tests/pairing_http.rs`.

## Limits

- **Tailnet-only transport.** The transport remains plain `ws://`
  inside a private network, by the 2026-12-13 owner decision recorded
  in `docs/research/transport-decision.md` (issue #60): no TLS
  listener, peer identity, or pilot shipped. Tier A changes the token
  carrier only — a shared LAN can still read the traffic, token
  included, which is why the posture is tailnet-only.
- **Query fallback removal is next release.** 0.5.3 agents still
  accept `?token=` as a fallback for one release. Removing the query
  arm is sequenced for the next release, after the cockpit-360
  `ebbtop-core` pin bump (recorded as a release-train constraint in
  `docs/known-gaps-closure-plan.md`).
- **Signed installs start at v0.5.3.** The placeholder pin is gone —
  the real maintainer key is pinned and the ceremony is done — but
  only tags at or above `MIN_SIGNED_TAG=v0.5.3` must carry a valid
  `SHA256SUMS.sig`. Earlier releases keep the warned legacy path, and
  `curl … | bash` stays trust-on-first-use over HTTPS to github.com:
  the signature anchors on a trusted installer copy (a repo checkout
  at the tag, or a previously verified download).
- **gfxinfo single-GPU residual.** Enumeration is complete on the
  direct-NVML path. The gfxinfo fallback (macOS Apple GPU — currently
  reported unavailable — Windows non-NVIDIA WMI, AMD/Intel where ever
  enabled) still reports the first/active GPU only; AMD enumeration
  needs the currently-off libdrm path decision. No multi-GPU host was
  available for live proof; the smoke script's device count remains
  the gate when hardware appears.
- **Discovery limits.** IPv6 typed targets are refused with a distinct
  error and IPv6-only Tailscale peers are skipped — the scan is
  IPv4-only, so IPv6/ULA tailnet discovery is deferred. Routed
  discovery with no typed address, no peer list, and no
  directory/rendezvous remains wontfix by design, and UDP 45978 must
  pass the firewall. Per-source `/pair` budgets are in memory: an
  agent restart resets the budgets (the code and its TTL survive).
- **NVML needs a matching userspace library on disk.** If a driver
  update removed every library matching the running kernel module,
  re-probing cannot invent one; reinstalling the driver package (or a
  reboot onto the matching pair) is still required — the journal line
  now names both versions so the cause is visible without guessing.
