"""Local preflight helpers for automatic EbbTop Store publishing.

Stdlib only, offline by design. The MSIX verifier and the Store CLI are
injected as paths, so tests can use fake scripts instead of Windows tooling or
Partner Center. Credential values are read from the environment and never
printed or written to disk by this module.

Success means the submission was ACCEPTED AND COMMITTED into certification,
not that it reached PUBLISHED: Store certification can take up to three
business days (Microsoft, "The app certification process for MSIX app"), so a
release tag must never wait for it. See STATUS_OUTCOMES for the vocabulary and
its mapping.
"""

from __future__ import annotations

import argparse
import email.utils
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import zipfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Mapping

TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")

# Status lines the Store CLI can print, in every form its commands use:
#
#   `Submission Status = [green]Certification[/]`   Submission/StatusCommand.cs
#   `Submission Status - [green]CommitStarted[/]`   PollSubmissionStatusAsync
#   `Submission Committed with status [green u]X[/]` Submission/PublishCommand.cs
#   `Submission Committed - Status=[green u]X[/]`   PublishAsync
#   `Current submission status: Published`          StoreBroker-style output
#
# Status details tables can repeat the word "status", so the LAST match wins.
STATUS_RE = re.compile(
    r"(?:Current submission status:\s*"
    r"|Submission Committed\s*(?:with\s+status\s*|[-=]\s*Status\s*=\s*)"
    r"|Submission Status\s*[-=]\s*)"
    r"([A-Za-z][A-Za-z_]*)",
    re.IGNORECASE,
)

# Spectre.Console markup (`[green]`, `[green u]`, `[/]`, `[link]`) and ANSI
# colour sequences both wrap the status word the CLI prints.
SPECTRE_RE = re.compile(r"\[[^\[\]]*\]")
ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")

# Submission id appears only inside the Partner Center URLs the CLI prints when
# it reports a failure or a certification report.
SUBMISSION_ID_RE = re.compile(r"/submissions/(\d{6,})")

DIGEST_RE = re.compile(r"^([0-9a-fA-F]{64})\s+(.+)$")

# Partner Center submission status values, from
# https://learn.microsoft.com/en-us/windows/uwp/monetize/get-status-for-an-app-submission
# ("None, Canceled, PendingCommit, CommitStarted, CommitFailed,
#  PendingPublication, Publishing, Published, PublishFailed, PreProcessing,
#  PreProcessingFailed, Certification, CertificationFailed, Release,
#  ReleaseFailed"), plus the documented CommitStarted -> PreProcessing or
# CommitFailed transition for a commit
# (https://learn.microsoft.com/en-us/windows/uwp/monetize/manage-app-submissions).
#
# ACCEPTED: the submission was accepted and is inside Microsoft's pipeline:
# preprocessing, certification, release or publishing. Waiting for Published
# would mean waiting up to three business days inside a release run, which is
# exactly what this wrapper must not do.
# FAILED: Microsoft ended the submission without publishing it.
# NOT_SUBMITTED: no committed submission yet (a draft or no submission at all).
# Anything not in this table is UNREADABLE and fails closed.
STATUS_OUTCOMES = {
    "commitstarted": "ACCEPTED",
    "preprocessing": "ACCEPTED",
    "certification": "ACCEPTED",
    "pendingpublication": "ACCEPTED",
    "release": "ACCEPTED",
    "publishing": "ACCEPTED",
    "published": "ACCEPTED",
    "commitfailed": "FAILED",
    "preprocessingfailed": "FAILED",
    "certificationfailed": "FAILED",
    "releasefailed": "FAILED",
    "publishfailed": "FAILED",
    "canceled": "FAILED",
    "cancelled": "FAILED",
    "none": "NOT_SUBMITTED",
    "pendingcommit": "NOT_SUBMITTED",
}

ACCEPTED = "ACCEPTED"
FAILED = "FAILED"
NOT_SUBMITTED = "NOT_SUBMITTED"
UNREADABLE = "UNREADABLE"

# Key names only. Values come from the caller's environment and are never
# echoed by this module.
CREDENTIAL_KEYS = {
    "tenant_id": "AZURE_AD_TENANT_ID",
    "seller_id": "SELLER_ID",
    "client_id": "AZURE_AD_APPLICATION_CLIENT_ID",
    "cert_path": "AZURE_AD_APPLICATION_CERT_PATH",
    "cert_password": "AZURE_AD_APPLICATION_CERT_PASSWORD",
    "secret": "AZURE_AD_APPLICATION_SECRET",
}

# The verifier is injected here so offline tests can substitute a fake script.
VERIFIER = str(Path(__file__).resolve().with_name("verify-msix.py"))
DEFAULT_PRODUCT_ID = "9PJJXH1SBQ23"
REDACTED = "<redacted>"

# Listing automation. The draft flow is the one Microsoft documents for
# release notes: `publish --noCommit` leaves a draft, `submission get`
# returns its JSON, `submission update` sends the patched JSON back, and
# `submission publish` commits it. See publish() for the full sequence.
REPO_ROOT = Path(__file__).resolve().parents[3]
DEFAULT_LISTING_SOURCE = REPO_ROOT / "docs" / "store-listing.md"
WHATS_NEW_HEADINGS = {
    "en-us": "## What's new in this version",
    "zh-cn": "### zh-CN What's new",
    "zh-tw": "### zh-TW What's new",
}
MAX_WHATS_NEW_CHARS = 1500
# The CLI takes the submission JSON as one argv element. Windows command
# lines cap at 32767 characters including every other argument, so a
# payload near the cap fails inside CreateProcess, not in our checks.
MAX_SUBMISSION_JSON_CHARS = 30000
ART_DIRS = ("docs/store-art", "docs/store-screenshots")
RAW_CONTENT_BASE = "https://github.com/Ebbwater/ebbtop/raw"
# Image slots a listing may not have yet. Existing slots are matched
# first (see _queue_listing_images); these types are added only when the
# listing has no entry of that type. Values are the CLI's own
# SubmissionImageType names.
IMAGE_ADDITIONS = {
    "en-us": [
        ("StoreLogo9x16", "docs/store-art/ebbtop-store-1440x2160-poster.png"),
        ("PromotionalArt16x9", "docs/store-art/ebbtop-store-3840x2160-hero.png"),
        ("StoreLogoSquare", "docs/store-art/ebbtop-store-1080x1080-box-art.png"),
    ],
    "zh-cn": [
        ("StoreLogo9x16", "docs/store-art/ebbtop-store-1440x2160-poster-zh-cn.png"),
        ("PromotionalArt16x9", "docs/store-art/ebbtop-store-3840x2160-hero-zh-cn.png"),
    ],
    "zh-tw": [
        ("StoreLogo9x16", "docs/store-art/ebbtop-store-1440x2160-poster-zh-tw.png"),
        ("PromotionalArt16x9", "docs/store-art/ebbtop-store-3840x2160-hero-zh-tw.png"),
    ],
}


class PublishError(Exception):
    """A local preflight gate refused the submission, or the CLI refused a call."""


