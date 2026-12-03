# Agent-readable install instructions

Use this file when a user says "install EbbTop from here" or pastes
`https://github.com/Ebbwater/ebbtop`. Do not invent flags or secrets.

## Goal

Install the EbbTop agent on the current host, then give the user the address
and token-file path for the desktop client. Preserve existing state.

## Read first

- `README.md`
- `deploy/bootstrap/ebbtop-install.sh` (`--help`)
- `docs/release-notes-*.md`

## Install

Requires x86_64 Linux, glibc >= 2.31, systemd user manager. Fresh install needs
`EBBTOP_ADDR=<this host tailnet/LAN IP>`. `EBBTOP_PORT` is ignored by the
bootstrap; packaged unit uses port 45976.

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
`--version v0.3.4` pins a release. `--archive <path>` installs offline.
`--dry-run` prints the plan. `--uninstall [--purge]` removes. macOS uses the
same one-liner; Linux hardening fallback is automatic.

## Do not

- Print, copy, paste, commit, log, or rewrite any token. Never read out
  `~/services/ebbtop-agent/ebbtop.token`.
- Rewrite `~/services/ebbtop-agent/agent.env`; bind address, token, pairing
  state, and operator-added settings survive. `SOCKTOP_BIND` is preserved.
- Auto-upgrade the agent. `--update` is explicit operator action only.
- Bind `0.0.0.0`, loopback-only for the service, or expose publicly.
- Blindly restart `ebbtop-agent.service`. Use the installer `--update`.
- Pass `agent.env` to `--token-file`. Pass `ebbtop.token`.

## Verify (read-only)

```sh
XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
systemctl --user is-active ebbtop-agent.service
systemctl --user show -p MainPID -p NRestarts ebbtop-agent.service
# NRestarts=0 and stable MainPID over a short window.
~/services/ebbtop-agent/bin/ebbtop-agent --version
~/services/ebbtop-agent/bin/ebbtop-agent --probe <bind-address>:45976 \
  --token-file ~/services/ebbtop-agent/ebbtop.token
```
Token value is never printed. `probe: ok` + `active` + `NRestarts=0` is success.

## Recovery

- `~/services/ebbtop-agent/bin/ebbtop-agent.bak` is the previous binary;
  `~/.config/systemd/user/ebbtop-agent.service.bak` previous unit.
- On update failure the installer restores both and logs the journal command:
  `journalctl --user -u ebbtop-agent.service -n 40 --no-pager`.
- `~/services/ebbtop-agent/unit-fallback` means a host refused hardening; the
  previous working unit was kept. `--update` is still idempotent.
- Weekly read-only reminder: `~/.config/systemd/user/ebbtop-agent-update-reminder.timer`
  + `ebbtop-agent-update-reminder.service`, script
  `~/services/ebbtop-agent/bin/agent-update-reminder.sh`; logs only.

## Uninstall

```sh
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh \
  | bash -s -- --uninstall        # keep token/state; add --purge to delete
```
