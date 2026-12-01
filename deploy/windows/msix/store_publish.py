"""Local preflight helpers for automatic EbbTop Store publishing.

Stdlib only, offline by design. The MSIX verifier and the Store CLI are
injected as paths, so tests can use fake scripts instead of Windows tooling or
Partner Center. Credential values are read from the environment and never
printed or written to disk by this module.
"""

from __future__ import annotations

import hashlib
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping

TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
STATUS_RE = re.compile(r"Current submission status:\s*([A-Za-z]+)", re.IGNORECASE)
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

    The last `Current submission status:` line wins. A missing, failed,
    canceled or otherwise unrecognized status is never reported as success.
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

    tenant_id: str
    seller_id: str
    client_id: str
    cert_path: str
    cert_password: str
    secret: str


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