def expected_version(tag: str) -> str:
    """Return the four-part MSIX Identity Version for a `vX.Y.Z` tag."""
    match = TAG_RE.fullmatch(tag)
    if match is None:
        raise PublishError(f"not a vX.Y.Z release tag: {tag!r}")
    return f"{match.group(1)}.{match.group(2)}.{match.group(3)}.0"


def strip_markup(text: str) -> str:
    """Remove Spectre markup and ANSI colour codes from CLI output."""
    return SPECTRE_RE.sub("", ANSI_RE.sub("", text))


@dataclass(frozen=True)
class StatusReading:
    """One reading of the Store CLI's submission status.

    `status` is the token as the CLI printed it (`Certification`), empty when
    no status line was found. `outcome` is one of ACCEPTED, FAILED,
    NOT_SUBMITTED, UNREADABLE.
    """

    status: str
    outcome: str

    def __str__(self) -> str:
        return f"{self.outcome} ({self.status or 'no status line'})"


def classify(status: str) -> str:
    """Map one Partner Center status token to an outcome, or UNREADABLE."""
    return STATUS_OUTCOMES.get(status.strip().lower(), UNREADABLE)


def parse_status(output: str) -> StatusReading:
    """Read the final submission status from Store CLI output.

    The last status line wins. Markup is stripped first, so a status the CLI
    colourises (`Submission Status = [green]Certification[/]`) parses. A
    token outside the Partner Center vocabulary is UNREADABLE, which callers
    must treat as failure.
    """
    matches = STATUS_RE.findall(strip_markup(output))
    if not matches:
        return StatusReading("", UNREADABLE)
    status = matches[-1]
    return StatusReading(status, classify(status))


def submission_id(output: str) -> str | None:
    """Return the submission id from a Partner Center URL in CLI output."""
    match = SUBMISSION_ID_RE.findall(strip_markup(output))
    return match[-1] if match else None


@dataclass
class CredentialSet:
    """Store credentials absent from any log line or artifact."""

    tenant_id: str = field(repr=False)
    seller_id: str = field(repr=False)
    client_id: str = field(repr=False)
    cert_path: str = field(repr=False)
    cert_password: str = field(repr=False)
    secret: str = field(repr=False)


def require_credentials(env: Mapping[str, str]) -> CredentialSet:
    """Read non-empty credentials, or fail closed before any Store call."""
    values: dict[str, str] = {}
    for field, key in CREDENTIAL_KEYS.items():
        value = env.get(key, "")
        values[field] = value if value and value.strip() else ""

    for field in ("tenant_id", "seller_id", "client_id"):
        if not values[field]:
            raise PublishError(f"missing required credential key: {CREDENTIAL_KEYS[field]}")

    has_cert_pair = bool(values["cert_path"] and values["cert_password"])
    if not has_cert_pair and not values["secret"]:
        raise PublishError(
            "missing Store credential: set "
            f"{CREDENTIAL_KEYS['cert_path']} and {CREDENTIAL_KEYS['cert_password']} "
            f"or {CREDENTIAL_KEYS['secret']}"
        )
    return CredentialSet(**values)


def read_build_marker(directory: Path) -> dict[str, str]:
    """Parse the `key value` lines of dist/msix/BUILD."""
    marker: dict[str, str] = {}
    for line in (directory / "BUILD").read_text(encoding="utf-8").splitlines():
        parts = line.split(None, 1)
        if len(parts) == 2:
            marker[parts[0]] = parts[1].strip()
    return marker


def preflight(
    artifact_dir: Path,
    tag: str,
    verifier: str,
    expect_commit: str | None = None,
) -> tuple[Path, str]:
    """Check the local artifact, then run the injected MSIX verifier.

    Fail closed on zero or multiple MSIX files, a missing BUILD marker, a
    BUILD marker naming another version or commit, a missing or mismatched
    digest line, a bad tag, or a nonzero verifier exit. `expect_commit` pins
    the commit the artifact must have been built from, which is how a package
    downloaded from another workflow run is bound to that run.

    Returns the package path and its sha256.
    """
    directory = Path(artifact_dir)
    msix_files = sorted(directory.glob("*.msix"))
    if len(msix_files) != 1:
        raise PublishError(
            f"expected exactly one .msix in {directory}, found {len(msix_files)}"
        )
    msix = msix_files[0]

    if not (directory / "BUILD").is_file():
        raise PublishError(f"missing BUILD marker in {directory}")

    version = expected_version(tag)
    marker = read_build_marker(directory)
    if marker.get("version") != tag[1:]:
        raise PublishError(
            f"BUILD names version {marker.get('version')!r}, expected {tag[1:]!r}"
        )
    if marker.get("msix") != version:
        raise PublishError(
            f"BUILD names MSIX version {marker.get('msix')!r}, expected {version!r}"
        )
    if expect_commit is not None:
        stamped = marker.get("commit", "")
        if stamped != expect_commit[:7]:
            raise PublishError(
                f"BUILD names commit {stamped!r}, expected {expect_commit[:7]!r}"
            )

    digest_file = directory / (msix.name + ".sha256")
    if not digest_file.is_file():
        raise PublishError(f"missing digest file for {msix.name}")
    match = DIGEST_RE.fullmatch(digest_file.read_text(encoding="utf-8").strip())
    if match is None:
        raise PublishError(f"malformed digest line for {msix.name}")
    digest, name = match.group(1).lower(), match.group(2)
    if name != msix.name:
        raise PublishError(f"digest line names {name!r}, expected {msix.name!r}")

    actual = hashlib.sha256(msix.read_bytes()).hexdigest()
    if digest != actual:
        raise PublishError(f"digest mismatch for {msix.name}")

    cmd = [sys.executable, verifier, str(msix), "--expect-version", version]
    try:
        result = subprocess.run(cmd, check=False)
    except OSError as e:
        raise PublishError(f"cannot run MSIX verifier: {e}") from e
    if result.returncode != 0:
        raise PublishError(f"MSIX verifier failed for {msix.name}")
    return msix, actual


