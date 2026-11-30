# Issue 17 work plan

Worktree: `/home/kyler/work/ebbtop-agent-update`, branch `agent-update-issue17`,
base `origin/main` at `85295e3` (v0.3.3). The original checkout
`/home/kyler/workspace/ebbtop` keeps its own branch and uncommitted work; do not
touch it.

Scope is local implementation, tests and documentation only. No push, PR, merge,
release or live-service change is authorized by the overnight directive.

## Acceptance criteria

1. A configured host shows its agent version in Settings and in the source
   entry, without discovery.
2. An agent older than the client raises a visible, dismissible indicator that
   names the upgrade command.
3. README has an "Upgrading the agent" section: re-running the installer is the
   upgrade; `agent.env` and the token survive; `--version` pins.
4. `ebbtop-install.sh --update` is a named, idempotent operation.
5. A broken candidate (wrong version or failed probe) leaves the previous
   binary and unit running; the failure is reported and journalled.
6. A host that rejects the packaged unit's hardening directives completes the
   upgrade without a restart loop. Detection needs a stable MainPID and
   `NRestarts=0` over a short window, not a single `is-active` read.
7. `--probe --token-file agent.env` fails with an error naming the expected
   file, not an opaque HTTP 400.
8. No automatic agent upgrade without an explicit operator action.
9. A weekly journal reminder when the agent is behind the client, with the
   exact upgrade command and no automatic action.
10. Tests cover version compare, the outdated indicator and the unit-install
    path against a host that refuses capability drops.

## Design decisions

- The two directives measured as refused on k-server (`CapabilityBoundingSet=`,
  `ProtectClock=`) are removed from the packaged user unit. The other four
  hardening directives stay. `--update` additionally probes the packaged unit
  under a temporary name and keeps the previous unit if any directive is
  refused; a stable `MainPID` with `NRestarts=0` is required across samples,
  never a single `is-active` read.
- The agent never self-upgrades. `--update` stages `.new`, checks `--version`
  against the package `BUILD`, runs an authenticated loopback probe, swaps with
  `.bak` copies of binary and unit, then verifies stability and a probe of the
  live service. Any failure restores both and prints the journal command.
- `agent.env` and the token file are never rewritten, so bind address, token
  and pairing state survive.
- A weekly read-only systemd user timer logs the upgrade command when the
  agent is behind the latest release. It performs no action.
- The client shows the agent version from the live metrics frame (no discovery
  and no protocol change). A compact version chip sits in the wide status bar;
  Settings > Connection has an "Agent version" row. The dismissible indicator
  with the exact command lives in Settings > Connection; a WARN-coloured
  version chip is the visible cue in the bar. A central-panel banner was tried
  and reverted because it shifted the fixed panel geometry and broke existing
  layout tests. The dismiss decision is persisted in
  `Config::agent_update_dismissed`, keyed by version.
- "Behind the client" for the weekly reminder means behind the release line the
  client updater tracks (GitHub `releases/latest`), because the desktop binary
  has no `--version` CLI flag to read locally. The reminder is read-only.
- `--probe --token-file agent.env` is refused before any network I/O with an
  error naming `~/services/ebbtop-agent/ebbtop.token`.
- No push, PR, merge, release or live-service change is part of this work.

## Evidence log

- `bash deploy/linux/test-agent-update.sh`: 9/9 PASS (staged probe, idempotence,
  wrong version, failed probe, hardening refusal, re-run on fallback, rollback,
  weekly reminder, one-line installer wiring).
- `bash deploy/bootstrap/test-install-portable.sh --no-bash32`: 14 passed, 0
  failed, 6 skipped (no Bash 3.2 on this host).
- `bash deploy/linux/test-prebuilt-install.sh` on the committed clean tree with
  a fixture archive built from the modified installer and the release agent:
  16 passed, 0 failed. Includes dirty-tree, non-ELF and wrong-machine packaging
  refusals, token/state preservation and rollback.
- `bash deploy/linux/test-install-latest.sh`: 26 passed, 0 failed. Includes
  usage, offline archive, pin mismatch, verification and uninstall controls.
- `cargo test --locked -p ebbtop-core -p ebbtop-agent`: 102 passed, 0 failed.
  Includes the new `probe_token_file` integration test.
- `cargo test --locked -p ebbtop-gui`: 204 passed, 0 failed, 7 ignored (final
  run, including the WARN status-chip marker). Includes three new issue-17
  tests: Settings version, outdated notice naming the command, Dismiss click.
- `cargo test --locked -p ebbtop-gui --features store`: 168 passed, 0 failed,
  7 ignored. The Store build compiles the notice and config field cleanly.
- `cargo clippy --locked --workspace --all-targets -- -D warnings`: clean.
- `cargo fmt --check`: clean. `git diff --check`: clean.
- After `git rebase origin/main`, branch is ahead 1 / behind 0; full suite
  re-ran green on the rebased tree (GUI 210 passed; core + agent ok; this
  count rose because upstream added tests in `#24`/`#27`, not by widening
  this change).
- Failure reporting writes a `logger -t ebbtop-agent-install` line for a wrong
  version, a failed candidate probe, a refused unit and a rollback; the harness
  asserts each line in a stubbed journal.
- Ported the already-accepted test-only fix `97b2d5c` (choose a genuinely
  absent pid) from the other branch; the fixed 999999 assumption failed on
  this host before the change.
