"""Offline tests for the Store publish wrapper's local preflight and CLI flow."""

import contextlib
import hashlib
import io
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import deploy.windows.msix.store_publish as store_publish
from deploy.windows.msix.store_publish import (
    PublishError,
    expected_version,
    main,
    parse_status,
    preflight,
    publish,
    require_credentials,
)


class ParsingTests(unittest.TestCase):
    def test_expected_version_from_tag(self):
        self.assertEqual(expected_version("v0.3.3"), "0.3.3.0")

    def test_expected_version_refuses_bad_tag(self):
        with self.assertRaises(PublishError):
            expected_version("main")

    def test_parse_status_reads_published(self):
        self.assertEqual(
            parse_status("Retrieving Last Published Submission - Current submission status: Published"),
            "PUBLISHED",
        )

    def test_parse_status_reads_in_flight(self):
        self.assertEqual(parse_status("Current submission status: CommitStarted"), "IN_FLIGHT")

    def test_parse_status_reads_msstore_cli_format(self):
        self.assertEqual(parse_status("Submission Status = Published"), "PUBLISHED")

    def test_parse_status_unreadable_is_not_success(self):
        self.assertEqual(parse_status("no status line here"), "UNREADABLE")


class PreflightTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.verifier_log_path = self.dir / "verifier.log"

    def make_artifact(self):
        """Write one MSIX, its matching .sha256 line and a BUILD marker."""
        msix = self.dir / "EbbTop-0.3.3-x64.msix"
        payload = b"offline deterministic msix bytes"
        msix.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        (self.dir / (msix.name + ".sha256")).write_text(
            f"{digest}  {msix.name}\n", encoding="utf-8"
        )
        (self.dir / "BUILD").write_text("offline-test-build\n", encoding="utf-8")
        return msix

    def fake_verifier(self, exit_code):
        """A script that logs argv to a file and exits with ``exit_code``."""
        script = self.dir / "fake-verifier.py"
        script.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"log = Path({str(self.verifier_log_path)!r})\n"
            "with log.open('a', encoding='utf-8') as fh:\n"
            "    fh.write(' '.join(sys.argv) + '\\n')\n"
            f"raise SystemExit({int(exit_code)})\n",
            encoding="utf-8",
        )
        return str(script)

    def verifier_log(self):
        if not self.verifier_log_path.exists():
            return ""
        return self.verifier_log_path.read_text(encoding="utf-8")

    def test_preflight_calls_verifier_with_tag_version(self):
        msix = self.make_artifact()
        result = preflight(msix.parent, "v0.3.3", self.fake_verifier(0))
        self.assertEqual(result.name, "EbbTop-0.3.3-x64.msix")
        self.assertIn("--expect-version", self.verifier_log())
        self.assertIn("0.3.3.0", self.verifier_log())

    def test_preflight_refuses_verifier_failure(self):
        msix = self.make_artifact()
        with self.assertRaises(PublishError):
            preflight(msix.parent, "v0.3.3", self.fake_verifier(1))

    def test_preflight_refuses_digest_mismatch(self):
        msix = self.make_artifact()
        (msix.parent / (msix.name + ".sha256")).write_text("0" * 64 + "  x\n")
        with self.assertRaises(PublishError):
            preflight(msix.parent, "v0.3.3", self.fake_verifier(0))

    def test_preflight_refuses_multiple_msix(self):
        msix = self.make_artifact()
        (msix.parent / "EbbTop-0.3.4-x64.msix").write_bytes(b"second")
        with self.assertRaises(PublishError):
            preflight(msix.parent, "v0.3.3", self.fake_verifier(0))

    def test_require_credentials_accepts_secret_or_cert(self):
        base = {"AZURE_AD_TENANT_ID": "t", "SELLER_ID": "s", "AZURE_AD_APPLICATION_CLIENT_ID": "c"}
        self.assertEqual(require_credentials({**base, "AZURE_AD_APPLICATION_SECRET": "x"}).secret, "x")
        creds = require_credentials({**base, "AZURE_AD_APPLICATION_CERT_PATH": "p", "AZURE_AD_APPLICATION_CERT_PASSWORD": "pw"})
        self.assertEqual(creds.cert_path, "p")

    def test_require_credentials_refuses_missing(self):
        with self.assertRaises(PublishError):
            require_credentials({"AZURE_AD_TENANT_ID": "t"})

    def test_credential_set_repr_hides_all_values(self):
        creds = require_credentials({
            "AZURE_AD_TENANT_ID": "tenant-value",
            "SELLER_ID": "seller-value",
            "AZURE_AD_APPLICATION_CLIENT_ID": "client-value",
            "AZURE_AD_APPLICATION_SECRET": "secret-value",
            "AZURE_AD_APPLICATION_CERT_PATH": "cert-path-value",
            "AZURE_AD_APPLICATION_CERT_PASSWORD": "cert-password-value",
        })
        text = repr(creds)
        for value in (
            "tenant-value", "seller-value", "client-value",
            "secret-value", "cert-path-value", "cert-password-value",
        ):
            self.assertNotIn(value, text)


class PublishTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.cli_log_path = self.dir / "cli.log"
        self.state_path = self.dir / "fake-cli-state.txt"
        self.out = io.StringIO()
        self.err = io.StringIO()
        stdout_redirect = contextlib.redirect_stdout(self.out)
        stderr_redirect = contextlib.redirect_stderr(self.err)
        stdout_redirect.__enter__()
        self.addCleanup(stdout_redirect.__exit__, None, None, None)
        stderr_redirect.__enter__()
        self.addCleanup(stderr_redirect.__exit__, None, None, None)

        verifier = self.dir / "fake-verifier.py"
        verifier.write_text(
            "#!/usr/bin/env python3\n"
            "raise SystemExit(0)\n",
            encoding="utf-8",
        )
        verifier_patch = mock.patch.object(store_publish, "VERIFIER", str(verifier))
        verifier_patch.start()
        self.addCleanup(verifier_patch.stop)

    def stdout(self):
        return self.out.getvalue()

    def stderr(self):
        return self.err.getvalue()

    def env(self):
        return {
            "AZURE_AD_TENANT_ID": "tenant-value",
            "SELLER_ID": "seller-value",
            "AZURE_AD_APPLICATION_CLIENT_ID": "client-value",
            "AZURE_AD_APPLICATION_SECRET": "secret-value",
            "AZURE_AD_APPLICATION_CERT_PASSWORD": "cert-password",
        }

    def cert_env(self):
        """Both credential forms present, with a synthetic cert path."""
        env = self.env()
        env["AZURE_AD_APPLICATION_CERT_PATH"] = "cert-path-value"
        return env

    def artifact(self):
        """Write a local artifact that passes the injected fake verifier."""
        msix = self.dir / "EbbTop-0.3.3-x64.msix"
        payload = b"offline deterministic msix bytes"
        msix.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        (self.dir / (msix.name + ".sha256")).write_text(
            f"{digest}  {msix.name}\n", encoding="utf-8"
        )
        (self.dir / "BUILD").write_text("offline-test-build\n", encoding="utf-8")
        return self.dir

    def fake_cli(self, status_env):
        """A fake msstore that logs only its command and subcommand."""
        env_patch = mock.patch.dict(
            os.environ,
            {"FAKE_STATUS": "Current submission status: Published", **status_env},
        )
        env_patch.start()
        self.addCleanup(env_patch.stop)
        script = self.dir / "fake-msstore.py"
        script.write_text(
            "#!/usr/bin/env python3\n"
            "import os\n"
            "import sys\n"
            "import time\n"
            "from pathlib import Path\n"
            f"log = Path({str(self.cli_log_path)!r})\n"
            f"state = Path({str(self.state_path)!r})\n"
            "with log.open('a', encoding='utf-8') as fh:\n"
            "    fh.write(' '.join(sys.argv[1:3]) + chr(10))\n"
            "call = sys.argv[1:3]\n"
            "if call == ['submission', 'poll']:\n"
            "    time.sleep(float(os.environ.get('FAKE_POLL_SLEEP', '0')))\n"
            "    if os.environ.get('FAKE_POST_POLL_STATUS'):\n"
            "        state.write_text(os.environ['FAKE_POST_POLL_STATUS'], encoding='utf-8')\n"
            "stream = sys.stderr if os.environ.get('FAKE_STATUS_STREAM') == 'stderr' else sys.stdout\n"
            "if call == ['submission', 'status'] and state.exists():\n"
            "    print(state.read_text(encoding='utf-8'), file=stream)\n"
            "else:\n"
            "    print(os.environ.get('FAKE_STATUS', 'Current submission status: Published'), file=stream)\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        return str(script)

    def cli_log(self, fake):
        if not self.cli_log_path.exists():
            return ""
        return self.cli_log_path.read_text(encoding="utf-8")

    def test_publish_refuses_when_status_in_flight(self):
        fake = self.fake_cli({"FAKE_STATUS": "Current submission status: CommitStarted"})
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 30)
        self.assertNotIn("publish", self.cli_log(fake))

    def test_publish_requires_published_after_poll(self):
        fake = self.fake_cli({
            "FAKE_STATUS": "Current submission status: Published",
            "FAKE_POST_POLL_STATUS": "Current submission status: Failed",
        })
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 30)

    def test_publish_reads_status_from_stderr(self):
        fake = self.fake_cli({
            "FAKE_STATUS": "Submission Status = Published",
            "FAKE_STATUS_STREAM": "stderr",
        })
        status = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 30)
        self.assertEqual(status, "PUBLISHED")
        self.assertNotIn("Submission Status = Published", self.stdout() + self.stderr())

    def test_publish_refuses_when_poll_times_out(self):
        fake = self.fake_cli({
            "FAKE_STATUS": "Submission Status = Published",
            "FAKE_POLL_SLEEP": "2",
            "FAKE_POST_POLL_STATUS": "Submission Status = Published",
        })
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 1)
        log = self.cli_log(fake)
        self.assertIn("poll", log)
        self.assertEqual(log.count("submission status"), 1)
        self.assertFalse(self.state_path.exists())

    def test_publish_passes_poll_timeout_to_cli_call(self):
        calls = []

        def fake_run(cmd, **kwargs):
            calls.append((list(cmd), kwargs))
            if cmd[0] == "msstore-fake":
                return subprocess.CompletedProcess(
                    cmd, 0, "Submission Status = Published\n", ""
                )
            return subprocess.CompletedProcess(cmd, 0)

        with mock.patch.object(store_publish.subprocess, "run", side_effect=fake_run):
            status = publish(
                self.artifact(), "v0.3.3", "9PJJXH1SBQ23", "msstore-fake",
                self.env(), 7,
            )
        self.assertEqual(status, "PUBLISHED")
        poll_calls = [kwargs for cmd, kwargs in calls if cmd[1:3] == ["submission", "poll"]]
        self.assertEqual(len(poll_calls), 1)
        self.assertEqual(poll_calls[0]["timeout"], 7)

    def test_publish_success_logs_status_and_redacts_secrets(self):
        fake = self.fake_cli({"FAKE_STATUS": "Current submission status: Published"})
        status = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 30)
        self.assertEqual(status, "PUBLISHED")
        log = self.cli_log(fake)
        self.assertIn("reconfigure", log)
        self.assertIn("submission status", log)
        self.assertIn("publish", log)
        self.assertIn("poll", log)
        self.assertNotIn("secret-value", log + self.stdout() + self.stderr())
        self.assertNotIn("cert-password", log + self.stdout() + self.stderr())

    def test_publish_dry_run_makes_no_cli_calls(self):
        fake = self.fake_cli({"FAKE_STATUS": "Current submission status: Published"})
        publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 30, dry_run=True)
        self.assertEqual(self.cli_log(fake), "")
        self.assertNotIn("secret-value", self.stdout() + self.stderr())

    def test_missing_credential_fails_before_cli(self):
        fake = self.fake_cli({"FAKE_STATUS": "Current submission status: Published"})
        env = self.env()
        del env["SELLER_ID"]
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env, 30)
        self.assertEqual(self.cli_log(fake), "")

    def test_unreadable_status_fails_closed(self):
        fake = self.fake_cli({"FAKE_STATUS": "unexpected output"})
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), 30)

    def test_main_dry_run_returns_zero_without_cli_calls(self):
        fake = self.fake_cli({"FAKE_STATUS": "Current submission status: Published"})
        env_patch = mock.patch.dict(os.environ, self.env())
        env_patch.start()
        self.addCleanup(env_patch.stop)
        result = main([
            "--artifact-dir", str(self.artifact()),
            "--tag", "v0.3.3",
            "--cli", fake,
            "--dry-run",
        ])
        self.assertEqual(result, 0)
        self.assertEqual(self.cli_log(fake), "")
        self.assertIn("DRY_RUN", self.stdout())

    def test_dry_run_plan_uses_certificate_flags_when_secret_absent(self):
        fake = self.fake_cli({})
        env = self.cert_env()
        del env["AZURE_AD_APPLICATION_SECRET"]
        status = publish(
            self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env, 30, dry_run=True
        )
        self.assertEqual(status, "DRY_RUN")
        plan = self.stdout()
        self.assertIn("--certificateFilePath <redacted>", plan)
        self.assertIn("--certificatePassword <redacted>", plan)
        self.assertNotIn("--clientSecret", plan)
        self.assertEqual(self.cli_log(fake), "")
        for value in env.values():
            self.assertNotIn(value, plan + self.stderr())

    def test_dry_run_plan_prefers_certificate_over_secret(self):
        fake = self.fake_cli({})
        env = self.cert_env()
        status = publish(
            self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env, 30, dry_run=True
        )
        self.assertEqual(status, "DRY_RUN")
        plan = self.stdout()
        self.assertIn("--certificateFilePath <redacted>", plan)
        self.assertIn("--certificatePassword <redacted>", plan)
        self.assertNotIn("--clientSecret", plan)
        self.assertEqual(self.cli_log(fake), "")
        for value in env.values():
            self.assertNotIn(value, plan + self.stderr())

    def test_publish_reconfigure_prefers_certificate_over_secret(self):
        calls = []

        def capture_cli(cmd, label, timeout=None):
            calls.append(cmd)
            return "Current submission status: Published\n"

        with mock.patch.object(store_publish, "_run_cli", side_effect=capture_cli):
            status = publish(
                self.artifact(), "v0.3.3", "9PJJXH1SBQ23", "msstore-fake",
                self.cert_env(), 30,
            )
        self.assertEqual(status, "PUBLISHED")
        reconfigure = calls[0]
        self.assertEqual(reconfigure[1], "reconfigure")
        self.assertIn("--certificateFilePath", reconfigure)
        self.assertIn("--certificatePassword", reconfigure)
        self.assertNotIn("--clientSecret", reconfigure)
        for value in self.cert_env().values():
            self.assertNotIn(value, self.stdout() + self.stderr())


if __name__ == "__main__":
    unittest.main()