def stage(
    artifact_dir: Path,
    dest: Path,
    tag: str,
    *,
    verifier: str = VERIFIER,
    expect_commit: str | None = None,
    expect_sha256: str | None = None,
) -> tuple[Path, str]:
    """Stage the Store package out of an assembled release directory.

    The release directory is not a Store package directory. `assemble.sh` puts
    the Windows `BUILD` marker and the MSIX's `BUILD.msix` in the same place, so
    handing that directory to `preflight()` finds two `.msix` files and reads the
    Windows marker's `commit x86_64` line. This adapter is the one thing between
    an assembled set and `preflight()`: it copies exactly the package, the
    package's `.sha256` sidecar, and `BUILD.msix` renamed to `BUILD` into a fresh
    private directory, checks the marker and the digest before copying anything,
    then runs the REAL preflight on the staged bytes. The preflight is mandatory,
    so a caller cannot skip it to claim a durable intent first.

    `expect_sha256` pins the digest the release receipt names: a package that
    differs from the receipt is refused here, not after an intent exists.

    Returns the staged package path and its sha256. Nothing is written when a
    check refuses.
    """
    source = Path(artifact_dir)
    dest = Path(dest)
    version = expected_version(tag)
    name = f"EbbTop-{tag[1:]}-x64.msix"

    msix_files = [p for p in sorted(source.glob("*.msix")) if p.name != "BUILD.msix"]
    if len(msix_files) != 1:
        raise PublishError(
            f"expected exactly one .msix in {source}, found {len(msix_files)}"
        )
    msix = msix_files[0]
    if msix.name != name:
        raise PublishError(
            f"the assembled set carries {msix.name!r}, expected {name!r} for {tag}"
        )

    marker = source / "BUILD.msix"
    if not marker.is_file():
        raise PublishError(f"missing BUILD.msix marker in {source}")
    # Parse the MSIX marker as bytes, in place: the digest and version checks
    # below are on the MSIX's own stamp, never the Windows BUILD beside it.
    marker_fields: dict[str, str] = {}
    for line in marker.read_text(encoding="utf-8").splitlines():
        parts = line.split(None, 1)
        if len(parts) == 2:
            marker_fields[parts[0]] = parts[1].strip()
    if not marker_fields.get("version"):
        raise PublishError(f"BUILD.msix in {source} names no version")
    if marker_fields["version"] != tag[1:]:
        raise PublishError(
            f"BUILD.msix names version {marker_fields['version']!r}, "
            f"expected {tag[1:]!r}"
        )
    stamped_msix = marker_fields.get("msix")
    if stamped_msix is not None and stamped_msix != version:
        raise PublishError(
            f"BUILD.msix names MSIX version {stamped_msix!r}, expected {version!r}"
        )
    if expect_commit is not None and marker_fields.get("commit") != expect_commit[:7]:
        raise PublishError(
            f"BUILD.msix names commit {marker_fields.get('commit')!r}, "
            f"expected {expect_commit[:7]!r}"
        )

    sidecar = source / (msix.name + ".sha256")
    if not sidecar.is_file():
        raise PublishError(f"missing digest file for {msix.name}")
    match = DIGEST_RE.fullmatch(sidecar.read_text(encoding="utf-8").strip())
    if match is None:
        raise PublishError(f"malformed digest line for {msix.name}")
    digest, named = match.group(1).lower(), match.group(2)
    if named != msix.name:
        raise PublishError(f"digest line names {named!r}, expected {msix.name!r}")
    actual = hashlib.sha256(msix.read_bytes()).hexdigest()
    if digest != actual:
        raise PublishError(f"digest mismatch for {msix.name}")
    if expect_sha256 is not None and actual != expect_sha256.lower():
        # Nothing has been claimed yet, so a package that is not the one the
        # release receipt names cannot authorise a Store submission.
        raise PublishError(
            f"the release receipt names {expect_sha256[:12]!r}, "
            f"but {msix.name} is {actual[:12]!r}"
        )

    if dest.exists():
        raise PublishError(f"{dest} already exists; the staging directory must be fresh")
    dest.parent.mkdir(parents=True, exist_ok=True)
    # Stage into a private sibling and publish it with one rename, so a refusal
    # (including the verifier's) leaves no directory behind at all.
    staging = Path(tempfile.mkdtemp(prefix=f".{dest.name}-staging-", dir=dest.parent))
    try:
        shutil.copy2(msix, staging / msix.name)
        shutil.copy2(sidecar, staging / sidecar.name)
        # The MSIX marker becomes the staged BUILD, under that exact name:
        # preflight reads `BUILD`, and the Windows marker is not copied at all.
        shutil.copy2(marker, staging / "BUILD")

        staged, staged_digest = preflight(
            staging, tag, verifier, expect_commit=expect_commit
        )
        if staged_digest != actual:
            raise PublishError(f"staged digest for {msix.name} changed during staging")
        staged.chmod(0o755)
        for member in staging.iterdir():
            member.chmod(0o644)
        os.replace(staging, dest)
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    return dest / msix.name, staged_digest


def _redact(text: str, creds: CredentialSet) -> str:
    """Replace every credential value in a line before it can be logged.

    Values are substituted longest first, so a short value that happens to be a
    substring of a longer one cannot fragment the replacement. Values shorter
    than four characters are skipped: a real credential is a GUID, a seller id
    or a path, and substituting a one-character value would rewrite every line
    into unreadable noise while revealing nothing. Live credentials that short
    do not exist, and the placeholder plan already hides every field.
    """
    values = sorted(
        {
            value
            for value in (
                creds.tenant_id,
                creds.seller_id,
                creds.client_id,
                creds.cert_path,
                creds.cert_password,
                creds.secret,
            )
            if value and len(value) >= 4
        },
        key=len,
        reverse=True,
    )
    for value in values:
        text = text.replace(value, REDACTED)
    return text


def _cli_reason(output: str, creds: CredentialSet | None) -> str:
    """Condense a failed CLI call's output into one line safe to log.

    The credential values are redacted first, so the reason can be printed
    without leaking a tenant id, a seller id, a secret or a path. A failed
    `reconfigure` is unactionable without this: the wrapper used to raise only
    the exit code, so a rejected credential looked identical to a typo in a
    flag. Last non-empty line wins because that is where msstore-cli puts the
    actual error; the whole output is kept, capped, when it is one long line.
    """
    text = _redact(output, creds) if creds is not None else output
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines:
        return "no output"
    reason = lines[-1]
    if len(reason) > 400:
        reason = reason[:397] + "..."
    return reason


def _run_cli(
    cmd: list[str], label: str, timeout: int | None = None, *, creds: CredentialSet | None = None
) -> str:
    """Run one Store CLI call, combining stdout and stderr without echoing either.

    msstore-cli writes human-readable status lines to stderr by default, so
    callers must receive both streams to parse the submission status. On a
    nonzero exit the failure carries the CLI's own last line, redacted, because
    an exit code alone cannot distinguish a bad credential from a bad flag.
    """
    try:
        # UTF-8 explicitly: the locale codepage on a Windows runner
        # (cp1252) cannot decode the zh listing text the CLI returns,
        # and undefined bytes corrupt the capture instead of failing it.
        result = subprocess.run(
            cmd, check=False, capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=timeout
        )
    except subprocess.TimeoutExpired as e:
        detail = f" after {timeout}s" if timeout is not None else ""
        raise PublishError(f"Store CLI {label} timed out{detail}") from e
    except OSError as e:
        raise PublishError(f"cannot run Store CLI {label}: {e}") from e
    combined = f"{result.stdout}\n{result.stderr}"
    if result.returncode != 0:
        raise PublishError(
            f"Store CLI {label} exited {result.returncode}: "
            f"{_cli_reason(combined, creds)}"
        )
    return combined


