# EbbTop 0.5.2

0.5.2 is a re-cut of 0.5.1: the same app code, plus a repair to the
Store-feature test build that the v0.5.1 tag failed on before anything
was published. No behaviour changes from the notes below.

The desktop client now aims at the newest published release, and can bring a
Linux host's agent up to it from the client itself.

- **The newest release is the target, not the client build.** Each configured
  host's agent version is compared with the newest release the client has seen,
  so a host that is behind is flagged even when the client is older than the
  release, and a host that is already at it stays quiet. The notice names the
  exact version and a pinned command you can copy:
  `... | bash -s -- --update --version v0.5.2`.
- **A pushed agent upgrade, off unless the host opts in.** With
  `EBBTOP_ALLOW_REMOTE_UPGRADE=1` in `agent.env` and the operator token stored
  for that host, the client can upgrade a Linux agent in place. It downloads the
  release tarball for that host, verifies it against the release `SHA256SUMS`,
  and posts it to `POST /agent-upgrade`. The agent verifies the same bytes it
  received, stages them, and starts one transient user unit that runs its own
  packaged installer. Staging, probing, the swap and the rollback stay in the
  installer, so the pushed route does no more than an operator command would.
- **What the client reports.** `202` means the package was accepted and the unit
  start began; the client then reads the response to its end, reconnects, and
  shows one of: the new version, a restart on the previous version, unsupported
  (endpoint missing, flag off, read-only token, or a manager that refuses
  transient units), or failed. A `202` whose body ends with an error is a
  failure, never a success.
- **The installer always ends with one result.** Every post-swap step now runs
  under a handler that restores the previous binary and unit and verifies them,
  and the run's last line is `result=rejected-before-swap`,
  `result=installed version=<v>`, `result=restored version=<v>` or
  `result=failed reason=<r>`. A weekly reminder that cannot be installed is
  reported as a warning and is no longer claimed as installed; it does not roll
  back a healthy agent.
- **Security note.** This route lets a holder of the operator token make the
  agent run a package as that user, which is a deliberate increase over the
  `kill:` scope that token already had. It is off by default, refuses read-only
  pairing tokens, refuses a token that is also in the pairing store, refuses an
  unreadable pairing store, refuses a downgrade or the same version, caps the
  upload at 16 MiB, accepts only the exact package member set with complete tar
  framing, and verifies the archive's own manifest before staging.
- **Version policy.** One release publishes both sides at one version, and both
  ends admit stable `vX.Y.Z` only. A prerelease is refused by the client before
  dispatch and by the agent as `400`.

## Limits

- macOS agents are not upgraded from the client. The endpoint answers `501` and
  the client falls back to the notice and the pinned command.
- The release publishes `linux-x86_64` and `macos-arm64` agent packages only; a
  host with no matching package gets the notice.
- The Microsoft Store build has no downloader, so it shows the notice and the
  pinned command rather than pushing.
- A host must already speak the endpoint to receive a push. Bringing a host to
  0.5.2 the first time is the operator command, as before.
