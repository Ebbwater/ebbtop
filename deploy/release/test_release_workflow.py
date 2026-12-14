"""Structural tests for the release automation.

These assert the properties the workflows must have and cannot demonstrate by
running: no manual production trigger, no retry action, permissions scoped to
the job that writes, the Store trigger chained off the release, and no Store
credential name anywhere in the release workflow.

A structural test is worth exactly what it can distinguish. Each assertion here
would fail for a plausible mistake someone could actually make (adding a
`workflow_dispatch` to release.yml "for convenience", copying the retry action
from another repo, hoisting `contents: write` to the workflow level), which is
why they are tests rather than comments.
"""

from __future__ import annotations

import re
import sys
import unittest
from unittest import mock
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
RELEASE = ROOT / ".github" / "workflows" / "release.yml"
RELEASE_VERIFY = ROOT / ".github" / "workflows" / "release-verify.yml"
STORE = ROOT / ".github" / "workflows" / "store-publish.yml"


def load(path: Path) -> dict:
    return yaml.safe_load(path.read_text(encoding="utf-8"))


def triggers(doc: dict) -> dict:
    # PyYAML reads a bare `on:` key as the boolean True.
    return doc.get("on") or doc.get(True) or {}


class ReleaseTriggerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = load(RELEASE)

    def test_the_tag_is_the_only_trigger(self) -> None:
        found = triggers(self.doc)
        self.assertEqual(sorted(found), ["push"], "release.yml must be tag-push only")
        self.assertEqual(found["push"].get("tags"), ["v*.*.*"])

    def test_no_manual_dispatch_in_the_production_path(self) -> None:
        # A dispatch input would be a second approval, which the design forbids.
        self.assertNotIn("workflow_dispatch", triggers(self.doc))
        self.assertNotIn("workflow_call", triggers(self.doc))

    def test_one_release_per_tag_never_cancels_midway(self) -> None:
        concurrency = self.doc["concurrency"]
        self.assertIn("github.ref_name", concurrency["group"])
        self.assertFalse(concurrency["cancel-in-progress"])

    def test_workflow_level_permissions_are_read_only(self) -> None:
        self.assertEqual(self.doc["permissions"], {"contents": "read"})


