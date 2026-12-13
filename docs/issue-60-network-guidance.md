# Issue 60 (C3): pairing-time network guidance — implementation note

Base: `c00b86c` (`origin/main` when this slice was cut). One squashed commit.

## What this covers, and what it deliberately does not

Issue 60 has three bullets. This change implements **only the first**, the
guided-wording half:

> Add connection-time wording for the shipped transport, distinguishing an
> encrypted VPN/tailnet from a shared LAN. Cover both pairing and manual-token
> entry, localized text and compact layout.

Bullets two and three are **research and pilot work, not code**:

- the transport decision (operator-managed TLS versus app-managed peer
  identity, judged on first-pair usability, certificate renewal, credential
  handling and existing-client compatibility), and
- the pilot against disposable peers (unknown identity rejected, certificate
  rotation, old-version messaging, no secrets in diagnostics, legacy config).

Both are gated on an owner decision this change must not pre-empt. Anything
here that looks like a protocol change — a TLS listener, a peer-identity
carrier, a credential outside the URL — is out of scope by construction. The
note describes the transport that ships today; it does not move the token out
of the query string and does not add a `wss://` listener to the agent.

## Why the wording names both network cases

The client cannot observe whether it is on a VPN, a tailnet or an office LAN.
A local interface check would misreport a routed VPN as a plain LAN, and a
"you are safe" line would then be false on exactly the network the warning
exists for. So the note names both cases and lets the reader match their own
network:

- the shipped transport (plain `ws://`, token in the query string, no TLS
  listener), always;
- then either "a VPN or tailnet tunnel protects this; on a shared LAN anyone on
  that segment can read the token and the pairing code" for a plain address, or
  "`wss://` is not supported for monitoring in this build" when the address says
  so.

## Correction: `wss://` is not a working monitoring address

An earlier revision of this note said a `wss://` address "has its own TLS
endpoint, so your own TLS endpoint encrypts it". That was wrong on the part that
matters. `normalize_base_url` and `pair_url` do accept `wss://` and map it to
`https://` for the *pairing request*, and that request really is TLS:
`discovery::exchange_blocking` posts through `reqwest` with
`rustls-tls-webpki-roots`. But the monitor that follows opens its socket through
`tokio_tungstenite::connect_async*` in `ebbtop-core`, and `ebbtop-core` builds
`tokio-tungstenite` with its **default** features only — `connect`, `handshake`,
`stream` — with no `rustls-tls-*` or `native-tls`. There is no TLS backend in the
shipped client, so a `wss://` monitor address fails before a socket is opened
with `Error::Url(UrlError::TlsFeatureNotEnabled)`, whose message is "TLS support
not compiled in".

So the two hops differ, and the guidance now says so instead of implying the
whole session is encrypted:

| Hop | Path | TLS? |
| --- | --- | --- |
| Pairing (`/pair`) | `reqwest` + `rustls-tls-webpki-roots`, `https://` | **yes** |
| Monitoring (`/ws`) | `tokio-tungstenite` 0.30, default features, `ws://` | **no** — `wss://` cannot connect |

The address alone still decides the second line, but the `wss://` line is now a
statement that monitoring is unsupported plus the one TLS-capable hop (pairing),
not a reassurance. `wss_is_not_supported_by_this_build` in
`ebbtop-core/src/client.rs` pins the behaviour: it asserts a `wss://` handshake
fails with `TlsFeatureNotEnabled`. If a TLS feature is ever added to
`ebbtop-core`, that test fails, and the strings here have to be rewritten with
it — the UI claim and the build cannot drift apart silently.

## Where it is drawn

`widgets::network_note(ui, locale, url)` is the single paint site:

| Surface | Called from | `url` it reads |
| --- | --- | --- |
| Onboarding wizard | `onboarding()`, above the scan and the manual fields | the wizard's URL field |
| Settings → Sources, manual add row | `settings_sources()`, under the Name/URL/Token rows | `source_url_edit` |
| Settings → Sources, pairing block | `settings_sources()`, before the scan controls | `pair_addr_edit` |
| Settings → Connection | `settings_connection()`, under the source line | `url_edit` |

Drawing it before either entry route in the wizard is deliberate: discovery
and manual entry send the same token over the same transport, so a note
attached to only one would read as if the other were different. Settings gets
two copies on the Sources tab because its add row and its pair block carry
separate address fields; each follows its own field.

## Layout

