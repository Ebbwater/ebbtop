# EbbTop releases

One owner action, creating and pushing a `vX.Y.Z` tag, releases EbbTop. The
tag is the approval; nothing after it needs a human, and nothing before it can
publish.

## Before you tag

The tag must point at a commit that is already on `main`, and `main` must
already contain the release workflows. `store-publish.yml` is started by a
`workflow_run` event, and GitHub loads a `workflow_run` workflow from the
default branch, not from the tag. A tag pushed while `main` still carries an
older `store-publish.yml` would run that older publisher, which has no receipt
gate and no ledger. So: merge to `main` first, then tag that merge commit, and
confirm `git ls-remote origin refs/heads/main` equals the commit you tag.

Tags of the form `vX.Y.Z-suffix` (for example `v0.5.0-rc1`) also match the tag
filter. `bind` refuses them, so the run fails closed; do not use them.

## What a tag starts

```
owner: git tag v0.5.0 && git push origin v0.5.0
  |
  +-- windows-build   (tag push)    -> Windows ZIP + MSIX + WACK report
  +-- macos-agent     (tag push)    -> Apple Silicon agent archive
  +-- macos-gui       (tag push)    -> EbbTop.app.zip
  +-- release         (tag push)    -> the one workflow that publishes
        bind       tag -> commit -> Cargo.toml version, all three equal
        assemble   hosted bytes + Linux floor build in the pinned image,
                   then required_assets.py proves the set and every hash
        publish    draft -> upload -> read every asset back -> verify ->
                   publish -> verify the PUBLIC downloads -> receipt
  |
  +-- store-publish   (release completed) -> one guarded Store submission
  +-- release-verify  (dispatch/daily)    -> read-only catalog + asset receipts
```

## Why it is ordered this way

**The tag binds to a commit and a version before anything is written.** A moved
or reused tag is refused at `bind`, so no platform build, no draft and no Store
submission can ever be attributed to the wrong commit.

**The platform builds are resolved, not guessed.** `deploy/release/run_resolver.py`
finds the runs the tag push started: same repository, same workflow, event
`push`, ref `refs/tags/<tag>`, head commit equal to the tag's. A branch push, a
manual dispatch, another repository, an expired artifact set, or a newer failed
attempt after an older success are each a named refusal.

**Publication is draft-first.** The asset set is uploaded to a DRAFT release and
every byte is read back through the authenticated asset endpoint and compared
with the local manifest before the draft is flipped to published. A draft is
invisible, so a crash between upload and publish leaves nothing public.

**The published set is defined in code.** `deploy/release/required_assets.py`
owns the list of names a release publishes (the twelve SHA256SUMS entries plus
`SHA256SUMS` and `BUILD`). Reports, `wack-report.xml`, `BUILD.msix`,
`VERSIONINFO.txt`, the MSIX sidecar, stay run artifacts and are refused in the
release directory. The two sidecars `assemble.sh` stages while it validates the
archives it received, `EbbTop.app.zip.sha256` and
`ebbtop-agent-macos-arm64.tar.gz.sha256`, are run artifacts under their exact
names: they are admitted, must not appear in `SHA256SUMS`, and are never
uploaded. The admission list is names, not a `*.sha256` pattern, so an
undeclared file is still refused. `rehearse.py`'s `assemble-real-output` case
runs the real assembler and checks the directory it actually produced.

**A rerun is safe in both directions.** A rerun of an already-published release
whose assets all match is an idempotent no-op with zero writes. A rerun whose
bytes differ refuses and leaves the release untouched. There is no `--clobber`,
no delete, and no overwrite path anywhere in the release scripts.

**The Store submission happens once.** `deploy/release/store_guard.py` records a
durable, exclusive intent in an immutable git ref
(`refs/ebbtop-store/intent/<tag>`) BEFORE the first mutation. Creating that ref
is atomic on the server: one writer wins and every other writer gets 422, so a
second invoker cannot mutate. A run that dies after Microsoft accepted the
commit but before the result was recorded is reconciled, never retried:

| State found | Decision |
|---|---|
| no intent, nothing submitted | submit once |
| no intent, a submission exists | STOP for a human |
| intent, product-level ACCEPTED, no result | stop and reconcile the exact submission |
| intent, nothing submitted, no result | STOP for a human |
| intent, product-level FAILED, no result | stop and reconcile the exact submission |
| recorded result ACCEPTED/Published | no-op |
| recorded result FAILED | STOP: terminal |
| intent bound to another commit | STOP: foreign state |

**The Store states stay apart.** A Store release is `PENDING_CERTIFICATION`
(certification is Microsoft's to finish, up to three business days), `LIVE` (the
public catalog serves this exact version), `FAILED`, or `UNVERIFIED_CATALOG`
(the catalog could not be read, an outage is not a pass). `release-verify.yml`
reports those four separately.