def _cli_argv(cli: str) -> list[str]:
    """The argv prefix that actually starts the Store CLI.

    `msstore` is a Python entry point on Linux and macOS but a *batch* shim on
    Windows (`%APPDATA%\\npm\\msstore.cmd`). A batch file can be started neither
    directly (CreateProcess answers `[WinError 193] %1 is not a valid Win32
    application`) nor through this interpreter (which would try to parse batch
    text as Python and raise SyntaxError on its first line). The supported way
    to run it from a subprocess is the command processor:

        cmd.exe /c "<path>\\msstore.cmd" <args...>

    `subprocess` quotes each list element, so a path containing spaces survives.
    Anything else — a `.exe`, or a bare name the PATH resolves — is left alone.
    """
    lowered = cli.lower()
    if os.name == "nt" and lowered.endswith((".cmd", ".bat")):
        return [os.environ.get("COMSPEC", "cmd.exe"), "/c", cli]
    return [cli]


def _reconfigure_command(cli: str, creds: CredentialSet) -> list[str]:
    """Certificate auth wins when both a certificate pair and a secret exist."""
    cmd = [
        *_cli_argv(cli),
        "reconfigure",
        "--tenantId",
        creds.tenant_id,
        "--sellerId",
        creds.seller_id,
        "--clientId",
        creds.client_id,
    ]
    if creds.cert_path and creds.cert_password:
        cmd += [
            "--certificateFilePath",
            creds.cert_path,
            "--certificatePassword",
            creds.cert_password,
        ]
    else:
        cmd += ["--clientSecret", creds.secret]
    return cmd


def _planned_commands(
    cli: str, creds: CredentialSet, msix: Path, product_id: str
) -> list[list[str]]:
    """Build the dry-run plan with credential values replaced by placeholders."""
    reconfigure = [
        cli, "reconfigure", "--tenantId", REDACTED,
        "--sellerId", REDACTED, "--clientId", REDACTED,
    ]
    if creds.cert_path and creds.cert_password:
        reconfigure += [
            "--certificateFilePath", REDACTED,
            "--certificatePassword", REDACTED,
        ]
    else:
        reconfigure += ["--clientSecret", REDACTED]
    return [
        reconfigure,
        [cli, "submission", "status", product_id],
        [cli, "publish", str(msix), "-id", product_id, "--noCommit"],
        [cli, "submission", "get", product_id],
        [cli, "submission", "update", product_id, REDACTED],
        ["<image-bundle-upload>", REDACTED],
        [cli, "submission", "get", product_id],
        [cli, "submission", "publish", product_id],
        [cli, "submission", "status", product_id],
    ]


def read_whats_new_blocks(listing_source: Path) -> dict[str, str]:
    """Extract and validate the three What's new blocks from the listing doc.

    Blocks are the fenced blocks under WHATS_NEW_HEADINGS, read the same
    way docs/store-listing.md records its own character counts. Fail
    closed on a missing section or fence, an empty block, a block over
    Partner Center's 1500-character limit, or bullet counts that differ
    between languages (the three blocks are the same bullets in the
    same order, translated).
    """
    try:
        text = Path(listing_source).read_text(encoding="utf-8")
    except OSError as e:
        raise PublishError(f"cannot read listing source {listing_source}: {e}") from e
    text = text.replace("\r\n", "\n")
    blocks: dict[str, str] = {}
    for language, heading in WHATS_NEW_HEADINGS.items():
        start = text.find(heading)
        if start < 0:
            raise PublishError(f"listing source has no {heading!r} section")
        fence = text.find("\n```", start)
        if fence < 0:
            raise PublishError(f"listing source section {heading!r} has no fenced block")
        content_start = fence + len("\n```") + 1
        end = text.find("\n```", content_start)
        if end < 0:
            raise PublishError(f"listing source section {heading!r} fenced block is unclosed")
        block = text[content_start:end]
        if not block.strip():
            raise PublishError(f"What's new block for {language} is empty")
        if len(block) > MAX_WHATS_NEW_CHARS:
            raise PublishError(
                f"What's new block for {language} is {len(block)} characters, "
                f"over Partner Center's {MAX_WHATS_NEW_CHARS} limit"
            )
        blocks[language] = block
    counts = {
        language: sum(1 for line in block.splitlines() if line.startswith("- "))
        for language, block in blocks.items()
    }
    if len(set(counts.values())) != 1 or next(iter(counts.values())) < 1:
        raise PublishError(f"What's new bullet counts differ by language: {counts}")
    return blocks


def _ci_key(mapping, name: str) -> str | None:
    """Return the actual key matching `name` case-insensitively, or None.

    The submission JSON is PascalCase (`BaseListing`, `ReleaseNotes`)
    in the CLI's own examples, but the patcher does not depend on the
    casing a given CLI version serializes.
    """
    if not isinstance(mapping, dict):
        return None
    wanted = name.lower()
    for key in mapping:
        if isinstance(key, str) and key.lower() == wanted:
            return key
    return None


def _ci_get(mapping, name: str, default=None):
    key = _ci_key(mapping, name)
    return mapping[key] if key is not None else default


def _ci_set(mapping: dict, name: str, value) -> None:
    mapping[_ci_key(mapping, name) or name] = value


def parse_submission_json(output: str) -> dict:
    """Parse the submission JSON object out of `submission get` output.

    The CLI prints human status lines around its JSON, so decoding
    starts at the first `{` rather than assuming the whole output is
    JSON. Anything else is unreadable and fails closed, because the
    patcher must never guess at a submission's contents.
    """
    start = output.find("{")
    if start < 0:
        raise PublishError("submission get returned no JSON object")
    try:
        parsed, _ = json.JSONDecoder().raw_decode(output[start:])
    except json.JSONDecodeError as e:
        raise PublishError(f"submission get returned unparsable JSON: {e}") from e
    if not isinstance(parsed, dict):
        raise PublishError("submission get returned JSON that is not an object")
    return parsed


def _preservable_price_id(submission: dict) -> str:
    """Return the submission's PriceId, or refuse the listing update.

    The submission API replaces the whole submission on update, so the
    pricing object has to go back unchanged. A missing pricing object
    is rejected by the API outright, an empty PriceId is accepted and
    silently makes the product free, and `Base` (per-market pricing)
    is rejected as a base price. All three stop the update, matching
    the CLI's own TryPreservePricing guard.
    """
    pricing = _ci_get(submission, "Pricing")
    price_id = _ci_get(pricing, "PriceId") if isinstance(pricing, dict) else None
    if (
        not isinstance(price_id, str)
        or not price_id.strip()
        or price_id.strip().lower() == "base"
    ):
        raise PublishError(
            "submission carries no preservable Pricing.PriceId "
            "(missing, empty or 'Base'); refusing to update its listings"
        )
    return price_id


def _art_index(art_root: Path) -> dict[str, str]:
    """Map lowercase art basenames to repo-relative paths under art_root."""
    root = Path(art_root)
    index: dict[str, str] = {}
    for rel_dir in ART_DIRS:
        directory = root / rel_dir
        if not directory.is_dir():
            continue
        for path in sorted(directory.iterdir()):
            if path.is_file():
                index[path.name.lower()] = f"{rel_dir}/{path.name}"
    return index


