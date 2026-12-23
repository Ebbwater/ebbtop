# EbbTop Code Signing Policy

This document states how EbbTop artifacts are signed today, how a signed
artifact traces back to its source, and what is unsigned. It describes the
current posture, not a plan.

## The short version

- **GitHub downloads are unsigned** (no Authenticode/App Store-style code
  signature). The Windows executables, the Windows ZIP and the Linux agent
  archive on [Releases](https://github.com/Ebbwater/ebbtop/releases) carry
  no Authenticode signature. Integrity comes from the published
  `SHA256SUMS` over HTTPS (and the archive's own internal manifest).
- **Publisher authenticity for the agent installer is being closed with an
  offline maintainer signature (Gap 5).** From the first signed tag, the
  release `SHA256SUMS` carries a detached Ed25519 signature
  (`SHA256SUMS.sig`, OpenSSH `ssh-keygen -Y sign`) made with an offline
  maintainer key that never enters CI. `ebbtop-install.sh` verifies it with
  the pinned public key and refuses unless the signed digest agrees with
  the GitHub API digest — fail-closed. **Key ceremony done 2026-12-13:**
  the pinned public key and fingerprint below are live in
  `ebbtop-install.sh`, and `MIN_SIGNED_TAG=v0.5.3` (v0.5.2 and earlier take
  the warned legacy path); see "Offline release signing".
- **The Microsoft Store channel is signed by Microsoft.** The Store takes the
  MSIX we submit and re-signs it with a Microsoft certificate during
  publishing. The signer shown to users is Microsoft; the publisher shown on
  the listing is Ebbwater.
- **No code signing certificate is currently purchased.** There is no OV or EV
  certificate, no cloud HSM subscription, and no pending application.

## Why the GitHub downloads are unsigned

EbbTop applied to the [SignPath Foundation](https://signpath.org) open source
signing program. SignPath declined the application: at the time of review the
project did not have the download reputation their criteria require. That
route is closed, and no certificate authority product has been purchased
instead.

The practical consequence, stated plainly: a browser download of `ebbtop.exe`
may show a SmartScreen warning, and Defender's ML heuristics may quarantine it
until reputation accumulates. Verify the download against `SHA256SUMS`; if it
is a false positive, excluding it is the machine owner's decision. If this
posture ever changes, this document changes in the same commit as the build
change.

The Store channel avoids the problem: Microsoft signs the MSIX, so a Store
install carries a trusted signature.

## Offline release signing

The threat this closes: a compromised GitHub release entry (assets and the
API-reported digest replaced together) passes every hash check, because
hashes alone prove integrity, not who published them. The fix is one
detached Ed25519 signature over the release-level `SHA256SUMS` — the file
that already names all twelve user-facing assets — verified by the
bootstrap installer against a public key pinned in the installer itself.

- **Key:** a single offline maintainer Ed25519 key, private half stored
  outside the repo at `~/.ssh/ebbtop-release-signing` on k-server (mode
  600; l-server holds only the public `.pub`), never in CI/GitHub secrets.
  It was generated passphrase-less in the unattended 2026-12-13 ceremony;
  the owner added a passphrase and moved the private half to k-server on
  2026-12-16 — the public key and pin are unaffected. Signing command, run
  locally and nowhere else: `deploy/release/sign-sums.sh` (see its `--help`
  for the full ceremony).
- **Namespace / identity:** `ebbtop-release@ebbwater.github.io` (both the
  SSH signature namespace and the allowed-signers identity), so signatures
  for this purpose cannot be confused with git/ssh signing uses.
- **Pinned public key fingerprint:** `SHA256:EEK4FQCelLSsaCt84P0Cbm1nRUf6Q+8Bh119jR86z/0`
  (Ed25519, generated 2026-12-13; the same commit pinned `RELEASE_SIGNERS`
  and set `MIN_SIGNED_TAG=v0.5.3` — the first signed tag — in
  `deploy/bootstrap/ebbtop-install.sh`). Releases before v0.5.3 predate
  signing and take the warned legacy path in the installer.
- **Per release:** after assembly validates (`assemble.sh` +
  `required_assets.py check`), the maintainer downloads the assembled set
  and runs `sign-sums.sh --key <offline-key> --pubkey <pinned-line-file>
  SHA256SUMS` (it self-verifies against the pinned key), then commits
  only `SHA256SUMS.sig` to `deploy/release/signatures/<tag>.sig` on
  `main`. The publish job merges it before its contract check and fails
  closed if absent — the one human step after the tag (see
  `.github/workflows/release.yml`).
- **Manual verification** (no EbbTop tooling, stock OpenSSH ≥ 8.0):

  ```bash
  printf '%s\n' '<the pinned RELEASE_SIGNERS line from ebbtop-install.sh>' > allowed_signers
  ssh-keygen -Y verify -n ebbtop-release@ebbwater.github.io \
      -I ebbtop-release@ebbwater.github.io \
      -f allowed_signers -s SHA256SUMS.sig < SHA256SUMS
  # exit 0 / silence = good signature by the pinned key; then:
  sha256sum -c SHA256SUMS   # or: shasum -a 256 -c SHA256SUMS  (macOS)
  ```

- **Rotation / revocation drill:** generate a successor key, publish its
  fingerprint here, and ship an installer pinning only the successor
  (allowed-signers `valid-after`/`valid-before` windows bound each key's
  use). Old installer copies keep trusting the old key for old releases —
  that is unrevocable by construction; the mitigation is fetching a
  current installer. Key loss and key compromise follow the same
  successor procedure; treat releases signed by a compromised key as
  untrusted.
- **Trust-on-first-use caveat:** `curl …/ebbtop-install.sh | bash` executes
  the installer before it can verify anything, so the one-liner remains
  TOFU over HTTPS to github.com. The signature check anchors on a trusted
  installer copy (repo checkout at the tag, or a previously verified
  download); fetch one before relying on it against a compromised
  release.

## The Microsoft Store channel

- Package: MSIX for a packaged Win32 desktop app (`ebbtop.exe`, x64), built by
  `.github/workflows/windows-build.yml` (`store-package` job) from the tagged
  release commit with the `store` cargo feature enabled, so the app carries no
  self-updater.
- Identity, issued by Partner Center when the app name was reserved:

  | Field | Value |
  |---|---|
  | Package/Identity Name | `Ebbwater.EbbTop` |
  | Publisher | `CN=32700780-5AAE-4D15-A591-B49543B86C16` |
  | Package Family Name | `Ebbwater.EbbTop_46f4w9xy8kqdr` |
  | Store ID | `9PJJXH1SBQ23` |

  Source of truth: `deploy/windows/msix/AppxManifest.xml`.
- The package we produce is **unsigned**. The Store re-signs it; a self-signed
  package would be rejected at upload, so the workflow has no signing step.
- The `wack-gate` job does sign a copy locally, with a throwaway self-signed
  certificate whose subject is the Publisher DN above, only to side-load the
  package on a disposable runner and run Microsoft's Windows App Certification
  Kit. That certificate is created and discarded inside one job; it never
  signs a release artifact and is never published.
  - SignTool is located by `deploy/windows/msix/resolve-signtool.ps1`, not by a
    fixed path. The SDK installs it under a version-stamped directory,
    `%ProgramFiles(x86)%\Windows Kits\10\bin\<sdk version>\x64\signtool.exe`,
    and the unversioned `bin\x64` alias is not guaranteed: the
    `windows-2025-vs2026` image `20261116.315` publishes exactly one installed
    SDK (`10.0.26100.0`) and carries no `bin\x64\signtool.exe`, which is where
    a hardcoded path failed before the gate could install anything. The
    resolver walks the version directories newest-first by numeric version,
    accepts only a readable PE image whose COFF machine field is AMD64
    (`0x8664`), falls back to `bin\x64` last, and throws — naming every path it
    examined — rather than returning an empty path.
  - `deploy/windows/msix/test-resolve-signtool.ps1` is the fixture proof for
    that resolver and for the workflow's sign-step shape. It runs on any host
    with PowerShell; the real SDK resolution, the signing call, the install and
    the WACK report remain hosted checks.
  - The signing certificate is selected by **thumbprint** (`/sha1`), not by
    subject name. SignTool documents `/n` as a substring of the subject, and the
    Win32 find behind it renders the subject as `CERT_SIMPLE_NAME_STR`, which
    discards the attribute OIDs — so the rendered subject of this certificate is
    the bare GUID `32700780-5AAE-4D15-A591-B49543B86C16`, and
    `/n CN=32700780-...` matched nothing ("No certificates were found that met
    all the given criteria"). `deploy/windows/msix/wack-cert.ps1` re-reads the
    created certificate from `Cert:\CurrentUser\My`, refuses it unless it has a
    private key, the Code Signing EKU, a current validity window, a Key Usage
    extension permitting DigitalSignature, and a subject equal to the manifest
    Publisher exactly, and returns its thumbprint for `/sha1`.
    `test-wack-cert.ps1` is the fixture proof; the store lookup and the signing
    call remain hosted checks.

What the Microsoft signature means: the bytes match the package we submitted
and Microsoft vouches they have not been altered since. It is not an audit of
the source.

### Certification result for 0.3.0

The `wack-gate` job ran on the release tag `v0.3.0`
(`b8d8127ac8ccbee9409c6b5ebad73b1513cb5df2`) in hosted run `45772887492`, and
the report it produced is the evidence for this submission:

- `OVERALL_RESULT="PASS"`, 24 tests, 23 PASS, 1 FAIL.
- The single FAIL is `Blocked executables` (`OPTIONAL="TRUE"`). Its messages are
  `CreateProcessW` and the strings `csi`, `cmd.exe`, `\cmd.exe` and `reg`. Read
  in the packaged bytes, all five are incidental:
  - `CreateProcessW` is in the import directory because the app spawns one
    program: `explorer /select,<path>` for "Open logs" (`store.rs`). It launches
    no shell and runs no user-supplied command line.
  - `cmd.exe /e:ON /v:OFF /d /c "` is Rust's standard library support for
    `Command` on Windows, linked whether or not a `.bat` is ever run.
  - `csi` and `reg` are substrings, not identifiers. `csi` occurs inside the
    bundled ICU data (`NFKC_Simple_Casefold`, `nfkcscf`); of 1,306 `reg` hits in
    the image, 885 are the embedded crate path `/home/runner/.cargo/registry/...`
    and the rest are `regex`/`registry`/`register` substrings. A WACK string
    match is a substring scan, which is why it reports them.
  A FAIL on an optional test is a finding, not a blocker, which is why the run
  is green.
- The published package is `EbbTop-0.3.0-x64.msix`, sha256
  `2b7af43fc8150c4b4e6eededf951e1c06baab94253b3f2283aead96010f3caaa`, 87 parts,
  85 block-map files, version `0.3.0.0`, languages `en-US,zh-CN,zh-TW`, unsigned.
  **That digest is the one to compare against the file uploaded to Partner
  Center**, and the release API reports it as `assets[].digest`.
- The same commit built twice (dispatch run `45316184029` and the tag run) gives
  two exe digests that differ in exactly three bytes: the PE COFF
  `TimeDateStamp` at file offset 129. The tag run is the published one, because
  it is the run the release, its artifact names and its digests all point at.
  This is the documented Windows cross-build non-reproducibility, not source
  drift: the MSIX member set is identical and every other member's digest is
  identical.

What the Microsoft signature means: the bytes match the package we submitted
and Microsoft vouches they have not been altered since. It is not an audit of
the source.

### Certification result for 0.3.1

The `wack-gate` job ran on the release tag `v0.3.1`
(`6093214060aaa8a0da84c8db134e80535690169b`) in hosted run `45924465424`, and
the report it produced is the evidence for this submission:

- `OVERALL_RESULT="PASS"`, 24 tests, 23 PASS, 1 FAIL.
- The single FAIL is again `Blocked executables` (`OPTIONAL="TRUE"`), with the
  same message class as 0.3.0: `CreateProcessW` (the `explorer /select` logs
  open), `cmd.exe` (Rust std's `Command` support), and the substring matches
  `cSI`/`ReG`. The 0.3.0 analysis above applies unchanged; the desktop
  application binary is the same feature set rebuilt at this version.
- The published package is `EbbTop-0.3.1-x64.msix`, sha256
  `1daa719101591d71ba750967c5865b6a2197ffd8daba6c0a87e93ee2e09769d6`, version
  `0.3.1.0`, unsigned. **That digest is the one to compare against the file
  uploaded to Partner Center**, and the release API reports it as
  `assets[].digest`.

What the Microsoft signature means: the bytes match the package we submitted
and Microsoft vouches they have not been altered since. It is not an audit of
the source.

### Certification result for 0.3.2

The `wack-gate` job ran on the release tag `v0.3.2`
(`34be4fedbbf00bf95097f10683f3c28db08a0893`) in hosted run `46130006213`, and
the report it produced is the evidence for this submission:

- `OVERALL_RESULT="PASS"`, 24 tests, 23 PASS, 1 FAIL.
- The single FAIL is again `Blocked executables` (`OPTIONAL="TRUE"`), with the
  same message class as 0.3.0 and 0.3.1 (`CreateProcessW`, `cmd.exe`, and the
  substring matches). The analysis above applies unchanged.
- The published package is `EbbTop-0.3.2-x64.msix`, sha256
  `3b5277639738c48c0c3fb41bcde0e861d64ed5d5e3409189f0651fc350f0396c`, version
  `0.3.2.0`, unsigned. **That digest is the one to compare against the file
  uploaded to Partner Center**, and the release API reports it as
  `assets[].digest`.

### Store publication for 0.3.2

Microsoft accepted `EbbTop-0.3.2-x64.msix` and published it. These values come
from the published product data, not from the submission notes:

- Listing: <https://apps.microsoft.com/detail/9PJJXH1SBQ23>, title `EbbTop -
  Free download and install on Windows | Microsoft Store`, price Free.
- Store ID `9PJJXH1SBQ23`, product family `Apps`, allowed platform
  `Windows.Desktop`, architecture x64, languages `en-us`, `zh-cn`, `zh-tw`,
  each with its own localized description.
- Installed identity: `Ebbwater.EbbTop_0.3.2.0_x64__46f4w9xy8kqdr`, package
  family `Ebbwater.EbbTop_46f4w9xy8kqdr`, minimum OS `10.0.17763.0`
  (Windows 10 version 1809).
- Published `2026-11-30T02:56:14Z`, which is 29 November 2026, 18:56 PST.
- Uploaded bytes: sha256
  `3b5277639738c48c0c3fb41bcde0e861d64ed5d5e3409189f0651fc350f0396c`,
  18,515,251 bytes, the same asset as release `v0.3.2`. The Store re-signs at
  publish, so the installed files carry the Microsoft signature and are not
  byte-identical to that upload. Compare a Store install with
  `Get-AppxPackage -Name Ebbwater.EbbTop | Select-Object SignatureKind`, which
  reads `Store`.

Read the published identity back from the Store's own product data rather than
trusting this document:

```bash
curl -s 'https://displaycatalog.mp.microsoft.com/v7.0/products/9PJJXH1SBQ23?market=US&languages=en-us&fieldsTemplate=Details' \
  | python3 -c "import json,sys; p=json.load(sys.stdin)['Product']; print(p['DisplaySkuAvailabilities'][0]['Sku']['Properties']['Packages'][0]['PackageFullName'])"
```

That prints the installed identity of whichever package is live (it printed
`Ebbwater.EbbTop_0.3.2.0_x64__46f4w9xy8kqdr` while 0.3.2 was live), and a
later submission moves it.

The public catalog readback on 2026-12-10 serves `0.4.4.0`
(`Ebbwater.EbbTop_0.4.4.0_x64__46f4w9xy8kqdr`); `0.5.0` is the next
submission, and the Store keeps serving 0.4.4 until that submission passes
certification. The copy for that submission is
[store-listing.md](store-listing.md).

### Certification result for 0.4.0

The `wack-gate` job ran on the release tag `v0.4.0`
(`cdd18c5`) in hosted run `47126249445`, and the report it produced is the
0.4.0 package's certification evidence (published as the `EbbTop-WACK-report-v0.4.0`
artifact and as a release asset). It is not the evidence for the 0.4.1
submission, whose MSIX is built by its own tag run:

- `OVERALL_RESULT="PASS"`, 24 tests, 23 PASS, 1 FAIL.
- The single FAIL is again `Blocked executables` (`OPTIONAL="TRUE"`), with the
  same message class as 0.3.0 through 0.3.2: `CreateProcessW`, the `bash`,
  `csi`, `cmd.exe` and `reg` string matches. The optional-FAIL analysis above
  applies unchanged; that run's own `parse-wack-report.ps1` step read
  `0 blocking, 1 optional` and exited 0.
- The published package is `EbbTop-0.4.0-x64.msix`, sha256
  `e44778d1ff88a6cd625ae62166e0d3c92640d7814be2fd3a478ed01e8355506a`,
  18,565,497 bytes, 88 parts, 86 block-map files, version `0.4.0.0`,
  languages `en-US,zh-CN,zh-TW`, unsigned. The release asset's own `.sha256`
  and `SHA256SUMS` carry the same digest, `verify-msix.py --expect-version
  0.4.0.0` accepts the downloaded bytes, and the release API reports it as
  `assets[].digest`. That digest identifies the `v0.4.0` package; it is not the
  file for the 0.4.1 submission (see below).

### Certification result for 0.4.1

Not yet recorded: the `wack-gate` result for the `v0.4.1` tag run is written
here after that tag is cut.

## Build provenance

Every package comes from the project's public GitHub Actions workflow at the
tagged release commit in
[github.com/Ebbwater/ebbtop](https://github.com/Ebbwater/ebbtop):

- The `windows-x64`, `store-package` and `wack-gate` jobs are the only jobs in
  `windows-build.yml`; they run on GitHub-hosted runners (`ubuntu-latest`,
  `windows-latest`), triggered by `v*` tags or manual dispatch only, so
  nothing runs for an ordinary push. `windows-build.yml` contains no macOS job:
  the Apple Silicon agent and the desktop bundle come from
  `.github/workflows/macos-agent.yml` and `macos-gui.yml`, on hosted
  `macos-15`. Release assembly takes those run ids and verifies their bytes
  against the tag before anything is staged.
- Store publishing is a third workflow, `.github/workflows/store-publish.yml`,
  triggered by the `release` workflow completing successfully for a `vX.Y.Z`
  tag (and by `workflow_dispatch`). It consumes that run's verifiable release
  receipt artifact, stages the receipt-pinned MSIX from the release assets, and
  re-runs the digest, `BUILD`, receipt and `verify-msix.py` checks before
  submitting, so the bytes Partner Center receives are the bytes WACK certified
  and publicly verified in the release.
- The workflow and the scripts it runs (`deploy/cross-build-windows.sh`,
  `deploy/windows/msix/package-msix.sh`, `deploy/windows/msix/make-assets.py`,
  `deploy/windows/msix/verify-msix.py`) live in the repository and are
  reviewed like any other change.
- The package records its commit in `dist/msix/BUILD`. The packaging script
  re-reads product name and version out of the built PE
  (`deploy/windows/versioninfo.py`) and refuses a mismatch with the manifest.
- `deploy/windows/msix/verify-msix.py` validates the packed bytes: OPC parts,
  manifest shape, every referenced asset present, every block-map hash over the
  packaged files, that the package is unsigned, that the identity is the Partner
  Center identity, that the declared resource languages are exactly the three
  the client ships, and that `LICENSE-OFL.txt` beside `ebbtop.exe` is
  byte-identical to the checked-in OFL notice for the embedded fonts.
- The MSIX SDK used to pack is pinned by commit
  (`deploy/windows/msix/bootstrap-makemsix.sh`) and its source worktree digest
  is checked before compiling; a mismatch aborts before `cmake`/`make`. The
  digest is computed under a forced `C` collation, with `LC_ALL=C` exported for
  the whole pipeline and `sort -z` ordering the file list, because `sort`
  otherwise collates in the caller's locale: `en_US.UTF-8` orders the same
  paths differently from `C`, so identical bytes would have produced a
  different digest and the gate would refuse a pristine tree. Reproduce the
  pinned value with:

      ( cd <sdk-tree> && export LC_ALL=C LANG=C LC_COLLATE=C
        find . -path ./.git -prune -o -type f -print0 | sort -z \
          | xargs -0 sha256sum | sha256sum | cut -d' ' -f1 )

  The `49c28612…` value that preceded the current pin came from that
  locale-dependent collation, not from different source bytes: the same
  21117-file worktree yields `5b850191…` under `C` and `49c28612…` under an
  `en_US.UTF-8` request. Filesystem readdir order and the four dropped
  vendored-openssl gitlinks are not involved (the file list is sorted before
  hashing, and `git rm --cached` leaves worktree bytes alone), and this commit
  has no root `.gitmodules`, so the recursive submodule step cannot change the
  file list; where the old pin was first computed is not recorded and remains
  a hypothesis. `deploy/windows/msix/test-sdk-digest.sh` proves, offline and
  with no network, that a matching tree is accepted, a one-byte change is
  refused with both digests printed, a wrong pin is refused, and the value is
  the same under `LANG`/`LC_ALL` changes and a stripped environment.

Locally built binaries are never signed and are never published.

## Release approval

A release is the maintainer's decision: the owner approves by creating the `v*`
tag. `.github/workflows/windows-build.yml` builds the ZIP, the MSIX and the WACK
report; `release.yml` assembles and publishes the signed GitHub release and its
receipt; `.github/workflows/store-publish.yml` then runs on the successful
`release` run, consumes its receipt, and commits the unsigned MSIX to Store
product `9PJJXH1SBQ23`, after setting the listing What's new text and
re-uploading the listing images from this repository (see step 5 under Automatic
Store publishing).

### Automatic Store publishing

**Off by default. Publishing happens only after the owner opts in twice:** the
`store-publish` environment must carry the credential secrets **and** the
repository variable `STORE_PUBLISH_ENABLED` must be `true`.

Both are now provisioned: `STORE_PUBLISH_ENABLED=true` (set 2026-12-04) and the
`store-publish` environment holds `AZURE_AD_TENANT_ID`,
`AZURE_AD_APPLICATION_CLIENT_ID`, `AZURE_AD_APPLICATION_SECRET` and `SELLER_ID`
(written 2026-12-04 04:59-05:00 UTC; no certificate pair). The credential
preflight therefore passes and the publish path runs for real. Check the current
state before repeating any claim in this paragraph:

```bash
gh variable list -R Ebbwater/ebbtop
gh api repos/Ebbwater/ebbtop/environments/store-publish/secrets \
  --jq '.secrets[] | .name + " updated=" + .updated_at'
```

**First live attempt (v0.4.2, 2026-12-06) failed at authentication.** The
package verified correctly (`88 parts, version 0.4.2.0, languages
en-US,zh-CN,zh-TW`), then `Store CLI reconfigure exited 1`. The v0.4.1 run on
2026-12-04 reported success but was a **dry run** (`DRY_RUN submission ... no
Store CLI calls`), so the credential path had never actually executed before;
do not read that green run as evidence that authentication works.

Until the wrapper kept the CLI's own output, an exit code was the whole record
and a rejected secret was indistinguishable from a mistyped flag. `_run_cli` now
attaches the CLI's last output line, redacted through `_redact`, so a re-run
names the actual fault. `deploy/windows/msix/test_store_publish.py` pins both
halves (the reason survives; no credential value does) and now runs in
`store-publish.yml` before any Partner Center call — and only there, because the
`ci.yml` self-hosted runner image carries no Python.


**The Store cannot fail or delay a release.** Publishing lives in its own
workflow, not in `windows-build.yml`. `deploy/release/assemble.sh` refuses a
windows-build run whose conclusion is not `success`, and GitHub records a
failed job as a failed *run* conclusion, so any Store job inside
`windows-build.yml` would block release assembly on a Partner Center problem.
A separate workflow's conclusion cannot affect it:

1. **Separate workflow.** `store-publish.yml` is triggered by
   `workflow_run` on `release` completion (and by `workflow_dispatch`). Its own
   red run is a red run in `store-publish.yml` only.
2. **Tag, conclusion and receipt gate.** The job runs only for a successful
   `release` run for a `vX.Y.Z` tag, and only when
   `vars.STORE_PUBLISH_ENABLED == 'true'`. It re-reads the run object and the
   release receipt artifact: the receipt must name this repository, tag and
   commit and show every published asset verified on its public URL. A failed
   or receipt-less release never starts the automatic job; a manual dispatch
   with an unverified run id is refused. A red run is never a publish.
3. **Credential preflight.** If the variable is set but a required secret is
   empty, the first step names each missing key (by name, never a value) in the
   run summary and ends the publish path with success.
4. **Same bytes, re-verified.** The MSIX is staged from the verified release
   assets via `store_publish.py --stage-to`, pinned to the receipt digest, and
   `deploy/windows/msix/store_publish.py` re-checks its sha256 against its
   `.sha256`, the `BUILD` version against the tag, the `BUILD` commit against
   the run's `head_sha`, and re-runs `verify-msix.py --expect-version` before
   any Store call.
5. **Listing automation, in draft.** The wrapper never commits first and
   edits after. It publishes with `--noCommit`, reads the draft back with
   `submission get`, and patches only two things: each language listing's
   `ReleaseNotes` from the measured What's new blocks in
   `docs/store-listing.md`, and each listing image whose file name matches
   a repo art file (existing slots keep their type/id; poster, hero and box
   slots are added when a listing has none), repointed at the tag-pinned
   raw URL with `FileStatus` `PendingUpload`. The wrapper then prepares
   the bundle itself — downloading those http images into a ZIP with the
   package under `<language>/<ImageType>_<name>`, rewriting the names,
   updating the submission, and PUTting the ZIP to its `FileUploadUrl`.
   (A second `--noCommit` publish cannot do this step: the CLI's
   `PublishAsync` deletes the pending submission before creating its
   own, discarding the patched draft; observed live on v0.5.0, where the
   readback returned the live listing's old ReleaseNotes.) The
   wrapper then re-reads the draft and refuses to commit unless the
   pricing is unchanged, every ReleaseNotes block matches the doc
   (after newline normalization: Partner Center may return CRLF and a
   trailing newline), and every PendingUpload image carries its bundled
   ZIP path. Only then does
   `submission publish` commit. Any failure before that point leaves an
   uncommitted draft and fails the publish job only; the draft can be
   finished or deleted in Partner Center by hand. A submission whose
   Pricing carries no round-trippable `PriceId` (missing, empty, or the
   per-market `Base`) is refused before any update, because the
   submission API replaces the whole submission and an update without
   pricing can reset the price.

### What counts as a successful publish

**Success is "the submission was accepted and committed into certification",
not "the package is live".** Microsoft's certification step can take up to
three business days ([app certification
process](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/app-certification-process)),
so a release run that waited for `Published` would fail on every real tag.

Before committing, the wrapper reads the current status and refuses unless it
is `Published` — with one resume exception: a `PendingCommit` draft that
already carries this release's package is this release's own leftover from a
stopped attempt, and the draft publish recreates it from the verified
package. Any other open draft still refuses. The `Published` rule is
deliberate and it is the one case where a release does
not reach the Store on the tag: `msstore publish` deletes an existing pending
submission before creating its own (`PublishAsync` in
[IStorePackagedAPIExtensions.cs](https://github.com/microsoft/msstore-cli/blob/main/MSStore.CLI/Helpers/IStorePackagedAPIExtensions.cs)),
so publishing while another submission is open risks discarding it. With a
three business day certification window, two tags inside one window therefore
collide. The collision fails the publish job only — the release is already
built and assembled — and the remedy is to re-run `store-publish.yml` for the
newer tag's run id once the open submission has settled, or to submit that MSIX
by hand.

After `submission publish` commits the draft (`msstore publish --noCommit`
stages the package without committing, and the CLI polls only until a commit
leaves `CommitStarted`), the wrapper reads the
status once and maps it, using the status values the Partner Center submission
API documents ([get the status of an app
submission](https://learn.microsoft.com/en-us/windows/uwp/monetize/get-status-for-an-app-submission)):

| Status | Meaning | Result |
|---|---|---|
| `CommitStarted` | Microsoft is ingesting the commit | success |
| `PreProcessing` | package queued for testing | success |
| `Certification` | in certification (up to three business days) | success |
| `PendingPublication` | passed, awaiting release | success |
| `Release` | release in progress | success |
| `Publishing` | publishing | success |
| `Published` | live in the Store | success |
| `PreProcessingFailed`, `CertificationFailed`, `ReleaseFailed`, `PublishFailed`, `CommitFailed`, `Canceled` | Microsoft rejected or abandoned the submission | failure |
| `None`, `PendingCommit` | nothing committed | failure |
| anything else, or no status line | unreadable | failure |

The job summary and the step log report the status, the submission id (when the
CLI prints one) and the package digest. A failure here means: read the "Publish
to the Store" log, fix the submission, re-run `store-publish.yml` for that run
id. The release itself is unaffected.

The parser strips Spectre markup (`Submission Status = [green]Certification[/]`)
and ANSI colour codes first, because msstore-cli colourises those lines.

**Triggers, both workflows.** A `v*` tag runs `windows-build.yml`,
`macos-agent.yml`, `macos-gui.yml` and `release.yml`; `store-publish.yml` runs
on `release` completion (`workflow_run`, which GitHub only delivers when the
file exists on the default branch — so merging this workflow is what arms the
chain). `release` succeeds only after the signed GitHub release is published
and its receipt records every public asset verified. `workflow_dispatch` on
`windows-build.yml` builds and certifies only and never publishes. The manual
fallback, when a chained run does not appear, is to dispatch `store-publish.yml`
with the id of the **tag push** `release` run and its tag. `dry_run` defaults to
true there, and it is the
guard's own `--diagnose` mode: the same receipt binding, submission-status read
and ledger read a live attempt performs, then the decision it would take, printed
as `DIAGNOSE WOULD_SUBMIT …` (or the STOP it hit), with **no intent claimed, no
result written and no Store call**. A diagnostic still exits non-zero on a
refusal, so it cannot report a clean run over a STOP. There is no separate
"print the plan" code path: a rehearsal that took a different route would prove
nothing about the one that mutates.

To turn it on, in this order:

1. Create the Entra application with the Partner Center **Manager** role, and
   register it in Partner Center under Account settings, User management,
   Microsoft Entra applications.
2. Create the `store-publish` GitHub environment (no required reviewers, no wait
   timer) and add its secrets: `AZURE_AD_TENANT_ID`, `SELLER_ID`,
   `AZURE_AD_APPLICATION_CLIENT_ID`, and either
   `AZURE_AD_APPLICATION_CERT_B64` **with**
   `AZURE_AD_APPLICATION_CERT_PASSWORD`, or `AZURE_AD_APPLICATION_SECRET`.
   Certificate auth wins when both are present.
3. Set the repository variable `STORE_PUBLISH_ENABLED` to `true`
   (`gh variable set STORE_PUBLISH_ENABLED --body true`).
4. Dispatch `store-publish.yml` against the last release run with `dry_run` on
   (the default) to see the planned commands. Then cut the next real `v*` tag.

No Azure Arc identity is used for Store publishing. Rollback: delete the
pending submission in Partner Center or with
`msstore submission delete 9PJJXH1SBQ23 --no-confirm`. Setting
`STORE_PUBLISH_ENABLED` to anything other than `true`, or removing the
environment secrets, stops future publishes without touching the build jobs.

## Artifact metadata

Both Windows executables carry product name `EbbTop` and a file and product
version matching the release tag. The cross-build refuses to package an exe
whose PE version block is missing or wrong, and the manifest's
`Identity/Version` must equal the workspace version or the packaging script
stops.

## Unsigned artifacts, stated plainly

| Artifact | Signature | Integrity |
|---|---|---|
| `ebbtop.exe`, `ebbtop-probe.exe`, `EbbTop-Windows-x64.zip`, `install.ps1`, `setup.ps1` (GitHub Releases) | none | `SHA256SUMS` over HTTPS |
| `ebbtop-agent-linux-x86_64.tar.gz` (GitHub Releases) | none (code); release `SHA256SUMS` carries the offline maintainer Ed25519 signature from the first signed tag (key ceremony pending, see above) | signed `SHA256SUMS` line, cross-checked against the release digest, plus the archive's internal manifest |
| `ebbtop-agent-macos-arm64.tar.gz` (GitHub Releases, since 0.3.1) | none (code); same signed `SHA256SUMS` as above | signed `SHA256SUMS` line, cross-checked against the release digest, plus the archive's internal manifest |
| `EbbTop.app.zip` (macOS, GitHub Releases) | ad-hoc only | `SHA256SUMS` over HTTPS |
| `EbbTop-<version>-x64.msix` (Microsoft Store) | Microsoft, by Store re-signing at publish time | MSIX block map plus the Store signature |
| Any artifact not listed above | none | — |

## Verification

A Store-installed copy:

    Get-AppxPackage -Name Ebbwater.EbbTop | Select-Object -Expand SignatureKind

reads `Store` for a package installed from the Store.

A GitHub download (PowerShell, from the folder holding the release files):

    Get-FileHash ebbtop.exe -Algorithm SHA256   # compare with SHA256SUMS
    Get-AuthenticodeSignature .\ebbtop.exe      # NotSigned is expected

A signed release manifest (Linux/macOS, from the folder holding `SHA256SUMS`
and `SHA256SUMS.sig`):

    printf '%s\n' '<pinned RELEASE_SIGNERS line>' > allowed_signers
    ssh-keygen -Y verify -n ebbtop-release@ebbwater.github.io \
        -I ebbtop-release@ebbwater.github.io \
        -f allowed_signers -s SHA256SUMS.sig < SHA256SUMS
    sha256sum -c SHA256SUMS        # macOS: shasum -a 256 -c SHA256SUMS

A package before upload:

    sha256sum dist/msix/EbbTop-<version>-x64.msix
    python3 deploy/windows/msix/verify-msix.py dist/msix/EbbTop-<version>-x64.msix \
        --expect-version <version>.0

## Reports

Suspected malicious behavior, or a signed artifact with altered bytes, can be
raised as a GitHub issue on the repository or through the Microsoft Store
report path.