## The Linux floor

The released agent must run on old systems: Debian 11+, Ubuntu 20.04+, Fedora
32+. The published floor is glibc 2.31, so the binary is built inside

    docker.io/library/rust:1-slim-bullseye@sha256:edaba24b1c1f5e231b76d65619b76610bf531f1aced9b31a7552b8f855f193dd

pinned **by digest**, because a tag can move and the point is a C library that
cannot. `release.yml` runs the assembly job inside that container; there is no
nested podman anywhere in the release path.

`deploy/linux/package-agent.sh --check-floor-image` is the guard: it proves the
Debian release AND the glibc from the running system before any build. A host
that merely sets an environment variable is refused, and so is a bullseye tag
that has moved to a newer libc. Locally, without the container, use
`deploy/linux/build-agent-glibc-floor.sh` (rootless podman).

The floor is measured, not assumed: the assembly job records the measured
`GLIBC_*` symbol version in the run outputs and the release summary.

## Rehearsing without publishing

    python3 deploy/release/rehearse.py

Runs every invariant against the real entry points with recording fakes for
`gh`, `curl` and the Store CLI. The fakes apply each call's effect to a small
filesystem model, refuse to contact a real host, and log every call, so a case
can assert both what happened and what must NOT have happened (`--clobber`,
`DELETE`, a second mutation). It reports `CASES n PASS n FAIL 0 REAL_NETWORK 0`.

    python3 deploy/release/rehearse.py --case floor-image-guard
    python3 deploy/release/rehearse.py --against <rev>   # negative control

`--against` runs the same cases against another tree. It must FAIL there: that
is the proof the new guards, not the harness, are what make the paths pass.

### Local fixture setup

The rehearsal is stdlib-only, but the structural suite imports **PyYAML** to read
the workflows it tests, so a bare interpreter fails to import it:

    python3 -m pip install 'PyYAML==6.0.3'
    python3 -m unittest deploy.release.test_release_workflow \
                          deploy.windows.msix.test_store_publish
    python3 deploy/release/rehearse.py

`store-publish.yml` installs the same pinned version before it runs the two
suites, so the Windows self-test job never depends on the runner image's luck.

### The Store package is staged, never submitted from the release directory

`assemble.sh` writes the Windows `BUILD` and the MSIX's `BUILD.msix` into the
same `dist/release` directory. That is a release set, not a Store package set:
`store_publish.py` would find two `.msix` files (`BUILD.msix` matches `*.msix`)
and read the Windows marker. `store_publish.py --stage-to <dir>` is the adapter
between them: it selects the single real package, requires `BUILD.msix` to name
this tag, the commit and a matching digest, copies exactly the package, its
`.sha256` sidecar and `BUILD.msix` as `BUILD` into a fresh private directory,
and then runs the **real** preflight on those bytes. `store-publish.yml` runs it
as a mandatory step and hands the staged directory to the guard, so no durable
intent can exist for a package that never passed preflight. `--msix-sha256` pins
the staged package to the digest the release receipt names.

## Read-only verification of a published release

    bash deploy/release/readback.sh --tag v0.4.4
    bash deploy/release/verify-catalog.sh --product 9PJJXH1SBQ23 --version 0.4.4

`readback.sh` fetches every published asset from its public URL, checks the set
against `required_assets.py`, verifies every digest against `SHA256SUMS`, and
requires every URL to answer 200. `verify-catalog.sh` reads Microsoft's public
display catalog and exits 0 `LIVE`, 5 `PENDING_CERTIFICATION`, 6 `FAILED`, or 4
`UNVERIFIED_CATALOG`. Both are unauthenticated reads; neither writes anything.

## Repository settings this design assumes

These are owner actions, applied outside any workflow:

- An immutable `v*.*.*` tag ruleset (block update and delete). Without it, a
  moved tag is caught by `bind` and refuses, but only after the push accepted.
- `contents: write` allowed for workflow tokens, since `release.yml`'s publish
  job needs it and `store-publish.yml`'s job writes the durable ledger refs
  (`refs/ebbtop-store/intent/<tag>`, `refs/ebbtop-store/result/<tag>`) that
  decide the one submission. Both are scoped to their job, never the workflow.
- `actions: read` for the assemble job (it resolves the tag's hosted runs and
  downloads their artifacts) and for the Store job (it reads the triggering
  run's receipt). The workflow default stays read-only.
- The `release` and `store-publish` environments.
- The repository variable `STORE_PUBLISH_ENABLED=true` to opt into Store
  publishing.

## What a release does not do

It does not open issues, deploy the website, rewrite history, move a tag, or
touch the prep branch. Website deployment and release sanitization are separate
lanes.
