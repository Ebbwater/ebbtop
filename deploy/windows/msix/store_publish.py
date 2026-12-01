"""Local preflight helpers for automatic EbbTop Store publishing.

Stdlib only, offline by design. The MSIX verifier and the Store CLI are
injected as paths, so tests can use fake scripts instead of Windows tooling or
Partner Center. Credential values are read from the environment and never
printed or written to disk by this module.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Mapping

TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
STATUS_RE = re.compile(
    r"(?:Current submission status:\s*|Submission Status\s*=\s*)([A-Za-z]+)",
    re.IGNORECASE,
)
DIGEST_RE = re.compile(r"^([0-9a-fA-F]{64})\s+(.+)$")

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
DEFAULT_CLI = "msstore"
DEFAULT_POLL_TIMEOUT_S = 1200
REDACTED = "<redacted>"


class PublishError(Exception):
    """A local preflight gate refused the submission."""


def expected_version(tag: str) -> str:
    """Return the four-part MSIX Identity Version for a `vX.Y.Z` tag."""
    match = TAG_RE.fullmatch(tag)
    if match is None:
        raise PublishError(f"not a vX.Y.Z release tag: {tag!r}")
    return f"{match.group(1)}.{match.group(2)}.{match.group(3)}.0"


def parse_status(output: str) -> str:
    """Read the final submission status from Store CLI output.

    Both `Current submission status: <status>` and the msstore-cli format
    `Submission Status = <status>` are accepted; the last matching line wins.
    A missing, failed, canceled or otherwise unrecognized status is never
    reported as success.
    """
    matches = STATUS_RE.findall(output)
    if not matches:
        return "UNREADABLE"
    status = matches[-1].lower()
    if status == "published":
        return "PUBLISHED"
    if status == "failed":
        return "FAILED"
    if status in ("canceled", "cancelled"):
        return "CANCELED"
    return "IN_FLIGHT"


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


def preflight(artifact_dir: Path, tag: str, verifier: str) -> Path:
    """Check the local artifact, then run the injected MSIX verifier.

    Fail closed on zero or multiple MSIX files, a missing BUILD marker, a
    missing or mismatched digest line, a bad tag, or a nonzero verifier exit.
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

    cmd = [sys.executable, verifier, str(msix), "--expect-version", expected_version(tag)]
    try:
        result = subprocess.run(cmd, check=False)
    except OSError as e:
        raise PublishError(f"cannot run MSIX verifier: {e}") from e
    if result.returncode != 0:
        raise PublishError(f"MSIX verifier failed for {msix.name}")
    return msix


def _redact(text: str, creds: CredentialSet) -> str:
    """Replace every credential value in a line before it can be logged."""
    for value in (
        creds.tenant_id,
        creds.seller_id,
        creds.client_id,
        creds.cert_path,
        creds.cert_password,
        creds.secret,
    ):
        if value:
            text = text.replace(value, REDACTED)
    return text


def _run_cli(cmd: list[str], label: str, timeout: int | None = None) -> str:
    """Run one Store CLI call, combining stdout and stderr without echoing either.

    msstore-cli writes human-readable status lines to stderr by default, so
    callers must receive both streams to parse the submission status.
    """
    try:
        result = subprocess.run(
            cmd, check=False, capture_output=True, text=True, timeout=timeout
        )
    except subprocess.TimeoutExpired as e:
        detail = f" after {timeout}s" if timeout is not None else ""
        raise PublishError(f"Store CLI {label} timed out{detail}") from e
    except OSError as e:
        raise PublishError(f"cannot run Store CLI {label}: {e}") from e
    if result.returncode != 0:
        raise PublishError(f"Store CLI {label} exited {result.returncode}")
    return f"{result.stdout}\n{result.stderr}"


def _reconfigure_command(cli: str, creds: CredentialSet) -> list[str]:
    """Certificate auth wins when both a certificate pair and a secret exist."""
    cmd = [
        cli,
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
        [cli, "publish", str(msix), "-id", product_id],
        [cli, "submission", "poll", product_id],
        [cli, "submission", "status", product_id],
    ]


def publish(
    artifact_dir: Path,
    tag: str,
    product_id: str,
    cli: str,
    env: Mapping[str, str],
    poll_timeout_s: int,
    dry_run: bool = False,
) -> str:
    """Gate a Store submission and poll it to PUBLISHED, or fail closed.

    Local checks run first. No Store CLI call happens when a credential is
    missing, the artifact is bad, a submission is still in flight, or dry_run
    is set. Failed, canceled and unreadable statuses are never reported as
    success. No retry is attempted because a retry can duplicate a submission.
    """
    creds = require_credentials(env)
    msix = preflight(artifact_dir, tag, VERIFIER)

    if dry_run:
        print(f"DRY_RUN submission {product_id}: no Store CLI calls (credentials redacted)")
        for cmd in _planned_commands(cli, creds, msix, product_id):
            print(_redact(" ".join(cmd), creds))
        return "DRY_RUN"

    _run_cli(_reconfigure_command(cli, creds), "reconfigure")

    status = parse_status(
        _run_cli([cli, "submission", "status", product_id], "submission status")
    )
    if status != "PUBLISHED":
        raise PublishError(f"submission {product_id} is {status}; refusing to publish")
    print(f"submission {product_id}: pre-flight status {status}")

    _run_cli([cli, "publish", str(msix), "-id", product_id], "publish")
    _run_cli(
        [cli, "submission", "poll", product_id],
        "submission poll",
        timeout=poll_timeout_s,
    )

    status = parse_status(
        _run_cli([cli, "submission", "status", product_id], "submission status")
    )
    if status != "PUBLISHED":
        raise PublishError(f"submission {product_id} is {status} after poll")
    print(f"submission {product_id}: final status {status}")
    return status


def main(argv: list[str]) -> int:
    """CLI entry point: local-only checks, then a guarded Store submission."""
    parser = argparse.ArgumentParser(description="Publish the EbbTop MSIX to the Store")
    parser.add_argument("--artifact-dir", required=True, type=Path)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--product-id", default=DEFAULT_PRODUCT_ID)
    parser.add_argument("--cli", default=DEFAULT_CLI)
    parser.add_argument("--poll-timeout-s", default=DEFAULT_POLL_TIMEOUT_S, type=int)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)

    try:
        status = publish(
            args.artifact_dir,
            args.tag,
            args.product_id,
            args.cli,
            os.environ,
            args.poll_timeout_s,
            dry_run=args.dry_run,
        )
    except PublishError as e:
        print(f"PUBLISH FAILED: {e}", file=sys.stderr)
        return 1
    print(status)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