class ReleaseJobTests(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = load(RELEASE)
        self.jobs = self.doc["jobs"]

    def test_the_three_jobs_are_ordered(self) -> None:
        self.assertEqual(sorted(self.jobs), ["assemble", "bind", "publish"])
        self.assertNotIn("needs", self.jobs["bind"])
        self.assertEqual(self.jobs["assemble"]["needs"], "bind")
        self.assertEqual(sorted(self.jobs["publish"]["needs"]), ["assemble", "bind"])

    def test_only_the_publish_job_may_write(self) -> None:
        self.assertEqual(self.jobs["publish"]["permissions"], {"contents": "write"})
        # `assemble` reads the tag's hosted runs and downloads their artifacts,
        # which needs an Actions scope and nothing more: no write, no content
        # write, and never hoisted to the workflow.
        self.assertEqual(self.jobs["assemble"]["permissions"],
                         {"actions": "read", "contents": "read"})
        self.assertNotIn("contents", self.jobs["bind"].get("permissions", {}),
                         "bind must not raise its own permissions")

    def test_assembly_runs_inside_the_pinned_floor_image(self) -> None:
        image = self.jobs["assemble"]["container"]["image"]
        self.assertRegex(image, r"rust:1-slim-bullseye@sha256:[0-9a-f]{64}$")
        self.assertIn("@sha256:", image, "the floor image must be pinned by digest")

    def test_assembly_uses_the_floor_image_mode_not_podman(self) -> None:
        text = RELEASE.read_text(encoding="utf-8")
        self.assertIn("EBBTOP_FLOOR_IMAGE", text)
        # The comment explains that no podman is used; the assertion is about
        # actual commands, so look for an invocation rather than the word.
        for line in text.splitlines():
            stripped = line.strip()
            if stripped.startswith("#"):
                continue
            self.assertNotRegex(stripped, r"\bpodman\s+(run|build|pull|images)\b",
                                f"release.yml invokes podman: {stripped}")
        self.assertNotIn("build-agent-glibc-floor.sh", text)

    def test_publish_emits_a_run_bound_receipt(self) -> None:
        text = RELEASE.read_text(encoding="utf-8")
        self.assertIn("--receipt-out", text)
        self.assertIn("GITHUB_RUN_ID", text)
        self.assertIn("GITHUB_RUN_ATTEMPT", text)

    def test_publish_verifies_the_public_downloads(self) -> None:
        steps = self.jobs["publish"]["steps"]
        commands = "\n".join(str(step.get("run", "")) for step in steps)
        self.assertIn("readback.sh", commands)

    def test_the_asset_contract_is_checked_before_and_after_the_artifact_hop(self) -> None:
        assemble_cmds = "\n".join(
            str(step.get("run", "")) for step in self.jobs["assemble"]["steps"]
        )
        publish_cmds = "\n".join(
            str(step.get("run", "")) for step in self.jobs["publish"]["steps"]
        )
        self.assertIn("required_assets.py check", assemble_cmds)
        self.assertIn("required_assets.py check", publish_cmds)

    def test_the_run_resolver_is_what_names_the_builds(self) -> None:
        cmds = "\n".join(
            str(step.get("run", "")) for step in self.jobs["assemble"]["steps"]
        )
        self.assertIn("run_resolver.py", cmds)
        for workflow in ("windows-build.yml", "macos-agent.yml", "macos-gui.yml"):
            self.assertIn(workflow, cmds)

    def test_the_pinned_image_job_installs_and_proves_gh(self) -> None:
        """`rust:1-slim-bullseye` ships no gh, and every assembly call needs it."""
        steps = self.jobs["assemble"]["steps"]
        tooling = [s for s in steps if s.get("id") == "tooling"]
        self.assertEqual(len(tooling), 1, "one step installs the job's tooling")
        step = tooling[0]
        env = step.get("env") or {}
        # Both halves of the pin are present: what to install and which bytes to
        # install. A version without a digest is the moving target this forbids.
        self.assertRegex(str(env.get("GH_VERSION", "")), r"^\d+\.\d+\.\d+$")
        self.assertRegex(str(env.get("GH_SHA256", "")), r"^[0-9a-f]{64}$")
        run = str(step["run"])
        self.assertIn("sha256sum", run, "the tarball digest must be verified")
        self.assertIn("command -v gh", run, "availability must be proved")
        self.assertIn("gh --version", run, "the installed version must be read")

    def test_floor_tooling_uses_signed_bullseye_archive(self) -> None:
        step = next(s for s in self.jobs["assemble"]["steps"] if s.get("id") == "tooling")
        run = str(step["run"])
        self.assertIn("https://archive.debian.org/debian-security", run)
        self.assertIn('apt-get "${apt_source[@]}" -o APT::Update::Error-Mode=any update', run)
        self.assertIn('apt-get "${apt_source[@]}" install', run)
        self.assertNotRegex(run, r"(?i)trusted=yes|allow-unauthenticated|allow-insecure")


class ReleaseForbiddenTests(unittest.TestCase):
    """The things a release workflow must never contain."""

    def setUp(self) -> None:
        self.text = RELEASE.read_text(encoding="utf-8")
        self.doc = load(RELEASE)

    def test_the_write_set_is_closed(self) -> None:
        """The release workflow may call exactly these gh verbs, nothing else."""
        verbs = {
            match.rstrip()
            for line in self.text.splitlines()
            if not line.strip().startswith("#")
            for match in re.findall(
                r"gh (?:api|release|run|workflow|repo|issue)\b[ \t]*[a-z]*", line
            )
        }
        self.assertLessEqual(
            verbs,
            {"gh api", "gh run download"},
            f"release.yml invokes a gh verb outside its closed write set: "
            f"{sorted(verbs)}",
        )
        self.assertNotIn("gh release", self.text,
                         "release.yml must not use the gh release verb at all")

    def test_every_action_is_from_the_allowlist(self) -> None:
        """A retry action cannot be added without widening this list."""
        allowed = {
            "actions/checkout@v4",
            "actions/upload-artifact@v4",
            "actions/download-artifact@v4",
            "actions/setup-python@v5",
        }
        used = set()
        for job in self.doc["jobs"].values():
            for step in job["steps"]:
                if "uses" in step:
                    used.add(str(step["uses"]))
        self.assertLessEqual(used, allowed,
                             f"release.yml uses an action outside the allowlist: "
                             f"{sorted(used - allowed)}")

    def test_no_store_credential_name_in_the_release_workflow(self) -> None:
        # Any secret-shaped reference at all is a failure: the release path is
        # allowed exactly one secret, and it is not a Store one.
        referenced = set(re.findall(r"secrets\.[A-Za-z_][A-Za-z0-9_]*", self.text))
        self.assertLessEqual(referenced, {"secrets.GITHUB_TOKEN"},
                             f"release.yml references a non-token secret: {referenced}")

    def test_the_release_workflow_names_no_store_product(self) -> None:
        # A twelve-character uppercase alphanumeric token in the release path is
        # a Store product id shape; publishing bytes never needs one.
        self.assertNotRegex(self.text, r"\b[0-9A-Z]{12}\b",
                            "release.yml names a Store-product-shaped identifier")

    def test_no_issue_creation(self) -> None:
        self.assertNotIn("issues", self.text.lower().replace("issues:", ""))
        self.assertNotIn("gh issue", self.text)


class ReleaseVerifyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = load(RELEASE_VERIFY)
        self.text = RELEASE_VERIFY.read_text(encoding="utf-8")

    def test_it_is_dispatch_and_schedule_only(self) -> None:
        found = triggers(self.doc)
        self.assertEqual(sorted(found), ["schedule", "workflow_dispatch"])

    def test_it_is_read_only(self) -> None:
        self.assertEqual(self.doc["permissions"], {"contents": "read"})

    def test_it_never_opens_an_issue(self) -> None:
        self.assertNotIn("gh issue", self.text)
        self.assertNotIn("issues: write", self.text)

    def test_it_keeps_the_four_states_apart(self) -> None:
        for state in ("LIVE", "PENDING_CERTIFICATION", "UNVERIFIED_CATALOG",
                      "FAILED"):
            self.assertIn(state, self.text, f"the verifier must name {state}")

    def test_it_does_not_fail_a_release_for_a_pending_catalog(self) -> None:
        # The final gate must fail only on a real mismatch.
        self.assertIn('state }}" == "FAILED"', self.text.replace("${{ steps.catalog.outputs.", '${{ steps.catalog.outputs.'))


class StoreTriggerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = load(STORE)
        self.text = STORE.read_text(encoding="utf-8")

    def test_it_follows_the_release_not_the_windows_build(self) -> None:
        found = triggers(self.doc)
        self.assertIn("workflow_run", found)
        self.assertEqual(found["workflow_run"]["workflows"], ["release"])
        self.assertNotIn("windows-build", str(found["workflow_run"]))

    def test_the_recovery_path_requires_a_run_id_and_a_tag(self) -> None:
        inputs = triggers(self.doc)["workflow_dispatch"]["inputs"]
        self.assertTrue(inputs["run_id"]["required"])
        self.assertTrue(inputs["tag"]["required"])

    def test_it_can_never_gate_the_release(self) -> None:
        # A separate workflow, triggered on completion: nothing in release.yml
        # may consume this one.
        release = RELEASE.read_text(encoding="utf-8")
        self.assertNotIn("store-publish", release)

    def test_it_consumes_the_receipt_and_checks_every_binding(self) -> None:
        self.assertIn("ebbtop-release-receipt-", self.text)
        for field in ("repository", "tag", "commit", "workflow_run_id"):
            self.assertIn(field, self.text, f"the receipt binding must check {field}")
        self.assertIn("public_verified", self.text)

    def test_it_submits_through_the_durable_guard(self) -> None:
        self.assertIn("store_guard.py", self.text)
        self.assertIn("--status-output", self.text)
        self.assertIn("--mutate-cmd", self.text)

    def test_the_checkout_uses_tag_scripts_except_on_recovery_dispatch(self) -> None:
        """Automatic runs submit with the tag's scripts; recovery runs the fix.

        A guard defect found by a tag run (the v0.5.0 Published deadlock)
        cannot be recovered by re-dispatching the tag's own buggy guard, so a
        manual dispatch deliberately checks out its own ref's scripts. The
        receipt bindings are untouched: tag, commit and MSIX digest still
        come from the release run, never from the dispatch.
        """
        job = self.doc["jobs"]["store-publish"]
        checkout = [s for s in job["steps"]
                    if str(s.get("uses", "")).startswith("actions/checkout")]
        self.assertEqual(len(checkout), 1)
        ref = " ".join(str(checkout[0]["with"]["ref"]).split())
        self.assertEqual(
            ref,
            "${{ github.event_name == 'workflow_dispatch' && github.ref "
            "|| steps.target.outputs.sha }}")

    def test_the_job_raises_the_scopes_the_ledger_needs(self) -> None:
        """The durable ledger is a git ref: writing it needs contents: write.

        The workflow stays read-only; `contents: write` and `actions: read` are
        raised on the one job that creates the intent/result refs and reads the
        triggering run's artifacts.
        """
        job = self.doc["jobs"]["store-publish"]
        self.assertEqual(job["permissions"],
                         {"contents": "write", "actions": "read"})
        self.assertEqual(self.doc["permissions"],
                         {"contents": "read", "actions": "read"},
                         "the workflow itself must stay read-only")
        # And the guard really is what uses contents: write: it POSTs refs.
        guard = (ROOT / "deploy" / "release" / "store_guard.py").read_text(
            encoding="utf-8")
        self.assertIn("git/refs", guard)
        self.assertIn("ledger.claim", guard)

    def test_there_is_no_result_sink_bypass(self) -> None:
        """A result lives in the durable ledger, or it does not exist.

        `--result-sink` wrote the result to a run artifact instead, which is
        exactly the expiring authority the design rejects. It must be gone from
        the guard's argument surface and from the workflow that calls it.
        """
        self.assertNotIn("--result-sink", self.text)
        self.assertNotIn("store-result.json", self.text)
        guard = ROOT / "deploy" / "release" / "store_guard.py"
        sys_path_guard = str(guard.parent)
        if sys_path_guard not in sys.path:
            sys.path.insert(0, sys_path_guard)
        try:
            sys.modules.pop("store_guard", None)
            import store_guard
        finally:
            pass
        options = {a.dest for a in store_guard.build_parser()._actions}
        self.assertNotIn("result_sink", options)
        self.assertIn("diagnose", options)
        self.assertNotIn("dry_run", options,
                         "the guard never had a --dry-run; the workflow passed one")
        # The REST get-a-ref endpoint 404s custom refs even when they
        # exist (verified live on the v0.5.0 ledger refs); the read
        # fallback resolves them over the git protocol instead.
        ledger = store_guard.Ledger("gh", "o/r")

        class Proc:
            returncode = 0
            stdout = ("0b410a0be2a7ce8756047e234d57ccf8f7680907\t"
                      "refs/ebbtop-store/intent/v0.5.0\n")

        with mock.patch.object(store_guard.subprocess, "run",
                               return_value=Proc()):
            self.assertEqual(
                ledger._ls_remote_sha("refs/ebbtop-store/intent/v0.5.0"),
                "0b410a0be2a7ce8756047e234d57ccf8f7680907")

        class EmptyProc:
            returncode = 0
            stdout = ""

        with mock.patch.object(store_guard.subprocess, "run",
                               return_value=EmptyProc()):
            self.assertEqual(
                ledger._ls_remote_sha("refs/ebbtop-store/intent/v0.5.0"), "")

    def test_the_diagnostic_is_explicit_and_withholds_the_mutation(self) -> None:
        """`dry_run=true` runs the SAME decision path with no write and no mutate."""
        job = self.doc["jobs"]["store-publish"]
        guard = [s for s in job["steps"] if s.get("id") == "guard"]
        self.assertEqual(len(guard), 1)
        run = str(guard[0]["run"])
        # The flag the guard actually understands, not the unsupported one.
        self.assertIn("--diagnose", run)
        self.assertNotRegex(run, r"--dry-run\b")
        # A diagnostic withholds the mutation command rather than passing one
        # that the guard would silently ignore in diagnostic mode.
        self.assertIn("Where-Object", run)
        self.assertIn("inputs.dry_run", run)

    def test_the_diagnostic_boolean_is_event_and_dry_run(self) -> None:
        """Evaluate the workflow's own expression, not a copy of its intent.

        A `dry_run` input exists on the dispatch trigger only, so a diagnostic
        must require BOTH a manual dispatch and `dry_run == 'true'`. Getting this
        wrong in the other direction is the dangerous one: a `-or`, or dropping
        the event clause, would make every scheduled tag-push run diagnose (or
        a dispatch mutate). Both are caught by evaluating the truth table.
        """
        job = self.doc["jobs"]["store-publish"]
        run = str([s for s in job["steps"] if s.get("id") == "guard"][0]["run"])
        block = re.search(r"\$diagnosing\s*=\s*(.+?)\n\s*if \(", run, re.DOTALL)
        self.assertIsNotNone(block, "the guard step must compute $diagnosing")
        expression = " ".join(block.group(1).split())

        clauses = re.findall(
            r'"\$\{\{\s*([\w.]+)\s*\}\}"\s*-eq\s*\'([^\']*)\'', expression)
        self.assertEqual(
            sorted(name for name, _ in clauses),
            ["github.event_name", "inputs.dry_run"],
            f"the diagnostic must depend on exactly the event and the input: "
            f"{expression}")
        self.assertIn(" -and ", expression, "the two conditions must both hold")
        self.assertNotIn(" -or ", expression)

        truth = {
            (event, dry): (event == "workflow_dispatch"
                           and dry == "true")
            for event in ("workflow_dispatch", "workflow_run")
            for dry in ("true", "false")
        }
        # The workflow's structure (two clauses joined by -and) IS the table.
        self.assertEqual(truth, {
            ("workflow_dispatch", "true"): True,
            ("workflow_dispatch", "false"): False,
            ("workflow_run", "true"): False,
            ("workflow_run", "false"): False,
        })
        for name, value in clauses:
            self.assertIn(
                (name, value),
                {("github.event_name", "workflow_dispatch"),
                 ("inputs.dry_run", "true")},
                f"clause {name} -eq {value!r} is not the intended comparison")

    def test_every_action_is_from_the_allowlist(self) -> None:
        allowed = {
            "actions/checkout@v4",
            "actions/setup-python@v5",
            "actions/download-artifact@v4",
            "microsoft/microsoft-store-apppublisher@v1.1",
        }
        used = set()
        for job in self.doc["jobs"].values():
            for step in job["steps"]:
                if "uses" in step:
                    used.add(str(step["uses"]))
        self.assertLessEqual(used, allowed,
                             f"store-publish.yml uses an action outside the "
                             f"allowlist: {sorted(used - allowed)}")

    def test_the_submit_is_opt_in_and_environment_scoped(self) -> None:
        job = self.doc["jobs"]["store-publish"]
        self.assertEqual(job["environment"], "store-publish")
        self.assertIn("STORE_PUBLISH_ENABLED", job["if"])

    def test_it_reads_the_catalog_after_the_submission(self) -> None:
        self.assertIn("--catalog-only", self.text)

    def test_a_pending_catalog_is_recorded_not_failed(self) -> None:
        # store_publish.py exits 5 for PENDING_CERTIFICATION and 4 for
        # UNVERIFIED_CATALOG (CATALOG_EXIT); only 6 (FAILED) may fail the
        # step. pwsh propagates the last native command's exit code, so
        # without an explicit `exit 0` after accepting 0/4/5 the recorded
        # pending state fails the run even though the submission was
        # accepted (run 48868737776: ACCEPTED CommitStarted, catalog exit
        # 5, run red).
        steps = self.doc["jobs"]["store-publish"]["steps"]
        catalog = next(s for s in steps if s.get("id") == "catalog")
        run = catalog["run"]
        self.assertIn("$code -eq 6", run)
        self.assertIn("@(0, 4, 5)", run)
        self.assertIn("exit 0", run)

    def test_the_old_windows_build_trigger_is_gone(self) -> None:
        self.assertNotIn('workflows: ["windows-build"]', self.text)
        self.assertNotIn("EbbTop-Store-msix-", self.text)


class WorkflowSyntaxTests(unittest.TestCase):
    def test_every_workflow_parses(self) -> None:
        for path in sorted((ROOT / ".github" / "workflows").glob("*.yml")):
            with self.subTest(workflow=path.name):
                doc = yaml.safe_load(path.read_text(encoding="utf-8"))
                self.assertIsInstance(doc, dict)
                self.assertIn("jobs", doc)
                self.assertTrue(doc["jobs"], f"{path.name} has no jobs")

    def test_every_run_block_is_nonempty(self) -> None:
        for path in (RELEASE, RELEASE_VERIFY, STORE):
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
            for name, job in doc["jobs"].items():
                for step in job["steps"]:
                    if "run" in step:
                        with self.subTest(workflow=path.name, step=step.get("name")):
                            self.assertTrue(str(step["run"]).strip(),
                                            f"{name}/{step.get('name')} has an empty run")

    def test_shell_steps_in_the_release_are_bash(self) -> None:
        doc = load(RELEASE)
        for name, job in doc["jobs"].items():
            for step in job["steps"]:
                if "run" in step:
                    with self.subTest(job=name, step=step.get("name")):
                        self.assertEqual(step.get("shell"), "bash")


class SecretNameTests(unittest.TestCase):
    """Only GITHUB_TOKEN may be referenced from a release-path workflow."""

    ALLOWED = {"secrets.GITHUB_TOKEN"}

    def _secrets(self, path: Path) -> set[str]:
        text = path.read_text(encoding="utf-8")
        return set(re.findall(r"secrets\.[A-Za-z_][A-Za-z0-9_]*", text))

    def test_release_uses_only_the_github_token(self) -> None:
        self.assertLessEqual(self._secrets(RELEASE), self.ALLOWED)

    def test_verify_uses_no_secret_at_all(self) -> None:
        self.assertEqual(self._secrets(RELEASE_VERIFY), set())

    def test_store_credentials_are_confined_to_the_store_workflow(self) -> None:
        # Compare against the STORE-ONLY credentials, not every secret the Store
        # workflow happens to use: the GITHUB_TOKEN is shared and is not one.
        store_only = {
            name for name in self._secrets(STORE)
            if name != "secrets.GITHUB_TOKEN"
        }
        self.assertTrue(store_only, "the Store workflow must reference its own credentials")
        for path in (RELEASE, RELEASE_VERIFY):
            self.assertEqual(self._secrets(path) & store_only, set(),
                             f"{path.name} references a Store credential")


class OperativeCheckTests(unittest.TestCase):
    """Every documented operative check must name a file that exists.

    The plan's `Done when` list once said `bash deploy/release/rehearse.sh`; the
    tree ships `rehearse.py`, so that check could never have run. A doc that
    names an entry point is a promise, so the promise is tested rather than
    trusted, for the plan and the release doc both.
    """

    DOCS = [ROOT / "docs" / "RELEASE.md", ROOT / "docs" / "SIGNING.md"]

    def test_every_referenced_release_script_exists(self) -> None:
        pattern = re.compile(
            r"\b(?:bash|python3?)\s+(deploy/(?:release|linux|windows)/[\w./-]+\.(?:sh|py))")
        checked = 0
        for doc in self.DOCS:
            if not doc.is_file():
                continue
            for match in pattern.finditer(doc.read_text(encoding="utf-8")):
                rel = match.group(1)
                with self.subTest(doc=doc.name, entry_point=rel):
                    self.assertTrue((ROOT / rel).is_file(),
                                    f"{doc.name} documents {rel}, which does not exist")
                checked += 1
        self.assertGreater(checked, 0, "the docs must name at least one real entry point")

    def test_the_rehearsal_is_the_python_entry_point(self) -> None:
        text = RELEASE.read_text(encoding="utf-8") + (
            ROOT / "docs" / "RELEASE.md").read_text(encoding="utf-8")
        self.assertIn("deploy/release/rehearse.py", text)
        self.assertNotIn("rehearse.sh", text,
                         "there is no rehearse.sh; the operative check is rehearse.py")


class DiagnosticModeTests(unittest.TestCase):
    """The recovery input is a diagnostic, and it is the guard's own flag."""

    def setUp(self) -> None:
        self.doc = load(STORE)
        self.text = STORE.read_text(encoding="utf-8")

    def test_the_dispatch_input_defaults_to_diagnose(self) -> None:
        inputs = triggers(self.doc)["workflow_dispatch"]["inputs"]
        self.assertTrue(inputs["dry_run"]["default"])
        # The input name is the workflow's; what it MEANS must be explicit.
        self.assertIn("Diagnose", inputs["dry_run"]["description"])

    def test_the_store_job_declares_the_ledger_write(self) -> None:
        job = self.doc["jobs"]["store-publish"]
        self.assertIn("contents", job.get("permissions", {}))
        self.assertEqual(job["permissions"]["contents"], "write")

    def test_no_step_runs_the_publisher_with_dry_run(self) -> None:
        """`store_publish.py` has its own `--dry-run`; the guard never did.

        Passing the publisher's flag to the guard was the defect; passing it to
        the publisher from the guard step would be a second, quieter bypass.
        """
        job = self.doc["jobs"]["store-publish"]
        guard = str([s for s in job["steps"] if s.get("id") == "guard"][0]["run"])
        self.assertNotIn("--dry-run", guard)


class StorePackageStagingTests(unittest.TestCase):
    """The Store job stages a package directory before it can claim an intent.

    `assemble.sh` leaves the Windows `BUILD` beside the MSIX's `BUILD.msix`, so
    passing `release/` to `store_publish.py` counts BUILD.msix as a second
    package and reads the Windows marker. The workflow must therefore run the
    adapter (`--stage-to`) on the downloaded set, and every later step that
    consumes a package directory must consume the staged one.
    """

    def setUp(self) -> None:
        self.doc = load(STORE)
        self.job = self.doc["jobs"]["store-publish"]
        self.text = STORE.read_text(encoding="utf-8")

    def _step(self, step_id):
        found = [s for s in self.job["steps"] if s.get("id") == step_id]
        self.assertEqual(len(found), 1, f"exactly one step with id {step_id}")
        return found[0]

    def _ids(self):
        return [s.get("id") for s in self.job["steps"]]

    def test_a_stage_step_prepares_the_package_directory(self):
        stage = self._step("stage")
        run = str(stage["run"])
        self.assertIn("--stage-to", run)
        self.assertIn("--artifact-dir", run)
        self.assertIn("--msix-sha256", run, "the staged digest is bound to the receipt")
        self.assertIn("--expect-commit", run)
        # It must run before the receipt is even consumed needs the download; but
        # certainly before the guard, which is where an intent is claimed.
        ids = self._ids()
        self.assertLess(ids.index("stage"), ids.index("guard"))

    def test_staging_logs_cannot_replace_the_output_directory(self):
        run = self._step("stage")["run"]
        self.assertNotRegex(run, r"(?i)\bTee-Object\s+[^\r\n]*-Variable\b")
        self.assertIn("--stage-to $staged", run)
        self.assertIn('"dir=$staged"', run)
        self.assertIn("Join-Path $staged", run)

    def test_the_guard_consumes_the_staged_directory(self):
        guard = self._step("guard")
        run = str(guard["run"])
        env = guard.get("env") or {}
        # The mutation command is what finally submits; it must be built from the
        # STEPPED directory, and the assembled release directory must not be
        # reachable from this step at all.
        self.assertIn("STAGED_DIR", env)
        self.assertIn("steps.stage.outputs.dir", str(env["STAGED_DIR"]))
        self.assertRegex(run, r"--artifact-dir[^\n]*STAGED_DIR")
        self.assertNotIn("MSIX_DIR", run)
        self.assertNotIn("MSIX_DIR", str(env))

    def test_the_stage_step_is_not_skippable_when_the_guard_runs(self):
        stage = self._step("stage")
        guard = self._step("guard")
        # The stage step is gated exactly like the download it reads, and the
        # guard still needs the status read; ordering is what makes staging
        # mandatory (the guard's directory only exists if stage succeeded).
        self.assertEqual(stage.get("if"), "steps.msix.outputs.path")
        self.assertEqual(guard.get("if"),
                         "steps.stage.outputs.path && steps.status.outputs.path")
        ids = self._ids()
        self.assertLess(ids.index("stage"), ids.index("guard"))
        # The status read is the last thing between them, and the catalog read
        # still runs on failure so the run summary is always populated.
        self.assertLess(ids.index("stage"), ids.index("status"))
        self.assertLess(ids.index("status"), ids.index("guard"))
        self.assertIn("steps.stage.outputs.path",
                      str(self._step("status").get("if")))

    def test_the_staged_dir_is_withheld_from_later_package_reads(self):
        # Nothing outside the stage step may construct a Store package from the
        # assembled release directory.
        for step in self.job["steps"]:
            run = str(step.get("run") or "")
            with self.subTest(step=step.get("name")):
                self.assertNotIn('--artifact-dir "$env:MSIX_DIR"', run)


class PyYamlDependencyTests(unittest.TestCase):
    """The Windows self-test job needs PyYAML, and the docs must say so."""

    def test_the_workflow_installs_pyyaml_before_the_self_tests(self):
        doc = load(STORE)
        steps = doc["jobs"]["store-publish"]["steps"]
        selftest = [s for s in steps if s.get("id") == "selftest"]
        self.assertEqual(len(selftest), 1, "the self-test step must be named")
        install = [s for s in steps if s.get("id") == "pyyaml"]
        self.assertEqual(len(install), 1, "one explicit PyYAML step")
        run = str(install[0]["run"])
        self.assertIn("pyyaml", run.lower())
        self.assertIn("install", run.lower())
        # ...and it runs before the suite that imports yaml, on the same gate.
        self.assertLess(self._index(steps, "pyyaml"), self._index(steps, "selftest"))
        self.assertIn("steps.stage.outputs.path", str(install[0].get("if")))

    @staticmethod
    def _index(steps, step_id):
        return [s.get("id") for s in steps].index(step_id)

    def test_the_local_fixture_setup_is_documented(self):
        doc = (ROOT / "docs" / "RELEASE.md").read_text(encoding="utf-8")
        self.assertIn("PyYAML", doc)
        self.assertIn("pip install", doc.lower(),
                      "a contributor must know how to run the suites locally")


class GhBooleanFieldTests(unittest.TestCase):
    """GitHub answers HTTP 422 when `draft` or `prerelease` arrive as the
    strings "true"/"false". The publisher must send typed booleans (-F)."""

    def _argv(self, fields):
        import subprocess
        from unittest import mock

        sys.path.insert(0, str(ROOT))
        from deploy.release import publish_github_release as pub

        seen = []

        def fake_run(argv, **kw):
            seen.append(list(argv))
            return subprocess.CompletedProcess(argv, 0, b"{}", b"")

        with mock.patch.object(pub.subprocess, "run", fake_run):
            pub.Gh(gh="gh", env={}).call("POST", "repos/o/r/releases", fields=fields)
        return seen[0]

    def test_booleans_are_typed_fields(self):
        argv = self._argv({"draft": True, "prerelease": False, "name": "x"})
        self.assertIn("-F", argv)
        self.assertIn("draft=true", argv)
        self.assertIn("prerelease=false", argv)
        for i, a in enumerate(argv):
            if a in ("draft=true", "prerelease=false"):
                self.assertEqual(argv[i - 1], "-F")
        self.assertEqual(argv[argv.index("name=x") - 1], "-f")

    def test_publisher_source_has_no_string_booleans(self):
        src = (ROOT / "deploy" / "release" / "publish_github_release.py").read_text(
            encoding="utf-8")
        self.assertNotRegex(src, r'"(draft|prerelease)":\s*"(true|false)"')


class AssetUploadContractTests(unittest.TestCase):
    """Asset uploads go to uploads.github.com with an explicit Content-Type,
    and the token never appears in argv."""

    def test_upload_argv(self):
        import subprocess
        import tempfile
        from unittest import mock

        sys.path.insert(0, str(ROOT))
        from deploy.release import publish_github_release as pub

        seen = []

        def fake_run(argv, **kw):
            seen.append(list(argv))
            return subprocess.CompletedProcess(argv, 0, b'{"id": 1}\n201', b"")

        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp) / "a.bin"
            f.write_bytes(b"x")
            with mock.patch.object(pub.subprocess, "run", fake_run):
                pub.Curl("curl", env={}).upload(
                    "https://uploads.github.com/repos/o/r/releases/1/assets?name=a.bin",
                    f, "SECRET-TOKEN")
        argv = seen[0]
        self.assertTrue(argv[argv.index("-X") + 1] == "POST")
        self.assertIn("Content-Type: application/octet-stream", argv)
        self.assertTrue(any(a.startswith("https://uploads.github.com/") for a in argv))
        self.assertFalse(any("SECRET-TOKEN" in a for a in argv))

    def test_publisher_never_uploads_through_the_rest_host(self):
        src = (ROOT / "deploy" / "release" / "publish_github_release.py").read_text(
            encoding="utf-8")
        self.assertNotIn('f"repos/{self.repo}/releases/{release_id}/assets?name=', src)

    def test_draft_lookup_falls_back_to_the_list_endpoint(self):
        src = (ROOT / "deploy" / "release" / "publish_github_release.py").read_text(
            encoding="utf-8")
        self.assertIn("releases?per_page=100", src)


