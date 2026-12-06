# Connection setup: the two entry points and the transitions they share

Issue 59 (C2). The code that decides whether a connection may be saved used to
live inline in four places in `crates/ebbtop-gui/src/app.rs` and drifted between
them. The state transitions now live in `crates/ebbtop-gui/src/connection.rs`;
drawing, the network probe (`client::probe_once`) and the platform credential
store (`store::save_token_for`) stay where they were.

## What was traced (base: `origin/main` before this branch)

| Function | Surface | What it did |
|---|---|---|
| `onboard_test` | wizard | Validated name/address, refused an empty credential, spawned one probe keyed by `(name, normalized URL, effective token)`. |
| `onboarding()` poll | wizard | On green, recorded `tested = probe_for` (the key captured at spawn, never the current fields); on failure cleared `tested` and stored a classified diagnosis. |
| `onboard_save_gate` | wizard | `tested == current` and all three fields non-empty. |
| `onboard_save` | wizard | Gate, then add the source with the wizard's scope, store the credential, drop a pairing-time entry the rename orphaned, connect. |
| `start_probe` / `poll_source_test` | Settings → Sources | One probe per source, keyed by the normalized URL captured at spawn; green inserted that URL into `source_test_ok`, failure removed it. |
| `forget_probe_green` | Settings → Sources | Dropped a URL's record and, in the same step, an in-flight probe still keyed by it. |
| `commit_new_source` | Settings → Sources (Add) | Stored source + credential; a refused store kept the token only when the added source became active, else said "NOT saved". |
| `save_settings` | Settings → Connection | Edited the active source's address and credential, abandoned a green record when the address changed, reset scope to full on a typed token, kept a refused token for the session with `TokenSessionOnly`. |

## Behaviour preserved per case

| Case | Wizard | Settings |
|---|---|---|
| Tested input, then the token edited | Save stays locked; the "fields changed since the last green Test" note explains it | no Save gate; the address's mark is what a Test sets |
| Stale completion after an address change | the result is recorded against the address it probed, so it cannot authorize the edit; the pass stays on record so the pane can say why Save is locked | the edit abandons the URL's record and its in-flight key, so a late green marks nothing |
| Keychain refusal | source is saved, token kept for the session (`TokenSource::Error`, log line), Save still completes | token kept for the session with the `TokenSessionOnly` note; the previously stored credential is untouched; the add row says NOT saved when the source is not the live one |
| Source switch | taking on a discovered/paired host drops every pass and the in-flight Test *with its channel* (`take_new_host`), and the poll reports only a result that settles against a key it still holds — so a late result is not reported at all (no `connected:` line, no failure, no log line) | nothing is abandoned: the result is recorded against the URL it probed, so it marks that row and never the newly active source |
| Existing stored credentials | an install that already has sources never opens the wizard; a stored credential satisfies the Connection gate with no Test | a blank Save leaves the stored credential and the source's scope exactly as they were |
| Read-only pairing | the `/pair` scope is carried into the saved source; a typed token is full scope | a blank Save keeps `read_only`; a typed token widens to `full` |

## The shared transitions

- `TestedInput` — the identity a Test covers (trimmed name, normalized address,
  effective credential). `Debug` masks the token.
- `Probes<K>` — the Test in flight plus the keys that passed. `start`, `settle`
  (one record per key), `settle_single` (one record total, for the wizard),
  `abandon` (an edited or removed key), `reset` (a different connection).
- `save_eligible` — a pass for exactly the current values, every value present.
- `CredentialWrite` — what a refused store means: kept for the live session, or
  not stored at all.
- `saved_scope` — a typed token is full scope; a blank one keeps the scope the
  credential arrived with.

The entry points deliberately keep their own steps where they disagree (Save
gating, how many records a pane holds, what a switch does); the table above is
the contract both are tested against.

One user-visible tightening follows from the identity rule: a Test that is still
in flight when the wizard takes on a different host (discovered or paired) now
settles against nothing, so its result no longer surfaces the "fields changed
since the last green Test" note for a host the user never tested. Save was
locked in both versions; only the note changes.

## Abandoned results are ignored, not just unrecordable (review follow-up)

`reset` alone made an abandoned Test's result *unrecordable*, but the poll still
read it: a completion for the host the user left was reported on the wizard as
`connected: <old host>`, or as a classified failure with its `onboarding probe …`
log line, beside the host just picked or paired. Two layers now enforce the
rule, both on the wizard, because that is the only entry point that abandons a
Test by taking on a different connection:

- taking on a host (`Onboard::take_new_host`, called from the discovery pick and
  from `onboard_paired`) drops the in-flight Test *with its channel*, so a late
  result has no reader; and
- the `onboarding()` poll reports a completion only when `settle_single` returns
  the input the Test was started for, so a result that reaches the poll after
  the reset still reports nothing.

Settings does not need either layer and does not get one: it never abandons a
Test on a source switch (only on an edited address or a removed source), it
keeps one record per URL rather than one per pane, and it never gates Save on a
Test. The record-level rule (`forget_probe_green` → `Probes::abandon`) is the
contract there: a stale result marks no row. It is not the same guarantee. A
completion still arriving after that `abandon` is dropped by `settle`, but the
Sources pane's shared message and failure are set before the record is asked
about, so a late green still draws `connected: <old host>` once on that tab for
a URL no row holds any more. That pane-level half is wizard-only today and is
recorded here as an open difference, not claimed as fixed.

Entry-point tests (`a_discovery_pick_ignores_the_abandoned_tests_completion`,
`a_pairing_exchange_ignores_the_abandoned_tests_completion`) drive the real
"Use this host" click and `onboard_paired` for both result kinds, and assert on
the rendered frame, Save eligibility and the log file: no `connected:` line, no
failure pane, no lost pass, `onboard_save_gate()` still false, and no
`onboarding test ok` / `onboarding probe` line written.

## Coverage gap: the platform credential store is not exercised natively here

Save eligibility and the refusal paths are covered through the test credential
store (`store::set_test_credentials` / `set_test_store_error`). The issue's
native keychain smoke checks on macOS, the Windows Credential Manager and
libsecret on a desktop Linux session remain **not run on this host**: the Linux
build environment has no unlocked keyring session and no macOS/Windows desktop.
That gap is unchanged by this branch and must be closed on those desktops before
the issue is called done.
