# EbbTop 0.3.4

A release for unified agent updating, issue 17.

- **Show the agent version.** The client renders the configured host's agent
  build in the status bar and Settings, from the live metrics frame. No
  discovery, no protocol change.
- **Flag an outdated agent.** An agent older than the client raises a
  dismissible notice naming the exact upgrade command. No automatic upgrade.
- **`ebbtop-install.sh --update` / `install-agent.sh --update`.** A named,
  idempotent safe upgrade. Stage, verify version, loopback probe, probe the
  packaged unit, swap with backups, require a stable `MainPID` with
  `NRestarts=0`, probe the live service. Any failure restores the previous
  binary and unit and journals the reason. `agent.env` and token are preserved.
- **Keep a working unit.** `CapabilityBoundingSet=` and `ProtectClock=yes` are
  dropped from the packaged user unit; a host that refuses a hardening
  directive keeps its previous unit. An upgrade cannot restart-loop.
- **Weekly reminder.** A read-only systemd timer logs a journal reminder when
  the agent is behind the latest release, with the command. No action taken.
- **Clearer probe error.** `--probe --token-file agent.env` names
  `~/services/ebbtop-agent/ebbtop.token` instead of an opaque HTTP 400.
- **README.** "Upgrading the agent" documents state preservation and
  `--version` pinning.

The agent version is additive and already shipped; existing agents keep working
with their current tokens. No wire-format or privilege change.

The behaviour is covered by the suite: agent-update, portable-install and
probe-token tests under `deploy/` and `crates/`.