def _queue_listing_images(base_listing: dict, language: str, tag: str, art_index: dict) -> int:
    """Mark this listing's repo-backed images PendingUpload. Returns the count.

    Existing slots win: an entry whose file name (or the name with its
    `<language>_` or `<ImageType>_` prefix stripped, the two forms the
    CLI bundle preparation writes) matches a repo art file is repointed
    at that file's tag-pinned raw URL. The wrapper's bundle
    preparation then downloads PendingUpload http images into the
    upload ZIP under `<language>/<ImageType>_<name>` and rewrites the
    file name to match. Entries with no repo file are left alone, and
    poster/hero/box slots are added only when the listing has no entry
    of that type yet.
    """
    images = _ci_get(base_listing, "Images")
    if images is None:
        images = []
        _ci_set(base_listing, "Images", images)
    if not isinstance(images, list):
        raise PublishError(f"submission {language} Images is not a list")
    queued = 0
    claimed_types: set[str] = set()
    for image in images:
        if not isinstance(image, dict):
            continue
        image_type = _ci_get(image, "ImageType")
        if isinstance(image_type, str):
            claimed_types.add(image_type.lower())
        file_name = _ci_get(image, "FileName")
        if not isinstance(file_name, str) or not file_name:
            continue
        base = file_name.replace("\\", "/").rsplit("/", 1)[-1]
        candidates = [base]
        prefix = f"{language}_"
        if base.lower().startswith(prefix):
            candidates.append(base[len(prefix):])
        if "_" in base:
            candidates.append(base.split("_", 1)[1])
        for candidate in candidates:
            rel = art_index.get(candidate.lower())
            if rel:
                _ci_set(image, "FileName", f"{RAW_CONTENT_BASE}/{tag}/{rel}")
                _ci_set(image, "FileStatus", "PendingUpload")
                queued += 1
                break
    for image_type, rel in IMAGE_ADDITIONS.get(language, []):
        if image_type.lower() in claimed_types:
            continue
        if rel.rsplit("/", 1)[-1].lower() not in art_index:
            raise PublishError(f"listing image {rel} is missing from the release tree")
        images.append(
            {
                "ImageType": image_type,
                "FileName": f"{RAW_CONTENT_BASE}/{tag}/{rel}",
                "FileStatus": "PendingUpload",
            }
        )
        claimed_types.add(image_type.lower())
        queued += 1
    return queued


def patch_submission(submission: dict, blocks: dict, tag: str, art_root: Path) -> int:
    """Set each listing's ReleaseNotes and queue its images. Returns image count.

    Raises before mutating anything the caller then sends when the
    pricing cannot be preserved, a language listing or its BaseListing
    is missing, or a required addition image is absent from the tree.
    """
    _preservable_price_id(submission)
    listings = _ci_get(submission, "Listings")
    if not isinstance(listings, dict):
        raise PublishError("submission JSON has no Listings object")
    art_index = _art_index(art_root)
    queued = 0
    for language, block in blocks.items():
        key = _ci_key(listings, language)
        if key is None:
            raise PublishError(f"submission has no {language} listing")
        base = _ci_get(listings[key], "BaseListing")
        if not isinstance(base, dict):
            raise PublishError(f"submission {language} listing has no BaseListing")
        _ci_set(base, "ReleaseNotes", block)
        queued += _queue_listing_images(base, language, tag, art_index)
    return queued


def _normalize_listing_text(value) -> str:
    """Newline-normalize listing text for readback comparison.

    Partner Center may return ReleaseNotes with CRLF line endings and a
    trailing newline where the listing source uses LF and none. That is
    transport formatting, not content: the comparison stays exact on
    the normalized text, so a dropped or altered word still refuses.
    """
    if not isinstance(value, str):
        return ""
    return value.replace("\r\n", "\n").replace("\r", "\n").rstrip("\n")


def _first_difference(left: str, right: str) -> int:
    for index, (a, b) in enumerate(zip(left, right)):
        if a != b:
            return index
    return min(len(left), len(right))


def _download_image(url: str) -> bytes:
    """Fetch one PendingUpload http image for the bundle ZIP."""
    with urllib.request.urlopen(url, timeout=60) as response:
        return response.read()


