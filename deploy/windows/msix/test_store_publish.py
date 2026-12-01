"""Offline tests for the Store publish wrapper's local preflight."""

import hashlib
import tempfile
import unittest
from pathlib import Path

from deploy.windows.msix.store_publish import (
    PublishError,
    expected_version,
    parse_status,
    preflight,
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


if __name__ == "__main__":
    unittest.main()