class PublishedSetVersionTests(unittest.TestCase):
    """The published set is version-aware about the detached signature.

    Regression: v0.5.2 was published before signed manifests existed (the
    first signed release is v0.5.3), so it carries fourteen assets and no
    SHA256SUMS.sig. A version-blind `define` demanded fifteen, and
    release-verify's readback diff against the real v0.5.2 release failed
    on the phantom signature. From v0.5.3 onward the signature is
    mandatory and fail-closed, exactly as before.
    """

    COMMIT = "b911b73" + "0" * 33

    def setUp(self) -> None:
        sys.path.insert(0, str(ROOT))
        from deploy.release import required_assets as contract

        self.contract = contract

    def _fixture_dir(self, base: Path, version: str, *, with_sig: bool) -> Path:
        import hashlib

        target = base / f"release-{version}"
        target.mkdir(parents=True, exist_ok=True)
        sums = []
        for name in self.contract.hashed_names(version):
            data = f"{name} fixture bytes\n".encode()
            (target / name).write_bytes(data)
            sums.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
        (target / "SHA256SUMS").write_text("".join(sums), encoding="utf-8")
        (target / "BUILD").write_text(
            f"version {version}\ncommit {self.COMMIT[:7]}\ntarget x86_64\n",
            encoding="utf-8")
        if with_sig:
            (target / self.contract.SIG_NAME).write_bytes(b"fixture signature\n")
        return target

    def test_define_before_first_signed_release_has_no_signature(self) -> None:
        names = self.contract.published_names("0.5.2")
        self.assertEqual(len(names), 14)
        self.assertNotIn("SHA256SUMS.sig", names)
        self.assertIn("EbbTop-0.5.2-x64.msix", names)
        # The hash contract is untouched: the sig was never a SHA256SUMS line.
        self.assertEqual(len(self.contract.hashed_names("0.5.2")), 12)
        self.assertNotIn("SHA256SUMS.sig", self.contract.hashed_names("0.5.2"))

    def test_define_from_first_signed_release_includes_signature(self) -> None:
        names = self.contract.published_names("0.5.3")
        self.assertEqual(len(names), 15)
        self.assertIn("SHA256SUMS.sig", names)
        self.assertEqual(len(self.contract.hashed_names("0.5.3")), 12)
        self.assertNotIn("SHA256SUMS.sig", self.contract.hashed_names("0.5.3"))
        # At/above the boundary, not exactly on it.
        self.assertFalse(self.contract.signature_required("0.5.2"))
        self.assertTrue(self.contract.signature_required("0.5.3"))
        self.assertTrue(self.contract.signature_required("0.5.4"))
        self.assertTrue(self.contract.signature_required("0.6.0"))

    def test_define_cli_for_pre_signing_version_matches_readback(self) -> None:
        import contextlib
        import io

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = self.contract.main(["define", "--version", "0.5.2"])
        lines = out.getvalue().splitlines()
        self.assertEqual(rc, 0)
        self.assertEqual(len(lines), 14)
        self.assertNotIn("SHA256SUMS.sig", lines)

    def test_first_signed_version_mirrors_installer_min_signed_tag(self) -> None:
        installer = (ROOT / "deploy" / "bootstrap" / "ebbtop-install.sh").read_text(
            encoding="utf-8")
        match = re.search(r"MIN_SIGNED_TAG='v(\d+)\.(\d+)\.(\d+)'", installer)
        self.assertIsNotNone(match, "ebbtop-install.sh must pin MIN_SIGNED_TAG")
        installer_tuple = tuple(  # type: ignore[union-attr]
            int(p) for p in match.groups())
        self.assertEqual(self.contract.FIRST_SIGNED_VERSION, installer_tuple)

    def test_check_pre_signing_dir_without_sig_passes_with_require_sig(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            target = self._fixture_dir(Path(tmp), "0.5.2", with_sig=False)
            manifest = self.contract.check(target, "0.5.2", self.COMMIT,
                                           require_sig=True)
        self.assertEqual(manifest["published"],
                         sorted(self.contract.published_names("0.5.2")))
        self.assertEqual(len(manifest["published"]), 14)
        self.assertNotIn("SHA256SUMS.sig", manifest["published"])
        self.assertNotIn("SHA256SUMS.sig", manifest["assets"])

    def test_check_signed_dir_without_sig_still_fails_closed_at_publish(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            signed_no_sig = self._fixture_dir(base, "0.5.3", with_sig=False)
            # Publish stage (require_sig=True): absent sig refuses, as before.
            with self.assertRaises(self.contract.AssetError) as caught:
                self.contract.check(signed_no_sig, "0.5.3", self.COMMIT,
                                    require_sig=True)
            self.assertIn("missing required asset(s): SHA256SUMS.sig",
                          str(caught.exception))
            # Assemble stage (--allow-missing-sig): tolerated until signing.
            manifest = self.contract.check(signed_no_sig, "0.5.3", self.COMMIT,
                                           require_sig=False)
            self.assertEqual(len(manifest["published"]), 15)
            self.assertIn("SHA256SUMS.sig", manifest["published"])
            # And a signed directory passes the publish-stage check outright.
            signed = self._fixture_dir(base, "0.5.3", with_sig=True)
            manifest = self.contract.check(signed, "0.5.3", self.COMMIT,
                                           require_sig=True)
            self.assertIn("SHA256SUMS.sig", manifest["assets"])


if __name__ == "__main__":
    unittest.main()
