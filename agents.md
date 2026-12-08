# Agent-readable install instructions

Use this file when a user says "install EbbTop from here" or pastes
`https://github.com/Ebbwater/ebbtop`. Do not invent flags or secrets.

## Goal

Install the EbbTop agent on the current host, then give the user the address
and token-file path for the desktop client. Preserve existing state.

## Read first

- `README.md`
- `deploy/bootstrap/ebbtop-install.sh --help`
- `docs/platform-macos.md` when the host is a Mac
- `docs/release-notes-*.md`

## Which host this is

The published one-liner selects the package from `uname -s` and `uname -m`
before it touches the network.

| Host | Package it installs | Service |
|---|---|---|
| Linux x86_64, glibc >= 2.31, systemd user manager | `ebbtop-agent-linux-x86_64.tar.gz` | systemd user unit `ebbtop-agent.service` |
| macOS 13+, Apple Silicon (arm64), logged-in launchd session | `ebbtop-agent-macos-arm64.tar.gz` | per-user LaunchAgent, label `com.ebbwater.ebbtop-agent` |

Anything else is refused with one line. A Mac under Rosetta (a shell that
reports x86_64) is refused until the user opens a native Terminal.

## Install

A fresh install needs the address the agent binds. `EBBTOP_ADDR` is this host's
tailnet or LAN IP. Without a terminal the installer cannot ask, so pass `--yes`
and `EBBTOP_ADDR` together. `EBBTOP_PORT` is ignored by the bootstrap, because
the packaged service fixes port 45976.

```sh
# Fresh install:
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh \
  | env EBBTOP_ADDR=<this-host-ip> bash -s -- --yes
```

Existing host upgrade, named and idempotent:
```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh \
  | bash -s -- --update --yes
```
`--version <tag>` pins a release tag exactly as published. `--archive <path>`
installs a local tarball with no API call and no download. `--dry-run` prints
the plan. `--uninstall [--purge]` removes the agent; `--purge` also deletes the
state directory. Use `--archive` or `--version`, not both. The Linux hardening
fallback is automatic.

## Do not

- Print, copy, paste, commit, log, or rewrite any token. Never read out
  `~/services/ebbtop-agent/ebbtop.token` or
  `~/Library/Application Support/ebbtop-agent/ebbtop.token`.
- Rewrite `~/services/ebbtop-agent/agent.env`; bind address, token, pairing
  state, and operator-added settings survive. `SOCKTOP_BIND` is preserved.
- Auto-upgrade the agent. `--update` is explicit operator action only.
- Bind `0.0.0.0` or expose the agent publicly. On Linux, do not use a
  loopback-only bind for the service (the installer refuses it). The macOS
  installer accepts `127.0.0.1` as a local-only install, usable only by a
  desktop client on that same Mac.
- Blindly restart `ebbtop-agent.service`. Use the installer `--update`.
- Pass `agent.env` to `--token-file`. Pass `ebbtop.token`.

## Verify (read-only)

Run the check for the platform you installed on, not both. `probe: ok` means
the agent answered and accepted the token, `probe: denied` means the token did
not match, and `probe: failed:` carries the reason. No command below prints the
token value.

Linux (systemd user unit). In an SSH session without a session bus, set
`XDG_RUNTIME_DIR` first:

```sh
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
systemctl --user status ebbtop-agent
systemctl --user show -p MainPID -p NRestarts ebbtop-agent
~/services/ebbtop-agent/bin/ebbtop-agent --probe <bind-ip>:45976 \
  --token-file ~/services/ebbtop-agent/ebbtop.token
```

macOS (per-user LaunchAgent in the logged-in domain, `gui/$(id -u)`):

```sh
launchctl print gui/$(id -u)/com.ebbwater.ebbtop-agent
"$HOME/Library/Application Support/ebbtop-agent/bin/ebbtop-agent" \
  --probe <bind-ip>:45976 \
  --token-file "$HOME/Library/Application Support/ebbtop-agent/ebbtop.token"
```

`<bind-ip>` is the address the installer printed and wrote to `agent.env`. On
Linux, success is `active (running)` with `NRestarts=0` and a stable `MainPID`
over a short window, plus `probe: ok`. On macOS, success is a loaded job in
`launchctl print` (state `running`) plus `probe: ok`.

## Recovery

- `~/services/ebbtop-agent/bin/ebbtop-agent.bak` is the previous binary;
  `~/.config/systemd/user/ebbtop-agent.service.bak` previous unit. On macOS the
  previous binary is `~/Library/Application Support/ebbtop-agent/bin/ebbtop-agent.bak`
  and the previous LaunchAgent is `~/Library/LaunchAgents/.com.ebbwater.ebbtop-agent.plist.bak`.
- On update failure the installer restores both and logs the journal command:
  `journalctl --user -u ebbtop-agent.service -n 40 --no-pager`. On macOS read
  `~/Library/Logs/ebbtop-agent/agent.log`; the packaged macOS installer's
  `--rollback` restores the previous binary from `ebbtop-agent.bak`.
- `~/services/ebbtop-agent/unit-fallback` means a host refused hardening; the
  previous working unit was kept. `--update` is still idempotent.
- Linux only: an `--update` of the Linux agent adds a weekly read-only timer
  (`~/.config/systemd/user/ebbtop-agent-update-reminder.timer` and
  `ebbtop-agent-update-reminder.service`, script
  `~/services/ebbtop-agent/bin/agent-update-reminder.sh`). It reads the public
  GitHub releases API and writes one journal line when the agent is behind. It
  downloads and installs nothing. A fresh install and the macOS install add no
  timer.

## Uninstall

```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh \
  | bash -s -- --uninstall        # keep token/state; add --purge to delete
```
