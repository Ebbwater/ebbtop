# Client/agent release compatibility

The desktop client and the agent ship in one release but are installed
independently, on different hosts, through different channels, and at
different times. Any pair of versions an operator can plausibly hold at
once must either work or fail with a message that names the real cause.
This policy covers changes to how a credential or a message is carried
on the wire — the token carrier is the current case — and is the gate
the release checklist at the bottom is checked against.

## The 0.5.3 incident

0.5.3 moved the ws token from `?token=` in the URL to the
`Authorization: Bearer` handshake header, and a 0.5.3 client met
pre-0.5.3 agents that only understood the query form. Those agents
completed the upgrade and closed at once — exactly how they refuse a
wrong token — so the client guessed wrong-token and sent the operator
to re-copy a token that was correct. No fallback was attempted and no
upgrade nag named the version gap, so a correct token against a merely
old agent presented as an authentication failure.

## Compatibility matrix

| Client | Agent | Result | Carrier |
|---|---|---|---|
| 0.5.3 and later (header-first, with fallback) | before 0.5.3 | Works via 0.5.3 legacy fallback + nag | Header attempt closes before replying; client retries with `?token=`, and the GUI nags the operator to upgrade the agent |
| 0.5.3 and later | 0.5.3 | Works | `Authorization: Bearer` header, full form |
| 0.5.3 and later | 0.5.4 and later | Works | `Authorization: Bearer` header, full form |
| before 0.5.3 (query only) | 0.5.3 | Works during the overlap | `?token=` accepted by the agent's one-release fallback |
| before 0.5.3 (query only) | 0.5.4 and later | Refused (upgrade the client to 0.5.3 or later) | `?token=` refused; query-only clients have no header carrier to fall back to |

The middle row is the steady state. The other two rows are the reason
a fallback exists on each side: the pairings a mixed fleet produces
while versions are moving are supported pairings, not errors. A probe
that succeeds on the legacy carrier reports that carrier
(`TokenCarrier::LegacyQuery` in `ebbtop_core::client`), so the GUI can
nag from evidence rather than from a guessed peer version.

**Per-process GPU (`Process` field 11, 0.6.0):** an additive optional
message field — old clients ignore it, old agents leave the column
hidden by the `agent_lacks_gpu_procs` version gate, and no carrier
changes. A 0.6.0 agent against an old client therefore still works, as
does an old agent against a 0.6.0 client (empty `gpu` vec).

## The overlap rule

**Any auth or wire carrier change requires dual support on both ends
for at least one full release overlap before either side drops the old
form.** The release that introduces a new carrier ships with:

- the sender offering the new form first, with a fallback to the old
  form when the peer closes before replying (the observed behaviour of
  a peer that does not understand the new form), and
- the receiver accepting both forms, with the existing conflict rules
  (a malformed new form, or forms that disagree, is refused — there is
  no try-both that could confuse scopes).

Neither side may drop the old form in the release that introduces the
new one. Each side's removal release is named in advance, in the
compatibility section of the release notes:

| Side | Old form kept | Removal sequenced |
|---|---|---|
| Agent | accepting `?token=` | Removed in 0.5.4, after the cockpit-360 `ebbtop-core` pin bump reached `d9c9474` (which includes the header-capable client) |
| Client | sending `?token=` as the probe fallback | Removed no earlier than 0.5.5, named in `docs/release-notes-0.5.4.md` so the fallback expiry is published before it happens |

The asymmetry is deliberate: the receiver drops its fallback first,
because senders stop needing it the moment the header attempt succeeds,
and the sender-side fallback is then dead code that only a wrong token
can reach.

## Rollout order

Upgrading agents first, then clients, remains the preferred practice:
it means few hosts ever exercise the fallback, and agent upgrade
problems surface before the client population moves. It is no longer
load-bearing. Correctness must not depend on the operator remembering
the order — a client-first upgrade, a forgotten host, or a pinned
manual install is a supported state (see the matrix), not a failure.

## Channels the operator cannot sequence

Rollout order is only available where the operator controls both
sides. Three channels do not:

- **Store.** The Store build is delivered and certified on the
  Store's timetable. The operator cannot hold the client back until
  every agent is upgraded, or force certification to land first.
- **Dev.** An opted-in Dev client may run a nightly prerelease ahead
  of every stable agent the operator owns. An agent-first order cannot
  be imposed on a build that has not been released as stable.
- **Manual.** A `curl … | bash` one-liner, a pinned `--version`, or a
  local `--archive` install is revisited only when the operator
  remembers the host exists. The agent is never upgraded without an
  operator action or the host opting in to the pushed route.

The fallback must therefore cover the pairings these channels produce.
A release that only works when upgraded in the preferred order is not
shippable to any of them.

## Unknown version is never assumed old

This codebase already holds one convention for version strings, and
compatibility decisions use the same one: an absent, empty, `dev`, or
otherwise unreadable version is **unknown**, never old. An unknown
version does not raise the upgrade notice, does not hide a feature,
and does not fail a preflight (`agent_predates` in
`crates/ebbtop-core/src/client.rs`, the parsers in
`crates/ebbtop-gui/src/version.rs`).

For the carrier specifically, the client does not guess the peer's era
from a version string at all. It tries the header, and falls back only
on the observed behaviour — the peer accepted the handshake and closed
before replying. That observation is also why the failure copy must
stay honest: a close before replying is evidence of a refusal, not
proof of a wrong token, and a non-agent WebSocket service at the same
host and port closes the same way. When both carriers are refused, the
error says the agent closed the connection before replying; it does
not upgrade that inference into a diagnosis.

## Release checklist

A release that changes a carrier, a required wire field, or a minimum
peer version is not ready until every item below holds:

- [ ] **Dual support on both ends** for at least one full release
      overlap, per the rule above, with the removal release named per
      side.
- [ ] **Compatibility section in the release notes** naming: the
      minimum peer version each side requires, the preferred rollout
      order, and the fallback expiry (the removal release per side).
- [ ] **Cross-version test green:**
      `cargo test -p ebbtop-core --test cross_version_compat` passes —
      the current probe connects to a simulated pre-header agent via
      the legacy fallback, still refuses a wrong token on both
      carriers, and uses the header without fallback against a
      header-capable agent. The source-presence gate in
      `deploy/release/test_compat_gate.py` passes with it.
- [ ] **`min_agent_for_client` entry added in the same release** as
      the breaking change (the preflight table in
      `crates/ebbtop-gui/src/version.rs`), so a client that knows it
      needs a newer agent nags before the operator hits the failure,
      and an unknown agent version is still never assumed old.
- [ ] **Failure copy checked against the incident:** no path presents
      a close-before-replying as a confirmed wrong token, and no token
      value appears in any error, log line, or diagnosis.