def _upload_bundle(url: str, data: bytes) -> None:
    """PUT the bundle ZIP to the submission's SAS FileUploadUrl.

    Mirrors the CLI's AzureBlobManager (BlockBlob PUT, application/zip).
    The URL carries a signature: it is never printed, and a failure
    reports only the HTTP status.
    """
    request = urllib.request.Request(
        url.replace("+", "%2B"), data=data, method="PUT",
        headers={
            "Content-Type": "application/zip",
            "x-ms-blob-type": "BlockBlob",
            "x-ms-version": "2023-11-03",
            "x-ms-date": email.utils.formatdate(usegmt=True),
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=300) as response:
            response.read()
    except urllib.error.HTTPError as error:
        raise PublishError(
            f"image bundle upload failed with HTTP {error.code}") from error
    except (urllib.error.URLError, TimeoutError) as error:
        raise PublishError(
            f"image bundle upload failed ({type(error).__name__})") from error


def _prepare_image_bundle(draft: dict, msix: Path) -> bytes:
    """Mirror the CLI's PrepareBundle on the patched draft, in memory.

    Downloads each PendingUpload http image, rewrites its FileName to
    the ZIP path `<language>/<ImageType>_<leaf>` (the CLI's naming),
    and returns a ZIP holding the package at the root plus the images
    under those paths. The caller updates the submission with the
    rewritten names and PUTs this ZIP to FileUploadUrl, exactly as
    PublishAsync does after its own PrepareBundle. A second
    `publish --noCommit` cannot do this step: PublishAsync deletes
    the pending submission before creating its own, which discards
    the patched draft wholesale (observed live on v0.5.0: the
    readback came back as the live listing's old ReleaseNotes).
    """
    listings = _ci_get(draft, "Listings") or {}
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.write(msix, arcname=msix.name)
        for language, listing in listings.items():
            base = _ci_get(listing, "BaseListing") or {}
            if not isinstance(base, dict):
                continue
            for image in _ci_get(base, "Images") or []:
                if not isinstance(image, dict):
                    continue
                if str(_ci_get(image, "FileStatus") or "").lower() \
                        != "pendingupload":
                    continue
                name = str(_ci_get(image, "FileName") or "")
                if not name.lower().startswith("http"):
                    continue
                leaf = name.replace("\\", "/").rsplit("/", 1)[-1]
                leaf = leaf.split("?", 1)[0]
                image_type = str(_ci_get(image, "ImageType") or "")
                arcname = f"{language}/{image_type}_{leaf}"
                try:
                    data = _download_image(name)
                except Exception as error:
                    raise PublishError(
                        f"downloading listing image {image_type} for "
                        f"{language} failed ({type(error).__name__}); "
                        "refusing to commit") from error
                archive.writestr(arcname, data)
                _ci_set(image, "FileName", arcname)
    return buffer.getvalue()


def verify_patched_submission(submission: dict, blocks: dict, price_id: str) -> None:
    """Readback gate after the update and bundle upload, before any commit.

    Fails closed if the pricing moved, any language's ReleaseNotes do
    not match the listing source (after newline normalization), or any
    image is still PendingUpload without a bundle-local file name (the
    bundle preparation did not consume it, so committing would ship
    without that image; a bundled PendingUpload carries its
    `<language>/<ImageType>_<name>` ZIP path). A mismatch reports both lengths and the first
    differing position: the text is public listing copy, and the next
    person reconciling a refused draft needs that evidence in the log
    instead of a bare refusal.
    """
    if _preservable_price_id(submission) != price_id:
        raise PublishError("pricing changed across the listing update; refusing to commit")
    listings = _ci_get(submission, "Listings")
    if not isinstance(listings, dict):
        raise PublishError("readback submission has no Listings object; refusing to commit")
    for language, block in blocks.items():
        key = _ci_key(listings, language)
        listing = listings[key] if key is not None else None
        base = _ci_get(listing, "BaseListing") if isinstance(listing, dict) else None
        expected = _normalize_listing_text(block)
        actual = _normalize_listing_text(
            _ci_get(base, "ReleaseNotes")) if isinstance(base, dict) else ""
        if not isinstance(base, dict) or actual != expected:
            raise PublishError(
                f"readback: {language} ReleaseNotes do not match the listing "
                f"source; refusing to commit (expected {len(expected)} chars "
                f"after newline normalization, got {len(actual)}; first "
                f"difference at {_first_difference(expected, actual)})"
            )
        for image in _ci_get(base, "Images") or []:
            if not isinstance(image, dict):
                continue
            if str(_ci_get(image, "FileStatus") or "").lower() \
                    != "pendingupload":
                continue
            file_name = str(_ci_get(image, "FileName") or "")
            if not file_name.replace("\\", "/").startswith(f"{language}/"):
                raise PublishError(
                    f"readback: {language} listing still has an unbundled "
                    f"PendingUpload image ({file_name}); refusing to commit"
                )


DRY_RUN = "DRY_RUN"


@dataclass(frozen=True)
class PublishReport:
    """What the run summary and the job log state, with no credential in it."""

    tag: str
    product_id: str
    artifact: str
    digest: str
    status: StatusReading
    submission_id: str | None = None
    dry_run: bool = False
    listing_languages: tuple[str, ...] = ()
    listing_images: int = 0

    @property
    def accepted(self) -> bool:
        return not self.dry_run and self.status.outcome == ACCEPTED

    @property
    def outcome(self) -> str:
        return DRY_RUN if self.dry_run else self.status.outcome

    def lines(self) -> list[str]:
        where = f", submission {self.submission_id}" if self.submission_id else ""
        if self.dry_run:
            return [
                f"DRY_RUN submission {self.product_id}: no Store call was made",
                f"artifact {self.artifact} sha256 {self.digest}",
            ]
        return [
            f"submission {self.product_id}: {self.status.outcome} "
            f"status {self.status.status}{where}",
            f"artifact {self.artifact} sha256 {self.digest}",
            "certification is Microsoft's to finish (up to three business days); "
            "this run does not wait for PUBLISHED",
        ] + (
            [
                f"listing {self.product_id}: What's new updated for "
                f"{', '.join(self.listing_languages)}; "
                f"images re-uploaded: {self.listing_images}"
            ]
            if self.listing_languages
            else []
        )

    def summary(self) -> str:
        """Markdown block for $GITHUB_STEP_SUMMARY."""
        if self.dry_run:
            return "\n".join(
                [
                    "### Microsoft Store publish (dry run)",
                    "",
                    f"- Tag: `{self.tag}`",
                    f"- Product: `{self.product_id}`",
                    f"- Package: `{self.artifact}` (verified locally)",
                    f"- sha256: `{self.digest}`",
                    "",
                    "No Store call was made and nothing was submitted; the planned",
                    "commands are in the step log with every credential redacted.",
                    "",
                ]
            )
        rows = [
            "### Microsoft Store publish",
            "",
            f"- Tag: `{self.tag}`",
            f"- Product: `{self.product_id}`",
            f"- Package: `{self.artifact}`",
            f"- sha256: `{self.digest}`",
            f"- Submission status: `{self.status.status or 'unreadable'}` "
            f"({self.status.outcome})",
            f"- Submission id: `{self.submission_id or 'not reported by the CLI'}`",
            f"- Listing What's new: `{', '.join(self.listing_languages) or 'not updated'}`; "
            f"images re-uploaded: `{self.listing_images}`",
            "",
            "Success means the submission was accepted and committed into "
            "certification. Microsoft finishes certification and publishing "
            "(up to three business days); this job does not wait for it.",
            "",
        ]
        return "\n".join(rows)


def publish(
    artifact_dir: Path,
    tag: str,
    product_id: str,
    cli: str,
    env: Mapping[str, str],
    dry_run: bool = False,
    expect_commit: str | None = None,
    listing_source: Path | None = None,
    art_root: Path | None = None,
) -> PublishReport:
    """Gate a Store submission, commit it, and read back its status.

    Local checks run first. No Store CLI call happens when a credential is
    missing, the artifact is bad, the listing blocks are invalid, a
    submission is still open (other than this release's own uncommitted
    draft, which the draft publish recreates), or dry_run is set. The
    package first lands
    in an uncommitted draft (`publish --noCommit`); the draft's listings
    are then patched from the listing doc (What's new per language, repo
    images re-queued as PendingUpload http URLs for the CLI bundle
    preparation to download), the patch is verified by readback, and only
    then `submission publish` commits it. Any failure before the commit
    leaves the draft uncommitted. After the commit the status is read
    once: an accepted status (anything from CommitStarted through
    Published) is success, because certification takes up to three
    business days and must not be waited for. Failed, canceled and
    unreadable statuses fail closed. No retry is attempted because a
    retry can duplicate a submission.
    """
    creds = require_credentials(env)
    msix, digest = preflight(artifact_dir, tag, VERIFIER, expect_commit=expect_commit)

    if dry_run:
        print(f"DRY_RUN submission {product_id}: no Store CLI calls (credentials redacted)")
        for cmd in _planned_commands(cli, creds, msix, product_id):
            print(_redact(" ".join(cmd), creds))
        return PublishReport(
            tag, product_id, msix.name, digest, StatusReading("", UNREADABLE),
            dry_run=True,
        )

    # Local listing gate: read and validate the What's new blocks before
    # any Store call, so a broken listing doc never opens a draft.
    blocks = read_whats_new_blocks(listing_source or DEFAULT_LISTING_SOURCE)

    _run_cli(_reconfigure_command(cli, creds), "reconfigure", creds=creds)

    before = parse_status(
        _run_cli(
            [*_cli_argv(cli), "submission", "status", product_id],
            "submission status",
            creds=creds,
        )
    )
    if before.status.lower() == "pendingcommit":
        # A previous attempt of THIS release stopped after opening its
        # draft (the v0.5.0 readback refusal did exactly that), leaving
        # the submission PendingCommit instead of Published. The draft
        # is provably ours when it carries this release's package; the
        # CLI's publish deletes a pending draft before creating its
        # own, so resuming recreates it from the verified package and
        # commits nothing twice. Any other draft still refuses.
        existing = parse_submission_json(
            _run_cli(
                [*_cli_argv(cli), "submission", "get", product_id],
                "submission get",
                creds=creds,
            )
        )
        packages = _ci_get(existing, "ApplicationPackages") or []
        names = {
            str(_ci_get(package, "FileName") or "")
            for package in packages if isinstance(package, dict)
        }
        if msix.name not in names:
            raise PublishError(
                f"submission {product_id} is {before.status}; the open "
                f"draft carries {sorted(names) or 'no package'}, not this "
                f"release's {msix.name}; refusing to publish over it"
            )
        print(
            f"submission {product_id}: resuming this release's uncommitted "
            f"draft ({msix.name}); the draft publish recreates it from the "
            "verified package"
        )
    elif before.status.lower() != "published":
        raise PublishError(
            f"submission {product_id} is {before.status or 'unreadable'}; "
            "refusing to publish over an open submission"
        )
    else:
        print(f"submission {product_id}: pre-flight status {before.status}")

    # Draft flow (Microsoft's documented release-notes pattern): publish
    # with --noCommit so the package lands in a draft, patch the draft's
    # listings from the listing doc, prepare the image bundle on the
    # patched draft (download the PendingUpload http images into a ZIP
    # with the package, rewrite their names to the ZIP paths, update,
    # PUT the ZIP), verify the readback, and only then commit with
    # `submission publish`. There is deliberately no second --noCommit
    # publish: PublishAsync deletes the pending submission before
    # creating its own, which discards the patched draft (observed live
    # on v0.5.0, where the readback returned the live listing's old
    # ReleaseNotes). Any failure before the commit leaves an
    # uncommitted draft behind; nothing half-committed reaches
    # Microsoft. `msstore publish` polls only until a commit leaves
    # CommitStarted and never waits for certification.
    publish_argv = [*_cli_argv(cli), "publish", str(msix), "-id", product_id, "--noCommit"]
    _run_cli(publish_argv, "publish draft", creds=creds)
    draft = parse_submission_json(
        _run_cli(
            [*_cli_argv(cli), "submission", "get", product_id],
            "submission get",
            creds=creds,
        )
    )
    price_id = _preservable_price_id(draft)
    images_queued = patch_submission(draft, blocks, tag, art_root or REPO_ROOT)
    bundle: bytes | None = None
    if images_queued:
        bundle = _prepare_image_bundle(draft, msix)
    payload = json.dumps(draft, separators=(",", ":"), ensure_ascii=False)
    if len(payload) > MAX_SUBMISSION_JSON_CHARS:
        raise PublishError(
            f"submission JSON is {len(payload)} characters, over the "
            f"{MAX_SUBMISSION_JSON_CHARS} limit for one CLI argument; "
            "refusing to send a truncated update"
        )
    _run_cli(
        [*_cli_argv(cli), "submission", "update", product_id, payload],
        "submission update",
        creds=creds,
    )
    if bundle is not None:
        upload_url = _ci_get(draft, "FileUploadUrl")
        if not upload_url:
            raise PublishError(
                "submission carries no FileUploadUrl for the image bundle; "
                "refusing to commit")
        _upload_bundle(str(upload_url), bundle)
    readback = parse_submission_json(
        _run_cli(
            [*_cli_argv(cli), "submission", "get", product_id],
            "submission get",
            creds=creds,
        )
    )
    verify_patched_submission(readback, blocks, price_id)
    print(
        f"listing {product_id}: What's new updated for {', '.join(blocks)}; "
        f"images re-uploaded: {images_queued}"
    )
    commit_output = _run_cli(
        [*_cli_argv(cli), "submission", "publish", product_id],
        "submission publish",
        creds=creds,
    )
    commit = parse_status(commit_output)

    # The follow-up read is a second opinion, not a wait: one call, no polling.
    follow_output = _run_cli(
        [*_cli_argv(cli), "submission", "status", product_id],
        "submission status",
        creds=creds,
    )
    follow = parse_status(follow_output)

    submission = submission_id(commit_output) or submission_id(follow_output)

    if commit.outcome == FAILED or follow.outcome == FAILED:
        failed = commit if commit.outcome == FAILED else follow
        raise PublishError(
            f"submission {product_id} (id {submission or 'unknown'}) is "
            f"{failed.status}: Microsoft reported a failed submission"
        )
    if commit.outcome == ACCEPTED and follow.outcome == ACCEPTED:
        # Both readable: the follow-up read was taken later, so it is the
        # fresher state (CommitStarted -> PreProcessing -> Certification).
        reading = follow
    elif commit.outcome == ACCEPTED:
        # The CLI's post-commit read was unreadable; the commit line stands.
        reading = commit
    elif follow.outcome == ACCEPTED:
        # The commit line was unreadable, but the CLI's own post-commit read
        # reports an accepted state and the publish call exited zero.
        reading = follow
    else:
        raise PublishError(
            f"submission {product_id} is "
            f"{commit.status or 'unreadable'} (commit) / "
            f"{follow.status or 'unreadable'} (status) after commit; "
            "refusing to call this a success"
        )

    report = PublishReport(
        tag,
        product_id,
        msix.name,
        digest,
        reading,
        submission_id=submission,
        listing_languages=tuple(blocks),
        listing_images=images_queued,
    )
    for line in report.lines():
        print(line)
    return report


# ---------------------------------------------------------------------------
# Status and catalog readback
# ---------------------------------------------------------------------------
# The four states a release can be in on the Store side, kept apart on purpose.
# A product-level "Certification" cannot identify a release; only the served
# catalog version can say that THIS version is live.
LIVE = "LIVE"
PENDING_CERTIFICATION = "PENDING_CERTIFICATION"
CATALOG_FAILED = "FAILED"
UNVERIFIED_CATALOG = "UNVERIFIED_CATALOG"

CATALOG_URL = (
    "https://displaycatalog.mp.microsoft.com/v7.0/products/{product}"
    "?market=US&languages=en-us&fieldsTemplate=Details"
)
PACKAGE_FULL_NAME_RE = re.compile(
    r"^(?P<name>.+)_(?P<version>\d+\.\d+\.\d+\.\d+)_(?P<arch>[^_]+)_"
)


@dataclass(frozen=True)
class CatalogReading:
    """The served catalog version for a product, or why it could not be read."""

    state: str
    version: str = ""
    detail: str = ""

    def __str__(self) -> str:
        if self.version:
            return f"{self.state} (catalog version {self.version})"
        return f"{self.state} ({self.detail or 'no version in the catalog response'})"


def catalog_versions(payload: dict) -> list[str]:
    """Every package version the display catalog serves for a product.

    The display catalog has no stable `PackageVersion` field: it publishes the
    four-part version inside `PackageFullName` (and sometimes a dotted
    `Version`). Both shapes are read; a response with neither raises, so
    "cannot read" is never reported as "not published".
    """
    product = payload.get("Product")
    if not isinstance(product, dict):
        raise ValueError("catalog response has no Product object")
    availabilities = product.get("DisplaySkuAvailabilities")
    if availabilities is None:
        raise ValueError("catalog response has no DisplaySkuAvailabilities list")
    versions: list[str] = []
    for availability in availabilities:
        sku = (availability or {}).get("Sku") or {}
        for package in (sku.get("Properties") or {}).get("Packages") or []:
            if not isinstance(package, dict):
                continue
            full = str(package.get("PackageFullName") or "")
            match = PACKAGE_FULL_NAME_RE.match(full)
            if match:
                versions.append(match.group("version"))
                continue
            dotted = str(package.get("Version") or "")
            if re.fullmatch(r"\d+\.\d+\.\d+\.\d+", dotted):
                versions.append(dotted)
    if not versions:
        raise ValueError("catalog response carries no readable package version")
    return versions


def classify_catalog(payload: dict, version: str) -> CatalogReading:
    """Compare the served catalog version with the version this release names."""
    try:
        versions = catalog_versions(payload)
    except ValueError as e:
        return CatalogReading(UNVERIFIED_CATALOG, detail=str(e))
    partial = {tuple(v.split(".")[:3]) for v in versions if v}
    want = tuple(version.split(".")[:3])
    if want in partial:
        return CatalogReading(LIVE, version=".".join(want))
    served = ", ".join(sorted(versions))
    if any(tuple(v.split(".")[:3]) > want for v in versions):
        # A NEWER version is served: this release's receipt cannot claim it.
        return CatalogReading(
            CATALOG_FAILED,
            detail=f"catalog serves {served}, newer than {version}",
        )
    return CatalogReading(
        PENDING_CERTIFICATION,
        detail=f"catalog serves {served}, not yet {version}",
    )


def fetch_catalog(product_id: str, timeout: int = 30) -> dict:
    """Read the public display catalog. No credential, no Store API, GET only."""
    import urllib.error
    import urllib.request

    url = CATALOG_URL.format(product=product_id)
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            return json.loads(response.read().decode("utf-8"))
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as e:
        raise PublishError(f"cannot read the public display catalog: {e}") from e


def report_status(args) -> int:
    """`--check-status` / `--catalog-only`: read state, print it, change nothing."""
    if args.catalog_only:
        return report_catalog(args)

    creds = require_credentials(os.environ)
    _run_cli(_reconfigure_command(args.cli, creds), "reconfigure", creds=creds)
    reading = parse_status(
        _run_cli(
            [*_cli_argv(args.cli), "submission", "status", args.product_id],
            "submission status",
            creds=creds,
        )
    )
    # The machine-readable line the store guard consumes. The outcome is the
    # wrapper's own vocabulary (ACCEPTED / FAILED / NOT_SUBMITTED / UNREADABLE),
    # so no caller re-derives it from a status word.
    print(f"CHECK_STATUS {reading.outcome} {reading.status}".rstrip())
    if args.catalog_version:
        catalog = classify_catalog(fetch_catalog(args.product_id), args.catalog_version)
        print(f"CHECK_CATALOG {catalog.state} {catalog.version} {catalog.detail}".rstrip())
    return 0 if reading.outcome in (ACCEPTED, FAILED, NOT_SUBMITTED) else 1


def report_catalog(args) -> int:
    """Print the served catalog version for a product. Public GET, no credentials."""
    if not args.catalog_version:
        print("CATALOG FAILED: --catalog-version is required", file=sys.stderr)
        return 2
    try:
        catalog = classify_catalog(
            fetch_catalog(args.product_id), args.catalog_version
        )
    except PublishError as e:
        print(f"CATALOG UNVERIFIED_CATALOG {e}", file=sys.stderr)
        return CATALOG_EXIT[UNVERIFIED_CATALOG]
    print(f"CATALOG {catalog.state} {catalog.version} {catalog.detail}".rstrip())
    return CATALOG_EXIT[catalog.state]


# Distinct exit codes, so a workflow can branch without parsing text.
CATALOG_EXIT = {
    LIVE: 0,
    UNVERIFIED_CATALOG: 4,
    PENDING_CERTIFICATION: 5,
    CATALOG_FAILED: 6,
}


def main(argv: list[str]) -> int:
    """CLI entry point: local-only checks, then a guarded Store submission."""
    parser = argparse.ArgumentParser(description="Publish the EbbTop MSIX to the Store")
    parser.add_argument("--artifact-dir", required=False, type=Path)
    parser.add_argument(
        "--stage-to",
        default=None,
        type=Path,
        help="stage the Store package out of --artifact-dir into this fresh "
             "directory and run the preflight; no Store call",
    )
    parser.add_argument(
        "--msix-sha256",
        default=None,
        help="with --stage-to: the digest the release receipt names",
    )
    parser.add_argument("--tag", required=False)
    parser.add_argument("--product-id", default=DEFAULT_PRODUCT_ID)
    parser.add_argument("--cli", default="msstore")
    parser.add_argument(
        "--expect-commit",
        default=None,
        help="commit the package must have been built from (7-char prefix matched)",
    )
    parser.add_argument("--summary-file", default=None, type=Path)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--listing-source", default=None, type=Path)
    parser.add_argument("--art-root", default=None, type=Path)
    parser.add_argument(
        "--check-status",
        action="store_true",
        help="read the current submission status and exit; no artifact, no mutation",
    )
    parser.add_argument(
        "--catalog-only",
        action="store_true",
        help="read the public display catalog version only; no credentials",
    )
    parser.add_argument(
        "--catalog-version",
        default=None,
        help="with --check-status/--catalog-only: the served version to confirm",
    )
    args = parser.parse_args(argv)

    if args.stage_to is not None:
        # The adapter mode: no Store credential is read and no CLI is run, so a
        # staging failure can never precede (or be mistaken for) a submission.
        if not args.tag:
            print("STAGE FAILED: --tag is required", file=sys.stderr)
            return 2
        if args.artifact_dir is None:
            print("STAGE FAILED: --artifact-dir is required to stage", file=sys.stderr)
            return 2
        try:
            path, digest = stage(
                args.artifact_dir, args.stage_to, args.tag,
                expect_commit=args.expect_commit,
                expect_sha256=args.msix_sha256,
            )
        except PublishError as e:
            print(f"STAGE FAILED: {e}", file=sys.stderr)
            return 1
        print(f"STAGED {path} {digest}")
        return 0
    if args.catalog_only or args.check_status:
        return report_status(args)
    if not args.tag:
        print("PUBLISH FAILED: --tag is required", file=sys.stderr)
        return 2
    if args.artifact_dir is None:
        print("PUBLISH FAILED: --artifact-dir is required to publish", file=sys.stderr)
        return 2

    try:
        report = publish(
            args.artifact_dir,
            args.tag,
            args.product_id,
            args.cli,
            os.environ,
            dry_run=args.dry_run,
            expect_commit=args.expect_commit,
            listing_source=args.listing_source,
            art_root=args.art_root,
        )
    except PublishError as e:
        print(f"PUBLISH FAILED: {e}", file=sys.stderr)
        return 1

    if args.summary_file is not None:
        args.summary_file.write_text(report.summary(), encoding="utf-8")
    print(f"PUBLISH {report.outcome}: {report.status.status or '-'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
