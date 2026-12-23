# EbbTop 0.5.4 signed-release runbook (tag day)

Exact sequence for cutting **v0.5.4** — the release that removes the agent's
one-release `?token=` acceptance arm and ships the post-0.5.3 work. One owner
action (the tag push) starts everything; there is exactly one human step after
it (signing `SHA256SUMS` offline and committing the `.sig` to `main`), because
the signing key never enters CI. Background: `docs/RELEASE.md` (release
machinery), `docs/SIGNING.md` (signing posture),
`docs/release-notes-0.5.4.md` (what ships and its compatibility section), and
`docs/RELEASE-0.5.3-RUNBOOK.md` for the machinery's detailed rationale.

> Prepared 2026-12-23 as prep only. Nothing in the prep commit tags, pushes,
> or signs a release artifact. Tag-day steps are for the owner/coordinator
> after this prep merges.

## 0. Blockers to clear before tagging (check each)

1. **Version bump done in prep.** Workspace `Cargo.toml` = `0.5.4`, the three
   `ebbtop-*` packages in `Cargo.lock` = `0.5.4`, and
   `deploy/windows/msix/AppxManifest.xml` `Version="0.5.4.0"`. `release.yml`'s
   `bind` job refuses unless `v<workspace version>` equals the tag.
2. **Compatibility gate green.** The agent's query arm is removed, the client
   fallback stays (expiry in the notes: no earlier than v0.5.5), and
   `cargo test --locked -p ebbtop-core --test cross_version_compat` plus
   `python3 deploy/release/test_compat_gate.py` pass.
   `docs/release-notes-0.5.4.md` carries the required compatibility section
   (minimum peer versions, rollout order, fallback expiry).
3. **Store listing pack renewed.** `docs/store-listing.md` What's-new blocks
   are for 0.5.4 in all three locales (measured en-US 787, zh-CN 264,
   zh-TW 269 characters, each ≤1500) and the status line records the catalog
   serving 0.5.3. `store-publish.yml` patches the draft ReleaseNotes from those
   measured blocks.
4. **Pre-tag fleet check (gate).** Confirm no pre-0.5.3 desktop client remains
   against a host being upgraded to a 0.5.4 agent: a pre-0.5.3 client is
   query-only and will be refused with an upgrade-then-Policy-close it still
   misreads as a wrong token. In particular confirm kyler-desktop's client
   version is 0.5.3 or later.
