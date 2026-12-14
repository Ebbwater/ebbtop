#!/usr/bin/env python3
"""The published-asset contract for an EbbTop release, defined in code.

This module is the single authority for WHICH files a release publishes. It is
deliberately independent of any previous release: the v0.4.4 asset list is read
only by the read-only baseline check, never to derive this set. A release whose
file set drifted because a script changed one `install` line must fail here,
with a named reason, before anything is uploaded.

Two sets, and the difference between them is the point:

* the PUBLISHED set, exactly what a user downloads, and exactly what the
  GitHub release may carry. Fifteen names from the first signed release
  (v0.5.3) onward: the twelve SHA256SUMS entries plus SHA256SUMS itself, its
  detached maintainer signature SHA256SUMS.sig (Gap 5), and BUILD. Before
  v0.5.3 there is no signature, so the set is fifteen names minus
  SHA256SUMS.sig -- fourteen (see FIRST_SIGNED_VERSION).
* the RUN-ARTIFACT set, reports that prove how the bytes were produced
  (WACK, the MSIX BUILD stamp, Windows VERSIONINFO, the MSIX sidecar). They
  live in the run, never in the release: publishing them would put unverified
  files next to the checksummed set and break the "exactly the published
  set" contract every readback relies on.

Usage:
  required_assets.py define --version 0.5.0 [--json]
  required_assets.py check --dir dist/release --version 0.5.0 --commit <sha>
                            [--json-out manifest.json] [--tag v0.5.0]
                            [--allow-missing-sig]

`--allow-missing-sig` is only for the assemble stage, before the maintainer
has signed offline (deploy/release/sign-sums.sh): the publish stage re-runs
`check` without it, after merging SHA256SUMS.sig, and fails if it is absent.
For a pre-signing version (< FIRST_SIGNED_VERSION) the sig is not in the
published set at all, so `check` never demands one there, flag or no flag.

`check` exits 0 only when the directory holds exactly the published set plus
the allowed run artifacts, SHA256SUMS names exactly the hashed members, every
hash matches, and BUILD names this version and this commit. Otherwise it exits
1 after printing one line starting `assets:` naming the defect.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
from pathlib import Path

SCHEMA = "ebbtop.release.manifest/1"
TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
VERSION_RE = re.compile(r"^\d+\.\d+\.\d+$")

# User-facing files. Names are bare so `sha256sum -c` works from a download
# directory on any platform. This list is the contract; assemble.sh stages the
# bytes and the publisher refuses anything outside `published_names()`.
STATIC_MEMBERS = (
    "BUILD",
    "EbbTop-Windows-x64.zip",
    "LICENSE-OFL.txt",
    "SHA256SUMS",
    "SHA256SUMS.sig",
    "THIRD-PARTY-NOTICES",
    "ebbtop-agent-linux-x86_64.tar.gz",
    "ebbtop-agent-macos-arm64.tar.gz",
    "ebbtop-install.sh",
    "ebbtop-probe.exe",
    "EbbTop.app.zip",
    "ebbtop.exe",
    "install.ps1",
    "setup.ps1",
)

# Everything the assembly step may leave in dist/release that is NOT published.
#
# These are the exact names `assemble.sh` writes as run artifacts, not a pattern.
# Two of them are sidecars the assembler copies next to the archive it validated:
# `EbbTop.app.zip.sha256` (always staged, and required by the assembler, because
# it checks the bundle against it) and `ebbtop-agent-macos-arm64.tar.gz.sha256`
# (staged whenever the macos-agent run's packaging step produced one). They must
# be admitted here or a real assembly fails its own contract check, and they
# must NOT be published, because the release's checksum authority is SHA256SUMS.
# A wildcard `*.sha256` would admit unrelated files; only these names do.
RUN_ARTIFACT_NAMES = (
    "BUILD.msix",
    "EbbTop.app.zip.sha256",
    "VERSIONINFO.txt",
    "ebbtop-agent-macos-arm64.tar.gz.sha256",
    "wack-report.xml",
)

# SHA256SUMS cannot hash itself, SHA256SUMS.sig is a signature over
# SHA256SUMS (hashing it would be circular), and BUILD is metadata about
# the other bytes rather than a payload; all three are published but none
# is a SHA256SUMS line.
UNHASHED = ("BUILD", "SHA256SUMS", "SHA256SUMS.sig")
SIG_NAME = "SHA256SUMS.sig"

# First release that carries a detached maintainer signature over
# SHA256SUMS (Gap 5). Keep in sync with MIN_SIGNED_TAG='v0.5.3' in
# deploy/bootstrap/ebbtop-install.sh: the installer refuses an unsigned
# install at/above that tag, and this module excludes SHA256SUMS.sig from
# the published set below it -- older releases (e.g. v0.5.2, published
# without one) must not be read back as if they carried a signature.
FIRST_SIGNED_VERSION = (0, 5, 3)


class AssetError(Exception):
    """The assembled set does not match the contract; nothing may be uploaded."""


def msix_name(version: str) -> str:
    return f"EbbTop-{version}-x64.msix"


def signature_required(version: str) -> bool:
    """True iff `version` is a signed release (at/above FIRST_SIGNED_VERSION).

    Mirrors MIN_SIGNED_TAG='v0.5.3' in deploy/bootstrap/ebbtop-install.sh;
    keep the two in sync (see FIRST_SIGNED_VERSION).
    """
    parts = tuple(int(p) for p in parse_version(version).split("."))
    return parts >= FIRST_SIGNED_VERSION


def published_names(version: str) -> tuple[str, ...]:
    """The exact published set for `version`, sorted.

    The detached signature is published only from the first signed
    release onward; a pre-signing release (e.g. v0.5.2) carries fourteen
    names and no SHA256SUMS.sig.
    """
    names = set(STATIC_MEMBERS) | {msix_name(version)}
    if not signature_required(version):
        names.discard(SIG_NAME)
    return tuple(sorted(names))


def run_artifact_names(version: str) -> tuple[str, ...]:
    """Files the assembly step may produce that must never be published."""
    names = set(RUN_ARTIFACT_NAMES) | {msix_name(version) + ".sha256"}
    return tuple(sorted(names))


def hashed_names(version: str) -> tuple[str, ...]:
    """The SHA256SUMS line set: published minus the unhashed members."""
    return tuple(n for n in published_names(version) if n not in UNHASHED)


def parse_version(text: str) -> str:
    text = text.strip()
    if not VERSION_RE.fullmatch(text):
        raise AssetError(f"not a version: {text!r}")
    return text


def tag_of(version: str) -> str:
    return f"v{version}"


def version_of_tag(tag: str) -> str:
    match = TAG_RE.fullmatch(tag.strip())
    if match is None:
        raise AssetError(f"not a vX.Y.Z tag: {tag!r}")
    return ".".join(match.groups())


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_sums(text: str) -> dict[str, str]:
    """Parse `sha256sum` output into {name: digest}, refusing malformed lines."""
    sums: dict[str, str] = {}
    for line in text.splitlines():
        if not line.strip():
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise AssetError(f"SHA256SUMS line is malformed: {line!r}")
        digest, name = parts[0].lower(), parts[1].strip().lstrip("*")
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise AssetError(f"SHA256SUMS line has no sha256 digest: {line!r}")
        if name in sums:
            raise AssetError(f"SHA256SUMS names {name!r} twice")
        sums[name] = digest
    return sums


def read_build(path: Path) -> dict[str, str]:
    marker: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        parts = line.split(None, 1)
        if len(parts) == 2:
            marker[parts[0]] = parts[1].strip()
    return marker


def check(
    directory: Path,
    version: str,
    commit: str,
    tag: str | None = None,
    require_sig: bool = True,
) -> dict:
    """Validate the assembled directory; return the manifest to bind later.

    Every defect raises AssetError with a line that names the case, so the
    rehearsal can assert the reason instead of just the exit code.
    """
    version = parse_version(version)
    if not re.fullmatch(r"[0-9a-f]{7,40}", commit or ""):
        raise AssetError(f"not a commit: {commit!r}")
    if tag is not None and version_of_tag(tag) != version:
        raise AssetError(f"tag {tag!r} does not name version {version}")

    directory = Path(directory)
    if not directory.is_dir():
        raise AssetError(f"no assembled directory at {directory}")

    published = set(published_names(version))
    artifacts = set(run_artifact_names(version))
    actual = {p.name for p in directory.iterdir() if p.is_file()}

    # Assemble-stage only: the maintainer signature does not exist yet.
    # The returned manifest still names the full published set (the sig's
    # digest is simply absent from `assets` until the publish-stage check
    # re-runs with require_sig=True), so the two manifests differ only in
    # that one digest entry. For a pre-signing version the published set
    # already excludes the sig, so require_sig=True there never demands
    # one and `published - {SIG_NAME}` below is a no-op; the sig is then
    # (correctly) an unexpected file if present, via the check below.
    required = published if require_sig else published - {SIG_NAME}
    missing = sorted(required - actual)
    if missing:
        raise AssetError(f"missing required asset(s): {', '.join(missing)}")
    unexpected = sorted(actual - published - artifacts)
    if unexpected:
        raise AssetError(f"unexpected file(s) in the assembled set: {', '.join(unexpected)}")
    stray_dirs = sorted(p.name for p in directory.iterdir() if p.is_dir())
    if stray_dirs:
        raise AssetError(f"unexpected director(ies) in the assembled set: {', '.join(stray_dirs)}")

    sums_path = directory / "SHA256SUMS"
    sums = parse_sums(sums_path.read_text(encoding="utf-8"))
    want_hashed = set(hashed_names(version))
    missing_lines = sorted(want_hashed - set(sums))
    if missing_lines:
        raise AssetError(f"SHA256SUMS omits: {', '.join(missing_lines)}")
    extra_lines = sorted(set(sums) - want_hashed)
    if extra_lines:
        raise AssetError(f"SHA256SUMS names unpublished file(s): {', '.join(extra_lines)}")

    digests: dict[str, str] = {}
    for name in sorted(want_hashed):
        digest = sha256_file(directory / name)
        if digest != sums[name]:
            raise AssetError(f"sha256 mismatch for {name}: {digest} != SHA256SUMS {sums[name]}")
        digests[name] = digest
    for name in UNHASHED:
        if name in actual:
            digests[name] = sha256_file(directory / name)

    marker = read_build(directory / "BUILD")
    if marker.get("version") != version:
        raise AssetError(f"BUILD names version {marker.get('version')!r}, expected {version!r}")
    stamped = marker.get("commit", "")
    if not stamped or not commit.startswith(stamped):
        raise AssetError(f"BUILD names commit {stamped!r}, expected {commit[:7]!r} of {commit}")

    return {
        "schema": SCHEMA,
        "version": version,
        "tag": tag or tag_of(version),
        "commit": commit,
        "published": sorted(published),
        "run_artifacts": sorted(artifacts),
        "assets": digests,
        "sha256sums_sha256": digests["SHA256SUMS"],
    }


def compare(manifest: dict, observed: dict[str, str], where: str) -> None:
    """Refuse unless `observed` is exactly the manifest's set and digests."""
    want = manifest["assets"]
    missing = sorted(set(want) - set(observed))
    if missing:
        raise AssetError(f"{where} is missing: {', '.join(missing)}")
    extra = sorted(set(observed) - set(want))
    if extra:
        raise AssetError(f"{where} carries extra asset(s): {', '.join(extra)}")
    for name in sorted(want):
        if observed[name] != want[name]:
            raise AssetError(
                f"{where} has different bytes for {name}: "
                f"{observed[name]} != {want[name]}"
            )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="EbbTop published-asset contract")
    sub = parser.add_subparsers(dest="command", required=True)

    define = sub.add_parser("define", help="print the published set for a version")
    define.add_argument("--version", required=True)
    define.add_argument("--json", action="store_true")

    checkpoint = sub.add_parser("check", help="validate an assembled directory")
    checkpoint.add_argument("--dir", required=True, type=Path)
    checkpoint.add_argument("--version", required=True)
    checkpoint.add_argument("--commit", required=True)
    checkpoint.add_argument("--tag", default=None)
    checkpoint.add_argument("--json-out", default=None, type=Path)
    checkpoint.add_argument(
        "--allow-missing-sig", action="store_true",
        help="assemble stage only, before offline signing: tolerate a "
             "missing SHA256SUMS.sig (publish re-checks without this)")

    args = parser.parse_args(argv)
    try:
        if args.command == "define":
            version = parse_version(args.version)
            if args.json:
                print(json.dumps(
                    {
                        "version": version,
                        "tag": tag_of(version),
                        "published": list(published_names(version)),
                        "hashed": list(hashed_names(version)),
                        "run_artifacts": list(run_artifact_names(version)),
                    },
                    indent=2,
                    sort_keys=True,
                ))
            else:
                for name in published_names(version):
                    print(name)
            return 0

        manifest = check(args.dir, args.version, args.commit, tag=args.tag,
                         require_sig=not args.allow_missing_sig)
    except AssetError as e:
        print(f"assets: REFUSED {e}", file=sys.stderr)
        return 1

    text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
    if args.json_out is not None:
        Path(args.json_out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json_out).write_text(text, encoding="utf-8")
    print(f"assets: OK {manifest['tag']} {manifest['commit'][:12]} "
          f"{len(manifest['published'])} published, "
          f"{len(manifest['run_artifacts'])} run artifact(s)")
    sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
