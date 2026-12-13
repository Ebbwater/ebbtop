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

## Decision outcome 2026-12-13 (owner): tailnet-only

The gated decision above is superseded by an owner decision of
2026-12-13: **shared-LAN deployments are not a priority; the supported
posture is tailnet-only.** Issue 60 bullets two and three are closed by
that decision, not by implementation. No TLS transport, peer identity,
or pilot is shipped by this outcome, and no legacy-`ws://`-fallback
policy is adopted — that question belongs to a revival and is deferred
with it. The shipped transport remains plain `ws://` monitoring on a
private network (pairing over `https://` for a `wss://` address remains
the one TLS-capable hop); the connection-time warning wording shipped
for bullet one is unchanged.

First, a labelling note for readers of the comparison below: the
follow-up research relabelled the options against the three above.
Here **A** is operator-managed TLS and **B** is app-managed peer
identity, as above; **C** is now a sidecar terminator in front of
`ws://` (the earlier "C. Defer" was the status quo, which is in effect
what the 2026-12-13 decision selects); **D** is challenge–response
HMAC without TLS, evaluated for completeness.

### Comparison distilled

- **A. Operator-managed TLS** (agent terminates rustls with an
  operator-supplied certificate/key; client enables a rustls TLS
  feature). Verification is the standard public-CA chain, renewal is
  hot-reloadable on the existing axum-server stack, and publicly
  trusted certificates are trusted by a `rustls-tls-webpki-roots` client on
  Windows and macOS with no OS-store import. The constraint is
  issuance: publicly trusted certificates exist only for FQDNs.
  `tailscale cert` issues 90-day Let's Encrypt certificates for
  `machine.<tailnet>.ts.net` (HTTPS must be enabled in the tailnet;
  machine names are published to Certificate Transparency), and
  file-delivered certificates are the operator's to renew; they do
  not cover the tailnet-IP or LAN-IP addresses shipped installs bind
  and clients use today, so those installs would have to move to
  MagicDNS FQDNs. A private CA removes the FQDN constraint but puts
  trust distribution on every client machine instead.
- **B. App-managed peer identity / TOFU** (agent generates a device
  CA, or a self-signed certificate, at install and persists it in its
  state directory; the fingerprint is printed on the agent host beside
  the pairing code and pinned by the client at pairing).
  Identity is therefore verified out-of-band **before** any credential
  crosses — the client confirms the presented key against the
  host-printed fingerprint, then sends the pairing code inside the
  authenticated, encrypted channel. Pinning the device CA as a
  per-source trust root (rather than a hand-rolled verifier) keeps
  standard signature, name, and expiry checks in force, and leaf
  rotation under a pinned CA needs no re-pair; CA rotation or state
  loss invalidates the pin and forces an explicit re-pair, which is
  the correct signal. Self-signed leaf-only pinning makes every
  rotation a re-pair. There is no CRL/OCSP story for either variant:
  revocation is pin deletion plus re-pair. First-pair cost is one
  fingerprint comparison on the agent host and, on the manual-token
  path, entering a fingerprint as well; in exchange there is no
  certificate provisioning, no hostname requirement, and IP
  addresses work. Read-only scope (the `/pair` reply scope) is
  transport-orthogonal and unchanged.
- **C. Sidecar terminator** (Caddy, nginx, or stunnel terminating TLS
  in front of the unchanged plain-`ws://` agent). Zero agent protocol
  change, and on a tailnet Caddy fetches and renews the `*.ts.net`
  certificate from the local `tailscaled` automatically. It is still
  not zero-change overall — the client needs a TLS feature to speak
  `wss://` to the sidecar — and it adds a supervised daemon per agent
  host, forces the agent onto loopback, and makes every `/pair`
  client arrive from the sidecar's address, degrading the per-source
  rate limit. Retained as a documented operator interim for tailnet
  hosts, not adopted as the product transport; on its own it also
  does not move the token out of the URL.
- **D. Challenge–response HMAC without TLS.** Proves knowledge of the
  token without sending it and, with a fresh nonce, resists replay
  harvesting. It provides no confidentiality or integrity for the
  frames that follow (process detail and journal carry command lines),
  and no server authentication against a live relay — WebSocket
  confidentiality and integrity come from TLS (`wss`), per RFC 6455
  §10.6. Rejected as a sole mechanism; at most it is a carrier design
  inside an authenticated channel, which is the WS4 lane's question,
  not a transport.

### Preserved pilot design (revival)

The research recommendation was B, piloted before any rollout. That
pilot was not run and no TLS code was written; the design is preserved
here so a revival starts from evidence rather than from scratch:

1. Disposable agent and client peers; agent-generated device CA,
   fingerprint printed by `ebbtop-agent --pair` beside the code.
2. Successful pairing and manual-token entry against the pinned
   identity, native Windows and native macOS clients separately.
3. Unknown identity rejected — rogue agent, wrong fingerprint, and
   relay presentations all fail **before** the pairing code or token
   is transmitted (wire capture as evidence).
4. Rotation: leaf rotation under the pinned CA reconnects without
   re-pairing; CA rotation produces an explicit re-pair message.
5. Old-version messaging in both directions (new client / old agent,
   old client / new agent), named and localized, never a raw TLS
   feature error.
6. No secrets in diagnostics: sentinel token and code grepped out of
   client diagnostics exports and agent journal across every failure
   class above.
7. Legacy configuration handled explicitly: pre-existing `ws://`
   sources and pre-scope sources keep working or migrate by prompt,
   never by silent downgrade; new `agent.env` keys are refused by
   name on old agents.
8. Read-only authorization preserved end to end over the encrypted
   transport: paired tokens still refused `kill:`, per-process
   detail, and journal.

### What stands, what proceeds, what revival needs

- **Stands:** tailnet-only posture; plain `ws://` as shipped; the
  bullet-one wording. Shared-LAN use remains warned-against and
  unsupported by design decision, not by oversight.
- **Proceeds independently:** the WS4 Tier A header-carrier lane,
  which supplies the carrier-outside-the-URL half of bullet two on
  its own track. When it merges the credential carrier has changed;
  the transport is still plain `ws://` and this combination is not
  TLS, peer identity, or a pilot result.
- **Revival:** reversing the tailnet-only posture is an owner
  decision. On revival, decide the then-open questions (fallback
  policy, address universe, lifetimes, version floor, revocation
  authority), then run the pilot above on disposable peers and
  record native Windows and macOS results before recommending
  rollout. Option A's listener plumbing and option B's pilot share
  the same rustls termination on the agent, so an operator-certificate
  mode (A) remains available later without invalidating B's design.
- **Unchanged remainder:** the W2 site-wording reflection audited
  above remains an owner/site action in the site repo; this decision
  does not close it.