The note is `.small()` `dim()` text, wrapped, at the body's own text origin. It
is two short sentences, kept short deliberately: the wizard is a fixed 560 pt
window, so each extra clause is another wrapped row at the minimum size.
`network_guidance_fits_the_compact_wizard` measures **both** address states
(plain `ws://` and `wss://`, whose second line is the longer one) at 960x1000,
480x420 and 640x480: both lines start at the intro line's x, neither line is
wider than the window's content width, and the Test / Save / pairing / Skip row
is still painted. `l10n_network_guidance_is_localized_on_every_credential_surface`
repeats the compact 480x420 frame for every locale in both states.

At 480x420 the *whole* wizard body is already painted at `x = -40` on `main`
(a 560 pt window centred on a 480 pt screen); that is a pre-existing anchor
behaviour, measured on base before this change and unchanged by it, so the bar
here is "the note adds no new overflow", not "nothing is ever off-screen at
480".

## Tests

| Test | Proves |
| --- | --- |
| `widgets::tests::network_note_picks_its_second_line_from_the_address` | `wss://` (any case, padded) takes the unsupported-monitoring line, which must say "not supported", name the missing TLS feature and the `https://` pairing hop, and must *not* claim to encrypt; empty / bare host / `ws://` / `http://` / `wssx://` all take the plain line |
| `widgets::tests::network_note_draws_two_lines_in_every_locale` | exactly two lines painted per locale, the right second line, `dim`-on-panel ≥ 4.5:1 in all three shipped themes |
| `app::tests::wizard_shows_network_guidance_before_either_route` | the wizard paints the note on the first frame with both routes offered, and `wss://` swaps in the unsupported-monitoring line |
| `client::tests::wss_is_not_supported_by_this_build` (core) | a `wss://` handshake fails with `TlsFeatureNotEnabled`, proving the build has no TLS feature — so the guidance is checked against the binary, not just the manifest |
| `app::tests::settings_shows_network_guidance_on_both_credential_surfaces` | Sources paints it twice (manual + pair) and each follows its own field; Connection follows `url_edit` |
| `app::tests::network_guidance_fits_the_compact_wizard` | containment / origin / action-row survival at three sizes, in both the plain and the `wss://` state |
| `app::tests::l10n::l10n_network_guidance_is_localized_on_every_credential_surface` | every locale paints its own copy on all four surfaces, and the wizard holds 480x420 in both the plain and the `wss://` state; English says `ws://`, `no TLS`, `VPN`, `tailnet`, `shared LAN`, `read the token` |

## Test-fixture change this forced

`a11y_key_command_comma_opens_settings` located the Connection tab's URL input
by accessible name alone. That name is carried by both the grid's `Label` and
the `TextInput`, and the extra paint shifted egui's auto-ids so the label
started arriving in the frame delta first. The lookup now pins
`Role::TextInput`. Behaviour is unchanged; the selector is unambiguous.

## W2 (site) wording — handoff to the site owner, not applied here

Issue 60 asks that the same wording "reflect on W2" (`site/ebbtop/index.html`
in `Ebbwater/ebbwater`). This slice does not edit the site repo: W1 owns that
page and its checkout has unrelated untracked work from other lanes. Two site
statements now **conflict with the shipped build** and are handed off, not
patched:

| Page | Today | Conflict |
| --- | --- | --- |
| `site/ebbtop/index.html` | Requirements row `Network`: "a tailnet, a VPN, or a LAN" | lists a shared LAN as equivalent to an encrypted tunnel |
| `site/ebbtop/index.html` | Requirements row `Transport`: "Plain `ws://` with the token in the query string. The agent has no TLS listener, so do not expose that port to the open internet." | omits that the client has no TLS feature, so a `wss://` address fails rather than encrypting |
| `site/ebbtop/privacy.html` §04 | "The app connects to the address you entered, over `ws://` **or `wss://`**, with the per-host token as a query parameter." | a `wss://` monitor address cannot connect in this build (`TLS support not compiled in`), so the page offers a choice the app does not have |
| `site/ebbtop/privacy.html` §05 | "the normal case is `ws://` on a tailnet or LAN" | correct, but it does not say the LAN case is unprotected, which is the point issue 60 raises |

`privacy.html` is an **owner-signed policy page**, so its correction is the
site owner's call (a policy date line would change with it); this lane only
reports the mismatch. Paste-ready replacement for the two `index.html` rows:

```
Network    The agent and the app on a network you control. A VPN or tailnet tunnel
           encrypts the traffic; a shared LAN (an office, hotel or cafe network) does
           not, and anyone on that segment can read the token and the pairing code.
           Port 45976 for the WebSocket, and UDP 45978 only if you use the discovery
           scan.
Transport  Plain ws:// with the token in the query string. The agent has no TLS
           listener and the client has no TLS feature, so a wss:// monitor address
           does not encrypt: it fails to connect ("TLS support not compiled in").
           The transport is protected by that private network, not by a certificate.
           Do not expose the port to the open internet. Pairing is the one TLS hop:
           a wss:// address is paired over https://, then monitored over ws://.
```

