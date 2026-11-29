# EbbTop 0.3.3

A small release that makes the one-line installer able to undo itself, and
fixes a Mac qualification check that refused healthy machines.

- **`ebbtop-install.sh --uninstall [--purge]`.** The published one-liner can now
  remove the agent it installed, offline. Until now a piped install could only
  be undone by downloading the packaged installer again, which a prebuilt
  install does not keep on the host. The bootstrap now performs the removal
  itself with exactly the packaged installers' semantics: stop and disable the
  unit (or bootout the LaunchAgent), remove the unit or plist and the binary,
  and keep the state directory. `--purge` also deletes the state directory, and
  the token and enrolled clients go with it. `--dry-run` prints the plan and
  changes nothing. A piped invocation never prompts, because stdin is the
  download and the flag is the intent; an interactive terminal gets one
  confirmation. It needs no network at all: removal must not depend on
  reachability.

- **Agent, `--uninstall` matches the packaged installers.** Both packaged
  installers accept `--uninstall [--purge]`, and both take exactly the same
  path: `deploy/install-agent.sh` on Linux and `deploy/macos/install-agent.sh`
  on macOS, including
  removing a legacy `kmon-agent` unit and honouring `EBBTOP_STATE_DIR`. Bash 3.2
  compatible, so the macOS path runs under stock `/bin/bash`.

- **Mac harness, disk capacity check.** `deploy/macos/test-agent-live.sh`
  refused a healthy Mac whenever an external volume was attached: it compared
  the sum of every disk row against the boot volume's capacity, but the agent
  reports each non-APFS volume as its own row by design. The check is now
  scoped to the boot row, so an attached USB disk no longer fails a healthy
  install, while an APFS container counted twice is still refused. This is a
  qualification check only; no shipped artifact changes.

- **Docs.** `docs/SIGNING.md` records the 0.3.2 certification result and the
  published MSIX digest.

Upgrading: Windows clients on the ZIP channel update in-app as usual, and
settings and stored credentials are preserved with the previous executable kept
as a `.bak`. On macOS, replace the app from `EbbTop.app.zip`; from 0.3.2 onward
the app also updates itself. The agent is updated by rerunning the installer,
which preserves the bind address, the token and the pairing state. Existing
agents keep working with their current tokens, and a host that wants the new
`--uninstall` flag needs the installer from this release, since that flag lives
in the bootstrap rather than in the agent binary.
