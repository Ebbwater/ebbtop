# U1 recruitment — proposed seats and channels (issue 55, slice 93)

Status: **draft for owner approval. No outreach until the owner approves
the channels below.** Issue 55 requires participants sourced through
owner-approved channels, disposable hosts and fictional data only.

## Seats (first round, five)

| Seat | Viewer | Usual-tool arm | Notes |
|---|---|---|---|
| 1 | Windows app | btop over SSH or other terminal tool | The common case: first install on Windows. |
| 2 | Windows app | monitoring hub (e.g. Beszel) | Someone who already runs a hub; the comparison arm is their hub. |
| 3 | macOS app | btop over SSH or other terminal tool | Covers the Mac install and pairing path. |
| 4 | Windows or macOS app, terminal-first user | their terminal tool | Guide §5 substitution: seated at a supported desktop viewer, recorded as a limitation, never presented as their native setup. |
| 5 | Flex (Windows or macOS app) | any | Reserve for a no-show or a second pool; also the W2 fresh-participant source. |

W2 (guide §8) uses **fresh** participants from a second pool, never a W1
sitter. Name the pool on every sheet (`Recruitment pool` field); two codes
from one channel are not independent for the decision rule.

The four classes are a **floor, not a quota**: a replacement seat must never
become the only holder of a class. If a no-show drops the only macOS viewer or
the only monitoring-hub user, the round is short that class and says so, rather
than being back-filled with whoever is available.

## Proposed channels — owner: approve, replace, or strike each line

Tick a channel only when it is approved for this round. Do not post,
message or invite through an unticked channel.

- [ ] Owner's direct network (people the owner can ask personally)
- [ ] Homelab / self-hosting communities the owner already belongs to
- [ ] A public post on a surface the owner controls (repo, site, social)
- [ ] Monitoring-hub community spaces (only where the owner is already present)
- [ ] **W2 second pool** — channel: ____________________ (must differ from the
      channel the W1 pool came from; two codes from one channel are not
      independent for the decision rule)

Approved by: ____________________  Date: __________

## Screening questions (ask before booking, record answers on the sheet header)

1. Which desktop will you sit at: Windows or macOS? (Linux viewers do not exist.)
2. What do you normally use to watch your machines (btop/SSH, a hub, something else)?
3. Have you used EbbTop before? (Prior exposure is recorded, not disqualifying.)
4. Can you provide or accept a disposable agent host: Linux x86_64 (4 cores, ~8 GiB,
   systemd user session) or macOS on Apple Silicon, reachable from your desktop
   (same LAN, VPN or tailnet)? A `linux-aarch64` host is refused by the installer.
   A host you provide must be a VM or container you create for the study, not a
   machine you use: it is restored or destroyed afterwards (guide §3). A macOS
   host needs a console login, a token and a private bind, and does not appear in
   the client's LAN scan.
5. Are you willing to sign the consent form (timings and coded notes only; no
   recording unless you separately agree)?
6. When are you available for one session of about an hour?

## Fictional-data rules for every session

- Hosts are disposable VMs/containers created for the study and restored
  or destroyed afterwards (guide §10). Nothing real lives on them.
- Scenario workloads are the rehearsal fixture's own workers (cards.md);
  participant machines are never the incident source.
- Sheets carry codes, timings, classes and verbatim screen lines only:
  no names, hostnames, accounts, tokens, paths or screenshots with
  identifiers. The code-to-person mapping stays outside any repository
  and is destroyed before pooling (guide §10).
- The `POST /pair` reply carries a live read-only token, the host name and a
  per-boot nonce. Only its `scope` value is written on the sheet; the reply is
  destroyed with the host (guide §3).
