# EbbTop 0.5.3 signed-release runbook (tag day)

Exact sequence for cutting **v0.5.3 — the first signed tag**. One owner
action (the tag push) starts everything; there is exactly one human
step after it (signing `SHA256SUMS` offline and committing the `.sig`
to `main`), because the signing key never enters CI. Background:
`docs/RELEASE.md` (release machinery), `docs/SIGNING.md` (signing
posture), `docs/release-notes-0.5.3.md` (what ships).

> Prepared 2026-12-14 as prep only. Nothing in the prep commit tags,
> pushes, or signs a real release artifact: tag-day steps below are
> for the owner/coordinator after the prep (and P0, see §5) merge.

## 0. Blockers to clear before tagging (check each)

1. **Version bump is not yet done.** At prep HEAD `Cargo.toml` still
   says `0.5.2`, and `release.yml`'s `bind` job refuses unless
   `v<workspace version>` equals the tag. The bump moves together
   (precedent `9e876bb`, the 0.5.2 re-cut): workspace version in
   `Cargo.toml`, the matching `Cargo.lock` lines, and
   `Version="0.5.3.0"` in `deploy/windows/msix/AppxManifest.xml`.
2. **P0 `release-verify` fix must be merged first** (see §5). Do not
   tag until it is on `main` and a dispatched run is green.
3. **Store listing pack is stale.** `docs/store-listing.md` What's-new
   blocks still describe 0.5.2; `store-publish.yml` patches the draft
   ReleaseNotes from the measured blocks in that file, so renew all
   three locales for 0.5.3 (each ≤1500 chars; record the measured
   counts in the commit, per precedent) and update the status line.

## 1. Final `main` state checks (tag must point at `main`)

Merge the prep branch, the P0 fix, and the version-bump commit to
`main` first — `store-publish.yml` is a `workflow_run` workflow and is
loaded from the default branch, so the tag commit must be what
`main` already carries (`docs/RELEASE.md` §"Before you tag").

```bash
git checkout main && git pull --ff-only
git status --porcelain            # must be empty
git ls-remote origin refs/heads/main   # must equal the commit you will tag
TAG_COMMIT="$(git rev-parse HEAD)"
sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1   # must print 0.5.3
```

Canonical gate (same commands as `.github/workflows/ci.yml`, plus the
release harnesses; tracker baseline in `docs/known-gaps-closure-plan.md`):

```bash
cargo test --locked -p ebbtop-core -p ebbtop-agent -p ebbtop-gui
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --check
cargo build --release --locked -p ebbtop-agent

python3 -m unittest deploy.release.test_release_workflow \
                    deploy.windows.msix.test_store_publish
python3 deploy/release/rehearse.py        # expect: CASES 50 PASS 50 FAIL 0 REAL_NETWORK 0
bash deploy/linux/test-install-latest.sh  # all cases pass (signed-manifest + state-dir + NVML cases included)
bash deploy/bootstrap/test-install-portable.sh
bash deploy/linux/test-prebuilt-install.sh
```

Notes:

- One known failure on the l-server host is pre-existing and not a
  regression: `a_broadcast_probe_reaches_an_all_interfaces_socket`
  (this host cannot route limited broadcast; macOS CI skips it). Any
  canonical-gate failure **other than that test** stops the release.
- `rehearse.py` needs `unzip` and PyYAML on PATH. Its
  `assemble-real-output` case runs the real `assemble.sh` against
  recording fakes and then the assemble-stage contract check
  (`required_assets.py check --allow-missing-sig`), and also proves
  an undeclared file is still refused — that is the assemble-stage
  check path rehearsed locally. CI's assemble job installs `unzip`
  itself; a local host without it needs it installed (or, for a
  throwaway rehearsal only, a `/tmp` shim — never a committed one).
- Owner acceptance still pending at prep time: the step-7 overnight
  run on kyler-desktop (`docs/step7-overnight-runbook.md`). It is an
  owner check, not a code gate; do not record a pass from a REVIEW
  verdict.

## 2. Tag and push (the one owner action)

```bash
git tag v0.5.3 "$TAG_COMMIT"     # annotated (-a) also accepted: bind peels once
git push origin v0.5.3
```

This single push starts, on the same tag commit:

| Workflow | Trigger | Produces |
|---|---|---|
| `windows-build.yml` | `v*` tag push | Windows ZIP, MSIX, WACK report |
| `macos-agent.yml` | `v*` tag push | `ebbtop-agent-macos-arm64.tar.gz` |
| `macos-gui.yml` | `v*` tag push | `EbbTop.app.zip` |
| `release.yml` | `v*.*.*` tag push | bind → assemble → publish (below) |

`bind` re-derives tag → peeled commit → `Cargo.toml` version and
refuses on any mismatch before a write. Do not use a
`v0.5.3-suffix` tag: it matches the filter and `bind` refuses it.

## 3. Assemble (CI), then sign offline (the one human step)

`release.yml`'s `assemble` job resolves the three hosted runs above
by repository/workflow/event/ref/commit (`run_resolver.py`), downloads
their artifacts, builds the Linux agent inside the pinned bullseye
floor image, writes `dist/release/SHA256SUMS`, and validates with
`required_assets.py check --allow-missing-sig` (the signature does
not exist yet). It uploads artifact `ebbtop-release-v0.5.3`
(30-day retention) plus `dist/release-manifest.json`; `manifest_sha256`
is a job output.

Wait for that job, then — on l-server, with the offline key — download
the assembled set and sign **that** `SHA256SUMS` (never a locally
re-assembled one):

```bash
RUN_ID=<release workflow run id for the v0.5.3 tag push>
gh run download "$RUN_ID" -R Ebbwater/ebbtop \
    -n ebbtop-release-v0.5.3 -D /tmp/ebbtop-v053-assemble
SUMS_DIR="$(dirname "$(find /tmp/ebbtop-v053-assemble -name SHA256SUMS -path '*/release/*' | head -n 1)")"
MANIFEST="$(find /tmp/ebbtop-v053-assemble -name release-manifest.json | head -n 1)"

# Assemble-stage re-check locally (sig legitimately absent here):
python3 deploy/release/required_assets.py check --allow-missing-sig \
    --dir "$SUMS_DIR" --version 0.5.3 --commit "$TAG_COMMIT" --tag v0.5.3 \
    --json-out /tmp/ebbtop-v053-local-manifest.json
# The SHA256SUMS you are about to sign must be the assembled one:
test "$(sha256sum "$SUMS_DIR/SHA256SUMS" | cut -d' ' -f1)" \
  = "$(jq -r .sha256sums_sha256 "$MANIFEST")" && echo "sums match the assemble manifest"

# Pinned allowed-signers line, extracted from the installer at the tag:
sed -n "s/^RELEASE_SIGNERS='\\(.*\\)'$/\\1/p" \
    deploy/bootstrap/ebbtop-install.sh > /tmp/ebbtop-v053-allowed_signers

bash deploy/release/sign-sums.sh \
    --key ~/.ssh/ebbtop-release-signing \
    --pubkey /tmp/ebbtop-v053-allowed_signers \
    "$SUMS_DIR/SHA256SUMS"

# Independent verify (sign-sums.sh already self-verifies; do both):
ssh-keygen -Y verify -n ebbtop-release@ebbwater.github.io \
    -I ebbtop-release@ebbwater.github.io \
    -f /tmp/ebbtop-v053-allowed_signers \
    -s "$SUMS_DIR/SHA256SUMS.sig" < "$SUMS_DIR/SHA256SUMS"
ssh-keygen -l -f ~/.ssh/ebbtop-release-signing.pub
#   expect fingerprint SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0
```

Commit **only** the signature, to `main` (the publish job fetches it
by `?ref=main`; it does not need to be at the tag commit, and the tag
must not move):

```bash
mkdir -p deploy/release/signatures
cp "$SUMS_DIR/SHA256SUMS.sig" deploy/release/signatures/v0.5.3.sig
git add deploy/release/signatures/v0.5.3.sig
git status --porcelain   # must show ONLY deploy/release/signatures/v0.5.3.sig added
git commit -m "release: sign v0.5.3 SHA256SUMS (offline maintainer signature)"
git push origin main
```

## 4. Publish job: where the sig must land, and re-run behaviour

Read from `.github/workflows/release.yml` (publish job; the header
comment at lines 25–33 states the same):

