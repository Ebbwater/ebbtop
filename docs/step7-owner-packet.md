# Step 7 owner packet — attempt 2026-12-14 (SA3, Round 3 P2+P4)

**Outcome: no Step 7 verdict data obtained. No PASS is recorded.**
The desktop is reachable on the tailnet but SSH authentication from
l-server was denied for both usernames, so the read-only helper
could not be located or run remotely and the log could not be
copied (`docs/step7-overnight-runbook.md` sanctions either path;
neither was reachable). This packet is the closing record for
this attempt: exact probes, the exact owner command, the
paste-ready `plan.md` edits to apply once section (a) exists,
plus the P4 items (key-backup packet; #60/W2 cross-refs).

## What was tried (2026-12-14, from l-server)

Tailnet peer state (`tailscale status`, excerpt):

```
100.87.242.100  kyler-desktop  kylernunan@  windows  active; direct [2601:1c0:5000:1761:a1e1:b181:aecb:dfbf]:41641, tx 659006700 rx 49069140
```

SSH shell probe, username `kyler`:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=6 -o StrictHostKeyChecking=accept-new kyler@100.87.242.100 'echo ok'
```

```
Warning: Permanently added '100.87.242.100' (ED25519) to the list of known hosts.
** WARNING: connection is not using a post-quantum key exchange algorithm.
kyler@100.87.242.100: Permission denied (publickey,password,keyboard-interactive).
exit:255
```

SSH shell probe, username `kylernunan`:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=6 -o StrictHostKeyChecking=accept-new kylernunan@100.87.242.100 'echo ok'
```

```
** WARNING: connection is not using a post-quantum key exchange algorithm.
kylernunan@100.87.242.100: Permission denied (publickey,password,keyboard-interactive).
exit:255
```

Sanctioned copied-log alternative (same auth boundary):

```sh
scp -o BatchMode=yes -o ConnectTimeout=6 -o StrictHostKeyChecking=accept-new \
  kylernunan@100.87.242.100:'C:/Users/kylernunan/AppData/Local/ebbtop/ebbtop.log' \
  /tmp/opencode/ebbtop.log.probe
```

```
kylernunan@100.87.242.100: Permission denied (publickey,password,keyboard-interactive).
scp: Connection closed
exit:255
```

Other context: no `~/.ssh/config` exists on l-server (no
kyler-desktop entry). No interactive password was attempted
(`BatchMode=yes` throughout). Because no shell answered,
`deploy/acceptance-desktop.ps1` could not be located
(`Test-Path` only, per brief) or run on the desktop, and
`deploy/parse-ebbtop-log.sh` could not be fed a copied log.
This is **unreachable-for-auth**, not a REVIEW: the script
never ran, so there is no verdict to record either way. Do
not record a pass from this attempt.

## Exact owner command (on kyler-desktop)

Run locally on the desktop in PowerShell (the runbook's
primary path; quickest and needs no SSH change). First locate
the helper — Test-Path only, common paths:

```powershell
Test-Path "$env:USERPROFILE\ebbtop\deploy\acceptance-desktop.ps1"
Test-Path "$env:USERPROFILE\Desktop\acceptance-desktop.ps1"
Test-Path "$env:USERPROFILE\Downloads\acceptance-desktop.ps1"
```

Then, from the repo copy that contains it (adjust the path to
the `Test-Path` that returned `True`; `-LogPath` only if the
log is not the default `%LOCALAPPDATA%\ebbtop\ebbtop.log`):

```powershell
powershell -ExecutionPolicy Bypass -File <repo-path>\deploy\acceptance-desktop.ps1
```

Capture **section (a) through `VERDICT` verbatim** and send it
to the coordinator with the date. The script reads only
`%LOCALAPPDATA%\ebbtop\ebbtop.log`, prints no token, and does
no network I/O, so section (a) is safe to paste as-is. Judge
the span before recording: it must cross an overnight period
(evening → next morning), not merely recent hours — if the
2 MiB rotation or a recent restart shortened it, leave the
client running and re-run next morning, or parse a rotated
`ebbtop.log.1` separately and record both spans explicitly
(runbook §“Does the existing log suffice?”). A `disconnected`
line during sleep followed by recovery is expected, not a
failure. If the verdict is `REVIEW`, send it verbatim — do
not record a pass; hand-inspect around the `disconnected`
lines per runbook §“REVIEW handling”.

Sanctioned alternative if the log is copied to l-server
instead: `deploy/parse-ebbtop-log.sh <logfile>` on
l-server; if both parsers run, the `acceptance-desktop.ps1`
verdict is canonical (their REVIEW predicates differ slightly).

## Paste-ready `plan.md` edits (apply when section (a) PASS exists)

From `docs/step7-overnight-runbook.md` §“Recording the result
in plan.md” — placeholders are the script's printed values.
Do not apply until a real `VERDICT: PASS` section (a) is in
hand (see “What was tried” above).

**Edit 1 — Evidence-table row** (insert after `plan.md:38`):

```markdown
| EbbTop acceptance step 7 (overnight log) | `VERDICT: PASS` — span <first> .. <last>; `interval_p95_ms: max=<N> last=<N> lines_ge_2000=0`; gaps (cumulative) delta=<N> (lines_with_increase=<N>); reconnects (cumulative) delta=<N>; <N> `disconnected` line(s), each followed by recovery (expected during sleep per step 7) | `powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1`, <YYYY-MM-DD> |
```

**Edit 2 — replace the stale paragraph** (`plan.md:54-59`)
**and** fix the summary sentence (`plan.md:40`, change
“…is still pending.” to “Step 7 (overnight log) pass
(<YYYY-MM-DD>).”):

```markdown
Done on the Windows desktop: steps 1–7 pass (steps 1–6: reboot launch, stacked layout, LIVE in 1 s, p95 1138 ms, btop match, no-SSH LIVE, reboot reconnect with no token prompt, 2026-11-09; step 7: overnight log, see Evidence). Run
`powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1` on the
desktop: it prints the step 7 log summary, the step 4 btop snippet, and this
checklist. Tailnet-only: it reads the local log, never prints the token, and
opens nothing.
```

**Edit 3 — Remaining-acceptance row** (replace `plan.md:69`):

```markdown
| 7. Overnight log check | Pass: `VERDICT: PASS`, interval_p95 max <N> ms (< 2000), gaps delta <N>, reconnects delta <N>, span <first> .. <last> (<YYYY-MM-DD>) | Next morning run the helper above (or `deploy/parse-ebbtop-log.sh <log>` on a copied log). Paste the VERDICT plus `gaps`/`reconnects`/`interval_p95` maxima. A `disconnected` line during sleep with recovery is expected |
```

## Key-backup packet (owner action — agent did neither step)

Verified 2026-12-14 on l-server:

```
$ ssh-keygen -l -f ~/.ssh/ebbtop-release-signing.pub
256 SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0 ebbtop-release@ebbwater.github.io (ED25519)
```

This **matches** the pinned fingerprint in `docs/SIGNING.md:68`
and `plan.md:82`
(`SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0`).
Private key present at `~/.ssh/ebbtop-release-signing`
(mode 600, generated passphrase-less 2026-12-13 per
`docs/SIGNING.md:58-62`). The agent did **not** copy the
private key anywhere and did **not** set a passphrase.

Owner commands (run on l-server, in this order):

```sh
# 1) Add a passphrase yourself (public key and installer pin are
#    unaffected — docs/SIGNING.md:60-62). Store the passphrase in
#    your password manager, never alongside the key.
ssh-keygen -p -f ~/.ssh/ebbtop-release-signing
#    prompts: current passphrase (blank if none still), new
#    passphrase, repeat new passphrase.

# 2) Back up private + public key to OWNER-CHOSEN encrypted
#    offline media (e.g. an encrypted USB drive). Replace the
#    path below; never put the private key in a repo, CI, or
#    GitHub secrets (docs/SIGNING.md:58-60).
install -d -m 700 /path/to/encrypted-offline-media/ebbtop-release-signing-backup
cp -p ~/.ssh/ebbtop-release-signing ~/.ssh/ebbtop-release-signing.pub \
      /path/to/encrypted-offline-media/ebbtop-release-signing-backup/
chmod 600 /path/to/encrypted-offline-media/ebbtop-release-signing-backup/ebbtop-release-signing

# 3) Verify the backup copy's fingerprint matches the pin:
ssh-keygen -l -f /path/to/encrypted-offline-media/ebbtop-release-signing-backup/ebbtop-release-signing.pub
#    expect: 256 SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0 ebbtop-release@ebbwater.github.io (ED25519)
```

Restore note: if the l-server copy is ever lost, copy the
backup pair back to `~/.ssh/ebbtop-release-signing{,.pub}`,
`chmod 600` the private half, and re-run the verify command
in §“What was tried” above; `deploy/release/sign-sums.sh`
self-verifies against the pinned key at signing time.

## P4 cross-references (recorded 2026-12-14, for handoff)

- Issue #60 closing-disposition comment posted
  (bullets 2–3 closed by the 2026-12-13 tailnet-only owner
  decision, Tier A header carrier landed, bullet-1 W2
  remainder explicitly left open):
  <https://github.com/Ebbwater/ebbtop/issues/60#issuecomment-7684958510>
- W2 site repo found (`Ebbwater/ebbwater`, `site/ebbtop/`),
  cloned shallow; corrected Network/Transport rows
  (`index.html`) and Privacy §04 sentence (`privacy.html`)
  committed and pushed on **branch only**
  `w2-transport-wording` @ `25a1365` — main untouched, owner
  review required before merge (including the Privacy
  “Last updated” date + Changes entry, and two remaining
  stale carrier sentences flagged in that commit).
