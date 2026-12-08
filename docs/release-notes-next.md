# EbbTop next (unreleased)

0.4.4 is the current public release; this file holds notes for the release that
follows it, so nothing here is published yet and no version is bumped.

- **One-upgrade re-pair for a legacy desktop config.** A client whose
  `config.json` still has the single-`url` shape written before sources were a
  list migrates to a source, and that source is kept: its URL and full scope are
  preserved, so the monitor tries exactly the address the config named, and its
  display name is deterministic for that address: the URL's host, or `host-lab`
  when the URL is the loopback default this build ships. The token,
  however, was stored in the OS credential store under the legacy default
  host's old name, which this build no longer uses. On the first launch after
  the upgrade that source therefore reports `no token saved` in Settings >
  Connection and has to be re-entered or re-paired once. The old
  credential-store entry is left in place, never deleted or read, so nothing is
  lost; it is simply orphaned. This is a one-time step per host, not a repeated
  prompt. Covered by `legacy_single_url_config_yields_a_usable_source` and
  `first_generation_default_url_migrates_to_a_sensible_name` in
  `crates/ebbtop-gui/src/store.rs`.

Agents: nothing changed on the agent side, so no upgrade is needed. There is no
wire change in this release.
