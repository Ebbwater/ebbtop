"""Offline tests for the Store publish wrapper's local preflight and CLI flow.

The status vocabulary, the Spectre/ANSI markup and the "accepted into
certification is success" rule are all pinned here: the wrapper must never fail
a release because certification is still running (it takes up to three
business days), and must never report a failed or unreadable submission as a
success.
"""

import contextlib
import hashlib
import io
import json
import os
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

import deploy.windows.msix.store_publish as store_publish
from deploy.windows.msix.store_publish import (
    ACCEPTED,
    FAILED,
    NOT_SUBMITTED,
    STATUS_OUTCOMES,
    UNREADABLE,
    PublishError,
    classify,
    expected_version,
    main,
    parse_status,
    preflight,
    publish,
    require_credentials,
    stage,
    submission_id,
)


class ParsingTests(unittest.TestCase):
    def test_expected_version_from_tag(self):
        self.assertEqual(expected_version("v0.3.3"), "0.3.3.0")

    def test_expected_version_refuses_bad_tag(self):
        with self.assertRaises(PublishError):
            expected_version("main")

    def test_parse_status_reads_published(self):
        reading = parse_status(
            "Retrieving Last Published Submission - Current submission status: Published"
        )
        self.assertEqual((reading.status, reading.outcome), ("Published", ACCEPTED))

    def test_parse_status_reads_msstore_status_command_format(self):
        reading = parse_status("Submission Status = Published")
        self.assertEqual((reading.status, reading.outcome), ("Published", ACCEPTED))

    def test_parse_status_reads_msstore_poll_format(self):
        # PollSubmissionStatusAsync prints "Submission Status - <status>".
        reading = parse_status("Submission Status - Certification")
        self.assertEqual((reading.status, reading.outcome), ("Certification", ACCEPTED))

    def test_parse_status_reads_commit_line_from_publish_command(self):
        reading = parse_status("Submission Committed with status CommitStarted")
        self.assertEqual(
            (reading.status, reading.outcome), ("CommitStarted", ACCEPTED)
        )

    def test_parse_status_reads_commit_line_with_equals(self):
        reading = parse_status("Submission Committed - Status=CommitStarted")
        self.assertEqual(
            (reading.status, reading.outcome), ("CommitStarted", ACCEPTED)
        )

    def test_parse_status_strips_spectre_colour_markup(self):
        # Submission/StatusCommand.cs prints MarkupLine($"Submission Status =
        # [green]{status}[/]").
        reading = parse_status("Submission Status = [green]Certification[/]")
        self.assertEqual((reading.status, reading.outcome), ("Certification", ACCEPTED))

    def test_parse_status_strips_spectre_underline_markup(self):
        reading = parse_status("Submission Committed with status [green u]CommitStarted[/]")
        self.assertEqual(
            (reading.status, reading.outcome), ("CommitStarted", ACCEPTED)
        )

    def test_parse_status_strips_ansi_colour_codes(self):
        reading = parse_status("\x1b[32mSubmission Status = PreProcessing\x1b[0m")
        self.assertEqual((reading.status, reading.outcome), ("PreProcessing", ACCEPTED))

    def test_parse_status_last_line_wins(self):
        output = "\n".join(
            [
                "Submission Status - CommitStarted",
                "Submission Status - PreProcessing",
                "Submission Status - [green]Certification[/]",
            ]
        )
        self.assertEqual(parse_status(output).status, "Certification")

    def test_parse_status_unreadable_is_not_success(self):
        reading = parse_status("no status line here")
        self.assertEqual((reading.status, reading.outcome), ("", UNREADABLE))

    def test_parse_status_unknown_token_fails_closed(self):
        reading = parse_status("Submission Status = SomethingNew")
        self.assertEqual((reading.status, reading.outcome), ("SomethingNew", UNREADABLE))

    def test_parse_status_ignores_status_details_table_words(self):
        # The details tables contain the word "status"; only the prefixed line
        # is a status reading.
        reading = parse_status(
            "Submission Status = Certification\n"
            "Submission Errors\n"
            "Code  Details\n"
            "InvalidState  Submission status cannot be changed\n"
        )
        self.assertEqual(reading.status, "Certification")

    def test_submission_id_from_partner_center_url(self):
        output = (
            "Submission has failed. Please see "
            "https://partner.microsoft.com/dashboard/products/9PJJXH1SBQ23"
            "/submissions/1152921504621243610"
        )
        self.assertEqual(submission_id(output), "1152921504621243610")

    def test_submission_id_absent(self):
        self.assertIsNone(submission_id("Submission Status = Published"))


class VocabularyTests(unittest.TestCase):
    """Every status the Partner Center submission API documents is mapped."""

    DOCUMENTED = [
        # https://learn.microsoft.com/en-us/windows/uwp/monetize/
        #   get-status-for-an-app-submission  (status values)
        "None",
        "Canceled",
        "PendingCommit",
        "CommitStarted",
        "CommitFailed",
        "PendingPublication",
        "Publishing",
        "Published",
        "PublishFailed",
        "PreProcessing",
        "PreProcessingFailed",
        "Certification",
        "CertificationFailed",
        "Release",
        "ReleaseFailed",
    ]

    ACCEPTED_STATUSES = [
        # The commit was accepted and the submission is inside Microsoft's
        # pipeline. None of these may be treated as a failure.
        "CommitStarted",
        "PreProcessing",
        "Certification",
        "PendingPublication",
        "Release",
        "Publishing",
        "Published",
    ]

    FAILED_STATUSES = [
        "CommitFailed",
        "PreProcessingFailed",
        "CertificationFailed",
        "ReleaseFailed",
        "PublishFailed",
        "Canceled",
        # British spelling seen in some console output; same meaning.
        "Cancelled",
    ]

    NOT_SUBMITTED_STATUSES = ["None", "PendingCommit"]

    def test_every_documented_status_is_mapped(self):
        for status in self.DOCUMENTED:
            self.assertIn(
                status.lower(), STATUS_OUTCOMES, f"{status} is not mapped"
            )

    def test_no_extra_status_is_mapped(self):
        self.assertEqual(
            set(STATUS_OUTCOMES),
            {status.lower() for status in self.DOCUMENTED}
            | {status.lower() for status in ["Cancelled"]},
        )

    def test_accepted_statuses(self):
        for status in self.ACCEPTED_STATUSES:
            self.assertEqual(classify(status), ACCEPTED, status)

    def test_failed_statuses(self):
        for status in self.FAILED_STATUSES:
            self.assertEqual(classify(status), FAILED, status)

    def test_not_submitted_statuses(self):
        for status in self.NOT_SUBMITTED_STATUSES:
            self.assertEqual(classify(status), NOT_SUBMITTED, status)

    def test_unknown_status_is_unreadable(self):
        for status in ("", "InProgress", "Queued", "0"):
            self.assertEqual(classify(status), UNREADABLE, status)

    def test_markup_does_not_change_any_status(self):
        for status in self.DOCUMENTED:
            marked = f"Submission Status = [green]{status}[/]"
            self.assertEqual(
                parse_status(marked).outcome, classify(status), status
            )


class PreflightTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.verifier_log_path = self.dir / "verifier.log"

    def make_artifact(self, tag="v0.3.3", commit="abc1234"):
        """Write one MSIX, its matching .sha256 line and a BUILD marker."""
        version = tag[1:]
        msix = self.dir / f"EbbTop-{version}-x64.msix"
        payload = b"offline deterministic msix bytes"
        msix.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        (self.dir / (msix.name + ".sha256")).write_text(
            f"{digest}  {msix.name}\n", encoding="utf-8"
        )
        (self.dir / "BUILD").write_text(
            "\n".join(
                [
                    f"version {version}",
                    f"msix {version}.0",
                    "identity Ebbwater.EbbTop",
                    "publisher CN=32700780-5AAE-4D15-A591-B49543B86C16",
                    "feature store",
                    f"commit {commit}",
                ]
            )
            + "\n",
            encoding="utf-8",
        )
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
        path, digest = preflight(msix.parent, "v0.3.3", self.fake_verifier(0))
        self.assertEqual(path.name, "EbbTop-0.3.3-x64.msix")
        self.assertEqual(digest, hashlib.sha256(path.read_bytes()).hexdigest())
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

    def test_preflight_refuses_build_naming_another_version(self):
        msix = self.make_artifact()
        (msix.parent / "BUILD").write_text(
            "version 0.3.2\nmsix 0.3.2.0\ncommit abc1234\n", encoding="utf-8"
        )
        with self.assertRaises(PublishError):
            preflight(msix.parent, "v0.3.3", self.fake_verifier(0))

    def test_preflight_refuses_build_naming_another_commit(self):
        msix = self.make_artifact(commit="deadbee")
        with self.assertRaises(PublishError):
            preflight(msix.parent, "v0.3.3", self.fake_verifier(0), expect_commit="abc1234")

    def test_preflight_accepts_matching_commit(self):
        msix = self.make_artifact(commit="abc1234")
        preflight(msix.parent, "v0.3.3", self.fake_verifier(0), expect_commit="abc1234def")

    def test_preflight_refuses_dirty_build_commit(self):
        # A package built from a dirty tree is not the tagged bytes.
        msix = self.make_artifact(commit="abc1234-dirty")
        with self.assertRaises(PublishError):
            preflight(msix.parent, "v0.3.3", self.fake_verifier(0), expect_commit="abc1234")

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
    """The fake CLI answers per subcommand, so publish and status differ."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.cli_log_path = self.dir / "cli.log"
        self.out = io.StringIO()
        self.err = io.StringIO()
        stdout_redirect = contextlib.redirect_stdout(self.out)
        stderr_redirect = contextlib.redirect_stderr(self.err)
        stdout_redirect.__enter__()
        self.addCleanup(stdout_redirect.__exit__, None, None, None)
        stderr_redirect.__enter__()
        self.addCleanup(stderr_redirect.__exit__, None, None, None)

        # Bundle preparation downloads listing images and PUTs the ZIP
        # to the submission's SAS URL; both are stubbed here so no test
        # touches the network, and uploads are captured for assertion.
        self.bundle_uploads: list[bytes] = []
        download_patch = mock.patch.object(
            store_publish, "_download_image", return_value=b"fake-image")
        download_patch.start()
        self.addCleanup(download_patch.stop)
        upload_patch = mock.patch.object(
            store_publish, "_upload_bundle",
            side_effect=lambda url, data: self.bundle_uploads.append(data))
        upload_patch.start()
        self.addCleanup(upload_patch.stop)

        verifier = self.dir / "fake-verifier.py"
        verifier.write_text(
            "#!/usr/bin/env python3\n"
            "raise SystemExit(0)\n",
            encoding="utf-8",
        )
        verifier_patch = mock.patch.object(store_publish, "VERIFIER", str(verifier))
        verifier_patch.start()
        self.addCleanup(verifier_patch.stop)

        self.submission_fixture_path = self.dir / "submission-fixture.json"
        self.submission_state_path = self.dir / "submission-state.json"
        self.write_submission_fixture()

    def submission_fixture(self):
        """A draft submission JSON shaped like the CLI's model output."""

        def listing(image_name):
            return {
                "BaseListing": {
                    "Title": "EbbTop",
                    "Description": "old description",
                    "ReleaseNotes": "old notes",
                    "Images": [
                        {
                            "Id": "img-1",
                            "ImageType": "Screenshot",
                            "FileName": image_name,
                            "FileStatus": "Uploaded",
                        }
                    ],
                }
            }

        en = listing("ebbtop-store-1366x768-dashboard.png")
        en["BaseListing"]["Images"].append(
            {
                "Id": "img-2",
                "ImageType": "StoreLogo9x16",
                "FileName": "ebbtop-store-1440x2160-poster.png",
                "FileStatus": "Uploaded",
            }
        )
        return {
            "Id": "1152921504621243610",
            "Pricing": {"PriceId": "Free"},
            "FileUploadUrl": "https://fake.invalid/fileupload?se=2099",
            "Listings": {
                "en-us": en,
                "zh-cn": listing("ebbtop-store-1366x768-dashboard-zh-cn.png"),
                "zh-tw": listing("ebbtop-store-1366x768-dashboard-zh-tw.png"),
            },
            "ApplicationPackages": [
                {"FileName": "EbbTop-0.3.3-x64.msix", "FileStatus": "Uploaded"}
            ],
        }

    def write_submission_fixture(self, data=None):
        payload = data if data is not None else self.submission_fixture()
        self.submission_fixture_path.write_text(
            json.dumps(payload), encoding="utf-8"
        )
        self.submission_state_path.unlink(missing_ok=True)
        return payload

    def listing_tree(self, blocks=None):
        """A temp repo tree: listing doc plus the art files the patcher needs."""
        root = self.dir / "listing-tree"
        art = root / "docs" / "store-art"
        shots = root / "docs" / "store-screenshots"
        art.mkdir(parents=True, exist_ok=True)
        shots.mkdir(parents=True, exist_ok=True)
        for name in (
            "ebbtop-store-1366x768-dashboard.png",
            "ebbtop-store-1366x768-dashboard-zh-cn.png",
            "ebbtop-store-1366x768-dashboard-zh-tw.png",
        ):
            (shots / name).write_bytes(b"png")
        for name in (
            "ebbtop-store-1440x2160-poster.png",
            "ebbtop-store-1440x2160-poster-zh-cn.png",
            "ebbtop-store-1440x2160-poster-zh-tw.png",
            "ebbtop-store-3840x2160-hero.png",
            "ebbtop-store-3840x2160-hero-zh-cn.png",
            "ebbtop-store-3840x2160-hero-zh-tw.png",
            "ebbtop-store-1080x1080-box-art.png",
        ):
            (art / name).write_bytes(b"png")
        merged = {
            "en-us": "New since 0.3.2: two things.\n\n- One. First bullet.\n- Two. Second bullet.",
            "zh-cn": "New since 0.3.2: x.\n\n- 甲。第一。\n- 乙。第二。",
            "zh-tw": "New since 0.3.2: y.\n\n- 甲。第一。\n- 乙。第二。",
        }
        if blocks:
            merged.update(blocks)
        doc = root / "docs" / "store-listing.md"
        doc.write_text(
            f"### zh-CN What's new\n\n```\n{merged['zh-cn']}\n```\n\n"
            f"### zh-TW What's new\n\n```\n{merged['zh-tw']}\n```\n\n"
            f"## What's new in this version\n\n```\n{merged['en-us']}\n```\n",
            encoding="utf-8",
        )
        return doc, root, merged

    def publish_with_listing(self, fake, blocks=None):
        source, root, expected = self.listing_tree(blocks)
        report = publish(
            self.artifact(),
            "v0.3.3",
            "9PJJXH1SBQ23",
            fake,
            self.env(),
            listing_source=source,
            art_root=root,
        )
        return report, expected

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
        (self.dir / "BUILD").write_text(
            "version 0.3.3\nmsix 0.3.3.0\nidentity Ebbwater.EbbTop\n"
            "publisher CN=32700780-5AAE-4D15-A591-B49543B86C16\n"
            "feature store\ncommit abc1234\n",
            encoding="utf-8",
        )
        return self.dir

    def fake_cli(self, status_env, publish_exit=0):
        """A fake msstore whose answers are keyed by subcommand.

        FAKE_PRE_STATUS      answer to the pre-flight `submission status`
        FAKE_PUBLISH_STATUS  answer to `publish` (the commit line)
        FAKE_POST_STATUS     answer to the `submission status` after publish
        FAKE_STATUS          fallback for any of the three
        """
        defaults = {"FAKE_STATUS": "Submission Status = Published"}
        # Windows omits an empty variable from a child's environment, so the
        # fake cannot tell "set to empty" from "absent". Record the empty
        # keys explicitly, which survives on every platform.
        merges = {**defaults, **status_env}
        merges["FAKE_EMPTY_KEYS"] = ",".join(
            k for k, v in status_env.items() if v == ""
        )
        env_patch = mock.patch.dict(os.environ, merges)
        env_patch.start()
        self.addCleanup(env_patch.stop)
        script = self.dir / "fake-msstore.py"
        script.write_text(
            "#!/usr/bin/env python3\n"
            "import json\n"
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"log = Path({str(self.cli_log_path)!r})\n"
            f"state = Path({str(self.submission_state_path)!r})\n"
            f"fixture = Path({str(self.submission_fixture_path)!r})\n"
            "sub = sys.argv[1] if len(sys.argv) > 1 else ''\n"
            "action = sys.argv[2] if len(sys.argv) > 2 else ''\n"
            "with log.open('a', encoding='utf-8') as fh:\n"
            "    fh.write(' '.join([sub, action]) + chr(10))\n"
            "log_lines = log.read_text(encoding='utf-8').splitlines() if log.exists() else []\n"
            "publish_calls = sum(1 for line in log_lines if line.startswith('publish '))\n"
            "was_published = publish_calls > 0 or 'submission publish' in log_lines\n"
            "stream = sys.stderr if os.environ.get('FAKE_STATUS_STREAM') == 'stderr' else sys.stdout\n"
            "fallback = os.environ.get('FAKE_STATUS', 'Submission Status = Published')\n"
            "def answer(key):\n"
            "    # A key the test set to '' means print nothing. Windows drops\n"
            "    # empty variables from a child's environment, so absence has to\n"
            "    # be distinguishable from emptiness by an explicit marker.\n"
            "    if os.environ.get('FAKE_EMPTY_KEYS', '').find(key) >= 0:\n"
            "        return ''\n"
            "    return os.environ.get(key, fallback)\n"
            "if sub == 'submission' and action == 'get':\n"
            "    stale = os.environ.get('FAKE_GET_STALE') == '1'\n"
            "    source = fixture if stale or not state.exists() else state\n"
            # Write UTF-8 bytes: a Windows console codepage (cp1252) cannot
            # encode the zh listing text print() would emit. The wrapper
            # decodes CLI output as UTF-8, as it does for the real CLI.
            "    sys.stdout.buffer.write(source.read_bytes() + b'\\n')\n"
            "elif sub == 'submission' and action == 'update':\n"
            "    if len(sys.argv) < 5:\n"
            "        print('update without a JSON argument', file=sys.stderr)\n"
            "        raise SystemExit(2)\n"
            "    state.write_text(sys.argv[4], encoding='utf-8')\n"
            "    print('ok', file=stream)\n"
            "elif sub == 'submission' and action == 'publish':\n"
            "    msg = answer('FAKE_PUBLISH_STATUS')\n"
            "    if msg:\n"
            "        print(msg, file=stream)\n"
            "elif sub == 'publish':\n"
            "    if publish_calls >= 2 and state.exists():\n"
            "        data = json.loads(state.read_text(encoding='utf-8'))\n"
            "        for lang, listing in (data.get('Listings') or {}).items():\n"
            "            base = (listing or {}).get('BaseListing') or {}\n"
            "            for img in base.get('Images') or []:\n"
            "                if img.get('FileStatus') == 'PendingUpload':\n"
            "                    leaf = str(img.get('FileName', '')).rsplit('/', 1)[-1]\n"
            "                    img['FileName'] = lang + '/' + str(img.get('ImageType', '')) + '_' + leaf\n"
            "                    img['FileStatus'] = 'Uploaded'\n"
            "        state.write_text(json.dumps(data), encoding='utf-8')\n"
            "    if '--noCommit' in sys.argv or '-nc' in sys.argv:\n"
            "        print('ok', file=stream)\n"
            "    else:\n"
            "        msg = answer('FAKE_PUBLISH_STATUS')\n"
            "        if msg:\n"
            "            print(msg, file=stream)\n"
            f"    raise SystemExit({int(publish_exit)})\n"
            "elif sub == 'submission' and action == 'status':\n"
            "    key = 'FAKE_POST_STATUS' if was_published else 'FAKE_PRE_STATUS'\n"
            "    print(answer(key), file=stream)\n"
            "else:\n"
            "    print('ok', file=stream)\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        return self.launcher(script)

    def fake_failing_cli(self, subcommand, message, exit_code=1, action=""):
        """A fake msstore that fails one subcommand with a real-looking error.

        The 0.4.2 publish died at `reconfigure`, a path no fixture exercised:
        the existing fakes only fail `publish`. This one writes the message to
        stderr (where msstore-cli writes its errors) and exits nonzero for the
        named subcommand, succeeding everywhere else.
        """
        script = self.dir / "fake-msstore-fail.py"
        script.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            f"FAIL_ON = {subcommand!r}\n"
            f"FAIL_ACTION = {action!r}\n"
            f"MESSAGE = {message!r}\n"
            f"EXIT = {int(exit_code)}\n"
            "sub = sys.argv[1] if len(sys.argv) > 1 else ''\n"
            "action_argv = sys.argv[2] if len(sys.argv) > 2 else ''\n"
            "if sub == FAIL_ON and (not FAIL_ACTION or action_argv == FAIL_ACTION):\n"
            "    print(MESSAGE, file=sys.stderr)\n"
            "    raise SystemExit(EXIT)\n"
            "print('Submission Status = Published')\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        return self.launcher(script)

    def launcher(self, script):
        """The CLI path a test hands to the wrapper, shaped like the real one.

        The fakes are `.py` files made executable, which Linux and macOS start
        from a shebang. On Windows that fails twice over: CreateProcess cannot
        start a `.py`, and it cannot start the `.cmd` shim either ('not a valid
        Win32 application'). So the Windows fake is a `.cmd`, exactly like the
        real `msstore.cmd`, and the wrapper`_cli_argv` decides how to start it.
        The tests therefore exercise the same code path on both platforms.
        """
        if os.name != "nt":
            return str(script)
        shim = self.dir / "fake-cli-shim.py"
        shim.write_text(
            "import runpy, sys\n"
            f"sys.argv[0] = {str(script)!r}\n"
            f"runpy.run_path({str(script)!r}, run_name='__main__')\n",
            encoding="utf-8",
        )
        cmd = self.dir / "fake-msstore.cmd"
        cmd.write_text(
            f'@"{sys.executable}" "{shim}" %*\r\n', encoding="utf-8"
        )
        return str(cmd)

    def cli_log(self):
        if not self.cli_log_path.exists():
            return ""
        return self.cli_log_path.read_text(encoding="utf-8")

    def reset_cli_state(self):
        """Forget earlier calls, so a subtest's pre-flight read is the first."""
        self.cli_log_path.unlink(missing_ok=True)
        self.submission_state_path.unlink(missing_ok=True)

    # --- pre-flight gates -------------------------------------------------

    def test_publish_refuses_when_status_in_flight(self):
        fake = self.fake_cli({"FAKE_PRE_STATUS": "Submission Status = CommitStarted"})
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertNotIn("publish\n", self.cli_log())

    def test_publish_refuses_when_preflight_status_unreadable(self):
        fake = self.fake_cli({"FAKE_PRE_STATUS": "unexpected output"})
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertNotIn("publish\n", self.cli_log())

    def test_missing_credential_fails_before_cli(self):
        fake = self.fake_cli({})
        env = self.env()
        del env["SELLER_ID"]
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env)
        self.assertEqual(self.cli_log(), "")

    # --- the success rule: accepted into certification is success ---------

    def test_certification_after_commit_is_success(self):
        # The defect this pins: certification takes up to three business days,
        # so requiring PUBLISHED here made the first real tag time out.
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status [green u]CommitStarted[/]",
            "FAKE_POST_STATUS": "Submission Status = [green]Certification[/]",
        })
        report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertTrue(report.accepted)
        self.assertEqual(report.status.status, "Certification")
        self.assertIn("ACCEPTED", self.stdout())

    def test_each_accepted_status_is_success(self):
        for status in VocabularyTests.ACCEPTED_STATUSES:
            with self.subTest(status=status):
                self.reset_cli_state()
                fake = self.fake_cli({
                    "FAKE_PRE_STATUS": "Submission Status = Published",
                    "FAKE_PUBLISH_STATUS": f"Submission Committed with status {status}",
                    "FAKE_POST_STATUS": f"Submission Status = {status}",
                })
                report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
                self.assertEqual(report.status.outcome, ACCEPTED)

    def test_preprocessing_after_commit_is_success_even_if_status_unreadable(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status PreProcessing",
            "FAKE_POST_STATUS": "Error!",
        })
        report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertTrue(report.accepted)

    def test_commit_line_unreadable_but_status_accepted_is_success(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "",
            "FAKE_POST_STATUS": "Submission Status = PreProcessing",
        })
        report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertEqual(report.status.status, "PreProcessing")

    def test_no_poll_command_is_ever_run(self):
        # `msstore submission poll` waits for PUBLISHED; the wrapper must never
        # call it (that is what timed every real tag out).
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = Certification",
        })
        publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertNotIn("poll", self.cli_log())

    # --- failure handling -------------------------------------------------

    def test_each_failed_status_fails_closed(self):
        for status in VocabularyTests.FAILED_STATUSES:
            with self.subTest(status=status):
                self.reset_cli_state()
                fake = self.fake_cli({
                    "FAKE_PRE_STATUS": "Submission Status = Published",
                    "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
                    "FAKE_POST_STATUS": f"Submission Status = {status}",
                })
                with self.assertRaises(PublishError):
                    publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())

    def test_failed_commit_line_fails_closed(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed - Status=CommitFailed",
            "FAKE_POST_STATUS": "Submission Status = CommitFailed",
        })
        with self.assertRaises(PublishError) as raised:
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertIn("CommitFailed", str(raised.exception))

    def test_publish_cli_error_fails_closed(self):
        fake = self.fake_cli(
            {"FAKE_PRE_STATUS": "Submission Status = Published"}, publish_exit=1
        )
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())

    # --- the failure reason survives, without the credential --------------
    #
    # The 0.4.2 publish failed with only "Store CLI reconfigure exited 1" in the
    # log, because _run_cli dropped the output it had already captured. A
    # rejected credential and a mistyped flag were therefore indistinguishable.
    # These pin both halves: the reason reaches the message, and no credential
    # value rides along with it.

    def test_reconfigure_failure_carries_the_cli_reason(self):
        """A refused reconfigure must say why, not just the exit code."""
        fake = self.fake_failing_cli(
            "reconfigure",
            "Error: invalid client secret provided. AADSTS7000215",
        )
        with self.assertRaises(PublishError) as caught:
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        message = str(caught.exception)
        self.assertIn("reconfigure", message)
        self.assertIn("exited 1", message)
        self.assertIn("AADSTS7000215", message)

    def test_reconfigure_failure_redacts_every_credential(self):
        """The reason must not carry a tenant id, seller id, client id or secret."""
        fake = self.fake_failing_cli(
            "reconfigure", "Error: bad request from tenant-value seller-value"
        )
        env = self.env()
        with self.assertRaises(PublishError) as caught:
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env)
        message = str(caught.exception)
        for value in env.values():
            self.assertNotIn(value, message)
        self.assertIn("<redacted>", message)

    def test_reconfigure_failure_is_logged_redacted_to_stderr(self):
        """The entry point prints the reason, and still prints no credential."""
        fake = self.fake_failing_cli(
            "reconfigure", "Error: invalid client secret provided"
        )
        env = self.env()
        self.artifact()
        with mock.patch.dict(os.environ, env), \
                contextlib.redirect_stdout(self.out), \
                contextlib.redirect_stderr(self.err):
            code = store_publish.main(
                [
                    "--artifact-dir", str(self.dir),
                    "--tag", "v0.3.3",
                    "--product-id", "9PJJXH1SBQ23",
                    "--cli", fake,
                ]
            )
        self.assertEqual(code, 1)
        combined = self.stdout() + self.stderr()
        self.assertIn("PUBLISH FAILED", combined)
        self.assertIn("invalid client secret provided", combined)
        for value in env.values():
            self.assertNotIn(value, combined)

    def test_timeout_still_names_the_label(self):
        """A timeout keeps its own message: no output to redact or report."""
        def boom(cmd, label, timeout=None, *, creds=None):
            raise PublishError(f"Store CLI {label} timed out after 30s")

        with mock.patch.object(store_publish, "_run_cli", side_effect=boom):
            with self.assertRaises(PublishError) as caught:
                publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", "msstore", self.env())
        self.assertIn("timed out", str(caught.exception))

    def test_unreadable_status_after_commit_fails_closed(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "",
            "FAKE_POST_STATUS": "Error!",
        })
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())

    def test_not_submitted_after_commit_fails_closed(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Status = PendingCommit",
            "FAKE_POST_STATUS": "Submission Status = PendingCommit",
        })
        with self.assertRaises(PublishError):
            publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())

    # --- output, summary, redaction ---------------------------------------

    def test_publish_reads_status_from_stderr(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = [green]Certification[/]",
            "FAKE_STATUS_STREAM": "stderr",
        })
        report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertEqual(report.status.status, "Certification")

    def test_summary_reports_status_and_submission_id(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": (
                "Submission Committed with status CommitStarted\n"
                "see https://partner.microsoft.com/dashboard/products/"
                "9PJJXH1SBQ23/submissions/1152921504621243610"
            ),
            "FAKE_POST_STATUS": "Submission Status = Certification",
        })
        report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertEqual(report.submission_id, "1152921504621243610")
        summary = report.summary()
        self.assertIn("Certification", summary)
        self.assertIn("1152921504621243610", summary)
        self.assertIn(report.digest, summary)
        self.assertIn("does not wait for", summary)

    def test_success_logs_status_and_redacts_secrets(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = Certification",
        })
        report = publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env())
        self.assertTrue(report.accepted)
        log = self.cli_log()
        self.assertIn("reconfigure", log)
        self.assertIn("submission status", log)
        self.assertIn("publish", log)
        self.assertNotIn("secret-value", log + self.stdout() + self.stderr())
        self.assertNotIn("cert-password", log + self.stdout() + self.stderr())

    # --- dry run ----------------------------------------------------------

    def test_publish_dry_run_makes_no_cli_calls(self):
        fake = self.fake_cli({})
        publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(), dry_run=True)
        self.assertEqual(self.cli_log(), "")
        self.assertNotIn("secret-value", self.stdout() + self.stderr())

    def test_dry_run_plan_uses_certificate_flags_when_secret_absent(self):
        fake = self.fake_cli({})
        env = self.cert_env()
        del env["AZURE_AD_APPLICATION_SECRET"]
        publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env, dry_run=True)
        plan = self.stdout()
        self.assertIn("--certificateFilePath <redacted>", plan)
        self.assertIn("--certificatePassword <redacted>", plan)
        self.assertNotIn("--clientSecret", plan)
        self.assertNotIn("poll", plan)
        self.assertEqual(self.cli_log(), "")
        for value in env.values():
            self.assertNotIn(value, plan + self.stderr())

    def test_dry_run_plan_prefers_certificate_over_secret(self):
        fake = self.fake_cli({})
        env = self.cert_env()
        publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env, dry_run=True)
        plan = self.stdout()
        self.assertIn("--certificateFilePath <redacted>", plan)
        self.assertNotIn("--clientSecret", plan)
        for value in env.values():
            self.assertNotIn(value, plan + self.stderr())

    # --- listing automation (draft flow) -----------------------------------

    def test_listing_update_patches_notes_and_images_then_commits(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = Certification",
        })
        report, expected = self.publish_with_listing(fake)
        self.assertTrue(report.accepted)
        self.assertEqual(report.listing_languages, ("en-us", "zh-cn", "zh-tw"))
        state = json.loads(self.submission_state_path.read_text(encoding="utf-8"))
        self.assertEqual(state["Pricing"]["PriceId"], "Free")
        for language, block in expected.items():
            self.assertEqual(
                state["Listings"][language]["BaseListing"]["ReleaseNotes"], block
            )
        en_images = state["Listings"]["en-us"]["BaseListing"]["Images"]
        by_type = {}
        for img in en_images:
            by_type.setdefault(img["ImageType"], []).append(img)
        # Existing screenshot slot re-uploaded through the bundle rewrite:
        # the wrapper's bundle preparation rewrites the name to its ZIP
        # path and the image stays PendingUpload for ingestion to consume
        # from the uploaded bundle.
        self.assertTrue(
            by_type["Screenshot"][0]["FileName"].startswith("en-us/Screenshot_")
        )
        self.assertEqual(by_type["Screenshot"][0]["FileStatus"], "PendingUpload")
        self.assertEqual(len(self.bundle_uploads), 1)
        bundle_names = zipfile.ZipFile(
            io.BytesIO(self.bundle_uploads[0])).namelist()
        self.assertIn("EbbTop-0.3.3-x64.msix", bundle_names)
        self.assertIn(
            "en-us/Screenshot_ebbtop-store-1366x768-dashboard.png",
            bundle_names)
        # Existing poster slot kept, not duplicated by the addition pass.
        self.assertEqual(len(by_type["StoreLogo9x16"]), 1)
        self.assertIn(
            "1440x2160-poster.png", by_type["StoreLogo9x16"][0]["FileName"]
        )
        # Hero slot added (the fixture has no PromotionalArt16x9 entry).
        self.assertEqual(len(by_type["PromotionalArt16x9"]), 1)
        self.assertIn(
            "3840x2160-hero.png", by_type["PromotionalArt16x9"][0]["FileName"]
        )
        # en: screenshot + poster + hero + box; zh: screenshot + poster + hero.
        self.assertEqual(report.listing_images, 10)
        log = self.cli_log()
        self.assertIn("submission get", log)
        self.assertIn("submission update", log)
        self.assertIn("submission publish", log)
        # Exactly one draft publish: a second `publish --noCommit` would
        # delete the patched pending submission and recreate it from the
        # live listing (PublishAsync), discarding the patch.
        self.assertEqual(
            sum(1 for line in log.splitlines() if line.startswith("publish ")), 1
        )

    def test_listing_gate_refuses_long_block_before_any_cli_call(self):
        fake = self.fake_cli({})
        long_block = "- One.\n" + "x" * 1500
        with self.assertRaises(PublishError):
            self.publish_with_listing(fake, blocks={"en-us": long_block})
        self.assertEqual(self.cli_log(), "")

    def test_listing_gate_refuses_bullet_mismatch_before_any_cli_call(self):
        fake = self.fake_cli({})
        with self.assertRaises(PublishError):
            self.publish_with_listing(
                fake, blocks={"zh-cn": "- Only. One bullet."}
            )
        self.assertEqual(self.cli_log(), "")

    def test_unpreservable_pricing_refuses_before_commit(self):
        data = self.submission_fixture()
        data["Pricing"]["PriceId"] = "Base"
        self.write_submission_fixture(data)
        fake = self.fake_cli({})
        with self.assertRaises(PublishError) as caught:
            self.publish_with_listing(fake)
        self.assertIn("PriceId", str(caught.exception))
        self.assertNotIn("submission update", self.cli_log())
        self.assertNotIn("submission publish", self.cli_log())

    def test_readback_mismatch_refuses_commit(self):
        fake = self.fake_cli({
            "FAKE_GET_STALE": "1",
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = Certification",
        })
        with self.assertRaises(PublishError) as caught:
            self.publish_with_listing(fake)
        self.assertIn("readback", str(caught.exception))
        self.assertNotIn("submission publish", self.cli_log())

    def _readback_submission(self, notes):
        return {
            "Pricing": {"PriceId": "Free"},
            "Listings": {
                "en-us": {"BaseListing": {"ReleaseNotes": notes, "Images": []}}
            },
        }

    def test_readback_newline_formatting_is_not_a_mismatch(self):
        # Partner Center may return CRLF endings and a trailing newline
        # where the listing source has LF and none (v0.5.0 live run,
        # 2026-12-11: the byte-for-byte gate refused an otherwise exact
        # readback and no submission committed). Formatting must pass;
        # content must still match exactly.
        block = "New since 0.4.4: highlights.\n\n- One. First bullet.\n- Two."
        store_publish.verify_patched_submission(
            self._readback_submission(block.replace("\n", "\r\n") + "\r\n"),
            {"en-us": block}, "Free")

    def test_pending_commit_own_draft_resumes(self):
        # A stopped attempt of this release leaves its draft
        # PendingCommit (the v0.5.0 readback refusal did). When the
        # draft carries this release's package, the draft publish
        # recreates it from the verified package and the commit
        # proceeds; nothing was ever committed by the stopped attempt.
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = PendingCommit",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = Certification",
        })
        report, _expected = self.publish_with_listing(fake)
        self.assertTrue(report.accepted)
        self.assertIn("resuming this release's uncommitted draft",
                      self.stdout())

    def test_pending_commit_foreign_draft_refuses(self):
        data = self.submission_fixture()
        data["ApplicationPackages"][0]["FileName"] = "EbbTop-0.9.9-x64.msix"
        self.write_submission_fixture(data)
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = PendingCommit",
        })
        with self.assertRaises(PublishError) as caught:
            self.publish_with_listing(fake)
        self.assertIn("refusing to publish over it", str(caught.exception))
        self.assertNotIn("--noCommit", self.cli_log())
        self.assertNotIn("submission publish", self.cli_log())

    def test_readback_content_mismatch_reports_evidence(self):
        block = "New since 0.4.4: highlights.\n\n- One. First bullet."
        with self.assertRaises(PublishError) as caught:
            store_publish.verify_patched_submission(
                self._readback_submission("old notes"),
                {"en-us": block}, "Free")
        message = str(caught.exception)
        self.assertIn("ReleaseNotes do not match", message)
        self.assertIn(f"expected {len(block)} chars", message)
        self.assertIn("got 9;", message)
        self.assertIn("first difference at 0", message)

    def test_submission_get_failure_fails_closed(self):
        fake = self.fake_failing_cli(
            "submission", "Error: get exploded", action="get"
        )
        source, root, _ = self.listing_tree()
        with self.assertRaises(PublishError) as caught:
            publish(
                self.artifact(),
                "v0.3.3",
                "9PJJXH1SBQ23",
                fake,
                self.env(),
                listing_source=source,
                art_root=root,
            )
        self.assertIn("submission get", str(caught.exception))
        self.assertIn("get exploded", str(caught.exception))

    def test_dry_run_plan_shows_the_draft_flow(self):
        fake = self.fake_cli({})
        publish(
            self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, self.env(),
            dry_run=True,
        )
        plan = self.stdout()
        self.assertIn("--noCommit", plan)
        self.assertIn("submission get", plan)
        self.assertIn("submission update", plan)
        self.assertIn("submission publish", plan)
        self.assertNotIn("poll", plan)
        self.assertEqual(self.cli_log(), "")

    def test_cli_argv_runs_a_windows_shim_through_the_interpreter(self):
        """A `.cmd` cannot be started by CreateProcess; it must go via Python.

        This is the second half of the 0.4.2 lesson. The publish job runs on
        windows-latest, where npm installs `msstore.cmd`, and
        `subprocess.run(["...\\msstore.cmd", ...])` answers
        `[WinError 193] %1 is not a valid Win32 application`. The first fix
        launched a `.cmd` and failed for exactly that reason, visible in the
        store-publish log.
        """
        real = os.name
        try:
            os.name = "nt"
            # Run through the command processor: Python cannot parse a
            # .cmd as source (SyntaxError), and CreateProcess cannot start it.
            self.assertEqual(
                store_publish._cli_argv(r"C:\npm\msstore.cmd"),
                [os.environ.get("COMSPEC", "cmd.exe"), "/c", r"C:\npm\msstore.cmd"],
            )
            self.assertEqual(
                store_publish._cli_argv(r"C:\npm\MSSTORE.CMD")[1:],
                ["/c", r"C:\npm\MSSTORE.CMD"],
            )
            # A real executable, or a bare name the PATH resolves, is left alone.
            self.assertEqual(store_publish._cli_argv(r"C:\npm\msstore.exe"),
                             [r"C:\npm\msstore.exe"])
            self.assertEqual(store_publish._cli_argv("msstore"), ["msstore"])
        finally:
            os.name = real

    def test_cli_argv_is_untouched_off_windows(self):
        real = os.name
        try:
            os.name = "posix"
            self.assertEqual(store_publish._cli_argv("msstore"), ["msstore"])
            self.assertEqual(
                store_publish._cli_argv("/usr/local/bin/msstore"),
                ["/usr/local/bin/msstore"],
            )
        finally:
            os.name = real

    def test_reconfigure_argv_starts_with_the_cli_path(self):
        """The reconfigure command carries the CLI prefix, not a bare name."""
        real = os.name
        try:
            os.name = "nt"
            creds = store_publish.require_credentials(self.env())
            argv = store_publish._reconfigure_command(r"C:\npm\msstore.cmd", creds)
            self.assertEqual(argv[1:4], ["/c", r"C:\npm\msstore.cmd", "reconfigure"])
            self.assertIn("--tenantId", argv)
        finally:
            os.name = real

    def test_publish_reconfigure_prefers_certificate_over_secret(self):
        calls = []
        stored = {}

        def capture_cli(cmd, label, timeout=None, *, creds=None):
            calls.append(cmd)
            if cmd[1:3] == ["submission", "status"]:
                # First read is the pre-flight gate (needs PUBLISHED); the
                # second is the post-commit read (needs an accepted status).
                count = sum(1 for c in calls if c[1:3] == ["submission", "status"])
                return (
                    "Submission Status = Published\n"
                    if count == 1
                    else "Submission Status = Certification\n"
                )
            if cmd[1:3] == ["submission", "get"]:
                return json.dumps(stored.get("submission") or self.submission_fixture())
            if cmd[1:3] == ["submission", "update"]:
                stored["submission"] = json.loads(cmd[4])
                return ""
            if cmd[1:3] == ["submission", "publish"]:
                return "Submission Committed with status CommitStarted\n"
            if cmd[1] == "publish":
                # (Bundle preparation is stubbed in setUp; this branch only
                # answers the single draft publish.)
                if stored.get("submission") is not None:
                    for listing in stored["submission"]["Listings"].values():
                        for img in listing["BaseListing"].get("Images") or []:
                            if img.get("FileStatus") == "PendingUpload":
                                img["FileStatus"] = "Uploaded"
                return "Submission Committed with status CommitStarted\n"
            return ""

        with mock.patch.object(store_publish, "_run_cli", side_effect=capture_cli):
            report = publish(
                self.artifact(), "v0.3.3", "9PJJXH1SBQ23", "msstore-fake",
                self.cert_env(),
            )
        self.assertTrue(report.accepted)
        reconfigure = calls[0]
        self.assertEqual(reconfigure[1], "reconfigure")
        self.assertIn("--certificateFilePath", reconfigure)
        self.assertIn("--certificatePassword", reconfigure)
        self.assertNotIn("--clientSecret", reconfigure)
        for value in self.cert_env().values():
            self.assertNotIn(value, self.stdout() + self.stderr())

    # --- entry point ------------------------------------------------------

    def test_short_credential_values_do_not_fragment_the_plan(self):
        # A one-character credential would otherwise be substituted into every
        # word of the printed plan. Values that short are not real credentials;
        # the plan is printed from placeholders, so nothing leaks either way.
        fake = self.fake_cli({})
        env = self.env()
        env["AZURE_AD_TENANT_ID"] = "t"
        env["SELLER_ID"] = "s"
        env["AZURE_AD_APPLICATION_CLIENT_ID"] = "c"
        env["AZURE_AD_APPLICATION_SECRET"] = "x"
        publish(self.artifact(), "v0.3.3", "9PJJXH1SBQ23", fake, env, dry_run=True)
        plan = self.stdout()
        self.assertIn("reconfigure --tenantId <redacted>", plan)
        self.assertIn("publish", plan)
        self.assertNotIn("<reda<redacted>ted>", plan)

    def test_main_dry_run_returns_zero_without_cli_calls(self):
        fake = self.fake_cli({})
        summary_path = self.dir / "summary.md"
        env_patch = mock.patch.dict(os.environ, self.env())
        env_patch.start()
        self.addCleanup(env_patch.stop)
        result = main([
            "--artifact-dir", str(self.artifact()),
            "--tag", "v0.3.3",
            "--cli", fake,
            "--summary-file", str(summary_path),
            "--dry-run",
        ])
        self.assertEqual(result, 0)
        self.assertEqual(self.cli_log(), "")
        self.assertIn("DRY_RUN", self.stdout())
        # A dry run must never claim a submission: the summary says so and
        # carries no status.
        text = summary_path.read_text(encoding="utf-8")
        self.assertIn("dry run", text)
        self.assertIn("No Store call was made", text)
        self.assertNotIn("Submission status:", text)
        self.assertNotIn("ACCEPTED", text)

    def test_main_writes_the_summary_file(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = [green]Certification[/]",
        })
        summary_path = self.dir / "summary.md"
        env_patch = mock.patch.dict(os.environ, self.env())
        env_patch.start()
        self.addCleanup(env_patch.stop)
        result = main([
            "--artifact-dir", str(self.artifact()),
            "--tag", "v0.3.3",
            "--cli", fake,
            "--expect-commit", "abc1234",
            "--summary-file", str(summary_path),
        ])
        self.assertEqual(result, 0)
        text = summary_path.read_text(encoding="utf-8")
        self.assertIn("Certification", text)
        self.assertIn("ACCEPTED", text)
        self.assertIn("sha256", text)

    def test_main_returns_nonzero_on_failure(self):
        fake = self.fake_cli({
            "FAKE_PRE_STATUS": "Submission Status = Published",
            "FAKE_PUBLISH_STATUS": "Submission Committed with status CommitStarted",
            "FAKE_POST_STATUS": "Submission Status = CertificationFailed",
        })
        env_patch = mock.patch.dict(os.environ, self.env())
        env_patch.start()
        self.addCleanup(env_patch.stop)
        result = main([
            "--artifact-dir", str(self.artifact()),
            "--tag", "v0.3.3",
            "--cli", fake,
        ])
        self.assertEqual(result, 1)
        self.assertIn("PUBLISH FAILED", self.stderr())


