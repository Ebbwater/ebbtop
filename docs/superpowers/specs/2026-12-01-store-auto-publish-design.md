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
produces a committed Store submission for product `9PJJXH1SBQ23` without a
human click. **Amended (§10): the run does not wait for PUBLISHED** — being
accepted into certification is the success condition, because certification
takes up to three business days.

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
  would run. It makes no Store API call and uploads nothing. **Amended
  (§10.3):** `dry_run`, `run_id` and `tag` are inputs of `store-publish.yml`;
  `windows-build.yml` keeps no Store input at all.
- New job `store-publish` with `needs: [store-package, wack-gate]` and
  `runs-on: windows-latest`, where the Microsoft Store Developer CLI GitHub
  action is documented to work. **Amended (§10.3):** it is a separate workflow,
  `store-publish.yml`, triggered by `workflow_run` on `windows-build`
  completion, so a Store failure cannot redden the build run that
  `assemble.sh` reads.
- Job-level `concurrency`: group `ebbtop-store-publish`,
  `cancel-in-progress: false`, so two tags cannot submit at once.

### 2.1 Local preflight, in order, all fail closed

1. Download the `EbbTop-Store-msix-*` artifact from the windows-build run by
   `run-id` + `github-token` (the run that triggered `store-publish.yml`).
2. Require exactly one `EbbTop-<version>-x64.msix` and its `.sha256` plus
   `BUILD`; verify the digest with `sha256sum --strict -c` equivalent on the
   runner.
2. Derive the expected four-part version from the tag by appending `.0` and
   run `deploy/windows/msix/verify-msix.py --expect-version <version>.0`.
   A mismatch stops the job. **Amended (§10.3):** the `BUILD` marker's
   `version`, `msix` and `commit` are also checked against the tag and the
   triggering run's `head_sha`, so the package cannot come from another
   build.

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
2. Read the status once, no poll. **Amended (§10):** `msstore submission
   poll` is not used. `msstore publish` already commits and returns when the
   commit leaves `CommitStarted`; the wrapper then reads
   `msstore submission status` once and maps it through the status table in
   §10. Any status meaning accepted-or-later is success; rejected, failed,
   canceled or unreadable is failure. No automatic retry, because a retry can
   duplicate a submission.
3. Log the submission identifier, the status and the package digest. No secret
   value appears in any log line. GitHub masks secret expressions in workflow
   logs; never echo them or write them to artifacts.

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
- Offline cases: missing credential, version mismatch, commit or BUILD
  mismatch, corrupt or missing MSIX artifact, non-PUBLISHED preflight status,
  publish failure, every mapped failure status, unreadable output, and the
  success path for every accepted status including `Certification`. **Amended
  (§10):** each Partner Center status is a test case, and the tests assert
  `submission poll` is never invoked.
- A dry-run dispatch exercises the same preflight with no Store calls.
- No test submission or republish against Partner Center. The first live
  exercise is the next real `v*` tag after credentials are installed.

## 7. Failure handling and rollback

- Any preflight failure leaves the Store untouched.
- After `msstore publish`, a failed or canceled status leaves a submission in
  Partner Center. The publish workflow fails loudly — and only that workflow;
  a release is unaffected (§10). The owner inspects the draft and can delete it
  in Partner Center or with `msstore submission delete <productId>
  --no-confirm`. No automatic retry.
- If a bad version reaches customers, the owner can halt a rollout only if
  one was enabled; this design enables no rollout. Recovery is a corrected
  tag and a normal publish, or a manual Partner Center release.
- Removing the GitHub environment secrets stops future publishes without
  disabling the workflow.

## 8. Acceptance matrix

