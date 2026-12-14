# Backlog next specs — implementation-ready slices after #91

Written on branch `impl/ws91-a10a11` (base `053fc3f` + the #91 commit).
Each spec: current-state evidence (file:line at that base), proposed
change, tests, effort, blocker. Effort is engineering time excluding
review/merge. Nothing here is scheduled; owners pick the order.

## #92 — Windows Narrator qualification pass (parents #71, #72, #74)

- **Current:** all a11y evidence is headless AccessKit tree assertions on
  Linux (`docs/accessibility-audit.md:11`, test harness
  `crates/ebbtop-gui/src/app/tests/a11y.rs:242`). The task script already
  exists and says it has **not been run** — no Windows host in the fleet
  (`docs/research/narrator-pass.md:3-6`); 9 tasks incl. the language-switch
  task the #91 tag needs (`narrator-pass.md:59`, task 9).
- **Change:** run the script verbatim on Windows 10/11 x64 + Narrator
  against a disposable Linux agent, shipped pairing flow. Record per task:
  pass/fail + exact spoken text in #92. Every failure → defect comment on
  #71/#72/#74 (never a global "clean"). Update the audit's passing
  inventory with Narrator results kept **separate** from headless claims.
- **Tests:** none new in-tree; the headless suite stays the regression
  gate (`cargo test -p ebbtop-gui --locked a11y_ wcag`).
- **Effort:** S–M (½–1 day with a Windows machine; most of it the 9 tasks).
- **Blocker:** a Windows host with Narrator — the only hard blocker in
  this doc besides #93's owner approval. Volunteer/owner machine counts;
  the script is written for exactly that.

## #132 — Opt-in Dev update channel (GitHub build only)

- **Current:** stable check only — `RELEASES_LATEST_URL`
  (`crates/ebbtop-gui/src/update.rs:33`, fetch at `:436`), assets via
  `release_download_url` (`update.rs:59`). Version compare parses leading
  digit runs (`crates/ebbtop-core/src/update.rs:88-113`) and pins
  `0.3.0-beta == 0.3.0` (`update.rs:213`). Persisted updater state is
  serde-defaulted in `Config` (`crates/ebbtop-gui/src/store.rs:116-120`);
  the Updates tab is `#[cfg(not(feature = "store"))]`
  (`crates/ebbtop-gui/src/app.rs:258-266,4705-4714`).
- **Change (in issue order):**
  1. Config: `update_channel` (`#[serde(default)]`, `"stable"` default,
     unknown → stable, like `language`). Settings → Updates gains a
     Stable|Dev picker (non-Store only; picker strings via l10n `Key`
     macro ×3 locales).
  2. Version stamp: Dev builds `<next-stable>-dev.<counter>`; pick the
     dev-workflow `run_number` as counter (strictly increasing per
     workflow; document the reset caveat), full SHA in the `BUILD` asset.
     `0.5.1-dev.42` parses to `[0,5,1,42]` under the existing compare —
     pin that, `dev.N < dev.N+1`, and `0.5.1-dev.N > 0.5.1`.
  3. Dev check: fetch `releases/download/dev/ebbtop-dev-version.txt`
     (plain text, no `/latest`, no API quota); download via
     `release_download_url("dev", asset)`, verify against the dev
     release's `SHA256SUMS` as stable does; failure string identical
     (`update check unavailable`, detail-free).
  4. Migration: when stable base ≥ dev base, the Dev check surfaces the
     stable release (plain wording; switching stays the user's Settings
     choice). Downgrade protection on both channels. Prompt-once keys on
     the dev version string; automatic checks keep the 24 h cadence.
  5. Workflow `.github/workflows/dev-build.yml`: manual + nightly only,
     same recipes as `release.yml` (`deploy/cross-build-windows.sh`, mac
     packaging, `windows-build.yml` provenance). Publish by staging then
     replacing the fixed `dev` prerelease assets, version asset **last**;
     a build failing test gates never replaces the last good set.
  6. Docs: README updater/settings + support matrix; never call it Beta
     (reserve Beta for a future soaked RC, state that reservation).
- **Tests:** core `compare_versions` dev cases (`ebbtop-core/src/update.rs`
  tests); gui: channel round-trips config (old config defaults stable),
  dev→stable migration both directions, downgrade refused, failed dev
  check quiet; Store build: no setting/tab (feature-gated compile).
- **Effort:** M (3–5 days: updater+config 1–2, workflow 1–2, docs/tests 1).
- **Blocker:** none hard; counter source is the one decision to record in
  the PR (issue says pick one and document it).

## #126 — Windows agent with Herdr-level install

Split into four slices; do not dispatch as one.

- **Current:** no Windows agent target. Gate is macOS-vs-Linux only:
  `resolve_gate(is_darwin)` (`crates/ebbtop-agent/src/platform.rs:140`,
  callsites `main.rs:63`, tests `platform.rs:393-417`);
  `default_state_dir(is_macos)` (`platform.rs:202`, callsite
  `pairing.rs:117`). Kill on non-Linux already refuses with
  `ERR_PLATFORM` (`crates/ebbtop-agent/src/kill.rs:43,315-318`) — Windows
  inherits the refusal, which is the documented read-only semantics
  unless a slice explicitly implements otherwise. Client installer name
  collision: `deploy/windows/install.ps1:6` installs the *client*.
  Release assembly: `deploy/release/assemble.sh`; no
  `deploy/windows-agent/` exists.
- **126a — agent runs on Windows (M, 3–5 d):** `cargo build --locked -p
  ebbtop-agent --target x86_64-pc-windows-gnu` green; decide `gpu`
  feature in/out in writing; extend `resolve_gate`/`default_state_dir`
  to a platform enum (Windows = fail-closed like macOS, state dir
  `%LOCALAPPDATA%\ebbtop-agent`); verify sysinfo-fallback metrics
  against a live Windows host, honest nulls where unavailable.
  Tests: existing gate/state table tests extended per platform
  (`platform.rs:393+`), Windows cross-build in CI.
- **126b — packaged installer (M, 3–5 d):** `deploy/windows-agent/
  install-agent.ps1` mirroring the Linux/macOS contract: verify member
  set + `SHA256SUMS` + arch before any write, bind validation (refuse
  wildcard/loopback/public), local token mint (never printed), `.bak`
  rollback, firewall rule (private profile, port 45976). **Service
  decision to record first:** per-user scheduled task at logon (no
  admin) vs real service (admin + signing/SmartScreen implications) —
  recommend task for parity with the no-admin client install.
- **126c — bootstraps (S–M, 2–3 d):** published
  `ebbtop-agent-install.ps1` (preflight → digest → inner `SHA256SUMS` →
  delegate; installs nothing itself) and `ebbtop-agent-install.cmd`
  fallback (download-to-file for endpoint security that blocks
  fileless PowerShell); args pass through both; `-Yes`/`-DryRun`/
  uninstall-offline parity with `ebbtop-install.sh`. Canonical host
  decision (short Ebbwater URL vs GitHub `releases/latest/download/`)
  recorded in the PR.
- **126d — packaging/CI/docs (M, 3–5 d):** `ebbtop-agent-windows-x86_64.zip`
  (exe, packaged installer, `SHA256SUMS`, `BUILD`,
  `THIRD-PARTY-NOTICES`) via `assemble.sh` + `update-site-facts.py`
  rows; hosted-runner build (`windows-build.yml` provenance rules —
  self-hosted queue is ~1 h at peak) + fixture harness in the style of
  `deploy/bootstrap/test-install-portable.sh` proving zero writes on
  each refusal; README third platform row; fix `ebbtop-install.sh`'s
  Windows refusal text. Signing posture stated, not blocking.
- **Blocker:** live Windows verification host/runner for 126a/126b
  acceptance (clean Win11 x64 → LIVE). Everything else is dispatchable
  seed-style without one.

## #93 — U1 observation packet completion (parent #55)

- **Current:** packet is further along than the issue's filing snapshot:
  `docs/research/u1/cards.md` (211 lines), `consent-form.md` (77,
  fictional-data + signed-copy rules), `moderator-guide.md` (439),
  `scoring-sheet.md` (205; time-to-LIVE fields at `:41-42`),
  `recruitment.md` (54) which self-describes as **draft for owner
  approval** (`recruitment.md:3`).
- **Change:** line-by-line gap audit of the five files against every
  #55 acceptance checkbox; record the gap list as a comment on #55,
  each item closed by a packet edit or dropped with a reason. Verify
  per-participant-class timing fields (Windows viewer, Mac viewer,
  terminal-first, monitoring-hub) and the disposable-host kit section
  exist for every class; fix in place. No sessions, no recruitment.
- **Tests:** none (docs); acceptance is the #55 comment + packet diff.
- **Effort:** S (½ day audit + edits).
- **Blocker:** owner approval of recruitment channels, recorded in #55,
  before any session is scheduled — human decision, not engineering.

## #94 — Spike-recorder identification proof (parent #56)

- **Current:** prototype already exists and is tested:
  `crates/ebbtop-agent/src/recorder.rs` (737 lines; bounds at `:45-46`,
  exact field set `:59-68`), CLI `ebbtop-agent --spike-record`
  (`crates/ebbtop-agent/src/main.rs:224-241`), unit tests for span/byte
  caps, PID-reuse identity separation and exact serialized fields
  (`recorder.rs:571-640`). What does **not** exist yet is the live
  evidence #94 acceptance asks for.
- **Change:** run the identification scenario on a disposable Linux
  host: GUI closed, known CPU job across several samples, job exits,
  reopen, select peak, identify workload + process from the output
  file alone (offline read path is enough — no GUI slice unless the
  recommendation is ship). Repeat: PID reuse, restart, unsampled short
  job, interrupted record, retention cap. Record in #56: bytes/hour at
  1 Hz, agent CPU % on/off at the same load, sampling interval used,
  eviction order observed; end with ship/revise/defer recommendation.
- **Tests:** existing recorder tests must stay green
  (`cargo test -p ebbtop-agent --locked recorder`); the live run is
  evidence recorded in #56, with the output file retained as artifact.
- **Effort:** S–M (½–1 day, mostly the measured live run).
- **Blocker:** none hard (any Linux host); a GUI read path is
  explicitly out of scope until the recommendation says ship.

## #54 — Host overview decision (depends on U1/#55)

- **Current:** single-active-source model only — `Config.active`
  (`crates/ebbtop-gui/src/store.rs:67`), switching via
  `use_active_source` (`crates/ebbtop-gui/src/app.rs:3757`) and the
  Settings → Sources flow (`app.rs:4748`). The client maintains one
  connection; there is no overview surface and no background polling of
  inactive sources. No U1 evidence exists yet to trigger it.
- **Change:** decision doc first (no prototype code until the trigger
  fires). Outline when U1 data lands:
  1. Trigger evidence: from #93 scoring sheets, count wrong-host opens
     and source-switching-to-find-the-busy-host per participant class;
     apply #55's rule (same obstacle ×2 independent participants).
  2. If triggered, prototype spec: saved-host list rows (name, load,
     sample age) covering live / stale / unreachable / never-sampled,
     last-known values visually distinct from current load.
  3. Comparison vs current Sources flow: correct-host rate, elapsed
     time, false choices (same tasks, both flows).
  4. Cost gate before any refresh policy: background sampling traffic
     and agent CPU measured for the candidate interval.
  5. Decision: ship / revise / defer, with the numbers above.
- **Tests:** prototype, if built, gets a11y/l10n treatment like the
  rest of the dashboard (named rows, ×3 locales); decision doc itself
  is reviewed like the U1 packet.
- **Effort:** decision doc S (½ day once U1 sheets exist); prototype M
  (3–5 days incl. multi-source polling design) only if triggered.
- **Blocker:** #93 sessions producing the trigger evidence. Building
  before U1 would be guessing — defer is the default outcome.

## Parents #71 / #72 / #73 / #74 — what remains after #91

| Parent | Finding | State at this base | Remaining |
|---|---|---|---|
| #71 | A-1 painted gauges silent | Resolved (audit A-1; `a11y_painted_metrics_are_in_the_tree`) | #92 native confirmation, then close |
| #72 | A-2 anonymous rows | Resolved (audit A-2; row role/name/bounds + tab census) | #92 native confirmation, then close |
| #73 | A-12 pointer targets <24px | Resolved (audit A-12; `theme::INTERACTIVE_MIN_H`, test inverted to `wcag_258_pointer_targets_meet_the_minimum`) | Bookkeeping only: close-out comment citing audit + test |
| #74 | A-5…A-11 | A-5/A-6/A-7/A-8/A-9 Resolved in audit; A-10 Resolved earlier (scoped `/`; `a11y_slash_*`); A-11 tree-level Resolved by the #91 commit on this branch | #92 native pass; then close #74 with per-finding citations |

No code remains under #71/#72/#73/#74 themselves. The only engineering
left in the accessibility family is #92; everything else is close-out
bookkeeping once #92 reports (parents must not be closed on headless
evidence alone where #92 acceptance requires spoken results on #71/#72).
