# EbbTop Store auto publish design (2026-12-01)

Owner decision 2026-11-30: full automatic publish to the Microsoft Store on
each release. The tag is the approval gate. The current rule in
`docs/SIGNING.md` ("nothing is published automatically", "manual upload in
Partner Center") is superseded by this spec and will be rewritten during
implementation.

Scope is repository files only. No credential creation, Partner Center
writes, test submissions or live publishes occur in implementation. The owner
provisions credentials and the Partner Center role before the first live run.

## 1. Outcome and non-goals

Outcome: a pushed `v*` tag that passes the existing build and WACK gates
produces a committed Store submission for product `9PJJXH1SBQ23`, then reaches
status PUBLISHED without a human click.

Non-goals:

- No changes to GitHub Releases, the unsigned Windows ZIP, macOS, or agents.
- No change to the MSIX recipe or its unsigned state. Microsoft still signs
  at publish time.
- No listing text or screenshot changes. The existing listing remains in the
  submission as Partner Center holds it.
- No use of the k-server Azure Arc identity and no new Azure RBAC roles.
- No flight or gradual rollout in the first cut.

## 2. Release flow

- Trigger remains `push` tags matching `v*` and `workflow_dispatch`, as in
  `.github/workflows/windows-build.yml` today. No ordinary push publishes.
- **Opt-in gate (amended in review).** The `store-publish` job runs only when the
  repository variable `STORE_PUBLISH_ENABLED` is `true`
  (`if: vars.STORE_PUBLISH_ENABLED == 'true' && (github.event_name == 'push' ||
  inputs.tag != '')`). The repository has no `store-publish` environment and no
  Store credential on the day this lands, and `deploy/release/assemble.sh`
  refuses a windows-build run whose conclusion is not `success`, so an
  unconditioned job would put every future release at risk for a publishing path
  nobody has provisioned. With the variable unset the job is `skipped`, which
  does not change the run's conclusion, and `environment:` is only resolved for a
  job that actually starts.
- **Credential preflight (second guard).** If the variable is set but a required
  secret is empty, the first step names the missing keys (never a value) in the
  run summary and exits 0 with `ready=false`; every later step is conditioned on
  `ready == 'true'`. A half-provisioned environment therefore also ends in
  success with a notice rather than a red tag run.
- `workflow_dispatch` gains a `dry_run` boolean input, default `true`. A dry
  run performs all local preflight steps and prints the exact commands that
  would run. It makes no Store API call and uploads nothing.
- New job `store-publish` with `needs: [store-package, wack-gate]` and
  `runs-on: windows-latest`, where the Microsoft Store Developer CLI GitHub
  action is documented to work.
- Job-level `concurrency`: group `ebbtop-store-publish`,
  `cancel-in-progress: false`, so two tags cannot submit at once.

### 2.1 Local preflight, in order, all fail closed

1. Download the `EbbTop-Store-msix-<tag>` artifact from `store-package`.
2. Require exactly one `EbbTop-<version>-x64.msix` and its `.sha256` plus
   `BUILD`; verify the digest with `sha256sum --strict -c` equivalent on the
   runner.
3. Derive the expected four-part version from the tag by appending `.0` and
   run `deploy/windows/msix/verify-msix.py --expect-version <version>.0`.
   A mismatch stops the job.

### 2.2 CLI setup and Store preflight

1. Require tenant ID, seller ID, client ID and one credential to be present
   and non-empty, without printing them. A missing value stops the job
   before any Store call.
2. Install the CLI with `microsoft/microsoft-store-apppublisher@v1.1`.
3. Configure with `msstore reconfigure --tenantId ... --sellerId ...
   --clientId ... --certificateFilePath ... --certificatePassword ...`.
   Client secret is the fallback if certificate setup is blocked.
4. Run `msstore submission status 9PJJXH1SBQ23` and refuse to publish when a
   submission is pending or in certification. This prevents one tag from
   replacing another tag's draft.

### 2.3 Publish and readback

1. `msstore publish <msix path> -id 9PJJXH1SBQ23`. No `--noCommit`: the
   owner chose automatic publish. `msstore publish` recreates the draft from
   the last published submission, so it must run before any metadata edit.
   This design has no metadata edit.
2. `msstore submission poll 9PJJXH1SBQ23` with a bounded timeout. Require
   exit code 0 and a final status equal to PUBLISHED. Status FAILED,
   timeout, or any unreadable status fails the job. No automatic retry,
   because a retry can duplicate a submission.
3. Log the submission identifier and final status. No secret value appears
   in any log line. GitHub masks secret expressions in workflow logs; never
   echo them or write them to artifacts.

## 3. WACK gate hardening

`wack-gate` currently sets `continue-on-error: true` at job level
(`.github/workflows/windows-build.yml:213`) and on "Parse the WACK report"
(`:337`). A blocking FAIL therefore does not fail the workflow. That is
acceptable for manual submission but not for auto publish.

Change: remove both `continue-on-error` settings. The report upload step has
`if: always()`, so a failing run still publishes its report artifact. The
`store-publish` job's `needs` then blocks on a real WACK FAIL. Optional-only
FAILs remain allowed by `deploy/windows/msix/parse-wack-report.ps1` as today.

## 4. RBAC and credentials

Documented requirements for the supported CLI and Store submission API:

- A Microsoft Entra app registration with a client ID.
- That app added in Partner Center under Account settings, User management,
  Microsoft Entra applications, with role **Manager**. This is the minimum
  documented role for submission management. No Global Admin, no Azure
  subscription role.
- Tenant ID, Seller ID from Partner Center developer settings, and either a
  client secret or a certificate for the app registration.

Chosen shape:

- One dedicated app registration for EbbTop Store publishing. Preferred
  credential is a certificate, so there is no rotating secret. A client
  secret is the fallback if certificate configuration is blocked.
- GitHub repository secrets use the documented names
  `AZURE_AD_TENANT_ID`, `SELLER_ID`, `AZURE_AD_APPLICATION_CLIENT_ID`, and
  `AZURE_AD_APPLICATION_SECRET` or certificate equivalents.
- A `store-publish` GitHub environment holds the secrets. No required
  reviewers and no wait timer, so full auto remains intact.
- The k-server ARC identity (`kserver-arc-onboard`, appId `43e2371b`) stays
  unchanged. The supported CLI has no managed identity option, and a
  system-assigned Arc identity has no client secret that Partner Center can
  register. A GitHub-hosted runner cannot reach the Arc token endpoint.
  Driving the REST API with an Arc token is unproven and is not part of this
  design.
- Revocation: remove the app from Partner Center User management or disable
  the app registration. No Azure RBAC change is needed.

Prerequisites before the first live run: owner creates and registers the
app, grants Manager, supplies tenant ID and seller ID, and installs the
secrets. These are owner actions, not implementation output.

## 5. Docs updates

Canonical files only:

- `ebbwater` repo on `main`, `docs/ops/partner-center.md`: add a dated
  section that separates EbbTop Store publishing from the still-open WantNot
  publisher verification. Add no checked verification boxes without live
  readback. Leave MPN ID and other unknown values as explicit placeholders.
- EbbTop `README.md`, `docs/SIGNING.md`, `docs/store-listing.md`: replace
  manual-upload statements with tag-driven auto publish, its gates, the
  credential owner prerequisite, and rollback. Keep the existing signed
  channel explanation and Store ID.
- Copies of `partner-center.md` under other workspace directories are not
  canonical and are not edited.

## 6. Testing

- The wrapper is `deploy/windows/msix/store_publish.py`, with tests in
  `deploy/windows/msix/test_store_publish.py`. It takes an injectable CLI
  executable, so offline tests use a fake `msstore`.
- Offline cases: missing credential, version mismatch, corrupt or missing
  MSIX artifact, non-PUBLISHED preflight status, WACK FAIL blocking the
  job through `needs`, publish failure, poll FAILED, poll timeout, and the
  success path with PUBLISHED readback.
- A dry-run dispatch exercises the same preflight with no Store calls.
- No test submission or republish against Partner Center. The first live
  exercise is the next real `v*` tag after credentials are installed.

## 7. Failure handling and rollback

- Any preflight failure leaves the Store untouched.
- After `msstore publish`, a failure or poll FAILED leaves a submission in
  Partner Center. The workflow fails loudly; the owner inspects the draft
  and can delete it in Partner Center or with `msstore submission delete
  <productId> --no-confirm`. No automatic retry.
- If a bad version reaches customers, the owner can halt a rollout only if
  one was enabled; this design enables no rollout. Recovery is a corrected
  tag and a normal publish, or a manual Partner Center release.
- Removing the GitHub environment secrets stops future publishes without
  disabling the workflow.

## 8. Acceptance matrix

| Criterion | Check |
|---|---|
| No ordinary push publishes | Workflow trigger contains only `v*` tags and dispatch |
| Unprovisioned Store leaves releases green | `vars.STORE_PUBLISH_ENABLED` unset: `store-publish` is skipped; with it set and a secret empty the preflight exits 0 and every later step is skipped (tested on a Linux pwsh against the workflow's own step script) |
| Unsigned MSIX identity and version | `verify-msix.py --expect-version` passes on artifact |
| Blocking WACK FAIL blocks publish | `store-publish` needs a failed `wack-gate` and is skipped |
| Concurrent tags serialize | Concurrency group with no cancel-in-progress |
| Pending submission refuses new publish | Fake CLI returns pending; wrapper exits nonzero, no publish call |
| Missing secrets refuse | Fake environment with one secret unset; no Store call |
| Dry run makes no Store call | Fake CLI records zero calls |
| Auto publish reaches PUBLISHED | Fake CLI returns PUBLISHED; wrapper exits zero and logs status |
| FAILED or timeout is nonzero | Fake CLI returns FAILED and hangs; wrapper exits nonzero |
| No secret in logs | Workflow and tests grep logs for secret values |
| Docs match behavior | No "manual upload" or "nothing published automatically" remains in EbbTop docs |

## 9. Boundaries for the implementation plan

- Certificate flags are fixed as `--certificateFilePath` and
  `--certificatePassword`; changing them needs a spec amendment.
- The wrapper stays Python and is testable without .NET or Store access.
- Poll readback requires exit 0 and final status PUBLISHED; loosening it
  needs a spec amendment.