## Not done (needs the owner)

- No push, PR, merge, release, or live-agent change.
- No protocol change: the token stays in the query string, the agent still has
  no TLS listener, and no peer identity is introduced. Bullets two and three
  of the issue stay research-gated.
- No site-repo edit: `index.html` and `privacy.html` are handed off above.

## Decision 2026-12-13 (owner): tailnet-only — bullets two and three closed by decision

On 2026-12-13 the owner decided the transport question. **Shared-LAN
deployments are not a priority; the supported posture is tailnet-only:**
the agent belongs on a VPN or tailnet tunnel, which is what protects the
plain `ws://` transport today. The bullet-one warning wording above stays
as shipped — it names the shared-LAN exposure for the reader matching
their own network — but no transport work is scheduled to fix that case.
The legacy-`ws://`-fallback policy question is therefore not applicable
under this posture and is deferred with it.

Bullets two (transport decision) and three (pilot) of issue 60 are
**closed by this owner decision, not by implementation.** This supersedes
the "research-gated" status in "Not done" above for those two bullets.
No TLS listener, no peer identity, and no pilot run are introduced by
this decision; the shipped transport is unchanged — plain `ws://`
monitoring on a private network, with pairing the one TLS-capable hop
described above.

The carrier-outside-the-URL half of bullet two proceeds independently:
the WS4 Tier A header-carrier lane moves the credential off the query
string on its own track. When that merges, the shipped credential
carrier changes; the transport remains plain `ws://` and no TLS is
implied by that change.

Research conclusion (full comparison and the preserved pilot design are
recorded in [`docs/research/transport-decision.md`](research/transport-decision.md),
decision-outcome section):

- **A. Operator-managed TLS** is standards-sound but mismatched to
  shipped installs: publicly trusted certificates exist only for FQDNs
  (`tailscale cert` issues 90-day certificates for
  `machine.<tailnet>.ts.net`, renewable only by the operator when
  delivered as files), so IP-addressed tailnet and LAN installs — the
  installs that exist today — are not covered, and a private CA shifts
  trust distribution onto every Windows/macOS client.
- **B. App-managed peer identity (device CA / self-signed, fingerprint
  pinned at pairing)** was the only option meeting the shared-LAN case
  without external PKI: identity verified out-of-band before any
  credential crosses, leaf rotation under a pinned device CA, no
  hostname required. It is preserved as a pilot design for revival,
  not implemented.
- **C. Sidecar terminator (Caddy/nginx/stunnel in front of `ws://`)**
  remains a viable operator-side interim on a tailnet (Caddy plus
  `tailscaled` automates the `ts.net` certificates), but it is an extra
  daemon per host, still needs a TLS-capable client, and degrades the
  `/pair` per-source rate limit. Not adopted as the product transport.
- **D. Challenge–response HMAC alone** is rejected: it can keep the
  token itself off the wire, but it provides no confidentiality or
  integrity for the payloads and no server authentication against a
  relay, so it does not meet bullet two on its own.

The preserved pilot, for any revival, is the bullet-three list run
against disposable peers: successful pairing, unknown identity
rejected before any credential is sent, certificate/key rotation,
old-version messaging, no secrets in diagnostics, explicit legacy-config
handling, read-only scope preserved end to end, and recorded native
Windows and macOS results before any rollout recommendation.

What remains open: the bullet-one W2 site reflection in the handoff
above is unchanged and remains an owner/site action (including the
owner-signed `privacy.html`); it is not closed by this decision.
Reviving bullets two and three requires a new owner decision
reversing the tailnet-only posture; the pilot above then runs before
any rollout.

## Tier A supersession (credential carrier only)

The "No protocol change" bullet above is superseded in one respect by the
Tier A carrier change: the ws token now travels in the handshake
`Authorization: Bearer` header instead of the URL query string, on both the
core client and the agent's own `--probe`. The agent accepts the header
first and the query as a one-release fallback for old clients (a malformed
header, or header and query tokens that differ, is refused; the refusal
disposition — complete the upgrade, then close — and the read-only scope
resolution are unchanged, and `/agent-upgrade` remains header-only). The
query fallback is removed in the **next** release, sequenced after the
cockpit-360 `ebbtop-core` pin bump: until that bump lands, a pinned old
core is exactly the old client the fallback exists for. Nothing else in
this note changes: the transport is still plain `ws://` with no TLS
listener and no peer identity, so a header on plaintext ws is still
readable by anyone on the segment — the carrier change removes the token
from URLs and URL-shaped logs, it does not encrypt it. The site-repo
handoff above now also needs the carrier sentence updated when the site
owner revises those pages.