- The publish job checks out the **tag commit**, downloads the
  assembled artifact to `dist/`, then merges the signature into
  `dist/release/SHA256SUMS.sig` from exactly two sources, in order:
  1. a `release-sums-sig` run artifact (`dist/release-sig/SHA256SUMS.sig`)
     — nothing in the normal flow uploads one, so this is a fallback
     for a maintainer-run sign step; if one exists it wins, so never
     upload a stale/copied sig artifact;
  2. `deploy/release/signatures/v0.5.3.sig` on **`main`**, fetched via
     the contents API (`?ref=main`) — this is the normal path (§3).
- **Fail-closed:** absent from both (or the fetched file is empty),
  the job deletes any partial file, prints the Gap-5 refusal naming
  the exact remedy, and exits 1 — before any draft is created. No
  signature, no publish. The assembled artifact stays available
  (30 days) for the signing step.
- With the sig merged, the job re-runs `required_assets.py check`
  **without** `--allow-missing-sig` (15 published assets, sig
  included) and compares the new manifest to the assemble-stage one
  ignoring exactly the `SHA256SUMS.sig` digest entry; any other
  difference refuses. Note the CI check proves presence and
  consistency, not cryptographic validity — the key never enters CI,
  so the independent `ssh-keygen -Y verify` in §3 is the validity
  gate. Do not skip it.
- It then publishes draft-first (`publish_github_release.py`): draft
  → upload → read every asset back and compare → publish → verify
  public downloads → receipt (`ebbtop-release-receipt-v0.5.3`).
  A re-run against a matching published release is an idempotent
  no-op; divergent bytes refuse and leave the release untouched.
  There is no clobber/delete path.
- The GitHub release **body is the ownership marker only**
  (`<!-- ebbtop-release tag=v0.5.3 commit=<sha> -->`, as on v0.5.2).
  `docs/release-notes-0.5.3.md` ships in the repo at the tag; do not
  paste it over the marker.

Expected first pass: `bind` ✓, `assemble` ✓, `publish` ✗ at
"Merge SHA256SUMS.sig" (fail-closed, by design). After §3's push to
`main`, re-run **only the failed job** (UI: "Re-run failed jobs", or):

```bash
gh run rerun "$RUN_ID" --failed -R Ebbwater/ebbtop
```

Do not re-run the whole workflow unless forced: `publish` needs the
assemble outputs/artifact from the same run attempt, and `--failed`
reuses them. If the assemble artifact has expired (30 days), a full
re-run is required — `run_resolver.py` will re-resolve the same
tag-push hosted runs (newest attempt must be green).

## 5. Readback verify — and the P0 dependency

The publish job itself runs `deploy/release/readback.sh` against the
public URLs after publishing. Independently, after publish:

```bash
bash deploy/release/readback.sh --tag v0.5.3 --repo Ebbwater/ebbtop \
    --out /tmp/ebbtop-v053-readback.json
# expect: exactly 15 published assets, every sha256 matched, every URL 200,
# including SHA256SUMS.sig. Exit 4 (UNVERIFIED) is NOT a pass.
gh workflow run release-verify.yml -R Ebbwater/ebbtop \
    -f tag=v0.5.3 -f version=0.5.3
```

**P0 dependency (must be green first):** `release-verify.yml`'s
GitHub readback derives the expected set from
`required_assets.py define`, which now always emits `SHA256SUMS.sig`.
The daily run against v0.5.2 therefore failed (15 expected vs 14
published — v0.5.2 predates signing). The P0 fix
(`impl/p0-release-verify-fix`, SA1 round 3) makes the contract
version-aware. **Do not tag v0.5.3 until P0 is merged to `main` and a
dispatched `release-verify` run (against v0.5.2 or latest) is green**
— e.g. GitHub assets VERIFIED and the catalog state one of
`LIVE`/`PENDING_CERTIFICATION`/`UNVERIFIED_CATALOG` (only `FAILED`
fails that workflow; pending/unverified are recorded states, not
passes). For v0.5.3 the 15-asset set is correct either way, but the
verifier the release will be judged by must be proven working before
the tag, not debugged after it.

## 6. Store publishing expectations

**Current claim, verified against the workflow (not just the doc):**
`STORE_PUBLISH_ENABLED=true` is provisioned (set 2026-12-04) and the
`store-publish` environment holds the four Partner Center secrets, per
`docs/SIGNING.md` §"Automatic Store publishing". Re-verify live before
tagging:

```bash
gh variable list -R Ebbwater/ebbtop        # STORE_PUBLISH_ENABLED=true
gh api repos/Ebbwater/ebbtop/environments/store-publish/secrets \
    --jq '.secrets[] | .name + " updated=" + .updated_at'
```

**Trigger discrepancy to be aware of:** `SIGNING.md`'s provenance and
trigger paragraphs still describe `store-publish.yml` as triggered by
**windows-build** completion and downloading the MSIX by windows-run
id. The workflow as merged does **not** do that:
`.github/workflows/store-publish.yml` triggers on **`workflow_run`
completion of the `release` workflow** (`workflows: ["release"]`),
requires that run's conclusion `success`, and consumes its receipt
artifact (`docs/RELEASE.md`'s diagram is the accurate one). Follow the
workflow/`RELEASE.md` on tag day; correcting the stale `SIGNING.md`
paragraphs is a doc follow-up, not a tag-day blocker.

Expectations for the tag day:

- `store-publish` starts automatically **only after the whole
  `release` run succeeds** — i.e. after the §4 re-run publishes. If
  `publish` is still red (e.g. sig absent), no Store submission
  happens; a manual dispatch also refuses a non-success release run.
  `windows-build` succeeding alone submits nothing.
- The job re-verifies the receipt (repo, tag, commit, every asset
  publicly verified), stages exactly one MSIX via
  `store_publish.py --stage-to` pinned to the receipt digest, and
  submits once under the durable ledger (`store_guard.py` intent
  ref). No retry, no second submission.
- "Success" = submission accepted into certification
  (`CommitStarted` … `Published` states), not "live in the catalog"
  (certification can take up to three business days). A catalog still
  serving 0.5.2 (`PENDING_CERTIFICATION`, exit 5) is now recorded with
  a warning, not a red run (`3b6ccff`); `FAILED` (exit 6) still fails.
- Manual fallback only if the chained run does not appear: dispatch
  `store-publish.yml` with `run_id=<successful release run id>`,
  `tag=v0.5.3`. `dry_run` defaults to `true` — that is diagnose-only
  (prints WOULD_SUBMIT/STOP, mutates nothing, still exits non-zero on
  a refusal); set it false only for a real submission attempt.
- A Store failure cannot fail or unwind the GitHub release; it is a
  red `store-publish` run only.

## 7. Post-release

1. **Live-agent `--update` pilot on l-server first** (single host,
   then the fleet). Preferred: the installer copy from the tag
   checkout (the signature anchors on a trusted copy — the
   `curl | bash` one-liner remains TOFU, per `docs/SIGNING.md`):

   ```bash
   bash deploy/bootstrap/ebbtop-install.sh --update --version v0.5.3
   # equivalent pinned form the client notice offers:
   # curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update --version v0.5.3
   ```

   Require the final line `result=installed version=0.5.3` (a failure
   restores the previous binary/unit and ends `result=restored …` —
   read it, do not assume). Then confirm in the journal/log: the
   `ebbtop-agent: state directory:` startup line, the NVML probe line
   (`ebbtop gpu probe …`), and the client reconnecting to l-server
   showing version 0.5.3 with its GPU(s). Only then roll the pinned
   update to the remaining hosts.
2. **Store/catalog:** dispatch `release-verify` (already in §5) or
   wait for the daily run; `PENDING_CERTIFICATION` until Microsoft
   finishes is expected — record `LIVE` only when the catalog serves
   `Ebbwater.EbbTop_0.5.3.0_x64__46f4w9xy8kqdr`. Update
   `docs/store-listing.md`'s status line once read back.
3. **Cockpit sequencing reminder:** the agent-side `?token=` query
   fallback stays in 0.5.3 for one release. Its removal is scheduled
   for the **next** release and must sequence **after** the
   cockpit-360 `ebbtop-core` pin bump (bumped on the cockpit feature
   branch in round 2; its merge is tracked separately). Do not remove
   the fallback in a 0.5.3 hotfix, and re-check the cockpit pin state
   at removal time rather than assuming this note is still current.
4. **Bookkeeping:** record the tag commit, release run id, sig commit
   on `main`, readback receipt path, Store submission status and the
   l-server pilot result in the tracker
   (`docs/known-gaps-closure-plan.md` log) and `plan.md` evidence
   rows, per the pattern already used there.