| Criterion | Check |
|---|---|
| No ordinary push publishes | Workflow trigger contains only `v*` tags and dispatch |
| Unprovisioned Store leaves releases green | `vars.STORE_PUBLISH_ENABLED` unset: the `store-publish` job is skipped; with it set and a secret empty the preflight exits 0 and every later step is skipped (tested on a Linux pwsh against the workflow's own step script). Either way it is a different workflow from the build |
| Unsigned MSIX identity and version | `verify-msix.py --expect-version` passes on artifact |
| Blocking WACK FAIL blocks publish | `store-publish.yml` triggers on `workflow_run` completion and its gate requires `conclusion == 'success'`; a red windows-build run skips it |
| Concurrent tags serialize | Concurrency group with no cancel-in-progress |
| Pending submission refuses new publish | Fake CLI returns pending; wrapper exits nonzero, no publish call |
| Missing secrets refuse | Fake environment with one secret unset; no Store call |
| Dry run makes no Store call | Fake CLI records zero calls |
| Accepted-into-certification is success | Fake CLI returns each accepted status; wrapper exits zero and logs status, submission id and digest |
| FAILED or unreadable is nonzero | Fake CLI returns each failure status and an unreadable line; wrapper exits nonzero |
| No wait for certification | The wrapper never calls `submission poll`; tests assert the CLI log has no `poll` |
| Store cannot redden the build | `store-publish` is a separate workflow; `windows-build.yml` has no Store job, and YAML-parse confirms it |
| No secret in logs | Workflow and tests grep logs for secret values |
| Docs match behavior | No "manual upload" or "nothing published automatically" remains in EbbTop docs |

## 9. Boundaries for the implementation plan

- Certificate flags are fixed as `--certificateFilePath` and
  `--certificatePassword`; changing them needs a spec amendment.
- The wrapper stays Python and is testable without .NET or Store access.
- ~~Poll readback requires exit 0 and final status PUBLISHED~~ — **superseded
  by §10:** the status read requires exit 0 and an accepted status. Requiring
  PUBLISHED is what broke the first real tag.

## 10. Amendment: success is acceptance, and the Store is out of the build workflow

Two defects in the first implementation would have broken the first real tag.

### 10.1 Success is "accepted and committed into certification"

The first cut ran `msstore submission poll` with a 1200 s timeout and required
status `PUBLISHED`. Microsoft's certification step takes up to three business
days
(<https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/app-certification-process>),
so the first tag would have timed out, exited 1, turned the run red and made
`deploy/release/assemble.sh` refuse it.

Rule now: after `msstore publish` (which stages, commits, and returns once the
commit leaves `CommitStarted`), read the status once and map it explicitly. The
vocabulary is the Partner Center submission API's
(<https://learn.microsoft.com/en-us/windows/uwp/monetize/get-status-for-an-app-submission>):

| Status | Outcome |
|---|---|
| `CommitStarted`, `PreProcessing`, `Certification`, `PendingPublication`, `Release`, `Publishing`, `Published` | accepted -> success |
| `CommitFailed`, `PreProcessingFailed`, `CertificationFailed`, `ReleaseFailed`, `PublishFailed`, `Canceled` (and `Cancelled`) | failed -> job fails |
| `None`, `PendingCommit` | not submitted -> job fails |
| anything else, or no status line | unreadable -> job fails |

`deploy/windows/msix/store_publish.py` holds the table as `STATUS_OUTCOMES` and
`test_store_publish.py` has a case per row, plus one that asserts the mapping
is exactly the documented list (no undocumented token silently accepted).

The pre-flight gate from §2.2.4 is unchanged and still requires `Published`
before committing: `msstore publish` deletes an existing pending submission
before it creates its own, so committing while a previous submission is in
certification can discard it. With a three business day window, two tags inside
one window collide; that fails the publish workflow only, and the remedy is a
re-run for the newer run id after the open submission settles.

### 10.2 Status parsing tolerates the CLI's own markup

`Submission/StatusCommand.cs` prints
`Submission Status = [green]{status}[/]` through Spectre.Console, and
`PollSubmissionStatusAsync` prints `Submission Status - [green]{status}[/]`.
The wrapper strips Spectre markup and ANSI sequences before matching, accepts
both separators (`=` and `-`) and the `Submission Committed with status X` /
`Submission Committed - Status=X` lines `publish` emits, and takes the last
matching line (the status-details tables repeat the word "status").

### 10.3 The Store lives in its own workflow

Compliant publish was still unsafe inside `windows-build.yml`: `assemble.sh`
refuses a windows-build run whose conclusion is not `success`, and GitHub
records a failed job as a failed *run* conclusion — a job-level
`continue-on-error` shows the job green but still fails the run. Every Store
problem would therefore have blocked release assembly.

Chosen: `.github/workflows/store-publish.yml`, triggered by `workflow_run` on
`windows-build` completion plus `workflow_dispatch`. It is the smaller safe
design — the build workflow keeps its three jobs and its manual `dry_run`
input disappears with the Store job — and a separate workflow's conclusion
cannot affect another workflow's. The trigger is bound to the run object, not
the payload alone: the gate re-reads the run (must be `event == push`,
`conclusion == success`), requires a `vX.Y.Z` head_branch, and checks that the
tag still resolves to the run's `head_sha`.

The MSIX is downloaded from that run with `run-id` + `github-token`, and
`store_publish.py --expect-commit` plus its digest, `BUILD` version and
`verify-msix.py --expect-version` checks prove the bytes are that run's.

Rejected alternative: `release: published`. It fires after publication, which
is later than needed here (the MSIX exists as soon as `store-package` is green)
and couples Store submission to the release-note step.