class StageStoreArtifactTests(unittest.TestCase):
    """The workflow submits a staged directory, never the assembled release one.

    An assembled release directory holds the Windows BUILD next to the MSIX's
    BUILD.msix, so `store_publish.preflight` counted BUILD.msix as a second
    package and read the Windows marker. The adapter must stage exactly the
    package, its digest sidecar, and BUILD.msix AS BUILD into a fresh private
    directory, and it must run the real preflight before anything can claim a
    durable intent.
    """

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.src = self.root / "release"
        self.src.mkdir()
        self.out = self.root / "store-package"
        self.verifier_log = self.root / "verifier.log"

    def payload(self, version="0.5.0", commit="b911b73"):
        msix = self.src / f"EbbTop-{version}-x64.msix"
        data = b"staged msix bytes\n"
        msix.write_bytes(data)
        digest = hashlib.sha256(data).hexdigest()
        (self.src / (msix.name + ".sha256")).write_text(
            f"{digest}  {msix.name}\n", encoding="utf-8")
        (self.src / "BUILD.msix").write_text(
            f"version {version}\nmsix {version}.0\nidentity Ebbwater.EbbTop\n"
            f"commit {commit}\n", encoding="utf-8")
        # The real assembled set also carries the Windows BUILD. Its presence is
        # the finding: it must never be the marker the Store package is read for.
        (self.src / "BUILD").write_text(
            f"version {version}\ncommit {commit}\ntarget x86_64\n", encoding="utf-8")
        return msix, data, digest

    def verifier(self, code=0):
        script = self.root / "fake-verifier.py"
        script.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"log = Path({str(self.verifier_log)!r})\n"
            "with log.open('a', encoding='utf-8') as fh:\n"
            "    fh.write(' '.join(sys.argv) + '\\n')\n"
            f"raise SystemExit({code})\n",
            encoding="utf-8",
        )
        return str(script)

    def test_it_stages_exactly_the_package_sidecar_and_msix_marker(self):
        msix, data, digest = self.payload()
        path, got = stage(self.src, self.out, "v0.5.0", verifier=self.verifier(),
                          expect_commit="b911b73" + "0" * 33)
        self.assertEqual(path.name, msix.name)
        self.assertEqual(got, digest)
        self.assertEqual(sorted(p.name for p in self.out.iterdir()),
                         sorted(["BUILD", msix.name, msix.name + ".sha256"]))
        # BUILD is the MSIX marker, not the Windows one assembled beside it.
        build = (self.out / "BUILD").read_text(encoding="utf-8")
        self.assertIn("msix 0.5.0.0", build)
        self.assertNotIn("target x86_64", build)
        self.assertEqual((self.out / msix.name).read_bytes(), data)
        # The real preflight ran, on the staged directory, and the verifier was
        # the injected one so this test stays offline.
        self.assertIn("--expect-version", self.verifier_log.read_text(encoding="utf-8"))

    def test_it_refuses_a_missing_msix_marker(self):
        self.payload()
        (self.src / "BUILD.msix").unlink()
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0))
        self.assertIn("BUILD.msix", str(caught.exception))
        self.assertFalse(self.out.exists(), "a refusal must stage nothing")

    def test_it_refuses_a_malformed_msix_marker(self):
        self.payload()
        (self.src / "BUILD.msix").write_text("this is not a build marker\n",
                                             encoding="utf-8")
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0))
        self.assertIn("version", str(caught.exception))
        self.assertFalse(self.out.exists())

    def test_it_refuses_a_second_package(self):
        self.payload()
        (self.src / "EbbTop-0.4.9-x64.msix").write_bytes(b"older package\n")
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0))
        self.assertIn("exactly one .msix", str(caught.exception))
        self.assertFalse(self.out.exists())

    def test_it_refuses_a_package_named_for_another_version(self):
        self.payload()
        (self.src / "EbbTop-0.5.0-x64.msix").rename(
            self.src / "EbbTop-0.5.1-x64.msix")
        sidecar = self.src / "EbbTop-0.5.1-x64.msix.sha256"
        (self.src / "EbbTop-0.5.0-x64.msix.sha256").rename(sidecar)
        sidecar.write_text(sidecar.read_text().replace("EbbTop-0.5.0-x64.msix",
                                                      "EbbTop-0.5.1-x64.msix"),
                           encoding="utf-8")
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0))
        self.assertIn("EbbTop-0.5.0-x64.msix", str(caught.exception))
        self.assertFalse(self.out.exists())

    def test_it_refuses_a_wrong_digest_sidecar(self):
        self.payload()
        (self.src / "EbbTop-0.5.0-x64.msix.sha256").write_text(
            "0" * 64 + "  EbbTop-0.5.0-x64.msix\n", encoding="utf-8")
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0))
        self.assertIn("digest mismatch", str(caught.exception))
        self.assertFalse(self.out.exists())

    def test_it_refuses_a_digest_that_differs_from_the_receipt(self):
        _msix, _data, digest = self.payload()
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0),
                  expect_sha256="f" * 64)
        self.assertIn("receipt", str(caught.exception))
        self.assertFalse(self.out.exists())
        # And the receipt's digest, when it is the right one, is accepted.
        path, got = stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0),
                          expect_sha256=digest)
        self.assertEqual(got, digest)

    def test_it_refuses_a_verifier_failure_before_staging(self):
        self.payload()
        with self.assertRaises(PublishError):
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(1))
        self.assertFalse(self.out.exists())

    def test_it_refuses_an_existing_destination(self):
        self.payload()
        self.out.mkdir()
        (self.out / "stale").write_bytes(b"stale\n")
        with self.assertRaises(PublishError) as caught:
            stage(self.src, self.out, "v0.5.0", verifier=self.verifier(0))
        self.assertIn("fresh", str(caught.exception))
        self.assertEqual([p.name for p in self.out.iterdir()], ["stale"])


if __name__ == "__main__":
    unittest.main()