5. **Nightly Dev green.** The flaky probe fixture (`fake_agent` not draining
   the probe's request frame before close) is fixed in this prep; dispatch
   `dev-build` after merge and confirm it publishes before tagging.

## 1. Final `main` state checks (tag must point at `main`)

Merge the prep branch to `main` first — `store-publish.yml` is a `workflow_run`
workflow loaded from the default branch, so the tag commit must be what `main`
already carries.

```bash
git checkout main && git pull --ff-only
git status --porcelain            # must be empty
git ls-remote origin refs/heads/main   # must equal the commit you will tag
TAG_COMMIT="$(git rev-parse HEAD)"
sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1   # must print 0.5.4
```

Canonical gate (same commands as `.github/workflows/ci.yml`, plus release
harnesses):

```bash
cargo test --locked -p ebbtop-core -p ebbtop-agent -p ebbtop-gui
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --check
cargo build --release --locked -p ebbtop-agent

python3 -m unittest deploy.release.test_release_workflow \
                    deploy.windows.msix.test_store_publish
python3 deploy/release/test_compat_gate.py
cargo test --locked -p ebbtop-core --test cross_version_compat
python3 deploy/release/rehearse.py        # expect: CASES 50 PASS 50 FAIL 0 REAL_NETWORK 0
bash deploy/linux/test-install-latest.sh
bash deploy/bootstrap/test-install-portable.sh
bash deploy/linux/test-prebuilt-install.sh
```

Known l-server-only pre-existing failure, not a regression:
`a_broadcast_probe_reaches_an_all_interfaces_socket` (this host cannot route
limited broadcast; macOS CI skips it). Any other failure stops the release.

## 2. Tag and push (the one owner action)

```bash
git tag v0.5.4 "$TAG_COMMIT"
git push origin v0.5.4
```

This single push starts, on the same tag commit:

| Workflow | Trigger | Produces |
|---|---|---|
| `windows-build.yml` | `v*` tag push | Windows ZIP, MSIX, WACK report |
| `macos-agent.yml` | `v*` tag push | `ebbtop-agent-macos-arm64.tar.gz` |
| `macos-gui.yml` | `v*` tag push | `EbbTop.app.zip` |
| `release.yml` | `v*.*.*` tag push | bind → assemble → publish (below) |

Do not use a `v0.5.4-suffix` tag: it matches the filter and `bind` refuses it.

## 3. Assemble (CI), then sign offline (the one human step)

Wait for the `release` workflow's `assemble` job, then with the offline key
(held on k-server since 2026-12-16; l-server holds only the `.pub`) download
the assembled set and sign **that** `SHA256SUMS` (never a locally re-assembled
one):

```bash
RUN_ID=<release workflow run id for the v0.5.4 tag push>
gh run download "$RUN_ID" -R Ebbwater/ebbtop \
    -n ebbtop-release-v0.5.4 -D /tmp/ebbtop-v054-assemble
SUMS_DIR="$(dirname "$(find /tmp/ebbtop-v054-assemble -name SHA256SUMS -path '*/release/*' | head -n 1)")"
MANIFEST="$(find /tmp/ebbtop-v054-assemble -name release-manifest.json | head -n 1)"

python3 deploy/release/required_assets.py check --allow-missing-sig \
    --dir "$SUMS_DIR" --version 0.5.4 --commit "$TAG_COMMIT" --tag v0.5.4 \
    --json-out /tmp/ebbtop-v054-local-manifest.json
test "$(sha256sum "$SUMS_DIR/SHA256SUMS" | cut -d' ' -f1)" \
  = "$(jq -r .sha256sums_sha256 "$MANIFEST")" && echo "sums match the assemble manifest"

sed -n "s/^RELEASE_SIGNERS='\\(.*\\)'$/\\1/p" \
    deploy/bootstrap/ebbtop-install.sh > /tmp/ebbtop-v054-allowed_signers

bash deploy/release/sign-sums.sh \
    --key ~/.ssh/ebbtop-release-signing \
    --pubkey /tmp/ebbtop-v054-allowed_signers \
    "$SUMS_DIR/SHA256SUMS"

ssh-keygen -Y verify -n ebbtop-release@ebbwater.github.io \
    -I ebbtop-release@ebbwater.github.io \
    -f /tmp/ebbtop-v054-allowed_signers \
    -s "$SUMS_DIR/SHA256SUMS.sig" < "$SUMS_DIR/SHA256SUMS"
ssh-keygen -l -f ~/.ssh/ebbtop-release-signing.pub
#   expect fingerprint SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0
```

Commit **only** the signature to `main` (the publish job fetches it from
`main` by `?ref=main`; the tag does not move):

```bash
mkdir -p deploy/release/signatures
cp "$SUMS_DIR/SHA256SUMS.sig" deploy/release/signatures/v0.5.4.sig
git add deploy/release/signatures/v0.5.4.sig
git status --porcelain   # must show ONLY deploy/release/signatures/v0.5.4.sig
git commit -m "release: sign v0.5.4 SHA256SUMS (offline maintainer signature)"
git push origin main
```

## 4. Publish job and re-run

Expected first pass: `bind` ✓, `assemble` ✓, `publish` ✗ at
"Merge SHA256SUMS.sig" (fail-closed by design, before any draft is created).
After the §3 push to `main`:

```bash
gh run rerun "$RUN_ID" --failed -R Ebbwater/ebbtop
```

`publish` merges `deploy/release/signatures/v0.5.4.sig` from `main`, re-runs
`required_assets.py check` without `--allow-missing-sig` (15 published assets,
signature included), publishes draft-first, verifies public downloads, and
writes the receipt artifact `ebbtop-release-receipt-v0.5.4`. The release body
is the ownership marker only; `docs/release-notes-0.5.4.md` ships in the repo.

## 5. Readback verify

After publish:

```bash
bash deploy/release/readback.sh --tag v0.5.4 --repo Ebbwater/ebbtop \
    --out /tmp/ebbtop-v054-readback.json
# expect: exactly 15 published assets, every sha256 matched, every URL 200,
# including SHA256SUMS.sig. Exit 4 (UNVERIFIED) is NOT a pass.
gh workflow run release-verify.yml -R Ebbwater/ebbtop \
    -f tag=v0.5.4 -f version=0.5.4
```

`release-verify` must be VERIFIED for the GitHub assets and record the catalog
state as one of `LIVE` / `PENDING_CERTIFICATION` / `UNVERIFIED_CATALOG` (only
`FAILED` fails that workflow; pending/unverified are recorded states, not
passes).

## 6. Store publishing expectations

`store-publish.yml` chains automatically **only after the whole `release` run
succeeds** (including the `publish` re-run). It re-verifies the receipt
(repository, tag, commit, every asset publicly verified), stages exactly one
MSIX pinned to the receipt digest, and submits once under the durable ledger
(`refs/ebbtop-store/{intent,result}/v0.5.4`). No retry, no second submission.

Success means the submission was accepted and committed into certification
(`CommitStarted` … `Published` states), not live in the catalog (certification
can take up to three business days). Re-verify the opt-in before tagging:

```bash
gh variable list -R Ebbwater/ebbtop        # STORE_PUBLISH_ENABLED=true
gh api repos/Ebbwater/ebbtop/environments/store-publish/secrets \
    --jq '.secrets[] | .name + " updated=" + .updated_at'
```

## 7. Post-release pilot (l-server)

```bash
curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh \
  | bash -s -- --update --version v0.5.4
```

Require the final stdout line `result=installed version=0.5.4`. Then prove the
carrier removal directly against the upgraded loopback agent:

1. A header-carrier probe succeeds: `ebbtop-agent --probe 127.0.0.1:45976
   --token-file <token>` reports `probe: ok ...`.
2. A loopback `?token=`-only WebSocket probe (no `Authorization` header) gets
   the upgrade-then-Policy-close (code 1008, reason `token refused`), and the
   agent journal shows the query-only refusal carrier kind without token
   material.

Record both lines and the readback/Store status in the tracker round-7 update
and `plan.md` evidence rows.
