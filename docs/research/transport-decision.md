# Transport decision — encrypted pairing for shared LANs (issue 60, slice 96)

Status: decision recorded 2026-12-08. Implementation is gated on U1
(issue 55): if U1 shows tailnet/VPN-only use, this stays deferred. The
pilot acceptance list from #60 applies before any rollout.

## Where we are

The shipped transport is plain `ws://`. The client states this at
connection time in all three locales (the transport note beside every
credential field, shipped in 0.4.2): the agent belongs on a VPN or
tailnet, and a shared network exposes what crosses it. Manual-token
entry puts the token in the WebSocket handshake `Authorization` header
(Tier A carrier change; the agent accepts the query string as a
one-release fallback for old clients, removal sequenced after the
cockpit-360 `ebbtop-core` pin bump). Pairing
exchanges a six-digit code over plain HTTP `/pair` and returns the
read-only token in that reply. On a shared LAN both the token and the
pairing exchange are readable by anyone on the segment.

## Options

### A. Operator-managed TLS

The agent serves `wss://` with an operator-provisioned certificate;
the client verifies it against the system trust store or a pinned
fingerprint captured at pairing.

- First-pair usability: poor for self-hosted homelab users. Getting a
  publicly trusted certificate needs a public hostname and ACME;
  LAN-only hosts get self-signed certs, which pushes fingerprint
  pinning back into the pairing flow anyway.
- Renewal: the operator's problem, forever. An expired certificate
  breaks connectivity with a TLS error the user must self-diagnose.
- Credential handling: good once trust is established (token inside
  TLS, no query-string exposure if the client moves it to a header).
- Compatibility: old clients cannot connect at all (no TLS client);
  needs a capability gate and a plaintext fallback decision.

### B. App-managed peer identity (recommended when implemented)

The agent generates a keypair at install (persisted in its state
directory, owner-only). Pairing authenticates the agent's public key
with the existing six-digit code before any credential crosses:
the client derives the expected fingerprint from the handshake, the
user confirms it against what `ebbtop-agent --pair` prints, and only
then is the read-only token issued — inside the authenticated
encrypted channel, never in a URL.

- First-pair usability: same steps as today plus reading a short
  fingerprint comparison. No cert provisioning, no hostname needed.
- Renewal: none. A key change (state wiped, host rebuilt) invalidates
  the pin and forces an explicit re-pair, which is the correct signal.
- Credential handling: token issued inside the encrypted channel and
  carried in the upgrade request, not the URL. Read-only scope is
  preserved end to end (the pair reply scope does not change).
- Compatibility: capability is negotiated from the discovery reply /
  agent version; old agents stay plaintext with the existing warning
  wording, new clients refuse to send credentials to an agent that
  fails identity verification.

### C. Defer (status quo plus wording)

Keep plain `ws://`, keep the connection-time warning, revisit after
U1. Correct if U1 shows everyone already on a tailnet/VPN; wrong the
moment a participant reaches LIVE over a shared LAN and reads the
warning as someone else's problem.

## Decision

**B, gated on U1.** If U1 participants stay on encrypted paths
(tailnet/VPN) and nobody needs shared-LAN pairing, C stands and this
decision is revisited with that evidence. If shared LAN shows up,
implement B behind the #60 pilot list: successful pairing, rejected
unknown identity, key rotation handling, old-version messaging, no
secrets in diagnostic output, explicit legacy-config handling,
read-only scope preserved, native Windows and macOS results recorded
before any rollout recommendation.

Hard requirements for the B implementation, from #60: identity
verification **before** transmitting credentials, and the credential
carrier outside the URL.

## W2 wording parity audit (2026-12-08)

Reading of W2 (chosen interpretation, recorded per scoping practice):
the second-wave participant surface — the public download page and its
pairing instructions, where a fresh participant lands before pairing.
The alternative reading (an internal surface name) has no referent in
the tree.

The desktop wording shipped in 0.4.2 states the exposure plainly. The
download page does not: its Network row (site/ebbtop/index.html in the
Ebbwater site repo) reads "The agent and the app on the same private
network: a tailnet, a VPN, or a LAN." — no statement that the transport
is unencrypted or what a shared LAN exposes. Gap confirmed against the
site tree on 2026-12-08.

Proposed replacement cell text for that row, matching the desktop
wording at table width:

> The agent and the app on the same private network: a tailnet, a VPN,
> or a LAN. Port 45976 for the WebSocket, and UDP 45978 only if you use
> the discovery scan. The connection is plain, unencrypted ws:// with
> no TLS in this build: on a shared LAN anyone on that segment can read
> the token and the pairing exchange, so use a tailnet or VPN there.

Apply this in the site repo as its own change; this document is the
record in the app repo.
